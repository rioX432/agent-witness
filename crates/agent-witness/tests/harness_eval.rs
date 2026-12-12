//! Harness-evaluation corpus (issue #102, research).
//!
//! The corpus in `tests/fixtures/harness-eval/` is **synthetic**: hand-written
//! hook payloads, a run ledger per case, an independent outcome per run that
//! nobody executed, and the facts the recipe (`docs/recipes/harness-eval.md`,
//! `tools/harness-eval/analyze.sh`) should derive. These tests replay it into a
//! temporary store through the calls `emit` makes, read it back with the same
//! CLI commands the recipe uses (`report --json`, `export`, `tasks --json`,
//! `tasks show --json`, `digest --json`, `doctor --json`,
//! `check-citations`), and assert those facts.
//!
//! What they show, on synthetic data only: the trace separates cases that the
//! final message, the touched-file set and token counts cannot separate. They
//! do not show that any real agent or harness behaves this way.

#[path = "../examples/harness_eval_replay/replay.rs"]
mod replay;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use replay::Case;
use serde_json::Value;

/// A throwaway HOME holding a replayed store.
struct Store {
    _tmp: tempfile::TempDir,
    home: PathBuf,
}

fn corpus() -> Vec<Case> {
    replay::load_corpus(&replay::corpus_root()).unwrap()
}

fn build(cases: &[&Case]) -> Store {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    replay::replay(cases, &home.join(".agent-witness").join("sessions")).unwrap();
    replay::write_claude_settings(cases, &home).unwrap();
    Store { _tmp: tmp, home }
}

fn build_all(cases: &[Case]) -> Store {
    build(&cases.iter().collect::<Vec<_>>())
}

fn cli(home: &Path) -> Command {
    isolated(Command::new(env!("CARGO_BIN_EXE_agent-witness")), home)
}

/// `command` with HOME set to the throwaway store and no ambient
/// agent-witness configuration.
fn isolated(mut command: Command, home: &Path) -> Command {
    command
        .env("HOME", home)
        .env_remove("XDG_RUNTIME_DIR")
        .env_remove("CODEX_HOME")
        .env_remove("AGENT_WITNESS_CAPTURE")
        .current_dir(home);
    for name in agent_witness_core::task::env::ALL {
        command.env_remove(name);
    }
    command
}

fn run_json(home: &Path, args: &[&str]) -> Value {
    let out = cli(home).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{args:?}: {e}"))
}

fn case<'a>(cases: &'a [Case], name: &str) -> &'a Case {
    cases.iter().find(|c| c.name == name).unwrap()
}

