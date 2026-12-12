//! Capture-health facts derived from recorded data (#97). Pure: no I/O, no clock.
//!
//! Two views:
//!
//! - [`classify_raw`] sorts one stored source record into *why* it did or did
//!   not normalize (mapped hook, unmapped hook name, malformed JSON, …). It
//!   mirrors the receiver's decision without re-running it, so `doctor` can
//!   count input problems by class instead of parsing error strings.
//! - [`session_gaps`] lists what one session's normalized events say is
//!   missing or doubtful. Every field is a count or a fact from the record;
//!   none is a verdict. A missing result stays "missing", never "failed".

use std::collections::HashSet;

use serde::Serialize;
use serde_json::Value;

use crate::event::{AgentEvent, EventKind, Source};
use crate::hooks::{self, MAPPED_HOOK_EVENTS};
use crate::liveness::{self, ActivityState};
use crate::store::is_valid_session_id;

/// Longest hook name echoed back by diagnostics; longer names are masked.
const MAX_HOOK_NAME_LEN: usize = 64;
/// Shown instead of a hook name that is not a plain identifier, so diagnostics
/// never echo arbitrary payload text.
pub const MASKED_HOOK_NAME: &str = "<non-identifier>";
/// Payload field pairing tool calls with their results.
const FIELD_TOOL_USE_ID: &str = "tool_use_id";

/// Why a stored source record did or did not normalize.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawInputClass {
    /// A hook event this version maps.
    Mapped(String),
    /// A well-formed hook with a `hook_event_name` this version does not map.
    /// The name is passed through [`safe_hook_name`].
    Unmapped(String),
    /// Not valid JSON (empty input included).
    MalformedJson,
    /// Valid JSON that is not an object.
    NotAnObject,
    /// An object missing `session_id` or `hook_event_name`.
    MissingField(&'static str),
    /// A `session_id` that is not a safe path component.
    InvalidSessionId,
}

/// Classify one stored source record (the `raw` field of a raw record).
pub fn classify_raw(raw: &str) -> RawInputClass {
    let Ok(value) = serde_json::from_str::<Value>(raw.trim()) else {
        return RawInputClass::MalformedJson;
    };
    if !value.is_object() {
        return RawInputClass::NotAnObject;
    }
    let Some(session) = hooks::session_id_of(&value) else {
        return RawInputClass::MissingField(hooks::FIELD_SESSION_ID);
    };
    if !is_valid_session_id(session) {
        return RawInputClass::InvalidSessionId;
    }
    let Some(name) = hooks::hook_event_name_of(&value) else {
        return RawInputClass::MissingField(hooks::FIELD_HOOK_EVENT_NAME);
    };
    if MAPPED_HOOK_EVENTS.contains(&name) {
        RawInputClass::Mapped(name.to_string())
    } else {
        RawInputClass::Unmapped(safe_hook_name(name))
    }
}

/// A hook name fit to print: ASCII letters, digits and `_`, at most 64 bytes.
/// Anything else becomes [`MASKED_HOOK_NAME`].
pub fn safe_hook_name(name: &str) -> String {
    let plain = !name.is_empty()
        && name.len() <= MAX_HOOK_NAME_LEN
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if plain {
        name.to_string()
    } else {
        MASKED_HOOK_NAME.to_string()
    }
}

/// What one session's record says is missing or doubtful. Counts and facts
/// only; [`RecordingGaps::is_empty`] means none of these was found, not that
/// capture was complete.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RecordingGaps {
    /// Hook inputs that could not be normalized and were stored as `error`
    /// events (malformed JSON, unmapped hook name, missing field, ...).
    pub error_events: usize,
    /// Distinct tool calls with no recorded result or failure (calls without
    /// a `tool_use_id` count individually). Missing, not failed: the hook may
    /// not have fired, may not be registered, or the call may still run.
    pub tool_calls_without_result: usize,
    /// Tool hook events whose kind and `tool_use_id` were recorded more than
    /// once: possible duplicate deliveries (at-least-once transport).
    pub possible_duplicate_deliveries: usize,
    /// The last activity signal is a wait with nothing recorded after it that
    /// resolves it. Whether the wait was answered is not recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unresolved_wait_at_end: Option<ActivityState>,
    /// The session has events but none from hooks (transcript only).
    pub no_hook_events: bool,
}

