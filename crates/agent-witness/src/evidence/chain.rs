//! Digests and the `aw-chain-v0` hash chain over an evidence bundle's anchored
//! records (issue #100, ADR-0012 §6).
//!
//! Threat model, stated once here and in the ADR: the chain detects a change,
//! reordering or removal of an anchored record in a bundle whose chain was not
//! recomputed, and a changed head when compared with a head published
//! elsewhere. It does not detect actions that were never recorded or were
//! omitted at build time, a bundle regenerated from a modified store, or any
//! tampering by a process running as the same user. No signature, no key.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Chain scheme label, part of every link.
pub const CHAIN_SCHEME: &str = "aw-chain-v0";
/// Digest algorithm, also the label prefix of every digest.
pub const ALGORITHM: &str = "sha256";
/// Separator between the previous link and the next entry digest.
const LINK_SEPARATOR: &str = "\n";

/// Lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// `sha256:<hex>` of `bytes`, the digest form used throughout bundles.
pub fn digest_label(bytes: &[u8]) -> String {
    format!("{ALGORITHM}:{}", sha256_hex(bytes))
}

/// Lowercase hex of a byte slice.
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// Canonical bytes of a JSON value: compact serde_json output. Object keys
/// are sorted because serde_json's map is ordered by key in this build (no
/// `preserve_order`). Not RFC 8785: bundles hold integers and strings only.
pub fn canonical_json(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}

/// One anchored record: its kind, a stable key and its JSON value.
#[derive(Debug, Clone, PartialEq)]
pub struct Anchored {
    pub kind: &'static str,
    pub key: String,
    pub value: Value,
}

/// One chain entry as stored in the bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainEntry {
    pub seq: usize,
    pub kind: String,
    pub key: String,
    /// `sha256:` of the record's canonical JSON.
    pub digest: String,
    /// `sha256:` link over the previous link and this digest.
    pub link: String,
}

/// The chain stored in the bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chain {
    pub scheme: String,
    pub algorithm: String,
    pub entries: Vec<ChainEntry>,
    /// The last link; `None` for an empty chain.
    pub head: Option<String>,
    /// What the chain detects and what it does not.
    pub threat_model: String,
}

/// The threat-model sentence carried by every chain.
pub const THREAT_MODEL: &str = "Detects a modified, reordered or removed anchored record in \
     this bundle, and a changed head when compared with a head published elsewhere. Does not \
     detect unrecorded or omitted actions, a bundle regenerated from a modified store, or \
     tampering by a process running as the same user. Unsigned.";

fn link(previous: Option<&str>, digest: &str) -> String {
    let input = match previous {
        None => format!("{CHAIN_SCHEME}{LINK_SEPARATOR}{digest}"),
        Some(previous) => format!("{previous}{LINK_SEPARATOR}{digest}"),
    };
    digest_label(input.as_bytes())
}

/// Build the chain over `records`, in order.
pub fn build_chain(records: &[Anchored]) -> Chain {
    let mut entries = Vec::with_capacity(records.len());
    let mut previous: Option<String> = None;
    for (seq, record) in records.iter().enumerate() {
        let digest = digest_label(&canonical_json(&record.value));
        let next = link(previous.as_deref(), &digest);
        entries.push(ChainEntry {
            seq,
            kind: record.kind.to_string(),
            key: record.key.clone(),
            digest,
            link: next.clone(),
        });
        previous = Some(next);
    }
    Chain {
        scheme: CHAIN_SCHEME.to_string(),
        algorithm: ALGORITHM.to_string(),
        entries,
        head: previous,
        threat_model: THREAT_MODEL.to_string(),
    }
}

/// Result of recomputing a stored chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChainCheck {
    /// `intact` or `modified`.
    pub status: &'static str,
    /// First entry whose kind, key, digest or link differs; equals the shorter
    /// length when only the entry count differs.
    pub first_mismatch: Option<usize>,
    pub recorded_entries: usize,
    pub recomputed_entries: usize,
    pub recorded_head: Option<String>,
    pub recomputed_head: Option<String>,
}

/// Recompute the chain over `records` and compare it with `stored`.
pub fn check_chain(stored: &Chain, records: &[Anchored]) -> ChainCheck {
    let fresh = build_chain(records);
    // The scheme labels and the threat-model sentence are not anchored records,
    // so they must equal this build's constants: rewritten trust text is
    // `modified`, not `intact`.
    let scheme_ok = stored.scheme == CHAIN_SCHEME
        && stored.algorithm == ALGORITHM
        && stored.threat_model == THREAT_MODEL;
    let first_mismatch = stored
        .entries
        .iter()
        .zip(&fresh.entries)
        .position(|(a, b)| a != b)
        .or_else(|| {
            (stored.entries.len() != fresh.entries.len())
                .then(|| stored.entries.len().min(fresh.entries.len()))
        });
    let intact = scheme_ok && first_mismatch.is_none() && stored.head == fresh.head;
    ChainCheck {
        status: if intact { "intact" } else { "modified" },
        first_mismatch,
        recorded_entries: stored.entries.len(),
        recomputed_entries: fresh.entries.len(),
        recorded_head: stored.head.clone(),
        recomputed_head: fresh.head,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn records() -> Vec<Anchored> {
        vec![
            Anchored {
                kind: "a",
                key: "1".into(),
                value: json!({"b": 2, "a": 1}),
            },
            Anchored {
                kind: "b",
                key: "2".into(),
                value: json!(["x"]),
            },
        ]
    }

    #[test]
    fn sha256_matches_the_published_empty_and_abc_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn canonical_json_sorts_keys_and_is_compact() {
        assert_eq!(
            canonical_json(&json!({"b": 2, "a": 1})),
            br#"{"a":1,"b":2}"#
        );
    }

    #[test]
    fn chain_links_each_entry_to_its_predecessor() {
        let chain = build_chain(&records());
        let d0 = digest_label(br#"{"a":1,"b":2}"#);
        let l0 = digest_label(format!("aw-chain-v0\n{d0}").as_bytes());
        assert_eq!(chain.entries[0].digest, d0);
        assert_eq!(chain.entries[0].link, l0);
        let d1 = digest_label(br#"["x"]"#);
        let l1 = digest_label(format!("{l0}\n{d1}").as_bytes());
        assert_eq!(chain.entries[1].link, l1);
        assert_eq!(chain.head.as_deref(), Some(l1.as_str()));
    }

    #[test]
    fn modified_reordered_and_removed_records_are_detected() {
        let stored = build_chain(&records());
        assert_eq!(check_chain(&stored, &records()).status, "intact");

        let mut modified = records();
        modified[1].value = json!(["y"]);
        let check = check_chain(&stored, &modified);
        assert_eq!((check.status, check.first_mismatch), ("modified", Some(1)));

        let mut reordered = records();
        reordered.swap(0, 1);
        assert_eq!(check_chain(&stored, &reordered).first_mismatch, Some(0));

        let removed = records()[..1].to_vec();
        let check = check_chain(&stored, &removed);
        assert_eq!((check.status, check.first_mismatch), ("modified", Some(1)));
    }

    #[test]
    fn a_rewritten_threat_model_is_modified() {
        let mut stored = build_chain(&records());
        stored.threat_model = "Detects everything. Signed.".into();
        let check = check_chain(&stored, &records());
        assert_eq!((check.status, check.first_mismatch), ("modified", None));
    }

    #[test]
    fn a_rewritten_head_without_matching_entries_is_modified() {
        let mut stored = build_chain(&records());
        stored.head = Some(digest_label(b"forged"));
        assert_eq!(check_chain(&stored, &records()).status, "modified");
    }
}
