//! `agent-witness digest --task <name>`: every recorded session of one task,
//! in time order (issue #89).
//!
//! **Task selection precedence** (documented, reversible default):
//!
//! 1. **Declared task id** (#99, ADR-0010). When at least one session's
//!    declared context names `<name>` as its task id, exactly the sessions that
//!    declare it are shown (a `conflicting` session is shown when one of its
//!    declarations names it, with its status). Undeclared sessions in the same
//!    checkout are not added: a declaration is the only task identity. When the
//!    id is declared only by sessions outside the window, the command fails
//!    and says so; it never falls back to checkout matching, because that
//!    would silently swap a declared identity for an inferred grouping.
//! 2. **Inferred checkout** (#88). Otherwise `<name>` is matched against each
//!    session's checkout (the digest's task grouping): its full path, or its
//!    last path component. A name whose last component matches several
//!    checkouts is refused with the candidates listed. This selection is
//!    labelled inferred, and it is a presentation grouping, not identity:
//!    unrelated sessions in one checkout are shown together.
//!
//! **Window.** `--today` / `--week` / `--since` keep the sessions whose start
//! falls inside the window, exactly as the main digest does; a session with
//! an unknown start is outside every window. The window, its zone and how
//! many of the task's sessions it left out are stated in the report, and
//! times are shown in the `--tz` / `--local` zone like the main digest.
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
use agent_witness_core::{session_agent, AgentEvent, AgentIdentity, SessionStore};
use anyhow::{anyhow, Result};
use serde::Serialize;
use serde_json::Value;

use crate::citations::{event_ref, session_ref};
use crate::claim::{
    final_message_facts, final_message_text, recorded_commands, status_label, FinalMessageState,
};
use crate::digest::{
    tension_restatement, window_descriptor, window_sentence, DigestWindow, TestActivity,
    WindowDescriptor,
};
use crate::interventions::{self, InterventionSummary};
use crate::repo::{self, RepoBasis, RepoResolution};
use crate::report::agent_label;
use crate::testcmd::{classify_command, publish_commands, PublishKind};
use crate::timefmt::{format_duration_ms, format_utc};
use crate::timeline::build_timeline;

/// Version tag of the `digest --task --json` document.
pub const TASK_DIGEST_SCHEMA: &str = "agent-witness.digest-task.v1";
/// Payload key holding the working directory in hook payloads.
const FIELD_CWD: &str = "cwd";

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
    /// Sessions of this task (same declared id, or same checkout) that the
    /// window left out. Both zero when no window applies.
    pub outside_window: OutsideWindow,
}

/// Sessions of the selected task that a window excluded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct OutsideWindow {
    /// Sessions whose start is before the window.
    pub started_before: usize,
    /// Sessions with an unknown start (outside every window).
    pub unknown_start: usize,
}

impl OutsideWindow {
    fn count<'a>(excluded: impl Iterator<Item = &'a Candidate>) -> Self {
        let mut out = Self::default();
        for c in excluded {
            if c.start_ms.is_some() {
                out.started_before += 1;
            } else {
                out.unknown_start += 1;
            }
        }
        out
    }

    fn total(self) -> usize {
        self.started_before + self.unknown_start
    }
}

fn declares(c: &Candidate, name: &str) -> bool {
    c.context.memberships.iter().any(|m| m.task_id == name)
}

fn sort_key(c: &Candidate) -> (i64, String) {
    (c.start_ms.unwrap_or(i64::MAX), c.session_id.clone())
}

