//! OTLP/JSON trace export (issue #101).
//!
//! The `otel-nested` fixture is **synthetic** (hand-written from the Claude
//! Code hooks documentation): no live session was captured. These tests pin
//! the mapping contract — nesting only where an `agent_id` was recorded,
//! unknown outcomes left `UNSET`, deterministic ids, and no content in the
//! default export — not upstream timing. Golden output lives in
//! `tests/golden/otel_nested.otlp.json`; regenerate after an intentional
//! mapping change with:
//!
//! ```text
//! UPDATE_GOLDEN=1 cargo nextest run -p agent-witness otlp_export
//! ```

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use agent_witness::otlp::{self, build_otlp_export, build_traces, to_otlp_json_line};
use agent_witness_core::{normalize, AgentEvent, FixedClock, Receiver, SessionRead, SessionStore};
use serde_json::Value;

const SCENARIO: &str = "otel-nested";
const BASE_TS: i64 = 1_700_000_000_000;
const TS_STEP: i64 = 1_000;
const STATUS_UNSET: u64 = 0;
const STATUS_ERROR: u64 = 2;
const CANARY: &str = "AW_CANARY_SECRET_otlp_5c2a";
const CANARY_SESSION: &str = "otlp-canary";

fn fixture_lines() -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(SCENARIO)
        .join("hooks.jsonl");
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

/// Normalize the fixture with deterministic times and `raw-<i>` refs.
fn fixture_events() -> Vec<AgentEvent> {
    fixture_lines()
        .iter()
        .enumerate()
        .map(|(i, line)| {
            let value = serde_json::from_str(line).unwrap();
            normalize(&value, BASE_TS + i as i64 * TS_STEP, &format!("raw-{i}")).unwrap()
        })
        .collect()
}

fn read_of(events: Vec<AgentEvent>) -> SessionRead {
    SessionRead {
        events,
        skipped_lines: 0,
    }
}

fn export_value(session: &str, events: Vec<AgentEvent>, full: bool) -> Value {
    serde_json::to_value(build_traces(session, &read_of(events), full)).unwrap()
}

fn spans(doc: &Value) -> &Vec<Value> {
    doc["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array()
        .unwrap()
}

fn attr<'v>(attributes: &'v Value, key: &str) -> Option<&'v Value> {
    attributes
        .as_array()?
        .iter()
        .find(|kv| kv["key"] == key)
        .map(|kv| &kv["value"])
}

fn attr_str<'v>(span: &'v Value, key: &str) -> Option<&'v str> {
    attr(&span["attributes"], key).and_then(|v| v["stringValue"].as_str())
}

fn span_named<'v>(doc: &'v Value, call_id: &str) -> &'v Value {
    spans(doc)
        .iter()
        .find(|s| attr_str(s, "gen_ai.tool.call.id") == Some(call_id))
        .unwrap_or_else(|| panic!("no span for {call_id}"))
}

fn agent_span<'v>(doc: &'v Value, agent_id: &str) -> &'v Value {
    spans(doc)
        .iter()
        .find(|s| {
            attr_str(s, "aw.span.type") == Some("subagent")
                && attr_str(s, "aw.agent.id") == Some(agent_id)
        })
        .unwrap_or_else(|| panic!("no subagent span for {agent_id}"))
}

fn golden_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
        .join("otel_nested.otlp.json")
}

#[test]
fn nested_trace_matches_golden() {
    let traces = build_traces(SCENARIO, &read_of(fixture_events()), false);
    let mut rendered = serde_json::to_string_pretty(&traces).unwrap();
    rendered.push('\n');
    let path = golden_path();
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        fs::write(&path, &rendered).unwrap();
    }
    let expected = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read {}: {e} (UPDATE_GOLDEN=1 to create)", path.display()));
    assert_eq!(
        rendered, expected,
        "golden mismatch; UPDATE_GOLDEN=1 to accept"
    );
}

