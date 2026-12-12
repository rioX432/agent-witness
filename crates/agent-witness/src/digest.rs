//! `agent-witness digest`: a cross-session **delegation ledger** (issue #45).
//!
//! Aggregates every recorded session whose start falls within a time window into
//! a FACTUAL, per-project summary: session counts and durations, user prompts,
//! tool calls, files touched, commands run, destructive-class command-flag
//! counts, and per-model token totals. Markdown or `--json`.
//!
//! Honesty is the whole point of the framing (Core Value 1 / ADR-0002):
//!
//! - **Facts only.** The digest reports counts, durations, and token totals. It
//!   makes NO judgment about efficiency, model choice, or command safety — those
//!   belong to the agent/audit layer (a NON-GOALS boundary), never the CLI. The
//!   output never uses judgment words; command flag counts are pattern-matcher
//!   hits, not verdicts.
//! - **Usage unavailable is not zero.** A session with no `usage.json` sidecar is
//!   counted as "usage unavailable" and contributes ZERO to token totals — a
//!   distinct state from a session that genuinely used zero tokens.
//! - **User prompts only.** The prompt count includes only `Prompt` events from
//!   [`Source::Hooks`]; the transcript adapter also emits `Prompt` events
//!   ([`Source::Transcript`], assistant prose) which are NOT user prompts and are
//!   excluded.
//! - **First-cwd grouping, disclosed.** A session is attributed to the FIRST cwd
//!   observed in its events; a session that spans several directories is counted
//!   in `multi_cwd_sessions` so the attribution is never silent. A session with
//!   no observed cwd lands in the `"unknown project"` bucket.
//!
//! [`build_digest`] is a PURE function of already-read per-session inputs plus an
//! injected `now_ms`/`since_ms`, so window boundaries and aggregation are
//! deterministic and golden-testable. Window boundaries are UTC calendar days
//! (matching the repo's UTC-only time display), computed by [`window_since_ms`],
//! unless a time zone is injected with `--tz` / `--local` ([`ZoneContext`],
//! [`window_since_ms_in`], issue #88); the zone and both bounds are then stated
//! in the header. The store I/O ([`collect_session_inputs`]) is a thin,
//! separately testable seam.
//!
//! - **Repository → task grouping (issue #88).** Sessions are also grouped by
//!   the repository owning their first cwd and the checkout (task) inside it,
//!   by the rules in [`crate::repo`]. The rule used is shown per task, and a
//!   result read from the filesystem at digest time is labelled *inferred (as of
//!   now)*. The flat first-cwd `projects` list is kept in the JSON unchanged.
//! - **Interventions, waits and claim tension (issue #89).** Per task,
//!   repository and agent: prompts after each session's first, interrupts,
//!   permission requests and automatic denials, wait episodes and
//!   `AskUserQuestion` receive-time gaps, each counted once from the event it
//!   came from ([`crate::interventions`]); and a list of sessions whose stored
//!   final message mentions tests or builds while no `ok`/`completed`
//!   test-like command was recorded — restatements only (ADR-0005). The
//!   `--task` view lives in [`crate::digest_task`].

use std::collections::{BTreeMap, BTreeSet};

use agent_witness_core::{
    session_agent, AgentEvent, AgentIdentity, EventKind, ModelUsage, SessionStore, SessionUsage,
    Source, StoreError, CODEX_ROLLOUT_TOKEN_SEMANTICS as OPENAI_TOKEN_SEMANTICS,
};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::citations::{event_ref, session_ref};
use crate::claim::{final_message_facts, test_command_runs, FinalMessageFacts, FinalMessageState};
use crate::flags::{flags_for_command, FlagSeverity};
use crate::interventions::{self, InterventionSummary, SessionInterventions};
use crate::inventory::parse_relative_ms;
use crate::project::project_label;
use crate::repo::{self, RepoBasis, RepoResolution};
use crate::report::{agent_label, is_configured_claude};
use crate::timefmt::{format_duration_ms, format_utc};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};

/// Milliseconds per second.
const MS_PER_SEC: i64 = 1_000;
/// Seconds per day (a UTC calendar day; the Unix epoch is a UTC day boundary, so
/// day arithmetic on epoch seconds is exact).
const SECS_PER_DAY: i64 = 86_400;
/// Days to look back for `--week`: the last 7 UTC calendar days *including today*
/// means the lower bound is midnight of the day 6 days before today.
const WEEK_LOOKBACK_DAYS: i64 = 6;
/// Zone label of the default window time base.
const UTC_LABEL: &str = "UTC";
/// Label for a system time zone that has no IANA name.
const UNNAMED_LOCAL_ZONE_LABEL: &str = "local (no IANA name)";
/// Local bound format: civil date and time plus the UTC offset in effect.
const LOCAL_TIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S %:z";

/// Display name and group key for sessions with no observed cwd. Kept distinct
/// from any real path via a dedicated [`ProjectKey::Unknown`] map key, so a real
/// directory literally named this never merges into the bucket.
const UNKNOWN_PROJECT: &str = "unknown project";

/// Payload field carrying the working directory of a hook event.
const FIELD_CWD: &str = "cwd";
/// Tool-call payload field naming the invoked tool.
const FIELD_TOOL_NAME: &str = "tool_name";
/// Top-level payload field wrapping a tool call's arguments.
const FIELD_TOOL_INPUT: &str = "tool_input";
/// `tool_input` field naming the file a tool acted on.
const FIELD_FILE_PATH: &str = "file_path";
/// `tool_input` field carrying a shell command (Bash).
const FIELD_COMMAND: &str = "command";
/// Tool name whose calls are counted as executed commands.
const BASH_TOOL: &str = "Bash";

/// Which time-window selector produced this digest. Serialized `snake_case`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowKind {
    /// The current UTC calendar day.
    Today,
    /// The last 7 UTC calendar days, including today.
    Week,
    /// A relative look-back (`--since <dur>`).
    Since,
    /// No lower bound — all recorded history.
    All,
}

/// The requested time window. Constructed at the CLI edge (mutual-exclusivity and
/// duration parsing happen in [`window_mode_from_flags`]); [`window_since_ms`]
/// turns it into a concrete lower bound given an injected `now_ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMode {
    /// Current UTC calendar day.
    Today,
    /// Last 7 UTC calendar days including today.
    Week,
    /// Relative look-back of `span_ms` before now.
    Since {
        /// Parsed relative span in milliseconds.
        span_ms: i64,
    },
    /// All recorded history (no lower bound).
    All,
}

impl WindowMode {
    /// The serializable discriminator for this mode.
    fn kind(self) -> WindowKind {
        match self {
            WindowMode::Today => WindowKind::Today,
            WindowMode::Week => WindowKind::Week,
            WindowMode::Since { .. } => WindowKind::Since,
            WindowMode::All => WindowKind::All,
        }
    }
}

/// The time zone calendar windows are computed in (issue #88). Resolved once at
/// the CLI edge and injected, so the aggregation stays deterministic.
#[derive(Debug, Clone)]
pub struct ZoneContext {
    tz: TimeZone,
    label: String,
}

impl ZoneContext {
    /// UTC, the default time base.
    pub fn utc() -> Self {
        Self {
            tz: TimeZone::UTC,
            label: UTC_LABEL.to_string(),
        }
    }

    /// A named IANA zone (`Asia/Tokyo`). Errors for an unknown name.
    pub fn named(name: &str) -> Result<Self> {
        let tz = TimeZone::get(name).map_err(|e| {
            anyhow!(
                "unknown time zone `{name}` (expected an IANA name; is the system time \
                     zone database installed?): {e}"
            )
        })?;
        let label = tz.iana_name().unwrap_or(name).to_string();
        Ok(Self { tz, label })
    }

    /// This machine's zone. Errors when it cannot be determined, rather than
    /// silently using UTC under a local-time label.
    pub fn system() -> Result<Self> {
        let tz = TimeZone::try_system()
            .map_err(|e| anyhow!("could not determine the local time zone: {e}"))?;
        let label = tz
            .iana_name()
            .map(str::to_string)
            .unwrap_or_else(|| UNNAMED_LOCAL_ZONE_LABEL.to_string());
        Ok(Self { tz, label })
    }

    /// Build from the mutually exclusive `--tz` / `--local` flags (UTC if neither).
    pub fn from_flags(tz: Option<&str>, local: bool) -> Result<Self> {
        match (tz, local) {
            (Some(_), true) => Err(anyhow!("--tz and --local are mutually exclusive")),
            (Some(name), false) => Self::named(name),
            (None, true) => Self::system(),
            (None, false) => Ok(Self::utc()),
        }
    }

    /// The zone's display label (IANA name, or `UTC`).
    pub fn label(&self) -> &str {
        &self.label
    }

    pub(crate) fn is_utc(&self) -> bool {
        self.label == UTC_LABEL
    }

    /// Format an epoch-ms instant as local civil time with its offset.
    pub(crate) fn format(&self, ms: i64) -> String {
        match Timestamp::from_millisecond(ms) {
            Ok(ts) => ts
                .to_zoned_datetime(self.tz.clone())
                .strftime(LOCAL_TIME_FORMAT)
                .to_string(),
            Err(_) => format_utc(ms),
        }
    }
}

/// Already-read inputs for one session, handed to the pure aggregator.
///
/// Produced by [`collect_session_inputs`] so [`build_digest`] does no I/O and can
/// be exercised with fixtures. `usage` is `None` when the session has no
/// `usage.json` sidecar (or it was unreadable) — the "usage unavailable" state,
/// which is NOT the same as zero tokens.
#[derive(Debug, Clone)]
pub struct SessionInput {
    /// Session id.
    pub session_id: String,
    /// Recorded session start (`meta.created_ts`), if the metadata was readable.
    pub created_ts: Option<i64>,
    /// Parsed events, in file order.
    pub events: Vec<AgentEvent>,
    /// Corrupt/unreadable JSONL lines skipped while reading (honesty surface).
    pub skipped_lines: usize,
    /// Per-session usage sidecar, or `None` when unavailable.
    pub usage: Option<SessionUsage>,
}

/// Destructive-class command-flag counts by matcher severity. These are pattern
/// hits over recorded command text, NOT policy judgments or verdicts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlagCounts {
    /// Number of `critical`-severity matcher hits.
    pub critical: usize,
    /// Number of `warning`-severity matcher hits.
    pub warning: usize,
}

/// Recorded test/build/lint command activity, aggregated (ADR-0005 / issue #64).
/// These are the cross-session tally of the per-session claim-vs-reality facts:
/// how many test-like commands were recorded and their observed status. Facts
/// only — a `no_result` is an unpaired call, surfaced as *outcome not observed*,
/// never as a failure.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestActivity {
    /// Recorded `test`-kind commands.
    pub test: usize,
    /// Recorded `build`-kind commands.
    pub build: usize,
    /// Recorded `lint`-kind commands.
    pub lint: usize,
    /// Of all test-like commands, those with an `ok` result.
    pub ok: usize,
    /// Of all test-like commands, those with a `failed` result.
    pub failed: usize,
    /// Of all test-like commands, those the user interrupted.
    pub interrupted: usize,
    pub completed: usize,
    /// Of all test-like commands, those with no paired result (outcome not
    /// observed — never counted as a failure).
    pub no_result: usize,
}

impl TestActivity {
    /// Tally one classified command by kind and observed status.
    pub fn record(&mut self, kind: &str, status: &str) {
        match kind {
            "test" => self.test += 1,
            "build" => self.build += 1,
            "lint" => self.lint += 1,
            _ => {}
        }
        match status {
            "ok" => self.ok += 1,
            "failed" => self.failed += 1,
            "interrupted" => self.interrupted += 1,
            "completed" => self.completed += 1,
            "no-result" => self.no_result += 1,
            _ => {}
        }
    }

    /// Add another activity's counts into this one.
    pub fn merge(&mut self, other: &TestActivity) {
        self.test += other.test;
        self.build += other.build;
        self.lint += other.lint;
        self.ok += other.ok;
        self.failed += other.failed;
        self.interrupted += other.interrupted;
        self.completed += other.completed;
        self.no_result += other.no_result;
    }

    /// Total test-like commands recorded (test + build + lint).
    pub fn total(&self) -> usize {
        self.test + self.build + self.lint
    }
}

/// Per-model token totals, summed across the sessions that had a usage sidecar.
///
/// A row carries ONE token semantics. Claude transcript usage (Anthropic
/// Messages counters) has `token_semantics` absent and the four Anthropic
/// fields; Codex rollout usage (`openai_responses`) has OpenAI counters where
/// `input_tokens` already includes cached input and `output_tokens` already
/// includes reasoning output. Rows are keyed by (semantics, model), so the two
/// families are never summed into one row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelTokenTotals {
    /// The `message.model` these totals were reported under.
    pub model: String,
    /// Token-category semantics of this row; absent = Anthropic Messages (the
    /// original meaning). `openai_responses` for Codex rollout usage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_semantics: Option<String>,
    /// Sum of `input_tokens` (OpenAI rows: includes cached input).
    pub input_tokens: u64,
    /// Sum of `output_tokens` (OpenAI rows: includes reasoning output).
    pub output_tokens: u64,
    /// Sum of `cache_creation_input_tokens` (Anthropic only; 0 on OpenAI rows).
    pub cache_creation_input_tokens: u64,
    /// Sum of `cache_read_input_tokens` (Anthropic only; 0 on OpenAI rows).
    pub cache_read_input_tokens: u64,
    /// OpenAI rows only: sum of `cached_input_tokens` (a subset of input).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
    /// OpenAI rows only: sum of `cache_write_input_tokens`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_input_tokens: Option<u64>,
    /// OpenAI rows only: sum of `reasoning_output_tokens` (a subset of output).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_output_tokens: Option<u64>,
}

