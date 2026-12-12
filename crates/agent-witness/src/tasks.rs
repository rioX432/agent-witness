//! `agent-witness tasks`: declared task/run lineage across sessions (issue #99,
//! ADR-0010).
//!
//! Three entry points:
//!
//! - [`record_env_declaration`] — called by `emit` after a hook payload is
//!   recorded: when `AGENT_WITNESS_*` variables are set in the hook process,
//!   their validated values are appended to the session's declaration sidecar.
//! - [`bind`] — `agent-witness tasks bind <session-id> --task <id> ...`, for a
//!   session started without those variables.
//! - [`build_index`] / [`build_task_view`] — the read-only, machine-readable
//!   task view (`tasks [--json]`, `tasks show <task-id> [--json]`).
//!
//! The view keeps provenance classes apart: `declared` (the sidecar, recorded
//! as stated, never verified), `observed` (hook events: agent identity, time
//! span, subagents reported by `SubagentStart`) and `inferred` (#88 repository
//! grouping, labelled and never used as task identity). Sessions are never
//! joined by time proximity; a session without a declaration is `none` and
//! never placed in a task. A session whose sidecar has only unreadable lines
//! is `unreadable` (membership unknown), and a session that cannot be read at
//! all is skipped and counted, never silently dropped.

use std::collections::{BTreeMap, BTreeSet};

use agent_witness_core::hooks::session_id_of;
use agent_witness_core::store::is_valid_session_id;
use agent_witness_core::task::{
    self, Conflict, ContextStatus, DeclarationInput, DeclarationSource, LinkKind, Membership,
    ResolvedContext, SourcedLink, SourcedRejection, TaskDeclaration,
};
use agent_witness_core::{
    session_agent, AgentIdentity, EventKind, SessionStore, FIELD_AGENT_ID, FIELD_AGENT_TYPE,
    UNKNOWN_SESSION,
};
use anyhow::{bail, Result};
use serde::Serialize;

use crate::citations::session_ref;
use crate::repo::RepoResolution;

/// Version tag of the `tasks --json` document.
pub const INDEX_SCHEMA: &str = "agent-witness.tasks.v1";
/// Version tag of the `tasks show --json` document.
pub const TASK_SCHEMA: &str = "agent-witness.task.v1";
/// Contract name of the declarations the view reads.
pub const CONTRACT: &str = "task_context_v1";
/// Label of the only inferred association the view offers.
const ASSOCIATION_REPOSITORY: &str = "inferred_repository_grouping";
/// Payload key holding the working directory in hook payloads.
const FIELD_CWD: &str = "cwd";

/// Stated in every task document.
pub const SCOPE_NOTE: &str = "Declared context is recorded as stated by a launcher, harness or \
     `tasks bind` after validation; nobody verified it. Observed fields come from hook events. \
     Inferred repository grouping is a presentation aid, not task identity. Sessions are never \
     linked by time proximity, and a session without a declaration belongs to no task.";

/// Record the environment's declared context for the session `payload`
/// belongs to. Returns whether a line was written.
///
/// Nothing is written when the payload has no usable session id (missing,
/// unsafe, or the quarantine bucket), when the session directory does not
/// exist, or when the same declaration was already recorded. Event and raw
/// records are never touched, so this works the same under every capture
/// profile.
pub fn record_env_declaration(
    store: &SessionStore,
    payload: &str,
    input: &DeclarationInput,
    ts: i64,
) -> Result<bool> {
    let Ok(hook) = serde_json::from_str::<serde_json::Value>(payload) else {
        return Ok(false);
    };
    let Some(session) = session_id_of(&hook) else {
        return Ok(false);
    };
    if session == UNKNOWN_SESSION || !is_valid_session_id(session) {
        return Ok(false);
    }
    let declaration = input.validate(DeclarationSource::Env, ts);
    Ok(store.append_task_declaration(session, &declaration)?)
}

