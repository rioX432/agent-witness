//! `agent-witness prune`: store accounting and deliberate deletion (issue #98).
//!
//! There is no automatic retention. `prune` always prints what the store holds;
//! with `--older-than` it selects sessions whose last activity is older than
//! the cutoff, and only `--yes` deletes them. Without `--yes` it is a dry run
//! that changes nothing.
//!
//! - **Last activity** is the latest of the session's last event time, its
//!   recorded start, and the modification time of its source logs
//!   (`events.jsonl`, `raw.jsonl`, `meta.json`). Taking the latest errs toward
//!   keeping a session. Derived sidecars do not count, so a `digest` run does
//!   not make an old session look recent.
//! - **Active sessions are never deleted.** A session the liveness rule infers
//!   as running or waiting is listed as protected instead. Liveness is checked
//!   again immediately before each deletion.
//! - A session is removed with everything in its directory (raw and normalized
//!   logs, `meta.json`, `usage.json`, `summary.json`, crash-left temp files) by
//!   renaming it into a trash directory outside the store and then deleting it,
//!   so an interrupted prune leaves the store readable; leftovers are listed and
//!   purged by the next `prune --yes`.

use std::path::{Path, PathBuf};

use agent_witness_core::retention::{self, SessionBytes, TrashEntry};
use agent_witness_core::{summarize, SessionStore};
use anyhow::Result;
use serde::Serialize;

use crate::timefmt::format_utc;

/// Trash directory name under the app home (outside the sessions root).
pub const TRASH_DIR: &str = "prune-trash";
/// Bytes per KiB, for human-readable sizes.
const KIB: f64 = 1024.0;
/// Binary unit suffixes after bytes.
const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];

/// Where the prune trash lives for a given app home.
pub fn trash_dir(app_home: &Path) -> PathBuf {
    app_home.join(TRASH_DIR)
}

/// Selection inputs, resolved at the edge (no wall-clock in here).
#[derive(Debug, Clone, Copy)]
pub struct PruneOptions {
    /// Select sessions whose last activity is older than this many ms.
    pub older_than_ms: Option<i64>,
    /// Current time, Unix epoch ms.
    pub now_ms: i64,
    /// Liveness recency window, ms.
    pub window_ms: i64,
}

/// One session's accounting row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionRow {
    /// Session id.
    pub session_id: String,
    /// Latest activity time (see module docs), Unix epoch ms.
    pub last_activity_ms: Option<i64>,
    /// Inferred activity state label.
    pub state: &'static str,
    /// Bytes on disk.
    pub bytes: SessionBytes,
}

/// What `prune` found and would do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrunePlan {
    /// Sessions root examined.
    pub sessions_root: PathBuf,
    /// Trash directory used for crash-safe removal.
    pub trash_dir: PathBuf,
    /// Number of sessions in the store.
    pub total_sessions: usize,
    /// Bytes of every session, by role.
    pub total_bytes: SessionBytes,
    /// Cutoff: sessions last active before this time are selected.
    pub cutoff_ms: Option<i64>,
    /// Sessions that would be deleted.
    pub selected: Vec<SessionRow>,
    /// Sessions past the cutoff that are kept because they look active.
    pub protected_active: Vec<SessionRow>,
    /// Leftovers of an interrupted earlier prune.
    pub trash: Vec<TrashEntry>,
}

impl PrunePlan {
    /// Bytes the selected sessions occupy.
    pub fn selected_bytes(&self) -> u64 {
        self.selected.iter().map(|r| r.bytes.total()).sum()
    }

    /// Bytes held by trash leftovers.
    pub fn trash_bytes(&self) -> u64 {
        self.trash.iter().map(|t| t.bytes).sum()
    }
}

