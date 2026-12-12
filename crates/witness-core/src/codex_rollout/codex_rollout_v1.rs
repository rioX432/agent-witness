//! Version 1 Codex rollout line parser.
//!
//! Field names come from the openai/codex source (see [`super::FORMAT_BASIS`]):
//! a rollout line is `{"timestamp": .., "type": <item>, "payload": {..}}`
//! (`RolloutLine` / `RolloutItemWire` in `codex-rs/history`). Recognized items:
//!
//! | line | fields read |
//! |---|---|
//! | `session_meta` | `cli_version`, `history_mode` |
//! | `turn_context` | `model` |
//! | `token_usage_record` | `response_id`, `model`, `usage.*` |
//! | `event_msg` / `token_count` | `info.total_token_usage.*` |
//! | `event_msg` / `turn_aborted` | `turn_id`, `reason` |
//! | `event_msg` / `exec_command_end` | `call_id`, `exit_code`, `status` |
//! | `event_msg` / `item_completed` with `item.type == "CommandExecution"` | `item.id`, `item.status`, `item.exit_code` |
//! | `response_item` / `function_call_output`, `custom_tool_call_output` | presence only |
//!
//! Nothing else is read. In particular `session_meta.base_instructions`,
//! messages, reasoning, `function_call.arguments`, `aggregated_output` and the
//! text of `function_call_output.output` are never read into a value that is
//! stored. A text-only `function_call_output` yields "exit unknown": its text is
//! not parsed for an exit code (that would be an `inferred` claim this version
//! does not make).

use serde_json::{Map, Value};

use super::{is_token, CodexTokens, CommandOutcome, OutcomeStatus, TurnInterrupt};

// Top-level rollout item types (`RolloutItemWire`, snake_case).
const T_SESSION_META: &str = "session_meta";
const T_TURN_CONTEXT: &str = "turn_context";
const T_TOKEN_USAGE_RECORD: &str = "token_usage_record";
const T_EVENT_MSG: &str = "event_msg";
const T_RESPONSE_ITEM: &str = "response_item";
/// Top-level item types this version knows and deliberately does not extract.
const KNOWN_IGNORED_ITEMS: &[&str] = &[
    "dynamic_tools_updated",
    "inter_agent_communication",
    "inter_agent_communication_metadata",
    "compacted",
    "world_state",
    "retained_context",
    "security_risk_score",
    "realtime_item",
];

// `event_msg` payload types we extract.
const E_TOKEN_COUNT: &str = "token_count";
const E_TURN_ABORTED: &str = "turn_aborted";
const E_EXEC_COMMAND_END: &str = "exec_command_end";
const E_ITEM_COMPLETED: &str = "item_completed";
/// `event_msg` payload types persisted by the referenced Codex versions that
/// this version deliberately does not extract (prose or not outcome-bearing).
const KNOWN_IGNORED_EVENTS: &[&str] = &[
    "user_message",
    "agent_message",
    "agent_reasoning",
    "agent_reasoning_raw_content",
    "context_compacted",
    "entered_review_mode",
    "exited_review_mode",
    "thread_rolled_back",
    "undo_completed",
    "turn_started",
    "turn_complete",
    "task_started",
    "task_complete",
    "thread_goal_updated",
    "thread_settings_applied",
    "raw_response_completed",
    "sub_agent_activity",
    "error",
    "web_search_end",
    "patch_apply_end",
    "mcp_tool_call_end",
    "view_image_tool_call",
    "image_generation_end",
    "dynamic_tool_call_request",
    "dynamic_tool_call_response",
    "collab_agent_spawn_end",
    "collab_agent_interaction_end",
    "collab_waiting_end",
    "collab_close_end",
    "collab_resume_end",
];

// `response_item` payload types (`ResponseItem`, snake_case).
const R_FUNCTION_CALL_OUTPUT: &str = "function_call_output";
const R_CUSTOM_TOOL_CALL_OUTPUT: &str = "custom_tool_call_output";
const KNOWN_IGNORED_RESPONSE_ITEMS: &[&str] = &[
    "additional_tools",
    "message",
    "agent_message",
    "reasoning",
    "local_shell_call",
    "function_call",
    "tool_search_call",
    "tool_search_output",
    "custom_tool_call",
    "web_search_call",
    "image_generation_call",
    "configuration_update",
    "compaction",
    "context_compaction",
];

/// `TurnItem` tag (not snake_cased upstream) for a command execution.
const ITEM_COMMAND_EXECUTION: &str = "CommandExecution";
/// `CommandExecutionStatus::InProgress`: not an outcome.
const STATUS_IN_PROGRESS: &str = "in_progress";

