# Codex rollout adapter (`codex_rollout_v1`)

Status: opt-in, **off by default**. Built against public source code and
synthetic fixtures only; not yet validated against a live Codex rollout (#97).

Codex hooks fire `PostToolUse` even when a command exits non-zero and carry no
structured exit code, so agent-witness records Codex results as
`completed (exit unknown)`. Codex also writes a rollout file per session. The
hook input's `transcript_path` points to it. This adapter reads that one file
as a secondary, `observed` source. Hook events stay the canonical record.

## Enabling it

```bash
agent-witness emit --agent codex --codex-rollout    # in the Codex hook command
agent-witness watch --codex-rollout                 # if you run the daemon
```

The flag is read by whichever process parses the hook. When a `watch` daemon
is running and acknowledges the event, the daemon does the parsing and only
`watch`'s flags apply: `emit --codex-rollout` alone then has no effect. `emit`'s
flag applies only when no daemon acknowledges (the direct-store fallback). If
you run the daemon, pass `--codex-rollout` to `watch`; pass it to `emit` too so
the fallback path behaves the same when the daemon is down.

`--no-transcript` is the master switch and turns this adapter off too (the two
flags conflict). `init --codex` does not add the flag: append it to the
`agent-witness emit --agent codex` commands it installed. `init` keeps extra
options when it re-runs, and `init --remove` still recognizes the entries.

Under a non-`full` capture profile (`agent-witness capture minimal` or
`AGENT_WITNESS_CAPTURE=minimal`, #98) the adapter stays off even with
`--codex-rollout`, in `emit` and in `watch`: model names and token usage are not
on the `minimal-v1` allowlist. This is a reversible default.

## What it reads, and what it never copies

It reads exactly the `transcript_path` the hook supplied, never a directory or
glob. If that `.jsonl` is gone, it reads the exact `<path>.zst` sibling (Codex
compresses old rollouts transparently). Decompression uses `ruzstd`, a pure-Rust
decoder; the compressed input is streamed.

One read holds at most 256 MiB in memory (`MAX_ROLLOUT_READ_BYTES`): for a
plain `.jsonl`, the bytes from where the read starts to the end of the file;
for a `.jsonl.zst`, the decompressed output. A read that would exceed it is not
parsed. The hook logs it, the sidecar records `read_skipped` (reason
`over_byte_cap`, the cap, and the size when known), `usage.json` keeps whatever
earlier reads wrote, and the report shows a "Latest read skipped" line. The next
read that fits clears the record. Within one read, a file still being appended
is cut at the cap and its trailing partial line waits for the next read.

| Rollout line | What is kept |
|---|---|
| `session_meta` | `cli_version`, `history_mode` |
| `turn_context` | `model` |
| `token_usage_record` | `response_id` (for dedupe only), `model`, the token counters |
| `event_msg` `token_count` | the cumulative `total_token_usage` counters, unattributed |
| `event_msg` `item_completed` with a `CommandExecution` item | item `id`, `status`, `exit_code` |
| `event_msg` `exec_command_end` (older versions) | `call_id`, `status`, `exit_code` |
| `event_msg` `turn_aborted` | `turn_id`, `reason` |
| `response_item` `function_call_output` / `custom_tool_call_output` | only a count: the output is text, so the exit stays unknown |
| any other known type | nothing (counted as known-but-ignored) |
| unknown or unparseable line | nothing (counted as skipped) |

Prompts, reasoning, instructions, agent messages, commands and command output
are never copied. Every kept string must be a short token (at most 128
printable ASCII characters, no spaces), so a field that unexpectedly holds
prose is dropped or the line counted as malformed, never stored. The rollout path is stored
only as a hash.

## How results are shown

Outcomes go to a separate sidecar, `codex_rollout.json`, keyed by call id.
Hook events and `raw.jsonl` are never rewritten. `report` and the `show`
detail pane attach an outcome to the hook tool call with the **same** id:

- `completed (exit 1, observed from rollout)`: a structured exit code was
  recorded for that call.
- `completed (exit unknown)`: no structured exit code (text-only output, an
  outcome without `exit_code`, records that disagree, or no matching record).
- `completed (declined, observed from rollout)`: Codex recorded the command as
  declined.

The JSON report adds an `observed` object beside `status` (never inside it) and
a top-level `codex_rollout` section: CLI version, models, aborted turns, line
accounting and the format basis. `outcomes_matched` counts distinct rollout call
ids attached to at least one recorded hook call, not timeline rows. Values
copied from the sidecar are backslash-escaped in the markdown report so a token
such as `review_ended` cannot start emphasis or a link. The claim panel's
test-command list shows the same note; its cues still read only the hook status.

Usage goes to `usage.json` with `source: "codex_rollout"`,
`token_semantics: "openai_responses"` and `cli_version`. Per-model totals come
only from `token_usage_record` lines, deduped by `response_id`. OpenAI counters
are not Anthropic counters: `input_tokens` includes `cached_input_tokens` and
`output_tokens` includes `reasoning_output_tokens`, so they are kept in their
own fields and the Anthropic cache fields stay 0. A rollout with only
`token_count` events (older CLI versions) gets `source_status: no_usage_parsed`
and keeps the cumulative counters as an unattributed `thread_total`.

`digest` keeps the two families apart. A per-model row carries
`token_semantics: "openai_responses"` in JSON (absent on Claude rows), with
`cached_input_tokens` and `reasoning_output_tokens` beside the totals, and the
markdown shows it as `input incl. cached N, cached input N, output incl.
reasoning N, reasoning N` instead of the Anthropic cache columns. Rows are
keyed by (semantics, model), so OpenAI and Anthropic counters are never summed
into one row, even under the same model name.

## Incremental reads

The adapter runs on each `Stop`. The sidecar stores a cursor: the byte offset
after the last complete line, a hash of up to 4 KiB before it, a hash of the
path, and whether the file was compressed. The next read seeks to the offset
and parses only new complete lines; a trailing partial line waits for the next
read. If the path, the compression or the 4 KiB hash no longer match (the file
was rewritten or truncated), the sidecar is discarded and the file is read in
full. A compressed file is always read in full. Call ids and response ids are
deduped, so a re-read never double counts.

Measured on a synthetic 26.5 MB, 60,000-line rollout (20,000 commands) on a
4 vCPU Intel Xeon @ 2.10 GHz with 15 GB RAM, release build, warm cache, three
runs: full read 110 to 144 ms, incremental read of 30 appended lines 21 to
28 ms. The incremental cost is dominated by reading and rewriting the sidecar,
which grows with the number of call ids. Reproduce with
`cargo test --release -p agent-witness --test codex_rollout_pipeline -- --ignored --nocapture`.

## Format source

There is no published rollout schema. Field names come from the openai/codex
source, read on 2026-12-12:

- Tag `rust-v0.177.3`, commit `58a34cdec07973026e933ce8ee6d436df11d22b9`
  (2026-12-11): `codex-rs/history/src/rollout_payload.rs` (`RolloutItemWire`),
  `codex-rs/history/src/lib.rs` (`RolloutItem`), `codex-rs/rollout/src/recorder.rs`
  (`RolloutLineRef`), `codex-rs/rollout/src/policy.rs` (what each history mode
  persists), `codex-rs/rollout/src/compression.rs` (`.jsonl.zst` sibling),
  `codex-rs/core/src/hook_runtime.rs` and `codex-rs/core/src/tools/registry.rs`
  (hook `tool_use_id` is the tool call id).
- Tag `rust-v0.107.0`: `codex-rs/core/src/rollout/policy.rs` (`exec_command_end`
  persisted in extended mode, text-only `function_call_output` in older files).

Browse at <https://github.com/openai/codex/tree/rust-v0.177.3/codex-rs>.

## Not verified

- No live rollout was read. Both fixtures (`tests/fixtures/codex-rollout-*`)
  are hand-written from the source above.
- Which CLI versions persist `item_completed` or `exec_command_end` with an exit
  code in practice depends on history mode; it was read from code, not observed.
- That the hook `tool_use_id` equals the rollout call id for every tool. The
  source shows exceptions (unified exec and overridden event ids); such calls
  simply get no rollout outcome, because only exact ids are joined.
- `.jsonl.zst` files written by Codex itself (libzstd). Tests use files
  compressed by `ruzstd`'s own encoder.
- Windows paths.

## Why it is off by default

The Claude transcript adapter is on by default because it was checked against a
real capture. This one was not, and a misread exit code would be overclaiming,
the one bug ADR-0002 does not allow. It stays opt-in until a version-pinned
real capture (#97) confirms the field names; turning it on by default is a
maintainer decision.
