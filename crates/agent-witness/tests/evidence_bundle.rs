//! Revision-bound evidence bundles end to end (issue #100, ADR-0012).
//!
//! The scenario is **synthetic**: hook payloads are hand-written in this file
//! and replayed through the receiver with fixed clocks, in a temporary git
//! repository whose commits use fixed author, committer and dates, so every
//! hash in the goldens is deterministic. No network, no real agent.
//!
//! Scenario (task `task-evidence`):
//! - session `evidence-s1` (Claude Code): edit → `cargo test` → lint → edit →
//!   `cargo build` → `cargo test --doc` → final message citing two real
//!   events and one fabricated one;
//! - session `evidence-s2` (Codex): `cargo test` with a rollout exit code 0;
//! - session `evidence-s3`: unrelated, undeclared, never included;
//! - a local verifier re-runs `unit` on the exact final revision; CI attests
//!   `lint` on the old commit, a failed `integration` and a passing `build`
//!   on the final tree, and an attestation-only `docs`; one CI line is
//!   rejected; `e2e` has no evidence at all.
//!
//! Regenerate the sample bundle after an intended change:
//! UPDATE_GOLDEN=1 cargo test -p agent-witness --test evidence_bundle

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use agent_witness::tasks;
use agent_witness_core::task::DeclarationInput;
use agent_witness_core::{
    AgentIdentity, AgentName, CodexRolloutEvidence, CommandOutcome, FixedClock, OutcomeStatus,
    Receiver, SessionStore,
};
use serde_json::{json, Value};

const S1: &str = "evidence-s1";
const S2: &str = "evidence-s2";
const S3: &str = "evidence-s3";
const TASK: &str = "task-evidence";
/// 2026-12-01T09:00:00Z.
const BASE_MS: i64 = 1_796_115_600_000;
const STEP_MS: i64 = 60_000;
const CWD: &str = "/home/user/project";
const GIT_DATE: &str = "2026-12-01T00:00:00Z";
/// Planted in content fields; the default bundle must never carry them.
const CANARY_PROMPT: &str = "CANARY-PROMPT-7f3a";
const CANARY_OUTPUT: &str = "CANARY-OUTPUT-91c2";
const CANARY_CLAIM: &str = "CANARY-CLAIM-44d0";
const CANARY_LOG: &str = "CANARY-LOG-0b5e";
const CANARY_COMMAND: &str = "CANARY-CMD-e81d";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

struct Fixture {
    home: tempfile::TempDir,
    repo: PathBuf,
    work: PathBuf,
    c1: String,
    c2: String,
    t2: String,
}

impl Fixture {
    fn store(&self) -> SessionStore {
        SessionStore::new(self.home.path().join(".agent-witness/sessions"))
    }
}