/// Map key for per-model totals: (token semantics, model). Semantics first so
/// Anthropic (`None`) rows sort before OpenAI rows and existing Claude-only
/// output keeps its model-name order.
type ModelKey = (Option<String>, String);

/// Add an optional OpenAI counter: present stays present, absent stays absent.
fn add_opt(acc: Option<u64>, value: Option<u64>) -> Option<u64> {
    match (acc, value) {
        (None, None) => None,
        (a, v) => Some(a.unwrap_or(0).saturating_add(v.unwrap_or(0))),
    }
}

impl ModelTokenTotals {
    fn zero(model: &str, token_semantics: Option<&str>) -> Self {
        Self {
            model: model.to_string(),
            token_semantics: token_semantics.map(str::to_string),
            input_tokens: 0,
            output_tokens: 0,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cached_input_tokens: None,
            cache_write_input_tokens: None,
            reasoning_output_tokens: None,
        }
    }

    fn add(&mut self, usage: &ModelUsage) {
        self.input_tokens = self.input_tokens.saturating_add(usage.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(usage.output_tokens);
        self.cache_creation_input_tokens = self
            .cache_creation_input_tokens
            .saturating_add(usage.cache_creation_input_tokens);
        self.cache_read_input_tokens = self
            .cache_read_input_tokens
            .saturating_add(usage.cache_read_input_tokens);
        if self.is_openai() {
            self.cached_input_tokens =
                add_opt(self.cached_input_tokens, usage.cached_input_tokens).or(Some(0));
            self.cache_write_input_tokens = add_opt(
                self.cache_write_input_tokens,
                usage.cache_write_input_tokens,
            );
            self.reasoning_output_tokens =
                add_opt(self.reasoning_output_tokens, usage.reasoning_output_tokens).or(Some(0));
        }
    }

    /// Whether this row carries OpenAI Responses semantics.
    fn is_openai(&self) -> bool {
        self.token_semantics.as_deref() == Some(OPENAI_TOKEN_SEMANTICS)
    }

    /// Whether this model recorded no tokens at all. Such a row (e.g. Claude
    /// Code's `<synthetic>` placeholder model) carries no information and is
    /// omitted from the ledger — it is not usage (#71).
    fn is_zero(&self) -> bool {
        self.input_tokens == 0
            && self.output_tokens == 0
            && self.cache_creation_input_tokens == 0
            && self.cache_read_input_tokens == 0
            && self.cached_input_tokens.unwrap_or(0) == 0
            && self.cache_write_input_tokens.unwrap_or(0) == 0
            && self.reasoning_output_tokens.unwrap_or(0) == 0
    }
}

/// Distinct model names across rows, sorted and deduplicated (a model can
/// appear under two semantics; it is still one model used).
fn distinct_models(per_model: &[ModelTokenTotals]) -> Vec<String> {
    per_model
        .iter()
        .map(|m| m.model.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// One project's aggregated ledger for the window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectDigest {
    pub agent: Option<AgentIdentity>,
    /// Display name (the project label of the group's cwd path).
    pub name: String,
    /// Full cwd path (the group key), or `"unknown project"`.
    pub path: String,
    /// Whether this is the no-cwd bucket.
    pub is_unknown: bool,
    /// Sessions attributed to this project.
    pub sessions: usize,
    /// Summed session duration (last-minus-first event), milliseconds.
    pub duration_ms: i64,
    /// User prompts (hook-sourced `Prompt` events).
    pub prompts: usize,
    /// Tool calls (`ToolCall` events).
    pub tool_calls: usize,
    /// Executed commands (Bash tool calls).
    pub commands: usize,
    /// Distinct files touched (union of `tool_input.file_path` across sessions).
    pub files_touched: usize,
    /// Destructive-class command-flag counts by matcher severity.
    pub flags: FlagCounts,
    /// Recorded test/build/lint command activity (claim-vs-reality facts).
    pub test_activity: TestActivity,
    /// Per-model token totals across sessions that had a usage sidecar.
    pub per_model: Vec<ModelTokenTotals>,
    /// Distinct models observed with usage, sorted by name.
    pub models_used: Vec<String>,
    /// Sessions attributed here whose usage sidecar was unavailable.
    pub sessions_usage_unavailable: usize,
    /// Sessions attributed here that spanned more than one distinct cwd (they are
    /// attributed to their first observed cwd; disclosed, never silent).
    pub multi_cwd_sessions: usize,
    /// Intervention and wait facts (issue #89). References are kept on tasks
    /// only; the flat project list carries counts.
    pub interventions: InterventionSummary,
}

/// One task (checkout) inside a repository, per agent (issue #88).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskDigest {
    /// Which rule resolved the repository and task.
    pub basis: RepoBasis,
    /// Whether the resolution was read from the filesystem at digest time.
    pub inferred_as_of_now: bool,
    /// The task's ledger. `name`/`path` are the checkout's.
    #[serde(flatten)]
    pub ledger: ProjectDigest,
}

/// One repository and the tasks inside it (issue #88).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepositoryDigest {
    /// Display name (last path component).
    pub name: String,
    /// Repository path (the group key), or `"unknown project"`.
    pub path: String,
    /// Whether this is the no-cwd bucket.
    pub is_unknown: bool,
    /// Sessions attributed to this repository, across all tasks and agents.
    pub sessions: usize,
    /// Intervention and wait facts summed over the tasks (counts only; the
    /// references are on each task).
    pub interventions: InterventionSummary,
    /// Tasks, most-active first.
    pub tasks: Vec<TaskDigest>,
}

/// Intervention and wait facts per agent across every task (issue #89).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentDigest {
    /// Agent identity (absent when sessions recorded none, or mixed agents).
    pub agent: Option<AgentIdentity>,
    /// Display label (`claude-code`, `codex`, `unknown`, ...).
    pub label: String,
    /// Sessions of this agent.
    pub sessions: usize,
    /// Facts summed over this agent's tasks (counts only).
    pub interventions: InterventionSummary,
}

/// A session whose stored final message mentions tests or builds while no
/// test-like command with an `ok` or `completed` result was recorded
/// (issue #89). A restatement of two recorded facts, never a verdict
/// (ADR-0005): a missing check is not a failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClaimTension {
    /// `aw:v1:` reference of the session.
    pub session_ref: Option<String>,
    /// Session id.
    pub session_id: String,
    /// Session agent.
    pub agent: Option<AgentIdentity>,
    /// Task (checkout) the session is grouped under.
    pub task_path: String,
    /// Which word cues the message carries: `tests`, `builds`.
    pub mentions: Vec<&'static str>,
    /// Reference of the root `Stop` that carried the final message.
    pub final_message_ref: Option<String>,
    /// Test-like commands recorded in the session, by kind and status.
    pub test_activity: TestActivity,
    /// The restatement as rendered in markdown.
    pub restatement: String,
}

/// Claim tension list with its denominators (issue #89).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ClaimTensionReport {
    /// Included sessions (the denominator).
    pub sessions: usize,
    /// Sessions with a stored final message (the only ones that can be listed).
    pub final_message_stored: usize,
    /// Sessions whose final message the minimal capture profile omitted:
    /// what it said is unknown, so they are never listed.
    pub final_message_omitted_by_capture: usize,
    /// Sessions with no recorded final message.
    pub final_message_not_recorded: usize,
    /// References of the sessions whose final message was omitted.
    pub omitted_session_refs: Vec<String>,
    /// Listed sessions, by start time.
    pub entries: Vec<ClaimTension>,
}

/// Window-level totals across all included sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OverallTotals {
    /// Number of first-cwd project groups (including the unknown bucket).
    pub projects: usize,
    /// Number of repository groups (including the unknown bucket).
    pub repositories: usize,
    /// Number of task groups (checkout × agent) across all repositories.
    pub tasks: usize,
    /// Included sessions.
    pub sessions: usize,
    /// Summed session duration, milliseconds.
    pub duration_ms: i64,
    /// User prompts (hook-sourced).
    pub prompts: usize,
    /// Tool calls.
    pub tool_calls: usize,
    /// Executed commands (Bash).
    pub commands: usize,
    /// Distinct files touched across ALL included sessions (global union).
    pub files_touched: usize,
    /// Command-flag counts by matcher severity.
    pub flags: FlagCounts,
    /// Recorded test/build/lint command activity across all included sessions.
    pub test_activity: TestActivity,
    /// Per-model token totals across all sessions that had usage.
    pub per_model: Vec<ModelTokenTotals>,
    /// Distinct models observed with usage, sorted.
    pub models_used: Vec<String>,
    /// Intervention and wait facts across all included sessions (counts only).
    pub interventions: InterventionSummary,
}

/// Honesty surfaces: the states a naive reader might otherwise miss.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct HonestySurfaces {
    /// Included sessions with no usage sidecar (token totals exclude these).
    pub sessions_usage_unavailable: usize,
    /// Included sessions with no observed cwd (the unknown-project bucket).
    pub unknown_project_sessions: usize,
    /// Included sessions spanning more than one distinct cwd.
    pub multi_cwd_sessions: usize,
    /// Corrupt/unreadable JSONL lines skipped across included sessions.
    pub corrupt_lines: usize,
}

/// The concrete window this digest covers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WindowDescriptor {
    /// Which selector produced the window.
    pub kind: WindowKind,
    /// Lower bound, Unix epoch ms. `None` means all recorded history.
    pub since_ms: Option<i64>,
    /// Upper bound (the injected `now_ms`), Unix epoch ms.
    pub now_ms: i64,
    /// Time zone calendar windows were computed in (`UTC` unless `--tz` /
    /// `--local` was given).
    pub time_zone: String,
    /// Both bounds as local civil time with offset; absent for UTC.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local: Option<LocalBounds>,
}

/// Window bounds rendered in the digest's time zone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalBounds {
    /// Lower bound, or `None` for all history.
    pub since: Option<String>,
    /// Upper bound.
    pub now: String,
}

/// The computed cross-session delegation ledger. Serializes directly as `--json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DigestReport {
    /// The window covered.
    pub window: WindowDescriptor,
    /// Per-project sections (first cwd × agent), most-active first, unknown
    /// bucket last. Kept for compatibility; see `repositories`.
    pub projects: Vec<ProjectDigest>,
    /// Repository → task grouping (issue #88), most-active first, unknown last.
    pub repositories: Vec<RepositoryDigest>,
    /// Intervention and wait facts per agent (issue #89), most sessions first.
    pub agents: Vec<AgentDigest>,
    /// Final-message tension list (issue #89).
    pub claim_tensions: ClaimTensionReport,
    /// Window-level totals.
    pub totals: OverallTotals,
    /// Honesty surfaces.
    pub honesty: HonestySurfaces,
}

/// Build the requested [`WindowMode`] from the three (mutually exclusive) flags.
///
/// Pure: parses the `--since` duration (reusing [`parse_relative_ms`]) but reads
/// no clock. Errors if more than one selector is given, or the duration is
/// malformed. `None` of the three → [`WindowMode::All`].
pub fn window_mode_from_flags(today: bool, week: bool, since: Option<&str>) -> Result<WindowMode> {
    let selected = usize::from(today) + usize::from(week) + usize::from(since.is_some());
    if selected > 1 {
        return Err(anyhow!(
            "--today, --week, and --since are mutually exclusive; pass at most one"
        ));
    }
    if today {
        Ok(WindowMode::Today)
    } else if week {
        Ok(WindowMode::Week)
    } else if let Some(dur) = since {
        Ok(WindowMode::Since {
            span_ms: parse_relative_ms(dur)?,
        })
    } else {
        Ok(WindowMode::All)
    }
}

/// Compute the window's lower bound (Unix epoch ms) for the given `now_ms`.
///
/// Pure and deterministic. UTC calendar days are used deliberately (matching the
/// repo's UTC-only time display): a day boundary is exact integer arithmetic on
/// epoch seconds, so no civil-date conversion is needed. `None` (all history)
/// stays `None`.
pub fn window_since_ms(mode: WindowMode, now_ms: i64) -> Option<i64> {
    match mode {
        WindowMode::Today => Some(utc_day_start_ms(now_ms, 0)),
        WindowMode::Week => Some(utc_day_start_ms(now_ms, WEEK_LOOKBACK_DAYS)),
        WindowMode::Since { span_ms } => Some(now_ms.saturating_sub(span_ms)),
        WindowMode::All => None,
    }
}

/// UTC midnight `days_back` calendar days before the day containing `now_ms`.
fn utc_day_start_ms(now_ms: i64, days_back: i64) -> i64 {
    let now_secs = now_ms.div_euclid(MS_PER_SEC);
    let day_index = now_secs.div_euclid(SECS_PER_DAY);
    (day_index - days_back)
        .saturating_mul(SECS_PER_DAY)
        .saturating_mul(MS_PER_SEC)
}

