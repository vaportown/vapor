#!/usr/bin/env bash
# Only for one run: two tests without and with the rule that they test.
set -uo pipefail
part=$1 out="$RUNNER_TEMP/proof.txt"; shift
which=("$@")
: > "$out"
mkdir -p "$RUNNER_TEMP/logs"
if [[ "$part" == test-vapor ]]; then
  for off in receipt none; do
    for name in a_slow_followup_receipt_releases_the_editor_and_can_resume_only_its_own_turn an_answer_in_the_second_of_its_request_shows_that_antigravity_went_on; do
      log="$RUNNER_TEMP/logs/$off-$name.log"
      VAPOR_OFF=$off cargo test "${which[@]}" -- "$name" > "$log" 2>&1
      echo "without $off: $(grep -h "^test .*$name" "$log" | tr '\n' ' ')" | tee -a "$out"
      grep -h -A3 "panicked at" "$log" | head -8 | tee -a "$out"
    done
  done
else
  echo "nothing to do here" | tee -a "$out"
fi
# A run like this one must never count as passed.
exit 1