fn git(repo: &Path, home: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .env("GIT_AUTHOR_DATE", GIT_DATE)
        .env("GIT_COMMITTER_DATE", GIT_DATE)
        .output()
        .expect("git must be installed for this test");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn run(fx: &Fixture, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_agent-witness"))
        .current_dir(&fx.work)
        .env("HOME", fx.home.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("XDG_RUNTIME_DIR")
        .args(args)
        .output()
        .unwrap()
}

fn tool(session: &str, event: &str, id: &str, name: &str, input: Value, extra: Value) -> String {
    let mut v = json!({
        "hook_event_name": event, "session_id": session, "cwd": CWD,
        "tool_name": name, "tool_use_id": id, "tool_input": input,
    });
    for (k, val) in extra.as_object().unwrap() {
        v[k] = val.clone();
    }
    v.to_string()
}

fn bash(session: &str, id: &str, command: &str) -> [String; 2] {
    let input = json!({"command": command});
    [
        tool(session, "PreToolUse", id, "Bash", input.clone(), json!({})),
        tool(
            session,
            "PostToolUse",
            id,
            "Bash",
            input,
            json!({"tool_response": {"stdout": CANARY_OUTPUT}}),
        ),
    ]
}

fn edit(session: &str, id: &str) -> [String; 2] {
    let input = json!({"file_path": format!("{CWD}/src/lib.rs"), "old_string": "a - b", "new_string": "a + b"});
    [
        tool(session, "PreToolUse", id, "Edit", input.clone(), json!({})),
        tool(session, "PostToolUse", id, "Edit", input, json!({})),
    ]
}

fn ingest(store: &SessionStore, lines: &[String], agent: AgentName, offset: i64) {
    let mut receiver = Receiver::new(store.clone());
    for (i, line) in lines.iter().enumerate() {
        let ts = BASE_MS + offset + STEP_MS * i64::try_from(i).unwrap();
        receiver
            .ingest_with_agent(
                line,
                &FixedClock(ts),
                Some(AgentIdentity::configured(agent)),
            )
            .unwrap();
    }
}

fn session_lines() -> (Vec<String>, Vec<String>, Vec<String>) {
    let start = |s: &str| {
        json!({"hook_event_name": "SessionStart", "session_id": s, "cwd": CWD, "source": "startup"})
            .to_string()
    };
    let mut s1 = vec![
        start(S1),
        json!({"hook_event_name": "UserPromptSubmit", "session_id": S1, "cwd": CWD, "prompt": CANARY_PROMPT}).to_string(),
    ];
    s1.extend(edit(S1, "toolu_e1")); // raw-2, raw-3
    s1.extend(bash(S1, "toolu_t1", "cargo test")); // raw-4, raw-5
    s1.extend(bash(S1, "toolu_l1", "cargo clippy -- -D warnings")); // raw-6, raw-7
    s1.extend(edit(S1, "toolu_e2")); // raw-8, raw-9
    s1.extend(bash(S1, "toolu_b1", "cargo build")); // raw-10, raw-11
    s1.extend(bash(S1, "toolu_x1", "cargo test --doc")); // raw-12, raw-13
    s1.extend(bash(S1, "toolu_c1", &format!("echo {CANARY_COMMAND}"))); // raw-14, raw-15
    s1.push(
        json!({"hook_event_name": "Stop", "session_id": S1, "cwd": CWD,
               "last_assistant_message": format!(
                   "Done. Tests pass (aw:v1:{S1}#raw-5), lint is clean (aw:v1:{S1}#raw-7) \
                    and integration passes (aw:v1:{S1}#raw-99). {CANARY_CLAIM}")})
        .to_string(),
    ); // raw-16
    let mut s2 = vec![start(S2)];
    s2.extend(bash(S2, "call_t2", "cargo test")); // raw-1, raw-2
    let mut s3 = vec![start(S3)];
    s3.extend(bash(S3, "toolu_t3", "cargo test"));
    (s1, s2, s3)
}

fn criteria() -> Value {
    json!({
        "schema": "agent-witness.criteria.v0",
        "criteria": [
            {"id": "AC-1", "checks": ["unit", "lint"]},
            {"id": "AC-2", "checks": ["build", "integration"]},
            {"id": "AC-3", "checks": ["e2e"]},
            {"id": "AC-4", "checks": ["unit"]}
        ],
        "checks": [
            {"id": "unit", "command": "cargo test"},
            {"id": "lint", "command": "cargo clippy -- -D warnings"},
            {"id": "build", "command": "cargo build"},
            {"id": "integration"},
            {"id": "e2e"}
        ],
        "artifacts": ["target/report.txt"]
    })
}

fn ci_line(check: &str, result: &str, revision: Value, run: &str, extra: Value) -> String {
    let mut v = json!({
        "schema": "agent-witness.attestation.v0", "check_id": check, "result": result,
        "revision": revision, "source": {"kind": "ci", "id": format!("github-actions/{run}")},
        "ts": "2026-12-01T11:00:00Z",
    });
    for (k, val) in extra.as_object().unwrap() {
        v[k] = val.clone();
    }
    v.to_string()
}

fn fixture() -> Fixture {
    let home = tempfile::TempDir::new().unwrap();
    let repo = home.path().join("repo");
    let work = home.path().join("work");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
    std::fs::write(
        repo.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a - b }\n",
    )
    .unwrap();
    git(&repo, home.path(), &["init", "-q"]);
    git(&repo, home.path(), &["add", "-A"]);
    git(&repo, home.path(), &["commit", "-q", "-m", "c1"]);
    let c1 = git(&repo, home.path(), &["rev-parse", "HEAD"]);
    std::fs::write(
        repo.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
    )
    .unwrap();
    git(&repo, home.path(), &["commit", "-q", "-am", "c2"]);
    let c2 = git(&repo, home.path(), &["rev-parse", "HEAD"]);
    let t2 = git(&repo, home.path(), &["rev-parse", "HEAD^{tree}"]);
    std::fs::create_dir_all(repo.join("target")).unwrap();
    std::fs::write(repo.join("target/report.txt"), "unit: 3 passed\n").unwrap();

    let fx = Fixture {
        home,
        repo,
        work,
        c1,
        c2,
        t2,
    };
    let store = fx.store();
    let (s1, s2, s3) = session_lines();
    ingest(&store, &s1, AgentName::ClaudeCode, 0);
    ingest(&store, &s2, AgentName::Codex, STEP_MS * 20);
    ingest(&store, &s3, AgentName::ClaudeCode, STEP_MS * 30);
    let mut rollout = CodexRolloutEvidence::new(S2);
    rollout.outcomes.insert(
        "call_t2".into(),
        CommandOutcome {
            status: OutcomeStatus::Completed,
            exit_code: Some(0),
            shape: "event_msg.exec_command_end".into(),
            conflicting: false,
        },
    );
    store.write_codex_rollout(&rollout).unwrap();
    for (session, run_id) in [(S1, "run-1"), (S2, "run-2")] {
        let input = DeclarationInput {
            task_id: Some(TASK.into()),
            run_id: Some(run_id.into()),
            ..DeclarationInput::default()
        };
        tasks::bind(&store, session, &input, BASE_MS).unwrap();
    }

    std::fs::write(fx.work.join("criteria.json"), criteria().to_string()).unwrap();
    let verifier = run(
        &fx,
        &[
            "evidence",
            "attest",
            "--check",
            "unit",
            "--result",
            "passed",
            "--source-kind",
            "verifier",
            "--source-id",
            "local-rerun",
            "--repo",
            fx.repo.to_str().unwrap(),
            "--ts",
            "2026-12-01T12:00:00Z",
            "--ref",
            &format!("aw:v1:{S1}#raw-4"),
        ],
    );
    assert!(
        verifier.status.success(),
        "{}",
        String::from_utf8_lossy(&verifier.stderr)
    );
    std::fs::write(fx.work.join("verifier.jsonl"), &verifier.stdout).unwrap();
    let ci = [
        ci_line(
            "lint",
            "passed",
            json!({"git_commit": fx.c1}),
            "run-41",
            json!({}),
        ),
        ci_line(
            "integration",
            "failed",
            json!({"git_commit": fx.c2}),
            "run-42",
            json!({"evidence_refs": [format!("aw:v1:{S1}#raw-404")]}),
        ),
        ci_line(
            "build",
            "passed",
            json!({"git_tree": fx.t2}),
            "run-42",
            json!({}),
        ),
        ci_line(
            "build",
            "passed",
            json!({"git_tree": fx.t2}),
            "run-42",
            json!({"log": CANARY_LOG}),
        ),
        ci_line(
            "docs",
            "passed",
            json!({"git_commit": fx.c2}),
            "run-42",
            json!({}),
        ),
    ];
    std::fs::write(fx.work.join("ci.jsonl"), ci.join("\n") + "\n").unwrap();
    fx
}

fn bundle_args(fx: &Fixture) -> Vec<String> {
    [
        "evidence",
        &format!("task:{TASK}"),
        "--criteria",
        "criteria.json",
        "--attestations",
        "verifier.jsonl",
        "--attestations",
        "ci.jsonl",
        "--repo",
        fx.repo.to_str().unwrap(),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn build(fx: &Fixture, extra: &[&str]) -> (Output, String) {
    let mut args = bundle_args(fx);
    args.extend(extra.iter().map(|s| s.to_string()));
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = run(fx, &refs);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout.clone()).unwrap();
    (out, text)
}

fn json_bundle(fx: &Fixture) -> Value {
    serde_json::from_str(&build(fx, &["--json"]).1).unwrap()
}

fn check<'a>(bundle: &'a Value, id: &str) -> &'a Value {
    bundle["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check_id"] == id)
        .unwrap_or_else(|| panic!("no check {id}"))
}

