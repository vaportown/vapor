#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Code-enforced test-time and critical hot-path performance budget gate for vaportown/vapor.
set -euo pipefail
# Python run here must not leave __pycache__ folders in the checkout.
export PYTHONDONTWRITEBYTECODE=1

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

MODE="${1:---all}"
RUN_WIDE_DST=1
case "$MODE" in
  --all) RUN_DEV=1; RUN_RELEASE=1 ;;
  --dev) RUN_DEV=1; RUN_RELEASE=0; RUN_WIDE_DST=0 ;;
  --release) RUN_DEV=0; RUN_RELEASE=1 ;;
  --release-budgets) RUN_DEV=0; RUN_RELEASE=1; RUN_WIDE_DST=0 ;;
  *)
    echo "Usage: $0 [--all | --dev | --release | --release-budgets]" >&2
    exit 2
    ;;
esac
if [[ "$#" -gt 1 ]]; then
  echo "Usage: $0 [--all | --dev | --release | --release-budgets]" >&2
  exit 2
fi

CPU_MODEL="$( { lscpu 2>/dev/null | sed -n 's/^Model name:[[:space:]]*//p' || true; sysctl -n machdep.cpu.brand_string 2>/dev/null || true; } | head -n 1)"
echo "Runner CPU: ${CPU_MODEL:-unknown} ($(getconf _NPROCESSORS_ONLN) logical CPUs)"

ELAPSED_MS=""
PERF_OUT=""

if [[ "$RUN_DEV" -eq 1 ]]; then
  # Keep rustdoc validation outside the warm-runtime metric: --no-run does not
  # precompile doc tests, so timing default `cargo test` includes compiler work.
  # Documentation examples retain their own mandatory gate.
  # The peer tests and the client vocabulary each have a dedicated job and budget.
  cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace --exclude vapor-view-peers --exclude vapor-vocab --exclude vapor-client --doc --quiet
  RUN_FILE="$(mktemp)"
  TARGETS_FILE="$(mktemp)"
  trap 'rm -f "$RUN_FILE" "$TARGETS_FILE"' EXIT
  cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace --exclude vapor-view-peers --exclude vapor-vocab --exclude vapor-client --all-targets --no-run --message-format=json-render-diagnostics > "$TARGETS_FILE"

  # Hosted runners differ in speed by about 2x. Time the suite again only when it
  # is over budget and judge the fastest run. A test failure in any run still fails.
  MAX_MS="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["budgets"]["workspace_test_ms"]["max"])' "$ROOT_DIR/budgets.json")"
  # The build above leaves its output in the page cache, not yet on disk (about 140 MB on a
  # hosted runner). Written back during the timed run, it stalls every test that syncs a
  # file, and the daemon's unit tests do so often: their binary took 2.2 to 2.8 s instead of
  # 0.6 to 1.0 s on runs that caught the write-back. Flush it first, so the run times the
  # tests and not the build's disk writes.
  sync
  for _ in 1 2 3; do
    python3 "$ROOT_DIR/scripts/time-workspace.py" "$RUN_FILE" "$TARGETS_FILE" \
      cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace --exclude vapor-view-peers --exclude vapor-vocab --exclude vapor-client
    RUN_MS="$(cat "$RUN_FILE")"
    echo "Workspace tests: $RUN_MS ms (budget $MAX_MS ms)"
    if [[ -z "$ELAPSED_MS" || "$RUN_MS" -lt "$ELAPSED_MS" ]]; then ELAPSED_MS="$RUN_MS"; fi
    if [[ "$ELAPSED_MS" -le "$MAX_MS" ]]; then break; fi
  done
  # A warning, not a limit: past 85% of the budget, the next slow runner can fail the check.
  if [[ "$((ELAPSED_MS * 100))" -gt "$((MAX_MS * 85))" ]]; then
    echo "::warning title=Timed run near its budget::The timed workspace run took $ELAPSED_MS ms, over 85% of its $MAX_MS ms budget. The slowest test binaries are listed above it."
  fi

  # The tests the timed run leaves out (ignored, or in the PTY harness's LONG_RUN list) run
  # here, in the same job, right after it. scripts/long-tests.sh holds their lists and the
  # commands their guards check, and prints each step's time.
  bash "$ROOT_DIR/scripts/long-tests.sh"
fi

