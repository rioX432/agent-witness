//! `agent-witness export`: an explicit, content-minimized session export
//! (issue #98).
//!
//! Export writes to stdout only; nothing is uploaded. By default every event's
//! payload is reduced to the same metadata allowlist as the `minimal` capture
//! profile ([`agent_witness_core::capture`]), whatever profile recorded it, and
//! each event names what was omitted. `--full` is an explicit opt-in that emits
//! every recorded event as stored plus the raw source records, which can carry
//! prompts, commands, file contents, tool output and final messages.

use agent_witness_core::capture::{self, CAPTURE_MINIMAL_V1};
use agent_witness_core::{session_agent, AgentEvent, AgentIdentity, RawRecord, SessionStore};
use anyhow::Result;
use serde::Serialize;

/// Version of the export document shape.
pub const EXPORT_VERSION: u32 = 1;
/// `content` value of a default export.
const CONTENT_MINIMIZED: &str = "minimized";
/// `content` value of a `--full` export.
const CONTENT_FULL: &str = "full";
const NOTICE_MINIMIZED: &str = "Allowlisted metadata only (minimal-v1): content fields \
     (prompts, tool input other than file paths, tool output, error text, final messages, \
     transcript prose) are omitted and named per event. Kept paths, cwd, ids and tool names \
     can still be sensitive. Minimization is best effort, not a guarantee.";
const NOTICE_FULL: &str = "Full export: contains everything recorded, which can include \
     prompts, commands, file contents, tool output, final messages and credentials an agent \
     handled. Inspect it before sharing.";

/// One exported session.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionExport {
    /// Export document version.
    pub export_version: u32,
    /// Session id.
    pub session_id: String,
    /// `minimized` (default) or `full`.
    pub content: &'static str,
    /// Allowlist applied to a minimized export.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowlist: Option<&'static str>,
    /// What the document contains and its residual risk.
    pub notice: &'static str,
    /// Session producer, when known.
    pub agent: Option<AgentIdentity>,
    /// Unreadable event lines skipped (honesty surface).
    pub skipped_lines: usize,
    /// Events in file order.
    pub events: Vec<AgentEvent>,
    /// Raw source records (`--full` only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_records: Option<Vec<RawRecord>>,
    /// Unreadable raw lines skipped (`--full` only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_skipped_lines: Option<usize>,
}

/// Build the export for `session_id`. `full` must come from an explicit flag.
pub fn build_export(store: &SessionStore, session_id: &str, full: bool) -> Result<SessionExport> {
    let read = store.read(session_id)?;
    let agent = session_agent(&read.events);
    if full {
        let raw = store.read_raw(session_id)?;
        return Ok(SessionExport {
            export_version: EXPORT_VERSION,
            session_id: session_id.to_string(),
            content: CONTENT_FULL,
            allowlist: None,
            notice: NOTICE_FULL,
            agent,
            skipped_lines: read.skipped_lines,
            events: read.events,
            raw_records: Some(raw.records),
            raw_skipped_lines: Some(raw.skipped_lines),
        });
    }
    let events = read
        .events
        .into_iter()
        .map(|mut event| {
            capture::minimize_event(&mut event, CAPTURE_MINIMAL_V1);
            event
        })
        .collect();
    Ok(SessionExport {
        export_version: EXPORT_VERSION,
        session_id: session_id.to_string(),
        content: CONTENT_MINIMIZED,
        allowlist: Some(CAPTURE_MINIMAL_V1),
        notice: NOTICE_MINIMIZED,
        agent,
        skipped_lines: read.skipped_lines,
        events,
        raw_records: None,
        raw_skipped_lines: None,
    })
}

/// Serialize an export as pretty JSON with a trailing newline.
pub fn to_json(export: &SessionExport) -> Result<String> {
    let mut json = serde_json::to_string_pretty(export)?;
    json.push('\n');
    Ok(json)
}