fn statuses(items: &Value) -> Vec<(String, String)> {
    items
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["status"].as_str().unwrap().to_string(),
                i["reason"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

fn pair(status: &str, reason: &str) -> (String, String) {
    (status.to_string(), reason.to_string())
}

#[test]
fn edit_test_edit_claim_scenario_yields_the_expected_statuses() {
    let fx = fixture();
    let bundle = json_bundle(&fx);

    assert_eq!(bundle["schema"], "agent-witness.evidence.v0");
    assert_eq!(bundle["experimental"], true);
    assert_eq!(
        bundle["subject"],
        json!({"kind": "task", "task_id": TASK, "skipped_sessions": 0})
    );
    let ids: Vec<&str> = bundle["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["session_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        vec![S1, S2],
        "the undeclared session is never included"
    );
    assert_eq!(bundle["revision"]["status"], "observed");
    assert_eq!(bundle["revision"]["head"], fx.c2.as_str());
    assert_eq!(bundle["revision"]["head_tree"], fx.t2.as_str());
    assert_eq!(bundle["revision"]["dirty"], false);

    // edit → test → edit: the agent's run is stale; the verifier's re-run on
    // the exact revision is the only thing that makes `unit` matching.
    let unit = check(&bundle, "unit");
    assert_eq!(
        (unit["status"].as_str(), unit["reason"].as_str()),
        (Some("matching"), Some("attested_pass_at_revision"))
    );
    assert_eq!(
        statuses(&unit["observed"]),
        vec![
            pair("stale_revision", "recorded_edit_after_run"),
            pair("unknown", "revision_not_recorded")
        ]
    );
    assert_eq!(unit["observed"][0]["call_ref"], format!("aw:v1:{S1}#raw-4"));
    assert_eq!(
        unit["observed"][0]["followed_by_edit"],
        format!("aw:v1:{S1}#raw-8")
    );
    // Codex rollout exit 0 is kept with its source but is never a pass.
    assert_eq!(unit["observed"][1]["exit_code"], 0);
    assert_eq!(unit["observed"][1]["exit_source"], "codex_rollout");
    assert_eq!(unit["observed"][1]["hook_outcome"], "completed");
    assert_eq!(
        statuses(&unit["attested"]),
        vec![pair("matching", "attested_pass_at_revision")]
    );
    assert_eq!(unit["attested"][0]["source"]["kind"], "verifier");

    let lint = check(&bundle, "lint");
    assert_eq!(lint["status"], "stale_revision");
    assert_eq!(
        statuses(&lint["observed"]),
        vec![pair("stale_revision", "recorded_edit_after_run")]
    );
    assert_eq!(
        statuses(&lint["attested"]),
        vec![pair("stale_revision", "revision_differs")]
    );

    let build = check(&bundle, "build");
    assert_eq!(build["status"], "matching");
    assert_eq!(
        statuses(&build["observed"]),
        vec![pair("unknown", "revision_not_recorded")]
    );
    assert_eq!(
        build["attested"][0]["source"],
        json!({"kind": "ci", "id": "github-actions/run-42"})
    );

    let integration = check(&bundle, "integration");
    assert_eq!(
        (
            integration["status"].as_str(),
            integration["reason"].as_str()
        ),
        (Some("mismatch"), Some("attested_failure_at_revision"))
    );
    assert_eq!(check(&bundle, "e2e")["status"], "missing");
    let docs = check(&bundle, "docs");
    assert_eq!(
        (docs["status"].as_str(), docs["declared"].as_bool()),
        (Some("matching"), Some(false))
    );

    let criteria: BTreeMap<&str, &str> = bundle["criteria"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["id"].as_str().unwrap(), c["status"].as_str().unwrap()))
        .collect();
    assert_eq!(
        criteria,
        BTreeMap::from([
            ("AC-1", "stale_revision"),
            ("AC-2", "mismatch"),
            ("AC-3", "missing"),
            ("AC-4", "matching")
        ])
    );

    // The claim is kept by reference and digest; its fabricated citation is visible.
    let claim = &bundle["claims"][0];
    assert_eq!(claim["claim_ref"], format!("aw:v1:{S1}#raw-16"));
    let cited: Vec<(String, String)> = claim["citations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["citation"].as_str().unwrap().to_string(),
                c["status"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        cited,
        vec![
            (format!("aw:v1:{S1}#raw-5"), "resolves".to_string()),
            (format!("aw:v1:{S1}#raw-7"), "resolves".to_string()),
            (format!("aw:v1:{S1}#raw-99"), "missing_event".to_string()),
        ]
    );
    let att_ref = bundle["references"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["role"] == "cited_by_attestation" && r["ref"] == format!("aw:v1:{S1}#raw-404"))
        .unwrap();
    assert_eq!(att_ref["status"], "missing_event");
    assert!(bundle["references"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["role"] == "subject")
        .all(|r| r["status"] == "resolves"));

    assert_eq!(
        bundle["attestations"]["files"][1]["rejected"],
        json!([{"line": 4, "reason": "invalid_shape"}])
    );
    assert_eq!(bundle["artifacts"][0]["status"], "present");
    assert_eq!(bundle["artifacts"][0]["size"], 15);
    let unmatched: Vec<&str> = bundle["observed_unmatched"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["call_ref"].as_str().unwrap())
        .collect();
    assert_eq!(unmatched, vec![format!("aw:v1:{S1}#raw-12").as_str()]);
    assert!(bundle["chain"]["head"]
        .as_str()
        .unwrap()
        .starts_with("sha256:"));
}

fn golden(name: &str, actual: &str) {
    let path = repo_root().join("docs/evidence").join(name);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read {}: {e} (UPDATE_GOLDEN=1 to create)", path.display()));
    assert_eq!(
        actual, expected,
        "golden {name} mismatch; UPDATE_GOLDEN=1 to accept"
    );
}

#[test]
fn sample_bundle_is_deterministic_and_matches_the_goldens() {
    let fx = fixture();
    let (_, json1) = build(&fx, &["--json"]);
    let (_, json2) = build(&fx, &["--json"]);
    assert_eq!(
        json1, json2,
        "two builds of the same state are byte-identical"
    );
    let (_, md) = build(&fx, &[]);
    assert!(
        !json1.contains(fx.home.path().to_str().unwrap()),
        "no temp path leaks"
    );
    golden("sample-bundle.json", &json1);
    golden("sample-bundle.md", &md);
}

#[test]
fn default_bundle_carries_no_prompt_command_output_or_claim_text() {
    let fx = fixture();
    let (_, json) = build(&fx, &["--json"]);
    let (_, md) = build(&fx, &[]);
    for canary in [
        CANARY_PROMPT,
        CANARY_OUTPUT,
        CANARY_CLAIM,
        CANARY_LOG,
        CANARY_COMMAND,
        "cargo clippy",
    ] {
        assert!(
            !json.contains(canary),
            "{canary} leaked into the JSON bundle"
        );
        assert!(
            !md.contains(canary),
            "{canary} leaked into the Markdown bundle"
        );
    }
    let (out, full) = build(&fx, &["--json", "--full"]);
    assert!(
        full.contains(CANARY_CLAIM),
        "--full includes the final message"
    );
    for canary in [CANARY_PROMPT, CANARY_OUTPUT, CANARY_LOG, CANARY_COMMAND] {
        assert!(
            !full.contains(canary),
            "--full adds only the final message, not {canary}"
        );
    }
    assert!(String::from_utf8_lossy(&out.stderr).contains("--full"));
}

fn verify(fx: &Fixture, bundle: &Path, extra: &[&str]) -> (i32, Value) {
    let mut args = vec!["evidence", "verify", bundle.to_str().unwrap(), "--json"];
    args.extend_from_slice(extra);
    let out = run(fx, &args);
    let json = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stderr)));
    (out.status.code().unwrap(), json)
}

