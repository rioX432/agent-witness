//! Capture profile, export and prune through the CLI library (issue #98).
//!
//! Every payload and canary here is synthetic. The canary sits in content
//! fields of hook stdin payloads and in a transcript file read on `Stop`.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use agent_witness::emit::{self, EmitOutcome};
use agent_witness::prune::{self, PruneOptions};
use agent_witness::report::SessionExporter;
use agent_witness::{export, report};
use agent_witness_core::{CaptureProfile, FixedClock, Receiver, SessionStore};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;

const CANARY: &str = "AW_CANARY_SECRET_cli_7e1d";
const SESSION: &str = "privacy-session";
const TS: i64 = 1_700_000_000_000;
const DAY_MS: i64 = 86_400_000;
/// "Now" for prune tests: far after any file's real mtime, so recorded event
/// times and mtimes are both old relative to it.
const FAR_FUTURE_MS: i64 = 4_000_000_000_000;
const WINDOW_MS: i64 = 600_000;
const TRANSCRIPT_ENABLED: bool = true;

fn payloads(transcript: &Path) -> Vec<String> {
    let t = transcript.display();
    vec![
        format!(
            r#"{{"hook_event_name":"UserPromptSubmit","session_id":"{SESSION}","cwd":"/w","prompt":"key {CANARY}"}}"#
        ),
        format!(
            r#"{{"hook_event_name":"PreToolUse","session_id":"{SESSION}","cwd":"/w","tool_name":"Bash","tool_use_id":"t1","tool_input":{{"command":"export TOKEN={CANARY} && cargo test"}}}}"#
        ),
        format!(
            r#"{{"hook_event_name":"PostToolUse","session_id":"{SESSION}","tool_name":"Bash","tool_use_id":"t1","tool_response":{{"stdout":"{CANARY}"}}}}"#
        ),
        format!(
            r#"{{"hook_event_name":"PreToolUse","session_id":"{SESSION}","cwd":"/w","tool_name":"Write","tool_use_id":"t2","tool_input":{{"file_path":"/w/src/lib.rs","content":"{CANARY}"}}}}"#
        ),
        format!(
            r#"{{"hook_event_name":"Stop","session_id":"{SESSION}","transcript_path":"{t}","last_assistant_message":"done, tests pass {CANARY}"}}"#
        ),
    ]
}

fn write_transcript(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("transcript.jsonl");
    fs::write(
        &path,
        format!(
            r#"{{"type":"assistant","uuid":"u1","message":{{"model":"m","id":"msg1","content":[{{"type":"text","text":"{CANARY}"}}],"usage":{{"input_tokens":1,"output_tokens":2}}}}}}"#
        ),
    )
    .unwrap();
    path
}

/// A stand-in daemon that acks every connection and counts them.
fn fake_daemon(socket: &Path) -> Arc<AtomicUsize> {
    let listener = UnixListener::bind(socket).unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            seen.fetch_add(1, Ordering::SeqCst);
            let mut buf = Vec::new();
            let _ = stream.read_to_end(&mut buf).await;
            let _ = stream.write_all(&[emit::ACK_BYTE]).await;
        }
    });
    count
}

fn dir_text(dir: &Path) -> String {
    let mut all = String::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.push_str(&dir_text(&path));
        } else {
            all.push_str(&String::from_utf8_lossy(&fs::read(&path).unwrap()));
        }
    }
    all
}

#[tokio::test]
async fn minimal_emit_never_reaches_the_daemon_and_stores_no_canary() {
    let tmp = tempfile::TempDir::new().unwrap();
    let socket = tmp.path().join("witness.sock");
    let root = tmp.path().join("sessions");
    let transcript = write_transcript(tmp.path());
    let connections = fake_daemon(&socket);

    for payload in payloads(&transcript) {
        let outcome = emit::run_emit_with_profile(
            &socket,
            &root,
            payload,
            TRANSCRIPT_ENABLED,
            None,
            CaptureProfile::Minimal,
        )
        .await
        .unwrap();
        assert_eq!(outcome, EmitOutcome::Fallback);
    }
    assert_eq!(connections.load(Ordering::SeqCst), 0);
    assert!(!dir_text(&root).contains(CANARY));

    // Control: a full-profile emit is forwarded to the same daemon.
    let outcome = emit::run_emit_with_profile(
        &socket,
        &root,
        payloads(&transcript)[0].clone(),
        TRANSCRIPT_ENABLED,
        None,
        CaptureProfile::Full,
    )
    .await
    .unwrap();
    assert_eq!(outcome, EmitOutcome::Forwarded);
}

