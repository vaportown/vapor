# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Print the absolute path to the Rust screen with a stand-in for the daemon."""

import argparse
import json
import subprocess

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--desktop", action="store_true")
args = parser.parse_args()
build = subprocess.run(
    [
        "cargo", "test", "--locked", "-p", "vapor-home", "--test", "terminal",
        "--no-run", "--message-format=json-render-diagnostics",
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
