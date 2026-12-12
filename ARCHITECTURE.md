# Architecture

agent-witness records what an AI coding agent session *actually did* — as reported
by supported Claude Code and Codex hooks — and turns it into a replayable, shareable audit trail.
This document describes how the pieces fit together. Design rationale lives in
[docs/adr/](docs/adr/); deliberate scope cuts in [NON-GOALS.md](NON-GOALS.md).

## Event flow

```mermaid
flowchart TD
    CC["Claude Code / Codex session"]
    EMIT["agent-witness emit<br/>(bridge invoked by each hook)"]
    WATCH["agent-witness watch<br/>(optional daemon — tokio unix-socket server)"]
    STORE[("JSONL session store<br/>~/.agent-witness/sessions/&lt;session-id&gt;/<br/>events.jsonl · raw.jsonl · meta.json")]
    TUI["TUI<br/>show / top / --pick"]
    REPORT["report<br/>markdown / JSON"]
    LS["ls"]

    CC -->|"SessionStart / UserPromptSubmit / PreToolUse /<br/>PostToolUse / Stop hooks (JSON on stdin)"| EMIT
    EMIT -->|"unix socket + persistence ack"| WATCH
    EMIT -.->|"fallback: direct write when<br/>no daemon is running"| STORE
    WATCH -->|"normalize (pure) + persist<br/>raw payload verbatim"| STORE
    STORE --> TUI
    STORE --> REPORT
    STORE --> LS
```

