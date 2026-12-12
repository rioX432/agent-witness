//! Normalizer: agent hook payloads → the canonical [`AgentEvent`] model.
//!
//! This is a pure mapping. It reads no wall-clock and does no I/O: the caller
//! supplies `ts` (inject a [`crate::Clock`]) and a `raw_ref` linking the event
//! to its verbatim raw record (ADR-0001). Hook-derived events are always
//! [`Attribution::Direct`] with full confidence (ADR-0002) — the agent reported
//! them itself.
//!
//! Only an explicit `PostToolUseFailure` maps to [`EventKind::ToolFailure`].
//! A missing result remains ambiguous; error text never establishes an exit code.

use serde_json::{json, Map, Value};

use crate::event::{
    AgentEvent, AgentIdentity, AgentName, Attribution, EventKind, Source, CONFIDENCE_CERTAIN,
};

/// Session id used when a payload cannot be attributed to a real session
/// (malformed JSON, missing `session_id`). Kept as a single safe path component
/// so the store accepts it.
pub const UNKNOWN_SESSION: &str = "unknown-session";

// Hook event names as sent by Claude Code (`hook_event_name`).
const HOOK_SESSION_START: &str = "SessionStart";
const HOOK_USER_PROMPT_SUBMIT: &str = "UserPromptSubmit";
const HOOK_PRE_TOOL_USE: &str = "PreToolUse";
const HOOK_POST_TOOL_USE: &str = "PostToolUse";
const HOOK_POST_TOOL_USE_FAILURE: &str = "PostToolUseFailure";
/// `hook_event_name` marking the end of a turn. Public so the transcript bridge
/// can trigger a supplementary transcript read once the session is complete.
pub const HOOK_STOP: &str = "Stop";
/// `hook_event_name` marking real session termination (fires once, with a
/// `reason`, unlike the per-turn `Stop`). Public for the same transcript-bridge
/// trigger as [`HOOK_STOP`].
pub const HOOK_SESSION_END: &str = "SessionEnd";
const HOOK_SUBAGENT_START: &str = "SubagentStart";
const HOOK_SUBAGENT_STOP: &str = "SubagentStop";

/// Every `hook_event_name` this version normalizes. Anything else is recorded
/// as an [`EventKind::Error`] (`unmapped hook event`). Kept beside the match in
/// [`normalize_with_agent`]; `mapped_hook_events_list_matches_normalizer` pins
/// the two together so diagnostics never disagree with the normalizer.
pub const MAPPED_HOOK_EVENTS: &[&str] = &[
    HOOK_SESSION_START,
    HOOK_USER_PROMPT_SUBMIT,
    HOOK_PRE_TOOL_USE,
    HOOK_POST_TOOL_USE,
    HOOK_POST_TOOL_USE_FAILURE,
    HOOK_STOP,
    HOOK_SESSION_END,
    "Notification",
    "PermissionRequest",
    "PermissionDenied",
    "Interrupt",
    HOOK_SUBAGENT_START,
    HOOK_SUBAGENT_STOP,
];

/// Common input field naming the subagent (or in-process teammate) a hook fired
/// in. Absent on root-session hooks.
pub const FIELD_AGENT_ID: &str = "agent_id";
/// Common input field naming the agent type. Claude Code also sends it on root
/// hooks when the session runs with `--agent`, so it alone does not mark a
/// worker; `agent_id` does.
pub const FIELD_AGENT_TYPE: &str = "agent_type";

/// Why a payload could not be normalized. The receiver turns these into an
/// [`EventKind::Error`] event rather than dropping the input.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NormalizeError {
    /// The payload was valid JSON but not an object.
    #[error("hook payload is not a JSON object")]
    NotAnObject,
    /// A required string field was missing (e.g. `session_id`, `hook_event_name`).
    #[error("hook payload missing required field `{0}`")]
    MissingField(&'static str),
    /// The `hook_event_name` is not one this version maps.
    #[error("unmapped hook event `{0}`")]
    UnmappedHookEvent(String),
    /// The input on stdin / the socket was not valid JSON.
    #[error("malformed hook JSON: {0}")]
    MalformedJson(String),
    /// The payload carried a `session_id` that is not a safe path component.
    #[error("invalid session id `{0}`")]
    InvalidSessionId(String),
    /// The received bytes were not valid UTF-8. The raw record holds a lossy
    /// decoding marked `lossy_utf8`, so nothing is projected from it.
    #[error("hook input was not valid UTF-8; the raw record holds a lossy decoding (lossy_utf8)")]
    InvalidUtf8,
}