#[tokio::test]
async fn minimal_emit_of_invalid_utf8_stays_local_minimized_and_marked_lossy() {
    let tmp = tempfile::TempDir::new().unwrap();
    let socket = tmp.path().join("witness.sock");
    let root = tmp.path().join("sessions");
    let connections = fake_daemon(&socket);
    let mut bytes = format!(
        r#"{{"session_id":"lossy-min","hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"t1","tool_input":{{"command":"echo {CANARY} "#
    )
    .into_bytes();
    bytes.push(0xff);
    bytes.extend_from_slice(br#""}}"#);

    let outcome = emit::run_emit_bytes(
        &socket,
        &root,
        bytes,
        TRANSCRIPT_ENABLED,
        None,
        CaptureProfile::Minimal,
    )
    .await
    .unwrap();

    assert_eq!(outcome, EmitOutcome::Fallback);
    assert_eq!(connections.load(Ordering::SeqCst), 0);
    assert!(!dir_text(&root).contains(CANARY));
    let raw = SessionStore::new(&root)
        .read_raw("lossy-min")
        .unwrap()
        .records;
    assert_eq!(raw.len(), 1);
    assert!(raw[0].lossy_utf8);
    assert_eq!(raw[0].capture.as_deref(), Some("minimal-v1"));
}

fn record(root: &Path, profile: CaptureProfile, transcript: &Path) -> SessionStore {
    let store = SessionStore::new(root);
    let mut rx = Receiver::with_capture_profile(store.clone(), profile);
    for payload in payloads(transcript) {
        rx.ingest(&payload, &FixedClock(TS)).unwrap();
    }
    let content = fs::read_to_string(transcript).unwrap();
    rx.ingest_transcript(SESSION, &content, &FixedClock(TS))
        .unwrap();
    store
}

#[test]
fn report_of_a_minimal_session_shows_omissions_not_canaries() {
    let tmp = tempfile::TempDir::new().unwrap();
    let transcript = write_transcript(tmp.path());
    let store = record(&tmp.path().join("s"), CaptureProfile::Minimal, &transcript);
    let read = store.read(SESSION).unwrap();
    let built = report::build_report(SESSION, &read, None);
    let markdown = report::MarkdownExporter.export(&built).unwrap();
    let json = serde_json::to_string(&built).unwrap();

    for rendered in [&markdown, &json] {
        assert!(!rendered.contains(CANARY));
        assert!(rendered.contains("minimal capture profile"));
    }
    // The Bash call is still listed as a command, with a placeholder.
    assert_eq!(built.commands.len(), 1);
    assert_eq!(built.commands[0].command, "(omitted by minimal capture)");
    // File paths survive minimization, so touched files still work.
    assert_eq!(built.touched_files[0].path, "/w/src/lib.rs");
}

#[test]
fn default_export_is_minimized_even_for_a_full_capture_and_full_is_opt_in() {
    let tmp = tempfile::TempDir::new().unwrap();
    let transcript = write_transcript(tmp.path());
    let store = record(&tmp.path().join("s"), CaptureProfile::Full, &transcript);

    let minimized =
        export::to_json(&export::build_export(&store, SESSION, false).unwrap()).unwrap();
    assert!(!minimized.contains(CANARY));
    assert!(minimized.contains("\"content\": \"minimized\""));
    assert!(minimized.contains("tool_input.command"));
    assert!(minimized.contains("/w/src/lib.rs"));
    assert!(!minimized.contains("raw_records"));

    let full = export::to_json(&export::build_export(&store, SESSION, true).unwrap()).unwrap();
    assert!(full.contains(CANARY));
    assert!(full.contains("raw_records"));
}

/// A store with one old idle session, one old session left waiting for a
/// permission decision (inferred active), and one recent session.
fn prune_store(root: &Path) -> SessionStore {
    let store = SessionStore::new(root);
    let mut rx = Receiver::new(store.clone());
    let old = FixedClock(TS);
    rx.ingest(
        r#"{"hook_event_name":"Stop","session_id":"old-idle","last_assistant_message":"x"}"#,
        &old,
    )
    .unwrap();
    rx.ingest(
        r#"{"hook_event_name":"PermissionRequest","session_id":"old-waiting","tool_name":"Bash"}"#,
        &old,
    )
    .unwrap();
    rx.ingest(
        r#"{"hook_event_name":"Stop","session_id":"recent"}"#,
        &FixedClock(FAR_FUTURE_MS - DAY_MS),
    )
    .unwrap();
    // Derived sidecars must go with their session.
    store
        .write_summary_bytes("old-idle", br#"{"v":0}"#)
        .unwrap();
    store
}

fn opts() -> PruneOptions {
    PruneOptions {
        older_than_ms: Some(30 * DAY_MS),
        now_ms: FAR_FUTURE_MS,
        window_ms: WINDOW_MS,
    }
}

#[test]
fn prune_dry_run_selects_old_idle_sessions_and_deletes_nothing() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = prune_store(&tmp.path().join("sessions"));
    let trash = prune::trash_dir(tmp.path());
    let before = dir_text(store.sessions_root());

    let plan = prune::plan(&store, &trash, &opts()).unwrap();

    let selected: Vec<_> = plan
        .selected
        .iter()
        .map(|r| r.session_id.as_str())
        .collect();
    assert_eq!(selected, vec!["old-idle"]);
    let protected: Vec<_> = plan
        .protected_active
        .iter()
        .map(|r| r.session_id.as_str())
        .collect();
    assert_eq!(protected, vec!["old-waiting"]);
    assert_eq!(plan.total_sessions, 3);
    assert!(plan.selected_bytes() > 0);
    assert!(prune::render_plan(&plan, false).contains("Dry run: nothing was deleted"));
    assert_eq!(dir_text(store.sessions_root()), before);
    assert_eq!(store.list_sessions().unwrap().len(), 3);
}

#[test]
fn confirmed_prune_removes_the_session_with_its_sidecars_and_keeps_active_ones() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = prune_store(&tmp.path().join("sessions"));
    let trash = prune::trash_dir(tmp.path());
    let plan = prune::plan(&store, &trash, &opts()).unwrap();

    let outcome = prune::execute(&store, &trash, &plan, &opts());

    assert_eq!(outcome.deleted, vec!["old-idle"]);
    assert_eq!(outcome.deleted_bytes, plan.selected_bytes());
    assert!(outcome.failures.is_empty());
    assert_eq!(
        store.list_sessions().unwrap(),
        vec!["old-waiting", "recent"]
    );
    assert!(!store.sessions_root().join("old-idle").exists());
    assert!(fs::read_dir(&trash).unwrap().next().is_none());
}

