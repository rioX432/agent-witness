//! `agent-witness check-citations <file.md>`: does the evidence a document cites
//! exist in the local store? (issue #79, ADR-0008)
//!
//! A citation is a versioned evidence reference:
//!
//! ```text
//! aw:v1:<session-id>                          the whole session
//! aw:v1:<session-id>#<raw-ref>                one normalized event, by its raw_event_ref
//! aw:v1:<session-id>#<raw-ref>..<raw-ref>     an explicit inclusive event range (file order)
//! aw:v1:<session-id>@<rfc3339>/<rfc3339>      a time range inside the recorded span
//! ```
//!
//! The session id is always the full id (no prefixes), so a reference never
//! depends on which other sessions happen to exist. Events are named by the
//! `raw_event_ref` the recorder already stamps on them (`raw-<N>` for hook
//! events, `transcript:<uuid>` for transcript events): it is assigned once and
//! never reused, unlike a line index, which would shift if a line were removed.
//!
//! Honesty (Core Value 1): the checker answers one question per citation — is
//! the cited evidence in the store? — and never whether the sentence citing it
//! is true. Diagnostics carry only ids, statuses, reason codes and positions in
//! the checked file. They never print event content, so a check result is safe
//! to paste next to the report it checked.
//!
//! The checker is read-only: it reads `events.jsonl` and lists session
//! directories, and writes nothing.

use std::collections::{BTreeSet, HashMap};

use agent_witness_core::store::is_valid_session_id;
use agent_witness_core::{AgentEvent, SessionStore};
use anyhow::Result;
use serde::Serialize;
use serde_json::Value;

/// Scheme prefix every citation starts with.
pub const CITATION_SCHEME: &str = "aw:";
/// The only citation version this build understands.
pub const CITATION_VERSION: &str = "v1";
/// Version of the `--json` output shape.
pub const OUTPUT_VERSION: u32 = 1;
/// Exit code: every citation found resolves (or the file cites nothing).
pub const EXIT_ALL_RESOLVE: i32 = 0;
/// Exit code: at least one citation does not resolve.
pub const EXIT_UNRESOLVED: i32 = 1;
/// Exit code: the check could not run (unreadable file, store I/O error, bad
/// arguments). Matches clap's own usage-error code.
pub const EXIT_ERROR: i32 = 2;

/// Separator between the two endpoints of an explicit event range.
const RANGE_SEPARATOR: &str = "..";
/// Fragment marker introducing an event reference.
const EVENT_MARKER: char = '#';
/// Marker introducing a time range.
const TIME_MARKER: char = '@';
/// Separator between the two instants of a time range.
const TIME_SEPARATOR: char = '/';
/// [`CITATION_SCHEME`] plus the version's leading `v`, as characters for the
/// scanner (pinned equal by a test).
const CITATION_TRIGGER: [char; 4] = ['a', 'w', ':', 'v'];
/// Milliseconds per second: recorded bounds are widened to whole seconds.
const MS_PER_SEC: i64 = 1_000;
/// Field of a normalized event naming its raw reference.
const FIELD_RAW_EVENT_REF: &str = "raw_event_ref";
/// The sentence every human-readable and JSON result carries.
pub const SCOPE_NOTE: &str = "Existence only: a resolving citation means the cited evidence \
     is in the local store, not that the sentence citing it is true.";

/// Machine-readable outcome of one citation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CitationStatus {
    /// The cited evidence is in the store.
    Resolves,
    /// No session with exactly this id has an event log.
    MissingSession,
    /// The session exists but holds no readable event with this reference
    /// (never recorded, or since removed), or has no readable events at all.
    MissingEvent,
    /// A time range that does not fall inside the session's recorded span.
    OutOfRange,
    /// More than one line in the session carries the cited reference.
    Ambiguous,
    /// The only line carrying the reference cannot be parsed as an event.
    Corrupt,
    /// The text after `aw:` is not a valid citation.
    Malformed,
}

impl CitationStatus {
    /// The snake_case label, identical to the JSON value.
    pub fn label(self) -> &'static str {
        match self {
            Self::Resolves => "resolves",
            Self::MissingSession => "missing_session",
            Self::MissingEvent => "missing_event",
            Self::OutOfRange => "out_of_range",
            Self::Ambiguous => "ambiguous",
            Self::Corrupt => "corrupt",
            Self::Malformed => "malformed",
        }
    }
}

