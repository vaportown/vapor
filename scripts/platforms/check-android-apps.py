#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Verify the packaged libraries and the merged manifest of each debug APK."""
import struct
import sys
import xml.etree.ElementTree as ET
import zipfile


def check_library(data, abi, path):
    # Both supported targets use little-endian ELF64. Inspect the packaged
    # program headers, including JNA, on hosts with 4 KiB memory pages.
    assert data[:6] == b"\x7fELF\x02\x01", path
    assert int.from_bytes(data[18:20], "little") == {"x86_64": 62, "arm64-v8a": 183}[abi], path
    table, = struct.unpack_from("<Q", data, 32)
    stride, count = struct.unpack_from("<HH", data, 54)
    segment = struct.Struct("<IIQQQQQQ")
    assert stride == segment.size and table + stride * count <= len(data), path
    page = 16384
    loads = 0
    for index in range(count):
        kind, _, offset, address, _, _, size, alignment = segment.unpack_from(data, table + index * stride)
        if kind == 1:  # PT_LOAD
            assert alignment >= page and (address - offset) % page == 0, f"{path}: unaligned load"
            loads += 1
        elif kind == 0x6474E552:  # PT_GNU_RELRO
            assert (address + size) % page == 0, f"{path}: unaligned RELRO end"
    assert loads, path


def check(manifest, apk, abi):
    android = "{http://schemas.android.com/apk/res/android}"
    root = ET.parse(manifest).getroot()
    preview = root.get("package") == "town.vapor.apps.preview"
    with zipfile.ZipFile(apk) as archive:
        libraries = {p for p in archive.namelist() if p.endswith(".so")}
        assert libraries == {f"lib/{abi}/lib{lib}.so" for lib in ("vapor_app_core", "jnidispatch")}
        for path in libraries:
            check_library(archive.read(path), abi, path)
        assert b"uniffi_vapor_app_core_fn_func_native_apps" in archive.read(f"lib/{abi}/libvapor_app_core.so")
        dex = [archive.read(p) for p in archive.namelist() if p.endswith(".dex")]
        assert any(b"Ltown/vapor/qa/surface/" in data for data in dex) != preview
        assert any(b"Ltown/vapor/apps/FixtureSpaces;" in data for data in dex) != preview
        assert any(b"Ltown/vapor/apps/LiveSpaces;" in data for data in dex) == preview

    permissions = [node.get(android + "name") for node in root if node.tag.startswith("uses-permission")]
    assert permissions == (["android.permission.INTERNET"] if preview else [])
    app = root.find("application")
    assert app.get(android + "allowBackup") == "false"
    activity = app.find("activity")
    assert activity.get(android + "name") == "town.vapor.apps.NativeAppsActivity"
    assert activity.get(android + "exported") == "false"
    assert activity.find("intent-filter") is None
    if preview:
        assert int(root.get(android + "versionCode", "0")) >= 2
        assert app.get(android + "debuggable", "false") == "false"
        assert app.get(android + "usesCleartextTraffic") == "false"
        assert app.get(android + "dataExtractionRules")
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
