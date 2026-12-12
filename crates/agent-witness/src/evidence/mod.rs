//! `agent-witness evidence`: experimental, read-only, revision-bound evidence
//! bundles (issue #100, ADR-0012).
//!
//! A bundle answers, per declared check: which evidence exists for the
//! revision being handed over, and from which source. It keeps three
//! provenance classes apart:
//!
//! - **declared**: the user's criteria file and the agent's final message;
//! - **observed**: hook events (and Codex rollout exit codes) in the selected
//!   sessions, which never carry a revision;
//! - **attested**: typed records from a verifier, CI, harness or person, in
//!   files the user chooses. Their source identity is declared, not
//!   authenticated.
//!
//! Statuses (`matching`, `stale_revision`, `mismatch`, `missing`, `unknown`)
//! describe evidence for a revision, never whether a change is correct. An
//! observed run is never `matching`, and an exit code of 0 is never a pass.
//!
//! Read-only: the store and the repository are read, nothing is written, no
//! command named in an input is ever run, and nothing is uploaded. The default
//! bundle carries ids, references, statuses, times, counts and digests, and no
//! prompt, command text, output, final-message text or artifact content.

pub mod chain;
pub mod input;
mod render;
pub mod revision;
pub mod verify;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use agent_witness_core::task::{self, ContextStatus};
use agent_witness_core::{
    capture, session_agent, AgentEvent, AgentIdentity, Attribution, CodexRolloutEvidence,
    EventKind, SessionRead, SessionStore, FIELD_AGENT_ID,
};
use anyhow::{bail, Result};
use serde::Serialize;
use serde_json::Value;

use crate::citations::{self, event_ref, session_ref};
use crate::testcmd::classify_command;
use crate::timeline::{attach_observed_outcomes, build_timeline};
use chain::{build_chain, digest_label, Anchored, Chain};
use input::{
    parse_attestation_file, Attestation, AttestationFile, AttestationSource, AttestedResult,
    AttestedRevision, Criteria, RejectedLine,
};
pub use render::to_markdown;
use revision::{Revision, RevisionBasis};

/// Bundle schema label. `v0`: experimental, may change without migration.
pub const BUNDLE_SCHEMA: &str = "agent-witness.evidence.v0";
/// Prefix that selects a declared task instead of a session.
pub const TASK_TARGET_PREFIX: &str = "task:";
const CONTENT_MINIMIZED: &str = "minimized";
const CONTENT_FULL: &str = "full";
const NOTICE_MINIMIZED: &str = "Ids, references, statuses, times, counts and digests only: no \
     prompt, command text, command output, final-message text or artifact content. Relative \
     artifact paths, check ids and attestation source labels are kept and can be sensitive.";
const NOTICE_FULL: &str = "Includes each session's final message text (--full). Inspect it \
     before sharing.";
/// The notice a bundle with this `content` label carries; `None` for an
/// unknown label. The notice is not anchored in the chain, so `verify`
/// requires it to equal this constant.
pub fn notice_for(content: &str) -> Option<&'static str> {
    match content {
        CONTENT_MINIMIZED => Some(NOTICE_MINIMIZED),
        CONTENT_FULL => Some(NOTICE_FULL),
        _ => None,
    }
}

/// The sentence every bundle and rendering carries.
pub const SCOPE: &str = "Experimental (ADR-0012). Statuses say whether evidence exists for \
     this revision and where it came from, never whether the change is correct. Observed runs \
     carry no revision and are never matching; an exit code of 0 is not a pass. Attestation \
     sources are declared by whoever wrote them, not authenticated. Nothing here is enforced.";
/// Tools whose recorded calls count as edits for staleness.
const EDIT_TOOLS: &[&str] = &["Write", "Edit", "MultiEdit", "NotebookEdit", "apply_patch"];
const FIELD_CWD: &str = "cwd";
const FIELD_TOOL_INPUT: &str = "tool_input";
const FIELD_COMMAND: &str = "command";
const FIELD_LAST_MESSAGE: &str = "last_assistant_message";
/// Source label of a hook-derived outcome.
const OUTCOME_SOURCE_HOOK: &str = "hook";

/// Evidence status for one item, check or criterion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceStatus {
    /// Attested at exactly this revision, passed.
    Matching,
    /// Evidence exists, but for another revision (or a recorded edit followed it).
    StaleRevision,
    /// Attested at exactly this revision, failed or errored, or attestations disagree.
    Mismatch,
    /// No evidence at all.
    Missing,
    /// Evidence exists, but its revision cannot be established (or it was skipped).
    Unknown,
}

impl EvidenceStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Matching => "matching",
            Self::StaleRevision => "stale_revision",
            Self::Mismatch => "mismatch",
            Self::Missing => "missing",
            Self::Unknown => "unknown",
        }
    }
}

/// What the bundle is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// `task:<id>`: every session whose declarations name the task (ADR-0010).
    Task(String),
    /// A resolved full session id.
    Session(String),
}

/// The bundle's subject as serialized.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Subject {
    Task {
        task_id: String,
        /// Sessions whose records or sidecar could not be read; their
        /// membership is unknown.
        skipped_sessions: usize,
    },
    Session {
        session_id: String,
    },
}

/// A declared `(task, run)` membership of a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeclaredMembership {
    pub task_id: String,
    pub run_id: Option<String>,
}

/// Length and digest of `events.jsonl` when the bundle was built. Later
/// appends keep the prefix; a change inside it is detectable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventsPrefix {
    pub bytes: u64,
    pub sha256: String,
}

/// One selected session.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionEvidence {
    pub session_ref: Option<String>,
    pub session_id: String,
    /// Producer identity from hook events.
    pub agent: Option<AgentIdentity>,
    /// Declared task context status (ADR-0010).
    pub context_status: ContextStatus,
    pub declared: Vec<DeclaredMembership>,
    pub first_ts: Option<i64>,
    pub last_ts: Option<i64>,
    pub event_count: usize,
    /// Unreadable event lines (honesty surface).
    pub skipped_lines: usize,
    /// Events recorded under the `minimal` profile: their commands and final
    /// messages are omitted, so they cannot be matched or digested.
    pub minimal_capture_events: usize,
    pub events_prefix: EventsPrefix,
}