/// What a well-formed citation points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CitationKind {
    Session,
    Event,
    EventRange,
    TimeRange,
}

/// A parsed citation target.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Session,
    Event(String),
    EventRange(String, String),
    /// Inclusive bounds, Unix epoch milliseconds.
    TimeRange(i64, i64),
}

impl Target {
    fn kind(&self) -> CitationKind {
        match self {
            Self::Session => CitationKind::Session,
            Self::Event(_) => CitationKind::Event,
            Self::EventRange(..) => CitationKind::EventRange,
            Self::TimeRange(..) => CitationKind::TimeRange,
        }
    }
}

/// A well-formed citation.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Parsed {
    session: String,
    target: Target,
}

/// Why a citation is malformed. Reason codes are part of the JSON contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Malformed {
    UnsupportedVersion,
    InvalidSessionId,
    InvalidRef,
    InvalidTimestamp,
    RangeReversed,
}

impl Malformed {
    fn reason(self) -> &'static str {
        match self {
            Self::UnsupportedVersion => "unsupported_version",
            Self::InvalidSessionId => "invalid_session_id",
            Self::InvalidRef => "invalid_ref",
            Self::InvalidTimestamp => "invalid_timestamp",
            Self::RangeReversed => "range_reversed",
        }
    }
}

/// A citation-shaped token found in the checked file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The token as written (restricted to the citation character set).
    pub text: String,
    /// 1-based line in the checked file.
    pub line: usize,
    /// 1-based column, counted in characters.
    pub column: usize,
}

/// The result for one citation. Holds ids, positions and codes only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CitationResult {
    /// The citation as written in the checked file.
    pub citation: String,
    /// 1-based line in the checked file.
    pub line: usize,
    /// 1-based column, counted in characters.
    pub column: usize,
    /// What the citation points at; `None` when malformed.
    pub kind: Option<CitationKind>,
    /// The cited session id; `None` when malformed.
    pub session: Option<String>,
    pub status: CitationStatus,
    /// Snake_case detail for a non-resolving status; `None` when it resolves.
    pub reason: Option<&'static str>,
    /// Unreadable lines in the cited session's log, when it was read. A
    /// reference on such a line cannot be found, so this is disclosed.
    pub unreadable_lines: Option<usize>,
}

/// Counts over all citations in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CheckSummary {
    pub total: usize,
    pub resolves: usize,
    pub unresolved: usize,
}

/// The full `check-citations` result; serializes as the `--json` output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckReport {
    pub version: u32,
    /// The checked file, as given on the command line.
    pub file: String,
    pub summary: CheckSummary,
    pub citations: Vec<CitationResult>,
    pub scope: &'static str,
}

impl CheckReport {
    /// The documented exit code for this result.
    pub fn exit_code(&self) -> i32 {
        if self.summary.unresolved == 0 {
            EXIT_ALL_RESOLVE
        } else {
            EXIT_UNRESOLVED
        }
    }
}

/// The citation reference for a whole session, or `None` when the id falls
/// outside the citation character set and therefore cannot be cited.
pub fn session_ref(session_id: &str) -> Option<String> {
    valid_citation_session(session_id)
        .then(|| format!("{CITATION_SCHEME}{CITATION_VERSION}:{session_id}"))
}

/// The citation reference for one event, or `None` when the event carries no
/// citable `raw_event_ref`.
pub fn event_ref(session_id: &str, raw_event_ref: Option<&str>) -> Option<String> {
    let reference = raw_event_ref.filter(|r| valid_ref(r))?;
    Some(format!(
        "{}{EVENT_MARKER}{reference}",
        session_ref(session_id)?
    ))
}

/// Check every citation in `markdown` against `store`.
pub fn check(store: &SessionStore, file_label: &str, markdown: &str) -> Result<CheckReport> {
    let mut resolver = Resolver::new(store)?;
    let mut citations = Vec::new();
    for found in scan(markdown) {
        citations.push(resolver.check(found)?);
    }
    let resolves = citations
        .iter()
        .filter(|c| c.status == CitationStatus::Resolves)
        .count();
    Ok(CheckReport {
        version: OUTPUT_VERSION,
        file: file_label.to_string(),
        summary: CheckSummary {
            total: citations.len(),
            resolves,
            unresolved: citations.len() - resolves,
        },
        citations,
        scope: SCOPE_NOTE,
    })
}

