//! Declared inputs of an evidence bundle: the user's criteria file
//! (`agent-witness.criteria.v0`) and attestation lines
//! (`agent-witness.attestation.v0`), ADR-0012 §2.
//!
//! Both are data. Nothing in them is executed, and neither has a free-text
//! field, so they cannot carry logs, output or instructions into a bundle.
//! An invalid attestation line is rejected with its line number and a reason
//! code, never its content; an invalid criteria file is refused whole,
//! because the user wrote it and can fix it.

use std::collections::BTreeSet;

use agent_witness_core::task::{check_id, check_label};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::chain::digest_label;
use super::revision::is_object_id;
use crate::citations;

/// Criteria file schema label.
pub const CRITERIA_SCHEMA: &str = "agent-witness.criteria.v0";
/// Attestation record schema label.
pub const ATTESTATION_SCHEMA: &str = "agent-witness.attestation.v0";
/// Longest declared command, in bytes.
const MAX_COMMAND_LEN: usize = 4096;
/// Longest attestation line, in bytes.
const MAX_LINE_LEN: usize = 64 * 1024;
/// Most evidence references one attestation may carry.
const MAX_EVIDENCE_REFS: usize = 64;
/// Longest artifact path, in bytes.
const MAX_ARTIFACT_PATH_LEN: usize = 1024;
/// Prefix of a worktree digest.
const WORKTREE_DIGEST_PREFIX: &str = "sha256:";
/// Hex length of a SHA-256 digest.
const SHA256_HEX_LEN: usize = 64;

/// One declared acceptance criterion: an id and the checks that cover it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CriterionDecl {
    pub id: String,
    pub checks: Vec<String>,
}

/// One declared check: an id and, optionally, the exact command that runs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckDecl {
    pub id: String,
    #[serde(default)]
    pub command: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CriteriaFile {
    schema: String,
    #[serde(default)]
    criteria: Vec<CriterionDecl>,
    #[serde(default)]
    checks: Vec<CheckDecl>,
    #[serde(default)]
    artifacts: Vec<String>,
}

/// A validated criteria file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Criteria {
    /// `sha256:` of the file bytes as read.
    pub file_sha256: String,
    pub criteria: Vec<CriterionDecl>,
    pub checks: Vec<CheckDecl>,
    pub artifacts: Vec<String>,
}

/// Parse and validate a criteria file. Refuses the whole file on any error.
pub fn parse_criteria(bytes: &[u8]) -> Result<Criteria> {
    let file: CriteriaFile = serde_json::from_slice(bytes)
        .map_err(|e| anyhow::anyhow!("criteria file is not valid {CRITERIA_SCHEMA} JSON: {e}"))?;
    if file.schema != CRITERIA_SCHEMA {
        bail!("criteria file schema must be {CRITERIA_SCHEMA:?}");
    }
    let mut check_ids = BTreeSet::new();
    for check in &file.checks {
        if check_id(&check.id).is_err() {
            bail!("check id {:?} is not a valid identifier", check.id);
        }
        if !check_ids.insert(check.id.as_str()) {
            bail!("check id {:?} is declared twice", check.id);
        }
        if let Some(command) = &check.command {
            if command.trim().is_empty() || command.len() > MAX_COMMAND_LEN {
                bail!("check {:?} has an empty or overlong command", check.id);
            }
        }
    }
    let mut criterion_ids = BTreeSet::new();
    for criterion in &file.criteria {
        if check_id(&criterion.id).is_err() {
            bail!("criterion id {:?} is not a valid identifier", criterion.id);
        }
        if !criterion_ids.insert(criterion.id.as_str()) {
            bail!("criterion id {:?} is declared twice", criterion.id);
        }
        if criterion.checks.is_empty() {
            bail!("criterion {:?} names no check", criterion.id);
        }
        for check in &criterion.checks {
            if !check_ids.contains(check.as_str()) {
                bail!(
                    "criterion {:?} names check {check:?}, which is not declared",
                    criterion.id
                );
            }
        }
    }
    for path in &file.artifacts {
        if let Err(reason) = check_artifact_path(path) {
            bail!("artifact path {path:?} is refused ({reason})");
        }
    }
    Ok(Criteria {
        file_sha256: digest_label(bytes),
        criteria: file.criteria,
        checks: file.checks,
        artifacts: file.artifacts,
    })
}

/// An artifact path must be relative, without `..`, empty or `.` components
/// and without a backslash, so it always names a file under the repository.
pub fn check_artifact_path(path: &str) -> Result<(), &'static str> {
    if path.is_empty() || path.len() > MAX_ARTIFACT_PATH_LEN {
        return Err("empty_or_overlong");
    }
    if path.starts_with('/') || path.starts_with('~') || path.contains('\\') {
        return Err("not_relative");
    }
    if path.chars().any(char::is_control) {
        return Err("control_character");
    }
    if path
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err("traversal_or_empty_component");
    }
    Ok(())
}

/// Result an attestation reports. A typed value, never parsed from output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttestedResult {
    Passed,
    Failed,
    Error,
    Skipped,
}