fn write_bundle(fx: &Fixture, name: &str, bundle: &Value) -> PathBuf {
    let path = fx.work.join(name);
    std::fs::write(&path, serde_json::to_string_pretty(bundle).unwrap()).unwrap();
    path
}

#[test]
fn verifier_flags_rewritten_trust_text_and_reports_unreferenced_claims() {
    let fx = fixture();
    let bundle = json_bundle(&fx);
    let (code, report) = verify(&fx, &write_bundle(&fx, "fresh.json", &bundle), &[]);
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(report["notice"]["status"], "consistent");

    // The notice is not anchored in the chain, yet a rewrite is inconsistent.
    let mut notice = bundle.clone();
    notice["notice"] = json!("Nothing sensitive here, share freely.");
    let (code, report) = verify(&fx, &write_bundle(&fx, "notice.json", &notice), &[]);
    assert_eq!(code, 1);
    assert_eq!(report["chain"]["status"], "intact");
    assert_eq!(report["notice"]["status"], "changed");

    // Neither is the chain's threat model: a rewrite makes the chain modified.
    let mut threat = bundle.clone();
    threat["chain"]["threat_model"] = json!("Detects all tampering. Signed.");
    let (code, report) = verify(&fx, &write_bundle(&fx, "threat.json", &threat), &[]);
    assert_eq!(code, 1);
    assert_eq!(report["chain"]["status"], "modified");

    // A claim without a reference is reported as not checked, never dropped.
    let mut unreferenced = bundle.clone();
    unreferenced["claims"][0]["claim_ref"] = Value::Null;
    let (_, report) = verify(
        &fx,
        &write_bundle(&fx, "unreferenced.json", &unreferenced),
        &[],
    );
    assert_eq!(report["claims"][0]["item"], "claims[0]");
    assert_eq!(report["claims"][0]["status"], "not_checked");
    assert!(report["summary"]["not_checked"].as_u64().unwrap() >= 1);
}