const SHAPE_ITEM_COMPLETED: &str = "event_msg.item_completed.CommandExecution";
const SHAPE_EXEC_COMMAND_END: &str = "event_msg.exec_command_end";

const FIELD_TYPE: &str = "type";
const FIELD_PAYLOAD: &str = "payload";

/// What one rollout line contributes.
pub(super) enum Item {
    SessionMeta {
        cli_version: Option<String>,
        history_mode: Option<String>,
    },
    TurnContext {
        model: String,
    },
    UsageRecord {
        response_id: Option<String>,
        model: Option<String>,
        usage: Option<CodexTokens>,
    },
    TokenCount {
        total: Option<CodexTokens>,
    },
    Outcome {
        call_id: String,
        outcome: CommandOutcome,
    },
    UnstructuredOutput,
    Interrupt(TurnInterrupt),
    IgnoredKnown,
    Unrecognized,
    Unparseable,
    Malformed,
}

/// A string field that passes [`is_token`]. `Err(())` when present but not a
/// token (malformed), `Ok(None)` when absent or null.
fn token_field(obj: &Map<String, Value>, key: &str) -> Result<Option<String>, ()> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if is_token(s) => Ok(Some(s.clone())),
        Some(_) => Err(()),
    }
}

/// Classify one rollout line.
pub(super) fn parse_line(line: &str) -> Item {
    let value: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(_) => return Item::Unparseable,
    };
    let Some(obj) = value.as_object() else {
        return Item::Unrecognized;
    };
    let Some(kind) = obj.get(FIELD_TYPE).and_then(Value::as_str) else {
        return Item::Unrecognized;
    };
    let payload = obj.get(FIELD_PAYLOAD).and_then(Value::as_object);
    match (kind, payload) {
        (T_SESSION_META, Some(p)) => session_meta(p),
        (T_TURN_CONTEXT, Some(p)) => match token_field(p, "model") {
            Ok(Some(model)) => Item::TurnContext { model },
            _ => Item::Malformed,
        },
        (T_TOKEN_USAGE_RECORD, Some(p)) => usage_record(p),
        (T_EVENT_MSG, Some(p)) => event_msg(p),
        (T_RESPONSE_ITEM, Some(p)) => response_item(p),
        (k, Some(_)) if KNOWN_IGNORED_ITEMS.contains(&k) => Item::IgnoredKnown,
        (
            T_SESSION_META | T_TURN_CONTEXT | T_TOKEN_USAGE_RECORD | T_EVENT_MSG | T_RESPONSE_ITEM,
            None,
        ) => Item::Malformed,
        _ => Item::Unrecognized,
    }
}

fn session_meta(p: &Map<String, Value>) -> Item {
    match (
        token_field(p, "cli_version"),
        token_field(p, "history_mode"),
    ) {
        (Ok(cli_version), Ok(history_mode)) => Item::SessionMeta {
            cli_version,
            history_mode,
        },
        _ => Item::Malformed,
    }
}

fn usage_record(p: &Map<String, Value>) -> Item {
    let response_id = token_field(p, "response_id").ok().flatten();
    let model = token_field(p, "model").ok().flatten();
    let usage = p.get("usage").and_then(read_tokens);
    Item::UsageRecord {
        response_id,
        model,
        usage,
    }
}

fn event_msg(p: &Map<String, Value>) -> Item {
    let Some(kind) = p.get(FIELD_TYPE).and_then(Value::as_str) else {
        return Item::Malformed;
    };
    match kind {
        E_TOKEN_COUNT => {
            // `info` is null when Codex only refreshed rate limits.
            let total = p
                .get("info")
                .and_then(Value::as_object)
                .and_then(|info| info.get("total_token_usage"))
                .and_then(read_tokens);
            Item::TokenCount { total }
        }
        E_TURN_ABORTED => match (token_field(p, "reason"), token_field(p, "turn_id")) {
            (Ok(Some(reason)), Ok(turn_id)) => Item::Interrupt(TurnInterrupt { turn_id, reason }),
            _ => Item::Malformed,
        },
        E_EXEC_COMMAND_END => exec_command_end(p),
        E_ITEM_COMPLETED => item_completed(p),
        k if KNOWN_IGNORED_EVENTS.contains(&k) => Item::IgnoredKnown,
        _ => Item::Unrecognized,
    }
}

/// Parse a status token. `None` = unknown token (format drift: malformed).
fn outcome_status(s: &str) -> Option<OutcomeStatus> {
    match s {
        "completed" => Some(OutcomeStatus::Completed),
        "failed" => Some(OutcomeStatus::Failed),
        "declined" => Some(OutcomeStatus::Declined),
        _ => None,
    }
}

