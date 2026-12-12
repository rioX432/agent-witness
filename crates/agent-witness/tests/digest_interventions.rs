//! Digest intervention/wait facts, claim tension and `digest --task`
//! (issue #89).
//!
//! The scenario in `tests/fixtures/digest-interventions/` is **synthetic**: a
//! Claude Code run with an answered question, a permission wait, an
//! interrupted test command, a worker's unanswered question and recorded
//! `git push` / `gh pr create`; its declared retry; a Codex session left
//! waiting on a permission request; a minimal-capture session; and an input
//! wait. It is replayed through the same calls `emit` makes, with fixed
//! receive times, and compared to markdown and JSON goldens.
//!
//! Regenerate goldens after an intended change:
//! UPDATE_GOLDEN=1 cargo test -p agent-witness --test digest_interventions

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agent_witness::digest::{self, DigestReport, DigestWindow, WindowMode, ZoneContext};
use agent_witness::digest_task::{self, SelectionBasis};
use agent_witness::{citations, repo, summary, tasks};
use agent_witness_core::task::DeclarationInput;
use agent_witness_core::{
    AgentIdentity, AgentName, CaptureProfile, FixedClock, Receiver, SessionStore,
};
use serde_json::Value;

const FIXTURE: &str = "tests/fixtures/digest-interventions";
const TASK_ID: &str = "task-iv";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn scenario() -> Value {
    let path = repo_root().join(FIXTURE).join("scenario.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn now_ms() -> i64 {
    scenario()["now_ms"].as_i64().unwrap()
}

/// Replay every session's hooks in receive-time order, with each session's
/// agent identity, capture profile and hook environment.
fn replay(root: &Path) -> SessionStore {
    let doc = scenario();
    let store = SessionStore::new(root);
    let mut receiver = Receiver::new(store.clone());
    let mut hooks = Vec::new();
    for session in doc["sessions"].as_array().unwrap() {
        let agent = AgentIdentity::configured(match session["agent"].as_str().unwrap() {
            "codex" => AgentName::Codex,
            _ => AgentName::ClaudeCode,
        });
        let profile = CaptureProfile::parse(session["capture"].as_str().unwrap()).unwrap();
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
                agent,
                profile,
                env.clone(),
            ));
        }
    }
    hooks.sort_by_key(|h| h.0);
    for (ts, payload, agent, profile, env) in hooks {
        receiver.set_capture_profile(profile);
        receiver
            .ingest_with_agent(&payload, &FixedClock(ts), Some(agent))
            .unwrap();
        if let Some(input) = DeclarationInput::from_env(|name| env.get(name).cloned()) {
            tasks::record_env_declaration(&store, &payload, &input, ts).unwrap();
        }
    }
    store
}

fn digest_of(store: &SessionStore) -> DigestReport {
    let inputs = digest::collect_session_inputs(store).unwrap();
    let sessions: Vec<_> = inputs
        .iter()
        .map(digest::DigestSession::from_input)
        .collect();
    let zone = ZoneContext::utc();
    let window = DigestWindow {
        now_ms: now_ms(),
        since_ms: None,
        mode: WindowMode::All,
        zone: &zone,
    };
    // An empty resolution map uses the path-only rule: no filesystem reads.
    digest::build_digest_grouped(&sessions, &window, &BTreeMap::new())
}

fn task_digest(store: &SessionStore, name: &str, finals: bool) -> digest_task::TaskDigestReport {
    digest_task::collect(
        store,
        name,
        None,
        now_ms(),
        finals,
        &repo::resolve_without_fs,
    )
    .unwrap()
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

fn json(report: &DigestReport) -> Value {
    serde_json::from_str(&digest::to_json(report).unwrap()).unwrap()
}

/// Every string value starting with `aw:v1:` anywhere in a JSON document.
fn refs_in(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(s) if s.starts_with("aw:v1:") => out.push(s.clone()),
        Value::Array(items) => items.iter().for_each(|v| refs_in(v, out)),
        Value::Object(map) => map.values().for_each(|v| refs_in(v, out)),
        _ => {}
    }
}

#[test]
fn fixture_is_labelled_synthetic_and_sanitized() {
    let dir = repo_root().join(FIXTURE);
    let provenance: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("provenance.json")).unwrap())
            .unwrap();
    let doc = scenario();
    assert_eq!(provenance["provenance"], "synthetic");
    assert_eq!(doc["provenance"], "synthetic");
    assert!(provenance.get("captured_with").is_none());
    let sessions = doc["sessions"].as_array().unwrap();
    let events: usize = sessions
        .iter()
        .map(|s| s["hooks"].as_array().unwrap().len())
        .sum();
    assert_eq!(
        provenance["session_count"].as_u64().unwrap() as usize,
        sessions.len()
    );
    assert_eq!(provenance["event_count"].as_u64().unwrap() as usize, events);
    let text = std::fs::read_to_string(dir.join("scenario.json")).unwrap();
    for bad in [
        "/Users/",
        "/private/tmp",
        "/var/folders",
        "sk-ant-",
        "ghp_",
        "AKIA",
    ] {
        assert!(!text.contains(bad), "forbidden substring {bad:?}");
    }
    for hook in sessions.iter().flat_map(|s| s["hooks"].as_array().unwrap()) {
        let payload = &hook["payload"];
        for field in ["session_id", "cwd", "transcript_path", "hook_event_name"] {
            assert!(payload[field].is_string(), "{payload}: missing {field}");
        }
        let cwd = payload["cwd"].as_str().unwrap();
        assert!(
            cwd.starts_with("/home/user/"),
            "placeholder home only: {cwd}"
        );
        if let Some(id) = payload["tool_use_id"].as_str() {
            let digits = id.trim_start_matches("toolu_").trim_start_matches("call_");
            assert!(
                digits.bytes().all(|b| b.is_ascii_digit()),
                "placeholder id: {id}"
            );
        }
    }
}