impl AttestedResult {
    pub fn label(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Error => "error",
            Self::Skipped => "skipped",
        }
    }
}

/// Who says they produced an attestation. Declared, not authenticated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Ci,
    Verifier,
    Harness,
    Human,
}

impl SourceKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ci => "ci",
            Self::Verifier => "verifier",
            Self::Harness => "harness",
            Self::Human => "human",
        }
    }
}

/// The declared source of an attestation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttestationSource {
    pub kind: SourceKind,
    /// A label (ADR-0010 label rule): no URL, path or userinfo.
    pub id: String,
}

/// The revision an attestation says it checked. At least one field.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttestedRevision {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_digest: Option<String>,
}

/// One attestation record (`agent-witness.attestation.v0`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attestation {
    pub schema: String,
    pub check_id: String,
    pub result: AttestedResult,
    pub revision: AttestedRevision,
    pub source: AttestationSource,
    /// RFC 3339 instant with an explicit offset.
    pub ts: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_refs: Vec<String>,
}

/// Why an attestation line was rejected. Codes are part of the bundle schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AttestationReject {
    LineTooLong,
    NotJson,
    UnsupportedSchema,
    InvalidShape,
    InvalidCheckId,
    InvalidSourceId,
    MissingRevision,
    InvalidRevision,
    InvalidTimestamp,
    InvalidEvidenceRef,
}

/// Validate one attestation line.
pub fn parse_attestation(line: &str) -> Result<Attestation, AttestationReject> {
    if line.len() > MAX_LINE_LEN {
        return Err(AttestationReject::LineTooLong);
    }
    let value: Value = serde_json::from_str(line).map_err(|_| AttestationReject::NotJson)?;
    if value.get("schema").and_then(Value::as_str) != Some(ATTESTATION_SCHEMA) {
        return Err(AttestationReject::UnsupportedSchema);
    }
    let record: Attestation =
        serde_json::from_value(value).map_err(|_| AttestationReject::InvalidShape)?;
    validate_attestation(&record)?;
    Ok(record)
}

/// Validate a record built in memory (used by `evidence attest`).
pub fn validate_attestation(record: &Attestation) -> Result<(), AttestationReject> {
    if record.schema != ATTESTATION_SCHEMA {
        return Err(AttestationReject::UnsupportedSchema);
    }
    if check_id(&record.check_id).is_err() {
        return Err(AttestationReject::InvalidCheckId);
    }
    if check_label(&record.source.id).is_err() {
        return Err(AttestationReject::InvalidSourceId);
    }
    let rev = &record.revision;
    if rev.git_commit.is_none() && rev.git_tree.is_none() && rev.worktree_digest.is_none() {
        return Err(AttestationReject::MissingRevision);
    }
    let ids_ok = [&rev.git_commit, &rev.git_tree]
        .into_iter()
        .flatten()
        .all(|id| is_object_id(id));
    if !ids_ok
        || !rev
            .worktree_digest
            .as_deref()
            .is_none_or(is_worktree_digest)
    {
        return Err(AttestationReject::InvalidRevision);
    }
    if parse_timestamp_ms(&record.ts).is_none() {
        return Err(AttestationReject::InvalidTimestamp);
    }
    if record.evidence_refs.len() > MAX_EVIDENCE_REFS
        || !record.evidence_refs.iter().all(|r| is_single_citation(r))
    {
        return Err(AttestationReject::InvalidEvidenceRef);
    }
    Ok(())
}

/// `sha256:` followed by 64 lowercase hex digits.
pub fn is_worktree_digest(value: &str) -> bool {
    value
        .strip_prefix(WORKTREE_DIGEST_PREFIX)
        .is_some_and(|hex| {
            hex.len() == SHA256_HEX_LEN
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

/// Epoch milliseconds of an RFC 3339 instant with an explicit offset.
pub fn parse_timestamp_ms(text: &str) -> Option<i64> {
    // jiff's Timestamp parser requires an offset (`Z` or `±HH:MM`); a bare
    // local time is refused (pinned by a test).
    text.parse::<jiff::Timestamp>()
        .ok()
        .map(|ts| ts.as_millisecond())
}

/// The value is exactly one `aw:v1:` citation token, nothing else.
fn is_single_citation(value: &str) -> bool {
    let found = citations::scan(value);
    found.len() == 1 && found[0].text == value && found[0].at_word_boundary
}

/// One rejected attestation line: position and reason only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RejectedLine {
    pub line: usize,
    pub reason: AttestationReject,
}

/// One attestation file, as given on the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttestationFile {
    /// The file name only (no directories), used as a label.
    pub label: String,
    pub bytes: Vec<u8>,
}

/// A valid record and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAttestation {
    pub file: String,
    pub line: usize,
    pub record: Attestation,
}

