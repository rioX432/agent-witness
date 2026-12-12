//! `agent-witness evidence verify <bundle>`: offline reference and hash
//! consistency (ADR-0012 §7).
//!
//! Reads the bundle, the local store and, with `--root`, the declared artifact
//! files. Runs no git or other command and makes no network request. It
//! checks consistency only: that the chain recomputes, that every reference
//! still has the status the bundle recorded, and that every anchored digest
//! (events prefix, claim text, artifact) still matches. It never recomputes
//! or judges `matching` / `mismatch`.

use std::collections::BTreeMap;
use std::path::Path;

use agent_witness_core::SessionStore;
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::chain::{check_chain, digest_label, Chain, ChainCheck};
use super::{
    anchored_records, final_message_of, hash_artifact, notice_for, recheck, BUNDLE_SCHEMA,
};

/// Version of the verify output shape.
pub const VERIFY_OUTPUT_VERSION: u32 = 1;
/// Exit code: everything checked is consistent.
pub const EXIT_CONSISTENT: i32 = 0;
/// Exit code: at least one inconsistency.
pub const EXIT_INCONSISTENT: i32 = 1;
/// Exit code: the check could not run.
pub const EXIT_ERROR: i32 = 2;
const SCOPE: &str = "Consistency only: the chain, references and digests were re-checked \
     against this bundle, the local store and the given artifact root. It does not show that \
     any check passed, that nothing was omitted, or that the bundle was not regenerated.";

/// A verify finding for one item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ItemCheck {
    pub item: String,
    pub status: &'static str,
    pub consistent: bool,
}

/// A reference re-checked against its recorded status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RefCheck {
    #[serde(rename = "ref")]
    pub reference: String,
    pub role: String,
    pub recorded: String,
    pub current: &'static str,
    pub consistent: bool,
}

/// `--expect-head` comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Checkpoint {
    pub expected: String,
    pub status: &'static str,
}

/// Counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct VerifySummary {
    pub checked: usize,
    pub inconsistent: usize,
    pub not_checked: usize,
}

/// The verify result; serializes as `--json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerifyReport {
    pub version: u32,
    pub bundle_schema: String,
    pub chain: ChainCheck,
    pub checkpoint: Option<Checkpoint>,
    /// The bundle's `notice` (not anchored) compared with this build's text
    /// for its `content` label: `consistent`, `changed` or `unknown_content`.
    pub notice: ItemCheck,
    pub references: Vec<RefCheck>,
    pub sessions: Vec<ItemCheck>,
    pub claims: Vec<ItemCheck>,
    pub artifacts: Vec<ItemCheck>,
    pub summary: VerifySummary,
    pub scope: &'static str,
}

impl VerifyReport {
    pub fn exit_code(&self) -> i32 {
        if self.summary.inconsistent == 0 {
            EXIT_CONSISTENT
        } else {
            EXIT_INCONSISTENT
        }
    }
}

#[derive(Deserialize)]
struct RefEntry {
    role: String,
    #[serde(rename = "ref")]
    reference: String,
    status: String,
}

#[derive(Deserialize)]
struct SessionEntry {
    session_id: String,
    events_prefix: Prefix,
}

#[derive(Deserialize)]
struct Prefix {
    bytes: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct ClaimEntry {
    claim_ref: Option<String>,
    text_sha256: String,
}

#[derive(Deserialize)]
struct ArtifactEntry {
    path: String,
    status: String,
    sha256: Option<String>,
}

fn list<T: for<'de> Deserialize<'de>>(bundle: &Value, field: &str) -> Result<Vec<T>> {
    match bundle.get(field) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|e| anyhow::anyhow!("bundle field {field:?} has an unexpected shape: {e}")),
    }
}

