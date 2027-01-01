# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Print the absolute path to the Rust screen with a stand-in for the daemon."""

import argparse
import json
import subprocess

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--desktop", action="store_true")
parser.add_argument(
    "--quick-build", action="store_true",
    help="Skip optimization for the fixture crates the Mac job builds separately.",
)
args = parser.parse_args()
profile = []
if args.quick_build:
    # The Mac suite builds Home with a different set of dependencies. Keep
    # Core optimized for the default terminal so the suite can reuse it.
    profile.append("--config=profile.test.package.vapor-home.opt-level=0")
    if args.desktop:
        profile.append("--config=profile.test.package.vapor-core.opt-level=0")
build = subprocess.run(
    [
        "cargo", "test", "--locked", "-p", "vapor-home", "--test", "terminal",
        "--no-run", "--message-format=json-render-diagnostics",
        *profile,
        *(["--features", "desktop"] if args.desktop else []),
    ],
    check=True,
    stdout=subprocess.PIPE,
    text=True,
)
fixture, = (
    result["executable"]
    for result in map(json.loads, build.stdout.splitlines())
    if result.get("executable") and result["target"]["name"] == "terminal"
)
print(fixture)
