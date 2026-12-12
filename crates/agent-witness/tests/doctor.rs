//! `agent-witness doctor` (#97): read-only capture-health diagnostics.
//!
//! Every test runs against temporary directories; the real home, store and
//! agent configuration are never read.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use agent_witness::doctor::{self, CoverageState, DoctorInputs, IngestMode, SocketState};
use agent_witness::{init, watch};
use agent_witness_core::{
    AgentIdentity, AgentName, Clock, FixedClock, Receiver, SessionStore, DEFAULT_STALE_WAIT_MS,
};
use serde_json::Value;

const NOW: i64 = 1_800_000_000_000;
const SECRET: &str = "SECRET-SENTINEL-97";

struct Env {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    cwd: PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let cwd = tmp.path().join("project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        Self {
            _tmp: tmp,
            home,
            cwd,
        }
    }

    fn sessions_root(&self) -> PathBuf {
        self.home.join(".agent-witness").join("sessions")
    }

    fn socket(&self) -> PathBuf {
        self.home.join(".agent-witness").join("witness.sock")
    }

    fn inputs(&self) -> DoctorInputs {
        DoctorInputs {
            home: self.home.clone(),
            cwd: self.cwd.clone(),
            sessions_root: self.sessions_root(),
            socket: self.socket(),
            codex_home: None,
            path_env: None,
            now_ms: NOW,
        }
    }

    fn ingest(&self, agent: Option<AgentName>, ts: i64, payload: &str) {
        let mut receiver = Receiver::new(SessionStore::new(self.sessions_root()));
        receiver
            .ingest_with_agent(
                payload,
                &FixedClock(ts),
                agent.map(AgentIdentity::configured),
            )
            .unwrap();
    }

    fn init(&self, agent: AgentName) {
        let path = init::agent_settings_path(&self.home, agent);
        init::run_init_for_agent(&path, false, &FixedClock(NOW), agent).unwrap();
    }
}

fn coverage(report: &doctor::DoctorReport, agent: AgentName) -> BTreeMap<String, CoverageState> {
    report
        .agents
        .iter()
        .find(|a| a.agent == agent)
        .unwrap()
        .coverage
        .iter()
        .map(|row| (row.event.clone(), row.state))
        .collect()
}

#[test]
fn nothing_configured_says_not_configured_and_points_at_init() {
    let env = Env::new();
    let report = doctor::run_doctor(&env.inputs()).unwrap();
    assert!(!report.store.exists);
    assert_eq!(report.ingest.socket_state, SocketState::Absent);
    assert_eq!(report.ingest.mode, IngestMode::DirectWrite);
    let claude = coverage(&report, AgentName::ClaudeCode);
    assert_eq!(claude["PreToolUse"], CoverageState::NotConfigured);
    assert_eq!(
        claude["Setup"],
        CoverageState::Unsupported,
        "documented, not mapped"
    );
    let codex = coverage(&report, AgentName::Codex);
    assert_eq!(
        codex["PostToolUseFailure"],
        CoverageState::Unsupported,
        "not a Codex hook"
    );
    assert!(report.remediation[0].contains("run `agent-witness init`"));
    let text = doctor::to_text(&report);
    assert!(!text.contains('%'), "no percentages without a denominator");
}