#[test]
fn a_session_that_becomes_active_after_planning_is_skipped() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = prune_store(&tmp.path().join("sessions"));
    let trash = prune::trash_dir(tmp.path());
    let plan = prune::plan(&store, &trash, &opts()).unwrap();
    // The old session resumes before the deletion runs.
    Receiver::new(store.clone())
        .ingest(
            r#"{"hook_event_name":"PreToolUse","session_id":"old-idle","tool_name":"Read","tool_use_id":"r"}"#,
            &FixedClock(FAR_FUTURE_MS),
        )
        .unwrap();

    let outcome = prune::execute(&store, &trash, &plan, &opts());

    assert!(outcome.deleted.is_empty());
    assert_eq!(outcome.skipped_now_active, vec!["old-idle"]);
    assert_eq!(store.list_sessions().unwrap().len(), 3);
}

#[test]
fn interrupted_prune_leftovers_are_reported_by_dry_run_and_purged_by_yes() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = prune_store(&tmp.path().join("sessions"));
    let trash = prune::trash_dir(tmp.path());
    // Simulate a crash between the rename into trash and the delete.
    fs::create_dir_all(&trash).unwrap();
    fs::rename(
        store.sessions_root().join("old-idle"),
        trash.join("old-idle.1.0"),
    )
    .unwrap();

    let plan = prune::plan(&store, &trash, &opts()).unwrap();
    assert_eq!(plan.total_sessions, 2);
    assert!(plan.selected.is_empty());
    assert_eq!(plan.trash.len(), 1);
    assert!(prune::render_plan(&plan, false).contains("interrupted prune"));
    assert!(
        trash.join("old-idle.1.0").exists(),
        "dry run must not purge"
    );
    assert_eq!(store.read("recent").unwrap().events.len(), 1);

    let outcome = prune::execute(&store, &trash, &plan, &opts());
    assert_eq!(outcome.trash_purged, 1);
    assert!(!trash.join("old-idle.1.0").exists());
}

