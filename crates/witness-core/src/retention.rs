//! Store accounting and deliberate session removal (issue #98).
//!
//! Nothing here runs automatically: the CLI's `prune` command calls it only for
//! sessions it selected and only after an explicit confirmation flag. Removal is
//! crash-safe at session granularity: a session directory is first renamed into
//! a trash directory outside the sessions root (one `rename`, atomic on the same
//! filesystem), then deleted. An interruption after the rename leaves the store
//! readable without that session; an interruption before it leaves the session
//! intact. Leftover trash entries are listed and purged by a later prune.
//!
//! Symlinks are never followed: a symlinked session directory is refused, and
//! symlinks inside a session are counted by their own size and removed as links.

use std::fs;
use std::path::{Path, PathBuf};

use crate::store::{self, SessionStore, StoreError};

/// Event log file name (kept in sync with the store's private constant).
const EVENTS_FILE: &str = "events.jsonl";
/// Raw source log file name.
const RAW_FILE: &str = "raw.jsonl";
/// Session metadata file name.
const META_FILE: &str = "meta.json";
/// Nanoseconds per millisecond.
const NS_PER_MS: u128 = 1_000_000;

/// Errors from accounting or removal.
#[derive(Debug, thiserror::Error)]
pub enum RetentionError {
    /// The store rejected the session id, or another store error occurred.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Filesystem I/O failed.
    #[error("retention I/O error at {path}: {source}")]
    Io {
        /// Path being operated on.
        path: PathBuf,
        /// Underlying error.
        source: std::io::Error,
    },
    /// The session path is a symlink or not a directory; it is never removed.
    #[error("{0} is not a real session directory (symlink or file); left untouched")]
    NotASessionDirectory(PathBuf),
    /// The trash directory would sit inside the sessions root, where it would
    /// be listed as a session.
    #[error("trash directory {0} must be outside the sessions root")]
    TrashInsideStore(PathBuf),
}

fn io(path: &Path, source: std::io::Error) -> RetentionError {
    RetentionError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// On-disk bytes of one session, split by role.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct SessionBytes {
    /// `raw.jsonl`: canonical hook source records.
    pub raw: u64,
    /// `events.jsonl`: normalized events.
    pub events: u64,
    /// Everything else: `meta.json` and derived sidecars (`usage.json`,
    /// `summary.json`, crash-left temp files) — removed with the session.
    pub sidecars: u64,
}

impl SessionBytes {
    /// Total bytes.
    pub fn total(&self) -> u64 {
        self.raw
            .saturating_add(self.events)
            .saturating_add(self.sidecars)
    }

    /// Add another session's bytes.
    pub fn add(&mut self, other: SessionBytes) {
        self.raw = self.raw.saturating_add(other.raw);
        self.events = self.events.saturating_add(other.events);
        self.sidecars = self.sidecars.saturating_add(other.sidecars);
    }
}

/// Count a session's bytes without following symlinks. A missing session
/// directory counts as zero.
pub fn session_bytes(
    store: &SessionStore,
    session_id: &str,
) -> Result<SessionBytes, RetentionError> {
    let dir = store.session_path(session_id)?;
    let mut bytes = SessionBytes::default();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(bytes),
        Err(e) => return Err(io(&dir, e)),
    };
    for entry in entries {
        let entry = entry.map_err(|e| io(&dir, e))?;
        let path = entry.path();
        let size = tree_bytes(&path)?;
        match entry.file_name().to_str() {
            Some(RAW_FILE) => bytes.raw = bytes.raw.saturating_add(size),
            Some(EVENTS_FILE) => bytes.events = bytes.events.saturating_add(size),
            _ => bytes.sidecars = bytes.sidecars.saturating_add(size),
        }
    }
    Ok(bytes)
}

/// Bytes under `path`, counting a symlink by its own size and never following it.
/// An entry that disappears while it is walked (e.g. a concurrent `prune`
/// removed it) counts as zero instead of failing the accounting.
fn tree_bytes(path: &Path) -> Result<u64, RetentionError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(io(path, e)),
    };
    if !meta.is_dir() {
        return Ok(meta.len());
    }
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(io(path, e)),
    };
    let mut total = 0u64;
    for entry in entries {
        let entry = entry.map_err(|e| io(path, e))?;
        total = total.saturating_add(tree_bytes(&entry.path())?);
    }
    Ok(total)
}

