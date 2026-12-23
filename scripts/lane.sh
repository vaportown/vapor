#!/usr/bin/env bash
# Steps of .github/workflows/lane.yml. Remove both before rex-first merges to main.
set -euo pipefail
out="${RUNNER_TEMP:?}/result.txt" part=${1:-}
# These crates take longest to compile, so their tests get a job of their own.
daemon=(vapord vapor-store)

# One profiling push. Cargo calls the runner only to execute a test binary.
if [[ "$part" == timed ]]; then
  shift
  if [[ ${1##*/} =~ ^(vapor|vapord|vapor_home)-[0-9a-f]+$ ]]; then
    echo "Timing ${BASH_REMATCH[1]}"
    exec env RUSTC_BOOTSTRAP=1 "$@" -Zunstable-options --report-time
  fi
  exec "$@"
fi

workspace_tests() {
  local name=$1 code=0; shift
  if [[ ${GITHUB_REF:-} != refs/heads/rex/ci-green ]]; then
    step "$name" cargo test "$@" --no-fail-fast
    return
  fi
  local runner="target.x86_64-unknown-linux-gnu.runner=['bash', '$PWD/scripts/lane.sh', 'timed']"
  step "$name" cargo test "$@" --no-fail-fast --config "$runner" || code=$?
  # Keep timings even when the tests pass. Report each suite's slowest tests separately.
  mkdir -p "$RUNNER_TEMP/logs"
  python3 -I - "$RUNNER_TEMP/$name.log" "$RUNNER_TEMP/logs" >> "$out" <<'PY' || return 1
import re, sys
from pathlib import Path

log, directory = map(Path, sys.argv[1:])
for section in ("\n" + log.read_text(errors="replace")).split("\nTiming ")[1:]:
    crate, _, body = section.partition("\n")
    suite, _, summary = body.partition("test result:")
    if crate not in {"vapor", "vapord", "vapor_home"} or "running 0 tests" in suite:
        continue
    raw = [line for line in suite.splitlines() if line.startswith("test ") and " ... " in line]
    (directory / f"{crate}-times.log").write_text("\n".join(raw) + "\n")
    rows = re.findall(r"^test (\S+) \.\.\. \S+\s+<([\d.]+)s>", suite, re.M)
    times = sorted(((float(t), test) for test, t in rows), reverse=True)
    lines = [f"{t:.3f}s {crate} {test}" for t, test in times]
    print(crate, len(times), "timings")
    print(*lines[:20], sep="\n")
    print(crate, summary.partition("\n")[0].strip())
PY
  return "$code"
}

restore() { # part
  # The check itself starts a new file. This line stays only when the job never gets there.
  echo "$1: NO RESULT. A step before the check failed, and the job's log says why." > "$out"
  # Only a build of this repository counts. A fork can name its branch rex-first too.
  local id="" base name
  for name in "base-$1" base-test; do
    [[ -n "$id" ]] || id=$(gh api "repos/$GITHUB_REPOSITORY/actions/artifacts?name=$name&per_page=20" \
      --jq '[.artifacts[] | select(.expired | not) | select(.workflow_run.head_branch == "rex-first" and .workflow_run.head_repository_id == .workflow_run.repository_id)][0].id // empty')
  done
  [[ -n "$id" ]] || { echo "No saved build yet. This run compiles everything."; return 0; }
  # Up to 4 GB. A download that stalls for 30 seconds starts again once.
  if ! curl -fsSL --retry 1 --retry-all-errors --speed-limit 1000000 --speed-time 30 --config - \
    -o "$RUNNER_TEMP/base.zip" "$GITHUB_API_URL/repos/$GITHUB_REPOSITORY/actions/artifacts/$id/zip" \
    <<< "header = \"Authorization: Bearer $GH_TOKEN\""; then
    rm -f "$RUNNER_TEMP/base.zip"
    echo "The saved build did not arrive. This run compiles everything."; return 0
  fi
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
    rm -f target/debug/vapor target/debug/vapord # Nobody should try old programs under a new commit's name.
    echo "This run did not compile everything. The last saved build stays."; return 0
  fi
  git rev-parse HEAD > target/.lane-base
  rm -rf target/release # Only some runs build it.
  tar -cf - -C "$HOME" "${PWD#"$HOME"/}/target" .cargo/registry/cache .cargo/registry/index |
    zstd -T0 -3 -q -o "$RUNNER_TEMP/base.tar.zst"
  ls -lh "$RUNNER_TEMP/base.tar.zst"
}

# Says what failed, and keeps the whole log of the step beside the result.
report() { # name, exit code, log
  if [[ "$2" == 0 ]]; then echo "$1: passed" >> "$out"; return; fi
  echo "$1: FAILED" >> "$out"
  python3 -I - "$3" "$RUNNER_TEMP/logs/$1.log" >> "$out" <<'PY' || true
import re, sys
from pathlib import Path

log, copy = map(Path, sys.argv[1:])
# Tests print what a terminal got, with its colors, cursor moves, and titles.
codes = r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[ -/]*[0-~])|[\x00-\x08\x0b-\x1f\x7f]"
text = re.sub(codes, "", log.read_text("utf-8", "replace"))
copy.parent.mkdir(exist_ok=True)
copy.write_text(text, "utf-8")

telling = re.compile(r"^(error|FAIL: |\S+:\d+:\d+: error)|^Diff in |FAILED$|^    [a-z_0-9:]+$|^test result: FAILED"
                     r"|could not compile|^assertion |left:|right:|Test failed: |minimal failing input"
                     r"|^[A-Za-z.]*(Error|Expired):")
long = re.compile(r"failing input|Test failed|^assertion |^AssertionError")
over = re.compile(r"note: run with|---- |failures:|test .+ \.\.\. |test result: |     Running |   Doc-tests ")
shown, seen, message = [], set(), 0
for line in text.split("\n"):
    if "panicked at" in line:
        message = 46  # this line and what the test says after it
    elif over.match(line):
        message = 0
    if message:
        message -= 1
    elif line in seen or line.startswith("error: aborting") or not telling.search(line):
        continue
    seen.add(line)
    shown.append(line[:4000 if long.search(line) else 300].rstrip())
if len(shown) > 300:
    shown[300:] = [f"... and {len(shown) - 300} more lines"]
sys.stdout.reconfigure(encoding="utf-8")
print(*shown, sep="\n")
PY
  echo "The whole log: notes/ci/${GITHUB_RUN_ID:-}/result-$part/logs/$1.log" >> "$out"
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

# The tests that mostly wait, which a plain `cargo test` leaves out. rex-first always runs them.
long() { # name, command...
  if [[ "${GITHUB_REF:-}" == refs/heads/rex-first || "${MESSAGE:-}" == *"[long]"* ]]; then step "$@"; return; fi
  echo "$1: NOT RUN. If you changed sessions or what the daemon starts, put [long] into the commit's message." >> "$out"
}

case "$1" in
  restore) restore "$2" ;;
  pack) pack ;;
  lint)
    : > "$out"; failed=0
    step repository bash scripts/verify-repo.sh || failed=1
    # The release builds use --locked, and the steps below would change the file without a word.
    step lock cargo tree --locked --quiet --package vapor --depth 0 || failed=1
    step fmt cargo fmt --all -- --check || failed=1
    step clippy cargo clippy --workspace --all-targets --message-format=short -- -D warnings && complete || failed=1
    exit "$failed" ;;
  mac)
    : > "$out"; failed=0
    step clippy-mac cargo clippy --workspace --all-targets --message-format=short -- -D warnings
    step build-mac cargo test --workspace --no-run --message-format=short
    complete
    step tests-mac cargo test --workspace --no-fail-fast || failed=1
    step restart-guard python3 scripts/test-daemon-restart-guard.py target/debug/vapor || failed=1
    step restart python3 scripts/test-daemon-restart.py target/debug || failed=1
    speed || failed=1
    exit "$failed" ;;
  test-daemon)
    : > "$out"; which=("${daemon[@]/#/--package=}"); failed=0
    step build-daemon cargo test "${which[@]}" --no-run --message-format=short
    complete
    workspace_tests tests-daemon "${which[@]}" || failed=1
    # Those that are skipped need Rex or a real login.
    long tests-long-daemon cargo test "${which[@]}" --no-fail-fast --lib --test daemon_api -- \
      --ignored --skip rex_link::tests::two_hundred_jumps_on_a_rex_server \
      --skip missions::desk::tests::a_real_client_takes_a_turn || failed=1
    exit "$failed" ;;
  test-client)
    : > "$out"; which=(--workspace "${daemon[@]/#/--exclude=}"); failed=0
    step build-client cargo test "${which[@]}" --no-run --message-format=short
    complete
    workspace_tests tests-client "${which[@]}" || failed=1
    long tests-long-client cargo test "${which[@]}" --no-fail-fast --test e2e_pty_rotation --test first_session -- --ignored || failed=1
    long tests-long-providers bash scripts/long-tests.sh providers || failed=1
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