#[cfg(unix)]
#[test]
fn prune_never_follows_a_symlinked_session_directory() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = prune_store(&tmp.path().join("sessions"));
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("events.jsonl"), "{}\n").unwrap();
    std::os::unix::fs::symlink(&outside, store.sessions_root().join("linked")).unwrap();
    let trash = prune::trash_dir(tmp.path());

    let plan = prune::plan(&store, &trash, &opts()).unwrap();
    assert!(plan.selected.iter().all(|r| r.session_id != "linked"));
    prune::execute(&store, &trash, &plan, &opts());
    assert!(outside.join("events.jsonl").is_file());
}

#[test]
fn malformed_logs_do_not_break_accounting_or_selection() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = prune_store(&tmp.path().join("sessions"));
    let broken = store.sessions_root().join("broken");
    fs::create_dir_all(&broken).unwrap();
    fs::write(broken.join("events.jsonl"), "not json\n{\n").unwrap();
    fs::write(broken.join("meta.json"), "nope").unwrap();

    let plan = prune::plan(&store, &prune::trash_dir(tmp.path()), &opts()).unwrap();
    assert_eq!(plan.total_sessions, 4);
    // Only the file mtime is known; it is old relative to the far-future now.
    assert!(plan.selected.iter().any(|r| r.session_id == "broken"));
}

