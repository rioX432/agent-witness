//! Task/run lineage across sessions (issue #99, ADR-0010).
//!
//! The scenario in `tests/fixtures/task-lineage/` is **synthetic**: two agents
//! (Claude Code and Codex), a retry, an observed subagent, a declared worker
//! run and a handoff over several worktrees, an unrelated concurrent session
//! in the same repository, an env/bind conflict, and a declaration without a
//! task id. It is replayed through the same calls `emit` and `tasks bind`
//! make, with fixed clocks, and the task view is compared to JSON goldens.
//!
//! Regenerate goldens after an intended change:
//! UPDATE_GOLDEN=1 cargo test -p agent-witness --test task_lineage

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use agent_witness::tasks::{self, LinkTarget};
use agent_witness_core::task::{ContextStatus, DeclarationInput, LinkKind};
use agent_witness_core::{
    AgentIdentity, AgentName, CaptureProfile, FixedClock, Receiver, SessionStore,
};
use serde_json::Value;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn scenario() -> Value {
    let path = repo_root().join("tests/fixtures/task-lineage/scenario.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn input_from_map(map: &serde_json::Map<String, Value>) -> DeclarationInput {
    let get = |k: &str| map.get(k).and_then(Value::as_str).map(str::to_owned);
    DeclarationInput {
        task_id: get("task_id"),
        run_id: get("run_id"),
        attempt: get("attempt"),
        retry_of: get("retry_of"),
        handoff_from: get("handoff_from"),
        worker_of: get("worker_of"),
        parent_run: get("parent_run"),
        repository: get("repository"),
        issue: get("issue"),
        pr: get("pr"),
        harness: get("harness"),
        agent_version: get("agent_version"),
        model: get("model"),
        host_alias: get("host_alias"),
    }
}

fn agent(label: &str) -> AgentIdentity {
    AgentIdentity::configured(match label {
        "codex" => AgentName::Codex,
        _ => AgentName::ClaudeCode,
    })
}

/// Replay the scenario into `root`, interleaving hooks of all sessions by
/// receive time, as concurrent sessions would arrive.
fn replay(root: &Path) -> SessionStore {
    let doc = scenario();
    let store = SessionStore::new(root);
    let mut receiver = Receiver::new(store.clone());
    let mut hooks = Vec::new();
    for session in doc["sessions"].as_array().unwrap() {
        let env: BTreeMap<String, String> = session["env"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
            .collect();
        for hook in session["hooks"].as_array().unwrap() {
            hooks.push((
                hook["ts"].as_i64().unwrap(),
                hook["payload"].to_string(),
                agent(session["agent"].as_str().unwrap()),
                env.clone(),
            ));
        }
    }
    hooks.sort_by_key(|h| h.0);
    for (ts, payload, identity, env) in hooks {
        receiver
            .ingest_with_agent(&payload, &FixedClock(ts), Some(identity))
            .unwrap();
        if let Some(input) = DeclarationInput::from_env(|name| env.get(name).cloned()) {
            tasks::record_env_declaration(&store, &payload, &input, ts).unwrap();
        }
    }
    let bind_ts = doc["bind_ts"].as_i64().unwrap();
    for session in doc["sessions"].as_array().unwrap() {
        if let Some(bind) = session.get("bind").and_then(Value::as_object) {
            let id = session["session_id"].as_str().unwrap();
            tasks::bind(&store, id, &input_from_map(bind), bind_ts).unwrap();
        }
    }
    store
}

fn check_golden(name: &str, actual: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "missing golden {}: {e}\nRun with UPDATE_GOLDEN=1 to create it",
            path.display()
        )
    });
    assert_eq!(
        actual, expected,
        "golden mismatch for {name}; run UPDATE_GOLDEN=1 to update if intended"
    );
}

fn entries(store: &SessionStore) -> tasks::Collected {
    // The pure resolver keeps the golden independent of this machine's files.
    tasks::collect_entries(store, &agent_witness::repo::resolve_without_fs).unwrap()
}

