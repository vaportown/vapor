#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Local health and package checks must not consult pairing metadata or write telemetry."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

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

    if len(sys.argv) == 2:
        # Share one deadline inside the existing archive smoke timeout.
        deadline = time.monotonic() + 7
        commands = home / "commands"
        commands.mkdir()
        aliases = home / "first"
        aliases.mkdir()
        search = os.pathsep.join(map(str, (aliases, commands)))

        def check(status, text=None):
            original = {p: p.lstat().st_mtime_ns for p in home.rglob("*")}
            result = subprocess.run(
                [str(binary), "doctor", "codex", *([] if text else ["--json"])], cwd=home,
                env={"HOME": str(home), "PATH": search}, stdin=subprocess.DEVNULL,
                capture_output=True, timeout=deadline - time.monotonic(), check=True,
            )
            assert not result.stderr and str(home).encode() not in result.stdout
            assert original == {p: p.lstat().st_mtime_ns for p in home.rglob("*")}, "package probe wrote state"
            if text:
                assert result.stdout.decode().strip() == text
                return
            report = json.loads(result.stdout)
            assert report["version"] == 1 and report["scope"] == "local_process"
            assert report["status"] == status
            return report["message"]

        check("not_found_in_search")
        wrapper = commands / "codex"
        wrapper.write_text("#!/bin/sh\necho executed > ran\n")
        wrapper.chmod(0o700)
        assert "codex-code-mode-host" in check("external")
        (commands / "codex-code-mode-host").hardlink_to(wrapper)
        package = home / "package"
        folder = package / "bin"
        folder.mkdir(parents=True)
        (package / "codex-package.json").write_text("{}")
        (folder / "codex").hardlink_to(wrapper)
        (aliases / "codex").symlink_to(folder / "codex")
        detail = check("helper_missing")
        assert "codex-code-mode-host" in detail
        check("helper_missing", detail)
        (folder / "codex-code-mode-host").hardlink_to(wrapper)
        check("helper_found")
        print("Verified an empty PATH directory, a wrapper, and a package before and after helper recovery.")
