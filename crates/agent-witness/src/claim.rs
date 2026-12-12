//! Claim-vs-reality evidence: the agent's final message beside the recorded
//! execution facts (ADR-0005, issue #63).
//!
//! This is the honesty-critical section of the report. It does **claim-aware
//! presentation, never claim extraction**: it shows the final assistant message
//! verbatim next to a filtered panel of recorded facts (test/build/lint commands
//! and their status, the count of unpaired calls, test files written/edited), plus
//! neutral routing cues. It **never** parses the prose into a claim, and **never**
//! adjudicates the claim's truth.
//!
//! The precision line (ADR-0005): the record may state what the message literally
//! contained and what the record literally contains; it must never say the claim
//! is false, contradicted, or that the agent lied, and it must never treat an
//! unpaired call (`no-result`) as a failure. A `no-result` is genuine ambiguity —
//! reducing and pointing at a tension is in scope; the verdict is delegated to
//! the reader (and, at scale, to a future agent layer — never the CLI).

use agent_witness_core::{AgentEvent, AgentIdentity, Attribution, EventKind, FIELD_AGENT_ID};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::file_refs::file_references;
use crate::testcmd::classify_command;
use crate::timeline::{build_timeline, ObservedOutcomeView, TimelineEntry, ToolStatus};

/// `tool_input` field naming a shell command (Bash).
const FIELD_COMMAND: &str = "command";
/// Top-level payload field wrapping a tool call's arguments.
const FIELD_TOOL_INPUT: &str = "tool_input";
/// `Stop`-event payload field carrying the agent's final message for the turn.
const FIELD_LAST_MESSAGE: &str = "last_assistant_message";

/// The claim-vs-reality panel: the final message and the recorded evidence beside
/// it. Present in a report only when there is something to contrast (a final
/// message, or test-like activity).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ClaimVsReality {
    /// The agent's final message, verbatim — the last `Stop` event's
    /// `last_assistant_message`. `None` when no `Stop` carried one.
    pub final_message: Option<String>,
    /// Test/build/lint commands recorded, in call order, with observed status.
    pub test_commands: Vec<TestCommandRun>,
    /// Count of calls with no paired result. Ambiguous, never reported as failure.
    pub no_result_calls: usize,
    /// Test paths referenced by edit calls, by path heuristic, in first-seen order.
    pub test_files: Vec<TestFile>,
    /// Neutral routing cues — restatements of the facts above that point at a
    /// tension without ever judging it. May be empty.
    pub cues: Vec<String>,
}

/// A recorded test-like command and its observed outcome.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TestCommandRun {
    pub agent: Option<AgentIdentity>,
    /// The command line, flattened to one physical line.
    pub command: String,
    /// `test` / `build` / `lint` (see [`crate::testcmd`]).
    pub kind: &'static str,
    /// Timeline status, including `interrupted`; `no-result` is never a failure.
    pub status: &'static str,
    /// Attribution of the call (ADR-0002).
    pub attribution: Attribution,
    /// Codex rollout outcome for this call, shown beside `status`, never in it.
    /// Cues read `status` only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed: Option<ObservedOutcomeView>,
}

/// A test-like path referenced by an edit call, not a confirmed change.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TestFile {
    /// The path from `tool_input.file_path` or an `apply_patch` file header.
    pub path: String,
    /// Referencing tools, with patch operations labelled, in first-seen order.
    pub tools: Vec<String>,
    /// Attribution of the referencing call (ADR-0002).
    pub attribution: Attribution,
}