/// Latest modification time, Unix epoch milliseconds, of a session's source
/// files (`events.jsonl`, `raw.jsonl`, `meta.json`). Derived sidecars are
/// ignored so a `digest` run that rewrites `summary.json` never makes an old
/// session look recent. `None` when none of them reports an mtime.
pub fn source_mtime_ms(
    store: &SessionStore,
    session_id: &str,
) -> Result<Option<i64>, RetentionError> {
    let dir = store.session_path(session_id)?;
    let mut latest: Option<i64> = None;
    for name in [EVENTS_FILE, RAW_FILE, META_FILE] {
        let path = dir.join(name);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(io(&path, e)),
        };
        let ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|d| i64::try_from(d.as_nanos() / NS_PER_MS).ok());
        latest = latest.max(ms);
    }
    Ok(latest)
}

/// Remove one session directory: rename it into `trash_dir`, then delete it.
///
/// Returns the bytes the session occupied. Refuses a symlinked or non-directory
/// session path and a `trash_dir` inside the sessions root. If the final delete
/// fails, the renamed entry stays in `trash_dir` (the store is already
/// consistent) and the error is returned; [`purge_trash`] retries it later.
pub fn remove_session(
    store: &SessionStore,
    session_id: &str,
    trash_dir: &Path,
) -> Result<u64, RetentionError> {
    if trash_dir.starts_with(store.sessions_root()) {
        return Err(RetentionError::TrashInsideStore(trash_dir.to_path_buf()));
    }
    let dir = store.session_path(session_id)?;
    let meta = fs::symlink_metadata(&dir).map_err(|e| io(&dir, e))?;
    if !meta.is_dir() {
        return Err(RetentionError::NotASessionDirectory(dir));
    }
    let bytes = session_bytes(store, session_id)?.total();
    store::create_private_dir_all(trash_dir)?;
    let target = unused_trash_path(trash_dir, session_id);
    fs::rename(&dir, &target).map_err(|e| io(&dir, e))?;
    // A concurrent `prune` may purge this trash entry first; either way the
    // session is gone, so that is success, not a failure.
    remove_entry(&target)?;
    Ok(bytes)
}

/// Remove `path` (a directory tree, file or symlink, never following links).
/// Returns `false` when it was already gone — removed by a concurrent run —
/// and `true` when this call removed it.
fn remove_entry(path: &Path) -> Result<bool, RetentionError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(io(path, e)),
    };
    let removed = if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match removed {
        Ok(()) => Ok(true),
        // Vanished mid-removal: fine only if nothing is left behind.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => match fs::symlink_metadata(path) {
            Err(gone) if gone.kind() == std::io::ErrorKind::NotFound => Ok(false),
            _ => Err(io(path, e)),
        },
        Err(e) => Err(io(path, e)),
    }
}

/// A trash path for `session_id` that does not exist yet.
fn unused_trash_path(trash_dir: &Path, session_id: &str) -> PathBuf {
    let pid = std::process::id();
    let mut seq: u64 = 0;
    loop {
        let candidate = trash_dir.join(format!("{session_id}.{pid}.{seq}"));
        if fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
        seq = seq.saturating_add(1);
    }
}

/// An entry left in the trash directory by an interrupted removal.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct TrashEntry {
    /// Path of the leftover entry.
    pub path: PathBuf,
    /// Bytes it occupies.
    pub bytes: u64,
}

/// List leftover trash entries. A missing trash directory reads as empty.
pub fn trash_entries(trash_dir: &Path) -> Result<Vec<TrashEntry>, RetentionError> {
    let entries = match fs::read_dir(trash_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io(trash_dir, e)),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| io(trash_dir, e))?;
        let path = entry.path();
        let bytes = tree_bytes(&path)?;
        out.push(TrashEntry { path, bytes });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// Delete every leftover trash entry. Returns how many entries and bytes this
