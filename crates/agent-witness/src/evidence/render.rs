//! Markdown rendering of an evidence bundle. Same data as the JSON, for a
//! reviewer; it carries no content the JSON does not.

use std::fmt::Write;

use super::{
    AttestedItem, CheckEvidence, ClaimEvidence, EvidenceBundle, ObservedRun, Subject, SCOPE,
};
use crate::timefmt::format_utc;

/// Shortened digest or object id for tables; the JSON keeps the full value.
const SHORT_LEN: usize = 12;

fn short(value: &str) -> String {
    let (prefix, body) = match value.split_once(':') {
        Some((p, b)) => (format!("{p}:"), b),
        None => (String::new(), value),
    };
    let cut: String = body.chars().take(SHORT_LEN).collect();
    format!("{prefix}{cut}")
}

fn opt(value: Option<&str>) -> String {
    value.map_or_else(|| "—".to_string(), |v| format!("`{v}`"))
}

/// Render the bundle as Markdown.
pub fn to_markdown(bundle: &EvidenceBundle) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Evidence bundle (experimental)\n");
    let _ = writeln!(
        out,
        "Schema `{}` · content: {} · {}\n",
        bundle.schema,
        bundle.content,
        subject_line(bundle)
    );
    let _ = writeln!(out, "> {SCOPE}\n");
    revision(&mut out, bundle);
    checks(&mut out, bundle);
    criteria(&mut out, bundle);
    claims(&mut out, &bundle.claims);
    unmatched(&mut out, bundle);
    artifacts(&mut out, bundle);
    attestations(&mut out, bundle);
    references(&mut out, bundle);
    unobserved(&mut out, bundle);
    chain(&mut out, bundle);
    out
}

fn subject_line(bundle: &EvidenceBundle) -> String {
    let sessions = bundle.sessions.len();
    match &bundle.subject {
        Subject::Task {
            task_id,
            skipped_sessions,
        } => format!(
            "task `{task_id}` (declared) · {sessions} session(s) · {skipped_sessions} unreadable session(s) skipped"
        ),
        Subject::Session { session_id } => format!("session `{session_id}`"),
    }
}

fn revision(out: &mut String, bundle: &EvidenceBundle) {
    let r = &bundle.revision;
    let _ = writeln!(out, "## Revision\n");
    if !r.is_observed() {
        let _ = writeln!(
            out,
            "Unavailable ({}). No attestation can match.\n",
            r.reason.as_deref().unwrap_or("unknown")
        );
        return;
    }
    let dirty = match r.dirty {
        Some(true) => format!(
            "dirty ({} modified, {} deleted, {} untracked)",
            r.modified, r.deleted, r.untracked
        ),
        Some(false) => "clean".to_string(),
        None => "unknown".to_string(),
    };
    let _ = writeln!(
        out,
        "Read from git when this bundle was built, not when any recorded command ran.\n"
    );
    let _ = writeln!(
        out,
        "| HEAD | Tree | Working tree | Digest ({}) |",
        r.scheme
    );
    let _ = writeln!(out, "|---|---|---|---|");
    let _ = writeln!(
        out,
        "| {} | {} | {dirty} | `{}` over {} path(s) |\n",
        opt(r.head.as_deref().map(short).as_deref()),
        opt(r.head_tree.as_deref().map(short).as_deref()),
        r.worktree_digest.as_deref().map(short).unwrap_or_default(),
        r.paths
    );
}

fn checks(out: &mut String, bundle: &EvidenceBundle) {
    let _ = writeln!(out, "## Checks\n");
    if bundle.checks.is_empty() {
        let _ = writeln!(out, "No check is declared or attested.\n");
        return;
    }
    let _ = writeln!(
        out,
        "| Check | Declared | Status | Reason | Observed | Attested |"
    );
    let _ = writeln!(out, "|---|---|---|---|---|---|");
    for check in &bundle.checks {
        let _ = writeln!(
            out,
            "| `{}` | {} | **{}** | {} | {} | {} |",
            check.check_id,
            if check.declared {
                "yes"
            } else {
                "no (attestation only)"
            },
            check.status.label(),
            check.reason,
            check.observed.len(),
            check.attested.len()
        );
    }
    out.push('\n');
    for check in bundle
        .checks
        .iter()
        .filter(|c| !c.observed.is_empty() || !c.attested.is_empty())
    {
        check_detail(out, check);
    }
}

fn check_detail(out: &mut String, check: &CheckEvidence) {
    let _ = writeln!(out, "### `{}`\n", check.check_id);
    for run in &check.observed {
        observed_line(out, run);
    }
    for item in &check.attested {
        attested_line(out, item);
    }
    out.push('\n');
}

fn observed_line(out: &mut String, run: &ObservedRun) {
    let exit = match (run.exit_code, run.exit_source) {
        (Some(code), Some(source)) => format!(", exit {code} ({source})"),
        _ => ", exit unknown".to_string(),
    };
    let edit = run
        .followed_by_edit
        .as_deref()
        .map(|r| format!(", followed by edit `{r}`"))
        .unwrap_or_default();
    let _ = writeln!(
        out,
        "- observed {} at {}: hook outcome `{}`{exit}{edit} → **{}** ({})",
        opt(run.call_ref.as_deref()),
        format_utc(run.ts),
        run.hook_outcome,
        run.status.label(),
        run.reason
    );
}