#[test]
fn lineage_view_is_deterministic_and_matches_goldens() {
    let a = tempfile::TempDir::new().unwrap();
    let b = tempfile::TempDir::new().unwrap();
    let (store_a, store_b) = (replay(a.path()), replay(b.path()));
    let index = tasks::to_json(&tasks::build_index(&entries(&store_a))).unwrap();
    assert_eq!(
        index,
        tasks::to_json(&tasks::build_index(&entries(&store_b))).unwrap()
    );
    check_golden("tasks_index.json", &index);
    for task in ["task-0001", "task-0002"] {
        let view = tasks::build_task_view(&entries(&store_a), task).unwrap();
        check_golden(&format!("{task}.json"), &tasks::to_json(&view).unwrap());
    }
}

#[test]
fn two_agents_retry_worker_and_handoff_link_across_worktrees() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = replay(tmp.path());
    let view = tasks::build_task_view(&entries(&store), "task-0001").unwrap();
    let runs: Vec<&str> = view.runs.iter().map(|r| r.run_id.as_str()).collect();
    assert_eq!(runs, ["run-a1", "run-a2", "run-b1", "run-w1"]);
    let run = |id: &str| view.runs.iter().find(|r| r.run_id == id).unwrap();

    // Retry: attempt 2 of a recorded run.
    let a2 = run("run-a2");
    assert_eq!(a2.attempts, [2]);
    assert_eq!(a2.links[0].kind, LinkKind::RetryOf);
    assert_eq!(a2.links[0].target, LinkTarget::InTask);
    // Observed worker: the subagent's parent is the session, from hooks.
    let subagents = &a2.sessions[0].observed.subagents;
    assert_eq!(subagents.len(), 1);
    assert_eq!(subagents[0].agent_id, "agent-0001");
    assert_eq!(subagents[0].parent, "observed");

    // Handoff to Codex, declared by `tasks bind` (no environment).
    let b1 = run("run-b1");
    assert_eq!(b1.links[0].kind, LinkKind::HandoffFrom);
    assert_eq!(b1.links[0].run_id, "run-a2");
    assert_eq!(
        b1.sessions[0].observed.agent,
        Some(AgentIdentity::configured(AgentName::Codex))
    );
    // Declared worker run: parent is declared, not observed.
    let w1 = run("run-w1");
    assert_eq!(w1.parent.status, "declared");
    assert_eq!(w1.parent.run_ids, ["run-b1"]);
    // A first run with no declared parent link... except an unrecorded one.
    let a1 = run("run-a1");
    assert_eq!(a1.parent.run_ids, ["run-plan"]);
    assert_eq!(a1.links[0].target, LinkTarget::NotRecorded);
    assert_eq!(run("run-a2").parent.status, "unknown");

    // Several worktrees, and the inferred grouping is labelled, not identity.
    assert!(view.inferred_associations.len() >= 2);
    assert!(view.inferred_associations.iter().all(|a| !a.identity));
    // Session refs are the stable aw:v1 citation form.
    assert_eq!(
        a1.sessions[0].session_ref.as_deref(),
        Some("aw:v1:lineage-claude-a1")
    );
}

#[test]
fn unrelated_concurrent_session_in_the_same_repository_stays_unrelated() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = replay(tmp.path());
    let entries = entries(&store);
    let unrelated = entries
        .entries
        .iter()
        .find(|e| e.session_id == "lineage-unrelated")
        .unwrap();
    assert_eq!(unrelated.context_status, ContextStatus::None);
    let json = tasks::to_json(&tasks::build_task_view(&entries, "task-0001").unwrap()).unwrap();
    assert!(!json.contains("lineage-unrelated"), "{json}");
    let index = tasks::build_index(&entries);
    let group = index
        .undeclared
        .iter()
        .find(|g| {
            g.session_refs
                .iter()
                .any(|r| r.ends_with("lineage-unrelated"))
        })
        .unwrap();
    assert!(!group.identity);
    assert_eq!(group.inferred.as_ref().unwrap().repository, "project");
}

