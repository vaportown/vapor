#!/usr/bin/env bash
# Only for one run: tests again without each repair for Antigravity, and names the tests that notice.
set -uo pipefail
part=$1 out="$RUNNER_TEMP/proof.txt"; shift
which=("$@")
units=(antigravity agy kept_steps interrupted worker)
terminal=(
  real_pty_antigravity_quota_after_a_long_turn_continues_the_unfinished_request
  real_pty_antigravity_quota_after_a_recap_continues_what_was_asked_since
)
units() { cargo test --no-fail-fast "${which[@]}" --lib --bins -- "${units[@]}"; }
terminal() { cargo test --no-fail-fast "${which[@]}" --test e2e_pty_rotation -- --ignored "${terminal[@]}"; }
export VAPOR_OFF
mkdir -p "$RUNNER_TEMP/logs"
without() { # which tests, repairs...
  local tests=$1 log; shift
  for VAPOR_OFF in nothing "$@"; do
    log="$RUNNER_TEMP/logs/proof-$tests-$VAPOR_OFF.log"
    "$tests" > "$log" 2>&1
    grep -hE '^test .*(ok|FAILED)$' "$log" | sed -E 's/^test (.*::)?//; s/ \.\.\. / /' | sort -u > "$log.names"
    echo "$tests without $VAPOR_OFF: $(grep -c ' ok$' "$log.names") passed, failed: $(sed -n 's/ FAILED$//p' "$log.names" | tr '\n' ' ')" | tee -a "$out"
  done
}
: > "$out"
case "$part" in
  test-providers)
    without units frame middle middle-count earlier-middle request-middle so-far shortened-request go-on tool-open woken \
      ended named unread log-paths
    # Thousands of made-up conversations show what the usual hundred can miss.
    VAPOR_OFF=many cargo test "${which[@]}" --lib -- the_kept_steps_tell \
      > "$RUNNER_TEMP/logs/proof-many.log" 2>&1
    grep -hE '^test .*(ok|FAILED)$|minimal failing|finished in' "$RUNNER_TEMP/logs/proof-many.log" | cut -c1-600 | tee -a "$out" ;;
  test-vapor)
    without units frame middle
    without terminal frame named recap-stays ;;
  test-vapord) echo "nothing to prove here" | tee -a "$out" ;;
esac
# A run like this one must never count as passed.
exit 1