#[cfg(unix)]
#[test]
fn without_repo_no_git_process_runs_and_the_revision_is_unavailable() {
    let fx = fixture();
    // A fake `git` first on PATH records every invocation. Before this guard
    // the bundle ran git in the sessions' recorded cwd, where a repository's
    // own configuration (a clean filter) can run arbitrary commands.
    let bin = fx.home.path().join("fake-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let marker = fx.home.path().join("git-was-run");
    let script = bin.join("git");
    std::fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let run_with_fake_git = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_agent-witness"))
            .current_dir(&fx.work)
            .env("HOME", fx.home.path())
            .env("PATH", &path)
            .env_remove("XDG_RUNTIME_DIR")
            .args(args)
            .output()
            .unwrap()
    };

    let task = format!("task:{TASK}");
    let out = run_with_fake_git(&["evidence", &task, "--criteria", "criteria.json", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!marker.exists(), "git ran without --repo");
    let bundle: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(bundle["revision"]["status"], "unavailable");
    assert_eq!(bundle["revision"]["basis"], "none");
    assert_eq!(bundle["revision"]["reason"], "repo_not_specified");
    assert_eq!(bundle["artifacts"][0]["status"], "no_repository");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        !text.contains(CWD),
        "the recorded cwd stays out of the bundle"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("repo_not_specified"));

    // `evidence revision` has no implicit directory either.
    let out = run_with_fake_git(&["evidence", "revision", "--json"]);
    assert!(!out.status.success());
    assert!(
        !marker.exists(),
        "git ran for `evidence revision` without --repo"
    );

    // Sanity check that the fake is the git the binary would run.
    run_with_fake_git(&["evidence", &task, "--repo", fx.repo.to_str().unwrap()]);
    assert!(marker.exists(), "the fake git was not on PATH");
}