#[test]
fn worker_tools_nest_under_their_recorded_subagent_and_the_rest_under_the_session() {
    let doc = export_value(SCENARIO, fixture_events(), false);
    let all = spans(&doc);
    let session = &all[0];
    assert_eq!(session["name"], "aw.session");
    assert!(session.get("parentSpanId").is_none());
    let session_id = session["spanId"].as_str().unwrap();
    let worker = agent_span(&doc, "agent-0001");
    let worker_id = worker["spanId"].as_str().unwrap();

    assert_eq!(worker["name"], "invoke_agent Explore");
    assert_eq!(worker["parentSpanId"], session_id);
    for call in ["toolu_0002", "toolu_0003", "toolu_0004"] {
        let span = span_named(&doc, call);
        assert_eq!(span["parentSpanId"], worker_id, "{call}");
        assert_eq!(attr_str(span, "aw.parent.basis"), Some("recorded_agent_id"));
        assert_eq!(attr_str(span, "gen_ai.agent.name"), Some("Explore"));
    }
    // The Agent tool call that launched the worker is not linked to it: the
    // hook stream does not record which call started which worker.
    for call in ["toolu_0001", "toolu_0005", "toolu_0006"] {
        let span = span_named(&doc, call);
        assert_eq!(span["parentSpanId"], session_id, "{call}");
        assert_eq!(attr_str(span, "aw.parent.basis"), Some("session_id"));
    }
    assert_eq!(all.len(), 9, "session + 6 tool spans + 2 subagent spans");
    let trace = session["traceId"].as_str().unwrap();
    assert!(all.iter().all(|s| s["traceId"] == trace));
    assert!(all.iter().all(|s| s["kind"] == 1));
}

#[test]
fn unobserved_outcomes_stay_unset_and_unknown_and_failures_are_errors() {
    let doc = export_value(SCENARIO, fixture_events(), false);
    for call in ["toolu_0003", "toolu_0006"] {
        let span = span_named(&doc, call);
        assert_eq!(span["status"]["code"], STATUS_UNSET, "{call}");
        assert_eq!(attr_str(span, "aw.outcome"), Some(otlp::OUTCOME_UNKNOWN));
        assert_eq!(
            attr(&span["attributes"], "aw.span.end_observed").unwrap()["boolValue"],
            false
        );
        // No invented duration: an unobserved end is the start.
        assert_eq!(span["startTimeUnixNano"], span["endTimeUnixNano"]);
        assert!(attr(&span["attributes"], "error.type").is_none());
    }
    let failed = span_named(&doc, "toolu_0004");
    assert_eq!(failed["status"]["code"], STATUS_ERROR);
    assert_eq!(attr_str(failed, "error.type"), Some("_OTHER"));
    assert_eq!(attr_str(failed, "aw.outcome"), Some("failed"));
    assert!(
        failed["status"].get("message").is_none(),
        "error text is content"
    );

    let ok = span_named(&doc, "toolu_0002");
    assert_eq!(
        ok["status"]["code"], STATUS_UNSET,
        "a result never upgrades to OK"
    );
    assert_eq!(attr_str(ok, "aw.outcome"), Some("ok"));

    let stopped = agent_span(&doc, "agent-0001");
    assert_eq!(attr_str(stopped, "aw.outcome"), Some("stopped"));
    let running = agent_span(&doc, "agent-0002");
    assert_eq!(attr_str(running, "aw.outcome"), Some(otlp::OUTCOME_UNKNOWN));
    assert_eq!(running["startTimeUnixNano"], running["endTimeUnixNano"]);
    assert_eq!(running["status"]["code"], STATUS_UNSET);
}

#[test]
fn no_model_spans_tokens_or_unrecorded_attributes_are_emitted() {
    let doc = export_value(SCENARIO, fixture_events(), false);
    for span in spans(&doc) {
        let op = attr_str(span, "gen_ai.operation.name");
        assert!(
            matches!(op, None | Some("execute_tool" | "invoke_agent")),
            "{op:?}"
        );
        for key in [
            "gen_ai.request.model",
            "gen_ai.usage.input_tokens",
            "gen_ai.usage.output_tokens",
            "gen_ai.provider.name",
        ] {
            assert!(attr(&span["attributes"], key).is_none(), "{key}");
        }
    }
}