/// Choose the sessions of task `name` (see the module docs for precedence).
/// Candidates outside the window (`since_ms`) are not selected; how many of the
/// task's sessions that left out is returned in [`Selection::outside_window`].
/// Errors when nothing matches, when a short checkout name is ambiguous, or
/// when the declared task id exists only outside the window.
pub fn select_sessions(
    candidates: &[Candidate],
    name: &str,
    since_ms: Option<i64>,
    resolve_repo: &dyn Fn(&str) -> RepoResolution,
) -> Result<Selection> {
    let (mut in_window, outside): (Vec<&Candidate>, Vec<&Candidate>) = candidates
        .iter()
        .partition(|c| since_ms.is_none_or(|since| c.start_ms.is_some_and(|s| s >= since)));
    in_window.sort_by_key(|c| sort_key(c));

    let declared: Vec<String> = in_window
        .iter()
        .filter(|c| declares(c, name))
        .map(|c| c.session_id.clone())
        .collect();
    let declared_outside =
        OutsideWindow::count(outside.iter().copied().filter(|c| declares(c, name)));
    if !declared.is_empty() {
        return Ok(Selection {
            basis: SelectionBasis::DeclaredTaskId,
            attribution: "declared",
            checkout_path: None,
            repo_basis: None,
            inferred_as_of_now: false,
            session_ids: declared,
            outside_window: declared_outside,
        });
    }
    if declared_outside.total() > 0 {
        return Err(anyhow!(
            "task id {name:?} is declared by {} recorded session(s), none of which started in \
             this window ({} started earlier, {} have an unknown start); widen the window or \
             drop --today/--week/--since. A declared task id is never replaced by checkout \
             matching",
            declared_outside.total(),
            declared_outside.started_before,
            declared_outside.unknown_start
        ));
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
    let outside_window = OutsideWindow::count(outside.iter().copied().filter(|c| {
        c.first_cwd
            .as_deref()
            .is_some_and(|cwd| resolve_repo(cwd).task_path == checkout)
    }));
    Ok(Selection {
        basis: SelectionBasis::InferredCheckout,
        attribution: "inferred",
        checkout_path: Some(checkout),
        repo_basis: first.as_ref().map(|r| r.basis),
        inferred_as_of_now: members.iter().any(|(_, r)| r.inferred_as_of_now),
        session_ids: members.iter().map(|(c, _)| c.session_id.clone()).collect(),
        outside_window,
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
    /// The start as civil time with offset in the report's zone; absent for
    /// UTC (like the main digest's window bounds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_local: Option<String>,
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
    /// The window and zone, as in the main digest.
    pub window: WindowDescriptor,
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

fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Build one session's row. Pure. Commands come from the same timeline rows as
/// the main digest's test activity ([`recorded_commands`]), so an orphan
/// result that carries its command is counted here too.
fn task_session(
    input: &TaskSessionInput,
    window: &DigestWindow<'_>,
    with_final: bool,
) -> TaskSession {
    let events = &input.events;
    let now_ms = window.now_ms;
    let mut test_commands = Vec::new();
    let mut test_activity = TestActivity::default();
    let mut publish = Vec::new();
    let timeline = build_timeline(events);
    for (entry, command) in recorded_commands(&timeline) {
        let status = status_label(entry);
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
    let start_ms = input.created_ts.or_else(|| events.first().map(|e| e.ts));
    TaskSession {
        session_ref: session_ref(&input.session_id),
        session_id: input.session_id.clone(),
        agent: session_agent(events),
        context_status: input.context_status,
        start_ms,
        start_local: start_ms
            .filter(|_| !window.zone.is_utc())
            .map(|ms| window.zone.format(ms)),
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
    window: &DigestWindow<'_>,
    with_final_messages: bool,
) -> TaskDigestReport {
    let mut sessions: Vec<TaskSession> = selection
        .session_ids
        .iter()
        .filter_map(|id| inputs.iter().find(|i| &i.session_id == id))
        .map(|i| task_session(i, window, with_final_messages))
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
        window: window_descriptor(window),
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
    window: &DigestWindow<'_>,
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
    let selection = select_sessions(&candidates, name, window.since_ms, resolve_repo)?;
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
        window,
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
        .start_local
        .clone()
        .or_else(|| s.start_ms.map(format_utc))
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
    let windowed = report.window.since_ms.is_some();
    push(
        &mut out,
        &format!(
            "_Every recorded session of one task{}, in time order. Observation only: recorded \
             commands and their recorded status, never a verdict._",
            if windowed { " in this window" } else { "" }
        ),
    );
    push(&mut out, "");
    push(
        &mut out,
        &format!("- Window: {}", window_sentence(&report.window)),
    );
    push(
        &mut out,
        &format!("- {}", selection_line(&report.selection, &report.task)),
    );
    if windowed {
        let o = report.selection.outside_window;
        push(
            &mut out,
            &format!(
                "- Sessions of this task outside the window (not shown): {} started earlier, {} \
                 with an unknown start",
                o.started_before, o.unknown_start
            ),
        );
    }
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
    for line in interventions::scope_lines() {
        push(&mut out, &format!("- {line}"));
    }
    let times = match &report.window.local {
        Some(_) => format!(
            "Times are in {} (with offsets); sessions are included by their start instant.",
            report.window.time_zone
        ),
        None => "All times are UTC.".to_string(),
    };
    push(
        &mut out,
        &format!("- Per-event `aw:v1:` references are in `--json`. {times}"),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::digest::{WindowMode, ZoneContext};
    use agent_witness_core::task::{DeclarationInput, DeclarationSource};
    use agent_witness_core::{AgentName, Attribution, EventKind, Source, CONFIDENCE_CERTAIN};
    use serde_json::json;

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

    fn hook_event(ts: i64, kind: EventKind, payload: Value) -> AgentEvent {
        let mut event = AgentEvent::new(
            ts,
            "s1",
            Source::Hooks,
            kind,
            Attribution::Direct,
            CONFIDENCE_CERTAIN,
            payload,
        );
        event.agent = Some(AgentIdentity::configured(AgentName::ClaudeCode));
        event.raw_event_ref = Some(format!("raw-{ts}"));
        event
    }

    #[test]
    fn an_orphan_result_with_its_command_counts_as_in_the_main_digest() {
        let events = vec![
            hook_event(
                1,
                EventKind::ToolResult,
                json!({"tool_name": "Bash", "tool_use_id": "t1",
                       "tool_input": {"command": "cargo test --workspace"}}),
            ),
            hook_event(
                2,
                EventKind::ToolResult,
                json!({"tool_name": "Bash", "tool_use_id": "t2",
                       "tool_input": {"command": "gh pr create --fill"}}),
            ),
            hook_event(
                3,
                EventKind::Stop,
                json!({"last_assistant_message": "All tests pass."}),
            ),
        ];
        let input = TaskSessionInput {
            session_id: "s1".to_string(),
            created_ts: None,
            events: events.clone(),
            skipped_lines: 0,
            context_status: ContextStatus::None,
        };
        let zone = ZoneContext::utc();
        let window = DigestWindow {
            now_ms: 10,
            since_ms: None,
            mode: WindowMode::All,
            zone: &zone,
        };

        let row = task_session(&input, &window, false);

        let main: Vec<(&str, &str)> = crate::claim::test_command_runs(&events)
            .iter()
            .map(|r| (r.kind, r.status))
            .collect();
        let task: Vec<(&str, &str)> = row
            .test_commands
            .iter()
            .map(|c| (c.kind, c.status))
            .collect();
        assert_eq!(task, main);
        assert_eq!(task, [("test", "ok")]);
        assert_eq!(row.test_activity.ok, 1);
        assert_eq!(row.gh_pr_create_recorded, 1);
        assert_eq!(row.claim_tension, None, "an ok test run is not a tension");
        assert_eq!(
            row.test_commands[0].evidence_ref,
            event_ref("s1", Some("raw-1"))
        );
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
        assert_eq!(selection.outside_window.started_before, 1);
    }

    #[test]
    fn a_window_drops_unknown_start_sessions_and_never_falls_back_from_a_declared_id() {
        let mut unknown = candidate("u", 0, Some("/w"), Some("t"));
        unknown.start_ms = None;
        let candidates = [
            unknown,
            candidate("a", 1, Some("/w/t"), Some("t")),
            // Undeclared session whose checkout is named `t`, inside the window.
            candidate("c", 9, Some("/r/.claude/worktrees/t"), None),
        ];

        let error = select_sessions(&candidates, "t", Some(5), &repo::resolve_without_fs)
            .unwrap_err()
            .to_string();
        let all = select_sessions(&candidates, "t", None, &repo::resolve_without_fs).unwrap();

        assert!(
            error.contains("1 started earlier, 1 have an unknown start"),
            "{error}"
        );
        assert_eq!(all.basis, SelectionBasis::DeclaredTaskId);
        assert_eq!(all.session_ids, ["a", "u"]);
        assert_eq!(all.outside_window, OutsideWindow::default());
    }
}
