# ADR-0006: Local-first evidence infrastructure beyond session logs

- Status: Proposed / Date: 2026-12-05
- Related: ADR-0001, ADR-0002, ADR-0005; #79, #97–#102
- Research: [2026-12-05 brief](../research/2026-12-05-agentic-engineering-evidence.md)

## Context

Long-running coding agents, parallel workers and native OTel tracing are
making a session log alone insufficient. A task can span several sessions
and revisions. A tool-reported action is not proof of its effects. We need
to make the evidence that supports a claim portable without inventing certainty.

## Proposed decision

Keep the Rust recorder deterministic, lightweight and local-first. Existing
hook records remain canonical for what the hook producer reported. Add
separately attributed secondary observations and declared task/run context;
never silently overwrite source records or infer lineage from timing alone.
Retain raw/normalized distinction and explicitly disclose omission/redaction.
Rebuildable indexes support fast read paths. Add versioned evidence
manifest/reference interfaces after foundational work, with exact revision
and independent check sources, missing/stale/mismatch states, and an offline
consistency checker. Evaluate OTel and Agent Trace mappings as external
interoperability, not internal replacements or claims of correctness.

Separate responsibilities:
- Recorder: capture, attribution, storage, coverage, replay.
- Evidence projection: source references, revision matching, export, consistency.
- External reviewer/orchestrator: task-specific semantic evaluation, policy,
  scheduling and harness improvement.

No mandatory cloud, execution control, semantic truth verdict, or security
boundary. Hash-chain anchoring is research with a threat model, not a promise
that all actions were captured or that a same-user attacker cannot tamper.

## Alternatives

- Expand into a full orchestration platform: duplicates fast-moving tools and
  couples recorder reliability to task control.
- Focus only on TUI/usage: useful now, increasingly overlaps native telemetry.
- Replace raw record with OTel alone: risks losing agent-specific and source
  evidence semantics. Instead, retain independent provenance and export mappings.

## Consequences and review gate

Task identity/schema, privacy defaults and export format need maintainer
approval before implementation. #97/#98/#86/#87/#88/#90/#80 provide v0.1
foundations; #99/#79/#89/#100/#101 target a bounded v0.2; #102 is research.
See [roadmap](../ROADMAP.md). This proposed ADR does not change current CLI
behavior or imply approval of a future implementation.
