//! Pure grouping of normalized [`AgentEvent`]s into a replayable timeline.
//!
//! The core reduction: a `PreToolUse` ([`EventKind::ToolCall`]) and its matching
//! `PostToolUse` / `PostToolUseFailure` ([`EventKind::ToolResult`] /
//! [`EventKind::ToolFailure`], paired
//! by `tool_use_id`) collapse into a single [`TimelineEntry`]. Every other event
//! maps one-to-one. This module does no I/O and reads no clock, so the timeline
//! is a deterministic function of its input events — the property the golden
//! screen tests depend on.
//!
//! Honesty (ADR-0002): a tool call with no matching result is not silently
//! dropped or assumed successful. It surfaces as [`ToolStatus::NoResult`],
//! because absence of a result is ambiguous, never evidence of success or failure.

use std::collections::{BTreeSet, HashMap};

use agent_witness_core::capture;
use agent_witness_core::{
    effective_agent, AgentBasis, AgentEvent, AgentIdentity, AgentName, Attribution,
    CodexRolloutEvidence, CommandOutcome, EventKind, OutcomeStatus, Source,
};
use serde::Serialize;
use serde_json::Value;

/// Outcome of a tool call as observed from the hook stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    /// Configured Claude Code reported a `PostToolUse` result.
    Ok,
    /// A response was reported without establishing command success.
    Completed,
    /// Reported an explicit `PostToolUseFailure`.
    Failed,
    /// Reported an explicit failure with `is_interrupt: true`.
    Interrupted,
    /// No matching result or failure was observed. Honest ambiguity: could be a
    /// call in progress or a missing hook — never assumed to be a success.
    NoResult,
}

impl ToolStatus {
    /// Short, fixed-width-friendly label for the timeline row.
    pub fn label(self) -> &'static str {
        match self {
            ToolStatus::Ok => "ok",
            ToolStatus::Completed => "completed (exit unknown)",
            ToolStatus::Failed => "failed",
            ToolStatus::Interrupted => "interrupted",
            ToolStatus::NoResult => "no-result",
        }
    }
    pub fn json_label(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            _ => self.label(),
        }
    }
}

/// One row in the timeline.
#[derive(Debug, Clone)]
pub struct TimelineEntry {
    /// Start time of this entry, Unix epoch milliseconds (from the source event).
    pub ts: i64,
    /// Attribution of the primary event (ADR-0002).
    pub attribution: Attribution,
    pub agent: Option<AgentIdentity>,
    /// Origin of the primary event.
    pub source: Source,
    /// `Some` for tool-call rows; `None` for session/prompt/stop/error rows.
    pub tool_status: Option<ToolStatus>,
    /// Elapsed time of the tool call, if a result reported `duration_ms`.
    pub duration_ms: Option<i64>,
    /// Short tag shown in the timeline (tool name, or `SESSION`/`PROMPT`/…).
    pub tag: String,
    /// One-line human summary (file path, command, prompt text, …).
    pub summary: String,
    /// The primary event, kept for the detail pane.
    pub call: AgentEvent,
    /// The paired result event (a tool's `PostToolUse`), if any.
    pub result: Option<AgentEvent>,
    /// A Codex rollout outcome for this call's `tool_use_id`, attached by
    /// [`attach_observed_outcomes`]. Separate `observed` evidence shown beside
    /// the hook status; it never changes [`TimelineEntry::tool_status`].
    pub observed: Option<CommandOutcome>,
}

/// Wording for an outcome taken from the Codex rollout, never from a hook.
pub const OBSERVED_FROM_ROLLOUT: &str = "observed from rollout";

impl TimelineEntry {
    /// The status shown for a tool row: the hook-derived label, with any
    /// rollout-observed exit code beside it, e.g.
    /// `completed (exit 1, observed from rollout)`. `None` for meta rows.
    pub fn status_text(&self) -> Option<String> {
        let status = self.tool_status?;
        Some(status_with_observed(status, self.observed.as_ref()))
    }
}

/// Combine a hook status with an optional rollout outcome. Only a structured,
/// non-conflicting exit code (or a recorded `declined`) is shown; an outcome
/// without one leaves the hook label unchanged, so "exit unknown" stays unknown.
pub fn status_with_observed(status: ToolStatus, observed: Option<&CommandOutcome>) -> String {
    let note = observed.and_then(|o| ObservedOutcomeView::from(o).note());
    match (status, note) {
        (ToolStatus::Completed, Some(note)) => format!("completed ({note})"),
        (status, Some(note)) => format!("{} ({note})", status.label()),
        (status, None) => status.label().to_string(),
    }
}

