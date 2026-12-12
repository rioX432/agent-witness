//! `agent-witness digest --task <name>`: every recorded session of one task,
//! in time order (issue #89).
//!
//! **Task selection precedence** (documented, reversible default):
//!
//! 1. **Declared task id** (#99, ADR-0010). When at least one session's
//!    declared context names `<name>` as its task id, exactly the sessions that
//!    declare it are shown (a `conflicting` session is shown when one of its
//!    declarations names it, with its status). Undeclared sessions in the same
//!    checkout are not added: a declaration is the only task identity.
//! 2. **Inferred checkout** (#88). Otherwise `<name>` is matched against each
//!    session's checkout (the digest's task grouping): its full path, or its
//!    last path component. A name whose last component matches several
//!    checkouts is refused with the candidates listed. This selection is
//!    labelled inferred, and it is a presentation grouping, not identity:
//!    unrelated sessions in one checkout are shown together.
//!
//! Each session lists its agent, its test-like commands with their recorded
//! status, and the recorded `gh pr create` / `git push` commands. A recorded
//! command is not proof that a pull request was opened or a push arrived.
//! Final messages are omitted unless `--with-final-messages` is given.
//!
//! [`select_sessions`] and [`build_task_digest`] are pure; [`collect`] is the
//! store seam.

use std::collections::BTreeSet;

use agent_witness_core::capture;
use agent_witness_core::task::{self, ContextStatus, ResolvedContext};
use agent_witness_core::{session_agent, AgentEvent, AgentIdentity, EventKind, SessionStore};
use anyhow::{anyhow, Result};
use serde::Serialize;
use serde_json::Value;

use crate::citations::{event_ref, session_ref};
use crate::claim::{final_message_facts, final_message_text, FinalMessageState};
use crate::digest::{tension_restatement, TestActivity};
use crate::interventions::{self, InterventionSummary};
use crate::repo::{self, RepoBasis, RepoResolution};
use crate::report::agent_label;
use crate::testcmd::{classify_command, publish_commands, PublishKind};
use crate::timefmt::{format_duration_ms, format_utc};
use crate::timeline::{build_timeline, ToolStatus};

/// Version tag of the `digest --task --json` document.
pub const TASK_DIGEST_SCHEMA: &str = "agent-witness.digest-task.v1";
/// Payload key holding the working directory in hook payloads.
const FIELD_CWD: &str = "cwd";
/// `tool_input` field carrying a shell command.
const FIELD_COMMAND: &str = "command";
/// Top-level payload field wrapping a tool call's arguments.
const FIELD_TOOL_INPUT: &str = "tool_input";

/// Stated in every task digest.
pub const SCOPE_NOTE: &str = "Sessions are selected by a declared task id when any session \
     declares this name (declared: recorded as stated, not verified); otherwise by the inferred \
     checkout grouping, which is not task identity. Command counts are recorded commands: a \
     recorded `gh pr create` or `git push` is not proof that a pull request was opened or a push \
     arrived. A test-like command's status is the recorded hook outcome; `no-result` is not a \
     failure. Times are receive times of hook events.";

/// How the sessions were selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionBasis {
    /// Sessions whose declared context names the task id.
    DeclaredTaskId,
    /// Sessions grouped under a matching checkout (#88).
    InferredCheckout,
}

/// One selection candidate: what is needed to decide membership cheaply.
#[derive(Debug, Clone)]
pub struct Candidate {
    /// Session id.
    pub session_id: String,
    /// Window start (recorded `created_ts`, else first event).
    pub start_ms: Option<i64>,
    /// First recorded cwd, if any.
    pub first_cwd: Option<String>,
    /// Resolved declared context.
    pub context: ResolvedContext,
}

