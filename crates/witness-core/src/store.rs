//! Append-only JSONL session store.
//!
//! Layout (the sessions root is injected — core never hardcodes `$HOME`):
//!
//! ```text
//! <sessions_root>/<session-id>/events.jsonl   # one AgentEvent per line
//! <sessions_root>/<session-id>/meta.json      # session metadata
//! ```
//!
//! Writes go through a single [`SessionWriter`] per session that owns the file
//! handle in append mode (v0.1 is synchronous; the API is shaped so the writer
//! can move behind a task later without changing callers).

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::codex_rollout::CodexRolloutEvidence;
use crate::event::{AgentEvent, SCHEMA_VERSION};
use crate::transcript::SessionUsage;

/// File name for the per-session event log.
const EVENTS_FILE: &str = "events.jsonl";
/// File name for the per-session metadata.
const META_FILE: &str = "meta.json";
/// File name for the per-session raw source log (canonical-source preservation,
/// ADR-0001): hook payloads are kept alongside their normalized event.
/// Signal metadata omits text and discloses that omission in `omitted_fields`.
const RAW_FILE: &str = "raw.jsonl";
/// File name for the per-session usage sidecar. Derived data: recomputed from the
/// whole transcript and overwritten on each ingest, written atomically.
const USAGE_FILE: &str = "usage.json";
/// Temporary sibling of [`USAGE_FILE`]; written then renamed so a reader never
/// observes a torn file.
const USAGE_TMP_FILE: &str = "usage.json.tmp";
/// File name for the per-session Codex rollout evidence sidecar (issue #86).
/// Derived, rebuildable data: observed outcomes, usage accumulators and the
/// incremental-read cursor. Never authoritative over hook records.
const CODEX_ROLLOUT_FILE: &str = "codex_rollout.json";
/// Prefix of the temporary sibling of [`CODEX_ROLLOUT_FILE`] (process id appended).
const CODEX_ROLLOUT_TMP_PREFIX: &str = "codex_rollout.json.tmp.";
/// File name for the per-session digest summary sidecar (issue #87). Derived,
/// rebuildable data owned by the CLI; core only stores and fingerprints it.
const SUMMARY_FILE: &str = "summary.json";
/// Prefix of the temporary sibling of [`SUMMARY_FILE`]. The writer's process id
/// is appended so a daemon and a fallback `emit` never share a temp file.
const SUMMARY_TMP_PREFIX: &str = "summary.json.tmp.";
/// Bytes hashed from the end of each source log by [`SessionStore::source_fingerprint`].
/// Append-only logs change their tail on every append; hashing a bounded tail
/// keeps the fingerprint O(1) in session size.
const FINGERPRINT_TAIL_BYTES: u64 = 4_096;
/// FNV-1a 64-bit offset basis (stable across Rust versions, unlike `DefaultHasher`).
const FNV1A_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64-bit prime.
const FNV1A_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Errors from the session store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Filesystem I/O failed.
    #[error("session store I/O error at {path}: {source}")]
    Io {
        /// Path being operated on when the error occurred.
        path: PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// (De)serialization of an event or metadata failed.
    #[error("session store serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    /// The session id is not a single safe path component. Rejected to prevent
    /// path traversal, since session ids originate from external hook payloads.
    #[error("invalid session id: {0:?}")]
    InvalidSessionId(String),
}

impl StoreError {
    fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

/// Per-session metadata persisted as `meta.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    /// Schema version this session was created under.
    pub v: u32,
    /// Session id (matches the directory name).
    pub session_id: String,
    /// Session creation time, Unix epoch milliseconds. Supplied by the caller.
    pub created_ts: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<crate::AgentIdentity>,
}

/// A source record, verbatim unless `omitted_fields` discloses signal redaction
/// or `lossy_utf8` discloses that the received bytes were not valid UTF-8.
///
/// Unredacted records preserve key order and formatting. Signal records retain
/// metadata only and name the omitted fields. Each record is linked to
/// its normalized [`AgentEvent`] by matching `raw_ref` == `AgentEvent.raw_event_ref`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawRecord {
    /// Schema version this record was written under.
    pub v: u32,
    /// Receive time, Unix epoch milliseconds. Supplied by the caller.
    pub ts: i64,
    /// Session id this raw payload was attributed to.
    pub session: String,
    /// Stable id linking this raw record to its normalized event.
    pub raw_ref: String,
    /// Source JSON; verbatim when no fields were omitted and `lossy_utf8` is
    /// unset.
    pub raw: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub omitted_fields: Vec<String>,
    /// Versioned capture-profile marker (e.g. `minimal-v1`) when the record was
    /// minimized (issue #98). Absent on full-profile and pre-#98 records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<String>,
    /// The received bytes were not valid UTF-8, so `raw` is a lossy decoding
    /// (each invalid sequence replaced by U+FFFD), not the bytes as received.
    /// Absent (false) on every record whose input was valid UTF-8.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lossy_utf8: bool,
}

/// Result of reading a session's event log.
///
/// `skipped_lines` is reported rather than hidden: a corrupted line is
/// unreadable, but honesty (ADR-0002) means we surface how many we dropped.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionRead {
    /// Successfully parsed events, in file order.
    pub events: Vec<AgentEvent>,
    /// Number of non-empty lines that failed to parse and were skipped.
    pub skipped_lines: usize,
}

/// Result of reading a session's raw source log, with the same honest
/// skipped-line accounting as [`SessionRead`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRead {
    /// Successfully parsed raw records, in file order.
    pub records: Vec<RawRecord>,
    /// Number of non-empty lines that failed to parse and were skipped.
    pub skipped_lines: usize,
}

/// Cheap identity of one source log file, used to decide whether a derived
/// sidecar was computed from exactly the bytes that are on disk now.
///
/// Length, modification time, and a hash of the final
/// [`FINGERPRINT_TAIL_BYTES`] are all compared: an append changes length and
/// tail, and a same-length rewrite would also have to reproduce the tail and
/// the mtime to be mistaken for the original. mtime is never trusted alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFingerprint {
    /// Whether the file existed when fingerprinted.
    pub exists: bool,
    /// File length in bytes (0 when absent).
    pub len: u64,
    /// Modification time as Unix epoch nanoseconds, when the platform reports it.
    pub modified_unix_ns: Option<i64>,
    /// FNV-1a 64 hash of the file's final bytes (0 when absent or empty).
    pub tail_fnv1a: u64,
}

/// Fingerprint of every source log a session read depends on: `events.jsonl`
/// and `raw.jsonl` ([`SessionStore::read`] consults the raw log to fill missing
/// agent identities, so both feed derived metrics).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFingerprint {
    /// Fingerprint of `events.jsonl`.
    pub events: FileFingerprint,
    /// Fingerprint of `raw.jsonl`.
    pub raw: FileFingerprint,
}

