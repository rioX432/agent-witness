//! `agent-witness watch`: the unix socket server.
//!
//! Accepts connections from the `emit` bridge, reads one payload per connection
//! (to EOF), hands it to the core [`Receiver`] (normalize + persist raw and
//! normalized records, ADR-0001), and only then replies with the persistence
//! ack ([`crate::emit::ACK_BYTE`]). If ingest fails, no ack is sent, so the
//! `emit` side falls back to writing the record itself — a store error here
//! never silently loses a record.
//!
//! v0.1 handles connections sequentially: within a single Claude Code session
//! hooks fire one at a time, and a single writer per session is the store's
//! invariant; ingest is synchronous file I/O held inline (an accepted v0.1
//! trade-off — revisit with spawn_blocking if concurrent accepts land in
//! v0.2). A malformed payload or a single store error is logged and the daemon
//! keeps running — one bad hook must not take down recording.

use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use agent_witness_core::{CaptureProfile, Clock, Receiver, SessionStore};
use anyhow::{Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

use crate::emit::decode_message;
use crate::transcript::AdapterOptions;

/// Run the socket server until `shutdown` resolves.
///
/// Creates the socket's parent directory, removes any stale socket file, binds,
/// then serves. On shutdown the socket file is removed (best effort). `clock` is
/// injected so tests can pin timestamps.
pub async fn run_watch<F>(
    socket: &Path,
    sessions_root: &Path,
    clock: Arc<dyn Clock + Send + Sync>,
    transcript_enabled: bool,
    shutdown: F,
) -> Result<()>
where
    F: Future<Output = ()>,
{
    run_watch_with_options(
        socket,
        sessions_root,
        clock,
        AdapterOptions::transcript_only(transcript_enabled),
        shutdown,
    )
    .await
}

/// [`run_watch`] with explicit secondary-adapter options (#86).
pub async fn run_watch_with_options<F>(
    socket: &Path,
    sessions_root: &Path,
    clock: Arc<dyn Clock + Send + Sync>,
    options: AdapterOptions,
    shutdown: F,
) -> Result<()>
where
    F: Future<Output = ()>,
{
    run_watch_with_options_and_profile(
        socket,
        sessions_root,
        clock,
        options,
        || CaptureProfile::Full,
        shutdown,
    )
    .await
}

/// Like [`run_watch`], resolving the capture profile once per payload via
/// `profile` (issue #98), so a change to the config file applies without a
/// restart. A newly created socket directory is owner-only and the socket file
/// is set to `0600` on Unix.
pub async fn run_watch_with_profile<F, P>(
    socket: &Path,
    sessions_root: &Path,
    clock: Arc<dyn Clock + Send + Sync>,
    transcript_enabled: bool,
    profile: P,
    shutdown: F,
) -> Result<()>
where
    F: Future<Output = ()>,
    P: Fn() -> CaptureProfile,
{
    run_watch_with_options_and_profile(
        socket,
        sessions_root,
        clock,
        AdapterOptions::transcript_only(transcript_enabled),
        profile,
        shutdown,
    )
    .await
}

/// The daemon `agent-witness watch` runs: adapter options (#86) and a capture
/// profile resolved per payload (#98). Under a non-`full` profile the Codex
/// rollout adapter stays off, as in `emit`.
pub async fn run_watch_with_options_and_profile<F, P>(
    socket: &Path,
    sessions_root: &Path,
    clock: Arc<dyn Clock + Send + Sync>,
    options: AdapterOptions,
    profile: P,
    shutdown: F,
) -> Result<()>
where
    F: Future<Output = ()>,
    P: Fn() -> CaptureProfile,
{
    if let Some(parent) = socket.parent() {
        agent_witness_core::store::create_private_dir_all(parent)
            .with_context(|| format!("creating socket directory {}", parent.display()))?;
    }
    remove_stale_socket(socket)?;

    let listener = UnixListener::bind(socket)
        .with_context(|| format!("binding unix socket {}", socket.display()))?;
    restrict_socket(socket)?;
    let mut receiver = Receiver::new(SessionStore::new(sessions_root));

    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _addr)) => {
                        let resolved = profile();
                        receiver.set_capture_profile(resolved);
                        let options = if resolved == CaptureProfile::Full {
                            options
                        } else {
                            AdapterOptions { codex_rollout: false, ..options }
                        };
                        handle_connection(stream, &mut receiver, clock.as_ref(), options).await;
                    }
                    Err(e) => {
                        // Transient accept error: log and keep serving.
                        eprintln!("agent-witness watch: accept error: {e}");
                    }
                }
            }
        }
    }

    // Best-effort cleanup so a future bind() is not blocked by a stale file.
    let _ = std::fs::remove_file(socket);
    Ok(())
}

