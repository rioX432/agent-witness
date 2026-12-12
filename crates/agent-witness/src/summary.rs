//! Per-session `summary.json` sidecar so `digest` does not rescan the store
//! (issue #87).
//!
//! The sidecar holds exactly the event-derived metrics `digest` would compute
//! from a full read of `events.jsonl` ([`EventMetrics`]), plus the
//! [`SourceFingerprint`] of the source logs it was computed from. It is derived,
//! rebuildable data: the canonical JSONL stays authoritative.
//!
//! A sidecar is used only when it is *fresh*: same [`SUMMARY_VERSION`], same
//! generator version, and a fingerprint equal to the logs on disk right now.
//! Anything else — missing, stale, another version, unparseable — falls back to
//! a full read, so a digest built from sidecars is identical to one built from
//! a full read by construction. Usage (`usage.json`) and `created_ts`
//! (`meta.json`) are NOT cached here: both are small, and `usage.json` is
//! rewritten independently of the event log, so caching it would add a second
//! staleness source for no speed gain.
//!
//! Writes happen after the hook pipeline finishes a `Stop` / `SessionEnd` and
//! when `digest` had to fall back (lazy rebuild of older stores). Every write is
//! guarded by fingerprinting the logs before AND after the read: if anything was
//! appended in between, nothing is written, so a sidecar can never claim to
//! cover bytes it did not read. Sidecar read and write failures are isolated:
//! they never break recording, and an unreadable sidecar only costs the digest
//! a full read. An unreadable event or raw log still fails the digest, exactly
//! as it did before sidecars existed.

use agent_witness_core::{hooks, SessionStore, SourceFingerprint, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::digest::{event_metrics, DigestSession, EventMetrics};

/// Sidecar schema/derivation version. Bump whenever [`EventMetrics`] gains a
/// field or any of its fields is derived differently, so every older sidecar
/// is rebuilt instead of read. 2: intervention facts and final-message state
/// (issue #89).
pub const SUMMARY_VERSION: u32 = 2;

/// Version of the binary that derived the metrics. A sidecar from another
/// release is rebuilt: the flag matcher and test classifier can change between
/// releases without a [`SUMMARY_VERSION`] bump.
const GENERATOR: &str = env!("CARGO_PKG_VERSION");

/// The persisted sidecar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryFile {
    /// [`SUMMARY_VERSION`] at write time.
    pub v: u32,
    /// Binary version that derived the metrics.
    pub generator: String,
    /// Session id (matches the directory name).
    pub session_id: String,
    /// Fingerprint of the source logs the metrics were computed from.
    pub source: SourceFingerprint,
    /// First event's `ts` (window-start fallback when `meta.json` is unreadable).
    pub first_event_ts: Option<i64>,
    /// Corrupt lines skipped by the read the metrics came from.
    pub skipped_lines: usize,
    /// Event-derived metrics.
    pub metrics: EventMetrics,
}

/// Why a session was or was not served from its sidecar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidecarState {
    /// Fresh sidecar used; the event log was not read.
    Fresh,
    /// No sidecar on disk.
    Missing,
    /// Sidecar fingerprint does not match the logs on disk.
    Stale,
    /// Sidecar from another summary or generator version.
    OtherVersion,
    /// Sidecar exists but could not be parsed.
    Corrupt,
}

/// How each session was served during one collection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SidecarStats {
    /// Sessions served from a fresh sidecar.
    pub fresh: usize,
    /// Sessions read in full because no sidecar existed.
    pub missing: usize,
    /// Sessions read in full because the sidecar was stale.
    pub stale: usize,
    /// Sessions read in full because the sidecar had another version.
    pub other_version: usize,
    /// Sessions read in full because the sidecar was unparseable.
    pub corrupt: usize,
    /// Sidecars written (rebuilt) during this collection.
    pub written: usize,
}

impl SidecarStats {
    fn record(&mut self, state: SidecarState) {
        match state {
            SidecarState::Fresh => self.fresh += 1,
            SidecarState::Missing => self.missing += 1,
            SidecarState::Stale => self.stale += 1,
            SidecarState::OtherVersion => self.other_version += 1,
            SidecarState::Corrupt => self.corrupt += 1,
        }
    }
}

