# Delegation digest

_A factual, cross-session ledger of what your agents did, grouped by repository and task. Observation only: every number derives from recorded hook events._

Digest window: all recorded history, through 2023-11-15 00:13:20Z (UTC)

## Overall totals

- Repositories: 3 (3 task(s))
- Sessions: 5
- Duration (summed wall-span): 9m30s
- Prompts (user, hook-sourced): 8
- Tool calls: 9
- Commands (Bash): 7
- Files touched (distinct): 0
- Command flags by matcher severity: critical 0, warning 0
- Test-like commands recorded: 4 (test 2, build 2, lint 0) — status: 1 ok, 0 failed, 1 no-result, 1 completed (exit unknown), 1 interrupted
- Token totals from available usage sidecars:
  - _No usage sidecars available._
- Interventions and waits:
  - Prompts after each session's first (UserPromptSubmit): 3
  - Interrupts: 2
  - Permission requests: 2; automatic denials: 1
  - Wait notifications (not summed with requests): permission prompt 1, input 1
  - Permission waits: 2 episode(s) — elapsed 1 known (total 30.0s, max 30.0s), 1 unknown (1 labelled stale_wait, inferred)
  - Input waits: 1 episode(s) — elapsed 1 known (total 5m00s, max 5m00s), 0 unknown (0 labelled stale_wait, inferred)
  - Questions (AskUserQuestion): 2 asked (1 by workers) — call-to-result receive-time difference 1 known (total 45.0s, max 45.0s), 1 unknown

## Repositories

### project (`/home/user/project`) — 2 session(s)

- Interventions and waits:
  - Prompts after each session's first (UserPromptSubmit): 1
  - Interrupts: 1
  - Permission requests: 1; automatic denials: 1
  - Wait notifications (not summed with requests): permission prompt 1, input 0
  - Permission waits: 1 episode(s) — elapsed 1 known (total 30.0s, max 30.0s), 0 unknown (0 labelled stale_wait, inferred)
  - Input waits: 0 episode(s) — elapsed 0 known, 0 unknown (0 labelled stale_wait, inferred)
  - Questions (AskUserQuestion): 2 asked (1 by workers) — call-to-result receive-time difference 1 known (total 45.0s, max 45.0s), 1 unknown

#### wt-iv1 (`/home/user/project/.claude/worktrees/wt-iv1`)

- Grouping basis: Claude Code worktree path in the recorded cwd
- Sessions: 2
- Duration (summed wall-span): 3m30s
- Prompts (user, hook-sourced): 3
- Tool calls: 6
- Commands (Bash): 4
- Files touched (distinct): 0
- Command flags by matcher severity: critical 0, warning 0
- Test-like commands recorded: 2 (test 2, build 0, lint 0) — status: 1 ok, 0 failed, 0 no-result, 1 interrupted
- Token totals from available usage sidecars:
  - _No usage sidecars available._
- Usage unavailable: 2 session(s)
- Multi-cwd sessions: 0 (attributed to their first observed cwd)
- Interventions and waits:
  - Prompts after each session's first (UserPromptSubmit): 1
  - Interrupts: 1
  - Permission requests: 1; automatic denials: 1
  - Wait notifications (not summed with requests): permission prompt 1, input 0
  - Permission waits: 1 episode(s) — elapsed 1 known (total 30.0s, max 30.0s), 0 unknown (0 labelled stale_wait, inferred)
  - Input waits: 0 episode(s) — elapsed 0 known, 0 unknown (0 labelled stale_wait, inferred)
  - Questions (AskUserQuestion): 2 asked (1 by workers) — call-to-result receive-time difference 1 known (total 45.0s, max 45.0s), 1 unknown

### project-c (`/home/user/project-c`) — 2 session(s)

