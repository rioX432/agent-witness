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
| Under a non-`full` capture profile the Codex rollout adapter does not run, even when `--codex-rollout` is passed. | tested: `crates/agent-witness/tests/codex_rollout_pipeline.rs::minimal_capture_profile_keeps_the_rollout_adapter_off` | Tested on the `emit` path; `watch` applies the same rule per payload but has no dedicated test. |
| The raw hook payload is stored verbatim next to the normalized event. | tested: `crates/witness-core/src/store.rs::append_raw_then_read_raw_round_trips_verbatim`, `crates/agent-witness/tests/codex_pipeline.rs::configured_codex_fallback_preserves_payload_identity_and_honest_status`, `crates/witness-core/src/receiver.rs::invalid_utf8_inside_a_json_string_is_marked_and_never_projected` | Under the default `full` capture profile, except the signal-text omission below. Records written under `minimal` are not verbatim and say so (see Privacy, retention and export). Input that was not valid UTF-8 is stored as a lossy decoding (invalid bytes replaced by U+FFFD), marked `lossy_utf8: true`, and its event is an `error` event. |
| Text in waiting and permission signals is omitted from the stored record, and the omitted field names are disclosed. | tested: `crates/witness-core/tests/waiting_signals.rs::signal_fixtures_keep_metadata_and_disclose_source_omissions` | Applies only to `Notification`, `PermissionRequest`, `PermissionDenied` and `Interrupt`. Under the default `full` profile, prompts, commands, tool input, tool responses and final messages are stored as received. Fixtures are synthetic. |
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
| A recorded `SessionEnd` makes a session idle at once; otherwise "live" is inferred from a recency window. | tested: `crates/witness-core/src/liveness.rs::session_end_is_idle_immediately_even_within_window`; heuristic: `crates/witness-core/src/liveness.rs::stale_session_past_the_window_is_not_live` | A crashed session reads as live until the window lapses. A wait signal has no expiry: after 30 minutes of silence it is labelled `stale_wait` (inferred), but the session stays waiting and live (tested: `crates/witness-core/src/liveness.rs::silent_wait_past_threshold_is_stale_wait_but_still_waiting_and_live`). Silence is never reported as a dead process. |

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

## Citation check