/// Look up a session's sidecar and classify it against the logs on disk.
///
/// Infallible on purpose: a sidecar that exists but cannot be read (wrong
/// owner, permissions, not a regular file) is classified [`SidecarState::Corrupt`]
/// so the caller falls back to a full read instead of aborting the digest.
fn lookup(
    store: &SessionStore,
    session_id: &str,
    current: &SourceFingerprint,
) -> (SidecarState, Option<SummaryFile>) {
    let bytes = match store.read_summary_bytes(session_id) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return (SidecarState::Missing, None),
        Err(_) => return (SidecarState::Corrupt, None),
    };
    let Ok(file) = serde_json::from_slice::<SummaryFile>(&bytes) else {
        return (SidecarState::Corrupt, None);
    };
    if file.v != SUMMARY_VERSION || file.generator != GENERATOR {
        return (SidecarState::OtherVersion, None);
    }
    if file.session_id != session_id || &file.source != current {
        return (SidecarState::Stale, None);
    }
    (SidecarState::Fresh, Some(file))
}

/// Read a session in full and derive its summary, guarded so the result never
/// covers bytes it did not read. Returns the summary and whether the logs were
/// unchanged across the read (only then may it be persisted).
fn read_and_summarize(
    store: &SessionStore,
    session_id: &str,
) -> Result<(SummaryFile, bool), StoreError> {
    let before = store.source_fingerprint(session_id)?;
    let read = store.read(session_id)?;
    let after = store.source_fingerprint(session_id)?;
    let file = SummaryFile {
        v: SUMMARY_VERSION,
        generator: GENERATOR.to_string(),
        session_id: session_id.to_string(),
        source: before,
        first_event_ts: read.events.first().map(|e| e.ts),
        skipped_lines: read.skipped_lines,
        metrics: event_metrics(&read.events),
    };
    Ok((file, before == after))
}

/// Persist a summary; a serialization or I/O failure is returned, never panics.
fn persist(store: &SessionStore, file: &SummaryFile) -> Result<(), StoreError> {
    let bytes = serde_json::to_vec_pretty(file)?;
    store.write_summary_bytes(&file.session_id, &bytes)
}

/// Recompute and persist one session's sidecar. Returns `Ok(false)` without
/// writing when the logs changed during the read (a later refresh will catch
/// up) or the session has no event log.
pub fn refresh(store: &SessionStore, session_id: &str) -> Result<bool, StoreError> {
    let (file, unchanged) = read_and_summarize(store, session_id)?;
    if !unchanged || !file.source.events.exists {
        return Ok(false);
    }
    persist(store, &file)?;
    Ok(true)
}

/// After a `Stop` / `SessionEnd` hook (and its transcript ingest) has been
/// recorded, refresh that session's sidecar. Isolated like the transcript
/// adapter: any failure is logged and swallowed, never failing the hook.
pub fn refresh_on_stop(store: &SessionStore, payload: &str) {
    let Ok(value) = serde_json::from_str::<Value>(payload.trim()) else {
        return;
    };
    let event_name = hooks::hook_event_name_of(&value);
    if event_name != Some(hooks::HOOK_STOP) && event_name != Some(hooks::HOOK_SESSION_END) {
        return;
    }
    let Some(session) = hooks::session_id_of(&value) else {
        return;
    };
    if !agent_witness_core::store::is_valid_session_id(session) {
        return;
    }
    if let Err(e) = refresh(store, session) {
        eprintln!("agent-witness: summary refresh skipped ({session}): {e}");
    }
}