/// [`window_since_ms`] in an injected time zone (issue #88).
///
/// `--today` / `--week` start at the zone's start of day (calendar days, so a
/// daylight-saving change inside the week shifts the UTC bound by the offset
/// difference, not by a fixed 24 h per day). `--since` is a plain span and
/// does not depend on the zone. UTC gives exactly [`window_since_ms`].
pub fn window_since_ms_in(
    mode: WindowMode,
    now_ms: i64,
    zone: &ZoneContext,
) -> Result<Option<i64>> {
    let days_back = match mode {
        WindowMode::Today => 0,
        WindowMode::Week => WEEK_LOOKBACK_DAYS,
        WindowMode::Since { .. } | WindowMode::All => return Ok(window_since_ms(mode, now_ms)),
    };
    if zone.is_utc() {
        return Ok(window_since_ms(mode, now_ms));
    }
    let now = Timestamp::from_millisecond(now_ms)?.to_zoned_datetime(zone.tz.clone());
    let start = now.checked_sub(days_back.days())?.start_of_day()?;
    Ok(Some(start.timestamp().as_millisecond()))
}

/// Resolve the repository and task of every distinct first cwd (issue #88).
///
/// The filesystem I/O seam for [`build_digest_grouped`]: reads the current
/// filesystem, so results are labelled *inferred (as of now)* where they came
/// from it. Resolution never fails; an unresolvable cwd groups by itself.
pub fn resolve_repositories(sessions: &[DigestSession]) -> BTreeMap<String, RepoResolution> {
    let mut map = BTreeMap::new();
    for session in sessions {
        let m = &session.metrics;
        if !m.is_unknown && !map.contains_key(&m.project_key) {
            map.insert(m.project_key.clone(), repo::resolve(&m.project_key));
        }
    }
    map
}

/// Pure fallback for a cwd absent from the resolution map: the recorded-path
/// rule only, else the cwd itself. Touches no filesystem.
fn resolve_without_fs(cwd: &str) -> RepoResolution {
    repo::resolve_from_path(cwd).unwrap_or_else(|| RepoResolution::recorded_cwd(cwd))
}

/// Read every session's inputs from the store (I/O boundary only).
///
/// Reads meta (`created_ts`), events, and the usage sidecar per session. A
/// missing/corrupt `usage.json` degrades to `None` (usage unavailable) inside
/// [`SessionStore::read_usage`], so one bad sidecar never fails the whole digest.
pub fn collect_session_inputs(store: &SessionStore) -> Result<Vec<SessionInput>, StoreError> {
    let mut inputs = Vec::new();
    for id in store.list_sessions()? {
        let read = store.read(&id)?;
        let created_ts = store.read_meta(&id).ok().map(|m| m.created_ts);
        let usage = store.read_usage(&id)?;
        inputs.push(SessionInput {
            session_id: id,
            created_ts,
            events: read.events,
            skipped_lines: read.skipped_lines,
            usage,
        });
    }
    Ok(inputs)
}

/// One session reduced to what the aggregator needs: its window start, its
/// event-derived metrics (from a full read or a fresh `summary.json`, issue
/// #87), its corrupt-line count, and its usage sidecar.
#[derive(Debug, Clone)]
pub struct DigestSession {
    /// Session id.
    pub session_id: String,
    /// Window start: recorded `created_ts`, else the first event's `ts`.
    pub start_ms: Option<i64>,
    /// Corrupt/unreadable JSONL lines skipped while reading (honesty surface).
    pub skipped_lines: usize,
    /// Metrics derived purely from the session's events.
    pub metrics: EventMetrics,
    /// Per-session usage sidecar, or `None` when unavailable (never zero).
    pub usage: Option<SessionUsage>,
}

impl DigestSession {
    /// Reduce a fully read session.
    pub fn from_input(input: &SessionInput) -> Self {
        Self {
            session_id: input.session_id.clone(),
            start_ms: session_start_ms(input),
            skipped_lines: input.skipped_lines,
            metrics: event_metrics(&input.events),
            usage: input.usage.clone(),
        }
    }
}

/// Build the digest from already-read session inputs. Pure: no I/O, no wall-clock.
///
/// A session is INCLUDED iff its start (`created_ts`, else its first event's `ts`)
/// falls at or after `since_ms` (all sessions when `since_ms` is `None`). Included
/// sessions contribute their WHOLE totals — usage sidecars are per-session and
/// cannot be sliced to a sub-window, so partial-window attribution is refused.
pub fn build_digest(
    inputs: &[SessionInput],
    now_ms: i64,
    since_ms: Option<i64>,
    mode: WindowMode,
) -> DigestReport {
    let sessions: Vec<DigestSession> = inputs.iter().map(DigestSession::from_input).collect();
    build_digest_from_sessions(&sessions, now_ms, since_ms, mode)
}

/// [`build_digest`] over already-reduced sessions. Pure: no I/O, no wall-clock.
/// The summary-sidecar path (issue #87) and the full-read path both end here, so
/// they cannot disagree on aggregation.
pub fn build_digest_from_sessions(
    inputs: &[DigestSession],
    now_ms: i64,
    since_ms: Option<i64>,
    mode: WindowMode,
) -> DigestReport {
    let window = DigestWindow {
        now_ms,
        since_ms,
        mode,
        zone: &ZoneContext::utc(),
    };
    build_digest_grouped(inputs, &window, &BTreeMap::new())
}

/// The window parameters for [`build_digest_grouped`], resolved at the edge.
#[derive(Debug, Clone, Copy)]
pub struct DigestWindow<'a> {
    /// Upper bound (injected clock), epoch ms.
    pub now_ms: i64,
    /// Lower bound from [`window_since_ms_in`], or `None` for all history.
    pub since_ms: Option<i64>,
    /// Which selector produced the window.
    pub mode: WindowMode,
    /// The time zone the window was computed in.
    pub zone: &'a ZoneContext,
}

/// [`build_digest_from_sessions`] with an injected time zone and repository
/// resolutions (issue #88). Pure: `repos` comes from [`resolve_repositories`]
/// (or a test), and a cwd missing from it uses the path-only rule.
pub fn build_digest_grouped(
    inputs: &[DigestSession],
    window: &DigestWindow<'_>,
    repos: &BTreeMap<String, RepoResolution>,
) -> DigestReport {
    let DigestWindow {
        now_ms, since_ms, ..
    } = *window;
    let mut tasks: BTreeMap<(ProjectKey, String, String), TaskAcc> = BTreeMap::new();
    let mut projects: BTreeMap<(ProjectKey, String), ProjectAcc> = BTreeMap::new();
    let mut global_files: BTreeSet<String> = BTreeSet::new();
    let mut global_models: BTreeMap<ModelKey, ModelTokenTotals> = BTreeMap::new();
    let mut honesty = HonestySurfaces {
        sessions_usage_unavailable: 0,
        unknown_project_sessions: 0,
        multi_cwd_sessions: 0,
        corrupt_lines: 0,
    };
    let mut tensions = ClaimTensionReport::default();
    let mut tension_order: Vec<(Option<i64>, ClaimTension)> = Vec::new();

    for input in inputs {
        if !is_included(input.start_ms, since_ms) {
            continue;
        }
        let metrics = session_metrics(input);

        if metrics.is_unknown {
            honesty.unknown_project_sessions += 1;
        }
        if metrics.multi_cwd {
            honesty.multi_cwd_sessions += 1;
        }
        if metrics.usage_unavailable {
            honesty.sessions_usage_unavailable += 1;
        }
        honesty.corrupt_lines += input.skipped_lines;

        for path in &metrics.files {
            global_files.insert(path.clone());
        }
        for usage in &metrics.per_model {
            merge_model(
                &mut global_models,
                usage,
                metrics.token_semantics.as_deref(),
            );
        }

        let key = if metrics.is_unknown {
            ProjectKey::Unknown
        } else {
            ProjectKey::Path(metrics.project_key.clone())
        };
        let resolution = (!metrics.is_unknown).then(|| {
            repos
                .get(&metrics.project_key)
                .cloned()
                .unwrap_or_else(|| resolve_without_fs(&metrics.project_key))
        });
        let (repo_key, task_path) = match &resolution {
            Some(r) => (ProjectKey::Path(r.repo_path.clone()), r.task_path.clone()),
            None => (ProjectKey::Unknown, UNKNOWN_PROJECT.to_string()),
        };
        tasks
            .entry((repo_key, task_path.clone(), agent_label(&metrics.agent)))
            .or_insert_with(|| TaskAcc::new(resolution.as_ref(), &task_path, metrics.agent))
            .acc
            .add(&metrics, now_ms);

        projects
            .entry((key, agent_label(&metrics.agent)))
            .or_insert_with(|| {
                ProjectAcc::new(&metrics.project_name, &metrics.project_key, metrics.agent)
            })
            .add(&metrics, now_ms);

        if let Some(tension) = observe_tension(&mut tensions, input, &task_path) {
            tension_order.push((input.start_ms, tension));
        }
    }

    let mut project_digests: Vec<ProjectDigest> =
        projects.into_values().map(ProjectAcc::finalize).collect();
    sort_projects(&mut project_digests);
    for project in &mut project_digests {
        project.interventions = project.interventions.without_refs();
    }
    let repositories = group_repositories(tasks);
    let agents = group_agents(&repositories);

    let mut totals = overall_totals(&project_digests, &global_files, global_models);
    totals.repositories = repositories.len();
    totals.tasks = repositories.iter().map(|r| r.tasks.len()).sum();

    tension_order.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.session_id.cmp(&b.1.session_id))
    });
    tensions.entries = tension_order.into_iter().map(|(_, t)| t).collect();

    DigestReport {
        window: window_descriptor(window),
        projects: project_digests,
        repositories,
        agents,
        claim_tensions: tensions,
        totals,
        honesty,
    }
}

/// The [`WindowDescriptor`] of a resolved window: kind, both bounds and the
/// zone, with local bounds when the zone is not UTC. Shared with
/// `digest --task` so both state the window the same way.
pub fn window_descriptor(window: &DigestWindow<'_>) -> WindowDescriptor {
    let DigestWindow {
        now_ms,
        since_ms,
        mode,
        zone,
    } = *window;
    let local = (!zone.is_utc()).then(|| LocalBounds {
        since: since_ms.map(|ms| zone.format(ms)),
        now: zone.format(now_ms),
    });
    WindowDescriptor {
        kind: mode.kind(),
        since_ms,
        now_ms,
        time_zone: zone.label().to_string(),
        local,
    }
}

/// Count one included session's final-message state, and return its tension
/// entry when its stored final message mentions tests or builds while no
/// test-like command with an `ok` or `completed` result was recorded.
fn observe_tension(
    report: &mut ClaimTensionReport,
    input: &DigestSession,
    task_path: &str,
) -> Option<ClaimTension> {
    report.sessions += 1;
    let facts = &input.metrics.final_message;
    match facts.state {
        FinalMessageState::NotRecorded => {
            report.final_message_not_recorded += 1;
            return None;
        }
        FinalMessageState::OmittedByCapture => {
            report.final_message_omitted_by_capture += 1;
            report
                .omitted_session_refs
                .extend(session_ref(&input.session_id));
            return None;
        }
        FinalMessageState::Stored => report.final_message_stored += 1,
    }
    let activity = input.metrics.test_activity;
    let mentions: Vec<&'static str> = [
        (facts.mentions_tests, "tests"),
        (facts.mentions_builds, "builds"),
    ]
    .into_iter()
    .filter_map(|(hit, word)| hit.then_some(word))
    .collect();
    if mentions.is_empty() || activity.ok + activity.completed > 0 {
        return None;
    }
    Some(ClaimTension {
        session_ref: session_ref(&input.session_id),
        session_id: input.session_id.clone(),
        agent: input.metrics.agent,
        task_path: task_path.to_string(),
        restatement: tension_restatement(&mentions, &activity),
        mentions,
        final_message_ref: event_ref(&input.session_id, facts.stop_raw_ref.as_deref()),
        test_activity: activity,
    })
}

/// The ADR-0005 restatement: what the message literally contains and what the
/// record literally contains. Never a verdict.
pub fn tension_restatement(mentions: &[&str], activity: &TestActivity) -> String {
    let recorded = if activity.total() == 0 {
        "No test-like command was recorded in this session.".to_string()
    } else {
        format!(
            "Recorded test-like commands: {} — {} failed, {} interrupted, {} no-result; none has \
             an `ok` or `completed` result.",
            activity.total(),
            activity.failed,
            activity.interrupted,
            activity.no_result
        )
    };
    format!(
        "The final message mentions {}. {recorded}",
        mentions.join(" and ")
    )
}

/// Sum task facts per agent label. Each task belongs to exactly one agent, so
/// every session is counted once.
fn group_agents(repositories: &[RepositoryDigest]) -> Vec<AgentDigest> {
    let mut agents: BTreeMap<String, AgentDigest> = BTreeMap::new();
    for task in repositories.iter().flat_map(|r| &r.tasks) {
        let label = agent_label(&task.ledger.agent);
        let entry = agents.entry(label.clone()).or_insert_with(|| AgentDigest {
            agent: task.ledger.agent,
            label,
            sessions: 0,
            interventions: InterventionSummary::default(),
        });
        entry.sessions += task.ledger.sessions;
        entry
            .interventions
            .merge(&task.ledger.interventions.without_refs());
    }
    let mut out: Vec<AgentDigest> = agents.into_values().collect();
    out.sort_by(|a, b| {
        b.sessions
            .cmp(&a.sessions)
            .then_with(|| a.label.cmp(&b.label))
    });
    out
}

/// One task's running accumulation plus how its repository was resolved.
struct TaskAcc {
    repo_path: String,
    basis: RepoBasis,
    inferred_as_of_now: bool,
    acc: ProjectAcc,
}

