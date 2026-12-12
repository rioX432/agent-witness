# ADR-0008: Versioned evidence references and a citation existence check

- Status: Proposed (reversible default chosen for #79) / Date: 2026-12-12
- Related: ADR-0002, ADR-0005, ADR-0006; #79, #100, #102

## Context

The scheduled-audit recipe has an agent narrate `digest --json` into a weekly
report. Nothing checked whether the evidence such a report points at exists in
the store. A mistaken or self-flattering agent could cite a session, event or
time range that was never recorded, and the report would still read as
evidence. #79 asks for one citation form and a deterministic, read-only check
that reports, per citation, whether the cited evidence exists. It is not a
check that the claim is true.

What the store already identifies uniquely (checked in the code):

- A session is a directory named by its full session id. Session ids come from
  hook payloads, so they are usually UUIDs. A prefix is resolved against the
  other sessions in the store, so the same prefix can point at a different
  session later.
- Every recorded event carries a `raw_event_ref` assigned once and never
  reused: `raw-<N>` for hook events (`receiver.rs`, seeded from the highest
  `raw-N` on disk, not the line count) and `transcript:<uuid>` for transcript
  events. A line index would shift if a line were removed.
- Every event has an epoch-millisecond `ts`.

## Decision

One versioned reference form, written into reports as plain text:

```text
aw:v1:<session-id>                          the whole session
aw:v1:<session-id>#<raw-ref>                one event, by its raw_event_ref
aw:v1:<session-id>#<raw-ref>..<raw-ref>     an explicit inclusive event range, in file order
aw:v1:<session-id>@<rfc3339>/<rfc3339>      a time range
```

- Full session ids only. No prefixes and no selectors (`@last`), so a
  reference means the same thing whatever else is in the store. Matching is
  exact and case-sensitive against the listed session directories.
- Events are named by `raw_event_ref`, not by line number.
- A range exists only when it is written as one. A single reference never
  widens to a range.
- A time range needs an explicit offset on both instants (`Z` or `±HH:MM`). A
  bare local time is malformed, because local midnight and DST make it
  ambiguous. It resolves when both instants fall inside the session's
  recorded span: the earliest to the latest readable event time, widened to
  whole seconds. The range can still contain no events.
- Character sets: session `[A-Za-z0-9._-]` (and a valid store id), reference
  `[A-Za-z0-9:_-]`. A session id outside this set cannot be cited, and
  `report --json` then gives no reference.

`agent-witness check-citations <file> [--json]` scans the file for tokens
starting with `aw:v<digit>` not preceded by a word character. Prose without
such a token is ignored. Each citation gets one status:

| Status | Meaning |
|---|---|
| `resolves` | The cited evidence is in the store. |
| `missing_session` | No session with exactly this id has an `events.jsonl`. |
| `missing_event` | No readable line carries the reference (never recorded or removed), or a time-range session has no readable events. |
| `out_of_range` | The time range does not fall inside the recorded span. |
| `ambiguous` | More than one line carries the reference. |
| `corrupt` | The only line carrying the reference cannot be parsed as an event. |
| `malformed` | Not a valid v1 citation, including a reversed range. |

A reason code gives detail. When a session log was read, the result also
states how many of its lines were unreadable, because a reference on such a
line may be absent from the readable lines.

Exit codes: `0` when every citation resolves, or the file has none; `1` when
any citation does not resolve; `2` when the check cannot run (unreadable file,
store I/O error, bad arguments). Output carries only citation text, ids,
statuses, reason codes and line/column in the checked file, never event
content. The check reads `events.jsonl` and lists session directories. It
writes nothing.

To give the citing agent the references, `report --json` adds `session_ref`
and a per-row `evidence_ref`. The markdown report and the TUI are unchanged.

## Alternatives

- Session prefix + time range (the issue's first example): readable, but a
  prefix can become ambiguous as the store grows. Time ranges are kept as an
  additional form with full ids.
- Line index (`#e<N>`): simple, but it changes meaning if a line is removed or
  a corrupt line is cleaned up. `raw_event_ref` already exists and does not.
- Accepting local times without an offset: makes a range across midnight
  depend on the checking machine's zone.

## Consequences

- Reports can be checked mechanically for cited evidence that was never
  recorded. A real reference can still be described wrongly. The checker never
  says a claim is true or false (non-goal in #79). Entailment and revision
  matching stay with #100.
- `report --json` gains two optional fields. This is an additive report schema
  change and needs maintainer review.
- Ambiguity is detected for references, not for sessions: one directory holds
  one exact id. On a case-insensitive filesystem a differently cased id is
  `missing_session` instead of resolving to the wrong directory.
- A corrupt line is matched by best effort (its `raw_event_ref` field when it
  is still JSON, else the literal `"raw_event_ref":"<ref>"` substring).
- A file with no citations passes. A routine that requires citations should
  check `summary.total` itself.
- The `v1` tag lets a later form coexist. Today an unknown version is
  `malformed` (`unsupported_version`).
