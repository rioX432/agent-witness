//! Compatibility matrix (#97) over the synthetic `compat-*` fixtures.
//!
//! The fixtures are hand-written from the Claude Code and Codex hooks
//! references (see each `provenance.json`); none is a capture. The matrix pins
//! three distinctions the recorder must never blur:
//!
//! - a missing result (`no-result`) versus a reported failure (`failed`);
//! - a direct end-of-turn or end-of-session signal versus an inferred state
//!   (window expiry, `stale_wait`);
//! - an unknown hook (recorded as an `error` event) versus an ignored event
//!   (recorded, with no state change).

use std::path::Path;

use agent_witness::ls::{collect_rows, LsRow};
use agent_witness::timeline::{build_timeline, ToolStatus};
use agent_witness_core::{
    ActivityState, AgentIdentity, AgentName, Attribution, EventKind, FixedClock, Receiver,
    SessionStore, DEFAULT_LIVE_WINDOW_MS, DEFAULT_STALE_WAIT_MS,
};

const BASE_TS: i64 = 1_700_000_000_000;
const TS_STEP: i64 = 1_000;

struct Scenario {
    _tmp: tempfile::TempDir,
    store: SessionStore,
    name: &'static str,
    last_ts: i64,
}

fn load(name: &'static str) -> Scenario {
    let agent = if name.starts_with("compat-claude-") {
        AgentName::ClaudeCode
    } else {
        AgentName::Codex
    };
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
        .join("hooks.jsonl");
    let tmp = tempfile::TempDir::new().unwrap();
    let store = SessionStore::new(tmp.path());
    let mut receiver = Receiver::new(SessionStore::new(tmp.path()));
    let mut last_ts = BASE_TS;
    for (i, line) in std::fs::read_to_string(path).unwrap().lines().enumerate() {
        last_ts = BASE_TS + i as i64 * TS_STEP;
        receiver
            .ingest_with_agent(
                line,
                &FixedClock(last_ts),
                Some(AgentIdentity::configured(agent)),
            )
            .unwrap();
    }
    Scenario {
        _tmp: tmp,
        store,
        name,
        last_ts,
    }
}

impl Scenario {
    fn row_at(&self, now: i64) -> LsRow {
        let mut rows = collect_rows(&self.store, now, DEFAULT_LIVE_WINDOW_MS).unwrap();
        assert_eq!(rows.len(), 1);
        rows.remove(0)
    }

    fn just_after(&self) -> LsRow {
        self.row_at(self.last_ts + TS_STEP)
    }

    fn statuses(&self) -> Vec<ToolStatus> {
        let events = self.store.read(self.name).unwrap().events;
        build_timeline(&events)
            .into_iter()
            .filter_map(|entry| entry.tool_status)
            .collect()
    }

    fn kinds(&self) -> Vec<EventKind> {
        self.store
            .read(self.name)
            .unwrap()
            .events
            .into_iter()
            .map(|e| e.kind)
            .collect()
    }
}

// --- missing result versus failure -------------------------------------------

#[test]
fn reported_results_and_failures_keep_their_own_status() {
    for (name, expected) in [
        ("compat-claude-success", ToolStatus::Ok),
        ("compat-claude-nonzero-exit", ToolStatus::Failed),
        ("compat-claude-interrupt", ToolStatus::Interrupted),
        // Codex reports completion only: never `ok`, never `failed`.
        ("compat-codex-success", ToolStatus::Completed),
        ("compat-codex-nonzero-exit", ToolStatus::Completed),
    ] {
        let s = load(name);
        assert_eq!(s.statuses(), vec![expected], "{name}");
        assert_eq!(s.just_after().recording_gaps.tool_calls_without_result, 0);
    }
}

#[test]
fn a_call_without_a_result_is_no_result_and_counted_never_failed() {
    for name in [
        "compat-claude-abrupt-death",
        "compat-claude-permission-wait",
        "compat-claude-permission-deny",
        "compat-codex-abrupt-death",
        "compat-codex-interrupt",
    ] {
        let s = load(name);
        assert_eq!(s.statuses(), vec![ToolStatus::NoResult], "{name}");
        let gaps = s.just_after().recording_gaps;
        assert_eq!(gaps.tool_calls_without_result, 1, "{name}");
        assert_eq!(gaps.error_events, 0, "{name}");
    }
}

// --- direct versus inferred state --------------------------------------------

