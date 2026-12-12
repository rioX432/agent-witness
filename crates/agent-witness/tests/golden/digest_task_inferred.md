# Task digest: project-c

_Every recorded session of one task, in time order. Observation only: recorded commands and their recorded status, never a verdict._

- Window: all recorded history, through 2023-11-15 00:13:20Z (UTC)
- Selection: inferred checkout `/home/user/project-c` (grouping basis: recorded cwd (no repository found now)); no session declares task id `project-c`, and a checkout is not task identity
- Sessions: 2
- Test-like commands recorded: 1 (test 0, build 1, lint 0) — 0 ok, 0 completed (exit unknown), 0 failed, 0 interrupted, 1 no-result
- Recorded `gh pr create` commands: 0; recorded `git push` commands: 0 (recorded commands, not proof that a pull request or push exists)
- Sessions with a final-message restatement: 0
- Sessions with minimal-capture events: 1 (commands and final messages not stored for those events)
- Interventions and waits:
  - Prompts after each session's first (UserPromptSubmit): 1
  - Interrupts: 0
  - Permission requests: 0; automatic denials: 0
  - Wait notifications (not summed with requests): permission prompt 0, input 1
  - Permission waits: 0 episode(s) — elapsed 0 known, 0 unknown (0 labelled stale_wait, inferred)
  - Input waits: 1 episode(s) — elapsed 1 known (total 5m00s, max 5m00s), 0 unknown (0 labelled stale_wait, inferred)
  - Questions (AskUserQuestion): 0 asked — call-to-result receive-time difference 0 known, 0 unknown

## Sessions

### 1. `iv-claude-minimal` — 2023-11-14 22:38:20Z (agent claude-code)

- Checkout cwd: `/home/user/project-c`; declared context: none
- Duration (wall-span): 30.0s
- Test-like commands recorded: 0 (test 0, build 0, lint 0) — 0 ok, 0 completed (exit unknown), 0 failed, 0 interrupted, 0 no-result
- Recorded `gh pr create` commands: 0; recorded `git push` commands: 0
- Interventions and waits:
  - Prompts after each session's first (UserPromptSubmit): 0
  - Interrupts: 0
  - Permission requests: 0; automatic denials: 0
  - Wait notifications (not summed with requests): permission prompt 0, input 0
  - Permission waits: 0 episode(s) — elapsed 0 known, 0 unknown (0 labelled stale_wait, inferred)
  - Input waits: 0 episode(s) — elapsed 0 known, 0 unknown (0 labelled stale_wait, inferred)
  - Questions (AskUserQuestion): 0 asked — call-to-result receive-time difference 0 known, 0 unknown
- Final message: not stored (minimal capture profile); it cannot be compared.
- 4 event(s) were recorded with the minimal capture profile: commands and messages are not stored for them, so they cannot be classified.

### 2. `iv-claude-input` — 2023-11-14 22:46:40Z (agent claude-code)

- Checkout cwd: `/home/user/project-c`; declared context: none
- Duration (wall-span): 5m20s
- Test-like commands recorded: 1 (test 0, build 1, lint 0) — 0 ok, 0 completed (exit unknown), 0 failed, 0 interrupted, 1 no-result
  - `cargo build` — build, no-result
- Recorded `gh pr create` commands: 0; recorded `git push` commands: 0
- Interventions and waits:
  - Prompts after each session's first (UserPromptSubmit): 1
  - Interrupts: 0
  - Permission requests: 0; automatic denials: 0
  - Wait notifications (not summed with requests): permission prompt 0, input 1
  - Permission waits: 0 episode(s) — elapsed 0 known, 0 unknown (0 labelled stale_wait, inferred)
  - Input waits: 1 episode(s) — elapsed 1 known (total 5m00s, max 5m00s), 0 unknown (0 labelled stale_wait, inferred)
  - Questions (AskUserQuestion): 0 asked — call-to-result receive-time difference 0 known, 0 unknown
- Final message: stored, omitted here (pass `--with-final-messages` to include it).

## Scope

- Sessions are selected by a declared task id when any session declares this name (declared: recorded as stated, not verified); otherwise by the inferred checkout grouping, which is not task identity. Command counts are recorded commands: a recorded `gh pr create` or `git push` is not proof that a pull request was opened or a push arrived. A test-like command's status is the recorded hook outcome; `no-result` is not a failure. Times are receive times of hook events.
- Intervention facts count recorded hook events. A prompt after a session's first is a recorded `UserPromptSubmit`; whether a person or a script submitted it is not recorded.
- Permission requests are not paired with decisions; automatic denials are Claude Code auto-mode `PermissionDenied` hooks, and a manual refusal is not recorded as such. Permission-prompt notifications can describe the same dialog as a request, so the two are never added together.
- Wait and question times are receive-time differences between recorded hook events (to the next event that changes activity, or to the paired result). They are not how long a person took, and a person's presence is not observed. A wait or question with nothing recorded after it has an unknown time; after 30 minutes of silence a trailing wait is labelled stale_wait (inferred).
- Worker (subagent) events are counted once, as workers, inside the session that recorded them; no session's facts are added to another's.
- Per-event `aw:v1:` references are in `--json`. All times are UTC.
