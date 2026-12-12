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
| The raw hook payload is stored verbatim next to the normalized event. | tested: `crates/witness-core/src/store.rs::append_raw_then_read_raw_round_trips_verbatim`, `crates/agent-witness/tests/codex_pipeline.rs::configured_codex_fallback_preserves_payload_identity_and_honest_status` | Under the default `full` capture profile, except the signal-text omission below. Records written under `minimal` are not verbatim and say so (see Privacy, retention and export). |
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

## Task and run lineage

| Claim | Evidence level | Boundary |
|---|---|---|
| A session joins a task only through a declaration (`AGENT_WITNESS_*` variables seen by `emit`, or `tasks bind`); a session without one is `none`, including an unrelated concurrent session in the same repository. | tested: `crates/agent-witness/tests/task_lineage.rs::unrelated_concurrent_session_in_the_same_repository_stays_unrelated`, `crates/agent-witness/src/tasks.rs::undeclared_sessions_never_join_a_task` | Declared means stated, not verified. Whether Claude Code and Codex pass the launching environment to hook commands was not checked live (#97); the fixture is synthetic. |
| Two agents, a retry, a handoff and a declared worker across several worktrees resolve to one task with typed links; subagents inside a session are listed as observed. | tested: `crates/agent-witness/tests/task_lineage.rs::two_agents_retry_worker_and_handoff_link_across_worktrees`, `crates/agent-witness/tests/task_lineage.rs::lineage_view_is_deterministic_and_matches_goldens` | A link is only as true as whoever declared it. Hooks never report a parent across sessions, so a run's parent is `declared` or `unknown`. |
| Env/bind disagreements are `conflicting` with every value kept, and a conflicting session's attempts and links stay with the run they were declared for; a declaration without a task id binds nothing and is disclosed as `rejected`. | tested: `crates/agent-witness/tests/task_lineage.rs::conflicting_and_rejected_context_is_disclosed_not_guessed`, `crates/witness-core/src/task.rs::env_and_bind_disagreement_is_conflicting_and_keeps_both_values`, `crates/witness-core/src/task.rs::attempts_stay_with_the_run_they_were_declared_for`, `crates/agent-witness/src/tasks.rs::a_conflicting_sessions_links_stay_with_the_run_they_were_declared_for`, `crates/agent-witness/src/tasks.rs::a_runs_attempts_come_only_from_declarations_for_that_run` | A later `bind` replaces an earlier `bind`; the count of distinct replaced binds is reported. |
| A sidecar with lines but none readable is `unreadable` (membership unknown), never `none` and never grouped with undeclared sessions; a session that cannot be read at all is skipped and counted instead of failing the view. | tested: `crates/witness-core/src/task.rs::a_sidecar_with_only_unparsed_lines_is_unreadable_not_none`, `crates/agent-witness/src/tasks.rs::a_sidecar_with_no_readable_line_is_unreadable_not_undeclared`, `crates/agent-witness/src/tasks.rs::an_unreadable_session_is_skipped_and_counted_not_fatal` | A skipped session is counted, not named. |
| Declared ids never hold `/` or `..`; labels are never an absolute or home-relative path, `..`, a `//` (so `scheme://`) URL or embedded userinfo (`user:secret@host/...`, `git@host:...`); a rejected field is named without its value. | tested: `crates/witness-core/src/task.rs::paths_urls_and_bad_ids_are_rejected_by_name_without_their_values`, `crates/witness-core/src/task.rs::userinfo_and_scp_labels_are_rejected_but_relative_and_version_labels_pass`, `crates/agent-witness/src/tasks.rs::bind_requires_an_exact_session_id_and_refuses_invalid_fields` | Shape and length rules, not a secret scanner: a relative-looking label such as `a/b/c` is accepted because `owner/repo` needs `/`, and a secret that fits the rules is stored. |
| A failed sidecar write never fails `emit`: the hook record is stored and the failure is printed. | tested: `crates/agent-witness/tests/task_lineage.rs::a_failed_sidecar_write_never_fails_emit_or_loses_the_hook_record` | That declaration is lost; `tasks bind` can record it afterwards. |
| Declarations never touch event or raw records, and stores written before them read as context `none`. | tested: `crates/witness-core/src/store.rs::task_declarations_never_create_a_session_and_repeats_are_skipped`, `crates/agent-witness/tests/task_lineage.rs::records_written_before_task_context_stay_readable_as_none` | None known. |
| Declared ids survive the `minimal` capture profile and appear in the minimized `export`. | tested: `crates/agent-witness/tests/task_lineage.rs::declared_ids_survive_minimal_capture_and_minimized_export` | They are user-chosen labels; anything put in them is kept. |
| The inferred repository grouping in the task view is labelled and never used as task identity. | tested: `crates/agent-witness/tests/task_lineage.rs::unrelated_concurrent_session_in_the_same_repository_stays_unrelated` | Except for Claude Code worktree paths, grouping reads `.git` on disk when the view runs (`inferred_as_of_now`). |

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
| Under `minimal`, no content field reaches `raw.jsonl`, `events.jsonl` or a sidecar, for every hook route, malformed input and transcript prose. | tested: `crates/witness-core/tests/capture_canaries.rs::minimal_profile_persists_no_canary_in_raw_events_or_sidecars`, `crates/agent-witness/tests/privacy_pipeline.rs::minimal_emit_never_reaches_the_daemon_and_stores_no_canary` | Allowlist, not a secret scanner: kept fields (file paths, cwd, session ids, tool names) are stored whatever they contain. Checked with synthetic canaries only. Best effort, not a data-loss-prevention guarantee. The `task-context.jsonl` sidecar holds declared labels, not hook content, and is kept under every profile (ADR-0010). |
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

## Limits

| Claim | Evidence level | Boundary |
|---|---|---|
| agent-witness observes; it does not block or sandbox. `emit` prints no hook decision. | structural: `crates/agent-witness/src/emit.rs`, `crates/agent-witness/src/main.rs` | A failing `emit` exits with status 1, which Claude Code treats as a non-blocking hook error; Codex's handling was not checked. It is not a security boundary. |
| No coverage guarantee. | limit | Side effects inside `Bash("script.sh")` and anything a hook does not report are never seen. Missing evidence stays missing. |
| Records are not tamper-proof. | limit | Any process running as the same user can edit or delete the store. Append-only JSONL is not a signature. |
| Minimization is not a guarantee. | limit | The `minimal` profile and the default export keep allowlisted metadata, which can itself be sensitive. Under `full`, nothing but signal text is removed. Threat model: [ADR-0007](adr/0007-capture-profiles-retention-export.md). |
| Synthetic fixtures are labelled as synthetic. | tested: `crates/witness-core/tests/fixtures_lint.rs::failure_hook_fixture_is_explicitly_synthetic_and_doc_derived`, `crates/witness-core/tests/fixtures_lint.rs::subagent_fixtures_are_explicitly_synthetic_and_doc_derived` | Labels are checked for the scenarios those tests name. |

## Data inventory

| Location | What it holds | Kept until |
|---|---|---|
| `~/.agent-witness/sessions/<id>/raw.jsonl` | `full`: hook payloads as received: prompts, commands, tool input and responses, final messages, file paths, cwd; signal text omitted as described above. `minimal`: allowlisted metadata only, with `capture` and `omitted_fields`. | You delete it, or `prune --yes` selects it. |
| `~/.agent-witness/sessions/<id>/events.jsonl` | Normalized events. `full`: including assistant prose taken from the transcript. `minimal`: metadata with a `capture` marker naming omitted fields. | You delete it, or `prune --yes` selects it. |
| `~/.agent-witness/sessions/<id>/meta.json` | Session id, first-seen time, configured agent. | You delete it. |
| `~/.agent-witness/sessions/<id>/usage.json` | Per-model token totals derived from the transcript. | You delete it. |
| `~/.agent-witness/sessions/<id>/summary.json` | Derived digest data: project key and name from the first cwd, agent identity, first event time, prompt, tool, command, flag and test-command counts, and every distinct `file_path` a tool call referenced. Safe to delete; `digest` rebuilds it. A crash mid-write can leave a `summary.json.tmp.<pid>` file beside it, which nothing reads. | You delete it. |
| `~/.agent-witness/sessions/<id>/task-context.jsonl` | Declared task context: validated task/run ids, attempt, typed links, repository / issue / PR references, version labels, host alias, source (`env` or `bind`) and time; rejected field names without values. Written only when `AGENT_WITNESS_*` variables are set or `tasks bind` runs. | You delete it, or `prune --yes` selects its session. |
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
- Live validation that hook commands receive `AGENT_WITNESS_*` variables: #97.
- Evidence manifest: #100.
- Interoperable export: #101.
