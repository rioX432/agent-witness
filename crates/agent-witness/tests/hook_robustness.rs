//! Hook robustness audit (#97): `emit` must not block the agent, must not
//! exit with the blocking code, and must keep partial or duplicated delivery
//! visible rather than silently wrong.
//!
//! All sockets and stores live in temporary directories.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_witness::emit::{self, EmitOutcome};
use agent_witness::watch;
use agent_witness_core::{
    session_gaps, AgentIdentity, AgentName, CaptureProfile, Clock, EventKind, FixedClock, Receiver,
    SessionStore, Source,
};
use tokio::io::AsyncReadExt;

/// Large enough to fill a unix socket send buffer, so `write_all` blocks on a
/// peer that never reads.
const STALL_PAYLOAD_PAD: usize = 8 * 1024 * 1024;
/// Exit code Claude Code (and Codex, for some events) treat as "block".
const BLOCKING_EXIT_CODE: i32 = 2;

fn padded(hook: &str, session: &str, pad: usize) -> String {
    format!(
        r#"{{"session_id":"{session}","hook_event_name":"{hook}","reason":"other","tool_name":"Bash","tool_use_id":"t1","tool_input":{{"command":"{}"}}}}"#,
        "x".repeat(pad)
    )
}

struct Dirs {
    _tmp: tempfile::TempDir,
    socket: PathBuf,
    root: PathBuf,
}

fn dirs() -> Dirs {
    let tmp = tempfile::TempDir::new().unwrap();
    Dirs {
        socket: tmp.path().join("w.sock"),
        root: tmp.path().join("sessions"),
        _tmp: tmp,
    }
}

fn events(root: &Path, session: &str) -> Vec<agent_witness_core::AgentEvent> {
    SessionStore::new(root).read(session).unwrap().events
}

/// A daemon that accepts connections and never reads them.
fn stalled_listener(socket: &Path) -> std::os::unix::net::UnixListener {
    std::os::unix::net::UnixListener::bind(socket).unwrap()
}

#[tokio::test]
async fn short_budget_hook_falls_back_within_its_budget_when_the_daemon_stalls() {
    let d = dirs();
    let _listener = stalled_listener(&d.socket);
    let payload = padded("SessionEnd", "stall-end", STALL_PAYLOAD_PAD);

    let started = Instant::now();
    let outcome = emit::run_emit(&d.socket, &d.root, payload, false)
        .await
        .unwrap();
    let elapsed = started.elapsed();

    assert_eq!(outcome, EmitOutcome::Fallback);
    // Claude Code's SessionEnd budget is 1.5 s; Codex defaults to 1 s.
    assert!(elapsed < Duration::from_secs(1), "took {elapsed:?}");
    assert_eq!(events(&d.root, "stall-end").len(), 1);
}

/// One assistant line the transcript adapter turns into an observed event.
const TRANSCRIPT_LINE: &str = r#"{"type":"assistant","uuid":"tx-1","timestamp":"2026-07-02T02:36:29.167Z","message":{"content":[{"type":"text","text":"done"}]}}"#;

fn session_end_with_transcript(session: &str, dir: &Path) -> String {
    let transcript = dir.join(format!("{session}.jsonl"));
    std::fs::write(&transcript, TRANSCRIPT_LINE).unwrap();
    format!(
        r#"{{"session_id":"{session}","hook_event_name":"SessionEnd","reason":"other","transcript_path":"{}"}}"#,
        transcript.display()
    )
}

#[tokio::test]
async fn short_budget_fallback_leaves_transcript_and_summary_to_a_busy_daemon() {
    let d = dirs();
    // Connects (backlog) but never answers: a daemon still busy with the
    // previous Stop. It holds the queued payload and runs the supplements
    // itself once it reads it, so the fallback must not race it.
    let _listener = stalled_listener(&d.socket);
    let payload = session_end_with_transcript("busy-end", d._tmp.path());

    let outcome = emit::run_emit(&d.socket, &d.root, payload, true)
        .await
        .unwrap();

    assert_eq!(outcome, EmitOutcome::Fallback);
    let recorded = events(&d.root, "busy-end");
    assert_eq!(recorded.len(), 1, "hook record only: {recorded:?}");
    assert_eq!(recorded[0].kind, EventKind::SessionEnd);
    assert!(!d.root.join("busy-end").join("summary.json").exists());
}