/// Serializable view of a rollout outcome for reports. Always `observed`
/// evidence from the Codex rollout, kept apart from the hook `status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ObservedOutcomeView {
    /// Always `codex_rollout`.
    pub source: &'static str,
    /// Always `observed` (ADR-0002).
    pub attribution: Attribution,
    /// Status recorded by the rollout (`completed`, `failed`, `declined`, `unreported`).
    pub status: &'static str,
    /// Structured exit code; omitted when absent, conflicting, or declined.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Set when rollout records for this call id disagreed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub conflicting: bool,
}

impl From<&CommandOutcome> for ObservedOutcomeView {
    fn from(outcome: &CommandOutcome) -> Self {
        Self {
            source: agent_witness_core::codex_rollout::SOURCE_LABEL,
            attribution: Attribution::Observed,
            status: outcome.status.label(),
            exit_code: outcome.displayable_exit(),
            conflicting: outcome.conflicting,
        }
    }
}

impl ObservedOutcomeView {
    /// The parenthetical shown beside a hook status, if the outcome says
    /// anything displayable: `exit 1, observed from rollout`.
    pub fn note(&self) -> Option<String> {
        match self.exit_code {
            Some(code) => Some(format!("exit {code}, {OBSERVED_FROM_ROLLOUT}")),
            None if self.status == OutcomeStatus::Declined.label() && !self.conflicting => {
                Some(format!("declined, {OBSERVED_FROM_ROLLOUT}"))
            }
            None => None,
        }
    }
}

/// Attach rollout outcomes to tool rows by exact `tool_use_id` == call id.
///
/// Codex passes the model's tool `call_id` as the hook `tool_use_id` (upstream
/// `hook_runtime` / `tools::registry`); some tool paths may substitute another
/// id, in which case nothing matches and nothing is attached — never a guess by
/// order or timing. Returns how many distinct call ids were attached to at
/// least one row (a call id repeated across rows counts once).
pub fn attach_observed_outcomes(
    entries: &mut [TimelineEntry],
    evidence: &CodexRolloutEvidence,
) -> usize {
    let mut attached: BTreeSet<String> = BTreeSet::new();
    for entry in entries.iter_mut().filter(|e| e.tool_status.is_some()) {
        let id = str_field(&entry.call, FIELD_TOOL_USE_ID);
        let outcome = id.and_then(|id| evidence.outcomes.get(id)).cloned();
        if let (Some(id), Some(_)) = (id, &outcome) {
            attached.insert(id.to_string());
        }
        entry.observed = outcome;
    }
    attached.len()
}

