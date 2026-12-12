# OpenTelemetry and Agent Trace mapping (issue #101 spike)

- Status: experimental. Mapping version `aw-otlp-v1`. Decision record: [ADR-0011](../adr/0011-otel-interop-export-first.md).
- Implementation: `crates/agent-witness/src/otlp.rs`; tests: `crates/agent-witness/tests/otlp_export.rs`; golden output: `crates/agent-witness/tests/golden/otel_nested.otlp.json` (from the synthetic `tests/fixtures/otel-nested` fixture).

`agent-witness export <session> --format otlp-json` prints one recorded session
as an OpenTelemetry traces document. It is offline: the document goes to
stdout, and nothing is sent anywhere. The export is a view of the canonical
record (the hook JSONL), not a replacement for it, and not proof that any work
was done or done correctly.

## Specifications read (2026-12-12)

| Specification | Version and status | Source |
|---|---|---|
| OpenTelemetry GenAI semantic conventions | `semantic-conventions-genai` v0.1.0, the first standalone release (its changelog: depends on semantic-conventions v1.45.0). Status **Development**. | Pages read on `main` through raw.githubusercontent.com: `docs/gen-ai/gen-ai-agent-spans.md`, `docs/gen-ai/execute-tool.md`, `docs/gen-ai/gen-ai-spans.md`, `CHANGELOG.md`. <https://opentelemetry.io/docs/specs/semconv/gen-ai/> (site version 1.45.0) now only says the conventions moved to <https://github.com/open-telemetry/semantic-conventions-genai>. |
| OTLP protocol, JSON encoding | OTLP specification 1.12.0, Stable for traces. | <https://opentelemetry.io/docs/specs/otlp/> (section "JSON Protobuf Encoding") |
| OTLP file exporter format | Status **Development** (OpenTelemetry specification 1.63.0 site). | <https://opentelemetry.io/docs/specs/otel/protocol/file-exporter/> |
| Agent Trace | 0.1.0, status RFC, dated January 2026. | <https://agent-trace.dev/>; AAIF reference page dated 2026-06-25: <https://github.com/aaif/wg-observability-and-traceability/blob/main/tracing_landscape/05-ai-agent-observability/agent-trace.md> |
| Claude Code native telemetry | Docs as of 2026-12-12; traces are beta. | <https://code.claude.com/docs/en/monitoring-usage> |
| Codex native telemetry | Secondary source only (a vendor integration guide); OpenAI's own page was not read. | <https://pydantic.dev/docs/logfire/integrations/codex/> |

Gaps in pinning: GitHub API access to the conventions repository was not
available from this environment, so no commit SHA was recorded. The pages were
read from `main` after the v0.1.0 release. The conventions are in Development
and have been renamed recently (for example `gen_ai.execute_tool.internal` →
`gen_ai.execute_tool` in v0.1.0). Check the pages again before you rely on an
attribute name.

## Output format

- One line of the OTLP file-exporter format: a compact JSON `TracesData` object
  followed by `\n`. Save it as `*.jsonl`. Several exports can be appended to one
  file.
- OTLP/JSON rules applied: lowerCamelCase keys, trace and span ids as lowercase
  hex strings, enums as integers (`kind: 1` = `SPAN_KIND_INTERNAL`; status
  `0` = `UNSET`, `2` = `ERROR`), 64-bit integers and `*UnixNano` times as
  decimal strings.
- One resource and one scope (`agent-witness`) per document. One trace per
  session.

## Spans

| Recorded evidence | Span | Parent |
|---|---|---|
| The session (all events) | `aw.session`, starts at the earliest and ends at the latest recorded event time | none (root) |
| `PreToolUse` paired with `PostToolUse` / `PostToolUseFailure` by `tool_use_id` (the same pairing `report` uses). One span per `tool_use_id`: a re-delivered hook of the same call is folded in (see Ids and deduplication) | `execute_tool {tool_name}` | the subagent span of the `agent_id` that the call's own hook carried, otherwise the session span |
| `SubagentStart` (paired with the next `SubagentStop` of the same `agent_id`) | `invoke_agent {agent_type}` | the session span |
| Every other event (prompt, stop, notification, permission request, session start/end, transcript prose, recorder error) | a span event `aw.<kind>` | the span of its recorded `agent_id`, else the session span. A `PermissionDenied` that names a recorded `tool_use_id` goes on that tool span. |

What is never created: model or LLM call spans (`chat`, `generate_content`),
per-turn spans, token usage, cost, or a duration that was not recorded.

## Attributes

GenAI attributes used (all from the Development conventions above):

