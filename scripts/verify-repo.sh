#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
export PYTHONDONTWRITEBYTECODE=1

python3 -IB scripts/spec.py
python3 -IB scripts/test-blood.py
python3 -IB scripts/check-docs.py
python3 -IB scripts/test-check-tracked-files.py
python3 -IB scripts/test-ci-times.py
python3 -IB scripts/test-prepare-mac.py
python3 -IB scripts/check-tracked-files.py
python3 -IB scripts/test-check-test-hygiene.py
python3 -IB scripts/check-test-hygiene.py
python3 -IB scripts/test-check-test-scripts.py
git ls-files -z -- 'crates/*.rs' | xargs -0 python3 -IB scripts/check-test-scripts.py .
python3 -IB scripts/test-check-metrics.py
python3 -IB scripts/test-static-perf.py
python3 -IB scripts/test-release-manifest.py
python3 -IB scripts/test-promote-release.py
python3 -IB scripts/test-release-package.py
python3 -IB scripts/test-sign-mac-archive.py
python3 -IB scripts/test-import-mac-runtime.py
python3 -IB scripts/test-release-budgets.py
python3 -IB scripts/test-check-clients.py
sh scripts/test-pull-image.sh
python3 -IB crates/vapord/src/test_agy_login.py
# The scripts that run inside Rex. The lint jobs install Lua for them.
if lua=$(command -v lua5.4 || command -v lua) || [[ -n "${CI:-}" ]]; then
  for test in scripts/test-rex-*.lua; do "${lua:-lua5.4}" "$test"; done
else
  echo "Install Lua 5.4 to test the scripts that run inside Rex." >&2
fi

python3 -IB - <<'PY'
import json
from pathlib import Path
import re
import subprocess
import sys

errors = []
for path in Path(".github/workflows").glob("*.y*ml"):
    text = path.read_text()
    if not re.search(r"^permissions:", text, re.M):
        errors.append(f"{path} needs top-level permissions.")
    for action in re.findall(r"^\s*(?:-\s*)?uses:\s*([^\s#]+)", text, re.M):
        action = action.strip("\"'")
        if action.startswith("./"):
            if not Path(action).exists():
                errors.append(f"{path} calls missing workflow or action {action}.")
        elif not re.fullmatch(r"[^@]+@[0-9a-f]{40}", action):
            errors.append(f"{path} must pin {action} to a commit.")

workspace = json.loads(subprocess.check_output(
    ["cargo", "metadata", "--locked", "--format-version", "1", "--no-deps"]))
pure = {"vapor-core", "vapor-events", "vapor-notify", "vapor-proto", "vapor-tls", "vapor-vt"}
for package in workspace["packages"]:
    name = package["name"]
    if package["license"] != "MIT":
        errors.append(f"{name} must use the workspace MIT license.")
    for dep in package["dependencies"]:
        if dep["name"] == "vapor-test-support" and dep["kind"] != "dev":
            errors.append(f"{name} may use vapor-test-support only in dev-dependencies.")
        if name in pure and dep["kind"] is None and dep["name"] in {"tokio", "axum", "reqwest", "portable-pty"}:
            errors.append(f"{name} must keep I/O out of its dependencies. Found {dep['name']}.")

# The daemon's two long_run modules check their lists against libtest. Release
# builds run every ignored vapor-home test. scripts/opencode-onboarding.py drives
# this one, by hand, with an installed OpenCode.
manual = {
    "crates/vapor/src/command/opencode/broker/tests.rs": {"standalone_openrouter"},
}
# These commands run the ignored tests from each file after the timed suite.
long_tests = Path("scripts/long-tests.sh").read_text().splitlines()
wrapper = '"${tested[@]}" --lib --quiet -- --ignored swap::tests:: home_link::tests:: harness_login::tests::'
providers = '"${tested[@]}" --lib --quiet -- --ignored claude_reset::tests:: claude_usage::tests::'
after_timer = {
    "crates/vapor/tests/first_session.rs": "--test first_session --quiet -- --ignored",
    "crates/vapor/src/swap.rs": wrapper,
    "crates/vapor/src/swap/tests/continuity.rs": wrapper,
    "crates/vapor/src/swap/tests/free_resets.rs": wrapper,
    "crates/vapor/src/swap/tests/rows_below.rs": wrapper,
    "crates/vapor/src/home_link/tests.rs": wrapper,
    "crates/vapor/src/command/harness_login.rs": wrapper,
    "crates/vapor-providers/src/claude_reset_tests.rs": providers,
    "crates/vapor-providers/src/claude_usage.rs": providers,
}
paths = subprocess.check_output(["git", "ls-files", "-z", "--", "crates/*.rs"]).decode().split("\0")
for path in filter(None, paths):
    source = Path(path).read_text()
    # The store configures SQLite before the first connection in each test process.
    if path != "crates/vapor-store/src/sqlite_ffi.rs" and "Connection::open" in source:
        errors.append(f"{path} opens SQLite directly. Use vapor_store::sqlite_ffi::open_raw_for_tests in tests.")
    if path == "crates/vapord/tests/daemon_api.rs" or path.startswith("crates/vapor-home/"):
        continue
    if path.startswith("crates/vapord/src/") and not path.startswith(("crates/vapord/src/bin/", "crates/vapord/src/main.rs")):
        continue
    if path in after_timer and any(
        line.strip().startswith("cargo test ") and line.endswith(after_timer[path])
        for line in long_tests
    ):
        continue
    for match in re.finditer(r"^\s*#\[\s*(?:ignore\b|cfg_attr\([^\]]*\bignore\b)", source, re.M):
        test = re.search(r"\bfn\s+(\w+)", source[match.end():])
        if not test or test[1] not in manual.get(path, set()):
            errors.append(f"{path} ignores a test without a CI step. Run it or name the manual prerequisite.")

if errors:
    sys.exit("\n".join(f"FAIL: {error}" for error in errors))
PY