/// A store rooted at a sessions directory. Cheap to clone; holds no handles.
#[derive(Debug, Clone)]
pub struct SessionStore {
    sessions_root: PathBuf,
}

impl SessionStore {
    /// Create a store rooted at `sessions_root` (e.g.
    /// `~/.agent-witness/sessions`, resolved by the caller). The directory is
    /// created lazily on first [`SessionStore::open`].
    pub fn new(sessions_root: impl Into<PathBuf>) -> Self {
        Self {
            sessions_root: sessions_root.into(),
        }
    }

    /// The sessions root this store reads and writes.
    pub fn sessions_root(&self) -> &Path {
        &self.sessions_root
    }

    /// Validated directory path of a session (it may not exist). Used by
    /// retention accounting; an unsafe id is rejected, never joined.
    pub fn session_path(&self, session_id: &str) -> Result<PathBuf, StoreError> {
        validate_session_id(session_id)?;
        Ok(self.session_dir(session_id))
    }

    /// Directory for a given session. `session_id` must already be validated by
    /// [`validate_session_id`].
    fn session_dir(&self, session_id: &str) -> PathBuf {
        self.sessions_root.join(session_id)
    }

    /// Open (creating if needed) a session for appending.
    ///
    /// Creates the session directory and, if absent, writes `meta.json` stamped
    /// with `created_ts`. Re-opening an existing session preserves the original
    /// metadata, so this is idempotent. Returns a single-writer handle over the
    /// append-only event log.
    pub fn open(&self, session_id: &str, created_ts: i64) -> Result<SessionWriter, StoreError> {
        self.open_with_agent(session_id, created_ts, None)
    }

    /// Index the producer on creation without rewriting existing records.
    pub fn open_with_agent(
        &self,
        session_id: &str,
        created_ts: i64,
        agent: Option<crate::AgentIdentity>,
    ) -> Result<SessionWriter, StoreError> {
        validate_session_id(session_id)?;
        let dir = self.session_dir(session_id);
        create_private_dir_all(&dir)?;

        let meta_path = dir.join(META_FILE);
        if !meta_path.exists() {
            let meta = SessionMeta {
                v: SCHEMA_VERSION,
                session_id: session_id.to_string(),
                created_ts,
                agent,
            };
            let json = serde_json::to_string_pretty(&meta)?;
            write_private_file(&meta_path, json.as_bytes())?;
        }

        let events_path = dir.join(EVENTS_FILE);
        let (file, events_mid_line) = open_append(&events_path)?;

        let raw_path = dir.join(RAW_FILE);
        let (raw_file, raw_mid_line) = open_append(&raw_path)?;

        Ok(SessionWriter {
            events_path,
            file,
            events_mid_line,
            raw_path,
            raw_file,
            raw_mid_line,
        })
    }

    /// Read and parse a session's event log, skipping corrupted lines so one
    /// bad line never blocks the rest. Returns an empty read if the log does
    /// not exist yet.
    pub fn read(&self, session_id: &str) -> Result<SessionRead, StoreError> {
        validate_session_id(session_id)?;
        let events_path = self.session_dir(session_id).join(EVENTS_FILE);
        let mut read = read_events_file(&events_path)?;
        if read.events.iter().any(|event| event.agent.is_none()) {
            let raw = self.read_raw(session_id)?;
            let hints: std::collections::HashMap<_, _> = raw
                .records
                .iter()
                .filter_map(|record| {
                    let hook: serde_json::Value = serde_json::from_str(&record.raw).ok()?;
                    let identity = crate::hooks::transcript_path_of(&hook)
                        .and_then(crate::infer_agent_from_transcript)?;
                    Some((record.raw_ref.as_str(), identity))
                })
                .collect();
            for event in &mut read.events {
                if event.agent.is_none() {
                    event.agent = event
                        .raw_event_ref
                        .as_deref()
                        .and_then(|reference| hints.get(reference).copied());
                }
            }
        }
        Ok(read)
    }

