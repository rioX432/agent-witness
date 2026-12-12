//! Declared task/run context (`task_context` v1, issue #99, ADR-0010).
//!
//! A session is not a task. Worktrees, retries, handoffs and workers span
//! sessions, and time proximity is no proof of lineage. This module defines a
//! small, versioned, vendor-neutral contract that a launcher, a harness or the
//! user *declares* about a session: an opaque task id, run id, attempt, typed
//! links to other runs, and optional repository / issue / PR references and
//! version labels.
//!
//! Three provenance classes stay apart:
//!
//! - **declared** — this contract. External metadata, recorded as stated after
//!   validation. Nobody checked that it is true.
//! - **observed** — what hooks reported (session id, agent identity, subagent
//!   ids). Never rewritten by a declaration.
//! - **inferred** — associations derived later (e.g. #88 repository grouping).
//!   Labelled as such and never used as task identity.
//!
//! Declarations live in a per-session sidecar (`task-context.jsonl`, one
//! [`TaskDeclaration`] per line). Event and raw records are never touched, so
//! records written before this module existed stay readable unchanged and
//! simply have no declared context.
//!
//! Everything here is pure: environment access is injected as a lookup
//! function and timestamps are supplied by the caller.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Version of the `task_context` contract written by this build.
pub const TASK_CONTEXT_VERSION: u32 = 1;

/// Sidecar file holding a session's declarations.
pub const TASK_CONTEXT_FILE: &str = "task-context.jsonl";

/// Maximum length of an identifier field (`task_id`, `run_id`, link targets,
/// `host_alias`).
pub const MAX_ID_LEN: usize = 128;
/// Maximum length of a label field (repository, issue, PR, version labels).
pub const MAX_LABEL_LEN: usize = 256;
/// Largest accepted `attempt` number.
pub const MAX_ATTEMPT: u32 = 10_000;

/// Environment variable names read by `emit` (opt-in binding).
pub mod env {
    /// Opaque task id. Required for a declaration to bind a session.
    pub const TASK_ID: &str = "AGENT_WITNESS_TASK_ID";
    /// Opaque run id.
    pub const RUN_ID: &str = "AGENT_WITNESS_RUN_ID";
    /// Attempt number (positive integer).
    pub const ATTEMPT: &str = "AGENT_WITNESS_ATTEMPT";
    /// Run id this run retries.
    pub const RETRY_OF: &str = "AGENT_WITNESS_RETRY_OF";
    /// Run id this run took over from.
    pub const HANDOFF_FROM: &str = "AGENT_WITNESS_HANDOFF_FROM";
    /// Run id this run works for (a worker of).
    pub const WORKER_OF: &str = "AGENT_WITNESS_WORKER_OF";
    /// Run id of a parent run whose relation is not specified.
    pub const PARENT_RUN: &str = "AGENT_WITNESS_PARENT_RUN";
    /// Opaque repository identity (e.g. `owner/repo`). Never an absolute or
    /// home-relative path, a `scheme://` URL or embedded userinfo.
    pub const REPOSITORY: &str = "AGENT_WITNESS_REPOSITORY";
    /// Opaque issue reference (e.g. `owner/repo#99`).
    pub const ISSUE: &str = "AGENT_WITNESS_ISSUE";
    /// Opaque pull request reference.
    pub const PR: &str = "AGENT_WITNESS_PR";
    /// Harness label and version (e.g. `my-harness@0.3.0`).
    pub const HARNESS: &str = "AGENT_WITNESS_HARNESS";
    /// Agent product label and version as declared (e.g. `codex@0.50.0`).
    pub const AGENT_VERSION: &str = "AGENT_WITNESS_AGENT_VERSION";
    /// Model label as declared.
    pub const MODEL: &str = "AGENT_WITNESS_MODEL";
    /// Short host alias chosen by the user (never a hostname lookup).
    pub const HOST_ALIAS: &str = "AGENT_WITNESS_HOST_ALIAS";

