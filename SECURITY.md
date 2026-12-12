# Security Policy

**agent-witness is an observation and audit tool. It is NOT a security boundary.**
It records what AI agent sessions report via hooks; it does not prevent, sandbox, or guarantee detection of malicious activity. Known observation gaps are documented in NON-GOALS.md and the README.

## Local data and trust boundary (v0.0.8)

The local store under `~/.agent-witness/sessions/` may contain raw hook payloads,
normalized events, prompts, paths, command arguments/responses and derived
usage. Signal metadata intentionally omits specified text fields; do not assume
other fields have been sanitized. Reports can also contain sensitive material.
Inspect before sharing. A process with the same user's filesystem access may
alter or delete these records; append-oriented JSONL is not tamper-proof.
`direct` identifies a source-reported observation, not authenticated authority
or independently verified side effects.

The opt-in `minimal` capture profile (`agent-witness capture minimal`) stores
allowlisted metadata only; `agent-witness export` is minimized by default; new
store files are owner-only on Unix; `agent-witness prune` deletes old sessions
deliberately. These reduce accidental disclosure. They are not a guarantee: an
allowlist keeps paths and ids that can be sensitive, and they do nothing against
a process running as your user. Threat model:
[ADR-0007](docs/adr/0007-capture-profiles-retention-export.md).
Each claim's evidence level and boundary, and a full data inventory, are in
[docs/claims.md](docs/claims.md).

## Reporting a vulnerability

Please email rio@anotherball.com with details. You should receive a response within 72 hours. Please do not open public issues for security reports.