/// Every valid record in a file, and every rejected line.
pub fn parse_attestation_file(
    file: &AttestationFile,
) -> (Vec<ParsedAttestation>, Vec<RejectedLine>) {
    let text = String::from_utf8_lossy(&file.bytes);
    let mut records = Vec::new();
    let mut rejected = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match parse_attestation(line) {
            Ok(record) => records.push(ParsedAttestation {
                file: file.label.clone(),
                line: i + 1,
                record,
            }),
            Err(reason) => rejected.push(RejectedLine {
                line: i + 1,
                reason,
            }),
        }
    }
    (records, rejected)
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    fn line(extra: &str) -> String {
        format!(
            r#"{{"schema":"agent-witness.attestation.v0","check_id":"unit","result":"passed","revision":{{"git_commit":"{COMMIT}"}},"source":{{"kind":"ci","id":"github-actions/run-1"}},"ts":"2026-12-01T10:00:00Z"{extra}}}"#
        )
    }

    #[test]
    fn a_valid_attestation_line_parses() {
        let record = parse_attestation(&line("")).unwrap();
        assert_eq!(record.check_id, "unit");
        assert_eq!(record.result, AttestedResult::Passed);
        assert_eq!(record.source.kind, SourceKind::Ci);
    }

    #[test]
    fn free_text_fields_and_bad_values_are_rejected_by_reason_code() {
        let cases = [
            (
                line(r#","log":"SECRET output""#),
                AttestationReject::InvalidShape,
            ),
            ("not json".to_string(), AttestationReject::NotJson),
            (
                line("").replace("attestation.v0", "attestation.v9"),
                AttestationReject::UnsupportedSchema,
            ),
            (
                line("").replace("\"unit\"", "\"a/b\""),
                AttestationReject::InvalidCheckId,
            ),
            (
                line("").replace("github-actions/run-1", "https://ci.example/run"),
                AttestationReject::InvalidSourceId,
            ),
            (
                line("").replace(COMMIT, "HEAD"),
                AttestationReject::InvalidRevision,
            ),
            (
                line("").replace(&format!(r#""git_commit":"{COMMIT}""#), ""),
                AttestationReject::MissingRevision,
            ),
            (
                line("").replace("2026-12-01T10:00:00Z", "2026-12-01T10:00:00"),
                AttestationReject::InvalidTimestamp,
            ),
            (
                line(r#","evidence_refs":["see aw:v1:s#raw-1"]"#),
                AttestationReject::InvalidEvidenceRef,
            ),
            (
                line("").replace("\"ci\"", "\"agent\""),
                AttestationReject::InvalidShape,
            ),
        ];
        for (input, reason) in cases {
            assert_eq!(parse_attestation(&input), Err(reason), "{input}");
        }
    }

    #[test]
    fn rejected_lines_are_reported_by_position_and_the_rest_is_kept() {
        let file = AttestationFile {
            label: "ci.jsonl".into(),
            bytes: format!("{}\n\n{{\"oops\":1}}\n{}\n", line(""), line("")).into_bytes(),
        };
        let (records, rejected) = parse_attestation_file(&file);
        assert_eq!(records.len(), 2);
        assert_eq!((records[0].line, records[1].line), (1, 4));
        assert_eq!(
            rejected,
            vec![RejectedLine {
                line: 3,
                reason: AttestationReject::UnsupportedSchema
            }]
        );
    }

    #[test]
    fn criteria_files_are_validated_whole() {
        let ok = br#"{"schema":"agent-witness.criteria.v0","criteria":[{"id":"AC-1","checks":["unit"]}],"checks":[{"id":"unit","command":"cargo test"}],"artifacts":["target/r.txt"]}"#;
        let criteria = parse_criteria(ok).unwrap();
        assert_eq!(criteria.checks[0].command.as_deref(), Some("cargo test"));
        assert!(criteria.file_sha256.starts_with("sha256:"));

        let bad: &[&[u8]] = &[
            br#"{"schema":"agent-witness.criteria.v0","criteria":[{"id":"AC-1","checks":["nope"]}],"checks":[]}"#,
            br#"{"schema":"agent-witness.criteria.v1"}"#,
            br#"{"schema":"agent-witness.criteria.v0","checks":[{"id":"u","command":"x","title":"free text"}]}"#,
            br#"{"schema":"agent-witness.criteria.v0","artifacts":["../secret"]}"#,
            br#"{"schema":"agent-witness.criteria.v0","artifacts":["/etc/passwd"]}"#,
            br#"{"schema":"agent-witness.criteria.v0","checks":[{"id":"u"},{"id":"u"}]}"#,
        ];
        for input in bad {
            assert!(
                parse_criteria(input).is_err(),
                "{}",
                String::from_utf8_lossy(input)
            );
        }
    }

    #[test]
    fn timestamps_need_an_explicit_offset() {
        assert!(parse_timestamp_ms("2026-12-01T10:00:00+09:00").is_some());
        assert!(parse_timestamp_ms("2026-12-01T10:00:00Z").is_some());
        assert!(parse_timestamp_ms("2026-12-01T10:00:00").is_none());
        assert!(parse_timestamp_ms("yesterday").is_none());
    }
}