/// One recorded run of a declared check's exact command.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ObservedRun {
    pub session_ref: Option<String>,
    pub call_ref: Option<String>,
    pub result_ref: Option<String>,
    pub ts: i64,
    pub result_ts: Option<i64>,
    pub attribution: Attribution,
    /// Hook outcome: `ok` (a `PostToolUse` arrived from configured Claude
    /// Code), `completed` (exit unknown), `failed`, `interrupted`, `no-result`.
    /// Not a pass or fail verdict.
    pub hook_outcome: &'static str,
    /// Always `hook`.
    pub outcome_source: &'static str,
    /// Structured exit code from the Codex rollout, when observed.
    pub exit_code: Option<i32>,
    /// `codex_rollout` when an exit code is present.
    pub exit_source: Option<&'static str>,
    /// The first recorded edit call after this run in the same session.
    pub followed_by_edit: Option<String>,
    pub status: EvidenceStatus,
    pub reason: &'static str,
}

/// One attestation applied to a check.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AttestedItem {
    /// Index into `attestations.records`.
    pub attestation: usize,
    pub source: AttestationSource,
    pub result: AttestedResult,
    pub revision: AttestedRevision,
    pub ts: String,
    pub status: EvidenceStatus,
    pub reason: &'static str,
}

/// One check: declared, observed and attested evidence and its status.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CheckEvidence {
    pub check_id: String,
    /// `true` when the criteria file declares it; `false` when only an
    /// attestation names it.
    pub declared: bool,
    /// SHA-256 of the declared exact command (the text is not included).
    pub command_sha256: Option<String>,
    pub status: EvidenceStatus,
    pub reason: &'static str,
    pub observed: Vec<ObservedRun>,
    pub attested: Vec<AttestedItem>,
}

/// A recorded test, build or lint command that matches no declared check.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UnmatchedRun {
    pub session_ref: Option<String>,
    pub call_ref: Option<String>,
    pub ts: i64,
    /// `test`, `build` or `lint` (heuristic classifier).
    pub kind: &'static str,
    pub hook_outcome: &'static str,
    /// Always `heuristic`.
    pub classification: &'static str,
}

/// A declared acceptance criterion and its status.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CriterionEvidence {
    pub id: String,
    pub checks: Vec<String>,
    pub status: EvidenceStatus,
}

/// The criteria file, by digest, and its criteria.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CriteriaSection {
    /// Always `declared_file`.
    pub source: &'static str,
    pub file_sha256: String,
    pub items: Vec<CriterionEvidence>,
}

/// A citation found in a claim or an attestation, and its status (#79).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CitedRef {
    pub citation: String,
    pub status: &'static str,
    pub reason: Option<&'static str>,
}

/// A session's final message, kept by reference and digest.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ClaimEvidence {
    pub session_ref: Option<String>,
    /// The `Stop` event carrying the message.
    pub claim_ref: Option<String>,
    pub ts: i64,
    /// Always `final_message`.
    pub kind: &'static str,
    pub attribution: Attribution,
    /// SHA-256 of the message text.
    pub text_sha256: String,
    /// The text, only with `--full`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    pub citations: Vec<CitedRef>,
}

/// A declared artifact, by path and digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArtifactEvidence {
    pub path: String,
    /// `flag` (`--artifact`) or `criteria_file`.
    pub source: &'static str,
    /// `present`, `missing`, `not_a_file`, `symlink` (any path component),
    /// `outside_repository`, `unreadable` or `no_repository`.
    pub status: &'static str,
    pub size: Option<u64>,
    pub sha256: Option<String>,
}

/// One attestation file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AttestationFileSummary {
    /// File name only.
    pub file: String,
    pub sha256: String,
    pub records: usize,
    pub rejected: Vec<RejectedLine>,
}

/// One valid attestation record, verbatim, with its references checked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AttestationEntry {
    pub index: usize,
    pub file: String,
    pub line: usize,
    pub record: Attestation,
    pub evidence_refs: Vec<CitedRef>,
}

/// Attestation input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AttestationSection {
    pub files: Vec<AttestationFileSummary>,
    pub records: Vec<AttestationEntry>,
}

/// Every reference in the bundle, with its role and status at build time.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ReferenceEntry {
    /// `subject`, `cited_by_claim` or `cited_by_attestation`.
    pub role: &'static str,
    #[serde(rename = "ref")]
    pub reference: String,
    pub status: &'static str,
    pub reason: Option<&'static str>,
}

/// A fact the bundle cannot state, with a count where one applies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unobserved {
    pub code: &'static str,
    pub detail: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
}

/// An evidence bundle (`agent-witness.evidence.v0`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EvidenceBundle {
    pub schema: &'static str,
    pub experimental: bool,
    pub content: &'static str,
    pub notice: &'static str,
    pub scope: &'static str,
    pub subject: Subject,
    pub revision: Revision,
    pub criteria: Option<CriteriaSection>,
    pub sessions: Vec<SessionEvidence>,
    pub checks: Vec<CheckEvidence>,
    pub observed_unmatched: Vec<UnmatchedRun>,
    pub claims: Vec<ClaimEvidence>,
    pub artifacts: Vec<ArtifactEvidence>,
    pub attestations: AttestationSection,
    pub references: Vec<ReferenceEntry>,
    pub unobserved: Vec<Unobserved>,
    pub chain: Chain,
}

/// Parse a target argument: `task:<id>` or a session selector.
pub fn parse_target(arg: &str) -> std::result::Result<Target, String> {
    match arg.strip_prefix(TASK_TARGET_PREFIX) {
        Some(id) if task::check_id(id).is_ok() => Ok(Target::Task(id.to_string())),
        Some(id) => Err(format!("{id:?} is not a valid task id")),
        None => Ok(Target::Session(arg.to_string())),
    }
}

/// A selected session and what was read from it.
#[derive(Debug, Clone)]
pub struct SelectedSession {
    pub id: String,
    pub read: SessionRead,
    pub events_bytes: Vec<u8>,
    pub rollout: Option<CodexRolloutEvidence>,
    pub context_status: ContextStatus,
    pub declared: Vec<DeclaredMembership>,
}

/// The selected sessions, sorted by first event time then id.
#[derive(Debug, Clone)]
pub struct Selection {
    pub subject: Subject,
    pub sessions: Vec<SelectedSession>,
}

