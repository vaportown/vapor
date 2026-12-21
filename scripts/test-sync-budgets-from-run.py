#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Unit tests for scripts/sync-budgets-from-run.py."""

from __future__ import annotations

import importlib.util
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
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
    def test_archive_rejects_second_copies_of_the_packed_store_scripts(self):
        source = SCRIPT.parents[1] / "crates/vapor-store/src"
        with tempfile.TemporaryDirectory() as directory:
            stage = Path(directory)
            cli = stage / "vapor"
            host = stage / "vapor-plugin-host"
            cli.write_bytes(b"runtime")
            os.link(cli, stage / "vapord")
            (stage / "vapor-trail-1.0.0").write_bytes(b"reader")
            for path, name in ((cli, "replication/queue.sql"), (host, "forum_answers.sql"),
                               (host, "replication/uploads.sql"), (cli, "mission_effects.sql"),
                               (host, "selection_effects/guards.sql"), (cli, "field_memory/schema.sql")):
                cli.write_bytes(b"runtime")
                host.write_bytes(b"host")
                path.write_bytes(b"prefix" + (source / name).read_bytes() + b"suffix")
                result = subprocess.run(
                    [sys.executable, "-I", "-B", SCRIPT.with_name("runtime-sizes.py"),
                     "--archive", "x86_64-unknown-linux-gnu", stage],
                    capture_output=True, text=True, check=False,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(f"{path.name} embeds a second copy of {name}", result.stderr)

    def test_reports_exact_bytes_from_the_staged_archive_before_size_failure(self):
        target = "x86_64-unknown-linux-gnu"
        root = SCRIPT.parents[1]
        limits = json.loads((root / "budgets.json").read_text())
        limit = int(limits["trailExecutableMiB"] * 1024**2)
        with tempfile.TemporaryDirectory() as directory:
            stage = Path(directory)
            (stage / "vapor").write_bytes(b"cli")
            os.link(stage / "vapor", stage / "vapord")
            (stage / "vapor-plugin-host").write_bytes(b"host")
            for extra, mode in [(0, "standard"), (1, "official")]:
                with (stage / "vapor-trail-1.0.0").open("wb") as trail:
                    trail.truncate(limit + extra)
                env = dict(os.environ, VAPOR_BUILD_COMMIT="a" * 40, GITHUB_SHA="f" * 40,
                           VAPOR_SIZE_MODE=mode)
                proc = subprocess.run(
                    [sys.executable, "-I", "-B", SCRIPT.with_name("runtime-sizes.py"),
                     "--archive", target, stage], env=env, capture_output=True, text=True, timeout=10)
                self.assertEqual(proc.returncode, extra, proc.stderr)
                if extra:
                    self.assertIn("Trail executable limit", proc.stderr)
                report, = MOD.parse_size_reports(proc.stdout)
                self.assertEqual(report["sha"], "a" * 40)  # Checkout, not the caller's synthetic merge.
                self.assertEqual((report["mode"], report["target"]), (mode, target))
                self.assertEqual(report["metrics"]["imageMiB"]["bytes"], 3)
                self.assertEqual(report["metrics"]["executablesMiB"]["bytes"], 7)
                self.assertEqual(report["metrics"]["trailExecutableMiB"], {
                    "bytes": limit + extra, "limit_bytes": limit, "delta_bytes": extra,
                })
                self.assertEqual(report["size_failure_at"], report["observed_at"] if extra else None)

    def test_workspace_report_uses_exact_shares_including_odd_link_savings(self):
        with tempfile.TemporaryDirectory() as directory:
            build = Path(directory)
            stage = build / "staged"
            stage.mkdir()
            (build / "vapor").write_bytes(b"12345")
            (build / "vapord").write_bytes(b"123456")
            (build / "vapor-runtime").write_bytes(b"12345678")
            (build / "vapor-plugin-host").write_bytes(b"host")
            os.link(build / "vapor-runtime", stage / "vapor")
            os.link(stage / "vapor", stage / "vapord")
            os.link(build / "vapor-plugin-host", stage / "vapor-plugin-host")
            target = "x86_64-unknown-linux-gnu"
            env = dict(os.environ, VAPOR_SIZE_TARGET=target, GITHUB_SHA="f" * 40)
            proc = subprocess.run(
                [sys.executable, "-I", "-B", SCRIPT.with_name("runtime-sizes.py"), build, stage],
                env=env, capture_output=True, text=True, check=True, timeout=10)
            report, = MOD.parse_size_reports(proc.stdout)
            self.assertEqual(report["sha"], "f" * 40)
            self.assertEqual(report["build"], "workspace")
            self.assertEqual([report["metrics"][k]["bytes"] for k in MOD.FAST_METRICS], [4, 5, 8, 12])
            self.assertEqual(set(MOD.parse_fast_log(proc.stdout)), set(MOD.FAST_METRICS))

    def test_archive_measurements_keep_the_larger_size_for_each_mode(self):
        target = "aarch64-apple-darwin"
        log = f"""{target}: runtime 110 bytes, Vapor native executables 210 bytes
{target}: runtime 109 bytes, Vapor native executables 215 bytes"""
        self.assertEqual(MOD.parse_archive_log(log), {target: (110, 215)})

    def test_uses_only_completed_build_logs_when_the_linux_jobs_are_split(self):
        jobs = [
            {"name": "Fast (Linux release wide DST)", "id": 1, "status": "completed"},
            {"name": MOD.FAST_RELEASE_JOB, "id": 2, "status": "completed"},
            {"name": "Release / Build (aarch64-apple-darwin)", "id": 3, "status": "in_progress"},
            {"name": "Release / Build (x86_64-unknown-linux-musl)", "id": 4,
             "status": "completed", "conclusion": "skipped"},
        ]
        pages = json.dumps({"jobs": jobs[:1]}) + "\n" + json.dumps({"jobs": jobs[1:]})
        with patch.object(MOD, "run_gh", side_effect=[pages, "PERF_METRIC runtime_image_mb=5.25"]):
            data = MOD.fetch_run_measurements("test/repo", 123)
            self.assertEqual(data, ({"runtime_image_mb": 5.25}, {}, {}))

    def test_green_comparison_is_read_only_and_never_mixes_modes(self):
        target = "x86_64-unknown-linux-gnu"
        def line(sha, mode, size, second):
            observed = f"2026-01-01T00:00:{second:02}.000Z"
            metrics = {
                k: {"bytes": v, "limit_bytes": limit, "delta_bytes": v - limit}
                for k, v, limit in (("imageMiB", size, 10), ("executablesMiB", size + 3, 20),
                                    ("trailExecutableMiB", 4, 5))
            }
            row = {"build": "archive", "target": target, "mode": mode, "sha": sha * 40,
                   "observed_at": observed, "size_failure_at": observed if size > 10 else None,
                   "metrics": metrics}
            return observed + " VAPOR_SIZE_V1 " + json.dumps(row)

        name = f"Release / Build ({target})"
        jobs = {
            # A size report can open the whole log or a later Actions segment.
            10: [({"name": name, "conclusion": "success"}, "\ufeff" + line("a", "standard", 8, 1))],
            11: [({"name": name, "conclusion": "failure"},
                  line("b", "standard", 11, 3) + "\n\ufeff" + line("b", "official", 12, 2))],
        }
        baseline = {"id": 10, "path": ".github/workflows/ci.yml", "status": "completed", "conclusion": "success"}
        with patch.object(MOD, "run_gh", side_effect=lambda _: json.dumps(baseline)), \
                patch.object(MOD, "completed_size_logs", side_effect=lambda _, run: jobs[run]), \
                tempfile.TemporaryDirectory() as directory:
            out = io.StringIO()
            budget = Path(directory) / "untouched.json"
            with redirect_stdout(out):
                self.assertEqual(MOD.main(["--run", "11", "--compare-green", "10", "--budgets", str(budget)]), 0)
            self.assertFalse(budget.exists())
            comparison = json.loads(out.getvalue())
            standard, official = comparison["reports"]
            self.assertEqual(standard["green_sha"], "a" * 40)
            self.assertEqual(standard["metrics"]["imageMiB"]["delta_from_green_bytes"], 3)
            self.assertIsNone(official["metrics"]["imageMiB"]["delta_from_green_bytes"])
            self.assertEqual(comparison["first_size_failure_at"], official["observed_at"])
            jobs[11].append(jobs[11][0])
            with self.assertRaisesRegex(ValueError, "duplicate"):
                MOD.compare_green("test/repo", 11, 10)
            jobs[11].pop()
            jobs[10][0][0]["name"] = "Release / Build (aarch64-apple-darwin)"
            with self.assertRaisesRegex(ValueError, "misattributed"):
                MOD.compare_green("test/repo", 11, 10)
            baseline["conclusion"] = "failure"
            with self.assertRaisesRegex(ValueError, "successful CI"):
                MOD.compare_green("test/repo", 11, 10)

        valid = line("a", "standard", 8, 1)
        self.assertEqual(MOD.parse_size_reports("echo \ufeff" + valid), [])
        with self.assertRaises(ValueError):
            MOD.parse_size_reports("\ufeff" + valid[:-1])
        for bad in [valid[:-1], valid.replace('"delta_bytes": -2', '"delta_bytes": 1'),
                    valid.replace("standard", "other"), valid.replace('"size_failure_at": null', '"size_failure_at": 1')]:
            with self.assertRaises(ValueError):
                MOD.parse_size_reports(bad)

    def test_preflight_catches_stale_review_selectors_after_sync(self) -> None:
        # Catch a moved ceiling alongside a stale release guide, before
        # running the full spec and document mutation suites.
        root = SCRIPT.parents[1]
        limits = json.loads((root / "budgets.json").read_text())
        review = json.loads((root / "cumulus.json").read_text())["claims"]["release.archive"]
        sources = {row["pointer"]: row["equals"] for row in review["sources"]
                   if row["path"] == "budgets.json" and "pointer" in row}
        for target, sizes in limits["releaseTargets"].items():
            for key in ("imageMiB", "executablesMiB"):
                pointer = f"/releaseTargets/{target}/{key}"
                self.assertEqual(sources.get(pointer), sizes[key],
                                 f"Update release.archive in cumulus.json for {pointer}")
        self.assertEqual(sources.get("/trailExecutableMiB"), limits["trailExecutableMiB"])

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
            release  x86_64-unknown-linux-musl: vapor-trail-0.6.13 6,322,048 bytes
            release  aarch64-apple-darwin: vapor-trail-0.6.13 4,765,000 bytes
            ignored  unknown-platform: vapor-trail-0.6.13 8,888,888 bytes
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