/// Build the claim-vs-reality panel, or `None` when there is nothing to contrast
/// (no final message and no test-like activity). Pure: a function of the recorded
/// events and their timeline.
pub fn build_claim_vs_reality(
    events: &[AgentEvent],
    entries: &[TimelineEntry],
) -> Option<ClaimVsReality> {
    let final_message = last_final_message(events);
    let test_commands = collect_test_commands(entries);
    let test_files = collect_test_files(entries);
    let no_result_calls = entries
        .iter()
        .filter(|e| e.tool_status == Some(ToolStatus::NoResult))
        .count();

    // Render a section only when there is a claim or test-like activity to place
    // it against; an unpaired-call count alone is not a contrast.
    if final_message.is_none() && test_commands.is_empty() && test_files.is_empty() {
        return None;
    }

    let cues = build_cues(final_message.as_deref(), &test_commands, no_result_calls);

    Some(ClaimVsReality {
        final_message,
        test_commands,
        no_result_calls,
        test_files,
        cues,
    })
}

/// The recorded test/build/lint commands and their observed status for a session,
/// built straight from its events. Exposed so cross-session consumers (the
/// `digest`, issue #64) can tally the same facts the per-session panel shows,
/// without duplicating the classify-and-pair logic.
pub fn test_command_runs(events: &[AgentEvent]) -> Vec<TestCommandRun> {
    collect_test_commands(&build_timeline(events))
}

/// Whether the session's final message was stored, and if so which of the
/// best-effort word cues it carries (issue #89). Persisted in the digest's
/// `summary.json` sidecar: the message text itself is never stored there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinalMessageState {
    /// No root `Stop` carried a message (none recorded, or the session has no
    /// `Stop`). Never treated as a claim.
    #[default]
    NotRecorded,
    /// The last root `Stop` that carried a message had it omitted by the
    /// minimal capture profile: what it said is unknown.
    OmittedByCapture,
    /// A non-empty final message is stored in the record.
    Stored,
}

/// Facts about a session's final message, without its text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinalMessageFacts {
    /// Stored, omitted by capture, or not recorded.
    pub state: FinalMessageState,
    /// The stored message has a word starting with `test` (see
    /// [`mentions_tests`]). Always false unless `state` is `stored`.
    pub mentions_tests: bool,
    /// The stored message has a word starting with `build` or `compil`, or
    /// the word `built`. Always false unless `state` is `stored`.
    pub mentions_builds: bool,
    /// `raw_event_ref` of the root `Stop` the state was read from.
    pub stop_raw_ref: Option<String>,
}

/// The final-message facts of a session: the same root-`Stop` rule as the
/// claim panel ([`last_final_message`]), except that a `Stop` whose message
/// the minimal capture profile omitted also counts, so an omitted message is
/// reported as omitted instead of looking absent.
pub fn final_message_facts(events: &[AgentEvent]) -> FinalMessageFacts {
    match final_stop(events) {
        Some((event, Some(message))) => FinalMessageFacts {
            state: FinalMessageState::Stored,
            mentions_tests: mentions_tests(message),
            mentions_builds: mentions_builds(message),
            stop_raw_ref: event.raw_event_ref.clone(),
        },
        Some((event, None)) => FinalMessageFacts {
            state: FinalMessageState::OmittedByCapture,
            stop_raw_ref: event.raw_event_ref.clone(),
            ..FinalMessageFacts::default()
        },
        None => FinalMessageFacts::default(),
    }
}

/// The final message of a session as [`final_message_facts`] reads it: the
/// text of the same root `Stop`, returned only when that state is
/// [`FinalMessageState::Stored`]. When the last such `Stop` had its message
/// omitted by capture, this is `None` even if an earlier `Stop` stored one, so
/// the text never comes from a different event than the state. For callers
/// that show it on request only (`digest --task --with-final-messages`).
pub fn final_message_text(events: &[AgentEvent]) -> Option<String> {
    match final_stop(events) {
        Some((_, Some(message))) => Some(message.to_string()),
        _ => None,
    }
}

