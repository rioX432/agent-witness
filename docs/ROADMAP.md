# Roadmap — evidence infrastructure for agentic software engineering

> Proposed 2026-12-05; maintainer review required. Baseline: v0.0.8
> (released 2026-11-15), main 268e215. This is a plan, not release notes.
> [Research brief](research/2026-12-05-agentic-engineering-evidence.md) ·
> [Proposed ADR](adr/0006-evidence-infrastructure.md).

## Product direction

**A local-first, agent-independent evidence layer for delegated software work.**
Developers should be able to answer: What did I delegate? What did each worker
actually report or what was independently observed? Which exact revision and
checks support the completion claim? What is missing? How should I improve the
harness, based on evidence rather than a model's narrative?

Our wedge is the verification cost of almost-right AI output. Generic live
telemetry is increasingly built into agent platforms; we differentiate with
cross-agent task lineage, revision-bound evidence, local privacy, and portable
records for independent review. Keep installation lightweight and the CLI useful
without any orchestrator. Do not turn the recorder into an orchestrator or
semantic correctness judge. Broader agent/host support is gated by adapters and
real demand, not feature count.

## Current vs proposed

| Current v0.0.8 | Missing / proposed |
|---|---|
| Claude Code and Codex hook capture; JSONL, optional daemon | Real-version compatibility/health (#97); Codex rollout (#86) |
| TUI, Markdown/JSON reports, selectors, digest, inventory | Scalable summaries (#87), repo/task grouping (#88), waiting/intervention ledger (#89) |
| Direct/observed/inferred, raw references, claim panel; declared `task_context` v1 and read-only `tasks` view (#99, ADR-0010 proposed) | Stable citation resolution (#79), live validation of env propagation into hooks (#97), revision-bound manifest (#100) |
| Subagent tool calls and waiting signals | Explicit nested relationships (#90); live validation (#97) |
| Local raw storage; signal-text omission; opt-in `minimal` capture, owner-only new files, deliberate `prune`, minimized `export` (#98, ADR-0007 proposed) | Maintainer decision on defaults (e.g. `minimal` by default, automatic retention) |
| Internal event schema | Standards mapping and local export spike (#101) |
| Retrospective facts | External evidence-driven harness evaluation (#102) |

## Priorities and gates

No calendar promises. P0 is release readiness; P1 follows the foundational
contracts; P2 is hypothesis-driven research. Existing issues retain their
original acceptance criteria plus 2026-12-05 dependency/validation notes.

### P0 — v0.1: reliable evidence on one developer machine

| Issue | Outcome | Dependencies |
|---|---|---|
| #97 | Capture health and real Claude/Codex compatibility | Coordinate #86/#90/#87 |
| #86 | Codex structured exit/status/usage adapter | #97 captures, #98 minimization |
| #90 | Explicit subagent start/stop and parent/child evidence | #97 captures |
| #87 | Rebuildable fast session summaries | None; coordinate #98 |
| #88 | Repository/worktree grouping, local calendar windows | #87; #86 optional metadata |
| #80 | Source-backed claims and data inventory | Coordinate #97/#98 |
| #98 | Privacy/retention/safe export foundations | #80, #87 |

Exit gate (maintainer decides release): sanitized real captures for supported
agent versions, no false success on missing/failed outcomes, diagnostics for
partial coverage, safe local storage and export defaults approved, old data
readable, actual benchmark results published, existing CLI behavior and
`just verify` green. Aim for warm digest <=2s on the reproducible large-store
benchmark; report actual numbers and hardware, do not assert target as achieved.
Keep raw evidence only as explicitly configured; do not silently purge/migrate.

### P1 — v0.2: connect claims, tasks and evidence

| Issue | Outcome | Dependencies |
|---|---|---|
| #99 | Explicit task/run/attempt/session lineage contract | #88/#90/#87 |
| #79 | Deterministic citation existence checker | Stable refs, #98 |
| #89 | Waiting, intervention, claim tension, task view | #87/#88/#90/#99/#79 |
| #100 | Revision-bound evidence bundle and consistency validation | #79/#86/#99/#98 |
| #101 | OpenTelemetry and Agent Trace mapping/local export spike | #90/#86/#99/#98 |

Exit gate: demonstrate a task spanning two agents and multiple sessions,
including retry and worker; unrelated sessions stay unrelated. Show a check
before a later edit as stale, a missing outcome as unknown, and an independently
observed check for an exact revision as matching evidence (not correctness).
Export a sanitized bundle that an external reviewer can inspect offline; verify
stable refs, legacy compatibility and privacy canaries. Interop spike must
produce a mapping and a go/no-go; no mandatory remote service.

### P2 — research: evidence-driven harness improvement

#102: run a controlled public/synthetic experiment varying one harness feature
while holding task/model fixed. Record exact versions, independent outcome
criteria, intervention, missing data and revision-matched check coverage.
Publish actual data, limitations and a go/no-go for broader experiments.
Interpretation lives in a separate consumer, never the recorder's factual API.

Later options, **not committed**: historical session import, additional agent
adapters, optional multi-host transport, external CI/artifact integrations,
tamper-evident anchoring, OS-level observation. Prioritize only against
demonstrated workflow pain, privacy and explicit threat model. Do not imply
complete capture or same-user tamper resistance.

## Architecture direction

```mermaid
flowchart TD
  A[Claude Code / Codex / future adapters] --> B[Canonical source records]
  C[Explicit external task context] --> D[Task and session links]
  B --> E[Normalized events with attribution]
  E --> D
  E --> F[Rebuildable local summaries]
  D --> G[Revision-bound evidence manifest]
  H[Independent check / artifact source] --> G
  F --> I[CLI / TUI / factual digest]
  G --> J[Sanitized export / offline consistency check]
  I --> K[External reviewer / orchestrator]
  J --> K
```

Hook input is authoritative only as a record of what that source reported.
Adapters, external attestations and inferred joins remain separate. Derived
indexes are rebuildable. No arbitrary commands are executed from imported
manifests; no task verdict from a successful exit alone.

## Quality / product measurement

Measure capture health (known vs unknown, denominator disclosed), hook latency,
digest performance, storage growth, cross-session linking correctness, evidence
reference resolution and revision-match rates. Track human interventions and
elapsed spans without equating them to failure or productivity. All benchmarks
name workload, version, hardware, cache conditions and uncertainty. Actual task
success requires an independent, task-specific outcome check. New schema or
default changes and release/launch decisions need maintainer review.

## Issue hygiene

Use this map for priority; use issues for implementation acceptance and PRs for
actual evidence. Before opening a new issue, search open/closed issues for
overlap. Update an existing issue when scope is shared; split only for distinct
deliverables. Do not reopen completed fixes without a demonstrated regression;
do not close an issue simply because the roadmap is written. PRs link the issue,
document observed vs inferred facts, and record validation commands/results
including gaps. No implementation or release is implied by this documentation PR.