The store keeps `events.jsonl` (one `AgentEvent` per line, schema v1) next to
`raw.jsonl` (canonical hook input, verbatim except disclosed signal-field omissions),
`meta.json`, derived `usage.json` when available, and `task-context.jsonl` when a
task context was declared (ADR-0010; declared metadata, not derived). A derived `summary.json`
caches the per-session metrics `digest` needs; it is rebuilt from `events.jsonl`
whenever its version or the source logs' fingerprint (length, mtime, tail hash)
no longer match, so it is never authoritative (#87). This is local storage, not
an independently protected or immutable audit ledger. Under the opt-in `minimal`
capture profile both logs keep allowlisted metadata only and label every
omission ([ADR-0007](docs/adr/0007-capture-profiles-retention-export.md)).

Two properties are load-bearing:

- **Hooks are the canonical source** ([ADR-0001](docs/adr/0001-hooks-as-canonical-source.md)).
  The hook input is persisted with explicit omissions where applicable; normalized
  hook events link back via `raw_event_ref`. The transcript adapter is a best-effort *secondary*
  source and can never break hooks-based recording. The opt-in Codex rollout adapter
  (`codex_rollout_v1`, [docs/codex-rollout.md](docs/codex-rollout.md)) is secondary too: it
  writes a `codex_rollout.json` sidecar and `usage.json`, never events, and report/TUI show
  its exit codes beside the hook status.
- **No daemon required.** `emit` falls back to writing the store directly when the
  socket is absent. `watch` adds a single-writer ingest path and a one-byte
  persistence ack (at-least-once delivery), but recording works without it.

## Workspace layout

```
crates/
  witness-core/       # library: event model, store, adapters — no I/O surprises
    src/event.rs        # AgentEvent (schema v1) + Attribution + EventKind
    src/store.rs        # append-only JSONL store; corrupt lines skipped AND counted
    src/clock.rs        # injectable Clock (SystemClock / FixedClock) — no wall-clock in pure paths
    src/hooks.rs        # pure normalizer: hook payload -> AgentEvent
    src/capture.rs      # capture profiles (full / minimal) + versioned metadata allowlist
    src/retention.rs    # store accounting + crash-safe session removal (rename to trash, delete)
    src/receiver.rs     # ingest orchestration: raw + normalized together
    src/selector.rs     # @last / @N / @project: / @live: / id-prefix resolution
    src/liveness.rs     # pure "is this session running?" rule (store scan only); inferred stale_wait label
    src/health.rs       # pure capture-health helpers: raw-input classes, per-session recording gaps
    src/task.rs         # declared task_context v1: validation, env input, per-session resolution
    src/transcript/     # versioned best-effort transcript adapter (transcript_v1)
    src/codex_rollout/  # pure, versioned Codex rollout parser (codex_rollout_v1; opt-in)
  agent-witness/      # binary: CLI (clap derive) + ratatui TUI
    src/init.rs         # settings.json hooks registration (idempotent, merge-safe, backup)
    src/skill.rs        # /witness skill install (marker-owned file, same contract as init)
    src/statusline.rs   # statusLine segment + wrap/restore install (init --statusline)
    src/backup.rs       # shared timestamped-backup naming for init + skill
    src/emit.rs         # hook bridge: stdin -> socket, store fallback (direct write for non-full profiles)
    src/codex_rollout.rs # rollout file I/O: exact path, .zst, incremental cursor
    src/capture.rs      # capture-profile config: env > ~/.agent-witness/config.json > default full
    src/prune.rs        # disk usage, dry-run selection, confirmed deletion (never sessions inferred active)
    src/export.rs       # explicit session export, minimized by default
    src/otlp.rs         # export --format otlp-json: OTLP/JSON traces, deterministic ids (ADR-0011)
    src/watch.rs        # unix socket server daemon
    src/ls.rs           # session table (+ --live filter, STATE column)
    src/doctor.rs       # read-only capture-health check (hook config, store, socket probe, coverage)
    src/tui.rs          # timeline view (show), detail pane, follow mode
    src/top.rs          # htop-like resident view of live sessions
    src/pick.rs         # interactive session picker (show --pick)
    src/report.rs       # SessionExporter trait + Markdown/JSON exporters
    src/claim.rs        # claim-vs-reality panel: final message beside recorded facts (ADR-0005)
    src/citations.rs    # check-citations: aw:v1: evidence references, existence check (ADR-0008)
    src/testcmd.rs      # pure test/build/lint command classifier (flags.rs-style)
    src/repo.rs         # digest repository/task resolution: worktree path rule, .git read at digest time
    src/tasks.rs        # tasks / tasks show / tasks bind: declared lineage view (ADR-0010)
    src/interventions.rs # pure digest intervention/wait facts per session (receive-time gaps, workers once)
    src/digest_task.rs  # digest --task: one task's sessions, declared id first, else inferred checkout
    src/evidence/       # experimental revision-bound evidence bundle, attest, verify, hash chain (ADR-0012)
tests/fixtures/       # sanitized real-session hook/transcript JSONL (golden inputs)
tools/fixtures/       # capture.sh + sanitize.py + checklist (fixture pipeline)
docs/adr/             # architecture decision records
```

## The honesty invariants

The one unforgivable bug in this project is overclaiming
([ADR-0002](docs/adr/0002-attribution-honesty.md)). Concretely:

- Every `AgentEvent` carries `attribution: direct | observed | inferred` and a
  `confidence`. Hook-derived events are `direct`; transcript-derived events are
  `observed` (0.9); liveness is *inferred* from recency, never asserted.
- Corrupt/unreadable store lines are skipped **and counted** — the count is shown
  in the TUI header, `ls`, and every report. Silence would imply full coverage.
- Every report ends with an observation-scope disclaimer: hooks don't see inside
  `bash script.sh` side effects; missing results are unknown, and a Codex
  completion hook does not establish the exit status. Newer Claude Code failure
  and waiting hooks need real-session validation (#97).
- Fixtures are real captures, sanitized by machine rules + a manual checklist,
  with provenance recorded (`tests/fixtures/*/provenance.json`). Synthetic data
  must be labeled synthetic.

## Determinism & testing

Core logic takes an injected `Clock`; no wall-clock or RNG inside pure paths.
This makes the TUI a pure function of app state, rendered against a fixed-size
ratatui `TestBackend` for golden-screen tests. The fixture pipeline
(capture → sanitize → lint) doubles as a canary: if a Claude Code update changes
hook payload shapes, fixture-shape tests surface the diff.
Primary gate: `just verify` (fmt + clippy `-D warnings` + build + nextest) — CI
runs exactly the same gate.

## Decision records

| ADR | Decision |
|---|---|
| [0001](docs/adr/0001-hooks-as-canonical-source.md) | Claude Code hooks are the canonical event source; PTY/fs/network observation deferred |
| [0002](docs/adr/0002-attribution-honesty.md) | Every event carries attribution + confidence; never overclaim |
| [0003](docs/adr/0003-dev-harness-and-review-accumulation.md) | Issue-driven dev harness; recurring review findings promoted to rules |
| [0004](docs/adr/0004-distribution-cargo-dist.md) | Distribution via dist (cargo-dist): shell / Homebrew / binstall from one config |
| [0005](docs/adr/0005-claim-vs-reality-verification.md) | Claim-vs-reality: claim-aware presentation, never claim extraction — evidence beside the final message, no truth verdict (proposed) |
| [0007](docs/adr/0007-capture-profiles-retention-export.md) | Capture profiles (`full` default, opt-in `minimal`), owner-only new files, deliberate prune, minimized export; threat model (proposed) |
| [0008](docs/adr/0008-citation-references.md) | Versioned `aw:v1:` evidence references (full session id + `raw_event_ref`) and a read-only citation existence check (proposed) |
| [0010](docs/adr/0010-task-run-lineage.md) | Declared `task_context` v1 (env opt-in or `tasks bind`) in a per-session sidecar; read-only `tasks` view keeping declared / observed / inferred apart (proposed) |
| [0011](docs/adr/0011-otel-interop-export-first.md) | OpenTelemetry interop: offline OTLP/JSON export first; no import, no production exporter, no Agent Trace export yet (proposed) |
| [0012](docs/adr/0012-revision-bound-evidence-bundles.md) | Experimental revision-bound evidence bundles: declared criteria, typed external attestations, statuses bound to the revision read at bundle time, unsigned hash chain and offline verifier; no execution, upload or enforcement (proposed) |

## Proposed evolution (not implemented)

See [ROADMAP.md](docs/ROADMAP.md) and [ADR-0006](docs/adr/0006-evidence-infrastructure.md). Keep hook evidence canonical for the hook source, adapters independently labelled, and all derived indexes rebuildable. An explicit task/run contract links sessions (declared context and a read-only view shipped as proposed in ADR-0010); revision-bound manifests can reference independent checks and artifacts (an experimental read-only bundle shipped as proposed in ADR-0012); sanitized exporters feed external dashboards. No source is elevated into semantic correctness. A task orchestrator or reviewer remains outside this library/CLI. Schema and privacy-default changes require maintainer review.