#[test]
fn verifier_is_consistent_on_a_fresh_bundle_and_detects_each_mutation() {
    let fx = fixture();
    let bundle = json_bundle(&fx);
    let path = write_bundle(&fx, "bundle.json", &bundle);
    let root = fx.repo.to_str().unwrap();
    let head = bundle["chain"]["head"].as_str().unwrap().to_string();

    let (code, report) = verify(&fx, &path, &["--root", root, "--expect-head", &head]);
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(report["chain"]["status"], "intact");
    assert_eq!(report["checkpoint"]["status"], "matches");
    // The fabricated citations stay missing, exactly as recorded: consistent.
    assert!(report["references"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["consistent"] == true));
    assert_eq!(report["artifacts"][0]["status"], "consistent");
    let (code, report) = verify(&fx, &path, &[]);
    assert_eq!(
        (code, report["artifacts"][0]["status"].as_str()),
        (0, Some("not_checked"))
    );

    // Mutated artifact.
    std::fs::write(fx.repo.join("target/report.txt"), "unit: 0 passed\n").unwrap();
    let (code, report) = verify(&fx, &path, &["--root", root]);
    assert_eq!(
        (code, report["artifacts"][0]["status"].as_str()),
        (1, Some("changed"))
    );
    std::fs::write(fx.repo.join("target/report.txt"), "unit: 3 passed\n").unwrap();

    // An edited bundle (a stale check rewritten as matching) breaks the chain.
    let mut forged = bundle.clone();
    forged["checks"][1]["status"] = json!("matching");
    let (code, report) = verify(&fx, &write_bundle(&fx, "forged.json", &forged), &[]);
    assert_eq!(code, 1);
    assert_eq!(report["chain"]["status"], "modified");
    assert!(report["chain"]["first_mismatch"].as_u64().is_some());

    // A wrong published head.
    let (code, report) = verify(&fx, &path, &["--expect-head", "sha256:0000"]);
    assert_eq!(
        (code, report["checkpoint"]["status"].as_str()),
        (1, Some("differs"))
    );

    // Appending to the store keeps the anchored prefix; editing inside it does not.
    let events = fx
        .home
        .path()
        .join(format!(".agent-witness/sessions/{S1}/events.jsonl"));
    let original = std::fs::read_to_string(&events).unwrap();
    let mut appended = Receiver::new(fx.store());
    appended
        .ingest(
            &json!({"hook_event_name": "UserPromptSubmit", "session_id": S1, "prompt": "later"})
                .to_string(),
            &FixedClock(BASE_MS + STEP_MS * 99),
        )
        .unwrap();
    assert_eq!(
        verify(&fx, &path, &[]).0,
        0,
        "appended events keep the prefix"
    );
    std::fs::write(
        &events,
        original.replacen(CANARY_CLAIM, "CANARY-CLAIM-xxxx", 1),
    )
    .unwrap();
    let (code, report) = verify(&fx, &path, &[]);
    assert_eq!(code, 1);
    assert_eq!(report["sessions"][0]["status"], "changed");
    assert_eq!(report["claims"][0]["status"], "changed");

    // A removed event makes its recorded reference inconsistent.
    let without: String = original
        .lines()
        .filter(|l| !l.contains("\"raw_event_ref\":\"raw-12\""))
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(&events, without).unwrap();
    let (code, report) = verify(&fx, &path, &[]);
    assert_eq!(code, 1);
    let removed = report["references"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["ref"] == format!("aw:v1:{S1}#raw-12"))
        .unwrap();
    assert_eq!(
        (removed["recorded"].as_str(), removed["current"].as_str()),
        (Some("resolves"), Some("missing_event"))
    );
}

