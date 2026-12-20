#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Compare actual Windows host-health output to the machine's native memory, volume and power readings."""

import ctypes
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


class Memory(ctypes.Structure):
    _fields_ = [("size", ctypes.c_uint32), ("load", ctypes.c_uint32)] + [
        (key, ctypes.c_uint64)
        for key in ("total", "available", "page_total", "page_available", "virtual", "virtual_available", "extended")
    ]


class Power(ctypes.Structure):
    _fields_ = [(key, ctypes.c_ubyte) for key in ("source", "flags", "percent", "saver")] + [
        ("remaining", ctypes.c_uint32), ("life", ctypes.c_uint32)
    ]


def main():
    binary = Path(sys.argv[1]).resolve(strict=True)
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    memory, power = Memory(), Power()
    memory.size = ctypes.sizeof(memory)
    assert kernel.GlobalMemoryStatusEx(ctypes.byref(memory))
    assert kernel.GetSystemPowerStatus(ctypes.byref(power))
    system = Path(os.environ["SystemRoot"])
    with tempfile.TemporaryDirectory(prefix="vapor-health-") as tmp:
        home = Path(tmp).resolve()
        env = {k: os.environ[k] for k in ("SystemRoot", "SystemDrive", "WINDIR", "PATH", "TEMP", "TMP") if k in os.environ}
        env.update(HOME=str(home), USERPROFILE=str(home), VAPOR_TELEMETRY_DISABLED="1", DO_NOT_TRACK="1")
        db_dir = home / ".local" / "share" / "vapor"
        def read():
            proc = subprocess.run([str(binary), "host", "health", "--json"], cwd=home, env=env, capture_output=True, timeout=10, check=True)
            assert len(proc.stdout) < 4096 and str(home).encode() not in proc.stdout
            return json.loads(proc.stdout)
        sample = read()
        assert sample["version"] == 1 and 200 <= sample["interval_ms"] <= 2000
        if kernel.GetActiveProcessorGroupCount() == 1:
            assert 0 <= sample["cpu_busy_basis_points"] <= 10000
        else:
            assert sample["cpu_busy_basis_points"] is None
        assert sample["memory_total_bytes"] == memory.total
        assert 0 < sample["memory_available_bytes"] <= memory.total and sample["memory_free_bytes"] is None
        assert not db_dir.exists()
        for field, path in (("root_filesystem", system), ("vapor_data_filesystem", home)):
            space = sample[field]
            assert space["total_bytes"] == shutil.disk_usage(path).total
            assert 0 <= space["available_bytes"] <= space["total_bytes"] - space["used_bytes"]
        assert sample["vapor_data_filesystem"]["location"] == "existing_ancestor"
        db_dir.mkdir(parents=True)
        assert read()["vapor_data_filesystem"]["location"] == "existing_directory"
        network = sample["network"]
        assert network["interface_index"] > 0
        assert min(network["receive_bytes_per_second"], network["transmit_bytes_per_second"]) >= 0
        ac = {0: False, 1: True}.get(power.source)
        assert sample["power"]["external_power"] == ac
        if power.flags == 255 or power.flags & 128:
            assert sample["power"]["battery_percent"] is None and sample["power"]["charging"] is None
        assert sample["power"]["charging_milliwatts"] is None
        assert all(sample[k] is None for k in ("cpu_temperature_millicelsius", "thermal_pressure", "input_idle_seconds"))
        print("Verified the Windows CLI against physical RAM, Windows and Vapor volumes, AC line, processor group and a live default interface.")

        folder = home / "bin"
        folder.mkdir()
        def inspect(expected):
            proc = subprocess.run(
                [str(binary), "doctor", "codex", "--json"], cwd=home, env=dict(env, PATH=str(folder)),
                capture_output=True, stdin=subprocess.DEVNULL, timeout=5, check=True,
            )
            assert not proc.stderr and str(home).encode() not in proc.stdout
            assert json.loads(proc.stdout)["status"] == expected
        inspect("not_found_in_search")
        for suffix in (".cmd", ".bat"):
            wrapper = folder / ("codex" + suffix)
            wrapper.write_text("@echo executed > ran\n")
            inspect("external")
            assert not (home / "ran").exists()
            wrapper.unlink()
        (folder / "codex.exe").touch()
        (home / "codex-package.json").write_text("{}")
        inspect("helper_missing")
        (folder / "codex-code-mode-host.exe").touch()
        inspect("helper_found")
        print("Verified Codex package and wrapper suffixes without running the client.")


if __name__ == "__main__":
    main()