    /// Read a session's `events.jsonl` bytes verbatim, without parsing.
    ///
    /// For callers that must reason about individual lines, such as the
    /// citation checker, which tells an unreadable line apart from an absent
    /// one. Returns `Ok(None)` when the session has no event log (never an empty
    /// read standing in for "missing").
    pub fn read_events_bytes(&self, session_id: &str) -> Result<Option<Vec<u8>>, StoreError> {
        validate_session_id(session_id)?;
        let events_path = self.session_dir(session_id).join(EVENTS_FILE);
        match fs::read(&events_path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StoreError::io(&events_path, e)),
        }
    }

    /// List the ids of all stored sessions, sorted ascending.
    ///
    /// Enumerates immediate sub-directories of the sessions root whose names are
    /// valid session ids. A missing root reads as no sessions (not an error), so
    /// this is safe to call before anything has been recorded.
    pub fn list_sessions(&self) -> Result<Vec<String>, StoreError> {
        let entries = match fs::read_dir(&self.sessions_root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(StoreError::io(&self.sessions_root, e)),
        };

        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| StoreError::io(&self.sessions_root, e))?;
            let file_type = entry
                .file_type()
                .map_err(|e| StoreError::io(entry.path(), e))?;
            if !file_type.is_dir() {
                continue;
            }
            // Only surface directories whose names are valid session ids, so a
            // stray file or unrelated directory never masquerades as a session.
            if let Some(name) = entry.file_name().to_str() {
                if is_valid_session_id(name) {
                    ids.push(name.to_string());
                }
            }
        }
        ids.sort();
        Ok(ids)
    }

    /// Load a session's metadata.
    pub fn read_meta(&self, session_id: &str) -> Result<SessionMeta, StoreError> {
        validate_session_id(session_id)?;
        let meta_path = self.session_dir(session_id).join(META_FILE);
        let bytes = fs::read(&meta_path).map_err(|e| StoreError::io(&meta_path, e))?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// Read and parse a session's raw source log. Corrupted lines are skipped
    /// but counted ([`RawRead::skipped_lines`]) — the canonical source must
    /// never under-report silently (ADR-0002). Returns an empty read if the
    /// log does not exist yet.
    pub fn read_raw(&self, session_id: &str) -> Result<RawRead, StoreError> {
        validate_session_id(session_id)?;
        let raw_path = self.session_dir(session_id).join(RAW_FILE);
        let (records, skipped_lines) = read_jsonl(&raw_path)?;
        Ok(RawRead {
            records,
            skipped_lines,
        })
    }

    /// Current byte length of a session's raw source log, or `None` when it
    /// does not exist yet. One `stat`, no parse: a long-lived writer compares
    /// it with the length after its own last append to detect records another
    /// writer (e.g. the `emit` fallback) appended in between.
    pub fn raw_len(&self, session_id: &str) -> Result<Option<u64>, StoreError> {
        validate_session_id(session_id)?;
        let raw_path = self.session_dir(session_id).join(RAW_FILE);
        match fs::metadata(&raw_path) {
            Ok(metadata) => Ok(Some(metadata.len())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StoreError::io(&raw_path, e)),
        }
    }

    /// Write (overwriting) a session's `usage.json` sidecar atomically.
    ///
    /// The record is derived data recomputed from the whole transcript, so a
    /// full overwrite is idempotent by construction (no cross-reingest dedup
    /// needed). Written to a `.tmp` sibling then renamed into place so a
    /// concurrent reader never sees a half-written file. The session directory
    /// is created if absent (usage can precede any hook event).
    pub fn write_usage(&self, usage: &SessionUsage) -> Result<(), StoreError> {
        validate_session_id(&usage.session)?;
        let dir = self.session_dir(&usage.session);
        create_private_dir_all(&dir)?;

        let tmp_path = dir.join(USAGE_TMP_FILE);
        let final_path = dir.join(USAGE_FILE);
        let json = serde_json::to_string_pretty(usage)?;
        write_private_temp(&tmp_path, json.as_bytes())?;
        fs::rename(&tmp_path, &final_path).map_err(|e| StoreError::io(&final_path, e))?;
        Ok(())
    }

    /// Read a session's `usage.json` sidecar.
    ///
    /// Returns `Ok(None)` when the file is absent — absence means "usage
    /// unavailable / no claim", never "0 tokens used". A malformed/unreadable
    /// `usage.json` also degrades to `Ok(None)` (skip-and-continue, ADR-0002) so
    /// a future cross-session digest never fails wholesale on one bad sidecar.
    pub fn read_usage(&self, session_id: &str) -> Result<Option<SessionUsage>, StoreError> {
        validate_session_id(session_id)?;
        let usage_path = self.session_dir(session_id).join(USAGE_FILE);
        let bytes = match fs::read(&usage_path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(StoreError::io(&usage_path, e)),
        };
        Ok(serde_json::from_slice(&bytes).ok())
    }

    /// Atomically write (overwrite) a session's `codex_rollout.json` sidecar.
    ///
    /// Written to a process-unique temp sibling and renamed into place, so a
    /// reader never sees a torn file and a daemon and a fallback `emit` never
    /// share a temp file. Creates the session directory if absent.
    pub fn write_codex_rollout(&self, evidence: &CodexRolloutEvidence) -> Result<(), StoreError> {
        validate_session_id(&evidence.session)?;
        let dir = self.session_dir(&evidence.session);
        fs::create_dir_all(&dir).map_err(|e| StoreError::io(&dir, e))?;
        let tmp_path = dir.join(format!("{CODEX_ROLLOUT_TMP_PREFIX}{}", std::process::id()));
        let final_path = dir.join(CODEX_ROLLOUT_FILE);
        let json = serde_json::to_string_pretty(evidence)?;
        if let Err(e) = fs::write(&tmp_path, json) {
            let _ = fs::remove_file(&tmp_path);
            return Err(StoreError::io(&tmp_path, e));
        }
        if let Err(e) = fs::rename(&tmp_path, &final_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(StoreError::io(&final_path, e));
        }
        Ok(())
    }

    /// Read a session's `codex_rollout.json` sidecar.
    ///
    /// `Ok(None)` when absent (no rollout evidence: the adapter is off, the
    /// session is not Codex, or no `Stop` has run yet). A malformed file also
    /// degrades to `Ok(None)`: it is derived data and is rebuilt from the
    /// rollout on the next read, and a reader shows no rollout evidence meanwhile.
    pub fn read_codex_rollout(
        &self,
        session_id: &str,
    ) -> Result<Option<CodexRolloutEvidence>, StoreError> {
        validate_session_id(session_id)?;
        let path = self.session_dir(session_id).join(CODEX_ROLLOUT_FILE);
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(StoreError::io(&path, e)),
        };
        Ok(serde_json::from_slice(&bytes).ok())
    }

    /// Fingerprint a session's source logs without reading them in full.
    ///
    /// A missing log fingerprints as `exists: false`, so a summary written for a
    /// session whose log later appears is never mistaken for current.
    pub fn source_fingerprint(&self, session_id: &str) -> Result<SourceFingerprint, StoreError> {
        validate_session_id(session_id)?;
        let dir = self.session_dir(session_id);
        Ok(SourceFingerprint {
            events: fingerprint_file(&dir.join(EVENTS_FILE))?,
            raw: fingerprint_file(&dir.join(RAW_FILE))?,
        })
    }

    /// Atomically write (overwrite) a session's `summary.json` sidecar.
    ///
    /// The bytes are opaque to core: the CLI owns the summary schema and its
    /// validation. Written to a process-unique temp sibling and renamed into
    /// place, so a concurrent reader never sees a torn file and two writers never
    /// clobber each other's temp file. Unlike [`SessionStore::write_usage`] this
    /// never creates the session directory: a summary without a session is
    /// meaningless.
    pub fn write_summary_bytes(&self, session_id: &str, bytes: &[u8]) -> Result<(), StoreError> {
        validate_session_id(session_id)?;
        let dir = self.session_dir(session_id);
        let tmp_path = dir.join(format!("{SUMMARY_TMP_PREFIX}{}", std::process::id()));
        let final_path = dir.join(SUMMARY_FILE);
        if let Err(e) = write_private_temp(&tmp_path, bytes) {
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }
        if let Err(e) = fs::rename(&tmp_path, &final_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(StoreError::io(&final_path, e));
        }
        Ok(())
    }

    /// Read a session's `summary.json` sidecar bytes; `Ok(None)` when absent.
    pub fn read_summary_bytes(&self, session_id: &str) -> Result<Option<Vec<u8>>, StoreError> {
        validate_session_id(session_id)?;
        let path = self.session_dir(session_id).join(SUMMARY_FILE);
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StoreError::io(&path, e)),
        }
    }
}

/// Result of reading a session's declared task context sidecar (issue #99).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskDeclarationsRead {
    /// Declarations of a supported contract version, in file order.
    pub declarations: Vec<crate::task::TaskDeclaration>,
    /// Non-empty lines that could not be parsed (counted, never hidden).
    pub unreadable_lines: usize,
    /// Parsed lines of a contract version this build does not understand.
    pub unsupported_lines: usize,
}

