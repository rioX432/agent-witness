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
    task_digest_in(store, name, finals, None, &ZoneContext::utc()).unwrap()
}

fn task_digest_in(
    store: &SessionStore,
    name: &str,
    finals: bool,
    since_ms: Option<i64>,
    zone: &ZoneContext,
) -> anyhow::Result<digest_task::TaskDigestReport> {
    let window = DigestWindow {
        now_ms: now_ms(),
        since_ms,
        mode: if since_ms.is_some() {
            WindowMode::Since {
                span_ms: now_ms() - since_ms.unwrap_or_default(),
            }
        } else {
            WindowMode::All
        },
        zone,
    };
    digest_task::collect(store, name, &window, finals, &repo::resolve_without_fs)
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

/// Every numeric leaf under `value`, keyed by its dotted path (`refs` skipped).
fn numeric_leaves(value: &Value, prefix: &str, out: &mut BTreeMap<String, Option<i64>>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if key == "refs" {
                    continue;
                }
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                numeric_leaves(child, &path, out);
            }
        }
        Value::Number(n) => {
            out.insert(prefix.to_string(), n.as_i64());
        }
        Value::Null => {
            out.insert(prefix.to_string(), None);
        }
        _ => {}
    }
}

#[test]
fn nested_workers_and_roll_ups_are_never_double_counted() {
    let tmp = tempfile::TempDir::new().unwrap();
    let report = json(&digest_of(&replay(tmp.path())));
    let mut totals = BTreeMap::new();
    numeric_leaves(&report["totals"]["interventions"], "", &mut totals);
    let tasks: Vec<Value> = report["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|r| r["tasks"].as_array().unwrap().clone())
        .collect();
    let levels = [
        ("agent", report["agents"].as_array().unwrap().clone()),
        (
            "repository",
            report["repositories"].as_array().unwrap().clone(),
        ),
        ("task", tasks.clone()),
    ];
    // Every fact (counts, wait episodes and times, question gaps, denials,
    // notifications) sums to the total at each roll-up level; a maximum is
    // the maximum of the parts, never a sum.
    for (level, items) in &levels {
        let leaves: Vec<BTreeMap<String, Option<i64>>> = items
            .iter()
            .map(|item| {
                let mut leaves = BTreeMap::new();
                numeric_leaves(&item["interventions"], "", &mut leaves);
                leaves
            })
            .collect();
        for (key, total) in &totals {
            let parts = leaves.iter().map(|l| l.get(key).copied().flatten());
            let rolled = if key.ends_with("_max_ms") {
                parts.flatten().max()
            } else {
                Some(parts.map(Option::unwrap_or_default).sum())
            };
            assert_eq!(rolled, *total, "{key} by {level}");
        }
    }
    for key in [
        "sessions",
        "prompts_after_first.total",
        "interrupts.total",
        "permission_requests.total",
        "automatic_denials.total",
        "permission_prompt_notifications.total",
        "input_wait_notifications.total",
        "permission_waits.episodes",
        "permission_waits.elapsed_unknown",
        "permission_waits.stale_wait_inferred",
        "permission_waits.known_elapsed_total_ms",
        "input_waits.episodes",
        "input_waits.known_elapsed_total_ms",
        "questions.asked",
        "questions.worker_calls",
        "questions.gap_unknown",
        "questions.known_gap_total_ms",
        "questions.known_gap_max_ms",
    ] {
        assert!(
            totals.get(key).copied().flatten().unwrap_or_default() > 0,
            "{key} must be covered by the scenario and checked above"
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

#[test]
fn task_view_states_its_window_and_what_the_window_left_out() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = replay(tmp.path());
    let retry_start = scenario()["sessions"][1]["hooks"][0]["ts"]
        .as_i64()
        .unwrap();

    let report = task_digest_in(
        &store,
        TASK_ID,
        false,
        Some(retry_start),
        &ZoneContext::utc(),
    )
    .unwrap();

    let ids: Vec<&str> = report
        .sessions
        .iter()
        .map(|s| s.session_id.as_str())
        .collect();
    assert_eq!(ids, ["iv-claude-retry"]);
    assert_eq!(report.window.since_ms, Some(retry_start));
    assert_eq!(report.selection.outside_window.started_before, 1);
    assert_eq!(report.selection.outside_window.unknown_start, 0);
    let md = digest_task::to_markdown(&report);
    assert!(md.contains("Every recorded session of one task in this window"));
    assert!(md.contains("- Window: since "));
    assert!(md.contains(
        "Sessions of this task outside the window (not shown): 1 started earlier, 0 with an \
         unknown start"
    ));
    let json: Value = serde_json::from_str(&digest_task::to_json(&report).unwrap()).unwrap();
    assert_eq!(json["window"]["since_ms"], retry_start);
    assert_eq!(json["window"]["time_zone"], "UTC");
    assert_eq!(json["selection"]["outside_window"]["started_before"], 1);
}

#[test]
fn a_declared_task_id_outside_the_window_is_reported_not_replaced_by_checkout_matching() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = replay(tmp.path());
    // After both task-iv sessions started; other sessions are in the window.
    let since = scenario()["sessions"][2]["hooks"][0]["ts"]
        .as_i64()
        .unwrap();

    let error = task_digest_in(&store, TASK_ID, false, Some(since), &ZoneContext::utc())
        .unwrap_err()
        .to_string();

    assert!(
        error.contains("declared by 2 recorded session(s)"),
        "{error}"
    );
    assert!(
        error.contains("never replaced by checkout matching"),
        "{error}"
    );
}

#[test]
fn task_view_times_follow_the_digest_time_zone() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = replay(tmp.path());
    let tokyo = ZoneContext::named("Asia/Tokyo").unwrap();

    let report = task_digest_in(&store, TASK_ID, false, None, &tokyo).unwrap();

    assert_eq!(report.window.time_zone, "Asia/Tokyo");
    let start = report.sessions[0].start_local.as_deref().unwrap();
    assert!(start.ends_with("+09:00"), "{start}");
    let md = digest_task::to_markdown(&report);
    assert!(md.contains(start));
    assert!(md.contains("Times are in Asia/Tokyo"));
    assert!(!md.contains("All times are UTC"));
    assert!(!md.contains("in this window"));
}

#[test]
fn the_stale_wait_threshold_in_docs_and_scope_matches_the_liveness_constant() {
    let minutes = agent_witness::interventions::stale_wait_minutes();
    assert_eq!(
        minutes * 60_000,
        agent_witness_core::liveness::DEFAULT_STALE_WAIT_MS
    );
    let phrase = format!("after {minutes} minutes of silence");
    assert!(agent_witness::interventions::scope_lines()
        .iter()
        .any(|l| l.contains(&phrase)));
    for doc in ["README.md", "docs/claims.md"] {
        let text = std::fs::read_to_string(repo_root().join(doc)).unwrap();
        let mut stated = 0;
        for (i, _) in text.match_indices(" minutes") {
            let before = &text[..i];
            let digits: String = before
                .chars()
                .rev()
                .take_while(char::is_ascii_digit)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            if !digits.is_empty() {
                assert_eq!(
                    digits,
                    minutes.to_string(),
                    "{doc} states another threshold"
                );
                stated += 1;
            }
        }
        assert!(stated > 0, "{doc} no longer states the threshold");
    }
}
