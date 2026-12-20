#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Run the trusted spec check when configured, or surface local ledger findings offline."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]


def check(base):
    if source := os.environ.get("VAPOR_SPEC_DIR"):
        spec = Path(source).resolve()
        if not (spec / "tool/require-ledger.py").is_file():
            print("Set VAPOR_SPEC_DIR to a trusted vapor-spec checkout with tool/require-ledger.py.", file=sys.stderr)
            return 2
        env = dict(os.environ, VAPOR_SPEC_DIR=str(spec), VAPOR_SPEC_REQUIRE_LEDGER="true")
        return subprocess.run(["sh", spec / "tool/ci-check.sh", base], cwd=ROOT, env=env, timeout=120).returncode

    print("Spec pin unverified. Rerun with a trusted checkout.\n"
          "  VAPOR_SPEC_DIR=/path/to/vapor-spec bash scripts/preflight.sh", file=sys.stderr)
    if not base or not shutil.which("cumulus"):
        return 0

    # Native Cumulus returns success for new verification markers and lower retired-name counts.
    args = ["cumulus", "spec", "check", "--diff-base", base]
    result = subprocess.run([*args, "--json"], cwd=ROOT, stdout=subprocess.PIPE, timeout=90)
    if result.returncode:
        # Keep the normal file, line and repair instructions on errors.
        subprocess.run([*args, "--summary"], cwd=ROOT, timeout=90)
        return result.returncode
    report = json.loads(result.stdout)
    if report.get("mode") != "product" or report.get("ok") is not True or report.get("errors") != []:
        print("Expected a successful product report from cumulus spec check.", file=sys.stderr)
        return 2
    failed = False
    for item in report["report"]:
        kind = item["kind"]
        if kind in ("newly-verified", "below-ledger"):
            print(item["message"], file=sys.stderr)
            print("Stage the edited files, run cumulus spec ledger --tighten and review .spec/ledger.json.", file=sys.stderr)
            failed = True
        elif kind == "review" and item.get("what") == "verified":
            print(item["message"], file=sys.stderr)
            print("Restore the verified statement and its evidence.", file=sys.stderr)
            failed = True
    return int(failed)


if __name__ == "__main__":
    sys.exit(check(sys.argv[1]))