qualify_release() {
  # The mission actor kernel's wide simulation: thousands of seeds, a crash at every
  # boundary of whole runs, every rule turned off, and the trace validator. The timed
  # run holds only its small fixed seeds; CI runs this in parallel in wide-dst.
  if [[ "$RUN_WIDE_DST" -eq 1 ]]; then
    cargo test --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-sim --release --test dst_suite kernel_sim::kernel_wide_run -- --exact --nocapture
  fi

  cargo build --manifest-path "$ROOT_DIR/Cargo.toml" --release --workspace --exclude vapor-vocab --exclude vapor-client --bins --quiet
  stage="$(mktemp -d)"
  trap 'rm -rf "$stage"; rm -f "${RUN_FILE:-}" "${TARGETS_FILE:-}"' EXIT
  release="$stage/release"
  sh "$ROOT_DIR/scripts/stage-runtime.sh" "$ROOT_DIR/target/release" "$release"
  # Report CI sizes immediately. Recheck the staged files after the install
  # tests below so those tests cannot change what the budget gate measures.
  if [[ -n "${GITHUB_SHA:-}" ]]; then
    size_target="$(rustc -vV | sed -n 's/^host: //p')"
    VAPOR_SIZE_TARGET="$size_target" python3 "$ROOT_DIR/scripts/runtime-sizes.py" "$ROOT_DIR/target/release" "$release"
  fi
  # Measure footprint and the legacy separate-CLI strip/upgrade path uncontended first.
  python3 "$ROOT_DIR/scripts/test-runtime-footprint.py" "$release"
  python3 "$ROOT_DIR/scripts/test-install.py" "$ROOT_DIR/scripts/install.sh" "$release/vapord"
  # Each remaining fixture runs inside its own TemporaryDirectory and private socket.
  python3 - "$ROOT_DIR" "$release" <<'PY'
from concurrent.futures import ThreadPoolExecutor
import os, subprocess, sys

root, release = sys.argv[1], sys.argv[2]
suites = [
    (["python3", "-u", f"{root}/scripts/test-surface-session.py", release], 180),
    (["python3", "-u", f"{root}/scripts/test-install-target.py", f"{root}/scripts/install.sh"], 120),
    (["python3", "-u", f"{root}/scripts/test-install-release-choice.py", f"{root}/scripts/install.sh"], 120),
    (["python3", "-u", f"{root}/scripts/test-install.py", f"{root}/scripts/install.sh", f"{release}/vapord", f"{release}/vapor"], 180),
    (["python3", "-u", f"{root}/scripts/test-install-concurrency.py", f"{root}/scripts/install.sh", release], 180),
]

def run_one(entry):
    cmd, limit = entry
    env = {**os.environ, "PYTHONUNBUFFERED": "1"}
    try:
        p = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=limit, env=env)
        return cmd, p.returncode, p.stdout, False
    except subprocess.TimeoutExpired as exc:
        out = exc.stdout.decode(errors="replace") if isinstance(exc.stdout, bytes) else (exc.stdout or "")
        return cmd, 124, out, True

with ThreadPoolExecutor(max_workers=min(4, len(suites), os.cpu_count() or 2)) as pool:
    results = list(pool.map(run_one, suites))

failed = []
for cmd, code, out, timed_out in results:
    if out:
        sys.stdout.write(out)
        if not out.endswith("\n"):
            sys.stdout.write("\n")
    if timed_out:
        sys.stderr.write(f"TIMED OUT: {' '.join(cmd)}\n")
        failed.append((cmd, code))
    elif code != 0:
        sys.stderr.write(f"FAILED (exit {code}): {' '.join(cmd)}\n")
        failed.append((cmd, code))
sys.stdout.flush()
sys.stderr.flush()
if failed:
    cmd, code = failed[0]
    raise subprocess.CalledProcessError(code, cmd)
PY
  SIZES="$(python3 "$ROOT_DIR/scripts/runtime-sizes.py" "$ROOT_DIR/target/release" "$release")"
  printf '%s\n' "$SIZES"
  PERF_OUT="$(printf '%s\n%s\n' "$PERF_OUT" "$SIZES")"
}

check_budgets() {
  python3 - "$ROOT_DIR/budgets.json" "$MODE" "${ELAPSED_MS:-0}" "$PERF_OUT" "$1" <<'PY'
import json, os, re, sys

cfg_path, mode, elapsed_ms, perf_out = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4]
timings_only = sys.argv[5] == "timings"
cfg = json.load(open(cfg_path))
budgets = cfg["budgets"]
ratchet_ratio = cfg.get("ratchetHeadroomRatio", 0.2)

measured = {}
if mode in ("--all", "--dev"):
    measured["workspace_test_ms"] = float(elapsed_ms)
for m in re.finditer(r"PERF_METRIC\s+([a-z0-9_]+)=([0-9.]+)", perf_out):
    measured[m.group(1)] = float(m.group(2))

rows = []
failures = []
ratchets = []
durable_overrun = False

