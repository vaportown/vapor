#!/usr/bin/env bash
# Steps of .github/workflows/lane.yml. Remove both before rex-first merges to main.
set -euo pipefail
out="${RUNNER_TEMP:?}/result.txt" part=${1:-}
# These crates take longest to compile, so their tests get a job of their own.
daemon=(vapord vapor-store)

# A signed address lasts about a minute, so every try asks for its own.
address() { # artifact id
  curl -fsS -o /dev/null -w '%{redirect_url}' --max-time 30 --config - \
    "$GITHUB_API_URL/repos/$GITHUB_REPOSITORY/actions/artifacts/$1/zip" <<< "header = \"Authorization: Bearer $GH_TOKEN\""
}

piece() { # artifact id, first byte, last byte, file
  local try
  for try in 1 2 3; do
    curl -fs --speed-limit 500000 --speed-time 20 -r "$2-$3" -o "$4" "$(address "$1")" &&
      (($(wc -c < "$4") == $3 - $2 + 1)) && return
  done
  return 1
}

# One connection brings 15 to 80 MB/s, and eight at once bring several times that.
# Succeeds only when the whole file has the digest that GitHub names.
download() { # artifact id, size, digest, file
  local n=8 each i last pid pids=() bad=0
  each=$((($2 + n - 1) / n))
  for ((i = 0; i < n; i++)); do
    last=$(((i + 1) * each - 1))
    ((last < $2)) || last=$(($2 - 1))
    piece "$1" $((i * each)) "$last" "$4.$i" &
    pids+=($!)
  done
  for pid in "${pids[@]}"; do wait "$pid" || bad=1; done
  : > "$4"
  for ((i = 0; i < n; i++)); do
    ((bad)) || cat "$4.$i" >> "$4" || bad=1
    : > "$4.$i" # Give the disk back before the next piece.
  done
  ((bad == 0)) && [[ "sha256:$(openssl dgst -sha256 -r "$4" | cut -d' ' -f1)" == "$3" ]]
}

# Unpacks the saved build beside the checkout, and puts it in place only when it is whole.
# Then tells cargo which files have changed since. A broken one is left where it is.
start_from() { # zip
  local base stage here="${PWD#"$HOME"/}" part
  stage=$(mktemp -d "$RUNNER_TEMP/saved.XXXXXX")
  # --long lets zstd read a build that was packed with a long window.
  unzip -p "$1" base.tar.zst | zstd -dc --long=31 | tar -xf - -C "$stage" || return 1
  base=$(cat "$stage/$here/target/.lane-base") || return 1
  git fetch -q --no-tags --depth=1 origin "$base" || return 1
  # Cargo rebuilds a file that is newer than its last build. Make every file old,
  # then mark the ones that differ from the saved commit as new.
  git ls-files -z | xargs -0 touch -h -t 202001010000 || return 1
  git diff --name-only --no-renames --diff-filter=d -z "$base" HEAD | xargs -0 -r touch -h || return 1
  for part in cache index; do
    mkdir -p "$HOME/.cargo/registry/$part"
    cp -Rp "$stage/.cargo/registry/$part/." "$HOME/.cargo/registry/$part/" || return 1
  done
  [[ ! -e target ]] && mv "$stage/$here/target" target || return 1
  echo "Started from $base. Files changed since then: $(git diff --name-only "$base" HEAD | wc -l)"
}

restore() { # part
  # The check itself starts a new file. This line stays only when the job never gets there.
  echo "$1: NO RESULT. A step before the check failed, and the job's log says why." > "$out"
  # Only a build of this repository counts. A fork can name its branch rex-first too.
  local found="" name id size digest zip="$RUNNER_TEMP/base.zip" began=$SECONDS
  for name in "base-$1" base-test; do
    [[ -n "$found" ]] || found=$(gh api "repos/$GITHUB_REPOSITORY/actions/artifacts?name=$name&per_page=20" \
      --jq '[.artifacts[] | select(.expired | not) | select(.workflow_run.head_branch == "rex-first" and .workflow_run.head_repository_id == .workflow_run.repository_id)][0] // empty | "\(.id) \(.size_in_bytes) \(.digest)"') || true
  done
  [[ -n "$found" ]] || { echo "No saved build yet. This run compiles everything."; return 0; }
  read -r id size digest <<< "$found"
  if ! download "$id" "$size" "$digest" "$zip"; then
    echo "The saved build did not arrive whole. This run compiles everything."; return 0
  fi
  echo "Downloaded $((size / 1000000)) MB in $((SECONDS - began)) s."
  start_from "$zip" || echo "The saved build is broken. This run compiles everything."
  : > "$zip"
  echo "Ready after $((SECONDS - began)) s."
}

# Call it when every part of this build is of this commit.
complete() { git rev-parse HEAD > target/.lane-complete; }

# Names a build or test command of this run, so that pack keeps what it uses.
keep() { printf '%s\n' "$*" >> "$RUNNER_TEMP/selections"; }

