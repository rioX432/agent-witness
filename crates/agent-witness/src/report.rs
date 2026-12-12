//! `agent-witness report <session>`: a shareable markdown (or `--json`) audit of
//! one recorded session — Core Value 3 (evidence you can paste into a PR/issue).
//!
//! The report is a **pure function of the recorded event data** (plus the
//! session's start time): it reads no wall-clock, so the same session always
//! renders the same bytes — the property the golden tests depend on. All times
//! shown derive from the `ts` carried on each [`AgentEvent`].
//!
//! Honesty (ADR-0002): the report never claims more than was observed. Touched
//! files and commands carry their `attribution`; an unpaired call stays
//! `no-result` (see [`crate::timeline`]); the corrupt-line
//! count is reported; and every report ends with an observation-scope
//! disclaimer stating the hooks-based limits (e.g. `bash script.sh` internals
//! are invisible). The disclaimer is mandatory — see [`OBSERVATION_SCOPE_MARKER`].
//!
//! Formats are pluggable via [`SessionExporter`] so future interop targets
//! (e.g. cursor/agent-trace, v0.2) slot in without touching the report builder.
//! v0.1 ships exactly two exporters: [`MarkdownExporter`] and [`JsonExporter`].

use agent_witness_core::{
    session_agent, session_gaps, AgentBasis, AgentEvent, AgentIdentity, AgentName, Attribution,
    CodexRolloutEvidence, RecordingGaps, SessionRead, Source,
};
use anyhow::Result;
use serde::Serialize;
use serde_json::Value;

use crate::citations::{event_ref, session_ref};
use crate::claim::{build_claim_vs_reality, ClaimVsReality};
use crate::file_refs::file_references;
use crate::flags::{flags_for_command, Flag};
use crate::timefmt::{format_duration_ms, format_offset_ms, format_utc};
use crate::timeline::{
    attach_observed_outcomes, build_timeline, tool_call_count, ObservedOutcomeView, TimelineEntry,
    OMITTED_BY_CAPTURE,
};
use agent_witness_core::capture;

/// Stable substring guaranteed to appear in every report's observation-scope
/// disclaimer (markdown body and JSON `disclaimer` array alike). Tests assert on
/// this so the honesty guarantee (ADR-0002) can never regress silently.
pub const OBSERVATION_SCOPE_MARKER: &str = "records only what";

/// `tool_input` field carrying a shell command (Bash).
const FIELD_COMMAND: &str = "command";
/// Top-level payload field wrapping a tool call's arguments.
const FIELD_TOOL_INPUT: &str = "tool_input";
/// Omission-marker name of a minimized Bash command (issue #98).
const OMITTED_COMMAND_FIELD: &str = "tool_input.command";
/// Placeholder for an absent scalar value.
const ABSENT: &str = "-";
const SCOPE_AGENT_LINE: usize = 0;
const SCOPE_RESULT_LINE: usize = 2;

/// A fully-built, format-independent session report. Serializes directly as the
/// `--json` output, and is rendered to markdown by [`MarkdownExporter`]; both
/// formats therefore carry exactly the same data.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionReport {
    pub agent: Option<AgentIdentity>,
    /// Session id this report describes.
    pub session_id: String,
    /// Citation reference for the whole session (`aw:v1:<id>`, ADR-0008);
    /// `None` when the id falls outside the citable character set.
    pub session_ref: Option<String>,
    /// Headline counts and timing.
    pub summary: Summary,
    /// Destructive-class command flags, critical-first (an incident reviewer
    /// should see these before anything else). Class-only, never intent — see
    /// [`crate::flags`]. Empty when nothing matched.
    pub flags: Vec<Flag>,
    /// The agent's final message beside the recorded execution facts (ADR-0005).
    /// `None` when there is nothing to contrast (no final message, no test-like
    /// activity). Claim-aware presentation only — never a truth verdict.
    pub claim_vs_reality: Option<ClaimVsReality>,
    /// Distinct paths referenced by recorded tool inputs, in first-seen order.
    pub touched_files: Vec<TouchedFile>,
    /// Shell commands observed via Bash `tool_input.command`, in order.
    pub commands: Vec<CommandRun>,
    /// One condensed row per timeline entry (calls paired with their results).
    pub timeline: Vec<TimelineDigestEntry>,
    /// What the record says is missing or doubtful (#97). Always present in
    /// JSON; empty means none of the listed gaps was found, not full capture.
    pub recording_gaps: RecordingGaps,
    /// Secondary Codex rollout evidence, when the opt-in adapter produced a
    /// sidecar for this session. Omitted otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_rollout: Option<RolloutSection>,
    /// Observation-scope disclaimer lines (always present; ADR-0002).
    pub disclaimer: Vec<String>,
}

/// Summary of the Codex rollout sidecar: provenance and coverage, never prose.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RolloutSection {
    /// Adapter that produced it (`codex_rollout_v1`).
    pub adapter: String,
    /// Always `observed`.
    pub attribution: Attribution,
    /// `session_meta.cli_version` values recorded in the rollout.
    pub cli_versions: Vec<String>,
    /// `turn_context.model` values recorded in the rollout.
    pub models: Vec<String>,
    /// Aborted turns recorded in the rollout (`turn_id`, `reason`).
    pub interrupts: Vec<agent_witness_core::TurnInterrupt>,
    /// Structured outcomes in the rollout.
    pub outcomes: usize,
    /// Distinct rollout call ids attached to at least one recorded hook tool
    /// call (a call id that appears on several timeline rows counts once).
    pub outcomes_matched: usize,
    /// Text-only tool outputs: exit unknown, text not parsed or stored.
    pub unstructured_outputs: usize,
    /// Rollout line accounting.
    pub lines: agent_witness_core::RolloutStats,
    /// Where the parsed field names come from and how far they are verified.
    pub format_basis: String,
    /// Set when the latest rollout read was skipped (e.g. over the byte cap);
    /// the counts above then reflect earlier reads only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_skipped: Option<agent_witness_core::RolloutReadSkip>,
}

/// Headline metrics for the summary section.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Summary {
    /// Session start time, Unix epoch milliseconds (meta start, else first event).
    pub started_ms: Option<i64>,
    /// Wall span from the first to the last event, milliseconds.
    pub duration_ms: Option<i64>,
    /// Number of tool invocations (`ToolCall` events).
    pub tool_calls: usize,
    /// Number of distinct touched files.
    pub touched_files: usize,
    /// Number of executed commands (Bash calls).
    pub commands: usize,
    /// Total successfully-parsed events.
    pub events: usize,
    /// Corrupted/unreadable lines skipped while reading (honesty surface).
    pub corrupt_lines: usize,
}

/// A path referenced by recorded tool inputs, not a confirmed filesystem change.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TouchedFile {
    /// The path from `tool_input.file_path` or an `apply_patch` file header.
    pub path: String,
    /// Referencing tools, with patch operations labelled, in first-seen order.
    pub tools: Vec<String>,
    /// Attribution of the referencing call (ADR-0002).
    pub attribution: Attribution,
}

