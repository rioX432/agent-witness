# ADR-0012: Revision-bound evidence bundles (experimental)

- Status: Proposed (experimental; reversible defaults chosen for #100, maintainer review needed for the schemas, the CLI surface and the trust model) / Date: 2026-12-12
- Related: ADR-0002, ADR-0005, ADR-0006, ADR-0007, ADR-0008, ADR-0010; #79, #86, #98, #99, #100

## Context

A recorded `cargo test` or a final message saying "tests pass" does not show
that the change being handed over is correct. A passing run before the last
edit says nothing about the last revision. #79 resolves citations, but not
what they mean. #100 asks for an interoperable evidence contract: which
evidence exists for which revision, from which source, so that a reviewer or
CI can decide. It does not ask for an LLM truth judge.

What the store can and cannot say (checked in the code):

- Hook events carry `raw_event_ref`, an epoch-ms `ts`, the tool name and,
  under the `full` capture profile, the command text (`tool_input.command`).
  Under `minimal` the command is omitted (ADR-0007).
- A hook outcome is `ok` (configured Claude Code `PostToolUse`), `completed`
  (exit unknown), `failed` / `interrupted` (explicit `PostToolUseFailure`) or
  `no-result`. No hook carries an exit code. The opt-in Codex rollout adapter
  adds a structured exit code as `observed` evidence joined by exact call id
  (#86).
- **No event records the repository revision.** Nothing in the store says
  which tree a command ran against. Edits made by recorded edit tools
  (`Write`, `Edit`, `MultiEdit`, `NotebookEdit`, `apply_patch`) are visible;
  edits made by commands or scripts are not.
- Tasks are declared, not inferred (ADR-0010); events are cited by `aw:v1:`
  references (ADR-0008).

## Decision

Add an experimental, read-only evidence projection. Everything here is
versioned `v0`: the shapes may change without a migration until a maintainer
accepts them.

### 1. Commands

```text
agent-witness evidence <task:ID | session-selector> [--criteria FILE] [--attestations FILE]...
                       [--repo DIR] [--artifact PATH]... [--json] [--full]
agent-witness evidence attest --check ID --result passed|failed|error|skipped
                       --source-kind ci|verifier|harness|human --source-id LABEL
                       (--git-commit SHA | --git-tree SHA | --worktree-digest D | --repo DIR)...
                       [--ts RFC3339] [--ref AW_REF]...
agent-witness evidence revision --repo DIR [--json]
agent-witness evidence verify <BUNDLE> [--root DIR] [--expect-head DIGEST] [--json]
```

The manifest command writes the bundle (Markdown, or JSON with `--json`) to
stdout. It writes nothing to the store or the repository and exits 0 whatever
the statuses are: there is no enforcement. `attest` prints one validated
attestation line to stdout; the caller appends it to a file of its choosing.
`revision` prints the working-tree fingerprint so a verifier or CI can compute
the same value. `verify` exits 0 when everything it checked is consistent, 1
when something is not, 2 when it cannot run (same contract as
`check-citations`).

### 2. Inputs, by provenance

| Class | Source | How it enters | Trusted for |
|---|---|---|---|
| **declared** | The user's criteria file (`agent-witness.criteria.v0`); the agent's final message | `--criteria FILE`; the last root `Stop` hook | Nothing. Recorded as stated. Criteria and check ids are never inferred. |
| **observed** | Hook events in the selected sessions; Codex rollout exit codes | The store | What the hook or rollout reported, at the position it was recorded. Never a revision. |
| **attested** | Typed records from a verifier, CI, harness or person (`agent-witness.attestation.v0`) | `--attestations FILE`, chosen by the user | What the record states. The source identity is declared by whoever wrote the record and is not authenticated. |
| **observed at bundle time** | The repository's working tree, read through `git` | `--repo DIR` only; without it git is not run and the revision is `unavailable` (`repo_not_specified`) | The revision the bundle describes. |

Criteria file (`deny_unknown_fields`; ids follow the ADR-0010 identifier rule;
no free-text fields):

```json
{"schema":"agent-witness.criteria.v0",
 "criteria":[{"id":"AC-1","checks":["unit","lint"]}],
 "checks":[{"id":"unit","command":"cargo test"},{"id":"e2e"}],
 "artifacts":["target/report.txt"]}
```

A check may declare an exact `command`. A recorded command matches it only
when the two are equal after trimming outer whitespace: no prefix, pattern or
fuzzy matching. A check without a command can only be supplied by
attestations. Every check a criterion names must be declared. The bundle keeps
the SHA-256 of each declared command and of the file, not the command text.

Attestation line (one JSON object per line, `deny_unknown_fields`):

```json
{"schema":"agent-witness.attestation.v0","check_id":"unit","result":"passed",
 "revision":{"git_commit":"<40 or 64 hex>","git_tree":"<hex>","worktree_digest":"sha256:<64 hex>"},
 "source":{"kind":"ci","id":"github-actions/run-123"},
 "ts":"2026-12-01T10:00:00Z","evidence_refs":["aw:v1:<session>#raw-12"]}
```

At least one revision field is required. `source.id` follows the ADR-0010
label rule (no URL, no path, no userinfo). There is no free-text field, so an
attestation cannot carry logs or output. An invalid line is rejected with its
file name, line number and a reason code, never its content, and the rest of
the file is still read. Nothing in an attestation or a criteria file is ever
executed, and no command runs because a manifest names it.

### 3. Revision fingerprint (`aw-worktree-v0`)

Read at bundle time with fixed argument lists, only in the directory the user
names with `--repo`:
`git rev-parse --show-toplevel`, `rev-parse --verify -q HEAD` and
`HEAD^{tree}`, `--no-optional-locks status --porcelain=v1 -z
--untracked-files=all`, and `ls-files -z --cached --others --exclude-standard`.
Every call passes `-c core.fsmonitor=false`; `GIT_DIR`, `GIT_WORK_TREE`,
`GIT_INDEX_FILE` and related variables are removed from the child environment
so the declared directory is the one read. `--no-optional-locks` keeps
`status` from rewriting the index. Git still applies the chosen repository's
own configuration exactly as when the user runs `git status` there, and some of
it executes commands: a clean filter (`filter.<name>.clean`) runs while
`status` compares files, for example. That cannot be neutralised generically
(filter names are arbitrary, and other drivers exist), so the rule is about the
directory instead: git runs only in a directory the user names. A recorded cwd
is store data the user did not choose, so it is never used; without `--repo`
the revision is `unavailable` with reason `repo_not_specified` and no git
process starts. The recorded cwd, when the sessions share one, is printed on
stderr as a hint and never written into the bundle, which keeps absolute paths
out of the default output. `evidence revision` also requires `--repo` (use
`--repo .`). Only pass a repository whose configuration you would trust when
running git there yourself.

The fingerprint records `head`, `head_tree`, `dirty` and the counts of
modified, deleted and untracked paths, and `worktree_digest`: SHA-256 over
`aw-worktree-v0\n`, then, for every listed path in byte order,
`<path>\0<state>\n`, where state is `f <sha256>` (regular file), `x <sha256>`
(executable regular file, Unix), `l <sha256 of target>` (symlink), `d`
(tracked but missing), `g` (directory, such as a submodule) or `u`
(unreadable, also counted). Ignored files are not part of it, which is why
build outputs are declared as artifacts instead. When git is missing, the
directory is not a repository, or no `--repo` was given, the revision is
`unavailable` with a reason, and no attestation can match.

### 4. Statuses

Each attestation is compared with the bundle's revision. Every revision field
it carries must equal the bundle's counterpart (`git_commit`/`head`,
`git_tree`/`head_tree`, `worktree_digest`). A commit or tree alone never
matches a dirty working tree, because uncommitted changes are not in it.

| Evidence item | Status | Reason |
|---|---|---|
| Attestation, revision equal, `passed` | `matching` | `attested_pass_at_revision` |
| Attestation, revision equal, `failed` / `error` | `mismatch` | `attested_failure_at_revision` |
| Attestation, revision equal, `skipped` | `unknown` | `attested_skipped` |
| Attestation, a revision field differs, or commit/tree only against a dirty tree | `stale_revision` | `revision_differs` / `worktree_dirty` |
| Attestation, bundle revision unavailable | `unknown` | `bundle_revision_unavailable` |
| Observed run followed by a recorded edit in the same session | `stale_revision` | `recorded_edit_after_run` |
| Any other observed run, whatever its outcome or exit code | `unknown` | `revision_not_recorded` |

An observed run is never `matching`: its revision was not recorded, and an
exit code of 0 (or a hook `ok`) is not a pass verdict. Its hook outcome, exit
code and the source of each (`hook`, `codex_rollout`) are kept beside the
status.

Per check: attestations at the bundle's revision decide first (any failure or
disagreement is `mismatch`, else a pass is `matching`); otherwise any
`unknown` item makes the check `unknown`; otherwise any `stale_revision` item
makes it `stale_revision`; with no evidence at all it is `missing`. Per
criterion: `mismatch` if any check is, else `missing`, `unknown`,
`stale_revision` in that order, and `matching` only when every check is. These
statuses describe evidence for a revision. None of them says the change is
correct.

