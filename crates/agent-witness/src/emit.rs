//! `agent-witness emit`: the hooks bridge.
//!
//! Invoked by Claude Code as a hook command. It reads one hook payload on stdin
//! (the canonical record, ADR-0001) and forwards it to the `watch` daemon over a
//! unix socket. If no daemon is listening — or the daemon fails to confirm
//! persistence — it falls back to writing directly to the session store, so
//! recording works with **no daemon required** (Zero-friction adoption).
//!
//! Protocol: one `emit` invocation == one hook == one payload == one
//! connection. The whole payload is sent, the write side is shut down, and the
//! daemon replies with a single [`ACK_BYTE`] **after** it has persisted the
//! record. No ack (connection refused, daemon died mid-send, store error on the
//! daemon side) triggers the direct-store fallback. Delivery is therefore
//! at-least-once: a record can be duplicated in the rare ack-lost case, but is
//! never silently lost — the right trade-off for an audit log.

use std::path::Path;
use std::time::Duration;

use agent_witness_core::{AgentIdentity, Receiver, SessionStore, SystemClock};
use anyhow::Result;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

/// Byte the daemon sends once the payload is durably persisted (ASCII ACK).
pub const ACK_BYTE: u8 = 0x06;
// An old daemon must not acknowledge an envelope it mistook for raw hook JSON.
const IDENTIFIED_ACK_BYTE: u8 = 0x07;
const ENVELOPE_PREFIX: &str = "agent-witness-emit-v1\n";

#[derive(serde::Serialize, serde::Deserialize)]
struct Envelope {
    agent: AgentIdentity,
    payload: String,
}

pub(crate) fn decode_message(message: &str) -> Result<(String, Option<AgentIdentity>, u8)> {
    match message.strip_prefix(ENVELOPE_PREFIX) {
        Some(json) => {
            let envelope: Envelope = serde_json::from_str(json)?;
            Ok((envelope.payload, Some(envelope.agent), IDENTIFIED_ACK_BYTE))
        }
        None => Ok((message.to_string(), None, ACK_BYTE)),
    }
}

/// Upper bound on the whole daemon exchange (connect, send, ack) before `emit`
/// falls back to writing the store itself. The agent applies its own hook
/// timeout on top (600 s by default for most Claude Code and Codex hooks);
/// this keeps a wedged daemon from stalling the agent for that long.
const FORWARD_DEADLINE: Duration = Duration::from_secs(5);

/// Forward deadline for hooks whose documented time budget is short:
/// Claude Code gives `SessionEnd` hooks a shared 1.5 s budget, and Codex gives
/// `SessionEnd` and `Interrupt` 1 s by default (docs checked 2026-12-11). The
/// fallback write must still fit inside that budget after a stalled daemon.
const SHORT_BUDGET_FORWARD_DEADLINE: Duration = Duration::from_millis(250);

/// Hook events whose agents document a short default timeout.
const SHORT_BUDGET_HOOKS: &[&str] = &["SessionEnd", "Interrupt"];

/// The forward deadline for one payload, chosen by its `hook_event_name`.
/// Unparseable payloads get the normal deadline.
pub fn forward_deadline_for(payload: &str) -> Duration {
    let short = serde_json::from_str::<serde_json::Value>(payload)
        .ok()
        .and_then(|hook| {
            agent_witness_core::hooks::hook_event_name_of(&hook)
                .map(|name| SHORT_BUDGET_HOOKS.contains(&name))
        })
        .unwrap_or(false);
    if short {
        SHORT_BUDGET_FORWARD_DEADLINE
    } else {
        FORWARD_DEADLINE
    }
}

/// Which path a payload took — surfaced for tests and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmitOutcome {
    /// Forwarded to a running `watch` daemon, which acked persistence.
    Forwarded,
    /// No daemon ack (absent, crashed, or store failure); written straight to
    /// the session store by this process.
    Fallback,
}

/// Forward `payload` to the daemon, or fall back to the store when the daemon
/// does not confirm persistence. Every failure mode after `connect` (send
/// error, missing/timed-out ack) also falls back, so a hook record is never
/// lost as long as the local store is writable.
///
/// `transcript_enabled` gates the best-effort transcript adapter on the fallback
/// path only; when the daemon acks, the `watch` server owns transcript ingest.
pub async fn run_emit(
    socket: &Path,
    sessions_root: &Path,
    payload: String,
    transcript_enabled: bool,
) -> Result<EmitOutcome> {
    run_emit_with_agent(socket, sessions_root, payload, transcript_enabled, None).await
}