/// Collect every session for `digest`, serving fresh sidecars without reading
/// the event log and falling back to a full read otherwise.
///
/// With `write_back`, a fallback read whose logs did not change during the read
/// persists a new sidecar (lazy rebuild); write failures are ignored because the
/// digest itself is already correct from the full read.
pub fn collect_digest_sessions(
    store: &SessionStore,
    write_back: bool,
) -> Result<(Vec<DigestSession>, SidecarStats), StoreError> {
    let mut sessions = Vec::new();
    let mut stats = SidecarStats::default();
    for id in store.list_sessions()? {
        let created_ts = store.read_meta(&id).ok().map(|m| m.created_ts);
        let usage = store.read_usage(&id)?;
        let current = store.source_fingerprint(&id)?;
        let (state, fresh) = lookup(store, &id, &current);
        stats.record(state);
        let file = match fresh {
            Some(file) => file,
            None => {
                let (file, unchanged) = read_and_summarize(store, &id)?;
                if write_back
                    && unchanged
                    && file.source.events.exists
                    && persist(store, &file).is_ok()
                {
                    stats.written += 1;
                }
                file
            }
        };
        sessions.push(DigestSession {
            session_id: id,
            start_ms: created_ts.or(file.first_event_ts),
            skipped_lines: file.skipped_lines,
            metrics: file.metrics,
            usage,
        });
    }
    Ok((sessions, stats))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::digest::{
        build_digest, build_digest_from_sessions, collect_session_inputs, WindowMode,
    };
    use agent_witness_core::{FixedClock, Receiver};
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;

    const NOW_MS: i64 = 1_800_000_000_000;

    fn fixtures_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
    }

    /// Ingest every fixture hook stream into one store, one session per fixture.
    fn store_with_all_fixtures(tmp: &TempDir) -> SessionStore {
        let store = SessionStore::new(tmp.path());
        let mut receiver = Receiver::new(store.clone());
        let clock = FixedClock(NOW_MS - 1_000);
        let mut fixture_dirs: Vec<PathBuf> = std::fs::read_dir(fixtures_root())
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        fixture_dirs.sort();
        assert!(!fixture_dirs.is_empty());
        for dir in fixture_dirs {
            let hooks = dir.join("hooks.jsonl");
            let Ok(content) = std::fs::read_to_string(&hooks) else {
                continue;
            };
            let mut session = None;
            for line in content.lines().filter(|l| !l.trim().is_empty()) {
                receiver.ingest(line, &clock).unwrap();
                if session.is_none() {
                    session = serde_json::from_str::<Value>(line)
                        .ok()
                        .and_then(|v| hooks::session_id_of(&v).map(str::to_string));
                }
            }
            // Usage sidecars too, so the equality check covers token totals.
            if let (Some(session), Ok(transcript)) = (
                session,
                std::fs::read_to_string(dir.join("transcript.jsonl")),
            ) {
                receiver
                    .ingest_transcript(&session, &transcript, &clock)
                    .unwrap();
            }
        }
        store
    }

    fn full_read_digest(store: &SessionStore) -> crate::digest::DigestReport {
        let inputs = collect_session_inputs(store).unwrap();
        build_digest(&inputs, NOW_MS, None, WindowMode::All)
    }

    fn sidecar_digest(store: &SessionStore) -> (crate::digest::DigestReport, SidecarStats) {
        let (sessions, stats) = collect_digest_sessions(store, true).unwrap();
        (
            build_digest_from_sessions(&sessions, NOW_MS, None, WindowMode::All),
            stats,
        )
    }

    #[test]
    fn sidecar_digest_equals_full_read_digest_over_all_fixtures() {
        let tmp = TempDir::new().unwrap();
        let store = store_with_all_fixtures(&tmp);
        let expected = full_read_digest(&store);

        let (cold, cold_stats) = sidecar_digest(&store);
        let (warm, warm_stats) = sidecar_digest(&store);

        assert!(expected.totals.tool_calls > 0);
        assert!(!expected.totals.per_model.is_empty());
        assert_eq!(cold, expected);
        assert_eq!(warm, expected);
        let sessions = store.list_sessions().unwrap().len();
        assert!(sessions > 1);
        assert_eq!(cold_stats.missing, sessions);
        assert_eq!(cold_stats.written, sessions);
        assert_eq!(warm_stats.fresh, sessions);
        assert_eq!(warm_stats.written, 0);
    }

    #[test]
    fn appended_events_make_the_sidecar_stale_and_are_counted() {
        let tmp = TempDir::new().unwrap();
        let store = store_with_all_fixtures(&tmp);
        let id = store.list_sessions().unwrap()[0].clone();
        assert!(refresh(&store, &id).unwrap());

        let mut receiver = Receiver::new(store.clone());
        let clock = FixedClock(NOW_MS - 500);
        let extra = serde_json::json!({
            "session_id": id,
            "hook_event_name": "UserPromptSubmit",
            "prompt": "one more turn",
            "cwd": "/work/extra",
        });
        receiver.ingest(&extra.to_string(), &clock).unwrap();

        let (report, stats) = sidecar_digest(&store);

        assert!(stats.stale >= 1);
        assert_eq!(report, full_read_digest(&store));
    }

    #[test]
    fn corrupt_and_foreign_version_sidecars_fall_back_to_a_full_read() {
        let tmp = TempDir::new().unwrap();
        let store = store_with_all_fixtures(&tmp);
        let ids = store.list_sessions().unwrap();
        store.write_summary_bytes(&ids[0], b"{not json").unwrap();
        assert!(refresh(&store, &ids[1]).unwrap());
        let bytes = store.read_summary_bytes(&ids[1]).unwrap().unwrap();
        let mut foreign: SummaryFile = serde_json::from_slice(&bytes).unwrap();
        foreign.v = SUMMARY_VERSION + 1;
        foreign.metrics.prompts += 1_000;
        store
            .write_summary_bytes(&ids[1], &serde_json::to_vec(&foreign).unwrap())
            .unwrap();

        let (report, stats) = sidecar_digest(&store);

        assert_eq!(stats.corrupt, 1);
        assert_eq!(stats.other_version, 1);
        assert_eq!(report, full_read_digest(&store));
    }

    #[test]
    fn an_unreadable_sidecar_falls_back_to_a_full_read_instead_of_failing() {
        let tmp = TempDir::new().unwrap();
        let store = store_with_all_fixtures(&tmp);
        let id = store.list_sessions().unwrap()[0].clone();
        // A directory at the sidecar path makes the read fail with an error
        // other than NotFound, regardless of the user's privileges.
        std::fs::create_dir(tmp.path().join(&id).join("summary.json")).unwrap();

        let (report, stats) = sidecar_digest(&store);

        assert_eq!(stats.corrupt, 1);
        assert_eq!(report, full_read_digest(&store));
    }

    #[test]
    fn a_sidecar_whose_fingerprint_matches_is_trusted_without_reading_events() {
        let tmp = TempDir::new().unwrap();
        let store = store_with_all_fixtures(&tmp);
        let id = store.list_sessions().unwrap()[0].clone();
        assert!(refresh(&store, &id).unwrap());
        let bytes = store.read_summary_bytes(&id).unwrap().unwrap();
        let mut marked: SummaryFile = serde_json::from_slice(&bytes).unwrap();
        marked.metrics.prompts = 4_242;
        store
            .write_summary_bytes(&id, &serde_json::to_vec(&marked).unwrap())
            .unwrap();

        let (sessions, stats) = collect_digest_sessions(&store, false).unwrap();

        let served = sessions.iter().find(|s| s.session_id == id).unwrap();
        assert_eq!(served.metrics.prompts, 4_242);
        assert_eq!(stats.fresh, 1);
    }

    #[test]
    fn refresh_on_stop_writes_only_for_stop_and_session_end() {
        let tmp = TempDir::new().unwrap();
        let store = store_with_all_fixtures(&tmp);
        let id = store.list_sessions().unwrap()[0].clone();

        let prompt = serde_json::json!({"session_id": id, "hook_event_name": "UserPromptSubmit"});
        refresh_on_stop(&store, &prompt.to_string());
        assert_eq!(store.read_summary_bytes(&id).unwrap(), None);
        // A worker finishing is not the session's turn end (issue #90).
        let worker = serde_json::json!({"session_id": id, "hook_event_name": "SubagentStop"});
        refresh_on_stop(&store, &worker.to_string());
        assert_eq!(store.read_summary_bytes(&id).unwrap(), None);

        let stop = serde_json::json!({"session_id": id, "hook_event_name": "Stop"});
        refresh_on_stop(&store, &stop.to_string());
        assert!(store.read_summary_bytes(&id).unwrap().is_some());
    }

    #[test]
    fn refresh_on_stop_ignores_unsafe_or_missing_sessions() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());

        let traversal = serde_json::json!({"session_id": "../x", "hook_event_name": "Stop"});
        refresh_on_stop(&store, &traversal.to_string());
        let absent = serde_json::json!({"session_id": "ghost", "hook_event_name": "SessionEnd"});
        refresh_on_stop(&store, &absent.to_string());
        refresh_on_stop(&store, "not json");

        assert!(store.list_sessions().unwrap().is_empty());
    }
}
