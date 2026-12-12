//! Synthetic secret canaries through every core input route (issue #98).
//!
//! Every payload below is hand-written and synthetic. Each carries the canary
//! in a content field (prompt, command, file content, tool output, error text,
//! final message, notification text, transcript prose) or in malformed input.
//! Under the `minimal` profile no stored byte may contain the canary; under
//! `full` the same inputs must contain it, which proves the check can fail.

use std::fs;
use std::path::Path;

use agent_witness_core::capture::{self, CaptureProfile, CAPTURE_MINIMAL_V1};
use agent_witness_core::{EventKind, FixedClock, Receiver, SessionStore, UNKNOWN_SESSION};
use serde_json::json;

const CANARY: &str = "AW_CANARY_SECRET_9f2c";
const TS: i64 = 1_700_000_000_000;
const SESSION: &str = "canary-session";

/// One synthetic payload per hook route, each carrying the canary in content.
fn hook_payloads() -> Vec<String> {
    let base = |event: &str, extra: serde_json::Value| {
        let mut value = json!({
            "hook_event_name": event,
            "session_id": SESSION,
            "cwd": "/work/repo",
            "transcript_path": "/home/example/.claude/projects/p/canary-session.jsonl",
        });
        value
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        value.to_string()
    };
    vec![
        base(
            "SessionStart",
            json!({"source": "startup", "initial_context": CANARY}),
        ),
        base(
            "UserPromptSubmit",
            json!({"prompt": format!("use token {CANARY}"), "prompt_id": "p1"}),
        ),
        base(
            "PreToolUse",
            json!({"tool_name": "Bash", "tool_use_id": "t1",
            "tool_input": {"command": format!("curl -H 'Authorization: {CANARY}'"), "description": CANARY}}),
        ),
        base(
            "PreToolUse",
            json!({"tool_name": "Write", "tool_use_id": "t2",
            "tool_input": {"file_path": "/work/repo/.env", "content": format!("KEY={CANARY}")}}),
        ),
        base(
            "PreToolUse",
            json!({"tool_name": "Edit", "tool_use_id": "t3",
            "tool_input": {"file_path": "/work/repo/a.rs", "old_string": CANARY, "new_string": CANARY}}),
        ),
        base(
            "PreToolUse",
            json!({"tool_name": "apply_patch", "tool_use_id": "t4",
            "tool_input": {"command": ["apply_patch", format!("+{CANARY}")]}}),
        ),
        base(
            "PostToolUse",
            json!({"tool_name": "Bash", "tool_use_id": "t1", "duration_ms": 12,
            "tool_response": {"stdout": CANARY, "stderr": CANARY}}),
        ),
        base(
            "PostToolUseFailure",
            json!({"tool_name": "Bash", "tool_use_id": "t5",
            "tool_input": {"command": CANARY}, "error": CANARY, "is_interrupt": false}),
        ),
        base(
            "Notification",
            json!({"notification_type": "permission_prompt", "message": CANARY}),
        ),
        base(
            "PermissionRequest",
            json!({"tool_name": "Bash", "tool_input": {"command": CANARY}}),
        ),
        base(
            "SubagentStop",
            json!({"agent_id": "a1", "last_assistant_message": CANARY}),
        ),
        base(
            "Stop",
            json!({"stop_hook_active": false, "last_assistant_message": format!("done {CANARY}")}),
        ),
        base("SessionEnd", json!({"reason": "prompt_input_exit"})),
        base("FutureHook", json!({"payload_text": CANARY})),
        format!(r#"{{"hook_event_name":"Stop","last_assistant_message":"{CANARY}"}}"#),
        format!(r#"{{ "session_id": "{SESSION}", broken {CANARY}"#),
        format!(r#"["{CANARY}"]"#),
    ]
}

fn ingest_all(root: &Path, profile: CaptureProfile) -> Receiver {
    let mut rx = Receiver::with_capture_profile(SessionStore::new(root), profile);
    for payload in hook_payloads() {
        rx.ingest(&payload, &FixedClock(TS)).unwrap();
    }
    let transcript = format!(
        r#"{{"type":"assistant","uuid":"u1","message":{{"model":"m","id":"msg1","content":[{{"type":"text","text":"{CANARY}"}}],"usage":{{"input_tokens":3,"output_tokens":4}}}}}}"#
    );
    rx.ingest_transcript(SESSION, &transcript, &FixedClock(TS))
        .unwrap();
    rx
}

/// Every byte of every file under the store root.
fn store_bytes(root: &Path) -> String {
    let mut all = String::new();
    for dir in fs::read_dir(root).unwrap() {
        for file in fs::read_dir(dir.unwrap().path()).unwrap() {
            all.push_str(&fs::read_to_string(file.unwrap().path()).unwrap());
        }
    }
    all
}

#[test]
fn minimal_profile_persists_no_canary_in_raw_events_or_sidecars() {
    let tmp = tempfile::TempDir::new().unwrap();
    let rx = ingest_all(tmp.path(), CaptureProfile::Minimal);

    assert!(
        !store_bytes(tmp.path()).contains(CANARY),
        "a canary reached the store under the minimal profile"
    );

    // Every record is labelled; nothing claims to be verbatim.
    for session in [SESSION, UNKNOWN_SESSION] {
        let raw = rx.store().read_raw(session).unwrap();
        assert!(!raw.records.is_empty());
        for record in &raw.records {
            assert_eq!(record.capture.as_deref(), Some(CAPTURE_MINIMAL_V1));
        }
        for event in rx.store().read(session).unwrap().events {
            assert_eq!(
                capture::capture_profile_marker(&event.payload),
                Some(CAPTURE_MINIMAL_V1),
                "{event:?}"
            );
        }
    }
}

#[test]
fn minimal_profile_keeps_allowlisted_metadata_and_names_omissions() {
    let tmp = tempfile::TempDir::new().unwrap();
    let rx = ingest_all(tmp.path(), CaptureProfile::Minimal);
    let events = rx.store().read(SESSION).unwrap().events;

    let write = events
        .iter()
        .find(|e| e.payload["tool_use_id"] == json!("t2"))
        .unwrap();
    assert_eq!(write.kind, EventKind::ToolCall);
    assert_eq!(write.payload["tool_name"], json!("Write"));
    assert_eq!(
        write.payload["tool_input"]["file_path"],
        json!("/work/repo/.env")
    );
    assert!(capture::is_omitted(&write.payload, "tool_input.content"));

    let bash = events
        .iter()
        .find(|e| e.payload["tool_use_id"] == json!("t1") && e.kind == EventKind::ToolCall)
        .unwrap();
    assert!(capture::is_omitted(&bash.payload, "tool_input.command"));

    let prompt = events
        .iter()
        .find(|e| e.kind == EventKind::Prompt && e.payload["prompt_id"] == json!("p1"))
        .unwrap();
    assert!(capture::is_omitted(&prompt.payload, "prompt"));

    let stop = events.iter().find(|e| e.kind == EventKind::Stop).unwrap();
    assert!(capture::is_omitted(&stop.payload, "last_assistant_message"));
    assert_eq!(stop.payload["stop_hook_active"], json!(false));

    let failure = events
        .iter()
        .find(|e| e.kind == EventKind::ToolFailure)
        .unwrap();
    assert_eq!(failure.payload["is_interrupt"], json!(false));

    // Transcript prose is omitted, but usage accounting still works.
    let transcript = events
        .iter()
        .find(|e| e.source == agent_witness_core::Source::Transcript)
        .unwrap();
    assert!(capture::is_omitted(&transcript.payload, "text"));
    let usage = rx.store().read_usage(SESSION).unwrap().unwrap();
    assert_eq!(usage.per_model[0].output_tokens, 4);

    // A payload that is not a JSON object is dropped whole and disclosed.
    let unknown = rx.store().read_raw(UNKNOWN_SESSION).unwrap();
    assert!(unknown
        .records
        .iter()
        .any(|r| r.raw.is_empty() && r.omitted_fields == [capture::OMITTED_WHOLE_PAYLOAD]));
}

#[test]
fn full_profile_still_stores_the_canaries_so_the_check_is_meaningful() {
    let tmp = tempfile::TempDir::new().unwrap();
    let rx = ingest_all(tmp.path(), CaptureProfile::Full);
    let raw = fs::read_to_string(tmp.path().join(SESSION).join("raw.jsonl")).unwrap();
    let events = fs::read_to_string(tmp.path().join(SESSION).join("events.jsonl")).unwrap();
    assert!(raw.contains(CANARY));
    assert!(events.contains(CANARY));
    // Signal text stays omitted under full, as before #98.
    let notification = rx
        .store()
        .read_raw(SESSION)
        .unwrap()
        .records
        .into_iter()
        .find(|r| r.raw.contains("Notification"))
        .unwrap();
    assert!(!notification.raw.contains(CANARY));
    assert_eq!(notification.capture, None);
}

#[test]
fn pre_issue_98_records_without_capture_markers_still_read() {
    // A raw line and an event line exactly as written before #98.
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("old");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("raw.jsonl"),
        "{\"v\":1,\"ts\":1,\"session\":\"old\",\"raw_ref\":\"raw-0\",\"raw\":\"{\\\"hook_event_name\\\":\\\"Stop\\\"}\"}\n",
    )
    .unwrap();
    fs::write(
        dir.join("events.jsonl"),
        "{\"v\":1,\"ts\":1,\"session\":\"old\",\"source\":\"hooks\",\"kind\":\"stop\",\"attribution\":\"direct\",\"confidence\":1.0,\"raw_event_ref\":\"raw-0\",\"payload\":{\"hook_event_name\":\"Stop\"}}\n",
    )
    .unwrap();
    let store = SessionStore::new(tmp.path());
    let raw = store.read_raw("old").unwrap();
    assert_eq!(raw.skipped_lines, 0);
    assert_eq!(raw.records[0].capture, None);
    let read = store.read("old").unwrap();
    assert_eq!(read.skipped_lines, 0);
    assert!(capture::omitted_fields(&read.events[0].payload).is_empty());

    // Appending under minimal to an old session keeps both readable.
    let mut rx = Receiver::with_capture_profile(store.clone(), CaptureProfile::Minimal);
    rx.ingest(
        r#"{"hook_event_name":"Stop","session_id":"old","last_assistant_message":"x"}"#,
        &FixedClock(TS),
    )
    .unwrap();
    assert_eq!(store.read("old").unwrap().events.len(), 2);
    assert_eq!(store.read_raw("old").unwrap().records[1].raw_ref, "raw-1");
}

#[cfg(unix)]
#[test]
fn new_store_directories_and_files_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().join("fresh").join("sessions");
    ingest_all(&root, CaptureProfile::Full);
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&root), 0o700);
    assert_eq!(mode(&tmp.path().join("fresh")), 0o700);
    let session = root.join(SESSION);
    assert_eq!(mode(&session), 0o700);
    for file in ["raw.jsonl", "events.jsonl", "meta.json", "usage.json"] {
        assert_eq!(mode(&session.join(file)), 0o600, "{file}");
    }
}

#[cfg(unix)]
#[test]
fn existing_directory_permissions_are_not_changed() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().join("sessions");
    fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    ingest_all(&root, CaptureProfile::Minimal);
    assert_eq!(
        fs::metadata(&root).unwrap().permissions().mode() & 0o777,
        0o755
    );
}
