#!/usr/bin/env bash
# Code-enforced test-time and critical hot-path performance budget gate for vaportown/vapor.
set -euo pipefail
# Python run here must not leave __pycache__ folders in the checkout.
export PYTHONDONTWRITEBYTECODE=1

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# A budget that names a "crate" times that crate's tests on their own, and the
# workspace run leaves the crate out: a subsystem added after the workspace limit was
# set carries its own limit. vapor-view-peers (test-only crypto) has its own job and
# script (scripts/check-view-peers.sh); the others are timed below.
# scripts/verify-repo.sh fails if a workspace crate is in neither run.
OWN_BUDGETS="$(python3 -c 'import json,sys
for key, spec in json.load(open(sys.argv[1]))["budgets"].items():
    if "crate" in spec: print(spec["crate"], key, spec.get("runner", "linux"), spec["max"])' "$ROOT_DIR/budgets.json")"
EXCLUDES=()
while read -r crate _ _ _; do EXCLUDES+=(--exclude "$crate"); done <<<"$OWN_BUDGETS"

# Keep rustdoc validation outside the warm-runtime metric: --no-run does not
# precompile doc tests, so timing default `cargo test` includes compiler work.
# Documentation examples retain their own mandatory gate.
cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace "${EXCLUDES[@]}" --doc --quiet
cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace "${EXCLUDES[@]}" --all-targets --no-run --quiet

# Hosted runners differ in speed by about 2x. Time the suite again only when it
# is over budget and judge the fastest run. A test failure in any run still fails.
MAX_MS="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["budgets"]["workspace_test_ms"]["max"])' "$ROOT_DIR/budgets.json")"
# Hosted runners come in several CPU classes; print the class so a ratchet hint can
# be judged against runs on the slowest one.
# Each probe may be missing or fail (Linux has sysctl without the machdep keys), and
# under `set -e -o pipefail` that would end the script, so neither may fail it.
CPU_MODEL="$( { lscpu 2>/dev/null | sed -n 's/^Model name:[[:space:]]*//p' || true; sysctl -n machdep.cpu.brand_string 2>/dev/null || true; } | head -n 1)"
echo "Runner CPU: ${CPU_MODEL:-unknown} ($(getconf _NPROCESSORS_ONLN) logical CPUs)"
ELAPSED_MS=""
for _ in 1 2 3; do
  START_MS="$(python3 -c 'import time; print(int(time.time()*1000))')"
  cargo test --manifest-path "$ROOT_DIR/Cargo.toml" --workspace "${EXCLUDES[@]}" --all-targets --quiet
  END_MS="$(python3 -c 'import time; print(int(time.time()*1000))')"
  RUN_MS=$((END_MS - START_MS))
  echo "Workspace tests: $RUN_MS ms (budget $MAX_MS ms)"
  if [[ -z "$ELAPSED_MS" || "$RUN_MS" -lt "$ELAPSED_MS" ]]; then ELAPSED_MS="$RUN_MS"; fi
  if [[ "$ELAPSED_MS" -le "$MAX_MS" ]]; then break; fi
done

PERF_OUT="$(cargo test --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-sim --release --test perf_budgets -- --nocapture)"
printf '%s\n' "$PERF_OUT"

# Each crate with its own linux budget: doc tests, then its tests timed the same way as
# the workspace (fastest of up to three runs). A test failure in any run fails here too.
while read -r crate key runner max; do
  [[ "$runner" == "linux" ]] || continue
  cargo test --manifest-path "$ROOT_DIR/Cargo.toml" -p "$crate" --doc --quiet
  cargo test --manifest-path "$ROOT_DIR/Cargo.toml" -p "$crate" --all-targets --no-run --quiet
  BEST_MS=""
  for _ in 1 2 3; do
    START_MS="$(python3 -c 'import time; print(int(time.time()*1000))')"
    cargo test --manifest-path "$ROOT_DIR/Cargo.toml" -p "$crate" --all-targets --quiet
    END_MS="$(python3 -c 'import time; print(int(time.time()*1000))')"
    RUN_MS=$((END_MS - START_MS))
    echo "$crate tests: $RUN_MS ms (budget $max ms)"
    if [[ -z "$BEST_MS" || "$RUN_MS" -lt "$BEST_MS" ]]; then BEST_MS="$RUN_MS"; fi
    if [[ "$BEST_MS" -le "$max" ]]; then break; fi
  done
  PERF_OUT="$(printf '%s\nPERF_METRIC %s=%s\n' "$PERF_OUT" "$key" "$BEST_MS")"
done <<<"$OWN_BUDGETS"

cargo build --manifest-path "$ROOT_DIR/Cargo.toml" --release --bins --quiet
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
release="$stage/release"
sh "$ROOT_DIR/scripts/stage-runtime.sh" "$ROOT_DIR/target/release" "$release"
python3 "$ROOT_DIR/scripts/test-surface-session.py" "$release"
python3 "$ROOT_DIR/scripts/test-managed-codex.py" --vapor "$release/vapor"
python3 "$ROOT_DIR/scripts/test-account-onboarding.py" "$release"
python3 "$ROOT_DIR/scripts/test-runtime-footprint.py" "$release"
python3 "$ROOT_DIR/scripts/test-install-target.py" "$ROOT_DIR/scripts/install.sh"
python3 "$ROOT_DIR/scripts/test-install-release-choice.py" "$ROOT_DIR/scripts/install.sh"
python3 "$ROOT_DIR/scripts/test-install.py" "$ROOT_DIR/scripts/install.sh" "$release/vapord" "$release/vapor"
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

known = {"linux", "macos", "linux-peers"}
for key, spec in budgets.items():
    runner = spec.get("runner", "linux")
    if runner not in known:
        failures.append(f"{key}: unknown runner {runner!r}")
        continue
    # scripts/check-view-budgets.sh checks "macos"; scripts/check-view-peers.sh checks
    # "linux-peers".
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
