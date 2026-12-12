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
//!
//! A short-budget hook (`SessionEnd`, `Interrupt`) whose 250 ms deadline ends
//! while a connected daemon is still busy is the common duplicate case: the
//! daemon later records the queued payload too. Its fallback writes the hook
//! record only and leaves transcript ingest and the summary refresh to that
//! daemon, so the two never run them concurrently (`docs/capture-health.md`).

use std::path::Path;
use std::time::Duration;

use agent_witness_core::{AgentIdentity, CaptureProfile, Receiver, SessionStore, SystemClock};
use anyhow::Result;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

use crate::transcript::AdapterOptions;

/// Byte the daemon sends once the payload is durably persisted (ASCII ACK).
pub const ACK_BYTE: u8 = 0x06;
// An old daemon must not acknowledge an envelope it mistook for raw hook JSON.
const IDENTIFIED_ACK_BYTE: u8 = 0x07;
// Nor may a daemon that predates `lossy_utf8` acknowledge a lossy payload it
// would store without the marker: it would answer IDENTIFIED_ACK_BYTE.
const LOSSY_ACK_BYTE: u8 = 0x08;
const ENVELOPE_PREFIX: &str = "agent-witness-emit-v1\n";

#[derive(serde::Serialize, serde::Deserialize)]
struct Envelope {
    // Absent only on a lossy payload sent without `--agent`; a daemon that
    // predates `lossy_utf8` then fails to parse the envelope and sends no ack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent: Option<AgentIdentity>,
    payload: String,
    /// Stdin was not valid UTF-8; `payload` is its lossy decoding.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    lossy_utf8: bool,
}

/// One bridge message as the daemon decoded it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Decoded {
    pub payload: String,
    pub agent: Option<AgentIdentity>,
    /// The hook's stdin was not valid UTF-8 and `payload` is lossy.
    pub lossy_utf8: bool,
    /// The byte to answer once the payload is persisted.
    pub ack: u8,
}

/// Decode the bytes of one bridge connection. An envelope is always valid
/// UTF-8; bytes that are not are a raw payload, decoded lossily and marked.
pub(crate) fn decode_message(message: &[u8]) -> Result<Decoded> {
    let Ok(text) = std::str::from_utf8(message) else {
        return Ok(Decoded {
            payload: String::from_utf8_lossy(message).into_owned(),
            agent: None,
            lossy_utf8: true,
            ack: ACK_BYTE,
        });
    };
    match text.strip_prefix(ENVELOPE_PREFIX) {
        Some(json) => {
            let envelope: Envelope = serde_json::from_str(json)?;
            Ok(Decoded {
                payload: envelope.payload,
                agent: envelope.agent,
                lossy_utf8: envelope.lossy_utf8,
                ack: envelope_ack(envelope.lossy_utf8),
            })
        }
        None => Ok(Decoded {
            payload: text.to_string(),
            agent: None,
            lossy_utf8: false,
            ack: ACK_BYTE,
        }),
    }
}