fn attested_line(out: &mut String, item: &AttestedItem) {
    let rev = [
        item.revision
            .git_commit
            .as_deref()
            .map(|c| format!("commit `{}`", short(c))),
        item.revision
            .git_tree
            .as_deref()
            .map(|t| format!("tree `{}`", short(t))),
        item.revision
            .worktree_digest
            .as_deref()
            .map(|d| format!("worktree `{}`", short(d))),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(", ");
    let _ = writeln!(
        out,
        "- attested #{} by {} `{}` (declared, unauthenticated) at {}: `{}` for {rev} → **{}** ({})",
        item.attestation,
        item.source.kind.label(),
        item.source.id,
        item.ts,
        item.result.label(),
        item.status.label(),
        item.reason
    );
}

fn criteria(out: &mut String, bundle: &EvidenceBundle) {
    let _ = writeln!(out, "## Acceptance criteria (declared)\n");
    let Some(criteria) = &bundle.criteria else {
        let _ = writeln!(out, "No criteria file was given.\n");
        return;
    };
    let _ = writeln!(
        out,
        "From the criteria file `{}`.\n",
        short(&criteria.file_sha256)
    );
    let _ = writeln!(out, "| Criterion | Checks | Status |");
    let _ = writeln!(out, "|---|---|---|");
    for item in &criteria.items {
        let checks = item
            .checks
            .iter()
            .map(|c| format!("`{c}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            out,
            "| `{}` | {checks} | **{}** |",
            item.id,
            item.status.label()
        );
    }
    out.push('\n');
}

fn claims(out: &mut String, claims: &[ClaimEvidence]) {
    let _ = writeln!(out, "## Claims (declared by the agent)\n");
    if claims.is_empty() {
        let _ = writeln!(out, "No session recorded a final message.\n");
        return;
    }
    for claim in claims {
        let text = if claim.text.is_some() {
            "text included"
        } else {
            "text omitted"
        };
        let _ = writeln!(
            out,
            "- final message {} at {} (`{}`, {text})",
            opt(claim.claim_ref.as_deref()),
            format_utc(claim.ts),
            short(&claim.text_sha256)
        );
        for cited in &claim.citations {
            let reason = cited.reason.map(|r| format!(" ({r})")).unwrap_or_default();
            let _ = writeln!(
                out,
                "  - cites `{}`: {}{reason}",
                cited.citation, cited.status
            );
        }
        if let Some(text) = &claim.text {
            let _ = writeln!(out, "\n  > {}\n", text.replace('\n', "\n  > "));
        }
    }
    out.push('\n');
}

fn unmatched(out: &mut String, bundle: &EvidenceBundle) {
    if bundle.observed_unmatched.is_empty() {
        return;
    }
    let _ = writeln!(
        out,
        "## Recorded test-like commands matching no declared check\n"
    );
    let _ = writeln!(out, "Heuristic classification; command text omitted.\n");
    for run in &bundle.observed_unmatched {
        let _ = writeln!(
            out,
            "- {} {} at {}: hook outcome `{}`",
            run.kind,
            opt(run.call_ref.as_deref()),
            format_utc(run.ts),
            run.hook_outcome
        );
    }
    out.push('\n');
}

fn artifacts(out: &mut String, bundle: &EvidenceBundle) {
    if bundle.artifacts.is_empty() {
        return;
    }
    let _ = writeln!(out, "## Artifacts (declared)\n");
    let _ = writeln!(out, "| Path | Status | Size | SHA-256 |");
    let _ = writeln!(out, "|---|---|---|---|");
    for a in &bundle.artifacts {
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {} |",
            a.path,
            a.status,
            a.size.map_or_else(|| "—".to_string(), |s| s.to_string()),
            opt(a.sha256.as_deref().map(short).as_deref())
        );
    }
    out.push('\n');
}

fn attestations(out: &mut String, bundle: &EvidenceBundle) {
    let section = &bundle.attestations;
    if section.files.is_empty() {
        return;
    }
    let _ = writeln!(out, "## Attestation input\n");
    for file in &section.files {
        let rejected = file
            .rejected
            .iter()
            .map(|r| format!("line {} ({})", r.line, serde_reason(&r.reason)))
            .collect::<Vec<_>>();
        let rejected = if rejected.is_empty() {
            String::new()
        } else {
            format!("; rejected: {}", rejected.join(", "))
        };
        let _ = writeln!(
            out,
            "- `{}` (`{}`): {} record(s){rejected}",
            file.file,
            short(&file.sha256),
            file.records
        );
    }
    out.push('\n');
}

fn serde_reason<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn references(out: &mut String, bundle: &EvidenceBundle) {
    let unresolved: Vec<_> = bundle
        .references
        .iter()
        .filter(|r| r.status != "resolves")
        .collect();
    let _ = writeln!(
        out,
        "## References\n\n{} reference(s), {} not resolving in the local store.\n",
        bundle.references.len(),
        unresolved.len()
    );
    for r in unresolved {
        let reason = r.reason.map(|x| format!(" ({x})")).unwrap_or_default();
        let _ = writeln!(
            out,
            "- `{}` [{}]: {}{reason}",
            r.reference, r.role, r.status
        );
    }
    if bundle.references.iter().any(|r| r.status != "resolves") {
        out.push('\n');
    }
}

fn unobserved(out: &mut String, bundle: &EvidenceBundle) {
    let _ = writeln!(out, "## Not observed or unsupported\n");
    for u in &bundle.unobserved {
        let count = u.count.map(|c| format!(" ({c})")).unwrap_or_default();
        let _ = writeln!(out, "- `{}`{count}: {}", u.code, u.detail);
    }
    out.push('\n');
}

fn chain(out: &mut String, bundle: &EvidenceBundle) {
    let chain = &bundle.chain;
    let _ = writeln!(out, "## Hash chain ({})\n", chain.scheme);
    let _ = writeln!(
        out,
        "Head `{}` over {} anchored record(s). {}",
        chain.head.as_deref().unwrap_or("—"),
        chain.entries.len(),
        chain.threat_model
    );
}