#[test]
fn direct_end_signals_make_the_session_idle_without_waiting_for_the_window() {
    for name in [
        "compat-claude-success",
        "compat-claude-graceful-stop",
        "compat-claude-permission-deny",
        "compat-claude-resume",
        "compat-codex-success",
        "compat-codex-graceful-stop",
        "compat-codex-interrupt",
        "compat-codex-resume",
    ] {
        let row = load(name).just_after();
        assert_eq!(row.activity.state, ActivityState::Idle, "{name}");
        assert!(!row.live, "{name}");
        assert!(row.activity.stale_wait.is_none(), "{name}");
    }
}

#[test]
fn silence_after_activity_is_running_then_inferred_idle_never_ended() {
    for name in [
        "compat-claude-abrupt-death",
        "compat-claude-interrupt",
        "compat-codex-abrupt-death",
    ] {
        let s = load(name);
        let soon = s.just_after();
        assert_eq!(soon.activity.state, ActivityState::Running, "{name}");
        assert!(soon.live, "{name}");

        let later = s.row_at(s.last_ts + DEFAULT_LIVE_WINDOW_MS + TS_STEP);
        assert_eq!(later.activity.state, ActivityState::Idle, "{name}");
        assert_eq!(later.activity.attribution, Attribution::Inferred);
        assert!(!later.live, "{name}");
        // The idle time is window-derived, not an observed end.
        assert_eq!(
            later.activity.since_ms,
            Some(s.last_ts + DEFAULT_LIVE_WINDOW_MS),
            "{name}"
        );
        assert!(!s.kinds().contains(&EventKind::SessionEnd), "{name}");
        assert_eq!(later.recording_gaps.unresolved_wait_at_end, None);
    }
}

#[test]
fn an_unanswered_wait_stays_waiting_and_turns_stale_only_as_a_label() {
    for name in [
        "compat-claude-permission-wait",
        "compat-codex-permission-wait",
    ] {
        let s = load(name);
        let soon = s.just_after();
        assert_eq!(
            soon.activity.state,
            ActivityState::WaitingPermission,
            "{name}"
        );
        assert!(soon.live);
        assert!(soon.activity.stale_wait.is_none());

        let later = s.row_at(s.last_ts + DEFAULT_STALE_WAIT_MS + TS_STEP);
        assert_eq!(
            later.activity.state,
            ActivityState::WaitingPermission,
            "{name}"
        );
        assert!(later.live, "a silent wait is never reported as ended");
        let stale = later.activity.stale_wait.expect("stale_wait label");
        assert_eq!(stale.attribution, Attribution::Inferred);
        assert_eq!(later.activity.display_label(), "stale_wait:permission");
        assert_eq!(
            later.recording_gaps.unresolved_wait_at_end,
            Some(ActivityState::WaitingPermission),
            "{name}"
        );
    }
}

#[test]
fn a_resumed_session_continues_after_session_end() {
    for name in ["compat-claude-resume", "compat-codex-resume"] {
        let s = load(name);
        let kinds = s.kinds();
        let end = kinds
            .iter()
            .position(|k| *k == EventKind::SessionEnd)
            .unwrap();
        assert!(kinds[end + 1..].contains(&EventKind::ToolCall), "{name}");
        assert_eq!(s.statuses().len(), 1, "{name}");
    }
}

// --- unknown hook versus ignored event ---------------------------------------

#[test]
fn an_unknown_hook_is_an_error_event_and_an_ignored_notification_changes_nothing() {
    let s = load("compat-claude-unknown-hook");
    assert_eq!(
        s.kinds(),
        vec![
            EventKind::SessionStart,
            EventKind::Error,
            EventKind::Notification,
            EventKind::Stop,
        ]
    );
    // Before the final Stop, the unrelated notification has not made the
    // session wait.
    let events = s.store.read(s.name).unwrap().events;
    let before_stop = agent_witness_core::liveness::activity_inputs(&events[..3]);
    assert_eq!(before_stop.state, ActivityState::Running);
    let gaps = s.just_after().recording_gaps;
    assert_eq!(gaps.error_events, 1, "the unknown hook stays visible");
    // The unmapped name is classified from the raw record.
    let raw = s.store.read_raw(s.name).unwrap();
    let unmapped: Vec<_> = raw
        .records
        .iter()
        .map(|r| agent_witness_core::classify_raw(&r.raw))
        .filter(|c| matches!(c, agent_witness_core::RawInputClass::Unmapped(_)))
        .collect();
    assert_eq!(
        unmapped,
        vec![agent_witness_core::RawInputClass::Unmapped(
            "PreCompact".into()
        )]
    );
}