/// `tasks bind`: record an explicit declaration for an existing session.
///
/// The session must be named by its full id (no prefix or selector, so a bind
/// cannot land on the wrong session as the store grows). Unlike `emit`, an
/// explicit command refuses any invalid field instead of recording a partial
/// declaration. Returns the declaration and whether it was new.
pub fn bind(
    store: &SessionStore,
    session_id: &str,
    input: &DeclarationInput,
    ts: i64,
) -> Result<(TaskDeclaration, bool)> {
    if !is_valid_session_id(session_id) || !store.list_sessions()?.iter().any(|s| s == session_id) {
        bail!(
            "no recorded session has the exact id {session_id:?}; `tasks bind` needs a full \
             session id (see `agent-witness ls --json`)"
        );
    }
    let declaration = input.validate(DeclarationSource::Bind, ts);
    if !declaration.rejected.is_empty() {
        let fields: Vec<String> = declaration
            .rejected
            .iter()
            .map(|r| format!("{} ({})", r.field, reason_label(r.reason)))
            .collect();
        bail!(
            "nothing recorded; invalid field(s): {}. Ids allow [A-Za-z0-9._:-] (max {}), labels \
             also / # @ + (max {}); no absolute or home paths, `..`, `//` URLs or userinfo \
             (`user@host:`, `user:secret@host/`)",
            fields.join(", "),
            task::MAX_ID_LEN,
            task::MAX_LABEL_LEN
        );
    }
    let written = store.append_task_declaration(session_id, &declaration)?;
    Ok((declaration, written))
}

fn reason_label(reason: task::RejectReason) -> String {
    serde_json::to_value(reason)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// What hooks reported about a session.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Observed {
    /// Producer identity from hook events (`configured` or `inferred`).
    pub agent: Option<AgentIdentity>,
    pub first_ts: Option<i64>,
    pub last_ts: Option<i64>,
    pub event_count: usize,
    /// Unreadable event lines (honesty surface).
    pub skipped_lines: usize,
    /// Workers reported by `SubagentStart` inside this session. Their parent
    /// (this session) is observed, not declared.
    pub subagents: Vec<ObservedSubagent>,
}

/// A worker the hooks reported inside a session.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ObservedSubagent {
    pub agent_id: String,
    pub agent_type: Option<String>,
    /// Always `observed`: the hook named this session as the worker's parent.
    pub parent: &'static str,
}

/// A session's inferred repository and checkout (#88). Never identity.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct InferredRepository {
    pub association: &'static str,
    /// Display name of the repository.
    pub repository: String,
    pub repo_path: String,
    /// The checkout (worktree or main checkout) the session ran in.
    pub checkout_path: String,
    pub basis: crate::repo::RepoBasis,
    pub inferred_as_of_now: bool,
}

impl InferredRepository {
    fn group(&self) -> InferredGroup {
        InferredGroup {
            association: self.association,
            repository: self.repository.clone(),
            repo_path: self.repo_path.clone(),
        }
    }
}

/// The repository part of an inferred association, used to group sessions.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct InferredGroup {
    pub association: &'static str,
    pub repository: String,
    pub repo_path: String,
}

/// The declared side of a session entry.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Declared {
    pub fields: BTreeMap<&'static str, serde_json::Value>,
    pub links: Vec<SourcedLink>,
    pub sources: Vec<DeclarationSource>,
    pub conflicts: Vec<Conflict>,
    pub rejected: Vec<SourcedRejection>,
    pub superseded_bindings: usize,
    pub unreadable_lines: usize,
    pub unsupported_lines: usize,
}

/// One session as the task view shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionEntry {
    /// Stable `aw:v1:` reference (ADR-0008); `None` when the id is not citable.
    pub session_ref: Option<String>,
    pub session_id: String,
    pub context_status: ContextStatus,
    pub declared: Declared,
    pub observed: Observed,
    pub inferred: Option<InferredRepository>,
    #[serde(skip)]
    memberships: Vec<Membership>,
}

impl SessionEntry {
    fn sort_key(&self) -> (i64, &str) {
        (self.observed.first_ts.unwrap_or(i64::MAX), &self.session_id)
    }
}

/// Every readable session's entry, and how many sessions could not be read.
#[derive(Debug, Clone, PartialEq)]
pub struct Collected {
    pub entries: Vec<SessionEntry>,
    /// Sessions skipped because their records or sidecar could not be read.
    pub skipped_sessions: usize,
}

/// Read every session's declarations and observations once. A session that
/// cannot be read is skipped and counted, so one bad directory never hides
/// the rest of the view.
pub fn collect_entries(
    store: &SessionStore,
    resolve_repo: &dyn Fn(&str) -> RepoResolution,
) -> Result<Collected> {
    let mut entries = Vec::new();
    let mut skipped_sessions = 0;
    for session_id in store.list_sessions()? {
        match collect_entry(store, session_id, resolve_repo) {
            Ok(entry) => entries.push(entry),
            Err(_) => skipped_sessions += 1,
        }
    }
    entries.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
    Ok(Collected {
        entries,
        skipped_sessions,
    })
}