/// call removed; an entry a concurrent run removed first is not counted and is
/// not an error. Symlinks in the trash are removed as links, never followed.
pub fn purge_trash(trash_dir: &Path) -> Result<(usize, u64), RetentionError> {
    let mut removed = 0usize;
    let mut bytes = 0u64;
    for entry in trash_entries(trash_dir)? {
        if !remove_entry(&entry.path)? {
            continue;
        }
        removed += 1;
        bytes = bytes.saturating_add(entry.bytes);
    }
    Ok((removed, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const TS: i64 = 1_700_000_000_000;

    fn store_with_session(tmp: &TempDir, id: &str) -> SessionStore {
        let store = SessionStore::new(tmp.path().join("sessions"));
        let mut rx = crate::Receiver::new(store.clone());
        rx.ingest(
            &format!(r#"{{"hook_event_name":"Stop","session_id":"{id}"}}"#),
            &crate::FixedClock(TS),
        )
        .unwrap();
        store
    }

    #[test]
    fn session_bytes_split_raw_events_and_sidecars() {
        let tmp = TempDir::new().unwrap();
        let store = store_with_session(&tmp, "s1");
        let bytes = session_bytes(&store, "s1").unwrap();
        assert!(bytes.raw > 0 && bytes.events > 0 && bytes.sidecars > 0);
        assert_eq!(bytes.total(), bytes.raw + bytes.events + bytes.sidecars);
        assert_eq!(session_bytes(&store, "absent").unwrap().total(), 0);
    }

    #[test]
    fn remove_session_renames_out_then_deletes() {
        let tmp = TempDir::new().unwrap();
        let store = store_with_session(&tmp, "s1");
        let trash = tmp.path().join("trash");
        let freed = remove_session(&store, "s1", &trash).unwrap();
        assert!(freed > 0);
        assert!(store.list_sessions().unwrap().is_empty());
        assert!(trash_entries(&trash).unwrap().is_empty());
    }

    #[test]
    fn trash_inside_store_and_unsafe_ids_are_refused() {
        let tmp = TempDir::new().unwrap();
        let store = store_with_session(&tmp, "s1");
        let inside = store.sessions_root().join("trash");
        assert!(matches!(
            remove_session(&store, "s1", &inside),
            Err(RetentionError::TrashInsideStore(_))
        ));
        assert!(matches!(
            remove_session(&store, "../s1", &tmp.path().join("t")),
            Err(RetentionError::Store(StoreError::InvalidSessionId(_)))
        ));
        assert_eq!(store.list_sessions().unwrap(), vec!["s1"]);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_session_directory_is_never_removed_or_followed() {
        let tmp = TempDir::new().unwrap();
        let store = store_with_session(&tmp, "s1");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), b"keep").unwrap();
        std::os::unix::fs::symlink(&outside, store.sessions_root().join("linked")).unwrap();

        let err = remove_session(&store, "linked", &tmp.path().join("trash")).unwrap_err();
        assert!(matches!(err, RetentionError::NotASessionDirectory(_)));
        assert!(outside.join("keep.txt").is_file());
    }

    #[test]
    fn interrupted_removal_leaves_store_readable_and_is_purged_later() {
        // Arrange: simulate a crash between the rename and the delete.
        let tmp = TempDir::new().unwrap();
        let store = store_with_session(&tmp, "s1");
        store_with_session(&tmp, "s2");
        let trash = tmp.path().join("trash");
        fs::create_dir_all(&trash).unwrap();
        fs::rename(store.session_path("s1").unwrap(), trash.join("s1.1.0")).unwrap();

        // Act + Assert: the store reads the remaining session normally.
        assert_eq!(store.list_sessions().unwrap(), vec!["s2"]);
        assert_eq!(store.read("s2").unwrap().events.len(), 1);
        let leftovers = trash_entries(&trash).unwrap();
        assert_eq!(leftovers.len(), 1);
        assert!(leftovers[0].bytes > 0);

        let (count, bytes) = purge_trash(&trash).unwrap();
        assert_eq!(count, 1);
        assert_eq!(bytes, leftovers[0].bytes);
        assert!(trash_entries(&trash).unwrap().is_empty());
    }

    #[test]
    fn entries_removed_by_a_concurrent_run_are_not_failures() {
        // Arrange: paths another prune run already removed.
        let tmp = TempDir::new().unwrap();
        let gone = tmp.path().join("trash").join("s1.1.0");

        // Act + Assert
        assert_eq!(tree_bytes(&gone).unwrap(), 0);
        assert!(!remove_entry(&gone).unwrap());
        assert_eq!(purge_trash(&tmp.path().join("trash")).unwrap(), (0, 0));
    }

    #[test]
    fn remove_entry_removes_directories_and_files() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("d");
        fs::create_dir_all(dir.join("nested")).unwrap();
        fs::write(dir.join("nested").join("f"), b"x").unwrap();
        let file = tmp.path().join("f");
        fs::write(&file, b"y").unwrap();

        assert!(remove_entry(&dir).unwrap());
        assert!(remove_entry(&file).unwrap());
        assert!(!dir.exists() && !file.exists());
    }

    #[test]
    fn source_mtime_ignores_missing_files() {
        let tmp = TempDir::new().unwrap();
        let store = store_with_session(&tmp, "s1");
        assert!(source_mtime_ms(&store, "s1").unwrap().is_some());
        assert_eq!(source_mtime_ms(&store, "absent").unwrap(), None);
    }
}