impl TaskAcc {
    fn new(
        resolution: Option<&RepoResolution>,
        task_path: &str,
        agent: Option<AgentIdentity>,
    ) -> Self {
        match resolution {
            Some(r) => Self {
                repo_path: r.repo_path.clone(),
                basis: r.basis,
                inferred_as_of_now: r.inferred_as_of_now,
                acc: ProjectAcc::new(&repo::display_name(task_path), task_path, agent),
            },
            None => Self {
                repo_path: UNKNOWN_PROJECT.to_string(),
                basis: RepoBasis::RecordedCwd,
                inferred_as_of_now: false,
                acc: ProjectAcc::new(UNKNOWN_PROJECT, UNKNOWN_PROJECT, agent),
            },
        }
    }
}

/// Fold task accumulations into sorted repository groups.
fn group_repositories(
    tasks: BTreeMap<(ProjectKey, String, String), TaskAcc>,
) -> Vec<RepositoryDigest> {
    let mut repos: BTreeMap<ProjectKey, RepositoryDigest> = BTreeMap::new();
    for ((repo_key, _, _), task) in tasks {
        let is_unknown = repo_key == ProjectKey::Unknown;
        let repo = repos.entry(repo_key).or_insert_with(|| RepositoryDigest {
            name: if is_unknown {
                UNKNOWN_PROJECT.to_string()
            } else {
                repo::display_name(&task.repo_path)
            },
            path: task.repo_path.clone(),
            is_unknown,
            sessions: 0,
            interventions: InterventionSummary::default(),
            tasks: Vec::new(),
        });
        let ledger = task.acc.finalize();
        repo.sessions += ledger.sessions;
        repo.interventions
            .merge(&ledger.interventions.without_refs());
        repo.tasks.push(TaskDigest {
            basis: task.basis,
            inferred_as_of_now: task.inferred_as_of_now,
            ledger,
        });
    }
    let mut out: Vec<RepositoryDigest> = repos.into_values().collect();
    for repo in &mut out {
        repo.tasks.sort_by(|a, b| {
            b.ledger
                .sessions
                .cmp(&a.ledger.sessions)
                .then_with(|| a.ledger.path.cmp(&b.ledger.path))
                .then_with(|| agent_label(&a.ledger.agent).cmp(&agent_label(&b.ledger.agent)))
        });
    }
    out.sort_by(|a, b| {
        a.is_unknown
            .cmp(&b.is_unknown)
            .then_with(|| b.sessions.cmp(&a.sessions))
            .then_with(|| a.path.cmp(&b.path))
    });
    out
}

// --- pure aggregation --------------------------------------------------------

/// Project group key. A dedicated `Unknown` variant keeps the no-cwd bucket from
/// ever colliding with a real path. Derived `Ord` sorts `Path` before `Unknown`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum ProjectKey {
    Path(String),
    Unknown,
}

/// Per-session metrics derived purely from the session's events.
///
/// Persisted verbatim in the `summary.json` sidecar (issue #87); a change to how
/// any field is derived must bump [`crate::summary::SUMMARY_VERSION`] so older
/// sidecars are rebuilt instead of read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventMetrics {
    /// Session agent identity, when the events carry one.
    pub agent: Option<AgentIdentity>,
    /// First observed cwd, or the unknown-project key.
    pub project_key: String,
    /// Display label of [`EventMetrics::project_key`].
    pub project_name: String,
    /// Whether no cwd was observed.
    pub is_unknown: bool,
    /// Whether more than one distinct cwd was observed.
    pub multi_cwd: bool,
    /// Last-minus-first event time, milliseconds.
    pub duration_ms: i64,
    /// Hook-sourced user prompts.
    pub prompts: usize,
    /// Tool calls.
    pub tool_calls: usize,
    /// Bash tool calls.
    pub commands: usize,
    /// Distinct `tool_input.file_path` values, first-seen order.
    pub files: Vec<String>,
    /// Destructive-class command-flag counts.
    pub flags: FlagCounts,
    /// Test/build/lint command activity.
    pub test_activity: TestActivity,
    /// Intervention and wait facts (issue #89). `default` so an older
    /// sidecar still parses and is then rebuilt for its version.
    #[serde(default)]
    pub interventions: SessionInterventions,
    /// Final-message state and word cues, never the text (issue #89).
    #[serde(default)]
    pub final_message: FinalMessageFacts,
}

/// Per-session metrics as the aggregator consumes them: event metrics plus usage.
struct SessionMetrics {
    agent: Option<AgentIdentity>,
    project_key: String,
    project_name: String,
    is_unknown: bool,
    multi_cwd: bool,
    duration_ms: i64,
    prompts: usize,
    tool_calls: usize,
    commands: usize,
    files: Vec<String>,
    flags: FlagCounts,
    test_activity: TestActivity,
    interventions: SessionInterventions,
    per_model: Vec<ModelUsage>,
    /// The sidecar's `token_semantics` (absent = Anthropic Messages).
    token_semantics: Option<String>,
    usage_unavailable: bool,
}

/// A session's start: recorded `created_ts`, else its first event's time.
fn session_start_ms(input: &SessionInput) -> Option<i64> {
    input
        .created_ts
        .or_else(|| input.events.first().map(|e| e.ts))
}

/// Whether a session with the given start is inside the window.
///
/// `None` window (all history) always includes. A session whose start cannot be
/// determined (`None`) is excluded from a bounded window: we cannot confirm it
/// falls inside, and honesty forbids attributing it on a guess.
fn is_included(start_ms: Option<i64>, since_ms: Option<i64>) -> bool {
    match since_ms {
        None => true,
        Some(since) => start_ms.is_some_and(|start| start >= since),
    }
}

/// Combine a reduced session's event metrics with its usage sidecar.
fn session_metrics(input: &DigestSession) -> SessionMetrics {
    // A missing sidecar is "usage unavailable" (contributes zero, never recorded
    // as zero tokens). A present sidecar with no parseable usage simply has an
    // empty `per_model` — it is available, just empty.
    let (per_model, token_semantics, usage_unavailable) = match &input.usage {
        Some(usage) => (
            usage.per_model.clone(),
            usage.token_semantics.clone(),
            false,
        ),
        None => (Vec::new(), None, true),
    };
    let m = input.metrics.clone();
    SessionMetrics {
        agent: m.agent,
        project_key: m.project_key,
        project_name: m.project_name,
        is_unknown: m.is_unknown,
        multi_cwd: m.multi_cwd,
        duration_ms: m.duration_ms,
        prompts: m.prompts,
        tool_calls: m.tool_calls,
        commands: m.commands,
        files: m.files,
        flags: m.flags,
        test_activity: m.test_activity,
        interventions: m.interventions,
        per_model,
        token_semantics,
        usage_unavailable,
    }
}