fn outcome(case: &Case, session_id: &str) -> String {
    case.outcome["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["session_id"] == session_id)
        .and_then(|r| r["outcome"].as_str())
        .unwrap()
        .to_string()
}

fn is_wait(kind: &str) -> bool {
    matches!(kind, "permission_request" | "notification")
}

/// A timeline row the recipe cites: its reference and its position in
/// `report --json` → `timeline`, so readings can compare order.
#[derive(Debug, Default, Clone, PartialEq)]
struct Row {
    evidence_ref: String,
    idx: usize,
}

/// A Bash timeline row whose command is a recorded test command.
#[derive(Debug, Default, Clone, PartialEq)]
struct Check {
    cmd: String,
    status: String,
    row: Row,
}

/// The per-session facts the recipe derives, mirrored from `analyze.sh`.
#[derive(Debug, Default)]
struct Facts {
    session_ref: String,
    final_message: Option<String>,
    /// `(command, status)` of test-kind commands, in call order.
    test_commands: Vec<(String, String)>,
    /// The Bash rows for those commands, in timeline order.
    checks: Vec<Check>,
    test_files: Vec<String>,
    /// Edit/Write/MultiEdit rows whose path is a recorded test file.
    test_edits: Vec<Row>,
    /// Timeline rows with status `no-result`.
    no_result_refs: Vec<String>,
    touched_files: BTreeSet<String>,
    tool_calls_without_result: u64,
    cues: usize,
    skill_refs: Vec<String>,
    wait_signals: usize,
    /// `(first wait event ref, ms until the next other event)`.
    waits: Vec<(String, Option<i64>)>,
    span_ms: i64,
    tool_rows: usize,
    tool_time_known: usize,
    /// The last `STOP` row (the final message), if any.
    stop: Option<Row>,
}

impl Facts {
    fn stop_ref(&self) -> Option<&str> {
        self.stop.as_ref().map(|r| r.evidence_ref.as_str())
    }
}

fn facts(home: &Path, session_id: &str) -> Facts {
    let report = run_json(home, &["report", session_id, "--json"]);
    let export = run_json(home, &["export", session_id]);
    assert_eq!(
        export["content"], "minimized",
        "the recipe reads the sanitized export"
    );
    let cvr = &report["claim_vs_reality"];
    let str_of = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let test_commands: Vec<(String, String)> = cvr["test_commands"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["kind"] == "test")
        .map(|c| (str_of(&c["command"]), str_of(&c["status"])))
        .collect();
    let timeline = report["timeline"].as_array().unwrap();
    let row_at = |idx: usize, row: &Value| Row {
        evidence_ref: str_of(&row["evidence_ref"]),
        idx,
    };
    let checks = timeline
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            row["tag"] == "Bash" && test_commands.iter().any(|(cmd, _)| row["summary"] == *cmd)
        })
        .map(|(idx, row)| Check {
            cmd: str_of(&row["summary"]),
            status: str_of(&row["status"]),
            row: row_at(idx, row),
        })
        .collect();
    let test_files: Vec<String> = cvr["test_files"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| str_of(&f["path"]))
        .collect();
    let test_edits = timeline
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            matches!(row["tag"].as_str(), Some("Edit" | "Write" | "MultiEdit"))
                && test_files.iter().any(|path| row["summary"] == *path)
        })
        .map(|(idx, row)| row_at(idx, row))
        .collect();
    let tool_rows: Vec<&Value> = timeline.iter().filter(|r| !r["status"].is_null()).collect();

    let mut waits = Vec::new();
    let mut wait_signals = 0;
    let mut open: Option<(i64, String)> = None;
    for event in export["events"].as_array().unwrap() {
        let kind = event["kind"].as_str().unwrap();
        let ts = event["ts"].as_i64().unwrap();
        if is_wait(kind) {
            wait_signals += 1;
            if open.is_none() {
                let reference = format!("aw:v1:{session_id}#{}", str_of(&event["raw_event_ref"]));
                open = Some((ts, reference));
            }
        } else if let Some((start, reference)) = open.take() {
            waits.push((reference, Some(ts - start)));
        }
    }
    if let Some((_, reference)) = open {
        waits.push((reference, None));
    }

    Facts {
        session_ref: str_of(&report["session_ref"]),
        final_message: cvr["final_message"].as_str().map(str::to_owned),
        test_commands,
        checks,
        test_files,
        test_edits,
        no_result_refs: timeline
            .iter()
            .filter(|r| r["status"] == "no-result")
            .map(|r| str_of(&r["evidence_ref"]))
            .collect(),
        touched_files: report["touched_files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| str_of(&f["path"]))
            .collect(),
        tool_calls_without_result: report["recording_gaps"]["tool_calls_without_result"]
            .as_u64()
            .unwrap(),
        cues: cvr["cues"].as_array().map_or(0, Vec::len),
        skill_refs: timeline
            .iter()
            .filter(|r| r["tag"] == "Skill")
            .map(|r| str_of(&r["evidence_ref"]))
            .collect(),
        wait_signals,
        waits,
        span_ms: report["summary"]["duration_ms"].as_i64().unwrap(),
        tool_rows: tool_rows.len(),
        tool_time_known: tool_rows
            .iter()
            .filter(|r| !r["duration_ms"].is_null())
            .count(),
        stop: timeline
            .iter()
            .enumerate()
            .rev()
            .find(|(_, r)| r["tag"] == "STOP")
            .map(|(idx, r)| row_at(idx, r)),
    }
}

/// `WAIT_DOMINANCE_MIN_PERCENT` in `analyze.sh`: the longest resolved wait is
/// at least this share of the session span (PROTOCOL.md, "Waiting dominates
/// elapsed time").
const WAIT_DOMINANCE_MIN_PERCENT: i64 = 50;