known = {"linux", "macos", "linux-peers", "linux-static", "linux-shadow", "linux-vocab", "linux-client", "linux-approval"}
for key, spec in budgets.items():
    runner = spec.get("runner", "linux")
    if runner not in known:
        failures.append(f"{key}: unknown runner {runner!r}")
        continue
    # scripts/check-view-budgets.sh checks "macos"; scripts/check-view-peers.sh checks
    # "linux-peers"; scripts/check-static-perf.sh, in the release workflow, "linux-static".
    if runner != "linux":
        continue
    if mode == "--dev" and key != "workspace_test_ms":
        continue
    if mode in ("--release", "--release-budgets") and key == "workspace_test_ms":
        continue
    # Only the packaged sizes depend on the release build.
    if timings_only and spec["unit"] == "MiB":
        continue
    if key not in measured:
        failures.append(f"missing metric {key}")
        continue
    actual = measured[key]
    unit = spec["unit"]
    goal = spec["goal"]

    if "max" in spec:
        limit = spec["max"]
        ok = actual <= limit
        headroom = (limit - actual) / limit
        limit_str = f"<= {limit} {unit}"
        goal_str = f"<= {goal} {unit}"
        suggested = round(actual * 1.25, 1)
    else:
        limit = spec["min"]
        ok = actual >= limit
        headroom = (actual - limit) / max(actual, 1e-6)
        limit_str = f">= {limit} {unit}"
        goal_str = f">= {goal} {unit}"
        suggested = round(actual * 0.8, 1)

    # The same durable append can see very different disk service times.
    # budgets.json asks us to consider this hint only on a slow disk.
    suggest = headroom >= ratchet_ratio and key != "event_append_us_p95"
    status = "FAIL" if not ok else ("RATCHET" if suggest else "OK")
    if not ok:
        failures.append(f"{key}: {actual} {unit} violates {limit_str}")
        if key == "event_append_us_p95":
            durable_overrun = True
    elif suggest:
        ratchets.append(f"{key}: {actual} {unit} ({int(headroom * 100)}% headroom — consider ratcheting to {suggested} {unit})")

    rows.append(f"| `{key}` | **{actual} {unit}** | {limit_str} | {goal_str} | {status} |")

# Report the complete table once. On a timing failure, show it immediately.
if timings_only and not failures:
    sys.exit(0)

lines = [
    "### Performance & Build Budgets (`vapor`)",
    "",
    "| Metric | Actual | Budget | Burn-Down Goal | Status |",
    "| :--- | ---: | ---: | ---: | :---: |",
    *rows,
    "",
]
if timings_only and durable_overrun:
    import subprocess, tempfile

    # Run once, after the decision. The control can neither replace Vapor's
    # measurement nor turn a failed job green, even if it times out.
    context = [f"{label} {measured[key]} us" for key, label in [
        ("event_append_us_p99", "durable p99"),
        ("event_append_memory_us_p95", "in-memory p95"),
    ] if key in measured]
    if context:
        lines.append("Event append, independent best results · " + ", ".join(context))
    control = os.path.join(os.path.dirname(cfg_path), "scripts", "append-wal-control.py")
    try:
        with tempfile.TemporaryDirectory() as folder:
            sample = subprocess.run([sys.executable, "-IB", control, folder],
                                    capture_output=True, text=True, check=True, timeout=5)
            lines.append("SQLite WAL control after failure · " + sample.stdout.strip())
    except (OSError, subprocess.SubprocessError):
        lines.append("SQLite WAL control unavailable. The original failure stands.")
    lines.extend(["Compare disk and memory results on matching code before changing the limit.", ""])
if ratchets:
    lines.append("**Ratchet opportunities (>20% headroom):**")
    lines.extend(f"- {r}" for r in ratchets)
    lines.append("")

out = "\n".join(lines)
print(out)
summary = os.environ.get("GITHUB_STEP_SUMMARY")
if summary:
    with open(summary, "a", encoding="utf-8") as f:
        f.write(out + "\n")

if failures:
    print("BUDGET CHECK FAILED:", "; ".join(failures), file=sys.stderr)
    sys.exit(1)
PY
}

if [[ "$RUN_RELEASE" -eq 1 ]]; then
  # As in the workspace test above, finish writing build artifacts before
  # measuring durable commits. Execute the timing suite exactly once.
  perf=(cargo test --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-sim --release --test perf_budgets)
  "${perf[@]}" --no-run
  sync
  PERF_OUT="$("${perf[@]}" -- --nocapture)"
  printf '%s\n' "$PERF_OUT"
  check_budgets timings
  qualify_release
fi

check_budgets all
