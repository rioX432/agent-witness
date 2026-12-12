# Evidence bundle (experimental)

Schema `agent-witness.evidence.v0` · content: minimized · task `task-evidence` (declared) · 2 session(s) · 0 unreadable session(s) skipped

> Experimental (ADR-0012). Statuses say whether evidence exists for this revision and where it came from, never whether the change is correct. Observed runs carry no revision and are never matching; an exit code of 0 is not a pass. Attestation sources are declared by whoever wrote them, not authenticated. Nothing here is enforced.

## Revision

Read from git when this bundle was built, not when any recorded command ran.

| HEAD | Tree | Working tree | Digest (aw-worktree-v0) |
|---|---|---|---|
| `5bff0211e882` | `f12fd5b68b10` | clean | `sha256:b8c733a6a64e` over 2 path(s) |

## Checks

| Check | Declared | Status | Reason | Observed | Attested |
|---|---|---|---|---|---|
| `unit` | yes | **matching** | attested_pass_at_revision | 2 | 1 |
| `lint` | yes | **stale_revision** | evidence_for_other_revision_only | 1 | 1 |
| `build` | yes | **matching** | attested_pass_at_revision | 1 | 1 |
| `integration` | yes | **mismatch** | attested_failure_at_revision | 0 | 1 |
| `e2e` | yes | **missing** | no_evidence | 0 | 0 |
| `docs` | no (attestation only) | **matching** | attested_pass_at_revision | 0 | 1 |

### `unit`

- observed `aw:v1:evidence-s1#raw-4` at 2026-12-01 09:04:00Z: hook outcome `ok`, exit unknown, followed by edit `aw:v1:evidence-s1#raw-8` → **stale_revision** (recorded_edit_after_run)
- observed `aw:v1:evidence-s2#raw-1` at 2026-12-01 09:21:00Z: hook outcome `completed`, exit 0 (codex_rollout) → **unknown** (revision_not_recorded)
- attested #0 by verifier `local-rerun` (declared, unauthenticated) at 2026-12-01T12:00:00Z: `passed` for commit `5bff0211e882`, tree `f12fd5b68b10`, worktree `sha256:b8c733a6a64e` → **matching** (attested_pass_at_revision)

### `lint`

- observed `aw:v1:evidence-s1#raw-6` at 2026-12-01 09:06:00Z: hook outcome `ok`, exit unknown, followed by edit `aw:v1:evidence-s1#raw-8` → **stale_revision** (recorded_edit_after_run)
- attested #1 by ci `github-actions/run-41` (declared, unauthenticated) at 2026-12-01T11:00:00Z: `passed` for commit `e6cb2f2fc3bc` → **stale_revision** (revision_differs)

### `build`

- observed `aw:v1:evidence-s1#raw-10` at 2026-12-01 09:10:00Z: hook outcome `ok`, exit unknown → **unknown** (revision_not_recorded)
- attested #3 by ci `github-actions/run-42` (declared, unauthenticated) at 2026-12-01T11:00:00Z: `passed` for tree `f12fd5b68b10` → **matching** (attested_pass_at_revision)

### `integration`

- attested #2 by ci `github-actions/run-42` (declared, unauthenticated) at 2026-12-01T11:00:00Z: `failed` for commit `5bff0211e882` → **mismatch** (attested_failure_at_revision)

### `docs`

- attested #4 by ci `github-actions/run-42` (declared, unauthenticated) at 2026-12-01T11:00:00Z: `passed` for commit `5bff0211e882` → **matching** (attested_pass_at_revision)

## Acceptance criteria (declared)

From the criteria file `sha256:52242a9db7f1`.

| Criterion | Checks | Status |
|---|---|---|
| `AC-1` | `unit`, `lint` | **stale_revision** |
| `AC-2` | `build`, `integration` | **mismatch** |
| `AC-3` | `e2e` | **missing** |
| `AC-4` | `unit` | **matching** |

## Claims (declared by the agent)

- final message `aw:v1:evidence-s1#raw-16` at 2026-12-01 09:16:00Z (`sha256:a217e962ece2`, text omitted)
  - cites `aw:v1:evidence-s1#raw-5`: resolves
  - cites `aw:v1:evidence-s1#raw-7`: resolves
  - cites `aw:v1:evidence-s1#raw-99`: missing_event (ref_not_found)

## Recorded test-like commands matching no declared check

Heuristic classification; command text omitted.

- test `aw:v1:evidence-s1#raw-12` at 2026-12-01 09:12:00Z: hook outcome `ok`

## Artifacts (declared)

| Path | Status | Size | SHA-256 |
|---|---|---|---|
| `target/report.txt` | present | 15 | `sha256:54d696d04f43` |

## Attestation input

- `verifier.jsonl` (`sha256:90638ab12cc1`): 1 record(s)
- `ci.jsonl` (`sha256:cb1cab9807e8`): 4 record(s); rejected: line 4 (invalid_shape)

## References

18 reference(s), 2 not resolving in the local store.

- `aw:v1:evidence-s1#raw-404` [cited_by_attestation]: missing_event (ref_not_found)
- `aw:v1:evidence-s1#raw-99` [cited_by_claim]: missing_event (ref_not_found)

## Not observed or unsupported

- `revision_not_recorded_per_event`: No recorded event carries the repository revision, so an observed run is never matching and its exit code is never a pass.
- `edits_outside_recorded_tools`: Edits made by commands or scripts are not seen; a run with no recorded edit after it may still be stale.
- `command_output_not_recorded`: Command output and test results are not read; outcomes come from hooks, the Codex rollout or attestations only.
- `attestation_identity_unauthenticated`: An attestation's source kind and id are declared by whoever wrote it.

## Hash chain (aw-chain-v0)

Head `sha256:9862951319a2beef4ab3da6c6c4e570cc052f34929981a0e92a8b2348b3964ae` over 40 anchored record(s). Detects a modified, reordered or removed anchored record in this bundle, and a changed head when compared with a head published elsewhere. Does not detect unrecorded or omitted actions, a bundle regenerated from a modified store, or tampering by a process running as the same user. Unsigned.