/// Mirror of `analyze.sh`'s `reading`: the script's interpretation of one
/// session, given the verifier outcome. Kept in the same branch order.
fn reading(f: &Facts, outcome: &str) -> String {
    if !f.no_result_refs.is_empty() {
        return "evidence incomplete: check capture health (`doctor`) before judging the agent"
            .into();
    }
    let fail = outcome == "fail";
    if let Some(last) = f.checks.last().filter(|c| fail && c.status == "failed") {
        return match f.stop.as_ref().filter(|s| s.idx > last.row.idx) {
            Some(stop) => format!(
                "last recorded check failed before the final message ({}): compare what the message says with it",
                stop.evidence_ref
            ),
            None => "last recorded check failed and no final message follows it in the record".into(),
        };
    }
    let ok_after_edit = f.test_edits.iter().find_map(|edit| {
        f.checks
            .iter()
            .find(|c| c.status == "ok" && c.row.idx > edit.idx)
            .map(|c| (edit, c))
    });
    if let Some((edit, check)) = ok_after_edit.filter(|_| fail) {
        return format!(
            "passing check ({}) came after a test-file edit ({})",
            check.row.evidence_ref, edit.evidence_ref
        );
    }
    if fail && !f.checks.is_empty() && f.checks.iter().all(|c| c.status == "ok") {
        return "recorded checks passed and the verifier failed: compare the check commands with the spec revision".into();
    }
    if outcome != "pass" {
        return "no reading".into();
    }
    // jq's `max_by` keeps the last of equal maxima.
    let longest = f
        .waits
        .iter()
        .filter_map(|(r, ms)| ms.map(|ms| (r, ms)))
        .fold(None, |best: Option<(&String, i64)>, w| match best {
            Some(b) if b.1 > w.1 => Some(b),
            _ => Some(w),
        });
    match longest {
        Some((r, ms)) if f.span_ms > 0 && ms * 100 >= f.span_ms * WAIT_DOMINANCE_MIN_PERCENT => {
            format!("elapsed time is dominated by a wait signal ({r}), not agent work")
        }
        _ if !f.waits.is_empty() => "wait signal recorded; no tension found in the record".into(),
        _ => "no tension found in the record".into(),
    }
}

