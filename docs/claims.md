# Claims and evidence

This page lists what agent-witness says about itself, how strong each statement
is, and where it stops being true. It is a source-backed description written by
the maintainers, not a third-party audit and not a security boundary.

Evidence levels:

- **structural**: true because of how the code is built. The cell names the file.
- **tested**: pinned by a test. The cell names the test as `file::test_name`.
- **heuristic**: pattern-based and can miss or misfire. Tests pin known cases only.
- **limit**: a stated gap. Nothing in the code prevents it.

`crates/agent-witness/tests/claims_doc.rs` checks that every file and test named
on this page exists. It does not check that a row is no stronger than its
evidence; that is a review question.

Fixtures marked synthetic in `tests/fixtures/` are hand-written from the agents'
hook documentation. A claim tested only against them has not been seen in a
live session; real, version-pinned captures are tracked in #97.

## Recording and attribution

| Claim | Evidence level | Boundary |
|---|---|---|
| Every normalized event carries an `attribution` (`direct`, `observed`, `inferred`) and a `confidence`. | structural: `crates/witness-core/src/event.rs`; tested: `crates/witness-core/src/event.rs::attribution_serializes_as_snake_case` | The label names the kind of source, not whether the content is true. |
| Hook-derived events are `direct`. | tested: `crates/witness-core/src/hooks.rs::pre_tool_use_maps_to_tool_call_with_direct_attribution` | `direct` means the agent's own hook reported it. It is not authenticated and does not independently verify any side effect. |
| Transcript-derived events are `observed` and kept apart from hook records. | tested: `crates/witness-core/src/transcript/transcript_v1.rs::extracts_assistant_text_as_observed_transcript_event`, `crates/witness-core/src/receiver.rs::ingest_transcript_appends_observed_events_without_raw_records` | The transcript format is not a stable upstream contract; the adapter is best effort. `--no-transcript` turns it off. |
| The Codex rollout adapter copies no prompt, reasoning, instruction or command-output text into the store, and reads only the hook's `transcript_path`. | tested: `crates/agent-witness/tests/codex_rollout_pipeline.rs::no_rollout_prose_reaches_any_store_file`, `crates/witness-core/src/codex_rollout.rs::token_guard_rejects_prose_and_overlong_values`, `crates/agent-witness/tests/codex_rollout_pipeline.rs::adapter_is_off_by_default` | Opt-in (`--codex-rollout`). Prose is identified by sentinel strings in synthetic fixtures; a real rollout field that holds a short token-like secret would be kept as a token. |
| The raw hook payload is stored verbatim next to the normalized event. | tested: `crates/witness-core/src/store.rs::append_raw_then_read_raw_round_trips_verbatim`, `crates/agent-witness/tests/codex_pipeline.rs::configured_codex_fallback_preserves_payload_identity_and_honest_status` | Except the signal-text omission below. Nothing else is redacted. |
| Text in waiting and permission signals is omitted from the stored record, and the omitted field names are disclosed. | tested: `crates/witness-core/tests/waiting_signals.rs::signal_fixtures_keep_metadata_and_disclose_source_omissions` | Applies only to `Notification`, `PermissionRequest`, `PermissionDenied` and `Interrupt`. Prompts, commands, tool input, tool responses and final messages are stored as received. Fixtures are synthetic. |
| Input that cannot be normalized is recorded as an `error` event, not dropped. | tested: `crates/witness-core/src/hooks.rs::unmapped_hook_event_is_reported`, `crates/witness-core/src/hooks.rs::error_event_is_direct_and_carries_raw_ref` | Nothing is recorded when a hook is not registered, does not fire, or cannot start `agent-witness emit`. |
| An unsafe session id never becomes a path in the store. | tested: `crates/witness-core/src/store.rs::rejects_path_traversal_session_ids`, `crates/witness-core/src/receiver.rs::path_traversal_session_id_is_quarantined_not_stored_raw` | None known. |
| No daemon is required: `emit` writes to the store directly when no `watch` daemon acknowledges. | tested: `crates/agent-witness/tests/hooks_pipeline.rs::fallback_path_records_all_fixtures`, `crates/agent-witness/tests/hooks_pipeline.rs::no_ack_from_daemon_triggers_fallback` | None known. |
| The producing agent is `configured` (from `init`) or `inferred` (from the transcript path), never guessed from payload shape. | tested: `crates/agent-witness/tests/codex_pipeline.rs::legacy_codex_path_is_inferred_in_report_but_not_rewritten`, `crates/agent-witness/tests/codex_pipeline.rs::identityless_result_without_home_hint_never_claims_success` | An `inferred` identity is a path hint, not proof. |
| Subagent start and stop are recorded, and `agent_id` / `agent_type` are kept only when the hook supplies them. | tested: `crates/witness-core/src/hooks.rs::tool_events_keep_worker_identity_only_when_supplied`, `crates/agent-witness/tests/subagent_pipeline.rs::codex_subagent_hooks_map_and_tool_calls_stay_unattributed` | Fixtures are synthetic (#90). Codex documents no `agent_id` on tool hooks, so Codex tool calls are never attributed to a worker. |
| agent-witness makes no network requests. | structural: `crates/witness-core/Cargo.toml`, `crates/agent-witness/Cargo.toml` (no HTTP client dependency) | The agent itself, and anything the agent runs, is not covered. |

## Outcomes

| Claim | Evidence level | Boundary |
|---|---|---|
| A tool call with no recorded result is `no-result`, never success or failure. | tested: `crates/agent-witness/src/timeline.rs::unpaired_call_is_marked_no_result_not_success`, `crates/agent-witness/tests/report_golden.rs::json_output_reports_the_failure_as_no_result` | In the legacy Claude Code capture, a failing Bash call fired no `PostToolUse`, so a failure often appears as `no-result`. |
| `failed` and `interrupted` come only from an explicit `PostToolUseFailure`; error text never sets an outcome or an exit code. | tested: `crates/agent-witness/tests/failure_pipeline.rs::only_explicit_true_interrupts_and_error_text_never_sets_outcome`, `crates/agent-witness/tests/failure_pipeline.rs::explicit_failures_reach_timeline_report_claim_and_digest` | Fixture is synthetic; whether a real non-zero Bash fires this hook is unconfirmed (#97). |
| Codex and unknown-identity results are `completed (exit unknown)`, never `ok`. | tested: `crates/agent-witness/src/report.rs::completed_results_keep_unknown_exit_in_all_report_surfaces`, `crates/witness-core/tests/fixtures_lint.rs::codex_fixture_pairs_both_commands_without_structured_exit_status` | Codex fires `PostToolUse` even when a command exits non-zero. No exit code is parsed from response text. |
| A Codex rollout read holds at most 256 MiB in memory; a read that would exceed it is skipped and recorded in the sidecar instead of loaded. | tested: `crates/agent-witness/src/codex_rollout.rs::full_read_over_the_byte_cap_is_skipped_and_recorded`, `crates/agent-witness/src/codex_rollout.rs::incremental_read_over_the_byte_cap_keeps_earlier_evidence`, `crates/agent-witness/src/codex_rollout.rs::decompressed_output_over_the_byte_cap_is_skipped_and_recorded` | Tested with an injected small cap, not a 256 MiB file. A file still growing during a read is cut at the cap; the rest is read next time. |
| With the opt-in Codex rollout adapter, a structured rollout exit code is shown beside the hook status as `observed`, joined by exact call id, without rewriting hook events; text-only output stays `exit unknown`. | tested: `crates/agent-witness/tests/codex_rollout_pipeline.rs::structured_rollout_exit_codes_show_beside_hook_status_as_observed`, `crates/agent-witness/tests/codex_rollout_pipeline.rs::text_only_rollout_keeps_exit_unknown_and_usage_unattributed`, `crates/witness-core/src/codex_rollout/codex_rollout_v1.rs::text_only_function_call_output_never_yields_an_exit_code`, `crates/agent-witness/src/timeline.rs::outcomes_attach_by_exact_call_id_only` | Off by default. Built from Codex source, tested only against synthetic fixtures (#97). Calls whose hook id differs from the rollout call id get no outcome. Records that disagree show no exit code. |
| A recorded `SessionEnd` makes a session idle at once; otherwise "live" is inferred from a recency window. | tested: `crates/witness-core/src/liveness.rs::session_end_is_idle_immediately_even_within_window`; heuristic: `crates/witness-core/src/liveness.rs::stale_session_past_the_window_is_not_live` | A crashed session reads as live until the window lapses. A wait signal has no expiry. |

## Report and claim panel

| Claim | Evidence level | Boundary |
|---|---|---|
| The final message is the last root `Stop` hook's `last_assistant_message`, verbatim. | tested: `crates/agent-witness/src/claim.rs::captures_verbatim_final_message_from_last_stop` | Only what the hook reported; a session without a `Stop` shows none. |
| A subagent's report is never shown as the session's final message. | tested: `crates/agent-witness/src/claim.rs::subagent_stop_message_is_never_the_session_final_message`, `crates/agent-witness/tests/subagent_pipeline.rs::claude_worker_report_after_main_stop_is_never_the_final_message` | Fixtures are synthetic (#90). The ordering of a late worker stop was chosen by hand, not observed. |
| The panel points at tension between the message and the record without a verdict. | tested: `crates/agent-witness/src/claim.rs::cues_never_contain_a_verdict_word`, `crates/agent-witness/src/claim.rs::cue_points_at_tension_without_a_verdict` | The test checks a fixed word list over our own strings. |
| Every report carries the observation-scope disclaimer. | tested: `crates/agent-witness/src/report.rs::markdown_and_json_both_carry_the_disclaimer`, `crates/agent-witness/tests/report_golden.rs::disclaimer_present_in_both_formats` | A copied excerpt of a report can lose it. |
| Touched files are paths referenced by recorded edit calls. | heuristic: `crates/agent-witness/src/report.rs::touched_file_records_tools_and_dedups_by_path`, `crates/agent-witness/src/report.rs::apply_patch_headers_reference_paths_with_delete_and_move_labels` | A referenced path is not a confirmed change; edits made by commands or scripts are not seen. |
| Destructive-command flags. | heuristic: `crates/agent-witness/src/flags.rs::rm_rf_home_or_root_targets_flag_critical`, `crates/agent-witness/src/flags.rs::rm_rf_scoped_or_relative_targets_do_not_flag`, `crates/agent-witness/src/flags.rs::quoted_rm_with_leading_echo_does_not_flag` | Token matching over the command text. Script internals, quoting, heredocs, aliases and obfuscation evade it. A flag says nothing about intent or outcome. |
| Test, build and lint command classification. | heuristic: `crates/agent-witness/src/testcmd.rs::cargo_subcommands_classify_by_kind`, `crates/agent-witness/src/testcmd.rs::quoted_or_echoed_command_does_not_classify` | Convention-based; custom scripts can be missed or misclassified. |
| Test files written or edited. | heuristic: `crates/agent-witness/src/claim.rs::test_files_detected_by_heuristic_reads_excluded` | Path patterns only. |

## Digest

| Claim | Evidence level | Boundary |
|---|---|---|
| A session without a usage sidecar is "usage unavailable", not zero tokens. | tested: `crates/agent-witness/src/digest.rs::session_with_usage_contributes_tokens_and_without_is_unavailable` | Tokens are not cost. Usage comes from the transcript and is missing when the transcript adapter is off or fails. |
| Codex rollout usage is deduped by `response_id` and labelled with OpenAI token semantics, not mapped onto Anthropic cache fields; `digest` renders it in its own categories and never sums it with Claude usage. | tested: `crates/agent-witness/tests/codex_rollout_pipeline.rs::structured_rollout_usage_is_deduped_and_labelled_openai_semantics`, `crates/witness-core/src/codex_rollout.rs::token_count_only_is_unattributed_thread_total_not_per_model_usage`, `crates/agent-witness/src/digest.rs::openai_usage_renders_its_own_categories_and_never_merges_with_anthropic`, `crates/agent-witness/src/digest.rs::openai_usage_json_carries_semantics_and_openai_counters` | Opt-in and synthetic-only. A rollout with only `token_count` events has no per-model usage; its cumulative counters are kept as an unattributed thread total. |
| The digest gives the same result from `summary.json` sidecars as from a full read. | tested: `crates/agent-witness/src/summary.rs::sidecar_digest_equals_full_read_digest_over_all_fixtures`, `crates/agent-witness/src/summary.rs::corrupt_and_foreign_version_sidecars_fall_back_to_a_full_read` | Freshness is a fingerprint (length, mtime, hash of the last 4 KiB). A same-length edit that keeps the mtime and the last 4 KiB is not detected. A sidecar is also trusted across builds of the same release version, so a development build that changes how counts are derived without bumping `SUMMARY_VERSION` reads old counts. |
| `--today` / `--week` with `--tz` or `--local` use calendar days in that zone, and the output states the zone. | tested: `crates/agent-witness/src/digest.rs::local_today_window_straddling_local_midnight_differs_from_utc`, `crates/agent-witness/src/digest.rs::local_week_spans_calendar_days_across_a_dst_change`, `crates/agent-witness/src/digest.rs::local_window_states_the_zone_and_offset_bounds_in_markdown_and_json` | Sessions are still included by their start instant. Zone rules come from the system time zone database, so results follow whatever version is installed. |
| Worktrees and subdirectories group under their repository, and same-named repositories stay separate. | tested: `crates/agent-witness/src/digest.rs::worktrees_and_subdirectories_group_under_their_repository`, `crates/agent-witness/src/digest.rs::repositories_with_the_same_basename_stay_separate`, `crates/agent-witness/src/repo.rs::git_worktrees_resolve_to_their_owning_repo_as_separate_tasks` | Except for a Claude Code worktree path, grouping reads `.git` on disk when the digest runs and is labelled "inferred (as of now)". A moved or removed checkout groups by its recorded cwd. Branches are not recorded, so a task is a checkout, not a unit of work. |
| The digest uses no judgment wording. | tested: `crates/agent-witness/src/digest.rs::markdown_never_uses_judgment_wording` | Fixed word list. |

## Files agent-witness edits outside its store

| Claim | Evidence level | Boundary |
|---|---|---|
| `init` is idempotent, backs up a file before rewriting it, and leaves foreign hook entries alone. | tested: `crates/agent-witness/src/init.rs::install_is_idempotent`, `crates/agent-witness/src/init.rs::install_into_existing_file_creates_backup`, `crates/agent-witness/src/init.rs::codex_remove_preserves_foreign_handlers_even_when_they_mention_emit` | Backups are kept until you delete them. |
| A file at the `/witness` skill path that agent-witness did not write is never touched. | tested: `crates/agent-witness/src/skill.rs::install_never_touches_foreign_file`, `crates/agent-witness/src/skill.rs::remove_never_touches_foreign_file` | None known. |
| An existing statusLine command is wrapped, not replaced, and restored exactly on removal. | tested: `crates/agent-witness/src/statusline.rs::foreign_command_is_wrapped_and_restored_exactly` | Unrecognized shapes are left untouched with a warning. |
| `inventory` reads MCP server names only, never their config values. | tested: `crates/agent-witness/src/inventory.rs::json_round_trips_and_omits_secret_values` | Plugin-provided skills are not listed. |

## Limits

| Claim | Evidence level | Boundary |
|---|---|---|
| agent-witness observes; it does not block or sandbox. `emit` prints no hook decision. | structural: `crates/agent-witness/src/emit.rs`, `crates/agent-witness/src/main.rs` | A failing `emit` exits with status 1, which Claude Code treats as a non-blocking hook error; Codex's handling was not checked. It is not a security boundary. |
| No coverage guarantee. | limit | Side effects inside `Bash("script.sh")` and anything a hook does not report are never seen. Missing evidence stays missing. |
| Records are not tamper-proof. | limit | Any process running as the same user can edit or delete the store. Append-only JSONL is not a signature. |
| Synthetic fixtures are labelled as synthetic. | tested: `crates/witness-core/tests/fixtures_lint.rs::failure_hook_fixture_is_explicitly_synthetic_and_doc_derived`, `crates/witness-core/tests/fixtures_lint.rs::subagent_fixtures_are_explicitly_synthetic_and_doc_derived`, `crates/witness-core/tests/fixtures_lint.rs::rollout_fixtures_are_synthetic_and_sanitized` | Labels are checked for the scenarios those tests name. |

## Data inventory

| Location | What it holds | Kept until |
|---|---|---|
| `~/.agent-witness/sessions/<id>/raw.jsonl` | Hook payloads as received: prompts, commands, tool input and responses, final messages, file paths, cwd. Signal text is omitted as described above. | You delete it. |
| `~/.agent-witness/sessions/<id>/events.jsonl` | Normalized events, including assistant prose taken from the transcript. | You delete it. |
| `~/.agent-witness/sessions/<id>/meta.json` | Session id, first-seen time, configured agent. | You delete it. |
| `~/.agent-witness/sessions/<id>/usage.json` | Per-model token totals derived from the transcript, or from the Codex rollout when that adapter is on. | You delete it. |
| `~/.agent-witness/sessions/<id>/codex_rollout.json` | Only with `--codex-rollout`: CLI versions, models, per-call-id status and exit code, aborted-turn reasons, response ids and token counters, line counts, and a read cursor (offset and hashes; the rollout path is stored only as a hash). No text from the rollout. A crash mid-write can leave a `codex_rollout.json.tmp.<pid>` file. | You delete it. |
| `~/.agent-witness/sessions/<id>/summary.json` | Derived digest data: project key and name from the first cwd, agent identity, first event time, prompt, tool, command, flag and test-command counts, and every distinct `file_path` a tool call referenced. Safe to delete; `digest` rebuilds it. A crash mid-write can leave a `summary.json.tmp.<pid>` file beside it, which nothing reads. | You delete it. |
| `$XDG_RUNTIME_DIR/agent-witness/witness.sock`, else `~/.agent-witness/witness.sock` | Socket for the optional `watch` daemon. | `watch` exits. |
| `~/.claude/settings.json`, `~/.codex/hooks.json`, `~/.claude/skills/witness/SKILL.md`, and their `.bak-<timestamp>` backups | Hook registrations, the `/witness` skill, and the previous file content. | You delete them, or `init --remove` for the managed entries. |

There is no automatic retention, rotation, redaction, encryption or upload.
Files are created with the permissions your umask gives them. Reports can
contain anything above; inspect one before sharing it.

## Planned, not shipped

- Privacy profiles, retention and safe export: #98.
- Real, version-pinned hook captures and compatibility tests: #97.
- Session identity and evidence manifest: #99, #100.
- Interoperable export: #101.