/// Serve one `emit` connection: read the payload to EOF, persist it, then ack.
///
/// The payload is read as raw bytes. Input that was not valid UTF-8 (raw
/// bytes on the legacy wire, or an envelope marked `lossy_utf8` by `emit`) is
/// still recorded, as a raw record marked `lossy_utf8` plus an `error` event,
/// instead of vanishing with only a stderr line or passing as verbatim. The ack is written
/// only after `ingest` returned Ok — i.e. after both records were flushed — so
/// a no-ack close tells `emit` to fall back.
async fn handle_connection(
    mut stream: UnixStream,
    receiver: &mut Receiver,
    // `+ Sync` keeps this future Send so run_watch can run under tokio::spawn.
    clock: &(dyn Clock + Sync),
    options: AdapterOptions,
) {
    let mut bytes = Vec::new();
    if let Err(e) = stream.read_to_end(&mut bytes).await {
        eprintln!("agent-witness watch: read error: {e}");
        return; // no ack -> emit falls back with the payload it still holds
    }
    if bytes.is_empty() {
        // A zero-byte connection carries no hook: `doctor` uses it to check
        // that the daemon accepts connections without writing anything. An
        // `emit` with empty stdin gets no ack and records the empty input
        // itself through the direct-write fallback, so nothing is lost.
        return;
    }
    let decoded = match decode_message(&bytes) {
        Ok(decoded) => decoded,
        Err(e) => {
            eprintln!("agent-witness watch: invalid bridge envelope: {e}");
            return;
        }
    };

    // Hold the (non-async) ingest inline; no await while the receiver's
    // per-session state is mutated.
    let (payload, ack) = (decoded.payload.as_str(), decoded.ack);
    match receiver.ingest_decoded_with_agent(payload, decoded.lossy_utf8, clock, decoded.agent) {
        Ok(_) => {
            // Persisted: confirm to the bridge. An ack write failure is fine —
            // emit falls back and the record is duplicated, never lost.
            if let Err(e) = stream.write_all(&[ack]).await {
                eprintln!("agent-witness watch: ack write error: {e}");
            }
            // Best-effort transcript supplement after the canonical hook is
            // durable; isolated so it never affects the ack or recording.
            crate::transcript::ingest_on_stop_with(
                receiver,
                payload,
                clock,
                options,
                decoded.agent,
            );
            // Digest summary sidecar (issue #87), after the transcript so it
            // covers those events too; isolated like the transcript adapter.
            crate::summary::refresh_on_stop(receiver.store(), payload);
        }
        Err(e) => {
            eprintln!("agent-witness watch: ingest error: {e}");
            // emit's fallback may write records directly now. The receiver
            // already re-seeds when raw.jsonl changed since its own last
            // append; dropping every cached sequence here is belt-and-braces.
            receiver.reset_seq_cache();
        }
    }
}

/// Make the socket file owner-only (Unix). The socket is created by this
/// process, so this never re-permissions existing user data.
fn restrict_socket(socket: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        const SOCKET_MODE: u32 = 0o600;
        std::fs::set_permissions(socket, std::fs::Permissions::from_mode(SOCKET_MODE))
            .with_context(|| format!("restricting socket {}", socket.display()))?;
    }
    #[cfg(not(unix))]
    let _ = socket;
    Ok(())
}

/// Remove a leftover socket file (e.g. from a crashed daemon) so `bind` can
/// recreate it. Absence is not an error.
fn remove_stale_socket(socket: &Path) -> Result<()> {
    match std::fs::remove_file(socket) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing stale socket {}", socket.display())),
    }
}