/// Field name carrying the session id on every hook payload.
pub const FIELD_SESSION_ID: &str = "session_id";
/// Field name carrying the hook event name on every hook payload.
pub const FIELD_HOOK_EVENT_NAME: &str = "hook_event_name";
/// Field name carrying the per-session transcript file path. This is the only
/// sanctioned way to locate the transcript — never glob `~/.claude/projects`
/// (CLAUDE.md, ADR-0001).
pub const FIELD_TRANSCRIPT_PATH: &str = "transcript_path";

/// Extract the session id from a (parsed) hook payload, if present and a string.
pub fn session_id_of(hook: &Value) -> Option<&str> {
    hook.get(FIELD_SESSION_ID).and_then(Value::as_str)
}

/// Extract the `hook_event_name` from a (parsed) hook payload, if present.
pub fn hook_event_name_of(hook: &Value) -> Option<&str> {
    hook.get(FIELD_HOOK_EVENT_NAME).and_then(Value::as_str)
}

/// Extract this session's `transcript_path` from a (parsed) hook payload, if
/// present. The transcript adapter reads exactly this file, never a glob.
pub fn transcript_path_of(hook: &Value) -> Option<&str> {
    hook.get(FIELD_TRANSCRIPT_PATH).and_then(Value::as_str)
}

/// Normalize a known Claude Code payload into an [`AgentEvent`].
/// Mixed-agent ingestion must use [`normalize_with_agent`] with bridge identity.
///
/// `ts` is the receive time (caller-injected). `raw_ref` links the event to its
/// verbatim raw record. Returns [`NormalizeError`] for shapes the caller should
/// record as an error event instead.
pub fn normalize(hook: &Value, ts: i64, raw_ref: &str) -> Result<AgentEvent, NormalizeError> {
    normalize_with_agent(
        hook,
        ts,
        raw_ref,
        Some(AgentIdentity::configured(AgentName::ClaudeCode)),
    )
}

/// Normalize a hook using only configured producer identity or a labelled path hint.
pub fn normalize_with_agent(
    hook: &Value,
    ts: i64,
    raw_ref: &str,
    agent: Option<AgentIdentity>,
) -> Result<AgentEvent, NormalizeError> {
    let obj = hook.as_object().ok_or(NormalizeError::NotAnObject)?;
    let session = obj
        .get(FIELD_SESSION_ID)
        .and_then(Value::as_str)
        .ok_or(NormalizeError::MissingField(FIELD_SESSION_ID))?;
    let hook_event = obj
        .get(FIELD_HOOK_EVENT_NAME)
        .and_then(Value::as_str)
        .ok_or(NormalizeError::MissingField(FIELD_HOOK_EVENT_NAME))?;

    let (kind, payload) = match hook_event {
        HOOK_SESSION_START => (EventKind::SessionStart, project(obj, &["source", "cwd"])),
        HOOK_USER_PROMPT_SUBMIT => (
            EventKind::Prompt,
            project(obj, &["prompt", "prompt_id", "cwd"]),
        ),
        HOOK_PRE_TOOL_USE => (
            EventKind::ToolCall,
            project(obj, &["tool_name", "tool_use_id", "tool_input", "cwd"]),
        ),
        HOOK_POST_TOOL_USE => (
            EventKind::ToolResult,
            project(
                obj,
                &["tool_name", "tool_use_id", "tool_response", "duration_ms"],
            ),
        ),
        HOOK_POST_TOOL_USE_FAILURE => (
            EventKind::ToolFailure,
            project(
                obj,
                &[
                    "tool_name",
                    "tool_use_id",
                    "tool_input",
                    "error",
                    "is_interrupt",
                    "tool_response",
                    "duration_ms",
                ],
            ),
        ),
        HOOK_STOP => (
            EventKind::Stop,
            project(obj, &["last_assistant_message", "stop_hook_active"]),
        ),
        HOOK_SESSION_END => (EventKind::SessionEnd, project(obj, &["reason", "cwd"])),
        "Notification" => (
            EventKind::Notification,
            project(obj, &["notification_type", "tool_name", "cwd"]),
        ),
        "PermissionRequest" => (
            EventKind::PermissionRequest,
            project(obj, &["tool_name", "cwd", "turn_id"]),
        ),
        "PermissionDenied" => (
            EventKind::PermissionDenied,
            project(obj, &["tool_name", "tool_use_id", "cwd"]),
        ),
        "Interrupt" => (EventKind::Interrupt, project(obj, &["turn_id", "cwd"])),
        HOOK_SUBAGENT_START => (EventKind::SubagentStart, project(obj, &["turn_id", "cwd"])),
        HOOK_SUBAGENT_STOP => (
            EventKind::SubagentStop,
            project(
                obj,
                &[
                    "last_assistant_message",
                    "stop_hook_active",
                    "agent_transcript_path",
                    "turn_id",
                    "cwd",
                ],
            ),
        ),
        other => return Err(NormalizeError::UnmappedHookEvent(other.to_string())),
    };

    // Always carry the hook event name so a normalized event is self-describing,
    // and keep the worker identity on every event that carries one (issue #90):
    // copied only when supplied, never inferred from timing or tool order.
    let mut payload = payload;
    if let Value::Object(map) = &mut payload {
        map.insert(FIELD_HOOK_EVENT_NAME.to_string(), json!(hook_event));
        for key in [FIELD_AGENT_ID, FIELD_AGENT_TYPE] {
            if let Some(value) = obj.get(key) {
                map.insert(key.to_string(), value.clone());
            }
        }
    }

    let mut event = AgentEvent::new(
        ts,
        session,
        Source::Hooks,
        kind,
        Attribution::Direct,
        CONFIDENCE_CERTAIN,
        payload,
    );
    event.raw_event_ref = Some(raw_ref.to_string());
    event.agent =
        agent.or_else(|| transcript_path_of(hook).and_then(crate::infer_agent_from_transcript));
    Ok(event)
}

