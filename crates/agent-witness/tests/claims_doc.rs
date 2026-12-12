//! Doc check for `docs/claims.md` (issue #80): every file and test the claims
//! matrix cites must exist, and every row must state an evidence level.
//!
//! This keeps the matrix from pointing at renamed or deleted evidence. It does
//! not judge whether a row is stronger than its evidence; that stays a review.

use std::path::{Path, PathBuf};

const LEVELS: &[&str] = &["structural", "tested", "heuristic", "limit"];
/// Guards against the parser silently matching nothing.
const MIN_CITATIONS: usize = 20;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn claims_doc() -> String {
    std::fs::read_to_string(repo_root().join("docs/claims.md")).unwrap()
}

/// Backticked spans that cite repository evidence (`crates/...`).
fn cited_paths(doc: &str) -> Vec<String> {
    doc.split('`')
        .skip(1)
        .step_by(2)
        .filter(|span| span.starts_with("crates/"))
        .map(str::to_owned)
        .collect()
}

/// Table rows of the claim tables (three cells: claim, evidence, boundary).
fn claim_rows(doc: &str) -> Vec<Vec<String>> {
    doc.lines()
        .filter(|line| line.starts_with('|') && !line.starts_with("|---"))
        .map(|line| {
            line.trim_matches('|')
                .split(" | ")
                .map(|cell| cell.trim().to_owned())
                .collect::<Vec<_>>()
        })
        .filter(|cells| cells.len() == 3 && cells[0] != "Claim" && cells[0] != "Location")
        .collect()
}

#[test]
fn every_cited_file_and_test_exists() {
    let doc = claims_doc();
    let cited = cited_paths(&doc);
    assert!(
        cited.len() > MIN_CITATIONS,
        "expected many citations, got {}",
        cited.len()
    );
    for citation in cited {
        let (file, test) = match citation.split_once("::") {
            Some((file, test)) => (file, Some(test)),
            None => (citation.as_str(), None),
        };
        let path = repo_root().join(file);
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cited file `{file}` is unreadable: {e}"));
        if let Some(test) = test {
            assert!(
                source.contains(&format!("fn {test}(")),
                "cited test `{test}` not found in `{file}`"
            );
        }
    }
}

#[test]
fn every_claim_row_states_an_evidence_level() {
    let doc = claims_doc();
    let rows = claim_rows(&doc);
    assert!(!rows.is_empty());
    for row in rows.iter().filter(|row| !row[0].starts_with('`')) {
        let evidence = &row[1];
        assert!(
            LEVELS.iter().any(|level| evidence.starts_with(level)),
            "row `{}` has no evidence level: `{evidence}`",
            row[0]
        );
        // A structural, tested or heuristic cell must cite evidence.
        if !evidence.starts_with("limit") {
            assert!(
                evidence.contains("`crates/"),
                "row `{}` names a level but cites nothing",
                row[0]
            );
        }
    }
}