#[test]
fn digest_goldens_are_deterministic() {
    let a = tempfile::TempDir::new().unwrap();
    let b = tempfile::TempDir::new().unwrap();
    let (store_a, store_b) = (replay(a.path()), replay(b.path()));
    let report = digest_of(&store_a);
    let rendered = digest::to_json(&report).unwrap();
    assert_eq!(rendered, digest::to_json(&digest_of(&store_b)).unwrap());
    check_golden("digest_interventions.json", &rendered);
    check_golden("digest_interventions.md", &digest::to_markdown(&report));
}

#[test]
fn intervention_and_wait_facts_are_separated_with_known_and_unknown_times() {
    let tmp = tempfile::TempDir::new().unwrap();
    let report = json(&digest_of(&replay(tmp.path())));
    let iv = &report["totals"]["interventions"];

    assert_eq!(iv["sessions"], 5);
    assert_eq!(iv["prompts_after_first"]["total"], 3);
    assert_eq!(iv["interrupts"]["total"], 2);
    assert_eq!(iv["permission_requests"]["total"], 2);
    assert_eq!(iv["automatic_denials"]["total"], 1);
    assert_eq!(iv["permission_prompt_notifications"]["total"], 1);
    assert_eq!(iv["input_wait_notifications"]["total"], 1);
    // Permission waits: one ended by the next activity (30 s), one followed
    // by silence, unknown and labelled stale_wait (inferred).
    let pw = &iv["permission_waits"];
    assert_eq!(pw["episodes"], 2);
    assert_eq!(pw["elapsed_known"], 1);
    assert_eq!(pw["elapsed_unknown"], 1);
    assert_eq!(pw["stale_wait_inferred"], 1);
    assert_eq!(pw["known_elapsed_max_ms"], 30_000);
    assert_eq!(iv["input_waits"]["known_elapsed_total_ms"], 300_000);
    // Questions: one answered after 45 s, one worker question without result.
    let q = &iv["questions"];
    assert_eq!(q["asked"], 2);
    assert_eq!(q["worker_calls"], 1);
    assert_eq!(q["gap_known"], 1);
    assert_eq!(q["gap_unknown"], 1);
    assert_eq!(q["known_gap_total_ms"], 45_000);
    // Roll-ups carry counts only; references are on tasks.
    assert!(iv["questions"].get("refs").is_none());
}