impl SessionStore {
    /// Append one declared task context to an **existing** session's
    /// `task-context.jsonl` (owner-only on creation). Returns `Ok(false)`
    /// without writing when the session directory does not exist (a
    /// declaration never creates a session) or when the declaration repeats
    /// one already recorded: any identical `env` declaration, or the latest
    /// `bind` declaration. Event and raw logs are never touched.
    ///
    /// The repeat check and the append are not atomic: two concurrent
    /// appends (e.g. hooks of one session firing at once) can both write the
    /// same declaration line. That is harmless, because
    /// [`crate::task::resolve`] de-duplicates identical declarations.
    pub fn append_task_declaration(
        &self,
        session_id: &str,
        declaration: &crate::task::TaskDeclaration,
    ) -> Result<bool, StoreError> {
        validate_session_id(session_id)?;
        let dir = self.session_dir(session_id);
        if !dir.is_dir() {
            return Ok(false);
        }
        let existing = self.read_task_declarations(session_id)?;
        let repeated = match declaration.source {
            crate::task::DeclarationSource::Env => existing
                .declarations
                .iter()
                .any(|d| d.same_content(declaration)),
            crate::task::DeclarationSource::Bind => existing
                .declarations
                .iter()
                .rev()
                .find(|d| d.source == crate::task::DeclarationSource::Bind)
                .is_some_and(|d| d.same_content(declaration)),
        };
        if repeated {
            return Ok(false);
        }
        let path = dir.join(crate::task::TASK_CONTEXT_FILE);
        // Owner-only, and a torn last line is closed first so only that
        // fragment is lost (#97).
        let (mut file, mut mid_line) = open_append(&path)?;
        let line = jsonl_line(declaration, &mut mid_line)?;
        file.write_all(line.as_bytes())
            .map_err(|e| StoreError::io(&path, e))?;
        file.flush().map_err(|e| StoreError::io(&path, e))?;
        Ok(true)
    }

    /// Read a session's declared task context sidecar. A missing file reads as
    /// empty (no declaration: context `none`); unreadable and
    /// unsupported-version lines are counted, never silently dropped.
    pub fn read_task_declarations(
        &self,
        session_id: &str,
    ) -> Result<TaskDeclarationsRead, StoreError> {
        validate_session_id(session_id)?;
        let path = self
            .session_dir(session_id)
            .join(crate::task::TASK_CONTEXT_FILE);
        let (values, unreadable_lines) = read_jsonl::<serde_json::Value>(&path)?;
        let mut read = TaskDeclarationsRead {
            unreadable_lines,
            ..TaskDeclarationsRead::default()
        };
        for value in values {
            if value.get("v").and_then(serde_json::Value::as_u64)
                != Some(u64::from(crate::task::TASK_CONTEXT_VERSION))
            {
                read.unsupported_lines += 1;
                continue;
            }
            match serde_json::from_value(value) {
                Ok(declaration) => read.declarations.push(declaration),
                Err(_) => read.unreadable_lines += 1,
            }
        }
        Ok(read)
    }
}

/// Owner-only mode for directories the store creates (issue #98).
#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
/// Owner-only mode for files the store creates (issue #98).
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

/// Create `dir` and any missing parents. On Unix, directories created here are
/// owner-only (`0700`); directories that already exist keep their mode, so
/// existing user data is never re-permissioned silently. Elsewhere this is a
/// plain `create_dir_all`.
pub fn create_private_dir_all(dir: &Path) -> Result<(), StoreError> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(PRIVATE_DIR_MODE);
    }
    builder.create(dir).map_err(|e| StoreError::io(dir, e))
}

/// Options that create a file owner-only (`0600`) on Unix. The mode applies
/// only when the file is created; an existing file keeps its mode.
fn private_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(PRIVATE_FILE_MODE);
    }
    options
}

/// Write (create or truncate) `path` with `bytes`, creating it owner-only if
/// absent; an existing file keeps its mode. Callers that need atomic
/// replacement write a temp sibling with [`write_private_temp`] and rename it,
/// so the replacement carries the private mode.
pub fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let mut file = private_options()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map_err(|e| StoreError::io(path, e))?;
    file.write_all(bytes).map_err(|e| StoreError::io(path, e))?;
    file.flush().map_err(|e| StoreError::io(path, e))
}

/// Write a temp file that is renamed into place afterwards, always owner-only.
///
/// A leftover at `path` (from a crashed or older run) is removed first, so a
/// stale mode or a symlink planted there is never reused; on Unix the mode is
/// then also set explicitly to `0600` on the open handle, so the replacement
/// carries the private mode even if another writer recreated the name.
pub fn write_private_temp(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(StoreError::io(path, e)),
    }
    let mut file = private_options()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map_err(|e| StoreError::io(path, e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))
            .map_err(|e| StoreError::io(path, e))?;
    }
    file.write_all(bytes).map_err(|e| StoreError::io(path, e))?;
    file.flush().map_err(|e| StoreError::io(path, e))
}

/// Fingerprint one file: length, mtime, and an FNV-1a hash of its tail.
fn fingerprint_file(path: &Path) -> Result<FileFingerprint, StoreError> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(FileFingerprint {
                exists: false,
                len: 0,
                modified_unix_ns: None,
                tail_fnv1a: 0,
            })
        }
        Err(e) => return Err(StoreError::io(path, e)),
    };
    let metadata = file.metadata().map_err(|e| StoreError::io(path, e))?;
    let len = metadata.len();
    let modified_unix_ns = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_nanos()).ok());
    let tail_len = len.min(FINGERPRINT_TAIL_BYTES);
    let mut tail = Vec::with_capacity(usize::try_from(tail_len).unwrap_or(0));
    file.seek(SeekFrom::Start(len - tail_len))
        .map_err(|e| StoreError::io(path, e))?;
    file.take(tail_len)
        .read_to_end(&mut tail)
        .map_err(|e| StoreError::io(path, e))?;
    Ok(FileFingerprint {
        exists: true,
        len,
        modified_unix_ns,
        tail_fnv1a: fnv1a64(&tail),
    })
}

/// FNV-1a 64-bit hash. Deterministic across platforms and toolchains.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(FNV1A_OFFSET, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(FNV1A_PRIME)
    })
}

/// Whether `session_id` is a safe single path component (public form of the
/// internal guard). Lets callers pre-validate untrusted ids from hook payloads
/// and fall back gracefully instead of hitting a store error.
pub fn is_valid_session_id(session_id: &str) -> bool {
    validate_session_id(session_id).is_ok()
}

/// Ensure a session id is a single, ordinary path component (no separators, no
/// `.`/`..`, non-empty), so it cannot escape the sessions root. Session ids come
/// from external hook payloads, so this guards against path traversal.
fn validate_session_id(session_id: &str) -> Result<(), StoreError> {
    use std::path::Component;
    let mut components = Path::new(session_id).components();
    match (components.next(), components.next()) {
        // Exactly one normal component whose text matches the input verbatim.
        (Some(Component::Normal(only)), None) if only == session_id => Ok(()),
        _ => Err(StoreError::InvalidSessionId(session_id.to_string())),
    }
}