/// Group events (in file order) into timeline entries.
pub fn build_timeline(events: &[AgentEvent]) -> Vec<TimelineEntry> {
    // Map each result's tool_use_id to its position, so a call can find its
    // result in one pass. First result wins if ids ever repeat.
    let mut result_by_id: HashMap<&str, usize> = HashMap::new();
    for (i, ev) in events.iter().enumerate() {
        if matches!(ev.kind, EventKind::ToolResult | EventKind::ToolFailure) {
            if let Some(id) = str_field(ev, FIELD_TOOL_USE_ID) {
                result_by_id.entry(id).or_insert(i);
            }
        }
    }

    let mut consumed = vec![false; events.len()];
    let mut entries = Vec::with_capacity(events.len());

    for (i, ev) in events.iter().enumerate() {
        match ev.kind {
            EventKind::ToolCall => {
                let result_idx =
                    str_field(ev, FIELD_TOOL_USE_ID).and_then(|id| result_by_id.get(id).copied());
                let (status, duration, result) = match result_idx {
                    Some(ri) => {
                        consumed[ri] = true;
                        let r = &events[ri];
                        let status = if r.kind == EventKind::ToolFailure
                            || result_status(ev) == ToolStatus::Ok
                        {
                            result_status(r)
                        } else {
                            ToolStatus::Completed
                        };
                        (status, i64_field(r, FIELD_DURATION_MS), Some(r.clone()))
                    }
                    None => (ToolStatus::NoResult, None, None),
                };
                entries.push(TimelineEntry {
                    ts: ev.ts,
                    attribution: ev.attribution,
                    agent: effective_agent(ev)
                        .or_else(|| result.as_ref().and_then(effective_agent)),
                    source: ev.source,
                    tool_status: Some(status),
                    duration_ms: duration,
                    tag: tool_tag(ev),
                    summary: tool_summary(ev),
                    call: ev.clone(),
                    result,
                    observed: None,
                });
            }
            EventKind::ToolResult | EventKind::ToolFailure => {
                // A result already folded into its call is skipped; a result with
                // no preceding call is surfaced on its own rather than dropped.
                if consumed[i] {
                    continue;
                }
                entries.push(TimelineEntry {
                    ts: ev.ts,
                    attribution: ev.attribution,
                    agent: effective_agent(ev),
                    source: ev.source,
                    tool_status: Some(result_status(ev)),
                    duration_ms: i64_field(ev, FIELD_DURATION_MS),
                    tag: tool_tag(ev),
                    summary: tool_summary(ev),
                    call: ev.clone(),
                    result: None,
                    observed: None,
                });
            }
            _ => entries.push(TimelineEntry {
                ts: ev.ts,
                attribution: ev.attribution,
                agent: effective_agent(ev),
                source: ev.source,
                tool_status: None,
                duration_ms: None,
                tag: meta_tag(ev.kind),
                summary: meta_summary(ev),
                call: ev.clone(),
                result: None,
                observed: None,
            }),
        }
    }

    entries
}

fn result_status(event: &AgentEvent) -> ToolStatus {
    if event.kind == EventKind::ToolFailure {
        return if event.payload.get("is_interrupt").and_then(Value::as_bool) == Some(true) {
            ToolStatus::Interrupted
        } else {
            ToolStatus::Failed
        };
    }
    match effective_agent(event) {
        Some(AgentIdentity {
            name: AgentName::ClaudeCode,
            basis: AgentBasis::Configured,
        }) => ToolStatus::Ok,
        _ => ToolStatus::Completed,
    }
}

/// Number of tool invocations (`ToolCall` events) in a slice.
pub fn tool_call_count(events: &[AgentEvent]) -> usize {
    events
        .iter()
        .filter(|e| e.kind == EventKind::ToolCall)
        .count()
}

// Payload field names carried by normalized events.
const FIELD_TOOL_USE_ID: &str = "tool_use_id";
const FIELD_TOOL_NAME: &str = "tool_name";
const FIELD_TOOL_INPUT: &str = "tool_input";
const FIELD_DURATION_MS: &str = "duration_ms";

/// Tag for a tool row: the tool name, or a neutral fallback if absent.
fn tool_tag(ev: &AgentEvent) -> String {
    str_field(ev, FIELD_TOOL_NAME).unwrap_or("tool").to_string()
}

/// Tag for a non-tool row.
fn meta_tag(kind: EventKind) -> String {
    match kind {
        EventKind::SessionStart => "SESSION",
        EventKind::Prompt => "PROMPT",
        EventKind::Stop => "STOP",
        EventKind::SessionEnd => "END",
        EventKind::Error => "ERROR",
        EventKind::Notification => "NOTIFICATION",
        EventKind::PermissionRequest => "PERMISSION REQUEST",
        EventKind::PermissionDenied => "AUTO DENIAL",
        EventKind::Interrupt => "INTERRUPT",
        EventKind::SubagentStart => "SUBAGENT START",
        EventKind::SubagentStop => "SUBAGENT STOP",
        // Tool kinds are handled before this is reached.
        EventKind::ToolCall | EventKind::ToolResult | EventKind::ToolFailure => "TOOL",
    }
    .to_string()
}

/// Shown where a summary field was omitted by the minimal capture profile, so
/// an omitted value never reads as an empty one (issue #98).
pub const OMITTED_BY_CAPTURE: &str = "(omitted by minimal capture)";

/// Whether any `tool_input` member was omitted by the minimal capture profile.
fn tool_input_omitted(ev: &AgentEvent) -> bool {
    capture::omitted_fields(&ev.payload)
        .iter()
        .any(|field| field == FIELD_TOOL_INPUT || field.starts_with("tool_input."))
}