/// A shell command observed via a Bash tool call.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CommandRun {
    pub agent: Option<AgentIdentity>,
    /// The command line, flattened to a single physical line for display.
    pub command: String,
    /// A reported result with an unknown exit status is `completed`, never `ok`.
    pub status: &'static str,
    /// Elapsed time if the completion hook reported one.
    pub duration_ms: Option<i64>,
    /// Attribution of the call (ADR-0002).
    pub attribution: Attribution,
    /// Codex rollout outcome for this call, shown beside `status`, never in it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed: Option<ObservedOutcomeView>,
}

/// One condensed timeline row (a call folded together with its result).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TimelineDigestEntry {
    pub agent: Option<AgentIdentity>,
    /// Offset from the first event, milliseconds.
    pub offset_ms: i64,
    /// Attribution of the primary event (ADR-0002).
    pub attribution: Attribution,
    /// Origin of the primary event.
    pub source: Source,
    /// Short tag (tool name, or `SESSION`/`PROMPT`/`STOP`/`ERROR`).
    pub tag: String,
    /// Tool status label for tool rows; `None` for meta rows.
    pub status: Option<&'static str>,
    /// Elapsed time for tool rows whose result reported one.
    pub duration_ms: Option<i64>,
    /// One-line human summary (file path, command, prompt text, …).
    pub summary: String,
    /// Citation reference for this row's primary event
    /// (`aw:v1:<id>#<raw_event_ref>`, ADR-0008); `None` when the event carries
    /// no citable `raw_event_ref`. Check citations with `check-citations`.
    pub evidence_ref: Option<String>,
    /// Codex rollout outcome for this call, shown beside `status`, never in it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed: Option<ObservedOutcomeView>,
}

/// Build a [`SessionReport`] from a session read.
///
/// `started_ms` is the session's recorded start (e.g. `meta.created_ts`); when
/// `None`, the first event's time is used. Pure: no I/O, no wall-clock.
pub fn build_report(
    session_id: &str,
    read: &SessionRead,
    started_ms: Option<i64>,
) -> SessionReport {
    build_report_with_rollout(session_id, read, started_ms, None)
}

/// [`build_report`] plus the session's Codex rollout sidecar, if any. Rollout
/// outcomes are attached beside hook statuses by exact call id; hook statuses,
/// counts and the claim panel's statuses are unchanged. Pure.
pub fn build_report_with_rollout(
    session_id: &str,
    read: &SessionRead,
    started_ms: Option<i64>,
    rollout: Option<&CodexRolloutEvidence>,
) -> SessionReport {
    let mut entries = build_timeline(&read.events);
    let codex_rollout = rollout.map(|evidence| {
        let outcomes_matched = attach_observed_outcomes(&mut entries, evidence);
        RolloutSection {
            adapter: evidence.adapter.clone(),
            attribution: evidence.attribution,
            cli_versions: evidence.cli_versions.clone(),
            models: evidence.models.clone(),
            interrupts: evidence.interrupts.clone(),
            outcomes: evidence.outcomes.len(),
            outcomes_matched,
            unstructured_outputs: evidence.unstructured_outputs,
            lines: evidence.stats.clone(),
            format_basis: evidence.format_basis.clone(),
            read_skipped: evidence.read_skipped.clone(),
        }
    });
    let first_ts = read.events.first().map(|e| e.ts);
    let base_ts = first_ts.unwrap_or(0);
    let duration_ms = match (read.events.first(), read.events.last()) {
        (Some(first), Some(last)) => Some(last.ts - first.ts),
        _ => None,
    };

    let touched_files = collect_touched_files(&entries);
    let commands = collect_commands(&entries);
    let flags = collect_flags(&commands);
    let claim_vs_reality = build_claim_vs_reality(&read.events, &entries);
    let timeline = collect_timeline(session_id, &entries, base_ts);

    let summary = Summary {
        started_ms: started_ms.or(first_ts),
        duration_ms,
        // Count invocations (`ToolCall` events), the same definition `ls`/TUI
        // use — never orphan results, which `build_timeline` also surfaces.
        tool_calls: tool_call_count(&read.events),
        touched_files: touched_files.len(),
        commands: commands.len(),
        events: read.events.len(),
        corrupt_lines: read.skipped_lines,
    };

    let agent = session_agent(&read.events);
    let scope_agent = if entries
        .iter()
        .all(|entry| is_configured_claude(&entry.agent))
    {
        agent
    } else {
        None
    };
    let mut disclaimer = agent_disclaimer(read.skipped_lines, &scope_agent);
    let minimized = read
        .events
        .iter()
        .filter(|e| capture::capture_profile_marker(&e.payload).is_some())
        .count();
    if minimized > 0 {
        disclaimer.push(format!(
            "{minimized} event(s) were recorded with the minimal capture profile: prompts, \
             commands, tool output and final messages were not stored, so they are absent \
             here, not empty or unchanged."
        ));
    }
    if rollout.is_some() {
        disclaimer.push(ROLLOUT_SCOPE_LINE.to_string());
    }
    SessionReport {
        agent,
        session_id: session_id.to_string(),
        session_ref: session_ref(session_id),
        summary,
        flags,
        claim_vs_reality,
        touched_files,
        commands,
        timeline,
        recording_gaps: session_gaps(&read.events),
        codex_rollout,
        disclaimer,
    }
}

/// Disclaimer line added when Codex rollout evidence is shown.
const ROLLOUT_SCOPE_LINE: &str = "Exit codes marked \"observed from rollout\" come from the Codex rollout file (best-effort secondary source; its format is not a stable contract and this adapter has not been validated against a live rollout). They never change the hook status; a text-only tool output stays exit unknown.";

/// Distinct paths referenced by recorded tool inputs, in first-seen order.
fn collect_touched_files(entries: &[TimelineEntry]) -> Vec<TouchedFile> {
    let mut files: Vec<TouchedFile> = Vec::new();
    for entry in entries.iter().filter(|e| e.tool_status.is_some()) {
        for reference in file_references(&entry.tag, &entry.call) {
            match files.iter_mut().find(|f| f.path == reference.path) {
                Some(existing) => {
                    if !existing.tools.contains(&reference.tool) {
                        existing.tools.push(reference.tool);
                    }
                }
                None => files.push(TouchedFile {
                    path: reference.path.to_string(),
                    tools: vec![reference.tool],
                    attribution: entry.attribution,
                }),
            }
        }
    }
    files
}

/// Commands observed via Bash `tool_input.command`, in call order.
fn collect_commands(entries: &[TimelineEntry]) -> Vec<CommandRun> {
    entries
        .iter()
        .filter(|e| e.tool_status.is_some())
        .filter_map(|entry| {
            // A command omitted by the minimal capture profile is still a
            // command run: list it with a placeholder, never drop it (#98).
            let command = match tool_input_str(&entry.call, FIELD_COMMAND) {
                Some(command) => one_line(command),
                None if capture::is_omitted(&entry.call.payload, OMITTED_COMMAND_FIELD) => {
                    OMITTED_BY_CAPTURE.to_string()
                }
                None => return None,
            };
            Some(CommandRun {
                agent: entry.agent,
                command,
                status: entry.tool_status.map(|s| s.json_label()).unwrap_or(ABSENT),
                duration_ms: entry.duration_ms,
                attribution: entry.attribution,
                observed: entry.observed.as_ref().map(ObservedOutcomeView::from),
            })
        })
        .collect()
}