fn read_session(store: &SessionStore, id: &str) -> Result<Option<SelectedSession>> {
    let declarations = store.read_task_declarations(id)?;
    let resolved = task::resolve_with_unparsed(
        &declarations.declarations,
        declarations.unreadable_lines + declarations.unsupported_lines,
    );
    // Bytes first: the anchored prefix never covers more than was parsed.
    let Some(events_bytes) = store.read_events_bytes(id)? else {
        return Ok(None);
    };
    let read = store.read(id)?;
    let rollout = store.read_codex_rollout(id).ok().flatten();
    Ok(Some(SelectedSession {
        id: id.to_string(),
        read,
        events_bytes,
        rollout,
        context_status: resolved.status,
        declared: resolved
            .memberships
            .iter()
            .map(|m| DeclaredMembership {
                task_id: m.task_id.clone(),
                run_id: m.run_id.clone(),
            })
            .collect(),
    }))
}

/// Select the sessions a target names.
pub fn select(store: &SessionStore, target: &Target) -> Result<Selection> {
    match target {
        Target::Session(id) => {
            let Some(session) = read_session(store, id)? else {
                bail!("session {id:?} has no event log");
            };
            Ok(Selection {
                subject: Subject::Session {
                    session_id: id.clone(),
                },
                sessions: vec![session],
            })
        }
        Target::Task(task_id) => {
            let mut sessions = Vec::new();
            let mut skipped_sessions = 0;
            for id in store.list_sessions()? {
                match read_session(store, &id) {
                    Ok(Some(s)) if s.declared.iter().any(|m| &m.task_id == task_id) => {
                        sessions.push(s);
                    }
                    Ok(_) => {}
                    Err(_) => skipped_sessions += 1,
                }
            }
            if sessions.is_empty() {
                bail!("no readable session declares task {task_id:?}");
            }
            sessions.sort_by(|a, b| first_ts(a).cmp(&first_ts(b)).then(a.id.cmp(&b.id)));
            Ok(Selection {
                subject: Subject::Task {
                    task_id: task_id.clone(),
                    skipped_sessions,
                },
                sessions,
            })
        }
    }
}

fn first_ts(session: &SelectedSession) -> i64 {
    session
        .read
        .events
        .iter()
        .map(|e| e.ts)
        .min()
        .unwrap_or(i64::MAX)
}

/// The revision a bundle describes: read from git only in the directory the
/// user named with `--repo`. Without it git is not run at all (a recorded cwd
/// is store data, and git applies the repository's own configuration, such as
/// clean filters, which can run commands) and the revision is `unavailable`
/// with [`revision::REASON_REPO_NOT_SPECIFIED`].
pub fn read_revision(repo: Option<&Path>) -> Revision {
    match repo {
        Some(dir) => revision::fingerprint(dir, RevisionBasis::RepoFlag),
        None => Revision::unavailable(RevisionBasis::None, revision::REASON_REPO_NOT_SPECIFIED),
    }
}

/// The recorded cwd every selected session shares, for a hint on stderr only.
/// Never run git in it and never put it in the bundle: it is store data the
/// user did not choose, and an absolute path.
pub fn recorded_cwd_hint(selection: &Selection) -> Option<String> {
    let cwds: BTreeSet<Option<&str>> = selection
        .sessions
        .iter()
        .map(|s| {
            s.read
                .events
                .iter()
                .find_map(|e| e.payload.get(FIELD_CWD).and_then(Value::as_str))
                .filter(|cwd| !cwd.is_empty())
        })
        .collect();
    match cwds.into_iter().collect::<Vec<_>>().as_slice() {
        [Some(cwd)] => Some((*cwd).to_string()),
        _ => None,
    }
}

/// Where a declared artifact path came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactSource {
    Flag,
    CriteriaFile,
}

impl ArtifactSource {
    fn label(self) -> &'static str {
        match self {
            Self::Flag => "flag",
            Self::CriteriaFile => "criteria_file",
        }
    }
}

/// Everything the bundle is built from, besides the store and the selection.
#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub criteria: Option<Criteria>,
    pub attestation_files: Vec<AttestationFile>,
    pub revision: Revision,
    /// Repository top-level directory, for artifacts.
    pub artifact_root: Option<PathBuf>,
    /// `--artifact` paths, already validated.
    pub artifacts: Vec<String>,
    pub full: bool,
}

/// Build a bundle. Reads the store (citations) and artifact files only.
pub fn build_bundle(
    store: &SessionStore,
    selection: &Selection,
    options: &BuildOptions,
) -> Result<EvidenceBundle> {
    let sessions: Vec<SessionEvidence> = selection.sessions.iter().map(session_evidence).collect();

    let (attestations, parsed) = read_attestations(store, &options.attestation_files)?;
    let declared_checks: Vec<(String, Option<String>)> = options
        .criteria
        .as_ref()
        .map(|c| {
            c.checks
                .iter()
                .map(|k| (k.id.clone(), k.command.clone()))
                .collect()
        })
        .unwrap_or_default();
    let (runs, observed_unmatched) = observed_runs(selection, &declared_checks);
    let checks = assemble_checks(&declared_checks, runs, &parsed, &options.revision);
    let criteria = options
        .criteria
        .as_ref()
        .map(|c| criteria_section(c, &checks));

    let mut claims = Vec::new();
    for session in &selection.sessions {
        if let Some(claim) = claim_evidence(store, session, options.full)? {
            claims.push(claim);
        }
    }
    let artifacts = artifacts(options);
    let references = references(
        store,
        &sessions,
        &checks,
        &observed_unmatched,
        &claims,
        &attestations,
    )?;
    let unobserved = unobserved(selection, options, &sessions);

    let mut bundle = EvidenceBundle {
        schema: BUNDLE_SCHEMA,
        experimental: true,
        content: if options.full {
            CONTENT_FULL
        } else {
            CONTENT_MINIMIZED
        },
        notice: if options.full {
            NOTICE_FULL
        } else {
            NOTICE_MINIMIZED
        },
        scope: SCOPE,
        subject: selection.subject.clone(),
        revision: options.revision.clone(),
        criteria,
        sessions,
        checks,
        observed_unmatched,
        claims,
        artifacts,
        attestations,
        references,
        unobserved,
        chain: build_chain(&[]),
    };
    let value = serde_json::to_value(&bundle)?;
    bundle.chain = build_chain(&anchored_records(&value));
    Ok(bundle)
}

