//! Codex rollout adapter — a best-effort, versioned, secondary evidence source.
//!
//! Codex hooks are canonical for Codex sessions (ADR-0001): they report that a
//! tool call happened and that `PostToolUse` fired, but not the command's exit
//! status, and they carry no token usage. The rollout file named by the hook's
//! `transcript_path` records some of that structurally. Its JSONL shape is **not
//! a documented stable contract** (`session_meta.cli_version` is the only version
//! marker), so parsing lives in a versioned module ([`codex_rollout_v1`]) and the
//! adapter is opt-in (see `docs/codex-rollout.md`).
//!
//! What this module is, and is not:
//!
//! - It produces a derived, rebuildable sidecar ([`CodexRolloutEvidence`]),
//!   never hook events. Exit outcomes are stored as separate `observed` evidence
//!   keyed by call id and shown *beside* the hook result; the hook record is never
//!   rewritten and its status never upgraded.
//! - It copies **no prose**: no prompt, reasoning, assistant message, command
//!   line, or command output. Only short identifier-like tokens (call ids,
//!   response ids, turn ids, model slugs, the CLI version, abort reasons) and
//!   integers are kept, and every such token is length/charset checked
//!   ([`is_token`]) so a format change cannot smuggle text into the store.
//! - Every line is accounted for ([`RolloutStats`]); unknown shapes are skipped
//!   and counted, never guessed at.
//! - It is pure: no I/O, no clock. The CLI bridge reads the file (incrementally,
//!   via [`RolloutCursor`]) and hands complete lines to [`apply_chunk`].

mod codex_rollout_v1;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::event::{Attribution, SCHEMA_VERSION};
use crate::transcript::{ModelUsage, SessionUsage, UsageSourceStatus};

/// Name of the line-shape parser in force, recorded on every sidecar.
pub const ADAPTER_NAME: &str = "codex_rollout_v1";
/// Version of the rollout parsing contract implemented here. Bump (and add a
/// `codex_rollout_v2` module) when the recognized line shapes change.
pub const ADAPTER_VERSION: u32 = 1;
/// Version of the [`CodexRolloutEvidence`] sidecar layout. A sidecar with any
/// other version is discarded and rebuilt from the rollout file.
pub const EVIDENCE_VERSION: u32 = 1;
/// `source` recorded on the sidecar and on the usage record it derives.
pub const SOURCE_LABEL: &str = "codex_rollout";
/// Token-category semantics recorded on Codex-derived usage: OpenAI Responses
/// API counters, where `input_tokens` includes cached input and `output_tokens`
/// includes reasoning output. Never mapped onto Anthropic cache categories.
pub const TOKEN_SEMANTICS: &str = "openai_responses";
/// Where the recognized field names come from, and how far they are verified.
/// Kept on the sidecar so a reader never mistakes this for a validated contract.
pub const FORMAT_BASIS: &str = "field names read from openai/codex source at tag \
rust-v0.177.3 (commit 58a34cd, 2026-12-11) plus rust-v0.107.0 rollout policy; \
tested only against synthetic fixtures, not validated against a live rollout (#97)";

/// Longest identifier-like value copied from a rollout line. Anything longer is
/// treated as malformed rather than stored (it may be prose in a changed format).
pub const MAX_TOKEN_LEN: usize = 128;

/// Whether a string is a short, single-line, printable token that is safe to
/// copy into the store (ids, model slugs, versions, enum-like reasons). This is
/// the structural guarantee that rollout prose never reaches the sidecar.
pub fn is_token(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_TOKEN_LEN && s.chars().all(|c| c.is_ascii_graphic())
}

/// A command's terminal status as the rollout recorded it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeStatus {
    /// `completed` — the command ran to completion (any exit code).
    Completed,
    /// `failed` — the command failed (e.g. non-zero exit or spawn failure).
    Failed,
    /// `declined` — the command was not run (approval declined). No exit code.
    Declined,
    /// The shape carried an exit code but no status field.
    Unreported,
}

impl OutcomeStatus {
    /// Wire label, as recorded in the rollout.
    pub fn label(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Declined => "declined",
            Self::Unreported => "unreported",
        }
    }
}

