//! Golden-fixture lint (issue #8).
//!
//! Loads every `tests/fixtures/<scenario>/hooks.jsonl`, validates each line as a
//! hook payload with the expected fields, and mechanically asserts no real
//! paths / usernames / secrets / raw ids leaked through sanitization.
//!
//! Two roles:
//! 1. Sanitization gate — a leaked path or secret is a Critical bug (ADR-0002).
//! 2. Canary — the per-event required-field checks fail if an upstream Claude
//!    Code release renames or drops a hook field, surfacing a payload-shape diff.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// Locate the repo-root `tests/fixtures` dir relative to this crate.
fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("fixtures")
}

/// Scenario dirs that contain a `hooks.jsonl`, sorted for determinism.
fn scenario_files() -> Vec<(String, PathBuf)> {
    let root = fixtures_root();
    let mut out = Vec::new();
    for entry in fs::read_dir(&root).expect("read tests/fixtures") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            let hooks = path.join("hooks.jsonl");
            if hooks.is_file() {
                let name = entry.file_name().to_string_lossy().into_owned();
                out.push((name, hooks));
            }
        }
    }
    out.sort();
    out
}

fn load_lines(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

// --- mechanical scanners (regex-free, byte-safe for UTF-8 payloads) ----------

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

/// Whole-word (ASCII-boundary) containment, so masking `user` does not trip on
/// substrings like `superuser`.
fn contains_word(haystack: &str, word: &str) -> bool {
    let (hb, wb) = (haystack.as_bytes(), word.as_bytes());
    if wb.is_empty() || hb.len() < wb.len() {
        return false;
    }
    for start in 0..=hb.len() - wb.len() {
        if &hb[start..start + wb.len()] == wb {
            let before = start == 0 || !is_word_byte(hb[start - 1]);
            let after_i = start + wb.len();
            let after = after_i == hb.len() || !is_word_byte(hb[after_i]);
            if before && after {
                return true;
            }
        }
    }
    false
}

/// Detect a raw `8-4-4-4-12` hex UUID (sanitizer replaces these with
/// non-hex placeholders like `session-basic` / `uuid-0001`).
fn contains_hex_uuid(s: &str) -> bool {
    const GROUPS: [usize; 5] = [8, 4, 4, 4, 12];
    const TOTAL: usize = 36; // 32 hex + 4 hyphens
    let b = s.as_bytes();
    if b.len() < TOTAL {
        return false;
    }
    'start: for start in 0..=b.len() - TOTAL {
        let mut i = start;
        for (gi, &g) in GROUPS.iter().enumerate() {
            for _ in 0..g {
                if !b[i].is_ascii_hexdigit() {
                    continue 'start;
                }
                i += 1;
            }
            if gi + 1 < GROUPS.len() {
                if b[i] != b'-' {
                    continue 'start;
                }
                i += 1;
            }
        }
        return true;
    }
    false
}

/// Detect a raw tool_use_id (`toolu_` + base62). The sanitizer maps these to
/// all-digit placeholders, so any alphabetic char in the trailing run is a leak.
fn contains_raw_toolu_id(s: &str) -> bool {
    let b = s.as_bytes();
    let needle = b"toolu_";
    if b.len() < needle.len() {
        return false;
    }
    for start in 0..=b.len() - needle.len() {
        if &b[start..start + needle.len()] == needle {
            let mut i = start + needle.len();
            while i < b.len() && is_word_byte(b[i]) {
                if b[i].is_ascii_alphabetic() {
                    return true;
                }
                i += 1;
            }
        }
    }
    false
}

/// Detect a raw Codex call id (`"call_` + base62). Fixtures use all-digit
/// placeholders; the JSON key `"call_id"` is not an id and is skipped.
fn contains_raw_call_id(s: &str) -> bool {
    const KEY_SUFFIX: &[u8] = b"id";
    let b = s.as_bytes();
    let needle = b"\"call_";
    if b.len() < needle.len() {
        return false;
    }
    for start in 0..=b.len() - needle.len() {
        if &b[start..start + needle.len()] == needle {
            let run_start = start + needle.len();
            let mut i = run_start;
            while i < b.len() && is_word_byte(b[i]) {
                i += 1;
            }
            let run = &b[run_start..i];
            if run != KEY_SUFFIX && run.iter().any(u8::is_ascii_alphabetic) {
                return true;
            }
        }
    }
    false
}