| Attribute | Value | Where |
|---|---|---|
| `gen_ai.operation.name` | `execute_tool` / `invoke_agent` | tool / subagent spans |
| `gen_ai.tool.name` | hook `tool_name` | tool spans |
| `gen_ai.tool.call.id` | hook `tool_use_id` (the spec: "if and only if the model or provider supplied one") | tool spans |
| `gen_ai.agent.name` | hook `agent_type` of the worker (Claude Code names a worker by its type) | subagent spans, and tool spans inside a worker |
| `gen_ai.conversation.id` | the session id | every span |
| `error.type` | `_OTHER`: the hook reported a failure without an error code | failed or interrupted tool spans |
| `gen_ai.tool.call.arguments`, `gen_ai.tool.call.result` | `tool_input` / `tool_response` as JSON text | `--full` only (Opt-In in the spec) |

agent-witness attributes (`aw.*`, part of `aw-otlp-v1`):

| Attribute | Meaning |
|---|---|
| `aw.evidence_ref`, `aw.evidence_ref.end` | `aw:v1:` citation (ADR-0008) of the event that opened / closed the span. `check-citations` can resolve it. The session span cites the session. |
| `aw.raw_event_ref`, `aw.raw_event_ref.end` | The `raw_event_ref` itself (also present when the session id cannot be cited). |
| `aw.attribution`, `aw.confidence`, `aw.source` (and `.end`) | Attribution (`direct` / `observed` / `inferred`), confidence and source (`hooks` / `transcript`) of that event, copied unchanged. |
| `aw.capture.profile`, `aw.capture.omitted` (and `.end`) | The allowlist applied and the fields it removed, per event. By default a removed member of `tool_input` is listed as `tool_input.*`, never by its own name: member names are payload data (an MCP tool's argument names are arbitrary and can carry a secret). Top-level hook field names are listed as recorded. `--full` lists the recorded marker unchanged. |
| `aw.span.type` | `session` / `tool` / `subagent`. |
| `aw.outcome` | Tool spans: `ok`, `completed`, `failed`, `interrupted` (the report's labels) or `unknown` (the report's `no-result`). Subagent spans: `stopped` or `unknown`. |
| `aw.span.start_observed`, `aw.span.end_observed` | `false` when that end was not recorded. An unobserved end equals the start. |
| `aw.span.time_order_anomaly` | `true` when the end event was received before the start event; the end is then clamped to the start, so no span ends before it starts. Absent otherwise. |
| `aw.parent.basis` | `recorded_agent_id` (nested under a worker because the hook carried its `agent_id`) or `session_id`. |
| `aw.agent.id` | Hook `agent_id`. |
| `aw.span.id_basis` | What the span id was derived from: `tool_use_id`, `raw_event_ref`, or `position` (the fallback for an event without `raw_event_ref`). |
| `aw.duplicate_refs`, `aw.duplicate_evidence_refs`, `aw.duplicate_count` | Tool spans only, and only when later events shared the span's `tool_use_id` (a re-delivered hook, or a call recorded after its result): their `raw_event_ref`s, their `aw:v1:` citations, and how many were folded. They change neither the span's times nor its outcome. |
| `aw.tool.reported_duration_ms` | `duration_ms` from the result hook, only when recorded. |
| `aw.hook_event_name`, `aw.notification_type`, `aw.session_start.source`, `aw.session_end.reason` | Span-event metadata. |
| Resource: `service.name=agent-witness`, `aw.otlp.mapping`, `aw.content`, `aw.allowlist`, `aw.time.basis=hook_receive_time`, `aw.otlp.scope_note`, `aw.session.id`, `aw.session.ref`, `aw.agent.name`, `aw.agent.basis`, `aw.session.skipped_lines` | Document-level provenance. `service.name` is the recorder, because the agent emitted none of these spans. |

## Status and outcome

| Recorded | Span status | `aw.outcome` |
|---|---|---|
| `PostToolUse` | `UNSET` | `ok` (configured Claude Code) or `completed` |
| `PostToolUseFailure` | `ERROR`, `error.type=_OTHER`, no status message (the error text is content) | `failed` / `interrupted` |
| No result recorded | `UNSET` | `unknown` |
| `SubagentStop` recorded | `UNSET` | `stopped` |
| No `SubagentStop` | `UNSET` | `unknown` |

A result is never upgraded to `OK`. The OpenTelemetry convention is to leave
the status `UNSET` unless there is an error, and a hook result is not proof that
a command succeeded (see `docs/claims.md`, Outcomes).

## Ids and deduplication

- `traceId` = FNV-1a-128 over `aw-otlp-v1 ␟ trace ␟ <session id>` (32 hex digits).
- `spanId` = FNV-1a-64 over `aw-otlp-v1 ␟ span ␟ <session id> ␟ <key>` (16 hex
  digits). The key is `session` for the session span; `tool:<tool_use_id>` for
  a tool span whose call or result carries a `tool_use_id`; and otherwise
  `ref:<raw_event_ref>` of the span's first recorded event (the `PreToolUse` of
  a tool call without `tool_use_id`, or the `SubagentStart` of a worker). An
  event without a `raw_event_ref` gets `seq:<n>` (its position among such
  events). `aw.span.id_basis` names which key was used.
