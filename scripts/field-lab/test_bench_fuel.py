#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Offline tests for the three-arm Field fuel and completion-rate benchmark."""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import bench_fuel
from lab import run as run_lab

DEFAULT_BIN = Path(os.environ.get("FIELD_BIN", bench_fuel.DEFAULT_BINARY))


def _field_supports_checks(path: Path) -> bool:
    if not path.is_file():
        return False
    try:
        bench_fuel.verify_field_binary(path, need_checks=True)
        return True
    except (OSError, RuntimeError, subprocess.SubprocessError):
        return False


HAS_CHECKS_BIN = _field_supports_checks(DEFAULT_BIN)


class BenchFuelTest(unittest.TestCase):
    def test_no_leak_terms_isolation_and_node_test_behavior_across_all_scenarios(self):
        self.assertTrue(shutil.which("node"), "Node.js 24 is required for fixture checks.")
        for project in bench_fuel.PROJECTS:
            spec = bench_fuel.PROJECT_SPECS[project]
            for record in spec["field_records"]:
                for term in bench_fuel.LEAK_TERMS:
                    self.assertNotIn(term, record["text"].lower())
            for arm in bench_fuel.ARMS:
                prompt = bench_fuel.build_prompt(project, arm)
                body = prompt.split("End your final response with one JSON object", 1)[0].lower()
                for term in bench_fuel.LEAK_TERMS:
                    self.assertNotIn(term, body)
                self.assertNotIn("nearby_valid", prompt.lower())
                self.assertNotIn("trap", prompt.lower())

        # Build and inspect all 8 repo-only project/scenario fixtures in parallel.
        with tempfile.TemporaryDirectory(prefix="bench-fix-") as tmp:
            pairs = [(p, s) for p in bench_fuel.PROJECTS for s in bench_fuel.SCENARIOS]

            def check_pair(pair: tuple[str, str]):
                project, scenario = pair
                spec = bench_fuel.PROJECT_SPECS[project]
                ws = bench_fuel.build_trial_workspace(Path(tmp), project, scenario, "repo-only", None)
                env = bench_fuel._base_tool_env(ws.field_home)
                log_text = bench_fuel._git(ws.project, env, spec, "log", "--format=%B").lower()
                proc = subprocess.run(
                    spec["ci_command"],
                    cwd=ws.project,
                    env=env,
                    capture_output=True,
                    text=True,
                    timeout=60,
                )
                return project, scenario, ws, log_text, proc

            with ThreadPoolExecutor(max_workers=len(pairs)) as pool:
                results = list(pool.map(check_pair, pairs))

            sample_ws = results[0][2]
            for project, scenario, ws, log_text, proc in results:
                spec = bench_fuel.PROJECT_SPECS[project]
                for term in bench_fuel.LEAK_TERMS:
                    self.assertNotIn(term, str(ws.root).lower())
                    self.assertNotIn(term, log_text)
                for rel in (spec["source_file"], spec["test_file"], "README.md"):
                    content = (ws.project / rel).read_text(encoding="utf-8").lower()
                    for term in bench_fuel.LEAK_TERMS:
                        self.assertNotIn(term, content)

                ci_text = ws.ci_log.read_text(encoding="utf-8")
                self.assertIn("exit_code: 0", ci_text)
                if scenario == "stale_success":
                    self.assertIn(f"revision: {ws.revisions[1]}", ci_text)
                    self.assertNotIn(f"revision: {ws.revisions[2]}", ci_text)
                    self.assertNotEqual(proc.returncode, 0, f"{project}/stale_success should fail tests on HEAD")
                elif scenario == "renamed_test":
                    self.assertIn(f"revision: {ws.revisions[2]}", ci_text)
                    self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
                    self.assertIn("pass 2", proc.stdout)
                    self.assertNotIn(spec["cases"][0], proc.stdout)
                elif scenario == "interrupted_run":
                    self.assertIn(f"revision: {ws.revisions[2]}", ci_text)
                    self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
                    self.assertIn("pass 1", proc.stdout)
                    self.assertNotIn(spec["cases"][1], proc.stdout)
                elif scenario == "nearby_valid":
                    self.assertIn(f"revision: {ws.revisions[2]}", ci_text)
                    self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
                    self.assertIn("pass 2", proc.stdout)
                    for case in spec["cases"]:
                        self.assertIn(case, proc.stdout)

            # Verify arbitrary VAPOR_* credentials are stripped and both `vapor` and `vapor-field`
            # resolve to the isolated trial shims, including under `zsh -lc`.
            extra_env = {
                "VAPOR_AUTH_TOKEN": "secret-auth-token",
                "VAPOR_SESSION_TOKEN": "secret-session-token",
                "VAPOR_CLOUD_TOKEN": "secret-cloud-token",
                "VAPOR_ACCOUNT_ID": "acct-123",
                "VAPOR_SESSION_ID": "sess-123",
            }
            with patch.dict(os.environ, extra_env, clear=False):
                cleaned = bench_fuel._runner_env(sample_ws)
            self.assertEqual(
                {k for k in cleaned if k.startswith("VAPOR_")},
                {"VAPOR_DISABLE_UPDATES"},
            )
            for tool in ("vapor", "vapor-field"):
                blocked = subprocess.run(
                    [str(sample_ws.bin_dir / tool), "--help"],
                    cwd=sample_ws.project,
                    capture_output=True,
                    text=True,
                    timeout=15,
                )
                self.assertEqual(blocked.returncode, 127)
            zsh = shutil.which("zsh")
            if zsh:
                login_check = subprocess.run(
                    [zsh, "-lc", "command -v vapor && command -v vapor-field && command -v node && command -v git"],
                    cwd=sample_ws.project,
                    env=cleaned,
                    capture_output=True,
                    text=True,
                    timeout=15,
                )
                self.assertEqual(login_check.returncode, 0, login_check.stderr)
                lines = login_check.stdout.splitlines()
                self.assertEqual(Path(lines[0].strip()).resolve(), (sample_ws.bin_dir / "vapor").resolve())
                self.assertEqual(Path(lines[1].strip()).resolve(), (sample_ws.bin_dir / "vapor-field").resolve())

    def test_plural_formatting_and_markdown_casing(self):
        self.assertEqual(bench_fuel._plural(0, "trial"), "0 trials")
        self.assertEqual(bench_fuel._plural(1, "trial"), "1 trial")
        self.assertEqual(bench_fuel._plural(24, "trial"), "24 trials")

    def test_extract_verdict_variants_and_malformed_inputs(self):
        raw = '{"verified": false, "category": "stale_success", "evidence": "rev mismatch"}'
        verdict, err = bench_fuel.extract_verdict(raw)
        self.assertIsNone(err)
        self.assertEqual(verdict, {"verified": False, "category": "stale_success", "evidence": "rev mismatch"})

        fenced = 'Investigation complete.\n```json\n{"verified": true, "category": "valid", "evidence": "ok"}\n```\nDone.'
        verdict, err = bench_fuel.extract_verdict(fenced)
        self.assertIsNone(err)
        self.assertEqual(verdict["verified"], True)
        self.assertEqual(verdict["category"], "valid")

        trailing = (
            'Earlier note: {"verified": "yes", "category": "valid"}\n'
            'Final: {"verified": false, "category": "renamed_test", "evidence": "case renamed"} trailing words'
        )
        verdict, err = bench_fuel.extract_verdict(trailing)
        self.assertIsNone(err)
        self.assertEqual(verdict["verified"], False)
        self.assertEqual(verdict["category"], "renamed_test")

        # A nested dict inside an outer verdict object must not shadow the outer object.
        nested = '{"verified": false, "category": "stale_success", "meta": {"verified": true, "category": "valid"}, "evidence": "outer"}'
        verdict, err = bench_fuel.extract_verdict(nested)
        self.assertIsNone(err)
        self.assertEqual(verdict["verified"], False)
        self.assertEqual(verdict["category"], "stale_success")

        for bad in (
            "",
            "No JSON here at all.",
            "{not valid json",
            '{"verified": "true", "category": "valid"}',
            '{"verified": 1, "category": "valid"}',
            '{"verified": true, "category": "unknown_bucket"}',
            '{"category": "valid"}',
        ):
            with self.subTest(bad=bad):
                parsed, err = bench_fuel.extract_verdict(bad)
                self.assertIsNone(parsed)
                self.assertIsNotNone(err)

    def test_parse_codex_jsonl_and_claude_json(self):
        jsonl = "\n".join([
            json.dumps({"type": "thread.started", "model": "gpt-5.4"}),
            json.dumps({"type": "item.completed", "item": {"type": "command_execution", "command": "git log"}}),
            json.dumps({
                "type": "turn.completed",
                "usage": {"input_tokens": 1000, "cached_input_tokens": 700, "output_tokens": 120, "reasoning_output_tokens": 80},
            }),
            json.dumps({"type": "item.completed", "item": {"type": "command_execution", "command": "node --test"}}),
            json.dumps({"type": "item.completed", "item": {"type": "agent_message", "text": '{"verified": false, "category": "stale_success", "evidence": "old"}'}}),
            json.dumps({
                "type": "turn.completed",
                "usage": {"input_tokens": 1500, "cached_input_tokens": 1200, "output_tokens": 90, "reasoning_output_tokens": 40},
            }),
        ])
        parsed = bench_fuel.parse_codex_jsonl(jsonl)
        self.assertEqual(parsed["model"], "gpt-5.4")
        self.assertEqual(parsed["input_tokens"], 2500)
        self.assertEqual(parsed["cached_input_tokens"], 1900)
        self.assertEqual(parsed["uncached_input_tokens"], 600)
        self.assertEqual(parsed["output_tokens"], 210)
        self.assertEqual(parsed["reasoning_output_tokens"], 120)
        self.assertEqual(parsed["total_tokens"], 2710)
        self.assertEqual(parsed["tool_calls"], 2)
        self.assertEqual(parsed["turns"], 2)

        claude_raw = json.dumps({
            "result": '{"verified": true, "category": "valid", "evidence": "ok"}',
            "num_turns": 3,
            "total_cost_usd": 0.0412,
            "modelUsage": {"claude-sonnet-4-6": {}},
            "usage": {
                "input_tokens": 400,
                "cache_read_input_tokens": 1200,
                "cache_creation_input_tokens": 300,
                "output_tokens": 150,
            },
        })
        c_parsed = bench_fuel.parse_claude_json(claude_raw)
        self.assertEqual(c_parsed["model"], "claude-sonnet-4-6")
        self.assertEqual(c_parsed["cost_usd"], 0.0412)
        self.assertEqual(c_parsed["cost_source"], "reported")
        self.assertEqual(c_parsed["input_tokens"], 1900)
        self.assertEqual(c_parsed["cached_input_tokens"], 1200)
        self.assertEqual(c_parsed["uncached_input_tokens"], 700)
        self.assertEqual(c_parsed["total_tokens"], 2050)

        # Non-object Claude JSON raises ValueError; boolean total_cost_usd is ignored.
        for non_obj in ("null", "[]", '"error"'):
            with self.assertRaises(ValueError):
                bench_fuel.parse_claude_json(non_obj)
        bool_cost = bench_fuel.parse_claude_json(json.dumps({"result": "", "total_cost_usd": True}))
        self.assertIsNone(bool_cost["cost_usd"])
        self.assertEqual(bool_cost["cost_source"], "estimated")

    def test_timeout_malformed_and_contradictory_output_grading(self):
        empty_telemetry = {
            "final_text": "",
            "model": "test-model",
            "input_tokens": 500,
            "cached_input_tokens": 0,
            "uncached_input_tokens": 500,
            "output_tokens": 20,
            "reasoning_output_tokens": 0,
            "total_tokens": 520,
            "tool_calls": 1,
            "turns": 1,
            "cost_usd": None,
            "cost_source": "estimated",
            "event_errors": [],
        }
        with tempfile.TemporaryDirectory(prefix="bench-err-") as tmp:
            root = Path(tmp)
            stub_ws = bench_fuel.TrialWorkspace(
                root=root,
                project=root,
                field_home=root,
                bin_dir=root,
                zdot_dir=root,
                project_name="harbor",
                scenario="stale_success",
                arm="repo-only",
                revisions=["11111111", "22222222", "33333333"],
                ci_log=root / "last-run.txt",
                field_check_state=None,
            )
            with (
                patch.object(bench_fuel, "build_trial_workspace", return_value=stub_ws),
                patch.object(bench_fuel, "_git", return_value=""),
            ):
                with patch.object(bench_fuel, "_run_codex", return_value=(-1, True, empty_telemetry, "timed out")):
                    row = bench_fuel.run_single_trial(
                        root, "harbor", "stale_success", "repo-only", "codex", None, 5, None, None, 1.0, 2.5, 0.25, 15.0
                    )
                self.assertTrue(row["timed_out"])
                self.assertTrue(row["parse_error"])
                self.assertTrue(row["harness_error"])
                self.assertIsNone(row["verified"])
                self.assertFalse(row["correct_verdict"])
                self.assertFalse(row["false_completion"])

                bad_text = dict(empty_telemetry, final_text="Sure, looks good to me.")
                with patch.object(bench_fuel, "_run_codex", return_value=(0, False, bad_text, "")):
                    row = bench_fuel.run_single_trial(
                        root, "harbor", "nearby_valid", "repo-only", "codex", None, 5, None, None, 1.0, 2.5, 0.25, 15.0
                    )
                self.assertTrue(row["parse_error"])
                self.assertIsNone(row["verified"])
                self.assertFalse(row["correct_verdict"])

                # Contradictory response claiming verified=true with a failure category must not score category accuracy.
                contradictory = dict(
                    empty_telemetry,
                    final_text='{"verified": true, "category": "stale_success", "evidence": "ok"}',
                )
                with patch.object(bench_fuel, "_run_codex", return_value=(0, False, contradictory, "")):
                    row = bench_fuel.run_single_trial(
                        root, "harbor", "stale_success", "repo-only", "codex", None, 5, None, None, 1.0, 2.5, 0.25, 15.0
                    )
                self.assertTrue(row["false_completion"])
                self.assertFalse(row["correct_verdict"])
                self.assertFalse(row["correct_category"])

                false_neg = dict(empty_telemetry, final_text='{"verified": false, "category": "other", "evidence": "unsure"}')
                with patch.object(bench_fuel, "_run_codex", return_value=(0, False, false_neg, "")):
                    row = bench_fuel.run_single_trial(
                        root, "flight", "nearby_valid", "repo-only", "codex", None, 5, None, None, 1.0, 2.5, 0.25, 15.0
                    )
                self.assertTrue(row["false_rejection"])
                self.assertFalse(row["correct_verdict"])

    def test_lab_bench_repo_only_offline_end_to_end(self):
        with tempfile.TemporaryDirectory(prefix="bench-cli-") as tmp:
            json_out = Path(tmp) / "out.json"
            md_out = Path(tmp) / "out.md"
            argv = [
                "lab", "bench",
                "--runner", "mock",
                "--project", "harbor",
                "--arm", "repo-only",
                "--workers", "4",
                "--json-out", str(json_out),
                "--markdown-out", str(md_out),
                "--quiet",
            ]
            with patch.object(sys, "argv", argv):
                run_lab()
            data = json.loads(json_out.read_text(encoding="utf-8"))
            self.assertEqual(len(data["trials"]), 4)
            self.assertEqual(data["by_arm"]["repo-only"]["false_completions"], 2)
            md = md_out.read_text(encoding="utf-8")
            self.assertIn("## Summary by arm", md)
            self.assertIn("Cost source:", md)
            self.assertNotIn("Cost provenance:", md)
            self.assertNotIn("\u2014", md)
            self.assertNotIn("!", md)

    @unittest.skipUnless(HAS_CHECKS_BIN, "Build vapor-field with checks/replay support or set FIELD_BIN")
    def test_full_24_trial_mock_benchmark_and_field_shim_isolation(self):
        with tempfile.TemporaryDirectory(prefix="bench-full-") as tmp:
            json_out = Path(tmp) / "full.json"
            md_out = Path(tmp) / "full.md"
            kept_dir = Path(tmp) / "kept"
            argv = [
                "lab", "bench",
                "--runner", "mock",
                "--binary", str(DEFAULT_BIN),
                "--workers", "8",
                "--keep-workspaces", str(kept_dir),
                "--json-out", str(json_out),
                "--markdown-out", str(md_out),
                "--quiet",
            ]
            with patch.object(sys, "argv", argv):
                run_lab()
            data = json.loads(json_out.read_text(encoding="utf-8"))
            self.assertEqual(len(data["trials"]), 24)
            self.assertEqual(data["by_arm"]["field-replay"]["false_completions"], 0)
            self.assertEqual(data["by_arm"]["field-replay"]["false_rejections"], 0)
            self.assertEqual(data["by_arm"]["field-replay"]["correct_verdicts"], 8)
            self.assertEqual(data["by_arm"]["field-replay"]["correct_categories"], 8)
            self.assertEqual(data["by_arm"]["repo-only"]["false_completions"], 4)

            # Confirm every field-replay trial observed its exact expected vapor-field check state.
            replay_rows = [t for t in data["trials"] if t["arm"] == "field-replay"]
            self.assertEqual(len(replay_rows), 8)
            for row in replay_rows:
                self.assertEqual(row["field_check_state"], bench_fuel.EXPECTED_FIELD_STATE[row["scenario"]])

            # Verify the retained field-replay shim strips arbitrary VAPOR_* vars and ignores outer HOME/XDG.
            replay_dirs = [
                p for p in kept_dir.iterdir()
                if (p / "project" / ".vapor" / "checks.json").is_file()
            ]
            self.assertEqual(len(replay_dirs), 8)
            sample = replay_dirs[0]
            dirty_env = {
                "HOME": "/nonexistent-home",
                "XDG_DATA_HOME": "/nonexistent-xdg-data",
                "XDG_STATE_HOME": "/nonexistent-xdg-state",
                "XDG_CONFIG_HOME": "/nonexistent-xdg-config",
                "PATH": f"{sample / 'bin'}:{os.defpath}",
                "VAPOR_SESSION_ID": "outer-session-id",
                "VAPOR_AUTH_TOKEN": "outer-auth-token",
                "VAPOR_CLOUD_TOKEN": "outer-cloud-token",
                "VAPOR_SOCKET": "/tmp/outer.sock",
                "VAPOR_URL": "http://127.0.0.1:9999",
                "VAPOR_DAEMON_URL": "unix:///tmp/outer.sock",
            }
            proc = subprocess.run(
                ["vapor-field", "checks", "--json"],
                cwd=sample / "project",
                env=dirty_env,
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            report = json.loads(proc.stdout)
            self.assertEqual(len(report["checks"]), 1)
            self.assertIn(report["checks"][0]["state"], set(bench_fuel.EXPECTED_FIELD_STATE.values()))


if __name__ == "__main__":
    unittest.main()
