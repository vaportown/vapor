#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Code-enforced test-time and critical hot-path performance budget gate for vaportown/vapor.
set -euo pipefail
# Python run here must not leave __pycache__ folders in the checkout.
export PYTHONDONTWRITEBYTECODE=1

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# Keep rustdoc validation outside the warm-runtime metric: --no-run does not
# precompile doc tests, so timing default `cargo test` includes compiler work.
# Documentation examples retain their own mandatory gate.
# vapor-view-peers holds test-only crypto and has its own job and budget
# (scripts/check-view-peers.sh); this run never builds it.
cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace --exclude vapor-view-peers --doc --quiet
cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace --exclude vapor-view-peers --all-targets --no-run --quiet

# Hosted runners differ in speed by about 2x. Time the suite again only when it
# is over budget and judge the fastest run. A test failure in any run still fails.
MAX_MS="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["budgets"]["workspace_test_ms"]["max"])' "$ROOT_DIR/budgets.json")"
# Hosted runners come in several CPU classes; print the class so a ratchet hint can
# be judged against runs on the slowest one.
# Each probe may be missing or fail (Linux has sysctl without the machdep keys), and
# under `set -e -o pipefail` that would end the script, so neither may fail it.
CPU_MODEL="$( { lscpu 2>/dev/null | sed -n 's/^Model name:[[:space:]]*//p' || true; sysctl -n machdep.cpu.brand_string 2>/dev/null || true; } | head -n 1)"
echo "Runner CPU: ${CPU_MODEL:-unknown} ($(getconf _NPROCESSORS_ONLN) logical CPUs)"
# Runs the command after the file name, writes its time in milliseconds to that file, and
# then lists the slowest test binaries of the run, so a slow run names what was slow.
# Cargo's quiet flag would hide the "Running" line that names each binary, so only the
# test binaries are told to be quiet; all output is passed through as it comes.
timed_run() {
  python3 - "$@" <<'PY'
import re, subprocess, sys, time
out_path, command = sys.argv[1], sys.argv[2:]
binaries, current = [], None
start = mark = time.monotonic()
proc = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
for raw in proc.stdout:
    now = time.monotonic()
    line = raw.decode("utf-8", "replace")
    # CI sets CARGO_TERM_COLOR=always, which wraps the word in colour codes.
    # Only cargo's own form, indented, names a binary; every line is passed through.
    plain = re.sub(r"\x1b\[[0-9;]*m", "", line)
    if re.match(r"\s+Running ", plain):
        if current is not None:
            binaries.append((now - mark, current))
        current, mark = plain.strip()[len("Running "):], now
    sys.stdout.write(line)
    sys.stdout.flush()
code = proc.wait()
end = time.monotonic()
if current is not None:
    binaries.append((end - mark, current))
with open(out_path, "w") as f:
    f.write(str(int((end - start) * 1000)))
print("Slowest test binaries in this run:")
for seconds, name in sorted(binaries, reverse=True)[:10]:
    print(f"  {seconds * 1000:6.0f} ms  {name}")
sys.exit(code)
PY
}
# The build above leaves its output in the page cache, not yet on disk (about 140 MB on a
# hosted runner). Written back during the timed run, it stalls every test that syncs a
# file, and the daemon's unit tests do so often: their binary took 2.2 to 2.8 s instead of
# 0.6 to 1.0 s on runs that caught the write-back. Flush it first, so the run times the
# tests and not the build's disk writes.
sync
RUN_FILE="$(mktemp)"
trap 'rm -f "$RUN_FILE"' EXIT
ELAPSED_MS=""
for _ in 1 2 3; do
  timed_run "$RUN_FILE" cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace --exclude vapor-view-peers --all-targets -- --quiet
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

PERF_OUT="$(cargo test --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-sim --release --test perf_budgets -- --nocapture)"
printf '%s\n' "$PERF_OUT"