/// The records the chain anchors, in a fixed order, taken from the bundle's
/// JSON (so the builder and the verifier read exactly the same values).
pub fn anchored_records(bundle: &Value) -> Vec<Anchored> {
    let mut records = Vec::new();
    let header: serde_json::Map<String, Value> = ["schema", "experimental", "content", "scope"]
        .iter()
        .filter_map(|k| bundle.get(*k).map(|v| ((*k).to_string(), v.clone())))
        .collect();
    records.push(Anchored {
        kind: "header",
        key: String::new(),
        value: Value::Object(header),
    });
    for kind in ["subject", "revision", "criteria"] {
        let value = bundle.get(kind).cloned().unwrap_or(Value::Null);
        records.push(Anchored {
            kind,
            key: String::new(),
            value,
        });
    }
    let lists: [(&'static str, &str, &[&str]); 7] = [
        ("session", "sessions", &["session_id"]),
        ("check", "checks", &["check_id"]),
        ("observed_unmatched", "observed_unmatched", &["call_ref"]),
        ("claim", "claims", &["claim_ref"]),
        ("artifact", "artifacts", &["path"]),
        ("attestation", "", &["file", "line"]),
        ("reference", "references", &["role", "ref"]),
    ];
    for (kind, field, key_fields) in lists {
        let items = if kind == "attestation" {
            bundle.pointer("/attestations/records")
        } else {
            bundle.get(field)
        };
        for item in items.and_then(Value::as_array).into_iter().flatten() {
            let key = key_fields
                .iter()
                .map(|k| match item.get(*k) {
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                    None => String::new(),
                })
                .collect::<Vec<_>>()
                .join("#");
            records.push(Anchored {
                kind,
                key,
                value: item.clone(),
            });
        }
    }
    records.push(Anchored {
        kind: "attestation_files",
        key: String::new(),
        value: bundle
            .pointer("/attestations/files")
            .cloned()
            .unwrap_or(Value::Null),
    });
    records.push(Anchored {
        kind: "unobserved",
        key: String::new(),
        value: bundle.get("unobserved").cloned().unwrap_or(Value::Null),
    });
    records
}

/// Serialize a bundle as pretty JSON with a trailing newline.
pub fn to_json(bundle: &EvidenceBundle) -> Result<String> {
    let mut json = serde_json::to_string_pretty(bundle)?;
    json.push('\n');
    Ok(json)
}

// ---------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------

fn session_evidence(session: &SelectedSession) -> SessionEvidence {
    let events = &session.read.events;
    SessionEvidence {
        session_ref: session_ref(&session.id),
        session_id: session.id.clone(),
        agent: session_agent(events),
        context_status: session.context_status,
        declared: session.declared.clone(),
        first_ts: events.iter().map(|e| e.ts).min(),
        last_ts: events.iter().map(|e| e.ts).max(),
        event_count: events.len(),
        skipped_lines: session.read.skipped_lines,
        minimal_capture_events: events
            .iter()
            .filter(|e| capture::capture_profile_marker(&e.payload).is_some())
            .count(),
        events_prefix: EventsPrefix {
            bytes: session.events_bytes.len() as u64,
            sha256: digest_label(&session.events_bytes),
        },
    }
}

// ---------------------------------------------------------------------------
// Observed runs
// ---------------------------------------------------------------------------

/// Observed runs per declared check id, and unmatched test-like commands.
fn observed_runs(
    selection: &Selection,
    declared: &[(String, Option<String>)],
) -> (BTreeMap<String, Vec<ObservedRun>>, Vec<UnmatchedRun>) {
    let mut runs: BTreeMap<String, Vec<ObservedRun>> = BTreeMap::new();
    let mut unmatched = Vec::new();
    for session in &selection.sessions {
        let mut timeline = build_timeline(&session.read.events);
        if let Some(rollout) = &session.rollout {
            attach_observed_outcomes(&mut timeline, rollout);
        }
        let edits: Vec<(usize, Option<String>)> = timeline
            .iter()
            .enumerate()
            .filter(|(_, e)| e.tool_status.is_some() && EDIT_TOOLS.contains(&e.tag.as_str()))
            .map(|(i, e)| (i, event_ref(&session.id, e.call.raw_event_ref.as_deref())))
            .collect();
        for (i, entry) in timeline.iter().enumerate() {
            let Some(status) = entry.tool_status else {
                continue;
            };
            let Some(command) = command_of(&entry.call) else {
                continue;
            };
            let call_ref = event_ref(&session.id, entry.call.raw_event_ref.as_deref());
            let hook_outcome = status.json_label();
            let matched: Vec<&String> = declared
                .iter()
                .filter(|(_, c)| c.as_deref().is_some_and(|c| c.trim() == command.trim()))
                .map(|(id, _)| id)
                .collect();
            if matched.is_empty() {
                if let Some(kind) = classify_command(command) {
                    unmatched.push(UnmatchedRun {
                        session_ref: session_ref(&session.id),
                        call_ref,
                        ts: entry.ts,
                        kind: kind.label(),
                        hook_outcome,
                        classification: "heuristic",
                    });
                }
                continue;
            }
            let edit_after = edits.iter().find(|(j, _)| *j > i);
            let followed_by_edit = edit_after.and_then(|(_, r)| r.clone());
            let exit_code = entry.observed.as_ref().and_then(|o| o.displayable_exit());
            let (status_value, reason) = observed_status(edit_after.is_some());
            let run = ObservedRun {
                session_ref: session_ref(&session.id),
                call_ref: call_ref.clone(),
                result_ref: entry
                    .result
                    .as_ref()
                    .and_then(|r| event_ref(&session.id, r.raw_event_ref.as_deref())),
                ts: entry.ts,
                result_ts: entry.result.as_ref().map(|r| r.ts),
                attribution: entry.attribution,
                hook_outcome,
                outcome_source: OUTCOME_SOURCE_HOOK,
                exit_code,
                exit_source: exit_code.map(|_| agent_witness_core::codex_rollout::SOURCE_LABEL),
                followed_by_edit,
                status: status_value,
                reason,
            };
            for id in matched {
                runs.entry(id.clone()).or_default().push(run.clone());
            }
        }
    }
    for list in runs.values_mut() {
        list.sort_by(|a, b| {
            (a.ts, &a.session_ref, &a.call_ref).cmp(&(b.ts, &b.session_ref, &b.call_ref))
        });
    }
    unmatched.sort_by(|a, b| {
        (a.ts, &a.session_ref, &a.call_ref).cmp(&(b.ts, &b.session_ref, &b.call_ref))
    });
    (runs, unmatched)
}

fn command_of(event: &AgentEvent) -> Option<&str> {
    event
        .payload
        .get(FIELD_TOOL_INPUT)
        .and_then(|input| input.get(FIELD_COMMAND))
        .and_then(Value::as_str)
}

/// Status of an observed run. Never `matching`: no revision was recorded.
pub fn observed_status(followed_by_edit: bool) -> (EvidenceStatus, &'static str) {
    if followed_by_edit {
        (EvidenceStatus::StaleRevision, "recorded_edit_after_run")
    } else {
        (EvidenceStatus::Unknown, "revision_not_recorded")
    }
}

// ---------------------------------------------------------------------------
// Attestations and statuses
// ---------------------------------------------------------------------------

fn read_attestations(
    store: &SessionStore,
    files: &[AttestationFile],
) -> Result<(AttestationSection, Vec<(usize, Attestation)>)> {
    let mut summaries = Vec::new();
    let mut entries = Vec::new();
    let mut parsed = Vec::new();
    for file in files {
        let (records, rejected) = parse_attestation_file(file);
        summaries.push(AttestationFileSummary {
            file: file.label.clone(),
            sha256: digest_label(&file.bytes),
            records: records.len(),
            rejected,
        });
        for record in records {
            let index = entries.len();
            let evidence_refs = cite(store, &record.record.evidence_refs.join("\n"))?;
            parsed.push((index, record.record.clone()));
            entries.push(AttestationEntry {
                index,
                file: record.file,
                line: record.line,
                record: record.record,
                evidence_refs,
            });
        }
    }
    Ok((
        AttestationSection {
            files: summaries,
            records: entries,
        },
        parsed,
    ))
}

/// Check every citation in `text` with the #79 checker.
fn cite(store: &SessionStore, text: &str) -> Result<Vec<CitedRef>> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    Ok(citations::check(store, "evidence", text)?
        .citations
        .into_iter()
        .map(|c| CitedRef {
            citation: c.citation,
            status: c.status.label(),
            reason: c.reason,
        })
        .collect())
}

