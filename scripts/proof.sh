#!/usr/bin/env bash
# Only for one run: how often one terminal test fails without and with a repair.
set -uo pipefail
part=$1 out="$RUNNER_TEMP/proof.txt"; shift
which=("$@")
: > "$out"
mkdir -p "$RUNNER_TEMP/logs"
name=real_pty_antigravity_quota_after_a_recap_continues_what_was_asked_since
round() { # label, how often
  local ok=0 bad=0 log i
  export LOOP_TIMES="$RUNNER_TEMP/times.txt"
  : > "$LOOP_TIMES"
  for i in $(seq 1 "$2"); do
    log="$RUNNER_TEMP/logs/loop-$1-$i.log"
    if cargo test "${which[@]}" --test e2e_pty_rotation -- --ignored "$name" > "$log" 2>&1; then ok=$((ok + 1)); rm -f "$log"; else bad=$((bad + 1)); fi
  done
  echo "$1: $ok passed, $bad failed" | tee -a "$out"
  sort "$LOOP_TIMES" | tee -a "$out"
}
if [[ "$part" == test-vapor ]]; then
  export VAPOR_OFF=second
  LOOP_SAME_SECOND=1 round "without the repair, stamps of the second of the start" 15
  export VAPOR_OFF=
  LOOP_SAME_SECOND=1 round "with the repair, stamps of the second of the start" 15
  round "with the repair, stamps of the time" 30
else
  echo "nothing to do here" | tee -a "$out"
fi
# A run like this one must never count as passed.
exit 1