- Interventions and waits:
  - Prompts after each session's first (UserPromptSubmit): 1
  - Interrupts: 0
  - Permission requests: 0; automatic denials: 0
  - Wait notifications (not summed with requests): permission prompt 0, input 1
  - Permission waits: 0 episode(s) — elapsed 0 known, 0 unknown (0 labelled stale_wait, inferred)
  - Input waits: 1 episode(s) — elapsed 1 known (total 5m00s, max 5m00s), 0 unknown (0 labelled stale_wait, inferred)
  - Questions (AskUserQuestion): 0 asked — call-to-result receive-time difference 0 known, 0 unknown

#### project-c (`/home/user/project-c`)

- Grouping basis: recorded cwd (no repository found now)
- Sessions: 2
- Duration (summed wall-span): 5m50s
- Prompts (user, hook-sourced): 3
- Tool calls: 2
- Commands (Bash): 2
- Files touched (distinct): 0
- Command flags by matcher severity: critical 0, warning 0
- Test-like commands recorded: 1 (test 0, build 1, lint 0) — status: 0 ok, 0 failed, 1 no-result
- Token totals from available usage sidecars:
  - _No usage sidecars available._
- Usage unavailable: 2 session(s)
- Multi-cwd sessions: 0 (attributed to their first observed cwd)
- Interventions and waits:
  - Prompts after each session's first (UserPromptSubmit): 1
  - Interrupts: 0
  - Permission requests: 0; automatic denials: 0
  - Wait notifications (not summed with requests): permission prompt 0, input 1
  - Permission waits: 0 episode(s) — elapsed 0 known, 0 unknown (0 labelled stale_wait, inferred)
  - Input waits: 1 episode(s) — elapsed 1 known (total 5m00s, max 5m00s), 0 unknown (0 labelled stale_wait, inferred)
  - Questions (AskUserQuestion): 0 asked — call-to-result receive-time difference 0 known, 0 unknown

### project-b (`/home/user/project-b`) — 1 session(s)

- Interventions and waits:
  - Prompts after each session's first (UserPromptSubmit): 1
  - Interrupts: 1
  - Permission requests: 1; automatic denials: 0
  - Wait notifications (not summed with requests): permission prompt 0, input 0
  - Permission waits: 1 episode(s) — elapsed 0 known, 1 unknown (1 labelled stale_wait, inferred)
  - Input waits: 0 episode(s) — elapsed 0 known, 0 unknown (0 labelled stale_wait, inferred)
  - Questions (AskUserQuestion): 0 asked — call-to-result receive-time difference 0 known, 0 unknown

#### project-b (`/home/user/project-b`)

- Grouping basis: recorded cwd (no repository found now)
- Agent: codex
- Sessions: 1
- Duration (summed wall-span): 10.0s
- Prompts (user, hook-sourced): 2
- Tool calls: 1
- Commands (Bash): 1
- Files touched (distinct): 0
- Command flags by matcher severity: critical 0, warning 0
- Test-like commands recorded: 1 (test 0, build 1, lint 0) — status: 0 ok, 0 failed, 0 no-result, 1 completed (exit unknown)
- Token totals from available usage sidecars:
  - _No usage sidecars available._
- Usage unavailable: 1 session(s)
- Multi-cwd sessions: 0 (attributed to their first observed cwd)
- Interventions and waits:
  - Prompts after each session's first (UserPromptSubmit): 1
  - Interrupts: 1
  - Permission requests: 1; automatic denials: 0
  - Wait notifications (not summed with requests): permission prompt 0, input 0
  - Permission waits: 1 episode(s) — elapsed 0 known, 1 unknown (1 labelled stale_wait, inferred)
  - Input waits: 0 episode(s) — elapsed 0 known, 0 unknown (0 labelled stale_wait, inferred)
  - Questions (AskUserQuestion): 0 asked — call-to-result receive-time difference 0 known, 0 unknown

## Agents

### claude-code — 4 session(s)

- Interventions and waits:
  - Prompts after each session's first (UserPromptSubmit): 2
  - Interrupts: 1
  - Permission requests: 1; automatic denials: 1
  - Wait notifications (not summed with requests): permission prompt 1, input 1
  - Permission waits: 1 episode(s) — elapsed 1 known (total 30.0s, max 30.0s), 0 unknown (0 labelled stale_wait, inferred)
  - Input waits: 1 episode(s) — elapsed 1 known (total 5m00s, max 5m00s), 0 unknown (0 labelled stale_wait, inferred)
  - Questions (AskUserQuestion): 2 asked (1 by workers) — call-to-result receive-time difference 1 known (total 45.0s, max 45.0s), 1 unknown

