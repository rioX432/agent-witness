//! Event model, session store, and adapters for agent-witness.
//!
//! - [`event`]: the normalized [`AgentEvent`] record (one JSONL line each).
//! - [`store`]: append-only per-session JSONL store.
//! - [`capture`]: capture profiles (`full` / `minimal`) and the metadata allowlist.
//! - [`clock`]: injectable time source (no wall-clock in pure paths).
//! - [`retention`]: store accounting and deliberate, crash-safe session removal.
//! - [`hooks`]: pure normalizer from Claude Code hook payloads to [`AgentEvent`].
//! - [`health`]: pure capture-health facts (input classes, recording gaps).
//! - [`liveness`]: pure "is this session still running?" rule (shared by
//!   selector `@live`, `ls --live`, and `top`).
//! - [`receiver`]: adapter that persists raw + normalized records together.
//! - [`selector`]: pure resolution of session selectors (shared by show/report).
//! - [`task`]: declared task/run context contract (`task_context` v1, issue #99).
//! - [`transcript`]: best-effort, versioned secondary adapter over the session
//!   transcript file (supplements context hooks do not surface).
//! - [`codex_rollout`]: best-effort, versioned, opt-in secondary adapter over
//!   the Codex rollout file (observed exit outcomes, usage, interrupts).
//!
//! See CLAUDE.md and `docs/adr/` for the design; ADR-0001 makes hooks the
//! canonical source and ADR-0002 governs attribution honesty.

pub mod capture;
pub mod clock;
pub mod codex_rollout;
pub mod event;
pub mod health;
pub mod hooks;
pub mod liveness;
pub mod receiver;
pub mod retention;
pub mod selector;
pub mod store;
pub mod task;
pub mod transcript;

pub use capture::{CaptureProfile, CAPTURE_MINIMAL_V1};
pub use clock::{Clock, FixedClock, SystemClock};
pub use codex_rollout::{
    apply_chunk as apply_codex_rollout_chunk, CodexRolloutEvidence, CodexTokens, CommandOutcome,
    OutcomeStatus, RolloutCursor, RolloutReadSkip, RolloutStats, TurnInterrupt,
    ADAPTER_NAME as CODEX_ROLLOUT_ADAPTER_NAME, ADAPTER_VERSION as CODEX_ROLLOUT_ADAPTER_VERSION,
    TOKEN_SEMANTICS as CODEX_ROLLOUT_TOKEN_SEMANTICS,
};
pub use event::{
    effective_agent, infer_agent_from_transcript, session_agent, AgentBasis, AgentEvent,
    AgentIdentity, AgentName, Attribution, EventKind, Source, CONFIDENCE_CERTAIN, SCHEMA_VERSION,
};
pub use health::{classify_raw, safe_hook_name, session_gaps, RawInputClass, RecordingGaps};
pub use hooks::{
    normalize, NormalizeError, FIELD_AGENT_ID, FIELD_AGENT_TYPE, MAPPED_HOOK_EVENTS,
    UNKNOWN_SESSION,
};
pub use liveness::{
    event_activity, is_live, Activity, ActivityState, LivenessInputs, StaleWait,
    DEFAULT_LIVE_WINDOW_MS, DEFAULT_STALE_WAIT_MS, STALE_WAIT_LABEL,
};
pub use receiver::{IngestError, Ingested, Receiver, TranscriptIngested};
pub use selector::{
    collect_summaries, resolve, summarize, Resolution, SelectorError, SessionSummary,
};
pub use store::{
    fnv1a64, FileFingerprint, RawRead, RawRecord, SessionMeta, SessionRead, SessionStore,
    SessionWriter, SourceFingerprint, StoreError, TaskDeclarationsRead,
};
pub use transcript::{
    aggregate_transcript_usage, parse_transcript, ModelUsage, SessionUsage, TranscriptRead,
    TranscriptStats, UsageSourceStatus, ADAPTER_VERSION as TRANSCRIPT_ADAPTER_VERSION,
    TRANSCRIPT_RAW_REF_PREFIX,
};