#[test]
fn nested_workers_and_roll_ups_are_never_double_counted() {
    let tmp = tempfile::TempDir::new().unwrap();
    let report = json(&digest_of(&replay(tmp.path())));
    let totals = &report["totals"]["interventions"];
    let sum = |items: &Value, key: &str| -> u64 {
        items
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["interventions"][key]["total"].as_u64().unwrap())
            .sum()
    };
    let tasks: Vec<Value> = report["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|r| r["tasks"].as_array().unwrap().clone())
        .collect();
    for key in ["prompts_after_first", "interrupts", "permission_requests"] {
        let total = totals[key]["total"].as_u64().unwrap();
        assert_eq!(sum(&report["agents"], key), total, "{key} by agent");
        assert_eq!(sum(&report["repositories"], key), total, "{key} by repo");
        assert_eq!(
            sum(&Value::Array(tasks.clone()), key),
            total,
            "{key} by task"
        );
    }
    let sessions: u64 = report["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["sessions"].as_u64().unwrap())
        .sum();
    assert_eq!(sessions, 5);
    // The worker's question is one call, counted once, as a worker call.
    let main_task = tasks
        .iter()
        .find(|t| t["path"].as_str().unwrap().ends_with("wt-iv1"))
        .unwrap();
    assert_eq!(main_task["interventions"]["questions"]["asked"], 2);
    assert_eq!(main_task["interventions"]["questions"]["worker_calls"], 1);
    assert_eq!(
        main_task["interventions"]["questions"]["refs"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn claim_tension_lists_restatements_and_discloses_omitted_final_messages() {
    let tmp = tempfile::TempDir::new().unwrap();
    let report = digest_of(&replay(tmp.path()));
    let tensions = &report.claim_tensions;

    assert_eq!(tensions.sessions, 5);
    assert_eq!(tensions.final_message_stored, 3);
    assert_eq!(tensions.final_message_omitted_by_capture, 1);
    assert_eq!(tensions.final_message_not_recorded, 1);
    assert_eq!(tensions.omitted_session_refs, ["aw:v1:iv-claude-minimal"]);
    let ids: Vec<&str> = tensions
        .entries
        .iter()
        .map(|e| e.session_id.as_str())
        .collect();
    // The retry has an ok test; the input session's last message mentions
    // neither (an earlier Stop did); the worker's report is never the final word.
    assert_eq!(ids, ["iv-claude-main"]);
    let entry = &tensions.entries[0];
    assert_eq!(entry.mentions, ["tests", "builds"]);
    assert_eq!(entry.test_activity.interrupted, 1);
    assert!(entry.final_message_ref.is_some());

    let md = digest::to_markdown(&report);
    assert!(md.contains("1 session(s) cannot be listed: their final message was not stored"));
    let lower = md.to_lowercase();
    for forbidden in [
        "lied",
        "is false",
        "contradict",
        "did not pass",
        "tests failed",
        "pr was created",
        "pull request was created",
    ] {
        assert!(!lower.contains(forbidden), "verdict wording {forbidden:?}");
    }
    // The final message text itself never reaches the digest.
    assert!(!md.contains("All tests pass and the build is green"));
}

#[test]
fn every_digest_reference_resolves_in_the_store() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = replay(tmp.path());
    let mut refs = Vec::new();
    refs_in(&json(&digest_of(&store)), &mut refs);
    let task: Value =
        serde_json::from_str(&digest_task::to_json(&task_digest(&store, TASK_ID, false)).unwrap())
            .unwrap();
    refs_in(&task, &mut refs);
    refs.sort();
    refs.dedup();
    assert!(refs.len() > 15, "{refs:?}");

    let checked = citations::check(&store, "refs.md", &refs.join("\n")).unwrap();

    assert_eq!(checked.summary.total, refs.len());
    assert_eq!(checked.summary.unresolved, 0, "{checked:#?}");
}

#[test]
fn sidecar_digest_equals_full_read_digest_for_the_scenario() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = replay(tmp.path());
    let expected = digest_of(&store);
    let zone = ZoneContext::utc();
    let window = DigestWindow {
        now_ms: now_ms(),
        since_ms: None,
        mode: WindowMode::All,
        zone: &zone,
    };
    for _ in 0..2 {
        let (sessions, _) = summary::collect_digest_sessions(&store, true).unwrap();
        let report = digest::build_digest_grouped(&sessions, &window, &BTreeMap::new());
        assert_eq!(report, expected);
    }
}

#[test]
fn task_view_prefers_the_declared_task_id_and_counts_recorded_publish_commands() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = replay(tmp.path());
    let report = task_digest(&store, TASK_ID, false);

    assert_eq!(report.selection.basis, SelectionBasis::DeclaredTaskId);
    let ids: Vec<&str> = report
        .sessions
        .iter()
        .map(|s| s.session_id.as_str())
        .collect();
    assert_eq!(ids, ["iv-claude-main", "iv-claude-retry"]);
    assert_eq!(report.totals.gh_pr_create_recorded, 1);
    assert_eq!(report.totals.git_push_recorded, 1);
    assert_eq!(report.sessions[0].test_commands[0].status, "interrupted");
    assert_eq!(report.sessions[1].test_commands[0].status, "ok");
    assert!(report.sessions.iter().all(|s| s.final_message.is_none()));

    let md = digest_task::to_markdown(&report);
    assert!(md.contains("Recorded `gh pr create` commands: 1; recorded `git push` commands: 1"));
    assert!(!md.to_lowercase().contains("pr was created"));
    assert!(!md.contains("All tests pass and the build is green"));
    check_golden("digest_task_declared.md", &md);
    check_golden(
        "digest_task_declared.json",
        &digest_task::to_json(&report).unwrap(),
    );
}

#[test]
fn final_messages_appear_only_with_the_flag() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = replay(tmp.path());

    let with = task_digest(&store, TASK_ID, true);

    assert_eq!(
        with.sessions[0].final_message.as_deref(),
        Some("Done. All tests pass and the build is green.")
    );
    assert!(digest_task::to_markdown(&with).contains("> Done. All tests pass"));
}

#[test]
fn task_view_falls_back_to_the_inferred_checkout_and_says_so() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = replay(tmp.path());
    let report = task_digest(&store, "project-c", false);

    assert_eq!(report.selection.basis, SelectionBasis::InferredCheckout);
    assert_eq!(report.selection.attribution, "inferred");
    let ids: Vec<&str> = report
        .sessions
        .iter()
        .map(|s| s.session_id.as_str())
        .collect();
    assert_eq!(ids, ["iv-claude-minimal", "iv-claude-input"]);
    assert_eq!(report.totals.minimal_capture_sessions, 1);
    let md = digest_task::to_markdown(&report);
    assert!(md.contains("Selection: inferred checkout `/home/user/project-c`"));
    assert!(md.contains("Final message: not stored (minimal capture profile)"));
    check_golden("digest_task_inferred.md", &md);
}