/// Human-readable rendering: one row per citation, then the scope note.
pub fn to_text(report: &CheckReport) -> String {
    let mut out = format!(
        "{}: {} citation(s), {} resolve, {} do not resolve\n",
        report.file, report.summary.total, report.summary.resolves, report.summary.unresolved
    );
    for c in &report.citations {
        let position = format!("{}:{}", c.line, c.column);
        let reason = c.reason.map(|r| format!(" ({r})")).unwrap_or_default();
        out.push_str(&format!(
            "  {position:<8} {:<15} {}{reason}\n",
            c.status.label(),
            c.citation
        ));
    }
    out.push_str(SCOPE_NOTE);
    out.push('\n');
    out
}

/// JSON rendering (pretty, newline-terminated).
pub fn to_json(report: &CheckReport) -> Result<String> {
    let mut json = serde_json::to_string_pretty(report)?;
    json.push('\n');
    Ok(json)
}

// ---------------------------------------------------------------------------
// Scanning and parsing (pure)
// ---------------------------------------------------------------------------

/// Characters a citation token may contain. Anything else ends the token.
fn is_citation_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '#' | '@' | '/' | '+')
}

/// Find every citation-shaped token: `aw:v<digit>` not preceded by a word
/// character, extended over the citation character set, with trailing sentence
/// punctuation (`.` / `:`) trimmed. Prose without such a token is ignored.
pub fn scan(markdown: &str) -> Vec<Found> {
    let mut found = Vec::new();
    for (line_idx, line) in markdown.lines().enumerate() {
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if starts_citation(&chars, i) {
                let end = (i..chars.len())
                    .find(|&j| !is_citation_char(chars[j]))
                    .unwrap_or(chars.len());
                let mut token: String = chars[i..end].iter().collect();
                while token.ends_with(['.', ':']) {
                    token.pop();
                }
                found.push(Found {
                    text: token,
                    line: line_idx + 1,
                    column: i + 1,
                });
                i = end;
            } else {
                i += 1;
            }
        }
    }
    found
}

/// Whether a citation starts at `chars[i]`: the scheme, a `v`, and a digit
/// (so `aw: note` or `aw:vx` in prose never trigger a malformed report).
fn starts_citation(chars: &[char], i: usize) -> bool {
    let preceded_by_word = i > 0 && (chars[i - 1].is_alphanumeric() || chars[i - 1] == '_');
    !preceded_by_word
        && chars[i..].starts_with(&CITATION_TRIGGER)
        && chars
            .get(i + CITATION_TRIGGER.len())
            .is_some_and(char::is_ascii_digit)
}

/// Parse one token. Pure: no store access, no clock.
fn parse(token: &str) -> Result<Parsed, Malformed> {
    let versioned = token
        .strip_prefix(CITATION_SCHEME)
        .ok_or(Malformed::UnsupportedVersion)?;
    let rest = versioned
        .strip_prefix(CITATION_VERSION)
        .and_then(|r| r.strip_prefix(':'))
        .ok_or(Malformed::UnsupportedVersion)?;
    let split = rest.find([EVENT_MARKER, TIME_MARKER]).unwrap_or(rest.len());
    let (session, selector) = rest.split_at(split);
    if !valid_citation_session(session) {
        return Err(Malformed::InvalidSessionId);
    }
    let target = if selector.is_empty() {
        Target::Session
    } else if let Some(fragment) = selector.strip_prefix(EVENT_MARKER) {
        parse_event_fragment(fragment)?
    } else if let Some(range) = selector.strip_prefix(TIME_MARKER) {
        parse_time_range(range)?
    } else {
        return Err(Malformed::InvalidSessionId);
    };
    Ok(Parsed {
        session: session.to_string(),
        target,
    })
}

/// `<ref>` or `<ref>..<ref>`.
fn parse_event_fragment(fragment: &str) -> Result<Target, Malformed> {
    match fragment.split_once(RANGE_SEPARATOR) {
        None if valid_ref(fragment) => Ok(Target::Event(fragment.to_string())),
        Some((start, end)) if valid_ref(start) && valid_ref(end) => {
            Ok(Target::EventRange(start.to_string(), end.to_string()))
        }
        _ => Err(Malformed::InvalidRef),
    }
}