/// Build an [`EventKind::Error`] event for a payload the recorder could not
/// normalize. Attribution is [`Attribution::Direct`]: we are certain we
/// received these bytes, even though we could not interpret them (ADR-0002).
pub fn error_event(session: &str, ts: i64, raw_ref: &str, reason: &NormalizeError) -> AgentEvent {
    let mut event = AgentEvent::new(
        ts,
        session,
        Source::Hooks,
        EventKind::Error,
        Attribution::Direct,
        CONFIDENCE_CERTAIN,
        json!({ "error": reason.to_string() }),
    );
    event.raw_event_ref = Some(raw_ref.to_string());
    event
}

/// Copy the listed keys (when present) from `obj` into a fresh JSON object,
/// preserving their values. Absent keys are simply skipped.
fn project(obj: &Map<String, Value>, keys: &[&str]) -> Value {
    let mut out = Map::new();
    for key in keys {
        if let Some(value) = obj.get(*key) {
            out.insert((*key).to_string(), value.clone());
        }
    }
    Value::Object(out)
}

/// Keep only signal metadata in the source record, disclosing every omitted field.
pub(crate) fn redact_signal(hook: &mut Value) -> Vec<String> {
    if !matches!(
        hook_event_name_of(hook),
        Some("Notification" | "PermissionRequest" | "PermissionDenied" | "Interrupt")
    ) {
        return Vec::new();
    }
    let Some(obj) = hook.as_object_mut() else {
        return Vec::new();
    };
    const SIGNAL_FIELDS: &[&str] = &[
        "hook_event_name",
        "session_id",
        "transcript_path",
        "cwd",
        "permission_mode",
        "notification_type",
        "tool_name",
        "tool_use_id",
        "turn_id",
        "agent_id",
        "agent_type",
    ];
    let mut omitted = Vec::new();
    obj.retain(|key, _| {
        if SIGNAL_FIELDS.contains(&key.as_str()) {
            true
        } else {
            omitted.push(key.clone());
            false
        }
    });
    omitted.sort();
    omitted
}

#[cfg(test)]
mod tests {
    use super::*;

    const TS: i64 = 1_700_000_000_000;

    fn parse(line: &str) -> Value {
        serde_json::from_str(line).expect("valid json")
    }