fn envelope_ack(lossy_utf8: bool) -> u8 {
    if lossy_utf8 {
        LOSSY_ACK_BYTE
    } else {
        IDENTIFIED_ACK_BYTE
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

/// Whether `payload` is a hook whose agent documents a short time budget.
/// Unparseable payloads are not.
fn is_short_budget(payload: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(payload)
        .ok()
        .and_then(|hook| {
            agent_witness_core::hooks::hook_event_name_of(&hook)
                .map(|name| SHORT_BUDGET_HOOKS.contains(&name))
        })
        .unwrap_or(false)
}

/// The forward deadline for one payload, chosen by its `hook_event_name`.
/// Unparseable payloads get the normal deadline.
pub fn forward_deadline_for(payload: &str) -> Duration {
    if is_short_budget(payload) {
        SHORT_BUDGET_FORWARD_DEADLINE
    } else {
        FORWARD_DEADLINE
    }
}

/// Whether the fallback also runs the best-effort supplements (transcript
/// ingest and digest summary refresh) after writing the hook record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Supplements {
    Run,
    /// A daemon holds this payload unanswered and will run them itself when
    /// it gets to it; running them here too would race its transcript ingest.
    LeaveToDaemon,
}

/// Decide the fallback's supplements from how far the daemon exchange got.
///
/// Only a short-budget hook whose exchange connected and then ran out of time
/// skips them. Its 250 ms deadline routinely expires while a healthy daemon is
/// still busy with the previous `Stop` (transcript ingest inside its accept
/// loop); that daemon later reads the queued payload and runs the supplements
/// itself. A refused connect (no daemon) or a daemon that closed without an
/// ack never processes the payload, so the fallback keeps them.
fn fallback_supplements(short_budget: bool, connected: bool, timed_out: bool) -> Supplements {
    if short_budget && connected && timed_out {
        Supplements::LeaveToDaemon
    } else {
        Supplements::Run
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
    run_emit_decoded(
        socket,
        sessions_root,
        payload,
        false,
        AdapterOptions::transcript_only(transcript_enabled),
        agent,
        CaptureProfile::Full,
    )
    .await
}

/// Like [`run_emit_with_agent`], persisting under `profile` (issue #98).
///
/// A non-`full` profile is applied in this process and the payload is written
/// to the store directly: it is never sent to the `watch` daemon, so a daemon
/// that predates capture profiles can never persist unminimized content.
pub async fn run_emit_with_profile(
    socket: &Path,
    sessions_root: &Path,
    payload: String,
    transcript_enabled: bool,
    agent: Option<AgentIdentity>,
    profile: CaptureProfile,
) -> Result<EmitOutcome> {
    run_emit_decoded(
        socket,
        sessions_root,
        payload,
        false,
        AdapterOptions::transcript_only(transcript_enabled),
        agent,
        profile,
    )
    .await
}

/// [`run_emit_with_agent`] with explicit secondary-adapter options (#86). The
/// options apply on the fallback path only; when the daemon acks, `watch` owns
/// them.
pub async fn run_emit_with_options(
    socket: &Path,
    sessions_root: &Path,
    payload: String,
    options: AdapterOptions,
    agent: Option<AgentIdentity>,
) -> Result<EmitOutcome> {
    run_emit_decoded(
        socket,
        sessions_root,
        payload,
        false,
        options,
        agent,
        CaptureProfile::Full,
    )
    .await
}

/// Forward hook stdin exactly as read. Bytes that are not valid UTF-8 are
/// decoded lossily and recorded with the `lossy_utf8` marker and an `error`
/// event, never as if they were verbatim. Persists under `profile` as
/// [`run_emit_with_profile`] does.
pub async fn run_emit_bytes(
    socket: &Path,
    sessions_root: &Path,
    stdin: Vec<u8>,
    transcript_enabled: bool,
    agent: Option<AgentIdentity>,
    profile: CaptureProfile,
) -> Result<EmitOutcome> {
    run_emit_bytes_with_options(
        socket,
        sessions_root,
        stdin,
        AdapterOptions::transcript_only(transcript_enabled),
        agent,
        profile,
    )
    .await
}

/// [`run_emit_bytes`] with explicit secondary-adapter options (#86); what
/// `agent-witness emit` runs.
pub async fn run_emit_bytes_with_options(
    socket: &Path,
    sessions_root: &Path,
    stdin: Vec<u8>,
    options: AdapterOptions,
    agent: Option<AgentIdentity>,
    profile: CaptureProfile,
) -> Result<EmitOutcome> {
    let (payload, lossy_utf8) = match String::from_utf8(stdin) {
        Ok(text) => (text, false),
        Err(e) => (String::from_utf8_lossy(e.as_bytes()).into_owned(), true),
    };
    run_emit_decoded(
        socket,
        sessions_root,
        payload,
        lossy_utf8,
        options,
        agent,
        profile,
    )
    .await
}

async fn run_emit_decoded(
    socket: &Path,
    sessions_root: &Path,
    payload: String,
    lossy_utf8: bool,
    options: AdapterOptions,
    agent: Option<AgentIdentity>,
    profile: CaptureProfile,
) -> Result<EmitOutcome> {
    if profile != CaptureProfile::Full {
        // The Codex rollout adapter (#86) stays off under a non-`full` profile:
        // model and token usage are not on the `minimal-v1` allowlist.
        let options = AdapterOptions {
            codex_rollout: false,
            ..options
        };
        let input = FallbackInput {
            payload: &payload,
            lossy_utf8,
            agent,
            profile,
        };
        fallback(sessions_root, input, options, Supplements::Run)?;
        return Ok(EmitOutcome::Fallback);
    }
    // A lossy payload always travels in an envelope so the marker reaches the
    // daemon; a plain valid payload without `--agent` stays the legacy wire.
    let (message, ack) = if agent.is_some() || lossy_utf8 {
        let envelope = Envelope {
            agent,
            payload: payload.clone(),
            lossy_utf8,
        };
        (
            format!("{ENVELOPE_PREFIX}{}", serde_json::to_string(&envelope)?),
            envelope_ack(lossy_utf8),
        )
    } else {
        (payload.clone(), ACK_BYTE)
    };
    let short_budget = is_short_budget(&payload);
    let deadline = forward_deadline_for(&payload);
    let mut connected = false;
    // The block drops the exchange future, and with it the stream, before any
    // fallback write starts.
    let forwarded = {
        let exchange = forward(socket, &message, ack, &mut connected);
        tokio::time::timeout(deadline, exchange).await
    };
    let (ok, timed_out) = match forwarded {
        Ok(result) => (result.is_ok(), false),
        Err(_elapsed) => (false, true),
    };
    if ok {
        return Ok(EmitOutcome::Forwarded);
    }
    let supplements = fallback_supplements(short_budget, connected, timed_out);
    let input = FallbackInput {
        payload: &payload,
        lossy_utf8,
        agent,
        profile,
    };
    fallback(sessions_root, input, options, supplements)?;
    Ok(EmitOutcome::Fallback)
}

/// Send the payload and wait for the persistence ack. Any error means the
/// daemon did not confirm the record. The caller bounds the whole exchange
/// with a deadline: a daemon that accepts but never reads would otherwise
/// block `write_all` on a large payload indefinitely. `connected` is set once
/// the socket connect succeeds, so the caller can tell "no daemon" apart from
/// "a daemon that did not answer in time".
async fn forward(
    socket: &Path,
    payload: &str,
    expected_ack: u8,
    connected: &mut bool,
) -> std::io::Result<()> {
    let mut stream = UnixStream::connect(socket).await?;
    *connected = true;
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

/// The hook input the fallback writes.
struct FallbackInput<'a> {
    payload: &'a str,
    lossy_utf8: bool,
    agent: Option<AgentIdentity>,
    profile: CaptureProfile,
}

/// Write the payload directly to the store (no daemon). Uses the wall clock at
/// the edge; the normalizer it drives stays clock-free. After the canonical hook
/// record lands, best-effort transcript ingest and the digest summary refresh
/// run (on `Stop` / `SessionEnd`) unless `supplements` leaves them to a daemon
/// that still holds the payload; their failures are isolated and never fail
/// this hook.
fn fallback(
    sessions_root: &Path,
    input: FallbackInput<'_>,
    options: AdapterOptions,
    supplements: Supplements,
) -> Result<()> {
    let FallbackInput {
        payload,
        lossy_utf8,
        agent,
        profile,
    } = input;
    let mut receiver = Receiver::with_capture_profile(SessionStore::new(sessions_root), profile);
    receiver.ingest_decoded_with_agent(payload, lossy_utf8, &SystemClock, agent)?;
    if supplements == Supplements::LeaveToDaemon {
        return Ok(());
    }
    crate::transcript::ingest_on_stop_with(&mut receiver, payload, &SystemClock, options, agent);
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
                agent: Some(agent),
                payload: payload.to_string(),
                lossy_utf8: false,
            })
            .unwrap()
        );
        assert!(!wire.contains("lossy_utf8"), "unchanged wire: {wire}");
        assert_eq!(
            decode_message(wire.as_bytes()).unwrap(),
            Decoded {
                payload: payload.to_string(),
                agent: Some(agent),
                lossy_utf8: false,
                ack: IDENTIFIED_ACK_BYTE,
            }
        );
        assert_ne!(IDENTIFIED_ACK_BYTE, ACK_BYTE);
    }

    #[test]
    fn lossy_payloads_are_marked_and_need_their_own_ack() {
        // Through an envelope, with or without an agent.
        for agent in [None, Some(AgentIdentity::configured(AgentName::ClaudeCode))] {
            let wire = format!(
                "{ENVELOPE_PREFIX}{}",
                serde_json::to_string(&Envelope {
                    agent,
                    payload: "{\"a\":\"\u{FFFD}\"}".to_string(),
                    lossy_utf8: true,
                })
                .unwrap()
            );
            let decoded = decode_message(wire.as_bytes()).unwrap();
            assert!(decoded.lossy_utf8);
            assert_eq!(decoded.agent, agent);
            assert_eq!(decoded.ack, LOSSY_ACK_BYTE);
        }
        // Raw invalid bytes on the legacy wire.
        let decoded = decode_message(b"{\"a\":\"\xff\"}").unwrap();
        assert!(decoded.lossy_utf8);
        assert_eq!(decoded.payload, "{\"a\":\"\u{FFFD}\"}");
        assert_eq!(decoded.ack, ACK_BYTE);
        assert_ne!(LOSSY_ACK_BYTE, IDENTIFIED_ACK_BYTE);
        assert_ne!(LOSSY_ACK_BYTE, ACK_BYTE);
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
    fn only_a_timed_out_short_budget_exchange_leaves_supplements_to_the_daemon() {
        assert_eq!(
            fallback_supplements(true, true, true),
            Supplements::LeaveToDaemon
        );
        for (short, connected, timed_out) in [
            (true, false, true),  // connect never completed: no daemon holds it
            (true, true, false),  // the daemon closed without an ack
            (true, false, false), // connect refused: no daemon
            (false, true, true),  // normal hook after the 5 s deadline
        ] {
            assert_eq!(
                fallback_supplements(short, connected, timed_out),
                Supplements::Run,
                "{short} {connected} {timed_out}"
            );
        }
    }

    #[test]
    fn legacy_wire_payload_is_not_reserialized_or_attributed_by_shape() {
        let payload = "{ \"turn_id\":\"codex-looking\" }\n";
        assert_eq!(
            decode_message(payload.as_bytes()).unwrap(),
            Decoded {
                payload: payload.to_string(),
                agent: None,
                lossy_utf8: false,
                ack: ACK_BYTE,
            }
        );
        assert!(decode_message(format!("{ENVELOPE_PREFIX}invalid-json").as_bytes()).is_err());
    }
}