/// What a confirmed prune did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PruneOutcome {
    /// Sessions deleted.
    pub deleted: Vec<String>,
    /// Bytes reclaimed by deleted sessions.
    pub deleted_bytes: u64,
    /// Sessions skipped at deletion time because they became active or recent.
    pub skipped_now_active: Vec<String>,
    /// Sessions whose deletion failed, with the error.
    pub failures: Vec<(String, String)>,
    /// Trash leftovers purged.
    pub trash_purged: usize,
    /// Bytes reclaimed from trash leftovers.
    pub trash_bytes: u64,
}

/// Classification of one session against the options.
enum Verdict {
    Keep,
    Protected(SessionRow),
    Selected(SessionRow),
}

fn classify(store: &SessionStore, id: &str, opts: &PruneOptions) -> Result<(SessionRow, Verdict)> {
    let read = store.read(id)?;
    let created_ts = store.read_meta(id).ok().map(|m| m.created_ts);
    let summary = summarize(id, created_ts, &read.events);
    let activity = summary.activity_within(opts.now_ms, opts.window_ms);
    let active = activity.state.is_active() || summary.is_live_within(opts.now_ms, opts.window_ms);
    let last_activity_ms = [
        summary.last_event_ts,
        created_ts,
        retention::source_mtime_ms(store, id)?,
    ]
    .into_iter()
    .flatten()
    .max();
    let row = SessionRow {
        session_id: id.to_string(),
        last_activity_ms,
        state: activity.state.label(),
        bytes: retention::session_bytes(store, id)?,
    };
    let cutoff = opts
        .older_than_ms
        .map(|age| opts.now_ms.saturating_sub(age));
    // A session with no known activity time is never selected: unknown age is
    // not old age.
    let old = matches!((cutoff, last_activity_ms), (Some(c), Some(last)) if last < c);
    let verdict = match (old, active) {
        (false, _) => Verdict::Keep,
        (true, true) => Verdict::Protected(row.clone()),
        (true, false) => Verdict::Selected(row.clone()),
    };
    Ok((row, verdict))
}

/// Account for the store and select sessions. Reads only.
pub fn plan(store: &SessionStore, trash_dir: &Path, opts: &PruneOptions) -> Result<PrunePlan> {
    let ids = store.list_sessions()?;
    let mut total_bytes = SessionBytes::default();
    let mut selected = Vec::new();
    let mut protected_active = Vec::new();
    for id in &ids {
        let (row, verdict) = classify(store, id, opts)?;
        total_bytes.add(row.bytes);
        match verdict {
            Verdict::Keep => {}
            Verdict::Protected(row) => protected_active.push(row),
            Verdict::Selected(row) => selected.push(row),
        }
    }
    Ok(PrunePlan {
        sessions_root: store.sessions_root().to_path_buf(),
        trash_dir: trash_dir.to_path_buf(),
        total_sessions: ids.len(),
        total_bytes,
        cutoff_ms: opts
            .older_than_ms
            .map(|age| opts.now_ms.saturating_sub(age)),
        selected,
        protected_active,
        trash: retention::trash_entries(trash_dir)?,
    })
}

/// Delete the plan's selected sessions and purge trash leftovers. Each session
/// is re-classified first; one that became active or recent is skipped.
pub fn execute(
    store: &SessionStore,
    trash_dir: &Path,
    plan: &PrunePlan,
    opts: &PruneOptions,
) -> PruneOutcome {
    let mut outcome = PruneOutcome::default();
    for row in &plan.selected {
        match classify(store, &row.session_id, opts) {
            Ok((_, Verdict::Selected(_))) => {}
            Ok(_) => {
                outcome.skipped_now_active.push(row.session_id.clone());
                continue;
            }
            Err(e) => {
                outcome
                    .failures
                    .push((row.session_id.clone(), format!("{e:#}")));
                continue;
            }
        }
        match retention::remove_session(store, &row.session_id, trash_dir) {
            Ok(bytes) => {
                outcome.deleted.push(row.session_id.clone());
                outcome.deleted_bytes = outcome.deleted_bytes.saturating_add(bytes);
            }
            Err(e) => outcome
                .failures
                .push((row.session_id.clone(), e.to_string())),
        }
    }
    match retention::purge_trash(trash_dir) {
        Ok((count, bytes)) => {
            outcome.trash_purged = count;
            outcome.trash_bytes = bytes;
        }
        Err(e) => outcome
            .failures
            .push((trash_dir.display().to_string(), e.to_string())),
    }
    outcome
}