#[test]
fn conflicting_and_rejected_context_is_disclosed_not_guessed() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = replay(tmp.path());
    let entries = entries(&store);
    let view = tasks::build_task_view(&entries, "task-0002").unwrap();
    let runs: Vec<&str> = view.runs.iter().map(|r| r.run_id.as_str()).collect();
    assert_eq!(runs, ["run-c1", "run-c2"], "listed under both claimed runs");
    let session = &view.runs[0].sessions[0];
    assert_eq!(session.context_status, ContextStatus::Conflicting);
    assert!(!session.declared.fields.contains_key("run_id"));
    assert_eq!(session.declared.conflicts[0].field, "run_id");
    assert_eq!(session.declared.rejected[0].field, "attempt");

    let index = tasks::build_index(&entries);
    assert_eq!(index.rejected.len(), 1);
    assert_eq!(index.rejected[0].session_id, "lineage-rejected");
    let json = tasks::to_json(&index).unwrap();
    assert!(
        !json.contains("run-orphan"),
        "a rejected declaration binds nothing"
    );
}

/// A session directory exactly as releases before #99 wrote it.
#[test]
fn records_written_before_task_context_stay_readable_as_none() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("legacy-session");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("meta.json"),
        r#"{"v":1,"session_id":"legacy-session","created_ts":1700000000000}"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("events.jsonl"),
        concat!(
            r#"{"v":1,"ts":1700000000000,"session":"legacy-session","source":"hooks","kind":"session_start","attribution":"direct","confidence":1.0,"raw_event_ref":"raw-0","payload":{"cwd":"/home/user/project"}}"#,
            "\n"
        ),
    )
    .unwrap();
    let store = SessionStore::new(tmp.path());
    let entries = entries(&store);
    assert_eq!(entries.entries.len(), 1);
    assert_eq!(entries.entries[0].context_status, ContextStatus::None);
    assert_eq!(entries.entries[0].observed.event_count, 1);
    let index = tasks::build_index(&entries);
    assert!(index.tasks.is_empty());
    assert_eq!(index.undeclared[0].session_refs, ["aw:v1:legacy-session"]);
}

#[tokio::test]
async fn declared_ids_survive_minimal_capture_and_minimized_export() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().join("sessions");
    let socket = tmp.path().join("no-daemon.sock");
    let payload = r#"{"session_id":"minimal-task","cwd":"/home/user/project","hook_event_name":"UserPromptSubmit","prompt":"secret prompt text"}"#;
    agent_witness::emit::run_emit_with_profile(
        &socket,
        &root,
        payload.to_string(),
        false,
        None,
        CaptureProfile::Minimal,
    )
    .await
    .unwrap();
    let env: BTreeMap<&str, &str> = [
        ("AGENT_WITNESS_TASK_ID", "task-min"),
        ("AGENT_WITNESS_RUN_ID", "run-min"),
    ]
    .into_iter()
    .collect();
    let input = DeclarationInput::from_env(|n| env.get(n).map(|v| v.to_string())).unwrap();
    let store = SessionStore::new(&root);
    assert!(tasks::record_env_declaration(&store, payload, &input, 1).unwrap());

    let read = store.read("minimal-task").unwrap();
    assert!(!serde_json::to_string(&read.events)
        .unwrap()
        .contains("secret prompt"));
    let view = tasks::build_task_view(&entries(&store), "task-min").unwrap();
    assert_eq!(view.runs[0].run_id, "run-min");

    let export = agent_witness::export::build_export(&store, "minimal-task", false).unwrap();
    let json = agent_witness::export::to_json(&export).unwrap();
    assert!(json.contains("\"task_id\": \"task-min\""), "{json}");
    assert!(!json.contains("secret prompt"));
}

fn cli(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agent-witness"));
    command.env("HOME", home).env_remove("XDG_RUNTIME_DIR");
    for name in agent_witness_core::task::env::ALL {
        command.env_remove(name);
    }
    command.env_remove("AGENT_WITNESS_CAPTURE");
    command
}