/// Detect a `/home/<name>` path whose first segment is anything other than the
/// sanitizer's `user` placeholder. Catches leaked Linux home paths (and thus
/// path-embedded usernames) regardless of which machine runs this test.
fn contains_non_placeholder_home(s: &str) -> bool {
    const PREFIX: &str = "/home/";
    const PLACEHOLDER: &str = "user";
    let mut rest = s;
    while let Some(pos) = rest.find(PREFIX) {
        let after = &rest[pos + PREFIX.len()..];
        let segment_end = after
            .find(|c: char| c == '/' || c.is_whitespace() || c == '"' || c == '\'' || c == '\\')
            .unwrap_or(after.len());
        let segment = &after[..segment_end];
        if !segment.is_empty() && segment != PLACEHOLDER {
            return true;
        }
        rest = after;
    }
    false
}

/// Substrings that must never appear (paths + known secret/token prefixes).
const FORBIDDEN_SUBSTRINGS: &[&str] = &[
    "/Users/",
    "/private/tmp",
    "/var/folders",
    "sk-ant-",
    "ghp_",
    "gho_",
    "ghs_",
    "github_pat_",
    "AKIA",
    "xoxb-",
];

/// Real identity tokens derived from the current environment (no hardcoded
/// names): the machine that captures/edits fixtures must not leak its own
/// `$USER` or `$HOME` (task requirement: "no real $USER strings").
///
/// Known limitation: this only sees the *current* runner's identity, so it is
/// strongest when run on the capture machine (`just verify` before commit —
/// the documented workflow). On CI it degrades to a no-op for the capturer's
/// name; path-embedded usernames are still caught machine-independently by
/// `contains_non_placeholder_home` and the `/Users/` forbidden substring.
fn env_identity_tokens() -> Vec<String> {
    // The sanitizer's placeholder; must not be treated as a real identity, or a
    // machine whose real user is literally `user` would trip on `/home/user`.
    const PLACEHOLDER: &str = "user";
    let mut tokens = Vec::new();
    if let Ok(user) = std::env::var("USER") {
        if user.len() >= 2 && user != PLACEHOLDER {
            tokens.push(user);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if let Some(base) = Path::new(&home).file_name() {
            let base = base.to_string_lossy().into_owned();
            if base.len() >= 2 && base != PLACEHOLDER {
                tokens.push(base);
            }
        }
    }
    tokens
}

#[test]
fn required_scenarios_present() {
    let names: Vec<String> = scenario_files().into_iter().map(|(n, _)| n).collect();
    for required in [
        "session-basic",
        "session-with-failure",
        "codex-completed",
        "claude-tool-failure",
        "claude-subagent",
        "codex-subagent",
        "codex-rollout-structured",
        "codex-rollout-text-only",
    ] {
        assert!(
            names.iter().any(|n| n == required),
            "missing required fixture scenario `{required}`; found {names:?}"
        );
    }
    assert!(
        names.len() >= 2,
        "expected at least 2 scenarios, got {names:?}"
    );
}

#[test]
fn every_line_is_a_json_object() {
    for (scenario, path) in scenario_files() {
        let lines = load_lines(&path);
        assert!(!lines.is_empty(), "{scenario}: no events");
        for (i, line) in lines.iter().enumerate() {
            let value: Value = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("{scenario} line {}: invalid JSON: {e}", i + 1));
            assert!(
                value.is_object(),
                "{scenario} line {}: expected a JSON object",
                i + 1
            );
        }
    }
}