/// Disk usage before and after a confirmed prune on a synthetic store. The
/// printed numbers are measurements of this synthetic workload only.
#[test]
fn disk_usage_drops_by_exactly_the_selected_bytes_on_a_synthetic_store() {
    const SESSIONS: usize = 60;
    const OLD_EVERY: usize = 3;
    const TURNS: usize = 20;
    let tmp = tempfile::TempDir::new().unwrap();
    let store = SessionStore::new(tmp.path().join("sessions"));
    let mut rx = Receiver::new(store.clone());
    let filler = "x".repeat(1_024);
    for n in 0..SESSIONS {
        let id = format!("synthetic-{n:03}");
        let ts = if n % OLD_EVERY == 0 {
            TS
        } else {
            FAR_FUTURE_MS - DAY_MS
        };
        for turn in 0..TURNS {
            rx.ingest(
                &format!(
                    r#"{{"hook_event_name":"PostToolUse","session_id":"{id}","tool_name":"Bash","tool_use_id":"t{turn}","tool_response":{{"stdout":"{filler}"}}}}"#
                ),
                &FixedClock(ts),
            )
            .unwrap();
        }
        rx.ingest(
            &format!(r#"{{"hook_event_name":"Stop","session_id":"{id}"}}"#),
            &FixedClock(ts),
        )
        .unwrap();
    }
    let trash = prune::trash_dir(tmp.path());
    let plan = prune::plan(&store, &trash, &opts()).unwrap();
    let before = plan.total_bytes.total();

    let outcome = prune::execute(&store, &trash, &plan, &opts());
    let after = prune::plan(&store, &trash, &opts())
        .unwrap()
        .total_bytes
        .total();

    println!(
        "synthetic store: {SESSIONS} sessions, before {before} B, deleted {} sessions, after {after} B",
        outcome.deleted.len()
    );
    assert_eq!(outcome.deleted.len(), SESSIONS / OLD_EVERY);
    assert_eq!(before - after, outcome.deleted_bytes);
    assert!(after < before);
}

type DaemonHandle = (
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<anyhow::Result<()>>,
);

/// Start the real `watch` daemon resolving `profile`, and wait for its socket.
async fn start_daemon(socket: &Path, root: &Path, profile: CaptureProfile) -> DaemonHandle {
    use agent_witness::watch;
    use agent_witness_core::{Clock, SystemClock};
    const POLL: std::time::Duration = std::time::Duration::from_millis(10);
    const ATTEMPTS: usize = 500;

    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let clock: Arc<dyn Clock + Send + Sync> = Arc::new(SystemClock);
    let (sock, store_root) = (socket.to_path_buf(), root.to_path_buf());
    let server = tokio::spawn(async move {
        watch::run_watch_with_profile(&sock, &store_root, clock, false, move || profile, async {
            let _ = stop_rx.await;
        })
        .await
    });
    for _ in 0..ATTEMPTS {
        if socket.exists() {
            break;
        }
        tokio::time::sleep(POLL).await;
    }
    (stop_tx, server)
}

#[tokio::test]
async fn daemon_resolving_minimal_minimizes_payloads_from_a_full_emit() {
    let tmp = tempfile::TempDir::new().unwrap();
    let socket = tmp.path().join("run").join("witness.sock");
    let root = tmp.path().join("sessions");
    let (stop_tx, server) = start_daemon(&socket, &root, CaptureProfile::Minimal).await;

    let transcript = write_transcript(tmp.path());
    let outcome = emit::run_emit_with_profile(
        &socket,
        &root,
        payloads(&transcript)[1].clone(),
        false,
        None,
        CaptureProfile::Full,
    )
    .await
    .unwrap();
    assert_eq!(outcome, EmitOutcome::Forwarded);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&socket), 0o600);
        assert_eq!(mode(socket.parent().unwrap()), 0o700);
    }
    let _ = stop_tx.send(());
    server.await.unwrap().unwrap();

    assert!(!dir_text(&root).contains(CANARY));
    let raw = SessionStore::new(&root).read_raw(SESSION).unwrap();
    assert_eq!(raw.records[0].capture.as_deref(), Some("minimal-v1"));
}

#[tokio::test]
async fn direct_writes_between_daemon_writes_never_duplicate_a_raw_ref() {
    // Arrange: a running daemon; emit alternates between forwarding (full) and
    // writing the store directly (minimal), as a profile change or a daemon
    // ack timeout would.
    let tmp = tempfile::TempDir::new().unwrap();
    let socket = tmp.path().join("run").join("witness.sock");
    let root = tmp.path().join("sessions");
    let (stop_tx, server) = start_daemon(&socket, &root, CaptureProfile::Full).await;
    let transcript = write_transcript(tmp.path());
    let profiles = [
        (CaptureProfile::Full, EmitOutcome::Forwarded),
        (CaptureProfile::Minimal, EmitOutcome::Fallback),
        (CaptureProfile::Full, EmitOutcome::Forwarded),
        (CaptureProfile::Minimal, EmitOutcome::Fallback),
        (CaptureProfile::Full, EmitOutcome::Forwarded),
    ];

    // Act
    for (payload, (profile, expected)) in payloads(&transcript).into_iter().zip(profiles) {
        let outcome = emit::run_emit_with_profile(&socket, &root, payload, false, None, profile)
            .await
            .unwrap();
        assert_eq!(outcome, expected);
    }
    let _ = stop_tx.send(());
    server.await.unwrap().unwrap();

    // Assert: one record per payload, each with a distinct, ordered raw_ref.
    let raw = SessionStore::new(&root).read_raw(SESSION).unwrap();
    let refs: Vec<String> = raw.records.into_iter().map(|r| r.raw_ref).collect();
    let expected: Vec<String> = (0..profiles.len()).map(|n| format!("raw-{n}")).collect();
    assert_eq!(refs, expected);
}
