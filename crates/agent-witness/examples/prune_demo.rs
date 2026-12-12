//! Disk usage before and after `prune` on a synthetic store (issue #98).
//!
//! ```text
//! cargo run --release -p agent-witness --example prune_demo -- \
//!     [--sessions N] [--turns T] [--response-bytes B] [--old-every K]
//! ```
//!
//! Generates N sessions through the real hook pipeline (`Receiver::ingest`) in
//! a temporary directory. Every K-th session is recorded at an old timestamp,
//! the rest recently. It then plans and confirms a 30-day prune and prints the
//! store size before and after. All data is synthetic; the numbers describe this
//! workload on this machine only. The real `~/.agent-witness` is never touched.

use std::time::Instant;

use agent_witness::prune::{self, format_bytes, PruneOptions};
use agent_witness_core::{FixedClock, Receiver, SessionStore};

const DEFAULT_SESSIONS: usize = 1_000;
const DEFAULT_TURNS: usize = 40;
const DEFAULT_RESPONSE_BYTES: usize = 2_048;
const DEFAULT_OLD_EVERY: usize = 4;
/// Old sessions' event time.
const OLD_TS: i64 = 1_700_000_000_000;
/// "Now" for the prune: far after every generated file's real mtime.
const NOW_MS: i64 = 4_000_000_000_000;
const DAY_MS: i64 = 86_400_000;
const OLDER_THAN_DAYS: i64 = 30;
const WINDOW_MS: i64 = 600_000;

fn arg(name: &str, default: usize) -> usize {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn main() -> anyhow::Result<()> {
    let sessions = arg("--sessions", DEFAULT_SESSIONS);
    let turns = arg("--turns", DEFAULT_TURNS);
    let response_bytes = arg("--response-bytes", DEFAULT_RESPONSE_BYTES);
    let old_every = arg("--old-every", DEFAULT_OLD_EVERY).max(1);

    let tmp = tempfile::TempDir::new()?;
    let store = SessionStore::new(tmp.path().join("sessions"));
    let mut rx = Receiver::new(store.clone());
    let filler = "x".repeat(response_bytes);
    let started = Instant::now();
    for n in 0..sessions {
        let id = format!("synthetic-{n:05}");
        let ts = if n % old_every == 0 {
            OLD_TS
        } else {
            NOW_MS - DAY_MS
        };
        let clock = FixedClock(ts);
        for turn in 0..turns {
            rx.ingest(&format!(r#"{{"hook_event_name":"PreToolUse","session_id":"{id}","cwd":"/synthetic","tool_name":"Bash","tool_use_id":"t{turn}","tool_input":{{"command":"echo {turn}"}}}}"#), &clock)?;
            rx.ingest(&format!(r#"{{"hook_event_name":"PostToolUse","session_id":"{id}","tool_name":"Bash","tool_use_id":"t{turn}","tool_response":{{"stdout":"{filler}"}}}}"#), &clock)?;
        }
        rx.ingest(
            &format!(r#"{{"hook_event_name":"Stop","session_id":"{id}"}}"#),
            &clock,
        )?;
    }
    println!(
        "generated {sessions} sessions x {turns} turns ({response_bytes} B responses) in {:.2?}",
        started.elapsed()
    );

    let trash = prune::trash_dir(tmp.path());
    let opts = PruneOptions {
        older_than_ms: Some(OLDER_THAN_DAYS * DAY_MS),
        now_ms: NOW_MS,
        window_ms: WINDOW_MS,
    };
    let planned = Instant::now();
    let plan = prune::plan(&store, &trash, &opts)?;
    let plan_time = planned.elapsed();
    let before = plan.total_bytes.total();
    let executed = Instant::now();
    let outcome = prune::execute(&store, &trash, &plan, &opts);
    let exec_time = executed.elapsed();
    let after = prune::plan(&store, &trash, &opts)?.total_bytes.total();

    println!(
        "before: {} ({before} B) in {} sessions",
        format_bytes(before),
        plan.total_sessions
    );
    println!(
        "dry-run plan: {} sessions selected, {} ({} B), took {plan_time:.2?}",
        plan.selected.len(),
        format_bytes(plan.selected_bytes()),
        plan.selected_bytes()
    );
    println!(
        "after --yes: {} ({after} B); deleted {} sessions, reclaimed {} B, took {exec_time:.2?}; failures {}",
        format_bytes(after),
        outcome.deleted.len(),
        outcome.deleted_bytes,
        outcome.failures.len()
    );
    Ok(())
}
