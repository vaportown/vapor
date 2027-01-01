#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

# Time session search and terminal frames, and check SQLite allocation on both musl targets.
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET="${1:?usage: check-static-perf.sh <musl target>}"
case "$TARGET" in *-linux-musl) ;; *) echo "not a musl target: $TARGET" >&2; exit 2 ;; esac
command -v strace >/dev/null || { echo "strace is required" >&2; exit 2; }

CPU_MODEL="$( { lscpu 2>/dev/null | sed -n 's/^Model name:[[:space:]]*//p' || true; } | head -n 1)"
echo "Runner CPU: ${CPU_MODEL:-unknown} ($(getconf _NPROCESSORS_ONLN) logical CPUs)"

# A failure doesn't stop the rest, so one run shows them all.
failed=0
# [screen.fast] Give each measurement the runner to itself.
home=(cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --release --locked --target "$TARGET"
  -p vapor-home --features desktop --no-fail-fast -- --ignored --nocapture --test-threads=1)
"${home[@]}" --skip thousands_of |
  python3 -IB "$ROOT_DIR/scripts/check-metrics.py" home_first_frame_ms_p95 home_key_to_frame_ms_p95 || failed=1

# A tag's commit passed these randomized tests before release. On other builds, split
# the days from all other walks. Separate processes avoid musl's shared allocator lock.
if [[ "${GITHUB_REF_TYPE:-}" != tag ]]; then
  days_log=$(mktemp)
  trap 'rm -f "$days_log"' EXIT
  # A signal interrupts wait immediately. Give each Cargo command a process
  # group so cancellation also reaches the test executable it started.
  declare leader
  trap '
    trap "" HUP INT TERM
    for leader in $(jobs -p); do
      kill -TERM -- "-$leader" 2>/dev/null || true
    done
    wait
    exit 1
  ' HUP INT TERM
  set -m
  "${home[@]}" thousands_of_days > "$days_log" 2>&1 &
  days=$!
  "${home[@]}" thousands_of --skip thousands_of_days &
  walks=$!
  wait "$walks" || failed=1
  wait "$days" || failed=1
  set +m
  trap - HUP INT TERM
  cat "$days_log"
fi

for features in "" test-template; do
  cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --release --locked --target "$TARGET" -p vapor-store \
    --features "$features" --test sqlite_alloc --quiet || failed=1
done

PERF_BIN="$(cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --release --locked --target "$TARGET" -p vapor-sim --features vapor-core/blood,vapor-store/blood --test perf_budgets --no-run --message-format=json \
  | python3 -c 'import json, sys
for line in sys.stdin:
    if line.startswith("{"):
        m = json.loads(line)
        if m.get("reason") == "compiler-artifact" and m.get("executable") and m["target"]["name"] == "perf_budgets":
            print(m["executable"])')"
test -x "$PERF_BIN"

python3 - "$ROOT_DIR/budgets.json" "$PERF_BIN" "$TARGET" <<'PY' || failed=1
import json, os, re, resource, subprocess, sys, tempfile, time

cfg_path, perf_bin, target = sys.argv[1:4]
budgets = json.load(open(cfg_path))["budgets"]
lines, failures = [], []

# The timed run comes first, so the peak memory read below is its own.
if target.startswith("x86_64-"):
    spec = budgets["static_perf_budgets_ms"]
    assert spec.get("runner") == "linux-static", spec
    # The workload's files are in memory. Disks differ more between runners than any slowdown that this
    # should catch, and the glibc build times the writes to a disk.
    start = time.monotonic()
    subprocess.run([perf_bin, "--nocapture"], check=True, env={**os.environ, "TMPDIR": "/dev/shm"})
    wall_ms = round((time.monotonic() - start) * 1000)
    peak_mib = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss / 1024
    lines.append(f"Static performance workload: {wall_ms} ms (budget {spec['max']} ms), peak resident memory {peak_mib:.1f} MiB")
    if wall_ms > spec["max"]:
        failures.append(f"static_perf_budgets_ms: {wall_ms} ms violates <= {spec['max']} ms")

calls_spec = budgets["static_perf_mmap_calls"]
assert calls_spec.get("runner") == "linux-static", calls_spec
with tempfile.NamedTemporaryFile("r", suffix=".strace") as out:
    subprocess.run(["strace", "-f", "-c", "-e", "trace=mmap,munmap", "-o", out.name, perf_bin],
                   check=True, stdout=subprocess.DEVNULL)
    table = out.read()
counts = {m.group(2): int(m.group(1)) for m in re.finditer(r"^\s*[\d.]+\s+[\d.]+\s+\d+\s+(\d+)\s+(?:\d+\s+)?(mmap|munmap)\s*$", table, re.M)}
calls = counts.get("mmap", 0) + counts.get("munmap", 0)
if not counts.get("mmap"):
    failures.append("strace counted no mmap calls:\n" + table)
lines.append(f"{target}: workload mmap {counts.get('mmap', 0):,} + munmap {counts.get('munmap', 0):,} = {calls:,} calls (budget {calls_spec['max']:,})")
if calls > calls_spec["max"]:
    failures.append(f"static_perf_mmap_calls: {calls} violates <= {calls_spec['max']}")

print("\n".join(lines))
summary = os.environ.get("GITHUB_STEP_SUMMARY")
if summary:
    with open(summary, "a", encoding="utf-8") as f:
        f.write("\n".join(lines) + "\n")
if failures:
    print("BUDGET CHECK FAILED:", "; ".join(failures), file=sys.stderr)
    sys.exit(1)
PY
exit "$failed"
