# Capture health (`agent-witness doctor`)

`agent-witness doctor` answers one question: is this machine recording what
you think it is recording? It reads the hook configuration, the session store
and the daemon socket, and prints what it found and what to fix. It changes
nothing (issue #97).

```bash
agent-witness doctor          # human-readable
agent-witness doctor --json   # machine-readable, schema below
```

## What it reads

| Input | How |
|---|---|
| Claude Code hooks | `~/.claude/settings.json`, `<cwd>/.claude/settings.json`, `<cwd>/.claude/settings.local.json` |
| Codex hooks | `$CODEX_HOME/hooks.json` (and `~/.codex/hooks.json` when `CODEX_HOME` points elsewhere), `<cwd>/.codex/hooks.json` |
| Session store | every `events.jsonl` and `raw.jsonl` under `~/.agent-witness/sessions/` |
| Daemon socket | connects and closes without sending a byte; the daemon ignores an empty connection and records nothing (a `watch` daemon from before this change records it as an empty `error` event) |
| `PATH` | looks for the `agent-witness` executable the hooks run |

It writes no file, starts no process and makes no network request.
`crates/agent-witness/tests/doctor.rs` checks that the home directory is
byte-identical before and after a text and a JSON run.

## What it prints

- **Config per agent**: each file, whether it was read, is missing, unreadable
  or not valid JSON, which events have an agent-witness handler, handlers
  without `--agent` or with the other agent's flag, and `disableAllHooks`.
- **Writer version**: always `null`. `init` does not record which version
  wrote the hook entries, so doctor says so instead of guessing.
- **Store and ingest mode**: `daemon_with_direct_fallback` when a connect to
  the socket succeeds, otherwise `direct_write`. The socket state is
  `absent`, `accepting`, `refused` (a stale socket file), `not_a_socket` or
  `error`. `accepting` means only that the connect succeeded: the kernel
  completes it from the listen backlog even while the daemon is busy, so it
  does not show that the daemon reads or acks in time.
- **Last event**, overall and per agent: time, session id, and the hook name
  or event kind. Never the event content.
- **Input and storage problems**: input that was not valid UTF-8
  (`lossy_utf8`), malformed JSON, non-object input, missing fields, invalid
  session ids, unmapped hook names with counts, corrupt lines in
  `events.jsonl` / `raw.jsonl`, and sessions that could not be read at all
  (`unreadable_sessions`; counted and skipped, so one bad session does not
  stop the run, and its lines are in no other count). A hook name that is not
  a plain identifier is shown as `<non-identifier>`. The `corrupt` column of
  `ls` shows corrupt `events.jsonl` lines per session; corrupt `raw.jsonl`
  lines are counted only by doctor.
- **Coverage** per agent, one of five states per hook event (below).
- **Sessions**: `stale_wait` sessions, tool calls without a recorded result,
  and possible duplicate deliveries.
- **Remediation**: one line per problem found, with the command to run.

### Coverage states

| State | Meaning |
|---|---|
| `observed` | At least one event of this hook is in the store for this agent. It does not mean the hook fires every time. |
| `not_observed` | An agent-witness handler is configured, and no event of this hook is in the store for this agent. |
| `not_configured` | No agent-witness handler for this hook in any file doctor reads. |
| `unsupported` | agent-witness does not map this hook, or the agent does not document it. Excluded from the denominator. |
| `unknown` | doctor cannot decide: a config file could not be read or parsed, or the only events seen carry no agent identity. |

`coverage_counts.applicable_events` is the denominator and is always the sum
of `observed`, `not_observed`, `not_configured` and `unknown`. doctor prints
counts, never a percentage. The lists of documented events are copies of the
Claude Code and Codex hooks references checked on the date in
`docs_checked_on`; a newer agent can add events doctor does not know.

## Stale waits and recording gaps

A wait signal (`PermissionRequest`, a permission or input `Notification`) has
no expiry: the session stays `waiting:*` and live. After 30 minutes with no
further event of any kind, the activity gains a `stale_wait` object
(`threshold_ms`, `silent_ms`, `attribution: "inferred"`) and the state column
reads `stale_wait:permission` or `stale_wait:input`. The state itself is not
changed, and the session is never reported as ended or dead: silence does not
show whether the agent process is alive.

`ls --json` rows and `report --json` gain an always-present
`recording_gaps` object (additive):

| Field | Meaning |
|---|---|
| `error_events` | hook inputs recorded as `error` events |
| `tool_calls_without_result` | tool calls with no `PostToolUse` / `PostToolUseFailure`: missing, not failed |
| `possible_duplicate_deliveries` | a tool hook recorded twice with the same `tool_use_id` |
| `unresolved_wait_at_end` | the session's last state is a wait (omitted when not) |
| `no_hook_events` | the session has transcript events but no hook events |

An empty object means none of these was found, not that capture was complete.
The `ls` table adds a footer only when a stale wait or a gap exists. The
markdown report adds a `## Recording gaps` section only for gaps its timeline
does not already show, so existing reports are unchanged.

## Hook robustness audit

Tested in `crates/agent-witness/tests/hook_robustness.rs` and
`crates/witness-core/src/store.rs`.

Fixed:

- **A stalled daemon could block a hook.** The 5 s timeout covered only the
  wait for the ack; a daemon that accepted the connection and never read could
  block the payload write until the agent's hook timeout (600 s by default).
  The whole exchange is now bounded: 5 s, or 250 ms for `SessionEnd` and
  `Interrupt`, whose documented budgets are 1.5 s (Claude Code) and 1 s
  (Codex). Then `emit` writes the store itself.
- **A torn last line corrupted the next record.** A write cut short left the
  file without a final newline, and the next record was appended to the
  fragment, so both failed to parse. The writer now starts on a fresh line, so
  only the fragment is lost and it is counted as a corrupt line.
- **Non-UTF-8 stdin failed the hook** before anything was written. It is now
  recorded as an `error` event, even when the decoded text parses (an invalid
  byte inside a JSON string), because any field projected from it could hold
  U+FFFD instead of what the agent sent. The raw record keeps the lossy
  decoding and is marked `lossy_utf8: true` (additive; absent otherwise), so
  it is never presented as verbatim. The marker reaches the daemon in the
  bridge envelope with its own ack byte; a `watch` daemon from before this
  change cannot ack it, so `emit` writes the marked record itself (that older
  daemon may already have stored an unmarked copy; restart `watch` after
  upgrading).
- **A short-budget fallback raced a busy daemon's transcript ingest.** After
  a `Stop`, the daemon runs transcript ingest and the summary refresh inside
  its accept loop. A `SessionEnd` or `Interrupt` arriving then connects (the
  listen backlog accepts), waits 250 ms and falls back, and the fallback ran
  the same transcript ingest at the same time, which could append transcript
  events twice. When the connect succeeded and only the deadline expired, the
  fallback for these two hooks now writes the hook record only: the daemon
  still reads the queued payload and runs the supplements itself. With no
  daemon (connect refused) or a daemon that closed without an ack, the
  fallback still runs them.

Kept and documented:

- `emit` exits 0 with empty stdout on success. A failure (for example an
  unwritable store) exits 1, never 2, so neither agent treats it as a block.
  Claude Code documents any other non-zero code as a non-blocking error; Codex
  does not define generic non-zero handling.
- Delivery is at-least-once. If the daemon persists a record and the ack is
  lost, `emit` writes it again. Records carry no delivery id, so duplicates are
  detected by `tool_use_id` only and are counted, not removed.
- The short deadline makes a duplicate likely while the daemon is busy. A
  `SessionEnd` or `Interrupt` that falls back after 250 ms leaves its payload
  queued on the daemon's socket, and the daemon records it when it gets to it,
  so the hook record is written twice: once by the fallback, once by the
  daemon. The daemon's cached sequence does not see the fallback's write, so
  the two raw records can also share a `raw_ref`; re-seeding the daemon when
  `raw.jsonl` changes under it is separate work (#98). These hooks carry no
  `tool_use_id`, so `possible_duplicate_deliveries` in doctor and in
  `recording_gaps` does not count them; the duplicate shows only as two
  `session_end` (or `interrupt`) events in the timeline and report. The
  daemon does not drop a payload whose sender has gone: it cannot tell an
  `emit` that gave up and fell back from one the agent killed before it could
  fall back, and dropping the second would lose the record.
- The fallback write is not time-bounded; a slow disk can still exceed a short
  hook budget.

## Compatibility fixtures

`tests/fixtures/compat-claude-*` and `compat-codex-*` are hand-written from the
hooks references and labelled `"provenance": "synthetic"`. They cover success,
non-zero exit, interrupt, permission wait, permission deny (Claude Code only),
graceful stop, abrupt death, resume, and an unmapped hook.
`crates/agent-witness/tests/compat_matrix.rs` checks that the recorder keeps
apart a missing result and a failure, a direct end signal and an inferred
state, and an unknown hook and an ignored event.

## Measurements

`cargo run --release -p agent-witness --example emit_bench` (400 `emit`
processes per mode, 2 KiB tool response; 20,000 in-process ingests). Intel
Xeon @ 2.10 GHz, 4 vCPU (KVM), 15 GB RAM, Linux, release build, three runs
each, before = origin/main 6bc46fd.

| Measure | Before (3 runs) | After (3 runs) |
|---|---|---|
| emit, direct write, p50 / p95 | 3.88/5.53, 3.71/5.19, 4.18/8.32 ms | 3.86/4.98, 3.86/5.10, 3.56/4.75 ms |
| emit, via daemon, p50 / p95 | 3.43/6.32, 4.17/11.19, 3.14/3.78 ms | 3.24/4.21, 3.27/4.14, 3.22/4.01 ms |
| ingest throughput | 65,407, 58,237, 61,509 /s | 58,911, 63,034, 59,329 /s |

The differences are within run-to-run noise on this machine. The torn-line
check adds one positional read per file per ingest.

## Not verified

No real capture was available for this work. Everything below is unverified:

- Every compat fixture is synthetic; none was recorded from a live session.
- Whether a current Claude Code sends `PostToolUseFailure` for a non-zero Bash
  exit. A real capture with Claude Code 2.1.198 showed no result at all.
- Whether `Stop` fires after a user interrupt in Claude Code.
- How Codex handles a hook that exits non-zero with a code other than 2.
- Whether either agent keeps the same `session_id` on resume.
- Codex hook trust: doctor cannot see whether handlers were trusted with
  `/hooks`; it prints a reminder instead.
- Codex hooks in `config.toml` (`[hooks]`, `[features] hooks = false`),
  `/etc/codex/hooks.json`, plugins, and `.codex/hooks.json` above the current
  directory are not read.
- `init` does not register the Claude Code `Interrupt` hook, so doctor shows it
  as `not_configured`.
- `init --codex` writes `~/.codex/hooks.json` even when `CODEX_HOME` points
  elsewhere; doctor flags the mismatch but does not fix it.
- The documented-event lists were copied on 2026-12-11 and age with each agent
  release.

## Sample output

Produced against a temporary home with one Claude Code session; paths are
rewritten to `/home/user`. The full JSON is in
[`doctor-sample.json`](doctor-sample.json).

```text
agent-witness doctor 0.0.8 (read-only; observed facts and inferences are labelled)

Store
  sessions root: /home/user/.agent-witness/sessions (exists, 1 session(s))
  ingest: direct write (no socket connect succeeded); recording does not need one
  socket: /home/user/.agent-witness/witness.sock (absent)
  emit executable on PATH: not found
  last event: 2026-12-12 09:29:04Z · session sample-a · (error)

claude-code
  config (user): /home/user/.claude/settings.json — read, agent-witness handlers on 12 event(s)
  config (project): /home/user/project/.claude/settings.json — missing
  config (project_local): /home/user/project/.claude/settings.local.json — missing
  written by: unknown (init does not record which agent-witness version wrote the hook entries)
  last event: 2026-12-12 09:29:04Z · session sample-a · (error) (4 event(s) recorded)
  coverage over 13 applicable hook events: 3 observed, 9 not_observed, 1 not_configured, 0 unknown
    observed        PermissionRequest, PreToolUse, SessionStart
    not_observed    Notification, PermissionDenied, PostToolUse, PostToolUseFailure, SessionEnd, Stop, SubagentStart, SubagentStop, UserPromptSubmit
    not_configured  Interrupt
    unsupported     ConfigChange, CwdChanged, DirectoryAdded, Elicitation, ElicitationResult, FileChanged, InstructionsLoaded, MessageDisplay, PostCompact, PostModelSwitch, PostToolBatch, PreCompact, PreModelSwitch, PreSkillShellCommand, Setup, StopFailure, TaskCompleted, TaskCreated, TeammateIdle, UserPromptExpansion, WorktreeCreate, WorktreeRemove

codex
  config (user): /home/user/.codex/hooks.json — missing
  config (project): /home/user/project/.codex/hooks.json — missing
  written by: unknown (init does not record which agent-witness version wrote the hook entries)
  last event: none recorded (0 event(s) recorded)
  coverage over 10 applicable hook events: 0 observed, 0 not_observed, 10 not_configured, 0 unknown
    not_configured  Interrupt, PermissionRequest, PostToolUse, PreToolUse, SessionEnd, SessionStart, Stop, SubagentStart, SubagentStop, UserPromptSubmit
    unsupported     Notification, PermissionDenied, PostCompact, PostModelRequest, PostToolUseFailure, PreCompact, PreModelRequest

Input and storage problems
  not UTF-8 0 · malformed JSON 0 · not an object 0 · missing field 0 · invalid session id 0
  unmapped hook events: PreCompact ×1
  corrupt lines: 0 in events.jsonl, 0 in raw.jsonl, across 0 session(s); unreadable sessions: 0

Sessions
  stale_wait (inferred, no event for over 30m00s): none
  tool calls without a recorded result (missing, not failed): 1 in 1 session(s)
  possible duplicate deliveries: 0

Remediation
  - `agent-witness` was not found on this shell's PATH; hooks run `agent-witness emit` and fail to start without it. Install it or put it on the PATH the agent uses.
  - 1 hook input(s) were recorded as `error` events (1 with an unmapped hook name). A newer agent-witness may map them; malformed input points at a broken hook command.
```