- Hook delivery is at-least-once (`emit` may deliver the same hook twice). A
  tool call is one span however often its hooks arrive: the first entry for a
  `tool_use_id` creates the span, and every later event with that id is folded
  into it and cited in `aw.duplicate_refs` instead of drawing a second span.
  Subagent spans are keyed by the starting event's `raw_event_ref`, so a
  re-delivered `SubagentStart` still opens a second worker span; the hook
  stream has no id that tells a re-delivery from a second worker with the same
  `agent_id`.
- `␟` is U+001F. An all-zero id (invalid in OTLP) would become `…01`.

Re-exporting a session gives the same ids. A span keeps its id when later
events arrive: a call exported as `unknown` keeps its id once its result is
recorded. A consumer can drop duplicates by `(traceId, spanId)` and keep the
newer copy. FNV is not cryptographic and these ids are not random: do not use
them for trace-id-ratio sampling, and do not treat them as secret. Two stores
with the same session id produce the same trace id.

## What is lost compared with the canonical record

| Lost or weakened | Why |
|---|---|
| All content by default: prompts, tool input, commands, tool output, error text, final messages, transcript prose | Privacy default (`minimal-v1`, ADR-0007). `--full` adds tool arguments, results, error text and each span event's payload. |
| File paths, cwd, transcript locations, permission mode, turn and prompt ids | The default OTLP export is a strict subset of `minimal-v1`: these are kept by the JSON `export` but not mapped here. |
| Raw source records (`raw.jsonl`) | Not included, even with `--full`. Use `export --full` (JSON). |
| Which `Agent` tool call started which worker | Not in the hook stream. The worker span is a child of the session, not of the call. |
| Which worker started a nested worker | Not in the hook stream. All workers appear directly under the session span. |
| Precise timing | Times are hook receive times. A span is not a measurement of tool execution, and zero-length spans mark unobserved ends. |
| Attribution semantics | Kept as `aw.attribution` / `aw.confidence`, but generic OTel tools ignore them. A span looks equally certain to a dashboard either way. |
| Recorder error text | Only the event kind (`aw.error`) is exported by default; the text can quote input. |
| Unreadable lines | Only their count (`aw.session.skipped_lines`). |

Every recorded event is cited exactly once (as a span start, span end, span
event or folded duplicate in `aw.duplicate_refs`), so events are not dropped,
only their content (`every_recorded_event_is_cited_exactly_once`,
`redelivered_tool_hooks_fold_into_one_span_and_are_each_cited_once`). Events
without a `raw_event_ref` cannot be cited by reference; a folded one is counted
in `aw.duplicate_count`.

## GenAI conventions: supported and unsupported

| Convention element | Status here | Reason |
|---|---|---|
| `execute_tool` span: name, kind `INTERNAL`, `gen_ai.operation.name`, `gen_ai.tool.name`, `gen_ai.tool.call.id`, `error.type`, `gen_ai.agent.name`, `gen_ai.conversation.id` | Supported | Recorded directly by the hooks. |
| `gen_ai.tool.call.arguments` / `.result` | `--full` only | Opt-In and sensitive in the spec. |
| `gen_ai.tool.type`, `gen_ai.tool.description` | Not emitted | Hooks do not report them. Guessing `function` / `extension` from a tool name would be invention. |
| `invoke_agent` span (internal) for a worker | Supported: name, kind, `gen_ai.operation.name`, `gen_ai.agent.name`, `gen_ai.conversation.id` | `SubagentStart` / `SubagentStop`. |
| `gen_ai.agent.invocation.root` | Not emitted | The session span is not an `invoke_agent` span (a session spans many turns and no model invocation is observed), and worker spans are nested, where the attribute does not apply. |
| `gen_ai.agent.id` | Not emitted; `aw.agent.id` instead | Removed from the internal `invoke_agent` span in v0.1.0. |
| `gen_ai.provider.name`, `gen_ai.request.*`, `gen_ai.response.*`, `gen_ai.usage.*` | Not emitted | No model request is observed by hooks. Token totals from the transcript (`usage.json`) are per model, not per call, so attaching them to a span would invent precision. |
| `gen_ai.input.messages`, `gen_ai.output.messages`, `gen_ai.system_instructions` | Not emitted, even with `--full` | Not available per call; prompt text is a span-event payload under `--full`. |
| Inference (`chat`) spans, embeddings, retrieval, memory, `invoke_workflow`, `invoke_runner` | Not emitted | Not observed. |
| Metrics (`gen_ai.execute_tool.duration` etc.) and log events | Not emitted | Traces only; hook receive times are not tool durations. |

