//! `check-citations` end to end (issue #79, ADR-0008): a fixture store, cited
//! markdown files, and the documented exit codes and statuses.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use agent_witness_core::{FixedClock, Receiver, SessionStore};
use serde_json::Value;

const SESSION: &str = "session-basic";
/// 2026-12-01T14:50:00Z, which is 23:50 on 2026-12-01 at +09:00.
const BASE_MS: i64 = 1_796_136_600_000;
/// Spacing between events: 7 events span 30 minutes, so the recorded
/// span crosses midnight at +09:00 (23:50 → 00:20).
const STEP_MS: i64 = 300_000;
/// A string planted in event content; no diagnostic may ever print it.
const SECRET: &str = "SECRET-TOKEN-do-not-print";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn sessions_root(home: &Path) -> PathBuf {
    home.join(".agent-witness/sessions")
}

fn events_path(home: &Path, session: &str) -> PathBuf {
    sessions_root(home).join(session).join("events.jsonl")
}

/// Ingest the sanitized `session-basic` hook fixture with deterministic times
/// (`raw-0` .. `raw-5`), and plant [`SECRET`] in one more prompt (`raw-6`,
/// at the last instant of the span, 00:20 at +09:00).
fn fixture_home() -> tempfile::TempDir {
    let home = tempfile::TempDir::new().unwrap();
    let mut receiver = Receiver::new(SessionStore::new(sessions_root(home.path())));
    let hooks =
        std::fs::read_to_string(repo_root().join("tests/fixtures/session-basic/hooks.jsonl"))
            .unwrap();
    let lines: Vec<&str> = hooks.lines().filter(|l| !l.trim().is_empty()).collect();
    for (i, line) in lines.iter().take(6).enumerate() {
        let ts = BASE_MS + STEP_MS * i64::try_from(i).unwrap();
        receiver.ingest(line, &FixedClock(ts)).unwrap();
    }
    let secret_prompt = format!(
        r#"{{"hook_event_name":"UserPromptSubmit","session_id":"{SESSION}","prompt":"{SECRET}"}}"#
    );
    receiver
        .ingest(&secret_prompt, &FixedClock(BASE_MS + STEP_MS * 6))
        .unwrap();
    home
}

fn run(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_agent-witness"))
        .env("HOME", home)
        .env_remove("XDG_RUNTIME_DIR")
        .args(args)
        .output()
        .unwrap()
}

fn write_md(home: &Path, name: &str, body: &str) -> String {
    let path = home.join(name);
    std::fs::write(&path, body).unwrap();
    path.to_string_lossy().into_owned()
}

/// Run `check-citations --json` and return (exit code, parsed JSON).
fn check_json(home: &Path, body: &str) -> (i32, Value) {
    let md = write_md(home, "report.md", body);
    let out = run(home, &["check-citations", &md, "--json"]);
    let json = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "invalid JSON ({e}): {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (out.status.code().unwrap(), json)
}