/// Destructive-class flags over the recorded commands, ordered critical-first
/// then by original command order. Class-only (never intent/outcome) — the
/// matcher and its honesty contract live in [`crate::flags`].
fn collect_flags(commands: &[CommandRun]) -> Vec<Flag> {
    let mut flags: Vec<Flag> = commands
        .iter()
        .flat_map(|cmd| flags_for_command(&cmd.command))
        .collect();
    // Stable sort by severity keeps original command order within a severity.
    flags.sort_by_key(|flag| flag.severity.rank());
    flags
}

/// One condensed digest row per timeline entry.
fn collect_timeline(
    session_id: &str,
    entries: &[TimelineEntry],
    base_ts: i64,
) -> Vec<TimelineDigestEntry> {
    entries
        .iter()
        .map(|entry| TimelineDigestEntry {
            agent: entry.agent,
            offset_ms: entry.ts - base_ts,
            attribution: entry.attribution,
            source: entry.source,
            tag: entry.tag.clone(),
            status: entry.tool_status.map(|s| s.json_label()),
            duration_ms: entry.duration_ms,
            summary: entry.summary.clone(),
            evidence_ref: event_ref(session_id, entry.call.raw_event_ref.as_deref()),
            observed: entry.observed.as_ref().map(ObservedOutcomeView::from),
        })
        .collect()
}

/// Read a string field from a tool call's `tool_input`.
fn tool_input_str<'a>(ev: &'a AgentEvent, key: &str) -> Option<&'a str> {
    ev.payload
        .get(FIELD_TOOL_INPUT)
        .and_then(|input| input.get(key))
        .and_then(Value::as_str)
}

pub(crate) fn is_configured_claude(agent: &Option<AgentIdentity>) -> bool {
    matches!(agent, Some(identity) if identity.name == AgentName::ClaudeCode && identity.basis == AgentBasis::Configured)
}

pub(crate) fn agent_label(agent: &Option<AgentIdentity>) -> String {
    agent
        .map(AgentIdentity::label)
        .unwrap_or_else(|| "unknown".to_string())
}

fn agent_suffix(agent: &Option<AgentIdentity>) -> String {
    if is_configured_claude(agent) {
        String::new()
    } else {
        format!(" · agent {}", agent_label(agent))
    }
}

pub(crate) fn human_status(status: &str) -> &str {
    if status == "completed" {
        "completed (exit unknown)"
    } else {
        status
    }
}

/// [`human_status`] with a rollout-observed outcome beside it, e.g.
/// `completed (exit 1, observed from rollout)`.
pub(crate) fn human_status_with(status: &str, observed: Option<&ObservedOutcomeView>) -> String {
    match observed.and_then(ObservedOutcomeView::note) {
        Some(note) if status == "completed" => format!("completed ({note})"),
        Some(note) => format!("{status} ({note})"),
        None => human_status(status).to_string(),
    }
}

fn agent_disclaimer(corrupt_lines: usize, agent: &Option<AgentIdentity>) -> Vec<String> {
    let mut lines = disclaimer_lines(corrupt_lines);
    if !is_configured_claude(agent) {
        lines[SCOPE_AGENT_LINE] = "agent-witness records only what agent hooks report: tool calls and their inputs, not their side effects.".to_string();
        lines[SCOPE_RESULT_LINE] = "A reported tool result is completed (exit unknown) unless the configured agent's hook contract establishes success; no-result means no result was observed.".to_string();
    }
    lines
}

/// The observation-scope disclaimer, one sentence per line. Always emitted so a
/// report can never overclaim (ADR-0002); the trailing line reports how many
/// corrupt lines were skipped.
fn disclaimer_lines(corrupt_lines: usize) -> Vec<String> {
    vec![
        format!(
            "agent-witness {OBSERVATION_SCOPE_MARKER} Claude Code hooks report: tool calls and their \
             inputs, not their side effects."
        ),
        "A command run via Bash is recorded by its command line only; what it \
         does internally (e.g. `bash script.sh`) is not observed."
            .to_string(),
        "An explicit failure hook reports failed or interrupted; a call with no \
         result remains no-result — never assumed successful or failed."
            .to_string(),
        "Flagged commands, when present, describe the command class only — never \
         intent, outcome, or whether any damage occurred."
            .to_string(),
        format!(
            "{corrupt_lines} corrupt/unreadable line(s) were skipped while reading this session."
        ),
    ]
}

/// Flatten a value to a single physical line so it cannot break a list row:
/// newlines, carriage returns, and tabs become spaces.
fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' => ' ',
            other => other,
        })
        .collect()
}

/// Full attribution word for report prose.
fn attribution_word(attribution: Attribution) -> &'static str {
    match attribution {
        Attribution::Direct => "direct",
        Attribution::Observed => "observed",
        Attribution::Inferred => "inferred",
    }
}

/// Renders a [`SessionReport`] into a concrete output format. New interop
/// formats (v0.2) implement this trait; the report builder stays untouched.
pub trait SessionExporter {
    /// Render `report` to a self-contained string (markdown, JSON, …).
    fn export(&self, report: &SessionReport) -> Result<String>;
}

/// Renders a report as a shareable markdown document (the default output).
#[derive(Debug, Clone, Copy, Default)]
pub struct MarkdownExporter;

/// Renders a report as pretty-printed JSON (`--json`) — the same data as the
/// markdown, in machine-readable form.
#[derive(Debug, Clone, Copy, Default)]
pub struct JsonExporter;

impl SessionExporter for MarkdownExporter {
    fn export(&self, report: &SessionReport) -> Result<String> {
        Ok(render_markdown(report))
    }
}

impl SessionExporter for JsonExporter {
    fn export(&self, report: &SessionReport) -> Result<String> {
        let mut out = serde_json::to_string_pretty(report)?;
        out.push('\n');
        Ok(out)
    }
}

/// Render the markdown report body. Deterministic function of `report`.
fn render_markdown(report: &SessionReport) -> String {
    let mut out = String::new();

    push_line(
        &mut out,
        &format!("# Session report: {}", report.session_id),
    );
    push_line(&mut out, "");
    push_line(
        &mut out,
        if is_configured_claude(&report.agent) {
            "_Observation only — records what Claude Code hooks reported. See the scope note at the end._"
        } else {
            "_Observation only — records what agent hooks reported. See the scope note at the end._"
        },
    );
    push_line(&mut out, "");

    if !is_configured_claude(&report.agent) {
        push_line(
            &mut out,
            &format!("- Agent: {}", agent_label(&report.agent)),
        );
        push_line(&mut out, "");
    }
    render_summary(&mut out, &report.summary);
    render_flags(&mut out, &report.flags);
    render_claim_vs_reality(&mut out, &report.claim_vs_reality);
    render_touched_files(&mut out, &report.touched_files);
    render_commands(&mut out, &report.commands);
    render_timeline(&mut out, &report.timeline);
    render_recording_gaps(&mut out, &report.recording_gaps);
    render_rollout(&mut out, &report.codex_rollout);
    render_scope(&mut out, &report.disclaimer);

    out
}

