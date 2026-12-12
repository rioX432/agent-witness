# Golden Fixtures

Sanitized, **real-captured** Claude Code hook payloads. These are the shared
input for every event-pipeline test (store, hooks receiver, normalizer, TUI,
report) — see `docs/test-strategy.md`. One `hooks.jsonl` line == one hook stdin
payload, verbatim from a real session except for mechanical sanitization.

## Provenance: REAL captures (not synthetic)

The `session-basic`, `session-with-failure`, and `session-multiturn` scenarios
were recorded from real headless Claude Code sessions
(`claude -p ... --settings <hook-dump> --max-turns N`), captured with
Claude Code **2.1.198**, then run through `tools/fixtures/sanitize.py`.
Per-scenario details live in each `provenance.json`.

If a fixture is ever added synthetically (e.g. capture unavailable), it MUST set
`"provenance": "synthetic"` in its `provenance.json` and say so here. Never label
a synthetic fixture as real — honest observation is the project's Core Value.

**Synthetic scenario:** `session-flagged` (issue #48) is `"provenance":
"synthetic"` — the destructive `rm -rf ~/` class cannot be captured from a real
session, so it is hand-authored to the same sanitized payload shape.

`codex-completed` (issues #81/#82) is also **synthetic**, hand-authored from the
[Codex hooks contract](https://learn.chatgpt.com/docs/hooks). Both a successful
and a failing Bash have plain-string `PostToolUse` responses with no structured
exit code. Their intended outcomes are scenario provenance, not hook evidence.
The fixture includes no conversation text.

`claude-tool-failure` (issue #84) is **synthetic**, doc-derived and hand-written
from the [Claude Code hooks reference](https://code.claude.com/docs/en/hooks#posttoolusefailure).
It covers a non-zero Bash failure and an abort-shaped failure with
`is_interrupt: true`; it is not a recording or a live cancellation test.
The hand-written error string is preserved as text, never parsed for an exit code.

`claude-waiting` and `codex-waiting` (issue #85) are **synthetic**,
hand-written from the [Claude hooks reference](https://code.claude.com/docs/en/hooks)
and [Codex hooks reference](https://learn.chatgpt.com/docs/hooks). The Claude
fixture includes each requested notification type, PermissionRequest and
PermissionDenied; the Codex fixture includes PermissionRequest and Interrupt.
No real permission decision or live waiting behavior was captured. Text in
these hook inputs is a privacy-test sentinel: ingestion keeps signal metadata
only and discloses omitted source fields in `raw.jsonl`.

`claude-subagent` and `codex-subagent` (issue #90) are **synthetic**,
hand-written from the [Claude hooks reference](https://code.claude.com/docs/en/hooks#subagentstop)
and [Codex hooks reference](https://learn.chatgpt.com/docs/hooks). The Claude
fixture has one foreground and one background worker, worker tool calls tagged
with `agent_id` / `agent_type`, and the background worker's `SubagentStop`
placed after the main `Stop`; that ordering is chosen to pin the final-message
rule, not observed. The Codex fixture's Bash call has no `agent_id` because the
Codex docs list none on tool hooks. No subagent run was captured.

`compat-claude-*` and `compat-codex-*` (issue #97) are **synthetic**
compatibility fixtures, hand-written from the
[Claude hooks reference](https://code.claude.com/docs/en/hooks) and the
[Codex hooks reference](https://learn.chatgpt.com/docs/hooks) (checked
2026-12-11). They cover success, non-zero exit, interrupt, permission wait,
permission deny (Claude Code only: Codex documents no hook after a denial),
graceful stop, abrupt death, resume, and one unmapped-hook case. Each
`provenance.json` says what the scenario assumes and what was not verified,
for example whether a current Claude Code sends `PostToolUseFailure` for a
non-zero Bash exit, and whether either agent keeps the same `session_id` on
resume. `crates/agent-witness/tests/compat_matrix.rs` runs them;
`fixtures_lint.rs` checks they are labelled synthetic. No compat scenario was
captured.

`codex-rollout-structured` and `codex-rollout-text-only` (issue #86) are
**synthetic**: Codex hook payloads plus a hand-written `rollout.jsonl` modelled
on the openai/codex source (`rust-v0.177.3`; the text-only file follows an older
format). No Codex rollout was captured. Every `SENTINEL-` string in a rollout is
prose the adapter must never copy into the store. Call ids are digit
placeholders (`call_0000000000000001`); `fixtures_lint.rs` applies the same
sanitization checks to `rollout.jsonl` and checks the synthetic labels.

`task-lineage` (issue #99) is **synthetic**: a `scenario.json` (not a
`hooks.jsonl`) listing, per session, the hook payloads `emit` receives, the
`AGENT_WITNESS_*` variables present in the hook environment and an optional
`tasks bind` declaration. It covers a Claude Code run and its retry with a
subagent, a Codex handoff bound afterwards, a declared Codex worker run, an
unrelated concurrent session in the same repository, an env/bind conflict and a
declaration without a task id. Whether the agents pass these variables to hook
commands was not observed.

`digest-interventions` (issue #89) is **synthetic**: a `scenario.json` in the
`task-lineage` shape (per session: agent, capture profile, hook environment
and hook payloads), hand-written from the
[Claude hooks reference](https://code.claude.com/docs/en/hooks). It covers an
answered `AskUserQuestion`, a permission request followed by its permission
prompt notification, an interrupted test command, a worker's unanswered
question, recorded `git push` / `gh pr create`, a final message that mentions
tests and builds, a declared retry with an automatic denial, a Codex session
left waiting on a permission request (stale), a minimal-capture session and an
input wait. The orderings and gaps are chosen to pin the digest rules; no wait,
question or denial was captured.

`otel-nested` (issue #101) is **synthetic**, hand-written from the
[Claude hooks reference](https://code.claude.com/docs/en/hooks#subagentstop)
for the OTLP export golden test: one worker with a completed, an unobserved
and a failed tool call, a second worker with no recorded `SubagentStop`, and
an unpaired main-agent call. The missing results are deliberate; nothing was
captured.

## Scenarios

| Directory | Flow | Why it matters |
|---|---|---|
| `session-basic/` | Write a file, run `rustc --version`; both succeed | Happy path: every PreToolUse has a matching PostToolUse |
| `session-with-failure/` | A Bash call fails (missing file), a diagnostic succeeds | Failure path: a failed Bash call fires **no** PostToolUse (see below) |
| `session-multiturn/` | Two turns in one session (turn 2 resumed via `--continue`): write then edit a file | Liveness canary (issue #23): a `Stop` at index 4 is followed by more events, proving `Stop` fires per-turn, not per-session |
| `session-flagged/` | **Synthetic**: `git push --force` then `rm -rf ~/` | Destructive-command flagging (issue #48): report's flags section, severity-sorted (critical `rm -rf ~/` above warning force-push) |
| `claude-tool-failure/` | **Synthetic**: paired Bash failure and abort-shaped failure | Explicit `failed` and `interrupted`, with no inferred exit code |
| `claude-subagent/` | **Synthetic**: two workers, one finishing after the main `Stop` | A worker's report is never the session's final message (issue #90) |
| `digest-interventions/` | **Synthetic**: five sessions with questions, waits, interrupts, a worker, publish commands and final messages | Digest intervention/wait facts, claim tension and `digest --task` goldens (issue #89) |
| `otel-nested/` | **Synthetic**: nested worker tool calls, a failure, unobserved results and an unstopped worker | OTLP export golden: nesting only by recorded `agent_id`, unknown outcomes stay unknown (issue #101) |
| `codex-subagent/` | **Synthetic**: one worker around an unattributed Bash call | Subagent hooks map instead of becoming `error` events; no inferred attribution |
| `codex-completed/` | **Synthetic**: successful and failing `cargo test`, both with `PostToolUse` | Codex hooks establish completion, never success; both commands remain `completed` |
| `compat-claude-*/`, `compat-codex-*/` | **Synthetic**: one lifecycle scenario per directory (see above) | Missing result vs failure, direct vs inferred state, unknown hook vs ignored event (issue #97) |
| `codex-rollout-structured/` | **Synthetic**: three Bash calls; rollout with structured exit 0, exit 1 and no exit code, deduped usage, an aborted turn | Rollout exit codes appear beside the hook status as `observed`; hook events are unchanged |
| `codex-rollout-text-only/` | **Synthetic**: two Bash calls; older rollout with text-only `function_call_output` and `token_count` only | Text output never yields an exit code; usage stays unattributed |

## Transcript fixture (issue #4)

`session-basic/transcript.jsonl` is a sanitized, minimal subset of the **same**
real session's transcript JSONL, used to test the best-effort transcript adapter
(`witness-core` `transcript` module). Unlike `hooks.jsonl` (the canonical hook
stdin record), the transcript's internal schema is **not a stable contract** — the
adapter is versioned and best-effort. The adapter extracts only the assistant
*text* lines (context hooks never surface) as `Observed` events; every other line
type is recognized-but-skipped and counted in `TranscriptStats`. Provenance and
line inventory live in `session-basic/provenance.json` under `transcript`.

### Observed failure behavior in the legacy capture (Claude Code 2.1.198)

A Bash tool call that exits non-zero produces a `PreToolUse` with **no matching
`PostToolUse`**. That capture did not register `PostToolUseFailure`, so it cannot establish
whether the failure hook fired. The missing pair (correlate by `tool_use_id`)
is still `no-result`, not proof of failure. This is the observation gap ADR-0001
calls out; the failure fixture preserves it deliberately.

## Schema version & canary

`hook_payload_schema` (see `provenance.json`) tracks the observed hook payload
shape, independent of `AgentEvent`'s `SCHEMA_VERSION`. The fixture lint test
(`crates/witness-core/tests/fixtures_lint.rs`) asserts the expected field set per
`hook_event_name`. If a future Claude Code release renames or drops a hook field,
re-capturing and re-running the lint surfaces the diff — the fixtures double as a
**canary** for upstream payload changes.

## How to regenerate / add a scenario

See `tools/fixtures/README.md` for the capture + sanitize workflow, and run the
manual checklist in `SANITIZE_CHECKLIST.md` before committing any new fixture.
