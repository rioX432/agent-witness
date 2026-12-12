//! `agent-witness ls`: a plain-stdout listing of recorded sessions.
//!
//! Non-TUI on purpose (the issue's 実装方針): a simple aligned table is the
//! right shape for piping and for quick scanning. The `CORRUPT` column is the
//! honesty surface here — corrupted/unparseable lines are counted and shown,
//! never hidden (ADR-0002).

use crate::report::agent_label;
use agent_witness_core::{
    session_agent, session_gaps, summarize, Activity, ActivityState, AgentIdentity, RecordingGaps,
    SessionStore,
};
use anyhow::Result;

use crate::timefmt::{format_duration_ms, format_utc};

/// A single session's summary row.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LsRow {
    pub agent: Option<AgentIdentity>,
    /// Session id (directory name).
    pub session_id: String,
    /// Whether the session is inferred active (running or waiting).
    pub live: bool,
    pub activity: Activity,
    /// Start time (session `created_ts`, or the first event's time as a fallback).
    pub started_ms: Option<i64>,
    /// Total parsed events.
    pub events: usize,
    /// Number of tool invocations.
    pub tools: usize,
    /// Wall span from first to last event, if at least one event exists.
    pub duration_ms: Option<i64>,
    /// Corrupted/unparseable lines skipped while reading (honesty surface).
    pub corrupt: usize,
    /// What the record says is missing or doubtful (#97). Always present in
    /// JSON; an empty value means none of the listed gaps was found, not that
    /// capture was complete.
    pub recording_gaps: RecordingGaps,
}

/// Column headers, in display order.
const HEADERS: [&str; 9] = [
    "SESSION",
    "AGENT",
    "STATE (inferred)",
    "STATE AGE",
    "STARTED",
    "EVENTS",
    "TOOLS",
    "DURATION",
    "CORRUPT",
];
/// Number of table columns.
const COLS: usize = 9;
/// Gap between columns.
const COL_GAP: &str = "  ";
/// Placeholder for an absent value.
const ABSENT: &str = "-";

