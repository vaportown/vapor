#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Check coverage and failure propagation in the timed workspace run."""

import importlib.util
import io
import json
import os
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

SCRIPT = Path(__file__).with_name("time-workspace.py")
SPEC = importlib.util.spec_from_file_location("time_workspace", SCRIPT)
timer = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(timer)
CARGO = ["cargo", "test", "--workspace", "--exclude", "vapor-client", "--no-fail-fast"]
FINISHED = {"reason": "build-finished", "success": True}


class WorkspaceTiming(unittest.TestCase):
    def test_timeline_keeps_one_row_per_child_even_if_a_suite_fails(self):
        rows = []
        # Exercise the same pipe and wait paths as the timed run. Command
        # arguments (including inline Cargo settings) must stay out of rows.
        def job(label, code):
            return ([sys.executable, "-c", f"raise SystemExit({code})", "private-argument"],
                    self.root, label)

        started = timer.time.monotonic()
        results = timer.run_suites([job("sample", 3), job(None, 0)], job("pty", 0), timeline=rows)
        self.assertEqual([code for code, _ in results], [3, 0, 0])
        self.assertCountEqual([row["suite"] for row in rows], ["sample", "Cargo tests", "pty"])
        self.assertNotIn("private-argument", json.dumps(rows))
        self.assertEqual(next(row for row in rows if row["suite"] == "sample")["exit"], 3)
        for row in rows:
            self.assertGreaterEqual(row["started"], started)
            self.assertGreaterEqual(row["elapsed_ms"], 0)
            if hasattr(os, "wait4"):
                self.assertGreaterEqual(row["cpu_ms"], 0)
            else:
                self.assertIsNone(row["cpu_ms"])
        self.assertEqual(rows[-1]["suite"], "pty")

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.crates = self.root / "crates"
        self.target = self.root / "target"
        self.enterContext(patch.object(timer, "CRATES", self.crates))
        self.enterContext(patch.object(Path, "cwd", return_value=self.root / "caller"))
        self.enterContext(patch.dict(os.environ, {"CARGO_HOME": str(self.root / "cargo")}, clear=True))
        self.targets = [
            self.artifact("test", "sqlite_alloc", "vapor-store"),
            self.artifact("lib", "vapor_core", "vapor-core"),
            self.artifact("test", "dispatch_pbt", "vapor-core"),
            self.artifact("lib", "vapor_providers", "vapor-providers"),
            self.artifact("test", "onboarding", "vapor-providers"),
            self.artifact("lib", "vapor_store", "vapor-store"),
            self.artifact("lib", "vapor", "vapor"),
            self.artifact("bin", "vapor", "vapor"),
            self.artifact("lib", "vapord", "vapord"),
            self.artifact("test", "daemon_api", "vapord"),
            self.artifact("test", "e2e_pty_rotation", "vapor"),
        ]

    def artifact(self, kind, name, package, *, folder=None):
        manifest = self.crates / package / "Cargo.toml"
        manifest.parent.mkdir(exist_ok=True, parents=True)
        manifest.touch()
        binary = (folder or self.target / "debug" / "deps") / f"{package}-{kind}-{name}"
        binary.parent.mkdir(exist_ok=True, parents=True)
        binary.touch(mode=0o700)
        return {
            "reason": "compiler-artifact",
            "manifest_path": str(manifest),
            "target": {"name": name, "kind": [kind], "test": kind != "example",
                       "src_path": str(manifest.parent / "src" / (name + ".rs"))},
            "profile": {"test": True},
            "executable": str(binary),
        }

    def metadata(self, targets):
        packages = {}
        for r in targets:
            if not r["profile"]["test"]:
                continue
            manifest = r["manifest_path"]
            name = Path(manifest).parent.name
            package = packages.setdefault(name, {
                "name": name, "id": name, "manifest_path": manifest, "targets": [],
            })
            package["targets"].append(r["target"])
        metadata = {"packages": list(packages.values()), "workspace_members": list(packages)}
        return timer.subprocess.CompletedProcess(["cargo", "metadata"], 0, stdout=json.dumps(metadata))

    def plan(self, targets, cargo=CARGO, *, inventory=None, workers=3):
        metadata = self.metadata(targets if inventory is None else inventory)
        with patch.object(timer.subprocess, "run", return_value=metadata):
            return timer.plan_suites(cargo, targets, timer.workspace_targets(cargo), workers=workers)

    def test_every_warm_test_runs_once_in_its_crate_and_helpers_never_run(self):
        # Cargo emits ordinary binaries for integration tests alongside the
        # same target's unit tests. Different packages can share a test name.
        helper = dict(self.targets[7], executable=str(self.target / "debug" / "vapor"),
                      profile={"test": False})
        Path(helper["executable"]).touch(mode=0o700)
        app = self.artifact("rlib", "vapor_app_core", "vapor-app-core")
        app["target"]["kind"].append("staticlib")
        targets = self.targets + [
            app, self.artifact("test", "onboarding", "vapor"),
            self.artifact("example", "qualify", "vapord", folder=self.target / "debug/examples"),
            self.artifact("bin", "tool", "vapor-store", folder=self.target / "debug/build/store/hash/out"),
        ]
        groups, pty = self.plan([helper, *targets])
        expected = [([r["executable"], "--quiet"], Path(r["manifest_path"]).parent) for r in targets]
        self.assertCountEqual([(cmd, cwd) for cmd, cwd, _ in [*groups, pty]], expected)
        self.assertEqual(pty[0], [self.targets[-1]["executable"], "--quiet"])
        self.assertTrue(all(label for _, _, label in [*groups, pty]))

    def test_three_workers_drain_the_queue_before_the_pty_even_on_failure(self):
        self.assert_warm_workers(3)

    def test_four_workers_keep_the_full_queue_and_leave_the_pty_alone(self):
        self.assert_warm_workers(4)

    def assert_warm_workers(self, workers):
        simulation = self.artifact("test", "dst_suite", "vapor-sim")
        targets = self.targets + [
            simulation,
            self.artifact("test", "backup", "vapor"),
            self.artifact("test", "session_journey", "vapor-tui"),
        ]
        groups, pty_job = self.plan(targets, workers=workers)
        labels = [job[2] for job in groups]
        api = labels.index("vapord test daemon_api")
        for job in ["vapor test backup", "vapor-tui test session_journey", "vapor-providers test onboarding"]:
            self.assertEqual(labels.index(job) < api, workers == 4)
        self.assertLess(api, labels.index("vapor-store test sqlite_alloc"))
        active = set()
        started = []
        finished = []
        lock = threading.Lock()
        start = threading.Barrier(workers, timeout=5)
        pty = self.targets[-1]["executable"]
        failed = self.targets[1]["executable"]

        def invoke(command, **kwargs):
            with lock:
                binary = command[0]
                if kwargs["label"] in ("vapor-store unit tests", "vapord unit tests", "vapord test daemon_api"):
                    self.assertEqual(kwargs["env"]["RUST_TEST_THREADS"], "2")
                else:
                    self.assertNotIn("RUST_TEST_THREADS", kwargs["env"])
                if binary == pty:
                    self.assertFalse(active)
                    self.assertEqual(len(finished), len(targets) - 1)
                active.add(binary)
                started.append(binary)
                self.assertLessEqual(len(active), workers)
                first = not finished
            if first:
                start.wait()
            with lock:
                active.remove(binary)
                finished.append(binary)
            return (int(binary in [failed, pty]), [])

        with patch.object(os, "cpu_count", return_value=4), patch.object(timer, "run", invoke):
            results = timer.run_suites(groups, pty_job, env={}, workers=workers)
        longest = [
            r["executable"] for r in self.targets
            if r["target"]["kind"] == ["lib"] and r["target"]["name"] in ("vapor_store", "vapord", "vapor")
        ]
        if workers == 4:
            longest.append(simulation["executable"])
        self.assertCountEqual(started[:workers], longest)
        self.assertCountEqual(finished, [t["executable"] for t in targets])
        self.assertEqual(sum(code for code, _ in results), 2)
        self.assertEqual(finished[-1], pty)

    def test_incomplete_hosted_build_keeps_the_cargo_commands_and_pool(self):
        missing = self.targets[1:]
        fallback = self.plan(missing, inventory=self.targets)
        hosted = self.plan(missing, inventory=self.targets, workers=4)
        self.assertEqual(hosted, fallback)
        futures = timer.concurrent.futures
        with patch.object(futures, "ThreadPoolExecutor", wraps=futures.ThreadPoolExecutor) as pool, \
                patch.object(timer, "run", return_value=(0, [])) as run:
            timer.run_suites(*hosted, workers=4)
        pool.assert_called_once_with(max_workers=3)
        groups, pty = fallback
        self.assertCountEqual([call.args[0] for call in run.call_args_list], [job[0] for job in [*groups, pty]])
        self.assertEqual(run.call_args.args[0], pty[0])

    def assert_cargo_only(self, targets, cargo=CARGO, *, inventory=None):
        groups, pty = self.plan(targets, cargo, inventory=inventory)
        commands = [cmd for cmd, _, _ in [*groups, pty]]
        self.assertEqual(commands[-1], cargo + ["--test", timer.PTY, "--", "--quiet"])
        declared = targets if inventory is None else inventory
        names = sorted({r["target"]["name"] for r in declared if r["target"]["kind"] == ["test"]} - {timer.PTY})
        selectors = [arg for name in names for arg in ("--test", name)]
        self.assertCountEqual(commands[:-1], [
            cargo + ["--lib", "--bins", "--examples", "--benches", "--", "--quiet"],
            cargo + selectors + ["--", "--quiet"],
        ])

    def test_ambiguous_missing_or_unsupported_artifacts_keep_all_suites_with_cargo(self):
        pty = self.targets[-1]
        for replacement in [
            [], [pty, pty], [dict(pty, profile={"test": False})],
            [dict(pty, executable=None)], [self.artifact("test", timer.PTY, "other")],
        ]:
            with self.subTest(pty=replacement):
                self.assert_cargo_only(self.targets[:-1] + replacement)
        for extra in [
            self.targets[2],
            dict(self.targets[1], executable=None),
            dict(self.artifact("bin", "orphan", "vapord"), profile={"test": False}),
            self.artifact("bench", "extra", "vapor-store"),
            self.artifact("unknown", "tool", "other"),
        ]:
            with self.subTest(extra=extra):
                self.assert_cargo_only([*self.targets, extra])
        Path(self.targets[1]["executable"]).unlink()
        self.assert_cargo_only(self.targets)

    def test_a_helper_cannot_double_as_a_test_or_disappear(self):
        unit = self.targets[7]
        path = self.target / "debug" / "vapor"
        alias = path.with_name("alias")
        alias.symlink_to(unit["executable"])
        linked = path.with_name("linked")
        linked.hardlink_to(unit["executable"])
        for binary in [unit["executable"], str(alias), str(linked), str(path), None]:
            helper = dict(unit, executable=binary, profile={"test": False})
            for ordered in [[helper, *self.targets], [*self.targets, helper]]:
                with self.subTest(binary=binary, helper_first=ordered[0] is helper):
                    self.assert_cargo_only(ordered)

    def test_dynamic_rust_libraries_use_the_cargo_environment(self):
        for key in ["RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS"]:
            with self.subTest(key=key), patch.dict(os.environ, {key: "-Cprefer-dynamic"}):
                self.assert_cargo_only(self.targets)

    def test_a_missing_warm_library_cannot_drop_the_package(self):
        for package in ["vapor-core", "vapor-store", "vapor-providers"]:
            with self.subTest(package=package):
                self.assert_cargo_only([
                    r for r in self.targets if r["target"]["kind"] != ["lib"]
                    or Path(r["manifest_path"]).parent.name != package
                ], inventory=self.targets)

    def test_missing_artifact_records_cannot_remove_a_target_from_the_timed_run(self):
        inventory = self.targets + [
            self.artifact("lib", "vapor_tui", "vapor-tui"),
            self.artifact("test", "native_helper", "vapord"),
            self.artifact("example", "qualify_session_reader", "vapord"),
            self.artifact("test", "onboarding", "vapor"),
        ]
        for missing in inventory:
            with self.subTest(name=missing["target"]["name"]):
                report = [r for r in inventory if r is not missing]
                self.assert_cargo_only(report, inventory=inventory)

    def test_incomplete_metadata_cannot_drop_an_observed_integration(self):
        for name in ["daemon_api", timer.PTY]:
            with self.subTest(name=name):
                inventory = [r for r in self.targets if r["target"]["name"] != name]
                with self.assertRaisesRegex(ValueError, "inventory"):
                    self.plan(self.targets, inventory=inventory)

    def test_metadata_must_describe_every_workspace_member(self):
        metadata = self.metadata(self.targets)
        reply = json.loads(metadata.stdout)
        reply["packages"] = [p for p in reply["packages"] if p["name"] != "vapord"]
        metadata.stdout = json.dumps(reply)
        with patch.object(timer.subprocess, "run", return_value=metadata):
            with self.assertRaisesRegex(ValueError, "inventory"):
                timer.workspace_targets(CARGO)

    def test_an_alias_for_the_workspace_matches_the_canonical_inventory(self):
        alias = self.root / "link"
        alias.symlink_to(self.crates, target_is_directory=True)
        records = []
        for item in self.targets:
            def alternate(path):
                return str(alias / Path(path).relative_to(self.crates))
            record = dict(item, manifest_path=alternate(item["manifest_path"]),
                          target=dict(item["target"], src_path=alternate(item["target"]["src_path"])))
            records.append(record)
        groups, pty = self.plan(records, inventory=self.targets)
        self.assertCountEqual([cmd[0] for cmd, _, _ in [*groups, pty]],
                              [r["executable"] for r in self.targets])

    def test_every_test_runs_in_the_ci_target_directory(self):
        custom = self.root / "ci-output"
        for record in self.targets:
            binary = Path(record["executable"])
            parent = custom / "debug/build" / binary.stem / "hash/out"
            parent.mkdir(parents=True)
            record["executable"] = str(binary.rename(parent / binary.name))
        with patch.dict(os.environ, {"CARGO_TARGET_DIR": str(custom)}):
            groups, pty = self.plan(self.targets)
        self.assertCountEqual([cmd[0] for cmd, _, _ in [*groups, pty]],
                              [r["executable"] for r in self.targets])

    def test_a_configured_runner_stays_with_cargo_without_reading_its_configuration(self):
        for root in [self.root / ".cargo", self.root / "caller" / ".cargo", self.root / "cargo"]:
            root.mkdir(parents=True, exist_ok=True)
            for name in ["config", "config.toml"]:
                with self.subTest(root=root.name, file=name):
                    config = root / name
                    config.write_text('[target.example]\nrunner = "test-runner"\n')
                    with patch.object(Path, "open", side_effect=AssertionError("read a local configuration")):
                        self.assert_cargo_only(self.targets)
                    config.unlink()

    def test_exclusions_and_build_scripts_do_not_turn_into_test_suites(self):
        inventory = self.targets + [
            self.artifact("test", "peers", "vapor-view-peers"),
            self.artifact("lib", "client", "vapor-client"),
            self.artifact("custom-build", "build-script-build", "vapor-core"),
        ]
        groups, pty = self.plan(self.targets, CARGO + ["--exclude=vapor-view-peers"], inventory=inventory)
        self.assertCountEqual([cmd[0] for cmd, _, _ in [*groups, pty]],
                              [r["executable"] for r in self.targets])

    def test_metadata_happens_before_timing_and_a_lookup_failure_cannot_publish(self):
        report, result = self.root / "artifacts", self.root / "ms"
        report.write_text("".join(json.dumps(r) + "\n" for r in [*self.targets, FINISHED]))
        argv = [str(SCRIPT), str(result), str(report), *CARGO[:-1]]
        with patch.object(sys, "argv", argv), patch.object(timer, "time") as clock, \
                patch.object(timer.subprocess, "run") as metadata, patch.object(timer, "run_suites") as run:
            metadata.return_value = timer.subprocess.CompletedProcess([], 1, stderr="private fixture")
            with self.assertRaisesRegex(ValueError, "Cargo could not list"):
                timer.main()
            clock.monotonic.assert_not_called()
            run.assert_not_called()
            self.assertFalse(result.exists())
            self.assertEqual(metadata.call_args.kwargs["stderr"], timer.subprocess.DEVNULL)
            self.assertIn("--no-deps", metadata.call_args.args[0])
            self.assertIn("--frozen", metadata.call_args.args[0])

            def inventory(*args, **kwargs):
                clock.monotonic.assert_not_called()
                return self.metadata(self.targets)

            metadata.side_effect = inventory
            clock.monotonic.side_effect = [40.0, 42.5]
            run.return_value = [(0, [])]
            with patch.object(sys, "stdout"):
                self.assertEqual(timer.main(), 0)
        self.assertEqual(result.read_text(), "2500")

    def test_a_spawn_error_does_not_print_cargo_configuration(self):
        cargo = CARGO + ["--config", "private-fixture-setting"]
        plan = self.plan(self.targets, cargo)
        with patch.object(timer, "run", side_effect=OSError("could not start")), \
                patch.object(sys, "stderr", io.StringIO()) as errors:
            result = timer.run_suites(*plan)
        self.assertTrue(all(code for code, _ in result))
        self.assertNotIn("private-fixture-setting", errors.getvalue())

    def test_a_spawn_error_does_not_skip_later_tests(self):
        calls = []

        def invoke(command, **kwargs):
            calls.append(command[0])
            if command[0] == self.targets[1]["executable"]:
                raise OSError("fixture did not start")
            return 0, []

        with patch.object(timer, "run", invoke), patch("sys.stderr"):
            results = timer.run_suites(*self.plan(self.targets))
        self.assertCountEqual(calls, [t["executable"] for t in self.targets])
        self.assertEqual(calls[-1], self.targets[-1]["executable"])
        self.assertEqual(sum(code != 0 for code, _ in results), 1)

    def test_runners_and_cross_targets_stay_with_cargo(self):
        for key in ["CARGO_BUILD_TARGET", "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER"]:
            with self.subTest(key=key), patch.dict(os.environ, {key: "configured"}):
                self.assert_cargo_only(self.targets)
        with patch.dict(os.environ, {"HOST": "native", "TARGET": "other"}):
            self.assert_cargo_only(self.targets)
        self.assert_cargo_only(self.targets, CARGO + ["--target", "other"])
        self.assert_cargo_only(self.targets, CARGO + ["--config=fixture"])
        cross = self.artifact("test", "cross", "vapor-core", folder=self.target / "other/debug/deps")
        self.assert_cargo_only([*self.targets, cross])

    def test_a_failed_child_cannot_publish_a_workspace_time(self):
        report = self.root / "artifacts"
        result = self.root / "ms"
        report.write_text("".join(json.dumps(r) + "\n" for r in [*self.targets, FINISHED]))
        argv = [str(SCRIPT), str(result), str(report), *CARGO[:-1]]
        with patch.object(sys, "argv", argv), patch.object(sys, "stdout"), \
                patch.object(timer, "test_temp_dir", return_value=(tempfile.TemporaryDirectory(), 4)), \
                patch.object(timer.subprocess, "run", return_value=self.metadata(self.targets)), \
                patch.object(timer, "run_suites", return_value=[(1, []), (0, [])]) as run:
            self.assertEqual(timer.main(), 1)
        self.assertEqual(run.call_count, 1)
        self.assertEqual(run.call_args.args, self.plan(self.targets, workers=4))
        self.assertEqual(run.call_args.kwargs["workers"], 4)
        env = run.call_args.kwargs["env"]
        self.assertEqual(env["TMPDIR"], env["TEMP"])
        self.assertEqual(env["TMPDIR"], env["TMP"])
        self.assertFalse(Path(env["TMPDIR"]).exists())
        self.assertFalse(result.exists())

    def test_leaked_temporary_entries_fail_the_run_and_are_cleaned_up(self):
        report = self.root / "artifacts"
        result = self.root / "ms"
        report.write_text("".join(json.dumps(r) + "\n" for r in [*self.targets, FINISHED]))
        argv = [str(SCRIPT), str(result), str(report), *CARGO[:-1]]
        seen_tmp = []

        def leak_in_temp(_groups, _pty, *, env=None, timeline=None, workers=3):
            tmp = Path(env["TMPDIR"])
            seen_tmp.append(tmp)
            (tmp / "leaked-dir").mkdir()
            (tmp / "leaked-file.db.session-views").write_text("x")
            return [(0, [])]

        with patch.object(sys, "argv", argv), patch.object(sys, "stdout"), \
                patch.object(sys, "stderr", io.StringIO()) as errors, \
                patch.object(timer.subprocess, "run", return_value=self.metadata(self.targets)), \
                patch.object(timer, "run_suites", side_effect=leak_in_temp):
            self.assertEqual(timer.main(), 1)
        self.assertFalse(result.exists())
        self.assertEqual(len(seen_tmp), 1)
        self.assertFalse(seen_tmp[0].exists())
        self.assertIn("left 2 entries", errors.getvalue())
        self.assertIn("leaked-dir", errors.getvalue())
        self.assertIn("leaked-file.db.session-views", errors.getvalue())

    def test_cleanup_error_still_reports_leaked_entries_and_fails(self):
        report = self.root / "artifacts"
        result = self.root / "ms"
        report.write_text("".join(json.dumps(r) + "\n" for r in [*self.targets, FINISHED]))
        argv = [str(SCRIPT), str(result), str(report), *CARGO[:-1]]
        scratch = self.root / "sticky-tmp"
        scratch.mkdir()

        class FailingTempDir:
            name = str(scratch)

            def cleanup(self):
                raise OSError("directory not empty")

        def leak_in_temp(_groups, _pty, *, env=None, timeline=None, workers=3):
            (Path(env["TMPDIR"]) / "stuck-dir").mkdir()
            return [(0, [])]

        with patch.object(sys, "argv", argv), patch.object(sys, "stdout"), \
                patch.object(sys, "stderr", io.StringIO()) as errors, \
                patch.object(timer, "test_temp_dir", return_value=(FailingTempDir(), 3)), \
                patch.object(timer.subprocess, "run", return_value=self.metadata(self.targets)), \
                patch.object(timer, "run_suites", side_effect=leak_in_temp):
            self.assertEqual(timer.main(), 1)
        self.assertFalse(result.exists())
        self.assertIn("left 1 entries", errors.getvalue())
        self.assertIn("stuck-dir", errors.getvalue())
        self.assertIn("could not remove temporary test directory", errors.getvalue())

    def test_hosted_scratch_requires_space_execution_and_no_override(self):
        fs = SimpleNamespace(f_frsize=4096, f_bavail=1024**2, f_flag=0)
        with patch.object(sys, "platform", "linux"), \
                patch.object(os, "access", return_value=True) as access, \
                patch.object(os, "ST_NOEXEC", 8, create=True), \
                patch.object(os, "statvfs", return_value=fs, create=True) as stat:
            self.assertIsNone(timer.hosted_scratch())
            os.environ["RUNNER_ENVIRONMENT"] = "github-hosted"
            self.assertEqual(timer.hosted_scratch(), "/dev/shm")
            with patch.dict(os.environ, {"TMPDIR": "/other"}):
                self.assertIsNone(timer.hosted_scratch())
            fs.f_flag = os.ST_NOEXEC
            self.assertIsNone(timer.hosted_scratch())
            fs.f_flag, fs.f_bavail = 0, 1024
            self.assertIsNone(timer.hosted_scratch())
            fs.f_bavail, access.return_value = 1024**2, False
            self.assertIsNone(timer.hosted_scratch())
            stat.side_effect = FileNotFoundError()
            self.assertIsNone(timer.hosted_scratch())

    def test_only_four_hosted_linux_cpus_using_ram_scratch_get_a_fourth_worker(self):
        fs = SimpleNamespace(f_frsize=4096, f_bavail=1024**2, f_flag=0)
        for platform, cpus, overrides, expected in [
            ("linux", 4, {}, 4),
            ("linux", 2, {}, 3),
            ("linux", 8, {}, 3),
            ("darwin", 4, {}, 3),
            ("linux", 4, {"RUNNER_ENVIRONMENT": "self-hosted"}, 3),
            ("linux", 4, {"TMPDIR": "/dev/shm"}, 3),
            ("linux", 4, {"RUST_TEST_THREADS": "5"}, 3),
        ]:
            env = {"RUNNER_ENVIRONMENT": "github-hosted", **overrides}
            with self.subTest(platform=platform, cpus=cpus, overrides=overrides), \
                    patch.dict(os.environ, env, clear=True), patch.object(sys, "platform", platform), \
                    patch.object(os, "cpu_count", return_value=cpus), patch.object(os, "access", return_value=True), \
                    patch.object(os, "ST_NOEXEC", 8, create=True), patch.object(os, "statvfs", return_value=fs, create=True), \
                    patch.object(tempfile, "gettempdir", return_value="/tmp"), patch.object(tempfile, "TemporaryDirectory"), \
                    patch.object(sys, "stdout"):
                self.assertEqual(timer.test_temp_dir()[1], expected)

    def test_sqlite_workers_share_cpus_only_for_the_warm_binary_run(self):
        sqlite = ["vapor-store unit tests", "vapord unit tests", "vapord test daemon_api"]
        other = ["vapor unit tests", None, "vapor test e2e_pty_rotation"]
        jobs = [([str(i)], None, label) for i, label in enumerate(sqlite + other)]
        for cpus, override, expected in [(4, {}, "2"), (1, {}, "1"), (4, {"RUST_TEST_THREADS": "3"}, "3")]:
            env = dict(override, TMPDIR="/example")
            with patch.object(os, "cpu_count", return_value=cpus), \
                    patch.object(timer, "run", return_value=(0, [])) as run:
                timer.run_suites(jobs[:-1], jobs[-1], env=env)
            self.assertEqual(run.call_count, len(jobs))
            self.assertEqual(env, dict(override, TMPDIR="/example"))
            for call in run.call_args_list:
                wanted = dict(env, RUST_TEST_THREADS=expected) if call.kwargs["label"] in sqlite else env
                self.assertEqual(call.kwargs["env"], wanted)

    def test_test_temp_dir_shortens_long_posix_temp_roots(self):
        long_root = "/var/folders/aa/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/T"
        with patch.object(timer.os, "name", "posix"), \
                patch.object(timer.os, "access", return_value=True), \
                patch.object(timer.tempfile, "gettempdir", return_value=long_root), \
                patch.object(timer.tempfile, "TemporaryDirectory") as make_dir:
            timer.test_temp_dir()
        make_dir.assert_called_once_with(prefix="vws-", dir="/tmp")

        with patch.object(timer.os, "name", "posix"), \
                patch.object(timer.os, "access", return_value=True), \
                patch.object(timer.tempfile, "gettempdir", return_value="/tmp"), \
                patch.object(timer.tempfile, "TemporaryDirectory") as make_dir:
            timer.test_temp_dir()
        make_dir.assert_called_once_with(prefix="vws-", dir=None)

        with patch.object(timer.os, "name", "posix"), \
                patch.object(timer.os, "access", return_value=False), \
                patch.object(timer.tempfile, "gettempdir", return_value=long_root), \
                patch.object(timer.tempfile, "TemporaryDirectory") as make_dir:
            timer.test_temp_dir()
        make_dir.assert_called_once_with(prefix="vws-", dir=None)

    def test_only_a_complete_successful_build_can_start_the_timer(self):
        def read(records):
            return timer.read_targets(map(json.dumps, records))

        self.assertEqual(read([*self.targets, FINISHED]), self.targets)
        helper = dict(self.targets[7], executable=None, profile={"test": False})
        self.assert_cargo_only(read([helper, *self.targets, FINISHED]))
        for records in [
            [], [FINISHED], self.targets, [*self.targets, dict(FINISHED, success=False)],
            [*self.targets, FINISHED, self.targets[0]],
        ]:
            with self.assertRaises(ValueError):
                read(records)


if __name__ == "__main__":
    unittest.main()
