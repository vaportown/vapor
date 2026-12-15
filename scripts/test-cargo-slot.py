#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Unit tests for scripts/cargo-slot.py."""

from __future__ import annotations

from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parent / "cargo-slot.py"


class CargoSlotTests(unittest.TestCase):
    def test_concurrent_callers_receive_disjoint_fixed_slots_and_reuse_after_exit(self):
        with tempfile.TemporaryDirectory() as tmp:
            pool = Path(tmp) / "pool"
            ready = Path(tmp) / "first-ready"
            release = Path(tmp) / "first-release"
            first_out = Path(tmp) / "first.txt"

            holder_code = (
                "import os, pathlib, time\n"
                f"pathlib.Path({str(first_out)!r}).write_text(os.environ['CARGO_TARGET_DIR'])\n"
                f"pathlib.Path({str(ready)!r}).write_text('ok')\n"
                f"while not pathlib.Path({str(release)!r}).exists():\n"
                "    time.sleep(0.01)\n"
            )
            first = subprocess.Popen(
                [
                    sys.executable,
                    str(SCRIPT),
                    "--pool-dir",
                    str(pool),
                    "--slots",
                    "3",
                    "--no-seed",
                    "--",
                    sys.executable,
                    "-c",
                    holder_code,
                ]
            )
            try:
                for _ in range(500):
                    if ready.exists():
                        break
                    subprocess.run([sys.executable, "-c", "import time; time.sleep(0.01)"], check=True)
                self.assertTrue(ready.exists(), "holder process did not record slot")

                second = subprocess.run(
                    [
                        sys.executable,
                        str(SCRIPT),
                        "--pool-dir",
                        str(pool),
                        "--slots",
                        "3",
                        "--no-seed",
                        "--",
                        sys.executable,
                        "-c",
                        "import os; print(os.environ['CARGO_TARGET_DIR'])",
                    ],
                    capture_output=True,
                    text=True,
                    check=True,
                )
                slot_a = first_out.read_text().strip()
                slot_b = second.stdout.strip()
                self.assertTrue(slot_a.endswith("/slot-0"), slot_a)
                self.assertTrue(slot_b.endswith("/slot-1"), slot_b)
                self.assertNotEqual(slot_a, slot_b)
            finally:
                release.write_text("done")
                first.wait(timeout=5)

            self.assertEqual(first.returncode, 0)

            third = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT),
                    "--pool-dir",
                    str(pool),
                    "--slots",
                    "3",
                    "--no-seed",
                    "--",
                    sys.executable,
                    "-c",
                    "import os; print(os.environ['CARGO_TARGET_DIR'])",
                ],
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertEqual(third.stdout.strip(), slot_a)

    def test_propagates_wrapped_command_exit_status(self):
        with tempfile.TemporaryDirectory() as tmp:
            completed = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT),
                    "--pool-dir",
                    str(Path(tmp) / "pool"),
                    "--no-seed",
                    "--",
                    sys.executable,
                    "-c",
                    "raise SystemExit(19)",
                ]
            )
            self.assertEqual(completed.returncode, 19)


if __name__ == "__main__":
    unittest.main()