/// Compare an attestation's revision with the bundle's and its result.
pub fn attested_status(
    result: AttestedResult,
    rev: &AttestedRevision,
    bundle: &Revision,
) -> (EvidenceStatus, &'static str) {
    if !bundle.is_observed() {
        return (EvidenceStatus::Unknown, "bundle_revision_unavailable");
    }
    let pairs = [
        (&rev.git_commit, &bundle.head),
        (&rev.git_tree, &bundle.head_tree),
        (&rev.worktree_digest, &bundle.worktree_digest),
    ];
    if pairs
        .iter()
        .any(|(att, ours)| att.is_some() && att.as_deref() != ours.as_deref())
    {
        return (EvidenceStatus::StaleRevision, "revision_differs");
    }
    if bundle.dirty != Some(false) && rev.worktree_digest.is_none() {
        return (EvidenceStatus::StaleRevision, "worktree_dirty");
    }
    match result {
        AttestedResult::Passed => (EvidenceStatus::Matching, "attested_pass_at_revision"),
        AttestedResult::Failed | AttestedResult::Error => {
            (EvidenceStatus::Mismatch, "attested_failure_at_revision")
        }
        AttestedResult::Skipped => (EvidenceStatus::Unknown, "attested_skipped"),
    }
}

/// Reasons that mean the attestation's revision equals the bundle's.
const BOUND_REASONS: &[&str] = &[
    "attested_pass_at_revision",
    "attested_failure_at_revision",
    "attested_skipped",
];

/// Combine a check's evidence items (ADR-0012 §4).
pub fn check_status(
    observed: &[ObservedRun],
    attested: &[AttestedItem],
) -> (EvidenceStatus, &'static str) {
    let bound: Vec<&AttestedItem> = attested
        .iter()
        .filter(|a| BOUND_REASONS.contains(&a.reason))
        .collect();
    let fails = bound.iter().any(|a| a.status == EvidenceStatus::Mismatch);
    let passes = bound.iter().any(|a| a.status == EvidenceStatus::Matching);
    match (fails, passes) {
        (true, true) => {
            return (
                EvidenceStatus::Mismatch,
                "attestations_disagree_at_revision",
            )
        }
        (true, false) => return (EvidenceStatus::Mismatch, "attested_failure_at_revision"),
        (false, true) => return (EvidenceStatus::Matching, "attested_pass_at_revision"),
        (false, false) if !bound.is_empty() => {
            return (EvidenceStatus::Unknown, "attested_skipped")
        }
        _ => {}
    }
    let statuses = observed
        .iter()
        .map(|o| o.status)
        .chain(attested.iter().map(|a| a.status));
    let (mut unknown, mut stale) = (false, false);
    for status in statuses {
        unknown |= status == EvidenceStatus::Unknown;
        stale |= status == EvidenceStatus::StaleRevision;
    }
    if unknown {
        (EvidenceStatus::Unknown, "unbound_evidence_only")
    } else if stale {
        (
            EvidenceStatus::StaleRevision,
            "evidence_for_other_revision_only",
        )
    } else {
        (EvidenceStatus::Missing, "no_evidence")
    }
}

/// A criterion: `mismatch`, else `missing`, `unknown`, `stale_revision`, and
/// `matching` only when every check is.
pub fn criterion_status(checks: &[EvidenceStatus]) -> EvidenceStatus {
    for status in [
        EvidenceStatus::Mismatch,
        EvidenceStatus::Missing,
        EvidenceStatus::Unknown,
        EvidenceStatus::StaleRevision,
    ] {
        if checks.contains(&status) {
            return status;
        }
    }
    if checks.is_empty() {
        EvidenceStatus::Missing
    } else {
        EvidenceStatus::Matching
    }
}

