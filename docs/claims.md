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
| The raw hook payload is stored verbatim next to the normalized event. | tested: `crates/witness-core/src/store.rs::append_raw_then_read_raw_round_trips_verbatim`, `crates/agent-witness/tests/codex_pipeline.rs::configured_codex_fallback_preserves_payload_identity_and_honest_status`, `crates/witness-core/src/receiver.rs::invalid_utf8_inside_a_json_string_is_marked_and_never_projected` | Except the signal-text omission below. Nothing else is redacted. Input that was not valid UTF-8 is stored as a lossy decoding (invalid bytes replaced by U+FFFD), marked `lossy_utf8: true`, and its event is an `error` event. |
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
| Synthetic fixtures are labelled as synthetic. | tested: `crates/witness-core/tests/fixtures_lint.rs::failure_hook_fixture_is_explicitly_synthetic_and_doc_derived`, `crates/witness-core/tests/fixtures_lint.rs::subagent_fixtures_are_explicitly_synthetic_and_doc_derived`, `crates/witness-core/tests/fixtures_lint.rs::compat_fixtures_are_explicitly_synthetic_and_doc_derived` | Labels are checked for the scenarios those tests name and for every `compat-*` directory. |

## Data inventory

| Location | What it holds | Kept until |
|---|---|---|
| `~/.agent-witness/sessions/<id>/raw.jsonl` | Hook payloads as received: prompts, commands, tool input and responses, final messages, file paths, cwd. Signal text is omitted as described above. | You delete it. |
| `~/.agent-witness/sessions/<id>/events.jsonl` | Normalized events, including assistant prose taken from the transcript. | You delete it. |
| `~/.agent-witness/sessions/<id>/meta.json` | Session id, first-seen time, configured agent. | You delete it. |
| `~/.agent-witness/sessions/<id>/usage.json` | Per-model token totals derived from the transcript. | You delete it. |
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
