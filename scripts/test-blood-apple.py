#!/usr/bin/env python3
# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Check that each Apple SDK can link the same Blood interfaces as Home."""
import os
from pathlib import Path
import re
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
POLICY = ROOT / "blood/policy"
TARGETS = (
    ("macos-arm64", "macosx", "arm64-apple-macos15.0"),
    ("ios-arm64", "iphoneos", "arm64-apple-ios17.4"),
    ("ios-sim-arm64", "iphonesimulator", "arm64-apple-ios17.4-simulator"),
)
PROBE = """
#include "home.h"
int main(void) {
    uint16_t sizes[10] = {0};
    if (vapor_style_v1(320, 100, 1, sizes, 10) != 1 || sizes[6] != 0) return 1;
    if (vapor_style_v1(1100, 100, 0, sizes, 10) != 1 || sizes[6] == 0) return 2;
    if (vapor_admit_v1(4, 6, 7, 11) != 1 || vapor_admit_v1(4, 7, 7, 11) != 2) return 3;
    return vaporpolicy_rt_last_trap_code() != 0;
}
"""


def output(*args):
    return subprocess.check_output(args, text=True, timeout=90).strip()


def check(work, target, sdk, triple):
    folder = work / target
    folder.mkdir()
    archive, header = folder / "home.a", folder / "home.h"
    subprocess.run(["blood", "--frozen", "build", "vaporpolicy", "--release", "--emit", "staticlib",
                    "--rt-prefix", "vaporpolicy_rt", "--target", target, "--emit-header", header, "-o", archive],
                   cwd=POLICY, env=dict(os.environ, BLOOD_CPU="none", BLOOD_OFFLINE="1"), timeout=240, check=True)
    declarations = sorted(re.findall(r"^extern .+;$", header.read_text(), re.M))
    names = sorted(re.findall(r'\"(vapor_\w+)\"', (POLICY / "package.blood").read_text()))
    symbols = sorted(re.findall(r" T _(vapor_\w+)$", output("xcrun", "nm", "-gU", archive), re.M))
    if not names or names != symbols or any(f" {name}(" not in "\n".join(declarations) for name in names):
        raise ValueError(f"Check exported functions and C declarations for {target}")
    (folder / "probe.c").write_text(PROBE)
    sdkroot = output("xcrun", "--sdk", sdk, "--show-sdk-path")
    subprocess.run(["xcrun", "--sdk", sdk, "clang", "-target", triple, "-isysroot", sdkroot,
                    "-Werror", "-Wl,-fatal_warnings", "probe.c", "home.a", "-o", "probe"],
                   cwd=folder, timeout=90, check=True)
    if sdk == "macosx":
        subprocess.run([folder / "probe"], timeout=10, check=True)
    print(f"{sdk} linked {len(names)} policy functions")
    return declarations


def main():
    with tempfile.TemporaryDirectory(prefix="vapor-blood-") as tmp:
        mac, phone, simulator = [check(Path(tmp), *target) for target in TARGETS]
        if not mac or mac != phone or mac != simulator:
            raise ValueError("The Apple targets disagree about the Home interface")


if __name__ == "__main__":
    main()