/// Every attribute value named `key` or `key.end` across spans and events.
fn all_values(doc: &Value, key: &str) -> Vec<String> {
    let end = format!("{key}.end");
    let mut out = Vec::new();
    let mut take = |attributes: &Value| {
        for kv in attributes.as_array().into_iter().flatten() {
            if kv["key"] == key || kv["key"] == end.as_str() {
                out.push(kv["value"]["stringValue"].as_str().unwrap().to_string());
            }
        }
    };
    for span in spans(doc) {
        take(&span["attributes"]);
        for event in span["events"].as_array().into_iter().flatten() {
            take(&event["attributes"]);
        }
    }
    out
}

/// Every string in array attributes named `key` across spans.
fn array_values(doc: &Value, key: &str) -> Vec<String> {
    spans(doc)
        .iter()
        .filter_map(|span| attr(&span["attributes"], key))
        .flat_map(|value| value["arrayValue"]["values"].as_array().unwrap().clone())
        .map(|item| item["stringValue"].as_str().unwrap().to_string())
        .collect()
}

/// Every `raw_event_ref` the document cites, folded duplicates included.
fn cited_raw_refs(doc: &Value) -> Vec<String> {
    let mut cited = all_values(doc, "aw.raw_event_ref");
    cited.extend(array_values(doc, "aw.duplicate_refs"));
    cited.sort();
    cited
}

#[test]
fn every_recorded_event_is_cited_exactly_once() {
    let events = fixture_events();
    let doc = export_value(SCENARIO, events.clone(), false);
    let cited = cited_raw_refs(&doc);
    let mut recorded: Vec<String> = events
        .iter()
        .filter_map(|e| e.raw_event_ref.clone())
        .collect();
    recorded.sort();
    assert_eq!(cited, recorded, "events are never dropped, only content");
    let refs: Vec<String> = all_values(&doc, "aw.evidence_ref")
        .into_iter()
        .filter(|r| r != "aw:v1:otel-nested")
        .collect();
    assert_eq!(
        attr_str(&spans(&doc)[0], "aw.evidence_ref"),
        Some("aw:v1:otel-nested")
    );
    assert_eq!(refs.len(), events.len());
    assert!(refs.iter().all(|r| r.starts_with("aw:v1:otel-nested#raw-")));
    assert!(all_values(&doc, "aw.attribution")
        .iter()
        .all(|a| a == "direct"));
}

#[test]
fn default_export_carries_no_fixture_content() {
    let rendered = serde_json::to_string(&export_value(SCENARIO, fixture_events(), false)).unwrap();
    for content in [
        "Synthetic prompt",
        "Synthetic task",
        "Synthetic output",
        "Synthetic error",
        "Synthetic worker report",
        "Synthetic main-agent summary",
        "cargo test parser",
        "cargo clippy",
        "/home/user",
        "src/parser.rs",
    ] {
        assert!(!rendered.contains(content), "leaked {content:?}");
    }
}

fn span_ids(doc: &Value) -> HashMap<String, String> {
    spans(doc)
        .iter()
        .map(|s| {
            let key = s["name"].as_str().unwrap().to_string()
                + "|"
                + attr_str(s, "aw.raw_event_ref").unwrap_or("session");
            (key, s["spanId"].as_str().unwrap().to_string())
        })
        .collect()
}

#[test]
fn re_export_is_byte_identical_and_ids_are_unique() {
    let first =
        to_otlp_json_line(&build_traces(SCENARIO, &read_of(fixture_events()), false)).unwrap();
    let second =
        to_otlp_json_line(&build_traces(SCENARIO, &read_of(fixture_events()), false)).unwrap();
    assert_eq!(first, second);
    assert!(first.ends_with('\n'));
    assert_eq!(
        first.matches('\n').count(),
        1,
        "one OTLP file-exporter line"
    );

    let doc: Value = serde_json::from_str(&first).unwrap();
    let ids: Vec<&str> = spans(&doc)
        .iter()
        .map(|s| s["spanId"].as_str().unwrap())
        .collect();
    let unique: HashSet<&str> = ids.iter().copied().collect();
    assert_eq!(unique.len(), ids.len(), "duplicate span id");
    assert!(ids
        .iter()
        .all(|id| id.len() == 16 && *id != "0000000000000000"));
}