fn assemble_checks(
    declared: &[(String, Option<String>)],
    mut runs: BTreeMap<String, Vec<ObservedRun>>,
    attestations: &[(usize, Attestation)],
    revision: &Revision,
) -> Vec<CheckEvidence> {
    let declared_ids: BTreeSet<&str> = declared.iter().map(|(id, _)| id.as_str()).collect();
    let attested_only: BTreeSet<&str> = attestations
        .iter()
        .map(|(_, a)| a.check_id.as_str())
        .filter(|id| !declared_ids.contains(id))
        .collect();
    let order: Vec<(String, Option<&String>, bool)> = declared
        .iter()
        .map(|(id, command)| (id.clone(), command.as_ref(), true))
        .chain(attested_only.iter().map(|id| (id.to_string(), None, false)))
        .collect();
    order
        .into_iter()
        .map(|(id, command, is_declared)| {
            let observed = runs.remove(&id).unwrap_or_default();
            let attested: Vec<AttestedItem> = attestations
                .iter()
                .filter(|(_, a)| a.check_id == id)
                .map(|(index, a)| {
                    let (status, reason) = attested_status(a.result, &a.revision, revision);
                    AttestedItem {
                        attestation: *index,
                        source: a.source.clone(),
                        result: a.result,
                        revision: a.revision.clone(),
                        ts: a.ts.clone(),
                        status,
                        reason,
                    }
                })
                .collect();
            let (status, reason) = check_status(&observed, &attested);
            CheckEvidence {
                check_id: id,
                declared: is_declared,
                command_sha256: command.map(|c| digest_label(c.trim().as_bytes())),
                status,
                reason,
                observed,
                attested,
            }
        })
        .collect()
}

fn criteria_section(criteria: &Criteria, checks: &[CheckEvidence]) -> CriteriaSection {
    let by_id: BTreeMap<&str, EvidenceStatus> = checks
        .iter()
        .map(|c| (c.check_id.as_str(), c.status))
        .collect();
    CriteriaSection {
        source: "declared_file",
        file_sha256: criteria.file_sha256.clone(),
        items: criteria
            .criteria
            .iter()
            .map(|c| {
                let statuses: Vec<EvidenceStatus> = c
                    .checks
                    .iter()
                    .map(|id| {
                        by_id
                            .get(id.as_str())
                            .copied()
                            .unwrap_or(EvidenceStatus::Missing)
                    })
                    .collect();
                CriterionEvidence {
                    id: c.id.clone(),
                    checks: c.checks.clone(),
                    status: criterion_status(&statuses),
                }
            })
            .collect(),
    }
}

// ---------------------------------------------------------------------------
// Claims, artifacts, references, unobserved
// ---------------------------------------------------------------------------

/// The last root `Stop` with a non-empty message (ADR-0005; a worker never
/// speaks for the session).
fn final_stop(events: &[AgentEvent]) -> Option<(&AgentEvent, &str)> {
    events
        .iter()
        .rev()
        .filter(|e| e.kind == EventKind::Stop && e.payload.get(FIELD_AGENT_ID).is_none())
        .find_map(|e| {
            e.payload
                .get(FIELD_LAST_MESSAGE)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(|s| (e, s))
        })
}

/// The final message of a `Stop` event, for the verifier.
pub fn final_message_of(event: &AgentEvent) -> Option<&str> {
    event
        .payload
        .get(FIELD_LAST_MESSAGE)
        .and_then(Value::as_str)
}

fn claim_evidence(
    store: &SessionStore,
    session: &SelectedSession,
    full: bool,
) -> Result<Option<ClaimEvidence>> {
    let Some((event, text)) = final_stop(&session.read.events) else {
        return Ok(None);
    };
    Ok(Some(ClaimEvidence {
        session_ref: session_ref(&session.id),
        claim_ref: event_ref(&session.id, event.raw_event_ref.as_deref()),
        ts: event.ts,
        kind: "final_message",
        attribution: event.attribution,
        text_sha256: digest_label(text.as_bytes()),
        text: full.then(|| text.to_string()),
        citations: cite(store, text)?,
    }))
}

fn artifacts(options: &BuildOptions) -> Vec<ArtifactEvidence> {
    let mut seen = BTreeSet::new();
    let declared = options
        .artifacts
        .iter()
        .map(|p| (p.clone(), ArtifactSource::Flag))
        .chain(
            options
                .criteria
                .iter()
                .flat_map(|c| c.artifacts.iter())
                .map(|p| (p.clone(), ArtifactSource::CriteriaFile)),
        );
    let mut out = Vec::new();
    for (path, source) in declared {
        if !seen.insert(path.clone()) {
            continue;
        }
        let (status, size, sha256) = match &options.artifact_root {
            Some(root) => hash_artifact(root, &path),
            None => ("no_repository", None, None),
        };
        out.push(ArtifactEvidence {
            path,
            source: source.label(),
            status,
            size,
            sha256,
        });
    }
    out
}

/// Hash `root/path` without following a symlink or leaving `root`. Every
/// component below `root` is checked with `symlink_metadata`, so a symlinked
/// directory part refuses the path as well as a symlinked file (`symlink`).
/// `root` itself is the user's choice and is not walked.
pub fn hash_artifact(root: &Path, path: &str) -> (&'static str, Option<u64>, Option<String>) {
    let parts: Vec<&str> = path.split('/').collect();
    let mut full = root.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        full.push(part);
        let meta = match std::fs::symlink_metadata(&full) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ("missing", None, None),
            Err(_) => return ("unreadable", None, None),
        };
        if meta.file_type().is_symlink() {
            return ("symlink", None, None);
        }
        let last = index + 1 == parts.len();
        if !last && !meta.is_dir() {
            return ("missing", None, None);
        }
        if last && !meta.is_file() {
            return ("not_a_file", None, None);
        }
    }
    // Defence in depth: the resolved file must still be under the resolved root.
    let inside = match (std::fs::canonicalize(&full), std::fs::canonicalize(root)) {
        (Ok(file), Ok(root)) => file.starts_with(root),
        _ => false,
    };
    if !inside {
        return ("outside_repository", None, None);
    }
    match revision::file_sha256_and_size(&full) {
        Ok((hex, size)) => (
            "present",
            Some(size),
            Some(format!("{}:{hex}", chain::ALGORITHM)),
        ),
        Err(_) => ("unreadable", None, None),
    }
}

