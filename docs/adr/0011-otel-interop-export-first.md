# ADR-0011: OpenTelemetry interop — offline export first, no import, no production exporter yet

- Status: Proposed (reversible defaults chosen for the #101 spike) / Date: 2026-12-12
- Related: ADR-0001, ADR-0002, ADR-0006, ADR-0007, ADR-0008; #90, #98, #99, #100, #101
- Mapping and pinned specifications: [docs/interop/otel-mapping.md](../interop/otel-mapping.md)

## Context

Claude Code and Codex can emit their own OpenTelemetry data (Claude Code
traces are beta). OpenTelemetry's GenAI conventions now define `execute_tool`
and `invoke_agent` spans, but they are in Development and moved to their own
repository with a first release (v0.1.0) that renamed several items. Agent
Trace 0.1.0 is an RFC for line-level code attribution. #101 asks which
direction to support first, how to avoid counting the same activity twice,
and whether to build production exporters or more agent adapters on OTel.

What we can honestly provide: hook records are canonical for what the hook
producer reported (ADR-0001). They carry tool call ids, worker ids, outcomes
where reported, and evidence references (ADR-0008). They do not carry model
calls, tokens per call, execution timing, which call started which worker, or
line numbers.

## Decision

1. **Export first, offline.** `agent-witness export <session> --format otlp-json`
   writes one OTLP/JSON `TracesData` line (OTLP file-exporter format) to
   stdout. It extends the #98 export command instead of adding a new one, so
   the same selector, the same `--full` opt-in and the same stderr warning
   apply. The mapping is versioned `aw-otlp-v1` and marked experimental.
2. **Nothing invented.** Spans only for the session, recorded tool calls and
   recorded workers. Nesting only where the hook carried the worker's
   `agent_id`. Unobserved outcomes stay `UNSET` with `aw.outcome=unknown`; an
   unobserved end equals the start and says so. No model spans, tokens or
   unrecorded durations. A result never becomes `OK`.
3. **Same privacy default as `export`.** Events are reduced to `minimal-v1`
   before mapping, and the mapping then reads a fixed set of ids and names, so
   the default OTLP output is a strict subset of the default JSON export (it
   also leaves out paths and cwd). `--full` adds the GenAI opt-in content
   attributes.
4. **Deterministic ids.** Trace id from the session id; a tool span id from
   the session id and the call's `tool_use_id`, any other span id from the
   session id and the span's first `raw_event_ref` (FNV-1a), so re-exports are
   stable and dedupable by `(traceId, spanId)`. Because hook delivery is
   at-least-once, a re-delivered tool hook is folded into the span of its
   `tool_use_id` and cited there (`aw.duplicate_refs`), so one call is one span
   and every event is still cited exactly once. A span never ends before it
   starts (an earlier-received end is clamped and flagged). The derivation is
   part of `aw-otlp-v1`.
5. **No import now.** Native Claude Code / Codex telemetry is not ingested.
   If it ever is, it enters as a separate source with `observed` attribution,
   joined to hook records on `tool_use_id` and the session id, never counted as
   additional tool calls, and never re-exported as agent-witness spans. Order:
   hooks → canonical record → export. Imported data never flows back into the
   canonical stream.
6. **Go/no-go.**

   | Item | Decision | Revisit when |
   |---|---|---|
   | Offline `export --format otlp-json` | **Go** (experimental) | — |
   | Production exporters (OTLP/HTTP or gRPC push, background streaming, collector config management) | **No-go** | The GenAI `execute_tool` / `invoke_agent` conventions leave Development, and a maintainer accepts a network trust boundary (opt-in destination, privacy allowlist, no raw payloads). |
   | Native OTel import | **No-go** | A user needs model-call timing or tokens joined to hook evidence, and Claude Code traces leave beta. |
   | Additional agent adapters through OTel | **No-go** | New agents still need a documented hook contract (ADR-0001). OTel data is a secondary observation, not a hook record. |
   | Agent Trace export | **No-go** | Revision-bound line evidence exists (#100). A referenced path is not line attribution. |

## Alternatives

- **A separate `otel-export` command.** Rejected: duplicates the selector,
  privacy flags and warnings of `export`.
- **The `opentelemetry` / `opentelemetry-otlp` crates.** Rejected for the
  spike: they bring an SDK and network clients for a file-only output. The
  OTLP/JSON shape is small and written with serde.
- **Random span ids.** Rejected: a second export would duplicate every span in
  a backend.
- **Session as an `invoke_agent` span.** Rejected: a session spans many turns
  and no model invocation is observed. The root is a plain `aw.session` span.
- **Nesting worker spans under the `Agent` tool call.** Rejected: plausible by
  timing, but not recorded. Inferring hierarchy from timing is what #90 rules
  out.

## Consequences

- External tools can load a session offline (for example through the
  collector's `otlp_json_file` receiver) and correlate it with native Claude
  Code telemetry through `gen_ai.tool.call.id` and `gen_ai.conversation.id`.
- Dashboards show recorded spans as equally certain; the attribution is only in
  `aw.*` attributes. The mapping doc lists what is lost.
- Upstream renames in the GenAI conventions will require a new mapping version.
  The pinned versions and read dates are in the mapping doc.
- Adding a CLI value (`--format otlp-json`) is a CLI surface change and needs
  maintainer review.