/// Gather a summary row for every recorded session, most-recent-first.
///
/// `now_ms` and `window_ms` are injected so the `live` verdict stays a pure
/// function of recorded data and the recency window (determinism; issue #19).
/// Rows are ordered by start time descending so the freshest session is on top;
/// a stable id tie-break keeps the order deterministic (issue #72).
pub fn collect_rows(store: &SessionStore, now_ms: i64, window_ms: i64) -> Result<Vec<LsRow>> {
    let mut rows = Vec::new();
    for id in store.list_sessions()? {
        let read = store.read(&id)?;
        let created_ts = store.read_meta(&id).ok().map(|m| m.created_ts);
        // One canonical judgement path: the same summary top/pick/selector use,
        // so `ls` can never disagree with them on what "live" means.
        let summary = summarize(&id, created_ts, &read.events);
        let duration_ms = match (summary.first_event_ts, summary.last_event_ts) {
            (Some(first), Some(last)) => Some(last - first),
            _ => None,
        };
        rows.push(LsRow {
            agent: session_agent(&read.events),
            session_id: id,
            live: summary.is_live_within(now_ms, window_ms),
            activity: summary.activity_within(now_ms, window_ms),
            started_ms: summary.started_ms(),
            events: summary.event_count,
            tools: summary.tool_calls,
            duration_ms,
            corrupt: read.skipped_lines,
            recording_gaps: session_gaps(&read.events),
        });
    }
    // Most-recent-first (by start), so the freshest session tops the list; a
    // stable id tie-break keeps it deterministic. Sessions with no known start
    // sort last (issue #72).
    rows.sort_by(|a, b| {
        b.started_ms
            .cmp(&a.started_ms)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    Ok(rows)
}

/// Keep only the live sessions (`ls --live`).
pub fn only_live(rows: Vec<LsRow>) -> Vec<LsRow> {
    rows.into_iter().filter(|r| r.live).collect()
}

/// Render the `ls --live` view. Unlike [`render_table`], the empty state is
/// honest about *why* nothing printed: with recorded-but-idle sessions the
/// "run `agent-witness init`" hint would be false (ADR-0002).
pub fn render_live_table(live_rows: &[LsRow], total_sessions: usize) -> String {
    if live_rows.is_empty() && total_sessions > 0 {
        return format!(
            "No live sessions right now ({total_sessions} recorded). `agent-witness ls` lists them all.\n"
        );
    }
    render_table(live_rows)
}

/// Render rows as an aligned, deterministic text table.
pub fn render_table(rows: &[LsRow]) -> String {
    if rows.is_empty() {
        return "No sessions recorded yet. Run `agent-witness init`, then start a session.\n"
            .to_string();
    }

    // Materialize each cell as a string, then size columns to the widest cell.
    let cells: Vec<[String; COLS]> = rows
        .iter()
        .map(|r| {
            [
                r.session_id.clone(),
                agent_label(&r.agent),
                r.activity.display_label(),
                r.activity
                    .age_ms
                    .map(format_duration_ms)
                    .unwrap_or_else(|| ABSENT.into()),
                r.started_ms
                    .map(format_utc)
                    .unwrap_or_else(|| ABSENT.into()),
                r.events.to_string(),
                r.tools.to_string(),
                r.duration_ms
                    .map(format_duration_ms)
                    .unwrap_or_else(|| ABSENT.into()),
                r.corrupt.to_string(),
            ]
        })
        .collect();

    let mut widths = HEADERS.map(str::len);
    for row in &cells {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }

    let mut out = String::new();
    push_row(&mut out, &HEADERS.map(String::from), &widths);
    for row in &cells {
        push_row(&mut out, row, &widths);
    }
    push_gap_footer(&mut out, rows);
    out
}

/// Disclose recording gaps and stale waits below the table (#97); printed only
/// when a listed session has one, so a clean table stays unchanged.
fn push_gap_footer(out: &mut String, rows: &[LsRow]) {
    let with_gaps = rows.iter().filter(|r| !r.recording_gaps.is_empty()).count();
    let stale = rows
        .iter()
        .filter(|r| r.activity.stale_wait.is_some())
        .count();
    if stale > 0 {
        out.push_str(&format!(
            "\n{stale} session(s) show stale_wait (inferred): a wait signal and no event since for \
             over {}. Not reported as ended; the process state is unknown.\n",
            format_duration_ms(agent_witness_core::DEFAULT_STALE_WAIT_MS)
        ));
    }
    if with_gaps > 0 {
        out.push_str(&format!(
            "\n{with_gaps} session(s) have recording gaps (tool calls without a result, input \
             errors, possible duplicates or unresolved waits). \
             `agent-witness ls --json` lists them; `agent-witness doctor` checks capture health.\n"
        ));
    }
}

/// Render the default `ls` view. Unless `show_all`, sessions with no tool
/// activity (a lone `SessionStart`, or a started-then-idle stub — nothing to
/// audit) are hidden and a footer discloses how many. Honesty (ADR-0002): data
/// is never dropped silently, and `--all` always shows everything (issue #73).
pub fn render_default(rows: &[LsRow], show_all: bool) -> String {
    if show_all {
        return render_table(rows);
    }
    let active: Vec<LsRow> = rows
        .iter()
        .filter(|r| {
            r.tools > 0
                || matches!(
                    r.activity.state,
                    ActivityState::WaitingPermission | ActivityState::WaitingInput
                )
        })
        .cloned()
        .collect();
    let hidden = rows.len() - active.len();

    if active.is_empty() {
        // "Nothing recorded" and "everything empty" are different states; only the
        // former should suggest `init`.
        if rows.is_empty() {
            return render_table(rows);
        }
        return format!(
            "No sessions with tool activity ({hidden} recorded with none). \
             Run `agent-witness ls --all` to show them.\n"
        );
    }

    let mut out = render_table(&active);
    if hidden > 0 {
        out.push_str(&format!(
            "\n{hidden} session(s) with no tool activity hidden — \
             run `agent-witness ls --all` to show.\n"
        ));
    }
    out
}

/// Append one padded, gap-separated row (trailing whitespace trimmed).
fn push_row(out: &mut String, cells: &[String; COLS], widths: &[usize; COLS]) {
    let line: Vec<String> = cells
        .iter()
        .zip(widths.iter())
        .map(|(cell, width)| format!("{cell:<width$}"))
        .collect();
    out.push_str(line.join(COL_GAP).trim_end());
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_witness_core::{
        AgentEvent, Attribution, EventKind, Source, CONFIDENCE_CERTAIN, DEFAULT_LIVE_WINDOW_MS,
    };
    use serde_json::json;
    use tempfile::TempDir;

    const NOW: i64 = 1_700_000_100_000;
    const CREATED: i64 = 1_700_000_000_000;

    fn row(id: &str, live: bool) -> LsRow {
        LsRow {
            agent: Some(agent_witness_core::AgentIdentity::configured(
                agent_witness_core::AgentName::ClaudeCode,
            )),
            session_id: id.into(),
            live,
            activity: Activity {
                state: if live {
                    ActivityState::Running
                } else {
                    ActivityState::Idle
                },
                since_ms: Some(CREATED),
                age_ms: Some(NOW - CREATED),
                attribution: agent_witness_core::Attribution::Inferred,
                stale_wait: None,
            },
            started_ms: Some(CREATED),
            events: 3,
            tools: 1,
            duration_ms: Some(142),
            corrupt: 0,
            recording_gaps: RecordingGaps::default(),
        }
    }

    fn event(ts: i64, kind: EventKind) -> AgentEvent {
        AgentEvent::new(
            ts,
            "s",
            Source::Hooks,
            kind,
            Attribution::Direct,
            CONFIDENCE_CERTAIN,
            json!({ "tool_name": "Read" }),
        )
    }

    #[test]
    fn waiting_without_tool_activity_is_visible_with_age_and_inference() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let mut writer = store.open("waiting", CREATED).unwrap();
        writer
            .append(&event(NOW - 1_000, EventKind::PermissionRequest))
            .unwrap();
        drop(writer);
        let rows = collect_rows(&store, NOW, DEFAULT_LIVE_WINDOW_MS).unwrap();
        assert_eq!(rows[0].activity.state, ActivityState::WaitingPermission);
        assert_eq!(rows[0].activity.age_ms, Some(1_000));
        assert!(rows[0].live);
        let text = render_default(&rows, false);
        assert!(text.contains("waiting:permission"));
        assert!(text.contains("inferred"));
        let json = serde_json::to_value(&rows).unwrap();
        assert_eq!(json[0]["activity"]["state"], "waiting:permission");
        assert_eq!(json[0]["activity"]["since_ms"], NOW - 1_000);
        assert_eq!(json[0]["activity"]["age_ms"], 1_000);
        assert_eq!(json[0]["activity"]["attribution"], "inferred");
        assert_eq!(only_live(rows).len(), 1);
    }

    #[test]
    fn empty_rows_render_a_friendly_hint() {
        let table = render_table(&[]);
        assert!(table.contains("No sessions recorded yet"));
    }

    #[test]
    fn table_has_state_column_with_live_and_idle() {
        let rows = vec![row("sess-a", true), row("sess-b", false)];
        let table = render_table(&rows);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines.len(), 3); // header + 2 rows
        assert!(lines[0].starts_with("SESSION"));
        assert!(lines[0].contains("STATE"));
        assert!(lines[0].contains("CORRUPT"));
        assert!(lines[1].contains("sess-a"));
        assert!(lines[1].contains("running"));
        assert!(lines[1].contains("2023-11-14 22:13:20Z"));
        assert!(lines[2].contains("sess-b"));
        assert!(lines[2].contains("idle"));
        // Corrupt count is still the last column.
        assert!(lines[2].trim_end().ends_with('0'));
    }

    #[test]
    fn live_view_empty_state_is_honest_about_recorded_sessions() {
        // 3 recorded, none live: must NOT claim nothing was ever recorded.
        let out = render_live_table(&[], 3);
        assert!(out.contains("No live sessions right now (3 recorded)"));
        assert!(!out.contains("agent-witness init"));
        // Truly nothing recorded: the init hint is correct.
        let out = render_live_table(&[], 0);
        assert!(out.contains("No sessions recorded yet"));
    }

    #[test]
    fn live_view_renders_rows_like_the_plain_table() {
        let rows = vec![row("live-1", true)];
        assert_eq!(render_live_table(&rows, 5), render_table(&rows));
    }

    #[test]
    fn only_live_keeps_running_sessions() {
        let rows = vec![
            row("live-1", true),
            row("idle-1", false),
            row("live-2", true),
        ];
        let live = only_live(rows);
        assert_eq!(live.len(), 2);
        assert!(live.iter().all(|r| r.live));
    }

    #[test]
    fn collect_rows_marks_live_and_stopped_sessions() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());

        // Live: started, recent, no stop.
        let mut w = store.open("live-sess", CREATED).unwrap();
        w.append(&event(NOW - 1_000, EventKind::SessionStart))
            .unwrap();
        w.append(&event(NOW - 500, EventKind::ToolCall)).unwrap();
        drop(w);

        // Stopped: started, recent, but has a Stop.
        let mut w = store.open("stopped-sess", CREATED).unwrap();
        w.append(&event(NOW - 1_000, EventKind::SessionStart))
            .unwrap();
        w.append(&event(NOW - 500, EventKind::Stop)).unwrap();
        drop(w);

        // Stale: started, no stop, but last activity is beyond the window.
        let mut w = store.open("stale-sess", CREATED).unwrap();
        w.append(&event(
            NOW - DEFAULT_LIVE_WINDOW_MS - 10,
            EventKind::SessionStart,
        ))
        .unwrap();
        drop(w);

        let rows = collect_rows(&store, NOW, DEFAULT_LIVE_WINDOW_MS).unwrap();
        let live_of = |id: &str| rows.iter().find(|r| r.session_id == id).unwrap().live;
        assert!(live_of("live-sess"));
        assert!(!live_of("stopped-sess"));
        assert!(!live_of("stale-sess"));

        assert_eq!(only_live(rows).len(), 1);
    }

    #[test]
    fn collect_rows_orders_most_recent_first_then_by_id() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        // Opened out of order; `created_ts` sets the start. Two share a start to
        // exercise the id tie-break.
        for (id, created) in [
            ("bbb", CREATED + 2_000),
            ("aaa", CREATED + 1_000),
            ("ccc", CREATED + 3_000),
            ("dup2", CREATED + 5_000),
            ("dup1", CREATED + 5_000),
        ] {
            let mut w = store.open(id, created).unwrap();
            w.append(&event(created, EventKind::SessionStart)).unwrap();
            drop(w);
        }

        let rows = collect_rows(&store, NOW, DEFAULT_LIVE_WINDOW_MS).unwrap();
        let ids: Vec<&str> = rows.iter().map(|r| r.session_id.as_str()).collect();
        // Newest start first; equal starts break by id ascending.
        assert_eq!(ids, vec!["dup1", "dup2", "ccc", "bbb", "aaa"]);
    }

    #[test]
    fn stale_wait_and_recording_gaps_are_labelled_in_table_and_json() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let wait_ts = NOW - agent_witness_core::DEFAULT_STALE_WAIT_MS - 1;
        let mut w = store.open("stale", wait_ts).unwrap();
        // A tool call with no result, then a permission wait and silence.
        w.append(&event(wait_ts - 1, EventKind::ToolCall)).unwrap();
        w.append(&event(wait_ts, EventKind::PermissionRequest))
            .unwrap();
        drop(w);

        let rows = collect_rows(&store, NOW, DEFAULT_LIVE_WINDOW_MS).unwrap();
        // Silence never ends the session: still waiting and live, labelled stale.
        assert_eq!(rows[0].activity.state, ActivityState::WaitingPermission);
        assert!(rows[0].live);
        assert!(rows[0].activity.stale_wait.is_some());
        let gaps = &rows[0].recording_gaps;
        assert_eq!(gaps.tool_calls_without_result, 1);
        assert_eq!(
            gaps.unresolved_wait_at_end,
            Some(ActivityState::WaitingPermission)
        );

        let text = render_table(&rows);
        assert!(text.contains("stale_wait:permission"));
        assert!(text.contains("stale_wait (inferred)"));
        assert!(text.contains("Not reported as ended"));
        assert!(text.contains("1 session(s) have recording gaps"));
        let json = serde_json::to_value(&rows).unwrap();
        assert_eq!(json[0]["activity"]["state"], "waiting:permission");
        assert_eq!(json[0]["activity"]["stale_wait"]["attribution"], "inferred");
        assert_eq!(json[0]["recording_gaps"]["tool_calls_without_result"], 1);
        assert_eq!(
            json[0]["recording_gaps"]["unresolved_wait_at_end"],
            "waiting:permission"
        );
        // A clean table carries no footer.
        assert!(!render_table(&[row("clean", false)]).contains("recording gaps"));
    }

    /// A row with no tool activity (the empty-stub shape hidden by default).
    fn empty_row(id: &str) -> LsRow {
        LsRow {
            tools: 0,
            events: 1,
            ..row(id, false)
        }
    }

    #[test]
    fn render_default_hides_empty_sessions_and_discloses_count() {
        let rows = vec![
            row("active-a", false),
            empty_row("empty-a"),
            empty_row("empty-b"),
        ];
        let out = render_default(&rows, false);
        assert!(out.contains("active-a"));
        assert!(!out.contains("empty-a"));
        assert!(!out.contains("empty-b"));
        // The hidden count is disclosed, never silent.
        assert!(out.contains("2 session(s) with no tool activity hidden"));
        assert!(out.contains("--all"));
    }

    #[test]
    fn render_default_all_shows_every_session_without_footer() {
        let rows = vec![row("active-a", false), empty_row("empty-a")];
        let out = render_default(&rows, true);
        assert!(out.contains("active-a"));
        assert!(out.contains("empty-a"));
        assert!(!out.contains("hidden"));
    }

    #[test]
    fn render_default_all_empty_states_it_without_the_init_hint() {
        let rows = vec![empty_row("empty-a"), empty_row("empty-b")];
        let out = render_default(&rows, false);
        assert!(out.contains("No sessions with tool activity"));
        assert!(out.contains("2 recorded with none"));
        // There ARE sessions, so the `init` hint would be false (ADR-0002).
        assert!(!out.contains("agent-witness init"));
    }
    #[test]
    fn table_shows_configured_inferred_and_unknown_agents() {
        let mut codex = row("codex", false);
        codex.agent = Some(AgentIdentity {
            name: agent_witness_core::AgentName::Codex,
            basis: agent_witness_core::AgentBasis::Inferred,
        });
        let mut unknown = row("old", false);
        unknown.agent = None;
        let output = render_table(&[row("claude", false), codex, unknown]);
        assert!(output.contains("AGENT"));
        assert!(output.contains("claude-code"));
        assert!(output.contains("codex (inferred)"));
        assert!(output.contains("unknown"));
    }
}
