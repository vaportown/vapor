#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Exercise the bundle copy in a disposable Applications folder."""
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile

script = Path(__file__).with_name("copy-mac-app.py")
source = Path(sys.argv[1]).resolve()


def copy(bundle, destination, ok):
    result = subprocess.run([sys.executable, script, bundle, destination], capture_output=True)
    assert (result.returncode == 0) == ok, result


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    legacy = root / "Vapor.app"
    helper = legacy / "Contents/Helpers/VaporBrowser.app"
    helper.mkdir(parents=True)
    marker = helper / "keep"
    marker.write_bytes(b"original")
    copy(source, legacy, False)
    assert marker.read_bytes() == b"original"
    link = root / "Linked.app"
    link.symlink_to(legacy)
    copy(source, link, False)
    assert link.is_symlink() and marker.read_bytes() == b"original"
    fresh = root / "New app.app"
    copy(legacy, fresh, False)
    assert not fresh.exists()
    copy(source, fresh, True)
    with (fresh / "Contents/Info.plist").open("rb") as f:
        urls = plistlib.load(f)["CFBundleURLTypes"]
    assert urls[0]["CFBundleTypeRole"] == "Viewer"
    assert [scheme for item in urls for scheme in item["CFBundleURLSchemes"]] == ["vapor"]
    copy(source, fresh, False)
    subprocess.run(["codesign", "--verify", "--deep", "--strict", fresh], check=True)
    assert set(root.iterdir()) == {fresh, link, legacy}
