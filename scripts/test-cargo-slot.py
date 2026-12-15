#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Unit tests for scripts/cargo-slot.py."""

from __future__ import annotations

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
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

    def test_prunes_stale_artifacts_above_threshold_while_keeping_fresh_outputs(self):
        with tempfile.TemporaryDirectory() as tmp:
            pool = Path(tmp) / "pool"
            slot = pool / "slot-0" / "debug"
            deps = slot / "deps"
            fp = slot / ".fingerprint"
            deps.mkdir(parents=True)
            (fp / "stale-crate-111").mkdir(parents=True)
            (fp / "fresh-crate-222").mkdir(parents=True)

            stale_dep = deps / "libstale-111.rlib"
            fresh_dep = deps / "libfresh-222.rlib"
            third_dep = deps / "libfresh-333.rlib"
            stale_fp_file = fp / "stale-crate-111" / "dep-lib"
            fresh_fp_file = fp / "fresh-crate-222" / "dep-lib"
            for f in (stale_dep, fresh_dep, third_dep, stale_fp_file, fresh_fp_file):
                f.write_text("artifact")

            old_ts = time.time() - (48 * 3600)
            os.utime(stale_dep, (old_ts, old_ts))
            os.utime(stale_fp_file, (old_ts, old_ts))
            os.utime(fp / "stale-crate-111", (old_ts, old_ts))

            subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT),
                    "--pool-dir",
                    str(pool),
                    "--no-seed",
                    "--deps-threshold",
                    "2",
                    "--",
                    sys.executable,
                    "-c",
                    "pass",
                ],
                check=True,
            )
            self.assertFalse(stale_dep.exists())
            self.assertFalse((fp / "stale-crate-111").exists())
            self.assertTrue(fresh_dep.exists())
            self.assertTrue(third_dep.exists())
            self.assertTrue((fp / "fresh-crate-222").exists())

    @unittest.skipUnless(sys.platform == "darwin", "APFS cp -c seeding applies on macOS")
    def test_seeds_cold_slot_from_unlocked_donor_and_skips_locked_donor(self):
        import fcntl

        with tempfile.TemporaryDirectory() as tmp:
            pool = Path(tmp) / "pool"
            # slot-0 is warm and locked; slot-1 is cold (acquired); slot-2 is warm and idle (donor).
            for idx, marker in ((0, "locked.rlib"), (2, "donor2.rlib")):
                deps = pool / f"slot-{idx}" / "debug" / "deps"
                deps.mkdir(parents=True)
                (deps / marker).write_text("seed")

            fd0 = os.open(pool / "slot-0.lock", os.O_CREAT | os.O_RDWR, 0o600)
            fcntl.flock(fd0, fcntl.LOCK_EX | fcntl.LOCK_NB)

            try:
                completed = subprocess.run(
                    [
                        sys.executable,
                        str(SCRIPT),
                        "--pool-dir",
                        str(pool),
                        "--slots",
                        "3",
                        "--prune-hours",
                        "0",
                        "--",
                        sys.executable,
                        "-c",
                        "import os; print(os.environ['CARGO_TARGET_DIR'])",
                    ],
                    capture_output=True,
                    text=True,
                    check=True,
                )
            finally:
                os.close(fd0)

            chosen = Path(completed.stdout.strip())
            self.assertEqual(chosen.name, "slot-1")
            self.assertFalse((chosen / "debug" / "deps" / "locked.rlib").exists())
            self.assertTrue((chosen / "debug" / "deps" / "donor2.rlib").exists())


if __name__ == "__main__":
    unittest.main()