| Claim | Evidence level | Boundary |
|---|---|---|
| `check-citations` reports `resolves` only when a session with exactly the cited id exists and, for an event, exactly one readable line carries the cited `raw_event_ref`; fabricated ids exit non-zero naming the citation. | tested: `crates/agent-witness/tests/citations_cli.rs::existing_citations_resolve_and_exit_zero`, `crates/agent-witness/tests/citations_cli.rs::fabricated_citations_exit_nonzero_and_name_the_offender`, `crates/agent-witness/tests/citations_cli.rs::session_ids_match_exactly` | Existence only. A real session or event can still be described wrongly; the check never says a claim is true or false. |
| A reference on more than one line is `ambiguous`, a removed one is `missing_event`, and one found only on an unreadable line is `corrupt`. | tested: `crates/agent-witness/tests/citations_cli.rs::duplicate_refs_are_ambiguous`, `crates/agent-witness/tests/citations_cli.rs::removed_events_are_missing_and_unreadable_lines_are_corrupt` | The unreadable-line match is best effort (the line's `raw_event_ref` field, else the literal JSON substring). The count of unreadable lines is reported. |
| A time range needs an explicit offset and resolves only inside the session's recorded span, so a range across local midnight is read in its stated offset. | tested: `crates/agent-witness/tests/citations_cli.rs::time_range_straddling_midnight_resolves_in_its_stated_offset`, `crates/agent-witness/src/citations.rs::parse_rejects_malformed_citations_with_reason_codes` | Bounds are widened to whole seconds. A range inside the span can contain no events. |
| Diagnostics never print event content. | tested: `crates/agent-witness/tests/citations_cli.rs::diagnostics_never_print_event_content` | The test checks planted strings. Citation text copied from the checked file is echoed. |
| The check writes nothing to the store. | tested: `crates/agent-witness/tests/citations_cli.rs::checking_writes_nothing_to_the_store` | None known. |
| Every `report --json` evidence reference resolves. | tested: `crates/agent-witness/tests/citations_cli.rs::every_report_evidence_ref_resolves` | An event without a `raw_event_ref`, or a session id outside the citable character set, gets no reference. |
| Prose without a citation is not checked, and a file with no citations passes. | limit | A routine that requires citations must check `summary.total` itself. |

## Files agent-witness edits outside its store

| Claim | Evidence level | Boundary |
|---|---|---|
| `init` is idempotent, backs up a file before rewriting it, and leaves foreign hook entries alone. | tested: `crates/agent-witness/src/init.rs::install_is_idempotent`, `crates/agent-witness/src/init.rs::install_into_existing_file_creates_backup`, `crates/agent-witness/src/init.rs::codex_remove_preserves_foreign_handlers_even_when_they_mention_emit` | Backups are kept until you delete them. |
| A file at the `/witness` skill path that agent-witness did not write is never touched. | tested: `crates/agent-witness/src/skill.rs::install_never_touches_foreign_file`, `crates/agent-witness/src/skill.rs::remove_never_touches_foreign_file` | None known. |
| An existing statusLine command is wrapped, not replaced, and restored exactly on removal. | tested: `crates/agent-witness/src/statusline.rs::foreign_command_is_wrapped_and_restored_exactly` | Unrecognized shapes are left untouched with a warning. |
| `inventory` reads MCP server names only, never their config values. | tested: `crates/agent-witness/src/inventory.rs::json_round_trips_and_omits_secret_values` | Plugin-provided skills are not listed. |

## Privacy, retention and export

| Claim | Evidence level | Boundary |
|---|---|---|
| The capture profile defaults to `full`; `minimal` is opt-in through `agent-witness capture minimal` or `AGENT_WITNESS_CAPTURE`. An unreadable config or unknown value fails closed to `minimal`. | tested: `crates/agent-witness/src/capture.rs::default_is_full_when_nothing_is_configured`, `crates/agent-witness/src/capture.rs::corrupt_config_fails_closed_and_is_never_overwritten`, `crates/agent-witness/src/capture.rs::env_overrides_config_and_unknown_values_fail_closed` | A profile applies to records written after it is set; existing records are never rewritten. |
| Under `minimal`, no content field reaches `raw.jsonl`, `events.jsonl` or a sidecar, for every hook route, malformed input and transcript prose. | tested: `crates/witness-core/tests/capture_canaries.rs::minimal_profile_persists_no_canary_in_raw_events_or_sidecars`, `crates/agent-witness/tests/privacy_pipeline.rs::minimal_emit_never_reaches_the_daemon_and_stores_no_canary` | Allowlist, not a secret scanner: kept fields (file paths, cwd, session ids, tool names) are stored whatever they contain. Checked with synthetic canaries only. Best effort, not a data-loss-prevention guarantee. |
| A minimized record is labelled `minimal-v1` and names every omitted field; it is never presented as verbatim. | tested: `crates/witness-core/tests/capture_canaries.rs::minimal_profile_keeps_allowlisted_metadata_and_names_omissions`, `crates/witness-core/src/capture.rs::minimal_keeps_allowlisted_metadata_and_names_every_omission` | A payload that is not a JSON object is dropped whole and marked `*`. |
| A non-`full` `emit` writes the store itself and never forwards to the `watch` daemon; a daemon that resolves `minimal` minimizes what it receives. | tested: `crates/agent-witness/tests/privacy_pipeline.rs::minimal_emit_never_reaches_the_daemon_and_stores_no_canary`, `crates/agent-witness/tests/privacy_pipeline.rs::daemon_resolving_minimal_minimizes_payloads_from_a_full_emit` | The daemon reads only its own environment and the config file, not the environment of the hook process. |
| Directories the store creates are `0700` and files it creates are `0600`; existing ones keep their mode. | tested: `crates/witness-core/tests/capture_canaries.rs::new_store_directories_and_files_are_owner_only`, `crates/witness-core/tests/capture_canaries.rs::existing_directory_permissions_are_not_changed`, `crates/agent-witness/src/capture.rs::config_file_is_owner_only` | Unix only. A store created before this change keeps its old modes. Any process running as the same user can still read everything. |
| Records written before capture profiles read unchanged. | tested: `crates/witness-core/tests/capture_canaries.rs::pre_issue_98_records_without_capture_markers_still_read` | None known. |
| `prune` deletes nothing without `--yes`. | tested: `crates/agent-witness/tests/privacy_pipeline.rs::prune_dry_run_selects_old_idle_sessions_and_deletes_nothing` | There is no automatic retention; nothing is deleted unless you run `prune --yes`. |
| `prune` never deletes a session inferred active, and re-checks just before each deletion. | tested: `crates/agent-witness/tests/privacy_pipeline.rs::confirmed_prune_removes_the_session_with_its_sidecars_and_keeps_active_ones`, `crates/agent-witness/tests/privacy_pipeline.rs::a_session_that_becomes_active_after_planning_is_skipped` | "Active" is inferred (see Outcomes): a crashed session reads idle after the window, and a session stuck in an unresolved wait is never pruned. The re-check is not a lock: a hook that already opened the session's files before the rename appends into the trashed copy, and that record is deleted with it. |
| An interrupted prune leaves the store readable, and its leftovers are purged by the next `prune --yes`. | tested: `crates/witness-core/src/retention.rs::interrupted_removal_leaves_store_readable_and_is_purged_later`, `crates/agent-witness/tests/privacy_pipeline.rs::interrupted_prune_leftovers_are_reported_by_dry_run_and_purged_by_yes` | Crash-safety relies on `rename` being atomic, which holds when the trash directory and the store are on the same filesystem (both under `~/.agent-witness`). |
| `prune` never follows or removes a symlinked session directory. | tested: `crates/witness-core/src/retention.rs::symlinked_session_directory_is_never_removed_or_followed`, `crates/agent-witness/tests/privacy_pipeline.rs::prune_never_follows_a_symlinked_session_directory` | Unix tests only. |
| `export` is minimized to the same allowlist by default, whatever profile recorded the session; `--full` is an explicit opt-in. Nothing is uploaded. | tested: `crates/agent-witness/tests/privacy_pipeline.rs::default_export_is_minimized_even_for_a_full_capture_and_full_is_opt_in` | Same allowlist boundary as `minimal`. |
| A report of a minimized session shows omissions, not content or silence. | tested: `crates/agent-witness/tests/privacy_pipeline.rs::report_of_a_minimal_session_shows_omissions_not_canaries` | `report` itself is not minimized: for a `full` session it shows commands, prompts and the final message. Use `export` to share minimized data. |

## Capture health

| Claim | Evidence level | Boundary |
|---|---|---|
| `doctor` is read-only. | tested: `crates/agent-witness/tests/doctor.rs::doctor_cli_is_read_only_and_prints_json_and_text`, `crates/agent-witness/tests/doctor.rs::socket_probe_tells_a_live_daemon_from_a_stale_socket_and_writes_nothing` | It reads config files and the store and connects to the socket without sending a byte. A daemon older than this change would treat that empty connection as an empty hook input. |
| `doctor` states coverage as counts with their denominator and never prints a percentage. | tested: `crates/agent-witness/tests/doctor.rs::configured_observed_unknown_and_input_errors_are_distinguished`, `crates/agent-witness/tests/doctor.rs::nothing_configured_says_not_configured_and_points_at_init` | `observed` means at least one event is in the local store, not that the hook fires every time. The documented-event lists are copies dated in `docs_checked_on`. |
| `doctor` prints no event content. | tested: `crates/agent-witness/tests/doctor.rs::configured_observed_unknown_and_input_errors_are_distinguished`, `crates/agent-witness/tests/doctor.rs::broken_and_partial_configs_are_visible_with_remediation` | It prints file paths, session ids and hook names; a hook name that is not a plain identifier is masked. |
| Unreadable or partial hook configs are reported as such, with a remediation line. | tested: `crates/agent-witness/tests/doctor.rs::broken_and_partial_configs_are_visible_with_remediation` | Codex `config.toml` hooks, `/etc/codex/hooks.json`, plugins and hook trust are not read. |
| `emit` never waits on the daemon for more than 5 s, or 250 ms for `SessionEnd` and `Interrupt`, before writing the store itself. | tested: `crates/agent-witness/tests/hook_robustness.rs::short_budget_hook_falls_back_within_its_budget_when_the_daemon_stalls`, `crates/agent-witness/tests/hook_robustness.rs::other_hooks_fall_back_after_the_forward_deadline_when_the_daemon_stalls` | The fallback write itself is not time-bounded. |
| A duplicate delivery after a lost ack is counted, not hidden or removed. | tested: `crates/agent-witness/tests/hook_robustness.rs::lost_ack_duplicates_the_record_and_the_duplicate_is_reported`; heuristic: `crates/witness-core/src/health.rs` | Detected only by a repeated `tool_use_id` on tool hooks; other duplicates are not detected. |
| A torn last line loses only the fragment, not the next record. | tested: `crates/witness-core/src/store.rs::torn_last_line_loses_only_the_fragment_not_the_next_record` | Concurrent writers to one session file are not coordinated beyond single appends. |
| A missing result, a direct end signal and an unknown hook stay distinct from a failure, an inferred state and an ignored event. | tested: `crates/agent-witness/tests/compat_matrix.rs::a_call_without_a_result_is_no_result_and_counted_never_failed`, `crates/agent-witness/tests/compat_matrix.rs::silence_after_activity_is_running_then_inferred_idle_never_ended`, `crates/agent-witness/tests/compat_matrix.rs::an_unknown_hook_is_an_error_event_and_an_ignored_notification_changes_nothing` | Every compat fixture is synthetic (#97); none was captured from a live session. |

## Limits

| Claim | Evidence level | Boundary |
|---|---|---|
| agent-witness observes; it does not block or sandbox. `emit` prints no hook decision. | structural: `crates/agent-witness/src/emit.rs`, `crates/agent-witness/src/main.rs`; tested: `crates/agent-witness/tests/hook_robustness.rs::emit_binary_exits_zero_silently_and_never_with_the_blocking_code` | A failing `emit` exits with status 1, which Claude Code treats as a non-blocking hook error; Codex's handling was not checked. It is not a security boundary. |
| No coverage guarantee. | limit | Side effects inside `Bash("script.sh")` and anything a hook does not report are never seen. Missing evidence stays missing. |
| Records are not tamper-proof. | limit | Any process running as the same user can edit or delete the store. Append-only JSONL is not a signature. |
| Minimization is not a guarantee. | limit | The `minimal` profile and the default export keep allowlisted metadata, which can itself be sensitive. Under `full`, nothing but signal text is removed. Threat model: [ADR-0007](adr/0007-capture-profiles-retention-export.md). |
| Synthetic fixtures are labelled as synthetic. | tested: `crates/witness-core/tests/fixtures_lint.rs::failure_hook_fixture_is_explicitly_synthetic_and_doc_derived`, `crates/witness-core/tests/fixtures_lint.rs::subagent_fixtures_are_explicitly_synthetic_and_doc_derived`, `crates/witness-core/tests/fixtures_lint.rs::compat_fixtures_are_explicitly_synthetic_and_doc_derived`, `crates/witness-core/tests/fixtures_lint.rs::rollout_fixtures_are_synthetic_and_sanitized` | Labels are checked for the scenarios those tests name and for every `compat-*` directory. |

## Data inventory

| Location | What it holds | Kept until |
|---|---|---|
| `~/.agent-witness/sessions/<id>/raw.jsonl` | `full`: hook payloads as received: prompts, commands, tool input and responses, final messages, file paths, cwd; signal text omitted as described above. `minimal`: allowlisted metadata only, with `capture` and `omitted_fields`. | You delete it, or `prune --yes` selects it. |
| `~/.agent-witness/sessions/<id>/events.jsonl` | Normalized events. `full`: including assistant prose taken from the transcript. `minimal`: metadata with a `capture` marker naming omitted fields. | You delete it, or `prune --yes` selects it. |
| `~/.agent-witness/sessions/<id>/meta.json` | Session id, first-seen time, configured agent. | You delete it. |
| `~/.agent-witness/sessions/<id>/usage.json` | Per-model token totals derived from the transcript, or from the Codex rollout when that adapter is on. | You delete it. |
| `~/.agent-witness/sessions/<id>/codex_rollout.json` | Only with `--codex-rollout`: CLI versions, models, per-call-id status and exit code, aborted-turn reasons, response ids and token counters, line counts, and a read cursor (offset and hashes; the rollout path is stored only as a hash). No text from the rollout. A crash mid-write can leave a `codex_rollout.json.tmp.<pid>` file. | You delete it. |
| `~/.agent-witness/sessions/<id>/summary.json` | Derived digest data: project key and name from the first cwd, agent identity, first event time, prompt, tool, command, flag and test-command counts, and every distinct `file_path` a tool call referenced. Safe to delete; `digest` rebuilds it. A crash mid-write can leave a `summary.json.tmp.<pid>` file beside it, which nothing reads. | You delete it. |
| `~/.agent-witness/config.json` | `capture_profile` written by `agent-witness capture`. | You delete it. |
| `~/.agent-witness/prune-trash/` | Session directories mid-removal; normally empty. Non-empty only after an interrupted `prune --yes`. | The next `prune --yes`. |
| `$XDG_RUNTIME_DIR/agent-witness/witness.sock`, else `~/.agent-witness/witness.sock` | Socket for the optional `watch` daemon (mode `0600`). | `watch` exits. |
| `~/.claude/settings.json`, `~/.codex/hooks.json`, `~/.claude/skills/witness/SKILL.md`, and their `.bak-<timestamp>` backups | Hook registrations, the `/witness` skill, and the previous file content. | You delete them, or `init --remove` for the managed entries. |

There is no automatic retention, rotation, encryption or upload. Redaction is
limited to signal text (`full`) or the metadata allowlist (`minimal`); see
[ADR-0007](adr/0007-capture-profiles-retention-export.md). New directories and
files are owner-only on Unix; files created before that keep the permissions
your umask gave them. `prune` reports disk usage and deletes old sessions only
on `--yes`. Reports of `full` sessions can contain anything above; inspect one
before sharing it, or share `agent-witness export`, which is minimized by
default.

## Planned, not shipped

- Real, version-pinned hook captures and compatibility tests: #97.
- Session identity and evidence manifest: #99, #100.
- Interoperable export: #101.
