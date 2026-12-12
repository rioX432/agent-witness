//! `agent-witness` CLI entry point.
//!
//! v0.1 subcommands landed here: `init` (hooks registration), `emit` (hooks
//! bridge), and `watch` (socket server). Other commands (ls/show/report/TUI)
//! arrive in later issues.

use std::sync::Arc;

use agent_witness::init::{self, InitOutcome, InitReport};
use agent_witness::report::{self, JsonExporter, MarkdownExporter, SessionExporter};
use agent_witness::skill::{self, SkillOutcome, SkillReport};
use agent_witness::statusline::{self, StatuslineOutcome, StatuslineReport};
use agent_witness::{
    capture, citations, digest, digest_task, doctor, emit, evidence, export, inventory, ls, otlp,
    paths, pick, prune, repo, summary, tasks, top, transcript, tui, watch,
};
use agent_witness_core::{
    collect_summaries, resolve, AgentIdentity, AgentName, CaptureProfile, Clock, SessionStore,
    SystemClock, DEFAULT_LIVE_WINDOW_MS,
};
use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use tokio::io::AsyncReadExt;

/// Milliseconds per second, for converting the `--window` flag (seconds) to the
/// milliseconds the liveness rule works in.
const MS_PER_SEC: i64 = 1_000;
/// Default liveness recency window in seconds, mirrored from the core default so
/// the CLI help shows a concrete number.
const DEFAULT_WINDOW_SECS: u64 = (DEFAULT_LIVE_WINDOW_MS / MS_PER_SEC) as u64;

/// Session recorder and audit log for AI coding agents.
#[derive(Debug, Parser)]
#[command(name = "agent-witness", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Register Claude Code hooks and the /witness skill, or Codex hooks with
    /// --codex. Use --remove to uninstall. Configuration edits are idempotent,
    /// merge-preserving, and backed up before any change.
    Init(InitArgs),
    /// Agent hooks command: read one hook payload on stdin and record it
    /// (forwards to the `watch` daemon, or writes to the store if none is up).
    Emit(EmitArgs),
    /// Run the unix socket server: receive hook payloads, normalize, and store.
    Watch(TranscriptArgs),
    /// List recorded sessions (state, start time, event/tool counts, duration).
    Ls(LsArgs),
    /// Open the interactive timeline viewer for a recorded session.
    Show(ShowArgs),
    /// Print a shareable markdown (or --json) audit report for a session.
    Report(ReportArgs),
    /// Resident htop-like view of the sessions running right now; Enter drills
    /// into one's timeline, q quits.
    Top(TopArgs),
    /// Report configured vs actually-used MCP servers and skills, plus the diff
    /// — an attack-surface / capability accounting (configured now vs observed
    /// used over a window). Reads config files ephemerally; nothing is recorded.
    Inventory(InventoryArgs),
    /// Cross-session delegation ledger: aggregate every recorded session in a
    /// time window, grouped by project, into a factual summary (sessions,
    /// prompts, tool calls, files, commands, flags, tokens). Facts only.
    Digest(DigestArgs),
    /// Check that every evidence citation (`aw:v1:<session>[#<ref>|@<from>/<to>]`)
    /// in a markdown file resolves in the local store. Read-only; existence
    /// only, never whether the cited sentence is true. Exit 0: all resolve;
    /// 1: at least one does not; 2: the check could not run.
    CheckCitations(CheckCitationsArgs),
    /// Read-only capture-health check: hook configuration per agent, ingest
    /// mode, last observed events, input errors and per-event coverage
    /// (not_configured / not_observed / observed / unsupported / unknown),
    /// with remediation. Writes nothing.
    Doctor(DoctorArgs),
    /// Claude Code statusLine command: read the statusline JSON on stdin and
    /// print a one-line recording segment for the current session (install it
    /// with `init --statusline`).
    Statusline(StatuslineArgs),
    /// Show or set the capture profile: `full` (default; payloads stored as
    /// received) or `minimal` (allowlisted metadata only, content omitted with
    /// explicit markers). `AGENT_WITNESS_CAPTURE` overrides the setting.
    Capture(CaptureArgs),
    /// Show store disk usage and delete old sessions deliberately. Dry run
    /// unless --yes; sessions inferred active are never deleted; there is no
    /// automatic purge.
    Prune(PruneArgs),
    /// Print one session as JSON for sharing. Content-minimized by default
    /// (metadata allowlist); --full opts in to everything recorded. Writes to
    /// stdout only; nothing is uploaded. `--format otlp-json` prints an
    /// OpenTelemetry traces document (one OTLP/JSON line) instead.
    Export(ExportArgs),
    /// Declared task/run lineage across sessions (read-only view), and
    /// `tasks bind` to declare a session's task context explicitly. Context
    /// comes from AGENT_WITNESS_* variables seen by `emit` or from `bind`;
    /// sessions are never linked by time proximity.
    Tasks(TasksArgs),
    /// Experimental: build a read-only, revision-bound evidence bundle for a
    /// task (`task:<id>`) or session: declared criteria and checks, observed
    /// runs, external attestations, claims, artifacts and a hash chain.
    /// Statuses (matching / stale_revision / mismatch / missing / unknown)
    /// describe evidence for a revision, never correctness. Nothing is run,
    /// written or uploaded. Subcommands: attest, revision, verify.
    Evidence(Box<EvidenceArgs>),
}

/// Arguments for `agent-witness evidence`.
#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
struct EvidenceArgs {
    #[command(subcommand)]
    command: Option<EvidenceCommand>,
    /// `task:<task-id>` for a declared task, or a session selector (id prefix,
    /// `@last`, ...). Omit for the latest session for this directory.
    target: Option<String>,
    /// Criteria file (agent-witness.criteria.v0): declared acceptance criteria,
    /// checks with optional exact commands, and artifact paths.
    #[arg(long, value_name = "FILE")]
    criteria: Option<std::path::PathBuf>,
    /// Attestation file (agent-witness.attestation.v0 JSON lines) from a
    /// verifier, CI, harness or person. Repeatable. Read as data; nothing in
    /// it is executed. Its source identity is declared, not authenticated.
    #[arg(long = "attestations", value_name = "FILE")]
    attestations: Vec<std::path::PathBuf>,
    /// Repository directory whose working tree the bundle describes. Git runs
    /// only here, with this repository's own configuration (as when you run
    /// git there). Without it git is not run and the revision is unavailable
    /// (`repo_not_specified`); a recorded cwd is never used.
    #[arg(long, value_name = "DIR")]
    repo: Option<std::path::PathBuf>,
    /// Artifact path relative to the repository, hashed (never included).
    /// Repeatable.
    #[arg(long = "artifact", value_name = "PATH")]
    artifacts: Vec<String>,
    /// Emit the bundle as JSON instead of Markdown (same data).
    #[arg(long)]
    json: bool,
    /// Include each session's final message text (omitted by default).
    #[arg(long)]
    full: bool,
}