impl RecordingGaps {
    /// Whether no gap of any listed kind was found.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Derive [`RecordingGaps`] from one session's events (file order).
pub fn session_gaps(events: &[AgentEvent]) -> RecordingGaps {
    let hook_events: Vec<&AgentEvent> = events
        .iter()
        .filter(|event| event.source == Source::Hooks)
        .collect();
    let mut gaps = RecordingGaps {
        no_hook_events: !events.is_empty() && hook_events.is_empty(),
        ..RecordingGaps::default()
    };

    // Keyed by a small tag because `EventKind` is not `Hash`.
    let mut seen: HashSet<(u8, &str)> = HashSet::new();
    let mut resolved: HashSet<&str> = HashSet::new();
    let mut calls: Vec<Option<&str>> = Vec::new();
    for event in &hook_events {
        let id = event.payload.get(FIELD_TOOL_USE_ID).and_then(Value::as_str);
        match event.kind {
            EventKind::Error => gaps.error_events += 1,
            EventKind::ToolCall => calls.push(id),
            EventKind::ToolResult | EventKind::ToolFailure => resolved.extend(id),
            _ => {}
        }
        let tag = match event.kind {
            EventKind::ToolCall => Some(0u8),
            EventKind::ToolResult => Some(1),
            EventKind::ToolFailure => Some(2),
            _ => None,
        };
        if let (Some(tag), Some(id)) = (tag, id) {
            if !seen.insert((tag, id)) {
                gaps.possible_duplicate_deliveries += 1;
            }
        }
    }
    let mut counted: HashSet<&str> = HashSet::new();
    gaps.tool_calls_without_result = calls
        .into_iter()
        .filter(|id| match id {
            None => true,
            Some(id) => !resolved.contains(id) && counted.insert(id),
        })
        .count();

    let state = liveness::activity_inputs(events).state;
    if matches!(
        state,
        ActivityState::WaitingPermission | ActivityState::WaitingInput
    ) {
        gaps.unresolved_wait_at_end = Some(state);
    }
    gaps
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Attribution, CONFIDENCE_CERTAIN};
    use serde_json::json;

    fn hook(kind: EventKind, payload: Value) -> AgentEvent {
        AgentEvent::new(
            1,
            "s",
            Source::Hooks,
            kind,
            Attribution::Direct,
            CONFIDENCE_CERTAIN,
            payload,
        )
    }

    #[test]
    fn raw_records_classify_by_reason_without_echoing_content() {
        let cases = [
            (
                r#"{"session_id":"s","hook_event_name":"Stop"}"#,
                RawInputClass::Mapped("Stop".into()),
            ),
            (
                r#"{"session_id":"s","hook_event_name":"PreCompact"}"#,
                RawInputClass::Unmapped("PreCompact".into()),
            ),
            (
                r#"{"session_id":"s","hook_event_name":"secret text here"}"#,
                RawInputClass::Unmapped(MASKED_HOOK_NAME.into()),
            ),
            ("{ not json", RawInputClass::MalformedJson),
            ("", RawInputClass::MalformedJson),
            ("[1,2]", RawInputClass::NotAnObject),
            (
                r#"{"hook_event_name":"Stop"}"#,
                RawInputClass::MissingField("session_id"),
            ),
            (
                r#"{"session_id":"s"}"#,
                RawInputClass::MissingField("hook_event_name"),
            ),
            (
                r#"{"session_id":"../x","hook_event_name":"Stop"}"#,
                RawInputClass::InvalidSessionId,
            ),
        ];
        for (raw, expected) in cases {
            assert_eq!(classify_raw(raw), expected, "for {raw:?}");
        }
        assert_eq!(safe_hook_name(&"A".repeat(65)), MASKED_HOOK_NAME);
    }

    #[test]
    fn missing_result_is_counted_apart_from_failure_and_duplicates() {
        let events = vec![
            hook(EventKind::ToolCall, json!({"tool_use_id": "a"})),
            hook(EventKind::ToolFailure, json!({"tool_use_id": "a"})),
            hook(EventKind::ToolCall, json!({"tool_use_id": "b"})),
            hook(EventKind::ToolCall, json!({"tool_use_id": "b"})),
            hook(EventKind::ToolCall, json!({})),
            hook(EventKind::Error, json!({"error": "x"})),
        ];
        let gaps = session_gaps(&events);
        // `a` failed explicitly: not a gap. `b` (twice) and the id-less call
        // have no result.
        assert_eq!(gaps.tool_calls_without_result, 2);
        assert_eq!(gaps.possible_duplicate_deliveries, 1);
        assert_eq!(gaps.error_events, 1);
        assert_eq!(gaps.unresolved_wait_at_end, None);
        assert!(!gaps.no_hook_events);
        assert!(!gaps.is_empty());
    }

    #[test]
    fn trailing_wait_is_unresolved_and_transcript_only_is_flagged() {
        let events = vec![
            hook(EventKind::ToolCall, json!({"tool_use_id": "a"})),
            hook(EventKind::ToolResult, json!({"tool_use_id": "a"})),
            hook(EventKind::PermissionRequest, json!({})),
        ];
        let gaps = session_gaps(&events);
        assert_eq!(
            gaps.unresolved_wait_at_end,
            Some(ActivityState::WaitingPermission)
        );
        assert_eq!(gaps.tool_calls_without_result, 0);

        let mut transcript = hook(EventKind::Prompt, json!({}));
        transcript.source = Source::Transcript;
        assert!(session_gaps(&[transcript]).no_hook_events);
        assert!(session_gaps(&[]).is_empty());
    }
}