    /// Every variable `emit` reads, in a fixed order.
    pub const ALL: &[&str] = &[
        TASK_ID,
        RUN_ID,
        ATTEMPT,
        RETRY_OF,
        HANDOFF_FROM,
        WORKER_OF,
        PARENT_RUN,
        REPOSITORY,
        ISSUE,
        PR,
        HARNESS,
        AGENT_VERSION,
        MODEL,
        HOST_ALIAS,
    ];
}

/// Typed relation from one run to another. Serialized `snake_case`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    /// This run is a new attempt of the target run.
    RetryOf,
    /// This run continues work handed over by the target run.
    HandoffFrom,
    /// This run is a worker launched for the target run.
    WorkerOf,
    /// The target run is a parent; the relation is not specified.
    ChildOf,
}

/// A declared link to another run, by its opaque run id.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TaskLink {
    /// Relation.
    pub kind: LinkKind,
    /// Target run id.
    pub run_id: String,
}

/// The validated `task_context` v1 payload of one declaration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskContext {
    /// Opaque task id (always present in a stored context).
    pub task_id: String,
    /// Opaque run id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Attempt number, `1..=MAX_ATTEMPT`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    /// Typed links to other runs, sorted and de-duplicated.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<TaskLink>,
    /// Opaque repository identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Opaque issue reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    /// Opaque pull request reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<String>,
    /// Harness label/version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// Agent label/version as declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    /// Model label as declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Host alias.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_alias: Option<String>,
}

/// Who made a declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeclarationSource {
    /// `AGENT_WITNESS_*` variables in the hook process environment, read by `emit`.
    Env,
    /// An explicit `agent-witness tasks bind` command.
    Bind,
}

/// Why an input field was not recorded. Values are never stored, only the
/// field name and this reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectReason {
    /// Longer than the field's limit.
    TooLong,
    /// Must start with an ASCII letter or digit.
    InvalidStart,
    /// Contains a character outside the field's set.
    InvalidCharacters,
    /// Looks like a URL (`//`, so also `scheme://`; embedded userinfo
    /// `user:secret@host/...`; scp form `user@host:path`) or a relative path
    /// (`..`).
    UrlOrTraversal,
    /// `attempt` is not an integer in `1..=MAX_ATTEMPT`.
    NotAPositiveInteger,
    /// Other fields were given without a valid `task_id`; nothing was bound.
    MissingTaskId,
}

/// One rejected input field.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Rejected {
    /// Contract field name (e.g. `run_id`, `links.retry_of`).
    pub field: String,
    /// Why it was rejected.
    pub reason: RejectReason,
}

/// One line of `task-context.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDeclaration {
    /// `task_context` contract version.
    pub v: u32,
    /// Who declared it.
    pub source: DeclarationSource,
    /// When it was recorded, Unix epoch milliseconds (supplied by the caller).
    pub ts: i64,
    /// The validated context; absent when no valid `task_id` was given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<TaskContext>,
    /// Input fields that were not recorded, by name and reason.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rejected: Vec<Rejected>,
}

impl TaskDeclaration {
    /// Same declared content, ignoring when it was recorded.
    pub fn same_content(&self, other: &Self) -> bool {
        self.v == other.v
            && self.source == other.source
            && self.context == other.context
            && self.rejected == other.rejected
    }
}

/// Unvalidated input fields, from the environment or the CLI.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeclarationInput {
    pub task_id: Option<String>,
    pub run_id: Option<String>,
    pub attempt: Option<String>,
    pub retry_of: Option<String>,
    pub handoff_from: Option<String>,
    pub worker_of: Option<String>,
    pub parent_run: Option<String>,
    pub repository: Option<String>,
    pub issue: Option<String>,
    pub pr: Option<String>,
    pub harness: Option<String>,
    pub agent_version: Option<String>,
    pub model: Option<String>,
    pub host_alias: Option<String>,
}