/// The chosen sessions and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Selection {
    /// Declared task id, or inferred checkout.
    pub basis: SelectionBasis,
    /// `declared` or `inferred`.
    pub attribution: &'static str,
    /// For an inferred selection: the matched checkout path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkout_path: Option<String>,
    /// For an inferred selection: which #88 rule resolved the checkout.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_basis: Option<RepoBasis>,
    /// For an inferred selection: whether that rule read the filesystem now.
    pub inferred_as_of_now: bool,
    /// Selected session ids, in time order.
    pub session_ids: Vec<String>,
}

fn sort_key(c: &Candidate) -> (i64, String) {
    (c.start_ms.unwrap_or(i64::MAX), c.session_id.clone())
}

/// Choose the sessions of task `name` (see the module docs for precedence).
/// Candidates outside the window (`since_ms`) are ignored. Errors when nothing
/// matches, or when a short checkout name is ambiguous.
pub fn select_sessions(
    candidates: &[Candidate],
    name: &str,
    since_ms: Option<i64>,
    resolve_repo: &dyn Fn(&str) -> RepoResolution,
) -> Result<Selection> {
    let mut in_window: Vec<&Candidate> = candidates
        .iter()
        .filter(|c| since_ms.is_none_or(|since| c.start_ms.is_some_and(|s| s >= since)))
        .collect();
    in_window.sort_by_key(|c| sort_key(c));

    let declared: Vec<String> = in_window
        .iter()
        .filter(|c| c.context.memberships.iter().any(|m| m.task_id == name))
        .map(|c| c.session_id.clone())
        .collect();
    if !declared.is_empty() {
        return Ok(Selection {
            basis: SelectionBasis::DeclaredTaskId,
            attribution: "declared",
            checkout_path: None,
            repo_basis: None,
            inferred_as_of_now: false,
            session_ids: declared,
        });
    }

    let resolved: Vec<(&Candidate, RepoResolution)> = in_window
        .iter()
        .filter_map(|c| c.first_cwd.as_deref().map(|cwd| (*c, resolve_repo(cwd))))
        .collect();
    let exact: BTreeSet<&str> = resolved
        .iter()
        .filter(|(_, r)| r.task_path == name)
        .map(|(_, r)| r.task_path.as_str())
        .collect();
    let matched: BTreeSet<&str> = if exact.is_empty() {
        resolved
            .iter()
            .filter(|(_, r)| repo::display_name(&r.task_path) == name)
            .map(|(_, r)| r.task_path.as_str())
            .collect()
    } else {
        exact
    };
    let checkout = match matched.len() {
        0 => {
            return Err(anyhow!(
                "no session in this window declares task id {name:?}, and no checkout path or \
                 checkout name matches it (see `agent-witness tasks` and `digest --json`)"
            ))
        }
        1 => matched
            .iter()
            .next()
            .copied()
            .unwrap_or_default()
            .to_string(),
        _ => {
            let list: Vec<&str> = matched.into_iter().collect();
            return Err(anyhow!(
                "checkout name {name:?} matches several checkouts; pass one full path: {}",
                list.join(", ")
            ));
        }
    };
    let members: Vec<&(&Candidate, RepoResolution)> = resolved
        .iter()
        .filter(|(_, r)| r.task_path == checkout)
        .collect();
    let first = members.first().map(|(_, r)| r.clone());
    Ok(Selection {
        basis: SelectionBasis::InferredCheckout,
        attribution: "inferred",
        checkout_path: Some(checkout),
        repo_basis: first.as_ref().map(|r| r.basis),
        inferred_as_of_now: members.iter().any(|(_, r)| r.inferred_as_of_now),
        session_ids: members.iter().map(|(c, _)| c.session_id.clone()).collect(),
    })
}

/// A fully read session for the task view.
#[derive(Debug, Clone)]
pub struct TaskSessionInput {
    /// Session id.
    pub session_id: String,
    /// Recorded `created_ts`, if readable.
    pub created_ts: Option<i64>,
    /// Events, file order.
    pub events: Vec<AgentEvent>,
    /// Unreadable event lines.
    pub skipped_lines: usize,
    /// Declared context status of the session.
    pub context_status: ContextStatus,
}