/// One command outcome observed in the rollout, keyed by call id in
/// [`CodexRolloutEvidence::outcomes`]. Always `observed` evidence (ADR-0002).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandOutcome {
    /// Terminal status recorded by the rollout.
    pub status: OutcomeStatus,
    /// Integer exit code, only when the shape carried one structurally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// The rollout shape that produced it, e.g. `event_msg.item_completed.CommandExecution`.
    pub shape: String,
    /// Set when a later record for the same call id disagreed. A conflicting
    /// outcome never shows an exit code.
    #[serde(default)]
    pub conflicting: bool,
}

impl CommandOutcome {
    /// The exit code that may be displayed beside the hook result: present,
    /// not conflicting, and from a status for which an exit code is meaningful.
    pub fn displayable_exit(&self) -> Option<i32> {
        if self.conflicting || self.status == OutcomeStatus::Declined {
            return None;
        }
        self.exit_code
    }
}

/// A turn the rollout recorded as aborted (`event_msg.turn_aborted`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnInterrupt {
    /// The aborted turn, when recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    /// The recorded reason token (`interrupted`, `replaced`, `review_ended`, ...).
    pub reason: String,
}

/// Codex token counters, in OpenAI Responses semantics ([`TOKEN_SEMANTICS`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexTokens {
    /// `input_tokens` (includes cached input).
    pub input_tokens: u64,
    /// `cached_input_tokens` (a subset of `input_tokens`).
    pub cached_input_tokens: u64,
    /// `cache_write_input_tokens` (0 when the record omits it).
    pub cache_write_input_tokens: u64,
    /// `output_tokens` (includes reasoning output).
    pub output_tokens: u64,
    /// `reasoning_output_tokens` (a subset of `output_tokens`).
    pub reasoning_output_tokens: u64,
    /// `total_tokens` as reported (never recomputed).
    pub total_tokens: u64,
}

impl CodexTokens {
    fn saturating_add(&mut self, other: &CodexTokens) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.cached_input_tokens = self
            .cached_input_tokens
            .saturating_add(other.cached_input_tokens);
        self.cache_write_input_tokens = self
            .cache_write_input_tokens
            .saturating_add(other.cache_write_input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.reasoning_output_tokens = self
            .reasoning_output_tokens
            .saturating_add(other.reasoning_output_tokens);
        self.total_tokens = self.total_tokens.saturating_add(other.total_tokens);
    }
}

/// Per-model totals summed from `token_usage_record` lines.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexModelTokens {
    /// Unique responses (deduped by `response_id`) counted for this model.
    pub responses: usize,
    /// Summed counters.
    pub tokens: CodexTokens,
}

/// Usage accumulated across (incremental) reads. Persisted so a later read can
/// continue without re-reading the whole file and without double counting.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexUsageAccumulator {
    /// `response_id`s already counted (stable ids; dedup across reads).
    pub seen_response_ids: BTreeSet<String>,
    /// Totals per `token_usage_record.model`, sorted by model.
    pub per_model: BTreeMap<String, CodexModelTokens>,
    /// Unique records that contributed usage.
    pub records_counted: usize,
    /// Unique records whose usage or model was absent or malformed.
    pub records_missing_usage: usize,
    /// Records with no usable `response_id` (never summed: cannot dedup).
    pub records_missing_response_id: usize,
    /// Records dropped because their `response_id` was already counted.
    pub duplicate_records_deduped: usize,
    /// `event_msg.token_count` lines seen.
    pub token_count_events: usize,
    /// The last `token_count.info.total_token_usage` seen: the thread's
    /// cumulative counters as Codex reported them. Not attributed to a model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_thread_total: Option<CodexTokens>,
}