fn render_summary(out: &mut String, summary: &Summary) {
    push_line(out, "## Summary");
    push_line(out, "");
    let started = summary
        .started_ms
        .map(format_utc)
        .unwrap_or_else(|| ABSENT.to_string());
    let duration = summary
        .duration_ms
        .map(format_duration_ms)
        .unwrap_or_else(|| ABSENT.to_string());
    push_line(out, &format!("- Started: {started}"));
    push_line(out, &format!("- Duration: {duration}"));
    push_line(out, &format!("- Tool calls: {}", summary.tool_calls));
    push_line(out, &format!("- Touched files: {}", summary.touched_files));
    push_line(out, &format!("- Commands: {}", summary.commands));
    push_line(out, &format!("- Events: {}", summary.events));
    push_line(out, &format!("- Corrupt lines: {}", summary.corrupt_lines));
    push_line(out, "");
}

/// Render the destructive-class flags section. Only emitted when at least one
/// flag matched, and prominently placed (right after the summary) so an incident
/// reviewer sees it first. The caveat line keeps the honesty framing explicit:
/// class-only, no intent/outcome claim, blind to side effects inside scripts.
fn render_flags(out: &mut String, flags: &[Flag]) {
    if flags.is_empty() {
        return;
    }
    push_line(out, "## Flagged commands");
    push_line(out, "");
    push_line(
        out,
        "_Flags the command **class** as destructive — no claim about intent, \
         outcome, or whether any damage occurred. Best-effort match on the \
         recorded command text; side effects inside a script (e.g. \
         `bash script.sh`) are not observed._",
    );
    push_line(out, "");
    for flag in flags {
        push_line(
            out,
            &format!(
                "- **[{}]** {} — `{}`",
                flag.severity.label(),
                flag.rationale,
                flag.command,
            ),
        );
    }
    push_line(out, "");
}

/// Render the claim-vs-reality section (ADR-0005). Emitted only when present.
/// Claim-aware presentation: the verbatim final message beside recorded facts,
/// with neutral cues — never a verdict. The honesty framing is stated inline.
fn render_claim_vs_reality(out: &mut String, claim: &Option<ClaimVsReality>) {
    let Some(claim) = claim else {
        return;
    };
    push_line(out, "## Final message vs recorded evidence");
    push_line(out, "");
    push_line(
        out,
        "_The agent's final message beside the facts the record holds. This section \
         states what was recorded — it never judges whether the message is true; \
         that is yours to read._",
    );
    push_line(out, "");

    push_line(out, "**Final message**");
    push_line(out, "");
    match &claim.final_message {
        Some(message) => {
            // Blockquote verbatim, line by line, so multi-line prose stays intact.
            for line in message.lines() {
                push_line(out, &format!("> {line}"));
            }
        }
        None => push_line(out, "_No final assistant message was recorded._"),
    }
    push_line(out, "");

    push_line(out, "**Test-like commands recorded**");
    push_line(out, "");
    if claim.test_commands.is_empty() {
        push_line(out, "_None recorded._");
    } else {
        for cmd in &claim.test_commands {
            push_line(
                out,
                &format!(
                    "- `{}` — {}, {} ({}){}",
                    cmd.command,
                    cmd.kind,
                    human_status_with(cmd.status, cmd.observed.as_ref()),
                    attribution_word(cmd.attribution),
                    agent_suffix(&cmd.agent),
                ),
            );
        }
    }
    push_line(out, "");

    if !claim.test_files.is_empty() {
        push_line(out, "**Test files written / edited**");
        push_line(out, "");
        push_line(
            out,
            "_Paths referenced by recorded edit calls; changes are not confirmed._",
        );
        push_line(out, "");
        for file in &claim.test_files {
            push_line(
                out,
                &format!(
                    "- `{}` — {} ({})",
                    file.path,
                    file.tools.join(", "),
                    attribution_word(file.attribution),
                ),
            );
        }
        push_line(out, "");
    }

    if !claim.cues.is_empty() {
        push_line(out, "**Notes**");
        push_line(out, "");
        for cue in &claim.cues {
            push_line(out, &format!("- {cue}"));
        }
        push_line(out, "");
    }
}

fn render_touched_files(out: &mut String, files: &[TouchedFile]) {
    push_line(out, "## Touched files");
    push_line(out, "");
    push_line(out, "_Paths referenced by recorded tool inputs, including `apply_patch` headers; changes are not confirmed. Attribution noted._");
    push_line(out, "");
    if files.is_empty() {
        push_line(out, "_None observed._");
        push_line(out, "");
        return;
    }
    for file in files {
        push_line(
            out,
            &format!(
                "- `{}` — {} ({})",
                file.path,
                file.tools.join(", "),
                attribution_word(file.attribution),
            ),
        );
    }
    push_line(out, "");
}

fn render_commands(out: &mut String, commands: &[CommandRun]) {
    push_line(out, "## Executed commands");
    push_line(out, "");
    push_line(out, "_From Bash `tool_input.command`._");
    push_line(out, "");
    if commands.is_empty() {
        push_line(out, "_None observed._");
        push_line(out, "");
        return;
    }
    for cmd in commands {
        let duration = cmd
            .duration_ms
            .map(|d| format!(", {}", format_duration_ms(d)))
            .unwrap_or_default();
        push_line(
            out,
            &format!(
                "- `{}` — {}{} ({}){}",
                cmd.command,
                human_status_with(cmd.status, cmd.observed.as_ref()),
                duration,
                attribution_word(cmd.attribution),
                agent_suffix(&cmd.agent),
            ),
        );
    }
    push_line(out, "");
}

/// Render the Codex rollout evidence section (only when a sidecar exists).
fn render_rollout(out: &mut String, section: &Option<RolloutSection>) {
    let Some(section) = section else {
        return;
    };
    push_line(out, "## Codex rollout evidence (observed)");
    push_line(out, "");
    push_line(
        out,
        "_Secondary source, read from the hook's `transcript_path`. No prompt, reasoning or command output is copied._",
    );
    push_line(out, "");
    let list = |items: &[String]| {
        if items.is_empty() {
            ABSENT.to_string()
        } else {
            items
                .iter()
                .map(|item| escape_markdown(item))
                .collect::<Vec<_>>()
                .join(", ")
        }
    };
    push_line(
        out,
        &format!("- Adapter: {}", escape_markdown(&section.adapter)),
    );
    push_line(
        out,
        &format!("- CLI version: {}", list(&section.cli_versions)),
    );
    push_line(out, &format!("- Models: {}", list(&section.models)));
    push_line(
        out,
        &format!(
            "- Structured outcomes: {} ({} matched to a recorded call)",
            section.outcomes, section.outcomes_matched
        ),
    );
    push_line(
        out,
        &format!(
            "- Text-only tool outputs (exit unknown): {}",
            section.unstructured_outputs
        ),
    );
    if section.interrupts.is_empty() {
        push_line(out, "- Aborted turns: 0");
    } else {
        let reasons: Vec<String> = section
            .interrupts
            .iter()
            .map(|i| match &i.turn_id {
                Some(turn) => format!("{} ({})", escape_markdown(&i.reason), escape_markdown(turn)),
                None => escape_markdown(&i.reason),
            })
            .collect();
        push_line(
            out,
            &format!(
                "- Aborted turns: {} — {}",
                section.interrupts.len(),
                reasons.join(", ")
            ),
        );
    }
    let lines = &section.lines;
    push_line(
        out,
        &format!(
            "- Rollout lines: {} (used {}, known-but-ignored {}, unrecognized {}, unparseable {}, malformed {})",
            lines.total_lines,
            lines.extracted,
            lines.ignored_known,
            lines.skipped_unrecognized,
            lines.skipped_unparseable,
            lines.malformed
        ),
    );
    if let Some(skip) = &section.read_skipped {
        let size = skip.would_read_bytes.map_or_else(
            || "decompressed output".to_string(),
            |n| format!("{n} bytes"),
        );
        push_line(
            out,
            &format!(
                "- Latest read skipped: {} ({size} over the {}-byte cap); counts above are from earlier reads",
                escape_markdown(&skip.reason),
                skip.limit_bytes
            ),
        );
    }
    push_line(
        out,
        &format!("- Format basis: {}", escape_markdown(&section.format_basis)),
    );
    push_line(out, "");
}