### codex — 1 session(s)

- Interventions and waits:
  - Prompts after each session's first (UserPromptSubmit): 1
  - Interrupts: 1
  - Permission requests: 1; automatic denials: 0
  - Wait notifications (not summed with requests): permission prompt 0, input 0
  - Permission waits: 1 episode(s) — elapsed 0 known, 1 unknown (1 labelled stale_wait, inferred)
  - Input waits: 0 episode(s) — elapsed 0 known, 0 unknown (0 labelled stale_wait, inferred)
  - Questions (AskUserQuestion): 0 asked — call-to-result receive-time difference 0 known, 0 unknown

## Final message vs recorded checks

_Sessions whose stored final message mentions tests or builds while no test-like command with an `ok` or `completed` result was recorded. Each line restates the message and the record; it is not a verdict, and a missing check is not a failure._

- Final messages: 3 stored, 1 omitted by the minimal capture profile, 1 not recorded (of 5 session(s))
- 1 session(s) cannot be listed: their final message was not stored (minimal capture profile).
- `iv-claude-main` (task `wt-iv1`, agent claude-code): The final message mentions tests and builds. Recorded test-like commands: 1 — 0 failed, 1 interrupted, 0 no-result; none has an `ok` or `completed` result.

## Honesty surfaces

- Usage unavailable: 5 session(s) — token totals exclude these; an absent sidecar is not zero tokens.
- Unknown-project sessions: 0 — no cwd was observed in the session's events.
- Multi-cwd sessions: 0 — attributed to their first observed cwd; the count is disclosed per project.
- Corrupt/skipped lines: 0 — unreadable JSONL lines across included sessions.

## Scope

- This digest is FACTS ONLY: counts, durations, and token totals. It makes no judgment about efficiency, model choice, or command class — that belongs to the agent/audit layer, not the CLI.
- Command flag counts are destructive-class pattern-matcher hits over recorded command text, not policy judgments or verdicts.
- Test-like command counts are a best-effort classifier over recorded command text (a runner not in the table is not counted); a `no-result` is an unpaired call whose outcome was not observed, never a failure.
- A session is included when its start falls inside the window; its whole totals are counted. Usage sidecars are per-session and cannot be sliced to a sub-window.
- Duration is each session's wall-span (first to last recorded event): it includes idle time between turns, and concurrent sessions' spans overlap, so the summed figure is span coverage, NOT additive time worked (it can exceed real elapsed time).
- Repositories and tasks follow documented rules (Claude Code worktree path, git worktree `.git` file, `.git` directory, else the recorded cwd). A task is the checkout a session ran in, not an identity of the work; branches are not used because hooks do not record them. Rules marked inferred (as of now) read the filesystem today, and a moved or removed checkout may group differently than it did when recorded.
- Intervention facts count recorded hook events. A prompt after a session's first is a recorded `UserPromptSubmit`; whether a person or a script submitted it is not recorded.
- Permission requests are not paired with decisions; automatic denials are Claude Code auto-mode `PermissionDenied` hooks, and a manual refusal is not recorded as such. Permission-prompt notifications can describe the same dialog as a request, so the two are never added together.
- Wait and question times are receive-time differences between recorded hook events (to the next event that changes activity, or to the paired result). They are not how long a person took, and a person's presence is not observed. A wait or question with nothing recorded after it has an unknown time; after 30 minutes of silence a trailing wait is labelled stale_wait (inferred).
- Worker (subagent) events are counted once, as workers, inside the session that recorded them; no session's facts are added to another's.
- The final-message list matches words starting with `test`, `build` or `compil` (and `built`) in the stored message, best effort; per-task references and the list's `aw:v1:` references are in `--json`.
- All times are UTC.
