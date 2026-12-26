# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Print the absolute path to the Rust screen with a stand-in for the daemon."""

import json
import subprocess

build = subprocess.run(
    [
        "cargo", "test", "--locked", "-p", "vapor-home", "--test", "terminal",
        "--no-run", "--message-format=json-render-diagnostics",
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
