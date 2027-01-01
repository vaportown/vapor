#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT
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
        info = plistlib.load(f)
    urls = info["CFBundleURLTypes"]
    assert info["CFBundleIdentifier"] == "town.vapor.app"
    assert not info.get("LSUIElement"), "Vapor must launch as a Dock app"
    assert info["CFBundleIconFile"] == "AppIcon"
    repo = Path(__file__).resolve().parents[1]
    resources = fresh / "Contents/Resources"
    assert (resources / "LICENSE").read_bytes() == (repo / "LICENSE").read_bytes()
    assert (resources / "AppIcon.icns").stat().st_size > 0
    assert (fresh / "Contents/Frameworks/Sparkle.framework/Sparkle").is_file()
    if "--bundled" in sys.argv:
        # [settings.first-run] Finder has no shell profile. The app must bring every program.
        assert (resources / "Blood-LICENSE.txt").read_bytes() == (repo / "blood/Blood-LICENSE.txt").read_bytes()
        marks = repo / "crates/vapor-home/src/marks/LobeHub-LICENSE.txt"
        assert (resources / marks.name).read_bytes() == marks.read_bytes()
        helpers = fresh / "Contents/Helpers"
        version = info["CFBundleShortVersionString"]
        for name in ["vapor", "vapord", "vapor-plugin-host", *[f.name for f in helpers.glob("vapor-trail-*")]]:
            subprocess.run(["codesign", "--verify", "--strict", helpers / name], check=True)
        assert len(list(helpers.glob("vapor-trail-*"))) == 1
        for name in ("vapor", "vapord"):
            result = subprocess.check_output([helpers / name, "--version"], text=True,
                                             env={"HOME": str(root), "PATH": "/usr/bin:/bin"})
            assert result.strip() == f"{name} {version}", result
        if "--distribution" in sys.argv:
            assert info["LSMinimumSystemVersion"] == "15.0", "Match the signed feed and desktop runtime"
            protocol = subprocess.check_output([helpers / "vapor", "desktop", "--protocol"], text=True, timeout=10,
                                               env={"HOME": str(root), "PATH": "/usr/bin:/bin", "DO_NOT_TRACK": "1"})
            assert protocol.strip() == "1", "The signed application needs the native Home runtime"
            assert info["SUFeedURL"] == "https://vapor.town/mac/appcast.xml"
            assert info["SUPublicEDKey"] and info["SURequireSignedFeed"] and info["SURequireFeedBundleIdentifier"]
            assert info["SUEnableAutomaticChecks"] and info["SUAutomaticallyUpdate"]
            assert info["SUVerifyUpdateBeforeExtraction"] and info["CFBundleVersion"].isdigit()
    assert urls[0]["CFBundleTypeRole"] == "Viewer"
    assert [scheme for item in urls for scheme in item["CFBundleURLSchemes"]] == ["vapor"]
    copy(source, fresh, False)
    subprocess.run(["codesign", "--verify", "--deep", "--strict", fresh], check=True)
    assert set(root.iterdir()) == {fresh, link, legacy}, sorted(p.name for p in root.iterdir())