/// Honest per-line accounting across all reads. The invariant
/// `total_lines == extracted + ignored_known + skipped_unrecognized +
/// skipped_unparseable + malformed` always holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RolloutStats {
    /// Non-blank lines processed.
    pub total_lines: usize,
    /// Lines that contributed evidence (metadata, outcome, usage, interrupt,
    /// or a counted text-only tool output).
    pub extracted: usize,
    /// Documented shapes this version deliberately does not extract (messages,
    /// reasoning, function calls, ...). Counted so coverage stays visible.
    pub ignored_known: usize,
    /// Valid JSON with a shape this version does not know. A rising count is the
    /// format-drift signal.
    pub skipped_unrecognized: usize,
    /// Lines that were not valid JSON.
    pub skipped_unparseable: usize,
    /// A recognized shape missing a required field, or with a non-token value.
    pub malformed: usize,
}

/// Where the last read stopped, so the next read only parses new lines.
///
/// The rollout path itself is not stored (only its FNV-1a hash); the hook's raw
/// record already holds it. A cursor is trusted only while the path hash, the
/// representation and the hash of the bytes just before `offset` still match;
/// otherwise the bridge discards the sidecar and re-reads from the start.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RolloutCursor {
    /// FNV-1a 64 of the rollout path string the cursor applies to.
    pub path_fnv1a: u64,
    /// Whether the bytes were read from a `.jsonl.zst` representation.
    pub compressed: bool,
    /// Byte offset (in the decompressed stream) just past the last complete line.
    pub offset: u64,
    /// FNV-1a 64 of up to [`CURSOR_TAIL_BYTES`] bytes ending at `offset`.
    pub tail_fnv1a: u64,
    /// Reads that parsed the file from the start.
    pub full_reads: u64,
    /// Reads that resumed from the stored offset.
    pub incremental_reads: u64,
}

/// Bytes hashed before the cursor offset to detect a rewritten/truncated file.
pub const CURSOR_TAIL_BYTES: u64 = 4_096;

/// Reason recorded when a read was refused because it would load more than the
/// bridge's byte cap into memory.
pub const SKIP_REASON_OVER_BYTE_CAP: &str = "over_byte_cap";

/// Why the most recent read of the rollout was skipped without parsing. Cleared
/// by the next read that parses. The evidence fields beside it are exactly what
/// earlier reads produced; nothing from the skipped bytes is in them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RolloutReadSkip {
    /// Reason token, e.g. [`SKIP_REASON_OVER_BYTE_CAP`].
    pub reason: String,
    /// The byte cap in force for that read.
    pub limit_bytes: u64,
    /// Bytes the read would have loaded, when known before reading (plain
    /// files). Absent for a compressed file, whose output size is only known
    /// by decompressing past the cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub would_read_bytes: Option<u64>,
    /// Whether the skipped representation was `.jsonl.zst`.
    pub compressed: bool,
}

/// The per-session Codex rollout sidecar (`codex_rollout.json`). Derived and
/// rebuildable from the rollout file; never authoritative over hook records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexRolloutEvidence {
    /// Sidecar layout version ([`EVIDENCE_VERSION`]).
    pub v: u32,
    /// Session id (the hook's `session_id`).
    pub session: String,
    /// Always [`SOURCE_LABEL`].
    pub source: String,
    /// Always [`ADAPTER_NAME`].
    pub adapter: String,
    /// Always [`ADAPTER_VERSION`] for sidecars written by this build.
    pub adapter_version: u32,
    /// Always [`Attribution::Observed`] (ADR-0002).
    pub attribution: Attribution,
    /// See [`FORMAT_BASIS`].
    pub format_basis: String,
    /// `session_meta.cli_version` values, first-seen order, deduped.
    pub cli_versions: Vec<String>,
    /// `session_meta.history_mode` values (`legacy` / `paginated`), deduped.
    pub history_modes: Vec<String>,
    /// `turn_context.model` values, first-seen order, deduped.
    pub models: Vec<String>,
    /// Structured command outcomes keyed by call id.
    pub outcomes: BTreeMap<String, CommandOutcome>,
    /// Repeated identical outcome records for an already-known call id.
    pub duplicate_outcomes: usize,
    /// Text-only tool outputs (`response_item.function_call_output` and
    /// `custom_tool_call_output`): the call completed per the rollout, but no
    /// exit code is recorded structurally, so the exit stays unknown. The text is
    /// not parsed and not stored.
    pub unstructured_outputs: usize,
    /// Aborted turns, deduped by (turn id, reason).
    pub interrupts: Vec<TurnInterrupt>,
    /// Token usage accumulated across reads.
    pub usage: CodexUsageAccumulator,
    /// Line accounting across reads.
    pub stats: RolloutStats,
    /// Incremental-read state.
    pub cursor: RolloutCursor,
    /// Set when the latest read was skipped (e.g. over the byte cap); absent
    /// after a read that parsed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_skipped: Option<RolloutReadSkip>,
}

