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

pack() {
  git rev-parse HEAD > target/.lane-base
  tar -cf - -C "$HOME" "${PWD#"$HOME"/}/target" .cargo/registry/cache .cargo/registry/index |
    zstd -T0 -3 -q -o "$RUNNER_TEMP/base.tar.zst"
  ls -lh "$RUNNER_TEMP/base.tar.zst"
}

report() { # name, exit code, log
  if [[ "$2" == 0 ]]; then echo "$1: passed" >> "$out"; else
    echo "$1: FAILED" >> "$out"
    grep -E '^(error|warning: unused|[^ ]+:[0-9]+:[0-9]+: (error|warning))|^Diff in |FAILED$|panicked at|^    [a-z_0-9:]+$|^test result: FAILED|could not compile|left:|right:|^[A-Za-z.]+(Error|Expired):' "$3" |
      grep -v '^error: aborting' | awk '!seen[$0]++' | cut -c1-300 | head -160 >> "$out" || true
  fi
}

step() { # name, command...
  local name=$1 code=0 log; shift
  log="$RUNNER_TEMP/$name.log"
  "$@" > "$log" 2>&1 || code=$?
  tail -n 400 "$log"
  report "$name" "$code" "$log"
  return "$code"
}

# The times of the new screen, which say nothing in a debug build.
speed() {
  [[ "${MESSAGE:-}" == *"[speed]"* ]] || return 0
  step speed cargo test --release -p vapor-home -- --ignored --nocapture
  grep -oE 'PERF_METRIC .*|The system needed .*' "$RUNNER_TEMP/speed.log" >> "$out"
}

case "$1" in
  restore) restore "$2" ;;
  pack) pack ;;
  lint)
    : > "$out"; failed=0
    step fmt cargo fmt --all -- --check || failed=1
    step clippy cargo clippy --workspace --all-targets --message-format=short -- -D warnings -A dead_code || failed=1
    exit "$failed" ;;
  mac)
    : > "$out"
    step clippy-mac cargo clippy --workspace --all-targets --message-format=short -- -D warnings -A dead_code
    step tests-mac cargo test --workspace --no-fail-fast
    step restart-guard python3 scripts/test-daemon-restart-guard.py target/debug/vapor
    step restart python3 scripts/test-daemon-restart.py target/debug
    speed ;;
  test-daemon)
    : > "$out"; which=("${daemon[@]/#/--package=}")
    step build-daemon cargo test "${which[@]}" --no-run --message-format=short
    step tests-daemon cargo test "${which[@]}" --no-fail-fast ;;
  test-client)
    : > "$out"; which=(--workspace "${daemon[@]/#/--exclude=}")
    step build-client cargo test "${which[@]}" --no-run --message-format=short
    # For one check only: the restart test on a busy Linux machine.
    cargo build -q -p vapor-runtime
    mkdir "$RUNNER_TEMP/both"
    for name in vapor vapord; do ln -s "$PWD/target/debug/vapor-runtime" "$RUNNER_TEMP/both/$name"; done
    step restart bash -ec 'for n in 1 2 3 4 5 6 7 8; do python3 scripts/test-daemon-restart.py "$RUNNER_TEMP/both" & pids+=($!); done; for pid in "${pids[@]}"; do wait "$pid"; done'
    step tests-client cargo test "${which[@]}" --no-fail-fast
    # Every view of the new screen as a picture and as text, so that nobody has to build it to see it.
    step look cargo run -q -p vapor-home --example look -- --all "$RUNNER_TEMP/look"
    speed ;;
  lean)
    : > "$out"
    [[ -x "$HOME/.elan/bin/lake" ]] || curl -sSf https://raw.githubusercontent.com/leanprover/elan/master/elan-init.sh | sh -s -- -y --default-toolchain none
    export PATH="$HOME/.elan/bin:$PATH"
    step proofs bash proofs/check.sh ;;
esac