fn collect_entry(
    store: &SessionStore,
    session_id: String,
    resolve_repo: &dyn Fn(&str) -> RepoResolution,
) -> Result<SessionEntry> {
    let declarations = store.read_task_declarations(&session_id)?;
    let resolved = task::resolve_with_unparsed(
        &declarations.declarations,
        declarations.unreadable_lines + declarations.unsupported_lines,
    );
    let read = store.read(&session_id)?;
    let cwd = read
        .events
        .iter()
        .find_map(|e| e.payload.get(FIELD_CWD).and_then(serde_json::Value::as_str))
        .filter(|cwd| !cwd.is_empty());
    let mut subagents: Vec<ObservedSubagent> = read
        .events
        .iter()
        .filter(|e| e.kind == EventKind::SubagentStart)
        .filter_map(|e| {
            let id = e.payload.get(FIELD_AGENT_ID)?.as_str()?;
            Some(ObservedSubagent {
                agent_id: id.to_string(),
                agent_type: e
                    .payload
                    .get(FIELD_AGENT_TYPE)
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
                parent: "observed",
            })
        })
        .collect();
    subagents.sort();
    subagents.dedup_by(|a, b| a.agent_id == b.agent_id);
    let observed = Observed {
        agent: session_agent(&read.events),
        first_ts: read.events.iter().map(|e| e.ts).min(),
        last_ts: read.events.iter().map(|e| e.ts).max(),
        event_count: read.events.len(),
        skipped_lines: read.skipped_lines,
        subagents,
    };
    let inferred = cwd.map(|cwd| {
        let r = resolve_repo(cwd);
        InferredRepository {
            association: ASSOCIATION_REPOSITORY,
            repository: crate::repo::display_name(&r.repo_path),
            repo_path: r.repo_path,
            checkout_path: r.task_path,
            basis: r.basis,
            inferred_as_of_now: r.inferred_as_of_now,
        }
    });
    Ok(entry(
        session_id,
        resolved,
        &declarations,
        observed,
        inferred,
    ))
}

fn entry(
    session_id: String,
    resolved: ResolvedContext,
    read: &agent_witness_core::TaskDeclarationsRead,
    observed: Observed,
    inferred: Option<InferredRepository>,
) -> SessionEntry {
    SessionEntry {
        session_ref: session_ref(&session_id),
        session_id,
        context_status: resolved.status,
        declared: Declared {
            fields: resolved.fields,
            links: resolved.links,
            sources: resolved.sources,
            conflicts: resolved.conflicts,
            rejected: resolved.rejected,
            superseded_bindings: resolved.superseded_bindings,
            unreadable_lines: read.unreadable_lines,
            unsupported_lines: read.unsupported_lines,
        },
        observed,
        inferred,
        memberships: resolved.memberships,
    }
}

/// One task row of `tasks --json`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskSummary {
    pub task_id: String,
    pub runs: usize,
    pub sessions: usize,
    pub agents: Vec<AgentIdentity>,
    pub conflicting_sessions: usize,
    pub first_ts: Option<i64>,
    pub last_ts: Option<i64>,
}

/// Sessions with no declared task, grouped by inferred repository.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UndeclaredGroup {
    /// `None` when the session recorded no cwd.
    pub inferred: Option<InferredGroup>,
    /// Always false: this grouping is not task membership.
    pub identity: bool,
    pub session_refs: Vec<String>,
    /// Sessions whose id is not citable, by id.
    pub uncitable_session_ids: Vec<String>,
}

/// A session whose declaration sidecar has lines but none could be read, so
/// whether it belongs to a task is unknown.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UnreadableSession {
    pub session_ref: Option<String>,
    pub session_id: String,
    pub unreadable_lines: usize,
    pub unsupported_lines: usize,
}

/// A session whose declarations bound no task.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RejectedSession {
    pub session_ref: Option<String>,
    pub session_id: String,
    pub rejected: Vec<SourcedRejection>,
}