#[tokio::test]
async fn short_budget_fallback_without_a_daemon_still_runs_the_supplements() {
    let d = dirs();
    // No socket at all: nothing else will ever ingest this transcript.
    let payload = session_end_with_transcript("solo-end", d._tmp.path());

    let outcome = emit::run_emit(&d.socket, &d.root, payload, true)
        .await
        .unwrap();

    assert_eq!(outcome, EmitOutcome::Fallback);
    let recorded = events(&d.root, "solo-end");
    assert_eq!(recorded.len(), 2, "hook record + transcript: {recorded:?}");
    assert!(recorded.iter().any(|e| e.source == Source::Transcript));
    assert!(d.root.join("solo-end").join("summary.json").exists());
}

#[tokio::test]
async fn other_hooks_fall_back_after_the_forward_deadline_when_the_daemon_stalls() {
    let d = dirs();
    let _listener = stalled_listener(&d.socket);
    let payload = padded("PreToolUse", "stall-tool", STALL_PAYLOAD_PAD);

    let started = Instant::now();
    let outcome = emit::run_emit(&d.socket, &d.root, payload, false)
        .await
        .unwrap();
    let elapsed = started.elapsed();

    assert_eq!(outcome, EmitOutcome::Fallback);
    // Bounded by the 5 s forward deadline, far below the 600 s hook default.
    assert!(elapsed >= Duration::from_secs(4), "took {elapsed:?}");
    assert!(elapsed < Duration::from_secs(10), "took {elapsed:?}");
    assert_eq!(events(&d.root, "stall-tool").len(), 1);
}

#[tokio::test]
async fn lost_ack_duplicates_the_record_and_the_duplicate_is_reported() {
    let d = dirs();
    let listener = tokio::net::UnixListener::bind(&d.socket).unwrap();
    let root = d.root.clone();
    // Persists the payload like the daemon would, then closes without an ack
    // (the daemon crashing between write and ack).
    let fake = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut message = String::new();
        stream.read_to_string(&mut message).await.unwrap();
        let mut receiver = Receiver::new(SessionStore::new(&root));
        receiver.ingest(&message, &FixedClock(1)).unwrap();
        drop(stream);
    });
    let payload = r#"{"session_id":"dup","hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"t1","tool_input":{"command":"true"}}"#;

    let outcome = emit::run_emit(&d.socket, &d.root, payload.to_string(), false)
        .await
        .unwrap();
    fake.await.unwrap();

    assert_eq!(outcome, EmitOutcome::Fallback, "no ack means fallback");
    let recorded = events(&d.root, "dup");
    assert_eq!(recorded.len(), 2, "at-least-once: the record is duplicated");
    let gaps = session_gaps(&recorded);
    assert_eq!(gaps.possible_duplicate_deliveries, 1);
}

#[tokio::test]
async fn zero_byte_probe_records_nothing_but_empty_hook_input_is_still_recorded() {
    let d = dirs();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let (socket, root) = (d.socket.clone(), d.root.clone());
    let clock: Arc<dyn Clock + Send + Sync> = Arc::new(FixedClock(1));
    let server = tokio::spawn(async move {
        watch::run_watch(&socket, &root, clock, false, async {
            let _ = stop_rx.await;
        })
        .await
    });
    for _ in 0..500 {
        if d.socket.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Probe: connect and close without sending.
    drop(tokio::net::UnixStream::connect(&d.socket).await.unwrap());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(SessionStore::new(&d.root)
        .list_sessions()
        .unwrap()
        .is_empty());

    // A hook that sends nothing on stdin with no `--agent`: the daemon ignores
    // the empty connection, so emit falls back and records an error event.
    let outcome = emit::run_emit(&d.socket, &d.root, String::new(), false)
        .await
        .unwrap();
    assert_eq!(outcome, EmitOutcome::Fallback);
    // With `--agent` the envelope is never empty, so the daemon records it.
    let outcome = emit::run_emit_with_agent(
        &d.socket,
        &d.root,
        String::new(),
        false,
        Some(AgentIdentity::configured(AgentName::ClaudeCode)),
    )
    .await
    .unwrap();
    assert_eq!(outcome, EmitOutcome::Forwarded);

    let _ = stop_tx.send(());
    server.await.unwrap().unwrap();
    let store = SessionStore::new(&d.root);
    let all: Vec<_> = store
        .list_sessions()
        .unwrap()
        .into_iter()
        .flat_map(|s| store.read(&s).unwrap().events)
        .collect();
    assert_eq!(all.len(), 2);
    assert!(all.iter().all(|e| e.kind == EventKind::Error));
}

/// A tool call whose command holds a byte (0xff) that is not valid UTF-8.
fn lossy_tool_call(session: &str) -> Vec<u8> {
    let mut bytes = format!(
        r#"{{"session_id":"{session}","hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"t1","tool_input":{{"command":"echo "#
    )
    .into_bytes();
    bytes.push(0xff);
    bytes.extend_from_slice(br#""}}"#);
    bytes
}

fn assert_lossy_error(store: &SessionStore, session: &str) {
    let recorded = store.read(session).unwrap().events;
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].kind, EventKind::Error);
    let raw = store.read_raw(session).unwrap().records;
    assert_eq!(raw.len(), 1);
    assert!(
        raw[0].lossy_utf8,
        "lossy text is never presented as verbatim"
    );
    assert!(raw[0].raw.contains('\u{FFFD}'));
}