### 5. Claims, references and artifacts

- The claim is each session's last root `Stop` message (ADR-0005), kept by
  reference (`aw:v1:` of the `Stop` event) and SHA-256. The text is omitted
  unless `--full`. Citations inside it are resolved with the #79 checker and
  their statuses kept; a fabricated reference stays visible as
  `missing_event` / `missing_session`.
- A `references` section lists every reference in the bundle with its role
  (`subject`, `cited_by_claim`, `cited_by_attestation`) and the status it had
  when the bundle was built.
- Each session records `events_prefix`: the byte length and SHA-256 of its
  `events.jsonl` at bundle time, so later appends are allowed and a change to
  the anchored prefix is detectable.
- Artifacts (`--artifact`, or `artifacts` in the criteria file) are relative
  paths under the repository; the bundle keeps size and SHA-256, never
  content. Absolute paths and `..` are refused, and every path component
  below the repository root is checked without following links: a symlinked
  file or directory part makes the artifact `symlink`, never hashed.

### 6. Hash chain spike (`aw-chain-v0`) and threat model

Each anchored record (subject, revision, criteria, sessions, checks, claims,
artifacts, attestations, references, unobserved) is serialized compactly with
sorted object keys (serde_json; not RFC 8785) and hashed with SHA-256. Links:
`link_0 = sha256("aw-chain-v0\n" + digest_0)`,
`link_n = sha256(link_{n-1} + "\n" + digest_n)` over hex strings. The bundle
stores every entry and the `head`. No signature, no key and no crypto
dependency beyond SHA-256.

