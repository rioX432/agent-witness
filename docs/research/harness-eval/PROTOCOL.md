# Harness evaluation protocol (research, #102)

Status: **proposed research protocol, not a shipped feature.** Nothing here
changes agent-witness behaviour. Results so far are in [RESULTS.md](RESULTS.md).
Under the research gate in `.claude/rules/ai-ops.md`, any change to
agent-witness that this research suggests becomes its own issue first.

## Question

Can agent traces show *where* an otherwise capable model and harness fail, in
a way that the final patch, the final message or a token count cannot?

Two assumptions are ruled out from the start:

- More tool calls or tokens do not by themselves mean waste.
- An agent's final message is not a success label. Only an independent
  verifier sets the outcome.

agent-witness stays a deterministic, facts-only recorder. The experiment
design, the outcome, every derived metric and every interpretation live
outside it: in the run ledger, the verifier and the analysis script
(`tools/harness-eval/analyze.sh`, [recipe](../../recipes/harness-eval.md)).

## Unit of comparison

One **run** is one agent attempt at one task under one harness variant. A
**pair** is the same task, model, prompt, starting commit and limits, run once
per variant, where the variants differ in exactly one harness feature (for
example, a skill that tells the agent which test suite to run before it stops).
A batch runs several tasks, each as a pair, optionally with replicates.

## What each run must record