#[test]
fn ids_survive_appended_events_so_consumers_can_dedup() {
    let events = fixture_events();
    let partial = export_value(SCENARIO, events[..8].to_vec(), false);
    let complete = export_value(SCENARIO, events, false);
    let before = span_ids(&partial);
    let after = span_ids(&complete);
    for (key, id) in &before {
        assert_eq!(
            after.get(key),
            Some(id),
            "{key} changed id after more events"
        );
    }
    // The call that had no result yet keeps its id once its outcome is known.
    let pending = span_named(&partial, "toolu_0001");
    assert_eq!(attr_str(pending, "aw.outcome"), Some(otlp::OUTCOME_UNKNOWN));
    let done = span_named(&complete, "toolu_0001");
    assert_eq!(pending["spanId"], done["spanId"]);
    assert_eq!(attr_str(done, "aw.outcome"), Some("ok"));
    // Union by (traceId, spanId), as a consumer would dedup two deliveries.
    let keys: HashSet<(String, String)> = spans(&partial)
        .iter()
        .chain(spans(&complete))
        .map(|s| (s["traceId"].to_string(), s["spanId"].to_string()))
        .collect();
    assert_eq!(keys.len(), spans(&complete).len());
}

#[test]
fn different_sessions_get_different_traces_and_spans() {
    let a = export_value(SCENARIO, fixture_events(), false);
    let mut renamed = fixture_events();
    for event in &mut renamed {
        event.session = "otel-nested-copy".to_string();
    }
    let b = export_value("otel-nested-copy", renamed, false);
    assert_ne!(spans(&a)[0]["traceId"], spans(&b)[0]["traceId"]);
    let a_ids: HashSet<_> = spans(&a).iter().map(|s| s["spanId"].clone()).collect();
    assert!(spans(&b).iter().all(|s| !a_ids.contains(&s["spanId"])));
}

/// Synthetic payloads with a canary in every content field the hooks carry.
fn canary_payloads(transcript: &Path) -> Vec<String> {
    let s = CANARY_SESSION;
    let t = transcript.display();
    vec![
        format!(
            r#"{{"hook_event_name":"SessionStart","session_id":"{s}","cwd":"/w/{CANARY}","source":"startup","transcript_path":"{t}"}}"#
        ),
        format!(
            r#"{{"hook_event_name":"UserPromptSubmit","session_id":"{s}","cwd":"/w","prompt":"key {CANARY}"}}"#
        ),
        format!(
            r#"{{"hook_event_name":"SubagentStart","session_id":"{s}","agent_id":"a1","agent_type":"Explore"}}"#
        ),
        format!(
            r#"{{"hook_event_name":"PreToolUse","session_id":"{s}","cwd":"/w","tool_name":"Bash","tool_use_id":"t1","agent_id":"a1","agent_type":"Explore","tool_input":{{"command":"export TOKEN={CANARY}"}}}}"#
        ),
        format!(
            r#"{{"hook_event_name":"PostToolUseFailure","session_id":"{s}","tool_name":"Bash","tool_use_id":"t1","agent_id":"a1","agent_type":"Explore","tool_input":{{"command":"{CANARY}"}},"error":"failed: {CANARY}","is_interrupt":false}}"#
        ),
        format!(
            r#"{{"hook_event_name":"PreToolUse","session_id":"{s}","cwd":"/w","tool_name":"Write","tool_use_id":"t2","tool_input":{{"file_path":"/w/{CANARY}.rs","content":"{CANARY}"}}}}"#
        ),
        format!(
            r#"{{"hook_event_name":"PostToolUse","session_id":"{s}","tool_name":"Write","tool_use_id":"t2","tool_response":{{"stdout":"{CANARY}"}}}}"#
        ),
        format!(
            r#"{{"hook_event_name":"Notification","session_id":"{s}","cwd":"/w","notification_type":"idle_prompt","message":"{CANARY}"}}"#
        ),
        format!(
            r#"{{"hook_event_name":"SubagentStop","session_id":"{s}","agent_id":"a1","agent_type":"Explore","stop_hook_active":false,"last_assistant_message":"{CANARY}","agent_transcript_path":"/w/{CANARY}.jsonl"}}"#
        ),
        format!(
            r#"{{"hook_event_name":"Stop","session_id":"{s}","transcript_path":"{t}","last_assistant_message":"done {CANARY}"}}"#
        ),
    ]
}

