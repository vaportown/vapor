#!/usr/bin/env bash
# Only for one run: how often one terminal test fails, alone and among all others.
set -uo pipefail
part=$1 out="$RUNNER_TEMP/proof.txt"; shift
which=("$@")
: > "$out"
mkdir -p "$RUNNER_TEMP/logs"
if [[ "$part" == test-vapor ]]; then
  name=real_pty_antigravity_quota_after_a_recap_continues_what_was_asked_since
  export LOOP_TIMES="$RUNNER_TEMP/times.txt"
  : > "$LOOP_TIMES"
  ok=0 bad=0
  for i in $(seq 1 40); do
    log="$RUNNER_TEMP/logs/loop-$i.log"
    if cargo test "${which[@]}" --test e2e_pty_rotation -- --ignored "$name" > "$log" 2>&1; then ok=$((ok + 1)); rm -f "$log"; else bad=$((bad + 1)); fi
  done
  echo "alone: $ok passed, $bad failed" | tee -a "$out"
  sort "$LOOP_TIMES" | tee -a "$out"
  : > "$LOOP_TIMES"
  for i in 1 2 3; do
    log="$RUNNER_TEMP/logs/all-$i.log"
    cargo test "${which[@]}" --test e2e_pty_rotation -- --ignored > "$log" 2>&1
    echo "among all, run $i: $(grep -hE '^test .*FAILED$' "$log" | sed -E 's/^test (.*::)?//' | tr '\n' ' ')" | tee -a "$out"
  done
  sort "$LOOP_TIMES" | tee -a "$out"
else
  echo "nothing to do here" | tee -a "$out"
fi
# A run like this one must never count as passed.
exit 1