/// `tasks --json`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskIndex {
    pub schema: &'static str,
    pub contract: &'static str,
    pub scope_note: &'static str,
    /// Sessions read; skipped sessions are not included.
    pub sessions_total: usize,
    /// Sessions that could not be read and are absent from this view.
    pub skipped_sessions: usize,
    pub tasks: Vec<TaskSummary>,
    /// Sessions with context status `none`, inferred grouping only.
    pub undeclared: Vec<UndeclaredGroup>,
    /// Sessions with context status `unreadable`: membership unknown.
    pub unreadable: Vec<UnreadableSession>,
    /// Sessions with context status `rejected`.
    pub rejected: Vec<RejectedSession>,
    pub unreadable_declaration_lines: usize,
    pub unsupported_declaration_lines: usize,
}

fn task_ids(entries: &[SessionEntry]) -> BTreeSet<&str> {
    entries
        .iter()
        .flat_map(|e| e.memberships.iter().map(|m| m.task_id.as_str()))
        .collect()
}

/// Build the task index from collected entries.
pub fn build_index(collected: &Collected) -> TaskIndex {
    let entries = collected.entries.as_slice();
    let tasks = task_ids(entries)
        .into_iter()
        .map(|task_id| {
            let members: Vec<&SessionEntry> = members_of(entries, task_id).collect();
            let runs: BTreeSet<Option<&str>> = members
                .iter()
                .flat_map(|e| {
                    e.memberships
                        .iter()
                        .filter(|m| m.task_id == task_id)
                        .map(|m| m.run_id.as_deref())
                })
                .filter(Option::is_some)
                .collect();
            let mut agents: Vec<AgentIdentity> =
                members.iter().filter_map(|e| e.observed.agent).collect();
            agents.sort_by_key(|a| {
                (
                    a.name.label(),
                    a.basis == agent_witness_core::AgentBasis::Inferred,
                )
            });
            agents.dedup();
            TaskSummary {
                task_id: task_id.to_string(),
                runs: runs.len(),
                sessions: members.len(),
                agents,
                conflicting_sessions: members
                    .iter()
                    .filter(|e| e.context_status == ContextStatus::Conflicting)
                    .count(),
                first_ts: members.iter().filter_map(|e| e.observed.first_ts).min(),
                last_ts: members.iter().filter_map(|e| e.observed.last_ts).max(),
            }
        })
        .collect();

    let mut groups: BTreeMap<Option<InferredGroup>, (Vec<String>, Vec<String>)> = BTreeMap::new();
    for e in entries
        .iter()
        .filter(|e| e.context_status == ContextStatus::None)
    {
        let group = groups
            .entry(e.inferred.as_ref().map(InferredRepository::group))
            .or_default();
        match &e.session_ref {
            Some(r) => group.0.push(r.clone()),
            None => group.1.push(e.session_id.clone()),
        }
    }
    let undeclared = groups
        .into_iter()
        .map(
            |(inferred, (session_refs, uncitable_session_ids))| UndeclaredGroup {
                inferred,
                identity: false,
                session_refs,
                uncitable_session_ids,
            },
        )
        .collect();
    let unreadable = entries
        .iter()
        .filter(|e| e.context_status == ContextStatus::Unreadable)
        .map(|e| UnreadableSession {
            session_ref: e.session_ref.clone(),
            session_id: e.session_id.clone(),
            unreadable_lines: e.declared.unreadable_lines,
            unsupported_lines: e.declared.unsupported_lines,
        })
        .collect();
    let rejected = entries
        .iter()
        .filter(|e| e.context_status == ContextStatus::Rejected)
        .map(|e| RejectedSession {
            session_ref: e.session_ref.clone(),
            session_id: e.session_id.clone(),
            rejected: e.declared.rejected.clone(),
        })
        .collect();
    TaskIndex {
        schema: INDEX_SCHEMA,
        contract: CONTRACT,
        scope_note: SCOPE_NOTE,
        sessions_total: entries.len(),
        skipped_sessions: collected.skipped_sessions,
        tasks,
        undeclared,
        unreadable,
        rejected,
        unreadable_declaration_lines: entries.iter().map(|e| e.declared.unreadable_lines).sum(),
        unsupported_declaration_lines: entries.iter().map(|e| e.declared.unsupported_lines).sum(),
    }
}

fn members_of<'a>(
    entries: &'a [SessionEntry],
    task_id: &'a str,
) -> impl Iterator<Item = &'a SessionEntry> + 'a {
    entries
        .iter()
        .filter(move |e| e.memberships.iter().any(|m| m.task_id == task_id))
}

/// Where a declared link's target run was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkTarget {
    /// A session of this task declares the target run.
    InTask,
    /// Only sessions of another task declare it.
    OtherTask,
    /// No recorded session declares it.
    NotRecorded,
}

