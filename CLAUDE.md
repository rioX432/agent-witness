# agent-witness

@REVIEW.md

## Project Overview

A local-first evidence recorder for AI coding agents. Records what supported Claude Code / Codex sources expose (tool calls, referenced files, commands), shows a TUI timeline, and persists a replayable JSONL trail. Observation only — not a sandbox or an independent correctness verifier. Proposed direction and priorities: [docs/ROADMAP.md](docs/ROADMAP.md).

## Core Values

1. **Honest observation** — never claim more than what was observed. Every event carries `attribution: direct | observed | inferred` and a confidence. Overclaiming is the one unforgivable bug.
2. **Zero-friction adoption** — `agent-witness init` and you're recording. No sudo, no entitlements, no wrapper required in v0.1.
3. **Evidence you can share** — every session becomes a replayable record and a markdown report you can paste into a PR or issue.

## Won't Do

- **Sandboxing / prevention**: we observe and audit, we do not block. Prevention/policy execution is not on the committed roadmap; integrate external controls if necessary
- **Being an agent / agent framework**: saturated, out of scope
- **Scope cuts**: PTY wrapping, fs watching, process polling, socket/network observation are deferred research, not scheduled release promises
- **Quantitative "we catch everything" claims**: hooks don't see inside `Bash("script.sh")` side effects — document the gap, never paper over it
- **Windows first-class support in v0.1**: best effort only

## Build & Run

```bash
rustup default stable
cargo install cargo-nextest just

just verify    # primary local gate: check (fmt+clippy+build) + nextest. Run before merge.
just check     # fmt + clippy + build
just test      # nextest
just build
```

## Verification

The primary merge gate is **`just verify` locally**; GitHub Actions CI mirrors the exact same gate (public-OSS trust signal — see ADR-0003 for why this diverges from avatar-core's PoC no-CI stance). If `just verify` is green, the change is mergeable.

## Architecture

```
crates/
  witness-core/     # lib: AgentEvent model, JSONL session store, adapters (hooks receiver, transcript)
  agent-witness/    # bin: CLI (init/watch/ls/show/report/emit/top) + ratatui TUI
tests/fixtures/     # sanitized hook-event JSONL from real sessions (golden test inputs)
```

Event flow: supported Claude Code / Codex hooks → `emit` → optional unix socket daemon or direct store fallback → canonical raw + normalized JSONL (`~/.agent-witness/sessions/<id>/`) → TUI / report / digest. Secondary transcript evidence is labelled separately. No daemon required.

## Tech Stack

| Layer | Technology |
|---|---|
| async runtime | tokio |
| TUI | ratatui + crossterm (TestBackend for golden tests) |
| CLI | clap (derive) |
| serialization | serde / serde_json (JSONL) |
| errors | thiserror (core) / anyhow (bin) |
| distribution | cargo-dist + Homebrew tap + cargo-binstall |

## Key Gotchas

- Claude Code hooks payloads: `PreToolUse` = tool_name/tool_input/tool_use_id; `PostToolUse` adds tool_response/duration_ms; hook input includes `transcript_path` — use it per-session, never glob `~/.claude/projects/*.jsonl`
- Transcript JSONL internal schema is NOT a stable contract — transcript adapter is best-effort, versioned, feature-flagged; hook stdin JSON is the canonical record
- `agent-witness init` edits `~/.claude/settings.json` AND installs `~/.claude/skills/witness/SKILL.md` — both must be idempotent, merge-safe, and keep a backup; the skill file is marker-owned and a foreign file at its path is never touched
- Fixtures must be sanitized (no real paths/secrets from recorded sessions)
- Naming: crates.io `agent-witness` / `agent-witness-core`; note cursor/agent-trace is an export-format interop target, not a competitor

## Rust Conventions

- `just check` must pass (fmt, clippy `-D warnings`, build); tests via nextest.
- No `unsafe`. Determinism in core logic: no wall-clock or RNG inside pure paths — inject them.
- No magic numbers; errors via `thiserror` in lib crates, `anyhow` in bins; no `unwrap`/`expect` outside tests.

## Development Harness

Issue-driven development with `/dev` (single issue) and `/dev-all` (sequential). Other skills: `/audit`, `/update-docs`, `/decompose`, `/investigate`, `/review`, `/tech-debt`, `/pr`.

Review accumulation (ADR-0003): valid review findings are promoted into rules (`.claude/rules/`), lints, and skills. Promotion: a finding that recurs twice becomes a rule. Retirement: a rule unused for 3 months is removed.

Human judgment points: event/report schema changes, CLI surface, launch copy. Every PR includes a short design-decision note (launch article material). No squash merges.

## Phasing

[docs/ROADMAP.md](docs/ROADMAP.md) is the proposed issue map and release-gate source of truth (ADR-0006 awaits maintainer acceptance). Finish P0 foundations first; P1/P2 issues are bounded design/implementation or research work with explicit dependencies, not automatic commitments. Maintainer approval is required for event/report schema changes, capture defaults, public launch and changes to trust boundaries. Keep issue completion evidence and PRs synchronized. Never close an issue for a plan alone; link actual validation artifacts and disclose missing checks.

## Language

- Code comments, variable names: English
- Commits: concise single line, English
- GitHub Issues and PRs (titles, bodies): English — this is a public build-in-public repo