fn references(
    store: &SessionStore,
    sessions: &[SessionEvidence],
    checks: &[CheckEvidence],
    unmatched: &[UnmatchedRun],
    claims: &[ClaimEvidence],
    attestations: &AttestationSection,
) -> Result<Vec<ReferenceEntry>> {
    let mut wanted: BTreeSet<(&'static str, String)> = BTreeSet::new();
    let mut subject = |r: &Option<String>| {
        if let Some(r) = r {
            wanted.insert(("subject", r.clone()));
        }
    };
    sessions.iter().for_each(|s| subject(&s.session_ref));
    for run in checks.iter().flat_map(|c| &c.observed) {
        subject(&run.call_ref);
        subject(&run.result_ref);
        subject(&run.followed_by_edit);
    }
    unmatched.iter().for_each(|u| subject(&u.call_ref));
    claims.iter().for_each(|c| subject(&c.claim_ref));
    for claim in claims {
        for cited in &claim.citations {
            wanted.insert(("cited_by_claim", cited.citation.clone()));
        }
    }
    for entry in &attestations.records {
        for cited in &entry.evidence_refs {
            wanted.insert(("cited_by_attestation", cited.citation.clone()));
        }
    }
    let statuses = recheck(store, wanted.iter().map(|(_, r)| r.as_str()))?;
    Ok(wanted
        .into_iter()
        .map(|(role, reference)| {
            let (status, reason) = statuses
                .get(&reference)
                .copied()
                .unwrap_or(("malformed", Some("not_scanned")));
            ReferenceEntry {
                role,
                reference,
                status,
                reason,
            }
        })
        .collect())
}

/// Status of each reference, by citation text (#79 checker).
pub fn recheck<'a>(
    store: &SessionStore,
    refs: impl Iterator<Item = &'a str>,
) -> Result<BTreeMap<String, (&'static str, Option<&'static str>)>> {
    let text: Vec<&str> = refs.collect();
    if text.is_empty() {
        return Ok(BTreeMap::new());
    }
    Ok(citations::check(store, "evidence", &text.join("\n"))?
        .citations
        .into_iter()
        .map(|c| (c.citation, (c.status.label(), c.reason)))
        .collect())
}

