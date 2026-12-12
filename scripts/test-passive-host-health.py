#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""An ordinary local health command must not consult pairing metadata or write telemetry."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

binary = Path(sys.argv[1]).resolve(strict=True)
args = sys.argv[2:] or ["--json"]
with tempfile.TemporaryDirectory(prefix="vapor-passive-health-") as tmp:
    home = Path(tmp)
    config = home / ".config" / "vapor"
    config.mkdir(parents=True)
    # No identity or credential is present. A blocking opener would never reach the reading.
    os.mkfifo(config / "cloud.json", 0o600)
    before = set(home.rglob("*"))
    output = subprocess.run(
        [str(binary), "host", "health", *args], cwd=home,
        env={"HOME": str(home), "PATH": os.defpath}, stdin=subprocess.DEVNULL,
        capture_output=True, timeout=10, check=True,
    ).stdout
    assert json.loads(output)["version"] == 1
    assert set(home.rglob("*")) == before, "local health created additional state"
    print("Verified local host health with empty pairing FIFO and default telemetry settings.")
