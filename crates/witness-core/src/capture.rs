//! Capture profiles (issue #98): how much of a hook payload is persisted.
//!
//! - [`CaptureProfile::Full`] (default): the source record is kept as received,
//!   apart from the signal-text omission in [`crate::hooks`].
//! - [`CaptureProfile::Minimal`] (opt-in): only allowlisted metadata is kept
//!   (event name, ids, tool name, cwd, file paths named by a tool input, timing
//!   and boolean status fields). Prompt text, tool input other than file paths,
//!   tool output, error text, final messages and transcript prose are omitted,
//!   and every omitted field is named in an explicit marker.
//!
//! Minimization is an allowlist, not a secret scanner: anything outside the
//! list is dropped whatever it contains, and anything inside it (a file path, a
//! cwd, a session id) is kept whatever it contains. It is best effort, not a
//! data-loss-prevention guarantee. A minimized record is never verbatim and is
//! always labelled with [`CAPTURE_MINIMAL_V1`].
//!
//! This module is pure: no I/O, no clock.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::event::{AgentEvent, EventKind};

/// Versioned label of the minimal allowlist. Recorded on every minimized raw
/// record and normalized event so a later reader knows which rule was applied.
/// A change to [`METADATA_FIELDS`] or [`TOOL_INPUT_PATH_FIELDS`] must bump it.
pub const CAPTURE_MINIMAL_V1: &str = "minimal-v1";
/// Omitted-field entry meaning the whole payload was dropped (it was not a JSON
/// object, so no metadata could be kept).
pub const OMITTED_WHOLE_PAYLOAD: &str = "*";
/// Normalized-payload key carrying the capture marker of a minimized event.
pub const FIELD_CAPTURE: &str = "capture";
/// Field of an [`EventKind::Error`] payload written by the recorder itself.
const FIELD_ERROR: &str = "error";
/// Hook payload field holding a tool's arguments.
const FIELD_TOOL_INPUT: &str = "tool_input";

/// Scalar fields kept by the minimal profile. A listed field whose value is an
/// object or array is still omitted, so structured content cannot hide behind
/// an allowlisted name.
const METADATA_FIELDS: &[&str] = &[
    // Identity and routing.
    "hook_event_name",
    "session_id",
    "transcript_path",
    "agent_transcript_path",
    "cwd",
    "permission_mode",
    "turn_id",
    "prompt_id",
    "agent_id",
    "agent_type",
    "model",
    // Tool identity and timing.
    "tool_name",
    "tool_use_id",
    "duration_ms",
    "is_interrupt",
    // Turn and session state.
    "source",
    "reason",
    "stop_hook_active",
    "notification_type",
    // Transcript-derived event metadata (the prose itself is omitted).
    "role",
    "transcript_type",
    "adapter_version",
];

/// String fields of `tool_input` kept by the minimal profile: the file or
/// directory a tool names. Everything else in `tool_input` is omitted.
const TOOL_INPUT_PATH_FIELDS: &[&str] = &["file_path", "notebook_path", "path"];

/// How much of each payload is persisted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureProfile {
    /// Keep source records as received (the behavior before issue #98).
    #[default]
    Full,
    /// Keep allowlisted metadata only; omit content with explicit markers.
    Minimal,
}

impl CaptureProfile {
    /// Parse a user-supplied profile name (`full` / `minimal`, case-insensitive).
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "full" => Some(Self::Full),
            "minimal" => Some(Self::Minimal),
            _ => None,
        }
    }

    /// The profile's user-facing name.
    pub fn label(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Minimal => "minimal",
        }
    }

    /// The versioned marker recorded on minimized records; `None` for `full`.
    pub fn marker(self) -> Option<&'static str> {
        match self {
            Self::Full => None,
            Self::Minimal => Some(CAPTURE_MINIMAL_V1),
        }
    }
}

