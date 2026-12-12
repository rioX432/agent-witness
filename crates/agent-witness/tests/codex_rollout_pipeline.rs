//! Codex rollout secondary adapter (issue #86), end to end over the synthetic
//! `codex-rollout-*` fixtures: hook events stay canonical and unchanged, rollout
//! exit codes appear beside the hook status as `observed`, usage lands in
//! `usage.json`, and no prose from the rollout ever reaches the store.

use std::path::{Path, PathBuf};

use agent_witness::emit;
use agent_witness::report::{
    build_report_with_rollout, JsonExporter, MarkdownExporter, SessionExporter,
};
use agent_witness::timeline::{build_timeline, ToolStatus};
use agent_witness::transcript::AdapterOptions;
use agent_witness_core::{
    AgentBasis, AgentIdentity, AgentName, Attribution, CaptureProfile, SessionStore,
    UsageSourceStatus,
};
use serde_json::Value;

const STRUCTURED: &str = "codex-rollout-structured";
const TEXT_ONLY: &str = "codex-rollout-text-only";
const FIXED_TS: i64 = 1_700_000_000_000;
/// Every prose string in the rollout fixtures carries this marker.
const PROSE_SENTINEL: &str = "SENTINEL";
const ROLLOUT_ON: AdapterOptions = AdapterOptions {
    transcript: true,
    codex_rollout: true,
};

fn codex() -> AgentIdentity {
    AgentIdentity {
        name: AgentName::Codex,
        basis: AgentBasis::Configured,
    }
}

fn fixture_dir(scenario: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(scenario)
}

/// Copy the fixture rollout into `tmp` and return the hook lines rewritten to
/// point `transcript_path` at that copy (the fixture path is a placeholder).
fn staged_hooks(scenario: &str, tmp: &Path) -> Vec<String> {
    let rollout = tmp.join(format!("{scenario}.jsonl"));
    std::fs::copy(fixture_dir(scenario).join("rollout.jsonl"), &rollout).unwrap();
    std::fs::read_to_string(fixture_dir(scenario).join("hooks.jsonl"))
        .unwrap()
        .lines()
        .map(|line| {
            let mut value: Value = serde_json::from_str(line).unwrap();
            value["transcript_path"] = Value::String(rollout.to_string_lossy().into_owned());
            serde_json::to_string(&value).unwrap()
        })
        .collect()
}

async fn emit_all(sessions_root: &Path, lines: &[String], options: AdapterOptions) {
    let socket = sessions_root.join("absent.sock");
    for line in lines {
        let outcome = emit::run_emit_with_options(
            &socket,
            sessions_root,
            line.clone(),
            options,
            Some(codex()),
        )
        .await
        .unwrap();
        assert_eq!(outcome, emit::EmitOutcome::Fallback);
    }
}

/// Concatenated bytes of every file the store holds for `session`.
fn all_store_text(store_root: &Path, session: &str) -> String {
    let mut text = String::new();
    for entry in std::fs::read_dir(store_root.join(session)).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            text.push_str(&String::from_utf8_lossy(&std::fs::read(&path).unwrap()));
        }
    }
    text
}

fn assert_hooks_unchanged(store: &SessionStore, session: &str, lines: &[String]) {
    let raw = store.read_raw(session).unwrap();
    assert_eq!(raw.records.len(), lines.len());
    for (record, line) in raw.records.iter().zip(lines) {
        assert_eq!(&record.raw, line);
    }
    let read = store.read(session).unwrap();
    assert_eq!(read.events.len(), lines.len());
    assert!(read
        .events
        .iter()
        .all(|e| e.attribution == Attribution::Direct));
    let statuses: Vec<_> = build_timeline(&read.events)
        .iter()
        .filter_map(|entry| entry.tool_status)
        .collect();
    assert!(statuses.iter().all(|s| *s == ToolStatus::Completed));
}