/// `<rfc3339>/<rfc3339>`, both with an explicit offset, start <= end.
fn parse_time_range(range: &str) -> Result<Target, Malformed> {
    let (start, end) = range
        .split_once(TIME_SEPARATOR)
        .ok_or(Malformed::InvalidTimestamp)?;
    let start_ms = parse_instant(start)?;
    let end_ms = parse_instant(end)?;
    if start_ms > end_ms {
        return Err(Malformed::RangeReversed);
    }
    Ok(Target::TimeRange(start_ms, end_ms))
}

/// Strict RFC 3339 shape (`YYYY-MM-DDTHH:MM:SS[.f]` + `Z` or `±HH:MM`), then
/// parsed by jiff. A missing offset is malformed: a bare local time is
/// ambiguous across midnight and DST, which is exactly what this guards.
fn parse_instant(text: &str) -> Result<i64, Malformed> {
    if !rfc3339_shape(text) {
        return Err(Malformed::InvalidTimestamp);
    }
    text.parse::<jiff::Timestamp>()
        .map(|ts| ts.as_millisecond())
        .map_err(|_| Malformed::InvalidTimestamp)
}

/// Shape check only; calendar validity is left to the parser.
fn rfc3339_shape(text: &str) -> bool {
    const DATE_TIME_LEN: usize = 19; // YYYY-MM-DDTHH:MM:SS
    const OFFSET_LEN: usize = 6; // +HH:MM
    let bytes = text.as_bytes();
    if bytes.len() < DATE_TIME_LEN + 1 {
        return false;
    }
    let (date_time, mut rest) = bytes.split_at(DATE_TIME_LEN);
    let pattern = b"dddd-dd-ddTdd:dd:dd";
    let date_ok = date_time.iter().zip(pattern).all(|(b, p)| match p {
        b'd' => b.is_ascii_digit(),
        b'T' => matches!(b, b'T' | b't'),
        other => b == other,
    });
    if !date_ok {
        return false;
    }
    if let Some(fraction) = rest.strip_prefix(b".") {
        let digits = fraction.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            return false;
        }
        rest = &fraction[digits..];
    }
    match rest {
        [b'Z' | b'z'] => true,
        [sign, h1, h2, b':', m1, m2] if rest.len() == OFFSET_LEN => {
            matches!(sign, b'+' | b'-') && [h1, h2, m1, m2].iter().all(|b| b.is_ascii_digit())
        }
        _ => false,
    }
}

/// A session id is citable when it is a valid store id made only of
/// `[A-Za-z0-9._-]`.
fn valid_citation_session(session: &str) -> bool {
    !session.is_empty()
        && session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && is_valid_session_id(session)
}

/// A raw reference is citable when it is made only of `[A-Za-z0-9:_-]`.
fn valid_ref(reference: &str) -> bool {
    !reference.is_empty()
        && reference
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-'))
}

// ---------------------------------------------------------------------------
// Resolution against the store (read-only)
// ---------------------------------------------------------------------------

/// One line of a session's event log, reduced to what resolution needs.
enum Line {
    /// A parseable event.
    Event { raw_ref: Option<String>, ts: i64 },
    /// An unparseable line, with the reference it appears to carry if any.
    Unreadable {
        raw_ref_hint: Option<String>,
        text: String,
    },
}

/// A session's event log, indexed once per check.
struct SessionLog {
    lines: Vec<Line>,
}

impl SessionLog {
    fn parse(bytes: &[u8]) -> Self {
        let lines = bytes
            .split(|b| *b == b'\n')
            .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
            .map(|line| match serde_json::from_slice::<AgentEvent>(line) {
                Ok(event) => Line::Event {
                    raw_ref: event.raw_event_ref,
                    ts: event.ts,
                },
                Err(_) => Line::Unreadable {
                    raw_ref_hint: serde_json::from_slice::<Value>(line).ok().and_then(|v| {
                        v.get(FIELD_RAW_EVENT_REF)
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    }),
                    text: String::from_utf8_lossy(line).into_owned(),
                },
            })
            .collect();
        Self { lines }
    }

    fn unreadable(&self) -> usize {
        self.lines
            .iter()
            .filter(|l| matches!(l, Line::Unreadable { .. }))
            .count()
    }

