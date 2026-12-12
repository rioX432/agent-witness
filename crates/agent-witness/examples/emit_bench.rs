//! Reproducible `emit` hook-latency and ingestion-throughput benchmark (#97).
//!
//! ```text
//! cargo build --release -p agent-witness
//! cargo run --release -p agent-witness --example emit_bench -- \
//!     [--bin target/release/agent-witness] [--emits N] [--ingests M] \
//!     [--response-bytes B]
//! ```
//!
//! Three measurements, all against a fresh temporary `HOME` (the real
//! `~/.agent-witness` is never touched):
//!
//! - `emit-fallback`: N sequential `agent-witness emit --agent claude-code`
//!   processes with no daemon running, each fed one hook payload on stdin, the
//!   way an agent runs the hook. Wall time per process, spawn included.
//! - `emit-daemon`: the same with `agent-witness watch` running, so each emit
//!   forwards over the unix socket and waits for the persistence ack.
//! - `ingest`: M payloads through `Receiver::ingest` in one process (no
//!   process spawn), reported as payloads per second.
//!
//! The payload mix is one `PreToolUse` / `PostToolUse` pair per step with a
//! B-byte tool response, all in one session, so the session grows as the run
//! proceeds; the last decile is reported separately to show growth effects.
//! Numbers are measurements of this workload on this machine, warm page cache,
//! not a general claim.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use agent_witness_core::{FixedClock, Receiver, SessionStore};
use serde_json::json;

const DEFAULT_EMITS: usize = 400;
const DEFAULT_INGESTS: usize = 20_000;
const DEFAULT_RESPONSE_BYTES: usize = 2_048;
const DEFAULT_BIN: &str = "target/release/agent-witness";
const SESSION: &str = "emit-bench";
const BASE_TS: i64 = 1_800_000_000_000;
/// How long to wait for `watch` to bind its socket before giving up.
const SOCKET_WAIT: Duration = Duration::from_secs(10);
const SOCKET_POLL: Duration = Duration::from_millis(20);
const PERCENT: f64 = 100.0;
/// Fraction of the run treated as the "late" tail (last decile).
const TAIL_DIVISOR: usize = 10;

struct Args {
    bin: PathBuf,
    emits: usize,
    ingests: usize,
    response_bytes: usize,
}

fn parse_args() -> Args {
    let mut args = Args {
        bin: PathBuf::from(DEFAULT_BIN),
        emits: DEFAULT_EMITS,
        ingests: DEFAULT_INGESTS,
        response_bytes: DEFAULT_RESPONSE_BYTES,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let value = it.next().unwrap_or_else(|| panic!("{flag} needs a value"));
        match flag.as_str() {
            "--bin" => args.bin = PathBuf::from(value),
            "--emits" => args.emits = value.parse().expect("--emits N"),
            "--ingests" => args.ingests = value.parse().expect("--ingests M"),
            "--response-bytes" => args.response_bytes = value.parse().expect("--response-bytes B"),
            other => panic!("unknown flag {other}"),
        }
    }
    args
}

/// The i-th payload of the workload: even = PreToolUse, odd = PostToolUse.
fn payload(i: usize, response: &str) -> String {
    let step = i / 2;
    let common = json!({
        "session_id": SESSION,
        "transcript_path": "/home/user/.claude/projects/bench/session.jsonl",
        "cwd": "/home/user/bench",
        "permission_mode": "default",
        "tool_name": "Bash",
        "tool_use_id": format!("toolu-{step:06}"),
        "tool_input": {"command": format!("echo step-{step}")},
    });
    let mut value = common;
    if i.is_multiple_of(2) {
        value["hook_event_name"] = json!("PreToolUse");
    } else {
        value["hook_event_name"] = json!("PostToolUse");
        value["tool_response"] = json!({"stdout": response, "stderr": "", "interrupted": false});
    }
    value.to_string()
}

