#!/usr/bin/env bash
# Steps of .github/workflows/lane.yml. Remove both before rex-first merges to main.
set -euo pipefail
out="${RUNNER_TEMP:?}/result.txt"
# Code that waits for another lane is unused for a while. The full CI still reports it.
# These crates take longest to compile, so their tests get a job of their own.
daemon=(vapord vapor-store)

restore() { # part
  # Only a build of this repository counts. A fork can name its branch rex-first too.
  local id="" base name
  for name in "base-$1" base-test; do
    [[ -n "$id" ]] || id=$(gh api "repos/$GITHUB_REPOSITORY/actions/artifacts?name=$name&per_page=20" \
      --jq '[.artifacts[] | select(.expired | not) | select(.workflow_run.head_branch == "rex-first" and .workflow_run.head_repository_id == .workflow_run.repository_id)][0].id // empty')
  done
  [[ -n "$id" ]] || { echo "No saved build yet. This run compiles everything."; return 0; }
  gh api "repos/$GITHUB_REPOSITORY/actions/artifacts/$id/zip" > "$RUNNER_TEMP/base.zip"
  unzip -p "$RUNNER_TEMP/base.zip" base.tar.zst | zstd -dc | tar -xf - -C "$HOME"
  rm "$RUNNER_TEMP/base.zip"
  # Cargo rebuilds a file that is newer than its last build. Make every file old,
  # then mark the ones that differ from the saved commit as new.
  base=$(cat target/.lane-base)
  git fetch -q --no-tags --depth=1 origin "$base"
  git ls-files -z | xargs -0 touch -h -t 202001010000
  git diff --name-only --no-renames --diff-filter=d -z "$base" HEAD | xargs -0 -r touch -h
  echo "Started from $base. Files changed since then: $(git diff --name-only "$base" HEAD | wc -l)"
}

# Call it when every part of this build is of this commit.
complete() { git rev-parse HEAD > target/.lane-complete; }

pack() {
  # A build that stopped halfway still holds parts of older commits, and cargo would take them for new.
  if [[ "$(cat target/.lane-complete 2>/dev/null)" != "$(git rev-parse HEAD)" ]]; then
    echo "This run did not compile everything. The last saved build stays."; return 0
  fi
  git rev-parse HEAD > target/.lane-base
  rm -rf target/release # Only some runs build it.
  tar -cf - -C "$HOME" "${PWD#"$HOME"/}/target" .cargo/registry/cache .cargo/registry/index |
    zstd -T0 -3 -q -o "$RUNNER_TEMP/base.tar.zst"
  ls -lh "$RUNNER_TEMP/base.tar.zst"
}

report() { # name, exit code, log
  if [[ "$2" == 0 ]]; then echo "$1: passed" >> "$out"; else
    echo "$1: FAILED" >> "$out"
    grep -E '^(error|FAIL: |warning: unused|[^ ]+:[0-9]+:[0-9]+: (error|warning))|^Diff in |FAILED$|panicked at|^    [a-z_0-9:]+$|^test result: FAILED|could not compile|^assertion |left:|right:|Test failed: |minimal failing input|^[A-Za-z.]+(Error|Expired):' "$3" |
      grep -v '^error: aborting' | awk '!seen[$0]++ {print substr($0, 1, /failing input|Test failed|^assertion / ? 4000 : 300)}' | head -160 >> "$out" || true
  fi
}

step() { # name, command...
  local name=$1 code=0 log pid size=0 now quiet=0; shift
  log="$RUNNER_TEMP/$name.log"
  : > "$log"
  "$@" >> "$log" 2>&1 &
  pid=$!
  # A test that waits for ever would hold the check until GitHub ends it without a word.
  while kill -0 "$pid" 2>/dev/null; do
    sleep 2
    now=$(wc -c < "$log")
    if ((now == size)); then quiet=$((quiet + 2)); else quiet=0 size=$now; fi
    if ((quiet >= ${QUIET:-360})); then
      echo "error: $name said nothing for $((quiet / 60)) minutes and was stopped" >> "$log"
      awk '/has been running for over 60 seconds/ { late[$2] } /^test .* \.\.\. / { delete late[$2] }
        END { for (name in late) print "error: " name " never ended" }' "$log" > "$log.late"
      cat "$log.late" >> "$log"
      pkill -P "$pid" || true
      kill "$pid" || true
    fi
  done
  wait "$pid" || code=$?
  tail -n 400 "$log"
  report "$name" "$code" "$log"
  return "$code"
}

# The times of the new screen, which say nothing in a debug build.
speed() {
  [[ "${MESSAGE:-}" == *"[speed]"* ]] || return 0
  local code=0
  step speed cargo test --release -p vapor-home -- --ignored --nocapture || code=1
  grep -oE 'PERF_METRIC .*|The system needed .*' "$RUNNER_TEMP/speed.log" >> "$out" || true
  return "$code"
}

case "$1" in
  restore) restore "$2" ;;
  pack) pack ;;
  lint)
    : > "$out"; failed=0
    step repository bash scripts/verify-repo.sh || failed=1
    step fmt cargo fmt --all -- --check || failed=1
    step clippy cargo clippy --workspace --all-targets --message-format=short -- -D warnings -A dead_code && complete || failed=1
    exit "$failed" ;;
  mac)
    : > "$out"; failed=0
    step clippy-mac cargo clippy --workspace --all-targets --message-format=short -- -D warnings -A dead_code
    step build-mac cargo test --workspace --no-run --message-format=short
    complete
    step tests-mac cargo test --workspace --no-fail-fast || failed=1
    step restart-guard python3 scripts/test-daemon-restart-guard.py target/debug/vapor || failed=1
    step restart python3 scripts/test-daemon-restart.py target/debug || failed=1
    speed || failed=1
    exit "$failed" ;;
  test-daemon)
    : > "$out"; which=("${daemon[@]/#/--package=}")
    step build-daemon cargo test "${which[@]}" --no-run --message-format=short
    complete
    step tests-daemon cargo test "${which[@]}" --no-fail-fast ;;
  test-client)
    : > "$out"; which=(--workspace "${daemon[@]/#/--exclude=}"); failed=0
    step build-client cargo test "${which[@]}" --no-run --message-format=short
    complete
    step tests-client cargo test "${which[@]}" --no-fail-fast || failed=1
    # Every view of the new screen as a picture and as text, so that nobody has to build it to see it.
    # The tests have built this program already, with the same features as everything else.
    step look target/debug/examples/look --all "$RUNNER_TEMP/look" || failed=1
    speed || failed=1
    exit "$failed" ;;
  lean)
    : > "$out"
    [[ -x "$HOME/.elan/bin/lake" ]] || curl -sSf https://raw.githubusercontent.com/leanprover/elan/master/elan-init.sh | sh -s -- -y --default-toolchain none
    export PATH="$HOME/.elan/bin:$PATH"
    step proofs bash proofs/check.sh ;;
esac
