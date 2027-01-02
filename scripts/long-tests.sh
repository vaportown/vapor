#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

# Run the ignored PTY, provider, and daemon tests after the timed workspace run.
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# The daemon's unit tests that wait on script runtimes, timeouts, polls on processes, or a
# second run of their own binary. The guard in crates/vapord/src/long_run.rs checks both
# lists against the ignored unit tests, except those that need local prerequisites.
VAPORD_LONG_RUN=(
  approvals::tests::a_trail_without_record_approvals_is_detected
  auto_claim::tests::a_codex_reset_is_used_before_it_is_lost
  auto_claim::tests::login_display_keeps_distinct_unix_profile_names_separate
  auto_claim::tests::login_display_uses_the_effective_store_and_onboarding_comparison
  auto_claim::tests::managed_login_is_local_and_follows_the_profile_that_was_probed
  auto_claim::tests::nothing_uses_a_codex_login_while_nobody_is_signed_in_to_it
  auto_claim::tests::probe_claims_once_for_an_exhausted_native_account
  auto_claim::tests::probe_keeps_the_credit_when_a_condition_is_missing
  auto_claim::tests::probe_refreshes_the_native_login_display
  auto_claim::tests::sessions_at_the_same_limit_share_only_the_outstanding_check
  auto_claim::tests::uncertain_or_unconfirmed_claims_are_not_retried_after_the_cooldown
  child::tests::cancelled_routing_hook_stops_its_owned_descendant
  child::tests::hook_group_rejects_a_live_child_outside_its_owned_group
  child::tests::routing_execution_deadline_kills_and_reaps_the_owned_child
  child::tests::routing_timeout_stops_descendant_after_its_parent_exits
  claude_login::tests::a_browser_error_never_reaches_the_response_or_the_record
  claude_login::tests::a_different_browser_login_aborts_without_a_click_and_opens_the_record
  claude_login::tests::a_panicking_renewal_is_a_failure_with_the_retry_wait
  claude_login::tests::a_probe_pass_reads_the_expiry_of_a_profile_one_harness_owns
  claude_login::tests::a_renewal_clicks_authorize_once_verifies_the_new_expiry_and_clears_the_record
  claude_login::tests::a_sign_in_can_return_from_needs_you_without_a_session
  claude_login::tests::a_sign_in_that_lands_inside_the_window_counts_as_a_failure
  claude_login::tests::a_sign_in_without_a_date_can_be_cancelled_and_retried
  claude_login::tests::an_unreachable_browser_stops_before_claude_code_starts
  claude_login::tests::removing_a_login_before_its_first_prompt_cancels_the_renewal
  command::shutdown::tests::a_signal_right_after_registration_reaches_the_shutdown_path
  command::shutdown::tests::a_stop_in_the_last_moments_of_a_restart_ends_the_daemon
  home::reclaim::tests::automatic_cleanup_requires_the_original_checkout_at_session_start
  home::reclaim::tests::reviewed_worktrees_age_after_merge_and_survive_reuse_or_interruption
  home::reclaim::tests::schedule_binds_the_reviewed_paths_and_stops_after_a_pause_or_replacement
  home::reclaim::tests::shepherd_finds_merged_session_worktrees_on_its_own
  home::reclaim::tests::squash_merge_needs_the_ended_sessions_exact_head_and_age
  home::reclaim::tests::test_output_needs_a_dedicated_ignored_cache_with_its_own_tag
  missions::desk::tests::a_failed_git_probe_never_starts_a_worker_in_the_original_folder
  missions::desk::tests::a_mission_requires_the_latest_field_pass_across_a_restart
  missions::desk::tests::a_worker_waits_until_git_works_again_and_the_log_says_so_once
  missions::desk::tests::a_worktree_waits_across_restart_and_retries_on_the_same_branch
  missions::desk::tests::an_ignored_report_keeps_the_workers_copy_after_the_merge_and_the_log_says_where
  missions::desk::tests::extra_work::twenty_workers_share_one_login_and_yield_to_ordinary_demand
  missions::desk::tests::tidy_rechecks_a_merged_copy_after_the_manager_forgets_the_worker
  missions::git::tests::a_copy_stays_until_its_work_is_merged
  missions::git::tests::a_manager_gets_only_names_and_counts_outside_its_folder
  missions::git::tests::a_partial_clone_counts_the_files_it_has
  missions::git::tests::an_ignored_report_keeps_the_copy_but_build_caches_can_go
  missions::git::tests::local_cleanup_requires_the_workers_commit_on_the_mission_branch
  missions::git::tests::low_space_waits_before_making_a_branch_or_directory
  missions::git::tests::measure_the_checked_out_commit_including_sibling_folders
  probe::tests::a_global_agy_meter_cannot_be_copied_to_multiple_accounts
  probe::tests::a_limit_stays_with_the_account_that_reached_it
  probe::tests::native_claude_probe_lifts_session_limit_on_model_only_cap_and_preserves_timed_hold
  probe::tests::grok_verifies_the_same_login_before_and_after_each_meter
  probe::tests::private_agy_meters_confirm_the_login_before_and_after_the_reading
  probe::tests::probes_antigravity_via_agy_usage_json
  probe::tests::probes_multiple_accounts_concurrently
  probe::tests::a_native_usage_drop_between_probes_is_kept_as_a_reset
  probe::tests::probes_native_claude_and_codex_with_json_fallback
  probe::tests::refresh_reads_the_sign_in_of_a_claude_harness_with_no_profile_directory
  probe::tests::refresh_respects_native_claude_signout_and_profile_scope
  rex_client::tests::a_rex_query_that_never_answers_is_stopped_at_the_deadline
  rex_client::tests::focus_is_one_rex_call
  rex_client::tests::focus_reports_an_app_that_did_not_switch_and_a_closed_session
  rex_client::tests::focus_with_no_rex_server_finds_no_session
  rex_client::tests::focus_that_gets_no_answer_fails_and_starts_nothing_more
  state::agy_profiles::tests::private_agy_verifies_both_clients_before_accepting_a_default
  state::slot_owner::only_the_named_login_gets_a_lease_across_a_restart
  state::tests::usage_probes_sync_meter_readiness_across_exhaustion_and_recovery
  update::tests::the_next_release_starts_in_the_place_of_the_service
)