/// Canary: expected field set per hook event. Renames/removals upstream fail here.
#[test]
fn hook_payloads_have_expected_fields() {
    // Fields required on every hook payload.
    let common = ["hook_event_name", "session_id", "cwd", "transcript_path"];
    for (scenario, path) in scenario_files() {
        for (i, line) in load_lines(&path).iter().enumerate() {
            let ln = i + 1;
            let obj: Value = serde_json::from_str(line).unwrap();
            for field in common {
                assert!(
                    obj.get(field).and_then(Value::as_str).is_some(),
                    "{scenario} line {ln}: missing string field `{field}`"
                );
            }
            let event = obj["hook_event_name"].as_str().unwrap();
            let extra: &[&str] = match event {
                "PreToolUse" => &["tool_name", "tool_input", "tool_use_id"],
                "PostToolUse" => &["tool_name", "tool_input", "tool_response", "tool_use_id"],
                "PostToolUseFailure" => &["tool_name", "tool_input", "tool_use_id", "error"],
                "Notification" => &["notification_type", "message"],
                "PermissionRequest" => &["tool_name", "tool_input"],
                "PermissionDenied" => &["tool_name", "tool_input", "tool_use_id", "reason"],
                "Interrupt" => &["turn_id"],
                "UserPromptSubmit" => &["prompt"],
                "Stop" => &["stop_hook_active"],
                "SessionStart" => &["source"],
                "SubagentStart" => &["agent_id", "agent_type"],
                "SubagentStop" => &[
                    "agent_id",
                    "agent_type",
                    "stop_hook_active",
                    "last_assistant_message",
                ],
                _ => &[],
            };
            for field in extra {
                assert!(
                    obj.get(*field).is_some(),
                    "{scenario} line {ln} ({event}): missing field `{field}`"
                );
            }
            if event == "PostToolUseFailure" {
                assert!(
                    obj["error"].is_string(),
                    "{scenario} line {ln}: error must be text"
                );
                assert!(obj["tool_input"].is_object());
                if let Some(flag) = obj.get("is_interrupt") {
                    assert!(
                        flag.is_boolean(),
                        "{scenario} line {ln}: is_interrupt must be boolean"
                    );
                }
            }
        }
    }
}

#[test]
fn failure_hook_fixture_is_explicitly_synthetic_and_doc_derived() {
    let path = fixtures_root().join("claude-tool-failure");
    let provenance: Value =
        serde_json::from_str(&fs::read_to_string(path.join("provenance.json")).unwrap()).unwrap();
    assert_eq!(provenance["provenance"], "synthetic");
    assert_eq!(
        provenance["contract_source"],
        "https://code.claude.com/docs/en/hooks#posttoolusefailure"
    );
    assert!(provenance["description"]
        .as_str()
        .unwrap()
        .contains("hand-written"));
    assert!(provenance.get("captured_with").is_none());
    assert!(provenance.get("captured_on").is_none());
    let hooks = load_lines(&path.join("hooks.jsonl"));
    assert_eq!(
        provenance["event_count"].as_u64().unwrap() as usize,
        hooks.len()
    );
}

#[test]
fn subagent_fixtures_are_explicitly_synthetic_and_doc_derived() {
    for (scenario, source) in [
        (
            "claude-subagent",
            "https://code.claude.com/docs/en/hooks#subagentstop",
        ),
        ("codex-subagent", "https://learn.chatgpt.com/docs/hooks"),
    ] {
        let path = fixtures_root().join(scenario);
        let provenance: Value =
            serde_json::from_str(&fs::read_to_string(path.join("provenance.json")).unwrap())
                .unwrap();
        assert_eq!(provenance["provenance"], "synthetic", "{scenario}");
        assert_eq!(provenance["contract_source"], source, "{scenario}");
        assert!(provenance.get("captured_with").is_none(), "{scenario}");
        let hooks = load_lines(&path.join("hooks.jsonl"));
        assert_eq!(
            provenance["event_count"].as_u64().unwrap() as usize,
            hooks.len(),
            "{scenario}"
        );
    }
}