/// Human-readable binary size (`512 B`, `1.5 MiB`).
pub fn format_bytes(bytes: u64) -> String {
    // Precision loss above 2^53 bytes is irrelevant for a display string.
    #[allow(clippy::cast_precision_loss)]
    let mut value = bytes as f64;
    if value < KIB {
        return format!("{bytes} B");
    }
    let mut unit = UNITS[0];
    for candidate in UNITS {
        value /= KIB;
        unit = candidate;
        if value < KIB {
            break;
        }
    }
    format!("{value:.1} {unit}")
}

fn bytes_line(label: &str, b: &SessionBytes) -> String {
    format!(
        "{label}: {} (raw {}, events {}, meta + sidecars {})",
        format_bytes(b.total()),
        format_bytes(b.raw),
        format_bytes(b.events),
        format_bytes(b.sidecars)
    )
}

fn row_line(row: &SessionRow) -> String {
    let last = row
        .last_activity_ms
        .map_or_else(|| "-".to_string(), format_utc);
    format!(
        "  {}  last activity {}  {}  {}",
        row.session_id,
        last,
        row.state,
        format_bytes(row.bytes.total())
    )
}

/// Render the plan as plain text.
pub fn render_plan(plan: &PrunePlan, confirmed: bool) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Store {}: {} session(s)\n",
        plan.sessions_root.display(),
        plan.total_sessions
    ));
    out.push_str(&bytes_line("Disk usage", &plan.total_bytes));
    out.push('\n');
    match plan.cutoff_ms {
        None => out.push_str("No --older-than given: nothing selected.\n"),
        Some(cutoff) => {
            out.push_str(&format!(
                "Selected (last activity before {}): {} session(s), {}\n",
                format_utc(cutoff),
                plan.selected.len(),
                format_bytes(plan.selected_bytes())
            ));
            for row in &plan.selected {
                out.push_str(&row_line(row));
                out.push('\n');
            }
            if !plan.protected_active.is_empty() {
                out.push_str(&format!(
                    "Kept because inferred active: {} session(s)\n",
                    plan.protected_active.len()
                ));
                for row in &plan.protected_active {
                    out.push_str(&row_line(row));
                    out.push('\n');
                }
            }
        }
    }
    if !plan.trash.is_empty() {
        out.push_str(&format!(
            "Leftovers of an interrupted prune in {}: {} entr(ies), {}\n",
            plan.trash_dir.display(),
            plan.trash.len(),
            format_bytes(plan.trash_bytes())
        ));
    }
    if !confirmed {
        out.push_str("Dry run: nothing was deleted. Re-run with --yes to delete the selection.\n");
    }
    out
}

/// Render a confirmed prune's outcome as plain text.
pub fn render_outcome(outcome: &PruneOutcome) -> String {
    let mut out = format!(
        "Deleted {} session(s), reclaimed {}.\n",
        outcome.deleted.len(),
        format_bytes(outcome.deleted_bytes)
    );
    if outcome.trash_purged > 0 {
        out.push_str(&format!(
            "Purged {} interrupted-prune leftover(s), reclaimed {}.\n",
            outcome.trash_purged,
            format_bytes(outcome.trash_bytes)
        ));
    }
    for id in &outcome.skipped_now_active {
        out.push_str(&format!("Skipped {id}: became active or recent.\n"));
    }
    for (what, error) in &outcome.failures {
        out.push_str(&format!("Failed {what}: {error}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_format_in_binary_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(3 * 1024 * 1024), "3.0 MiB");
    }
}
