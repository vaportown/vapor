# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Check coverage and failure propagation in the timed workspace run."""

import importlib.util
import unittest
from pathlib import Path
from unittest.mock import patch

SCRIPT = Path(__file__).with_name("time-workspace.py")
SPEC = importlib.util.spec_from_file_location("time_workspace", SCRIPT)
timer = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(timer)


def artifact(kind, name):
    return {
        "reason": "compiler-artifact",
        "manifest_path": str(timer.STORE / "Cargo.toml"),
        "target": {"name": name, "kind": [kind]},
        "profile": {"test": True},
        "executable": "/target/" + name,
    }


class WorkspaceTiming(unittest.TestCase):
    def setUp(self):
        self.targets = [
            artifact("lib", "vapor_store"),
            artifact("test", "sqlite_alloc"),
            artifact("test", "e2e_pty_rotation"),
        ]

    def test_store_runs_once_before_integrations_and_pty_runs_last(self):
        calls = []

        def invoke(command, **kwargs):
            calls.append(command)
            return (1 if command[0] == "/target/vapor_store" else 0, [])

        with patch.object(timer, "run", invoke):
            results = timer.run_suites(["cargo", "test", "--workspace"], self.targets)
        self.assertEqual(len(calls), 4)
        unit = next(cmd for cmd in calls if "--lib" in cmd)
        self.assertEqual(unit[unit.index("--exclude") + 1], "vapor-store")
        self.assertEqual(sum("sqlite_alloc" in cmd for cmd in calls), 1)
        self.assertGreater(next(i for i, cmd in enumerate(calls) if "sqlite_alloc" in cmd),
                        calls.index(["/target/vapor_store", "--quiet"]))
        self.assertIn("e2e_pty_rotation", calls[-1])
        self.assertEqual(sorted(code for code, _ in results), [0, 0, 0, 1])

    def test_missing_binary_or_new_store_target_keeps_full_cargo_selection(self):
        for targets in [self.targets[1:], self.targets + [artifact("bin", "extra")]]:
            with patch.object(timer, "run", return_value=(0, [])) as invoke:
                timer.run_suites(["cargo", "test", "--workspace"], targets)
            unit = next(call.args[0] for call in invoke.call_args_list if "--lib" in call.args[0])
            self.assertNotIn("--exclude", unit)


if __name__ == "__main__":
    unittest.main()
