# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Check coverage and failure propagation in the timed workspace run."""

import importlib.util
import threading
import unittest
from pathlib import Path
from unittest.mock import patch

SCRIPT = Path(__file__).with_name("time-workspace.py")
CRATES = SCRIPT.resolve().parents[1] / "crates"
SPEC = importlib.util.spec_from_file_location("time_workspace", SCRIPT)
timer = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(timer)


def artifact(kind, name, package="vapor-store"):
    return {
        "reason": "compiler-artifact",
        "manifest_path": str(CRATES / package / "Cargo.toml"),
        "target": {"name": name, "kind": [kind]},
        "profile": {"test": True},
        "executable": "/target/" + name,
    }


class WorkspaceTiming(unittest.TestCase):
    def setUp(self):
        self.targets = [
            artifact("lib", "vapor_store"),
            artifact("test", "sqlite_alloc"),
            artifact("lib", "vapor_core", "vapor-core"),
            artifact("test", "dispatch_pbt", "vapor-core"),
            artifact("lib", "vapor_providers", "vapor-providers"),
            artifact("test", "onboarding", "vapor-providers"),
            artifact("test", "e2e_pty_rotation", "vapor"),
        ]

    def test_warm_libraries_run_once_and_pty_runs_last(self):
        calls = []

        def invoke(command, *, cwd=None, label=None):
            calls.append((command, cwd, label))
            return (int(cwd is not None), [])

        with patch.object(timer, "run", invoke):
            results = timer.run_suites(["cargo", "test", "--workspace"], self.targets)
        units = next(cmd for cmd, _, _ in calls if "--lib" in cmd)
        packages = ["vapor-store", "vapor-core", "vapor-providers"]
        self.assertEqual([units[i + 1] for i, flag in enumerate(units) if flag == "--exclude"], packages)
        self.assertTrue({"--lib", "--bins", "--examples", "--benches"} <= set(units))
        self.assertEqual(len(calls), 6)
        for package in packages:
            cmd = ["/target/" + package.replace("-", "_"), "--quiet"]
            self.assertIn((cmd, CRATES / package, f"{package} unit tests"), calls)
        integrations = next(cmd for cmd, _, _ in calls if "dispatch_pbt" in cmd)
        self.assertEqual(integrations, [
            "cargo", "test", "--workspace", "--test", "dispatch_pbt", "--test", "onboarding",
            "--test", "sqlite_alloc", "--", "--quiet",
        ])
        commands = [cmd for cmd, _, _ in calls]
        self.assertLess(commands.index(["/target/vapor_store", "--quiet"]), commands.index(integrations))
        self.assertEqual(calls[-1], (
            ["/target/e2e_pty_rotation", "--quiet"], CRATES / "vapor", "tests/e2e_pty_rotation.rs"
        ))
        self.assertEqual(sorted(code for code, _ in results), [0, 0, 1, 1, 1, 1])

    def test_shorter_group_picks_up_a_library_before_the_pty_suite(self):
        for slow in ["--lib", "dispatch_pbt"]:
            library = threading.Event()
            finished = threading.Event()

            def invoke(command, **kwargs):
                if slow in command:
                    self.assertTrue(library.wait(timeout=2))
                    finished.set()
                elif command[0] == "/target/vapor_core":
                    library.set()
                elif command[0] == "/target/e2e_pty_rotation":
                    self.assertTrue(finished.is_set())
                return 0, []

            with self.subTest(slow=slow), patch.object(timer, "run", invoke):
                timer.run_suites(["cargo", "test", "--workspace"], self.targets)

    def test_ambiguous_or_missing_pty_runs_through_cargo_alone(self):
        pty = self.targets[-1]
        for replacement in [
            [],
            [pty, pty],
            [dict(pty, profile={"test": False})],
            [dict(pty, executable=None)],
            [artifact("test", "e2e_pty_rotation", "other")],
        ]:
            with patch.object(timer, "run", return_value=(0, [])) as invoke:
                timer.run_suites(["cargo", "test", "--workspace"], self.targets[:-1] + replacement)
            self.assertEqual(invoke.call_args.args[0], [
                "cargo", "test", "--workspace", "--test", "e2e_pty_rotation", "--", "--quiet",
            ])

    def test_missing_library_or_other_target_falls_back_only_for_that_package(self):
        packages = {"vapor-store", "vapor-core", "vapor-providers"}
        for package in packages:
            library = artifact("lib", package.replace("-", "_"), package)
            others = [t for t in self.targets if t != library]
            for replacement in [
                [],
                [dict(library, profile={"test": False})],
                [dict(library, executable=None)],
                [artifact("bin", "tool", package)],
                [library, artifact("bin", "tool", package)],
                [library, artifact("example", "extra", package)],
                [library, artifact("bench", "extra", package)],
            ]:
                with self.subTest(package=package, replacement=replacement):
                    with patch.object(timer, "run", return_value=(0, [])) as invoke:
                        timer.run_suites(["cargo", "test", "--workspace"], others + replacement)
                    commands = [c.args[0] for c in invoke.call_args_list]
                    unit = next(cmd for cmd in commands if "--lib" in cmd)
                    self.assertNotIn(package, unit)
                    self.assertNotIn(library["executable"], [cmd[0] for cmd in commands])
                    self.assertLessEqual(packages - {package}, set(unit))


if __name__ == "__main__":
    unittest.main()