#[tokio::test]
async fn structured_rollout_exit_codes_show_beside_hook_status_as_observed() {
    // Arrange
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().join("sessions");
    let lines = staged_hooks(STRUCTURED, tmp.path());

    // Act
    emit_all(&root, &lines, ROLLOUT_ON).await;

    // Assert: hook record untouched, every hook status still `completed`.
    let store = SessionStore::new(&root);
    assert_hooks_unchanged(&store, STRUCTURED, &lines);

    let evidence = store.read_codex_rollout(STRUCTURED).unwrap().unwrap();
    assert_eq!(evidence.attribution, Attribution::Observed);
    assert_eq!(evidence.cli_versions, ["0.177.3"]);
    assert_eq!(evidence.history_modes, ["paginated"]);
    assert_eq!(evidence.models, ["synthetic-codex-model"]);
    assert_eq!(evidence.outcomes.len(), 4);
    assert_eq!(evidence.interrupts.len(), 1);
    assert_eq!(evidence.interrupts[0].reason, "interrupted");
    assert_eq!(evidence.stats.total_lines, 15);
    assert_eq!(evidence.stats.skipped_unrecognized, 1);
    assert_eq!(evidence.stats.malformed, 0);

    let read = store.read(STRUCTURED).unwrap();
    let report = build_report_with_rollout(STRUCTURED, &read, Some(FIXED_TS), Some(&evidence));
    let json: Value = serde_json::from_str(&JsonExporter.export(&report).unwrap()).unwrap();
    let commands = json["commands"].as_array().unwrap();
    assert!(commands.iter().all(|c| c["status"] == "completed"));
    let exits: Vec<_> = commands
        .iter()
        .map(|c| c["observed"]["exit_code"].as_i64())
        .collect();
    assert_eq!(exits, [Some(0), Some(1), None]);
    assert!(commands
        .iter()
        .all(|c| c["observed"]["attribution"] == "observed"));
    assert_eq!(json["codex_rollout"]["outcomes_matched"], 3);
    assert_eq!(
        json["codex_rollout"]["interrupts"][0]["reason"],
        "interrupted"
    );

    let markdown = MarkdownExporter.export(&report).unwrap();
    assert!(markdown.contains("completed (exit 0, observed from rollout)"));
    assert!(markdown.contains("completed (exit 1, observed from rollout)"));
    assert!(markdown.contains("`cargo fmt --check` — completed (exit unknown)"));
    assert!(markdown.contains("## Codex rollout evidence (observed)"));
    // The claim panel shows the same observed exit beside its hook status.
    let claim = &json["claim_vs_reality"]["test_commands"];
    assert_eq!(claim[1]["status"], "completed");
    assert_eq!(claim[1]["observed"]["exit_code"], 1);
    assert!(markdown.contains("test, completed (exit 1, observed from rollout)"));
}

#[tokio::test]
async fn structured_rollout_usage_is_deduped_and_labelled_openai_semantics() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().join("sessions");
    let lines = staged_hooks(STRUCTURED, tmp.path());

    emit_all(&root, &lines, ROLLOUT_ON).await;

    let usage = SessionStore::new(&root)
        .read_usage(STRUCTURED)
        .unwrap()
        .unwrap();
    assert_eq!(usage.source, "codex_rollout");
    assert_eq!(usage.source_status, UsageSourceStatus::Ok);
    assert_eq!(usage.token_semantics.as_deref(), Some("openai_responses"));
    assert_eq!(usage.cli_version.as_deref(), Some("0.177.3"));
    assert_eq!(usage.messages_counted, 2);
    assert_eq!(usage.duplicate_usage_lines_deduped, 1);
    let model = &usage.per_model[0];
    assert_eq!(model.model, "synthetic-codex-model");
    assert_eq!(model.input_tokens, 2700);
    assert_eq!(model.output_tokens, 500);
    assert_eq!(model.cached_input_tokens, Some(1900));
    assert_eq!(model.reasoning_output_tokens, Some(170));
    // OpenAI counters are never mapped onto Anthropic cache fields.
    assert_eq!(model.cache_read_input_tokens, 0);
    assert_eq!(model.cache_creation_input_tokens, 0);
}

#[tokio::test]
async fn text_only_rollout_keeps_exit_unknown_and_usage_unattributed() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().join("sessions");
    let lines = staged_hooks(TEXT_ONLY, tmp.path());

    emit_all(&root, &lines, ROLLOUT_ON).await;

    let store = SessionStore::new(&root);
    assert_hooks_unchanged(&store, TEXT_ONLY, &lines);
    let evidence = store.read_codex_rollout(TEXT_ONLY).unwrap().unwrap();
    assert_eq!(evidence.cli_versions, ["0.107.0"]);
    assert!(evidence.outcomes.is_empty());
    assert_eq!(evidence.unstructured_outputs, 2);

    let read = store.read(TEXT_ONLY).unwrap();
    let report = build_report_with_rollout(TEXT_ONLY, &read, Some(FIXED_TS), Some(&evidence));
    let json: Value = serde_json::from_str(&JsonExporter.export(&report).unwrap()).unwrap();
    for command in json["commands"].as_array().unwrap() {
        assert_eq!(command["status"], "completed");
        assert!(command.get("observed").is_none());
    }
    let markdown = MarkdownExporter.export(&report).unwrap();
    assert!(!markdown.contains("observed from rollout)"));
    assert!(markdown.contains("`cargo test --test missing_target` — completed (exit unknown)"));

    let usage = store.read_usage(TEXT_ONLY).unwrap().unwrap();
    assert_eq!(usage.source_status, UsageSourceStatus::NoUsageParsed);
    assert!(usage.per_model.is_empty());
    assert_eq!(usage.thread_total.map(|t| t.input_tokens), Some(900));
}

#[tokio::test]
async fn no_rollout_prose_reaches_any_store_file() {
    for scenario in [STRUCTURED, TEXT_ONLY] {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("sessions");
        let lines = staged_hooks(scenario, tmp.path());
        let rollout = std::fs::read_to_string(fixture_dir(scenario).join("rollout.jsonl")).unwrap();
        assert!(
            rollout.contains(PROSE_SENTINEL),
            "{scenario}: fixture lost its sentinels"
        );

        emit_all(&root, &lines, ROLLOUT_ON).await;

        let stored = all_store_text(&root, scenario);
        assert!(
            stored.contains("codex_rollout_v1"),
            "{scenario}: adapter did not run"
        );
        assert!(
            !stored.contains(PROSE_SENTINEL),
            "{scenario}: rollout prose leaked"
        );
    }
}

