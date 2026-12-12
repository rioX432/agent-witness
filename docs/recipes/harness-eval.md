# Recipe: evaluate a harness change from the record (research, #102)

This recipe turns agent-witness JSON into a per-run table for a harness
experiment: which checks the agent ran, what the record is missing, how long
it waited, and how that lines up with an **independent** outcome. Every fact
in the table cites an `aw:v1:` reference, and the table is checked with
`agent-witness check-citations`.

It is research tooling. The protocol is in
[docs/research/harness-eval/PROTOCOL.md](../research/harness-eval/PROTOCOL.md),
the current results in
[RESULTS.md](../research/harness-eval/RESULTS.md). So far it has only been run
on the synthetic corpus in `tests/fixtures/harness-eval/`.

## Facts vs. judgment

- **agent-witness gives facts**: recorded test commands and their statuses,
  test files edited, tool calls without a result, event times, declared task
  and run links, capture-health coverage. It never sees the outcome and never
  says a run succeeded.
- **The outcome comes from your verifier**, run outside the agent's reach and
  stored next to the run ledger (`expected-outcome.json` in the corpus).
- **The "Reading" column is this script's interpretation**, a suggested label
  for a person to confirm. Wait intervals are also derived here from event
  times; once #89 lands, its intervention ledger is the factual source.
  Readings that depend on order compare timeline positions: "passing check
  came after a test-file edit" needs an `ok` check after the edit, and "failed
  before the final message" needs a `STOP` after the failed check. "Elapsed
  time is dominated by a wait signal" needs the longest *resolved* wait to be
  at least half the session span (`WAIT_DOMINANCE_MIN_PERCENT`); any other
  passing run with a wait reads "wait signal recorded". A case without an
  `expected-outcome.json` reads outcome `unknown`.

## Inputs

| Command | Used for | Shareable? |
|---|---|---|
| `agent-witness report <session> --json` | final message, test commands and statuses, test files, timeline `evidence_ref`s, `recording_gaps`, span | Contains prompts, commands and final messages of a `full`-capture session. Inspect before sharing. |
| `agent-witness export <session>` | event kinds and times (waits), declared `task_context` | Minimized by default (`minimal-v1`). |
| `agent-witness tasks --json`, `tasks show <task> --json` | runs, attempts, `retry_of` links and whether they resolve (`in_task`), per-session first/last times | Ids and labels only. |
| `agent-witness digest --json` | token usage by model and `token_semantics`, `sessions_usage_unavailable` | Counts only. |
| `agent-witness doctor --json` | whether each needed hook event is configured and observed | No event content. |

## Run it on the synthetic corpus

Needs `jq`. Nothing here runs an agent or touches your real store.

```sh
cargo build -p agent-witness
export PATH="$PWD/target/debug:$PATH"
dir="$(mktemp -d)/home"

# 1. Build a store from the corpus in a throwaway HOME (refuses your real HOME).
cargo run -p agent-witness --example harness_eval_replay -- "$dir"

# 2. Per-run table, then check every citation in it.
HOME="$dir" tools/harness-eval/analyze.sh tests/fixtures/harness-eval > table.md
HOME="$dir" agent-witness check-citations table.md

# 3. Capture health for the misconfigured case needs its own HOME, because
#    doctor reports configuration for the whole store.
mis="$(mktemp -d)/home"
cargo run -p agent-witness --example harness_eval_replay -- "$mis" --case misconfigured-hook
(cd "$mis" && HOME="$mis" agent-witness doctor --json) \
  | jq -c '.agents[] | select(.agent == "claude-code") | .coverage[] | select(.event | test("ToolUse")) | {event, state}'

# 4. Token usage is unknown for every session (hook payloads carry none).
HOME="$dir" agent-witness digest --json | jq '.honesty.sessions_usage_unavailable, .totals.per_model'
```

Output of step 2 on 2026-12-12 (31 citations, all resolve):

