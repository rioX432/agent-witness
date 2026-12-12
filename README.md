# agent-witness

[![CI](https://github.com/rioX432/agent-witness/actions/workflows/ci.yml/badge.svg)](https://github.com/rioX432/agent-witness/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/rioX432/agent-witness)](https://github.com/rioX432/agent-witness/releases)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE-MIT)

> The local-first evidence trail for AI coding agents — inspect what was recorded, not just what the agent said it did.

Your agent reports "done — tests pass, refactor complete." `agent-witness` records
the tool calls, commands and outcomes its supported sources expose, so you can
compare that claim against the record instead of taking it on trust. Missing or
unknown evidence stays missing or unknown. And `digest` rolls every session into a per-project **delegation ledger**
with token totals, so you can see where your agent time and quota actually went.

`agent-witness init`, use Claude Code as usual, then `agent-witness report` for a
shareable audit of one session, or `agent-witness digest` for the ledger across all of
them. `agent-witness show` replays any session as a TUI timeline.

**We record what we saw, not what we guess** — every event is labeled
`direct | observed | inferred`. Observation only: not a sandbox, not a security
boundary (see SECURITY.md). How strong each of these claims is, and what the
local store holds: [docs/claims.md](docs/claims.md).

**Status**: pre-v0.1, building in public. Latest release: [v0.0.8](https://github.com/rioX432/agent-witness/releases/tag/v0.0.8) (2026-11-15). Claude Code and Codex hook recording are supported; Codex exit codes and usage have gaps. See the [roadmap](docs/ROADMAP.md) for the proposed evidence-infrastructure direction and release gates. Planned features are not shipped features.

## Quick Start

```bash
agent-witness init            # register Claude Code hooks (once)
agent-witness init --codex    # optional: register Codex hooks
# ... use the configured agent as usual ...

agent-witness show            # replay the latest session for this directory
agent-witness report          # print a shareable markdown audit of it
```

> **Upgrading?** Re-run `agent-witness init` after updating. Earlier releases
> registered fewer hook events; re-running init adds the newer ones
> (`SessionStart`, `UserPromptSubmit`, `SessionEnd`) so prompts, live-session
> detection, and direct session-end observation work. It is idempotent and
> keeps a timestamped backup.

No session id required: with no argument, `show` and `report` open the latest
session recorded from the current directory (falling back to the globally latest
session, with a note, when this directory has none). When you do want a specific
one, pass a selector:

```bash
agent-witness show @last          # most recent session (any directory)
agent-witness show @2             # the one before that
agent-witness show @project:avvy  # latest session whose cwd matches "avvy"
agent-witness show @live:1        # the most recent still-running session
agent-witness show 9f8c           # unique session-id prefix
agent-witness show --pick         # choose from an interactive list, then drill in
agent-witness show --follow       # live-tail the timeline as new events land
agent-witness ls                  # list every recorded session (STATE = live/idle)
agent-witness ls --live           # only the sessions running right now
agent-witness top                 # htop-like live view of every running session
```

- Observation only — this is not a sandbox and not a security boundary (see SECURITY.md)
- Every event is labeled `direct | observed | inferred` — we record what we saw, not what we guess
- Interop (experimental): `export --format otlp-json` writes an offline OpenTelemetry traces file; Agent Trace line attribution is not supported ([mapping](docs/interop/otel-mapping.md))

## Ask your agent: the `/witness` skill

`init` also installs a `/witness` skill (`~/.claude/skills/witness/`), so you
can query the audit record without leaving a Claude Code session:

```
/witness                 # what did this directory's latest session do?
/witness @project:avvy   # summarize another project's latest session
```

Under the hood the skill just runs `agent-witness report` and summarizes the
output. **Trust boundary:** this is a convenience view, not the trusted read
path — the agent summarizing the record is the same kind of agent the record
observes. For incident review (e.g. suspected prompt injection), don't rely on
an agent narrating its own audit trail: open the record directly with
`agent-witness show` / `agent-witness report` in your own terminal.
`init --remove` uninstalls the skill together with the hooks; a foreign file at
that path is never touched.

## Always-on visibility: the recording statusline

```bash
agent-witness init --statusline    # opt-in: show recording state in Claude Code's status line
```

Claude Code's status line then carries a live segment for the session you are
in: `● witness 42ev` while events are landing, and — the part that matters —
`○ witness not recording` when they are not. A silently broken hook setup
becomes visible instead of discovered weeks later.

Already have a statusLine command? It is **wrapped, not replaced**: your
command keeps rendering first (`your-segment | ● witness 42ev`), its original
definition is preserved verbatim inside the wrapper, and `init --remove`
restores it exactly. A statusLine shape agent-witness doesn't recognize is
left untouched with a warning — never clobbered.

## Live sessions: the live end of the audit trail

`top` and `show --follow` are the *now* end of the same audit record `show`/`report`
replay after the fact — not a separate telemetry product.

```bash
agent-witness top             # resident view of live sessions; Enter drills into one, q quits
agent-witness show --follow   # tail one session's timeline (unifies with the in-TUI `f` toggle)
```

A session is **live** when it has started, its last event is not a `Stop` or
`SessionEnd` (it is mid-turn), and that event is within a recency window
(default 5 min, `--window <seconds>`). Claude Code's `Stop` hook fires at the
end of *every* assistant turn — not at session end — so a live session between
turns reads as idle and flips back to live the moment its next turn begins. A
recorded `SessionEnd` is *direct* observation: the session reads idle
immediately, no window wait (and a resumed session flips back to live with its
next event). Sessions that crash without a `SessionEnd` still fall back to
window inference — a crashed agent reads as live until its window lapses, then
flips to idle. We label that honestly rather than claim certainty (ADR-0002).

**Positioning vs. abtop and usage dashboards:** `top`
answers "what are my agents *doing* right now?" — project, the tool currently
running, last activity, elapsed, event count. It is **not** a usage/cost meter.
Live token/spend metering is deliberately out of scope for `top`; retrospective
usage totals are available in `digest` when a usage sidecar exists.

**Watching several sessions at once?** agent-witness has no in-app split pane (a
deliberate cut). Use an external multiplexer — tile `show --follow` panes in Cmux
or tmux. Recipe: [`docs/recipes/cmux.md`](docs/recipes/cmux.md).

## Is it recording? `doctor`

```bash
agent-witness doctor          # read-only capture-health check
agent-witness doctor --json   # same facts, machine-readable
```

`doctor` reads the Claude Code and Codex hook configuration, the session store
and the daemon socket, and changes nothing. It shows which config files were
read, which hook events have an agent-witness handler, the store location and
ingest mode, the last event overall and per agent, unmapped hook names and
corrupt lines, and per-event coverage in five states: `observed`,
`not_observed`, `not_configured`, `unsupported`, `unknown`. Coverage is given as
counts with their denominator, never as a percentage. Each problem gets a
remediation line, such as "run `agent-witness init --codex`". It prints no
event content.

A session that reported a wait and then went silent for 30 minutes shows
`stale_wait:permission` or `stale_wait:input`. That label is inferred: the
session still counts as waiting, and agent-witness never reports a process as
dead because it went quiet. `ls --json` and `report --json` also carry a
`recording_gaps` object: error events, tool calls without a result, possible
duplicate deliveries, a trailing wait. Details, the robustness audit and what
is not yet verified: [docs/capture-health.md](docs/capture-health.md).

## How it works

Configured Claude Code and Codex hooks pipe supported events into
`agent-witness emit`, which forwards it to a unix socket — or, when no daemon is
running, writes straight to the JSONL store. **No daemon required**; `agent-witness
watch` is optional. The raw hook payload is preserved alongside normalized events, except for
explicitly disclosed omissions (e.g. waiting/permission signal text). Local raw
records can contain secrets, and are not tamper-proof. See [SECURITY.md](SECURITY.md).
A hook-reported `direct` event is not independent verification of side effects.

A best-effort transcript adapter fills in what hooks never surface (assistant
prose between tool calls) as `observed`-attribution events — disable with
`--no-transcript` for a hooks-only canonical record. Details: [ARCHITECTURE.md](ARCHITECTURE.md).

For Codex, an opt-in rollout adapter (`emit --agent codex --codex-rollout`, and
`watch --codex-rollout` if you run the daemon, whose flags win when it is up) reads
the session's rollout file (the hook's `transcript_path`) for structured exit
codes, model, token usage and aborted turns. Exit codes are shown beside the
hook status, e.g. `completed (exit 1, observed from rollout)`, and never
rewrite it; text-only tool output stays `exit unknown`. No prompt, reasoning or
command output is copied. It is off by default because it has only been tested
against synthetic fixtures. Details: [docs/codex-rollout.md](docs/codex-rollout.md).

## Privacy, disk usage and sharing

```bash
agent-witness capture                  # show the effective capture profile
agent-witness capture minimal          # opt in: store allowlisted metadata only
agent-witness prune                    # disk usage (raw / events / sidecars)
agent-witness prune --older-than 30d   # dry run: what would be deleted, bytes reclaimed
agent-witness prune --older-than 30d --yes   # actually delete
agent-witness export @last > s.json    # content-minimized JSON; --full opts in to everything
agent-witness export @last --format otlp-json > s.otlp.jsonl   # OpenTelemetry traces (OTLP/JSON line)
```

- **Capture profiles.** `full` (the default, unchanged behavior) stores hook
  payloads as received. `minimal` keeps only an allowlist of metadata (event
  kind, ids, tool name, cwd, file paths a tool names, timing and status flags)
  and omits prompts, other tool input, tool output, error text, final messages
  and transcript prose; every record says it was minimized and names what was
  omitted. `AGENT_WITNESS_CAPTURE=full|minimal` overrides the setting. With
  `minimal`, flags, test detection and the claim panel have no command text or
  final message to work with, and reports say so.
- **Permissions.** New store directories and files are owner-only (`0700` /
  `0600`) on Unix. Files from before this change keep their mode; tighten them
  with `chmod -R go-rwx ~/.agent-witness` if you want.
- **Retention.** Nothing is deleted automatically. `prune` never deletes a
  session that looks active and only deletes with `--yes`.
- **Sharing.** `export` writes to stdout and uploads nothing. `report` of a
  `full` session still shows commands, prompts and the final message.
- **OpenTelemetry (experimental).** `export --format otlp-json` prints one
  OTLP/JSON traces line (OTLP file-exporter format): a session span,
  `execute_tool` spans paired by `tool_use_id`, and `invoke_agent` spans for
  recorded subagents, nested only where the hook carried the worker's
  `agent_id`. No model spans, tokens or unrecorded durations; an unobserved
  result stays `UNSET` with `aw.outcome=unknown`. Ids are deterministic, so a
  re-export deduplicates. The default carries ids and names only (not even
  paths); `--full` adds tool arguments and results. There is no network
  exporter. Mapping, pinned spec versions and what is lost:
  [docs/interop/otel-mapping.md](docs/interop/otel-mapping.md),
  [ADR-0011](docs/adr/0011-otel-interop-export-first.md).

Minimization is an allowlist, not a secret scanner, and not a guarantee: kept
paths can still be sensitive, and anything running as your user can read or
change the store. Threat model and defaults: [ADR-0007](docs/adr/0007-capture-profiles-retention-export.md).

## Flagged commands

`report` surfaces a **Flagged commands** section for recorded shell commands
whose *class* is destructive — `rm -rf` on a home/root path, `git push --force`,
`git clean -fd`, `git reset --hard`, `chmod -R 777`, `dd of=/dev/…`, `mkfs` on a
device, and `curl … | sh`. Each flag carries a severity (`critical` / `warning`)
and a one-line description of the command class.

**What a flag is — and is not.** A flag says *this command's class is
destructive*. It makes **no claim** about intent, maliciousness, outcome, or
whether any damage occurred. Read it as "worth a second look", not "this did
harm".

**Coverage gap (documented, not papered over).** Matching is a best-effort,
token-based check over the recorded command text, so it is deliberately narrow
and evadable:

- It is **blind to side effects inside a script** — `Bash("deploy.sh")` is
  recorded by its command line only; what runs *inside* it is never observed.
- Only the **catastrophic `rm -rf` home/root form** is flagged (`~/`, `/`,
  `$HOME`, …). Scoped or relative deletes like `rm -rf ./node_modules` or
  `rm -rf ~/project/build` are intentionally **not** flagged, to keep false
  positives near zero.
- Quoting, heredocs, aliases, and obfuscation can evade it. This is not a
  security boundary and makes no "we catch everything" claim (see SECURITY.md).

## Claim vs reality: `report`'s final-message panel

When the agent ends with "done — tests pass", `report` puts that verbatim final
message beside the recorded execution facts, so you can check the claim against
the record:

- the agent's **final message**, shown verbatim (the last `Stop` hook's
  `last_assistant_message`);
- **test/build/lint commands** that were recorded, with statuses including
  `ok`, `failed`, `interrupted`, `completed (exit unknown)`, and `no-result`;
- a count of **unpaired calls** (`no-result`) — outcome not observed, never
  silently treated as failure or success. Codex completion hooks alone do not
  establish exit success; real-session validation of newer failure/waiting hooks
  remains open (#97);
- **test files** written or edited (by path heuristic);
- neutral **notes** that point at a tension without judging it — e.g. "the final
  message mentions tests, but no test-like command was recorded."

**It shows the record; it does not judge the claim (deliberately).** The section
never says the message is false, contradicted, or that the agent lied — that
verdict would be exactly the overclaim the whole tool refuses (ADR-0002). Success
recorded with no evidence is not the same as failure. The panel is a filtered
few-line slice, not the raw timeline; reading the contrast is yours, and triage at
scale belongs to a future agent layer, never the CLI. Design:
[ADR-0005](docs/adr/0005-claim-vs-reality-verification.md).

## Capability inventory: configured vs used

`inventory` accounts for your agent's **attack surface**: what MCP servers and
skills are *configured and reachable* versus what your sessions *actually
invoked*, plus the diff.

```bash
agent-witness inventory              # markdown, over all recorded history
agent-witness inventory --since 30d  # only count usage in the last 30 days
agent-witness inventory --json       # same data, machine-readable
```

It reads three configured MCP sources, source-tagged so you can see exactly
where a capability comes from:

1. `~/.claude.json` → `.mcpServers` (user-global)
2. `~/.claude.json` → `.projects[<cwd>].mcpServers` (per-project, this directory)
3. `<cwd>/.mcp.json` → `.mcpServers` (checked-in project file)

Configured skills are the immediate subdirectories containing a `SKILL.md` under
`~/.claude/skills/` (user) and `<cwd>/.claude/skills/` (project). The **used**
side aggregates `mcp__<server>__<tool>` and `Skill` tool calls from the recorded
store, with a per-item call count and last-used time.

**Honest time base — the two sides are never conflated.** *Configured* is a
snapshot read from your config files **at the moment you run the command**;
*used* is observed `ToolCall` evidence over a window (`[since, now]`, or all
recorded history without `--since`). The output states both explicitly. The diff
labels stay factual — "configured now, not observed used in `<window>`" and
"observed used in `<window>`, not configured now" — never a bare "unused". Each
configured source carries a read status (`read` / `missing` / `unreadable` /
`parse failed`), and the report is flagged `partial` if any source could not be
read, so an unreadable config never silently looks like "nothing configured".

**Gaps (documented, not papered over).**

- **MCP config values are never read** — only server *names* (the object keys).
  `~/.claude.json` holds env vars and tokens in the server values; those are
  never read, retained, serialized, or printed.
- **Plugin-provided skills** (via `enabledPlugins`) are not enumerated.
- **Used-but-not-configured is a neutral fact, not "misconfigured".** Dynamic /
  UUID-named or claude.ai-connected servers, and servers whose config was since
  removed, legitimately show up as observed-used without a current config entry.
- Nothing here is written to the store: `inventory` reads config files
  ephemerally and computes the report — configured state is never recorded as a
  session event.

## Your AI delegation ledger: `digest`

`digest` answers a question the raw record can't at a glance — *what did I delegate
to my agents today / this week, per repository?* It aggregates **every recorded
session** in a time window, groups them by repository and then by task
(checkout), and prints one shareable markdown (or `--json`) ledger.

```bash
agent-witness digest              # all recorded history
agent-witness digest --today      # sessions started in the current UTC calendar day
agent-witness digest --week       # last 7 UTC calendar days, including today
agent-witness digest --today --tz Asia/Tokyo   # calendar day in an IANA time zone
agent-witness digest --week --local            # calendar days in the system time zone
agent-witness digest --since 72h  # relative look-back (s/m/h/d/w)
agent-witness digest --json       # same data, machine-readable
```

Each repository section lists its tasks. A task is one checkout: the main
checkout, a `git worktree`, or a Claude Code worktree under `.claude/worktrees/`.
Worktrees and subdirectories of a repository are grouped under it, and two
repositories with the same directory name stay separate (they are keyed by full
path). Each task reports session count and summed duration, user prompts,
tool calls, distinct files touched, Bash commands, destructive-class command-flag
counts by severity, recorded test/build/lint command counts with their observed
status (`ok` / `failed` / `no-result` — the cross-session roll-up of the
[claim-vs-reality](#claim-vs-reality-reports-final-message-panel) facts), and
per-model token totals. The window flags are mutually exclusive; the header
states the exact bounds (e.g. `UTC today, 2026-07-11 00:00:00Z to 2026-07-11
14:32:10Z`, or with `--tz Asia/Tokyo`, `today in Asia/Tokyo, 2026-07-11 00:00:00
+09:00 to 2026-07-11 23:32:10 +09:00`). `--tz` and `--local` cannot be combined;
an unknown zone name is an error, not a silent fallback to UTC.

To stay fast on large stores, `digest` keeps a derived `summary.json` per session
and re-reads a session's `events.jsonl` only when that sidecar is missing, from
another version, or no longer matches the log on disk; the first run on an older
store rebuilds them. The output is the same either way.

**Facts only — judgments live elsewhere (deliberately).** The digest reports
counts, durations, and token totals and makes **no** claim about efficiency,
model choice, or command safety. Command-flag counts are pattern-matcher hits,
not verdicts (see [Flagged commands](#flagged-commands)). This boundary is
intentional: waste/oversized-model judgments belong to a future scheduled-audit
agent layer, never the CLI (see NON-GOALS.md).

**Honest time base and honest gaps.**

- **UTC calendar windows unless you name a zone.** `--today` / `--week` use UTC
  day boundaries by default, so the same command is deterministic regardless of
  where you run it. With `--tz <IANA name>` or `--local` the day boundaries are
  computed in that zone (including across DST changes) and the header and JSON
  `window.time_zone` / `window.local` state the zone and offset-bearing bounds.
  `--since` and the default all-history window are not affected by the zone.
- **Included by session start, whole totals counted.** A session is included when
  its *start* falls inside the window; its entire totals are then counted. Usage
  sidecars are per-session and cannot be sliced to a sub-window, so a long
  session that merely *touched* the window is not partially attributed.
- **Usage unavailable is not zero.** A session with no `usage.json` sidecar is
  counted as "usage unavailable" and contributes **zero** to token totals — a
  state kept distinct from a session that genuinely used zero tokens.
- **User prompts only.** The prompt count includes only hook-sourced prompts; the
  transcript adapter's `Prompt` events (assistant prose) are excluded.
- **Attribution is disclosed.** A session is grouped by its **first** observed
  cwd; sessions that span several directories are counted in `multi_cwd_sessions`
  (never silently attributed), a session with no observed cwd lands in the
  `unknown project` bucket, and skipped corrupt lines are surfaced.
- **Repository grouping says how it was decided.** Each task carries its grouping
  basis. A Claude Code worktree path (`…/.claude/worktrees/<id>`) is read from the
  recorded cwd alone. Anything else is resolved by reading `.git` on disk *when
  the digest runs*, and is marked "inferred (as of now)": a checkout that was
  moved or removed since the session falls back to its recorded cwd. Branches are
  not used, because hooks do not record them. A task is a checkout, not a unit
  of work: two pieces of work done in the same checkout share one task (when
  two agents ran in one checkout, each agent's sessions are listed, and counted,
  as a separate task). Worktrees of a bare repository group under it too (via
  git's `commondir`). The
  JSON keeps the old per-cwd `projects` list next to the new `repositories` list.

**Interventions and waits.** Each task, repository and agent, and the overall
totals, list the recorded intervention facts: prompts after each session's
first, interrupts, permission requests, automatic denials (Claude Code
auto-mode `PermissionDenied`), permission-prompt and input notifications, wait
episodes and `AskUserQuestion` call-to-result gaps. Defaults, chosen to be easy
to change later:

- Every number counts recorded hook events. A prompt after the first is a
  recorded `UserPromptSubmit`; whether a person typed it is not recorded.
- Permission-prompt notifications are shown beside permission requests and
  never added to them, because both can describe the same dialog.
- A wait starts at a permission request or a waiting notification and ends at
  the next event that changes activity. Wait and question times are
  receive-time differences between hook events, not how long a person took.
  Each figure states how many times are known and how many are unknown; a
  trailing wait silent for 30 minutes is labelled `stale_wait` (inferred).
- Worker (subagent) events are counted once, as workers, inside the session
  that recorded them. Repository, agent and overall figures are sums of task
  figures, and the JSON carries `aw:v1:` references per task.

**Final message vs recorded checks.** A list of sessions whose stored final
message mentions tests or builds (words starting with `test`, `build`,
`compil`, or `built`) while no test-like command with an `ok` or `completed`
result was recorded. Each line restates the message and the record; it is not a
verdict, and a missing check is not a failure. Sessions whose final message
the minimal capture profile omitted are counted and named, not listed.

**One task: `digest --task <name>`.**

```bash
agent-witness digest --task fix-login                       # every session of one task, in time order
agent-witness digest --task fix-login --with-final-messages # include each session's final message
agent-witness digest --task wt-42 --week --json             # window flags apply too
```

Sessions are selected by a declared task id ([`task_context`](#task-and-run-lineage-tasks)) when any
session declares that name; otherwise by the inferred checkout grouping (the
full checkout path, or a task display name that matches exactly one checkout),
which is labelled inferred and is not task identity. Each session shows its
agent, test-like commands with their recorded status, intervention facts and
the counts of recorded `gh pr create` and `git push` commands — recorded
commands, not proof that a pull request or push exists. Final messages are
omitted unless `--with-final-messages` is passed.

`--today` / `--week` / `--since` keep the sessions that started in the window,
as in the main digest (a session with an unknown start is outside every
window). The report states the window and its zone, and how many of the task's
sessions it left out; `--tz` / `--local` set the zone its times are shown in.
When the name is a declared task id but none of its sessions started in the
window, the command says so and fails instead of falling back to checkout
matching.

## Checking an audit's citations: `check-citations`

When an agent writes an audit (for example the
[scheduled weekly audit](docs/recipes/scheduled-audit.md)), it can cite the
evidence it relies on with a versioned reference. `check-citations` then checks,
for each citation, whether that evidence exists in your local store:

```text
aw:v1:<session-id>                          a whole session
aw:v1:<session-id>#raw-12                   one event, by its raw_event_ref
aw:v1:<session-id>#raw-3..raw-9             an explicit event range
aw:v1:<session-id>@2026-12-01T23:50:00+09:00/2026-12-02T00:20:00+09:00
```

```bash
agent-witness check-citations audit.md          # one line per citation
agent-witness check-citations audit.md --json   # same data, machine-readable
```

Session ids are full ids, never prefixes. `report --json` gives each session's
`session_ref` and each timeline row's `evidence_ref`, ready to cite. A time range
needs an explicit offset (`Z` or `+09:00`) and resolves when it falls inside the
session's recorded span. Each citation gets one status: `resolves`,
`missing_session`, `missing_event`, `out_of_range`, `ambiguous`, `corrupt` or
`malformed`. Exit code `0` means every citation resolves (or there are none), `1`
means at least one does not, and `2` means the check could not run. The check is
read-only and never prints event content.

Citations inside fenced code blocks (```` ``` ```` or `~~~`) are not checked, so
check output pasted into the report inside a fence is not counted again; inline
code such as `` `aw:v1:<id>` `` is checked. A citation glued to an ASCII word
(`IDaw:v1:<id>`) is reported as `malformed` rather than skipped.

It checks existence only. A resolving citation does not make the sentence citing
it true, and prose without a citation is not checked. See
[ADR-0008](docs/adr/0008-citation-references.md).

## Task and run lineage: `tasks`

A session is not a task. When one piece of work spans worktrees, a retry, a
handoff from Claude Code to Codex or a worker, you (or your launcher) can
declare it, and agent-witness records the declaration next to the session.
Nothing is inferred from timing, and a session without a declaration belongs to
no task.

```bash
# Opt in by setting variables before you start the agent; emit records them.
export AGENT_WITNESS_TASK_ID=task-0001 AGENT_WITNESS_RUN_ID=run-a2 \
       AGENT_WITNESS_ATTEMPT=2 AGENT_WITNESS_RETRY_OF=run-a1
claude

# Or bind a recorded session afterwards (full session id only).
agent-witness tasks bind <session-id> --task task-0001 --run run-b1 --handoff-from run-a2

agent-witness tasks                     # declared tasks; undeclared sessions are counted
agent-witness tasks show task-0001 --json
```

Other variables: `AGENT_WITNESS_HANDOFF_FROM`, `AGENT_WITNESS_WORKER_OF`,
`AGENT_WITNESS_PARENT_RUN`, `AGENT_WITNESS_REPOSITORY`, `AGENT_WITNESS_ISSUE`,
`AGENT_WITNESS_PR`, `AGENT_WITNESS_HARNESS`, `AGENT_WITNESS_AGENT_VERSION`,
`AGENT_WITNESS_MODEL`, `AGENT_WITNESS_HOST_ALIAS`. Ids allow `[A-Za-z0-9._:-]`
(128 bytes); references and version labels also allow `/ # @ +` (256 bytes).
Absolute and home paths, `..`, `//` URLs and embedded userinfo (`user@host:`,
`user:token@host/`) are rejected, so use `owner/repo#99`, not a URL. This is a
shape check, not a secret scanner: a relative label such as `a/b/c` is
accepted. Don't put secrets in them: they are labels and are kept in minimized
exports. Unset the
variables when the task is done, or every later session is bound to it.

The view keeps three kinds of fact apart: **declared** (what the variables or
`bind` said, recorded as stated, not verified), **observed** (what hooks
reported, such as the agent and subagent workers) and **inferred** (repository
grouping from `digest`, labelled and never used as task identity). If the
environment and `bind` disagree, both values are kept and the session is shown
as `conflicting`. Each session carries its `aw:v1:<session-id>` reference.
Whether Claude Code and Codex pass your shell's variables to hook commands has
not been checked in a live session yet (#97); `tasks bind` works either way.
See [ADR-0010](docs/adr/0010-task-run-lineage.md).

## Revision-bound evidence: `evidence` (experimental)

`evidence` puts what is known about a task's checks into one read-only bundle,
bound to the repository revision it describes. You declare the acceptance
criteria and the checks that prove them; agent-witness lines up the recorded
runs and any external results (a CI run, a verifier's re-run) against the
revision **as it is when the bundle is built**, and says which evidence is for
that revision.

```bash
agent-witness evidence task:task-0001 --criteria criteria.json \
    --attestations ci.jsonl --artifact target/report.txt --repo . # Markdown
agent-witness evidence <session> --repo . --json > bundle.json    # same data
agent-witness evidence revision --repo . --json                   # fingerprint of this working tree

# A verifier or CI appends a typed result for the exact revision it checked:
agent-witness evidence attest --check unit --result passed \
    --source-kind ci --source-id github-actions/run-123 --repo . >> ci.jsonl

agent-witness evidence verify bundle.json --root . --expect-head sha256:...
```

The criteria file (`agent-witness.criteria.v0`) lists criteria ids, the check
ids each needs, optional exact commands for those checks, and artifact paths.
Criteria are never inferred. Each check gets one status: `matching`,
`stale_revision`, `mismatch`, `missing` or `unknown`, with a reason code:

- A run the hooks recorded carries no revision, so it is never `matching`. It
  is `stale_revision` when a recorded edit followed it, otherwise `unknown`.
  An exit code of 0 (from the Codex rollout) is kept with its source and is
  never a pass.
- Only an attestation for exactly the bundle's revision (commit, tree or
  working-tree digest; a dirty tree needs the digest) makes a check `matching`
  (passed) or `mismatch` (failed or error). Attestations are read as data and
  never executed; their source kind and id are declared by whoever wrote them,
  not authenticated.
- Claims are the agent's final messages, kept by reference and digest; their
  `aw:v1:` citations are checked like `check-citations`.

Git runs only in the directory you pass as `--repo`, never in a directory taken
from the record (such as a session's cwd). It runs with that repository's own
configuration, exactly as when you run git there, and some of that
configuration can execute commands (clean filters, for example), so name only a
repository you trust. Without `--repo`, no git process starts and the revision
is `unavailable` (`repo_not_specified`), so no attestation can be `matching`;
the sessions' recorded cwd is printed on stderr as a hint only.

The default bundle holds ids, references, statuses, times, counts and digests:
no prompt, command text, command output, final-message text or artifact
content (`--full` adds the final message only). Every section is anchored in an
unsigned hash chain (`aw-chain-v0`). `evidence verify` checks offline that the
chain is intact, that the notice and threat-model text are unchanged, that
recorded reference statuses and events prefixes still hold and, with `--root`, that artifacts still have their digests. Exit `0`:
consistent; `1`: inconsistent; `2`: could not run. The chain detects a changed
bundle and, against a head published elsewhere, a regenerated one; it does not
detect omitted actions or tampering by a process running as you. Nothing is
uploaded or enforced. Sample output:
[`docs/evidence/sample-bundle.md`](docs/evidence/sample-bundle.md). See
[ADR-0012](docs/adr/0012-revision-bound-evidence-bundles.md).

## Install

```bash
# Homebrew (macOS / Linuxbrew)
brew install rioX432/tap/agent-witness

# cargo-binstall (prebuilt binary, no compile)
cargo binstall agent-witness

# Shell installer (downloads the right prebuilt archive)
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/rioX432/agent-witness/releases/latest/download/agent-witness-installer.sh | sh

# cargo (build from source)
cargo install agent-witness

# Manual download
# Grab the archive for your platform from the GitHub Releases page and extract
# `agent-witness` onto your PATH. Each archive ships a .sha256 checksum:
#   https://github.com/rioX432/agent-witness/releases
```

Prebuilt binaries are published for macOS (arm64, x86_64) and Linux (x86_64, arm64).

## v0.1 scope

Reliable Claude Code/Codex capture and replay; local privacy, bounded storage,
fast repository/task-oriented facts, and documented coverage. The existing TUI,
JSON/Markdown reports and digest remain the daily surfaces. See
[docs/ROADMAP.md](docs/ROADMAP.md) for prioritized issues, explicit gates and
later research (task/run identity, revision-bound evidence, interoperability).
See [NON-GOALS.md](NON-GOALS.md) for scope boundaries.

## Documentation

- [docs/ROADMAP.md](docs/ROADMAP.md) — direction, release gates, issue map
- [2026-12 research brief](docs/research/2026-12-05-agentic-engineering-evidence.md) — external research and design implications
- [docs/capture-health.md](docs/capture-health.md) — `doctor`, coverage states, recording gaps, unverified items
- [ARCHITECTURE.md](ARCHITECTURE.md) — event flow, workspace layout, honesty invariants
- [CHANGELOG.md](CHANGELOG.md) — release history
- [CONTRIBUTING.md](CONTRIBUTING.md) — dev setup, conventions, fixture rules
- [SECURITY.md](SECURITY.md) — what this tool is *not* (a security boundary)
- [NON-GOALS.md](NON-GOALS.md) — deliberate scope cuts
- [docs/adr/](docs/adr/) — architecture decision records