impl DeclarationInput {
    /// Read the `AGENT_WITNESS_*` variables through `lookup`. Empty values
    /// count as unset. Returns `None` when no variable is set, so sessions
    /// started without the opt-in record nothing.
    pub fn from_env(lookup: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let get = |name: &str| lookup(name).filter(|value| !value.is_empty());
        let input = Self {
            task_id: get(env::TASK_ID),
            run_id: get(env::RUN_ID),
            attempt: get(env::ATTEMPT),
            retry_of: get(env::RETRY_OF),
            handoff_from: get(env::HANDOFF_FROM),
            worker_of: get(env::WORKER_OF),
            parent_run: get(env::PARENT_RUN),
            repository: get(env::REPOSITORY),
            issue: get(env::ISSUE),
            pr: get(env::PR),
            harness: get(env::HARNESS),
            agent_version: get(env::AGENT_VERSION),
            model: get(env::MODEL),
            host_alias: get(env::HOST_ALIAS),
        };
        (input != Self::default()).then_some(input)
    }

    /// Validate into a declaration. Invalid fields are dropped and named in
    /// `rejected`; without a valid `task_id` nothing is bound (`context` is
    /// `None`) and `task_id` is reported as missing or invalid.
    pub fn validate(&self, source: DeclarationSource, ts: i64) -> TaskDeclaration {
        let mut rejected = Vec::new();
        let mut id = |field: &str, value: &Option<String>| {
            value
                .as_deref()
                .and_then(|v| keep(field, check_id(v), v, &mut rejected))
        };
        let task_id = id("task_id", &self.task_id);
        let run_id = id("run_id", &self.run_id);
        let host_alias = id("host_alias", &self.host_alias);
        let mut links = Vec::new();
        for (kind, field, value) in [
            (LinkKind::RetryOf, "links.retry_of", &self.retry_of),
            (
                LinkKind::HandoffFrom,
                "links.handoff_from",
                &self.handoff_from,
            ),
            (LinkKind::WorkerOf, "links.worker_of", &self.worker_of),
            (LinkKind::ChildOf, "links.child_of", &self.parent_run),
        ] {
            if let Some(run_id) = id(field, value) {
                links.push(TaskLink { kind, run_id });
            }
        }
        links.sort();
        links.dedup();
        let attempt = self
            .attempt
            .as_deref()
            .and_then(|value| match check_attempt(value) {
                Ok(n) => Some(n),
                Err(reason) => {
                    rejected.push(Rejected {
                        field: "attempt".to_string(),
                        reason,
                    });
                    None
                }
            });
        let mut label = |field: &str, value: &Option<String>| {
            value
                .as_deref()
                .and_then(|v| keep(field, check_label(v), v, &mut rejected))
        };
        let repository = label("repository", &self.repository);
        let issue = label("issue", &self.issue);
        let pr = label("pr", &self.pr);
        let harness = label("harness", &self.harness);
        let agent_version = label("agent_version", &self.agent_version);
        let model = label("model", &self.model);

        let context = match task_id {
            Some(task_id) => Some(TaskContext {
                task_id,
                run_id,
                attempt,
                links,
                repository,
                issue,
                pr,
                harness,
                agent_version,
                model,
                host_alias,
            }),
            None => {
                if self.task_id.is_none() {
                    rejected.push(Rejected {
                        field: "task_id".to_string(),
                        reason: RejectReason::MissingTaskId,
                    });
                }
                None
            }
        };
        rejected.sort();
        TaskDeclaration {
            v: TASK_CONTEXT_VERSION,
            source,
            ts,
            context,
            rejected,
        }
    }
}

fn keep(
    field: &str,
    check: Result<(), RejectReason>,
    value: &str,
    rejected: &mut Vec<Rejected>,
) -> Option<String> {
    match check {
        Ok(()) => Some(value.to_string()),
        Err(reason) => {
            rejected.push(Rejected {
                field: field.to_string(),
                reason,
            });
            None
        }
    }
}

/// Identifier rule: `[A-Za-z0-9][A-Za-z0-9._:-]*`, at most [`MAX_ID_LEN`].
/// No `/`, so an identifier can never carry a path.
pub fn check_id(value: &str) -> Result<(), RejectReason> {
    check_charset(value, MAX_ID_LEN, |c| matches!(c, '.' | '_' | ':' | '-'))?;
    if value.contains("..") {
        return Err(RejectReason::UrlOrTraversal);
    }
    Ok(())
}