/// A run's declared link with where its target was found.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunLink {
    pub kind: LinkKind,
    pub run_id: String,
    pub sources: Vec<DeclarationSource>,
    pub target: LinkTarget,
}

/// Declared parentage of a run: `declared` when a `worker_of` / `child_of`
/// link names one, else `unknown`. Hooks never observe a parent across
/// sessions.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunParent {
    pub status: &'static str,
    pub run_ids: Vec<String>,
}

/// One run of a task.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunView {
    pub run_id: String,
    pub attempts: Vec<u64>,
    pub parent: RunParent,
    pub links: Vec<RunLink>,
    pub sessions: Vec<SessionEntry>,
}

/// An inferred association between this task's sessions.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InferredAssociation {
    pub inferred: InferredGroup,
    /// Always false: shared grouping is not lineage.
    pub identity: bool,
    pub session_ids: Vec<String>,
}

/// `tasks show <task-id> --json`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskView {
    pub schema: &'static str,
    pub contract: &'static str,
    pub scope_note: &'static str,
    pub task_id: String,
    /// Sessions that could not be read; any of them might belong here.
    pub skipped_sessions: usize,
    pub runs: Vec<RunView>,
    /// Members whose declaration names this task but no run.
    pub sessions_without_run: Vec<SessionEntry>,
    pub inferred_associations: Vec<InferredAssociation>,
}

/// Build the view of one task; `None` when no session declares it.
pub fn build_task_view(collected: &Collected, task_id: &str) -> Option<TaskView> {
    let entries = collected.entries.as_slice();
    let members: Vec<&SessionEntry> = members_of(entries, task_id).collect();
    if members.is_empty() {
        return None;
    }
    let runs_by_task: BTreeMap<&str, BTreeSet<&str>> = {
        let mut map: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for m in entries.iter().flat_map(|e| e.memberships.iter()) {
            if let Some(run) = m.run_id.as_deref() {
                map.entry(run).or_default().insert(m.task_id.as_str());
            }
        }
        map
    };
    let mut runs: BTreeMap<&str, Vec<&SessionEntry>> = BTreeMap::new();
    let mut without_run = Vec::new();
    for e in &members {
        for m in e.memberships.iter().filter(|m| m.task_id == task_id) {
            match m.run_id.as_deref() {
                Some(run) => runs.entry(run).or_default().push(e),
                None => without_run.push((*e).clone()),
            }
        }
    }
    let runs = runs
        .into_iter()
        .map(|(run_id, sessions)| run_view(run_id, &sessions, task_id, &runs_by_task))
        .collect();

    let mut associations: BTreeMap<InferredGroup, Vec<String>> = BTreeMap::new();
    for e in &members {
        if let Some(inferred) = &e.inferred {
            let ids = associations.entry(inferred.group()).or_default();
            if !ids.contains(&e.session_id) {
                ids.push(e.session_id.clone());
            }
        }
    }
    Some(TaskView {
        schema: TASK_SCHEMA,
        contract: CONTRACT,
        scope_note: SCOPE_NOTE,
        task_id: task_id.to_string(),
        skipped_sessions: collected.skipped_sessions,
        runs,
        sessions_without_run: without_run,
        inferred_associations: associations
            .into_iter()
            .map(|(inferred, session_ids)| InferredAssociation {
                inferred,
                identity: false,
                session_ids,
            })
            .collect(),
    })
}