#[derive(Debug, Subcommand)]
enum EvidenceCommand {
    /// Print one validated attestation line (agent-witness.attestation.v0) to
    /// stdout, for a verifier or CI to append to an attestation file.
    Attest(Box<AttestArgs>),
    /// Print the working-tree fingerprint (aw-worktree-v0) a bundle would
    /// record, so a verifier can attest the same revision.
    Revision(RevisionArgs),
    /// Offline consistency check of a bundle: hash chain, reference statuses
    /// (via check-citations), events prefixes, claim and artifact digests.
    /// Exit 0: consistent; 1: inconsistent; 2: could not run.
    Verify(VerifyArgs),
}

/// Arguments for `agent-witness evidence attest`.
#[derive(Debug, Args)]
struct AttestArgs {
    /// Check id the result is for.
    #[arg(long = "check")]
    check_id: String,
    /// Typed result as the verifier determined it.
    #[arg(long, value_enum)]
    result: AttestResultArg,
    /// Who produced the result (declared, not authenticated).
    #[arg(long, value_enum)]
    source_kind: AttestSourceArg,
    /// Label naming the source, e.g. `github-actions/run-123` (no URL or path).
    #[arg(long)]
    source_id: String,
    /// Commit the check ran on.
    #[arg(long, conflicts_with = "repo")]
    git_commit: Option<String>,
    /// Tree the check ran on.
    #[arg(long, conflicts_with = "repo")]
    git_tree: Option<String>,
    /// aw-worktree-v0 digest of the working tree the check ran on.
    #[arg(long, conflicts_with = "repo")]
    worktree_digest: Option<String>,
    /// Read the revision from this working tree now (worktree digest, plus
    /// commit and tree when clean).
    #[arg(long, value_name = "DIR")]
    repo: Option<std::path::PathBuf>,
    /// RFC 3339 time of the result (default: now).
    #[arg(long)]
    ts: Option<String>,
    /// `aw:v1:` evidence reference the result relates to. Repeatable.
    #[arg(long = "ref", value_name = "AW_REF")]
    refs: Vec<String>,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum AttestResultArg {
    Passed,
    Failed,
    Error,
    Skipped,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum AttestSourceArg {
    Ci,
    Verifier,
    Harness,
    Human,
}

/// Arguments for `agent-witness evidence revision`.
#[derive(Debug, Args)]
struct RevisionArgs {
    /// Repository directory (required; use `--repo .` for this one). Git runs
    /// only here, with this repository's own configuration.
    #[arg(long, value_name = "DIR")]
    repo: std::path::PathBuf,
    /// Emit JSON instead of text.
    #[arg(long)]
    json: bool,
}

/// Arguments for `agent-witness evidence verify`.
#[derive(Debug, Args)]
struct VerifyArgs {
    /// Bundle JSON produced by `agent-witness evidence --json`.
    bundle: std::path::PathBuf,
    /// Repository root to re-hash declared artifacts against.
    #[arg(long, value_name = "DIR")]
    root: Option<std::path::PathBuf>,
    /// Chain head published elsewhere (e.g. in a PR) to compare with.
    #[arg(long, value_name = "DIGEST")]
    expect_head: Option<String>,
    /// Emit JSON instead of text.
    #[arg(long)]
    json: bool,
}

/// Arguments for `agent-witness tasks`.
#[derive(Debug, Args)]
struct TasksArgs {
    #[command(subcommand)]
    command: Option<TasksCommand>,
    /// Emit machine-readable JSON instead of text (same data).
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Debug, Subcommand)]
enum TasksCommand {
    /// Show one task: runs, attempts, declared links, member sessions with
    /// stable `aw:v1:` references, observed workers and inferred grouping.
    Show {
        /// Task id exactly as declared.
        task_id: String,
    },
    /// Declare a recorded session's task context (appends to the session's
    /// task-context.jsonl; a later bind replaces an earlier one, and a
    /// disagreement with the environment-declared context is reported as
    /// conflicting). Refuses invalid values; records nothing else.
    Bind(Box<BindArgs>),
}

/// Arguments for `agent-witness tasks bind`.
#[derive(Debug, Args)]
struct BindArgs {
    /// Full session id (no prefix or selector).
    session_id: String,
    /// Opaque task id ([A-Za-z0-9._:-], max 128).
    #[arg(long = "task")]
    task_id: String,
    /// Opaque run id.
    #[arg(long = "run")]
    run_id: Option<String>,
    /// Attempt number (1..=10000).
    #[arg(long)]
    attempt: Option<String>,
    /// Run id this run retries.
    #[arg(long)]
    retry_of: Option<String>,
    /// Run id this run took over from.
    #[arg(long)]
    handoff_from: Option<String>,
    /// Run id this run is a worker of.
    #[arg(long)]
    worker_of: Option<String>,
    /// Run id of a parent run (relation unspecified).
    #[arg(long)]
    parent_run: Option<String>,
    /// Opaque repository identity such as owner/repo (no absolute path, URL or userinfo).
    #[arg(long)]
    repository: Option<String>,
    /// Opaque issue reference such as owner/repo#99.
    #[arg(long)]
    issue: Option<String>,
    /// Opaque pull request reference.
    #[arg(long)]
    pr: Option<String>,
    /// Harness label and version.
    #[arg(long)]
    harness: Option<String>,
    /// Agent label and version as you declare it.
    #[arg(long)]
    agent_version: Option<String>,
    /// Model label as you declare it.
    #[arg(long)]
    model: Option<String>,
    /// Short host alias of your choosing.
    #[arg(long)]
    host_alias: Option<String>,
}

impl From<&BindArgs> for agent_witness_core::task::DeclarationInput {
    fn from(a: &BindArgs) -> Self {
        Self {
            task_id: Some(a.task_id.clone()),
            run_id: a.run_id.clone(),
            attempt: a.attempt.clone(),
            retry_of: a.retry_of.clone(),
            handoff_from: a.handoff_from.clone(),
            worker_of: a.worker_of.clone(),
            parent_run: a.parent_run.clone(),
            repository: a.repository.clone(),
            issue: a.issue.clone(),
            pr: a.pr.clone(),
            harness: a.harness.clone(),
            agent_version: a.agent_version.clone(),
            model: a.model.clone(),
            host_alias: a.host_alias.clone(),
        }
    }
}

/// Arguments for `agent-witness capture`.
#[derive(Debug, Args)]
struct CaptureArgs {
    /// Profile to store in ~/.agent-witness/config.json. Omit to show the
    /// effective profile and where it comes from.
    #[arg(value_enum)]
    profile: Option<ProfileArg>,
    /// Emit the effective profile as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum ProfileArg {
    Full,
    Minimal,
}

impl From<ProfileArg> for CaptureProfile {
    fn from(value: ProfileArg) -> Self {
        match value {
            ProfileArg::Full => Self::Full,
            ProfileArg::Minimal => Self::Minimal,
        }
    }
}

/// Arguments for `agent-witness prune`.
#[derive(Debug, Args)]
struct PruneArgs {
    /// Select sessions whose last activity is older than this (e.g. `30d`,
    /// `12w`, `48h`). Omit to only show disk usage.
    #[arg(long, value_name = "AGE")]
    older_than: Option<String>,
    /// Actually delete the selection (and purge leftovers of an interrupted
    /// prune). Without it, nothing is deleted.
    #[arg(long)]
    yes: bool,
    /// Liveness recency window in seconds; sessions inferred active within it
    /// (or waiting) are never deleted.
    #[arg(long, default_value_t = DEFAULT_WINDOW_SECS)]
    window: u64,
    /// Emit the plan (and outcome) as JSON.
    #[arg(long)]
    json: bool,
}

/// Arguments for `agent-witness export`.
#[derive(Debug, Args)]
struct ExportArgs {
    /// Session selector (id prefix, `@last`, `@2`, `@project:<sub>`,
    /// `@live:<n>`). Omit for the latest session for this directory.
    session: Option<String>,
    /// Include everything recorded (full event payloads and raw source
    /// records). Can contain prompts, commands, file contents, tool output,
    /// final messages and secrets; inspect before sharing.
    #[arg(long)]
    full: bool,
    /// Output format: `json` (the agent-witness export document) or
    /// `otlp-json` (one OTLP/JSON `TracesData` line, OTLP file-exporter
    /// format: session, tool and recorded subagent spans; no model spans).
    #[arg(long, value_enum, default_value_t = ExportFormat::Json)]
    format: ExportFormat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum ExportFormat {
    Json,
    OtlpJson,
}

/// Arguments for `agent-witness check-citations`.
#[derive(Debug, Args)]
struct CheckCitationsArgs {
    /// Markdown (or any text) file whose citations to check.
    file: std::path::PathBuf,
    /// Emit machine-readable JSON instead of text (same data).
    #[arg(long)]
    json: bool,
}

/// Arguments for `agent-witness statusline`.
#[derive(Debug, Args)]
struct StatuslineArgs {
    /// Wrapped original statusLine command (versioned envelope), installed by
    /// `init --statusline` when a statusLine already existed. Not meant to be
    /// written by hand.
    #[arg(long = "wrap-v1", value_name = "PAYLOAD")]
    wrap_v1: Option<String>,
}

/// Arguments for `agent-witness doctor`.
#[derive(Debug, Args)]
struct DoctorArgs {
    /// Emit machine-readable JSON instead of text (same data).
    #[arg(long)]
    json: bool,
}

/// Arguments for `agent-witness ls`.
#[derive(Debug, Args)]
struct LsArgs {
    /// Emit session rows as JSON, including inferred state and its age.
    #[arg(long)]
    json: bool,
    /// Show inferred active sessions: recent running activity or unresolved waits.
    #[arg(long)]
    live: bool,
    /// Include sessions with no tool activity (hidden by default; a footer
    /// discloses how many were hidden).
    #[arg(long)]
    all: bool,
    /// Liveness recency window in seconds (a session idle longer than this is
    /// not "live").
    #[arg(long, default_value_t = DEFAULT_WINDOW_SECS)]
    window: u64,
}

/// Arguments for `agent-witness top`.
#[derive(Debug, Args)]
struct TopArgs {
    /// Liveness recency window in seconds (a session idle longer than this drops
    /// off the live view).
    #[arg(long, default_value_t = DEFAULT_WINDOW_SECS)]
    window: u64,
}

/// Arguments for `agent-witness inventory`.
#[derive(Debug, Args)]
struct InventoryArgs {
    /// Only count observed use at or after this relative time (e.g. `30d`,
    /// `7d`, `24h`). Filters the used side only — configured is always read
    /// as-of-now. Omit for all recorded history.
    #[arg(long, value_name = "WHEN")]
    since: Option<String>,
    /// Emit machine-readable JSON instead of markdown (same data).
    #[arg(long)]
    json: bool,
}

/// Arguments for `agent-witness digest`. The three window selectors are mutually
/// exclusive; omit all three to aggregate all recorded history.
#[derive(Debug, Args)]
struct DigestArgs {
    /// Only include sessions started in the current calendar day (UTC unless
    /// `--tz` or `--local` is given).
    #[arg(long)]
    today: bool,
    /// Only include sessions started in the last 7 calendar days including
    /// today (UTC unless `--tz` or `--local` is given).
    #[arg(long)]
    week: bool,
    /// Only include sessions started at or after this relative time (e.g. `30d`,
    /// `7d`, `24h`). Omit all window flags for all recorded history.
    #[arg(long, value_name = "WHEN")]
    since: Option<String>,
    /// Compute `--today` / `--week` calendar days in this IANA time zone (e.g.
    /// `Asia/Tokyo`) and state the bounds in it.
    #[arg(long, value_name = "IANA", conflicts_with = "local")]
    tz: Option<String>,
    /// Like `--tz`, using this machine's time zone.
    #[arg(long)]
    local: bool,
    /// Show every session of one task in time order: a declared task id
    /// (`tasks`), else a checkout path or checkout name (inferred grouping).
    #[arg(long, value_name = "NAME")]
    task: Option<String>,
    /// With `--task`, include each session's final message (omitted by default).
    #[arg(long, requires = "task")]
    with_final_messages: bool,
    /// Emit machine-readable JSON instead of markdown (same data).
    #[arg(long)]
    json: bool,
}

/// Arguments for `agent-witness report`.
#[derive(Debug, Args)]
struct ReportArgs {
    /// Session selector (id prefix, `@last`, `@2`, `@project:<sub>`,
    /// `@live:<n>`). Omit to report on the latest session for this directory.
    session: Option<String>,
    /// Emit machine-readable JSON instead of markdown (same data).
    #[arg(long)]
    json: bool,
}

/// Arguments for `agent-witness show`.
#[derive(Debug, Args)]
struct ShowArgs {
    /// Session selector (id prefix, `@last`, `@2`, `@project:<sub>`,
    /// `@live:<n>`). Omit to view the latest session for this directory.
    session: Option<String>,
    /// Start from an interactive session list and drill down into the one you
    /// pick (merges the `ls` → `show` two-step into one command).
    #[arg(long)]
    pick: bool,
    /// Start in live-tail mode: follow the session as new events are appended
    /// (same as pressing `f` in the viewer).
    #[arg(long)]
    follow: bool,
}

/// Arguments for `agent-witness init`.
#[derive(Debug, Args)]
struct InitArgs {
    /// Register Codex hooks in .codex/hooks.json.
    #[arg(long)]
    codex: bool,
    /// Edit project-local configuration instead of home configuration.
    #[arg(long)]
    project: bool,
    /// Remove agent-witness hook entries, the /witness skill, and the
    /// statusline (restoring a wrapped original) instead of adding them.
    #[arg(long)]
    remove: bool,
    /// Also install the recording statusline (opt-in). An existing statusLine
    /// command is wrapped, not replaced: it keeps rendering ahead of the
    /// witness segment and `init --remove` restores it exactly.
    #[arg(long)]
    #[arg(conflicts_with = "codex")]
    statusline: bool,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum Producer {
    ClaudeCode,
    Codex,
}

impl From<Producer> for AgentName {
    fn from(value: Producer) -> Self {
        match value {
            Producer::ClaudeCode => Self::ClaudeCode,
            Producer::Codex => Self::Codex,
        }
    }
}

#[derive(Debug, Args)]
struct EmitArgs {
    #[command(flatten)]
    transcript: TranscriptArgs,
    /// Configured hook producer; omission records unknown identity.
    #[arg(long, value_enum)]
    agent: Option<Producer>,
}

/// Flags shared by the recording commands controlling the transcript adapter.
#[derive(Debug, Args)]
struct TranscriptArgs {
    /// Disable the best-effort transcript adapter (default: enabled). When off,
    /// recording is hooks-only — the canonical source is unaffected.
    #[arg(long)]
    no_transcript: bool,
    /// Enable the opt-in Codex rollout adapter (default: off). For Codex
    /// sessions it reads the hook's `transcript_path` rollout at Stop /
    /// SessionEnd and records exit codes, token usage, models and interrupts as
    /// separate `observed` evidence. Built from upstream source and synthetic
    /// fixtures; not yet validated against a live rollout.
    #[arg(long, conflicts_with = "no_transcript")]
    codex_rollout: bool,
}

impl TranscriptArgs {
    fn options(&self) -> transcript::AdapterOptions {
        transcript::AdapterOptions {
            transcript: !self.no_transcript,
            codex_rollout: self.codex_rollout,
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Init(args) => {
            if args.codex {
                let path = init::resolve_codex_settings_path(args.project)?;
                let report =
                    init::run_init_for_agent(&path, args.remove, &SystemClock, AgentName::Codex)?;
                report_init(&path, &report);
                return Ok(());
            }
            let path = init::resolve_settings_path(args.project)?;
            let report = init::run_init(&path, args.remove, &SystemClock)?;
            report_init(&path, &report);
            // The hooks edit above is already committed; if the skill step
            // fails, the error must say so, or a nonzero exit reads as
            // "nothing was changed".
            let skill_path = skill::resolve_skill_path(args.project)?;
            let skill_report = skill::run_skill(&skill_path, args.remove, &SystemClock)
                .with_context(|| {
                    format!(
                        "note: the hooks change in {} was already applied; \
                         only the /witness skill step failed",
                        path.display()
                    )
                })?;
            report_skill(&skill_path, &skill_report);
            // Statusline is opt-in on install; on remove it always runs so a
            // wrapped original is restored without remembering the flag.
            if args.statusline || args.remove {
                let sl_report =
                    statusline::run_statusline_install(&path, args.remove, &SystemClock)?;
                report_statusline(&path, &sl_report);
            }
        }
        Command::CheckCitations(args) => {
            // Exit codes are a documented contract (0 / 1 / 2), so failures to
            // run must not fall through to anyhow's generic exit status 1,
            // which would read as "a citation did not resolve".
            let code = match run_check_citations(&args) {
                Ok(code) => code,
                Err(error) => {
                    eprintln!("agent-witness check-citations: {error:#}");
                    citations::EXIT_ERROR
                }
            };
            std::process::exit(code);
        }
        Command::Statusline(args) => {
            let paths = paths::resolve()?;
            let mut payload = String::new();
            tokio::io::stdin().read_to_string(&mut payload).await?;
            let line =
                statusline::render(&payload, &paths.sessions_root, args.wrap_v1.as_deref()).await;
            println!("{line}");
        }
        Command::Emit(args) => {
            let paths = paths::resolve()?;
            // Bytes, not `read_to_string`: a payload that is not valid UTF-8
            // must still be recorded rather than make the hook fail before
            // anything is written. It is recorded as an error event with a
            // raw record marked `lossy_utf8`, never as verbatim input.
            let mut bytes = Vec::new();
            tokio::io::stdin().read_to_end(&mut bytes).await?;
            let resolved = capture::resolve_from_env(&paths.app_home);
            if let Some(warning) = &resolved.warning {
                eprintln!("agent-witness: {warning}");
            }
            // The same text the receiver resolves the session id from
            // (lossily decoded when the input was not valid UTF-8).
            let payload_for_task = String::from_utf8_lossy(&bytes).into_owned();
            emit::run_emit_bytes_with_options(
                &paths.socket,
                &paths.sessions_root,
                bytes,
                args.transcript.options(),
                args.agent
                    .map(|name| AgentIdentity::configured(name.into())),
                resolved.profile,
            )
            .await?;
            record_task_context(&paths.sessions_root, &payload_for_task);
        }
        Command::Watch(args) => {
            let paths = paths::resolve()?;
            let clock: Arc<dyn Clock + Send + Sync> = Arc::new(SystemClock);
            let app_home = paths.app_home.clone();
            watch::run_watch_with_options_and_profile(
                &paths.socket,
                &paths.sessions_root,
                clock,
                args.options(),
                move || {
                    let resolved = capture::resolve_from_env(&app_home);
                    if let Some(warning) = &resolved.warning {
                        eprintln!("agent-witness watch: {warning}");
                    }
                    resolved.profile
                },
                async {
                    let _ = tokio::signal::ctrl_c().await;
                },
            )
            .await?;
        }
        Command::Ls(args) => {
            let paths = paths::resolve()?;
            let store = SessionStore::new(&paths.sessions_root);
            let rows = ls::collect_rows(&store, SystemClock.now_ms(), window_ms(args.window))?;
            if args.json {
                let rows = if args.live { ls::only_live(rows) } else { rows };
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else if args.live {
                let total = rows.len();
                let live = ls::only_live(rows);
                print!("{}", ls::render_live_table(&live, total));
            } else {
                print!("{}", ls::render_default(&rows, args.all));
            }
        }
        Command::Show(args) => {
            require_tty("show", "agent-witness report")?;
            let paths = paths::resolve()?;
            let store = SessionStore::new(&paths.sessions_root);
            // Resolve which session to open before touching the terminal, so
            // selector errors and the cwd-fallback note print as plain text.
            let session = if args.pick {
                let summaries = collect_summaries(&store)?;
                let rows = pick::rows_from_summaries(&summaries, SystemClock.now_ms());
                // The picker and viewer both drive blocking crossterm loops; keep
                // them off the async reactor so polling never starves the runtime.
                tokio::task::spawn_blocking(move || pick::run_pick(rows)).await??
            } else {
                Some(resolve_session(&store, args.session.as_deref())?)
            };
            let Some(session) = session else {
                return Ok(()); // Picker was dismissed without a choice.
            };
            let follow = args.follow;
            tokio::task::spawn_blocking(move || tui::run_show(&store, &session, follow)).await??;
        }
        Command::Report(args) => {
            let paths = paths::resolve()?;
            let store = SessionStore::new(&paths.sessions_root);
            let session = resolve_session(&store, args.session.as_deref())?;
            let read = store.read(&session)?;
            // Prefer the recorded session start; fall back to the first event's
            // time. All times derive from event data — no wall-clock (determinism).
            let started_ms = store
                .read_meta(&session)
                .ok()
                .map(|m| m.created_ts)
                .or_else(|| read.events.first().map(|e| e.ts));
            // Secondary Codex rollout evidence, if the opt-in adapter wrote one.
            let rollout = store.read_codex_rollout(&session).ok().flatten();
            let report =
                report::build_report_with_rollout(&session, &read, started_ms, rollout.as_ref());
            let rendered = if args.json {
                JsonExporter.export(&report)?
            } else {
                MarkdownExporter.export(&report)?
            };
            print!("{rendered}");
        }
        Command::Top(args) => {
            require_tty("top", "agent-witness ls --live")?;
            let paths = paths::resolve()?;
            let store = SessionStore::new(&paths.sessions_root);
            let window_ms = window_ms(args.window);
            // The resident view drives a blocking crossterm loop; keep it off the
            // async reactor so polling never starves the runtime.
            tokio::task::spawn_blocking(move || top::run_top(&store, &SystemClock, window_ms))
                .await??;
        }
        Command::Inventory(args) => {
            let paths = paths::resolve()?;
            let store = SessionStore::new(&paths.sessions_root);
            // Resolve the clock, home, and cwd once at the edge; the aggregator
            // stays a pure function of these injected values.
            let now_ms = SystemClock.now_ms();
            let since_ms = match args.since.as_deref() {
                Some(when) => Some(now_ms.saturating_sub(inventory::parse_relative_ms(when)?)),
                None => None,
            };
            let home = paths::home_dir()?;
            let cwd = std::env::current_dir()?;
            let configured_mcp = inventory::read_configured_mcp(&home, &cwd);
            let configured_skills = inventory::read_configured_skills(&home, &cwd);
            let (used_mcp, used_skills) = inventory::collect_used(&store)?;
            let report = inventory::build_inventory(
                configured_mcp,
                configured_skills,
                used_mcp,
                used_skills,
                now_ms,
                since_ms,
            );
            let rendered = if args.json {
                inventory::to_json(&report)?
            } else {
                inventory::to_markdown(&report)
            };
            print!("{rendered}");
        }
        Command::Doctor(args) => {
            let paths = paths::resolve()?;
            let inputs = doctor::DoctorInputs {
                home: paths::home_dir()?,
                cwd: std::env::current_dir()?,
                sessions_root: paths.sessions_root,
                socket: paths.socket,
                codex_home: std::env::var_os("CODEX_HOME")
                    .filter(|v| !v.is_empty())
                    .map(std::path::PathBuf::from),
                path_env: std::env::var_os("PATH"),
                now_ms: SystemClock.now_ms(),
            };
            let report = doctor::run_doctor(&inputs)?;
            let rendered = if args.json {
                doctor::to_json(&report)?
            } else {
                doctor::to_text(&report)
            };
            print!("{rendered}");
        }
        Command::Digest(args) => {
            let paths = paths::resolve()?;
            let store = SessionStore::new(&paths.sessions_root);
            // Resolve the clock and the window ONCE at the edge; the aggregator
            // stays a pure function of the injected now_ms + since_ms + mode.
            let now_ms = SystemClock.now_ms();
            let mode =
                digest::window_mode_from_flags(args.today, args.week, args.since.as_deref())?;
            let zone = digest::ZoneContext::from_flags(args.tz.as_deref(), args.local)?;
            let since_ms = digest::window_since_ms_in(mode, now_ms, &zone)?;
            let window = digest::DigestWindow {
                now_ms,
                since_ms,
                mode,
                zone: &zone,
            };
            if let Some(name) = args.task.as_deref() {
                // Task selection (issue #89): declared task id first, else the
                // inferred checkout, read from the filesystem now.
                let report = digest_task::collect(
                    &store,
                    name,
                    &window,
                    args.with_final_messages,
                    &repo::resolve,
                )?;
                let rendered = if args.json {
                    digest_task::to_json(&report)?
                } else {
                    digest_task::to_markdown(&report)
                };
                print!("{rendered}");
                return Ok(());
            }
            // Fresh `summary.json` sidecars skip re-reading event logs (#87);
            // anything else is read in full and its sidecar rebuilt.
            let (sessions, sidecars) = summary::collect_digest_sessions(&store, true)?;
            if sidecars.corrupt > 0 {
                eprintln!(
                    "agent-witness: {} unreadable summary sidecar(s); those sessions were \
                     read from events.jsonl instead",
                    sidecars.corrupt
                );
            }
            // Repository/task resolution reads the filesystem now (issue #88);
            // results from it are labelled inferred (as of now) in the output.
            let repos = digest::resolve_repositories(&sessions);
            let report = digest::build_digest_grouped(&sessions, &window, &repos);
            let rendered = if args.json {
                digest::to_json(&report)?
            } else {
                digest::to_markdown(&report)
            };
            print!("{rendered}");
        }
        Command::Tasks(args) => run_tasks(&args)?,
        Command::Evidence(args) => run_evidence(&args)?,
        Command::Capture(args) => run_capture(&args)?,
        Command::Prune(args) => run_prune(&args)?,
        Command::Export(args) => {
            let paths = paths::resolve()?;
            let store = SessionStore::new(&paths.sessions_root);
            let session = resolve_session(&store, args.session.as_deref())?;
            let rendered = match args.format {
                ExportFormat::Json => {
                    export::to_json(&export::build_export(&store, &session, args.full)?)?
                }
                ExportFormat::OtlpJson => {
                    otlp::to_otlp_json_line(&otlp::build_otlp_export(&store, &session, args.full)?)?
                }
            };
            if args.full {
                eprintln!(
                    "agent-witness: --full export includes everything recorded; \
                     inspect it before sharing"
                );
            }
            print!("{rendered}");
        }
    }

    Ok(())
}

/// After a hook payload is recorded, append the opt-in environment-declared
/// task context (issue #99). Best effort: a failure here never fails the hook,
/// whose canonical record is already stored.
fn record_task_context(sessions_root: &std::path::Path, payload: &str) {
    let Some(input) =
        agent_witness_core::task::DeclarationInput::from_env(|name| std::env::var(name).ok())
    else {
        return;
    };
    let store = SessionStore::new(sessions_root);
    if let Err(error) = tasks::record_env_declaration(&store, payload, &input, SystemClock.now_ms())
    {
        eprintln!("agent-witness: task context not recorded: {error:#}");
    }
}

/// `agent-witness tasks [show <id> | bind <session> ...] [--json]`.
fn run_tasks(args: &TasksArgs) -> Result<()> {
    let paths = paths::resolve()?;
    let store = SessionStore::new(&paths.sessions_root);
    match &args.command {
        Some(TasksCommand::Bind(bind)) => {
            let input = bind.as_ref().into();
            let (declaration, written) =
                tasks::bind(&store, &bind.session_id, &input, SystemClock.now_ms())?;
            if args.json {
                let doc = serde_json::json!({ "declaration": declaration, "written": written });
                print!("{}", tasks::to_json(&doc)?);
            } else if written {
                println!(
                    "Bound session {} to task {} (declared; not verified).",
                    bind.session_id, bind.task_id
                );
            } else {
                println!(
                    "Session {} already carries this binding; nothing written.",
                    bind.session_id
                );
            }
        }
        Some(TasksCommand::Show { task_id }) => {
            // Repository grouping reads the filesystem now (#88) and is
            // labelled inferred; it is never used as task identity.
            let entries = tasks::collect_entries(&store, &repo::resolve)?;
            let Some(view) = tasks::build_task_view(&entries, task_id) else {
                if entries.skipped_sessions > 0 {
                    anyhow::bail!(
                        "no readable session declares task {task_id:?}; {} session(s) could \
                         not be read",
                        entries.skipped_sessions
                    );
                }
                anyhow::bail!("no recorded session declares task {task_id:?}");
            };
            if args.json {
                print!("{}", tasks::to_json(&view)?);
            } else {
                print!("{}", tasks::view_to_text(&view));
            }
        }
        None => {
            let entries = tasks::collect_entries(&store, &repo::resolve)?;
            let index = tasks::build_index(&entries);
            if args.json {
                print!("{}", tasks::to_json(&index)?);
            } else {
                print!("{}", tasks::index_to_text(&index));
            }
        }
    }
    Ok(())
}

/// `agent-witness evidence ...` (experimental, ADR-0012).
fn run_evidence(args: &EvidenceArgs) -> Result<()> {
    match &args.command {
        Some(EvidenceCommand::Attest(attest)) => run_evidence_attest(attest),
        Some(EvidenceCommand::Revision(rev)) => {
            let revision = evidence::read_revision(Some(&rev.repo));
            if rev.json {
                println!("{}", serde_json::to_string_pretty(&revision)?);
            } else if let Some(digest) = &revision.worktree_digest {
                println!("worktree_digest {digest}");
                println!(
                    "head            {}",
                    revision.head.as_deref().unwrap_or("-")
                );
                println!(
                    "head_tree       {}",
                    revision.head_tree.as_deref().unwrap_or("-")
                );
                println!("dirty           {}", revision.dirty.unwrap_or(true));
            } else {
                anyhow::bail!(
                    "revision unavailable: {}",
                    revision.reason.as_deref().unwrap_or("unknown")
                );
            }
            Ok(())
        }
        Some(EvidenceCommand::Verify(verify)) => {
            // Documented exit codes (0 / 1 / 2), as for check-citations.
            let code = match run_evidence_verify(verify) {
                Ok(code) => code,
                Err(error) => {
                    eprintln!("agent-witness evidence verify: {error:#}");
                    evidence::verify::EXIT_ERROR
                }
            };
            std::process::exit(code);
        }
        None => run_evidence_manifest(args),
    }
}

fn run_evidence_manifest(args: &EvidenceArgs) -> Result<()> {
    let paths = paths::resolve()?;
    let store = SessionStore::new(&paths.sessions_root);
    let target = match args.target.as_deref() {
        Some(arg) if arg.starts_with(evidence::TASK_TARGET_PREFIX) => {
            evidence::parse_target(arg).map_err(|e| anyhow::anyhow!(e))?
        }
        selector => evidence::Target::Session(resolve_session(&store, selector)?),
    };
    let criteria = match &args.criteria {
        Some(path) => Some(evidence::input::parse_criteria(
            &std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?,
        )?),
        None => None,
    };
    for path in &args.artifacts {
        if let Err(reason) = evidence::input::check_artifact_path(path) {
            anyhow::bail!("artifact path {path:?} is refused ({reason})");
        }
    }
    let mut attestation_files = Vec::new();
    for path in &args.attestations {
        let bytes =
            std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
        let label = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        attestation_files.push(evidence::input::AttestationFile { label, bytes });
    }
    let selection = evidence::select(&store, &target)?;
    // Git runs only in the directory the user names; never in a recorded cwd.
    let revision = evidence::read_revision(args.repo.as_deref());
    if args.repo.is_none() {
        let hint = evidence::recorded_cwd_hint(&selection)
            .map(|cwd| format!(" (the sessions' recorded cwd is {cwd})"))
            .unwrap_or_default();
        eprintln!(
            "agent-witness: no --repo given, so git was not run and the revision is unavailable              ({}); pass --repo <dir> to read the working tree you trust{hint}",
            evidence::revision::REASON_REPO_NOT_SPECIFIED
        );
    }
    let artifact_root = args
        .repo
        .as_deref()
        .filter(|_| revision.is_observed())
        .and_then(|d| evidence::revision::toplevel(d).ok());
    let options = evidence::BuildOptions {
        criteria,
        attestation_files,
        revision,
        artifact_root,
        artifacts: args.artifacts.clone(),
        full: args.full,
    };
    let bundle = evidence::build_bundle(&store, &selection, &options)?;
    if args.full {
        eprintln!(
            "agent-witness: --full bundle includes final message text; inspect it before sharing"
        );
    }
    if args.json {
        print!("{}", evidence::to_json(&bundle)?);
    } else {
        print!("{}", evidence::to_markdown(&bundle));
    }
    Ok(())
}

fn run_evidence_attest(args: &AttestArgs) -> Result<()> {
    use evidence::input::{
        validate_attestation, Attestation, AttestationSource, AttestedResult, AttestedRevision,
        SourceKind, ATTESTATION_SCHEMA,
    };
    let revision = match &args.repo {
        Some(dir) => {
            let r =
                evidence::revision::fingerprint(dir, evidence::revision::RevisionBasis::RepoFlag);
            if !r.is_observed() {
                anyhow::bail!(
                    "revision unavailable: {}",
                    r.reason.as_deref().unwrap_or("unknown")
                );
            }
            let clean = r.dirty == Some(false);
            AttestedRevision {
                git_commit: r.head.clone().filter(|_| clean),
                git_tree: r.head_tree.clone().filter(|_| clean),
                worktree_digest: r.worktree_digest.clone(),
            }
        }
        None => AttestedRevision {
            git_commit: args.git_commit.clone(),
            git_tree: args.git_tree.clone(),
            worktree_digest: args.worktree_digest.clone(),
        },
    };
    let ts = match &args.ts {
        Some(ts) => ts.clone(),
        None => jiff::Timestamp::from_millisecond(SystemClock.now_ms())?.to_string(),
    };
    let record = Attestation {
        schema: ATTESTATION_SCHEMA.to_string(),
        check_id: args.check_id.clone(),
        result: match args.result {
            AttestResultArg::Passed => AttestedResult::Passed,
            AttestResultArg::Failed => AttestedResult::Failed,
            AttestResultArg::Error => AttestedResult::Error,
            AttestResultArg::Skipped => AttestedResult::Skipped,
        },
        revision,
        source: AttestationSource {
            kind: match args.source_kind {
                AttestSourceArg::Ci => SourceKind::Ci,
                AttestSourceArg::Verifier => SourceKind::Verifier,
                AttestSourceArg::Harness => SourceKind::Harness,
                AttestSourceArg::Human => SourceKind::Human,
            },
            id: args.source_id.clone(),
        },
        ts,
        evidence_refs: args.refs.clone(),
    };
    if let Err(reason) = validate_attestation(&record) {
        let code = serde_json::to_value(reason)?;
        anyhow::bail!(
            "attestation refused ({})",
            code.as_str().unwrap_or("invalid")
        );
    }
    println!("{}", serde_json::to_string(&record)?);
    Ok(())
}

fn run_evidence_verify(args: &VerifyArgs) -> Result<i32> {
    let bytes = std::fs::read(&args.bundle)
        .with_context(|| format!("cannot read {}", args.bundle.display()))?;
    let paths = paths::resolve()?;
    let store = SessionStore::new(&paths.sessions_root);
    let report = evidence::verify::verify(
        &store,
        &bytes,
        args.root.as_deref(),
        args.expect_head.as_deref(),
    )?;
    let rendered = if args.json {
        evidence::verify::to_json(&report)?
    } else {
        evidence::verify::to_text(&report)
    };
    print!("{rendered}");
    std::io::Write::flush(&mut std::io::stdout())?;
    Ok(report.exit_code())
}

/// `agent-witness capture [full|minimal]`: show or persist the profile.
fn run_capture(args: &CaptureArgs) -> Result<()> {
    let paths = paths::resolve()?;
    if let Some(profile) = args.profile {
        let path = capture::write_profile(&paths.app_home, profile.into())?;
        println!(
            "Capture profile set to {} in {}",
            CaptureProfile::from(profile).label(),
            path.display()
        );
    }
    let resolved = capture::resolve_from_env(&paths.app_home);
    if args.json {
        println!("{}", serde_json::to_string_pretty(&resolved)?);
        return Ok(());
    }
    let source = match &resolved.source {
        capture::ProfileSource::Default => "default; nothing configured".to_string(),
        capture::ProfileSource::ConfigFile { path } => format!("from {}", path.display()),
        capture::ProfileSource::Env => format!("from ${}", capture::ENV_CAPTURE),
    };
    println!(
        "Effective capture profile: {} ({source})",
        resolved.profile.label()
    );
    if let Some(warning) = &resolved.warning {
        println!("Warning: {warning}");
    }
    println!("{}", capture::describe(resolved.profile));
    println!(
        "Applies to records written from now on; existing records are not rewritten. \
         With a non-full profile, emit writes to the store directly and never through \
         the watch daemon."
    );
    Ok(())
}

/// `agent-witness prune`: accounting, dry run, or confirmed deletion.
fn run_prune(args: &PruneArgs) -> Result<()> {
    if args.yes && args.older_than.is_none() {
        anyhow::bail!("--yes needs --older-than <AGE>; refusing to guess what to delete");
    }
    let paths = paths::resolve()?;
    let store = SessionStore::new(&paths.sessions_root);
    let trash = prune::trash_dir(&paths.app_home);
    let opts = prune::PruneOptions {
        older_than_ms: args
            .older_than
            .as_deref()
            .map(|age| {
                inventory::parse_relative_ms(age).map_err(|_| {
                    anyhow::anyhow!(
                        "invalid --older-than value {age:?}: expected a number followed by \
                         a unit (s, m, h, d, w), e.g. 30d"
                    )
                })
            })
            .transpose()?,
        now_ms: SystemClock.now_ms(),
        window_ms: window_ms(args.window),
    };
    let plan = prune::plan(&store, &trash, &opts)?;
    let outcome = args
        .yes
        .then(|| prune::execute(&store, &trash, &plan, &opts));
    if args.json {
        let doc = serde_json::json!({ "plan": plan, "dry_run": !args.yes, "outcome": outcome });
        println!("{}", serde_json::to_string_pretty(&doc)?);
    } else {
        print!("{}", prune::render_plan(&plan, args.yes));
        if let Some(outcome) = &outcome {
            print!("{}", prune::render_outcome(outcome));
        }
    }
    if outcome.is_some_and(|o| !o.failures.is_empty()) {
        anyhow::bail!("some sessions could not be deleted; see above");
    }
    Ok(())
}

/// Run `check-citations`, printing the result and returning its exit code.
fn run_check_citations(args: &CheckCitationsArgs) -> Result<i32> {
    let bytes = std::fs::read(&args.file)
        .with_context(|| format!("cannot read {}", args.file.display()))?;
    let markdown = String::from_utf8_lossy(&bytes);
    let paths = paths::resolve()?;
    let store = SessionStore::new(&paths.sessions_root);
    let report = citations::check(&store, &args.file.display().to_string(), &markdown)?;
    let rendered = if args.json {
        citations::to_json(&report)?
    } else {
        citations::to_text(&report)
    };
    print!("{rendered}");
    // `process::exit` skips destructors, so flush before the caller exits.
    std::io::Write::flush(&mut std::io::stdout())?;
    Ok(report.exit_code())
}

/// Refuse to start a fullscreen TUI without an interactive terminal.
///
/// ratatui's terminal init panics on ENXIO ("Device not configured") when
/// stdout is not a TTY (pipes, CI, editor-embedded shells). A predictable
/// environment condition deserves a one-line actionable error, not a panic
/// with a leaked alternate-screen escape (issue #40).
fn require_tty(command: &str, fallback: &str) -> Result<()> {
    use std::io::IsTerminal;
    if std::io::stdout().is_terminal() {
        return Ok(());
    }
    anyhow::bail!(
        "`agent-witness {command}` needs an interactive terminal (stdout is not a TTY). \
         For non-interactive output, use `{fallback}`."
    )
}

/// Convert a `--window` value in seconds to the milliseconds the liveness rule
/// uses, saturating rather than overflowing on absurd inputs.
fn window_ms(secs: u64) -> i64 {
    i64::try_from(secs)
        .unwrap_or(i64::MAX)
        .saturating_mul(MS_PER_SEC)
}

/// Resolve a session `selector` (or `None` for the no-argument default) to a
/// concrete session id, printing a one-line note to stderr when the no-arg
/// default falls back from the current directory to the globally latest session.
///
/// stderr keeps the note off stdout so `report`/`report --json` output stays
/// pipeable. "Now" comes from the system clock; core resolution stays pure.
fn resolve_session(store: &SessionStore, selector: Option<&str>) -> Result<String> {
    let summaries = collect_summaries(store)?;
    let cwd = std::env::current_dir()?.to_string_lossy().into_owned();
    let resolution = resolve(&summaries, selector, &cwd, SystemClock.now_ms())?;
    if resolution.cwd_fallback {
        eprintln!(
            "No session recorded for {cwd}; showing the most recent session ({}) instead.",
            resolution.session_id
        );
    }
    Ok(resolution.session_id)
}

/// Print a short, honest summary of what `init` did.
fn report_init(path: &std::path::Path, report: &InitReport) {
    let path = path.display();
    match report.outcome {
        InitOutcome::Installed => println!("Registered agent-witness hooks in {path}"),
        InitOutcome::AlreadyInstalled => {
            println!("agent-witness hooks already registered in {path}; no changes")
        }
        InitOutcome::Removed => println!("Removed agent-witness hooks from {path}"),
        InitOutcome::NothingToRemove => {
            println!("No agent-witness hooks found in {path}; nothing to remove")
        }
    }
    if let Some(backup) = &report.backup {
        println!("Backed up previous settings to {}", backup.display());
    }
}

/// Print a short, honest summary of what the skill step of `init` did.
///
/// The foreign-file warning goes to stderr (matching `resolve_session`'s note
/// convention) so it survives stdout piping; the skill is optional, so a
/// skipped install is a warning, not a failed `init` — the hooks are the core
/// function and they succeeded.
fn report_skill(path: &std::path::Path, report: &SkillReport) {
    let path = path.display();
    match report.outcome {
        SkillOutcome::Installed => println!("Installed the /witness skill at {path}"),
        SkillOutcome::Updated => println!("Updated the /witness skill at {path}"),
        SkillOutcome::AlreadyInstalled => {
            println!("/witness skill already installed at {path}; no changes")
        }
        SkillOutcome::Removed => println!("Removed the /witness skill from {path}"),
        SkillOutcome::NothingToRemove => {
            println!("No /witness skill found at {path}; nothing to remove")
        }
        SkillOutcome::SkippedForeign => eprintln!(
            "Warning: {path} exists but was not installed by agent-witness \
             (or is a symlink / not UTF-8); left untouched"
        ),
    }
    if let Some(backup) = &report.backup {
        println!("Backed up previous skill to {}", backup.display());
    }
}

/// Print a short, honest summary of what the statusline step of `init` did.
fn report_statusline(path: &std::path::Path, report: &StatuslineReport) {
    let path = path.display();
    match report.outcome {
        StatuslineOutcome::Installed => println!("Installed the recording statusline in {path}"),
        StatuslineOutcome::Wrapped => println!(
            "Wrapped your existing statusLine in {path}; it keeps rendering ahead of the \
             witness segment, and init --remove restores it exactly"
        ),
        StatuslineOutcome::AlreadyInstalled => {
            println!("Recording statusline already installed in {path}; no changes")
        }
        StatuslineOutcome::Removed => println!("Removed the recording statusline from {path}"),
        StatuslineOutcome::Restored => {
            println!("Restored your original statusLine in {path}")
        }
        StatuslineOutcome::NothingToRemove => {
            println!("No agent-witness statusline in {path}; nothing to remove")
        }
        StatuslineOutcome::SkippedUnrecognized => eprintln!(
            "Warning: statusLine in {path} has a shape agent-witness does not manage; \
             left untouched"
        ),
    }
    if let Some(backup) = &report.backup {
        println!("Backed up previous settings to {}", backup.display());
    }
}
