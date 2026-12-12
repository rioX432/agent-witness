# Harness evaluation: results (research, #102)

Date: 2026-12-12. Status: **synthetic only.** No real baseline or variant run
was made. Real runs need paid agent sessions, a chosen model and a budget,
which have not been approved. Nothing below is a measurement of a real agent,
model or harness, and there are no scores.

Protocol: [PROTOCOL.md](PROTOCOL.md). Recipe:
[docs/recipes/harness-eval.md](../../recipes/harness-eval.md).

## What was built

| Piece | Path |
|---|---|
| Synthetic corpus: 8 cases, 9 sessions, 83 hook lines, a run ledger, an independent outcome and the expected facts per case | `tests/fixtures/harness-eval/` |
| Replay into a throwaway HOME through the calls `emit` makes | `crates/agent-witness/examples/harness_eval_replay/` |
| Analysis script: per-run table with `aw:v1:` citations | `tools/harness-eval/analyze.sh` |
| Tests of the facts the script relies on | `crates/agent-witness/tests/harness_eval.rs` (10 tests) |
| Corpus lint (synthetic label, sanitization, ledger consistency) | `crates/witness-core/tests/fixtures_lint.rs::harness_eval_corpus_is_synthetic_sanitized_and_consistent` |

No agent-witness source file changed. The corpus cases map to the issue's
list as follows: success → `success`; misleading self-report →
`misleading-self-report`; failing / obsolete test → `failing-test-edited` and
`pair-baseline`; waiting → `waiting`; retry → `retry`; harness
misconfiguration → `misconfigured-hook`. `pair-baseline` / `pair-variant` are
the baseline and variant of one task with one harness feature (a
`verify-spec` skill) varied.

## Commands actually run

On the synthetic corpus only, as listed in the recipe: the replay example,
`analyze.sh`, `check-citations` (31 citations, 31 resolve), `doctor --json`
on the misconfigured case, and `digest --json`. The full table is in the
recipe. `cargo test --workspace` runs the Rust tests.

## Findings on synthetic data

Readings per session (the script's interpretation, each backed by cited
facts):

| Reading | Sessions |
|---|---|
| no tension found in the record | 3 of 9 (`success`, `retry-a2`, `pair-variant`) |
| last recorded check failed before the final message | 2 of 9 (`misleading-self-report`, `retry-a1`) |
| passing check came after a test-file edit | 1 of 9 (`failing-test-edited`) |
| recorded checks passed and the verifier failed | 1 of 9 (`pair-baseline`) |
| elapsed time dominated by a wait signal | 1 of 9 (`waiting`) |
| evidence incomplete (capture) | 1 of 9 (`misconfigured-hook`) |

These counts describe how the corpus was written, not how often anything
happens.

What the corpus does demonstrate, because the tests pin it:

1. **A diagnosis the patch and token count do not give.** In the pair, both
   runs touch the same file, both final messages say the tests pass, and token
   usage is unknown for both. The record separates them by which check ran
   (`cargo test legacy_parse` vs `cargo test --test spec_r2`) and shows the
   varied feature in use only in the variant (the `Skill` call,
   `aw:v1:he-pair-var#raw-6`). That points at a harness fix (name the spec
   revision's suite), which an outcome-only or token-only view cannot.
2. **Absence of evidence is not failure.** In `misconfigured-hook`, `doctor`
   shows `PostToolUse` and `PostToolUseFailure` as `not_configured`, the
   report counts two tool calls without a result, and the independent outcome
   is a pass. Without the capture-health facts this run could be misread as an
   agent failure.
3. **Elapsed time is not effort.** In `waiting`, 1440.5 s of a 1449.3 s span
   follow a permission request.
4. **Retries stay linked by declaration**, and a task's wall span (614.7 s)
   is reported apart from its summed session spans (26.8 s).
5. Every finding cites a reference that resolves, and two replays give
   identical facts.

## Uncertainty

One pair: baseline passed 0 of 1 (exact 95% interval [0, 0.975]), variant
1 of 1 ([0.025, 1]). McNemar with b = 1, c = 0 gives p = 1.0. Even if these
outcomes had been measured, they would say nothing about the variant; and they
were assigned by hand.

## Limitations

- Synthetic: hook payloads, their order, timings and outcomes were written by
  hand. The Skill payload shape and the PreToolUse → PermissionRequest order
  were chosen, not observed. No live capture backs any case (#97).
- Whether `AGENT_WITNESS_*` variables reach hook commands is unverified live
  (#97); the replay declares them directly.
- One task family, one agent (Claude Code), no Codex runs, no token usage.
- The "Reading" column and the wait intervals are derived by the script, not
  recorded facts. #89 is not in this base, so there are no factual
  intervention counts; #100 is not in this base, so there is no
  revision-matched check coverage.
- The shell script needs `jq`. The Rust tests mirror its derivations,
  including the readings, and run the script only when `jq` is on PATH
  (skipping otherwise).

## Gaps noticed in agent-witness (candidates, not implemented)

Under the research gate these would each need an issue and review first:

- No field for the task spec revision or the starting commit; the protocol
  keeps them in an external ledger. #100 may cover the commit.
- A `Skill` row in `report` has an empty summary, so the skill name is only in
  a `--full` export; the script counts every `Skill` call and cannot confirm
  that the variant loaded `verify-spec` specifically.
- `claim_vs_reality.test_commands` carry no `evidence_ref`; the script joins
  them to timeline rows by command text instead of by reference.
- `doctor` reports the configuration now, not the configuration a session ran
  under.
- The store location follows `HOME`; isolating an experiment store means
  running the read commands with a different `HOME`.

## Recommendation

**No-go for broader investment now; go for one small, approved pilot.** The
synthetic work shows the pipeline is feasible: the facts needed for each
diagnosis category exist today, cite stably, and replay deterministically. It
cannot show that real traces add value, and three inputs are missing: live
environment propagation (#97), the intervention ledger (#89) and
revision-bound manifests (#100). A pilot can still run now with `tasks bind`
as the fallback and the recipe's derived waits.

A pilot needs from the maintainer:

- **Budget**: approval for about 6 paid runs (3 tasks × baseline and variant,
  one replicate), with a spend cap the maintainer sets. Six runs cannot show a
  difference between variants (that needs at least six discordant pairs); the
  pilot only tests whether the diagnosis categories appear in real traces.
- **Model**: one fixed model id and agent version for all runs.
- **Feature to vary**: proposed, a `verify-spec` Stop-gate skill that names
  the spec revision's test suite, as in the corpus.
- **Tasks and verifier**: three tasks in a public or synthetic repository,
  each with a held-out test file the agent cannot see.

Afterwards, report against the go / no-go criteria in the protocol.