fn run_view(
    run_id: &str,
    sessions: &[&SessionEntry],
    task_id: &str,
    runs_by_task: &BTreeMap<&str, BTreeSet<&str>>,
) -> RunView {
    // Only attempts and links declared together with this (task, run): a
    // conflicting session's values for another run are not attributed here.
    let here: Vec<&Membership> = sessions
        .iter()
        .flat_map(|e| {
            e.memberships
                .iter()
                .filter(|m| m.task_id == task_id && m.run_id.as_deref() == Some(run_id))
        })
        .collect();
    let mut attempts: Vec<u64> = here
        .iter()
        .flat_map(|m| m.attempts.iter().map(|&a| u64::from(a)))
        .collect();
    attempts.sort_unstable();
    attempts.dedup();
    let mut links: Vec<RunLink> = Vec::new();
    for link in here.iter().flat_map(|m| m.links.iter()) {
        let target = match runs_by_task.get(link.run_id.as_str()) {
            Some(tasks) if tasks.contains(task_id) => LinkTarget::InTask,
            Some(_) => LinkTarget::OtherTask,
            None => LinkTarget::NotRecorded,
        };
        match links
            .iter_mut()
            .find(|l| l.kind == link.kind && l.run_id == link.run_id)
        {
            Some(existing) => {
                for source in &link.sources {
                    if !existing.sources.contains(source) {
                        existing.sources.push(*source);
                        existing.sources.sort();
                    }
                }
            }
            None => links.push(RunLink {
                kind: link.kind,
                run_id: link.run_id.clone(),
                sources: link.sources.clone(),
                target,
            }),
        }
    }
    links.sort_by(|a, b| (a.kind, &a.run_id).cmp(&(b.kind, &b.run_id)));
    let parents: Vec<String> = links
        .iter()
        .filter(|l| matches!(l.kind, LinkKind::WorkerOf | LinkKind::ChildOf))
        .map(|l| l.run_id.clone())
        .collect();
    RunView {
        run_id: run_id.to_string(),
        attempts,
        parent: RunParent {
            status: if parents.is_empty() {
                "unknown"
            } else {
                "declared"
            },
            run_ids: parents,
        },
        links,
        sessions: sessions.iter().map(|e| (*e).clone()).collect(),
    }
}

/// Pretty JSON with a trailing newline.
pub fn to_json<T: Serialize>(value: &T) -> Result<String> {
    let mut json = serde_json::to_string_pretty(value)?;
    json.push('\n');
    Ok(json)
}

fn status_label(status: ContextStatus) -> &'static str {
    match status {
        ContextStatus::None => "none",
        ContextStatus::Unreadable => "unreadable",
        ContextStatus::Rejected => "rejected",
        ContextStatus::Declared => "declared",
        ContextStatus::Conflicting => "conflicting",
    }
}

fn agents_label(agents: &[AgentIdentity]) -> String {
    if agents.is_empty() {
        return "unknown".to_string();
    }
    agents
        .iter()
        .map(|a| a.label())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Human-readable `tasks` output.
pub fn index_to_text(index: &TaskIndex) -> String {
    let mut out = String::new();
    if index.tasks.is_empty() {
        out.push_str("No session declares a task.\n");
    } else {
        out.push_str("TASK\tRUNS\tSESSIONS\tCONFLICTING\tAGENTS\n");
        for t in &index.tasks {
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\n",
                t.task_id,
                t.runs,
                t.sessions,
                t.conflicting_sessions,
                agents_label(&t.agents)
            ));
        }
    }
    let undeclared: usize = index
        .undeclared
        .iter()
        .map(|g| g.session_refs.len() + g.uncitable_session_ids.len())
        .sum();
    out.push_str(&format!(
        "\n{undeclared} of {} session(s) declare no task context (status none) and belong to no \
         task; `--json` lists them by inferred repository, which is not task identity.\n",
        index.sessions_total
    ));
    if !index.unreadable.is_empty() {
        out.push_str(&format!(
            "{} session(s) have a declaration sidecar with no readable line (status \
             unreadable); whether they belong to a task is unknown.\n",
            index.unreadable.len()
        ));
    }
    if !index.rejected.is_empty() {
        out.push_str(&format!(
            "{} session(s) carry declarations that bound no task (status rejected).\n",
            index.rejected.len()
        ));
    }
    let bad = index.unreadable_declaration_lines + index.unsupported_declaration_lines;
    if bad > 0 {
        out.push_str(&format!(
            "{bad} declaration line(s) were unreadable or of an unsupported version.\n"
        ));
    }
    push_skipped_line(&mut out, index.skipped_sessions);
    out.push_str(SCOPE_NOTE);
    out.push('\n');
    out
}