#[tokio::test]
async fn lossy_stdin_keeps_its_marker_through_the_daemon() {
    let d = dirs();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let (socket, root) = (d.socket.clone(), d.root.clone());
    let clock: Arc<dyn Clock + Send + Sync> = Arc::new(FixedClock(1));
    let server = tokio::spawn(async move {
        watch::run_watch(&socket, &root, clock, false, async {
            let _ = stop_rx.await;
        })
        .await
    });
    for _ in 0..500 {
        if d.socket.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // With `--agent` (envelope) and without (the marker forces an envelope).
    let outcome = emit::run_emit_bytes(
        &d.socket,
        &d.root,
        lossy_tool_call("lossy-bin"),
        false,
        Some(AgentIdentity::configured(AgentName::ClaudeCode)),
        CaptureProfile::Full,
    )
    .await
    .unwrap();
    assert_eq!(outcome, EmitOutcome::Forwarded);
    let outcome = emit::run_emit_bytes(
        &d.socket,
        &d.root,
        lossy_tool_call("lossy-legacy"),
        false,
        None,
        CaptureProfile::Full,
    )
    .await
    .unwrap();
    assert_eq!(outcome, EmitOutcome::Forwarded);

    let _ = stop_tx.send(());
    server.await.unwrap().unwrap();
    let store = SessionStore::new(&d.root);
    assert_lossy_error(&store, "lossy-bin");
    assert_lossy_error(&store, "lossy-legacy");
}

fn emit_binary(home: &Path, stdin: &[u8]) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_agent-witness"))
        .args(["emit", "--agent", "claude-code", "--no-transcript"])
        .env("HOME", home)
        .env_remove("XDG_RUNTIME_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn emit_binary_exits_zero_silently_and_never_with_the_blocking_code() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let ok = emit_binary(
        &home,
        br#"{"session_id":"ok","hook_event_name":"Stop","stop_hook_active":false}"#,
    );
    assert_eq!(ok.status.code(), Some(0));
    assert!(ok.stdout.is_empty(), "stdout is parsed by some hook events");

    // Not UTF-8: recorded as an error event with a raw record marked
    // `lossy_utf8`, not a hook failure.
    let bad = emit_binary(&home, &[0xff, 0xfe, b'{']);
    assert_eq!(bad.status.code(), Some(0));
    assert!(bad.stdout.is_empty());
    let store = SessionStore::new(home.join(".agent-witness").join("sessions"));
    let sessions = store.list_sessions().unwrap();
    assert_eq!(sessions.len(), 2, "{sessions:?}");
    // Invalid bytes inside a JSON string still parse once decoded lossily;
    // they must not be stored as if verbatim or projected as a tool call.
    let inside = emit_binary(&home, &lossy_tool_call("lossy-bin"));
    assert_eq!(inside.status.code(), Some(0));
    assert_lossy_error(&store, "lossy-bin");

    // An unwritable store (HOME is a regular file): the hook fails, but with a
    // non-blocking code and nothing on stdout.
    let file_home = tmp.path().join("not-a-dir");
    std::fs::write(&file_home, b"").unwrap();
    let failed = emit_binary(
        &file_home,
        br#"{"session_id":"x","hook_event_name":"Stop","stop_hook_active":false}"#,
    );
    assert_eq!(failed.status.code(), Some(1));
    assert_ne!(failed.status.code(), Some(BLOCKING_EXIT_CODE));
    assert!(failed.stdout.is_empty());
    assert!(
        !failed.stderr.is_empty(),
        "the failure is explained on stderr"
    );
}