/// One-line summary for a tool row: the most informative `tool_input` field.
fn tool_summary(ev: &AgentEvent) -> String {
    let input = ev.payload.get(FIELD_TOOL_INPUT);
    // Ordered by how directly each names the tool's target.
    const KEYS: &[&str] = &[
        "file_path",
        "command",
        "path",
        "pattern",
        "url",
        "description",
    ];
    for key in KEYS {
        if let Some(value) = input.and_then(|v| v.get(*key)).and_then(Value::as_str) {
            return one_line(value);
        }
    }
    if tool_input_omitted(ev) {
        return OMITTED_BY_CAPTURE.to_string();
    }
    String::new()
}

/// One-line summary for a non-tool row.
fn meta_summary(ev: &AgentEvent) -> String {
    let key = match ev.kind {
        EventKind::SessionStart => "source",
        EventKind::Prompt => "prompt",
        EventKind::Stop => "last_assistant_message",
        EventKind::SessionEnd => "reason",
        EventKind::Error => "error",
        EventKind::SubagentStart | EventKind::SubagentStop => "agent_type",
        _ => return String::new(),
    };
    match ev.payload.get(key).and_then(Value::as_str) {
        Some(value) => one_line(value),
        None if capture::is_omitted(&ev.payload, key) => OMITTED_BY_CAPTURE.to_string(),
        None => String::new(),
    }
}

/// Read a string payload field.
fn str_field<'a>(ev: &'a AgentEvent, key: &str) -> Option<&'a str> {
    ev.payload.get(key).and_then(Value::as_str)
}

/// Read an integer payload field.
fn i64_field(ev: &AgentEvent, key: &str) -> Option<i64> {
    ev.payload.get(key).and_then(Value::as_i64)
}