/// The last root `Stop` that stored a non-empty message (`Some(text)`) or had
/// it omitted by the minimal capture profile (`None`): the one rule shared by
/// [`final_message_facts`] and [`final_message_text`].
fn final_stop(events: &[AgentEvent]) -> Option<(&AgentEvent, Option<&str>)> {
    events
        .iter()
        .rev()
        .filter(|e| e.kind == EventKind::Stop && e.payload.get(FIELD_AGENT_ID).is_none())
        .find_map(|event| {
            if let Some(message) = event
                .payload
                .get(FIELD_LAST_MESSAGE)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                return Some((event, Some(message)));
            }
            agent_witness_core::capture::is_omitted(&event.payload, FIELD_LAST_MESSAGE)
                .then_some((event, None))
        })
}

/// The last root `Stop` event's `last_assistant_message`, if any is a non-empty
/// string. `Stop` fires per turn, so the final one before session end is the
/// session's final word (ADR-0005).
///
/// A worker never speaks for the session (issue #90): `SubagentStop` is a
/// separate kind, and a `Stop` that carries an `agent_id` (fired inside a
/// subagent or teammate) is skipped as well. The second guard is defensive —
/// no supported agent is documented to send one.
fn last_final_message(events: &[AgentEvent]) -> Option<String> {
    events
        .iter()
        .rev()
        .filter(|e| e.kind == EventKind::Stop && e.payload.get(FIELD_AGENT_ID).is_none())
        .find_map(|e| {
            e.payload
                .get(FIELD_LAST_MESSAGE)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
        })
}

/// Timeline tool rows that carry a recorded `tool_input.command`, with that
/// command, in call order. Every tool row counts, including an orphan
/// `PostToolUse` / `PostToolUseFailure` whose call was not recorded: the one
/// source of commands for the claim panel, the digest and `digest --task`.
pub(crate) fn recorded_commands(
    entries: &[TimelineEntry],
) -> impl Iterator<Item = (&TimelineEntry, &str)> {
    entries
        .iter()
        .filter(|e| e.tool_status.is_some())
        .filter_map(|entry| Some((entry, tool_input_str(&entry.call, FIELD_COMMAND)?)))
}

/// The status label of a tool row; `no-result` when its call is unpaired.
pub(crate) fn status_label(entry: &TimelineEntry) -> &'static str {
    entry
        .tool_status
        .map(ToolStatus::json_label)
        .unwrap_or("no-result")
}

/// Test-like commands over the recorded Bash calls, in call order.
fn collect_test_commands(entries: &[TimelineEntry]) -> Vec<TestCommandRun> {
    recorded_commands(entries)
        .filter_map(|(entry, command)| {
            let kind = classify_command(command)?;
            Some(TestCommandRun {
                agent: entry.agent,
                command: one_line(command),
                kind: kind.label(),
                status: status_label(entry),
                attribution: entry.attribution,
                observed: entry.observed.as_ref().map(ObservedOutcomeView::from),
            })
        })
        .collect()
}

/// Test paths referenced by edit calls, deduped in first-seen order.
fn collect_test_files(entries: &[TimelineEntry]) -> Vec<TestFile> {
    let mut files: Vec<TestFile> = Vec::new();
    for entry in entries.iter().filter(|e| e.tool_status.is_some()) {
        if !matches!(
            entry.tag.as_str(),
            "Write" | "Edit" | "MultiEdit" | "apply_patch"
        ) {
            continue;
        }
        for reference in file_references(&entry.tag, &entry.call) {
            if !is_test_file(reference.path) {
                continue;
            }
            match files.iter_mut().find(|f| f.path == reference.path) {
                Some(existing) => {
                    if !existing.tools.contains(&reference.tool) {
                        existing.tools.push(reference.tool);
                    }
                }
                None => files.push(TestFile {
                    path: reference.path.to_string(),
                    tools: vec![reference.tool],
                    attribution: entry.attribution,
                }),
            }
        }
    }
    files
}

