# ADR-0007: Capture profiles, local permissions, deliberate retention and minimized export

- Status: Proposed — defaults chosen as reversible placeholders for maintainer review / Date: 2026-12-12
- Related: ADR-0001, ADR-0002, ADR-0006; #80 (claims), #87 (sidecars), #98

## Context

Hook payloads and transcripts carry user prompts, command lines, file contents,
tool output and final messages. Real traces contain credential-like strings.
Before this decision the store kept all of it as received (except waiting and
permission signal text), files took whatever mode the umask gave, nothing ever
expired, and the only sharing paths (`report`, the raw JSONL) carried content.
A long-lived store also grows without bound (#87 measured 1.4 GB for a
synthetic 1,000-session store).

### Threat model

- **In scope:** accidental disclosure. Content copied into a shared report,
  export or bug report; another local user reading the store through permissive
  file modes; a store growing until someone archives or syncs it wholesale.
- **Out of scope:** a process running as the same user, including the agent
  being recorded. It can read, edit or delete any record, the config file and
  the binary. agent-witness is not a security boundary (SECURITY.md), the
  records are not tamper-proof, and nothing here changes that.
- **Redaction is best effort.** Minimization is an allowlist of metadata fields,
  not a secret scanner. What the allowlist keeps (file paths, cwd, session ids,
  tool names) can itself be sensitive, and a secret placed in a kept field is
  kept. No profile is a data-loss-prevention guarantee.

## Decision

1. **Versioned capture profiles.** `full` stores payloads as before and stays
   the default, so existing users see no change. `minimal` is opt-in and keeps
   only the `minimal-v1` allowlist (`crates/witness-core/src/capture.rs`):
   event name, ids, cwd, tool name, `tool_input` path fields, timing and status
   flags, transcript event metadata. Everything else — prompts, other tool input,
   tool output, error text, final messages, transcript prose — is omitted from
   both the raw and the normalized record. A non-object payload is dropped whole
   (`omitted_fields: ["*"]`). Every minimized raw record carries
   `capture: "minimal-v1"` and its `omitted_fields`; every minimized event
   carries `payload.capture = {profile, omitted}`. A minimized record is never
   presented as verbatim. Changing the allowlist requires a new version label.
2. **Configuration route.** `AGENT_WITNESS_CAPTURE` (env) overrides
   `capture_profile` in `~/.agent-witness/config.json`, which
   `agent-witness capture <full|minimal>` writes. An unreadable config or an
   unknown value fails closed to `minimal` with a warning. With a non-`full`
   profile `emit` writes the store directly and never forwards to `watch`, so a
   daemon from an older release cannot persist unminimized content; a current
   daemon also re-resolves the config per payload and minimizes when it
   resolves `minimal`. No new `emit` flag, so `init` is unchanged.
3. **Permissions.** Directories the store creates are `0700` and files it
   creates are `0600` on Unix (sessions root, session directories, logs,
   `meta.json`, sidecars via temp-and-rename, config, socket directory, socket).
   Existing directories and files keep their mode: nothing the user already has
   is re-permissioned. Other platforms keep default permissions.
4. **Retention is deliberate.** No automatic purge. `agent-witness prune` always
   prints disk usage by role (raw, events, meta + sidecars) and, with
   `--older-than`, a selection by last activity (latest of last event time,
   recorded start and source-log mtime; derived sidecars ignored). It deletes only
   with `--yes`. Sessions the liveness rule infers as running or waiting are
   never deleted and liveness is re-checked right before each deletion. A session
   is renamed into `~/.agent-witness/prune-trash/` and then deleted, so an
   interrupted prune leaves the store readable; leftovers are listed by a dry
   run and purged by the next `--yes`. Symlinked session directories are not
   listed and never followed or removed. Sidecars live in the session directory
   and go with it.
5. **Export is explicit and minimized by default.** `agent-witness export`
   prints one session as JSON to stdout, with every payload reduced to the
   `minimal-v1` allowlist whatever profile recorded it. `--full` is the opt-in
   for full payloads plus raw records, with a notice of the risk. Nothing is
   uploaded. `report` keeps its existing content (it is the evidence view and is
   unchanged for `full` sessions); for minimized events it shows
   `(omitted by minimal capture)` instead of an empty field and adds a
   disclaimer line, so an omitted value never reads as absent or empty.

## Migration plan

- Records written before this change have no `capture` field and read as before
  (`serde(default)`); a test pins an exact pre-change line.
- Switching profiles applies to records written afterwards. Existing records are
  never rewritten; mixing profiles in one session is readable and each record
  says which applied.
- Flipping the default to `minimal` later is a one-line change
  (`CaptureProfile::default`) plus a release note; it needs the maintainer's
  approval because it removes content `report` and the claim panel rely on.
- Existing permissive files can be tightened by the user (`chmod -R go-rwx
  ~/.agent-witness`); the tool does not do it silently.

## Alternatives

- **Regex secret redaction on full capture.** Rejected as the primary control:
  pattern lists miss formats and invite a false sense of safety. Could be added
  later as a labelled, additional layer.
- **Automatic retention (e.g. 30 days).** Rejected for now: silently deleting
  someone's audit trail violates "no silent purge"; a default can be added once
  the maintainer chooses one.
- **Profile as an `emit` flag written by `init`.** Deferred: it would make the
  hook command line part of the privacy contract and require re-running `init`
  to change it; the config file and env var cover the need.
- **Minimizing `report` by default.** Rejected: it would change the existing
  evidence output for every user; `export` is the sharing path that is minimized.

## Consequences

- `minimal` sessions lose command text, prompts and final messages, so flags,
  test-command detection, the claim panel and Codex `apply_patch` touched files
  have nothing to work on; reports say so instead of showing silence.
- Prune cannot delete a session stuck in an unresolved wait (a wait has no
  expiry); such a session must be deleted by hand.
- `RawRecord` gains an optional `capture` field and `Receiver` a profile; both
  are additive. Schema version 1 is unchanged.