# Cargo never deletes, so a build that started from the last one holds every older build too.
# Ask cargo what this run uses, which takes seconds when all is built, and leave out the rest.
# If that goes wrong, everything stays: the saved build is only bigger then.
prune() {
  local command rest used="$RUNNER_TEMP/used.json" extra
  # It deletes from target, so it runs on GitHub alone, and only with the layout it knows.
  [[ "${GITHUB_ACTIONS:-}" == true && -s "$RUNNER_TEMP/selections" && ! -d target/debug/deps ]] || return 0
  : > "$used"
  while read -r command rest; do
    extra=--message-format=json
    [[ "$command" != test ]] || extra="$extra --no-run"
    # shellcheck disable=SC2086
    cargo "$command" $extra $rest >> "$used" < /dev/null || return 0
  done < "$RUNNER_TEMP/selections"
  python3 -I - "$used" <<'PY' || true
import json, os, shutil, sys

top = os.path.realpath("target/debug")
used = set()
for line in open(sys.argv[1], encoding="utf-8"):
    if line.startswith("{"):
        message = json.loads(line)
        for path in [*message.get("filenames", []), message.get("executable"), message.get("out_dir")]:
            if path and os.path.realpath(path).startswith(top + os.sep):
                used.add(os.path.relpath(os.path.realpath(path), top))
# A unit is build/<package>/<hash>. A program also has a second name outside its unit, the same file.
kept = {tuple(path.split(os.sep)[1:3]) for path in used if path.startswith("build" + os.sep)}
linked = {os.stat(os.path.join(top, path)).st_ino for path in used if os.path.isfile(os.path.join(top, path))}
if not kept:
    sys.exit()
dropped = 0
for package in os.listdir(f"{top}/build"):
    for unit in os.listdir(f"{top}/build/{package}"):
        folder = f"{top}/build/{package}/{unit}"
        if (package, unit) in kept:
            continue
        if any(os.lstat(os.path.join(at, name)).st_ino in linked for at, _, names in os.walk(folder) for name in names):
            continue
        shutil.rmtree(folder)
        dropped += 1
# Programs that no build makes any more.
for folder in (top, f"{top}/examples"):
    for name in os.listdir(folder) if os.path.isdir(folder) else []:
        path = f"{folder}/{name}"
        if os.path.isfile(path) and not name.startswith(".") and os.stat(path).st_ino not in linked:
            os.remove(path)
print(f"Kept {len(kept)} units of this build and dropped {dropped} older ones.")
PY
}

pack() {
  # A build that stopped halfway still holds parts of older commits, and cargo would take them for new.
  if [[ "$(cat target/.lane-complete 2>/dev/null)" != "$(git rev-parse HEAD)" ]]; then
    rm -f target/debug/vapor target/debug/vapord # Nobody should try old programs under a new commit's name.
    echo "This run did not compile everything. The last saved build stays."; return 0
  fi
  git rev-parse HEAD > target/.lane-base
  rm -rf target/release # Only some runs build it.
  prune
  # A window of 128 MB finds much of the code that test programs share, and every zstd reads it.
  tar -cf - -C "$HOME" "${PWD#"$HOME"/}/target" .cargo/registry/cache .cargo/registry/index |
    zstd -T0 -3 --long=27 -q -o "$RUNNER_TEMP/base.tar.zst"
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
    keep clippy --workspace --all-targets -- -D warnings
    step clippy cargo clippy --workspace --all-targets --message-format=short -- -D warnings && complete || failed=1
    exit "$failed" ;;
  mac)
    : > "$out"; failed=0
    step clippy-mac cargo clippy --workspace --all-targets --message-format=short -- -D warnings
    step build-mac cargo test --workspace --no-run --message-format=short
    keep clippy --workspace --all-targets -- -D warnings
    keep test --workspace
    complete
    step tests-mac cargo test --workspace --no-fail-fast || failed=1
    step restart-guard python3 scripts/test-daemon-restart-guard.py target/debug/vapor || failed=1
    step restart python3 scripts/test-daemon-restart.py target/debug || failed=1
    speed || failed=1
    exit "$failed" ;;
  test-daemon)
    : > "$out"; which=("${daemon[@]/#/--package=}"); failed=0
    step build-daemon cargo test "${which[@]}" --no-run --message-format=short
    keep test "${which[@]}"
    complete
    step tests-daemon cargo test "${which[@]}" --no-fail-fast || failed=1
    # Those that are skipped need Rex or a real login.
    long tests-long-daemon cargo test "${which[@]}" --no-fail-fast --lib --test daemon_api -- \
      --ignored --skip rex_link::tests::two_hundred_jumps_on_a_rex_server \
      --skip missions::desk::tests::a_real_client_takes_a_turn || failed=1
    exit "$failed" ;;
  test-client)
    : > "$out"; which=(--workspace "${daemon[@]/#/--exclude=}"); failed=0
    step build-client cargo test "${which[@]}" --no-run --message-format=short
    keep test "${which[@]}"
    keep test --package vapor-providers --lib # What long-tests.sh builds for the providers.
    complete
    step tests-client cargo test "${which[@]}" --no-fail-fast || failed=1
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