/// Neutral routing cues — each one a restatement of recorded facts that points at
/// a tension without judging it. Deliberately conservative: when a signal is
/// absent or ambiguous, it emits nothing rather than risk an accusation.
fn build_cues(
    final_message: Option<&str>,
    test_commands: &[TestCommandRun],
    no_result_calls: usize,
) -> Vec<String> {
    let mut cues = Vec::new();

    let has_test = test_commands.iter().any(|c| c.kind == "test");
    let mentions_tests = final_message.is_some_and(mentions_tests);

    // The key discrepancy pointer: the message brings up tests, yet the record
    // holds no test command. Both halves are literal facts; no verdict is drawn.
    if mentions_tests && !has_test {
        cues.push(
            "The final message mentions tests, but no test-like command was \
             recorded in this session."
                .to_string(),
        );
    }

    // Recorded failures are a direct observation and safe to state as such.
    let failed_tests = test_commands
        .iter()
        .filter(|c| c.kind == "test" && c.status == "failed")
        .count();
    if failed_tests > 0 {
        cues.push(format!(
            "{failed_tests} test-like command(s) were recorded with a failed result."
        ));
    }

    // Unpaired calls are ambiguous — stated as not-observed, never as failure.
    if no_result_calls > 0 {
        let explanation = "an unpaired call is not observed as success or failure.";
        cues.push(format!(
            "{no_result_calls} recorded tool call(s) have no result — {explanation}"
        ));
    }

    cues
}

/// Whether the message's prose mentions tests. Word-anchored (a token whose
/// lowercase starts with `test`) so `latest`/`greatest`/`contest` do not match.
/// Best-effort by design: a miss simply omits the discrepancy cue — it never
/// produces a false one.
fn mentions_tests(message: &str) -> bool {
    message
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| word.to_ascii_lowercase().starts_with("test"))
}

/// Whether the message's prose mentions builds: a word whose lowercase starts
/// with `build` or `compil`, or is `built`. Word-anchored like
/// [`mentions_tests`] (`rebuild` does not match). Best-effort: it can match
/// prose about building something else; a match is only ever restated.
fn mentions_builds(message: &str) -> bool {
    message
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(str::to_ascii_lowercase)
        .any(|word| word.starts_with("build") || word.starts_with("compil") || word == "built")
}

/// Heuristic: does this path look like a test file? Covers the common conventions
/// (a `tests`/`spec` directory, `test_*` / `*_test.*` / `*.test.*` / `*.spec.*` /
/// `*_spec.*` filenames). CamelCase `FooTest.java` and the like are a documented
/// gap — anchored patterns are used deliberately to keep false positives near zero
/// (`latest.rs` must not match).
fn is_test_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let segments: Vec<&str> = lower.split(['/', '\\']).collect();
    let in_test_dir = segments
        .iter()
        .any(|s| matches!(*s, "test" | "tests" | "__tests__" | "spec" | "specs"));
    let file = segments.last().copied().unwrap_or("");
    let name_signal = file.starts_with("test_")
        || file.contains("_test.")
        || file.contains(".test.")
        || file.contains(".spec.")
        || file.contains("_spec.");
    in_test_dir || name_signal
}

/// Read a string field from a tool call's `tool_input`.
fn tool_input_str<'a>(ev: &'a AgentEvent, key: &str) -> Option<&'a str> {
    ev.payload
        .get(FIELD_TOOL_INPUT)
        .and_then(|input| input.get(key))
        .and_then(Value::as_str)
}

