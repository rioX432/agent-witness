# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

Re-run `agent-witness init` after upgrading so Claude Code registers the subagent hooks.

### Added
- `digest` intervention and wait facts per task, repository, agent and overall: prompts after each session's first, interrupts, permission requests, automatic denials, permission-prompt and input notifications (shown, never summed with requests), permission and input wait episodes and `AskUserQuestion` call-to-result gaps, with known/unknown counts for every time and trailing silent waits labelled `stale_wait` (inferred). Times are receive-time differences between hook events; human presence is not observed. Worker events are counted once, as workers, and roll-ups are sums of task figures. JSON carries `aw:v1:` references per task. A new "Final message vs recorded checks" section restates sessions whose stored final message mentions tests or builds while no test-like command with an `ok` or `completed` result was recorded (not a verdict) and counts sessions whose final message the minimal profile omitted. `digest --task <name> [--with-final-messages]` lists every session of one task in time order, selected by declared task id first and otherwise by the inferred checkout grouping (labelled), with test-like command outcomes and counts of recorded `gh pr create` / `git push` commands; final messages only with the flag. `SUMMARY_VERSION` is 2, so the first run rebuilds `summary.json` sidecars. Additive JSON fields only (#89)
- Declared task/run lineage (`task_context` v1). Set `AGENT_WITNESS_TASK_ID`, `AGENT_WITNESS_RUN_ID`, `AGENT_WITNESS_ATTEMPT`, link variables (`AGENT_WITNESS_RETRY_OF`, `AGENT_WITNESS_HANDOFF_FROM`, `AGENT_WITNESS_WORKER_OF`, `AGENT_WITNESS_PARENT_RUN`) and optional references and labels before starting an agent, and `emit` appends the validated declaration to the session's new `task-context.jsonl` sidecar; or declare it afterwards with `agent-witness tasks bind <session-id> --task <id> ...`. Ids and labels are validated (no paths, URLs or `..`), and rejected fields are named without their values. `agent-witness tasks [--json]` and `tasks show <task-id> [--json]` give a read-only, deterministic view of runs, attempts, typed links, member sessions with `aw:v1:` references, observed subagents and inferred repository grouping (labelled, never identity). Env/bind disagreements are reported as `conflicting` with every value; sessions without a declaration are `none` and join no task. Event records, raw records and schema version 1 are unchanged, and `export` includes the declarations, also when minimized. Environment propagation into hook commands is not yet verified live (#97). Proposed in ADR-0010 (#99)
- `agent-witness export [session] --format otlp-json` (experimental): one session as an OpenTelemetry traces document, written as one OTLP/JSON `TracesData` line (OTLP file-exporter format) on stdout. It holds a session span, `execute_tool` spans paired by `tool_use_id`, and `invoke_agent` spans for recorded subagents, using the GenAI semantic conventions (`semantic-conventions-genai` v0.1.0, Development) where hooks record the value. Tool spans nest under a worker only when their hook carried its `agent_id`. No model spans, tokens or unrecorded durations; an unobserved result stays `UNSET` with `aw.outcome=unknown`, and only a reported failure is `ERROR`. Each span cites its events (`aw.evidence_ref`, ADR-0008) and keeps their attribution. Trace and span ids are derived from the session id and `raw_event_ref` (FNV-1a), so re-exports are identical and deduplicate. By default payloads are reduced to `minimal-v1` and only ids and names are mapped (no paths or cwd); `--full` adds tool arguments, results and payloads. No network exporter. Mapping, pinned spec versions, losses, the Agent Trace gap matrix and native-OTel import notes: `docs/interop/otel-mapping.md`. ADR-0011 (proposed): export first; production exporters, native OTel import, OTel-based agent adapters and Agent Trace export are no-go for now (#101)
- Capture profiles: `full` (default, unchanged) and opt-in `minimal`, which stores only allowlisted metadata (event kind, ids, tool name, cwd, `tool_input` file paths, timing and status flags) and omits prompts, other tool input, tool output, error text, final messages and transcript prose from raw and normalized records. Minimized raw records carry `capture: "minimal-v1"` and `omitted_fields`; minimized events carry `payload.capture`. Set with `agent-witness capture <full|minimal>` (writes `~/.agent-witness/config.json`) or `AGENT_WITNESS_CAPTURE`; an unreadable config or unknown value fails closed to `minimal`. With a non-`full` profile `emit` writes the store directly and never forwards to `watch`. Reports show `(omitted by minimal capture)` and a disclaimer line for minimized events. Records written before this read unchanged. Minimization is best effort, not a guarantee (#98)
- `agent-witness prune`: store disk usage split into raw, events and meta + sidecars; `--older-than <age>` selects sessions by last activity as a dry run; `--yes` deletes them with their sidecars. Sessions inferred active are never deleted, and liveness is re-checked before each deletion. A session is renamed into `~/.agent-witness/prune-trash/` before it is deleted, so an interrupted prune leaves the store readable and the next `--yes` purges the leftovers. There is still no automatic retention. On a synthetic 1,000-session store (40 turns, 2 KiB tool responses; 4 vCPU Xeon 2.1 GHz, ext4), a 30-day prune selecting 250 sessions took the store from 197.2 MiB to 147.9 MiB (planning 0.41 s, deletion 0.23 s). Reproduce with `cargo run --release -p agent-witness --example prune_demo` (#98)
- `agent-witness export [session]`: one session as JSON on stdout, reduced to the `minimal-v1` allowlist by default whatever profile recorded it; `--full` opts in to full payloads and raw records. Nothing is uploaded (#98)
- ADR-0007 documents the threat model (no security boundary; same-user processes can read and modify records; redaction is best effort), the chosen defaults and the migration plan; `docs/claims.md` gains a privacy, retention and export section and an updated data inventory (#98)
- `check-citations <file> [--json]` checks that every evidence citation in a markdown file exists in the local store. The citation form is `aw:v1:<full-session-id>`, optionally with `#<raw_event_ref>`, an explicit `#<ref>..<ref>` range, or `@<start>/<end>` (RFC 3339 with an explicit offset). Each citation gets a status (`resolves`, `missing_session`, `missing_event`, `out_of_range`, `ambiguous`, `corrupt`, `malformed`) and a reason code. Exit 0 when all resolve or there are none, 1 when any does not, 2 when the check cannot run. Read-only, and diagnostics never print event content. It checks existence only, never whether the citing sentence is true. `report --json` adds `session_ref` and a per-row `evidence_ref` to cite, and the scheduled-audit recipe now requires citations and appends the check output. Proposed in ADR-0008 (#79)
- `agent-witness doctor [--json]`: a read-only capture-health check. It shows the hook config per agent (files read, missing, unreadable or invalid; handlers without `--agent`; `disableAllHooks`), the store location and ingest mode (a zero-byte socket probe), the last event overall and per agent, unmapped hook names, malformed input and corrupt-line counts, and coverage per hook event as `observed`, `not_observed`, `not_configured`, `unsupported` or `unknown`, with the denominator stated and no percentages. Each problem gets a remediation line. A session that cannot be read is counted (`corrupt_lines.unreadable_sessions`) and skipped instead of failing the run. It prints no event content, and the writer version is reported as unknown because `init` does not record it. See `docs/capture-health.md` (#97)
- Stale waits: a session that reported a wait and then had no event for 30 minutes gains an inferred `stale_wait` object on its activity, and shows as `stale_wait:permission` / `stale_wait:input` in `ls`, `top` and the statusline. The state stays waiting and live; silence never marks a session ended (#97)
- `ls --json` rows and `report --json` gain an always-present `recording_gaps` object (error events, tool calls without a result, possible duplicate deliveries, an unresolved trailing wait, no hook events). The `ls` table adds a footer and the markdown report a `## Recording gaps` section only when such a gap exists and the timeline does not already show it, so existing output is unchanged (#97)
- Synthetic compatibility fixtures `tests/fixtures/compat-claude-*` and `compat-codex-*` (success, non-zero exit, interrupt, permission wait and deny, graceful stop, abrupt death, resume, unmapped hook), hand-written from the hooks references and checked by a test matrix. None was captured from a live session (#97)
- `emit_bench` example measuring `emit` latency (direct write and via `watch`) and ingest throughput (#97)
- Opt-in Codex rollout adapter, `codex_rollout_v1` (`emit` / `watch --codex-rollout`, off by default; `--no-transcript` also turns it off). On `Stop` it reads exactly the hook's `transcript_path` (`.jsonl`, or its `.jsonl.zst` sibling via the pure-Rust `ruzstd` decoder), incrementally from a stored cursor, and writes a `codex_rollout.json` sidecar. Structured exit codes from `item_completed` / `exec_command_end` are attached by exact call id and shown beside the hook status as `observed`, e.g. `completed (exit 1, observed from rollout)`; hook events and `raw.jsonl` are unchanged, and text-only `function_call_output` stays `exit unknown`. `report` gains an optional `observed` object on commands, timeline rows and claim-panel test commands and a `codex_rollout` section (CLI version, models, aborted turns, line accounting). Token usage goes to `usage.json` with `source: "codex_rollout"`, `token_semantics: "openai_responses"` and Codex-only counter fields, deduped by `response_id`; `digest` carries `token_semantics` per model row (additive JSON field) and renders OpenAI rows as input incl. cached / cached input / output incl. reasoning / reasoning, never under the Anthropic cache columns or summed with Claude rows. One read holds at most 256 MiB (plain bytes, or decompressed `.zst` output); a larger read is skipped, logged and recorded as `read_skipped` in the sidecar. Unknown lines are skipped and counted. No prompt, reasoning, instruction or command-output text is copied. Built from the openai/codex source at `rust-v0.177.3` and tested only against synthetic fixtures; see `docs/codex-rollout.md`. It stays off under a non-`full` capture profile (#86)

- Subagent start and stop are recorded as additive event kinds, `subagent_start` and `subagent_stop`, for Claude Code and Codex. `init` now registers Claude Code's `SubagentStart` / `SubagentStop`. `agent_id` and `agent_type` are kept on any event whose hook supplied them, including tool calls made inside a Claude Code subagent; nothing is inferred when they are absent (Codex documents no `agent_id` on tool hooks). A worker's `last_assistant_message` is never used as the session's final message, and a worker finishing after the main `Stop` does not make the session look mid-turn or trigger a transcript read. Not yet confirmed against a live session: both fixtures are hand-written from the hooks documentation (#90)

- `docs/claims.md`: each documented claim with its evidence level (structural, tested, heuristic or limit), its boundary, and a data inventory of what the store holds and until when. Linked from README and SECURITY.md; a test checks that every cited file and test exists (#80)

- `digest --tz <IANA name>` and `digest --local` compute `--today` / `--week` on calendar days in that time zone instead of UTC, including across DST changes (jiff). The header states the zone and offset-bearing bounds, and the JSON window gains `time_zone` and, for a non-UTC zone, `local` bounds. UTC remains the default; an unknown zone is an error (#88)
- `digest` groups sessions by repository and then by task (checkout). Git worktrees, Claude Code worktrees and subdirectories group under their repository; repositories with the same directory name stay separate. Each task states its grouping basis, and a basis read from `.git` on disk at digest time is marked "inferred (as of now)". The JSON adds `repositories`, `totals.repositories` and `totals.tasks`; the existing per-cwd `projects` list is unchanged (#88)

### Fixed
- `emit` could block a hook for up to the agent's hook timeout when a `watch` daemon accepted the connection but never read it: only the ack wait had a timeout. The whole daemon exchange is now bounded (5 s; 250 ms for `SessionEnd` and `Interrupt`, whose documented budgets are 1-1.5 s) before the direct-write fallback (#97)
- A session file whose last line was cut short had the next record appended to the fragment, losing both. Writers now start on a fresh line, so only the fragment is lost and counted as corrupt (#97)
- `emit` failed without recording when stdin was not valid UTF-8. Such input is now recorded as an `error` event, even when the decoded text parses, and its raw record is a lossy decoding (invalid bytes replaced by U+FFFD) marked with an additive `lossy_utf8: true`, so it is never presented as the bytes the agent sent. The marker travels to the `watch` daemon in the bridge envelope, which gets its own ack byte: a daemon from before this change cannot acknowledge it, so `emit` also writes the marked record itself (that older daemon may already have stored an unmarked copy). `doctor` counts such input as `input_errors.lossy_utf8` (#97)
- After a `Stop`, a healthy `watch` daemon can still be ingesting the transcript when `SessionEnd` / `Interrupt` hit their 250 ms deadline. The fallback then ran a second transcript ingest and summary refresh at the same time. When the socket connect succeeded and only the deadline expired, the fallback for those two hooks now writes the hook record only and leaves the supplements to the daemon, which still reads the queued payload. The hook record itself can still be written twice; see `docs/capture-health.md` (#97)
- Codex `SubagentStart` / `SubagentStop`, which `init --codex` already registered, were recorded as `error` events (unmapped hook). They now map to the new event kinds (#90)

### Changed
- New store directories are created `0700` and new files `0600` on Unix (session directories, logs, `meta.json`, `usage.json` / `summary.json` replacements, `config.json`, the `watch` socket and its directory). Existing directories and files keep their mode (#98)
- `digest` markdown is laid out by repository and task instead of by project (cwd), and its totals line reports repositories and tasks (#88)
- `digest` reads a per-session `summary.json` sidecar instead of re-reading every `events.jsonl`. The sidecar is written after `Stop` / `SessionEnd`, and by `digest` itself for any session it had to read in full, so older stores are rebuilt on the first run. It is used only when its version and the fingerprint of `events.jsonl` and `raw.jsonl` (length, mtime, hash of the last 4 KiB) match the files on disk; otherwise the session is read in full, so the digest output is unchanged. An unreadable sidecar is reported on stderr. On a synthetic 1,000-session, 1.4 GB store (4 vCPU Xeon 2.3 GHz, warm page cache), `digest --json` went from about 2.5 s to about 37 ms once sidecars existed; the first run took about 2.1 s. Reproduce with `cargo run --release -p agent-witness --example digest_bench`. Refreshing the sidecar adds a full read of the session to each `Stop` hook (+2.7 ms p50 on a 0.7 MB session in the same setup) (#87)

## [0.0.8] - 2026-10-09

Re-run `agent-witness init` after upgrading so the new hooks are registered; for Codex, run `agent-witness init --codex`. Records written before that show `completed (exit unknown)` instead of `ok`.

### Added
- Every event records the agent that produced it (`agent`: `claude-code` or `codex`, with a `configured` or `inferred` basis). `emit` takes `--agent <name>`, and `init` writes it into each hook it registers. The field is optional, so older lines still parse and schema version 1 is unchanged. The agent is shown in `ls`, `report` and `top`, and `digest` groups by it (#81)
- `init --codex` (and `--remove`) manages `~/.codex/hooks.json`: idempotent, timestamped backup, foreign entries untouched, and an existing hand-written `agent-witness emit` entry is upgraded in place (#82)
- Codex `apply_patch` file paths (`*** Add/Update/Delete File:` and `*** Move to:` headers) are counted in the report's touched files, so `report` no longer shows `touched_files: 0` for Codex sessions that edited files. Deletes and moves are labelled. The paths are those referenced by a recorded edit call, not confirmed changes, and the report wording says "referenced" (#83)
- `init` registers Claude Code's `PostToolUseFailure` hook, and the projection keeps its `tool_input`, `error` and `is_interrupt` fields. An interrupted call renders as `interrupted`, distinct from `failed`. Not yet confirmed against a live session: the fixture is hand-written from the hooks documentation, so whether a real non-zero-exit Bash fires this hook is unverified (#84)
- Waiting and permission signals (`Notification`, `PermissionRequest`, `PermissionDenied`, `Interrupt`) are recorded as additive event kinds, registered by `init`. `ls --json`, `top` and the statusline show `running` / `waiting:permission` / `waiting:input` / `idle` with the time since it began. The signal itself is `direct`; "still waiting now" is inferred from the absence of later events. Message text is not kept. Known limits: a wait has no expiry, so a session that ended without `SessionEnd` keeps reading `waiting:*` with a growing age; after a permission is granted the state stays `waiting:permission` until the next hook event; the statusline now parses the session log on each render. These hooks are also fixture-derived from the documentation, not yet seen firing in a live session (#85)

### Changed
- Tool results get a new status, `completed`, shown as `completed (exit unknown)`. `ok` is reserved for results from a configured Claude Code identity; Codex, unknown and inferred identities get `completed`, because Codex fires `PostToolUse` even when a command exits non-zero. It is applied across `report`, `digest`, `top`, `ls`, the TUI and JSON. No exit code is parsed from `tool_response` text (#81)

## [0.0.7] - 2026-08-02

### Fixed
- `top` and `digest` no longer label a session after an opaque worktree id. A cwd inside a Claude Code worktree (`<repo>/.claude/worktrees/<id>[/sub]`) is now labelled by the repository that owns the worktree, plus any sub-path below the worktree id (`viral-loc-monorepo/apps/nine`); plain paths keep their basename. Digest grouping is unchanged — the group key is still the session's first cwd

## [0.0.6] - 2026-07-12

The claim-vs-reality release: put the agent's final "done — tests pass" next to
what the record shows actually ran, so you can check the claim instead of taking
it on trust. Claim-aware presentation, never a verdict — the record shows what
ran; the judgment stays yours (ADR-0005).

### Added
- `report` gains a **"Final message vs recorded evidence"** section: the agent's verbatim final message (the last `Stop` hook's `last_assistant_message`) beside the recorded execution facts — test/build/lint commands with their observed status (`ok` / `failed` / `no-result`), a count of unpaired calls, and test files written/edited — plus neutral cues that point at a tension (e.g. "the final message mentions tests, but no test-like command was recorded") without ever judging it. It never says the claim is false or that the agent lied, and a `no-result` is an unpaired call whose outcome was not observed, never a failure. No new capture — it reads events already recorded (ADR-0005, #63)
- `digest` aggregates the same **test/build/lint command facts** across sessions, per project and overall: counts by kind with their observed-status roll-up (`ok` / `failed` / `no-result`). Facts only, on the existing digest footing — no pass-rate or efficiency verdict, and a `no-result` is never upgraded into a failure (#64)

### Changed
- README lead repositioned onto claim-vs-reality verification and the delegation ledger (keeping the honest-observation identity front and center); crate and repository descriptions realigned to match (#51)

## [0.0.5] - 2026-07-12

The retrospective-usage release: turn the record into an answer to "what did my
agents actually do — and on whose tokens?" A cross-session delegation ledger, a
configured-vs-used capability inventory, per-session model/token usage, and
destructive-command flags — all facts-only, with the judgment left to you (or a
scheduled agent).

### Added
- `digest` command: a cross-session **delegation ledger** that aggregates every recorded session in a time window (`--today` / `--week` / `--since <dur>`, or all history), grouped by project, into a factual markdown (or `--json`) summary — sessions, durations, user prompts, tool calls, distinct files, Bash commands, destructive-class command-flag counts by severity, and per-model token totals. Windows are UTC calendar days (stated explicitly in the header); a session is included by its start time and contributes its whole totals. Facts only: no efficiency/waste/model-choice judgments (those belong to the agent layer), a missing usage sidecar is surfaced as "usage unavailable" and never counted as zero tokens, prompts count only hook-sourced turns (not transcript prose), and multi-cwd / unknown-project / corrupt-line states are disclosed (#45)
- `inventory` command: reports which MCP servers and skills are **configured** — unioned across `~/.claude.json` (user-global and per-project `mcpServers`) and a project `.mcp.json` — versus **actually used** (aggregated from recorded `mcp__*` / `Skill` tool calls, with call counts and last-used), plus the diff (configured-not-used / used-not-configured). Configured and used are separately labeled and never conflated; each config source carries a read status (read / missing / unreadable / parse-failed) and the report states whether the diff is complete or partial, so an unreadable source is never silently shown as empty. `~/.claude.json` is parsed keys-only — no MCP server secret (env/token) is ever read. `--since <dur>` windows the used side (#50)
- Per-message **model + token usage** extraction: the transcript adapter aggregates each session's Claude Code usage — per-model input/output/cache tokens, deduped by message id so a response split across content-block lines is counted once — into a per-session `usage.json` sidecar (`observed` attribution), read cheaply by `digest`. Honest coverage: an absent sidecar means "usage unavailable", explicitly distinct from zero tokens (#46)
- Destructive-command **flagging** in `report`: recorded Bash commands whose class is destructive — `rm -rf` of a home/root path, `git push --force`, `git clean -fd(x)`, `chmod -R 777`, `curl … | sh`, `dd`/`mkfs` to a device — are flagged with a severity. A flag names the command *class* only, never intent or outcome, and cannot see side effects inside `Bash("script.sh")`; the matcher is token-based and deliberately narrow (only catastrophic `rm -rf` targets, anchored on the leading command) to keep false positives near zero (#48)
- Weekly usage-audit recipe (`docs/recipes/scheduled-audit.md`): a Claude Code scheduled routine (created with `/schedule`) runs `agent-witness digest --week --json` and narrates the interpretation — wasteful interaction loops, oversized-model usage for mechanical work, top projects by delegated work, notable destructive-command flags. The facts/judgment split is load-bearing: the CLI reports FACTS ONLY, the agent supplies the judgment, and the audit is a convenience view — the record (`show`/`report`), not an agent's retelling, stays the trusted read path (doubly so since the audit agent is the same kind of agent the record observes). The `/witness` skill gains a matching "Usage audit" section and pre-authorizes `digest`/`inventory` (re-run `agent-witness init` to update the installed skill) (#49)

### Fixed
- `top` / `show` no longer panic (with a leaked alternate-screen escape) when stdout is not a TTY — pipes, CI, and editor-embedded shells now get a one-line error pointing at the non-interactive equivalent (`ls --live` / `report`) (#40)
- TUI startup is hardened against terminal init failing even when stdout *reports* as a TTY (e.g. Claude Code's `!` command runner, some embedded/remote shells): the entry points use ratatui's non-panicking `try_init` and, on failure, restore the terminal and print the same actionable one-line error — instead of panicking and leaking an alternate-screen escape. Defense-in-depth alongside the `require_tty` pre-check (#54)

## [0.0.4] - 2026-07-11

Consumption-surface release: the record now reaches you where you already are
(the status line, the conversation, the PR), instead of waiting for a CLI habit
that dogfooding proved nobody forms.

### Added
- Recording statusline (opt-in: `init --statusline`): Claude Code's status line shows `● witness <n>ev` for the current session — and `○ witness not recording` when hooks are silently broken. An existing statusLine command is wrapped, not replaced (it renders ahead of the witness segment; the original is preserved verbatim inside the wrapper and `init --remove` restores it exactly) (#32)
- `init` now registers the `SessionEnd` hook and the pipeline records it (with its `reason`) as a first-class event: session termination is now *directly observed*, so cleanly ended sessions read idle in `ls`/`top` immediately instead of appearing live until the recency window lapses. Crashed sessions still fall back to honest window inference. **Re-run `agent-witness init` after upgrading** to register the new event (#31)
- `init` now also installs a `/witness` skill (`~/.claude/skills/witness/SKILL.md`) so a Claude Code session can query the audit record conversationally; `init --remove` uninstalls it. The file is marker-owned: a foreign file at that path is never touched (a warning is printed to stderr), and a locally edited managed file is backed up before being rewritten or removed. **Re-run `agent-witness init` after upgrading** to install the skill (#30)

## [0.0.3] - 2026-07-02

Two root causes found by dogfooding on real sessions — both made the live-session
features (`top`, `ls --live`, `@live:`) silently useless outside fixtures.

### Fixed
- Liveness misread every interactive session as idle after its first turn: Claude Code's `Stop` hook fires per-turn, not per-session, but the rule treated any observed `Stop` as terminal. Liveness now keys on whether the *last* event is a `Stop`; a new real-captured multi-turn fixture pins the behavior as a canary (#23)
- `init` now registers all five supported hook events — `SessionStart` and `UserPromptSubmit` were missing, so real sessions recorded no prompts and liveness (`ls`/`top`/`@live:`) never fired. A hook-set parity test pins init's event set to `capture.sh` so fixtures and real usage can't drift again. **Re-run `agent-witness init` after upgrading** to register the new events (idempotent; adds only the missing entries) (#26)
- Liveness no longer requires an observed `SessionStart`: any recent, unstopped event now reads as live, so sessions recorded by pre-fix configs are detected correctly (#26)

## [0.0.2] - 2026-07-02

### Added
- Session selectors and no-arg defaults for `show`/`report`: latest-for-cwd default with honest fallback note, `@last`, `@N`, `@project:<substring>`, `@live:<n>`, unique id-prefix matching, and an interactive `show --pick` session picker (9c4cc6d)
- Live sessions: store-scan liveness rule (no daemon), `ls` STATE column + `--live` filter, `show --follow` live tail unified with the in-TUI `f` toggle, and an htop-like `top` view with Enter-to-drill-down (4e508b1)
- Cmux/tmux multi-session monitoring recipe (`docs/recipes/cmux.md`) (4e508b1)

## [0.0.1] - 2026-07-02

First test release — validates the full distribution pipeline (GitHub Release,
Homebrew tap, cargo-binstall, shell installer). Functionally this is the complete
v0.1 feature set.

### Added
- `AgentEvent` model (schema v1, attribution `direct | observed | inferred` + confidence) and append-only JSONL session store with corrupt-line skip-and-count (a0cafce)
- Golden fixture pipeline: real-session capture script, sanitizer with mechanical + manual checks, and fixture lint tests that double as a hook-payload canary (b0c5004)
- Hooks receiver: `emit` bridge (stdin → unix socket with persistence ack, direct-store fallback so no daemon is required) and `watch` server; raw hook payloads preserved verbatim alongside normalized events (47006f6)
- `init`: idempotent, merge-safe registration of recording hooks in `~/.claude/settings.json` (or `./.claude/settings.json` with `--project`), with timestamped backup and `--remove` (9f94a1b)
- Transcript adapter (best-effort, versioned, feature-flagged): extracts assistant prose hooks never surface, as `observed`-attribution events with honest skip accounting; `--no-transcript` opt-out (2d28b5c)
- TUI timeline viewer (ratatui): session `ls`, replay with tool-call pairing, detail pane, live follow; golden-tested via `TestBackend` (b1ff7b1)
- `report`: shareable markdown/JSON session audit with a mandatory observation-scope disclaimer (9f79d6a)

### Infrastructure
- Workspace scaffold, `just verify` gate, CI mirroring the local gate, ADRs (5e26c33, 4e056ad)
- Distribution via dist (cargo-dist): release CI on version tags, Homebrew tap, cargo-binstall metadata, shell installer (df46a90)

[Unreleased]: https://github.com/rioX432/agent-witness/compare/v0.0.8...HEAD
[0.0.8]: https://github.com/rioX432/agent-witness/compare/v0.0.7...v0.0.8
[0.0.7]: https://github.com/rioX432/agent-witness/compare/v0.0.6...v0.0.7
[0.0.6]: https://github.com/rioX432/agent-witness/compare/v0.0.5...v0.0.6
[0.0.5]: https://github.com/rioX432/agent-witness/compare/v0.0.4...v0.0.5
[0.0.4]: https://github.com/rioX432/agent-witness/compare/v0.0.3...v0.0.4
[0.0.3]: https://github.com/rioX432/agent-witness/compare/v0.0.2...v0.0.3
[0.0.2]: https://github.com/rioX432/agent-witness/compare/v0.0.1...v0.0.2
[0.0.1]: https://github.com/rioX432/agent-witness/releases/tag/v0.0.1