## Agent Trace: gap matrix and decision

Agent Trace 0.1.0 records which contributor produced which lines of which file
at which VCS revision. Its schema requires `ranges[]` with `start_line` and
`end_line` for every attributed conversation.

| Agent Trace field | Required | What the record has | Gap |
|---|---|---|---|
| `version`, `id`, `timestamp` | yes | Can be produced | none |
| `files[].path` | yes | The path a tool call **referenced** (`Write` / `Edit` `file_path`, Codex `apply_patch` headers) | Referenced, not confirmed changed (ADR-0002, report wording). |
| `conversations[].ranges[].start_line` / `end_line` | yes | Nothing. Hooks report tool input, not the resulting line numbers; an `Edit` carries `old_string` / `new_string`, which locate text only by re-reading the file at an unknown later state. | **No line evidence.** |
| `ranges[].content_hash` | no | Nothing | none recorded |
| `contributor.type` (`ai` / `human` / `mixed` / `unknown`) | yes | That an agent tool call referenced the file | Edits made outside tools (the user, a formatter, a `Bash` script) are invisible, so `ai` for a whole file would overclaim. |
| `contributor.model_id` | no | Per-session model names from the transcript, not per edit | Not attributable per range. |
| `vcs.type`, `vcs.revision` | yes when `vcs` is present | Nothing per edit | No revision binding yet (#100). |
| `conversations[].url` | no | A session citation can stand in | none |

Decision: **no-go**. agent-witness does not emit Agent Trace records. Producing
a range would need either computed line diffs at a known revision (not
recorded) or a guess. A path alone is not attribution. Revisit once the
revision-bound evidence work (#100) records before/after content or line
ranges as `observed` evidence.

## Native OTel ingestion (import direction)

| Producer | What it emits (opt-in) | Join key with hook records | Content defaults |
|---|---|---|---|
| Claude Code | Metrics and log events (`claude_code.tool_result`, `claude_code.tool_decision`, `claude_code.api_request`, …); traces in beta (`claude_code.interaction`, `claude_code.llm_request`, `claude_code.tool`, `claude_code.tool.execution`), enabled with `CLAUDE_CODE_ENABLE_TELEMETRY=1` and `CLAUDE_CODE_ENHANCED_TELEMETRY_BETA=1` | `session.id` and `tool_use_id` (on `tool_result` / `tool_decision` events, the `claude_code.tool` span and hook payloads) | Prompts, tool details, tool content and assistant responses redacted unless `OTEL_LOG_*` is set. |
| Codex | Log events (`codex.conversation_starts`, `codex.user_prompt`, `codex.tool_result`), metrics, optional traces via `[otel]` in `config.toml` | `conversation.id` (per the secondary source); a per-call id was not confirmed | `log_user_prompt = false` redacts prompts. |

Feasibility: reading such data would need an OTLP receiver or file reader, a
mapping per producer, and a version pin for beta span names. It would add
model-call timing and token counts that hooks never see.

Double-counting risk: one tool call would then appear twice, once from
`PostToolUse` and once from `claude_code.tool_result` / `claude_code.tool`.
Counts in `report`, `digest` and `top` would double, and two outcomes would
disagree in wording. The ADR keeps native telemetry out of the canonical record.
If it is ever imported, it is a separate `observed` source, joined on
`tool_use_id` and the session id, and never counted as a second tool call.
Exported agent-witness spans must not be fed back in.

Running both side by side in one backend is the user's choice. The join keys
are already in the export: `gen_ai.tool.call.id` = `tool_use_id`,
`gen_ai.conversation.id` = Claude Code `session.id`. The two traces have
different trace ids, so a backend shows them separately unless it joins on
those attributes.

## Loading the file into a local collector

Not run in tests; no network service is started by agent-witness.

```bash
agent-witness export @last --format otlp-json > session.otlp.jsonl
```

OpenTelemetry Collector (contrib distribution), `otlp_json_file` receiver
(alpha for traces):

```yaml
receivers:
  otlp_json_file:
    include: ["./session.otlp.jsonl"]
    start_at: beginning
exporters:
  debug:
    verbosity: detailed
service:
  pipelines:
    traces:
      receivers: [otlp_json_file]
      exporters: [debug]
```

Replace `debug` with any trace exporter you run locally. Sending to a remote
backend is your decision and configuration; agent-witness has no network
exporter.

## Contract

`aw-otlp-v1` names the span shapes and the `aw.*` attributes above. Renaming or
removing one, or changing an id derivation, requires a new mapping version and a
CHANGELOG entry. Adding an attribute does not. GenAI attribute names follow the
upstream conventions and may change when they do; that also bumps the mapping
version.