/// Verify a bundle. `root` enables artifact re-hashing.
pub fn verify(
    store: &SessionStore,
    bundle_bytes: &[u8],
    root: Option<&Path>,
    expect_head: Option<&str>,
) -> Result<VerifyReport> {
    let bundle: Value = serde_json::from_slice(bundle_bytes)
        .map_err(|e| anyhow::anyhow!("bundle is not JSON: {e}"))?;
    let schema = bundle
        .get("schema")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if schema != BUNDLE_SCHEMA {
        bail!("unsupported bundle schema {schema:?}; this build reads {BUNDLE_SCHEMA:?}");
    }
    let chain: Chain = serde_json::from_value(bundle.get("chain").cloned().unwrap_or(Value::Null))
        .map_err(|e| anyhow::anyhow!("bundle chain has an unexpected shape: {e}"))?;
    let chain_check = check_chain(&chain, &anchored_records(&bundle));
    let checkpoint = expect_head.map(|expected| Checkpoint {
        expected: expected.to_string(),
        status: if chain.head.as_deref() == Some(expected) {
            "matches"
        } else {
            "differs"
        },
    });

    let notice = check_notice(&bundle);
    let references = check_references(store, &list::<RefEntry>(&bundle, "references")?)?;
    let sessions = check_sessions(store, &list::<SessionEntry>(&bundle, "sessions")?)?;
    let claims = check_claims(store, &list::<ClaimEntry>(&bundle, "claims")?)?;
    let artifacts = check_artifacts(root, &list::<ArtifactEntry>(&bundle, "artifacts")?);

    let items = std::iter::once(&notice)
        .chain(&sessions)
        .chain(&claims)
        .chain(&artifacts);
    let mut summary = VerifySummary {
        checked: 1 + references.len(),
        inconsistent: usize::from(chain_check.status != "intact")
            + references.iter().filter(|r| !r.consistent).count(),
        not_checked: 0,
    };
    if let Some(cp) = &checkpoint {
        summary.checked += 1;
        summary.inconsistent += usize::from(cp.status != "matches");
    }
    for item in items {
        if item.status == "not_checked" {
            summary.not_checked += 1;
        } else {
            summary.checked += 1;
            summary.inconsistent += usize::from(!item.consistent);
        }
    }
    Ok(VerifyReport {
        version: VERIFY_OUTPUT_VERSION,
        bundle_schema: schema.to_string(),
        chain: chain_check,
        checkpoint,
        notice,
        references,
        sessions,
        claims,
        artifacts,
        summary,
        scope: SCOPE,
    })
}

/// The `notice` must be exactly the text this build writes for the bundle's
/// (anchored) `content` label, so a rewritten privacy notice is inconsistent.
fn check_notice(bundle: &Value) -> ItemCheck {
    let content = bundle
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let recorded = bundle.get("notice").and_then(Value::as_str);
    let status = match notice_for(content) {
        None => "unknown_content",
        Some(expected) if recorded == Some(expected) => "consistent",
        Some(_) => "changed",
    };
    ItemCheck {
        item: "notice".to_string(),
        status,
        consistent: status == "consistent",
    }
}

fn check_references(store: &SessionStore, entries: &[RefEntry]) -> Result<Vec<RefCheck>> {
    let current = recheck(store, entries.iter().map(|e| e.reference.as_str()))?;
    Ok(entries
        .iter()
        .map(|e| {
            let now = current
                .get(&e.reference)
                .map(|(status, _)| *status)
                .unwrap_or("not_scanned");
            RefCheck {
                reference: e.reference.clone(),
                role: e.role.clone(),
                recorded: e.status.clone(),
                current: now,
                consistent: now == e.status,
            }
        })
        .collect())
}

fn check_sessions(store: &SessionStore, entries: &[SessionEntry]) -> Result<Vec<ItemCheck>> {
    let mut out = Vec::new();
    for e in entries {
        let bytes = if agent_witness_core::store::is_valid_session_id(&e.session_id) {
            store.read_events_bytes(&e.session_id)?
        } else {
            None
        };
        let status = match bytes {
            None => "missing_session",
            Some(bytes) => match usize::try_from(e.events_prefix.bytes) {
                Ok(n) if n <= bytes.len() => {
                    if digest_label(&bytes[..n]) == e.events_prefix.sha256 {
                        "consistent"
                    } else {
                        "changed"
                    }
                }
                _ => "truncated",
            },
        };
        out.push(ItemCheck {
            item: e.session_id.clone(),
            status,
            consistent: status == "consistent",
        });
    }
    Ok(out)
}

