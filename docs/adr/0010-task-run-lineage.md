# ADR-0010: Declared task/run context and a read-only lineage view

- Status: Proposed (reversible defaults chosen for #99; maintainer review needed for the schema, the CLI surface and the environment variable names) / Date: 2026-12-12
- Related: ADR-0001, ADR-0002, ADR-0006, ADR-0007, ADR-0008; #87, #88, #89, #90, #97, #99, #100, #101

## Context

A session is not a task. One piece of work can span several worktrees, a
retry, a handoff from Claude Code to Codex and workers. What the store already
had, checked in the code:

- Session ids come from hook payloads and name one directory each. They are
  never rewritten.
- #90 records workers inside a session: `SubagentStart` / `SubagentStop`, and
  `agent_id` / `agent_type` on events whose hook supplied them. That is an
  observed parent, but only within one session.
- #88 groups sessions by repository and checkout for `digest`. The grouping is
  a presentation aid: two sessions in one checkout are grouped whether or not
  they worked on the same thing.
- Nothing links sessions across worktrees, agents or retries. Joining them by
  time proximity would be a guess presented as lineage, which ADR-0002 rules
  out.

#99 asks for an explicit, versioned, vendor-neutral contract, an opt-in way to
bind sessions to it without wrapping every tool, and a read-only,
machine-readable view that third-party orchestrators can consume.

## Decision

### 1. The `task_context` v1 contract

A declaration is one JSON line in the session's sidecar
`~/.agent-witness/sessions/<id>/task-context.jsonl`:

```json
{"v":1,"source":"env","ts":1700000060000,
 "context":{"task_id":"task-0001","run_id":"run-a2","attempt":2,
            "links":[{"kind":"retry_of","run_id":"run-a1"}],
            "repository":"example/project","issue":"example/project#99",
            "harness":"my-harness@0.3.0","agent_version":"claude-code@2.1.198",
            "model":"example-model","host_alias":"laptop"},
 "rejected":[{"field":"attempt","reason":"not_a_positive_integer"}]}
```

| Field | Meaning | Rule |
|---|---|---|
| `v` | Contract version | `1`. Lines of another version are counted as unsupported and skipped. |
| `source` | Who declared it | `env` (variables seen by `emit`) or `bind` (`tasks bind`). |
| `ts` | When it was recorded | Epoch ms, informational. |
| `context.task_id` | Opaque task id | Required; without a valid one nothing is bound. |
| `context.run_id` | Opaque run id | Optional. |
| `context.attempt` | Attempt number | Integer `1..=10000`. |
| `context.links` | Typed links to other runs | `retry_of`, `handoff_from`, `worker_of`, `child_of` (parent, relation unspecified). |
| `context.repository`, `issue`, `pr` | Opaque references the user declares | Labels (see the validation rules below). |
| `context.harness`, `agent_version`, `model` | Declared version labels | Labels. Not compared with what hooks observe. |
| `context.host_alias` | Short alias the user chooses | Identifier. Never a hostname lookup. |
| `rejected` | Input fields not recorded | Field name and reason only, never the value. |

Validation (a shape check, not a secret scanner):

- Identifiers (`task_id`, `run_id`, link targets, `host_alias`):
  `[A-Za-z0-9][A-Za-z0-9._:-]*`, at most 128 bytes, no `..`. No `/`, so an
  identifier never carries a path.
- Labels (`repository`, `issue`, `pr`, `harness`, `agent_version`, `model`):
  additionally `/ # @ +`, at most 256 bytes, no `//` (so no `scheme://` URL),
  no `..`, and no `@` before the first `/` or before the first `:` (embedded
  userinfo such as `user:secret@host/o/r`, or the scp form `git@host:o/r`).
  A leading `/`, `~` or `.` fails the first-character rule, so a label is
  never an absolute or home-relative path.
- A relative-looking label such as `a/b/c` is accepted, because repository
  labels such as `owner/repo` need `/`. Version labels such as
  `harness@0.3.0` pass because they have no `/` or `:` after the `@`.
- Secrets cannot be detected. The contract states that ids are opaque labels
  the user chooses and must not be secrets.

Three provenance classes stay separate on every record of the view:

- **declared**: the sidecar, recorded as stated after validation. Nobody
  verified it.
- **observed**: from hook events: session id, configured or inferred agent
  identity, event time span, workers from `SubagentStart` (their parent is the
  session, observed).
- **inferred**: #88 repository grouping, labelled `inferred_repository_grouping`
  with `identity: false`.

Event logs, raw logs and `meta.json` are never written by this feature. Schema
version 1 of `AgentEvent` is unchanged, and stores written before #99 read as
before: their sessions have context `none`.

### 2. Binding

- **Environment (opt-in).** `emit` reads `AGENT_WITNESS_TASK_ID`,
  `AGENT_WITNESS_RUN_ID`, `AGENT_WITNESS_ATTEMPT`, `AGENT_WITNESS_RETRY_OF`,
  `AGENT_WITNESS_HANDOFF_FROM`, `AGENT_WITNESS_WORKER_OF`,
  `AGENT_WITNESS_PARENT_RUN`, `AGENT_WITNESS_REPOSITORY`,
  `AGENT_WITNESS_ISSUE`, `AGENT_WITNESS_PR`, `AGENT_WITNESS_HARNESS`,
  `AGENT_WITNESS_AGENT_VERSION`, `AGENT_WITNESS_MODEL` and
  `AGENT_WITNESS_HOST_ALIAS` from its own process environment. A launcher or
  the user's shell sets them before starting the agent. When none is set,
  nothing is written. After the hook record is stored, `emit` appends the
  validated declaration to the session's sidecar, unless an identical `env`
  declaration is already there. An invalid field is dropped and named in
  `rejected`. A failure here is printed and never fails the hook. The sidecar
  is written by the `emit` process itself, after the `watch` daemon
  acknowledged the record or the direct-store fallback wrote it, so the daemon
  protocol is unchanged.
- **Explicit CLI.** `agent-witness tasks bind <full-session-id> --task <id>
  [--run ...] [--attempt N] [--retry-of RUN] [--handoff-from RUN]
  [--worker-of RUN] [--parent-run RUN] [--repository R] [--issue I] [--pr P]
  [--harness H] [--agent-version V] [--model M] [--host-alias A]` covers
  sessions started without the variables. It needs the exact id of a recorded
  session (no prefix, no selector) and refuses the whole declaration if any
  field is invalid. An identical repeat writes nothing.
- No tool is wrapped. Whether Claude Code and Codex pass every variable of the
  launching environment to hook commands was **not verified in a live
  session** (#97). `tasks bind` does not depend on it.
- **Capture profiles (ADR-0007).** Declarations hold validated ids and labels
  only, so they are kept under `minimal` and included in the default
  (minimized) `export` as `task_context`. A declaration never creates a
  session directory, and `prune` removes the sidecar with its session.

### 3. Resolution, conflicts and missing context

Per session, the active declarations are every distinct `env` declaration plus
the latest `bind` declaration. A later bind replaces an earlier one; the number
replaced is reported as `superseded_bindings`. Then:

| Status | Meaning |
|---|---|
| `none` | No declaration. The session belongs to no task. |
| `unreadable` | The sidecar has lines, but none could be read (unparseable or of an unsupported version). Membership is unknown, so the session is listed apart, never with the undeclared sessions. |
| `rejected` | Declarations exist, but none had a valid task id. |
| `declared` | Active declarations agree on every field they share. |
| `conflicting` | They disagree on at least one field. Every value is kept with its sources; the field is left out of the agreed `fields`. |

A conflicting session is listed under every task and run an active declaration
names, marked `conflicting`. A session's links are the union of the active
declarations' links, each with its sources; a run shows only the links declared
together with that task and run, so a conflicting session's links for one run
are never attributed to the other; the same holds for declared attempts.
Unreadable and unsupported sidecar lines are counted, never hidden. A session
whose records or sidecar cannot be read at all is skipped and counted
(`skipped_sessions`), so one bad directory never fails the whole view. Nothing is merged across sessions and nothing is
inferred from timing.

### 4. Read-only view

- `agent-witness tasks [--json]` (`agent-witness.tasks.v1`): one row per
  declared task (runs, sessions, observed agents, conflicting sessions, time
  span), the sessions with context `none` grouped by inferred repository
  (`identity: false`), the `unreadable` and `rejected` sessions, sidecar line
  counts and `skipped_sessions`.
- `agent-witness tasks show <task-id> [--json]` (`agent-witness.task.v1`):
  runs sorted by run id, each with declared attempts, `parent`
  (`declared` from a `worker_of` / `child_of` link, else `unknown`), links with
  where the target run was found (`in_task`, `other_task`, `not_recorded`) and
  member sessions. Each session carries its `aw:v1:<session-id>` reference
  (ADR-0008), its declared, observed and inferred parts. Members that name no
  run are listed under `sessions_without_run`. The task's inferred repository
  groups are listed separately with `identity: false`.

Output is deterministic: tasks and runs sort by id, sessions by first observed
event time then id, and no wall-clock value is printed. The view reads the
store and `.git` on disk (for #88's rules, labelled `inferred_as_of_now`). It
writes nothing. There is no scheduler, task ownership or execution control.

## Defaults chosen, and how to change them

| Default | Why | To change |
|---|---|---|
| Opt-in variables only; no task id is ever derived from a path, branch or time | A guessed id is overclaiming | Add a source and a `source` value |
| `task_id` required to bind | The view is task-centric | Relax `validate`; a run-only declaration then needs a place in the view |
| Later `bind` replaces earlier `bind`; `env` declarations all stay active | A bind is an explicit correction; the environment is what the hooks saw | Change `resolve` |
| Invalid env fields dropped and named; invalid bind refused whole | `emit` must never fail a hook; an interactive command can say no | Same functions |
| Declarations kept under `minimal` and in minimized exports | They are validated, user-chosen labels | Drop the field in `export` / skip in `emit` |
| Sidecar, not an `AgentEvent` field | Keeps hook records verbatim and schema v1 unchanged; works with the daemon unchanged | A later schema version could carry it per event |

## Alternatives

- **Context as a field on every `AgentEvent`.** Would bind each event to what
  the environment said at that moment, but it changes the event shape, needs a
  new envelope for the daemon, and old daemons would drop it silently.
- **Merging sessions by time proximity or shared checkout.** Rejected: proximity
  is not lineage (#99), and #88 grouping is explicitly not identity.
- **Wrapping the agent (`agent-witness run -- claude`).** Rejected for now
  (ADR-0001 scope): the variables can be set by any launcher or shell.
- **Last writer wins for env/bind disagreements.** Rejected: it would hide a
  real disagreement between a launcher and a person.

## Consequences

- Orchestrators can declare lineage and read it back with stable `aw:v1:`
  references, without agent-witness owning the task.
- A declared link is only as true as whoever declared it. The view says
  `declared`, never `verified`.
- A forgotten exported variable binds every later session to that task. The
  binding is visible in `tasks` and can be corrected by `tasks bind` (the
  `env` declaration stays and the session then shows `conflicting`).
- Exported `AGENT_WITNESS_*` variables are inherited by nested agents: a
  `codex exec` launched from a Claude Code Bash call would declare the same
  task and run as its parent, not a `worker_of` link, unless the launcher
  overrides the variables for the child.
- The sidecar's repeat check and append are not atomic, so concurrent hooks
  can write one declaration twice; resolution de-duplicates identical
  declarations.
- Synthetic fixture only (`tests/fixtures/task-lineage/`); environment
  propagation into hooks needs live validation (#97).
- New CLI surface (`tasks`, `tasks show`, `tasks bind`) and a new sidecar need
  maintainer review.