#[test]
fn otel_fixture_is_explicitly_synthetic_and_doc_derived() {
    let path = fixtures_root().join("otel-nested");
    let provenance: Value =
        serde_json::from_str(&fs::read_to_string(path.join("provenance.json")).unwrap()).unwrap();
    assert_eq!(provenance["provenance"], "synthetic");
    assert_eq!(
        provenance["contract_source"],
        "https://code.claude.com/docs/en/hooks#subagentstop"
    );
    assert!(provenance["description"]
        .as_str()
        .unwrap()
        .contains("Hand-written"));
    assert!(provenance.get("captured_with").is_none());
    let hooks = load_lines(&path.join("hooks.jsonl"));
    assert_eq!(
        provenance["event_count"].as_u64().unwrap() as usize,
        hooks.len()
    );
}

/// The sanitization gate: no real paths, usernames, secrets, or raw ids.
#[test]
fn fixtures_contain_no_unsanitized_data() {
    let identity = env_identity_tokens();
    for (scenario, path) in scenario_files() {
        for (i, line) in load_lines(&path).iter().enumerate() {
            let ln = i + 1;
            for bad in FORBIDDEN_SUBSTRINGS {
                assert!(
                    !line.contains(bad),
                    "{scenario} line {ln}: forbidden substring {bad:?} (unsanitized data)"
                );
            }
            for token in &identity {
                assert!(
                    !contains_word(line, token),
                    "{scenario} line {ln}: leaked environment identity token {token:?}"
                );
            }
            assert!(
                !contains_non_placeholder_home(line),
                "{scenario} line {ln}: non-placeholder /home/<name> path (leaked username)"
            );
            assert!(
                !contains_hex_uuid(line),
                "{scenario} line {ln}: raw hex UUID left unsanitized"
            );
            assert!(
                !contains_raw_toolu_id(line),
                "{scenario} line {ln}: raw tool_use_id left unsanitized"
            );
            assert!(
                !contains_raw_call_id(line),
                "{scenario} line {ln}: raw Codex call id left unsanitized"
            );
        }
    }
}

/// Codex rollout fixtures (issue #86): synthetic, labelled as such, and held
/// to the same sanitization gate as hook payloads.
#[test]
fn rollout_fixtures_are_synthetic_and_sanitized() {
    let identity = env_identity_tokens();
    for scenario in ["codex-rollout-structured", "codex-rollout-text-only"] {
        let path = fixtures_root().join(scenario);
        let provenance: Value =
            serde_json::from_str(&fs::read_to_string(path.join("provenance.json")).unwrap())
                .unwrap();
        assert_eq!(provenance["provenance"], "synthetic", "{scenario}");
        assert_eq!(
            provenance["rollout"]["provenance"], "synthetic",
            "{scenario}"
        );
        assert!(provenance.get("captured_with").is_none(), "{scenario}");
        let hooks = load_lines(&path.join("hooks.jsonl"));
        assert_eq!(
            provenance["event_count"].as_u64().unwrap() as usize,
            hooks.len(),
            "{scenario}"
        );
        let rollout = load_lines(&path.join("rollout.jsonl"));
        assert_eq!(
            provenance["rollout"]["line_count"].as_u64().unwrap() as usize,
            rollout.len(),
            "{scenario}"
        );
        for (i, line) in rollout.iter().enumerate() {
            let ln = i + 1;
            let value: Value = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("{scenario} rollout line {ln}: invalid JSON: {e}"));
            assert!(value["type"].is_string(), "{scenario} rollout line {ln}");
            for bad in FORBIDDEN_SUBSTRINGS {
                assert!(!line.contains(bad), "{scenario} rollout line {ln}: {bad:?}");
            }
            for token in &identity {
                assert!(!contains_word(line, token), "{scenario} rollout line {ln}");
            }
            assert!(
                !contains_non_placeholder_home(line),
                "{scenario} rollout line {ln}"
            );
            assert!(!contains_hex_uuid(line), "{scenario} rollout line {ln}");
            assert!(!contains_raw_toolu_id(line), "{scenario} rollout line {ln}");
            assert!(!contains_raw_call_id(line), "{scenario} rollout line {ln}");
        }
    }
}