    /// Resolve a reference to the index of the single line carrying it.
    fn find(&self, reference: &str) -> Result<usize, (CitationStatus, &'static str)> {
        let needle = format!("\"{FIELD_RAW_EVENT_REF}\":\"{reference}\"");
        let mut readable = Vec::new();
        let mut unreadable = 0;
        for (idx, line) in self.lines.iter().enumerate() {
            match line {
                Line::Event { raw_ref, .. } if raw_ref.as_deref() == Some(reference) => {
                    readable.push(idx);
                }
                Line::Unreadable { raw_ref_hint, text }
                    if raw_ref_hint.as_deref() == Some(reference) || text.contains(&needle) =>
                {
                    unreadable += 1;
                }
                _ => {}
            }
        }
        match (readable.as_slice(), unreadable) {
            ([only], 0) => Ok(*only),
            ([], 0) => Err((CitationStatus::MissingEvent, "ref_not_found")),
            ([], 1) => Err((CitationStatus::Corrupt, "ref_on_unreadable_line")),
            _ => Err((CitationStatus::Ambiguous, "ref_on_multiple_lines")),
        }
    }

    /// Earliest and latest readable event times.
    fn span(&self) -> Option<(i64, i64)> {
        let times = self.lines.iter().filter_map(|l| match l {
            Line::Event { ts, .. } => Some(*ts),
            Line::Unreadable { .. } => None,
        });
        times.fold(None, |acc, ts| match acc {
            None => Some((ts, ts)),
            Some((lo, hi)) => Some((lo.min(ts), hi.max(ts))),
        })
    }
}

/// Resolves citations against one store, reading each session log once.
struct Resolver<'a> {
    store: &'a SessionStore,
    /// Session directory names, exactly as listed (case-sensitive match).
    sessions: BTreeSet<String>,
    logs: HashMap<String, Option<SessionLog>>,
}