/// Label rule: `[A-Za-z0-9][A-Za-z0-9._:/#@+-]*`, at most [`MAX_LABEL_LEN`],
/// with no `//` (so no `scheme://` URL), no `..` (relative traversal) and no
/// `@` before the first `/` or before the first `:` (embedded userinfo such
/// as `user:token@host/o/r`, or the scp form `git@host:o/r.git`). An absolute
/// path or a home-relative path fails the first-character rule.
///
/// A relative-looking label such as `a/b/c` is accepted, because repository
/// labels like `owner/repo` need `/`. This is a shape check, not a secret
/// scanner: a secret that fits the rule is stored.
pub fn check_label(value: &str) -> Result<(), RejectReason> {
    check_charset(value, MAX_LABEL_LEN, |c| {
        matches!(c, '.' | '_' | ':' | '-' | '/' | '#' | '@' | '+')
    })?;
    if value.contains("//") || value.contains("..") || has_userinfo(value) {
        return Err(RejectReason::UrlOrTraversal);
    }
    Ok(())
}

/// An `@` before the first `/` or before the first `:`: the userinfo of a URL
/// without its scheme, or an scp-style `user@host:path`. A version label such
/// as `harness@0.3.0` has neither separator and passes.
fn has_userinfo(value: &str) -> bool {
    let Some(at) = value.find('@') else {
        return false;
    };
    ['/', ':']
        .iter()
        .any(|sep| value.find(*sep).is_some_and(|first| at < first))
}

fn check_charset(
    value: &str,
    max: usize,
    extra: impl Fn(char) -> bool,
) -> Result<(), RejectReason> {
    if value.len() > max {
        return Err(RejectReason::TooLong);
    }
    let mut chars = value.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphanumeric() => {}
        _ => return Err(RejectReason::InvalidStart),
    }
    if chars.all(|c| c.is_ascii_alphanumeric() || extra(c)) {
        Ok(())
    } else {
        Err(RejectReason::InvalidCharacters)
    }
}

/// `attempt` rule: a decimal integer in `1..=MAX_ATTEMPT`, no sign, no
/// leading zero.
pub fn check_attempt(value: &str) -> Result<u32, RejectReason> {
    if value.starts_with('0') || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(RejectReason::NotAPositiveInteger);
    }
    match value.parse::<u32>() {
        Ok(n) if (1..=MAX_ATTEMPT).contains(&n) => Ok(n),
        _ => Err(RejectReason::NotAPositiveInteger),
    }
}

/// How a session's declarations resolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextStatus {
    /// No declaration was recorded.
    None,
    /// The sidecar has lines, but none could be read (unparseable or of an
    /// unsupported contract version). Membership is unknown, not absent.
    Unreadable,
    /// Declarations exist, but none bound a task (all lacked a valid task id).
    Rejected,
    /// One consistent declared context.
    Declared,
    /// Active declarations disagree on at least one field; every value is kept.
    Conflicting,
}

/// One value of a conflicting field and the sources that declared it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConflictValue {
    pub value: String,
    pub sources: Vec<DeclarationSource>,
}

/// A field on which active declarations disagree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Conflict {
    pub field: &'static str,
    pub values: Vec<ConflictValue>,
}

/// A rejected field with the source that supplied it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct SourcedRejection {
    pub field: String,
    pub reason: RejectReason,
    pub source: DeclarationSource,
}

/// A declared link with the sources that declared it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourcedLink {
    pub kind: LinkKind,
    pub run_id: String,
    pub sources: Vec<DeclarationSource>,
}

/// Where a session belongs according to its active declarations, with the
/// attempts and links declared together with that `(task, run)` pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Membership {
    pub task_id: String,
    pub run_id: Option<String>,
    /// Attempts declared alongside this pair, sorted and de-duplicated. More
    /// than one only when active declarations disagree (the session is then
    /// `conflicting`).
    pub attempts: Vec<u32>,
    pub links: Vec<SourcedLink>,
}