/// Minimize a JSON value in place to the minimal-profile allowlist.
///
/// Returns the omitted field names, sorted: top-level names as-is, `tool_input`
/// members as `tool_input.<name>`. A non-object value is replaced by an empty
/// object and reported as [`OMITTED_WHOLE_PAYLOAD`].
pub fn minimize_value(value: &mut Value) -> Vec<String> {
    let Value::Object(map) = value else {
        *value = Value::Object(Map::new());
        return vec![OMITTED_WHOLE_PAYLOAD.to_string()];
    };
    minimize_map(map, &[])
}

/// Minimize an object, additionally keeping the scalar fields in `extra_keep`.
fn minimize_map(map: &mut Map<String, Value>, extra_keep: &[&str]) -> Vec<String> {
    let mut omitted = Vec::new();
    let keys: Vec<String> = map.keys().cloned().collect();
    for key in keys {
        if key == FIELD_TOOL_INPUT {
            minimize_tool_input(map, &mut omitted);
            continue;
        }
        let allowed = METADATA_FIELDS.contains(&key.as_str()) || extra_keep.contains(&key.as_str());
        let scalar = map.get(&key).is_some_and(is_scalar);
        if !(allowed && scalar) {
            map.remove(&key);
            omitted.push(key);
        }
    }
    omitted.sort();
    omitted
}

/// Keep only path-naming string members of `tool_input`; drop it entirely when
/// it is not an object.
fn minimize_tool_input(map: &mut Map<String, Value>, omitted: &mut Vec<String>) {
    match map.get_mut(FIELD_TOOL_INPUT) {
        Some(Value::Object(input)) => {
            let keys: Vec<String> = input.keys().cloned().collect();
            for key in keys {
                let keep = TOOL_INPUT_PATH_FIELDS.contains(&key.as_str())
                    && input.get(&key).is_some_and(Value::is_string);
                if !keep {
                    input.remove(&key);
                    omitted.push(format!("{FIELD_TOOL_INPUT}.{key}"));
                }
            }
        }
        _ => {
            map.remove(FIELD_TOOL_INPUT);
            omitted.push(FIELD_TOOL_INPUT.to_string());
        }
    }
}

fn is_scalar(value: &Value) -> bool {
    !(value.is_object() || value.is_array())
}

/// Build the capture marker stored in a minimized event's payload.
pub fn capture_marker(profile_marker: &str, omitted: &[String]) -> Value {
    json!({ "profile": profile_marker, "omitted": omitted })
}

/// Minimize a normalized event's payload in place and attach a capture marker.
///
/// The recorder's own `error` text on an [`EventKind::Error`] event is kept
/// (it describes why the input could not be read, not the input). An existing
/// marker is replaced; previously omitted fields stay listed.
pub fn minimize_event(event: &mut AgentEvent, profile_marker: &str) -> Vec<String> {
    let previous = omitted_fields(&event.payload);
    let extra: &[&str] = if event.kind == EventKind::Error {
        &[FIELD_ERROR]
    } else {
        &[]
    };
    let mut omitted = match &mut event.payload {
        Value::Object(map) => {
            map.remove(FIELD_CAPTURE);
            minimize_map(map, extra)
        }
        other => minimize_value(other),
    };
    omitted.extend(previous);
    omitted.sort();
    omitted.dedup();
    if let Value::Object(map) = &mut event.payload {
        map.insert(
            FIELD_CAPTURE.to_string(),
            capture_marker(profile_marker, &omitted),
        );
    }
    omitted
}

