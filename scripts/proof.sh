#!/usr/bin/env bash
# Only for one run: tests again without each repair that the first run didn't cover, and names the tests that notice.
set -uo pipefail
part=$1 out="$RUNNER_TEMP/proof.txt"; shift
which=("$@")
units=(
  the_kept_steps_tell_every_reader_what_the_whole_files_tell the_result_of_a_job_begins_a_turn_of_its_own
  an_answer_waits_for_an_earlier_requests_agent_but_not_for_its_server
  claude_can_describe_its_surroundings_behind_the_handoff_before_a_refusal
  a_message_that_vapor_typed_into_the_next_client_waits_no_more work_that_ended_without_a_notice_of_its_own_is_not_running
  an_agent_that_a_message_woke_up_runs_until_its_next_notice pictures_never_hide_what_was_asked_before_a_limit
  news_alone_is_never_the_work_to_go_on_with news_does_not_end_the_work_that_was_open_before_it
  news_that_the_agent_went_to_work_on_is_its_task a_task_from_vapor_goes_on_like_one_from_the_person
  a_handoff_that_nobody_could_fill_leaves_the_next_step_to_the_person
  a_limit_goes_on_with_the_work_that_it_cut_off_whoever_began_it a_client_with_the_same_conversation_hears_only_what_it_cannot_know
  an_answer_is_a_stop_on_the_way_while_a_task_or_an_agent_of_the_request_goes_on
  adapter_handoff_writes_private_json_and_blocks_transcript_leaks
  a_late_antigravity_step_from_the_second_of_the_notice_came_before_it
  a_later_refusal_does_not_replay_over_work_or_another_request a_worker_that_waits_for_its_own_task_has_no_answer_yet
  a_retry_that_could_not_be_typed_is_tried_again a_long_antigravity_turn_ends_like_a_short_one
)
terminal=(
  real_pty_claude_limit_after_a_long_turn_continues_the_unfinished_request
  real_pty_claude_limit_while_working_on_a_message_from_vapor_continues_that_work
  real_pty_claude_limit_while_its_agents_run_continues_the_request_in_codex
  real_pty_codex_refusal_after_three_pictures_continues_the_unfinished_request
  real_pty_work_that_nobody_could_read_waits_for_the_person
  real_pty_antigravity_quota_after_a_long_turn_continues_the_unfinished_request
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
    without units job-waits server server-only go-on-asks surroundings waited one-line every-id woken pictures news work-lines \
      ran-tool unread agy-behind agy-asked agy-both agy-go-on agy-woken agy-second agy-cut-off agy-number agy-kept
    # Thousands of made-up conversations show what the usual hundred can miss.
    VAPOR_OFF=many cargo test "${which[@]}" --lib -- the_kept_steps_tell following_a_file_in_pieces \
      > "$RUNNER_TEMP/logs/proof-many.log" 2>&1
    grep -hE '^test .*(ok|FAILED)$|minimal failing|finished in' "$RUNNER_TEMP/logs/proof-many.log" | cut -c1-600 | tee -a "$out" ;;
  test-vapord) without units whole-file agy-behind agy-full-file ;;
  test-vapor)
    without units refused unread
    without terminal whole-file waits-for-agents unknown-start pictures,unknown-start work-lines,ran-tool unread ;;
esac
