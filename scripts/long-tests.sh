#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Runs the tests the timed workspace run leaves out, as libtest leaves out an ignored
# test. `cargo test --workspace` (the local gate) skips them; this runs every one of them.
#
#   bash scripts/long-tests.sh [step ...]     steps: pty engine daemon_api vapord_lib
#
# With no step, it runs all four. scripts/check-budgets.sh runs all four right after the
# timed run, in the required Fast job; the macOS smoke job runs pty, daemon_api and
# vapord_lib. Each list has a guard test that checks it against the ignored tests of its
# binary and checks the step's command below, as the whole line. Each step prints its
# time as a report, not a limit, and a failing step still prints the times before it.
# scripts/check-ignored-tests.py requires the default line below as written.
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# The daemon's unit tests that wait on script runtimes, timeouts, polls on processes, or a
# second run of their own binary. The guard in crates/vapord/src/long_run.rs checks that
# this list is exactly the ignored unit tests (but one needing a Rex install).
VAPORD_LONG_RUN=(
  approvals::tests::a_trail_without_record_approvals_is_detected
  auto_claim::tests::login_display_keeps_distinct_unix_profile_names_separate
  auto_claim::tests::login_display_uses_the_effective_store_and_onboarding_comparison
  auto_claim::tests::managed_login_is_local_and_follows_the_profile_that_was_probed
  auto_claim::tests::probe_claims_once_for_an_exhausted_native_account
  auto_claim::tests::probe_keeps_the_credit_when_a_condition_is_missing
  auto_claim::tests::probe_refreshes_the_native_login_display
  auto_claim::tests::sessions_at_the_same_limit_share_only_the_outstanding_check
  auto_claim::tests::uncertain_or_unconfirmed_claims_are_not_retried_after_the_cooldown
  claude_login::tests::a_browser_error_never_reaches_the_response_or_the_record
  claude_login::tests::a_different_browser_login_aborts_without_a_click_and_opens_the_record
  claude_login::tests::a_panicking_renewal_is_a_failure_with_the_retry_wait
  claude_login::tests::a_probe_pass_reads_the_expiry_of_a_profile_one_harness_owns
  claude_login::tests::a_renewal_clicks_authorize_once_verifies_the_new_expiry_and_clears_the_record
  claude_login::tests::a_sign_in_that_lands_inside_the_window_counts_as_a_failure
  claude_login::tests::an_unreachable_browser_stops_before_claude_code_starts
  command::shutdown::tests::a_sigterm_right_after_registration_reaches_the_shutdown_path
  missions::tests::lost_launch_claim_refunds_once_and_fences_a_late_wrapper
  missions::tests::mission_authority_checkpoint_and_incomplete_receipt_survive_recovery
  plugins::tests::cancelled_routing_hook_stops_its_owned_descendant
  plugins::tests::capability_plugin_handles_claim_reset_and_diagnostic_stdout
  plugins::tests::hook_group_rejects_a_live_child_outside_its_owned_group
  plugins::tests::invalid_action_diagnostics_do_not_echo_response_values
  plugins::tests::max_concurrency_serializes_parallel_invocations
  plugins::tests::observer_plugin_receives_exact_session_ended_json
  plugins::tests::plugin_processes_do_not_inherit_daemon_auth_or_relay_tokens
  plugins::tests::routing_execution_deadline_kills_and_reaps_the_owned_child
  plugins::tests::routing_timeout_stops_descendant_after_its_parent_exits
  plugins::tests::slow_plugin_is_killed_on_timeout
  plugins::tests::test_plugin_runs_named_hook_and_returns_stdout_summary
  plugins::tests::the_example_plugins_load_and_the_example_namer_answers
  probe::tests::a_global_agy_meter_cannot_be_copied_to_multiple_accounts
  probe::tests::probes_antigravity_via_agy_usage_json
  probe::tests::probes_multiple_accounts_concurrently
  probe::tests::a_native_usage_drop_between_probes_is_kept_as_a_reset
  probe::tests::probes_native_claude_and_codex_with_json_fallback
  probe::tests::refresh_reads_the_sign_in_of_a_claude_harness_with_no_profile_directory
  probe::tests::refresh_respects_native_claude_signout_and_profile_scope
  rex_client::tests::a_rex_query_that_never_answers_is_stopped_at_the_deadline
  rex_client::tests::cli_rex_client_list_sessions_inspects_and_focus_skips_cli_clients
  rex_client::tests::focus_is_one_rex_call
  rex_client::tests::focus_reports_an_app_that_did_not_switch_and_a_closed_session
  rex_client::tests::focus_with_no_rex_server_finds_no_session
  rex_client::tests::list_sessions_inspects_sessions_together
  rex_client::tests::missing_replies::a_legacy_rex_gets_only_one_launch_after_a_lost_reply
  rex_client::tests::missing_replies::a_post_send_disconnect_uses_the_guarded_replay
  rex_client::tests::missing_replies::a_recorded_launch_recovers_the_same_request_on_the_same_rex_instance
  rex_client::tests::missing_replies::a_resume_retries_the_exact_rex_request_after_a_lost_acknowledgement
  rex_client::tests::missing_replies::a_split_never_confirms_or_closes_the_anchor_as_the_new_pane
  rex_client::tests::missing_replies::an_unresponsive_initial_resume_leaves_the_launch_uncertain
  rex_client::tests::missing_replies::focus_that_gets_no_answer_fails_and_starts_nothing_more
  rex_client::tests::missing_replies::pane_titles_only_cross_stdin_and_a_failure_never_replays_swaps
  rex_client::tests::missing_replies::refusal_or_lost_reply_then_restart_does_not_fall_back_to_another_launch
  rex_client::tests::missing_replies::retry_failure_does_not_turn_a_missing_launch_receipt_into_a_rejection
  scoped_settings::tests::mission_selection_uses_the_release_available_after_preview
  state::slot_owner::preview_admission_and_lease_agree_across_a_restart
  state::tests::usage_probes_sync_meter_readiness_across_exhaustion_and_recovery
)