/// Flatten a value to a single physical line: newlines, carriage returns, and
/// tabs become spaces so it can never break a one-line timeline row. Rendering
/// width clipping is left to ratatui.
fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c == '\t' {
                ' '
            } else {
                c
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_witness_core::{Source, CONFIDENCE_CERTAIN};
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
        event.agent = Some(AgentIdentity::configured(AgentName::ClaudeCode));
        event
    }

    #[test]
    fn pairs_call_with_matching_result_into_one_entry() {
        let events = vec![
            ev(
                1,
                EventKind::ToolCall,
                json!({"tool_name": "Bash", "tool_use_id": "t1", "tool_input": {"command": "ls"}}),
            ),
            ev(
                2,
                EventKind::ToolResult,
                json!({"tool_name": "Bash", "tool_use_id": "t1", "duration_ms": 42}),
            ),
        ];
        let timeline = build_timeline(&events);
        assert_eq!(timeline.len(), 1);
        assert_eq!(timeline[0].tool_status, Some(ToolStatus::Ok));
        assert_eq!(timeline[0].duration_ms, Some(42));
        assert_eq!(timeline[0].tag, "Bash");
        assert_eq!(timeline[0].summary, "ls");
        assert!(timeline[0].result.is_some());
    }

    #[test]
    fn unpaired_call_is_marked_no_result_not_success() {
        let events = vec![ev(
            1,
            EventKind::ToolCall,
            json!({"tool_name": "Bash", "tool_use_id": "t1", "tool_input": {"command": "cat x"}}),
        )];
        let timeline = build_timeline(&events);
        assert_eq!(timeline.len(), 1);
        assert_eq!(timeline[0].tool_status, Some(ToolStatus::NoResult));
        assert_eq!(timeline[0].duration_ms, None);
        assert!(timeline[0].result.is_none());
    }

    #[test]
    fn explicit_failure_result_marks_failed() {
        let events = vec![
            ev(
                1,
                EventKind::ToolCall,
                json!({"tool_name": "Bash", "tool_use_id": "t9", "tool_input": {"command": "boom"}}),
            ),
            ev(
                2,
                EventKind::ToolFailure,
                json!({"tool_name": "Bash", "tool_use_id": "t9"}),
            ),
        ];
        let timeline = build_timeline(&events);
        assert_eq!(timeline.len(), 1);
        assert_eq!(timeline[0].tool_status, Some(ToolStatus::Failed));
    }

    #[test]
    fn meta_events_map_one_to_one_with_summaries() {
        let events = vec![
            ev(
                1,
                EventKind::SessionStart,
                json!({"source": "startup", "cwd": "/p"}),
            ),
            ev(2, EventKind::Prompt, json!({"prompt": "do a\nthing"})),
            ev(
                3,
                EventKind::Stop,
                json!({"last_assistant_message": "done"}),
            ),
        ];
        let timeline = build_timeline(&events);
        assert_eq!(timeline.len(), 3);
        assert_eq!(timeline[0].tag, "SESSION");
        assert_eq!(timeline[0].summary, "startup");
        assert_eq!(timeline[1].tag, "PROMPT");
        // Newline flattened to a space so it can't break a row.
        assert_eq!(timeline[1].summary, "do a thing");
        assert_eq!(timeline[2].tag, "STOP");
        assert_eq!(timeline[2].summary, "done");
    }

    #[test]
    fn orphan_result_is_surfaced_not_dropped() {
        let events = vec![ev(
            1,
            EventKind::ToolResult,
            json!({"tool_name": "Bash", "tool_use_id": "ghost", "duration_ms": 5}),
        )];
        let timeline = build_timeline(&events);
        assert_eq!(timeline.len(), 1);
        assert_eq!(timeline[0].tool_status, Some(ToolStatus::Ok));
    }

    #[test]
    fn tool_call_count_counts_only_calls() {
        let events = vec![
            ev(1, EventKind::SessionStart, json!({})),
            ev(2, EventKind::ToolCall, json!({"tool_use_id": "a"})),
            ev(3, EventKind::ToolResult, json!({"tool_use_id": "a"})),
            ev(4, EventKind::ToolCall, json!({"tool_use_id": "b"})),
        ];
        assert_eq!(tool_call_count(&events), 2);
    }

    #[test]
    fn empty_input_yields_empty_timeline() {
        assert!(build_timeline(&[]).is_empty());
    }
    #[test]
    fn only_configured_claude_results_establish_success() {
        let cases = [
            (None, ToolStatus::Completed),
            (
                Some(AgentIdentity::configured(AgentName::Codex)),
                ToolStatus::Completed,
            ),
            (
                Some(AgentIdentity {
                    name: AgentName::ClaudeCode,
                    basis: AgentBasis::Inferred,
                }),
                ToolStatus::Completed,
            ),
            (
                Some(AgentIdentity {
                    name: AgentName::Codex,
                    basis: AgentBasis::Inferred,
                }),
                ToolStatus::Completed,
            ),
            (
                Some(AgentIdentity::configured(AgentName::ClaudeCode)),
                ToolStatus::Ok,
            ),
        ];
        for (agent, status) in cases {
            let mut call = ev(
                1,
                EventKind::ToolCall,
                json!({"tool_name":"Bash", "tool_use_id":"t"}),
            );
            let mut result = ev(
                2,
                EventKind::ToolResult,
                json!({"tool_name":"Bash", "tool_use_id":"t", "tool_response":"exit code: 0"}),
            );
            call.agent = agent;
            result.agent = agent;
            assert_eq!(
                build_timeline(&[call, result.clone()])[0].tool_status,
                Some(status)
            );
            assert_eq!(build_timeline(&[result])[0].tool_status, Some(status));
        }
        assert_eq!(ToolStatus::Completed.label(), "completed (exit unknown)");
        assert_eq!(ToolStatus::Completed.json_label(), "completed");
    }

    #[test]
    fn a_result_from_another_producer_cannot_establish_call_success() {
        let mut call = ev(
            1,
            EventKind::ToolCall,
            json!({"tool_name":"Bash", "tool_use_id":"t"}),
        );
        let result = ev(
            2,
            EventKind::ToolResult,
            json!({"tool_name":"Bash", "tool_use_id":"t"}),
        );
        call.agent = Some(AgentIdentity::configured(AgentName::Codex));
        let row = build_timeline(&[call.clone(), result]).remove(0);
        assert_eq!(row.tool_status, Some(ToolStatus::Completed));
        assert_eq!(row.agent, call.agent);
    }

    fn outcome(status: OutcomeStatus, exit_code: Option<i32>) -> CommandOutcome {
        CommandOutcome {
            status,
            exit_code,
            shape: "item_completed".to_string(),
            conflicting: false,
        }
    }

    #[test]
    fn structured_exit_is_shown_beside_the_hook_status_not_in_it() {
        let failed_exit = outcome(OutcomeStatus::Failed, Some(1));
        assert_eq!(
            status_with_observed(ToolStatus::Completed, Some(&failed_exit)),
            "completed (exit 1, observed from rollout)"
        );
        assert_eq!(
            status_with_observed(ToolStatus::Failed, Some(&failed_exit)),
            "failed (exit 1, observed from rollout)"
        );
        // A hook that never reported a result stays "no result".
        assert!(
            status_with_observed(ToolStatus::NoResult, Some(&failed_exit))
                .starts_with(ToolStatus::NoResult.label())
        );
    }

    #[test]
    fn outcome_without_structured_exit_leaves_the_hook_label_unchanged() {
        let no_exit = outcome(OutcomeStatus::Completed, None);
        assert_eq!(
            status_with_observed(ToolStatus::Completed, Some(&no_exit)),
            ToolStatus::Completed.label()
        );
        assert_eq!(
            status_with_observed(ToolStatus::Completed, None),
            ToolStatus::Completed.label()
        );
        let mut conflicting = outcome(OutcomeStatus::Completed, Some(0));
        conflicting.conflicting = true;
        assert_eq!(
            status_with_observed(ToolStatus::Completed, Some(&conflicting)),
            ToolStatus::Completed.label()
        );
        let declined = outcome(OutcomeStatus::Declined, Some(1));
        assert_eq!(
            status_with_observed(ToolStatus::Completed, Some(&declined)),
            "completed (declined, observed from rollout)"
        );
    }

    #[test]
    fn outcomes_attach_by_exact_call_id_only() {
        let codex = |ts, kind, payload| {
            let mut event = ev(ts, kind, payload);
            event.agent = Some(AgentIdentity::configured(AgentName::Codex));
            event
        };
        let mut entries = build_timeline(&[
            codex(
                1,
                EventKind::ToolCall,
                json!({"tool_name": "Bash", "tool_use_id": "call_a", "tool_input": {"command": "x"}}),
            ),
            codex(
                2,
                EventKind::ToolResult,
                json!({"tool_name": "Bash", "tool_use_id": "call_a"}),
            ),
            codex(
                3,
                EventKind::ToolCall,
                json!({"tool_name": "Bash", "tool_use_id": "call_b", "tool_input": {"command": "y"}}),
            ),
        ]);
        let mut evidence = CodexRolloutEvidence::new("s");
        evidence.outcomes.insert(
            "call_a".to_string(),
            outcome(OutcomeStatus::Failed, Some(2)),
        );
        evidence.outcomes.insert(
            "call_A".to_string(),
            outcome(OutcomeStatus::Completed, Some(0)),
        );

        let attached = attach_observed_outcomes(&mut entries, &evidence);

        assert_eq!(attached, 1);
        assert_eq!(
            entries[0].status_text().as_deref(),
            Some("completed (exit 2, observed from rollout)")
        );
        // The hook status itself is untouched.
        assert_eq!(entries[0].tool_status, Some(ToolStatus::Completed));
        assert_eq!(entries[1].observed, None);
        assert_eq!(entries[1].tool_status, Some(ToolStatus::NoResult));
    }

    #[test]
    fn matched_count_is_distinct_call_ids_not_rows() {
        let codex = |ts: i64, payload: Value| {
            let mut event = AgentEvent::new(
                ts,
                "s",
                Source::Hooks,
                EventKind::ToolCall,
                Attribution::Direct,
                CONFIDENCE_CERTAIN,
                payload,
            );
            event.agent = Some(AgentIdentity::configured(AgentName::Codex));
            event
        };
        // Two rows carry the same call id (e.g. a repeated hook delivery).
        let mut entries = build_timeline(&[
            codex(
                1,
                json!({"tool_name": "Bash", "tool_use_id": "call_a", "tool_input": {"command": "x"}}),
            ),
            codex(
                2,
                json!({"tool_name": "Bash", "tool_use_id": "call_a", "tool_input": {"command": "x"}}),
            ),
        ]);
        let mut evidence = CodexRolloutEvidence::new("s");
        evidence.outcomes.insert(
            "call_a".to_string(),
            outcome(OutcomeStatus::Completed, Some(0)),
        );

        let attached = attach_observed_outcomes(&mut entries, &evidence);

        assert_eq!(attached, 1);
        assert!(entries.iter().all(|e| e.observed.is_some()));
    }
}
