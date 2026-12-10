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
  auto_claim::tests::probe_claims_once_for_an_exhausted_native_account
  auto_claim::tests::probe_keeps_the_credit_when_a_condition_is_missing
  auto_claim::tests::uncertain_or_unconfirmed_claims_are_not_retried_after_the_cooldown
  plugins::tests::cancelled_routing_hook_stops_its_owned_descendant
  plugins::tests::max_concurrency_serializes_parallel_invocations
  plugins::tests::routing_timeout_stops_descendant_after_its_parent_exits
  plugins::tests::slow_plugin_is_killed_on_timeout
  probe::tests::probes_multiple_accounts_concurrently
  probe::tests::refresh_respects_native_claude_signout_and_profile_scope
  rex_client::tests::list_sessions_inspects_sessions_together
)

# Every step selects what the timed run selects, so the test binaries it built are
# reused, not rebuilt with other features.
run_step() {
  case "$1" in
    pty)
      # The slowest PTY trials (LONG_RUN in crates/vapor/tests/e2e_pty_rotation.rs).
      cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace --exclude vapor-view-peers --test e2e_pty_rotation --quiet -- --ignored
      ;;
    engine)
      # The program engine's costly tests (crates/vapor-program/tests/engine/long_run.rs).
      cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace --exclude vapor-view-peers --test engine --quiet -- --ignored
      # Its unit tests that need the test probe (LONG_RUN_PROBE in the same file).
      cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace --exclude vapor-view-peers --lib --quiet -- --ignored engine_probe::
      ;;
    daemon_api)
      # Tests that run plugin processes, an installed copy, or real rename pauses
      # (crates/vapord/tests/long_run/mod.rs).
      cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace --exclude vapor-view-peers --test daemon_api --quiet -- --ignored
      ;;
    vapord_lib)
      # Without names, --ignored would run every ignored unit test in the workspace,
      # including ones that write tracked files or need the network.
      if [[ "${#VAPORD_LONG_RUN[@]}" -eq 0 ]]; then
        echo "VAPORD_LONG_RUN is empty" >&2
        exit 1
      fi
      cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace --exclude vapor-view-peers --lib --quiet -- --ignored --exact "${VAPORD_LONG_RUN[@]}"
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