fn emit(home: &Path, payload: &str, env: &[(&str, &str)]) {
    let mut command = cli(home);
    command
        .args(["emit", "--agent", "claude-code", "--no-transcript"])
        .stdin(Stdio::piped());
    for (k, v) in env {
        command.env(k, v);
    }
    let mut child = command.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
fn cli_emit_environment_bind_and_task_view_end_to_end() {
    let home = tempfile::TempDir::new().unwrap();
    let start = |id: &str| {
        format!(
            r#"{{"session_id":"{id}","cwd":"/home/user/project","hook_event_name":"SessionStart","source":"startup"}}"#
        )
    };
    emit(
        home.path(),
        &start("cli-env"),
        &[
            ("AGENT_WITNESS_TASK_ID", "task-cli"),
            ("AGENT_WITNESS_RUN_ID", "run-1"),
            ("AGENT_WITNESS_RUN_ID_IGNORED", "x"),
        ],
    );
    emit(home.path(), &start("cli-bound"), &[]);
    emit(home.path(), &start("cli-plain"), &[]);

    let bind = cli(home.path())
        .args([
            "tasks",
            "bind",
            "cli-bound",
            "--task",
            "task-cli",
            "--run",
            "run-2",
            "--retry-of",
            "run-1",
            "--attempt",
            "2",
        ])
        .output()
        .unwrap();
    assert!(
        bind.status.success(),
        "{}",
        String::from_utf8_lossy(&bind.stderr)
    );
    let refused = cli(home.path())
        .args(["tasks", "bind", "cli-plain", "--task", "/etc/passwd"])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let missing = cli(home.path())
        .args(["tasks", "bind", "cli-", "--task", "task-cli"])
        .output()
        .unwrap();
    assert!(!missing.status.success(), "a prefix never binds");

    let out = cli(home.path()).args(["tasks", "--json"]).output().unwrap();
    assert!(out.status.success());
    let index: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(index["schema"], "agent-witness.tasks.v1");
    assert_eq!(index["tasks"][0]["task_id"], "task-cli");
    assert_eq!(index["tasks"][0]["sessions"], 2);
    assert_eq!(index["undeclared"][0]["session_refs"][0], "aw:v1:cli-plain");

    let out = cli(home.path())
        .args(["tasks", "show", "task-cli", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let view: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(view["runs"][1]["run_id"], "run-2");
    assert_eq!(view["runs"][1]["links"][0]["kind"], "retry_of");
    assert_eq!(view["runs"][1]["links"][0]["target"], "in_task");
    assert_eq!(
        view["runs"][1]["sessions"][0]["declared"]["sources"][0],
        "bind"
    );
    assert_eq!(
        view["runs"][0]["sessions"][0]["declared"]["sources"][0],
        "env"
    );

    let text = cli(home.path()).args(["tasks"]).output().unwrap();
    assert!(String::from_utf8_lossy(&text.stdout).contains("task-cli"));
    let unknown = cli(home.path())
        .args(["tasks", "show", "task-none"])
        .output()
        .unwrap();
    assert!(!unknown.status.success());
}

/// The sidecar is best effort: when it cannot be written, `emit` still
/// succeeds and the hook record is stored.
#[test]
fn a_failed_sidecar_write_never_fails_emit_or_loses_the_hook_record() {
    let home = tempfile::TempDir::new().unwrap();
    let payload = |event: &str| {
        format!(
            r#"{{"session_id":"cli-sidecar","cwd":"/home/user/project","hook_event_name":"{event}"}}"#
        )
    };
    emit(home.path(), &payload("SessionStart"), &[]);
    let sessions = home.path().join(".agent-witness/sessions");
    let session_dir = sessions.join("cli-sidecar");
    assert!(session_dir.is_dir(), "{}", session_dir.display());
    // A directory where the sidecar file should be makes the write fail.
    std::fs::create_dir(session_dir.join(agent_witness_core::task::TASK_CONTEXT_FILE)).unwrap();

    let mut command = cli(home.path());
    command
        .args(["emit", "--agent", "claude-code", "--no-transcript"])
        .env("AGENT_WITNESS_TASK_ID", "task-sidecar")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload("Stop").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("task context not recorded"), "{stderr}");

    let read = SessionStore::new(&sessions).read("cli-sidecar").unwrap();
    assert_eq!(read.events.len(), 2, "both hook records are stored");
}