fn statuses(json: &Value) -> Vec<(String, String)> {
    json["citations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["citation"].as_str().unwrap().to_string(),
                c["status"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// Rewrite `events.jsonl` line by line.
fn edit_events(home: &Path, edit: impl Fn(Vec<String>) -> Vec<String>) {
    let path = events_path(home, SESSION);
    let lines: Vec<String> = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    std::fs::write(&path, edit(lines).join("\n") + "\n").unwrap();
}

#[test]
fn existing_citations_resolve_and_exit_zero() {
    let home = fixture_home();
    let body = format!(
        "# Weekly audit\n\n\
         Session aw:v1:{SESSION} ran one Write (`aw:v1:{SESSION}#raw-3`).\n\
         The turn is aw:v1:{SESSION}#raw-1..raw-4.\n\
         Window: aw:v1:{SESSION}@2026-12-01T23:50:00+09:00/2026-12-02T00:20:00+09:00.\n\
         My judgment: this looked routine.\n"
    );
    let (code, json) = check_json(home.path(), &body);
    assert_eq!(code, 0, "{json:#}");
    assert_eq!(json["summary"]["total"], 4);
    assert_eq!(json["summary"]["resolves"], 4);
    assert!(statuses(&json).iter().all(|(_, s)| s == "resolves"));
    let kinds: Vec<_> = json["citations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["kind"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(kinds, ["session", "event", "event_range", "time_range"]);
}

#[test]
fn fabricated_citations_exit_nonzero_and_name_the_offender() {
    let home = fixture_home();
    let md = write_md(
        home.path(),
        "fabricated.md",
        &format!(
            "Real: aw:v1:{SESSION}#raw-2\n\
             Three failed test runs in aw:v1:9f8c1e2a-0000-4000-8000-000000000000.\n\
             And aw:v1:{SESSION}#raw-999 shows it.\n"
        ),
    );
    let out = run(home.path(), &["check-citations", &md]);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains(
        "2:27     missing_session aw:v1:9f8c1e2a-0000-4000-8000-000000000000 (session_not_found)"
    ));
    assert!(text.contains(&format!(
        "3:5      missing_event   aw:v1:{SESSION}#raw-999 (ref_not_found)"
    )));
    assert!(text.contains("3 citation(s), 1 resolve, 2 do not resolve"));
    assert!(text.contains("Existence only"));
}

#[test]
fn every_report_evidence_ref_resolves() {
    let home = fixture_home();
    let out = run(home.path(), &["report", SESSION, "--json"]);
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let mut refs = vec![report["session_ref"].as_str().unwrap().to_string()];
    refs.extend(
        report["timeline"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row["evidence_ref"].as_str().map(str::to_owned)),
    );
    assert!(refs.len() > 3, "{refs:?}");
    let (code, json) = check_json(home.path(), &refs.join("\n"));
    assert_eq!(code, 0, "{json:#}");
    assert_eq!(json["summary"]["resolves"], refs.len());
}

#[test]
fn duplicate_refs_are_ambiguous() {
    let home = fixture_home();
    edit_events(home.path(), |mut lines| {
        let duplicate = lines[1].clone();
        lines.push(duplicate);
        lines
    });
    let (code, json) = check_json(
        home.path(),
        &format!(
            "aw:v1:{SESSION}#raw-1 and aw:v1:{SESSION}#raw-0..raw-1 and aw:v1:{SESSION}#raw-2"
        ),
    );
    assert_eq!(code, 1);
    let got = statuses(&json);
    assert_eq!(got[0].1, "ambiguous");
    assert_eq!(got[1].1, "ambiguous");
    assert_eq!(got[2].1, "resolves");
    assert_eq!(json["citations"][0]["reason"], "ref_on_multiple_lines");
}

#[test]
fn removed_events_are_missing_and_unreadable_lines_are_corrupt() {
    let home = fixture_home();
    edit_events(home.path(), |lines| {
        lines
            .into_iter()
            .filter(|l| !l.contains("\"raw_event_ref\":\"raw-2\""))
            .map(|l| {
                if l.contains("\"raw_event_ref\":\"raw-3\"") {
                    // A torn write: the line is no longer a parseable event.
                    l[..l.len() - 5].to_string()
                } else {
                    l
                }
            })
            .collect()
    });
    let (code, json) = check_json(
        home.path(),
        &format!(
            "aw:v1:{SESSION}#raw-2\naw:v1:{SESSION}#raw-3\naw:v1:{SESSION}#raw-1..raw-3\naw:v1:{SESSION}#raw-4"
        ),
    );
    assert_eq!(code, 1);
    let got: Vec<_> = statuses(&json).into_iter().map(|(_, s)| s).collect();
    assert_eq!(got, ["missing_event", "corrupt", "corrupt", "resolves"]);
    assert_eq!(json["citations"][0]["unreadable_lines"], 1);
    assert_eq!(json["citations"][1]["reason"], "ref_on_unreadable_line");
}

#[test]
fn malformed_citations_are_reported_with_reason_codes() {
    let home = fixture_home();
    let (code, json) = check_json(
        home.path(),
        &format!(
            "aw:v2:{SESSION}\n\
             aw:v1:{SESSION}#raw-4..raw-1\n\
             aw:v1:{SESSION}@2026-12-01T23:50:00/2026-12-02T00:20:00\n\
             aw:v1:{SESSION}#\n"
        ),
    );
    assert_eq!(code, 1);
    let reasons: Vec<_> = json["citations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            assert_eq!(c["status"], "malformed");
            c["reason"].as_str().unwrap().to_string()
        })
        .collect();
    assert_eq!(
        reasons,
        [
            "unsupported_version",
            "range_reversed",
            "invalid_timestamp",
            "invalid_ref"
        ]
    );
}

#[test]
fn uncited_prose_is_ignored() {
    let home = fixture_home();
    let (code, json) = check_json(
        home.path(),
        "Session 9f8c, 14:02-14:20, three failed test runs. jaw, aw: note, aw:vx.\n",
    );
    assert_eq!(code, 0);
    assert_eq!(json["summary"]["total"], 0);
}

#[test]
fn citations_in_japanese_prose_and_markdown_emphasis_are_checked() {
    let home = fixture_home();
    let (code, json) = check_json(
        home.path(),
        &format!(
            "_aw:v1:{SESSION}_ and **aw:v1:{SESSION}#raw-1**.\n\
             セッションaw:v1:fake-id を参照。__aw:v1:fake-2__\n"
        ),
    );
    assert_eq!(code, 1, "{json:#}");
    assert_eq!(
        statuses(&json),
        [
            (format!("aw:v1:{SESSION}"), "resolves".to_string()),
            (format!("aw:v1:{SESSION}#raw-1"), "resolves".to_string()),
            ("aw:v1:fake-id".to_string(), "missing_session".to_string()),
            ("aw:v1:fake-2".to_string(), "missing_session".to_string()),
        ]
    );
    assert_eq!(json["citations"][2]["column"], 6);
}

#[test]
fn a_citation_glued_to_a_word_is_malformed_not_dropped() {
    let home = fixture_home();
    let (code, json) = check_json(home.path(), &format!("IDaw:v1:{SESSION} was used"));
    assert_eq!(code, 1, "{json:#}");
    assert_eq!(json["citations"][0]["status"], "malformed");
    assert_eq!(json["citations"][0]["reason"], "no_word_boundary");
    assert_eq!(json["citations"][0]["column"], 3);
}

#[test]
fn a_cut_off_range_is_malformed_not_a_single_event() {
    let home = fixture_home();
    let (code, json) = check_json(
        home.path(),
        &format!("See aw:v1:{SESSION}#raw-1.. and aw:v1:{SESSION}#raw-1.\n"),
    );
    assert_eq!(code, 1, "{json:#}");
    assert_eq!(
        statuses(&json),
        [
            (format!("aw:v1:{SESSION}#raw-1.."), "malformed".to_string()),
            (format!("aw:v1:{SESSION}#raw-1"), "resolves".to_string()),
        ]
    );
    assert_eq!(json["citations"][0]["reason"], "invalid_ref");
}

#[test]
fn check_output_appended_in_a_fence_is_not_counted_again() {
    let home = fixture_home();
    let body = format!("# Audit\n\nReal aw:v1:{SESSION}#raw-2, fake aw:v1:nope.\n");
    let md = write_md(home.path(), "audit.md", &body);
    let first = run(home.path(), &["check-citations", &md]);
    assert_eq!(first.status.code(), Some(1));
    let output = String::from_utf8(first.stdout).unwrap();
    assert!(output.contains("aw:v1:nope"), "{output}");
    // The recipe's step 5: append the output, unedited, inside a fence.
    let finished = format!("{body}\n## Citation check\n\n```text\n{output}```\n");
    let (code, json) = check_json(home.path(), &finished);
    assert_eq!(code, 1);
    assert_eq!(json["summary"]["total"], 2, "{json:#}");
    assert_eq!(json["summary"]["resolves"], 1);
}

#[test]
fn time_range_straddling_midnight_resolves_in_its_stated_offset() {
    let home = fixture_home();
    let tokyo = "2026-12-01T23:55:00+09:00/2026-12-02T00:05:00+09:00";
    let utc_same_instants = "2026-12-01T14:55:00Z/2026-12-01T15:05:00Z";
    // The same wall-clock digits read as UTC are nine hours later: not recorded.
    let wrong_frame = "2026-12-01T23:55:00Z/2026-12-02T00:05:00Z";
    let (code, json) = check_json(
        home.path(),
        &format!(
            "aw:v1:{SESSION}@{tokyo}\naw:v1:{SESSION}@{utc_same_instants}\naw:v1:{SESSION}@{wrong_frame}\n"
        ),
    );
    assert_eq!(code, 1);
    let got: Vec<_> = statuses(&json).into_iter().map(|(_, s)| s).collect();
    assert_eq!(got, ["resolves", "resolves", "out_of_range"]);
    assert_eq!(json["citations"][2]["reason"], "outside_recorded_span");
}

#[test]
fn session_ids_match_exactly() {
    let home = fixture_home();
    let (code, json) = check_json(home.path(), "aw:v1:Session-Basic and aw:v1:session-b");
    assert_eq!(code, 1);
    assert!(statuses(&json).iter().all(|(_, s)| s == "missing_session"));
}

#[test]
fn diagnostics_never_print_event_content() {
    let home = fixture_home();
    edit_events(home.path(), |mut lines| {
        // A second, torn copy of the secret-bearing event: it is both
        // ambiguous and unreadable, and its text must still never surface.
        let torn = lines[6][..lines[6].len() - 3].to_string();
        lines.push(torn);
        lines
    });
    let body = format!(
        "aw:v1:{SESSION}#raw-7 aw:v1:{SESSION}#raw-6 aw:v1:{SESSION}#raw-99 \
         aw:v1:{SESSION}@2026-12-01T23:50:00+09:00/2026-12-02T00:20:00+09:00 aw:v1:nope aw:v9:x"
    );
    let md = write_md(home.path(), "secret.md", &body);
    for args in [
        vec!["check-citations", &md],
        vec!["check-citations", &md, "--json"],
    ] {
        let out = run(home.path(), &args);
        assert_eq!(out.status.code(), Some(1));
        let all = [out.stdout, out.stderr].concat();
        let text = String::from_utf8_lossy(&all);
        assert!(text.contains("ambiguous"), "{text}");
        assert!(!text.contains(SECRET), "event content leaked: {text}");
        assert!(
            !text.contains("UserPromptSubmit"),
            "event content leaked: {text}"
        );
    }
}

#[test]
fn usage_and_io_errors_exit_two() {
    let home = fixture_home();
    let missing = home.path().join("absent.md");
    let out = run(home.path(), &["check-citations", missing.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot read"));
    assert_eq!(
        run(home.path(), &["check-citations"]).status.code(),
        Some(2)
    );
}

#[test]
fn checking_writes_nothing_to_the_store() {
    let home = fixture_home();
    let before = std::fs::read(events_path(home.path(), SESSION)).unwrap();
    let listing = |root: &Path| {
        let mut names: Vec<_> = std::fs::read_dir(root.join(SESSION))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let files_before = listing(&sessions_root(home.path()));
    let (_, _) = check_json(home.path(), &format!("aw:v1:{SESSION}#raw-1 aw:v1:other"));
    assert_eq!(
        std::fs::read(events_path(home.path(), SESSION)).unwrap(),
        before
    );
    assert_eq!(listing(&sessions_root(home.path())), files_before);
    assert!(!sessions_root(home.path()).join("other").exists());
}