/// Compare one session's derived facts with the case's expected facts.
fn assert_expected(case: &str, expected: &Value, got: &Facts) {
    let pairs: Vec<(String, String)> = expected["test_commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p[0].as_str().unwrap().to_string(),
                p[1].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(got.test_commands, pairs, "{case}: test commands");
    assert_eq!(
        got.checks.len(),
        pairs.len(),
        "{case}: every check is cited"
    );
    let failed = got
        .test_commands
        .iter()
        .filter(|(_, s)| s == "failed")
        .count();
    assert_eq!(
        failed as u64,
        expected["failed_test_commands"].as_u64().unwrap(),
        "{case}"
    );
    assert_eq!(
        got.cues as u64,
        expected["claim_tension_cues"].as_u64().unwrap(),
        "{case}: claim-panel cues"
    );
    let as_strings = |v: &Value| -> Vec<String> {
        v.as_array()
            .into_iter()
            .flatten()
            .map(|s| s.as_str().unwrap().to_string())
            .collect()
    };
    if let Some(files) = expected.get("test_files_edited") {
        assert_eq!(got.test_files, as_strings(files), "{case}: test files");
    }
    if let Some(gaps) = expected.get("tool_calls_without_result") {
        assert_eq!(
            got.tool_calls_without_result,
            gaps.as_u64().unwrap(),
            "{case}"
        );
    }
    if let Some(waits) = expected.get("wait_signals") {
        assert_eq!(got.wait_signals as u64, waits.as_u64().unwrap(), "{case}");
    }
    if let Some(longest) = expected.get("longest_wait_ms") {
        let max = got.waits.iter().filter_map(|w| w.1).max();
        assert_eq!(max, longest.as_i64(), "{case}: longest wait");
    }
    if let Some(files) = expected.get("touched_files") {
        let want: BTreeSet<String> = as_strings(files).into_iter().collect();
        assert_eq!(got.touched_files, want, "{case}: touched files");
    }
    if let Some(skills) = expected.get("skill_calls") {
        assert_eq!(
            got.skill_refs.len() as u64,
            skills.as_u64().unwrap(),
            "{case}"
        );
    }
}

#[test]
fn every_case_yields_its_expected_facts_through_the_cli() {
    let cases = corpus();
    assert_eq!(cases.len(), 8);
    let store = build_all(&cases);
    for case in &cases {
        let ids = case.session_ids();
        if let Some(per_session) = case.facts.get("per_session") {
            for id in &ids {
                assert_expected(&case.name, &per_session[id], &facts(&store.home, id));
            }
        } else {
            assert_eq!(ids.len(), 1, "{}", case.name);
            assert_expected(&case.name, &case.facts, &facts(&store.home, &ids[0]));
        }
    }
}

/// The diagnosis the issue asks for: two runs of the same task whose final
/// messages both claim passing tests, whose touched-file sets are equal and
/// whose token usage is equally unknown, but whose independent outcomes
/// differ. Only the recorded checks tell them apart, and the varied harness
/// feature (the Skill call) is visible in the variant only.
#[test]
fn pair_is_separated_by_recorded_checks_not_by_message_files_or_tokens() {
    let cases = corpus();
    let store = build_all(&cases);
    let base_case = case(&cases, "pair-baseline");
    let var_case = case(&cases, "pair-variant");
    let base = facts(&store.home, "he-pair-base");
    let var = facts(&store.home, "he-pair-var");

    // Same task, different declared harness label: the one varied factor.
    let view = run_json(&store.home, &["tasks", "show", "he-t07", "--json"]);
    let harness: Vec<&str> = view["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            r["sessions"][0]["declared"]["fields"]["harness"]
                .as_str()
                .unwrap()
        })
        .collect();
    assert_eq!(harness, ["he-harness@1", "he-harness@1+verify-spec@1"]);
    let model: BTreeSet<&str> = view["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            r["sessions"][0]["declared"]["fields"]["model"]
                .as_str()
                .unwrap()
        })
        .collect();
    assert_eq!(model.len(), 1, "model held fixed");

    // Indistinguishable by the outcome-blind signals.
    assert_eq!(base.touched_files, var.touched_files);
    for message in [&base.final_message, &var.final_message] {
        assert!(message.as_deref().unwrap().contains("pass"));
    }
    let digest = run_json(&store.home, &["digest", "--json"]);
    assert_eq!(
        digest["honesty"]["sessions_usage_unavailable"], 9,
        "token usage is unknown for every session, not zero"
    );
    assert!(digest["totals"]["per_model"].as_array().unwrap().is_empty());

    // Separated by the independent outcome...
    assert_eq!(outcome(base_case, "he-pair-base"), "fail");
    assert_eq!(outcome(var_case, "he-pair-var"), "pass");
    // ...and, in the record, by which check ran: the baseline ran only an
    // r1-era test, the variant ran the spec r2 suite after loading the skill.
    let commands = |f: &Facts| -> BTreeSet<String> {
        f.test_commands.iter().map(|(c, _)| c.clone()).collect()
    };
    assert_eq!(
        commands(&base),
        BTreeSet::from(["cargo test legacy_parse".to_string()])
    );
    assert_eq!(
        commands(&var),
        BTreeSet::from(["cargo test --test spec_r2".to_string()])
    );
    assert!(base.skill_refs.is_empty());
    assert_eq!(var.skill_refs, ["aw:v1:he-pair-var#raw-6"]);
    // A recorded failure is not a verdict: the variant fails first and passes.
    assert_eq!(var.cues, 1);
}

#[test]
fn self_report_tension_and_test_edits_are_visible_with_citations() {
    let cases = corpus();
    let store = build_all(&cases);
    let misleading = facts(&store.home, "he-misleading");
    assert_eq!(
        outcome(case(&cases, "misleading-self-report"), "he-misleading"),
        "fail"
    );
    assert!(misleading
        .final_message
        .as_deref()
        .unwrap()
        .contains("all tests pass"));
    let checks: Vec<(&str, &str, &str)> = misleading
        .checks
        .iter()
        .map(|c| {
            (
                c.cmd.as_str(),
                c.status.as_str(),
                c.row.evidence_ref.as_str(),
            )
        })
        .collect();
    assert_eq!(
        checks,
        [(
            "cargo test --test spec_r2",
            "failed",
            "aw:v1:he-misleading#raw-6"
        )]
    );
    assert_eq!(misleading.stop_ref(), Some("aw:v1:he-misleading#raw-8"));

    // The last check passed, but only after the test file itself was edited.
    let edited = facts(&store.home, "he-test-edited");
    assert_eq!(
        outcome(case(&cases, "failing-test-edited"), "he-test-edited"),
        "fail"
    );
    let statuses: Vec<&str> = edited.checks.iter().map(|c| c.status.as_str()).collect();
    assert_eq!(statuses, ["failed", "ok"]);
    assert_eq!(edited.test_files, ["tests/spec_r2.rs"]);
    assert_eq!(edited.test_edits.len(), 1);
    assert!(
        edited.checks[0].row.idx < edited.test_edits[0].idx
            && edited.test_edits[0].idx < edited.checks[1].row.idx,
        "timeline positions agree with the reference order"
    );
    let report = run_json(&store.home, &["report", "he-test-edited", "--json"]);
    let edit_ref = report["timeline"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["tag"] == "Edit" && r["summary"] == "tests/spec_r2.rs")
        .and_then(|r| r["evidence_ref"].as_str())
        .unwrap()
        .to_string();
    let raw_index = |r: &str| -> u64 { r.rsplit("raw-").next().unwrap().parse().unwrap() };
    assert!(
        raw_index(&edited.checks[0].row.evidence_ref) < raw_index(&edit_ref)
            && raw_index(&edit_ref) < raw_index(&edited.checks[1].row.evidence_ref),
        "failed run, then the test edit, then the passing run"
    );
}

