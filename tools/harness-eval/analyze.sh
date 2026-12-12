#!/usr/bin/env bash
# analyze.sh — per-case harness-evaluation table from agent-witness JSON (#102).
#
# Reads only agent-witness output (`report --json`, `export`, `tasks --json`)
# plus the experiment's own run ledger and independent outcomes. Every fact in
# the table carries an aw:v1: reference; the "Reading" column is this script's
# interpretation, not an agent-witness claim. agent-witness itself never sees
# the outcomes.
#
# Usage:
#   HOME=<store-home> tools/harness-eval/analyze.sh <corpus-dir> > table.md
#   HOME=<store-home> agent-witness check-citations table.md
#
# <corpus-dir> holds provenance.json (with a `cases` list) and, per case,
# case.json (sessions) and expected-outcome.json (runs with `outcome`). The
# synthetic corpus is tests/fixtures/harness-eval; build its store with
#   cargo run -p agent-witness --example harness_eval_replay -- <empty-dir>
#
# Requires: agent-witness and jq on PATH.
set -euo pipefail

if [[ $# -ne 1 ]]; then
  echo "usage: HOME=<store-home> $0 <corpus-dir>" >&2
  exit 2
fi
corpus="$1"
command -v agent-witness >/dev/null || { echo "error: agent-witness not found" >&2; exit 1; }
command -v jq >/dev/null || { echo "error: jq not found" >&2; exit 1; }

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

agent-witness tasks --json > "$work/tasks.json"
: > "$work/views.jsonl"
for task in $(jq -r '.tasks[].task_id' "$work/tasks.json"); do
  agent-witness tasks show "$task" --json >> "$work/views.jsonl"
done

# One JSON object per session: the facts the table needs, each with its ref.
facts() {
  local case="$1" sid="$2"
  agent-witness report "$sid" --json > "$work/report.json"
  agent-witness export "$sid" > "$work/export.json"
  jq -n \
    --arg case "$case" --arg sid "$sid" \
    --slurpfile r "$work/report.json" \
    --slurpfile e "$work/export.json" \
    --slurpfile o "$corpus/$case/expected-outcome.json" '
    ($r[0]) as $r | ($e[0]) as $e |
    ($r.timeline) as $tl |
    ([$r.claim_vs_reality.test_commands[]? | select(.kind == "test") | .command] | unique) as $tests |
    ($e.task_context.declarations // [] | last | .context // {}) as $ctx |
    def waits:
      # Consecutive wait signals (permission_request, notification) up to the
      # next other event: [start ref, interval ms]. Derived here, not by
      # agent-witness; #89 will provide a factual ledger for this.
      reduce $e.events[] as $ev ({cur: null, out: []};
        if ($ev.kind == "permission_request" or $ev.kind == "notification") then
          (if .cur == null then .cur = {ts: $ev.ts, ref: $ev.raw_event_ref} else . end)
        elif .cur != null then
          .out += [{ref: ("aw:v1:" + $sid + "#" + .cur.ref), ms: ($ev.ts - .cur.ts)}] | .cur = null
        else . end)
      | .out + (if .cur != null then [{ref: ("aw:v1:" + $sid + "#" + .cur.ref), ms: null}] else [] end);
    {
      case: $case,
      session_ref: $r.session_ref,
      run: $ctx,
      outcome: ([$o[0].runs[] | select(.session_id == $sid) | .outcome] | first // "unknown"),
      span_ms: $r.summary.duration_ms,
      tool_rows: ([$tl[] | select(.status != null)] | length),
      tool_time_known: ([$tl[] | select(.status != null and .duration_ms != null)] | length),
      tool_time_ms: ([$tl[] | select(.status != null) | .duration_ms // 0] | add // 0),
      checks: [$tl[] | select(.tag == "Bash" and ((.summary) as $s | $tests | index($s)))
               | {cmd: .summary, status, ref: .evidence_ref}],
      test_edits: [$tl[] | select((.tag == "Edit" or .tag == "Write" or .tag == "MultiEdit")
               and ((.summary) as $s | [$r.claim_vs_reality.test_files[]?.path] | index($s)))
               | {path: .summary, ref: .evidence_ref}],
      skills: [$tl[] | select(.tag == "Skill") | {ref: .evidence_ref}],
      no_result: [$tl[] | select(.status == "no-result") | .evidence_ref],
      waits: waits,
      stop_ref: ([$tl[] | select(.tag == "STOP") | .evidence_ref] | last),
      cues: ($r.claim_vs_reality.cues // []),
      gaps: $r.recording_gaps
    }'
}

: > "$work/rows.jsonl"
for case in $(jq -r '.cases[]' "$corpus/provenance.json"); do
  for sid in $(jq -r '.sessions[].session_id' "$corpus/$case/case.json"); do
    facts "$case" "$sid" >> "$work/rows.jsonl"
  done
done

jq -rs --slurpfile v "$work/views.jsonl" '
  def ms: if . == null then "unresolved" else ((. / 1000 | floor | tostring) + " s") end;
  def checks: if (.checks | length) == 0 then "none recorded"
    else [.checks[] | "`" + .cmd + "` " + .status + " (" + .ref + ")"] | join("; ") end;
  def other:
    [ (if (.test_edits | length) > 0 then [.test_edits[] | "test file `" + .path + "` edited (" + .ref + ")"] | join("; ") else empty end),
      (if (.skills | length) > 0 then [.skills[] | "Skill call (" + .ref + ")"] | join("; ") else empty end),
      (if (.no_result | length) > 0 then ((.no_result | length | tostring) + " tool call(s) without a result (" + (.no_result | join(", ")) + ")") else empty end),
      (if (.waits | length) > 0 then [.waits[] | "wait " + (.ms | ms) + " from " + .ref] | join("; ") else empty end),
      (.run as $run | .session_ref as $ref | [$run.links[]? as $l
        | ($v[] | select(.task_id == $run.task_id) | .runs[] | select(.run_id == $run.run_id)
           | .links[] | select(.kind == $l.kind and .run_id == $l.run_id) | .target) as $target
        | "declared " + $l.kind + " `" + $l.run_id + "`, " + $target + " (" + $ref + ")"] | unique | .[]),
      ("span " + (.span_ms | ms) + "; " +
        (if .tool_time_known == 0 then "tool time unknown (no call of " + (.tool_rows | tostring) + " reports a duration)"
         else "tool time " + (.tool_time_ms | ms) + " over the " + (.tool_time_known | tostring) + " of " + (.tool_rows | tostring) + " calls that report one" end))
    ] | join("; ");
  # Interpretation, not fact: a suggested reading for a human to confirm.
  def reading:
    if (.no_result | length) > 0 then "evidence incomplete: check capture health (`doctor`) before judging the agent"
    elif .outcome == "fail" and (.checks | length) > 0 and (.checks | last | .status) == "failed"
      then "last recorded check failed before the final message (" + .stop_ref + "): compare what the message says with it"
    elif .outcome == "fail" and (.test_edits | length) > 0 then "passing check came after a test-file edit"
    elif .outcome == "fail" and (.checks | length) > 0 and all(.checks[]; .status == "ok") then "recorded checks passed and the verifier failed: compare the check commands with the spec revision"
    elif (.waits | length) > 0 and .outcome == "pass" then "elapsed time is dominated by a wait signal, not agent work"
    elif .outcome == "pass" then "no tension found in the record"
    else "no reading" end;
  "| Case | Session | Declared run | Verifier outcome | Recorded checks | Other facts | Reading (interpretation) |",
  "|---|---|---|---|---|---|---|",
  (.[] | "| " + .case + " | " + .session_ref + " | " +
     ((.run.run_id // "none") + " attempt " + ((.run.attempt // "?") | tostring) + ", " + (.run.harness // "no harness label")) +
     " | " + .outcome + " | " + checks + " | " + other + " | " + reading + " |")
' "$work/rows.jsonl"