/// A recorded test-like command and its recorded status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskCommand {
    /// `test`, `build` or `lint`.
    pub kind: &'static str,
    /// Timeline status; `no-result` is never a failure.
    pub status: &'static str,
    /// The command, flattened to one line.
    pub command: String,
    /// Reference of the call.
    pub evidence_ref: Option<String>,
}

/// A recorded publish command (`gh pr create` / `git push`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PublishRecord {
    /// Which command.
    pub command: PublishKind,
    /// Timeline status of the call that ran it.
    pub status: &'static str,
    /// Reference of the call.
    pub evidence_ref: Option<String>,
}

/// One session of the task, as shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskSession {
    /// `aw:v1:` reference of the session.
    pub session_ref: Option<String>,
    /// Session id.
    pub session_id: String,
    /// Session agent.
    pub agent: Option<AgentIdentity>,
    /// Declared context status.
    pub context_status: ContextStatus,
    /// Recorded start.
    pub start_ms: Option<i64>,
    /// First-to-last event wall-span.
    pub duration_ms: i64,
    /// First recorded cwd.
    pub first_cwd: Option<String>,
    /// Test-like commands, in call order.
    pub test_commands: Vec<TaskCommand>,
    /// Their counts by kind and status.
    pub test_activity: TestActivity,
    /// Recorded publish commands, in call order.
    pub publish_commands: Vec<PublishRecord>,
    /// Recorded `gh pr create` commands.
    pub gh_pr_create_recorded: usize,
    /// Recorded `git push` commands.
    pub git_push_recorded: usize,
    /// Intervention and wait facts of this session, with references.
    pub interventions: InterventionSummary,
    /// Final message stored, omitted by capture, or not recorded.
    pub final_message_state: FinalMessageState,
    /// Restatement when the stored final message mentions tests or builds and
    /// no `ok`/`completed` test-like command was recorded.
    pub claim_tension: Option<String>,
    /// The final message, only with `--with-final-messages`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_message: Option<String>,
    /// Events recorded under the minimal capture profile (commands and
    /// messages are not stored for them).
    pub minimized_events: usize,
    /// Unreadable event lines.
    pub skipped_lines: usize,
}

/// Totals over the task's sessions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TaskTotals {
    /// Sessions shown.
    pub sessions: usize,
    /// Test-like commands by kind and status.
    pub test_activity: TestActivity,
    /// Recorded `gh pr create` commands.
    pub gh_pr_create_recorded: usize,
    /// Recorded `git push` commands.
    pub git_push_recorded: usize,
    /// Intervention and wait facts (counts; references are per session).
    pub interventions: InterventionSummary,
    /// Sessions with a claim-tension restatement.
    pub claim_tension_sessions: usize,
    /// Sessions with any event recorded under the minimal capture profile.
    pub minimal_capture_sessions: usize,
}

/// `digest --task` document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskDigestReport {
    /// [`TASK_DIGEST_SCHEMA`].
    pub schema: &'static str,
    /// The requested name.
    pub task: String,
    /// How sessions were selected.
    pub selection: Selection,
    /// Whether final messages were requested.
    pub final_messages_included: bool,
    /// Sessions in time order.
    pub sessions: Vec<TaskSession>,
    /// Totals.
    pub totals: TaskTotals,
    /// [`SCOPE_NOTE`].
    pub scope_note: &'static str,
}

fn tool_input_command(event: &AgentEvent) -> Option<&str> {
    event
        .payload
        .get(FIELD_TOOL_INPUT)
        .and_then(|i| i.get(FIELD_COMMAND))
        .and_then(Value::as_str)
}

fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Build one session's row. Pure.
fn task_session(input: &TaskSessionInput, now_ms: i64, with_final: bool) -> TaskSession {
    let events = &input.events;
    let mut test_commands = Vec::new();
    let mut test_activity = TestActivity::default();
    let mut publish = Vec::new();
    for entry in build_timeline(events)
        .iter()
        .filter(|e| e.call.kind == EventKind::ToolCall)
    {
        let Some(command) = tool_input_command(&entry.call) else {
            continue;
        };
        let status = entry
            .tool_status
            .unwrap_or(ToolStatus::NoResult)
            .json_label();
        let evidence_ref = event_ref(&input.session_id, entry.call.raw_event_ref.as_deref());
        if let Some(kind) = classify_command(command) {
            test_activity.record(kind.label(), status);
            test_commands.push(TaskCommand {
                kind: kind.label(),
                status,
                command: one_line(command),
                evidence_ref: evidence_ref.clone(),
            });
        }
        for kind in publish_commands(command) {
            publish.push(PublishRecord {
                command: kind,
                status,
                evidence_ref: evidence_ref.clone(),
            });
        }
    }
    let count = |k: PublishKind| publish.iter().filter(|p| p.command == k).count();
    let mut interventions = InterventionSummary::default();
    interventions.add_session(&interventions::session_interventions(events), now_ms);
    let facts = final_message_facts(events);
    let mentions: Vec<&str> = [
        (facts.mentions_tests, "tests"),
        (facts.mentions_builds, "builds"),
    ]
    .into_iter()
    .filter_map(|(hit, word)| hit.then_some(word))
    .collect();
    let claim_tension = (facts.state == FinalMessageState::Stored
        && !mentions.is_empty()
        && test_activity.ok + test_activity.completed == 0)
        .then(|| tension_restatement(&mentions, &test_activity));
    TaskSession {
        session_ref: session_ref(&input.session_id),
        session_id: input.session_id.clone(),
        agent: session_agent(events),
        context_status: input.context_status,
        start_ms: input.created_ts.or_else(|| events.first().map(|e| e.ts)),
        duration_ms: match (events.first(), events.last()) {
            (Some(a), Some(b)) => (b.ts - a.ts).max(0),
            _ => 0,
        },
        first_cwd: events
            .iter()
            .find_map(|e| e.payload.get(FIELD_CWD).and_then(Value::as_str))
            .map(str::to_owned),
        test_commands,
        test_activity,
        gh_pr_create_recorded: count(PublishKind::GhPrCreate),
        git_push_recorded: count(PublishKind::GitPush),
        publish_commands: publish,
        interventions,
        final_message_state: facts.state,
        claim_tension,
        final_message: if with_final {
            final_message_text(events)
        } else {
            None
        },
        minimized_events: events
            .iter()
            .filter(|e| capture::capture_profile_marker(&e.payload).is_some())
            .count(),
        skipped_lines: input.skipped_lines,
    }
}

/// Build the task digest from the selection and the selected sessions' full
/// reads. Pure; sessions are shown in the selection's time order.
pub fn build_task_digest(
    name: &str,
    selection: Selection,
    inputs: &[TaskSessionInput],
    now_ms: i64,
    with_final_messages: bool,
) -> TaskDigestReport {
    let mut sessions: Vec<TaskSession> = selection
        .session_ids
        .iter()
        .filter_map(|id| inputs.iter().find(|i| &i.session_id == id))
        .map(|i| task_session(i, now_ms, with_final_messages))
        .collect();
    sessions.sort_by_key(|s| (s.start_ms.unwrap_or(i64::MAX), s.session_id.clone()));
    let mut totals = TaskTotals::default();
    for s in &sessions {
        totals.sessions += 1;
        totals.test_activity.merge(&s.test_activity);
        totals.gh_pr_create_recorded += s.gh_pr_create_recorded;
        totals.git_push_recorded += s.git_push_recorded;
        totals.interventions.merge(&s.interventions.without_refs());
        totals.claim_tension_sessions += usize::from(s.claim_tension.is_some());
        totals.minimal_capture_sessions += usize::from(s.minimized_events > 0);
    }
    TaskDigestReport {
        schema: TASK_DIGEST_SCHEMA,
        task: name.to_string(),
        selection,
        final_messages_included: with_final_messages,
        sessions,
        totals,
        scope_note: SCOPE_NOTE,
    }
}