fn percentile(sorted: &[Duration], pct: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    // Nearest-rank percentile.
    let rank = ((pct / PERCENT) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

fn print_latencies(label: &str, samples: &[Duration]) {
    let mut sorted = samples.to_vec();
    sorted.sort();
    let tail_start = samples.len() - samples.len() / TAIL_DIVISOR;
    let mut tail = samples[tail_start..].to_vec();
    tail.sort();
    println!(
        "{label:<14} n={:<5} p50={:>8.2?} p95={:>8.2?} max={:>8.2?} | last-decile p50={:>8.2?} p95={:>8.2?}",
        sorted.len(),
        percentile(&sorted, 50.0),
        percentile(&sorted, 95.0),
        sorted.last().copied().unwrap_or_default(),
        percentile(&tail, 50.0),
        percentile(&tail, 95.0),
    );
}

fn command(bin: &Path, home: &Path, runtime: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env("HOME", home).env("XDG_RUNTIME_DIR", runtime);
    cmd
}

fn run_emits(bin: &Path, home: &Path, runtime: &Path, n: usize, response: &str) -> Vec<Duration> {
    let mut samples = Vec::with_capacity(n);
    for i in 0..n {
        let body = payload(i, response);
        let start = Instant::now();
        let mut child = command(bin, home, runtime)
            .args(["emit", "--agent", "claude-code", "--no-transcript"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn emit (build with `cargo build --release` or pass --bin)");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(body.as_bytes())
            .expect("write payload");
        let status = child.wait().expect("wait emit");
        samples.push(start.elapsed());
        assert!(status.success(), "emit exited with {status}");
    }
    samples
}

fn start_daemon(bin: &Path, home: &Path, runtime: &Path) -> Child {
    let child = command(bin, home, runtime)
        .args(["watch", "--no-transcript"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn watch");
    let socket = runtime.join("agent-witness").join("witness.sock");
    let deadline = Instant::now() + SOCKET_WAIT;
    while !socket.exists() {
        assert!(Instant::now() < deadline, "watch did not bind {socket:?}");
        std::thread::sleep(SOCKET_POLL);
    }
    child
}

fn event_lines(home: &Path) -> usize {
    let path = home
        .join(".agent-witness")
        .join("sessions")
        .join(SESSION)
        .join("events.jsonl");
    std::fs::read_to_string(path)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

fn main() {
    let args = parse_args();
    let response = "x".repeat(args.response_bytes);
    println!(
        "emit_bench: emits={} ingests={} response_bytes={} bin={}",
        args.emits,
        args.ingests,
        args.response_bytes,
        args.bin.display()
    );

    // emit, no daemon: every process writes the store itself.
    let fallback_home = tempfile::TempDir::new().expect("tempdir");
    let fallback_runtime = tempfile::TempDir::new().expect("tempdir");
    let samples = run_emits(
        &args.bin,
        fallback_home.path(),
        fallback_runtime.path(),
        args.emits,
        &response,
    );
    print_latencies("emit-fallback", &samples);
    assert_eq!(event_lines(fallback_home.path()), args.emits);

    // emit, daemon running: forward + ack.
    let daemon_home = tempfile::TempDir::new().expect("tempdir");
    let daemon_runtime = tempfile::TempDir::new().expect("tempdir");
    let mut daemon = start_daemon(&args.bin, daemon_home.path(), daemon_runtime.path());
    let samples = run_emits(
        &args.bin,
        daemon_home.path(),
        daemon_runtime.path(),
        args.emits,
        &response,
    );
    let _ = daemon.kill();
    let _ = daemon.wait();
    print_latencies("emit-daemon", &samples);
    assert_eq!(event_lines(daemon_home.path()), args.emits);

    // In-process ingestion throughput (no spawn): one long-lived receiver.
    let ingest_home = tempfile::TempDir::new().expect("tempdir");
    let mut receiver = Receiver::new(SessionStore::new(ingest_home.path()));
    let payloads: Vec<String> = (0..args.ingests).map(|i| payload(i, &response)).collect();
    let start = Instant::now();
    for (i, body) in payloads.iter().enumerate() {
        receiver
            .ingest(body, &FixedClock(BASE_TS + i as i64))
            .expect("ingest");
    }
    let elapsed = start.elapsed();
    println!(
        "ingest         n={:<5} total={:>8.2?} throughput={:.0} payloads/s",
        args.ingests,
        elapsed,
        args.ingests as f64 / elapsed.as_secs_f64()
    );
}