/// The resolved declared context of one session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedContext {
    pub status: ContextStatus,
    /// Scalar fields every active declaration agrees on. Conflicting fields
    /// are absent here and listed in `conflicts` instead; never guessed.
    pub fields: BTreeMap<&'static str, serde_json::Value>,
    /// Union of declared links.
    pub links: Vec<SourcedLink>,
    /// Sources of the active declarations.
    pub sources: Vec<DeclarationSource>,
    pub conflicts: Vec<Conflict>,
    pub rejected: Vec<SourcedRejection>,
    /// Earlier `bind` declarations replaced by a later one.
    pub superseded_bindings: usize,
    /// `(task, run)` pairs claimed by active declarations, sorted, each with
    /// the links declared alongside it.
    #[serde(skip)]
    pub memberships: Vec<Membership>,
}

/// Resolve a session's declarations (file order), for a sidecar whose every
/// line was read. See [`resolve_with_unparsed`].
pub fn resolve(declarations: &[TaskDeclaration]) -> ResolvedContext {
    resolve_with_unparsed(declarations, 0)
}

/// Resolve a session's declarations (file order). `unparsed_lines` counts the
/// sidecar lines that could not be read or are of an unsupported version: when
/// nothing parsed but such lines exist, the status is `unreadable`, never
/// `none`.
///
/// Active declarations: every distinct `env` declaration plus the latest
/// `bind` declaration (a later bind replaces an earlier one; the count of
/// distinct replaced binds is reported). Fields on which active declarations
/// disagree are `conflicting` and keep every value with its sources. Nothing
/// is merged across sessions.
pub fn resolve_with_unparsed(
    declarations: &[TaskDeclaration],
    unparsed_lines: usize,
) -> ResolvedContext {
    // Consecutive identical binds (e.g. a line duplicated by concurrent
    // appends) count once.
    let mut binds = 0usize;
    let mut previous_bind: Option<&TaskDeclaration> = None;
    for d in declarations
        .iter()
        .filter(|d| d.source == DeclarationSource::Bind)
    {
        if !previous_bind.is_some_and(|p| p.same_content(d)) {
            binds += 1;
        }
        previous_bind = Some(d);
    }
    let latest_bind = declarations
        .iter()
        .rev()
        .find(|d| d.source == DeclarationSource::Bind);
    let mut active: Vec<&TaskDeclaration> = Vec::new();
    for declaration in declarations
        .iter()
        .filter(|d| d.source == DeclarationSource::Env)
        .chain(latest_bind)
    {
        if !active.iter().any(|seen| seen.same_content(declaration)) {
            active.push(declaration);
        }
    }

    let mut rejected: Vec<SourcedRejection> = active
        .iter()
        .flat_map(|d| {
            d.rejected.iter().map(|r| SourcedRejection {
                field: r.field.clone(),
                reason: r.reason,
                source: d.source,
            })
        })
        .collect();
    rejected.sort();
    rejected.dedup();

    let contexts: Vec<(DeclarationSource, &TaskContext)> = active
        .iter()
        .filter_map(|d| d.context.as_ref().map(|c| (d.source, c)))
        .collect();
    let mut sources: Vec<DeclarationSource> = contexts.iter().map(|(s, _)| *s).collect();
    sources.sort();
    sources.dedup();

    let mut fields = BTreeMap::new();
    let mut conflicts = Vec::new();
    for (name, get) in SCALAR_FIELDS {
        let mut values: BTreeMap<String, (serde_json::Value, Vec<DeclarationSource>)> =
            BTreeMap::new();
        for (source, context) in &contexts {
            if let Some(value) = get(context) {
                let entry = values
                    .entry(value.to_string())
                    .or_insert_with(|| (value, Vec::new()));
                if !entry.1.contains(source) {
                    entry.1.push(*source);
                    entry.1.sort();
                }
            }
        }
        match values.len() {
            0 => {}
            1 => {
                if let Some((value, _)) = values.into_values().next() {
                    fields.insert(*name, value);
                }
            }
            _ => conflicts.push(Conflict {
                field: name,
                values: values
                    .into_values()
                    .map(|(value, sources)| ConflictValue {
                        value: match value {
                            serde_json::Value::String(s) => s,
                            other => other.to_string(),
                        },
                        sources,
                    })
                    .collect(),
            }),
        }
    }

    let links = sourced_links(&contexts);
    let mut by_pair: BTreeMap<(String, Option<String>), Vec<SourcedContext>> = BTreeMap::new();
    for (source, c) in &contexts {
        by_pair
            .entry((c.task_id.clone(), c.run_id.clone()))
            .or_default()
            .push((*source, c));
    }
    let memberships: Vec<Membership> = by_pair
        .into_iter()
        .map(|((task_id, run_id), contexts)| {
            let mut attempts: Vec<u32> = contexts.iter().filter_map(|(_, c)| c.attempt).collect();
            attempts.sort_unstable();
            attempts.dedup();
            Membership {
                task_id,
                run_id,
                attempts,
                links: sourced_links(&contexts),
            }
        })
        .collect();

    let status = if declarations.is_empty() {
        if unparsed_lines > 0 {
            ContextStatus::Unreadable
        } else {
            ContextStatus::None
        }
    } else if contexts.is_empty() {
        ContextStatus::Rejected
    } else if conflicts.is_empty() {
        ContextStatus::Declared
    } else {
        ContextStatus::Conflicting
    };
    ResolvedContext {
        status,
        fields,
        links,
        sources,
        conflicts,
        rejected,
        superseded_bindings: binds.saturating_sub(1),
        memberships,
    }
}