/// Read candidates and the selected sessions from the store, then build.
pub fn collect(
    store: &SessionStore,
    name: &str,
    since_ms: Option<i64>,
    now_ms: i64,
    with_final_messages: bool,
    resolve_repo: &dyn Fn(&str) -> RepoResolution,
) -> Result<TaskDigestReport> {
    let (sessions, _) = crate::summary::collect_digest_sessions(store, true)?;
    let mut candidates = Vec::new();
    let mut statuses = Vec::new();
    for s in &sessions {
        let read = store.read_task_declarations(&s.session_id)?;
        let context = task::resolve_with_unparsed(
            &read.declarations,
            read.unreadable_lines + read.unsupported_lines,
        );
        statuses.push((s.session_id.clone(), context.status));
        candidates.push(Candidate {
            session_id: s.session_id.clone(),
            start_ms: s.start_ms,
            first_cwd: (!s.metrics.is_unknown).then(|| s.metrics.project_key.clone()),
            context,
        });
    }
    let selection = select_sessions(&candidates, name, since_ms, resolve_repo)?;
    let mut inputs = Vec::new();
    for id in &selection.session_ids {
        let read = store.read(id)?;
        inputs.push(TaskSessionInput {
            session_id: id.clone(),
            created_ts: store.read_meta(id).ok().map(|m| m.created_ts),
            events: read.events,
            skipped_lines: read.skipped_lines,
            context_status: statuses
                .iter()
                .find(|(sid, _)| sid == id)
                .map(|(_, st)| *st)
                .unwrap_or(ContextStatus::None),
        });
    }
    Ok(build_task_digest(
        name,
        selection,
        &inputs,
        now_ms,
        with_final_messages,
    ))
}

// --- rendering ---------------------------------------------------------------

/// Pretty JSON with a trailing newline.
pub fn to_json(report: &TaskDigestReport) -> Result<String, serde_json::Error> {
    let mut out = serde_json::to_string_pretty(report)?;
    out.push('\n');
    Ok(out)
}

fn push(out: &mut String, line: &str) {
    out.push_str(line);
    out.push('\n');
}

fn selection_line(s: &Selection, name: &str) -> String {
    match s.basis {
        SelectionBasis::DeclaredTaskId => format!(
            "Selection: declared task id `{name}` (task_context; recorded as stated, not verified)"
        ),
        SelectionBasis::InferredCheckout => {
            let basis = s
                .repo_basis
                .map(RepoBasis::describe)
                .unwrap_or("unknown rule");
            let now = if s.inferred_as_of_now {
                " — inferred (as of now)"
            } else {
                ""
            };
            format!(
                "Selection: inferred checkout `{}` (grouping basis: {basis}{now}); no session \
                 declares task id `{name}`, and a checkout is not task identity",
                s.checkout_path.as_deref().unwrap_or("")
            )
        }
    }
}

fn activity_text(a: &TestActivity) -> String {
    format!(
        "{} (test {}, build {}, lint {}) — {} ok, {} completed (exit unknown), {} failed, {} \
         interrupted, {} no-result",
        a.total(),
        a.test,
        a.build,
        a.lint,
        a.ok,
        a.completed,
        a.failed,
        a.interrupted,
        a.no_result
    )
}

fn publish_text(pr: usize, push: usize) -> String {
    format!("recorded `gh pr create` commands: {pr}; recorded `git push` commands: {push}")
}

fn context_label(status: ContextStatus) -> &'static str {
    match status {
        ContextStatus::None => "none",
        ContextStatus::Unreadable => "unreadable",
        ContextStatus::Rejected => "rejected",
        ContextStatus::Declared => "declared",
        ContextStatus::Conflicting => "conflicting",
    }
}