#[test]
fn configured_observed_unknown_and_input_errors_are_distinguished() {
    let env = Env::new();
    env.init(AgentName::ClaudeCode);
    let base = r#""transcript_path":"/home/user/.claude/projects/p/s.jsonl","cwd":"/home/user/p""#;
    env.ingest(
        Some(AgentName::ClaudeCode),
        NOW - 10,
        &format!(r#"{{"session_id":"s1","hook_event_name":"PreToolUse",{base},"tool_name":"Bash","tool_use_id":"t1","tool_input":{{"command":"{SECRET}"}}}}"#),
    );
    // An unmapped hook (recorded as an error) and an unmapped name that is not
    // a plain identifier: only the identifier is echoed.
    env.ingest(
        Some(AgentName::ClaudeCode),
        NOW - 9,
        &format!(r#"{{"session_id":"s1","hook_event_name":"PreCompact",{base}}}"#),
    );
    env.ingest(
        Some(AgentName::ClaudeCode),
        NOW - 8,
        &format!(r#"{{"session_id":"s1","hook_event_name":"{SECRET} x",{base}}}"#),
    );
    // Malformed input and an event with no agent identity.
    env.ingest(None, NOW - 7, &format!("{{ {SECRET}"));
    env.ingest(
        None,
        NOW - 6,
        &format!(
            r#"{{"session_id":"s2","hook_event_name":"Stop","stop_hook_active":false,{base}}}"#
        ),
    );
    // A torn line in the store.
    let events = env.sessions_root().join("s1").join("events.jsonl");
    let mut text = std::fs::read_to_string(&events).unwrap();
    text.push_str("{\"v\":1");
    std::fs::write(&events, text).unwrap();

    let report = doctor::run_doctor(&env.inputs()).unwrap();
    let claude = coverage(&report, AgentName::ClaudeCode);
    assert_eq!(claude["PreToolUse"], CoverageState::Observed);
    assert_eq!(claude["PostToolUse"], CoverageState::NotObserved);
    // Stop was configured and seen, but only without identity: undecidable.
    assert_eq!(claude["Stop"], CoverageState::Unknown);
    assert_eq!(claude["PreCompact"], CoverageState::Unsupported);
    // Interrupt is mapped and documented for Claude Code, but `init` does not
    // register it for Claude Code.
    assert_eq!(claude["Interrupt"], CoverageState::NotConfigured);

    assert_eq!(report.input_errors.malformed_json, 1);
    assert_eq!(report.input_errors.unmapped_hook_events["PreCompact"], 1);
    assert_eq!(
        report.input_errors.unmapped_hook_events["<non-identifier>"],
        1
    );
    assert_eq!(report.corrupt_lines.events_lines, 1);
    assert_eq!(report.unattributed.events, 2);
    assert_eq!(report.sessions.tool_calls_without_result, 1);
    let last = report.last_event.as_ref().unwrap();
    assert_eq!(last.session_id, "s2");
    assert_eq!(last.hook_event_name.as_deref(), Some("Stop"));

    let json = doctor::to_json(&report).unwrap();
    let text = doctor::to_text(&report);
    for output in [&json, &text] {
        assert!(
            !output.contains(SECRET),
            "event content leaked into doctor output"
        );
    }
    let parsed: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed["doctor_schema"], 1);
    let counts = &parsed["agents"][0]["coverage_counts"];
    let applicable = counts["applicable_events"].as_u64().unwrap();
    let parts: u64 = ["observed", "not_observed", "not_configured", "unknown"]
        .iter()
        .map(|k| counts[*k].as_u64().unwrap())
        .sum();
    assert_eq!(
        applicable, parts,
        "the denominator is the sum of its states"
    );
    assert!(report
        .remediation
        .iter()
        .any(|l| l.contains("no agent identity")));
    assert!(report
        .remediation
        .iter()
        .any(|l| l.contains("corrupt line")));
}

#[test]
fn broken_and_partial_configs_are_visible_with_remediation() {
    let env = Env::new();
    // Codex: a partial legacy install without --agent.
    let codex_path = init::agent_settings_path(&env.home, AgentName::Codex);
    std::fs::create_dir_all(codex_path.parent().unwrap()).unwrap();
    std::fs::write(
        &codex_path,
        r#"{"hooks":{"PreToolUse":[{"matcher":"*","hooks":[{"type":"command","command":"agent-witness emit"}]}]}}"#,
    )
    .unwrap();
    // Claude: a project settings file that is not valid JSON, and a user file
    // that disables every hook.
    let claude_user = init::agent_settings_path(&env.home, AgentName::ClaudeCode);
    std::fs::create_dir_all(claude_user.parent().unwrap()).unwrap();
    std::fs::write(&claude_user, r#"{"disableAllHooks": true}"#).unwrap();
    let claude_project = init::agent_settings_path(&env.cwd, AgentName::ClaudeCode);
    std::fs::create_dir_all(claude_project.parent().unwrap()).unwrap();
    std::fs::write(&claude_project, format!("{{ \"{SECRET}\": ")).unwrap();

    let mut inputs = env.inputs();
    inputs.codex_home = Some(env.home.join("elsewhere"));
    let report = doctor::run_doctor(&inputs).unwrap();

    let claude = coverage(&report, AgentName::ClaudeCode);
    assert_eq!(
        claude["PreToolUse"],
        CoverageState::Unknown,
        "a config is unreadable"
    );
    let codex = coverage(&report, AgentName::Codex);
    assert_eq!(codex["PreToolUse"], CoverageState::NotObserved);
    assert_eq!(codex["Stop"], CoverageState::NotConfigured);

    let joined = report.remediation.join("\n");
    assert!(joined.contains("is not valid JSON"));
    assert!(joined.contains("disableAllHooks"));
    assert!(joined.contains("without `--agent`"));
    assert!(joined.contains("re-run `agent-witness init --codex`"));
    assert!(joined.contains("CODEX_HOME is set"));
    assert!(joined.contains("trusted"));
    assert!(joined.contains("not found on this shell's PATH"));
    assert!(!doctor::to_json(&report).unwrap().contains(SECRET));
}

#[tokio::test]
async fn socket_probe_tells_a_live_daemon_from_a_stale_socket_and_writes_nothing() {
    let env = Env::new();
    // Stale: a socket file nobody listens on.
    std::fs::create_dir_all(env.socket().parent().unwrap()).unwrap();
    drop(std::os::unix::net::UnixListener::bind(env.socket()).unwrap());
    let report = doctor::run_doctor(&env.inputs()).unwrap();
    assert_eq!(report.ingest.socket_state, SocketState::Refused);
    assert!(report
        .remediation
        .iter()
        .any(|l| l.contains("no daemon accepts")));

    // Live daemon: the zero-byte probe is accepted and records nothing.
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let socket = env.socket();
    let root = env.sessions_root();
    let clock: Arc<dyn Clock + Send + Sync> = Arc::new(FixedClock(NOW));
    let server = tokio::spawn(async move {
        watch::run_watch(&socket, &root, clock, false, async {
            let _ = stop_rx.await;
        })
        .await
    });
    wait_for_socket_listener(&env.socket()).await;
    let inputs = env.inputs();
    let report = tokio::task::spawn_blocking(move || doctor::run_doctor(&inputs).unwrap())
        .await
        .unwrap();
    assert_eq!(report.ingest.socket_state, SocketState::Accepting);
    assert_eq!(report.ingest.mode, IngestMode::DaemonWithDirectFallback);
    // Give the daemon a moment to (not) process the probe.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let _ = stop_tx.send(());
    server.await.unwrap().unwrap();
    let sessions = SessionStore::new(env.sessions_root())
        .list_sessions()
        .unwrap();
    assert!(sessions.is_empty(), "probe recorded {sessions:?}");
}

async fn wait_for_socket_listener(socket: &Path) {
    for _ in 0..500 {
        if tokio::net::UnixStream::connect(socket).await.is_ok() {
            // That connect was itself a zero-byte probe.
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("daemon never listened at {}", socket.display());
}

#[test]
fn lossy_input_is_counted_and_an_unreadable_session_does_not_stop_the_run() {
    let env = Env::new();
    // Invalid UTF-8 inside a JSON string: the decoded text parses, but doctor
    // must count it as not-UTF-8 input, not as a mapped PreToolUse.
    let mut receiver = Receiver::new(SessionStore::new(env.sessions_root()));
    receiver
        .ingest_bytes_with_agent(
            b"{\"session_id\":\"lossy\",\"hook_event_name\":\"PreToolUse\",\"tool_name\":\"Bash\",\"tool_use_id\":\"t1\",\"tool_input\":{\"command\":\"echo \xff\"}}",
            &FixedClock(NOW - 10),
            Some(AgentIdentity::configured(AgentName::ClaudeCode)),
        )
        .unwrap();
    env.ingest(
        Some(AgentName::ClaudeCode),
        NOW - 5,
        r#"{"session_id":"fine","hook_event_name":"Stop","stop_hook_active":false}"#,
    );
    // A session whose events.jsonl cannot be read (a directory in its place;
    // works even when the tests run as root, unlike a permission change).
    let broken = env.sessions_root().join("broken");
    std::fs::create_dir_all(broken.join("events.jsonl")).unwrap();

    let report = doctor::run_doctor(&env.inputs()).unwrap();

    assert_eq!(report.store.sessions, 3);
    assert_eq!(report.corrupt_lines.unreadable_sessions, 1);
    assert_eq!(report.input_errors.lossy_utf8, 1);
    assert_eq!(report.input_errors.malformed_json, 0);
    let claude = coverage(&report, AgentName::ClaudeCode);
    assert_eq!(claude["Stop"], CoverageState::Observed);
    assert_ne!(
        claude["PreToolUse"],
        CoverageState::Observed,
        "a lossy payload is an error event, not an observed PreToolUse"
    );
    assert!(report
        .remediation
        .iter()
        .any(|l| l.contains("could not be read")));
    let text = doctor::to_text(&report);
    assert!(text.contains("not UTF-8 1"), "{text}");
    assert!(text.contains("unreadable sessions: 1"), "{text}");
}

#[test]
fn silent_wait_is_listed_as_stale_wait_not_ended() {
    let env = Env::new();
    env.init(AgentName::ClaudeCode);
    env.ingest(
        Some(AgentName::ClaudeCode),
        NOW - DEFAULT_STALE_WAIT_MS - 1,
        r#"{"session_id":"waiting","hook_event_name":"PermissionRequest","tool_name":"Bash"}"#,
    );
    let report = doctor::run_doctor(&env.inputs()).unwrap();
    assert_eq!(report.sessions.stale_wait, vec!["waiting".to_string()]);
    let text = doctor::to_text(&report);
    assert!(text.contains("stale_wait (inferred"));
    assert!(report
        .remediation
        .iter()
        .any(|l| l.contains("not reported as ended")));
}

/// Hash every file under `root` (path + bytes) so a run can be compared.
fn tree_digest(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
    }
    out
}

#[test]
fn doctor_cli_is_read_only_and_prints_json_and_text() {
    let env = Env::new();
    env.init(AgentName::ClaudeCode);
    env.ingest(
        Some(AgentName::ClaudeCode),
        NOW,
        r#"{"session_id":"s","hook_event_name":"Stop","stop_hook_active":false}"#,
    );
    let before = tree_digest(&env.home);
    for args in [vec!["doctor"], vec!["doctor", "--json"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_agent-witness"))
            .args(&args)
            .env("HOME", &env.home)
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("CODEX_HOME")
            .current_dir(&env.cwd)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        if args.len() == 2 {
            let parsed: Value = serde_json::from_str(&stdout).unwrap();
            assert_eq!(parsed["store"]["sessions"], 1);
        } else {
            assert!(stdout.contains("Remediation") || stdout.contains("No problems found"));
        }
    }
    assert_eq!(tree_digest(&env.home), before, "doctor wrote to HOME");
}
