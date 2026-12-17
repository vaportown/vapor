#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Unit tests for scripts/sync-budgets-from-run.py."""

from __future__ import annotations

import importlib.util
import json
import sys
import unittest
from unittest.mock import patch
from pathlib import Path

sys.dont_write_bytecode = True

SCRIPT = Path(__file__).resolve().parent / "sync-budgets-from-run.py"
SPEC = importlib.util.spec_from_file_location("sync_budgets_from_run", SCRIPT)
assert SPEC and SPEC.loader
MOD = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = MOD
SPEC.loader.exec_module(MOD)


class TestSyncBudgetsFromRun(unittest.TestCase):
    def test_preflight_catches_stale_archive_and_share_limits_after_sync(self) -> None:
        # Run before compiling all release targets. The packaged release test
        # also checks that the complete table contains exactly these rows.
        root = SCRIPT.parents[1]
        limits = json.loads((root / "budgets.json").read_text())
        guide = (root / "docs/mission-delivery.md").read_text()
        labels = {
            "x86_64-unknown-linux-gnu": "Linux x86-64 (GNU)",
            "x86_64-unknown-linux-musl": "Linux x86-64 (musl)",
            "aarch64-unknown-linux-musl": "Linux ARM64 (musl)",
            "aarch64-apple-darwin": "Apple silicon Mac",
        }
        for target, sizes in limits["releaseTargets"].items():
            row = f"| {labels[target]} | {sizes['imageMiB']:g} | {sizes['executablesMiB']:g} |"
            self.assertTrue(row in guide.splitlines(), f"Update docs/mission-delivery.md to include {row}")
        for binary, label in [("vapor", "CLI"), ("vapord", "daemon")]:
            value = limits["budgets"][binary + "_bin_mb"]["max"]
            self.assertTrue(f"{value:g} MiB for the {label} share" in guide, "Update docs/mission-delivery.md")
        self.assertIn(f"Trail's separate {limits['trailExecutableMiB']:g} MiB limit", guide)

    def test_parses_fast_and_archive_logs(self) -> None:
        fast_log = """
        PERF_METRIC route_dispatch_us_p99=2.8
        PERF_METRIC vapor_bin_mb=4.620300293
        PERF_METRIC vapord_bin_mb=7.646217346
        PERF_METRIC runtime_image_mb=12.266517639
        PERF_METRIC installed_executables_mb=18.271018982
        """
        parsed = MOD.parse_fast_log(fast_log)
        self.assertEqual(set(parsed.keys()), set(MOD.FAST_METRICS))
        self.assertAlmostEqual(parsed["vapor_bin_mb"], 4.620300293)
        self.assertAlmostEqual(parsed["installed_executables_mb"], 18.271018982)

        archive_log = """
        2026-12-11T09:10:00Z x86_64-unknown-linux-gnu: runtime 12,873,392 bytes, Vapor native executables 19,152,872 bytes
        2026-12-11T09:11:00Z aarch64-apple-darwin: runtime 10,485,760 bytes, Vapor native executables 15,728,640 bytes
        """
        archives = MOD.parse_archive_log(archive_log)
        self.assertEqual(archives["x86_64-unknown-linux-gnu"], (12873392, 19152872))
        self.assertEqual(archives["aarch64-apple-darwin"], (10485760, 15728640))

    def test_shared_trail_limit_uses_largest_build_and_never_shrinks_from_a_partial_run(self):
        sizes = MOD.parse_trail_log("""
            release  x86_64-unknown-linux-musl: vapor-trail-0.6.12 6,322,048 bytes
            release  aarch64-apple-darwin: vapor-trail-0.6.12 4,765,000 bytes
            ignored  unknown-platform: vapor-trail-0.6.12 8,888,888 bytes
        """)
        self.assertEqual(sizes, {"x86_64-unknown-linux-musl": 6322048, "aarch64-apple-darwin": 4765000})
        config = {"budgets": {}, "releaseTargets": {}, "trailExecutableMiB": 6.0}
        changes = MOD.apply_measurements(config, {}, {}, trail_sizes=sizes)
        self.assertEqual(len(changes), 1)
        self.assertEqual(config["trailExecutableMiB"], 6.25)
        self.assertFalse(MOD.apply_measurements(config, {}, {}, trail_sizes=sizes, sync_all=True, step_mib=0.01))
        sizes.update({t: 5242880 for t in MOD.RELEASE_TARGETS if t not in sizes})
        MOD.apply_measurements(config, {}, {}, trail_sizes=sizes, sync_all=True, step_mib=0.01)
        self.assertEqual(config["trailExecutableMiB"], 6.08)

    def test_truncated_release_log_with_only_trail_size_is_usable(self):
        sizes = {"x86_64-unknown-linux-musl": 6322048}
        with patch.object(MOD, "fetch_run_measurements", return_value=({}, {}, sizes)):
            self.assertEqual(MOD.main(["--run", "123", "--dry-run"]), 0)

    def test_raises_exceeded_limits_and_leaves_covered_limits_untouched(self) -> None:
        cfg = {
            "budgets": {
                "vapor_bin_mb": {"max": 4.573, "note": "Base."},
                "vapord_bin_mb": {"max": 7.700, "note": "Base."},
                "runtime_image_mb": {"max": 12.057, "note": "Base."},
                "installed_executables_mb": {"max": 18.058, "note": "Base."},
            },
            "releaseTargets": {
                "x86_64-unknown-linux-gnu": {"imageMiB": 12.06, "executablesMiB": 18.05, "note": "Base."},
                "aarch64-apple-darwin": {"imageMiB": 11.00, "executablesMiB": 16.00, "note": "Base."},
                "x86_64-unknown-linux-musl": {"imageMiB": 13.50, "executablesMiB": 20.50, "note": "Base."},
                "aarch64-unknown-linux-musl": {"imageMiB": 13.30, "executablesMiB": 20.10, "note": "Base."},
            },
        }
        changes = MOD.apply_measurements(
            cfg,
            fast_metrics={
                "vapor_bin_mb": 4.620300293,
                "vapord_bin_mb": 7.646217346,
                "runtime_image_mb": 12.266517639,
                "installed_executables_mb": 18.271018982,
            },
            archive_sizes={
                "x86_64-unknown-linux-gnu": (12873392, 19152872),
                "aarch64-apple-darwin": (10485760, 15728640),
            },
            note_suffix="Synced from CI run 42",
        )
        self.assertEqual(cfg["budgets"]["vapor_bin_mb"]["max"], 4.75)
        self.assertEqual(cfg["budgets"]["vapord_bin_mb"]["max"], 7.700)
        self.assertEqual(cfg["budgets"]["runtime_image_mb"]["max"], 12.5)
        self.assertEqual(cfg["budgets"]["installed_executables_mb"]["max"], 18.5)
        self.assertEqual(cfg["releaseTargets"]["x86_64-unknown-linux-gnu"]["imageMiB"], 12.5)
        self.assertEqual(cfg["releaseTargets"]["x86_64-unknown-linux-gnu"]["executablesMiB"], 18.5)
        self.assertEqual(cfg["releaseTargets"]["aarch64-apple-darwin"]["imageMiB"], 11.00)
        self.assertIn("Synced from CI run 42", cfg["budgets"]["vapor_bin_mb"]["note"])
        self.assertEqual(len(changes), 5)

    def test_release_ratchet_tightens_all_entries_to_0_01_mib_steps(self) -> None:
        cfg = {
            "budgets": {
                "vapor_bin_mb": {"max": 4.75, "note": "Base."},
                "vapord_bin_mb": {"max": 7.75, "note": "Base."},
                "runtime_image_mb": {"max": 12.5, "note": "Base."},
                "installed_executables_mb": {"max": 18.5, "note": "Base."},
            },
            "releaseTargets": {
                "x86_64-unknown-linux-gnu": {"imageMiB": 12.5, "executablesMiB": 18.5, "note": "Base."},
                "aarch64-apple-darwin": {"imageMiB": 10.25, "executablesMiB": 15.5, "note": "Base."},
                "x86_64-unknown-linux-musl": {"imageMiB": 13.75, "executablesMiB": 21.0, "note": "Base."},
                "aarch64-unknown-linux-musl": {"imageMiB": 11.5, "executablesMiB": 17.75, "note": "Base."},
            },
        }
        changes = MOD.apply_measurements(
            cfg,
            fast_metrics={"vapor_bin_mb": 4.620300293},
            archive_sizes={"aarch64-apple-darwin": (10485760, 15728640)},
            headroom_mib=0.01,
            step_mib=0.01,
            sync_all=True,
        )
        self.assertEqual(cfg["budgets"]["vapor_bin_mb"]["max"], 4.64)
        self.assertEqual(cfg["releaseTargets"]["aarch64-apple-darwin"]["imageMiB"], 10.01)
        self.assertEqual(cfg["releaseTargets"]["aarch64-apple-darwin"]["executablesMiB"], 15.01)
        self.assertEqual(len(changes), 3)

    def test_rejects_invalid_step_and_headroom_values(self) -> None:
        for bad_step in (0.0, -0.25, float("nan"), float("inf")):
            with self.assertRaises(ValueError):
                MOD.ceil_mib(4.62, 0.05, bad_step)
        for bad_headroom in (-0.01, float("nan"), float("inf")):
            with self.assertRaises(ValueError):
                MOD.ceil_mib(4.62, bad_headroom, 0.25)
        for bad_argv in (
            ["--run", "1", "--step", "0"],
            ["--run", "1", "--step", "-0.25"],
            ["--run", "1", "--headroom", "-0.1"],
        ):
            with self.assertRaises(SystemExit) as ctx:
                MOD.main(bad_argv)
            self.assertEqual(ctx.exception.code, 2)


if __name__ == "__main__":
    unittest.main()