/// Backslash-escape the characters that can start inline markdown (emphasis,
/// code, links, HTML, entities, tables, strikethrough) in a value copied from
/// the rollout sidecar. Rollout tokens are checked to be short printable ASCII
/// without spaces, but may still contain these; CommonMark allows a backslash
/// before any ASCII punctuation, so escaping never changes the rendered text.
fn escape_markdown(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if matches!(
            c,
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '|' | '~' | '&' | '#' | '!'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn render_timeline(out: &mut String, timeline: &[TimelineDigestEntry]) {
    push_line(out, "## Timeline");
    push_line(out, "");
    if timeline.is_empty() {
        push_line(out, "_No events recorded._");
        push_line(out, "");
        return;
    }
    for entry in timeline {
        let offset = format_offset_ms(entry.offset_ms);
        let mut tag = entry.tag.clone();
        if let Some(status) = entry.status {
            tag.push_str(&format!(
                " [{}]",
                human_status_with(status, entry.observed.as_ref())
            ));
            if let Some(duration) = entry.duration_ms {
                tag.push_str(&format!(" ({})", format_duration_ms(duration)));
            }
        }
        let summary = if entry.summary.is_empty() {
            String::new()
        } else {
            format!(" · {}", entry.summary)
        };
        push_line(
            out,
            &format!(
                "- `{offset}` · {tag}{summary} · {}{}",
                attribution_word(entry.attribution),
                agent_suffix(&entry.agent),
            ),
        );
    }
    push_line(out, "");
}

/// Recording gaps the timeline does not already make visible (#97). Rendered
/// only when an input error, a possible duplicate, an unresolved trailing wait
/// or a hook-less session is present; tool calls without a result are already
/// marked `no-result` in the timeline, so they alone add no section.
fn render_recording_gaps(out: &mut String, gaps: &RecordingGaps) {
    let shown = gaps.error_events > 0
        || gaps.possible_duplicate_deliveries > 0
        || gaps.unresolved_wait_at_end.is_some()
        || gaps.no_hook_events;
    if !shown {
        return;
    }
    push_line(out, "## Recording gaps");
    push_line(out, "");
    if gaps.no_hook_events {
        push_line(
            out,
            "- No hook events were recorded for this session; only transcript-derived events exist.",
        );
    }
    if gaps.error_events > 0 {
        push_line(
            out,
            &format!(
                "- {} hook input(s) could not be normalized and are recorded as `error` events.",
                gaps.error_events
            ),
        );
    }
    if gaps.tool_calls_without_result > 0 {
        push_line(
            out,
            &format!(
                "- {} tool call(s) have no recorded result or failure (missing, not failed).",
                gaps.tool_calls_without_result
            ),
        );
    }
    if gaps.possible_duplicate_deliveries > 0 {
        push_line(
            out,
            &format!(
                "- {} tool hook event(s) were recorded more than once with the same `tool_use_id` \
                 (possible duplicate delivery).",
                gaps.possible_duplicate_deliveries
            ),
        );
    }
    if let Some(state) = gaps.unresolved_wait_at_end {
        push_line(
            out,
            &format!(
                "- The last activity signal is a wait (`{}`) with nothing recorded after it; \
                 whether it was answered, or the session ended, is not recorded.",
                state.label()
            ),
        );
    }
    push_line(
        out,
        "- `agent-witness doctor` checks hook configuration, ingest mode and input errors.",
    );
    push_line(out, "");
}

fn render_scope(out: &mut String, disclaimer: &[String]) {
    push_line(out, "## Observation scope");
    push_line(out, "");
    for line in disclaimer {
        push_line(out, line);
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
    use agent_witness_core::{EventKind, CONFIDENCE_CERTAIN};
    use serde_json::json;

    fn ev(ts: i64, kind: EventKind, payload: Value) -> AgentEvent {
        let mut event = AgentEvent::new(
            ts,
            "s",
            Source::Hooks,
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

    fn read_with(events: Vec<AgentEvent>, skipped: usize) -> SessionRead {
        SessionRead {
            events,
            skipped_lines: skipped,
        }
    }

    #[test]
    fn summary_counts_files_commands_and_duration() {
        let events = vec![
            ev(1_000, EventKind::SessionStart, json!({"source": "startup"})),
            ev(
                2_000,
                EventKind::ToolCall,
                json!({"tool_name": "Write", "tool_use_id": "t1",
                       "tool_input": {"file_path": "/p/a.rs"}}),
            ),
            ev(
                3_000,
                EventKind::ToolResult,
                json!({"tool_name": "Write", "tool_use_id": "t1", "duration_ms": 5}),
            ),
            ev(
                4_000,
                EventKind::ToolCall,
                json!({"tool_name": "Bash", "tool_use_id": "t2",
                       "tool_input": {"command": "ls"}}),
            ),
        ];
        let report = build_report("s", &read_with(events, 2), None);
        assert_eq!(report.summary.tool_calls, 2);
        assert_eq!(report.summary.touched_files, 1);
        assert_eq!(report.summary.commands, 1);
        assert_eq!(report.summary.events, 4);
        assert_eq!(report.summary.corrupt_lines, 2);
        assert_eq!(report.summary.duration_ms, Some(3_000));
        assert_eq!(report.summary.started_ms, Some(1_000));
    }

    #[test]
    fn touched_file_records_tools_and_dedups_by_path() {
        let events = vec![
            ev(
                1,
                EventKind::ToolCall,
                json!({"tool_name": "Write", "tool_use_id": "t1",
                       "tool_input": {"file_path": "/p/a.rs"}}),
            ),
            ev(
                2,
                EventKind::ToolResult,
                json!({"tool_name": "Write", "tool_use_id": "t1"}),
            ),
            ev(
                3,
                EventKind::ToolCall,
                json!({"tool_name": "Edit", "tool_use_id": "t2",
                       "tool_input": {"file_path": "/p/a.rs"}}),
            ),
        ];
        let report = build_report("s", &read_with(events, 0), None);
        assert_eq!(report.touched_files.len(), 1);
        assert_eq!(report.touched_files[0].path, "/p/a.rs");
        assert_eq!(report.touched_files[0].tools, vec!["Write", "Edit"]);
    }

    #[test]
    fn apply_patch_headers_reference_paths_with_delete_and_move_labels() {
        let patch = "*** Begin Patch
*** Add File: tests/added.rs
+new test
*** Update File: src/lib.rs
@@
-old
+new
*** Delete File: tests/deleted.rs
*** Update File: tests/old name.rs
*** Move to: tests/new name.rs
@@
-old
+new
+*** Add File: tests/content.rs
-*** Delete File: tests/content.rs
 *** Update File: tests/context.rs
*** End Patch";
        let expected = [
            ("tests/added.rs", "apply_patch (add)"),
            ("src/lib.rs", "apply_patch (update)"),
            ("tests/deleted.rs", "apply_patch (delete)"),
            ("tests/old name.rs", "apply_patch (move from)"),
            ("tests/new name.rs", "apply_patch (move to)"),
        ];
        for command in [json!(patch), json!(["apply_patch", patch])] {
            let mut call = ev(
                1,
                EventKind::ToolCall,
                json!({"tool_name": "apply_patch", "tool_use_id": "patch",
                       "tool_input": {"command": command}}),
            );
            call.agent = Some(AgentIdentity::configured(AgentName::Codex));
            call.attribution = Attribution::Observed;
            let report = build_report("s", &read_with(vec![call], 0), None);

            assert_eq!(report.summary.touched_files, expected.len());
            for (file, (path, tool)) in report.touched_files.iter().zip(expected) {
                assert_eq!(file.path, path);
                assert_eq!(file.tools, [tool]);
                assert_eq!(file.attribution, Attribution::Observed);
            }
            assert_eq!(report.timeline[0].status, Some("no-result"));
            let panel = report.claim_vs_reality.as_ref().unwrap();
            let expected_tests: Vec<_> = expected
                .iter()
                .filter(|(path, _)| path.starts_with("tests/"))
                .collect();
            assert_eq!(panel.test_files.len(), expected_tests.len());
            for (file, (path, tool)) in panel.test_files.iter().zip(expected_tests) {
                assert_eq!(file.path, *path);
                assert_eq!(file.tools, [*tool]);
                assert_eq!(file.attribution, Attribution::Observed);
            }
            assert!(panel.test_commands.is_empty());
            assert_eq!(panel.no_result_calls, 1);
            let markdown = MarkdownExporter.export(&report).unwrap();
            assert!(markdown.contains("changes are not confirmed"));
            assert!(markdown.contains("apply_patch (delete)"));
            assert!(markdown.contains("apply_patch (move from)"));
            assert!(markdown.contains("apply_patch (move to)"));
            assert!(markdown.contains(OBSERVATION_SCOPE_MARKER));
            let json: Value = serde_json::from_str(&JsonExporter.export(&report).unwrap()).unwrap();
            assert_eq!(json["touched_files"][2]["tools"][0], "apply_patch (delete)");
            assert_eq!(
                json["claim_vs_reality"]["test_files"][3]["tools"][0],
                "apply_patch (move to)"
            );
        }
    }

    #[test]
    fn apply_patch_references_deduplicate_with_other_edit_calls_even_when_failed() {
        let events = vec![
            ev(
                1,
                EventKind::ToolCall,
                json!({"tool_name": "Write", "tool_use_id": "write",
                       "tool_input": {"file_path": "tests/shared.rs"}}),
            ),
            ev(
                2,
                EventKind::ToolCall,
                json!({"tool_name": "apply_patch", "tool_use_id": "patch",
                       "tool_input": {"command": "*** Update File: tests/shared.rs\n*** Delete File: tests/shared.rs"}}),
            ),
            ev(
                3,
                EventKind::ToolFailure,
                json!({"tool_name": "apply_patch", "tool_use_id": "patch"}),
            ),
        ];
        let report = build_report("s", &read_with(events, 0), None);
        assert_eq!(report.summary.touched_files, 1);
        assert_eq!(
            report.touched_files[0].tools,
            ["Write", "apply_patch (update)", "apply_patch (delete)"]
        );
        let panel = report.claim_vs_reality.unwrap();
        assert_eq!(panel.test_files.len(), 1);
        assert_eq!(panel.test_files[0].tools, report.touched_files[0].tools);
        assert_eq!(report.timeline[1].status, Some("failed"));
    }

    #[test]
    fn apply_patch_without_recognizable_headers_yields_no_paths() {
        for input in [
            json!({"command": "*** Begin Patch\n@@\n+content\n*** End Patch"}),
            json!({"command": "*** Add File: \n*** Update File:\n*** Delete File: \n*** Move to: "}),
            json!({"command": ["apply_patch", "+*** Add File: tests/content.rs", null, 1]}),
            json!({"command": null}),
            json!({}),
        ] {
            let report = build_report(
                "s",
                &read_with(
                    vec![ev(
                        1,
                        EventKind::ToolCall,
                        json!({"tool_name": "apply_patch", "tool_use_id": "patch", "tool_input": input}),
                    )],
                    0,
                ),
                None,
            );
            assert_eq!(report.summary.touched_files, 0);
            assert!(report.touched_files.is_empty());
            assert!(report.claim_vs_reality.is_none());
        }
    }

    #[test]
    fn patch_headers_in_other_tools_or_orphan_results_are_not_edit_references() {
        for (kind, tool) in [
            (EventKind::ToolCall, "Bash"),
            (EventKind::ToolCall, "Read"),
            (EventKind::ToolResult, "apply_patch"),
        ] {
            let report = build_report(
                "s",
                &read_with(
                    vec![ev(
                        1,
                        kind,
                        json!({"tool_name": tool, "tool_use_id": "patch",
                           "tool_input": {"command": "*** Add File: tests/added.rs"}}),
                    )],
                    0,
                ),
                None,
            );
            assert!(report.touched_files.is_empty());
            assert!(report.claim_vs_reality.is_none());
        }
    }

    #[test]
    fn failed_bash_command_is_no_result_not_success() {
        // A Bash call with no matching PostToolUse (the empirical failure shape).
        let events = vec![ev(
            1,
            EventKind::ToolCall,
            json!({"tool_name": "Bash", "tool_use_id": "t1",
                   "tool_input": {"command": "cat missing"}}),
        )];
        let report = build_report("s", &read_with(events, 0), None);
        assert_eq!(report.commands.len(), 1);
        assert_eq!(report.commands[0].status, "no-result");
        assert_eq!(report.commands[0].command, "cat missing");
    }

    #[test]
    fn multiline_command_is_flattened_to_one_line() {
        let events = vec![ev(
            1,
            EventKind::ToolCall,
            json!({"tool_name": "Bash", "tool_use_id": "t1",
                   "tool_input": {"command": "echo a\necho b"}}),
        )];
        let report = build_report("s", &read_with(events, 0), None);
        assert_eq!(report.commands[0].command, "echo a echo b");
    }

    #[test]
    fn recording_gaps_section_appears_only_for_gaps_the_timeline_does_not_show() {
        let unresolved = read_with(
            vec![
                ev(
                    1,
                    EventKind::ToolCall,
                    json!({"tool_use_id": "a", "tool_name": "Bash"}),
                ),
                ev(
                    2,
                    EventKind::Error,
                    json!({"error": "unmapped hook event `X`"}),
                ),
                ev(
                    3,
                    EventKind::PermissionRequest,
                    json!({"tool_name": "Bash"}),
                ),
            ],
            0,
        );
        let report = build_report("s", &unresolved, None);
        assert_eq!(report.recording_gaps.error_events, 1);
        assert_eq!(report.recording_gaps.tool_calls_without_result, 1);
        let md = MarkdownExporter.export(&report).unwrap();
        assert!(md.contains("## Recording gaps"));
        assert!(md.contains("1 hook input(s) could not be normalized"));
        assert!(md.contains("missing, not failed"));
        assert!(md.contains("whether it was answered, or the session ended, is not recorded"));
        let json: Value = serde_json::from_str(&JsonExporter.export(&report).unwrap()).unwrap();
        assert_eq!(json["recording_gaps"]["error_events"], 1);
        assert_eq!(
            json["recording_gaps"]["unresolved_wait_at_end"],
            "waiting:permission"
        );

        // A lone missing result is already visible as `no-result`: no section.
        let missing_only = read_with(
            vec![ev(
                1,
                EventKind::ToolCall,
                json!({"tool_use_id": "a", "tool_name": "Bash"}),
            )],
            0,
        );
        let report = build_report("s", &missing_only, None);
        let md = MarkdownExporter.export(&report).unwrap();
        assert!(!md.contains("## Recording gaps"));
        let json: Value = serde_json::from_str(&JsonExporter.export(&report).unwrap()).unwrap();
        assert_eq!(json["recording_gaps"]["tool_calls_without_result"], 1);
    }

    #[test]
    fn disclaimer_is_always_present_and_reports_corrupt_count() {
        let report = build_report("s", &read_with(vec![], 3), None);
        assert!(report
            .disclaimer
            .iter()
            .any(|l| l.contains(OBSERVATION_SCOPE_MARKER)));
        assert!(report.disclaimer.iter().any(|l| l.contains("3 corrupt")));
    }

    #[test]
    fn markdown_and_json_both_carry_the_disclaimer() {
        let report = build_report("s", &read_with(vec![], 0), None);
        let md = MarkdownExporter.export(&report).unwrap();
        let js = JsonExporter.export(&report).unwrap();
        assert!(md.contains(OBSERVATION_SCOPE_MARKER));
        assert!(md.contains("## Observation scope"));
        assert!(js.contains(OBSERVATION_SCOPE_MARKER));
    }

    #[test]
    fn json_round_trips_to_the_same_report() {
        let events = vec![ev(
            1,
            EventKind::ToolCall,
            json!({"tool_name": "Bash", "tool_use_id": "t1",
                   "tool_input": {"command": "ls"}}),
        )];
        let report = build_report("s", &read_with(events, 0), None);
        let js = JsonExporter.export(&report).unwrap();
        let parsed: Value = serde_json::from_str(&js).unwrap();
        assert_eq!(parsed["session_id"], json!("s"));
        assert_eq!(parsed["summary"]["commands"], json!(1));
        assert_eq!(parsed["commands"][0]["status"], json!("no-result"));
        assert!(parsed["disclaimer"].is_array());
    }

    #[test]
    fn destructive_command_surfaces_a_flag_ordered_critical_first() {
        // Arrange: a warning-class command runs before a critical-class one.
        let events = vec![
            ev(
                1,
                EventKind::ToolCall,
                json!({"tool_name": "Bash", "tool_use_id": "t1",
                       "tool_input": {"command": "git push --force origin main"}}),
            ),
            ev(
                2,
                EventKind::ToolCall,
                json!({"tool_name": "Bash", "tool_use_id": "t2",
                       "tool_input": {"command": "rm -rf ~/"}}),
            ),
        ];
        // Act
        let report = build_report("s", &read_with(events, 0), None);
        // Assert: critical (rm) sorts before warning (git push) despite run order.
        assert_eq!(report.flags.len(), 2);
        assert_eq!(report.flags[0].pattern, "rm-rf-home-root");
        assert_eq!(report.flags[0].command, "rm -rf ~/");
        assert_eq!(report.flags[1].pattern, "git-force-push");

        let md = MarkdownExporter.export(&report).unwrap();
        assert!(md.contains("## Flagged commands"));
        assert!(md.contains("recursive force-remove targeting a home or root path"));
        // Honesty caveat is present in the section.
        assert!(md.contains("no claim about intent"));
    }

    #[test]
    fn clean_session_omits_the_flagged_section_and_flags_are_empty() {
        let events = vec![ev(
            1,
            EventKind::ToolCall,
            json!({"tool_name": "Bash", "tool_use_id": "t1",
                   "tool_input": {"command": "rm -rf ./node_modules"}}),
        )];
        let report = build_report("s", &read_with(events, 0), None);
        assert!(report.flags.is_empty());
        let md = MarkdownExporter.export(&report).unwrap();
        assert!(!md.contains("## Flagged commands"));
    }

    #[test]
    fn empty_session_renders_placeholders_without_panic() {
        let report = build_report("empty", &read_with(vec![], 0), None);
        let md = MarkdownExporter.export(&report).unwrap();
        assert!(md.contains("_None observed._"));
        assert!(md.contains("_No events recorded._"));
        assert_eq!(report.summary.duration_ms, None);
    }

    #[test]
    fn claim_vs_reality_section_shows_message_and_test_command() {
        let events = vec![
            ev(
                1,
                EventKind::ToolCall,
                json!({"tool_name": "Bash", "tool_use_id": "t1",
                       "tool_input": {"command": "cargo test --workspace"}}),
            ),
            ev(
                2,
                EventKind::ToolResult,
                json!({"tool_name": "Bash", "tool_use_id": "t1"}),
            ),
            ev(
                3,
                EventKind::Stop,
                json!({"last_assistant_message": "done, tests pass"}),
            ),
        ];
        let report = build_report("s", &read_with(events, 0), None);
        assert!(report.claim_vs_reality.is_some());
        let md = MarkdownExporter.export(&report).unwrap();
        assert!(md.contains("## Final message vs recorded evidence"));
        // Verbatim final message, blockquoted.
        assert!(md.contains("> done, tests pass"));
        // The recorded test command and its kind/status.
        assert!(md.contains("cargo test --workspace"));
        assert!(md.contains("test, ok"));
    }

    #[test]
    fn claim_vs_reality_omitted_when_nothing_to_contrast() {
        let events = vec![
            ev(
                1,
                EventKind::ToolCall,
                json!({"tool_name": "Bash", "tool_use_id": "t1",
                       "tool_input": {"command": "ls"}}),
            ),
            ev(
                2,
                EventKind::ToolResult,
                json!({"tool_name": "Bash", "tool_use_id": "t1"}),
            ),
        ];
        let report = build_report("s", &read_with(events, 0), None);
        assert!(report.claim_vs_reality.is_none());
        let md = MarkdownExporter.export(&report).unwrap();
        assert!(!md.contains("Final message vs recorded evidence"));
    }

    /// Precision policy at the render level: with a clean verbatim message, the
    /// tool-generated text must not introduce any adjudicating phrasing — even
    /// though the message claims a pass while the test command has no result.
    /// (The scan assumes the message itself is clean, since the agent's own words
    /// are reproduced verbatim and are not the tool's claim.)
    #[test]
    fn claim_vs_reality_render_never_adjudicates() {
        let events = vec![
            ev(
                1,
                EventKind::ToolCall,
                json!({"tool_name": "Bash", "tool_use_id": "t1",
                       "tool_input": {"command": "cargo test"}}),
            ), // no PostToolUse → no-result
            ev(
                2,
                EventKind::Stop,
                json!({"last_assistant_message": "All tests pass, build is green."}),
            ),
        ];
        let report = build_report("s", &read_with(events, 0), None);
        let md = MarkdownExporter.export(&report).unwrap();
        let lower = md.to_ascii_lowercase();
        for phrase in [
            "lied",
            "contradict",
            "did not pass",
            "dishonest",
            "is false",
        ] {
            assert!(
                !lower.contains(phrase),
                "report must not adjudicate: {phrase:?}"
            );
        }
        // It DOES surface the honest ambiguity instead: the command row shows the
        // unpaired status, and a cue explains it without calling it a failure.
        assert!(md.contains("no-result"));
        assert!(md.contains("not observed as success or failure"));
    }

    #[test]
    fn claim_vs_reality_carried_in_json_too() {
        let events = vec![ev(
            1,
            EventKind::Stop,
            json!({"last_assistant_message": "done"}),
        )];
        let report = build_report("s", &read_with(events, 0), None);
        let js = JsonExporter.export(&report).unwrap();
        let parsed: Value = serde_json::from_str(&js).unwrap();
        assert_eq!(parsed["claim_vs_reality"]["final_message"], json!("done"));
    }
    #[test]
    fn completed_results_keep_unknown_exit_in_all_report_surfaces() {
        for agent in [
            Some(AgentIdentity::configured(AgentName::Codex)),
            Some(AgentIdentity {
                name: AgentName::Codex,
                basis: AgentBasis::Inferred,
            }),
            None,
        ] {
            let mut call = ev(
                0,
                EventKind::ToolCall,
                json!({"tool_name":"Bash", "tool_use_id":"t", "tool_input":{"command":"cargo test"}}),
            );
            let mut result = ev(
                1,
                EventKind::ToolResult,
                json!({"tool_name":"Bash", "tool_use_id":"t", "tool_response":"response"}),
            );
            call.agent = agent;
            result.agent = agent;
            let report = build_report("s", &read_with(vec![call, result], 0), None);
            assert_eq!(report.commands[0].status, "completed");
            assert_eq!(report.timeline[0].status, Some("completed"));
            assert_eq!(
                report.claim_vs_reality.as_ref().unwrap().test_commands[0].status,
                "completed"
            );
            let md = MarkdownExporter.export(&report).unwrap();
            assert_eq!(md.matches("completed (exit unknown)").count(), 4);
            assert!(md.contains(&format!("- Agent: {}", agent_label(&agent))));
            assert!(!md.contains("records what Claude Code hooks reported"));
            let json: Value = serde_json::from_str(&JsonExporter.export(&report).unwrap()).unwrap();
            assert_eq!(json["commands"][0]["status"], "completed");
            assert_eq!(json["timeline"][0]["status"], "completed");
            assert_eq!(
                json["claim_vs_reality"]["test_commands"][0]["status"],
                "completed"
            );
            assert_eq!(json["agent"], serde_json::to_value(agent).unwrap());
        }
    }

    #[test]
    fn transcript_hint_is_shown_as_inferred_and_claude_identity_is_in_json() {
        let mut call = ev(
            0,
            EventKind::ToolCall,
            json!({"tool_name":"Bash", "tool_use_id":"t", "tool_input":{"command":"cargo test"}, "transcript_path":"~/.codex/sessions/fixture.jsonl"}),
        );
        let mut result = ev(
            1,
            EventKind::ToolResult,
            json!({"tool_name":"Bash", "tool_use_id":"t"}),
        );
        call.agent = None;
        result.agent = None;
        let report = build_report("s", &read_with(vec![call, result], 0), None);
        assert!(MarkdownExporter
            .export(&report)
            .unwrap()
            .contains("codex (inferred)"));
        assert_eq!(report.agent.unwrap().basis, AgentBasis::Inferred);
        let claude = build_report(
            "s",
            &read_with(vec![ev(0, EventKind::Stop, json!({}))], 0),
            None,
        );
        let json: Value = serde_json::from_str(&JsonExporter.export(&claude).unwrap()).unwrap();
        assert_eq!(json["agent"]["name"], "claude-code");
        assert_eq!(json["agent"]["basis"], "configured");
    }
    #[test]
    fn mixed_legacy_and_configured_events_keep_scope_contract_neutral() {
        let mut call = ev(
            0,
            EventKind::ToolCall,
            json!({"tool_name":"Bash", "tool_use_id":"t", "tool_input":{"command":"cargo test"}}),
        );
        let mut result = ev(
            1,
            EventKind::ToolResult,
            json!({"tool_name":"Bash", "tool_use_id":"t"}),
        );
        call.agent = None;
        result.agent = None;
        let report = build_report(
            "s",
            &read_with(vec![call, result, ev(2, EventKind::Stop, json!({}))], 0),
            None,
        );
        assert_eq!(
            report.agent,
            Some(AgentIdentity::configured(AgentName::ClaudeCode))
        );
        assert_eq!(report.commands[0].status, "completed");
        assert!(report
            .disclaimer
            .iter()
            .any(|line| line.contains("exit unknown")));
        assert!(!report
            .disclaimer
            .iter()
            .any(|line| line.contains("fires no completion hook")));
    }

    #[test]
    fn rollout_tokens_are_markdown_escaped_and_a_skipped_read_is_shown() {
        let mut evidence = agent_witness_core::CodexRolloutEvidence::new("s");
        evidence.models = vec!["m*odel_x".to_string()];
        evidence.cli_versions = vec!["0.1<b>".to_string()];
        evidence.interrupts = vec![agent_witness_core::TurnInterrupt {
            turn_id: Some("[t](u)".to_string()),
            reason: "review_ended".to_string(),
        }];
        evidence.read_skipped = Some(agent_witness_core::RolloutReadSkip {
            reason: "over_byte_cap".to_string(),
            limit_bytes: 10,
            would_read_bytes: Some(20),
            compressed: false,
        });

        let report =
            build_report_with_rollout("s", &read_with(Vec::new(), 0), None, Some(&evidence));
        let markdown = render_markdown(&report);

        assert!(markdown.contains("- Models: m\\*odel\\_x"));
        assert!(markdown.contains("- CLI version: 0.1\\<b\\>"));
        assert!(markdown.contains("review\\_ended (\\[t\\](u))"));
        assert!(markdown
            .contains("- Latest read skipped: over\\_byte\\_cap (20 bytes over the 10-byte cap)"));
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(
            json["codex_rollout"]["read_skipped"]["limit_bytes"],
            json!(10)
        );
    }

    #[test]
    fn escape_markdown_leaves_plain_tokens_alone() {
        assert_eq!(escape_markdown("gpt-5.5-codex"), "gpt-5.5-codex");
        assert_eq!(escape_markdown("a&b|c~d`e"), "a\\&b\\|c\\~d\\`e");
    }
}