impl CodexRolloutEvidence {
    /// An empty sidecar for `session`.
    pub fn new(session: &str) -> Self {
        Self {
            v: EVIDENCE_VERSION,
            session: session.to_string(),
            source: SOURCE_LABEL.to_string(),
            adapter: ADAPTER_NAME.to_string(),
            adapter_version: ADAPTER_VERSION,
            attribution: Attribution::Observed,
            format_basis: FORMAT_BASIS.to_string(),
            cli_versions: Vec::new(),
            history_modes: Vec::new(),
            models: Vec::new(),
            outcomes: BTreeMap::new(),
            duplicate_outcomes: 0,
            unstructured_outputs: 0,
            interrupts: Vec::new(),
            usage: CodexUsageAccumulator::default(),
            stats: RolloutStats::default(),
            cursor: RolloutCursor::default(),
            read_skipped: None,
        }
    }

    /// Whether a stored sidecar was written by this adapter contract and can be
    /// continued incrementally. Anything else is rebuilt from the file.
    pub fn is_current(&self) -> bool {
        self.v == EVIDENCE_VERSION
            && self.adapter == ADAPTER_NAME
            && self.adapter_version == ADAPTER_VERSION
    }

    /// The first recorded CLI version, if any.
    pub fn cli_version(&self) -> Option<&str> {
        self.cli_versions.first().map(String::as_str)
    }

    /// Derive the `usage.json` record.
    ///
    /// Per-model rows come only from `token_usage_record` lines (each carries a
    /// model and a stable `response_id`). A rollout with only `token_count`
    /// events reports `no_usage_parsed` per-model usage and keeps the thread's
    /// cumulative counters in `thread_total`, unattributed — assigning them to a
    /// model would be inference.
    pub fn to_session_usage(&self) -> SessionUsage {
        let per_model: Vec<ModelUsage> = self
            .usage
            .per_model
            .iter()
            .map(|(model, totals)| ModelUsage {
                model: model.clone(),
                messages: totals.responses,
                input_tokens: totals.tokens.input_tokens,
                output_tokens: totals.tokens.output_tokens,
                // Anthropic cache categories do not apply to OpenAI counters;
                // the Codex categories are carried in their own fields below.
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                cached_input_tokens: Some(totals.tokens.cached_input_tokens),
                cache_write_input_tokens: Some(totals.tokens.cache_write_input_tokens),
                reasoning_output_tokens: Some(totals.tokens.reasoning_output_tokens),
                total_tokens: Some(totals.tokens.total_tokens),
            })
            .collect();
        let source_status = if self.usage.records_counted > 0 {
            UsageSourceStatus::Ok
        } else {
            UsageSourceStatus::NoUsageParsed
        };
        SessionUsage {
            v: SCHEMA_VERSION,
            session: self.session.clone(),
            source: SOURCE_LABEL.to_string(),
            source_status,
            attribution: Attribution::Observed,
            adapter_version: ADAPTER_VERSION,
            messages_counted: self.usage.records_counted,
            messages_missing_usage: self.usage.records_missing_usage,
            assistant_lines_missing_message_id: self.usage.records_missing_response_id,
            duplicate_usage_lines_deduped: self.usage.duplicate_records_deduped,
            per_model,
            token_semantics: Some(TOKEN_SEMANTICS.to_string()),
            cli_version: self.cli_version().map(str::to_string),
            thread_total: self.usage.last_thread_total,
        }
    }
}