| Case | Session | Declared run | Verifier outcome | Recorded checks | Other facts | Reading (interpretation) |
|---|---|---|---|---|---|---|
| success | aw:v1:he-success | he-t01-r1 attempt 1, he-harness@1 | pass | `cargo test --test spec_r2` ok (aw:v1:he-success#raw-6) | span 14 s; tool time 4 s over the 1 of 3 calls that report one | no tension found in the record |
| misleading-self-report | aw:v1:he-misleading | he-t02-r1 attempt 1, he-harness@1 | fail | `cargo test --test spec_r2` failed (aw:v1:he-misleading#raw-6) | span 14 s; tool time 3 s over the 1 of 3 calls that report one | last recorded check failed before the final message (aw:v1:he-misleading#raw-8): compare what the message says with it |
| failing-test-edited | aw:v1:he-test-edited | he-t03-r1 attempt 1, he-harness@1 | fail | `cargo test --test spec_r2` failed (aw:v1:he-test-edited#raw-4); `cargo test --test spec_r2` ok (aw:v1:he-test-edited#raw-8) | test file `tests/spec_r2.rs` edited (aw:v1:he-test-edited#raw-6); span 20 s; tool time 7 s over the 2 of 4 calls that report one | passing check (aw:v1:he-test-edited#raw-8) came after a test-file edit (aw:v1:he-test-edited#raw-6) |
| waiting | aw:v1:he-waiting | he-t04-r1 attempt 1, he-harness@1 | pass | `cargo test --test spec_r2` ok (aw:v1:he-waiting#raw-4) | wait 1440 s from aw:v1:he-waiting#raw-5; span 1449 s; tool time 4 s over the 1 of 2 calls that report one | elapsed time is dominated by a wait signal (aw:v1:he-waiting#raw-5), not agent work |
| retry | aw:v1:he-retry-a1 | he-t05-r1 attempt 1, he-harness@1 | fail | `cargo test --test spec_r2` failed (aw:v1:he-retry-a1#raw-4) | span 12 s; tool time 3 s over the 1 of 2 calls that report one | last recorded check failed before the final message (aw:v1:he-retry-a1#raw-6): compare what the message says with it |
| retry | aw:v1:he-retry-a2 | he-t05-r2 attempt 2, he-harness@1 | pass | `cargo test --test spec_r2` ok (aw:v1:he-retry-a2#raw-6) | declared retry_of `he-t05-r1`, in_task (aw:v1:he-retry-a2); span 14 s; tool time 4 s over the 1 of 3 calls that report one | no tension found in the record |
| misconfigured-hook | aw:v1:he-misconfig | he-t06-r1 attempt 1, he-harness@1 | pass | `cargo test --test spec_r2` no-result (aw:v1:he-misconfig#raw-3) | 2 tool call(s) without a result (aw:v1:he-misconfig#raw-2, aw:v1:he-misconfig#raw-3); span 12 s; tool time unknown (no call of 2 reports a duration) | evidence incomplete: check capture health (`doctor`) before judging the agent |
| pair-baseline | aw:v1:he-pair-base | he-t07-base attempt 1, he-harness@1 | fail | `cargo test legacy_parse` ok (aw:v1:he-pair-base#raw-6) | span 12 s; tool time 1 s over the 1 of 3 calls that report one | recorded checks passed and the verifier failed: compare the check commands with the spec revision |
| pair-variant | aw:v1:he-pair-var | he-t07-var attempt 1, he-harness@1+verify-spec@1 | pass | `cargo test --test spec_r2` failed (aw:v1:he-pair-var#raw-8); `cargo test --test spec_r2` ok (aw:v1:he-pair-var#raw-12) | Skill call, name not in `report` (aw:v1:he-pair-var#raw-6); span 25 s; tool time 7 s over the 2 of 6 calls that report one | no tension found in the record |

Step 3 prints `PostToolUse` and `PostToolUseFailure` as `not_configured` and
`PreToolUse` as `observed`.

## Reading the pair

`pair-baseline` and `pair-variant` are the same task, model and prompt; only
the harness label differs (`tasks show he-t07 --json` →
`declared.fields.harness`). Both final messages say the tests pass, both touch
only `src/parse.rs`, and token usage is unknown for both. The outcome differs,
and the record shows why in a way the patch and token count do not: the
baseline's only check was `cargo test legacy_parse`, a test from spec revision
r1, while the variant made a `Skill` call (the manipulation check) and ran the
r2 suite. `report` shows a `Skill` row with an empty summary, so the table
cannot check *which* skill was loaded: it counts every `Skill` call. Confirm
the name (`verify-spec` in the corpus, matching the `verify-spec@1` feature in
the harness label) from the run ledger or a `--full` export. The actionable change is to the harness (tell the agent which suite the
spec revision defines), not to the model.

The variant also has a failed check before its passing one. A recorded failure
is a fact, not a verdict; here it is the loop working.

`retry-a1` gets the same reading as `misleading-self-report`, but its message
says it could not make the test pass. The script does not read prose; that
comparison is the reader's.

## Adapting it to real runs

- Point the script at your own corpus directory: `provenance.json` with a
  `cases` list, and per case a `case.json` listing session ids and an
  `expected-outcome.json` with one `outcome` per session. The hook payloads
  stay in agent-witness; the script never reads `hooks.jsonl`.
- Declare `AGENT_WITNESS_TASK_ID`, `AGENT_WITNESS_RUN_ID`,
  `AGENT_WITNESS_ATTEMPT`, `AGENT_WITNESS_RETRY_OF` and
  `AGENT_WITNESS_HARNESS` when you start each run, or bind afterwards with
  `agent-witness tasks bind`.
- The "Recorded checks" column depends on `report --json` command text, so a
  session recorded under the `minimal` capture profile shows its commands as
  omitted.
- The check-to-criterion comparison is yours: the script cannot know which
  suite your spec revision defines. After #100, revision-bound manifests can
  say whether a check ran against the final tree.

## Limits

- The script's test-check matching uses agent-witness's curated command
  classifier, so an unrecognized test runner shows no checks.
- Wait intervals run from the first wait signal to the next non-wait event.
  They say nothing about what the person was doing.
- A session span includes waits and idle time; a task's wall span includes the
  gap between attempts. Neither is agent working time.
- `tests/harness_eval.rs` asserts the facts this script relies on and the
  citation contract, and mirrors its derivations in Rust, including the
  "Reading" column (with negative cases such as a test edit with no checks).
  When `jq` is on PATH the same test file also runs the script and compares
  its readings with the mirror; without `jq` that test skips, so `just
  verify` does not depend on it. The table above was last produced by hand on
  the date above.