#[test]
fn raw_call_id_scanner_flags_real_ids_but_not_the_key_or_placeholders() {
    assert!(contains_raw_call_id(r#"{"call_id":"call_Ab12Cd"}"#));
    assert!(!contains_raw_call_id(
        r#"{"call_id":"call_0000000000000001"}"#
    ));
}

/// Canary + honest-observation check: in the failure scenario a failed Bash tool
/// call fires a `PreToolUse` with no matching `PostToolUse` (Claude Code
/// 2.1.198). If upstream starts emitting PostToolUse on failure, this fails —
/// which is the signal to re-inspect the fixtures.
#[test]
fn failure_fixture_has_unpaired_pretooluse() {
    let path = fixtures_root()
        .join("session-with-failure")
        .join("hooks.jsonl");
    let mut pre = Vec::new();
    let mut post = Vec::new();
    for line in load_lines(&path) {
        let obj: Value = serde_json::from_str(&line).unwrap();
        let id = obj
            .get("tool_use_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        match obj["hook_event_name"].as_str().unwrap() {
            "PreToolUse" => pre.extend(id),
            "PostToolUse" => post.extend(id),
            _ => {}
        }
    }
    let unpaired = pre.iter().filter(|id| !post.contains(id)).count();
    assert!(
        unpaired >= 1,
        "expected at least one PreToolUse without a matching PostToolUse (a failed tool call)"
    );
}

#[test]
fn codex_fixture_pairs_both_commands_without_structured_exit_status() {
    let path = fixtures_root().join("codex-completed").join("hooks.jsonl");
    let values: Vec<Value> = load_lines(&path)
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let calls: Vec<_> = values
        .iter()
        .filter(|value| value["hook_event_name"] == "PreToolUse")
        .collect();
    let results: Vec<_> = values
        .iter()
        .filter(|value| value["hook_event_name"] == "PostToolUse")
        .collect();
    assert_eq!(calls.len(), 2);
    assert_eq!(results.len(), calls.len());
    for call in calls {
        assert_eq!(call["tool_name"], "Bash");
        let result = results
            .iter()
            .find(|result| result["tool_use_id"] == call["tool_use_id"])
            .expect("both Bash calls have a result");
        assert!(result["tool_response"].is_string());
        assert!(result.get("exit_code").is_none());
        assert!(result.get("status").is_none());
        assert_eq!(result["tool_input"], call["tool_input"]);
    }
    let provenance: Value = serde_json::from_str(
        &fs::read_to_string(path.parent().unwrap().join("provenance.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(provenance["provenance"], "synthetic");
}

/// Compatibility fixtures (#97) are hand-written from the hooks references,
/// never captures: each one must say so, and name its contract and the date it
/// was checked against.
#[test]
fn compat_fixtures_are_explicitly_synthetic_and_doc_derived() {
    let compat: Vec<_> = scenario_files()
        .into_iter()
        .filter(|(name, _)| name.starts_with("compat-"))
        .collect();
    assert!(
        compat.len() >= 14,
        "expected the compat matrix, got {compat:?}"
    );
    for (scenario, hooks) in compat {
        let dir = hooks.parent().unwrap();
        let provenance: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("provenance.json")).unwrap())
                .unwrap();
        assert_eq!(provenance["scenario"], scenario.as_str());
        assert_eq!(provenance["provenance"], "synthetic", "{scenario}");
        let expected_source = if scenario.starts_with("compat-claude-") {
            "https://code.claude.com/docs/en/hooks"
        } else {
            assert!(scenario.starts_with("compat-codex-"), "{scenario}");
            "https://learn.chatgpt.com/docs/hooks"
        };
        assert_eq!(provenance["contract_source"], expected_source, "{scenario}");
        assert!(provenance["contract_verified_on"].is_string(), "{scenario}");
        assert!(provenance.get("captured_with").is_none(), "{scenario}");
        assert!(provenance.get("captured_on").is_none(), "{scenario}");
        let lines = load_lines(&hooks);
        assert_eq!(
            provenance["event_count"].as_u64().unwrap() as usize,
            lines.len(),
            "{scenario}"
        );
        for line in lines {
            let obj: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(obj["session_id"], scenario.as_str(), "{scenario}");
        }
    }
}
