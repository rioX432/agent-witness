//! Transcript bridge: trigger the best-effort transcript adapter at the edge.
//!
//! Hooks are canonical (ADR-0001). Once a turn ends (`Stop`) or the session
//! terminates (`SessionEnd`), the transcript file is complete, so this reads
//! exactly the `transcript_path` the hook payload carries — never a glob
//! (CLAUDE.md) — and hands its contents to the core [`Receiver`] as
//! supplementary `Observed` events.
//!
//! Isolation is the contract (issue #4): the transcript is a secondary source
//! and DEFAULT ON, but any failure here — disabled, wrong hook, missing path,
//! unreadable file, store error — is logged and swallowed. It must never break
//! or corrupt the canonical hooks-based recording.
//!
//! Codex sessions (issue #86): when the opt-in Codex rollout adapter is enabled
//! and the session is Codex (configured identity, or the home-relative
//! `~/.codex/` path hint when no identity was configured), the same
//! `transcript_path` is read by [`crate::codex_rollout`] instead of the Claude
//! transcript parser, which recognizes nothing in a rollout.

use agent_witness_core::{
    hooks, infer_agent_from_transcript, AgentIdentity, AgentName, Clock, Receiver,
};
use serde_json::Value;

/// Transcript ingestion is on unless explicitly disabled (`--no-transcript`).
pub const TRANSCRIPT_ENABLED_DEFAULT: bool = true;

/// Which secondary adapters run after a canonical hook record is persisted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdapterOptions {
    /// The transcript adapter master switch (`--no-transcript` turns it off,
    /// and with it every secondary adapter).
    pub transcript: bool,
    /// The opt-in Codex rollout adapter (`--codex-rollout`).
    pub codex_rollout: bool,
}

impl AdapterOptions {
    /// Transcript adapter as given; Codex rollout adapter at its default (off).
    pub const fn transcript_only(transcript: bool) -> Self {
        Self {
            transcript,
            codex_rollout: crate::codex_rollout::CODEX_ROLLOUT_ENABLED_DEFAULT,
        }
    }

    /// Whether the Codex rollout adapter may run.
    pub const fn codex_rollout_active(self) -> bool {
        self.transcript && self.codex_rollout
    }
}

/// A Codex session for routing purposes: configured identity wins; without one,
/// only the home-relative `~/.codex/` path hint counts (never payload shape).
fn is_codex(agent: Option<AgentIdentity>, transcript_path: &str) -> bool {
    match agent {
        Some(identity) => identity.name == AgentName::Codex,
        None => infer_agent_from_transcript(transcript_path)
            .is_some_and(|identity| identity.name == AgentName::Codex),
    }
}

/// If enabled and `payload` is a `Stop` or `SessionEnd` hook carrying a
/// `transcript_path`, read that file and ingest supplementary events. Errors
/// are isolated: logged to stderr, never propagated — canonical recording has
/// already completed by the time this runs.
pub fn ingest_on_stop(receiver: &mut Receiver, payload: &str, clock: &dyn Clock, enabled: bool) {
    ingest_on_stop_with(
        receiver,
        payload,
        clock,
        AdapterOptions::transcript_only(enabled),
        None,
    );
}

/// [`ingest_on_stop`] with explicit adapter options and the bridge-configured
/// producer identity (used to route Codex sessions to the rollout adapter).
pub fn ingest_on_stop_with(
    receiver: &mut Receiver,
    payload: &str,
    clock: &dyn Clock,
    options: AdapterOptions,
    agent: Option<AgentIdentity>,
) {
    if !options.transcript {
        return;
    }
    let value: Value = match serde_json::from_str(payload.trim()) {
        Ok(v) => v,
        Err(_) => return, // not JSON: the receiver already recorded it as an error event
    };
    // Only act at end-of-turn or session end, when the transcript is complete.
    let event_name = hooks::hook_event_name_of(&value);
    if event_name != Some(hooks::HOOK_STOP) && event_name != Some(hooks::HOOK_SESSION_END) {
        return;
    }
    let session = match hooks::session_id_of(&value) {
        Some(s) => s,
        None => return,
    };
    let path = match hooks::transcript_path_of(&value) {
        Some(p) => p,
        None => return,
    };

    if options.codex_rollout_active() && is_codex(agent, path) {
        match crate::codex_rollout::ingest_rollout(receiver.store(), session, path) {
            Ok(read) => {
                let stats = &read.evidence.stats;
                if read.lines_parsed > 0 {
                    eprintln!(
                        "agent-witness: codex rollout {session}: {} new line(s), {} outcome(s) \
                         total (unrecognized {}, unparseable {}, malformed {})",
                        read.lines_parsed,
                        read.evidence.outcomes.len(),
                        stats.skipped_unrecognized,
                        stats.skipped_unparseable,
                        stats.malformed,
                    );
                }
            }
            Err(e) => eprintln!("agent-witness: codex rollout read skipped ({session}): {e:#}"),
        }
        return;
    }

    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(e) => {
            eprintln!("agent-witness: transcript read skipped ({path}): {e}");
            return;
        }
    };
    match receiver.ingest_transcript(session, &content, clock) {
        Ok(out) => {
            if out.appended > 0
                || out.stats.skipped_unparseable > 0
                || out.stats.skipped_unrecognized > 0
            {
                eprintln!(
                    "agent-witness: transcript {session}: +{} event(s) \
                     (unparseable {}, unrecognized {}, duplicate {})",
                    out.appended,
                    out.stats.skipped_unparseable,
                    out.stats.skipped_unrecognized,
                    out.skipped_duplicates,
                );
            }
        }
        Err(e) => eprintln!("agent-witness: transcript ingest skipped ({session}): {e}"),
    }
}