/// Field names a minimized event's capture marker lists as omitted (empty for
/// an event recorded with the full profile).
pub fn omitted_fields(payload: &Value) -> Vec<String> {
    payload
        .get(FIELD_CAPTURE)
        .and_then(|marker| marker.get("omitted"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The capture profile marker on a normalized event, if it was minimized.
pub fn capture_profile_marker(payload: &Value) -> Option<&str> {
    payload
        .get(FIELD_CAPTURE)
        .and_then(|marker| marker.get("profile"))
        .and_then(Value::as_str)
}

/// Whether a minimized event's marker says `field` was omitted.
pub fn is_omitted(payload: &Value, field: &str) -> bool {
    omitted_fields(payload).iter().any(|name| name == field)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Attribution, Source, CONFIDENCE_CERTAIN};

    const CANARY: &str = "AW_CANARY_SECRET_capture_unit";

    #[test]
    fn profile_names_parse_case_insensitively_and_reject_unknown() {
        assert_eq!(
            CaptureProfile::parse("Minimal"),
            Some(CaptureProfile::Minimal)
        );
        assert_eq!(CaptureProfile::parse(" full "), Some(CaptureProfile::Full));
        assert_eq!(CaptureProfile::parse("redacted"), None);
        assert_eq!(CaptureProfile::default(), CaptureProfile::Full);
        assert_eq!(CaptureProfile::Full.marker(), None);
    }

    #[test]
    fn minimal_keeps_allowlisted_metadata_and_names_every_omission() {
        let mut value = json!({
            "hook_event_name": "PreToolUse",
            "session_id": "s1",
            "cwd": "/w",
            "tool_name": "Write",
            "tool_use_id": "t1",
            "tool_input": {"file_path": "/w/a.rs", "content": CANARY},
            "prompt": CANARY,
            "reason": {"nested": CANARY},
        });
        let omitted = minimize_value(&mut value);
        assert_eq!(omitted, vec!["prompt", "reason", "tool_input.content"]);
        assert_eq!(value["tool_input"], json!({"file_path": "/w/a.rs"}));
        assert_eq!(value["tool_name"], json!("Write"));
        assert!(!value.to_string().contains(CANARY));
    }

    #[test]
    fn non_object_payload_and_tool_input_are_dropped_whole() {
        let mut array = json!([CANARY]);
        assert_eq!(minimize_value(&mut array), vec![OMITTED_WHOLE_PAYLOAD]);
        assert_eq!(array, json!({}));

        let mut patch = json!({"tool_name": "apply_patch", "tool_input": [CANARY]});
        assert_eq!(minimize_value(&mut patch), vec!["tool_input"]);
        assert!(!patch.to_string().contains(CANARY));
    }

    #[test]
    fn minimize_event_keeps_recorder_error_text_but_not_tool_error_text() {
        let mut error = AgentEvent::new(
            1,
            "s",
            Source::Hooks,
            EventKind::Error,
            Attribution::Direct,
            CONFIDENCE_CERTAIN,
            json!({"error": "malformed hook JSON"}),
        );
        minimize_event(&mut error, CAPTURE_MINIMAL_V1);
        assert_eq!(error.payload["error"], json!("malformed hook JSON"));

        let mut failure = error.clone();
        failure.kind = EventKind::ToolFailure;
        failure.payload = json!({"error": CANARY, "tool_name": "Bash"});
        let omitted = minimize_event(&mut failure, CAPTURE_MINIMAL_V1);
        assert_eq!(omitted, vec!["error"]);
        assert!(is_omitted(&failure.payload, "error"));
        assert_eq!(
            capture_profile_marker(&failure.payload),
            Some(CAPTURE_MINIMAL_V1)
        );
        assert!(!failure.payload.to_string().contains(CANARY));
    }

    #[test]
    fn minimizing_twice_keeps_earlier_omissions_listed() {
        let mut event = AgentEvent::new(
            1,
            "s",
            Source::Hooks,
            EventKind::Prompt,
            Attribution::Direct,
            CONFIDENCE_CERTAIN,
            json!({"prompt": CANARY}),
        );
        minimize_event(&mut event, CAPTURE_MINIMAL_V1);
        let again = minimize_event(&mut event, CAPTURE_MINIMAL_V1);
        assert_eq!(again, vec!["prompt"]);
    }
}