/// The status and reason code for one well-formed citation.
type Outcome = (CitationStatus, Option<&'static str>);

impl<'a> Resolver<'a> {
    fn new(store: &'a SessionStore) -> Result<Self> {
        Ok(Self {
            store,
            sessions: store.list_sessions()?.into_iter().collect(),
            logs: HashMap::new(),
        })
    }

    fn check(&mut self, found: Found) -> Result<CitationResult> {
        let mut result = CitationResult {
            citation: found.text.clone(),
            line: found.line,
            column: found.column,
            kind: None,
            session: None,
            status: CitationStatus::Malformed,
            reason: None,
            unreadable_lines: None,
        };
        let parsed = match parse(&found.text) {
            Ok(parsed) => parsed,
            Err(malformed) => {
                result.reason = Some(malformed.reason());
                return Ok(result);
            }
        };
        result.kind = Some(parsed.target.kind());
        result.session = Some(parsed.session.clone());
        let Some(log) = self.log(&parsed.session)? else {
            result.status = CitationStatus::MissingSession;
            result.reason = Some("session_not_found");
            return Ok(result);
        };
        result.unreadable_lines = Some(log.unreadable());
        let (status, reason) = resolve_target(log, &parsed.target);
        result.status = status;
        result.reason = reason;
        Ok(result)
    }

    /// The session's log, or `None` when no session with exactly this id has
    /// an event log. A store I/O failure is an error, not a status.
    fn log(&mut self, session: &str) -> Result<Option<&SessionLog>> {
        if !self.logs.contains_key(session) {
            let log = if self.sessions.contains(session) {
                self.store
                    .read_events_bytes(session)?
                    .map(|bytes| SessionLog::parse(&bytes))
            } else {
                None
            };
            self.logs.insert(session.to_string(), log);
        }
        Ok(self.logs.get(session).and_then(Option::as_ref))
    }
}

/// Resolve a well-formed target inside an existing session.
fn resolve_target(log: &SessionLog, target: &Target) -> Outcome {
    match target {
        Target::Session => (CitationStatus::Resolves, None),
        Target::Event(reference) => match log.find(reference) {
            Ok(_) => (CitationStatus::Resolves, None),
            Err((status, reason)) => (status, Some(reason)),
        },
        Target::EventRange(start, end) => match (log.find(start), log.find(end)) {
            (Ok(a), Ok(b)) if a <= b => (CitationStatus::Resolves, None),
            (Ok(_), Ok(_)) => (
                CitationStatus::Malformed,
                Some(Malformed::RangeReversed.reason()),
            ),
            (Err((status, reason)), _) | (_, Err((status, reason))) => (status, Some(reason)),
        },
        Target::TimeRange(start_ms, end_ms) => match log.span() {
            None => (CitationStatus::MissingEvent, Some("no_readable_events")),
            Some((first, last)) => {
                // Widen to whole seconds: a citation written at second precision
                // must not fail because the first event landed at .500.
                let lo = first.div_euclid(MS_PER_SEC) * MS_PER_SEC;
                let hi = last.saturating_add(MS_PER_SEC - 1).div_euclid(MS_PER_SEC) * MS_PER_SEC;
                if *start_ms >= lo && *end_ms <= hi {
                    (CitationStatus::Resolves, None)
                } else {
                    (CitationStatus::OutOfRange, Some("outside_recorded_span"))
                }
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_finds_citations_with_positions_and_ignores_uncited_prose() {
        let md = "Plain prose, a jaw:v1:x word, aw: notes and aw:vx.\n\
                  See `aw:v1:sess-1#raw-2`. Then (aw:v1:sess-1).\n";
        let found = scan(md);
        let texts: Vec<_> = found.iter().map(|f| f.text.as_str()).collect();
        assert_eq!(texts, ["aw:v1:sess-1#raw-2", "aw:v1:sess-1"]);
        assert_eq!((found[0].line, found[0].column), (2, 6));
    }

    #[test]
    fn parse_accepts_each_documented_form() {
        assert_eq!(parse("aw:v1:s").unwrap().target, Target::Session);
        assert_eq!(
            parse("aw:v1:s#raw-3").unwrap().target,
            Target::Event("raw-3".into())
        );
        assert_eq!(
            parse("aw:v1:s#transcript:9f8c-1").unwrap().target,
            Target::Event("transcript:9f8c-1".into())
        );
        assert_eq!(
            parse("aw:v1:s#raw-1..raw-4").unwrap().target,
            Target::EventRange("raw-1".into(), "raw-4".into())
        );
        assert_eq!(
            parse("aw:v1:s@2026-12-01T23:50:00+09:00/2026-12-02T00:20:00.5+09:00")
                .unwrap()
                .target,
            Target::TimeRange(1_796_136_600_000, 1_796_138_400_500)
        );
    }

    #[test]
    fn parse_rejects_malformed_citations_with_reason_codes() {
        let cases = [
            ("aw:v2:s", Malformed::UnsupportedVersion),
            ("aw:v1:", Malformed::InvalidSessionId),
            ("aw:v1:..", Malformed::InvalidSessionId),
            ("aw:v1:s#", Malformed::InvalidRef),
            ("aw:v1:s#raw-1..", Malformed::InvalidRef),
            ("aw:v1:s#raw.1", Malformed::InvalidRef),
            (
                "aw:v1:s@2026-12-01T23:50:00/2026-12-02T00:20:00",
                Malformed::InvalidTimestamp,
            ),
            ("aw:v1:s@2026-12-01T23:50:00Z", Malformed::InvalidTimestamp),
            (
                "aw:v1:s@2026-13-01T23:50:00Z/2026-12-02T00:20:00Z",
                Malformed::InvalidTimestamp,
            ),
            (
                "aw:v1:s@2026-12-02T00:00:00Z/2026-12-01T00:00:00Z",
                Malformed::RangeReversed,
            ),
        ];
        for (token, expected) in cases {
            assert_eq!(parse(token), Err(expected), "{token}");
        }
    }

    #[test]
    fn scanner_trigger_matches_the_scheme() {
        let expected: Vec<char> = CITATION_SCHEME.chars().chain(['v']).collect();
        assert_eq!(CITATION_TRIGGER.to_vec(), expected);
    }

    #[test]
    fn refs_are_built_only_from_citable_ids() {
        assert_eq!(session_ref("sess-1").as_deref(), Some("aw:v1:sess-1"));
        assert_eq!(
            event_ref("sess-1", Some("raw-0")).as_deref(),
            Some("aw:v1:sess-1#raw-0")
        );
        assert_eq!(event_ref("sess-1", None), None);
        assert_eq!(session_ref("has space"), None);
        let built = event_ref("sess-1", Some("transcript:ab-12")).unwrap();
        assert_eq!(scan(&built)[0].text, built);
        assert!(parse(&built).is_ok());
    }
}