/// Union of the contexts' links, each with the sources that declared it.
fn sourced_links(contexts: &[(DeclarationSource, &TaskContext)]) -> Vec<SourcedLink> {
    let mut all: Vec<(TaskLink, DeclarationSource)> = contexts
        .iter()
        .flat_map(|(source, c)| c.links.iter().map(move |l| (l.clone(), *source)))
        .collect();
    all.sort();
    let mut links: Vec<SourcedLink> = Vec::new();
    for (link, source) in all {
        match links
            .iter_mut()
            .find(|l| l.kind == link.kind && l.run_id == link.run_id)
        {
            Some(existing) => {
                if !existing.sources.contains(&source) {
                    existing.sources.push(source);
                }
            }
            None => links.push(SourcedLink {
                kind: link.kind,
                run_id: link.run_id,
                sources: vec![source],
            }),
        }
    }
    links
}

type FieldGetter = fn(&TaskContext) -> Option<serde_json::Value>;
/// A declared context with the source that declared it.
type SourcedContext<'a> = (DeclarationSource, &'a TaskContext);

/// Scalar contract fields compared for conflicts, in output order.
const SCALAR_FIELDS: &[(&str, FieldGetter)] = &[
    ("task_id", |c| Some(c.task_id.clone().into())),
    ("run_id", |c| c.run_id.clone().map(Into::into)),
    ("attempt", |c| c.attempt.map(Into::into)),
    ("repository", |c| c.repository.clone().map(Into::into)),
    ("issue", |c| c.issue.clone().map(Into::into)),
    ("pr", |c| c.pr.clone().map(Into::into)),
    ("harness", |c| c.harness.clone().map(Into::into)),
    ("agent_version", |c| c.agent_version.clone().map(Into::into)),
    ("model", |c| c.model.clone().map(Into::into)),
    ("host_alias", |c| c.host_alias.clone().map(Into::into)),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: BTreeMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn declare(source: DeclarationSource, pairs: &[(&str, &str)]) -> TaskDeclaration {
        DeclarationInput::from_env(env_of(pairs))
            .unwrap()
            .validate(source, 1)
    }

    #[test]
    fn no_variables_means_no_declaration() {
        assert_eq!(DeclarationInput::from_env(env_of(&[])), None);
        assert_eq!(
            DeclarationInput::from_env(env_of(&[(env::TASK_ID, "")])),
            None
        );
    }

    #[test]
    fn valid_environment_declares_every_field_with_typed_links() {
        let d = declare(
            DeclarationSource::Env,
            &[
                (env::TASK_ID, "task-0001"),
                (env::RUN_ID, "run-a2"),
                (env::ATTEMPT, "2"),
                (env::RETRY_OF, "run-a1"),
                (env::PARENT_RUN, "run-plan"),
                (env::REPOSITORY, "example/project"),
                (env::ISSUE, "example/project#99"),
                (env::HARNESS, "harness@0.3.0+build.1"),
                (env::HOST_ALIAS, "laptop"),
            ],
        );
        assert!(d.rejected.is_empty(), "{:?}", d.rejected);
        let c = d.context.unwrap();
        assert_eq!(c.task_id, "task-0001");
        assert_eq!(c.attempt, Some(2));
        assert_eq!(
            c.links,
            vec![
                TaskLink {
                    kind: LinkKind::RetryOf,
                    run_id: "run-a1".into()
                },
                TaskLink {
                    kind: LinkKind::ChildOf,
                    run_id: "run-plan".into()
                },
            ]
        );
    }

    #[test]
    fn paths_urls_and_bad_ids_are_rejected_by_name_without_their_values() {
        let d = declare(
            DeclarationSource::Env,
            &[
                (env::TASK_ID, "task-1"),
                (env::RUN_ID, "/home/user/secret-run"),
                (env::REPOSITORY, "https://token@example.com/repo"),
                (env::ISSUE, "../etc/passwd"),
                (env::PR, "~/pr"),
                (env::ATTEMPT, "0"),
                (env::HOST_ALIAS, "has space"),
                (env::MODEL, &"m".repeat(MAX_LABEL_LEN + 1)),
            ],
        );
        let c = d.context.as_ref().unwrap();
        assert_eq!(c.run_id, None);
        assert_eq!(c.repository, None);
        let line = serde_json::to_string(&d).unwrap();
        for leaked in ["home/user", "token@", "passwd", "has space"] {
            assert!(!line.contains(leaked), "{line}");
        }
        let reasons: Vec<(&str, RejectReason)> = d
            .rejected
            .iter()
            .map(|r| (r.field.as_str(), r.reason))
            .collect();
        assert_eq!(
            reasons,
            vec![
                ("attempt", RejectReason::NotAPositiveInteger),
                ("host_alias", RejectReason::InvalidCharacters),
                ("issue", RejectReason::InvalidStart),
                ("model", RejectReason::TooLong),
                ("pr", RejectReason::InvalidStart),
                ("repository", RejectReason::UrlOrTraversal),
                ("run_id", RejectReason::InvalidStart),
            ]
        );
    }

    #[test]
    fn declaration_without_task_id_binds_nothing_and_says_so() {
        let d = declare(DeclarationSource::Env, &[(env::RUN_ID, "run-1")]);
        assert_eq!(d.context, None);
        assert_eq!(d.rejected[0].reason, RejectReason::MissingTaskId);
        let resolved = resolve(&[d]);
        assert_eq!(resolved.status, ContextStatus::Rejected);
        assert!(resolved.memberships.is_empty());
    }

    #[test]
    fn attempt_accepts_only_bounded_positive_integers() {
        assert_eq!(check_attempt("1"), Ok(1));
        assert_eq!(check_attempt("10000"), Ok(MAX_ATTEMPT));
        for bad in ["0", "01", "-1", "+1", "1.5", "10001", "x"] {
            assert!(check_attempt(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn missing_context_resolves_to_none() {
        let resolved = resolve(&[]);
        assert_eq!(resolved.status, ContextStatus::None);
        assert!(resolved.fields.is_empty());
    }

    #[test]
    fn env_and_bind_disagreement_is_conflicting_and_keeps_both_values() {
        let env = declare(
            DeclarationSource::Env,
            &[(env::TASK_ID, "task-2"), (env::RUN_ID, "run-c1")],
        );
        let bind = declare(
            DeclarationSource::Bind,
            &[
                (env::TASK_ID, "task-2"),
                (env::RUN_ID, "run-c2"),
                (env::PR, "example/project#7"),
            ],
        );
        let resolved = resolve(&[env, bind]);
        assert_eq!(resolved.status, ContextStatus::Conflicting);
        assert_eq!(resolved.fields["task_id"], "task-2");
        assert_eq!(resolved.fields["pr"], "example/project#7");
        assert!(!resolved.fields.contains_key("run_id"));
        assert_eq!(resolved.conflicts.len(), 1);
        assert_eq!(resolved.conflicts[0].field, "run_id");
        assert_eq!(resolved.conflicts[0].values.len(), 2);
        assert_eq!(resolved.memberships.len(), 2);
    }

    #[test]
    fn later_bind_supersedes_earlier_bind_and_repeats_are_not_conflicts() {
        let first = declare(DeclarationSource::Bind, &[(env::TASK_ID, "task-wrong")]);
        let second = declare(DeclarationSource::Bind, &[(env::TASK_ID, "task-right")]);
        let env_a = declare(DeclarationSource::Env, &[(env::TASK_ID, "task-right")]);
        let env_b = env_a.clone();
        let resolved = resolve(&[first, env_a, second, env_b]);
        assert_eq!(resolved.status, ContextStatus::Declared);
        assert_eq!(resolved.superseded_bindings, 1);
        assert_eq!(
            resolved.sources,
            vec![DeclarationSource::Env, DeclarationSource::Bind]
        );
        assert_eq!(resolved.fields["task_id"], "task-right");
    }

    #[test]
    fn userinfo_and_scp_labels_are_rejected_but_relative_and_version_labels_pass() {
        for bad in [
            "git@github.com:o/r.git",
            "user:ghp_tok@host.example/o/r",
            "https://host.example/o/r",
            "host.example://o",
        ] {
            assert_eq!(check_label(bad), Err(RejectReason::UrlOrTraversal), "{bad}");
        }
        // Documented limit: a relative-looking label is accepted because
        // `owner/repo` needs `/`; this is a shape check, not a secret scanner.
        for good in [
            "home/rio/secret/project",
            "owner/repo#99",
            "owner/repo@v1",
            "my-harness@0.3.0+build.1",
            "claude-code@2.1.198",
        ] {
            assert_eq!(check_label(good), Ok(()), "{good}");
        }
    }

    #[test]
    fn attempts_stay_with_the_run_they_were_declared_for() {
        let env = declare(
            DeclarationSource::Env,
            &[
                (env::TASK_ID, "t"),
                (env::RUN_ID, "r1"),
                (env::ATTEMPT, "1"),
            ],
        );
        let bind = declare(
            DeclarationSource::Bind,
            &[(env::TASK_ID, "t"), (env::RUN_ID, "r2")],
        );
        let resolved = resolve(&[env, bind]);
        assert_eq!(resolved.status, ContextStatus::Conflicting);
        let attempts: Vec<(Option<&str>, &[u32])> = resolved
            .memberships
            .iter()
            .map(|m| (m.run_id.as_deref(), m.attempts.as_slice()))
            .collect();
        assert_eq!(
            attempts,
            vec![(Some("r1"), &[1][..]), (Some("r2"), &[][..])]
        );
    }

    #[test]
    fn a_sidecar_with_only_unparsed_lines_is_unreadable_not_none() {
        assert_eq!(
            resolve_with_unparsed(&[], 2).status,
            ContextStatus::Unreadable
        );
        assert_eq!(resolve_with_unparsed(&[], 0).status, ContextStatus::None);
        let parsed = declare(DeclarationSource::Env, &[(env::TASK_ID, "t")]);
        assert_eq!(
            resolve_with_unparsed(&[parsed], 1).status,
            ContextStatus::Declared
        );
    }

    #[test]
    fn duplicated_bind_lines_do_not_count_as_superseded() {
        let bind = declare(DeclarationSource::Bind, &[(env::TASK_ID, "t")]);
        let resolved = resolve(&[bind.clone(), bind]);
        assert_eq!(resolved.status, ContextStatus::Declared);
        assert_eq!(resolved.superseded_bindings, 0);
    }

    #[test]
    fn declaration_round_trips_and_omits_absent_fields() {
        let d = declare(DeclarationSource::Env, &[(env::TASK_ID, "t")]);
        let line = serde_json::to_string(&d).unwrap();
        assert_eq!(
            line,
            r#"{"v":1,"source":"env","ts":1,"context":{"task_id":"t"}}"#
        );
        assert_eq!(serde_json::from_str::<TaskDeclaration>(&line).unwrap(), d);
    }
}