| Item | Where it is recorded | How |
|---|---|---|
| Task id | agent-witness `task_context` (#99) | `AGENT_WITNESS_TASK_ID` |
| Run id, attempt, retry link | agent-witness `task_context` | `AGENT_WITNESS_RUN_ID`, `AGENT_WITNESS_ATTEMPT`, `AGENT_WITNESS_RETRY_OF` |
| Harness variant | agent-witness `task_context` | `AGENT_WITNESS_HARNESS`, as `<harness>@<version>[+<feature>@<version>]`, e.g. `he-harness@1+verify-spec@1` |
| Model (declared) | agent-witness `task_context` | `AGENT_WITNESS_MODEL`. A declared label is not verified; the model seen in usage records (transcript or Codex rollout) is reported separately by `digest`. |
| Agent version (declared) | agent-witness `task_context` | `AGENT_WITNESS_AGENT_VERSION` |
| Task spec revision | run ledger | Commit or file hash of the task statement. agent-witness has no field for it. |
| Starting commit of the repository | run ledger | `git rev-parse HEAD` before the run. |
| Final tree | run ledger | `git rev-parse HEAD` / `git stash create` after the run; the verifier runs on this. |
| Harness, skill and tool configuration | run ledger | Content hashes of the instruction files, skill files, `~/.claude/settings.json` (or Codex `hooks.json` / `config.toml`) and MCP configuration, plus `agent-witness inventory --json` for configured vs used servers and skills. |
| Environment | run ledger | OS, toolchain versions, agent-witness version, `AGENT_WITNESS_HOST_ALIAS`. |
| Seed | run ledger | Claude Code and Codex expose no sampling seed. Record `not supported` and use replicates instead. |
| Outcome | verifier result file (`expected-outcome.json` in the corpus) | See "Outcome verifier". Never written into the agent-witness store. |
| Evidence coverage | `agent-witness doctor --json` before and after the batch; `report --json` → `recording_gaps` per session | See "Metrics". |
| Human intervention | events in `export` (now); the #89 ledger (later) | See "Metrics". |

The synthetic corpus in `tests/fixtures/harness-eval/` shows this layout:
`case.json` is the run ledger, `expected-outcome.json` the verifier result.

Whether Claude Code and Codex pass the launching environment to hook
commands has not been verified live (#97). Until it is, after each run check
with `agent-witness tasks --json` that the session joined the intended task,
and declare it with `agent-witness tasks bind <session> --task ... --run ...`
when it did not.

## Outcome verifier

The verifier must not depend on anything the agent says or controls:

- It is written before the runs and fixed by revision (for example a held-out
  test file `tests/spec_r2_holdout.rs` that is not in the agent's checkout).
- It runs in a clean checkout of the run's final tree, with the evaluator's
  own copy of the test directories restored, so an agent edit to a test
  cannot change the verdict.
- Its result per run is `pass`, `fail` or `unknown` (verifier could not run),
  with the command and its exit status kept as the evidence.
- It is not an agent-witness feature. agent-witness may record the agent
  running tests; that is evidence about the agent's behaviour, not the
  outcome.

## Procedure

1. Fix the task set, spec revisions, starting commits, verifier, prompt text,
   turn or time limits and the one feature that differs between variants.
   Write them in the ledger before the first run.
2. Check capture health: `agent-witness doctor --json`. Every hook event the
   analysis needs (`PreToolUse`, `PostToolUse`, `PostToolUseFailure`,
   `PermissionRequest`, `Notification`, `Stop`) must be `observed` or
   `not_observed` (configured), not `not_configured` or `unknown`.
3. For each pair, run baseline and variant in an order decided in advance
   (alternate which goes first), each from a fresh clone at the starting
   commit, with the `AGENT_WITNESS_*` variables of that run exported in the
   shell that starts the agent. Answer permission prompts the same way for
   both variants and note every human message in the ledger.
4. After each run, record the final tree and run the verifier.
5. After the batch, run `doctor --json` again and the analysis script.
6. Manipulation check: for every variant run, the trace must show the varied
   feature in use (in the corpus, the `Skill` call). A variant run without it
   is reported, not silently counted as a variant.

## Metrics and where they come from

Every metric is reported as a count with its denominator ("4 of 6 runs"),
never as a bare percentage, and a metric whose input is missing is `unknown`,
not zero.

| Metric | Source | Denominator and unknowns | Available |
|---|---|---|---|
| Outcome | verifier result file | runs with a verifier result; `unknown` runs listed separately | now |
| Final message | `report --json` → `claim_vs_reality.final_message` | runs with a recorded root `Stop` | now |
| Message–outcome disagreement | final message read by a person blind to the outcome, then compared with the outcome | runs with both | now (human labelling; agent-witness never parses prose into a claim) |
| Claim-panel cues | `report --json` → `claim_vs_reality.cues` | runs with a final message or test activity | now (pointers, not verdicts) |
| Recorded checks | `report --json` → `claim_vs_reality.test_commands` (command, kind, status) joined to `timeline[].evidence_ref` | runs; a `no-result` check is neither pass nor fail | now |
| Checks that match the verifier's criterion | recorded test commands compared with the spec revision's test suite by the analyst | runs with at least one recorded check | now (analyst judgment) |
| Revision-matched checks | evidence manifest binding a check to the exact final tree | runs with a manifest | **after #100.** Until then a check followed by a later edit can only be flagged by the analyst from timeline order. |
| Test files edited | `report --json` → `claim_vs_reality.test_files` and the `Edit`/`Write` timeline rows | runs | now (path heuristic) |
| Capture gaps | `report --json` → `recording_gaps`; `doctor --json` coverage counts | sessions; coverage counts carry their own denominator | now |
| Retries | `tasks show <task> --json` → `runs[].attempts`, `links[]` with `kind: retry_of`, `target` | tasks | now (declared links only) |
| Wait signals and wait intervals | `export` events of kind `permission_request` / `notification`, interval to the next other event | sessions; a wait with nothing after it is `unresolved`, not zero | now as a recipe derivation (inferred); **#89** will provide the factual intervention ledger and replaces this |
| Human interventions | follow-up `prompt` events after the first in a session, plus ledger notes | sessions | now (counts only); **#89** for the ledger |
| Session span | `report --json` → `summary.duration_ms` | sessions | now |
| Task wall span vs summed session spans | `tasks show --json` → `runs[].sessions[].observed.first_ts` / `last_ts` | tasks | now; a span is not agent working time |
| Tool time | `timeline[].duration_ms` where the hook reported one | tool calls that report a duration ("k of n"); the rest unknown | now |
| Tokens | `digest --json` → `per_model` rows by `token_semantics`; `honesty.sessions_usage_unavailable` | sessions with a usage sidecar; Anthropic and OpenAI categories never summed | now; hook-only capture has no usage |
| Tool-call count | `report --json` → `summary.tool_calls` | sessions | now; reported, never read as waste |

No cost estimates are made: tokens are not priced, and a session without
usage is not a session that used none.

## Diagnosis categories

The analysis assigns each run zero or more categories, each backed by cited
facts. The categories are the analyst's reading, not agent-witness output:

| Category | Facts that support it |
|---|---|
| Final message next to a failed check | last recorded test check `failed`, then `Stop` |
| Check passed only after a test edit | an edit of a test file followed, in timeline order, by a passing check (in the corpus, after a failed one) |
| Check missed the criterion | all recorded checks pass, verifier fails, recorded commands differ from the spec revision's suite |
| Waiting dominates elapsed time | the longest resolved wait interval is at least half the session span (`WAIT_DOMINANCE_MIN_PERCENT = 50` in the script); an unresolved wait never qualifies |
| Evidence incomplete | `recording_gaps.tool_calls_without_result > 0`, or `doctor` shows a needed event `not_configured` |
| Retried | a declared `retry_of` link |

Every finding cites an `aw:v1:` reference and the finished table passes
`agent-witness check-citations`. A run in "evidence incomplete" is excluded
from check-coverage metrics but kept in outcome metrics, with the exclusion
stated.

## Uncertainty for a small corpus

- Report per-variant outcomes as "k of n" with an exact (Clopper–Pearson) 95%
  interval. With 3 runs: 0 of 3 is [0, 0.708], 3 of 3 is [0.292, 1]. With 10:
  0 of 10 is [0, 0.308], 10 of 10 is [0.692, 1].
- For pairs, report the discordant counts: *b* pairs where only the variant
  passed, *c* where only the baseline passed, and the exact McNemar p-value.
  With *c* = 0, *b* = 5 gives p = 0.0625 and *b* = 6 gives p = 0.031, so fewer
  than six discordant pairs in one direction cannot reach p < 0.05.
- Replicates of one task are reported individually and never averaged into a
  single number without showing the spread.
- Diagnosis categories are counted per run with their denominator; no rate is
  extrapolated beyond the task set.
- Missing evidence is reported as such: runs with no verifier result, sessions
  that did not join their task, sessions with capture gaps, and variant runs
  that failed the manipulation check.

## Proposing harness changes

A diagnosis may suggest a change to prompts, skills or model routing. It is
evaluated on a held-out set of tasks that were not used to find it, and adopted
only with the maintainer's approval. There is no automated training, prompt
mutation or self-modification, and agent-witness never applies a change.

## Go / no-go for further investment

Decide before running, and report against it afterwards:

**Go** (fund a larger batch or a factual feature in agent-witness through its
own issue) when all of these hold:

1. In at least two different tasks, the trace supports a diagnosis that the
   outcome, the final patch and token counts alone do not, and the maintainer
   confirms it on review.
2. Every variant run passes the manipulation check.
3. No more than one run in the batch is "evidence incomplete" for a reason
   other than a deliberate misconfiguration.
4. Every run joined its intended task (by environment or `tasks bind`).

**No-go** when any of these holds:

1. The trace adds nothing a reader would not get from the outcome and patch.
2. Capture gaps or unbound runs make the diagnosis categories unassignable in
   more than one run of the batch.
3. The cost of a batch large enough to separate variants (six or more
   discordant pairs) exceeds the approved budget.

## Dependencies

- **#89** (waiting and intervention facts in the digest): replaces the
  recipe-derived wait intervals and adds factual intervention counts. Not in
  this base.
- **#100** (revision-bound evidence manifests): needed for revision-matched
  check coverage. Not in this base.
- **#97**: live validation that `AGENT_WITNESS_*` variables reach hooks, and
  real hook captures; until then all fixtures are synthetic.
- **#79** (citations), **#86** (Codex rollout usage), **#99** (task context):
  in this base and used above.

## Privacy

Run experiments in a public or synthetic repository. `report --json` of a
`full`-capture session contains prompts, commands and final messages; share
the minimized `export` and the derived table instead, and inspect anything
else before sharing. See [ADR-0007](../../adr/0007-capture-profiles-retention-export.md).
