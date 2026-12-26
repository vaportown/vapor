#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""The release manifest lists every Vapor runtime archive with its target, URL, SHA-256, and size; no network."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile

script = Path(__file__).resolve().with_name("release-manifest.py")
with tempfile.TemporaryDirectory(prefix="vapor-manifest-test-") as temporary:
    dist = Path(temporary)
    archives = {
        "aarch64-apple-darwin": b"mac archive",
        "x86_64-unknown-linux-gnu": b"glibc archive",
        "x86_64-unknown-linux-musl": b"static archive",
    }
    for target, body in archives.items():
        (dist / f"vapor-v0.8.0-{target}.tar.gz").write_bytes(body)
    (dist / "vapor-v0.7.9-aarch64-apple-darwin.tar.gz").write_bytes(b"another release")
    (dist / "vapor-field-v0.8.0-aarch64-apple-darwin.tar.gz").write_bytes(b"standalone Field")
    (dist / "VaporAppCore.xcframework.zip").write_bytes(b"not a CLI archive")
    subprocess.run([sys.executable, "-I", str(script), "v0.8.0", "vaportown/vapor", str(dist),
                    "2026-12-09T00:00:00Z"], check=True, stdout=subprocess.DEVNULL)
    manifest = json.loads((dist / "vapor-release.json").read_text())
    assert manifest["schema"] == 1 and manifest["product"] == "vapor", manifest
    assert (manifest["version"], manifest["tag"], manifest["channel"]) == ("0.8.0", "v0.8.0", "stable")
    assert manifest["daemonProtocol"] == {"min": 1, "max": 1}
    assert manifest["publishedAt"] == "2026-12-09T00:00:00Z"
    assert [a["target"] for a in manifest["artifacts"]] == sorted(archives)
    for artifact in manifest["artifacts"]:
        body = archives[artifact["target"]]
        assert artifact["sha256"] == hashlib.sha256(body).hexdigest()
        assert artifact["size"] == len(body)
        assert artifact["url"] == f"https://github.com/vaportown/vapor/releases/download/v0.8.0/{artifact['name']}"
    empty = subprocess.run([sys.executable, "-I", str(script), "v9.9.9", "vaportown/vapor", str(dist)],
                           capture_output=True, text=True)
    assert empty.returncode != 0 and "no vapor-v9.9.9" in empty.stderr, empty.stderr
print("PASS: the release manifest lists each archive of the tag with its target, URL, digest, and size")
