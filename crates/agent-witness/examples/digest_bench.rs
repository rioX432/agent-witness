//! Reproducible `digest` benchmark on a synthetic store (issue #87).
//!
//! ```text
//! cargo run --release -p agent-witness --example digest_bench -- \
//!     [--sessions N] [--turns T] [--response-bytes B] [--runs R] [--dir PATH]
//! ```
//!
//! Generates N sessions through the real hook pipeline (`Receiver::ingest`, so
//! both `events.jsonl` and `raw.jsonl` are written as in a real store). Each
//! session has T turns of `UserPromptSubmit` + `PreToolUse`/`PostToolUse` for a
//! Read and a Bash call, with a B-byte tool response, then `Stop`. It then times:
//!
//! - `full-read`: the pre-#87 path (`collect_session_inputs` + `build_digest`);
//! - `sidecar-rebuild`: first sidecar-aware run on a store with no sidecars
//!   (full read + writing every `summary.json`);
//! - `sidecar-warm`: sidecar-aware runs once every sidecar is fresh;
//! - `incremental`: one session gets a new turn, then a sidecar-aware run.
//!
//! The generated store is kept in the page cache by the generation itself, so
//! every number is a warm-cache number; the OS cache is not dropped. Results are
//! measurements of this workload on this machine, not a general claim.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use agent_witness::digest::{
    build_digest, build_digest_from_sessions, collect_session_inputs, WindowMode,
};
use agent_witness::summary::collect_digest_sessions;
use agent_witness_core::{FixedClock, Receiver, SessionStore};
use serde_json::json;

/// Default number of synthetic sessions.
const DEFAULT_SESSIONS: usize = 1_000;
/// Default turns per session.
const DEFAULT_TURNS: usize = 40;
/// Default bytes of tool-response text per tool call.
const DEFAULT_RESPONSE_BYTES: usize = 2_048;
/// Default timed repetitions per sidecar/full-read measurement.
const DEFAULT_RUNS: usize = 5;
/// Base timestamp for generated events (fixed so runs are reproducible).
const BASE_TS: i64 = 1_800_000_000_000;
/// Window `now` for the digest (after every generated event).
const NOW_MS: i64 = BASE_TS + 10_000_000_000;
/// Distinct synthetic project directories sessions are spread over.
const PROJECTS: usize = 12;
/// Every Nth turn runs a test command, so test-activity metrics are exercised.
const TEST_TURN_EVERY: usize = 7;

struct Args {
    sessions: usize,
    turns: usize,
    response_bytes: usize,
    runs: usize,
    dir: Option<PathBuf>,
}

fn parse_args() -> Args {
    let mut args = Args {
        sessions: DEFAULT_SESSIONS,
        turns: DEFAULT_TURNS,
        response_bytes: DEFAULT_RESPONSE_BYTES,
        runs: DEFAULT_RUNS,
        dir: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let value = it.next().unwrap_or_default();
        match flag.as_str() {
            "--sessions" => args.sessions = value.parse().unwrap_or(args.sessions),
            "--turns" => args.turns = value.parse().unwrap_or(args.turns),
            "--response-bytes" => {
                args.response_bytes = value.parse().unwrap_or(args.response_bytes)
            }
            "--runs" => args.runs = value.parse().unwrap_or(args.runs),
            "--dir" => args.dir = Some(PathBuf::from(value)),
            other => eprintln!("ignoring unknown flag {other}"),
        }
    }
    args
}

fn turn_payloads(session: &str, cwd: &str, turn: usize, response: &str) -> Vec<String> {
    let file = format!("{cwd}/src/module_{turn}.rs");
    let command = if turn.is_multiple_of(TEST_TURN_EVERY) {
        "cargo test --workspace".to_string()
    } else {
        format!("grep -rn item_{turn} src")
    };
    [
        json!({"session_id": session, "cwd": cwd, "hook_event_name": "UserPromptSubmit",
               "prompt": format!("turn {turn}: please update the module")}),
        json!({"session_id": session, "cwd": cwd, "hook_event_name": "PreToolUse",
               "tool_name": "Read", "tool_use_id": format!("r{turn}"),
               "tool_input": {"file_path": file}}),
        json!({"session_id": session, "cwd": cwd, "hook_event_name": "PostToolUse",
               "tool_name": "Read", "tool_use_id": format!("r{turn}"),
               "tool_input": {"file_path": file}, "tool_response": {"content": response}}),
        json!({"session_id": session, "cwd": cwd, "hook_event_name": "PreToolUse",
               "tool_name": "Bash", "tool_use_id": format!("b{turn}"),
               "tool_input": {"command": command}}),
        json!({"session_id": session, "cwd": cwd, "hook_event_name": "PostToolUse",
               "tool_name": "Bash", "tool_use_id": format!("b{turn}"),
               "tool_input": {"command": command},
               "tool_response": {"stdout": response, "stderr": "", "exit_code": 0}}),
        json!({"session_id": session, "cwd": cwd, "hook_event_name": "Stop"}),
    ]
    .iter()
    .map(|v| v.to_string())
    .collect()
}