# Every step selects what the timed run selects, so the test binaries it built are
# reused, not rebuilt with other features.
run_step() {
  local -a pkg_args=()
  if [[ -n "${VAPOR_LONG_TEST_PACKAGES:-}" ]]; then
    read -r -a pkg_args <<< "${VAPOR_LONG_TEST_PACKAGES//$'\n'/ }"
  fi
  case "$1" in
    pty)
      # The slowest PTY trials (LONG_RUN in crates/vapor/tests/e2e_pty_rotation.rs).
      if [[ "${#pkg_args[@]}" -gt 0 ]]; then
        cargo test --manifest-path "$ROOT_DIR/Cargo.toml" "${pkg_args[@]}" --test e2e_pty_rotation --quiet -- --ignored
      else
        cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace --exclude vapor-view-peers --test e2e_pty_rotation --quiet -- --ignored
      fi
      ;;
    engine)
      # The program engine's costly tests (crates/vapor-program/tests/engine/long_run.rs).
      if [[ "${#pkg_args[@]}" -gt 0 ]]; then
        cargo test --manifest-path "$ROOT_DIR/Cargo.toml" "${pkg_args[@]}" --test engine --quiet -- --ignored
        cargo test --manifest-path "$ROOT_DIR/Cargo.toml" "${pkg_args[@]}" --lib --quiet -- --ignored engine_probe::
      else
        cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace --exclude vapor-view-peers --test engine --quiet -- --ignored
        # Its unit tests that need the test probe (LONG_RUN_PROBE in the same file).
        cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace --exclude vapor-view-peers --lib --quiet -- --ignored engine_probe::
      fi
      ;;
    daemon_api)
      # Tests that run plugin processes, an installed copy, or real rename pauses
      # (crates/vapord/tests/long_run/mod.rs).
      if [[ "${#pkg_args[@]}" -gt 0 ]]; then
        cargo test --manifest-path "$ROOT_DIR/Cargo.toml" "${pkg_args[@]}" --test daemon_api --quiet -- --ignored
      else
        cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace --exclude vapor-view-peers --test daemon_api --quiet -- --ignored
      fi
      ;;
    vapord_lib)
      # On larger Macs, launching 16 process fixtures together can exhaust
      # the native status deadline. Keep that deadline and the caller's choice.
      if [[ "$OSTYPE" == darwin* && -z "${RUST_TEST_THREADS+x}" ]] &&
          [ "$(getconf _NPROCESSORS_ONLN)" -gt 8 ]; then
        local -x RUST_TEST_THREADS=8
      fi
      # Without names, --ignored would run every ignored unit test in the workspace,
      # including ones that write tracked files or need the network.
      if [[ "${#VAPORD_LONG_RUN[@]}" -eq 0 ]]; then
        echo "VAPORD_LONG_RUN is empty" >&2
        exit 1
      fi
      if [[ "${#pkg_args[@]}" -gt 0 ]]; then
        cargo test --manifest-path "$ROOT_DIR/Cargo.toml" "${pkg_args[@]}" --lib --quiet -- --ignored --exact "${VAPORD_LONG_RUN[@]}"
      else
        cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace --exclude vapor-view-peers --lib --quiet -- --ignored --exact "${VAPORD_LONG_RUN[@]}"
      fi
      ;;
    *)
      echo "unknown step: $1 (steps: pty engine daemon_api vapord_lib)" >&2
      exit 2
      ;;
  esac
}

now_ms() { python3 -c 'import time; print(int(time.time()*1000))'; }

if [[ "$#" -eq 0 ]]; then set -- pty engine daemon_api vapord_lib; fi
TOTAL_START="$(now_ms)"
REPORT=""
STEP=""
# A failing step ends the script (set -e); the timings gathered so far still print.
report_failure() {
  local code=$?
  if [[ -n "$STEP" ]]; then
    printf '%s' "$REPORT"
    echo "After the timed run: ${STEP} failed after $(($(now_ms) - START)) ms (exit ${code})"
  fi
}
trap report_failure EXIT
for step in "$@"; do
  STEP="$step"
  START="$(now_ms)"
  run_step "$step"
  REPORT="${REPORT}After the timed run: ${step} $(($(now_ms) - START)) ms
"
done
STEP=""
printf '%s' "$REPORT"
echo "After the timed run: total $(($(now_ms) - TOTAL_START)) ms (a report, not a limit)"