/// Apply a chunk of complete rollout lines to `evidence`.
///
/// Pure: no I/O, no clock. Blank lines are ignored; every other line is counted
/// in exactly one [`RolloutStats`] bucket. Call ids and response ids dedup across
/// calls, so re-applying lines that were already applied never double counts
/// usage or changes an outcome (a disagreeing record marks it `conflicting`).
pub fn apply_chunk(evidence: &mut CodexRolloutEvidence, chunk: &str) {
    for line in chunk.lines() {
        if line.trim().is_empty() {
            continue;
        }
        evidence.stats.total_lines += 1;
        apply_item(evidence, codex_rollout_v1::parse_line(line));
    }
}

fn push_unique(list: &mut Vec<String>, value: String) {
    if !list.contains(&value) {
        list.push(value);
    }
}

fn apply_item(ev: &mut CodexRolloutEvidence, item: codex_rollout_v1::Item) {
    use codex_rollout_v1::Item;
    let stats = &mut ev.stats;
    match item {
        Item::Unparseable => stats.skipped_unparseable += 1,
        Item::Unrecognized => stats.skipped_unrecognized += 1,
        Item::IgnoredKnown => stats.ignored_known += 1,
        Item::Malformed => stats.malformed += 1,
        Item::SessionMeta {
            cli_version,
            history_mode,
        } => {
            stats.extracted += 1;
            if let Some(v) = cli_version {
                push_unique(&mut ev.cli_versions, v);
            }
            if let Some(m) = history_mode {
                push_unique(&mut ev.history_modes, m);
            }
        }
        Item::TurnContext { model } => {
            stats.extracted += 1;
            push_unique(&mut ev.models, model);
        }
        Item::UsageRecord {
            response_id,
            model,
            usage,
        } => {
            stats.extracted += 1;
            apply_usage_record(&mut ev.usage, response_id, model, usage);
        }
        Item::TokenCount { total } => {
            stats.extracted += 1;
            ev.usage.token_count_events += 1;
            if total.is_some() {
                ev.usage.last_thread_total = total;
            }
        }
        Item::Outcome { call_id, outcome } => {
            stats.extracted += 1;
            match ev.outcomes.get_mut(&call_id) {
                None => {
                    ev.outcomes.insert(call_id, outcome);
                }
                Some(existing) => {
                    if existing.status == outcome.status && existing.exit_code == outcome.exit_code
                    {
                        ev.duplicate_outcomes += 1;
                    } else {
                        existing.conflicting = true;
                    }
                }
            }
        }
        Item::UnstructuredOutput => {
            stats.extracted += 1;
            ev.unstructured_outputs += 1;
        }
        Item::Interrupt(interrupt) => {
            stats.extracted += 1;
            if !ev.interrupts.contains(&interrupt) {
                ev.interrupts.push(interrupt);
            }
        }
    }
}