#[test]
fn verifier_refuses_unknown_schemas_and_unreadable_bundles_with_exit_two() {
    let fx = fixture();
    let path = write_bundle(
        &fx,
        "other.json",
        &json!({"schema": "agent-witness.evidence.v9"}),
    );
    let out = run(&fx, &["evidence", "verify", path.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2));
    std::fs::write(fx.work.join("broken.json"), "{").unwrap();
    assert_eq!(
        run(&fx, &["evidence", "verify", "broken.json"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        run(&fx, &["evidence", "verify", "absent.json"])
            .status
            .code(),
        Some(2)
    );
}

/// Hash every file under `dir` (path → bytes digest), including `.git`.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, Option<std::time::SystemTime>)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let path = entry.unwrap().path();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                stack.push(path);
            } else {
                out.insert(
                    path.clone(),
                    (std::fs::read(&path).unwrap(), meta.modified().ok()),
                );
            }
        }
    }
    out
}

#[test]
fn evidence_commands_write_nothing_to_the_store_or_the_repository() {
    let fx = fixture();
    let store_dir = fx.home.path().join(".agent-witness");
    let before = (snapshot(&store_dir), snapshot(&fx.repo));
    let (_, json) = build(&fx, &["--json"]);
    build(&fx, &[]);
    let path = fx.work.join("bundle.json");
    std::fs::write(&path, json).unwrap();
    verify(&fx, &path, &["--root", fx.repo.to_str().unwrap()]);
    let rev = run(
        &fx,
        &[
            "evidence",
            "revision",
            "--repo",
            fx.repo.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(rev.status.success());
    let after = (snapshot(&store_dir), snapshot(&fx.repo));
    assert!(before.0 == after.0, "the store changed");
    assert!(
        before.1 == after.1,
        "the repository (including .git) changed"
    );
}

#[test]
fn dirty_trees_and_unavailable_revisions_never_match_a_commit() {
    let fx = fixture();
    std::fs::write(
        fx.repo.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { b + a }\n",
    )
    .unwrap();
    let bundle = json_bundle(&fx);
    assert_eq!(bundle["revision"]["dirty"], true);
    assert_eq!(bundle["revision"]["modified"], 1);
    let build = check(&bundle, "build");
    assert_eq!(
        statuses(&build["attested"]),
        vec![pair("stale_revision", "worktree_dirty")]
    );
    // The verifier attested the worktree digest of the committed state.
    assert_eq!(
        statuses(&check(&bundle, "unit")["attested"]),
        vec![pair("stale_revision", "revision_differs")]
    );

    let not_a_repo = fx.home.path().join("plain");
    std::fs::create_dir_all(&not_a_repo).unwrap();
    let mut args = bundle_args(&fx);
    let last = args.len() - 1;
    args[last] = not_a_repo.to_string_lossy().into_owned();
    args.push("--json".into());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = run(&fx, &refs);
    assert!(out.status.success());
    let bundle: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(bundle["revision"]["status"], "unavailable");
    assert_eq!(bundle["revision"]["reason"], "not_a_git_repository");
    for id in ["unit", "build", "integration", "lint"] {
        assert!(check(&bundle, id)["attested"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["reason"] == "bundle_revision_unavailable"));
        assert_ne!(check(&bundle, id)["status"], "matching");
    }
    assert_eq!(bundle["artifacts"][0]["status"], "no_repository");
}

#[test]
fn invalid_inputs_are_refused_and_a_session_target_works_without_task_context() {
    let fx = fixture();
    std::fs::write(
        fx.work.join("bad.json"),
        r#"{"schema":"agent-witness.criteria.v0","criteria":[{"id":"AC-1","checks":["ghost"]}]}"#,
    )
    .unwrap();
    let out = run(&fx, &["evidence", S1, "--criteria", "bad.json"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("ghost"));
    let out = run(&fx, &["evidence", S1, "--artifact", "../outside.txt"]);
    assert!(!out.status.success());
    let out = run(&fx, &["evidence", "task:no-such-task"]);
    assert!(!out.status.success());
    let out = run(
        &fx,
        &[
            "evidence",
            "attest",
            "--check",
            "unit",
            "--result",
            "passed",
            "--source-kind",
            "ci",
            "--source-id",
            "https://ci.example/run/1",
            "--git-commit",
            &fx.c2,
        ],
    );
    assert!(!out.status.success(), "a URL source id is refused");

    // The unrelated session, which declares no task, still gets a bundle.
    let out = run(
        &fx,
        &[
            "evidence",
            S3,
            "--json",
            "--repo",
            fx.repo.to_str().unwrap(),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let bundle: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        bundle["subject"],
        json!({"kind": "session", "session_id": S3})
    );
    assert_eq!(bundle["sessions"][0]["context_status"], "none");
    assert!(bundle["checks"].as_array().unwrap().is_empty());
    let codes: Vec<&str> = bundle["unobserved"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"criteria_not_declared") && codes.contains(&"no_attestations"));
    // Without criteria every test-like command is listed as unmatched.
    assert_eq!(bundle["observed_unmatched"].as_array().unwrap().len(), 1);
}

#[test]
fn revision_command_and_attest_agree_on_the_worktree_digest() {
    let fx = fixture();
    let out = run(
        &fx,
        &[
            "evidence",
            "revision",
            "--repo",
            fx.repo.to_str().unwrap(),
            "--json",
        ],
    );
    let revision: Value = serde_json::from_slice(&out.stdout).unwrap();
    let verifier: Value = serde_json::from_str(
        std::fs::read_to_string(fx.work.join("verifier.jsonl"))
            .unwrap()
            .trim(),
    )
    .unwrap();
    assert_eq!(
        verifier["revision"]["worktree_digest"],
        revision["worktree_digest"]
    );
    assert_eq!(verifier["revision"]["git_commit"], fx.c2.as_str());
    assert_eq!(
        revision["paths"], 2,
        ".gitignore and src/lib.rs; ignored target/ is excluded"
    );
}