/// An integer exit code that fits `i32`, or `Err` when present but not one.
fn exit_code_field(obj: &Map<String, Value>) -> Result<Option<i32>, ()> {
    match obj.get("exit_code") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .map(Some)
            .ok_or(()),
    }
}

fn exec_command_end(p: &Map<String, Value>) -> Item {
    let Ok(Some(call_id)) = token_field(p, "call_id") else {
        return Item::Malformed;
    };
    let Ok(exit_code) = exit_code_field(p) else {
        return Item::Malformed;
    };
    let status = match p.get("status") {
        None | Some(Value::Null) => OutcomeStatus::Unreported,
        Some(Value::String(s)) => match outcome_status(s) {
            Some(status) => status,
            None => return Item::Malformed,
        },
        Some(_) => return Item::Malformed,
    };
    if status == OutcomeStatus::Unreported && exit_code.is_none() {
        return Item::Malformed;
    }
    Item::Outcome {
        call_id,
        outcome: CommandOutcome {
            status,
            exit_code,
            shape: SHAPE_EXEC_COMMAND_END.to_string(),
            conflicting: false,
        },
    }
}

fn item_completed(p: &Map<String, Value>) -> Item {
    let Some(item) = p.get("item").and_then(Value::as_object) else {
        return Item::Malformed;
    };
    match item.get(FIELD_TYPE).and_then(Value::as_str) {
        Some(ITEM_COMMAND_EXECUTION) => {}
        // Other completed turn items (plans, messages, tool outputs, ...) are
        // documented but not outcome-bearing for this version.
        Some(_) => return Item::IgnoredKnown,
        None => return Item::Malformed,
    }
    let Ok(Some(call_id)) = token_field(item, "id") else {
        return Item::Malformed;
    };
    let Some(status) = item.get("status").and_then(Value::as_str) else {
        return Item::Malformed;
    };
    if status == STATUS_IN_PROGRESS {
        return Item::IgnoredKnown;
    }
    let Some(status) = outcome_status(status) else {
        return Item::Malformed;
    };
    let Ok(exit_code) = exit_code_field(item) else {
        return Item::Malformed;
    };
    Item::Outcome {
        call_id,
        outcome: CommandOutcome {
            status,
            exit_code,
            shape: SHAPE_ITEM_COMPLETED.to_string(),
            conflicting: false,
        },
    }
}

fn response_item(p: &Map<String, Value>) -> Item {
    match p.get(FIELD_TYPE).and_then(Value::as_str) {
        // The output body is text (or content items). Its presence says the call
        // returned; it carries no structured exit code, so the exit stays unknown.
        Some(R_FUNCTION_CALL_OUTPUT | R_CUSTOM_TOOL_CALL_OUTPUT) => Item::UnstructuredOutput,
        Some(k) if KNOWN_IGNORED_RESPONSE_ITEMS.contains(&k) => Item::IgnoredKnown,
        Some(_) => Item::Unrecognized,
        None => Item::Malformed,
    }
}