# Give the real Git probe its own process. Running it alongside the other
# subprocess fixtures can exhaust the same five seconds it has in the daemon.
VAPORD_GIT_PROBE=(
  missions::observe::tests::git_uses_only_project_refs_and_never_treats_a_ref_as_an_option
)

# Cargo's options for the packages of this run. What is tested together decides the features of what it shares, so
# after other tests with the same options, nothing here is built again.
read -ra tested <<< "${TESTED:---workspace}"

if [[ "$#" -eq 0 ]]; then set -- core pty wrapper providers daemon_api vapord_lib; fi
if [[ "$#" -gt 1 ]]; then
  # A failure in one part doesn't hide those of the next.
  failed=0
  for part in "$@"; do bash "$0" "$part" || failed=1; done
  exit "$failed"
fi
case "$1" in
  core) package=vapor-core ;;
  pty | wrapper) package=vapor ;;
  providers) package=vapor-providers ;;
  daemon_api | vapord_lib) package=vapord ;;
  *)
    echo "Unknown part $1. Choose core, pty, wrapper, providers, daemon_api, or vapord_lib." >&2
    exit 2
    ;;
esac
packages=$(cargo tree --manifest-path "$ROOT_DIR/Cargo.toml" --quiet "${tested[@]}" --depth 0 --prefix none --format '{p}')
if [[ $'\n'"$packages" != *$'\n'"$package v"* ]]; then
  echo "This run doesn't test $package, so it leaves out $1."
  exit 0
fi
case "$1" in
  core)
    # The list at a limit, on many more pools of logins than the timed run tries.
    PROPTEST_CASES=200000 cargo test --manifest-path "$ROOT_DIR/Cargo.toml" "${tested[@]}" --lib --quiet -- order::tests::
    ;;
  pty)
    cargo test --manifest-path "$ROOT_DIR/Cargo.toml" "${tested[@]}" --no-fail-fast --test e2e_pty_rotation --test first_session --quiet -- --ignored
    ;;
  wrapper)
    # Other ignored tests in the library of vapor need an installed client.
    cargo test --manifest-path "$ROOT_DIR/Cargo.toml" "${tested[@]}" --lib --quiet -- --ignored swap::tests:: home_link::tests:: harness_login::tests::
    ;;
  providers)
    # Other libraries have ignored tests, too. scripts/verify-repo.sh knows the files of these.
    cargo test --manifest-path "$ROOT_DIR/Cargo.toml" "${tested[@]}" --lib --quiet -- --ignored claude_reset::tests:: claude_usage::tests::
    ;;
  daemon_api)
    cargo test --manifest-path "$ROOT_DIR/Cargo.toml" "${tested[@]}" --test daemon_api --quiet -- --ignored
    ;;
  vapord_lib)
    # On larger Macs, launching 16 process fixtures together can exhaust
    # the native status deadline. Keep that deadline and the caller's choice.
    if [[ "$OSTYPE" == darwin* && -z "${RUST_TEST_THREADS+x}" ]] &&
        [ "$(getconf _NPROCESSORS_ONLN)" -gt 8 ]; then
      export RUST_TEST_THREADS=8
    fi
    # Without names, --ignored would run every ignored unit test in the workspace,
    # including ones that write tracked files or need the network.
    if [[ "${#VAPORD_LONG_RUN[@]}" -eq 0 || "${#VAPORD_GIT_PROBE[@]}" -ne 1 ]]; then
      echo "Expected one isolated Git probe and a nonempty list of daemon tests." >&2
      exit 1
    fi
    cargo test --manifest-path "$ROOT_DIR/Cargo.toml" "${tested[@]}" --lib --quiet -- --ignored --exact "${VAPORD_GIT_PROBE[@]}"
    cargo test --manifest-path "$ROOT_DIR/Cargo.toml" "${tested[@]}" --lib --quiet -- --ignored --exact "${VAPORD_LONG_RUN[@]}"
    ;;
esac
