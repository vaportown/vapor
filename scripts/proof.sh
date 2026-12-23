#!/usr/bin/env bash
# Only for one run: tests again without each repair that the first run didn't cover, and names the tests that notice.
set -uo pipefail
part=$1 out="$RUNNER_TEMP/proof.txt"; shift
which=("$@")
units=(
  what_vapor_types_behind_a_server_error_leaves_the_request_open
  claude_can_describe_its_surroundings_behind_the_handoff_before_a_refusal
  a_request_that_was_taken_back_stays_so_after_any_amount_of_work
  the_kept_steps_tell_every_reader_what_the_whole_files_tell
  a_followup_that_could_not_be_typed_is_tried_again
  a_task_from_vapor_is_checked_for_work_left_and_news_of_a_merge_is_not
)
units() { cargo test --no-fail-fast "${which[@]}" --lib --bins -- "${units[@]}"; }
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
    without units open go-on-word go-on-row surroundings agy-number
    # Thousands of made-up conversations show what the usual hundred can miss.
    VAPOR_OFF=many cargo test "${which[@]}" --lib -- the_kept_steps_tell following_a_file_in_pieces \
      > "$RUNNER_TEMP/logs/proof-many.log" 2>&1
    grep -hE '^test .*(ok|FAILED)$|minimal failing|finished in' "$RUNNER_TEMP/logs/proof-many.log" | cut -c1-600 | tee -a "$out" ;;
  test-vapor) without units refused news-alone ;;
  test-vapord) echo "nothing to prove here" | tee -a "$out" ;;
esac