/// Human-readable `tasks show` output.
pub fn view_to_text(view: &TaskView) -> String {
    let mut out = format!("Task {}\n", view.task_id);
    for run in &view.runs {
        out.push_str(&format!(
            "\nrun {}  attempts: {}  parent: {}\n",
            run.run_id,
            if run.attempts.is_empty() {
                "unknown".to_string()
            } else {
                run.attempts
                    .iter()
                    .map(u64::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            },
            if run.parent.run_ids.is_empty() {
                run.parent.status.to_string()
            } else {
                format!("{} ({})", run.parent.status, run.parent.run_ids.join(", "))
            }
        ));
        for link in &run.links {
            out.push_str(&format!(
                "  link {} {} (target {})\n",
                serde_json::to_value(link.kind)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default(),
                link.run_id,
                serde_json::to_value(link.target)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default()
            ));
        }
        for s in &run.sessions {
            push_session_line(&mut out, s);
        }
    }
    if !view.sessions_without_run.is_empty() {
        out.push_str("\nno run declared\n");
        for s in &view.sessions_without_run {
            push_session_line(&mut out, s);
        }
    }
    out.push('\n');
    push_skipped_line(&mut out, view.skipped_sessions);
    out.push_str(SCOPE_NOTE);
    out.push('\n');
    out
}

fn push_skipped_line(out: &mut String, skipped: usize) {
    if skipped > 0 {
        out.push_str(&format!(
            "{skipped} session(s) could not be read and are not in this view.\n"
        ));
    }
}

fn push_session_line(out: &mut String, s: &SessionEntry) {
    out.push_str(&format!(
        "  {}  agent: {}  context: {}  subagents observed: {}\n",
        s.session_ref.as_deref().unwrap_or(&s.session_id),
        s.observed
            .agent
            .map(AgentIdentity::label)
            .unwrap_or_else(|| "unknown".to_string()),
        status_label(s.context_status),
        s.observed.subagents.len()
    ));
    for conflict in &s.declared.conflicts {
        let values: Vec<String> = conflict.values.iter().map(|v| v.value.clone()).collect();
        out.push_str(&format!(
            "    conflicting {}: {}\n",
            conflict.field,
            values.join(" vs ")
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_witness_core::{FixedClock, Receiver};

    fn input(task: &str, run: Option<&str>) -> DeclarationInput {
        DeclarationInput {
            task_id: Some(task.to_string()),
            run_id: run.map(str::to_owned),
            ..Default::default()
        }
    }

    fn record(store: &SessionStore, session: &str, ts: i64) {
        let mut receiver = Receiver::new(store.clone());
        let payload = format!(
            r#"{{"session_id":"{session}","hook_event_name":"SessionStart","cwd":"/w/{session}"}}"#
        );
        receiver.ingest(&payload, &FixedClock(ts)).unwrap();
    }

    #[test]
    fn env_declaration_skips_unusable_session_ids_and_missing_sessions() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        let i = input("t", None);
        for payload in [
            "not json",
            r#"{"hook_event_name":"Stop"}"#,
            r#"{"session_id":"../x"}"#,
            r#"{"session_id":"unknown-session"}"#,
            r#"{"session_id":"never-recorded"}"#,
        ] {
            assert!(!record_env_declaration(&store, payload, &i, 1).unwrap());
        }
        assert!(store.list_sessions().unwrap().is_empty());
    }

    #[test]
    fn bind_requires_an_exact_session_id_and_refuses_invalid_fields() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        record(&store, "sess-0001", 10);
        assert!(bind(&store, "sess-00", &input("t", None), 1).is_err());
        let mut bad = input("t", Some("/abs/path"));
        bad.attempt = Some("0".into());
        let err = bind(&store, "sess-0001", &bad, 1).unwrap_err().to_string();
        assert!(err.contains("run_id") && err.contains("attempt"), "{err}");
        assert!(!err.contains("/abs/path"), "{err}");
        assert!(store
            .read_task_declarations("sess-0001")
            .unwrap()
            .declarations
            .is_empty());
        let (_, written) = bind(&store, "sess-0001", &input("t", Some("r")), 2).unwrap();
        assert!(written);
        let (_, written) = bind(&store, "sess-0001", &input("t", Some("r")), 3).unwrap();
        assert!(!written, "an identical re-bind adds nothing");
    }

    #[test]
    fn undeclared_sessions_never_join_a_task() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        record(&store, "sess-a", 10);
        record(&store, "sess-b", 11);
        bind(&store, "sess-a", &input("task-1", Some("run-1")), 1).unwrap();
        let entries = collect_entries(&store, &crate::repo::resolve_without_fs).unwrap();
        let index = build_index(&entries);
        assert_eq!(index.tasks.len(), 1);
        assert_eq!(index.tasks[0].sessions, 1);
        assert_eq!(index.undeclared.len(), 1);
        assert_eq!(index.undeclared[0].session_refs, ["aw:v1:sess-b"]);
        let view = build_task_view(&entries, "task-1").unwrap();
        assert_eq!(view.runs[0].sessions[0].session_id, "sess-a");
        assert!(build_task_view(&entries, "task-2").is_none());
    }

    #[test]
    fn a_conflicting_sessions_links_stay_with_the_run_they_were_declared_for() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        record(&store, "sess-r1", 10);
        record(&store, "sess-c", 20);
        bind(&store, "sess-r1", &input("t", Some("r1")), 1).unwrap();
        let mut env = input("t", Some("r2"));
        env.retry_of = Some("r1".into());
        let payload = r#"{"session_id":"sess-c","hook_event_name":"Stop"}"#;
        assert!(record_env_declaration(&store, payload, &env, 2).unwrap());
        bind(&store, "sess-c", &input("t", Some("r3")), 3).unwrap();
        let entries = collect_entries(&store, &crate::repo::resolve_without_fs).unwrap();
        let view = build_task_view(&entries, "t").unwrap();
        let run = |id: &str| view.runs.iter().find(|r| r.run_id == id).unwrap();
        assert_eq!(run("r2").links.len(), 1);
        assert_eq!(run("r2").links[0].sources, [DeclarationSource::Env]);
        assert!(run("r3").links.is_empty());
        assert_eq!(
            run("r3").sessions[0].context_status,
            ContextStatus::Conflicting
        );
    }

    #[test]
    fn a_runs_attempts_come_only_from_declarations_for_that_run() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        record(&store, "sess-x", 10);
        let mut env = input("t", Some("r1"));
        env.attempt = Some("1".into());
        let payload = r#"{"session_id":"sess-x","hook_event_name":"Stop"}"#;
        assert!(record_env_declaration(&store, payload, &env, 1).unwrap());
        bind(&store, "sess-x", &input("t", Some("r2")), 2).unwrap();
        let collected = collect_entries(&store, &crate::repo::resolve_without_fs).unwrap();
        let view = build_task_view(&collected, "t").unwrap();
        let run = |id: &str| view.runs.iter().find(|r| r.run_id == id).unwrap();
        assert_eq!(run("r1").attempts, [1]);
        assert!(run("r2").attempts.is_empty(), "{:?}", run("r2").attempts);
    }

    #[test]
    fn a_sidecar_with_no_readable_line_is_unreadable_not_undeclared() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        record(&store, "sess-u", 10);
        record(&store, "sess-n", 11);
        std::fs::write(
            tmp.path().join("sess-u").join(task::TASK_CONTEXT_FILE),
            "not json\n{\"v\":99,\"source\":\"env\",\"ts\":1}\n",
        )
        .unwrap();
        let collected = collect_entries(&store, &crate::repo::resolve_without_fs).unwrap();
        let unreadable = collected
            .entries
            .iter()
            .find(|e| e.session_id == "sess-u")
            .unwrap();
        assert_eq!(unreadable.context_status, ContextStatus::Unreadable);
        let index = build_index(&collected);
        assert_eq!(index.unreadable.len(), 1);
        assert_eq!(index.unreadable[0].session_id, "sess-u");
        assert_eq!(index.unreadable[0].unreadable_lines, 1);
        assert_eq!(index.unreadable[0].unsupported_lines, 1);
        let undeclared: Vec<&String> = index
            .undeclared
            .iter()
            .flat_map(|g| g.session_refs.iter())
            .collect();
        assert_eq!(undeclared, ["aw:v1:sess-n"]);
        assert!(index_to_text(&index).contains("status unreadable"));
    }

    #[test]
    fn an_unreadable_session_is_skipped_and_counted_not_fatal() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path());
        record(&store, "sess-ok", 10);
        record(&store, "sess-bad", 11);
        bind(&store, "sess-ok", &input("t", Some("r")), 1).unwrap();
        // A directory where the sidecar file should be cannot be read.
        std::fs::create_dir(tmp.path().join("sess-bad").join(task::TASK_CONTEXT_FILE)).unwrap();
        let collected = collect_entries(&store, &crate::repo::resolve_without_fs).unwrap();
        assert_eq!(collected.skipped_sessions, 1);
        assert_eq!(collected.entries.len(), 1);
        let index = build_index(&collected);
        assert_eq!(index.skipped_sessions, 1);
        assert_eq!(index.sessions_total, 1);
        assert_eq!(index.tasks[0].task_id, "t");
        assert!(index_to_text(&index).contains("1 session(s) could not be read"));
        let view = build_task_view(&collected, "t").unwrap();
        assert_eq!(view.skipped_sessions, 1);
        assert!(view_to_text(&view).contains("could not be read"));
    }
}