/// Parse a JSONL event file, skipping blank and unparseable lines.
fn read_events_file(events_path: &Path) -> Result<SessionRead, StoreError> {
    let (events, skipped_lines) = read_jsonl(events_path)?;
    Ok(SessionRead {
        events,
        skipped_lines,
    })
}

/// Shared JSONL walker: parse each non-empty line as `T`, counting (not
/// hiding) unparseable lines. A missing file reads as empty — every JSONL log
/// in the store shares this open/skip/count policy.
fn read_jsonl<T: serde::de::DeserializeOwned>(path: &Path) -> Result<(Vec<T>, usize), StoreError> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), 0)),
        Err(e) => return Err(StoreError::io(path, e)),
    };

    let mut items = Vec::new();
    let mut skipped_lines = 0;
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|e| StoreError::io(path, e))?;
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<T>(&line) {
            Ok(item) => items.push(item),
            Err(_) => skipped_lines += 1,
        }
    }
    Ok((items, skipped_lines))
}

/// Single-writer, append-only handle over one session's `events.jsonl`.
///
/// Holds the open file in append mode; each [`SessionWriter::append`] writes one
/// JSONL line and flushes. Only one writer per session should exist at a time.
#[derive(Debug)]
pub struct SessionWriter {
    events_path: PathBuf,
    file: File,
    /// The log ended without a newline when opened (a writer died mid-line).
    events_mid_line: bool,
    raw_path: PathBuf,
    raw_file: File,
    raw_mid_line: bool,
}

/// Open `path` for appending and report whether it currently ends mid-line.
///
/// A process killed during a write (an agent's hook timeout, a crash) can
/// leave a torn last line with no trailing newline. Appending straight after
/// it would glue the next record onto the fragment and corrupt *both*; the
/// writer instead starts its first record on a fresh line, so only the torn
/// fragment is lost (and counted as a corrupt line by readers).
fn open_append(path: &Path) -> Result<(File, bool), StoreError> {
    let mut file = private_options()
        .create(true)
        .append(true)
        .read(true)
        .open(path)
        .map_err(|e| StoreError::io(path, e))?;
    let len = file.metadata().map_err(|e| StoreError::io(path, e))?.len();
    if len == 0 {
        return Ok((file, false));
    }
    let mut last = [0u8; 1];
    read_byte_at(&mut file, len - 1, &mut last).map_err(|e| StoreError::io(path, e))?;
    Ok((file, last[0] != b'\n'))
}

/// Read one byte at `offset` without moving the append cursor's semantics:
/// a positional read on unix (one syscall per open, on the ingest hot path),
/// seek + read elsewhere.
#[cfg(unix)]
fn read_byte_at(file: &mut File, offset: u64, buf: &mut [u8; 1]) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
}

#[cfg(not(unix))]
fn read_byte_at(file: &mut File, offset: u64, buf: &mut [u8; 1]) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(buf)
}

/// Serialize one record as a JSONL line, starting on a fresh line when the
/// file was found to end mid-line. One `write_all` per record.
fn jsonl_line<T: Serialize>(record: &T, mid_line: &mut bool) -> Result<String, StoreError> {
    let body = serde_json::to_string(record)?;
    let mut line = String::with_capacity(body.len() + 2);
    if std::mem::take(mid_line) {
        line.push('\n');
    }
    line.push_str(&body);
    line.push('\n');
    Ok(line)
}

impl SessionWriter {
    /// Append one event as a single JSONL line and flush it to the OS.
    pub fn append(&mut self, event: &AgentEvent) -> Result<(), StoreError> {
        // Compact form guarantees a single line per event.
        let line = jsonl_line(event, &mut self.events_mid_line)?;
        self.file
            .write_all(line.as_bytes())
            .map_err(|e| StoreError::io(&self.events_path, e))?;
        self.file
            .flush()
            .map_err(|e| StoreError::io(&self.events_path, e))?;
        Ok(())
    }

    /// Append one raw source record as a single JSONL line and flush it. The
    /// verbatim payload lives in [`RawRecord::raw`]; serde escaping keeps it on
    /// one physical line even if the original payload spanned several.
    /// Returns the number of bytes appended (the line, its newline, and the
    /// leading newline that closes a torn last line, if any).
    pub fn append_raw(&mut self, record: &RawRecord) -> Result<u64, StoreError> {
        let line = jsonl_line(record, &mut self.raw_mid_line)?;
        self.raw_file
            .write_all(line.as_bytes())
            .map_err(|e| StoreError::io(&self.raw_path, e))?;
        self.raw_file
            .flush()
            .map_err(|e| StoreError::io(&self.raw_path, e))?;
        Ok(u64::try_from(line.len()).unwrap_or(u64::MAX))
    }

    /// Current byte length of the raw source log this writer appends to.
    pub fn raw_len(&self) -> Result<u64, StoreError> {
        self.raw_file
            .metadata()
            .map(|m| m.len())
            .map_err(|e| StoreError::io(&self.raw_path, e))
    }

    /// Path to the event log this writer appends to.
    pub fn events_path(&self) -> &Path {
        &self.events_path
    }

    /// Path to the raw source log this writer appends to.
    pub fn raw_path(&self) -> &Path {
        &self.raw_path
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Attribution, EventKind, Source, CONFIDENCE_CERTAIN};
    use serde_json::json;
    use tempfile::TempDir;

    const CREATED_TS: i64 = 1_700_000_000_000;

    fn event(session: &str, ts: i64, kind: EventKind) -> AgentEvent {
        AgentEvent::new(
            ts,
            session,
            Source::Hooks,
            kind,
            Attribution::Direct,
            CONFIDENCE_CERTAIN,
            json!({"tool_name": "Read"}),
        )
    }

