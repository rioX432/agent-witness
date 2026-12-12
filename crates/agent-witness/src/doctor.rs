//! `agent-witness doctor`: read-only capture-health diagnostics (#97).
//!
//! Answers "is recording working, and what can't it see?" from three sources:
//! the agents' hook configuration files (parsed with `init`'s ownership rule),
//! the daemon socket (a zero-byte connect, which the daemon ignores), and the
//! session store (read, never written; no summary sidecar is rebuilt).
//!
//! Honesty rules:
//! - Coverage is reported per event in one of five states (`not_configured`,
//!   `not_observed`, `observed`, `unsupported`, `unknown`) with counts. No
//!   percentage is printed; every count names its denominator.
//! - Nothing from an event payload is printed except hook names that are plain
//!   identifiers ([`safe_hook_name`]), session ids and timestamps.
//! - "Observed" means at least one event was recorded, nothing more. A
//!   configured hook that was never observed may simply not have fired yet.
//! - Documented hook-event lists are snapshots of the agents' docs on
//!   [`DOCS_CHECKED_ON`]; the agents may have added events since.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use agent_witness_core::{
    classify_raw, safe_hook_name, session_gaps, summarize, AgentName, EventKind, RawInputClass,
    SessionStore, Source, DEFAULT_LIVE_WINDOW_MS, DEFAULT_STALE_WAIT_MS, MAPPED_HOOK_EVENTS,
};
use anyhow::Result;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::init::{self, OwnHandler};
use crate::timefmt::{format_duration_ms, format_utc};

/// Version of the `doctor --json` document shape.
pub const DOCTOR_SCHEMA_VERSION: u32 = 1;
/// Date the documented hook-event lists below were checked against the docs.
pub const DOCS_CHECKED_ON: &str = "2026-12-11";
/// Hook events the Claude Code hooks reference lists (snapshot).
/// Source: <https://code.claude.com/docs/en/hooks>.
pub const CLAUDE_DOCUMENTED_EVENTS: &[&str] = &[
    "SessionStart",
    "Setup",
    "UserPromptSubmit",
    "UserPromptExpansion",
    "PreSkillShellCommand",
    "PreToolUse",
    "PermissionRequest",
    "PermissionDenied",
    "PostToolUse",
    "PostToolUseFailure",
    "PostToolBatch",
    "Notification",
    "MessageDisplay",
    "SubagentStart",
    "SubagentStop",
    "TaskCreated",
    "TaskCompleted",
    "Stop",
    "StopFailure",
    "Interrupt",
    "TeammateIdle",
    "InstructionsLoaded",
    "ConfigChange",
    "CwdChanged",
    "DirectoryAdded",
    "FileChanged",
    "WorktreeCreate",
    "WorktreeRemove",
    "PreCompact",
    "PostCompact",
    "PreModelSwitch",
    "PostModelSwitch",
    "Elicitation",
    "ElicitationResult",
    "SessionEnd",
];
/// Hook events the Codex hooks reference lists (snapshot).
/// Source: <https://learn.chatgpt.com/docs/hooks>.
pub const CODEX_DOCUMENTED_EVENTS: &[&str] = &[
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "PreModelRequest",
    "PostModelRequest",
    "PreCompact",
    "PostCompact",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "Interrupt",
];

const CLAUDE_DIR: &str = ".claude";
const CLAUDE_LOCAL_SETTINGS: &str = "settings.local.json";
const CODEX_HOOKS_FILE: &str = "hooks.json";
const CODEX_DIR: &str = ".codex";
const DISABLE_ALL_HOOKS: &str = "disableAllHooks";
const EXECUTABLE_NAME: &str = "agent-witness";
const FIELD_HOOK_EVENT_NAME: &str = "hook_event_name";
/// Unix permission bits that mark a file executable by anyone.
const EXECUTABLE_BITS: u32 = 0o111;

/// Everything `doctor` reads, resolved once at the edge so the gathering code
/// is testable against temporary directories.
#[derive(Debug, Clone)]
pub struct DoctorInputs {
    pub home: PathBuf,
    pub cwd: PathBuf,
    pub sessions_root: PathBuf,
    pub socket: PathBuf,
    /// `$CODEX_HOME`, if set and non-empty.
    pub codex_home: Option<PathBuf>,
    /// `$PATH`, used only to look for the `agent-witness` executable.
    pub path_env: Option<OsString>,
    pub now_ms: i64,
}