fn record_canary_session(root: &Path, transcript_dir: &Path) -> SessionStore {
    let transcript = transcript_dir.join("transcript.jsonl");
    fs::write(
        &transcript,
        format!(
            r#"{{"type":"assistant","uuid":"u1","message":{{"model":"m","id":"msg1","content":[{{"type":"text","text":"{CANARY}"}}],"usage":{{"input_tokens":1,"output_tokens":2}}}}}}"#
        ),
    )
    .unwrap();
    let store = SessionStore::new(root);
    let mut rx = Receiver::new(store.clone());
    for payload in canary_payloads(&transcript) {
        rx.ingest(&payload, &FixedClock(BASE_TS)).unwrap();
    }
    let content = fs::read_to_string(&transcript).unwrap();
    rx.ingest_transcript(CANARY_SESSION, &content, &FixedClock(BASE_TS))
        .unwrap();
    store
}

#[test]
fn canaries_never_reach_the_default_otlp_export_but_full_is_opt_in() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = record_canary_session(&tmp.path().join("s"), tmp.path());
    let raw = store.read(CANARY_SESSION).unwrap();
    assert!(
        serde_json::to_string(&raw.events).unwrap().contains(CANARY),
        "test must be sensitive"
    );

    let minimized =
        to_otlp_json_line(&build_otlp_export(&store, CANARY_SESSION, false).unwrap()).unwrap();
    assert!(
        !minimized.contains(CANARY),
        "canary leaked into default OTLP export"
    );
    let doc: Value = serde_json::from_str(&minimized).unwrap();
    let failure = span_named(&doc, "t1");
    assert_eq!(failure["status"]["code"], STATUS_ERROR);
    assert_eq!(attr_str(failure, "aw.agent.id"), Some("a1"));

    let full =
        to_otlp_json_line(&build_otlp_export(&store, CANARY_SESSION, true).unwrap()).unwrap();
    assert!(full.contains(CANARY), "--full carries content");
    let doc: Value = serde_json::from_str(&full).unwrap();
    assert!(attr_str(span_named(&doc, "t1"), "gen_ai.tool.call.arguments").is_some());
}