/// Read a `TokenUsage` object. `input_tokens` and `output_tokens` are required;
/// the other counters default to 0 when absent (older shapes omit
/// `cache_write_input_tokens`). Any present counter that is not a non-negative
/// integer makes the whole usage unusable rather than under-counted.
fn read_tokens(v: &Value) -> Option<CodexTokens> {
    let obj = v.as_object()?;
    let field = |key: &str, required: bool| -> Option<u64> {
        match obj.get(key) {
            None if !required => Some(0),
            None => None,
            Some(v) => v.as_u64(),
        }
    };
    Some(CodexTokens {
        input_tokens: field("input_tokens", true)?,
        cached_input_tokens: field("cached_input_tokens", false)?,
        cache_write_input_tokens: field("cache_write_input_tokens", false)?,
        output_tokens: field("output_tokens", true)?,
        reasoning_output_tokens: field("reasoning_output_tokens", false)?,
        total_tokens: field("total_tokens", false)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(line: &str) -> (String, CommandOutcome) {
        match parse_line(line) {
            Item::Outcome { call_id, outcome } => (call_id, outcome),
            _ => panic!("expected an outcome for {line}"),
        }
    }

    #[test]
    fn item_completed_command_execution_yields_structured_exit() {
        let line = r#"{"timestamp":"t","type":"event_msg","payload":{"type":"item_completed","thread_id":"th","turn_id":"turn-1","item":{"type":"CommandExecution","id":"call_9","command":["sh","-c","false"],"cwd":"/x","parsed_cmd":[],"source":"agent","status":"failed","aggregated_output":"secret output","exit_code":1},"completed_at_ms":5}}"#;
        let (id, o) = outcome(line);
        assert_eq!(id, "call_9");
        assert_eq!(o.status, OutcomeStatus::Failed);
        assert_eq!(o.exit_code, Some(1));
        assert_eq!(o.shape, SHAPE_ITEM_COMPLETED);
    }

    #[test]
    fn in_progress_command_is_not_an_outcome() {
        let line = r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"CommandExecution","id":"c","status":"in_progress"}}}"#;
        assert!(matches!(parse_line(line), Item::IgnoredKnown));
    }

    #[test]
    fn command_without_exit_code_has_status_only() {
        let line = r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"CommandExecution","id":"c","status":"completed"}}}"#;
        let (_, o) = outcome(line);
        assert_eq!(o.exit_code, None);
        assert_eq!(o.displayable_exit(), None);
    }

    #[test]
    fn exec_command_end_reads_call_id_exit_and_status() {
        let line = r#"{"type":"event_msg","payload":{"type":"exec_command_end","call_id":"call_2","turn_id":"t","exit_code":0,"status":"completed","aggregated_output":"x"}}"#;
        let (id, o) = outcome(line);
        assert_eq!(id, "call_2");
        assert_eq!(o.exit_code, Some(0));
        assert_eq!(o.status, OutcomeStatus::Completed);
    }

    #[test]
    fn text_only_function_call_output_never_yields_an_exit_code() {
        // Even text that *looks* like it states an exit code is not parsed.
        let line = r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"call_3","output":"Exit code: 1\nWall time: 0.1 seconds"}}"#;
        assert!(matches!(parse_line(line), Item::UnstructuredOutput));
        let json_text = r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"call_3","output":"{\"output\":\"x\",\"metadata\":{\"exit_code\":1}}"}}"#;
        assert!(matches!(parse_line(json_text), Item::UnstructuredOutput));
    }

    #[test]
    fn unknown_status_or_non_integer_exit_is_malformed_not_guessed() {
        for line in [
            r#"{"type":"event_msg","payload":{"type":"exec_command_end","call_id":"c","exit_code":0,"status":"succeeded"}}"#,
            r#"{"type":"event_msg","payload":{"type":"exec_command_end","call_id":"c","exit_code":"1","status":"completed"}}"#,
            r#"{"type":"event_msg","payload":{"type":"exec_command_end","exit_code":0,"status":"completed"}}"#,
            r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"CommandExecution","id":"c","status":"done","exit_code":0}}}"#,
            r#"{"type":"event_msg","payload":{"type":"turn_aborted","reason":"a reason with spaces"}}"#,
        ] {
            assert!(matches!(parse_line(line), Item::Malformed), "{line}");
        }
    }

    #[test]
    fn unknown_shapes_are_unrecognized_and_known_ones_ignored() {
        for line in [
            r#"{"type":"brand_new_item","payload":{}}"#,
            r#"{"type":"event_msg","payload":{"type":"brand_new_event"}}"#,
            r#"{"type":"response_item","payload":{"type":"brand_new_response"}}"#,
            r#"{"no_type":1}"#,
            r#"[1]"#,
        ] {
            assert!(matches!(parse_line(line), Item::Unrecognized), "{line}");
        }
        for line in [
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[]}}"#,
            r#"{"type":"response_item","payload":{"type":"reasoning","summary":[]}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{}","call_id":"c"}}"#,
            r#"{"type":"event_msg","payload":{"type":"agent_message","message":"hi"}}"#,
            r#"{"type":"compacted","payload":{"message":"summary"}}"#,
        ] {
            assert!(matches!(parse_line(line), Item::IgnoredKnown), "{line}");
        }
        assert!(matches!(parse_line("{nope"), Item::Unparseable));
    }

    #[test]
    fn session_meta_reads_only_version_and_history_mode() {
        let line = r#"{"type":"session_meta","payload":{"id":"th","session_id":"th","timestamp":"t","cwd":"/x","originator":"codex_cli_rs","cli_version":"0.177.3","history_mode":"paginated","base_instructions":{"text":"long prompt text"}}}"#;
        match parse_line(line) {
            Item::SessionMeta {
                cli_version,
                history_mode,
            } => {
                assert_eq!(cli_version.as_deref(), Some("0.177.3"));
                assert_eq!(history_mode.as_deref(), Some("paginated"));
            }
            _ => panic!("expected session meta"),
        }
    }

    #[test]
    fn negative_or_missing_required_token_counters_reject_the_usage() {
        assert!(read_tokens(&serde_json::json!({"input_tokens":1,"output_tokens":2})).is_some());
        assert!(read_tokens(&serde_json::json!({"input_tokens":-1,"output_tokens":2})).is_none());
        assert!(read_tokens(&serde_json::json!({"output_tokens":2})).is_none());
        assert!(read_tokens(
            &serde_json::json!({"input_tokens":1,"output_tokens":2,"cached_input_tokens":"x"})
        )
        .is_none());
    }
}