/// Transport producer configuration separately so raw hook bytes remain unchanged.
pub async fn run_emit_with_agent(
    socket: &Path,
    sessions_root: &Path,
    payload: String,
    transcript_enabled: bool,
    agent: Option<AgentIdentity>,
) -> Result<EmitOutcome> {
    let (message, ack) = match agent {
        Some(agent) => (
            format!(
                "{ENVELOPE_PREFIX}{}",
                serde_json::to_string(&Envelope {
                    agent,
                    payload: payload.clone()
                })?
            ),
            IDENTIFIED_ACK_BYTE,
        ),
        None => (payload.clone(), ACK_BYTE),
    };
    let deadline = forward_deadline_for(&payload);
    let forwarded = tokio::time::timeout(deadline, forward(socket, &message, ack))
        .await
        .unwrap_or_else(|_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "daemon exchange exceeded the forward deadline",
            ))
        });
    match forwarded {
        Ok(()) => Ok(EmitOutcome::Forwarded),
        Err(_) => {
            fallback(sessions_root, &payload, transcript_enabled, agent)?;
            Ok(EmitOutcome::Fallback)
        }
    }
}

/// Send the payload and wait for the persistence ack. Any error means the
/// daemon did not confirm the record. The caller bounds the whole exchange
/// with a deadline: a daemon that accepts but never reads would otherwise
/// block `write_all` on a large payload indefinitely.
async fn forward(socket: &Path, payload: &str, expected_ack: u8) -> std::io::Result<()> {
    let mut stream = UnixStream::connect(socket).await?;
    stream.write_all(payload.as_bytes()).await?;
    // Half-close: signals end-of-message so the server's read-to-EOF completes.
    stream.shutdown().await?;

    let mut ack = [0u8; 1];
    let read = stream.read(&mut ack).await?;
    if read == 1 && ack[0] == expected_ack {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "daemon closed without acking persistence",
        ))
    }
}

/// Write the payload directly to the store (no daemon). Uses the wall clock at
/// the edge; the normalizer it drives stays clock-free. After the canonical hook
/// record lands, best-effort transcript ingest and the digest summary refresh
/// run (on `Stop` / `SessionEnd`); their failures are isolated and never fail
/// this hook.
fn fallback(
    sessions_root: &Path,
    payload: &str,
    transcript_enabled: bool,
    agent: Option<AgentIdentity>,
) -> Result<()> {
    let mut receiver = Receiver::new(SessionStore::new(sessions_root));
    receiver.ingest_with_agent(payload, &SystemClock, agent)?;
    crate::transcript::ingest_on_stop(&mut receiver, payload, &SystemClock, transcript_enabled);
    // Last, so the digest sidecar covers the transcript events just appended.
    crate::summary::refresh_on_stop(receiver.store(), payload);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_witness_core::AgentName;

    #[test]
    fn identified_envelope_preserves_verbatim_payload_and_requires_distinct_ack() {
        let payload = "{ \"session_id\": \"example\" }\n";
        let agent = AgentIdentity::configured(AgentName::Codex);
        let wire = format!(
            "{ENVELOPE_PREFIX}{}",
            serde_json::to_string(&Envelope {
                agent,
                payload: payload.to_string()
            })
            .unwrap()
        );
        assert_eq!(
            decode_message(&wire).unwrap(),
            (payload.to_string(), Some(agent), IDENTIFIED_ACK_BYTE)
        );
        assert_ne!(IDENTIFIED_ACK_BYTE, ACK_BYTE);
    }

    #[test]
    fn short_budget_hooks_get_the_short_forward_deadline() {
        for name in SHORT_BUDGET_HOOKS {
            let payload = format!(r#"{{"session_id":"s","hook_event_name":"{name}"}}"#);
            assert_eq!(
                forward_deadline_for(&payload),
                SHORT_BUDGET_FORWARD_DEADLINE
            );
        }
        for payload in [
            r#"{"session_id":"s","hook_event_name":"PreToolUse"}"#,
            "{ not json",
            "",
        ] {
            assert_eq!(forward_deadline_for(payload), FORWARD_DEADLINE);
        }
        assert!(SHORT_BUDGET_FORWARD_DEADLINE < Duration::from_secs(1));
    }

    #[test]
    fn legacy_wire_payload_is_not_reserialized_or_attributed_by_shape() {
        let payload = "{ \"turn_id\":\"codex-looking\" }\n";
        assert_eq!(
            decode_message(payload).unwrap(),
            (payload.to_string(), None, ACK_BYTE)
        );
        assert!(decode_message(&format!("{ENVELOPE_PREFIX}invalid-json")).is_err());
    }
}