fn apply_usage_record(
    acc: &mut CodexUsageAccumulator,
    response_id: Option<String>,
    model: Option<String>,
    usage: Option<CodexTokens>,
) {
    let Some(response_id) = response_id else {
        acc.records_missing_response_id += 1;
        return;
    };
    if !acc.seen_response_ids.insert(response_id) {
        acc.duplicate_records_deduped += 1;
        return;
    }
    match (model, usage) {
        (Some(model), Some(usage)) => {
            acc.records_counted += 1;
            let entry = acc.per_model.entry(model).or_default();
            entry.responses += 1;
            entry.tokens.saturating_add(&usage);
        }
        _ => acc.records_missing_usage += 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const USAGE: &str = r#"{"input_tokens":100,"cached_input_tokens":40,"output_tokens":20,"reasoning_output_tokens":5,"total_tokens":120}"#;

    fn usage_record(response_id: &str, model: &str) -> String {
        format!(
            r#"{{"timestamp":"2026-12-11T00:00:00.000Z","type":"token_usage_record","payload":{{"thread_id":"t","turn_id":"turn-1","session_id":"s","root_turn_id":"turn-1","response_id":"{response_id}","model":"{model}","usage":{USAGE},"turn_token_usage":{USAGE},"thread_token_usage":{USAGE}}}}}"#
        )
    }

    fn stats_balance(stats: &RolloutStats) -> bool {
        stats.total_lines
            == stats.extracted
                + stats.ignored_known
                + stats.skipped_unrecognized
                + stats.skipped_unparseable
                + stats.malformed
    }

    #[test]
    fn token_guard_rejects_prose_and_overlong_values() {
        assert!(is_token("call_0001"));
        assert!(is_token("0.177.3"));
        assert!(!is_token(""));
        assert!(!is_token("has space"));
        assert!(!is_token("line\nbreak"));
        assert!(!is_token(&"x".repeat(MAX_TOKEN_LEN + 1)));
    }

    #[test]
    fn usage_records_dedup_by_response_id_across_chunks() {
        let mut ev = CodexRolloutEvidence::new("s");
        let line = usage_record("resp_1", "gpt-test");
        apply_chunk(&mut ev, &format!("{line}\n{line}\n"));
        // A second read that re-applies the same line must not double count.
        apply_chunk(&mut ev, &line);

        assert_eq!(ev.usage.records_counted, 1);
        assert_eq!(ev.usage.duplicate_records_deduped, 2);
        let usage = ev.to_session_usage();
        assert_eq!(usage.source_status, UsageSourceStatus::Ok);
        assert_eq!(usage.source, SOURCE_LABEL);
        assert_eq!(usage.token_semantics.as_deref(), Some(TOKEN_SEMANTICS));
        assert_eq!(usage.per_model.len(), 1);
        let m = &usage.per_model[0];
        assert_eq!(m.input_tokens, 100);
        assert_eq!(m.cached_input_tokens, Some(40));
        assert_eq!(m.reasoning_output_tokens, Some(5));
        assert_eq!(m.total_tokens, Some(120));
        // Anthropic cache categories are not filled from OpenAI counters.
        assert_eq!(m.cache_read_input_tokens, 0);
        assert!(stats_balance(&ev.stats));
    }

    #[test]
    fn token_count_only_is_unattributed_thread_total_not_per_model_usage() {
        let mut ev = CodexRolloutEvidence::new("s");
        let line = format!(
            r#"{{"timestamp":"t","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{USAGE},"last_token_usage":{USAGE},"model_context_window":1000}},"rate_limits":null}}}}"#
        );
        apply_chunk(&mut ev, &line);
        let usage = ev.to_session_usage();
        assert_eq!(usage.source_status, UsageSourceStatus::NoUsageParsed);
        assert!(usage.per_model.is_empty());
        assert_eq!(usage.thread_total.map(|t| t.total_tokens), Some(120));
    }

    #[test]
    fn disagreeing_outcomes_for_one_call_id_become_conflicting() {
        let mut ev = CodexRolloutEvidence::new("s");
        let end = |code: i32| {
            format!(
                r#"{{"timestamp":"t","type":"event_msg","payload":{{"type":"exec_command_end","call_id":"call_1","turn_id":"turn-1","exit_code":{code},"status":"completed"}}}}"#
            )
        };
        apply_chunk(&mut ev, &end(0));
        apply_chunk(&mut ev, &end(0));
        assert_eq!(ev.duplicate_outcomes, 1);
        assert_eq!(ev.outcomes["call_1"].displayable_exit(), Some(0));
        apply_chunk(&mut ev, &end(2));
        assert!(ev.outcomes["call_1"].conflicting);
        assert_eq!(ev.outcomes["call_1"].displayable_exit(), None);
    }

    #[test]
    fn declined_outcome_never_displays_an_exit_code() {
        let outcome = CommandOutcome {
            status: OutcomeStatus::Declined,
            exit_code: Some(-1),
            shape: "x".into(),
            conflicting: false,
        };
        assert_eq!(outcome.displayable_exit(), None);
    }

    #[test]
    fn stale_or_foreign_sidecars_are_not_current() {
        let mut ev = CodexRolloutEvidence::new("s");
        assert!(ev.is_current());
        ev.adapter_version = ADAPTER_VERSION + 1;
        assert!(!ev.is_current());
    }
}