fn generate(root: &Path, args: &Args) {
    let mut receiver = Receiver::new(SessionStore::new(root));
    let response = "x".repeat(args.response_bytes);
    for s in 0..args.sessions {
        let session = format!("bench-{s:05}");
        let cwd = format!("/work/project-{}", s % PROJECTS);
        let ts = BASE_TS + i64::try_from(s).unwrap_or(0) * 60_000;
        let clock = FixedClock(ts);
        for turn in 0..args.turns {
            for payload in turn_payloads(&session, &cwd, turn, &response) {
                receiver.ingest(&payload, &clock).expect("ingest");
            }
        }
    }
}

fn dir_bytes(path: &Path) -> u64 {
    let mut total = 0;
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            total += if p.is_dir() {
                dir_bytes(&p)
            } else {
                entry.metadata().map(|m| m.len()).unwrap_or(0)
            };
        }
    }
    total
}

fn time<F: FnMut()>(mut f: F) -> Duration {
    let start = Instant::now();
    f();
    start.elapsed()
}

fn summarize(label: &str, mut samples: Vec<Duration>) {
    samples.sort();
    let pick = |q: f64| {
        let idx = ((samples.len() as f64 - 1.0) * q).round() as usize;
        samples[idx].as_secs_f64() * 1_000.0
    };
    println!(
        "{label:<16} n={} min={:.1}ms p50={:.1}ms p95={:.1}ms max={:.1}ms",
        samples.len(),
        pick(0.0),
        pick(0.5),
        pick(0.95),
        pick(1.0)
    );
}

fn main() {
    let args = parse_args();
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let root = args
        .dir
        .clone()
        .unwrap_or_else(|| tmp.path().join("sessions"));
    let store = SessionStore::new(&root);

    let gen = time(|| generate(&root, &args));
    println!(
        "store: sessions={} turns={} response_bytes={} size={:.1}MiB generated_in={:.1}s",
        args.sessions,
        args.turns,
        args.response_bytes,
        dir_bytes(&root) as f64 / (1024.0 * 1024.0),
        gen.as_secs_f64()
    );

    let mut expected = None;
    let full: Vec<Duration> = (0..args.runs)
        .map(|_| {
            time(|| {
                let inputs = collect_session_inputs(&store).expect("collect");
                expected = Some(build_digest(&inputs, NOW_MS, None, WindowMode::All));
            })
        })
        .collect();
    summarize("full-read", full);

    let rebuild = time(|| {
        let (sessions, stats) = collect_digest_sessions(&store, true).expect("collect");
        let report = build_digest_from_sessions(&sessions, NOW_MS, None, WindowMode::All);
        assert_eq!(Some(&report), expected.as_ref(), "rebuild digest differs");
        assert_eq!(stats.written, args.sessions);
    });
    summarize("sidecar-rebuild", vec![rebuild]);

    let warm: Vec<Duration> = (0..args.runs)
        .map(|_| {
            time(|| {
                let (sessions, stats) = collect_digest_sessions(&store, true).expect("collect");
                let report = build_digest_from_sessions(&sessions, NOW_MS, None, WindowMode::All);
                assert_eq!(Some(&report), expected.as_ref(), "warm digest differs");
                assert_eq!(stats.fresh, args.sessions);
            })
        })
        .collect();
    summarize("sidecar-warm", warm);

    let mut receiver = Receiver::new(store.clone());
    let response = "x".repeat(args.response_bytes);
    for payload in turn_payloads("bench-00000", "/work/project-0", args.turns, &response) {
        receiver
            .ingest(&payload, &FixedClock(NOW_MS - 1))
            .expect("ingest");
    }
    let incremental = time(|| {
        let (_, stats) = collect_digest_sessions(&store, true).expect("collect");
        assert_eq!(stats.stale, 1);
        assert_eq!(stats.fresh, args.sessions - 1);
    });
    summarize("incremental", vec![incremental]);
}