    #[test]
    fn open_creates_session_dir_and_meta() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());

        let writer = store.open("sess-a", CREATED_TS).unwrap();

        let dir = tmp.path().join("sess-a");
        assert!(dir.is_dir());
        assert!(dir.join(META_FILE).is_file());
        assert_eq!(writer.events_path(), dir.join(EVENTS_FILE));

        let meta = store.read_meta("sess-a").unwrap();
        assert_eq!(
            meta,
            SessionMeta {
                v: SCHEMA_VERSION,
                session_id: "sess-a".to_string(),
                created_ts: CREATED_TS,
                agent: None,
            }
        );
    }

    #[test]
    fn append_then_read_returns_events_in_order() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let mut writer = store.open("sess-b", CREATED_TS).unwrap();

        let e1 = event("sess-b", 1, EventKind::SessionStart);
        let e2 = event("sess-b", 2, EventKind::ToolCall);
        writer.append(&e1).unwrap();
        writer.append(&e2).unwrap();

        let read = store.read("sess-b").unwrap();
        assert_eq!(read.skipped_lines, 0);
        assert_eq!(read.events, vec![e1, e2]);
    }

    #[test]
    fn torn_last_line_loses_only_the_fragment_not_the_next_record() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let good1 = event("sess-torn", 1, EventKind::ToolCall);
        let events_path;
        let raw_path;
        {
            let mut writer = store.open("sess-torn", CREATED_TS).unwrap();
            writer.append(&good1).unwrap();
            events_path = writer.events_path().to_path_buf();
            raw_path = writer.raw_path().to_path_buf();
        }
        // A writer killed mid-record leaves a fragment with no trailing newline.
        for path in [&events_path, &raw_path] {
            let mut file = OpenOptions::new().append(true).open(path).unwrap();
            file.write_all(b"{\"v\":1,\"ts\":2,\"sess").unwrap();
        }

        let good2 = event("sess-torn", 3, EventKind::ToolResult);
        let rec = RawRecord {
            v: SCHEMA_VERSION,
            ts: 3,
            session: "sess-torn".to_string(),
            raw_ref: "raw-1".to_string(),
            omitted_fields: Vec::new(),
            capture: None,
            lossy_utf8: false,
            raw: "{}".to_string(),
        };
        {
            let mut writer = store.open("sess-torn", CREATED_TS).unwrap();
            writer.append(&good2).unwrap();
            writer.append_raw(&rec).unwrap();
            // Only the first record after reopening needs the separator.
            writer.append(&good2).unwrap();
        }

        let read = store.read("sess-torn").unwrap();
        assert_eq!(read.events, vec![good1, good2.clone(), good2]);
        assert_eq!(read.skipped_lines, 1, "the torn fragment is counted");
        let raw = store.read_raw("sess-torn").unwrap();
        assert_eq!(raw.records, vec![rec]);
        assert_eq!(raw.skipped_lines, 1);
    }

    #[test]
    fn read_skips_corrupted_line_without_losing_subsequent_events() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let mut writer = store.open("sess-c", CREATED_TS).unwrap();

        let good1 = event("sess-c", 1, EventKind::Prompt);
        writer.append(&good1).unwrap();

        // Corrupt one line in the middle by writing raw garbage.
        {
            let mut raw = OpenOptions::new()
                .append(true)
                .open(writer.events_path())
                .unwrap();
            raw.write_all(b"{ this is not valid json\n").unwrap();
        }

        let good2 = event("sess-c", 2, EventKind::Stop);
        writer.append(&good2).unwrap();

        let read = store.read("sess-c").unwrap();
        assert_eq!(read.skipped_lines, 1);
        assert_eq!(read.events, vec![good1, good2]);
    }

    #[test]
    fn read_ignores_blank_lines() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let mut writer = store.open("sess-d", CREATED_TS).unwrap();
        let e = event("sess-d", 1, EventKind::ToolCall);
        writer.append(&e).unwrap();
        {
            let mut raw = OpenOptions::new()
                .append(true)
                .open(writer.events_path())
                .unwrap();
            raw.write_all(b"\n   \n").unwrap();
        }

        let read = store.read("sess-d").unwrap();
        assert_eq!(read.skipped_lines, 0);
        assert_eq!(read.events, vec![e]);
    }

    #[test]
    fn read_missing_session_returns_empty() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let read = store.read("nonexistent").unwrap();
        assert!(read.events.is_empty());
        assert_eq!(read.skipped_lines, 0);
    }

    #[test]
    fn rejects_path_traversal_session_ids() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        for bad in ["../escape", "a/b", "..", ".", "", "/abs", "nested/../x"] {
            let err = store.open(bad, CREATED_TS).unwrap_err();
            assert!(
                matches!(err, StoreError::InvalidSessionId(_)),
                "expected rejection for {bad:?}, got {err:?}"
            );
            assert!(store.read(bad).is_err());
            assert!(store.read_meta(bad).is_err());
        }
    }

    #[test]
    fn accepts_uuid_like_session_ids() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        assert!(store
            .open("9f8c1e2a-3b4d-4e5f-8a9b-0c1d2e3f4a5b", CREATED_TS)
            .is_ok());
    }

    #[test]
    fn append_raw_then_read_raw_round_trips_verbatim() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let mut writer = store.open("sess-raw", CREATED_TS).unwrap();

        // A payload with embedded newlines must survive as one JSONL line.
        let rec = RawRecord {
            v: SCHEMA_VERSION,
            ts: CREATED_TS,
            session: "sess-raw".to_string(),
            raw_ref: "raw-0".to_string(),
            omitted_fields: Vec::new(),
            capture: None,
            lossy_utf8: false,
            raw: "{\"a\":1,\n\"b\":\"x\\ny\"}".to_string(),
        };
        writer.append_raw(&rec).unwrap();

        let back = store.read_raw("sess-raw").unwrap();
        assert_eq!(back.skipped_lines, 0);
        assert_eq!(back.records, vec![rec]);
    }

    #[test]
    fn read_events_bytes_is_verbatim_and_none_when_the_log_is_absent() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        assert_eq!(store.read_events_bytes("absent").unwrap(), None);
        let mut writer = store.open("sess-bytes", CREATED_TS).unwrap();
        writer
            .append(&event("sess-bytes", 1, EventKind::Prompt))
            .unwrap();
        {
            let mut raw = OpenOptions::new()
                .append(true)
                .open(writer.events_path())
                .unwrap();
            raw.write_all(b"{ torn\n").unwrap();
        }
        let bytes = store.read_events_bytes("sess-bytes").unwrap().unwrap();
        assert_eq!(bytes, fs::read(writer.events_path()).unwrap());
        assert!(store.read_events_bytes("../escape").is_err());
    }

    #[test]
    fn read_raw_is_empty_for_new_session() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let read = store.read_raw("nope").unwrap();
        assert!(read.records.is_empty());
        assert_eq!(read.skipped_lines, 0);
    }

    #[test]
    fn read_raw_counts_corrupted_lines_instead_of_hiding_them() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let mut writer = store.open("sess-raw-bad", CREATED_TS).unwrap();
        let rec = RawRecord {
            v: SCHEMA_VERSION,
            ts: CREATED_TS,
            session: "sess-raw-bad".to_string(),
            raw_ref: "raw-0".to_string(),
            omitted_fields: Vec::new(),
            capture: None,
            lossy_utf8: false,
            raw: "{}".to_string(),
        };
        writer.append_raw(&rec).unwrap();
        {
            let mut raw = OpenOptions::new()
                .append(true)
                .open(writer.raw_path())
                .unwrap();
            raw.write_all(b"not a raw record\n").unwrap();
        }

        let read = store.read_raw("sess-raw-bad").unwrap();
        assert_eq!(read.records, vec![rec]);
        assert_eq!(read.skipped_lines, 1);
    }

    fn sample_usage(session: &str) -> SessionUsage {
        const LINE: &str = r#"{"type":"assistant","message":{"id":"m","model":"claude-fable-5","content":[],"usage":{"input_tokens":10,"output_tokens":20,"cache_creation_input_tokens":30,"cache_read_input_tokens":40}}}"#;
        crate::transcript::aggregate_transcript_usage(LINE, session)
    }

    #[test]
    fn write_usage_then_read_usage_round_trips() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let usage = sample_usage("sess-usage");

        store.write_usage(&usage).unwrap();

        let back = store.read_usage("sess-usage").unwrap();
        assert_eq!(back, Some(usage));
        // The sidecar exists and the temp file was renamed away.
        let dir = tmp.path().join("sess-usage");
        assert!(dir.join(USAGE_FILE).is_file());
        assert!(!dir.join(USAGE_TMP_FILE).exists());
    }

    #[test]
    fn write_usage_overwrites_previous_sidecar() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        store.write_usage(&sample_usage("sess-ow")).unwrap();
        // A second write of the same derived data must not accumulate.
        store.write_usage(&sample_usage("sess-ow")).unwrap();

        let back = store.read_usage("sess-ow").unwrap().unwrap();
        assert_eq!(back.per_model.len(), 1);
        assert_eq!(back.per_model[0].input_tokens, 10);
    }

    #[cfg(unix)]
    #[test]
    fn leftover_usage_temp_with_a_loose_mode_does_not_leak_into_the_sidecar() {
        use std::os::unix::fs::PermissionsExt;
        // Arrange: a crash-left temp file readable by everyone.
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let dir = tmp.path().join("sess-tmp");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(USAGE_TMP_FILE), b"stale").unwrap();
        fs::set_permissions(dir.join(USAGE_TMP_FILE), fs::Permissions::from_mode(0o644)).unwrap();

        // Act
        store.write_usage(&sample_usage("sess-tmp")).unwrap();

        // Assert
        let mode = fs::metadata(dir.join(USAGE_FILE))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, PRIVATE_FILE_MODE);
    }

    #[cfg(unix)]
    #[test]
    fn private_temp_replaces_a_leftover_symlink_instead_of_writing_through_it() {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join("target");
        fs::write(&target, b"keep").unwrap();
        let link = tmp.path().join("x.tmp");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        write_private_temp(&link, b"new").unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"keep");
        assert!(!fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(&link).unwrap(), b"new");
    }

    #[test]
    fn codex_rollout_sidecar_round_trips_and_degrades_when_corrupt() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::new(tmp.path());
        assert_eq!(store.read_codex_rollout("sess-cx").unwrap(), None);

        let mut evidence = CodexRolloutEvidence::new("sess-cx");
        evidence.cli_versions.push("0.177.3".into());
        store.write_codex_rollout(&evidence).unwrap();
        assert_eq!(store.read_codex_rollout("sess-cx").unwrap(), Some(evidence));

        fs::write(
            tmp.path().join("sess-cx").join(CODEX_ROLLOUT_FILE),
            "{ torn",
        )
        .unwrap();
        assert_eq!(store.read_codex_rollout("sess-cx").unwrap(), None);
        assert!(store.read_codex_rollout("../escape").is_err());
        assert!(store
            .write_codex_rollout(&CodexRolloutEvidence::new("../escape"))
            .is_err());
    }

    #[test]
    fn read_usage_is_none_when_absent() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        // Absent file == no claim, never an error and never zeroed totals.
        assert_eq!(store.read_usage("never-written").unwrap(), None);
    }

    #[test]
    fn read_usage_degrades_to_none_on_corrupted_file() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let dir = tmp.path().join("sess-bad-usage");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(USAGE_FILE), b"{ not valid json").unwrap();

        // Corrupted sidecar degrades gracefully rather than erroring the read.
        assert_eq!(store.read_usage("sess-bad-usage").unwrap(), None);
    }

    #[test]
    fn usage_read_write_reject_invalid_session_ids() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let mut bad = sample_usage("../escape");
        bad.session = "../escape".to_string();
        assert!(store.write_usage(&bad).is_err());
        assert!(store.read_usage("../escape").is_err());
    }

    #[test]
    fn list_sessions_is_empty_before_any_recording() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path().join("does-not-exist-yet"));
        assert!(store.list_sessions().unwrap().is_empty());
    }

    #[test]
    fn list_sessions_returns_opened_sessions_sorted() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        store.open("sess-c", CREATED_TS).unwrap();
        store.open("sess-a", CREATED_TS).unwrap();
        store.open("sess-b", CREATED_TS).unwrap();

        assert_eq!(
            store.list_sessions().unwrap(),
            vec!["sess-a", "sess-b", "sess-c"]
        );
    }

    #[test]
    fn list_sessions_ignores_stray_files() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        store.open("real-session", CREATED_TS).unwrap();
        fs::write(tmp.path().join("stray.txt"), b"not a session").unwrap();

        assert_eq!(store.list_sessions().unwrap(), vec!["real-session"]);
    }

    #[test]
    fn reopen_preserves_meta_and_appends() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());

        let mut w1 = store.open("sess-e", CREATED_TS).unwrap();
        w1.append(&event("sess-e", 1, EventKind::SessionStart))
            .unwrap();
        drop(w1);

        // Re-open with a different created_ts: original meta must be preserved.
        let mut w2 = store.open("sess-e", CREATED_TS + 999).unwrap();
        w2.append(&event("sess-e", 2, EventKind::Stop)).unwrap();

        let meta = store.read_meta("sess-e").unwrap();
        assert_eq!(meta.created_ts, CREATED_TS);

        let read = store.read("sess-e").unwrap();
        assert_eq!(read.events.len(), 2);
    }
    #[test]
    fn legacy_raw_path_hint_is_exposed_without_rewriting_store_lines() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let mut writer = store.open("legacy", CREATED_TS).unwrap();
        let mut event = event("legacy", CREATED_TS, EventKind::ToolResult);
        event.raw_event_ref = Some("raw-0".to_string());
        writer.append(&event).unwrap();
        writer
            .append_raw(&RawRecord {
                v: SCHEMA_VERSION,
                ts: CREATED_TS,
                session: "legacy".to_string(),
                raw_ref: "raw-0".to_string(),
                omitted_fields: Vec::new(),
                capture: None,
                lossy_utf8: false,
                raw: r#"{"transcript_path":"/home/user/.codex/sessions/example.jsonl"}"#
                    .to_string(),
            })
            .unwrap();
        let before = fs::read(writer.events_path()).unwrap();
        let read = store.read("legacy").unwrap();
        assert_eq!(
            read.events[0].agent,
            Some(crate::AgentIdentity {
                name: crate::AgentName::Codex,
                basis: crate::AgentBasis::Inferred
            })
        );
        assert_eq!(fs::read(writer.events_path()).unwrap(), before);
        assert_eq!(store.read_meta("legacy").unwrap().agent, None);
    }

    #[test]
    fn optional_meta_identity_is_compatible_with_legacy_metadata() {
        let legacy = r#"{"v":1,"session_id":"legacy","created_ts":100}"#;
        let meta: SessionMeta = serde_json::from_str(legacy).unwrap();
        assert_eq!(meta.agent, None);
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let identity = crate::AgentIdentity::configured(crate::AgentName::Codex);
        store
            .open_with_agent("codex", CREATED_TS, Some(identity))
            .unwrap();
        assert_eq!(store.read_meta("codex").unwrap().agent, Some(identity));
        #[derive(Deserialize)]
        struct LegacyMeta {
            v: u32,
            session_id: String,
            created_ts: i64,
        }
        let value = serde_json::to_string(&store.read_meta("codex").unwrap()).unwrap();
        let old_reader: LegacyMeta = serde_json::from_str(&value).unwrap();
        assert_eq!(old_reader.v, SCHEMA_VERSION);
        assert_eq!(old_reader.session_id, "codex");
        assert_eq!(old_reader.created_ts, CREATED_TS);
    }

    #[test]
    fn fingerprint_of_absent_session_marks_both_logs_missing() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());

        let fp = store.source_fingerprint("never-written").unwrap();

        assert!(!fp.events.exists);
        assert!(!fp.raw.exists);
        assert_eq!(fp.events.len, 0);
    }

    #[test]
    fn fingerprint_is_stable_without_writes_and_changes_on_append() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let mut writer = store.open("sess-fp", CREATED_TS).unwrap();
        writer
            .append(&event("sess-fp", CREATED_TS, EventKind::ToolCall))
            .unwrap();

        let first = store.source_fingerprint("sess-fp").unwrap();
        let again = store.source_fingerprint("sess-fp").unwrap();
        writer
            .append(&event("sess-fp", CREATED_TS + 1, EventKind::ToolCall))
            .unwrap();
        let after = store.source_fingerprint("sess-fp").unwrap();

        assert!(first.events.exists);
        assert_eq!(first, again);
        assert_ne!(first.events.len, after.events.len);
        assert_ne!(first.events.tail_fnv1a, after.events.tail_fnv1a);
    }

    #[test]
    fn fingerprint_detects_same_length_rewrite_by_tail_hash() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        store.open("sess-rw", CREATED_TS).unwrap();
        let path = tmp.path().join("sess-rw").join(EVENTS_FILE);
        fs::write(&path, "aaaa\n").unwrap();
        let before = store.source_fingerprint("sess-rw").unwrap();

        fs::write(&path, "bbbb\n").unwrap();
        let after = store.source_fingerprint("sess-rw").unwrap();

        assert_eq!(before.events.len, after.events.len);
        assert_ne!(before.events.tail_fnv1a, after.events.tail_fnv1a);
    }

    #[test]
    fn summary_bytes_round_trip_and_leave_no_temp_file() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        store.open("sess-sum", CREATED_TS).unwrap();

        assert_eq!(store.read_summary_bytes("sess-sum").unwrap(), None);
        store.write_summary_bytes("sess-sum", b"{\"v\":1}").unwrap();
        store.write_summary_bytes("sess-sum", b"{\"v\":2}").unwrap();

        assert_eq!(
            store.read_summary_bytes("sess-sum").unwrap().as_deref(),
            Some(&b"{\"v\":2}"[..])
        );
        let leftovers: Vec<_> = fs::read_dir(tmp.path().join("sess-sum"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(SUMMARY_TMP_PREFIX)
            })
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn summary_bytes_reject_unsafe_session_ids() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());

        assert!(matches!(
            store.write_summary_bytes("../escape", b"{}"),
            Err(StoreError::InvalidSessionId(_))
        ));
        assert!(matches!(
            store.source_fingerprint("a/b"),
            Err(StoreError::InvalidSessionId(_))
        ));
    }

    fn declaration(
        source: crate::task::DeclarationSource,
        task: &str,
    ) -> crate::task::TaskDeclaration {
        crate::task::DeclarationInput {
            task_id: Some(task.to_string()),
            ..Default::default()
        }
        .validate(source, 5)
    }

    #[test]
    fn task_declarations_never_create_a_session_and_repeats_are_skipped() {
        use crate::task::DeclarationSource::{Bind, Env};
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        assert!(!store
            .append_task_declaration("sess-t", &declaration(Env, "t1"))
            .unwrap());
        assert!(!tmp.path().join("sess-t").exists());

        store.open("sess-t", 1).unwrap();
        assert!(store
            .append_task_declaration("sess-t", &declaration(Env, "t1"))
            .unwrap());
        assert!(!store
            .append_task_declaration("sess-t", &declaration(Env, "t1"))
            .unwrap());
        assert!(store
            .append_task_declaration("sess-t", &declaration(Bind, "t1"))
            .unwrap());
        assert!(!store
            .append_task_declaration("sess-t", &declaration(Bind, "t1"))
            .unwrap());
        let read = store.read_task_declarations("sess-t").unwrap();
        assert_eq!(read.declarations.len(), 2);
        // The event and raw logs are untouched by declarations.
        assert!(store.read("sess-t").unwrap().events.is_empty());
        assert!(store.read_raw("sess-t").unwrap().records.is_empty());
    }

    #[test]
    fn task_declaration_sidecar_counts_unreadable_and_unsupported_lines() {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        store.open("sess-u", 1).unwrap();
        assert_eq!(
            store.read_task_declarations("sess-u").unwrap(),
            TaskDeclarationsRead::default()
        );
        fs::write(
            tmp.path()
                .join("sess-u")
                .join(crate::task::TASK_CONTEXT_FILE),
            "{\"v\":1,\"source\":\"env\",\"ts\":1,\"context\":{\"task_id\":\"t\"}}\n\
             not json\n{\"v\":2,\"source\":\"env\"}\n{\"v\":1,\"source\":\"nope\",\"ts\":1}\n",
        )
        .unwrap();
        let read = store.read_task_declarations("sess-u").unwrap();
        assert_eq!(read.declarations.len(), 1);
        assert_eq!(read.unreadable_lines, 2);
        assert_eq!(read.unsupported_lines, 1);
        assert!(matches!(
            store.read_task_declarations("../x"),
            Err(StoreError::InvalidSessionId(_))
        ));
    }
}