#[tokio::test]
async fn adapter_is_off_by_default() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().join("sessions");
    let lines = staged_hooks(STRUCTURED, tmp.path());

    emit_all(&root, &lines, AdapterOptions::transcript_only(true)).await;

    let store = SessionStore::new(&root);
    assert!(store.read_codex_rollout(STRUCTURED).unwrap().is_none());
    assert!(!all_store_text(&root, STRUCTURED).contains(PROSE_SENTINEL));
}

#[tokio::test]
async fn no_transcript_master_switch_disables_the_rollout_adapter() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().join("sessions");
    let lines = staged_hooks(STRUCTURED, tmp.path());
    let options = AdapterOptions {
        transcript: false,
        codex_rollout: true,
    };

    emit_all(&root, &lines, options).await;

    assert!(SessionStore::new(&root)
        .read_codex_rollout(STRUCTURED)
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn minimal_capture_profile_keeps_the_rollout_adapter_off() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().join("sessions");
    let socket = root.join("absent.sock");
    let lines = staged_hooks(STRUCTURED, tmp.path());

    for line in &lines {
        let outcome = emit::run_emit_bytes_with_options(
            &socket,
            &root,
            line.clone().into_bytes(),
            ROLLOUT_ON,
            Some(codex()),
            CaptureProfile::Minimal,
        )
        .await
        .unwrap();
        assert_eq!(outcome, emit::EmitOutcome::Fallback);
    }

    let store = SessionStore::new(&root);
    assert!(store.read_codex_rollout(STRUCTURED).unwrap().is_none());
    assert!(!all_store_text(&root, STRUCTURED).contains(PROSE_SENTINEL));
}

/// Rough cost of a full read vs. a cursor-based incremental read. Ignored by
/// default (timing, not correctness); run with
/// `cargo test --release -p agent-witness --test codex_rollout_pipeline -- --ignored --nocapture`.
#[test]
#[ignore = "timing measurement, run manually"]
fn measure_full_vs_incremental_read() {
    use agent_witness::codex_rollout::{ingest_rollout, ReadMode};
    use std::io::Write;
    use std::time::Instant;

    const TURNS: usize = 20_000;
    const APPENDED_TURNS: usize = 10;
    let turn = |i: usize| {
        format!(
            concat!(
                r#"{{"timestamp":"2026-12-11T10:00:00.000Z","type":"event_msg","payload":{{"type":"agent_message","message":"{pad}"}}}}"#,
                "\n",
                r#"{{"timestamp":"2026-12-11T10:00:00.000Z","type":"event_msg","payload":{{"type":"item_completed","thread_id":"t","turn_id":"turn","item":{{"type":"CommandExecution","id":"call_{i:016}","status":"completed","exit_code":0,"aggregated_output":"{pad}"}}}}}}"#,
                "\n",
                r#"{{"timestamp":"2026-12-11T10:00:00.000Z","type":"token_usage_record","payload":{{"response_id":"resp-{i}","model":"m","usage":{{"input_tokens":10,"output_tokens":5}}}}}}"#,
                "\n"
            ),
            i = i,
            pad = "x".repeat(400)
        )
    };
    let tmp = tempfile::TempDir::new().unwrap();
    let store = SessionStore::new(tmp.path().join("sessions"));
    let path = tmp.path().join("rollout.jsonl");
    let mut file = std::fs::File::create(&path).unwrap();
    for i in 0..TURNS {
        file.write_all(turn(i).as_bytes()).unwrap();
    }
    file.flush().unwrap();
    let size = std::fs::metadata(&path).unwrap().len();
    let path_str = path.to_string_lossy().into_owned();

    let started = Instant::now();
    let full = ingest_rollout(&store, "m", &path_str).unwrap();
    let full_elapsed = started.elapsed();
    assert_eq!(full.mode, ReadMode::Full);

    for i in TURNS..TURNS + APPENDED_TURNS {
        file.write_all(turn(i).as_bytes()).unwrap();
    }
    file.flush().unwrap();
    let started = Instant::now();
    let incremental = ingest_rollout(&store, "m", &path_str).unwrap();
    let incremental_elapsed = started.elapsed();
    assert_eq!(incremental.mode, ReadMode::Incremental);
    assert_eq!(incremental.evidence.outcomes.len(), TURNS + APPENDED_TURNS);

    println!(
        "rollout {size} bytes / {} lines: full read {full_elapsed:?} ({} bytes parsed); \
         incremental read of {} new lines {incremental_elapsed:?} ({} bytes parsed)",
        full.lines_parsed, full.bytes_parsed, incremental.lines_parsed, incremental.bytes_parsed
    );
}