fn unobserved(
    selection: &Selection,
    options: &BuildOptions,
    sessions: &[SessionEvidence],
) -> Vec<Unobserved> {
    let mut out = vec![
        Unobserved {
            code: "revision_not_recorded_per_event",
            detail: "No recorded event carries the repository revision, so an observed run is \
                     never matching and its exit code is never a pass.",
            count: None,
        },
        Unobserved {
            code: "edits_outside_recorded_tools",
            detail: "Edits made by commands or scripts are not seen; a run with no recorded \
                     edit after it may still be stale.",
            count: None,
        },
        Unobserved {
            code: "command_output_not_recorded",
            detail: "Command output and test results are not read; outcomes come from hooks, \
                     the Codex rollout or attestations only.",
            count: None,
        },
        Unobserved {
            code: "attestation_identity_unauthenticated",
            detail: "An attestation's source kind and id are declared by whoever wrote it.",
            count: None,
        },
    ];
    let mut push = |cond: bool, code, detail, count| {
        if cond {
            out.push(Unobserved {
                code,
                detail,
                count,
            });
        }
    };
    push(
        options.criteria.is_none(),
        "criteria_not_declared",
        "No criteria file: no check is declared, so recorded commands match no check.",
        None,
    );
    push(
        options.attestation_files.is_empty(),
        "no_attestations",
        "No attestation file was given; no evidence is bound to a revision.",
        None,
    );
    push(
        !options.revision.is_observed(),
        "revision_unavailable",
        "The working tree could not be read; no attestation can match.",
        None,
    );
    let minimal: usize = sessions.iter().map(|s| s.minimal_capture_events).sum();
    push(
        minimal > 0,
        "minimal_capture_events",
        "Events recorded under the minimal profile carry no command or final message.",
        Some(minimal),
    );
    let skipped: usize = sessions.iter().map(|s| s.skipped_lines).sum();
    push(
        skipped > 0,
        "unreadable_event_lines",
        "Unreadable event lines were skipped; evidence on them is not seen.",
        Some(skipped),
    );
    if let Subject::Task {
        skipped_sessions, ..
    } = selection.subject
    {
        push(
            skipped_sessions > 0,
            "unreadable_sessions",
            "Sessions that could not be read; whether they belong to the task is unknown.",
            Some(skipped_sessions),
        );
    }
    let conflicting = sessions
        .iter()
        .filter(|s| s.context_status == ContextStatus::Conflicting)
        .count();
    push(
        conflicting > 0,
        "conflicting_task_context",
        "Sessions whose declarations disagree; they are included under every task they name.",
        Some(conflicting),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const C1: &str = "1111111111111111111111111111111111111111";
    const C2: &str = "2222222222222222222222222222222222222222";
    const T2: &str = "3333333333333333333333333333333333333333";

    fn digest(c: char) -> String {
        format!("sha256:{}", c.to_string().repeat(64))
    }

    fn revision(dirty: bool) -> Revision {
        Revision {
            head: Some(C2.into()),
            head_tree: Some(T2.into()),
            dirty: Some(dirty),
            worktree_digest: Some(digest('a')),
            status: revision::RevisionStatus::Observed,
            reason: None,
            ..Revision::unavailable(RevisionBasis::RepoFlag, "")
        }
    }

    fn rev(commit: Option<&str>, tree: Option<&str>, wt: Option<String>) -> AttestedRevision {
        AttestedRevision {
            git_commit: commit.map(str::to_owned),
            git_tree: tree.map(str::to_owned),
            worktree_digest: wt,
        }
    }

    #[test]
    fn an_attestation_matches_only_when_every_revision_field_equals_the_bundles() {
        let clean = revision(false);
        let passed = AttestedResult::Passed;
        let s = |r: &AttestedRevision, b: &Revision| attested_status(passed, r, b);
        assert_eq!(
            s(&rev(Some(C2), None, None), &clean).0,
            EvidenceStatus::Matching
        );
        assert_eq!(
            s(&rev(None, Some(T2), None), &clean).0,
            EvidenceStatus::Matching
        );
        assert_eq!(
            s(&rev(None, None, Some(digest('a'))), &clean).0,
            EvidenceStatus::Matching
        );
        assert_eq!(
            s(&rev(Some(C1), None, None), &clean),
            (EvidenceStatus::StaleRevision, "revision_differs")
        );
        assert_eq!(
            s(&rev(Some(C2), None, Some(digest('b'))), &clean),
            (EvidenceStatus::StaleRevision, "revision_differs")
        );
        let dirty = revision(true);
        assert_eq!(
            s(&rev(Some(C2), Some(T2), None), &dirty),
            (EvidenceStatus::StaleRevision, "worktree_dirty")
        );
        assert_eq!(
            s(&rev(None, None, Some(digest('a'))), &dirty).0,
            EvidenceStatus::Matching
        );
        let unavailable = Revision::unavailable(RevisionBasis::None, "not_a_git_repository");
        assert_eq!(
            s(&rev(Some(C2), None, None), &unavailable),
            (EvidenceStatus::Unknown, "bundle_revision_unavailable")
        );
    }

    #[test]
    fn attested_results_map_to_statuses_without_inferring_a_pass() {
        let clean = revision(false);
        let r = rev(Some(C2), None, None);
        assert_eq!(
            attested_status(AttestedResult::Failed, &r, &clean).0,
            EvidenceStatus::Mismatch
        );
        assert_eq!(
            attested_status(AttestedResult::Error, &r, &clean).0,
            EvidenceStatus::Mismatch
        );
        assert_eq!(
            attested_status(AttestedResult::Skipped, &r, &clean),
            (EvidenceStatus::Unknown, "attested_skipped")
        );
    }

    #[test]
    fn an_observed_run_is_never_matching() {
        assert_eq!(observed_status(false).0, EvidenceStatus::Unknown);
        assert_eq!(observed_status(true).0, EvidenceStatus::StaleRevision);
    }

    fn item(status: EvidenceStatus, reason: &'static str) -> AttestedItem {
        AttestedItem {
            attestation: 0,
            source: AttestationSource {
                kind: input::SourceKind::Ci,
                id: "ci".into(),
            },
            result: AttestedResult::Passed,
            revision: AttestedRevision::default(),
            ts: String::new(),
            status,
            reason,
        }
    }

    fn run(status: EvidenceStatus) -> ObservedRun {
        ObservedRun {
            session_ref: None,
            call_ref: None,
            result_ref: None,
            ts: 0,
            result_ts: None,
            attribution: Attribution::Direct,
            hook_outcome: "ok",
            outcome_source: OUTCOME_SOURCE_HOOK,
            exit_code: Some(0),
            exit_source: Some("codex_rollout"),
            followed_by_edit: None,
            status,
            reason: "",
        }
    }

    #[test]
    fn check_status_lets_bound_attestations_decide_then_unknown_then_stale() {
        use EvidenceStatus::*;
        let pass = item(Matching, "attested_pass_at_revision");
        let fail = item(Mismatch, "attested_failure_at_revision");
        let stale = item(StaleRevision, "revision_differs");
        assert_eq!(check_status(&[], std::slice::from_ref(&pass)).0, Matching);
        assert_eq!(
            check_status(&[], &[pass.clone(), fail.clone()]),
            (Mismatch, "attestations_disagree_at_revision")
        );
        assert_eq!(check_status(&[run(StaleRevision)], &[fail]).0, Mismatch);
        assert_eq!(
            check_status(&[run(Unknown)], std::slice::from_ref(&stale)),
            (Unknown, "unbound_evidence_only")
        );
        assert_eq!(
            check_status(&[run(StaleRevision)], &[stale]),
            (StaleRevision, "evidence_for_other_revision_only")
        );
        assert_eq!(check_status(&[], &[]), (Missing, "no_evidence"));
        // An observed exit code of 0 alone never yields matching.
        assert_eq!(check_status(&[run(Unknown)], &[]).0, Unknown);
    }

    #[test]
    fn a_criterion_is_matching_only_when_every_check_is() {
        use EvidenceStatus::*;
        assert_eq!(criterion_status(&[Matching, Matching]), Matching);
        assert_eq!(criterion_status(&[Matching, StaleRevision]), StaleRevision);
        assert_eq!(criterion_status(&[Unknown, StaleRevision]), Unknown);
        assert_eq!(criterion_status(&[Unknown, Missing]), Missing);
        assert_eq!(criterion_status(&[Missing, Mismatch]), Mismatch);
        assert_eq!(criterion_status(&[]), Missing);
    }

    #[test]
    fn targets_parse_task_prefix_or_session_selector() {
        assert_eq!(parse_target("task:t-1"), Ok(Target::Task("t-1".into())));
        assert!(parse_target("task:a/b").is_err());
        assert_eq!(parse_target("@last"), Ok(Target::Session("@last".into())));
    }

    #[test]
    fn artifacts_never_follow_symlinks_or_leave_the_root() {
        let root = tempfile::TempDir::new().unwrap();
        std::fs::write(root.path().join("r.txt"), "report").unwrap();
        let (status, size, digest) = hash_artifact(root.path(), "r.txt");
        assert_eq!((status, size), ("present", Some(6)));
        assert!(digest.unwrap().starts_with("sha256:"));
        assert_eq!(hash_artifact(root.path(), "nope.txt").0, "missing");
        #[cfg(unix)]
        {
            let outside = tempfile::TempDir::new().unwrap();
            std::fs::write(outside.path().join("secret"), "x").unwrap();
            std::os::unix::fs::symlink(outside.path().join("secret"), root.path().join("link"))
                .unwrap();
            assert_eq!(hash_artifact(root.path(), "link").0, "symlink");
            std::os::unix::fs::symlink(outside.path(), root.path().join("dir")).unwrap();
            assert_eq!(hash_artifact(root.path(), "dir/secret").0, "symlink");
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_intermediate_directory_symlink_inside_the_root_is_refused() {
        let root = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(root.path().join("real/sub")).unwrap();
        std::fs::write(root.path().join("real/sub/r.txt"), "report").unwrap();
        // Points inside the root, so a containment check alone would accept it.
        std::os::unix::fs::symlink(root.path().join("real"), root.path().join("alias")).unwrap();
        assert_eq!(hash_artifact(root.path(), "real/sub/r.txt").0, "present");
        assert_eq!(
            hash_artifact(root.path(), "alias/sub/r.txt"),
            ("symlink", None, None)
        );
        std::fs::write(root.path().join("plain"), "x").unwrap();
        assert_eq!(hash_artifact(root.path(), "plain/r.txt").0, "missing");
    }
}