/// The whole diagnostic, serialized as `doctor --json`.
#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub doctor_schema: u32,
    pub agent_witness_version: &'static str,
    pub generated_at_ms: i64,
    pub docs_checked_on: &'static str,
    pub store: StoreHealth,
    pub ingest: IngestHealth,
    pub emit_executable: ExecutableCheck,
    pub agents: Vec<AgentHealth>,
    /// Hook events recorded without an agent identity (handlers registered
    /// before `--agent` existed, or a hand-written hook).
    pub unattributed: ObservedBucket,
    pub last_event: Option<LastEvent>,
    pub input_errors: InputErrors,
    pub corrupt_lines: CorruptLines,
    pub sessions: SessionHealth,
    /// One actionable line per problem found; empty when none was found.
    pub remediation: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StoreHealth {
    pub sessions_root: String,
    pub exists: bool,
    pub sessions: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SocketState {
    /// No file at the socket path.
    Absent,
    /// A connect to the socket succeeded. The kernel completes a connect from
    /// the listen backlog even while the daemon is busy, so this shows that a
    /// daemon is listening, not that it reads or acks in time.
    Accepting,
    /// A socket file exists but nothing accepts: a stale socket.
    Refused,
    /// Something other than a socket is at the path.
    NotASocket,
    /// The probe failed for another reason.
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IngestMode {
    /// `emit` forwards to the daemon and falls back to direct writes.
    DaemonWithDirectFallback,
    /// `emit` writes the store directly (no socket connect succeeded).
    DirectWrite,
}

#[derive(Debug, Clone, Serialize)]
pub struct IngestHealth {
    pub socket: String,
    pub socket_state: SocketState,
    /// The path `emit` would take right now. Which path past events took is
    /// not recorded.
    pub mode: IngestMode,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExecutableCheck {
    /// Whether an executable `agent-witness` is on this shell's `PATH`. The
    /// agent may run hooks with a different `PATH`.
    pub found_on_path: bool,
    pub path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigStatus {
    Read,
    Missing,
    Unreadable,
    ParseFailed,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfigFile {
    pub path: String,
    /// `user`, `project`, `project_local`, or `codex_home` / `init_default`.
    pub scope: &'static str,
    pub status: ConfigStatus,
    /// Error text for unreadable / unparseable files (no file content).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Events carrying an agent-witness handler in this file.
    pub events: Vec<String>,
    /// Events whose handler passes no `--agent` (identity recorded as unknown).
    pub without_agent_flag: Vec<String>,
    /// Events whose handler names a different agent.
    pub other_agent_flag: Vec<String>,
    /// `disableAllHooks: true` (Claude Code only).
    pub hooks_disabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageState {
    /// Mapped and documented, but no readable config registers our handler.
    NotConfigured,
    /// Configured, but no event of this type recorded for this agent.
    NotObserved,
    /// At least one event of this type recorded for this agent.
    Observed,
    /// Not documented for this agent, or not mapped by agent-witness.
    Unsupported,
    /// Cannot be decided: a config file could not be read, or the event was
    /// recorded only without an agent identity.
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
pub struct CoverageRow {
    pub event: String,
    pub state: CoverageState,
    /// Events of this type recorded for this agent.
    pub observed: usize,
    /// `Some(true/false)` from readable configs; `None` when undecidable.
    pub configured: Option<bool>,
    pub managed_by_init: bool,
    pub documented_by_agent: bool,
    pub mapped_by_agent_witness: bool,
    pub reason: &'static str,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CoverageCounts {
    /// Denominator: events agent-witness maps and the agent documents (or
    /// `init` manages).
    pub applicable_events: usize,
    pub observed: usize,
    pub not_observed: usize,
    pub not_configured: usize,
    pub unknown: usize,
    /// Not part of the denominator.
    pub unsupported: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct LastEvent {
    pub ts_ms: i64,
    pub session_id: String,
    pub kind: EventKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hook_event_name: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ObservedBucket {
    pub events: usize,
    pub last_event: Option<LastEvent>,
    /// Recorded hook events per event name (identifiers only).
    pub by_event: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentHealth {
    pub agent: AgentName,
    pub config_files: Vec<ConfigFile>,
    /// Version of agent-witness that wrote the hook entries; `init` does not
    /// record it, so this is always `null` today.
    pub writer_version: Option<String>,
    pub writer_version_note: &'static str,
    pub observed: ObservedBucket,
    /// Events whose identity came from a transcript-path hint, not `--agent`.
    pub inferred_identity_events: usize,
    pub coverage: Vec<CoverageRow>,
    pub coverage_counts: CoverageCounts,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct InputErrors {
    /// Hook inputs that were not valid UTF-8, stored as a lossy decoding
    /// marked `lossy_utf8` with an `error` event. Not classified further.
    pub lossy_utf8: usize,
    pub malformed_json: usize,
    pub not_an_object: usize,
    pub missing_field: usize,
    pub invalid_session_id: usize,
    /// Hook names recorded as unmapped `error` events, with counts.
    pub unmapped_hook_events: BTreeMap<String, usize>,
}

impl InputErrors {
    fn total(&self) -> usize {
        self.lossy_utf8
            + self.malformed_json
            + self.not_an_object
            + self.missing_field
            + self.invalid_session_id
            + self.unmapped_hook_events.values().sum::<usize>()
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CorruptLines {
    pub events_lines: usize,
    pub raw_lines: usize,
    pub sessions_affected: usize,
    /// Sessions whose `events.jsonl` or `raw.jsonl` could not be read at all
    /// (for example a permission error). Counted and skipped, so one bad
    /// session does not stop the run; their lines are not in the counts above.
    pub unreadable_sessions: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SessionHealth {
    pub stale_wait_threshold_ms: i64,
    /// Sessions waiting with no event for longer than the threshold
    /// (inferred; not reported as ended).
    pub stale_wait: Vec<String>,
    pub sessions_with_tool_calls_without_result: usize,
    pub tool_calls_without_result: usize,
    pub possible_duplicate_deliveries: usize,
    /// Sessions whose events are all transcript-derived.
    pub sessions_without_hook_events: usize,
}

/// Gather the report. Reads files and probes the socket; writes nothing.
pub fn run_doctor(inputs: &DoctorInputs) -> Result<DoctorReport> {
    let store = SessionStore::new(&inputs.sessions_root);
    let scan = scan_store(&store, inputs.now_ms)?;
    let socket_state = probe_socket(&inputs.socket);
    let mode = if socket_state == SocketState::Accepting {
        IngestMode::DaemonWithDirectFallback
    } else {
        IngestMode::DirectWrite
    };
    let claude_files = claude_config_files(&inputs.home, &inputs.cwd);
    let codex_files = codex_config_files(&inputs.home, &inputs.cwd, inputs.codex_home.as_deref());
    let agents = vec![
        agent_health(AgentName::ClaudeCode, claude_files, &scan),
        agent_health(AgentName::Codex, codex_files, &scan),
    ];
    let emit_executable = find_executable(inputs.path_env.as_deref());
    let mut report = DoctorReport {
        doctor_schema: DOCTOR_SCHEMA_VERSION,
        agent_witness_version: env!("CARGO_PKG_VERSION"),
        generated_at_ms: inputs.now_ms,
        docs_checked_on: DOCS_CHECKED_ON,
        store: StoreHealth {
            sessions_root: inputs.sessions_root.display().to_string(),
            exists: inputs.sessions_root.is_dir(),
            sessions: scan.sessions,
        },
        ingest: IngestHealth {
            socket: inputs.socket.display().to_string(),
            socket_state,
            mode,
        },
        emit_executable,
        agents,
        unattributed: scan.unattributed.clone(),
        last_event: scan.last_event.clone(),
        input_errors: scan.input_errors.clone(),
        corrupt_lines: scan.corrupt.clone(),
        sessions: scan.sessions_health.clone(),
        remediation: Vec::new(),
    };
    report.remediation = remediation(&report, inputs);
    Ok(report)
}

/// Facts read from the store.
#[derive(Debug, Clone, Default)]
struct StoreScan {
    sessions: usize,
    per_agent: BTreeMap<&'static str, ObservedBucket>,
    inferred_identity: BTreeMap<&'static str, usize>,
    unattributed: ObservedBucket,
    last_event: Option<LastEvent>,
    input_errors: InputErrors,
    corrupt: CorruptLines,
    sessions_health: SessionHealth,
}

fn agent_key(agent: AgentName) -> &'static str {
    agent.label()
}

fn newer(current: &Option<LastEvent>, candidate: &LastEvent) -> bool {
    current.as_ref().is_none_or(|c| candidate.ts_ms >= c.ts_ms)
}

fn scan_store(store: &SessionStore, now_ms: i64) -> Result<StoreScan> {
    let mut scan = StoreScan {
        sessions_health: SessionHealth {
            stale_wait_threshold_ms: DEFAULT_STALE_WAIT_MS,
            ..SessionHealth::default()
        },
        ..StoreScan::default()
    };
    for id in store.list_sessions()? {
        scan.sessions += 1;
        let (Ok(read), Ok(raw)) = (store.read(&id), store.read_raw(&id)) else {
            scan.corrupt.unreadable_sessions += 1;
            continue;
        };
        if read.skipped_lines + raw.skipped_lines > 0 {
            scan.corrupt.sessions_affected += 1;
        }
        scan.corrupt.events_lines += read.skipped_lines;
        scan.corrupt.raw_lines += raw.skipped_lines;

        for record in &raw.records {
            if record.lossy_utf8 {
                // The text is a lossy decoding; classifying it would describe
                // the replacement, not what the agent sent.
                scan.input_errors.lossy_utf8 += 1;
                continue;
            }
            match classify_raw(&record.raw) {
                RawInputClass::Mapped(_) => {}
                RawInputClass::Unmapped(name) => {
                    *scan
                        .input_errors
                        .unmapped_hook_events
                        .entry(name)
                        .or_default() += 1;
                }
                RawInputClass::MalformedJson => scan.input_errors.malformed_json += 1,
                RawInputClass::NotAnObject => scan.input_errors.not_an_object += 1,
                RawInputClass::MissingField(_) => scan.input_errors.missing_field += 1,
                RawInputClass::InvalidSessionId => scan.input_errors.invalid_session_id += 1,
            }
        }

        for event in read.events.iter().filter(|e| e.source == Source::Hooks) {
            let hook_event_name = event
                .payload
                .get(FIELD_HOOK_EVENT_NAME)
                .and_then(Value::as_str)
                .map(safe_hook_name);
            let last = LastEvent {
                ts_ms: event.ts,
                session_id: id.clone(),
                kind: event.kind,
                hook_event_name: hook_event_name.clone(),
            };
            if newer(&scan.last_event, &last) {
                scan.last_event = Some(last.clone());
            }
            let bucket = match event.agent {
                Some(identity) => {
                    if identity.basis == agent_witness_core::AgentBasis::Inferred {
                        *scan
                            .inferred_identity
                            .entry(agent_key(identity.name))
                            .or_default() += 1;
                    }
                    scan.per_agent.entry(agent_key(identity.name)).or_default()
                }
                None => &mut scan.unattributed,
            };
            bucket.events += 1;
            if newer(&bucket.last_event, &last) {
                bucket.last_event = Some(last);
            }
            if event.kind != EventKind::Error {
                if let Some(name) = hook_event_name {
                    *bucket.by_event.entry(name).or_default() += 1;
                }
            }
        }

        let gaps = session_gaps(&read.events);
        let health = &mut scan.sessions_health;
        if gaps.tool_calls_without_result > 0 {
            health.sessions_with_tool_calls_without_result += 1;
            health.tool_calls_without_result += gaps.tool_calls_without_result;
        }
        health.possible_duplicate_deliveries += gaps.possible_duplicate_deliveries;
        if gaps.no_hook_events {
            health.sessions_without_hook_events += 1;
        }
        let created_ts = store.read_meta(&id).ok().map(|m| m.created_ts);
        let activity = summarize(&id, created_ts, &read.events)
            .activity_within(now_ms, DEFAULT_LIVE_WINDOW_MS);
        if activity.stale_wait.is_some() {
            health.stale_wait.push(id.clone());
        }
    }
    Ok(scan)
}

/// Probe the daemon socket with a zero-byte connection: the daemon ignores a
/// connection that sends nothing, so this writes no record.
fn probe_socket(socket: &Path) -> SocketState {
    use std::os::unix::fs::FileTypeExt;
    let meta = match std::fs::symlink_metadata(socket) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return SocketState::Absent,
        Err(_) => return SocketState::Error,
    };
    if !meta.file_type().is_socket() {
        return SocketState::NotASocket;
    }
    match std::os::unix::net::UnixStream::connect(socket) {
        Ok(stream) => {
            drop(stream);
            SocketState::Accepting
        }
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => SocketState::Refused,
        Err(_) => SocketState::Error,
    }
}

fn find_executable(path_env: Option<&std::ffi::OsStr>) -> ExecutableCheck {
    use std::os::unix::fs::PermissionsExt;
    let found = path_env
        .into_iter()
        .flat_map(std::env::split_paths)
        .find_map(|dir| {
            let candidate = dir.join(EXECUTABLE_NAME);
            let meta = std::fs::metadata(&candidate).ok()?;
            (meta.is_file() && meta.permissions().mode() & EXECUTABLE_BITS != 0)
                .then_some(candidate)
        });
    ExecutableCheck {
        found_on_path: found.is_some(),
        path: found.map(|p| p.display().to_string()),
    }
}

fn claude_config_files(home: &Path, cwd: &Path) -> Vec<ConfigFile> {
    vec![
        read_config(
            &init::agent_settings_path(home, AgentName::ClaudeCode),
            "user",
        ),
        read_config(
            &init::agent_settings_path(cwd, AgentName::ClaudeCode),
            "project",
        ),
        read_config(
            &cwd.join(CLAUDE_DIR).join(CLAUDE_LOCAL_SETTINGS),
            "project_local",
        ),
    ]
}

fn codex_config_files(home: &Path, cwd: &Path, codex_home: Option<&Path>) -> Vec<ConfigFile> {
    let init_default = init::agent_settings_path(home, AgentName::Codex);
    let mut files = Vec::new();
    match codex_home {
        Some(dir) if dir.join(CODEX_HOOKS_FILE) != init_default => {
            files.push(read_config(&dir.join(CODEX_HOOKS_FILE), "codex_home"));
            files.push(read_config(&init_default, "init_default"));
        }
        _ => files.push(read_config(&init_default, "user")),
    }
    files.push(read_config(
        &cwd.join(CODEX_DIR).join(CODEX_HOOKS_FILE),
        "project",
    ));
    files
}

/// Read one config file without ever echoing its content.
fn read_config(path: &Path, scope: &'static str) -> ConfigFile {
    let mut file = ConfigFile {
        path: path.display().to_string(),
        scope,
        status: ConfigStatus::Read,
        reason: None,
        events: Vec::new(),
        without_agent_flag: Vec::new(),
        other_agent_flag: Vec::new(),
        hooks_disabled: false,
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            file.status = ConfigStatus::Missing;
            return file;
        }
        Err(e) => {
            file.status = ConfigStatus::Unreadable;
            file.reason = Some(e.kind().to_string());
            return file;
        }
    };
    if text.trim().is_empty() {
        return file;
    }
    let root: Map<String, Value> = match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => map,
        Ok(_) => {
            file.status = ConfigStatus::ParseFailed;
            file.reason = Some("not a JSON object".to_string());
            return file;
        }
        Err(e) => {
            file.status = ConfigStatus::ParseFailed;
            // serde reports line/column and a category, never the content.
            file.reason = Some(format!(
                "{:?} at line {} column {}",
                e.classify(),
                e.line(),
                e.column()
            ));
            return file;
        }
    };
    file.hooks_disabled = root.get(DISABLE_ALL_HOOKS).and_then(Value::as_bool) == Some(true);
    let handlers: Vec<OwnHandler> = init::own_handlers(&root);
    let mut events = BTreeSet::new();
    for handler in handlers {
        events.insert(handler.event.clone());
        match handler.agent_flag {
            None => file.without_agent_flag.push(handler.event),
            Some(flag) if !flag_matches_scope(&flag, path) => {
                file.other_agent_flag.push(handler.event)
            }
            Some(_) => {}
        }
    }
    file.events = events.into_iter().collect();
    file.without_agent_flag.sort();
    file.without_agent_flag.dedup();
    file.other_agent_flag.sort();
    file.other_agent_flag.dedup();
    file
}

/// Whether an `--agent` value fits the file it sits in (Claude settings vs
/// Codex hooks.json, told apart by file name).
fn flag_matches_scope(flag: &str, path: &Path) -> bool {
    let codex_file = path.file_name().is_some_and(|n| n == CODEX_HOOKS_FILE);
    let expected = if codex_file {
        AgentName::Codex
    } else {
        AgentName::ClaudeCode
    };
    flag == expected.label()
}

fn agent_health(agent: AgentName, config_files: Vec<ConfigFile>, scan: &StoreScan) -> AgentHealth {
    let documented = match agent {
        AgentName::ClaudeCode => CLAUDE_DOCUMENTED_EVENTS,
        AgentName::Codex => CODEX_DOCUMENTED_EVENTS,
    };
    let managed = init::managed_events(agent);
    let observed = scan
        .per_agent
        .get(agent_key(agent))
        .cloned()
        .unwrap_or_default();
    let readable: Vec<&ConfigFile> = config_files
        .iter()
        .filter(|f| matches!(f.status, ConfigStatus::Read))
        .collect();
    let any_broken = config_files.iter().any(|f| {
        matches!(
            f.status,
            ConfigStatus::Unreadable | ConfigStatus::ParseFailed
        )
    });

    let mut names: BTreeSet<&str> = BTreeSet::new();
    names.extend(MAPPED_HOOK_EVENTS.iter().copied());
    names.extend(documented.iter().copied());
    names.extend(observed.by_event.keys().map(String::as_str));

    let mut coverage = Vec::new();
    let mut counts = CoverageCounts::default();
    for name in names {
        let mapped = MAPPED_HOOK_EVENTS.contains(&name);
        let doc = documented.contains(&name);
        let is_managed = managed.contains(&name);
        let in_config = readable.iter().any(|f| f.events.iter().any(|e| e == name));
        let configured = if in_config {
            Some(true)
        } else if any_broken {
            None
        } else {
            Some(false)
        };
        let seen = observed.by_event.get(name).copied().unwrap_or(0);
        let unattributed = scan.unattributed.by_event.get(name).copied().unwrap_or(0);
        let (state, reason) = if !mapped {
            (CoverageState::Unsupported, "agent-witness does not map this hook event; it would be recorded as an unmapped error")
        } else if !doc && !is_managed && seen == 0 {
            (
                CoverageState::Unsupported,
                "not a documented hook event for this agent",
            )
        } else if seen > 0 {
            (
                CoverageState::Observed,
                "at least one event recorded for this agent",
            )
        } else if configured.is_none() {
            (CoverageState::Unknown, "a config file could not be read")
        } else if configured == Some(false) && unattributed > 0 {
            (
                CoverageState::Unknown,
                "recorded only without an agent identity",
            )
        } else if configured == Some(false) {
            if is_managed {
                (
                    CoverageState::NotConfigured,
                    "no agent-witness handler registered; `init` registers it",
                )
            } else {
                (
                    CoverageState::NotConfigured,
                    "no agent-witness handler registered; `init` does not register this event",
                )
            }
        } else if unattributed > 0 {
            (
                CoverageState::Unknown,
                "recorded only without an agent identity",
            )
        } else {
            (
                CoverageState::NotObserved,
                "configured, but no event recorded for this agent yet",
            )
        };
        match state {
            CoverageState::Observed => counts.observed += 1,
            CoverageState::NotObserved => counts.not_observed += 1,
            CoverageState::NotConfigured => counts.not_configured += 1,
            CoverageState::Unknown => counts.unknown += 1,
            CoverageState::Unsupported => counts.unsupported += 1,
        }
        coverage.push(CoverageRow {
            event: name.to_string(),
            state,
            observed: seen,
            configured,
            managed_by_init: is_managed,
            documented_by_agent: doc,
            mapped_by_agent_witness: mapped,
            reason,
        });
    }
    counts.applicable_events =
        counts.observed + counts.not_observed + counts.not_configured + counts.unknown;
    AgentHealth {
        agent,
        config_files,
        writer_version: None,
        writer_version_note:
            "init does not record which agent-witness version wrote the hook entries",
        observed,
        inferred_identity_events: scan
            .inferred_identity
            .get(agent_key(agent))
            .copied()
            .unwrap_or(0),
        coverage,
        coverage_counts: counts,
    }
}

fn configured_anywhere(agent: &AgentHealth) -> bool {
    agent
        .config_files
        .iter()
        .any(|f| matches!(f.status, ConfigStatus::Read) && !f.events.is_empty())
}

/// One actionable line per problem. Order: things that stop recording, then
/// partial coverage, then data problems.
fn remediation(report: &DoctorReport, inputs: &DoctorInputs) -> Vec<String> {
    let mut out = Vec::new();
    let any_configured = report.agents.iter().any(configured_anywhere);
    if !any_configured {
        out.push(
            "No agent-witness hooks are configured: run `agent-witness init` (Claude Code) \
             or `agent-witness init --codex` (Codex)."
                .to_string(),
        );
    }
    if any_configured && !report.emit_executable.found_on_path {
        out.push(format!(
            "`{EXECUTABLE_NAME}` was not found on this shell's PATH; hooks run `{EXECUTABLE_NAME} \
             emit` and fail to start without it. Install it or put it on the PATH the agent uses."
        ));
    }
    for agent in &report.agents {
        let label = agent.agent.label();
        for file in &agent.config_files {
            match file.status {
                ConfigStatus::ParseFailed => out.push(format!(
                    "{} is not valid JSON ({}); {label} may ignore it and `init` refuses to edit it. \
                     Fix the JSON, then re-run `agent-witness doctor`.",
                    file.path,
                    file.reason.as_deref().unwrap_or("parse error")
                )),
                ConfigStatus::Unreadable => out.push(format!(
                    "{} could not be read ({}); coverage for {label} is unknown.",
                    file.path,
                    file.reason.as_deref().unwrap_or("I/O error")
                )),
                _ => {}
            }
            if file.hooks_disabled {
                out.push(format!(
                    "{} sets `disableAllHooks: true`; Claude Code runs no hooks, so nothing is recorded.",
                    file.path
                ));
            }
            if !file.without_agent_flag.is_empty() {
                out.push(format!(
                    "{} has agent-witness handlers without `--agent`, so events record an unknown \
                     agent; re-run `agent-witness init{}`.",
                    file.path,
                    if agent.agent == AgentName::Codex {
                        " --codex"
                    } else {
                        ""
                    }
                ));
            }
            if !file.other_agent_flag.is_empty() {
                out.push(format!(
                    "{} has agent-witness handlers naming a different `--agent`; re-run `agent-witness init{}`.",
                    file.path,
                    if agent.agent == AgentName::Codex { " --codex" } else { "" }
                ));
            }
        }
        let configured = configured_anywhere(agent);
        let missing_managed: Vec<&str> = agent
            .coverage
            .iter()
            .filter(|row| row.managed_by_init && row.configured == Some(false))
            .map(|row| row.event.as_str())
            .collect();
        if configured && !missing_managed.is_empty() {
            out.push(format!(
                "{label}: {} of {} events `init` manages have no agent-witness handler ({}); \
                 re-run `agent-witness init{}`.",
                missing_managed.len(),
                agent.coverage.iter().filter(|r| r.managed_by_init).count(),
                missing_managed.join(", "),
                if agent.agent == AgentName::Codex {
                    " --codex"
                } else {
                    ""
                }
            ));
        }
        if agent.agent == AgentName::Codex && configured {
            out.push(
                "Codex skips new or changed hooks until they are trusted; review them with `/hooks` \
                 in Codex. Trust state is not readable here, and `[hooks]` / `[features]` in \
                 config.toml are not checked."
                    .to_string(),
            );
        }
    }
    if let Some(codex_home) = &inputs.codex_home {
        let init_default = init::agent_settings_path(&inputs.home, AgentName::Codex);
        if codex_home.join(CODEX_HOOKS_FILE) != init_default {
            out.push(format!(
                "CODEX_HOME is set to {}; Codex reads hooks from there, but `agent-witness init \
                 --codex` writes {}. Copy the agent-witness entries or unset CODEX_HOME.",
                codex_home.display(),
                init_default.display()
            ));
        }
    }
    match report.ingest.socket_state {
        SocketState::Refused => out.push(format!(
            "A socket file exists at {} but no daemon accepts: start `agent-witness watch` or \
             remove the file. Recording still works through direct writes.",
            report.ingest.socket
        )),
        SocketState::NotASocket => out.push(format!(
            "{} is not a socket; `agent-witness watch` cannot bind there. Recording still works \
             through direct writes.",
            report.ingest.socket
        )),
        _ => {}
    }
    if report.unattributed.events > 0 {
        out.push(format!(
            "{} recorded hook event(s) have no agent identity; they cannot count toward either \
             agent's coverage. Re-run `agent-witness init` (and `--codex`) so new events carry `--agent`.",
            report.unattributed.events
        ));
    }
    let errors = report.input_errors.total();
    if errors > 0 {
        let unmapped: usize = report.input_errors.unmapped_hook_events.values().sum();
        out.push(format!(
            "{errors} hook input(s) were recorded as `error` events ({unmapped} with an unmapped hook \
             name). A newer agent-witness may map them; malformed input points at a broken hook command."
        ));
    }
    if report.corrupt_lines.events_lines + report.corrupt_lines.raw_lines > 0 {
        out.push(format!(
            "{} corrupt line(s) in {} session(s) were skipped when reading (for example a write cut \
             short). The `corrupt` column of `agent-witness ls` shows the events.jsonl lines per \
             session; raw.jsonl lines are counted only here.",
            report.corrupt_lines.events_lines + report.corrupt_lines.raw_lines,
            report.corrupt_lines.sessions_affected
        ));
    }
    if report.corrupt_lines.unreadable_sessions > 0 {
        out.push(format!(
            "{} session(s) could not be read at all and were skipped, so the counts in this report \
             leave them out. Check the permissions of the session directories under {}.",
            report.corrupt_lines.unreadable_sessions, report.store.sessions_root
        ));
    }
    if !report.sessions.stale_wait.is_empty() {
        out.push(format!(
            "{} session(s) show stale_wait (inferred): a wait signal and no event for over {}. \
             They are not reported as ended; check the agent if one should still be running.",
            report.sessions.stale_wait.len(),
            format_duration_ms(report.sessions.stale_wait_threshold_ms)
        ));
    }
    if report.sessions.possible_duplicate_deliveries > 0 {
        out.push(format!(
            "{} tool hook event(s) were recorded twice with the same tool_use_id (possible \
             duplicate delivery after a lost daemon ack); counts in reports may include them.",
            report.sessions.possible_duplicate_deliveries
        ));
    }
    out
}

/// Serialize as pretty JSON with a trailing newline.
pub fn to_json(report: &DoctorReport) -> Result<String, serde_json::Error> {
    let mut out = serde_json::to_string_pretty(report)?;
    out.push('\n');
    Ok(out)
}

/// The serde (snake_case) name of a unit enum value, for text output.
fn snake<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn push(out: &mut String, line: &str) {
    out.push_str(line);
    out.push('\n');
}

fn last_event_phrase(last: &Option<LastEvent>) -> String {
    match last {
        None => "none recorded".to_string(),
        Some(last) => format!(
            "{} · session {} · {}",
            format_utc(last.ts_ms),
            last.session_id,
            last.hook_event_name
                .clone()
                .unwrap_or_else(|| format!("({})", snake(&last.kind)))
        ),
    }
}

fn config_status_phrase(file: &ConfigFile) -> String {
    match file.status {
        ConfigStatus::Read if file.events.is_empty() => {
            "read, no agent-witness handlers".to_string()
        }
        ConfigStatus::Read => format!(
            "read, agent-witness handlers on {} event(s)",
            file.events.len()
        ),
        ConfigStatus::Missing => "missing".to_string(),
        ConfigStatus::Unreadable => {
            format!("unreadable ({})", file.reason.as_deref().unwrap_or(""))
        }
        ConfigStatus::ParseFailed => {
            format!("not valid JSON ({})", file.reason.as_deref().unwrap_or(""))
        }
    }
}

/// Human-readable rendering of the same data as [`to_json`].
pub fn to_text(report: &DoctorReport) -> String {
    let mut out = String::new();
    push(
        &mut out,
        &format!(
            "agent-witness doctor {} (read-only; observed facts and inferences are labelled)",
            report.agent_witness_version
        ),
    );
    push(&mut out, "");
    push(&mut out, "Store");
    push(
        &mut out,
        &format!(
            "  sessions root: {} ({}, {} session(s))",
            report.store.sessions_root,
            if report.store.exists {
                "exists"
            } else {
                "not created yet"
            },
            report.store.sessions
        ),
    );
    let mode = match report.ingest.mode {
        IngestMode::DaemonWithDirectFallback => {
            "socket connect succeeded (a daemon is listening; not proof it answers in time), \
             direct-write fallback"
        }
        IngestMode::DirectWrite => {
            "direct write (no socket connect succeeded); recording does not need one"
        }
    };
    push(&mut out, &format!("  ingest: {mode}"));
    push(
        &mut out,
        &format!(
            "  socket: {} ({})",
            report.ingest.socket,
            snake(&report.ingest.socket_state)
        ),
    );
    push(
        &mut out,
        &format!(
            "  emit executable on PATH: {}",
            report
                .emit_executable
                .path
                .as_deref()
                .unwrap_or("not found")
        ),
    );
    push(
        &mut out,
        &format!("  last event: {}", last_event_phrase(&report.last_event)),
    );
    for agent in &report.agents {
        push(&mut out, "");
        push(&mut out, agent.agent.label());
        for file in &agent.config_files {
            push(
                &mut out,
                &format!(
                    "  config ({}): {} — {}",
                    file.scope,
                    file.path,
                    config_status_phrase(file)
                ),
            );
        }
        push(
            &mut out,
            &format!("  written by: unknown ({})", agent.writer_version_note),
        );
        push(
            &mut out,
            &format!(
                "  last event: {} ({} event(s) recorded)",
                last_event_phrase(&agent.observed.last_event),
                agent.observed.events
            ),
        );
        let c = &agent.coverage_counts;
        push(
            &mut out,
            &format!(
                "  coverage over {} applicable hook events: {} observed, {} not_observed, {} not_configured, {} unknown",
                c.applicable_events, c.observed, c.not_observed, c.not_configured, c.unknown
            ),
        );
        for state in [
            CoverageState::Observed,
            CoverageState::NotObserved,
            CoverageState::NotConfigured,
            CoverageState::Unknown,
            CoverageState::Unsupported,
        ] {
            let names: Vec<&str> = agent
                .coverage
                .iter()
                .filter(|row| row.state == state)
                .map(|row| row.event.as_str())
                .collect();
            if names.is_empty() {
                continue;
            }
            let label = snake(&state);
            push(&mut out, &format!("    {label:<15} {}", names.join(", ")));
        }
    }
    push(&mut out, "");
    push(&mut out, "Input and storage problems");
    let e = &report.input_errors;
    push(
        &mut out,
        &format!(
            "  not UTF-8 {} · malformed JSON {} · not an object {} · missing field {} · invalid session id {}",
            e.lossy_utf8, e.malformed_json, e.not_an_object, e.missing_field, e.invalid_session_id
        ),
    );
    if e.unmapped_hook_events.is_empty() {
        push(&mut out, "  unmapped hook events: none recorded");
    } else {
        let list: Vec<String> = e
            .unmapped_hook_events
            .iter()
            .map(|(name, n)| format!("{name} ×{n}"))
            .collect();
        push(
            &mut out,
            &format!("  unmapped hook events: {}", list.join(", ")),
        );
    }
    push(
        &mut out,
        &format!(
            "  corrupt lines: {} in events.jsonl, {} in raw.jsonl, across {} session(s); unreadable sessions: {}",
            report.corrupt_lines.events_lines,
            report.corrupt_lines.raw_lines,
            report.corrupt_lines.sessions_affected,
            report.corrupt_lines.unreadable_sessions
        ),
    );
    if report.unattributed.events > 0 {
        push(
            &mut out,
            &format!(
                "  hook events without agent identity: {}",
                report.unattributed.events
            ),
        );
    }
    push(&mut out, "");
    push(&mut out, "Sessions");
    let s = &report.sessions;
    push(
        &mut out,
        &format!(
            "  stale_wait (inferred, no event for over {}): {}",
            format_duration_ms(s.stale_wait_threshold_ms),
            if s.stale_wait.is_empty() {
                "none".to_string()
            } else {
                s.stale_wait.join(", ")
            }
        ),
    );
    push(
        &mut out,
        &format!(
            "  tool calls without a recorded result (missing, not failed): {} in {} session(s)",
            s.tool_calls_without_result, s.sessions_with_tool_calls_without_result
        ),
    );
    push(
        &mut out,
        &format!(
            "  possible duplicate deliveries: {}",
            s.possible_duplicate_deliveries
        ),
    );
    push(&mut out, "");
    if report.remediation.is_empty() {
        push(
            &mut out,
            "No problems found in what doctor checks. This does not mean capture is complete.",
        );
    } else {
        push(&mut out, "Remediation");
        for line in &report.remediation {
            push(&mut out, &format!("  - {line}"));
        }
    }
    out
}