#[test]
fn cli_writes_one_otlp_line_and_stays_minimized_by_default() {
    let home = tempfile::TempDir::new().unwrap();
    record_canary_session(&home.path().join(".agent-witness/sessions"), home.path());
    let run = |extra: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_agent-witness"))
            .env("HOME", home.path())
            .env_remove("XDG_RUNTIME_DIR")
            .args(["export", CANARY_SESSION, "--format", "otlp-json"])
            .args(extra)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        (
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    let (stdout, stderr) = run(&[]);
    assert_eq!(stdout.lines().count(), 1);
    assert!(!stdout.contains(CANARY));
    assert!(stderr.is_empty());
    let doc: Value = serde_json::from_str(stdout.trim_end()).unwrap();
    assert!(!spans(&doc).is_empty());

    let (full, warning) = run(&["--full"]);
    assert!(full.contains(CANARY));
    assert!(warning.contains("--full export includes everything recorded"));
}

/// Fixture events with the `toolu_0002` call and result delivered twice (hook
/// delivery is at-least-once), each re-delivery with its own raw line.
fn events_with_redelivered_tool_hooks() -> Vec<AgentEvent> {
    let lines = fixture_lines();
    let mut events = fixture_events();
    let redelivered = [(4, "raw-dup-call"), (5, "raw-dup-result")];
    for (offset, (line, raw)) in redelivered.iter().enumerate() {
        let value = serde_json::from_str(&lines[*line]).unwrap();
        let ts = BASE_TS + 5 * TS_STEP + 1 + offset as i64;
        events.insert(6 + offset, normalize(&value, ts, raw).unwrap());
    }
    events
}

#[test]
fn redelivered_tool_hooks_fold_into_one_span_and_are_each_cited_once() {
    let clean = export_value(SCENARIO, fixture_events(), false);
    let events = events_with_redelivered_tool_hooks();
    let doc = export_value(SCENARIO, events.clone(), false);

    let matching: Vec<&Value> = spans(&doc)
        .iter()
        .filter(|s| attr_str(s, "gen_ai.tool.call.id") == Some("toolu_0002"))
        .collect();
    assert_eq!(matching.len(), 1, "one call, one span");
    let span = matching[0];
    assert_eq!(span["spanId"], span_named(&clean, "toolu_0002")["spanId"]);
    assert_eq!(attr_str(span, "aw.span.id_basis"), Some("tool_use_id"));
    assert_eq!(attr_str(span, "aw.raw_event_ref"), Some("raw-4"));
    assert_eq!(attr_str(span, "aw.raw_event_ref.end"), Some("raw-5"));
    assert_eq!(
        array_values(&doc, "aw.duplicate_refs"),
        vec!["raw-dup-call", "raw-dup-result"]
    );
    assert_eq!(
        array_values(&doc, "aw.duplicate_evidence_refs"),
        vec![
            "aw:v1:otel-nested#raw-dup-call",
            "aw:v1:otel-nested#raw-dup-result"
        ]
    );
    assert_eq!(
        attr(&span["attributes"], "aw.duplicate_count").unwrap()["intValue"],
        "2"
    );
    // Folding changes neither the times nor the outcome of the first delivery.
    let original = span_named(&clean, "toolu_0002");
    assert_eq!(span["startTimeUnixNano"], original["startTimeUnixNano"]);
    assert_eq!(span["endTimeUnixNano"], original["endTimeUnixNano"]);
    assert_eq!(attr_str(span, "aw.outcome"), Some("ok"));
    assert_eq!(spans(&doc).len(), spans(&clean).len());

    let mut recorded: Vec<String> = events
        .iter()
        .filter_map(|e| e.raw_event_ref.clone())
        .collect();
    recorded.sort();
    assert_eq!(
        cited_raw_refs(&doc),
        recorded,
        "every event cited exactly once"
    );
}

#[test]
fn a_result_recorded_before_its_call_keeps_one_span() {
    let call = serde_json::json!({"hook_event_name": "PreToolUse", "session_id": "s",
        "tool_name": "Bash", "tool_use_id": "t1", "tool_input": {"command": "x"}});
    let result = serde_json::json!({"hook_event_name": "PostToolUse", "session_id": "s",
        "tool_name": "Bash", "tool_use_id": "t1", "tool_response": {"stdout": "y"}});
    let events = vec![
        normalize(&result, BASE_TS, "raw-0").unwrap(),
        normalize(&call, BASE_TS + TS_STEP, "raw-1").unwrap(),
    ];
    let doc = export_value("s", events, false);
    let tools: Vec<&Value> = spans(&doc)
        .iter()
        .filter(|s| attr_str(s, "aw.span.type") == Some("tool"))
        .collect();
    assert_eq!(tools.len(), 1);
    assert_eq!(attr_str(tools[0], "aw.raw_event_ref"), Some("raw-0"));
    assert_eq!(array_values(&doc, "aw.duplicate_refs"), vec!["raw-1"]);
    assert_eq!(cited_raw_refs(&doc), vec!["raw-0", "raw-1"]);
}

const CANARY_KEY: &str = "AW_CANARY_KEY_sk-live-123";

#[test]
fn payload_key_names_never_reach_the_default_export() {
    let mcp_call = serde_json::json!({"hook_event_name": "PreToolUse", "session_id": "k",
        "tool_name": "mcp__vault__lookup", "tool_use_id": "t1",
        "tool_input": {CANARY_KEY: "v", "file_path": "/w/a.rs"}});
    let mcp_result = serde_json::json!({"hook_event_name": "PostToolUse", "session_id": "k",
        "tool_name": "mcp__vault__lookup", "tool_use_id": "t1",
        "tool_input": {CANARY_KEY: "v"}, "tool_response": {"ok": true}});
    let full_recorded = vec![
        normalize(&mcp_call, BASE_TS, "raw-0").unwrap(),
        normalize(&mcp_result, BASE_TS + TS_STEP, "raw-1").unwrap(),
    ];
    // The same events recorded under the `minimal` capture profile, whose
    // stored marker already names the dropped key.
    let minimal_recorded: Vec<AgentEvent> = full_recorded
        .iter()
        .cloned()
        .map(|mut event| {
            agent_witness_core::capture::minimize_event(
                &mut event,
                agent_witness_core::capture::CAPTURE_MINIMAL_V1,
            );
            event
        })
        .collect();
    assert!(serde_json::to_string(&minimal_recorded)
        .unwrap()
        .contains(CANARY_KEY));

    for events in [full_recorded.clone(), minimal_recorded] {
        let doc = export_value("k", events, false);
        let rendered = serde_json::to_string(&doc).unwrap();
        assert!(!rendered.contains(CANARY_KEY), "key name leaked");
        assert!(!rendered.contains("tool_input.file_path"));
        let span = span_named(&doc, "t1");
        let omitted = attr(&span["attributes"], "aw.capture.omitted").unwrap();
        assert!(omitted.to_string().contains("\"tool_input.*\""));
    }
    let full = serde_json::to_string(&export_value("k", full_recorded, true)).unwrap();
    assert!(full.contains(CANARY_KEY), "--full is the opt-in");
}

/// Every span ends at or after its start, and every parent exists.
fn assert_well_formed(doc: &Value) {
    let ids: HashSet<&str> = spans(doc)
        .iter()
        .map(|s| s["spanId"].as_str().unwrap())
        .collect();
    for span in spans(doc) {
        let start: u64 = span["startTimeUnixNano"].as_str().unwrap().parse().unwrap();
        let end: u64 = span["endTimeUnixNano"].as_str().unwrap().parse().unwrap();
        assert!(end >= start, "{} ends before it starts", span["name"]);
        if let Some(parent) = span.get("parentSpanId") {
            assert!(
                ids.contains(parent.as_str().unwrap()),
                "{} has a dangling parent",
                span["name"]
            );
        }
    }
}

#[test]
fn every_span_ends_after_it_starts_and_every_parent_exists() {
    assert_well_formed(&export_value(SCENARIO, fixture_events(), false));
    assert_well_formed(&export_value(
        SCENARIO,
        events_with_redelivered_tool_hooks(),
        false,
    ));

    // Out-of-order receive times: each end arrives earlier than its start.
    let at = |value: Value, step: i64, raw: &str| {
        normalize(&value, BASE_TS + step * TS_STEP, raw).unwrap()
    };
    let events = vec![
        at(
            serde_json::json!({"hook_event_name": "SubagentStart", "session_id": "o",
                "agent_id": "a1", "agent_type": "Explore"}),
            3,
            "raw-0",
        ),
        at(
            serde_json::json!({"hook_event_name": "PreToolUse", "session_id": "o",
                "tool_name": "Read", "tool_use_id": "t1", "agent_id": "a1"}),
            5,
            "raw-1",
        ),
        at(
            serde_json::json!({"hook_event_name": "PostToolUse", "session_id": "o",
                "tool_name": "Read", "tool_use_id": "t1", "agent_id": "a1"}),
            4,
            "raw-2",
        ),
        at(
            serde_json::json!({"hook_event_name": "SubagentStop", "session_id": "o",
                "agent_id": "a1", "agent_type": "Explore"}),
            1,
            "raw-3",
        ),
    ];
    let doc = export_value("o", events, false);
    assert_well_formed(&doc);
    for span in [span_named(&doc, "t1"), agent_span(&doc, "a1")] {
        assert_eq!(span["startTimeUnixNano"], span["endTimeUnixNano"]);
        assert_eq!(
            attr(&span["attributes"], "aw.span.time_order_anomaly").unwrap()["boolValue"],
            true
        );
        assert_eq!(
            attr(&span["attributes"], "aw.span.end_observed").unwrap()["boolValue"],
            true
        );
    }
    let clean = export_value(SCENARIO, fixture_events(), false);
    assert!(spans(&clean)
        .iter()
        .all(|s| attr(&s["attributes"], "aw.span.time_order_anomaly").is_none()));
}