fn render_session(out: &mut String, index: usize, s: &TaskSession, with_final: bool) {
    let start = s
        .start_ms
        .map(format_utc)
        .unwrap_or_else(|| "start unknown".to_string());
    push(
        out,
        &format!(
            "### {}. `{}` — {start} (agent {})",
            index + 1,
            s.session_id,
            agent_label(&s.agent)
        ),
    );
    push(out, "");
    push(
        out,
        &format!(
            "- Checkout cwd: `{}`; declared context: {}",
            s.first_cwd.as_deref().unwrap_or("none recorded"),
            context_label(s.context_status)
        ),
    );
    push(
        out,
        &format!(
            "- Duration (wall-span): {}",
            format_duration_ms(s.duration_ms)
        ),
    );
    push(
        out,
        &format!(
            "- Test-like commands recorded: {}",
            activity_text(&s.test_activity)
        ),
    );
    for c in &s.test_commands {
        push(
            out,
            &format!("  - `{}` — {}, {}", c.command, c.kind, c.status),
        );
    }
    push(
        out,
        &format!(
            "- {}",
            capitalize(&publish_text(s.gh_pr_create_recorded, s.git_push_recorded))
        ),
    );
    push(out, "- Interventions and waits:");
    for line in interventions::markdown_lines(&s.interventions) {
        push(out, &format!("  - {line}"));
    }
    match s.final_message_state {
        FinalMessageState::OmittedByCapture => push(
            out,
            "- Final message: not stored (minimal capture profile); it cannot be compared.",
        ),
        FinalMessageState::NotRecorded => push(out, "- Final message: none recorded."),
        FinalMessageState::Stored if !with_final => push(
            out,
            "- Final message: stored, omitted here (pass `--with-final-messages` to include it).",
        ),
        FinalMessageState::Stored => {
            push(out, "- Final message:");
            push(out, "");
            for line in s.final_message.as_deref().unwrap_or("").lines() {
                push(out, &format!("  > {line}"));
            }
            push(out, "");
        }
    }
    if let Some(tension) = &s.claim_tension {
        push(out, &format!("- Restatement (not a verdict): {tension}"));
    }
    if s.minimized_events > 0 {
        push(
            out,
            &format!(
                "- {} event(s) were recorded with the minimal capture profile: commands and \
                 messages are not stored for them, so they cannot be classified.",
                s.minimized_events
            ),
        );
    }
    if s.skipped_lines > 0 {
        push(
            out,
            &format!("- Corrupt/skipped lines: {}", s.skipped_lines),
        );
    }
    push(out, "");
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Markdown rendering. Deterministic function of the report.
pub fn to_markdown(report: &TaskDigestReport) -> String {
    let mut out = String::new();
    push(&mut out, &format!("# Task digest: {}", report.task));
    push(&mut out, "");
    push(
        &mut out,
        "_Every recorded session of one task, in time order. Observation only: recorded \
         commands and their recorded status, never a verdict._",
    );
    push(&mut out, "");
    push(
        &mut out,
        &format!("- {}", selection_line(&report.selection, &report.task)),
    );
    let t = &report.totals;
    push(&mut out, &format!("- Sessions: {}", t.sessions));
    push(
        &mut out,
        &format!(
            "- Test-like commands recorded: {}",
            activity_text(&t.test_activity)
        ),
    );
    push(
        &mut out,
        &format!(
            "- {} (recorded commands, not proof that a pull request or push exists)",
            capitalize(&publish_text(t.gh_pr_create_recorded, t.git_push_recorded))
        ),
    );
    push(
        &mut out,
        &format!(
            "- Sessions with a final-message restatement: {}",
            t.claim_tension_sessions
        ),
    );
    if t.minimal_capture_sessions > 0 {
        push(
            &mut out,
            &format!(
                "- Sessions with minimal-capture events: {} (commands and final messages not \
                 stored for those events)",
                t.minimal_capture_sessions
            ),
        );
    }
    push(&mut out, "- Interventions and waits:");
    for line in interventions::markdown_lines(&t.interventions) {
        push(&mut out, &format!("  - {line}"));
    }
    push(&mut out, "");
    push(&mut out, "## Sessions");
    push(&mut out, "");
    for (i, s) in report.sessions.iter().enumerate() {
        render_session(&mut out, i, s, report.final_messages_included);
    }
    push(&mut out, "## Scope");
    push(&mut out, "");
    push(&mut out, &format!("- {SCOPE_NOTE}"));
    for line in interventions::SCOPE_LINES {
        push(&mut out, &format!("- {line}"));
    }
    push(
        &mut out,
        "- Per-event `aw:v1:` references are in `--json`. All times are UTC.",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_witness_core::task::{DeclarationInput, DeclarationSource};

    fn candidate(id: &str, start: i64, cwd: Option<&str>, task: Option<&str>) -> Candidate {
        let declarations: Vec<_> = task
            .map(|t| {
                DeclarationInput {
                    task_id: Some(t.to_string()),
                    ..DeclarationInput::default()
                }
                .validate(DeclarationSource::Env, start)
            })
            .into_iter()
            .collect();
        Candidate {
            session_id: id.to_string(),
            start_ms: Some(start),
            first_cwd: cwd.map(str::to_owned),
            context: task::resolve(&declarations),
        }
    }

    #[test]
    fn a_declared_task_id_wins_over_a_checkout_of_the_same_name() {
        let candidates = [
            candidate("b", 2, Some("/r/.claude/worktrees/t1"), Some("t1")),
            candidate("a", 1, Some("/r/.claude/worktrees/t1"), None),
            candidate("c", 3, Some("/other"), Some("t1")),
        ];

        let selection =
            select_sessions(&candidates, "t1", None, &repo::resolve_without_fs).unwrap();

        assert_eq!(selection.basis, SelectionBasis::DeclaredTaskId);
        assert_eq!(selection.session_ids, ["b", "c"]);
    }

    #[test]
    fn without_a_declaration_the_checkout_is_selected_and_labelled_inferred() {
        let candidates = [
            candidate("b", 2, Some("/r/.claude/worktrees/t1/sub"), None),
            candidate("a", 1, Some("/r/.claude/worktrees/t1"), None),
            candidate("z", 0, Some("/r/.claude/worktrees/t2"), None),
        ];

        let selection =
            select_sessions(&candidates, "t1", None, &repo::resolve_without_fs).unwrap();

        assert_eq!(selection.basis, SelectionBasis::InferredCheckout);
        assert_eq!(selection.attribution, "inferred");
        assert_eq!(selection.session_ids, ["a", "b"]);
        assert_eq!(
            selection.checkout_path.as_deref(),
            Some("/r/.claude/worktrees/t1")
        );
    }

    #[test]
    fn an_ambiguous_checkout_name_or_no_match_is_refused() {
        let candidates = [
            candidate("a", 1, Some("/r1/.claude/worktrees/wt"), None),
            candidate("b", 2, Some("/r2/.claude/worktrees/wt"), None),
        ];

        let ambiguous = select_sessions(&candidates, "wt", None, &repo::resolve_without_fs);
        let exact = select_sessions(
            &candidates,
            "/r2/.claude/worktrees/wt",
            None,
            &repo::resolve_without_fs,
        )
        .unwrap();
        let none = select_sessions(&candidates, "nope", None, &repo::resolve_without_fs);

        assert!(ambiguous.unwrap_err().to_string().contains("several"));
        assert_eq!(exact.session_ids, ["b"]);
        assert!(none.is_err());
    }

    #[test]
    fn the_window_excludes_sessions_that_started_earlier() {
        let candidates = [
            candidate("a", 1, Some("/w"), Some("t")),
            candidate("b", 5, Some("/w"), Some("t")),
        ];

        let selection =
            select_sessions(&candidates, "t", Some(5), &repo::resolve_without_fs).unwrap();

        assert_eq!(selection.session_ids, ["b"]);
    }
}
