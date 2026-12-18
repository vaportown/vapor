#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Require the core unit suite to reach every mapped statement line in these modules.

Run with python3 proofs/check-routing-coverage.py after rustup component add
llvm-tools-preview. Only vapor-core is instrumented. This measures line execution,
not path coverage, assertions, or agreement with the Lean model.
"""

import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "crates/vapor-core/src"
MODULES = (
    "ranking", "lease", "rotation", "exclusive_slot", "health", "fuel_governor", "mission_routing",
)


def output(*cmd):
    return subprocess.check_output(cmd, cwd=ROOT, text=True)


def instrumented_suite():
    messages = output(
        "cargo", "rustc", "--locked", "-p", "vapor-core", "--lib", "--profile", "test",
        "--message-format=json-render-diagnostics", "--", "-Copt-level=0", "-Cinstrument-coverage",
    )
    (binary,) = [
        obj["executable"] for obj in map(json.loads, messages.splitlines())
        if obj.get("executable") and obj["target"]["name"] == "vapor_core" and obj["profile"]["test"]
    ]
    return binary


def collect(directory):
    tools = Path(output("rustc", "--print", "target-libdir").strip()).parent / "bin"

    def llvm(name):
        if (tools / name).is_file():
            return tools / name
        if shutil.which(name):
            return name
        raise SystemExit(f"Missing {name}. Run rustup component add llvm-tools-preview.")

    merge, cov = llvm("llvm-profdata"), llvm("llvm-cov")
    binary = instrumented_suite()
    raw, profile = directory / "core.profraw", directory / "core.profdata"
    subprocess.run([binary, "--quiet"], cwd=ROOT, check=True,
                   env={**os.environ, "LLVM_PROFILE_FILE": str(raw)})
    subprocess.run([merge, "merge", "-sparse", raw, "-o", profile], check=True)
    return output(cov, "export", binary, f"-instr-profile={profile}", "-format=lcov",
                  "-skip-functions", *(SOURCE / f"{name}.rs" for name in MODULES))


def check(report):
    pending = {SOURCE / f"{name}.rs" for name in MODULES}
    failed = False
    for record in report.split("end_of_record"):
        fields = record.strip().splitlines()
        if not fields or not fields[0].startswith("SF:"):
            continue
        path = Path(fields[0][3:]).resolve()
        if path not in pending:
            continue
        lines = path.read_text().splitlines()
        # rustfmt leaves the unit test module at column zero. Count any code after it too.
        start = lines.index("mod tests {") + 1
        end = lines.index("}", start) + 1
        hits = {}
        for field in fields:
            if field.startswith("DA:"):
                line, count, *_ = field[3:].split(",")
                number = int(line)
                if not start <= number <= end:
                    hits[number] = int(count)
        if not hits:
            continue
        pending.remove(path)
        missing = [n for n, count in hits.items() if count == 0]
        print(f"{path.name}  {len(hits) - len(missing)}/{len(hits)} mapped lines executed")
        for n in missing:
            # LLVM can assign a counter to the closing brace of an implicit else.
            if lines[n - 1].strip() != "}":
                print(f"{path.relative_to(ROOT)}:{n} unexecuted    {lines[n - 1].strip()}")
                failed = True
    if pending:
        raise SystemExit("Missing coverage for " + ", ".join(sorted(p.name for p in pending)))
    if failed:
        raise SystemExit("Add a test that exercises each uncovered routing decision.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        check(collect(Path(tmp)))