fn check_claims(store: &SessionStore, entries: &[ClaimEntry]) -> Result<Vec<ItemCheck>> {
    let mut cache: BTreeMap<String, Option<agent_witness_core::SessionRead>> = BTreeMap::new();
    let mut out = Vec::new();
    for (index, e) in entries.iter().enumerate() {
        let Some(reference) = &e.claim_ref else {
            // No reference to look the message up by: say so instead of
            // silently dropping the claim from the report.
            out.push(ItemCheck {
                item: format!("claims[{index}]"),
                status: "not_checked",
                consistent: false,
            });
            continue;
        };
        let parsed = reference
            .strip_prefix("aw:v1:")
            .and_then(|rest| rest.split_once('#'));
        let status = match parsed {
            None => "unreadable_reference",
            Some((session, raw_ref)) => {
                if !cache.contains_key(session) {
                    let read = if agent_witness_core::store::is_valid_session_id(session) {
                        store.read(session).ok()
                    } else {
                        None
                    };
                    cache.insert(session.to_string(), read);
                }
                let event = cache
                    .get(session)
                    .and_then(Option::as_ref)
                    .and_then(|read| {
                        read.events
                            .iter()
                            .find(|ev| ev.raw_event_ref.as_deref() == Some(raw_ref))
                    });
                match event.and_then(final_message_of) {
                    None => "missing",
                    Some(text) if digest_label(text.as_bytes()) == e.text_sha256 => "consistent",
                    Some(_) => "changed",
                }
            }
        };
        out.push(ItemCheck {
            item: reference.clone(),
            status,
            consistent: status == "consistent",
        });
    }
    Ok(out)
}

fn check_artifacts(root: Option<&Path>, entries: &[ArtifactEntry]) -> Vec<ItemCheck> {
    entries
        .iter()
        .map(|e| {
            let status = match root {
                None => "not_checked",
                Some(root) => {
                    if super::input::check_artifact_path(&e.path).is_err() {
                        "refused_path"
                    } else {
                        let (now, _, digest) = hash_artifact(root, &e.path);
                        if now == e.status && digest == e.sha256 {
                            "consistent"
                        } else if now == "present" && e.status == "present" {
                            "changed"
                        } else {
                            now
                        }
                    }
                }
            };
            ItemCheck {
                item: e.path.clone(),
                status,
                consistent: status == "consistent",
            }
        })
        .collect()
}

/// Human-readable rendering.
pub fn to_text(report: &VerifyReport) -> String {
    let mut out = format!(
        "{} checked, {} inconsistent, {} not checked\n",
        report.summary.checked, report.summary.inconsistent, report.summary.not_checked
    );
    out.push_str(&format!(
        "  chain        {} ({} entries)\n",
        report.chain.status, report.chain.recomputed_entries
    ));
    if let Some(cp) = &report.checkpoint {
        out.push_str(&format!("  checkpoint   {}\n", cp.status));
    }
    if !report.notice.consistent {
        out.push_str(&format!("  notice       {}\n", report.notice.status));
    }
    for r in report.references.iter().filter(|r| !r.consistent) {
        out.push_str(&format!(
            "  reference    {} recorded {} now {}\n",
            r.reference, r.recorded, r.current
        ));
    }
    for (label, items) in [
        ("session", &report.sessions),
        ("claim", &report.claims),
        ("artifact", &report.artifacts),
    ] {
        for item in items.iter().filter(|i| !i.consistent) {
            out.push_str(&format!("  {label:<12} {} {}\n", item.item, item.status));
        }
    }
    out.push_str(SCOPE);
    out.push('\n');
    out
}

/// JSON rendering.
pub fn to_json(report: &VerifyReport) -> Result<String> {
    let mut json = serde_json::to_string_pretty(report)?;
    json.push('\n');
    Ok(json)
}