- **Detects:** modification, reordering or removal of an anchored record in a
  bundle whose chain was not recomputed (`verify`); a changed head when the
  verifier compares it with a head published elsewhere (`--expect-head`, for
  example a head pasted into a PR); a modified `events.jsonl` prefix, a changed
  claim text, or a changed artifact (`verify --root`).
- **Does not detect:** actions that were never recorded or were omitted when
  the bundle was built; a bundle regenerated from a modified store (anyone can
  recompute the chain); tampering by a process running as the same user, which
  can edit the store, the bundle and the published head alike. It is not a
  signature, not an audit ledger and not a security boundary (SECURITY.md,
  ADR-0007).

### 7. Offline verifier

`evidence verify` reads the bundle, the local store and, with `--root`, the
artifact files. It never runs git or any command and makes no network request.
It checks, and reports per item: the chain recomputes, and its scheme labels
and `threat_model` equal this build's constants (they are not anchored records,
so a rewrite marks the chain `modified`); the bundle's `notice` equals this
build's text for its anchored `content` label; every reference still has the
status recorded in the bundle (re-checked with the #79 checker); every
`events_prefix` still hashes the same; every claim's message still hashes the
same (`not_checked` for a claim without a `claim_ref`); every artifact still
hashes the same (`not_checked` without `--root`).
It does not recompute or judge `matching` / `mismatch` statuses.

### 8. Privacy

The default bundle carries ids, references, statuses, timestamps, counts and
digests. It carries no prompt, command text, command output, final-message
text or artifact content (the #98 minimization rule applied to a new output).
It keeps relative artifact paths, check and criterion ids and attestation
source labels, which can themselves be sensitive. `--full` adds only the
final-message text, with the same stderr notice as `export --full`. Nothing is
uploaded.

## Defaults chosen, and how to change them

| Default | Why | To change |
|---|---|---|
| Observed runs are never `matching` | No revision is recorded per event; exit 0 is not a verdict | Record a revision per event (new capture work), then bind by it |
| Exact command match, after trimming | Anything looser is a guess | A new `match` field in a later criteria version |
| Staleness only from a recorded edit in the same session | Cross-session time order says nothing about a shared tree | Change `observed_status` |
| Commit/tree never match a dirty tree | Uncommitted changes are not in the commit | `bind_attestation` |
| Repository only from `--repo`; never the sessions' recorded cwd | Git applies the repository's own configuration (clean filters can run commands), so it runs only where the user chose | `read_revision` |
| Attestations read from user-chosen files, never from the store | The user decides which source to trust; the store stays hook-only | Add a sidecar later |
| Text omitted unless `--full` | ADR-0007 minimization | `--full` |
| Chain over records in one bundle, unsigned | Spike; no key management | Add a signature over `head` later |

## Alternatives

- **Re-running checks from the manifest.** Rejected: executing commands named
  in data is the injection risk #100 rules out, and it would make the recorder
  an executor.
- **Treating the agent's final message or an observed exit 0 as a pass.**
  Rejected: agent text is a claim, and exit 0 without a bound revision is not
  evidence for the final revision.
- **`git write-tree` for the working-tree fingerprint.** Rejected: it writes
  objects into the repository. The `aw-worktree-v0` digest reads files only.
- **Signed manifests (Sigstore, minisign).** Deferred: a key or identity
  service is a launch dependency the issue rules out; the chain head can be
  signed by existing tools if needed.
- **Storing attestations in the session store.** Deferred: tasks have no
  directory, and the store stays a record of what hooks reported.

## Consequences

- A reviewer gets one artifact that says, per declared check, whether
  revision-bound evidence exists and from which source, with stable references
  back to the record.
- Without attestations, every declared check is `unknown`, `stale_revision` or
  `missing`. That is the honest result of a record that carries no revisions.
- Attestation source identity is unauthenticated: anyone who can write the
  file can claim to be CI. The user's choice of file is the trust decision.
- New CLI surface (`evidence`, `evidence attest`, `evidence revision`,
  `evidence verify`) and three `v0` schemas need maintainer review.
- Tested with a synthetic scenario and temporary git repositories only; no
  live session or real CI system was used.
