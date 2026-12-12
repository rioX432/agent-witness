//! Subagent lifecycle through the real ingest → report path (issue #90).
//!
//! Both fixtures are **synthetic** (doc-derived, hand-written): no live Claude
//! Code or Codex subagent run was captured. These tests pin the contract the
//! docs describe, not observed upstream timing.

use std::path::Path;

use agent_witness::report::{build_report, JsonExporter, SessionExporter};
use agent_witness_core::{
    summarize, AgentBasis, AgentIdentity, AgentName, EventKind, FixedClock, Receiver, SessionRead,
    SessionStore,
};
use serde_json::Value;

const FIXED_TS: i64 = 1_700_000_000_000;

fn fixture_lines(scenario: &str) -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(scenario)
        .join("hooks.jsonl");
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn ingest(scenario: &str, agent: AgentName, root: &Path) -> SessionRead {
    let mut receiver = Receiver::new(SessionStore::new(root));
    let identity = AgentIdentity {
        name: agent,
        basis: AgentBasis::Configured,
    };
    for line in fixture_lines(scenario) {
        receiver
            .ingest_with_agent(&line, &FixedClock(FIXED_TS), Some(identity))
            .unwrap();
    }
    receiver.store().read(scenario).unwrap()
}

fn count(read: &SessionRead, kind: EventKind) -> usize {
    read.events.iter().filter(|e| e.kind == kind).count()
}

fn report_json(scenario: &str, read: &SessionRead) -> Value {
    let report = build_report(scenario, read, Some(FIXED_TS));
    serde_json::from_str(&JsonExporter.export(&report).unwrap()).unwrap()
}

#[test]
fn claude_subagents_are_recorded_without_error_events() {
    let tmp = tempfile::TempDir::new().unwrap();
    let read = ingest("claude-subagent", AgentName::ClaudeCode, tmp.path());
    assert_eq!(read.skipped_lines, 0);
    assert_eq!(count(&read, EventKind::Error), 0, "subagent hooks must map");
    assert_eq!(count(&read, EventKind::SubagentStart), 2);
    assert_eq!(count(&read, EventKind::SubagentStop), 2);

    // Worker tool calls keep the identity the hook supplied.
    let worker_tools: Vec<_> = read
        .events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::ToolCall | EventKind::ToolResult))
        .filter(|e| e.payload["agent_id"] == "agent-0001")
        .collect();
    assert_eq!(worker_tools.len(), 2);
    assert!(worker_tools
        .iter()
        .all(|e| e.payload["agent_type"] == "Explore"));
    // The main agent's own Agent tool calls carry no worker id.
    assert!(read
        .events
        .iter()
        .filter(|e| e.payload["tool_name"] == "Agent")
        .all(|e| e.payload.get("agent_id").is_none()));
}

#[test]
fn claude_worker_report_after_main_stop_is_never_the_final_message() {
    let tmp = tempfile::TempDir::new().unwrap();
    let read = ingest("claude-subagent", AgentName::ClaudeCode, tmp.path());
    // The last hook line in the fixture is the background worker's SubagentStop.
    assert_eq!(read.events.last().unwrap().kind, EventKind::SubagentStop);

    let json = report_json("claude-subagent", &read);
    let final_message = json["claim_vs_reality"]["final_message"].as_str().unwrap();
    assert!(final_message.starts_with("Synthetic main-agent summary"));
    assert!(!final_message.contains("background report"));

    // The late worker stop does not make the session look mid-turn.
    let summary = summarize("claude-subagent", Some(FIXED_TS), &read.events);
    assert!(summary.last_is_stop);
}

#[test]
fn codex_subagent_hooks_map_and_tool_calls_stay_unattributed() {
    let tmp = tempfile::TempDir::new().unwrap();
    let read = ingest("codex-subagent", AgentName::Codex, tmp.path());
    assert_eq!(count(&read, EventKind::Error), 0);
    assert_eq!(count(&read, EventKind::SubagentStart), 1);
    assert_eq!(count(&read, EventKind::SubagentStop), 1);

    let stop = read
        .events
        .iter()
        .find(|e| e.kind == EventKind::SubagentStop)
        .unwrap();
    assert_eq!(stop.payload["agent_id"], "agent-0001");
    assert_eq!(stop.payload["turn_id"], "turn-0001");
    // Codex documents no agent_id on tool hooks: never inferred from ordering.
    assert!(read
        .events
        .iter()
        .filter(|e| e.kind == EventKind::ToolCall)
        .all(|e| e.payload.get("agent_id").is_none()));

    let json = report_json("codex-subagent", &read);
    assert_eq!(
        json["claim_vs_reality"]["final_message"],
        "Synthetic main-agent summary: delegated lint finished."
    );
}
