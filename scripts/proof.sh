#!/usr/bin/env bash
# Only for one run: tests again without each repair of the lane, and names the tests that notice.
set -uo pipefail
part=$1 out="$RUNNER_TEMP/proof.txt"; shift
which=("$@")
units=(
  a_long_turn_still_belongs_to_its_request what_the_client_notes_after_a_refusal_does_not_answer_it
  a_finished_answer_stays_finished_until_something_follows_it work_that_ended_without_a_notice_of_its_own_is_not_running
  a_file_that_was_replaced_cut_or_written_anew_is_read_again a_long_read_happens_elsewhere_and_its_answer_comes_with_a_later_look
  an_unfinished_row_is_no_answer_until_the_client_ends_it reading_the_kept_rows_again_changes_nothing
  following_a_file_in_pieces_gives_what_one_read_gives pictures_never_hide_what_was_asked_before_a_limit
  a_turn_of_days_keeps_its_requests_and_subagents_when_its_progress_goes news_alone_is_never_the_work_to_go_on_with
  news_does_not_end_the_work_that_was_open_before_it news_that_the_agent_went_to_work_on_is_its_task
  a_task_from_vapor_goes_on_like_one_from_the_person work_that_vapor_told_to_go_on_keeps_its_own_name
  a_recap_that_a_limit_cut_off_stays_a_recap a_task_from_vapor_is_checked_for_work_left_and_news_of_a_merge_is_not
  every_line_a_session_is_sent_is_known_as_work_or_as_news a_merge_alone_is_a_notice_and_a_merge_with_anything_more_is_work
  a_limit_goes_on_with_the_work_that_it_cut_off_whoever_began_it the_result_of_a_job_begins_a_turn_of_its_own
  what_the_person_adds_while_the_agent_works_belongs_to_the_same_request a_claude_usage_limit_stands_while_only_the_client_writes
  everything_asked_since_the_last_answer_is_named the_first_and_the_last_request_stay_named_through_any_amount_of_work
  a_request_after_a_handoff_joins_the_work_that_the_handoff_named what_waits_in_the_client_is_known_after_a_long_turn
  typed_words_wait_until_the_client_hands_them_over_or_the_person_takes_them_back
  a_command_is_not_typed_again_after_the_client_ran_it a_damaged_letter_or_a_full_disk_costs_no_request
  a_conversation_that_nobody_can_read_goes_on_only_in_the_client_that_wrote_it
  at_a_limit_an_open_question_waits_for_the_person_and_a_running_agent_does_not
  a_notice_stands_whenever_the_client_is_idle_and_keeps_the_session_open_to_messages
  a_turn_of_any_length_keeps_its_request_and_little_else a_conversation_of_any_length_keeps_its_newest_exchanges
  a_damaged_step_stays_one_until_the_next_request a_long_antigravity_turn_ends_like_a_short_one
  an_answer_counts_after_the_person_took_the_conversation_back a_server_error_after_work_of_any_length_is_tried_again
  a_worker_reports_its_answer_after_work_of_any_length the_kept_steps_tell_every_reader_what_the_whole_files_tell
  an_answer_is_a_stop_on_the_way_while_a_task_or_an_agent_of_the_request_goes_on
  adapter_handoff_writes_private_json_and_blocks_transcript_leaks an_antigravity_replacement_keeps_the_current_conversations_work
  a_worker_that_waits_for_its_own_task_has_no_answer_yet a_wide_antigravity_result_cannot_hide_the_request_or_replay_the_answer
)
terminal=(
  real_pty_claude_limit_after_a_long_turn_continues_the_unfinished_request
  real_pty_claude_limit_while_working_on_a_message_from_vapor_continues_that_work
  real_pty_codex_refusal_after_three_pictures_continues_the_unfinished_request
  real_pty_codex_refusal_of_a_task_from_vapor_continues_that_task
  real_pty_codex_refusal_while_an_agent_runs_continues_the_unfinished_request
  real_pty_claude_work_goes_on_after_a_second_limit_right_behind_the_first
  real_pty_claude_limit_after_an_old_answer_starts_no_work
  real_pty_work_that_nobody_could_read_waits_for_the_person_in_another_client
)
units() { cargo test "${which[@]}" --lib --bins -- "${units[@]}"; }
terminal() { cargo test "${which[@]}" --test e2e_pty_rotation -- --ignored "${terminal[@]}"; }
export VAPOR_OFF
without() { # which tests, repairs...
  local tests=$1 log; shift
  for VAPOR_OFF in nothing "$@"; do
    log="$RUNNER_TEMP/logs/proof-$tests-$VAPOR_OFF.log"
    mkdir -p "$RUNNER_TEMP/logs"
    "$tests" > "$log" 2>&1
    grep -hE '^test .*(ok|FAILED)$' "$log" | sed -E 's/^test (.*::)?//; s/ \.\.\. / /' | sort -u > "$log.names"
    echo "$tests without $VAPOR_OFF: $(grep -c ' ok$' "$log.names") passed, failed: $(sed -n 's/ FAILED$//p' "$log.names" | tr '\n' ' ')" | tee -a "$out"
  done
  cat "$RUNNER_TEMP"/logs/proof-"$tests"-*.names | sort -u |
    awk '{ all[$1]; if ($2 == "FAILED") failed[$1] } END { for (name in all) if (!(name in failed)) print "NEVER FAILED: " name }' | tee -a "$out"
}
: > "$out"
case "$part" in
  test-providers)
    without units whole-file elsewhere unfinished replaced held-row job-rows snapshot added taken-back notes kept-words \
      job-ends arrived-work damaged-letter full-disk typed-waits commands running-agent pictures thin news work-lines \
      recap go-on first-last ran-tool everything-asked later unread agy-work agy-rewind agy-beside agy-news agy-quoted \
      agy-server agy-slim agy-earlier agy-damaged agy-kept ;;
  test-vapord) without units whole-file news work-lines agy-beside ;;
  test-vapor)
    without units whole-file work-lines notice second-limit
    without terminal whole-file work-lines pictures running-agent second-limit old-answer unread job-rows ;;
esac