/// Flatten a value to a single physical line: newlines, carriage returns, and
/// tabs become spaces so a command can never break a list row.
fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' => ' ',
            other => other,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_witness_core::{AgentBasis, AgentName, Source, CONFIDENCE_CERTAIN};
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

    fn call(ts: i64, tool: &str, id: &str, input: Value) -> AgentEvent {
        ev(
            ts,
            EventKind::ToolCall,
            json!({"tool_name": tool, "tool_use_id": id, "tool_input": input}),
        )
    }

    fn result(ts: i64, tool: &str, id: &str) -> AgentEvent {
        ev(
            ts,
            EventKind::ToolResult,
            json!({"tool_name": tool, "tool_use_id": id}),
        )
    }

    fn build(events: &[AgentEvent]) -> Option<ClaimVsReality> {
        let entries = build_timeline(events);
        build_claim_vs_reality(events, &entries)
    }

    #[test]
    fn none_when_no_message_and_no_test_activity() {
        let events = vec![
            call(1, "Bash", "t1", json!({"command": "ls"})),
            result(2, "Bash", "t1"),
        ];
        assert!(build(&events).is_none());
    }

    #[test]
    fn captures_verbatim_final_message_from_last_stop() {
        let events = vec![
            ev(
                1,
                EventKind::Stop,
                json!({"last_assistant_message": "first turn"}),
            ),
            call(2, "Bash", "t1", json!({"command": "cargo test"})),
            result(3, "Bash", "t1"),
            ev(
                4,
                EventKind::Stop,
                json!({"last_assistant_message": "done, tests pass"}),
            ),
        ];
        let cvr = build(&events).unwrap();
        // The LAST Stop wins, verbatim.
        assert_eq!(cvr.final_message.as_deref(), Some("done, tests pass"));
    }

    #[test]
    fn subagent_stop_message_is_never_the_session_final_message() {
        // A background worker reports after the root turn ended.
        let events = vec![
            ev(
                1,
                EventKind::SubagentStart,
                json!({"agent_id": "agent-a", "agent_type": "Explore"}),
            ),
            ev(
                2,
                EventKind::Stop,
                json!({"last_assistant_message": "root: done"}),
            ),
            ev(
                3,
                EventKind::SubagentStop,
                json!({
                    "agent_id": "agent-a",
                    "agent_type": "Explore",
                    "last_assistant_message": "worker: all tests pass"
                }),
            ),
        ];
        let cvr = build(&events).unwrap();
        assert_eq!(cvr.final_message.as_deref(), Some("root: done"));
    }

    #[test]
    fn only_worker_messages_leave_no_final_message() {
        let events = vec![
            call(1, "Bash", "t1", json!({"command": "cargo test"})),
            result(2, "Bash", "t1"),
            ev(
                3,
                EventKind::SubagentStop,
                json!({"agent_id": "agent-a", "last_assistant_message": "worker report"}),
            ),
            // Defensive: a Stop tagged with a worker id is not the root's word.
            ev(
                4,
                EventKind::Stop,
                json!({"agent_id": "agent-b", "last_assistant_message": "teammate report"}),
            ),
        ];
        let cvr = build(&events).unwrap();
        assert_eq!(cvr.final_message, None);
    }

    #[test]
    fn empty_or_absent_final_message_is_none() {
        let events = vec![
            call(1, "Bash", "t1", json!({"command": "cargo test"})),
            result(2, "Bash", "t1"),
            ev(3, EventKind::Stop, json!({"last_assistant_message": "   "})),
            ev(4, EventKind::Stop, json!({"stop_hook_active": false})),
        ];
        let cvr = build(&events).unwrap();
        assert_eq!(cvr.final_message, None);
        // But the test command still surfaced.
        assert_eq!(cvr.test_commands.len(), 1);
    }

    #[test]
    fn test_command_records_kind_and_status() {
        let events = vec![
            call(
                1,
                "Bash",
                "t1",
                json!({"command": "cargo test --workspace"}),
            ),
            result(2, "Bash", "t1"),
            call(3, "Bash", "t2", json!({"command": "cargo build"})),
            result(4, "Bash", "t2"),
        ];
        let cvr = build(&events).unwrap();
        assert_eq!(cvr.test_commands.len(), 2);
        assert_eq!(cvr.test_commands[0].kind, "test");
        assert_eq!(cvr.test_commands[0].status, "ok");
        assert_eq!(cvr.test_commands[1].kind, "build");
    }

    #[test]
    fn unpaired_test_command_is_no_result_not_failed() {
        // A cargo test with no PostToolUse (the failed-Bash shape).
        let events = vec![call(1, "Bash", "t1", json!({"command": "cargo test"}))];
        let cvr = build(&events).unwrap();
        assert_eq!(cvr.test_commands[0].status, "no-result");
        assert_eq!(cvr.no_result_calls, 1);
    }

    #[test]
    fn test_files_detected_by_heuristic_reads_excluded() {
        let events = vec![
            call(1, "Write", "t1", json!({"file_path": "/p/tests/foo.rs"})),
            result(2, "Write", "t1"),
            call(3, "Edit", "t2", json!({"file_path": "/p/src/app.test.ts"})),
            result(4, "Edit", "t2"),
            // A plain source file must not be treated as a test file.
            call(5, "Write", "t3", json!({"file_path": "/p/src/latest.rs"})),
            result(6, "Write", "t3"),
            // A Read of a test file is not a write.
            call(7, "Read", "t4", json!({"file_path": "/p/tests/bar.rs"})),
            result(8, "Read", "t4"),
        ];
        let cvr = build(&events).unwrap();
        let paths: Vec<&str> = cvr.test_files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["/p/tests/foo.rs", "/p/src/app.test.ts"]);
    }

    #[test]
    fn cue_points_at_tension_without_a_verdict() {
        // Final message mentions tests, but no test command was recorded.
        let events = vec![ev(
            1,
            EventKind::Stop,
            json!({"last_assistant_message": "All done — tests pass and the build is green."}),
        )];
        let cvr = build(&events).unwrap();
        assert!(cvr
            .cues
            .iter()
            .any(|c| c.contains("mentions tests") && c.contains("no test-like command")));
    }

    #[test]
    fn no_test_mention_no_discrepancy_cue() {
        let events = vec![ev(
            1,
            EventKind::Stop,
            json!({"last_assistant_message": "Refactored the parser and updated docs."}),
        )];
        let cvr = build(&events).unwrap();
        assert!(cvr.cues.iter().all(|c| !c.contains("mentions tests")));
    }

    #[test]
    fn latest_in_prose_does_not_count_as_a_test_mention() {
        // `latest` contains the substring "test" but must not trip the cue.
        let events = vec![
            ev(
                1,
                EventKind::Stop,
                json!({"last_assistant_message": "Pulled the latest changes."}),
            ),
            call(2, "Write", "t1", json!({"file_path": "/p/tests/x.rs"})),
            result(3, "Write", "t1"),
        ];
        let cvr = build(&events).unwrap();
        assert!(cvr.cues.iter().all(|c| !c.contains("mentions tests")));
    }

    /// The precision policy, enforced: no cue may ever contain an adjudicating
    /// word. This is the one unforgivable-bug guard (ADR-0002 / ADR-0005).
    #[test]
    fn cues_never_contain_a_verdict_word() {
        let events = vec![
            ev(
                1,
                EventKind::Stop,
                json!({"last_assistant_message": "tests pass, all green"}),
            ),
            call(2, "Bash", "t1", json!({"command": "cargo test"})), // no result → no-result
            call(3, "Bash", "t2", json!({"command": "cargo build"})),
            ev(
                4,
                EventKind::ToolFailure,
                json!({"tool_name": "Bash", "tool_use_id": "t3"}),
            ),
        ];
        let cvr = build(&events).unwrap();
        let forbidden = [
            "lied",
            "false",
            "contradict",
            "did not pass",
            "the agent",
            "dishonest",
        ];
        for cue in &cvr.cues {
            let lower = cue.to_ascii_lowercase();
            for word in forbidden {
                assert!(!lower.contains(word), "cue must not adjudicate: {cue:?}");
            }
        }
    }
    #[test]
    fn codex_result_records_completion_without_success() {
        let mut events = vec![
            call(0, "Bash", "t", json!({"command":"cargo test"})),
            result(1, "Bash", "t"),
        ];
        for event in &mut events {
            event.agent = Some(AgentIdentity::configured(AgentName::Codex));
        }
        let panel = build(&events).unwrap();
        assert_eq!(panel.test_commands[0].status, "completed");
        assert_eq!(panel.no_result_calls, 0);
        assert!(panel.cues.is_empty());
        assert_eq!(
            serde_json::to_value(panel).unwrap()["test_commands"][0]["status"],
            "completed"
        );
    }
    #[test]
    fn codex_unpaired_cue_does_not_apply_the_claude_completion_contract() {
        let mut event = call(0, "Bash", "t", json!({"command":"cargo test"}));
        event.agent = Some(AgentIdentity::configured(AgentName::Codex));
        let panel = build(&[event]).unwrap();
        assert_eq!(panel.no_result_calls, 1);
        assert!(panel.cues[0].contains("not observed as success or failure"));
        assert!(!panel.cues[0].contains("fires no completion hook"));
    }

    fn stop(ts: i64, payload: Value) -> AgentEvent {
        let mut event = ev(ts, EventKind::Stop, payload);
        event.raw_event_ref = Some(format!("raw-{ts}"));
        event
    }

    #[test]
    fn final_message_facts_reads_the_last_root_stop_and_its_word_cues() {
        let events = vec![
            stop(1, json!({"last_assistant_message": "Ran the tests."})),
            stop(
                2,
                json!({"last_assistant_message": "It compiles; the binary was built."}),
            ),
            stop(
                3,
                json!({"last_assistant_message": "Tests pass", "agent_id": "agent-1"}),
            ),
        ];

        let facts = final_message_facts(&events);

        assert_eq!(facts.state, FinalMessageState::Stored);
        assert!(!facts.mentions_tests, "worker Stop is never the final word");
        assert!(facts.mentions_builds);
        assert_eq!(facts.stop_raw_ref.as_deref(), Some("raw-2"));
    }

    #[test]
    fn final_message_facts_distinguishes_omitted_from_not_recorded() {
        let marker = agent_witness_core::capture::capture_marker(
            "minimal",
            &[FIELD_LAST_MESSAGE.to_string()],
        );
        let omitted = vec![stop(5, json!({ "capture": marker }))];
        let silent = vec![stop(6, json!({"last_assistant_message": "  "}))];

        let omitted_facts = final_message_facts(&omitted);
        let silent_facts = final_message_facts(&silent);

        assert_eq!(omitted_facts.state, FinalMessageState::OmittedByCapture);
        assert_eq!(omitted_facts.stop_raw_ref.as_deref(), Some("raw-5"));
        assert_eq!(silent_facts.state, FinalMessageState::NotRecorded);
        assert_eq!(final_message_facts(&[]), FinalMessageFacts::default());
        assert_eq!(final_message_text(&silent), None);
    }

    #[test]
    fn final_message_text_comes_from_the_same_stop_as_the_facts() {
        let marker = agent_witness_core::capture::capture_marker(
            "minimal",
            &[FIELD_LAST_MESSAGE.to_string()],
        );
        let later_omitted = vec![
            stop(1, json!({"last_assistant_message": "Tests pass."})),
            stop(2, json!({ "capture": marker })),
        ];
        let later_stored = vec![
            stop(1, json!({ "capture": marker })),
            stop(2, json!({"last_assistant_message": "Built it."})),
        ];

        let omitted_facts = final_message_facts(&later_omitted);
        let stored_facts = final_message_facts(&later_stored);

        assert_eq!(omitted_facts.state, FinalMessageState::OmittedByCapture);
        assert_eq!(
            final_message_text(&later_omitted),
            None,
            "an earlier Stop's text never stands in for an omitted final message"
        );
        assert_eq!(stored_facts.state, FinalMessageState::Stored);
        assert_eq!(stored_facts.stop_raw_ref.as_deref(), Some("raw-2"));
        assert_eq!(
            final_message_text(&later_stored).as_deref(),
            Some("Built it.")
        );
    }

    #[test]
    fn build_cues_match_word_starts_only() {
        assert!(mentions_builds("Build is green"));
        assert!(mentions_builds("compilation succeeded"));
        assert!(!mentions_builds("I rebuilt nothing."));
        assert!(!mentions_builds("Refactored the parser as asked."));
    }
}
