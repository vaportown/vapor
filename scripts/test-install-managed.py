#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Check the update advice in a packaged CLI without contacting a release service."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile


def check(binary, installed):
    offered = f"{int(installed.split('.')[0]) + 1}.0.0"
    latest = {"version": offered, "manifestUrl": "https://example.invalid/manifest"}
    with tempfile.TemporaryDirectory(prefix="vapor-update-") as temporary:
        home = Path(temporary)
        # The only command on PATH records every request, including any
        # unintended attempt to fetch a manifest or an archive.
        curl = home / "curl"
        curl.write_text(r"""#!/bin/sh
for url do :; done
printf '%s\n' "$url" >> "$HOME/requests"
printf '%s' "$ANSWER"
""")
        curl.chmod(0o700)
        requests = home / "requests"

        def run(method, answer, *args):
            requests.write_text("")
            result = subprocess.run(
                [binary, "update", *args], cwd=home, timeout=10, text=True,
                env={"HOME": temporary, "PATH": temporary, "VAPOR_MANAGED_BY": method,
                     "VAPOR_UPDATE_URL": "http://127.0.0.1:9", "ANSWER": json.dumps(answer),
                     "VAPOR_TELEMETRY_DISABLED": "1", "CI": "1"},
                stdin=subprocess.DEVNULL, capture_output=True, check=True,
            )
            urls = requests.read_text().splitlines()
            if "--check" in args:
                assert len(urls) == 1 and "/api/update/check?" in urls[0], urls
                assert urls[0].endswith(f"&install={method}"), urls
            else:
                assert not urls, urls
            return result.stdout

        staged = {"latest": latest, "rolloutPercent": 0}
        withdrawn = {"blocked": [installed]}
        for method, hint in [("brew", "brew upgrade vaportown/tap/vapor"), ("npm", "npm update"),
                             ("pip", "pipx upgrade"), ("source", "cargo install")]:
            for answer, version, args in [
                ({"latest": latest}, offered, []), (staged, offered, []),
                (withdrawn, installed, []), ({}, offered, ["--version", offered]),
            ]:
                message = run(method, answer, "--check", *args)
                assert "brew uninstall" not in message, message
                assert version in message and hint in message and "vapor update" not in message, (method, message)
            for args in [[], ["--yes", "--version", offered], ["--rollback"]]:
                assert hint in run(method, {}, *args)
        for answer in [staged, withdrawn]:
            unknown = run("unknown", answer, "--check")
            assert unknown.strip() and "vapor update" not in unknown and "curl " not in unknown, unknown
        assert f"vapor update --version {offered}" in run("script", staged, "--check")
        assert "vapor update --rollback" in run("script", withdrawn, "--check")
        assert not (home / ".local/bin/vapor").exists()
        assert not (home / ".local/share/vapor/versions").exists()
        print("Verified package manager and installer instructions for staged and withdrawn releases.")


if __name__ == "__main__":
    check(Path(sys.argv[1]).resolve(), sys.argv[2])