    #[test]
    fn pre_tool_use_maps_to_tool_call_with_direct_attribution() {
        let hook = parse(
            r#"{"hook_event_name":"PreToolUse","session_id":"s1","cwd":"/p",
                "tool_name":"Bash","tool_use_id":"t1","tool_input":{"command":"ls"}}"#,
        );
        let ev = normalize(&hook, TS, "raw-0").unwrap();
        assert_eq!(ev.kind, EventKind::ToolCall);
        assert_eq!(ev.attribution, Attribution::Direct);
        assert_eq!(ev.confidence, CONFIDENCE_CERTAIN);
        assert_eq!(ev.source, Source::Hooks);
        assert_eq!(ev.session, "s1");
        assert_eq!(ev.raw_event_ref.as_deref(), Some("raw-0"));
        assert_eq!(ev.payload["tool_name"], json!("Bash"));
        assert_eq!(ev.payload["tool_use_id"], json!("t1"));
        assert_eq!(ev.payload["tool_input"]["command"], json!("ls"));
        assert_eq!(ev.payload["hook_event_name"], json!("PreToolUse"));
    }

    #[test]
    fn post_tool_use_maps_to_tool_result() {
        let hook = parse(
            r#"{"hook_event_name":"PostToolUse","session_id":"s1","cwd":"/p",
                "tool_name":"Bash","tool_use_id":"t1","duration_ms":12,
                "tool_response":{"stdout":"ok"}}"#,
        );
        let ev = normalize(&hook, TS, "raw-1").unwrap();
        assert_eq!(ev.kind, EventKind::ToolResult);
        assert_eq!(ev.payload["duration_ms"], json!(12));
        assert_eq!(ev.payload["tool_response"]["stdout"], json!("ok"));
    }

    #[test]
    fn known_hook_events_map_to_expected_kinds() {
        let cases = [
            (
                r#"{"hook_event_name":"SessionStart","session_id":"s","source":"startup"}"#,
                EventKind::SessionStart,
            ),
            (
                r#"{"hook_event_name":"UserPromptSubmit","session_id":"s","prompt":"hi"}"#,
                EventKind::Prompt,
            ),
            (
                r#"{"hook_event_name":"Stop","session_id":"s","stop_hook_active":false}"#,
                EventKind::Stop,
            ),
            (
                r#"{"hook_event_name":"PostToolUseFailure","session_id":"s","tool_use_id":"t"}"#,
                EventKind::ToolFailure,
            ),
            (
                r#"{"hook_event_name":"SessionEnd","session_id":"s","reason":"logout"}"#,
                EventKind::SessionEnd,
            ),
        ];
        for (line, expected) in cases {
            let ev = normalize(&parse(line), TS, "r").unwrap();
            assert_eq!(ev.kind, expected, "for {line}");
        }
    }

    #[test]
    fn subagent_start_and_stop_map_to_their_own_kinds() {
        let start = parse(
            r#"{"hook_event_name":"SubagentStart","session_id":"s","cwd":"/p",
                "agent_id":"agent-a","agent_type":"Explore"}"#,
        );
        let ev = normalize(&start, TS, "r").unwrap();
        assert_eq!(ev.kind, EventKind::SubagentStart);
        assert_eq!(ev.attribution, Attribution::Direct);
        assert_eq!(ev.payload["agent_id"], json!("agent-a"));
        assert_eq!(ev.payload["agent_type"], json!("Explore"));

        let stop = parse(
            r#"{"hook_event_name":"SubagentStop","session_id":"s","cwd":"/p",
                "stop_hook_active":false,"agent_id":"agent-a","agent_type":"Explore",
                "agent_transcript_path":"/t/subagents/agent-a.jsonl",
                "last_assistant_message":"worker report","background_tasks":[]}"#,
        );
        let ev = normalize(&stop, TS, "r").unwrap();
        assert_eq!(ev.kind, EventKind::SubagentStop);
        assert_eq!(ev.payload["last_assistant_message"], json!("worker report"));
        assert_eq!(
            ev.payload["agent_transcript_path"],
            json!("/t/subagents/agent-a.jsonl")
        );
        assert_eq!(ev.payload["agent_id"], json!("agent-a"));
        // Parent-scoped arrays are not worker evidence and are not projected.
        assert!(ev.payload.get("background_tasks").is_none());
    }

    #[test]
    fn tool_events_keep_worker_identity_only_when_supplied() {
        let worker = parse(
            r#"{"hook_event_name":"PreToolUse","session_id":"s","cwd":"/p",
                "tool_name":"Bash","tool_use_id":"t1","tool_input":{"command":"ls"},
                "agent_id":"agent-a","agent_type":"Explore"}"#,
        );
        let ev = normalize(&worker, TS, "r").unwrap();
        assert_eq!(ev.payload["agent_id"], json!("agent-a"));
        assert_eq!(ev.payload["agent_type"], json!("Explore"));

        let root = parse(
            r#"{"hook_event_name":"PostToolUse","session_id":"s","cwd":"/p",
                "tool_name":"Bash","tool_use_id":"t2","tool_response":"ok"}"#,
        );
        let ev = normalize(&root, TS, "r").unwrap();
        // Unknown stays unknown: no identity is invented for root events.
        assert!(ev.payload.get("agent_id").is_none());
        assert!(ev.payload.get("agent_type").is_none());
    }

    #[test]
    fn mapped_hook_events_list_matches_normalizer() {
        for name in MAPPED_HOOK_EVENTS {
            let hook = json!({"hook_event_name": name, "session_id": "s"});
            assert!(
                normalize(&hook, TS, "r").is_ok(),
                "{name} is listed as mapped but does not normalize"
            );
        }
        for name in ["PreCompact", "PostModelRequest", "StopFailure", "Setup"] {
            assert!(!MAPPED_HOOK_EVENTS.contains(&name));
            let hook = json!({"hook_event_name": name, "session_id": "s"});
            assert_eq!(
                normalize(&hook, TS, "r"),
                Err(NormalizeError::UnmappedHookEvent(name.to_string()))
            );
        }
    }

    #[test]
    fn missing_session_id_is_missing_field_error() {
        let hook = parse(r#"{"hook_event_name":"Stop"}"#);
        assert_eq!(
            normalize(&hook, TS, "r"),
            Err(NormalizeError::MissingField(FIELD_SESSION_ID))
        );
    }

    #[test]
    fn missing_hook_event_name_is_missing_field_error() {
        let hook = parse(r#"{"session_id":"s"}"#);
        assert_eq!(
            normalize(&hook, TS, "r"),
            Err(NormalizeError::MissingField(FIELD_HOOK_EVENT_NAME))
        );
    }

    #[test]
    fn unmapped_hook_event_is_reported() {
        let hook = parse(r#"{"hook_event_name":"UnknownHook","session_id":"s"}"#);
        assert_eq!(
            normalize(&hook, TS, "r"),
            Err(NormalizeError::UnmappedHookEvent("UnknownHook".to_string()))
        );
    }

    #[test]
    fn non_object_payload_is_rejected() {
        assert_eq!(
            normalize(&json!([1, 2]), TS, "r"),
            Err(NormalizeError::NotAnObject)
        );
    }

    #[test]
    fn accessors_read_common_fields() {
        let hook = parse(
            r#"{"hook_event_name":"Stop","session_id":"s1",
                "transcript_path":"/home/user/.claude/projects/x/s1.jsonl"}"#,
        );
        assert_eq!(hook_event_name_of(&hook), Some(HOOK_STOP));
        assert_eq!(session_id_of(&hook), Some("s1"));
        assert_eq!(
            transcript_path_of(&hook),
            Some("/home/user/.claude/projects/x/s1.jsonl")
        );
    }

    #[test]
    fn accessors_return_none_when_absent() {
        let hook = parse(r#"{"hook_event_name":"Stop"}"#);
        assert_eq!(transcript_path_of(&hook), None);
        assert_eq!(session_id_of(&hook), None);
    }

    #[test]
    fn error_event_is_direct_and_carries_raw_ref() {
        let ev = error_event(UNKNOWN_SESSION, TS, "raw-9", &NormalizeError::NotAnObject);
        assert_eq!(ev.kind, EventKind::Error);
        assert_eq!(ev.attribution, Attribution::Direct);
        assert_eq!(ev.session, UNKNOWN_SESSION);
        assert_eq!(ev.raw_event_ref.as_deref(), Some("raw-9"));
        assert!(ev.payload["error"].is_string());
    }
}