/// Compute one session's event-derived metrics.
pub fn event_metrics(events: &[AgentEvent]) -> EventMetrics {
    // Distinct cwds, in first-seen order; the first is the project attribution.
    let mut cwds: Vec<&str> = Vec::new();
    for ev in events {
        if let Some(cwd) = ev.payload.get(FIELD_CWD).and_then(Value::as_str) {
            if !cwds.contains(&cwd) {
                cwds.push(cwd);
            }
        }
    }
    let (project_key, project_name, is_unknown) = match cwds.first() {
        Some(first) => (first.to_string(), project_label(first), false),
        None => (
            UNKNOWN_PROJECT.to_string(),
            UNKNOWN_PROJECT.to_string(),
            true,
        ),
    };
    let multi_cwd = cwds.len() > 1;

    let duration_ms = match (events.first(), events.last()) {
        (Some(first), Some(last)) => (last.ts - first.ts).max(0),
        _ => 0,
    };

    let mut prompts = 0;
    let mut tool_calls = 0;
    let mut commands = 0;
    let mut files: Vec<String> = Vec::new();
    let mut flags = FlagCounts::default();
    for ev in events {
        match ev.kind {
            // Only HOOK-sourced prompts are user prompts. The transcript adapter
            // emits `Prompt` events (assistant prose) with `Source::Transcript`;
            // counting those would over-report user turns.
            EventKind::Prompt if ev.source == Source::Hooks => prompts += 1,
            EventKind::ToolCall => {
                tool_calls += 1;
                if let Some(path) = tool_input_str(ev, FIELD_FILE_PATH) {
                    if !files.iter().any(|f| f == path) {
                        files.push(path.to_string());
                    }
                }
                if ev.payload.get(FIELD_TOOL_NAME).and_then(Value::as_str) == Some(BASH_TOOL) {
                    commands += 1;
                    if let Some(command) = tool_input_str(ev, FIELD_COMMAND) {
                        for flag in flags_for_command(command) {
                            match flag.severity {
                                FlagSeverity::Critical => flags.critical += 1,
                                FlagSeverity::Warning => flags.warning += 1,
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // Test/build/lint command facts, from the same classifier the per-session
    // claim-vs-reality panel uses (issue #64). Status is the timeline-paired
    // outcome; `no-result` is never counted as a failure.
    let mut test_activity = TestActivity::default();
    for run in test_command_runs(events) {
        test_activity.record(run.kind, run.status);
    }

    EventMetrics {
        agent: session_agent(events),
        project_key,
        project_name,
        is_unknown,
        multi_cwd,
        duration_ms,
        prompts,
        tool_calls,
        commands,
        files,
        flags,
        test_activity,
        interventions: interventions::session_interventions(events),
        final_message: final_message_facts(events),
    }
}

/// One project's running accumulation.
struct ProjectAcc {
    agent: Option<AgentIdentity>,
    name: String,
    path: String,
    is_unknown: bool,
    sessions: usize,
    duration_ms: i64,
    prompts: usize,
    tool_calls: usize,
    commands: usize,
    files: BTreeSet<String>,
    flags: FlagCounts,
    test_activity: TestActivity,
    per_model: BTreeMap<ModelKey, ModelTokenTotals>,
    usage_unavailable: usize,
    multi_cwd: usize,
    interventions: InterventionSummary,
}

impl ProjectAcc {
    fn new(name: &str, path: &str, agent: Option<AgentIdentity>) -> Self {
        Self {
            agent,
            name: name.to_string(),
            path: path.to_string(),
            is_unknown: path == UNKNOWN_PROJECT,
            sessions: 0,
            duration_ms: 0,
            prompts: 0,
            tool_calls: 0,
            commands: 0,
            files: BTreeSet::new(),
            flags: FlagCounts::default(),
            test_activity: TestActivity::default(),
            per_model: BTreeMap::new(),
            usage_unavailable: 0,
            multi_cwd: 0,
            interventions: InterventionSummary::default(),
        }
    }

    fn add(&mut self, metrics: &SessionMetrics, now_ms: i64) {
        self.interventions
            .add_session(&metrics.interventions, now_ms);
        self.sessions += 1;
        self.duration_ms = self.duration_ms.saturating_add(metrics.duration_ms);
        self.prompts += metrics.prompts;
        self.tool_calls += metrics.tool_calls;
        self.commands += metrics.commands;
        for path in &metrics.files {
            self.files.insert(path.clone());
        }
        self.flags.critical += metrics.flags.critical;
        self.flags.warning += metrics.flags.warning;
        self.test_activity.merge(&metrics.test_activity);
        for usage in &metrics.per_model {
            merge_model(
                &mut self.per_model,
                usage,
                metrics.token_semantics.as_deref(),
            );
        }
        if metrics.usage_unavailable {
            self.usage_unavailable += 1;
        }
        if metrics.multi_cwd {
            self.multi_cwd += 1;
        }
    }

    fn finalize(self) -> ProjectDigest {
        // Drop models that recorded no tokens (e.g. the `<synthetic>` placeholder
        // model): a 0/0/0/0 row is not usage and only adds noise (#71).
        let per_model: Vec<ModelTokenTotals> = self
            .per_model
            .into_values()
            .filter(|m| !m.is_zero())
            .collect();
        let models_used = distinct_models(&per_model);
        ProjectDigest {
            agent: self.agent,
            name: self.name,
            path: self.path,
            is_unknown: self.is_unknown,
            sessions: self.sessions,
            duration_ms: self.duration_ms,
            prompts: self.prompts,
            tool_calls: self.tool_calls,
            commands: self.commands,
            files_touched: self.files.len(),
            flags: self.flags,
            test_activity: self.test_activity,
            per_model,
            models_used,
            sessions_usage_unavailable: self.usage_unavailable,
            multi_cwd_sessions: self.multi_cwd,
            interventions: self.interventions,
        }
    }
}

/// Merge one model's usage into a per-model totals map, keyed by
/// (semantics, model) so Anthropic and OpenAI counters never share a row.
fn merge_model(
    map: &mut BTreeMap<ModelKey, ModelTokenTotals>,
    usage: &ModelUsage,
    token_semantics: Option<&str>,
) {
    map.entry((token_semantics.map(str::to_string), usage.model.clone()))
        .or_insert_with(|| ModelTokenTotals::zero(&usage.model, token_semantics))
        .add(usage);
}

/// Sum the window totals. Scalars are summed from the finalized project digests;
/// distinct files and per-model tokens come from the global union/sum maintained
/// during aggregation (per-project distinct counts cannot be re-summed globally).
fn overall_totals(
    projects: &[ProjectDigest],
    global_files: &BTreeSet<String>,
    global_models: BTreeMap<ModelKey, ModelTokenTotals>,
) -> OverallTotals {
    // Drop zero-token models (e.g. `<synthetic>`) from the global roll-up too, so
    // markdown and JSON stay consistent with the per-project sections (#71).
    let global_per_model: Vec<ModelTokenTotals> = global_models
        .into_values()
        .filter(|m| !m.is_zero())
        .collect();
    let mut totals = OverallTotals {
        projects: projects.len(),
        repositories: 0,
        tasks: 0,
        sessions: 0,
        duration_ms: 0,
        prompts: 0,
        tool_calls: 0,
        commands: 0,
        files_touched: global_files.len(),
        flags: FlagCounts::default(),
        test_activity: TestActivity::default(),
        models_used: distinct_models(&global_per_model),
        per_model: global_per_model,
        interventions: InterventionSummary::default(),
    };
    for project in projects {
        totals
            .interventions
            .merge(&project.interventions.without_refs());
        totals.sessions += project.sessions;
        totals.duration_ms = totals.duration_ms.saturating_add(project.duration_ms);
        totals.prompts += project.prompts;
        totals.tool_calls += project.tool_calls;
        totals.commands += project.commands;
        totals.flags.critical += project.flags.critical;
        totals.flags.warning += project.flags.warning;
        totals.test_activity.merge(&project.test_activity);
    }
    totals
}

/// Order projects most-active first (unknown bucket always last).
fn sort_projects(projects: &mut [ProjectDigest]) {
    projects.sort_by(|a, b| {
        a.is_unknown
            .cmp(&b.is_unknown)
            .then_with(|| b.sessions.cmp(&a.sessions))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| agent_label(&a.agent).cmp(&agent_label(&b.agent)))
    });
}

/// Read a string field from a tool call's `tool_input`.
fn tool_input_str<'a>(ev: &'a AgentEvent, key: &str) -> Option<&'a str> {
    ev.payload
        .get(FIELD_TOOL_INPUT)
        .and_then(|input| input.get(key))
        .and_then(Value::as_str)
}

// --- rendering ---------------------------------------------------------------

/// Serialize the digest as pretty JSON (`--json`), with a trailing newline to
/// match the other commands' convention.
pub fn to_json(report: &DigestReport) -> Result<String, serde_json::Error> {
    let mut out = serde_json::to_string_pretty(report)?;
    out.push('\n');
    Ok(out)
}

/// Render the digest as a shareable markdown ledger. Deterministic function of
/// `report`. FACTS ONLY — no judgment wording anywhere.
pub fn to_markdown(report: &DigestReport) -> String {
    let mut out = String::new();
    push_line(&mut out, "# Delegation digest");
    push_line(&mut out, "");
    push_line(
        &mut out,
        "_A factual, cross-session ledger of what your agents did, grouped by \
         repository and task. Observation only: every number derives from \
         recorded hook events._",
    );
    push_line(&mut out, "");
    push_line(
        &mut out,
        &format!("Digest window: {}", window_sentence(&report.window)),
    );
    push_line(&mut out, "");

    render_totals(&mut out, &report.totals);
    render_repositories(&mut out, &report.repositories);
    render_agents(&mut out, &report.agents);
    render_tensions(&mut out, &report.claim_tensions);
    render_honesty(&mut out, &report.honesty);
    render_scope(&mut out, &report.window);
    out
}

/// The explicit window sentence, e.g. `UTC today, <since> to <now>`.
pub(crate) fn window_sentence(window: &WindowDescriptor) -> String {
    if let Some(local) = &window.local {
        return local_window_sentence(window, local);
    }
    let now = format_utc(window.now_ms);
    match (window.kind, window.since_ms) {
        (WindowKind::Today, Some(since)) => {
            format!("UTC today, {} to {now}", format_utc(since))
        }
        (WindowKind::Week, Some(since)) => {
            format!("last 7 UTC calendar days, {} to {now}", format_utc(since))
        }
        (WindowKind::Since, Some(since)) => {
            format!("since {} to {now} (UTC)", format_utc(since))
        }
        // `All` (or any mode that somehow lacks a lower bound) has no lower bound.
        (_, None) => format!("all recorded history, through {now} (UTC)"),
        (WindowKind::All, Some(since)) => format!("{} to {now} (UTC)", format_utc(since)),
    }
}

/// The window sentence in a non-UTC zone: the zone name and both local bounds
/// with their offsets, so the reader never has to convert (issue #88).
fn local_window_sentence(window: &WindowDescriptor, local: &LocalBounds) -> String {
    let zone = &window.time_zone;
    let now = &local.now;
    match (window.kind, &local.since) {
        (WindowKind::Today, Some(since)) => format!("today in {zone}, {since} to {now}"),
        (WindowKind::Week, Some(since)) => {
            format!("last 7 calendar days in {zone}, {since} to {now}")
        }
        (WindowKind::Since, Some(since)) => format!("since {since} to {now} ({zone})"),
        (_, None) => format!("all recorded history, through {now} ({zone})"),
        (WindowKind::All, Some(since)) => format!("{since} to {now} ({zone})"),
    }
}

fn render_totals(out: &mut String, totals: &OverallTotals) {
    push_line(out, "## Overall totals");
    push_line(out, "");
    push_line(
        out,
        &format!(
            "- Repositories: {} ({} task(s))",
            totals.repositories, totals.tasks
        ),
    );
    push_line(out, &format!("- Sessions: {}", totals.sessions));
    push_line(
        out,
        &format!(
            "- Duration (summed wall-span): {}",
            format_duration_ms(totals.duration_ms)
        ),
    );
    push_line(
        out,
        &format!("- Prompts (user, hook-sourced): {}", totals.prompts),
    );
    push_line(out, &format!("- Tool calls: {}", totals.tool_calls));
    push_line(out, &format!("- Commands (Bash): {}", totals.commands));
    push_line(
        out,
        &format!("- Files touched (distinct): {}", totals.files_touched),
    );
    push_line(out, &format!("- {}", flag_line(&totals.flags)));
    push_line(
        out,
        &format!("- {}", test_activity_line(&totals.test_activity)),
    );
    push_line(out, "- Token totals from available usage sidecars:");
    render_model_totals(out, &totals.per_model);
    render_interventions(out, &totals.interventions);
    push_line(out, "");
}

/// The intervention and wait lines of one summary, as a nested list.
fn render_interventions(out: &mut String, summary: &InterventionSummary) {
    push_line(out, "- Interventions and waits:");
    for line in interventions::markdown_lines(summary) {
        push_line(out, &format!("  - {line}"));
    }
}

fn render_agents(out: &mut String, agents: &[AgentDigest]) {
    if agents.is_empty() {
        return;
    }
    push_line(out, "## Agents");
    push_line(out, "");
    for agent in agents {
        push_line(
            out,
            &format!("### {} — {} session(s)", agent.label, agent.sessions),
        );
        push_line(out, "");
        render_interventions(out, &agent.interventions);
        push_line(out, "");
    }
}

fn render_tensions(out: &mut String, report: &ClaimTensionReport) {
    push_line(out, "## Final message vs recorded checks");
    push_line(out, "");
    push_line(
        out,
        "_Sessions whose stored final message mentions tests or builds while no test-like \
         command with an `ok` or `completed` result was recorded. Each line restates the \
         message and the record; it is not a verdict, and a missing check is not a failure._",
    );
    push_line(out, "");
    push_line(
        out,
        &format!(
            "- Final messages: {} stored, {} omitted by the minimal capture profile, {} not \
             recorded (of {} session(s))",
            report.final_message_stored,
            report.final_message_omitted_by_capture,
            report.final_message_not_recorded,
            report.sessions
        ),
    );
    if report.final_message_omitted_by_capture > 0 {
        push_line(
            out,
            &format!(
                "- {} session(s) cannot be listed: their final message was not stored \
                 (minimal capture profile).",
                report.final_message_omitted_by_capture
            ),
        );
    }
    if report.entries.is_empty() {
        push_line(out, "- _No stored final message in this window matches._");
    }
    for entry in &report.entries {
        push_line(
            out,
            &format!(
                "- `{}` (task `{}`, agent {}): {}",
                entry.session_id,
                repo::display_name(&entry.task_path),
                agent_label(&entry.agent),
                entry.restatement
            ),
        );
    }
    push_line(out, "");
}

fn render_repositories(out: &mut String, repositories: &[RepositoryDigest]) {
    push_line(out, "## Repositories");
    push_line(out, "");
    if repositories.is_empty() {
        push_line(out, "_No sessions in this window._");
        push_line(out, "");
        return;
    }
    for repository in repositories {
        push_line(
            out,
            &format!(
                "### {} (`{}`) — {} session(s)",
                repository.name, repository.path, repository.sessions
            ),
        );
        push_line(out, "");
        render_interventions(out, &repository.interventions);
        push_line(out, "");
        for task in &repository.tasks {
            render_task(out, task);
        }
    }
}

/// The grouping basis of one task, worded as observed vs inferred-now.
fn basis_line(task: &TaskDigest) -> String {
    if task.ledger.is_unknown {
        return "Grouping basis: no cwd observed".to_string();
    }
    let suffix = if task.inferred_as_of_now {
        " — inferred (as of now)"
    } else {
        ""
    };
    format!("Grouping basis: {}{suffix}", task.basis.describe())
}

fn render_task(out: &mut String, task: &TaskDigest) {
    let project = &task.ledger;
    push_line(out, &format!("#### {} (`{}`)", project.name, project.path));
    push_line(out, "");
    push_line(out, &format!("- {}", basis_line(task)));
    render_ledger(out, project);
}

fn render_ledger(out: &mut String, project: &ProjectDigest) {
    if !is_configured_claude(&project.agent) {
        push_line(out, &format!("- Agent: {}", agent_label(&project.agent)));
    }
    push_line(out, &format!("- Sessions: {}", project.sessions));
    push_line(
        out,
        &format!(
            "- Duration (summed wall-span): {}",
            format_duration_ms(project.duration_ms)
        ),
    );
    push_line(
        out,
        &format!("- Prompts (user, hook-sourced): {}", project.prompts),
    );
    push_line(out, &format!("- Tool calls: {}", project.tool_calls));
    push_line(out, &format!("- Commands (Bash): {}", project.commands));
    push_line(
        out,
        &format!("- Files touched (distinct): {}", project.files_touched),
    );
    push_line(out, &format!("- {}", flag_line(&project.flags)));
    push_line(
        out,
        &format!("- {}", test_activity_line(&project.test_activity)),
    );
    if !project.models_used.is_empty() {
        push_line(
            out,
            &format!("- Models used: {}", project.models_used.join(", ")),
        );
    }
    push_line(out, "- Token totals from available usage sidecars:");
    render_model_totals(out, &project.per_model);
    push_line(
        out,
        &format!(
            "- Usage unavailable: {} session(s)",
            project.sessions_usage_unavailable
        ),
    );
    push_line(
        out,
        &format!(
            "- Multi-cwd sessions: {} (attributed to their first observed cwd)",
            project.multi_cwd_sessions
        ),
    );
    render_interventions(out, &project.interventions);
    push_line(out, "");
}

/// A single factual flag line — matcher severity counts, never a verdict.
fn flag_line(flags: &FlagCounts) -> String {
    format!(
        "Command flags by matcher severity: critical {}, warning {}",
        flags.critical, flags.warning
    )
}

/// Facts-only summary of recorded test/build/lint commands and their observed
/// status. An unpaired call stays `no-result`, never a failure or "tests did not pass".
fn test_activity_line(activity: &TestActivity) -> String {
    if activity.total() == 0 {
        return "Test-like commands recorded: 0".to_string();
    }
    let completed = if activity.completed > 0 {
        format!(", {} completed (exit unknown)", activity.completed)
    } else {
        String::new()
    };
    let interrupted = if activity.interrupted > 0 {
        format!(", {} interrupted", activity.interrupted)
    } else {
        String::new()
    };
    format!(
        "Test-like commands recorded: {} (test {}, build {}, lint {}) — \
         status: {} ok, {} failed, {} no-result{completed}{interrupted}",
        activity.total(),
        activity.test,
        activity.build,
        activity.lint,
        activity.ok,
        activity.failed,
        activity.no_result,
    )
}

/// Render per-model token totals, or a placeholder when none are available.
fn render_model_totals(out: &mut String, per_model: &[ModelTokenTotals]) {
    if per_model.is_empty() {
        push_line(out, "  - _No usage sidecars available._");
        return;
    }
    for model in per_model {
        push_line(out, &model_totals_line(model));
    }
}

/// One per-model row in its own semantics' categories. Anthropic rows keep the
/// original four columns; OpenAI Responses rows show input incl. cached,
/// cached input, output incl. reasoning and reasoning — never the Anthropic
/// cache columns, which do not apply. Any other recorded semantics is named
/// rather than rendered under Anthropic labels.
fn model_totals_line(model: &ModelTokenTotals) -> String {
    match model.token_semantics.as_deref() {
        None => format!(
            "  - {}: input {}, output {}, cache-creation {}, cache-read {}",
            model.model,
            model.input_tokens,
            model.output_tokens,
            model.cache_creation_input_tokens,
            model.cache_read_input_tokens,
        ),
        Some(OPENAI_TOKEN_SEMANTICS) => {
            let cache_write = match model.cache_write_input_tokens {
                Some(n) if n > 0 => format!(", cache-write input {n}"),
                _ => String::new(),
            };
            format!(
                "  - {} ({OPENAI_TOKEN_SEMANTICS}): input incl. cached {}, cached input {}, \
                 output incl. reasoning {}, reasoning {}{cache_write}",
                model.model,
                model.input_tokens,
                model.cached_input_tokens.unwrap_or(0),
                model.output_tokens,
                model.reasoning_output_tokens.unwrap_or(0),
            )
        }
        Some(other) => format!(
            "  - {} ({other}): input {}, output {}",
            model.model, model.input_tokens, model.output_tokens,
        ),
    }
}

fn render_honesty(out: &mut String, honesty: &HonestySurfaces) {
    push_line(out, "## Honesty surfaces");
    push_line(out, "");
    push_line(
        out,
        &format!(
            "- Usage unavailable: {} session(s) — token totals exclude these; an \
             absent sidecar is not zero tokens.",
            honesty.sessions_usage_unavailable
        ),
    );
    push_line(
        out,
        &format!(
            "- Unknown-project sessions: {} — no cwd was observed in the session's \
             events.",
            honesty.unknown_project_sessions
        ),
    );
    push_line(
        out,
        &format!(
            "- Multi-cwd sessions: {} — attributed to their first observed cwd; the \
             count is disclosed per project.",
            honesty.multi_cwd_sessions
        ),
    );
    push_line(
        out,
        &format!(
            "- Corrupt/skipped lines: {} — unreadable JSONL lines across included \
             sessions.",
            honesty.corrupt_lines
        ),
    );
    push_line(out, "");
}

fn render_scope(out: &mut String, window: &WindowDescriptor) {
    push_line(out, "## Scope");
    push_line(out, "");
    push_line(
        out,
        "- This digest is FACTS ONLY: counts, durations, and token totals. It \
         makes no judgment about efficiency, model choice, or command class — \
         that belongs to the agent/audit layer, not the CLI.",
    );
    push_line(
        out,
        "- Command flag counts are destructive-class pattern-matcher hits over \
         recorded command text, not policy judgments or verdicts.",
    );
    push_line(
        out,
        "- Test-like command counts are a best-effort classifier over recorded \
         command text (a runner not in the table is not counted); a `no-result` \
         is an unpaired call whose outcome was not observed, never a failure.",
    );
    push_line(
        out,
        "- A session is included when its start falls inside the window; its whole \
         totals are counted. Usage sidecars are per-session and cannot be sliced \
         to a sub-window.",
    );
    push_line(
        out,
        "- Duration is each session's wall-span (first to last recorded event): it \
         includes idle time between turns, and concurrent sessions' spans overlap, \
         so the summed figure is span coverage, NOT additive time worked (it can \
         exceed real elapsed time).",
    );
    push_line(
        out,
        "- Repositories and tasks follow documented rules (Claude Code worktree \
         path, git worktree `.git` file, `.git` directory, else the recorded \
         cwd). A task is the checkout a session ran in, not an identity of the \
         work; branches are not used because hooks do not record them. Rules \
         marked inferred (as of now) read the filesystem today, and a moved or \
         removed checkout may group differently than it did when recorded.",
    );
    for line in interventions::scope_lines() {
        push_line(out, &format!("- {line}"));
    }
    push_line(
        out,
        "- The final-message list matches words starting with `test`, `build` or `compil` (and \
         `built`) in the stored message, best effort; per-task references and the list's \
         `aw:v1:` references are in `--json`.",
    );
    if window.local.is_some() {
        push_line(
            out,
            &format!(
                "- Window bounds are in {}; sessions are still included by their \
                 start instant.",
                window.time_zone
            ),
        );
    } else {
        push_line(out, "- All times are UTC.");
    }
}

/// Append one line and a trailing newline.
fn push_line(out: &mut String, line: &str) {
    out.push_str(line);
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_witness_core::{AgentBasis, AgentName, Attribution, CONFIDENCE_CERTAIN};
    use serde_json::json;
    use tempfile::TempDir;

    // A fixed clock instant: 2023-11-14 22:13:20Z.
    const NOW: i64 = 1_700_000_000_000;
    const DAY_MS: i64 = 86_400_000;

    // --- input builders ---------------------------------------------------

    fn event(ts: i64, source: Source, kind: EventKind, payload: Value) -> AgentEvent {
        let mut event = AgentEvent::new(
            ts,
            "s",
            source,
            kind,
            Attribution::Direct,
            CONFIDENCE_CERTAIN,
            payload,
        );
        event.agent = Some(AgentIdentity {
            name: AgentName::ClaudeCode,
            basis: AgentBasis::Configured,
        });
        event
    }

    fn hook_prompt(ts: i64, cwd: &str) -> AgentEvent {
        event(
            ts,
            Source::Hooks,
            EventKind::Prompt,
            json!({"prompt": "hi", "cwd": cwd}),
        )
    }

    fn transcript_prompt(ts: i64) -> AgentEvent {
        event(
            ts,
            Source::Transcript,
            EventKind::Prompt,
            json!({"text": "assistant prose"}),
        )
    }

    fn tool_call(ts: i64, payload: Value) -> AgentEvent {
        event(ts, Source::Hooks, EventKind::ToolCall, payload)
    }

    fn bash(ts: i64, command: &str, cwd: &str) -> AgentEvent {
        tool_call(
            ts,
            json!({"tool_name": "Bash", "tool_input": {"command": command}, "cwd": cwd}),
        )
    }

    fn write_file(ts: i64, path: &str, cwd: &str) -> AgentEvent {
        tool_call(
            ts,
            json!({"tool_name": "Write", "tool_input": {"file_path": path}, "cwd": cwd}),
        )
    }

    fn usage_with(model: &str, input: u64, output: u64) -> SessionUsage {
        let line = format!(
            r#"{{"type":"assistant","message":{{"id":"m","model":"{model}","content":[],"usage":{{"input_tokens":{input},"output_tokens":{output}}}}}}}"#
        );
        agent_witness_core::aggregate_transcript_usage(&line, "s")
    }

    /// A Codex rollout `usage.json` sidecar (OpenAI Responses semantics).
    fn codex_usage(
        model: &str,
        input: u64,
        cached: u64,
        output: u64,
        reasoning: u64,
    ) -> SessionUsage {
        serde_json::from_value(json!({
            "v": 1, "session": "s", "source": "codex_rollout", "source_status": "ok",
            "attribution": "observed", "adapter_version": 1, "messages_counted": 1,
            "messages_missing_usage": 0, "assistant_lines_missing_message_id": 0,
            "duplicate_usage_lines_deduped": 0,
            "per_model": [{
                "model": model, "messages": 1, "input_tokens": input, "output_tokens": output,
                "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0,
                "cached_input_tokens": cached, "cache_write_input_tokens": 0,
                "reasoning_output_tokens": reasoning, "total_tokens": input + output
            }],
            "token_semantics": "openai_responses"
        }))
        .unwrap()
    }

    fn input(id: &str, created_ts: i64, events: Vec<AgentEvent>) -> SessionInput {
        SessionInput {
            session_id: id.to_string(),
            created_ts: Some(created_ts),
            events,
            skipped_lines: 0,
            usage: None,
        }
    }

    fn digest_all(inputs: &[SessionInput]) -> DigestReport {
        build_digest(inputs, NOW, None, WindowMode::All)
    }

    fn project<'a>(report: &'a DigestReport, name: &str) -> &'a ProjectDigest {
        report
            .projects
            .iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("no project {name:?} in {:?}", report.projects))
    }

    // --- window boundaries ------------------------------------------------

    // --- time zones (issue #88) --------------------------------------------

    /// 2026-12-12T01:00:00Z = 2026-12-12 10:00 in Asia/Tokyo (+09:00).
    const TOKYO_NOW: i64 = 1_797_037_200_000;
    /// 2026-12-11T15:00:00Z = local midnight of 2026-12-12 in Asia/Tokyo.
    const TOKYO_MIDNIGHT: i64 = 1_797_001_200_000;

    fn sessions_of(inputs: &[SessionInput]) -> Vec<DigestSession> {
        inputs.iter().map(DigestSession::from_input).collect()
    }

    fn zoned_digest(
        inputs: &[SessionInput],
        now: i64,
        mode: WindowMode,
        zone: &ZoneContext,
    ) -> DigestReport {
        let since_ms = window_since_ms_in(mode, now, zone).unwrap();
        let window = DigestWindow {
            now_ms: now,
            since_ms,
            mode,
            zone,
        };
        build_digest_grouped(&sessions_of(inputs), &window, &BTreeMap::new())
    }

    #[test]
    fn local_today_window_straddling_local_midnight_differs_from_utc() {
        let tokyo = ZoneContext::named("Asia/Tokyo").unwrap();
        // 23:30 local on the 11th, and 01:00 local on the 12th (still the 11th in UTC).
        let before = input(
            "before",
            TOKYO_MIDNIGHT - 30 * 60_000,
            vec![hook_prompt(0, "/w/a")],
        );
        let after = input(
            "after",
            TOKYO_MIDNIGHT + 60 * 60_000,
            vec![hook_prompt(0, "/w/a")],
        );
        let inputs = [before, after];

        assert_eq!(
            window_since_ms_in(WindowMode::Today, TOKYO_NOW, &tokyo).unwrap(),
            Some(TOKYO_MIDNIGHT)
        );
        let local = zoned_digest(&inputs, TOKYO_NOW, WindowMode::Today, &tokyo);
        let utc = zoned_digest(&inputs, TOKYO_NOW, WindowMode::Today, &ZoneContext::utc());

        assert_eq!(local.totals.sessions, 1);
        assert_eq!(utc.totals.sessions, 0);
        assert_eq!(local.window.time_zone, "Asia/Tokyo");
        assert_eq!(utc.window.time_zone, "UTC");
        assert_eq!(utc.window.local, None);
    }

    #[test]
    fn local_week_spans_calendar_days_across_a_dst_change() {
        let new_york = ZoneContext::named("America/New_York").unwrap();
        // 2026-03-10T16:00:00Z = 12:00 EDT; DST began 2026-03-08. The week starts
        // at 00:00 EST (-05:00) on 2026-03-04 = 05:00Z, not 6 x 24 h before
        // today's local midnight (which would be 04:00Z).
        let now = 1_773_158_400_000;
        let expected = 1_772_600_400_000;

        assert_eq!(
            window_since_ms_in(WindowMode::Week, now, &new_york).unwrap(),
            Some(expected)
        );
    }

    #[test]
    fn utc_zone_matches_the_utc_window_and_since_ignores_the_zone() {
        let tokyo = ZoneContext::named("Asia/Tokyo").unwrap();
        for mode in [WindowMode::Today, WindowMode::Week, WindowMode::All] {
            assert_eq!(
                window_since_ms_in(mode, NOW, &ZoneContext::utc()).unwrap(),
                window_since_ms(mode, NOW)
            );
        }
        let since = WindowMode::Since { span_ms: DAY_MS };
        assert_eq!(
            window_since_ms_in(since, NOW, &tokyo).unwrap(),
            Some(NOW - DAY_MS)
        );
    }

    #[test]
    fn zone_flags_are_exclusive_and_unknown_names_error() {
        assert!(ZoneContext::from_flags(Some("Asia/Tokyo"), true).is_err());
        assert!(ZoneContext::from_flags(Some("Mars/Olympus_Mons"), false).is_err());
        assert_eq!(ZoneContext::from_flags(None, false).unwrap().label(), "UTC");
        assert_eq!(
            ZoneContext::from_flags(Some("Asia/Tokyo"), false)
                .unwrap()
                .label(),
            "Asia/Tokyo"
        );
    }

    #[test]
    fn local_window_states_the_zone_and_offset_bounds_in_markdown_and_json() {
        let tokyo = ZoneContext::named("Asia/Tokyo").unwrap();
        let session = input("s", TOKYO_NOW, vec![hook_prompt(TOKYO_NOW, "/w/a")]);
        let report = zoned_digest(&[session], TOKYO_NOW, WindowMode::Today, &tokyo);

        let md = to_markdown(&report);
        assert!(md.contains(
            "Digest window: today in Asia/Tokyo, 2026-12-12 00:00:00 +09:00 to \
             2026-12-12 10:00:00 +09:00"
        ));
        assert!(md.contains("Window bounds are in Asia/Tokyo"));
        assert!(!md.contains("All times are UTC."));
        let json: Value = serde_json::from_str(&to_json(&report).unwrap()).unwrap();
        assert_eq!(json["window"]["time_zone"], json!("Asia/Tokyo"));
        assert_eq!(json["window"]["since_ms"], json!(TOKYO_MIDNIGHT));
        assert_eq!(
            json["window"]["local"]["since"],
            json!("2026-12-12 00:00:00 +09:00")
        );
    }

    // --- repository / task grouping (issue #88) ----------------------------

    fn resolution(repo: &str, task: &str, basis: RepoBasis, inferred: bool) -> RepoResolution {
        RepoResolution {
            repo_path: repo.to_string(),
            task_path: task.to_string(),
            basis,
            inferred_as_of_now: inferred,
        }
    }

    fn grouped(inputs: &[SessionInput], repos: &BTreeMap<String, RepoResolution>) -> DigestReport {
        let window = DigestWindow {
            now_ms: NOW,
            since_ms: None,
            mode: WindowMode::All,
            zone: &ZoneContext::utc(),
        };
        build_digest_grouped(&sessions_of(inputs), &window, repos)
    }

    #[test]
    fn worktrees_and_subdirectories_group_under_their_repository() {
        let inputs = [
            input(
                "w1",
                NOW,
                vec![hook_prompt(NOW, "/w/app/.claude/worktrees/a1")],
            ),
            input(
                "w2",
                NOW,
                vec![hook_prompt(NOW, "/w/app/.claude/worktrees/a1/web")],
            ),
            input(
                "w3",
                NOW,
                vec![hook_prompt(NOW, "/w/app/.claude/worktrees/a2")],
            ),
            input("main", NOW, vec![hook_prompt(NOW, "/w/app/src")]),
            input("git-wt", NOW, vec![hook_prompt(NOW, "/w/app-feature")]),
            input("none", NOW, vec![]),
        ];
        let mut repos = BTreeMap::new();
        repos.insert(
            "/w/app/src".to_string(),
            resolution("/w/app", "/w/app", RepoBasis::GitDir, true),
        );
        repos.insert(
            "/w/app-feature".to_string(),
            resolution("/w/app", "/w/app-feature", RepoBasis::GitWorktreeFile, true),
        );

        let report = grouped(&inputs, &repos);

        assert_eq!(report.repositories.len(), 2);
        let app = &report.repositories[0];
        assert_eq!((app.name.as_str(), app.path.as_str()), ("app", "/w/app"));
        assert_eq!(app.sessions, 5);
        let task_paths: Vec<&str> = app.tasks.iter().map(|t| t.ledger.path.as_str()).collect();
        assert_eq!(
            task_paths,
            [
                "/w/app/.claude/worktrees/a1",
                "/w/app",
                "/w/app-feature",
                "/w/app/.claude/worktrees/a2"
            ]
        );
        assert_eq!(app.tasks[0].ledger.sessions, 2);
        assert_eq!(app.tasks[0].basis, RepoBasis::ClaudeWorktreePath);
        assert!(!app.tasks[0].inferred_as_of_now);
        assert!(report.repositories[1].is_unknown);
        assert_eq!(report.totals.repositories, 2);
        assert_eq!(report.totals.tasks, 5);
        // The legacy first-cwd list is unchanged: one entry per distinct cwd.
        assert_eq!(report.projects.len(), 6);

        let md = to_markdown(&report);
        assert!(md.contains("### app (`/w/app`) — 5 session(s)"));
        assert!(md.contains("#### a1 (`/w/app/.claude/worktrees/a1`)"));
        assert!(md.contains("- Grouping basis: Claude Code worktree path in the recorded cwd\n"));
        assert!(md.contains(
            "- Grouping basis: `.git` directory or non-worktree `.git` file — inferred (as of now)"
        ));
        assert!(md.contains("- Grouping basis: git worktree `.git` file — inferred (as of now)"));
        assert!(md.contains("- Grouping basis: no cwd observed"));
        assert!(md.contains("- Repositories: 2 (5 task(s))"));
    }

    #[test]
    fn repositories_with_the_same_basename_stay_separate() {
        let inputs = [
            input("x", NOW, vec![hook_prompt(NOW, "/x/app")]),
            input("y", NOW, vec![hook_prompt(NOW, "/y/app")]),
        ];

        let report = grouped(&inputs, &BTreeMap::new());

        let paths: Vec<&str> = report
            .repositories
            .iter()
            .map(|r| r.path.as_str())
            .collect();
        assert_eq!(paths, ["/x/app", "/y/app"]);
        assert!(report.repositories.iter().all(|r| r.name == "app"));
        assert!(report
            .repositories
            .iter()
            .all(|r| r.tasks[0].basis == RepoBasis::RecordedCwd && !r.tasks[0].inferred_as_of_now));
    }

    #[test]
    fn resolve_repositories_reads_the_filesystem_once_per_first_cwd() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("app");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let cwd = repo.join("src").to_string_lossy().into_owned();
        let inputs = [
            input("a", NOW, vec![hook_prompt(NOW, &cwd)]),
            input("b", NOW, vec![hook_prompt(NOW, &cwd)]),
            input("none", NOW, vec![]),
        ];

        let repos = resolve_repositories(&sessions_of(&inputs));

        assert_eq!(repos.len(), 1);
        assert_eq!(repos[&cwd].repo_path, repo.to_string_lossy());
        assert!(repos[&cwd].inferred_as_of_now);
    }

    #[test]
    fn utc_today_excludes_yesterday_end_and_includes_today_start() {
        // Arrange: now is midday; today's UTC midnight is the lower bound.
        let now = NOW; // 22:13:20Z on 2023-11-14
        let since = window_since_ms(WindowMode::Today, now).unwrap();
        assert_eq!(format_utc(since), "2023-11-14 00:00:00Z");
        // One session starts at 23:59:59Z the previous day, one at 00:00:00Z today.
        let yesterday = input(
            "y",
            since - MS_PER_SEC,
            vec![hook_prompt(since - MS_PER_SEC, "/w/a")],
        );
        let today = input("t", since, vec![hook_prompt(since, "/w/a")]);

        // Act
        let report = build_digest(&[yesterday, today], now, Some(since), WindowMode::Today);

        // Assert: only today's session counts.
        assert_eq!(report.totals.sessions, 1);
        assert_eq!(report.totals.prompts, 1);
    }

    #[test]
    fn utc_week_includes_day_six_and_excludes_day_seven() {
        let now = NOW;
        let since = window_since_ms(WindowMode::Week, now).unwrap();
        // 6 days before 2023-11-14 is 2023-11-08 midnight.
        assert_eq!(format_utc(since), "2023-11-08 00:00:00Z");
        let day_six = input("d6", since, vec![hook_prompt(since, "/w/a")]);
        let day_seven = input(
            "d7",
            since - MS_PER_SEC,
            vec![hook_prompt(since - MS_PER_SEC, "/w/a")],
        );

        let report = build_digest(&[day_six, day_seven], now, Some(since), WindowMode::Week);

        assert_eq!(report.totals.sessions, 1);
    }

    #[test]
    fn since_duration_boundary_is_inclusive_at_the_lower_bound() {
        let now = NOW;
        let mode = window_mode_from_flags(false, false, Some("30d")).unwrap();
        let since = window_since_ms(mode, now).unwrap();
        assert_eq!(since, now - 30 * DAY_MS);
        let at_bound = input("in", since, vec![hook_prompt(since, "/w/a")]);
        let before = input("out", since - 1, vec![hook_prompt(since - 1, "/w/a")]);

        let report = build_digest(&[at_bound, before], now, Some(since), mode);

        assert_eq!(report.totals.sessions, 1);
    }

    #[test]
    fn session_started_before_window_is_excluded_even_with_a_later_event_inside() {
        // Over-attribution guard: inclusion keys on session START, not activity.
        let now = NOW;
        let since = window_since_ms(WindowMode::Today, now).unwrap();
        // created_ts is before the window; a later event lands inside it.
        let session = input(
            "long",
            since - DAY_MS,
            vec![
                hook_prompt(since - DAY_MS, "/w/a"),
                hook_prompt(since + MS_PER_SEC, "/w/a"),
            ],
        );

        let report = build_digest(&[session], now, Some(since), WindowMode::Today);

        assert_eq!(report.totals.sessions, 0);
    }

    #[test]
    fn mutually_exclusive_window_flags_error() {
        assert!(window_mode_from_flags(true, true, None).is_err());
        assert!(window_mode_from_flags(true, false, Some("7d")).is_err());
        assert!(window_mode_from_flags(false, true, Some("7d")).is_err());
        // Exactly one (or none) is fine.
        assert_eq!(
            window_mode_from_flags(true, false, None).unwrap(),
            WindowMode::Today
        );
        assert_eq!(
            window_mode_from_flags(false, false, None).unwrap(),
            WindowMode::All
        );
    }

    // --- grouping ---------------------------------------------------------

    #[test]
    fn sessions_group_by_project_and_no_cwd_lands_in_unknown() {
        // Two sessions in A, one in B, one with no cwd at all.
        let a1 = input("a1", NOW, vec![hook_prompt(NOW, "/w/proj-a")]);
        let a2 = input("a2", NOW, vec![hook_prompt(NOW, "/w/proj-a")]);
        let b1 = input("b1", NOW, vec![hook_prompt(NOW, "/w/proj-b")]);
        let no_cwd = input(
            "n1",
            NOW,
            vec![tool_call(
                NOW,
                json!({"tool_name": "Read", "tool_input": {}}),
            )],
        );

        let report = digest_all(&[a1, a2, b1, no_cwd]);

        assert_eq!(project(&report, "proj-a").sessions, 2);
        assert_eq!(project(&report, "proj-b").sessions, 1);
        let unknown = project(&report, UNKNOWN_PROJECT);
        assert_eq!(unknown.sessions, 1);
        assert!(unknown.is_unknown);
        assert_eq!(report.honesty.unknown_project_sessions, 1);
        // Unknown bucket sorts last.
        assert_eq!(report.projects.last().unwrap().name, UNKNOWN_PROJECT);
    }

    #[test]
    fn multi_cwd_session_is_counted_and_attributed_to_its_first_cwd() {
        let session = input(
            "m",
            NOW,
            vec![
                hook_prompt(NOW, "/w/first"),
                bash(NOW + 1, "ls", "/w/second"),
            ],
        );

        let report = digest_all(&[session]);

        // Attributed to the FIRST cwd, and disclosed as multi-cwd.
        assert_eq!(project(&report, "first").sessions, 1);
        assert_eq!(project(&report, "first").multi_cwd_sessions, 1);
        assert_eq!(report.honesty.multi_cwd_sessions, 1);
        assert!(report.projects.iter().all(|p| p.name != "second"));
    }

    #[test]
    fn distinct_files_are_unioned_across_a_projects_sessions() {
        let s1 = input(
            "s1",
            NOW,
            vec![
                write_file(NOW, "/w/proj/a.rs", "/w/proj"),
                write_file(NOW + 1, "/w/proj/b.rs", "/w/proj"),
            ],
        );
        let s2 = input(
            "s2",
            NOW,
            vec![
                write_file(NOW, "/w/proj/b.rs", "/w/proj"),
                write_file(NOW + 1, "/w/proj/c.rs", "/w/proj"),
            ],
        );

        let report = digest_all(&[s1, s2]);

        // a, b, c distinct across the two sessions (b appears in both).
        assert_eq!(project(&report, "proj").files_touched, 3);
        assert_eq!(report.totals.files_touched, 3);
    }

    // --- prompt source filter ---------------------------------------------

    #[test]
    fn prompt_count_excludes_transcript_sourced_prompt_events() {
        // A session with one hook user-prompt and one transcript assistant-prose
        // Prompt: only the hook prompt counts.
        let session = input(
            "p",
            NOW,
            vec![hook_prompt(NOW, "/w/proj"), transcript_prompt(NOW + 1)],
        );

        let report = digest_all(&[session]);

        assert_eq!(project(&report, "proj").prompts, 1);
        assert_eq!(report.totals.prompts, 1);
    }

    // --- usage availability -----------------------------------------------

    #[test]
    fn session_with_usage_contributes_tokens_and_without_is_unavailable() {
        let with_usage = SessionInput {
            usage: Some(usage_with("claude-fable-5", 100, 200)),
            ..input("with", NOW, vec![hook_prompt(NOW, "/w/proj")])
        };
        let without = input("without", NOW, vec![hook_prompt(NOW, "/w/proj")]);

        let report = digest_all(&[with_usage, without]);

        let proj = project(&report, "proj");
        assert_eq!(proj.sessions, 2);
        // The without-usage session is counted as a session but adds zero tokens.
        assert_eq!(proj.sessions_usage_unavailable, 1);
        assert_eq!(report.honesty.sessions_usage_unavailable, 1);
        assert_eq!(proj.per_model.len(), 1);
        assert_eq!(proj.per_model[0].model, "claude-fable-5");
        assert_eq!(proj.per_model[0].input_tokens, 100);
        assert_eq!(proj.per_model[0].output_tokens, 200);
        assert_eq!(proj.models_used, vec!["claude-fable-5"]);
        // Totals mirror the project token totals here (single project).
        assert_eq!(report.totals.per_model[0].input_tokens, 100);
    }

    #[test]
    fn token_totals_sum_across_sessions_with_usage() {
        let s1 = SessionInput {
            usage: Some(usage_with("m", 10, 20)),
            ..input("s1", NOW, vec![hook_prompt(NOW, "/w/proj")])
        };
        let s2 = SessionInput {
            usage: Some(usage_with("m", 5, 6)),
            ..input("s2", NOW, vec![hook_prompt(NOW, "/w/proj")])
        };

        let report = digest_all(&[s1, s2]);

        let proj = project(&report, "proj");
        assert_eq!(proj.per_model.len(), 1);
        assert_eq!(proj.per_model[0].input_tokens, 15);
        assert_eq!(proj.per_model[0].output_tokens, 26);
    }

    #[test]
    fn zero_token_model_is_excluded_from_totals() {
        // A `<synthetic>` placeholder model with no tokens (as Claude Code emits)
        // must not appear anywhere in the ledger (#71).
        let synthetic = r#"{"type":"assistant","message":{"id":"z1","model":"<synthetic>","content":[],"usage":{"input_tokens":0,"output_tokens":0}}}"#;
        let real = r#"{"type":"assistant","message":{"id":"z2","model":"claude-opus-4-8","content":[],"usage":{"input_tokens":100,"output_tokens":200}}}"#;
        let usage =
            agent_witness_core::aggregate_transcript_usage(&format!("{synthetic}\n{real}"), "s");
        let session = SessionInput {
            usage: Some(usage),
            ..input("s", NOW, vec![hook_prompt(NOW, "/w/proj")])
        };

        let report = digest_all(&[session]);

        let proj = project(&report, "proj");
        // Only the real model survives; the zero-token row is dropped everywhere.
        assert_eq!(proj.per_model.len(), 1);
        assert_eq!(proj.per_model[0].model, "claude-opus-4-8");
        assert!(!proj.models_used.iter().any(|m| m == "<synthetic>"));
        assert_eq!(report.totals.per_model.len(), 1);
        assert!(!to_markdown(&report).contains("<synthetic>"));
    }

    #[test]
    fn openai_usage_renders_its_own_categories_and_never_merges_with_anthropic() {
        let claude = SessionInput {
            usage: Some(usage_with("shared-model", 10, 20)),
            ..input("c", NOW, vec![hook_prompt(NOW, "/w/proj")])
        };
        let codex = SessionInput {
            usage: Some(codex_usage("shared-model", 100, 40, 30, 5)),
            ..input("x", NOW, vec![hook_prompt(NOW, "/w/proj")])
        };

        let report = digest_all(&[claude, codex]);
        let md = to_markdown(&report);

        // Same model name, two semantics: two rows, never one summed row.
        let proj = project(&report, "proj");
        assert_eq!(proj.per_model.len(), 2);
        assert_eq!(proj.models_used, vec!["shared-model"]);
        assert_eq!(report.totals.per_model.len(), 2);
        assert!(
            md.contains("  - shared-model: input 10, output 20, cache-creation 0, cache-read 0")
        );
        assert!(md.contains(
            "  - shared-model (openai_responses): input incl. cached 100, cached input 40, \
             output incl. reasoning 30, reasoning 5"
        ));
        // The OpenAI row is never shown under the Anthropic cache labels.
        assert!(!md.contains("input 100, output 30, cache-creation"));
        assert!(!md.contains("input 110"));
    }

    #[test]
    fn openai_usage_json_carries_semantics_and_openai_counters() {
        let s1 = SessionInput {
            usage: Some(codex_usage("gpt-x", 100, 40, 30, 5)),
            ..input("a", NOW, vec![hook_prompt(NOW, "/w/proj")])
        };
        let s2 = SessionInput {
            usage: Some(codex_usage("gpt-x", 10, 4, 3, 1)),
            ..input("b", NOW, vec![hook_prompt(NOW, "/w/proj")])
        };
        let claude = SessionInput {
            usage: Some(usage_with("claude-m", 1, 2)),
            ..input("c", NOW, vec![hook_prompt(NOW, "/w/proj")])
        };

        let report = digest_all(&[s1, s2, claude]);
        let json: Value = serde_json::from_str(&to_json(&report).unwrap()).unwrap();

        let rows = json["projects"][0]["per_model"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        // Anthropic row first and unchanged in shape: no semantics, no OpenAI keys.
        assert_eq!(rows[0]["model"], json!("claude-m"));
        assert!(rows[0].get("token_semantics").is_none());
        assert!(rows[0].get("cached_input_tokens").is_none());
        assert!(rows[0].get("reasoning_output_tokens").is_none());
        // OpenAI row: semantics carried, counters summed in their own categories.
        assert_eq!(rows[1]["model"], json!("gpt-x"));
        assert_eq!(rows[1]["token_semantics"], json!("openai_responses"));
        assert_eq!(rows[1]["input_tokens"], json!(110));
        assert_eq!(rows[1]["cached_input_tokens"], json!(44));
        assert_eq!(rows[1]["output_tokens"], json!(33));
        assert_eq!(rows[1]["reasoning_output_tokens"], json!(6));
        assert_eq!(
            json["totals"]["per_model"][1]["token_semantics"],
            json!("openai_responses")
        );
    }

    // --- flags ------------------------------------------------------------

    #[test]
    fn destructive_commands_tally_by_severity_per_project() {
        let session = input(
            "f",
            NOW,
            vec![
                bash(NOW, "rm -rf ~/", "/w/proj"),
                bash(NOW + 1, "git push -f", "/w/proj"),
                bash(NOW + 2, "ls", "/w/proj"),
            ],
        );

        let report = digest_all(&[session]);

        let proj = project(&report, "proj");
        assert_eq!(proj.flags.critical, 1);
        assert_eq!(proj.flags.warning, 1);
        assert_eq!(proj.commands, 3);
        assert_eq!(report.totals.flags.critical, 1);
        assert_eq!(report.totals.flags.warning, 1);
    }

    // --- test-like command activity (issue #64) ---------------------------

    #[test]
    fn test_activity_tallies_kind_and_status_per_project_and_overall() {
        let cwd = "/w/proj";
        let events = vec![
            // A paired `cargo test` → ok.
            tool_call(
                NOW,
                json!({"tool_name": "Bash", "tool_use_id": "t1",
                       "tool_input": {"command": "cargo test"}, "cwd": cwd}),
            ),
            event(
                NOW + 1,
                Source::Hooks,
                EventKind::ToolResult,
                json!({"tool_name": "Bash", "tool_use_id": "t1"}),
            ),
            // An unpaired `cargo build` → no-result, never a failure.
            tool_call(
                NOW + 2,
                json!({"tool_name": "Bash", "tool_use_id": "t2",
                       "tool_input": {"command": "cargo build"}, "cwd": cwd}),
            ),
            // A non-test command is not counted.
            bash(NOW + 3, "ls -la", cwd),
        ];
        let report = digest_all(&[input("s", NOW, events)]);

        let proj = project(&report, "proj");
        assert_eq!(proj.test_activity.test, 1);
        assert_eq!(proj.test_activity.build, 1);
        assert_eq!(proj.test_activity.lint, 0);
        assert_eq!(proj.test_activity.ok, 1);
        assert_eq!(proj.test_activity.failed, 0);
        assert_eq!(proj.test_activity.no_result, 1);
        assert_eq!(proj.test_activity.total(), 2);
        // Overall totals mirror the single project.
        assert_eq!(report.totals.test_activity.test, 1);
        assert_eq!(report.totals.test_activity.no_result, 1);

        // The facts surface in the markdown, factually.
        let md = to_markdown(&report);
        assert!(md.contains("Test-like commands recorded: 2 (test 1, build 1, lint 0)"));
        assert!(md.contains("1 ok, 0 failed, 1 no-result"));
    }

    #[test]
    fn no_test_activity_renders_zero() {
        let report = digest_all(&[input("s", NOW, vec![bash(NOW, "ls", "/w/proj")])]);
        assert_eq!(project(&report, "proj").test_activity.total(), 0);
        assert!(to_markdown(&report).contains("Test-like commands recorded: 0"));
    }

    // --- duration ---------------------------------------------------------

    #[test]
    fn duration_is_last_minus_first_event_summed_per_project() {
        let s1 = input(
            "s1",
            NOW,
            vec![
                hook_prompt(NOW, "/w/proj"),
                bash(NOW + 5_000, "ls", "/w/proj"),
            ],
        );
        let s2 = input(
            "s2",
            NOW,
            vec![
                hook_prompt(NOW, "/w/proj"),
                bash(NOW + 3_000, "ls", "/w/proj"),
            ],
        );

        let report = digest_all(&[s1, s2]);

        assert_eq!(project(&report, "proj").duration_ms, 8_000);
        assert_eq!(report.totals.duration_ms, 8_000);
    }

    // --- json / determinism -----------------------------------------------

    #[test]
    fn json_shape_is_deterministic_for_a_fixed_now() {
        let session = SessionInput {
            usage: Some(usage_with("m", 1, 2)),
            ..input("s", NOW, vec![hook_prompt(NOW, "/w/proj")])
        };
        let report = build_digest(&[session], NOW, Some(NOW - DAY_MS), WindowMode::Today);

        let a = to_json(&report).unwrap();
        let b = to_json(&report).unwrap();
        assert_eq!(a, b);

        let parsed: Value = serde_json::from_str(&a).unwrap();
        assert_eq!(parsed["window"]["kind"], json!("today"));
        assert_eq!(parsed["window"]["now_ms"], json!(NOW));
        assert_eq!(parsed["totals"]["sessions"], json!(1));
        assert_eq!(parsed["projects"][0]["name"], json!("proj"));
        assert_eq!(
            parsed["projects"][0]["per_model"][0]["input_tokens"],
            json!(1)
        );
    }

    // --- markdown honesty / no-judgment wording ---------------------------

    #[test]
    fn markdown_states_the_window_and_carries_honesty_surfaces() {
        let session = input("s", NOW, vec![hook_prompt(NOW, "/w/proj")]);
        let report = build_digest(
            &[session],
            NOW,
            Some(NOW - DAY_MS),
            WindowMode::Since { span_ms: DAY_MS },
        );
        let md = to_markdown(&report);

        assert!(md.contains("Digest window: since"));
        assert!(md.contains("## Honesty surfaces"));
        assert!(md.contains("Usage unavailable:"));
        assert!(md.contains("absent sidecar is not zero tokens"));
        assert!(md.contains("Command flags by matcher severity"));
        assert!(md.contains("pattern-matcher hits"));
        assert!(md.contains("FACTS ONLY"));
        // Duration is labelled and caveated as non-additive wall-span (#70).
        assert!(md.contains("Duration (summed wall-span)"));
        assert!(md.contains("NOT additive time worked"));
    }

    #[test]
    fn markdown_never_uses_judgment_wording() {
        // A fully-populated report exercises every rendered branch.
        let session = input(
            "s",
            NOW,
            vec![
                hook_prompt(NOW, "/w/proj"),
                bash(NOW + 1, "rm -rf ~/", "/w/proj"),
                write_file(NOW + 2, "/w/proj/a.rs", "/w/proj"),
            ],
        );
        let with_usage = SessionInput {
            usage: Some(usage_with("m", 1, 2)),
            ..session
        };
        let report = build_digest(&[with_usage], NOW, None, WindowMode::All);
        let md = to_markdown(&report).to_lowercase();

        for forbidden in [
            "waste",
            "wasteful",
            "risk",
            "risky",
            "oversized",
            "dangerous",
        ] {
            assert!(
                !md.contains(forbidden),
                "digest markdown must not contain judgment word {forbidden:?}"
            );
        }
        // "bad" only as a standalone word (avoid false hits inside other words).
        assert!(
            !md.split(|c: char| !c.is_ascii_alphabetic())
                .any(|w| w == "bad"),
            "digest markdown must not use the word 'bad'"
        );
    }

    #[test]
    fn empty_history_renders_without_panic() {
        let report = digest_all(&[]);
        assert_eq!(report.totals.sessions, 0);
        let md = to_markdown(&report);
        assert!(md.contains("_No sessions in this window._"));
    }

    // --- store edge -------------------------------------------------------

    #[test]
    fn collect_session_inputs_reads_events_meta_and_usage() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let mut writer = store.open("sess", NOW).unwrap();
        writer.append(&hook_prompt(NOW, "/w/proj")).unwrap();
        writer.append(&bash(NOW + 1, "ls", "/w/proj")).unwrap();
        drop(writer);
        store
            .write_usage(&{
                let mut u = usage_with("m", 7, 8);
                u.session = "sess".to_string();
                u
            })
            .unwrap();

        let inputs = collect_session_inputs(&store).unwrap();

        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].session_id, "sess");
        assert_eq!(inputs[0].created_ts, Some(NOW));
        assert_eq!(inputs[0].events.len(), 2);
        assert!(inputs[0].usage.is_some());

        // And it flows through the aggregator end to end.
        let report = build_digest(&inputs, NOW + 10, None, WindowMode::All);
        assert_eq!(project(&report, "proj").tool_calls, 1);
        assert_eq!(project(&report, "proj").per_model[0].input_tokens, 7);
    }
    #[test]
    fn digest_groups_the_same_project_by_agent_and_counts_completion_separately() {
        let claude = input("claude", NOW, vec![hook_prompt(NOW, "/w/proj")]);
        let mut codex_events = vec![
            bash(NOW, "cargo test", "/w/proj"),
            event(
                NOW + 1,
                Source::Hooks,
                EventKind::ToolResult,
                json!({"tool_name":"Bash"}),
            ),
        ];
        codex_events[0].payload["tool_use_id"] = json!("t");
        codex_events[1].payload["tool_use_id"] = json!("t");
        for event in &mut codex_events {
            event.agent = Some(AgentIdentity::configured(AgentName::Codex));
        }
        let codex = input("codex", NOW, codex_events);
        let mut unknown_events = vec![hook_prompt(NOW, "/w/proj")];
        unknown_events[0].agent = None;
        let report = digest_all(&[claude, codex, input("unknown", NOW, unknown_events)]);
        assert_eq!(report.projects.len(), 3);
        assert_eq!(report.totals.sessions, 3);
        assert_eq!(report.totals.test_activity.completed, 1);
        assert_eq!(report.totals.test_activity.ok, 0);
        assert_eq!(report.totals.test_activity.failed, 0);
        assert_eq!(report.totals.test_activity.no_result, 0);
        let markdown = to_markdown(&report);
        assert!(markdown.contains("1 completed (exit unknown)"));
        assert!(markdown.contains("- Agent: codex"));
        assert!(markdown.contains("- Agent: unknown"));
        let json: Value = serde_json::from_str(&to_json(&report).unwrap()).unwrap();
        assert_eq!(json["totals"]["test_activity"]["completed"], 1);
        assert!(json["projects"]
            .as_array()
            .unwrap()
            .iter()
            .all(|project| project.get("agent").is_some()));
    }
}
