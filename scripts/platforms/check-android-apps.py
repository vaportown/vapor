#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Verify the packaged libraries and the merged manifest of each debug APK."""
import sys
import xml.etree.ElementTree as ET
import zipfile


def check(manifest, apk, abi):
    android = "{http://schemas.android.com/apk/res/android}"
    root = ET.parse(manifest).getroot()
    preview = root.get("package") == "town.vapor.apps.preview"
    with zipfile.ZipFile(apk) as archive:
        libraries = {p for p in archive.namelist() if p.endswith(".so")}
        assert libraries == {f"lib/{abi}/lib{lib}.so" for lib in ("vapor_app_core", "jnidispatch")}
        for path in libraries:
            with archive.open(path) as library:
                header = library.read(20)
            assert header[:6] == b"\x7fELF\x02\x01"
            assert int.from_bytes(header[18:20], "little") == {"x86_64": 62, "arm64-v8a": 183}[abi]
        assert b"uniffi_vapor_app_core_fn_func_native_apps" in archive.read(f"lib/{abi}/libvapor_app_core.so")
        qa = any(b"Ltown/vapor/qa/surface/" in archive.read(p) for p in archive.namelist() if p.endswith(".dex"))
        assert qa != preview

    app = root.find("application")
    assert app.get(android + "allowBackup") == "false"
    activity = app.find("activity")
    assert activity.get(android + "name") == "town.vapor.apps.NativeAppsActivity"
    assert activity.get(android + "exported") == "false"
    assert activity.find("intent-filter") is None
    if preview:
        assert root.find("instrumentation") is None
        assert [node.tag for node in app] == ["activity", "activity-alias"]
        launcher = app.find("activity-alias")
        assert launcher.get(android + "exported") == "true"
        assert launcher.get(android + "targetActivity") == activity.get(android + "name")
        intent, = launcher.findall("intent-filter")
        assert [(node.tag, node.get(android + "name")) for node in intent] == [
            ("action", "android.intent.action.MAIN"), ("category", "android.intent.category.LAUNCHER")
        ]
    else:
        assert [node.tag for node in app] == ["activity"]
        runner, = root.findall("instrumentation")
        assert runner.get(android + "targetPackage") == "town.vapor.qa.surface"
        assert runner.get(android + "name") == "town.vapor.qa.surface.SurfaceRuntime"


if __name__ == "__main__":
    check(*sys.argv[1:])