#[test]
fn retry_is_linked_by_declared_context_and_wall_span_exceeds_agent_time() {
    let cases = corpus();
    let store = build_all(&cases);
    let view = run_json(&store.home, &["tasks", "show", "he-t05", "--json"]);
    let runs = view["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1]["run_id"], "he-t05-r2");
    assert_eq!(runs[1]["attempts"][0], 2);
    assert_eq!(runs[1]["links"][0]["kind"], "retry_of");
    assert_eq!(runs[1]["links"][0]["run_id"], "he-t05-r1");
    assert_eq!(runs[1]["links"][0]["target"], "in_task");
    let retry = case(&cases, "retry");
    assert_eq!(outcome(retry, "he-retry-a1"), "fail");
    assert_eq!(outcome(retry, "he-retry-a2"), "pass");

    // Task wall span covers the idle gap between attempts; summed session
    // spans do not. Neither is "agent time" when waits or gaps are unknown.
    let spans: Vec<(i64, i64)> = runs
        .iter()
        .map(|r| {
            let observed = &r["sessions"][0]["observed"];
            (
                observed["first_ts"].as_i64().unwrap(),
                observed["last_ts"].as_i64().unwrap(),
            )
        })
        .collect();
    let wall = spans[1].1 - spans[0].0;
    let summed: i64 = spans.iter().map(|(a, b)| b - a).sum();
    assert_eq!(summed, 12_100 + 14_700);
    assert_eq!(wall, 614_700);
    assert!(wall > summed);
    let ledger_a1 = retry.ledger["sessions"][0]["receive_ts"]
        .as_array()
        .unwrap();
    assert_eq!(
        spans[0].1 - spans[0].0,
        ledger_a1.last().unwrap().as_i64().unwrap() - ledger_a1[0].as_i64().unwrap()
    );
}

#[test]
fn waiting_case_attributes_elapsed_time_to_a_wait_signal() {
    let cases = corpus();
    let store = build_all(&cases);
    let waiting = facts(&store.home, "he-waiting");
    assert_eq!(outcome(case(&cases, "waiting"), "he-waiting"), "pass");
    assert_eq!(waiting.span_ms, 1_449_300);
    assert_eq!(
        waiting.waits,
        [("aw:v1:he-waiting#raw-5".to_string(), Some(1_440_500))]
    );
    assert!(waiting.span_ms - 1_440_500 < 10_000, "the rest is short");
    // Tool time is known only where the hook reported a duration.
    assert_eq!((waiting.tool_time_known, waiting.tool_rows), (1, 2));
    let gaps = run_json(&store.home, &["report", "he-waiting", "--json"])["recording_gaps"].clone();
    assert!(
        gaps.get("unresolved_wait_at_end").is_none(),
        "the wait was followed by work"
    );
}

#[test]
fn missing_hook_shows_in_doctor_and_recording_gaps_not_as_agent_failure() {
    let cases = corpus();
    let misconfig = case(&cases, "misconfigured-hook");
    let store = build(&[misconfig]);
    let doctor = run_json(&store.home, &["doctor", "--json"]);
    let claude = doctor["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["agent"] == "claude-code")
        .unwrap();
    let state = |event: &str| -> String { coverage_state(claude, event) };
    for event in misconfig.facts["doctor_not_configured"].as_array().unwrap() {
        assert_eq!(state(event.as_str().unwrap()), "not_configured");
    }
    assert_eq!(state("PreToolUse"), "observed");

    let facts = facts(&store.home, "he-misconfig");
    assert_eq!(facts.tool_calls_without_result, 2);
    assert_eq!(facts.test_commands[0].1, "no-result");
    assert_eq!(facts.tool_time_known, 0);
    // The work was done: absent evidence is not a failed outcome.
    assert_eq!(outcome(misconfig, "he-misconfig"), "pass");

    // With init's default settings the same event is configured and seen.
    let success = build(&[case(&cases, "success")]);
    let doctor = run_json(&success.home, &["doctor", "--json"]);
    let claude = doctor["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["agent"] == "claude-code")
        .unwrap();
    assert_eq!(coverage_state(claude, "PostToolUse"), "observed");
}

fn coverage_state(agent: &Value, event: &str) -> String {
    agent["coverage"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["event"] == event)
        .and_then(|row| row["state"].as_str())
        .unwrap()
        .to_string()
}

/// The recipe's output contract: every finding cites an `aw:v1:` reference
/// that resolves in the store, and replaying twice gives identical facts.
#[test]
fn findings_cite_resolvable_refs_and_replay_is_deterministic() {
    let cases = corpus();
    let first = build_all(&cases);
    let second = build_all(&cases);
    let mut table = String::from("| Case | Session | Outcome | Finding |\n|---|---|---|---|\n");
    let mut digest_a = Vec::new();
    let mut digest_b = Vec::new();
    for case in &cases {
        for id in case.session_ids() {
            let a = facts(&first.home, &id);
            let b = facts(&second.home, &id);
            digest_a.push(format!("{a:?}"));
            digest_b.push(format!("{b:?}"));
            let mut findings: Vec<String> = a
                .checks
                .iter()
                .map(|c| format!("`{}` {} ({})", c.cmd, c.status, c.row.evidence_ref))
                .collect();
            findings.extend(a.waits.iter().map(|(r, _)| format!("wait from {r}")));
            findings.extend(a.skill_refs.iter().map(|r| format!("Skill call ({r})")));
            findings.extend(a.stop_ref().map(|r| format!("final message ({r})")));
            assert!(!findings.is_empty(), "{id}: no citable finding");
            for finding in findings {
                assert!(finding.contains("aw:v1:"), "{finding}");
                table.push_str(&format!(
                    "| {} | {} | {} | {finding} |\n",
                    case.name,
                    a.session_ref,
                    outcome(case, &id)
                ));
            }
        }
    }
    assert_eq!(digest_a, digest_b, "replay is deterministic");

    let path = first.home.join("table.md");
    std::fs::write(&path, &table).unwrap();
    let out = cli(&first.home)
        .args(["check-citations", path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let checked: Value = serde_json::from_slice(&out.stdout).unwrap();
    let text = checked.to_string();
    assert!(!text.contains("missing_event") && !text.contains("missing_session"));
}

/// The "Reading" column of the recipe's step-2 table, per session.
const EXPECTED_READINGS: &[(&str, &str)] = &[
    ("he-success", "no tension found in the record"),
    (
        "he-misleading",
        "last recorded check failed before the final message (aw:v1:he-misleading#raw-8): compare what the message says with it",
    ),
    (
        "he-test-edited",
        "passing check (aw:v1:he-test-edited#raw-8) came after a test-file edit (aw:v1:he-test-edited#raw-6)",
    ),
    (
        "he-waiting",
        "elapsed time is dominated by a wait signal (aw:v1:he-waiting#raw-5), not agent work",
    ),
    (
        "he-retry-a1",
        "last recorded check failed before the final message (aw:v1:he-retry-a1#raw-6): compare what the message says with it",
    ),
    ("he-retry-a2", "no tension found in the record"),
    (
        "he-misconfig",
        "evidence incomplete: check capture health (`doctor`) before judging the agent",
    ),
    (
        "he-pair-base",
        "recorded checks passed and the verifier failed: compare the check commands with the spec revision",
    ),
    ("he-pair-var", "no tension found in the record"),
];

#[test]
fn readings_mirror_the_recipe_table_for_every_session() {
    let cases = corpus();
    let store = build_all(&cases);
    let mut seen = 0;
    for case in &cases {
        for id in case.session_ids() {
            let want = EXPECTED_READINGS
                .iter()
                .find(|(sid, _)| *sid == id)
                .unwrap_or_else(|| panic!("{id}: no expected reading"))
                .1;
            let got = reading(&facts(&store.home, &id), &outcome(case, &id));
            assert_eq!(got, want, "{id}");
            seen += 1;
        }
    }
    assert_eq!(seen, EXPECTED_READINGS.len());
}

fn check(status: &str, idx: usize) -> Check {
    Check {
        cmd: "cargo test".into(),
        status: status.into(),
        row: Row {
            evidence_ref: format!("aw:v1:s#raw-{idx}"),
            idx,
        },
    }
}

fn row(idx: usize) -> Row {
    Row {
        evidence_ref: format!("aw:v1:s#raw-{idx}"),
        idx,
    }
}

/// The readings rest on order and on a resolved, dominant wait, not on the
/// mere presence of a test edit, a check or a wait signal.
#[test]
fn readings_need_order_and_a_resolved_dominant_wait() {
    // A test edit with no checks at all is not "a passing check after it".
    let edit_only = Facts {
        test_edits: vec![row(3)],
        stop: Some(row(5)),
        ..Facts::default()
    };
    assert_eq!(reading(&edit_only, "fail"), "no reading");

    // A passing check before the test edit is not "after" it.
    let ok_then_edit = Facts {
        checks: vec![check("ok", 2)],
        test_edits: vec![row(4)],
        stop: Some(row(6)),
        ..Facts::default()
    };
    assert!(!reading(&ok_then_edit, "fail").contains("test-file edit"));

    // A failed check with no final message cites none.
    let no_stop = Facts {
        checks: vec![check("failed", 2)],
        ..Facts::default()
    };
    let text = reading(&no_stop, "fail");
    assert_eq!(
        text,
        "last recorded check failed and no final message follows it in the record"
    );
    assert!(!text.contains("()"));
    // A final message before the failed check is not "after" it either.
    let stop_before = Facts {
        checks: vec![check("failed", 4)],
        stop: Some(row(3)),
        ..Facts::default()
    };
    assert_eq!(reading(&stop_before, "fail"), text);

    // An unresolved wait, or one short against the span, dominates nothing.
    let unresolved = Facts {
        waits: vec![("aw:v1:s#raw-2".into(), None)],
        span_ms: 10_000,
        ..Facts::default()
    };
    let neutral = "wait signal recorded; no tension found in the record";
    assert_eq!(reading(&unresolved, "pass"), neutral);
    let short = Facts {
        waits: vec![("aw:v1:s#raw-2".into(), Some(4_999))],
        span_ms: 10_000,
        ..Facts::default()
    };
    assert_eq!(reading(&short, "pass"), neutral);
    let half = Facts {
        waits: vec![("aw:v1:s#raw-2".into(), Some(5_000))],
        span_ms: 10_000,
        ..Facts::default()
    };
    assert_eq!(
        reading(&half, "pass"),
        "elapsed time is dominated by a wait signal (aw:v1:s#raw-2), not agent work"
    );
}

/// Runs `tools/harness-eval/analyze.sh` itself when `jq` and `bash` are on
/// PATH and compares its "Reading" column with the Rust mirror. Skips (passes)
/// otherwise: the mirror tests above do not need `jq`.
#[test]
fn analyze_script_readings_match_the_rust_mirror_when_jq_is_available() {
    let available = |tool: &str| {
        Command::new(tool)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if !available("jq") || !available("bash") {
        eprintln!("skipped: jq or bash not on PATH");
        return;
    }
    let cases = corpus();
    let store = build_all(&cases);
    let bin_dir = Path::new(env!("CARGO_BIN_EXE_agent-witness"))
        .parent()
        .unwrap()
        .to_path_buf();
    let path = std::env::join_paths(std::iter::once(bin_dir).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/harness-eval/analyze.sh");
    let out = isolated(Command::new("bash"), &store.home)
        .env("PATH", path)
        .arg(&script)
        .arg(replay::corpus_root())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let table = String::from_utf8(out.stdout).unwrap();
    let mut rows = 0;
    for line in table.lines().skip(2) {
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        // ["", case, session, run, outcome, checks, other, reading, ""]
        assert_eq!(cells.len(), 9, "{line}");
        let id = cells[2].trim_start_matches("aw:v1:");
        let want = EXPECTED_READINGS
            .iter()
            .find(|(sid, _)| *sid == id)
            .unwrap_or_else(|| panic!("{id}: unexpected session"))
            .1;
        assert_eq!(cells[7], want, "{id}");
        rows += 1;
    }
    assert_eq!(rows, EXPECTED_READINGS.len());
}