# The mission actor kernel's wide simulation: thousands of seeds, a crash at every
# boundary of whole runs, every rule turned off, and the trace validator. The timed
# run holds only its small fixed seeds; this is the same test in release.
cargo test --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-sim --release --test dst_suite kernel_sim::kernel_wide_run -- --exact --nocapture

cargo build --manifest-path "$ROOT_DIR/Cargo.toml" --release --bins --quiet
stage="$(mktemp -d)"
trap 'rm -rf "$stage" "$RUN_FILE"' EXIT
release="$stage/release"
sh "$ROOT_DIR/scripts/stage-runtime.sh" "$ROOT_DIR/target/release" "$release"
python3 "$ROOT_DIR/scripts/test-surface-session.py" "$release"
python3 "$ROOT_DIR/scripts/test-managed-codex.py" --vapor "$release/vapor"
python3 "$ROOT_DIR/scripts/test-account-onboarding.py" "$release"
python3 "$ROOT_DIR/scripts/test-runtime-footprint.py" "$release"
python3 "$ROOT_DIR/scripts/test-install-target.py" "$ROOT_DIR/scripts/install.sh"
python3 "$ROOT_DIR/scripts/test-install-release-choice.py" "$ROOT_DIR/scripts/install.sh"
python3 "$ROOT_DIR/scripts/test-install.py" "$ROOT_DIR/scripts/install.sh" "$release/vapord" "$release/vapor"
# The same black-box upgrade with a separate CLI script and a failing copy, as installs
# of releases before the shared runtime: it runs here, after the timed suite, because
# its installs are CPU work that no other test can overlap.
python3 "$ROOT_DIR/scripts/test-install.py" "$ROOT_DIR/scripts/install.sh" "$release/vapord"
python3 "$ROOT_DIR/scripts/test-install-concurrency.py" "$ROOT_DIR/scripts/install.sh" "$release"
SIZES="$(python3 "$ROOT_DIR/scripts/runtime-sizes.py" "$ROOT_DIR/target/release" "$release")"
printf '%s\n' "$SIZES"
PERF_OUT="$(printf '%s\n%s\n' "$PERF_OUT" "$SIZES")"

python3 - "$ROOT_DIR/budgets.json" "$ELAPSED_MS" "$PERF_OUT" <<'PY'
import json, os, re, sys

cfg_path, elapsed_ms, perf_out = sys.argv[1], int(sys.argv[2]), sys.argv[3]
cfg = json.load(open(cfg_path))
budgets = cfg["budgets"]
ratchet_ratio = cfg.get("ratchetHeadroomRatio", 0.2)

measured = {"workspace_test_ms": float(elapsed_ms)}
for m in re.finditer(r"PERF_METRIC\s+([a-z0-9_]+)=([0-9.]+)", perf_out):
    measured[m.group(1)] = float(m.group(2))

rows = []
failures = []
ratchets = []

known = {"linux", "macos", "linux-peers", "linux-static"}
for key, spec in budgets.items():
    runner = spec.get("runner", "linux")
    if runner not in known:
        failures.append(f"{key}: unknown runner {runner!r}")
        continue
    # scripts/check-view-budgets.sh checks "macos"; scripts/check-view-peers.sh checks
    # "linux-peers"; scripts/check-static-perf.sh, in the release workflow, "linux-static".
    if runner != "linux":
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

    status = "FAIL" if not ok else ("RATCHET" if headroom >= ratchet_ratio else "OK")
    if not ok:
        failures.append(f"{key}: {actual} {unit} violates {limit_str}")
    elif headroom >= ratchet_ratio:
        ratchets.append(f"{key}: {actual} {unit} ({int(headroom * 100)}% headroom — consider ratcheting to {suggested} {unit})")

    rows.append(f"| `{key}` | **{actual} {unit}** | {limit_str} | {goal_str} | {status} |")

lines = [
    "### Performance & Build Budgets (`vapor`)",
    "",
    "| Metric | Actual | Budget | Burn-Down Goal | Status |",
    "| :--- | ---: | ---: | ---: | :---: |",
    *rows,
    "",
]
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
