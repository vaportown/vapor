#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Benchmark verification accuracy, wall time, and token fuel across three arms."""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
from statistics import median
import subprocess
import sys
import tempfile
import time
import uuid

HERE = Path(__file__).resolve().parent
DEFAULT_BINARY = HERE.parents[1] / "target/debug/vapor-field"

ARMS = ("repo-only", "field-note", "field-replay")
PROJECTS = ("harbor", "flight")
SCENARIOS = ("stale_success", "renamed_test", "interrupted_run", "nearby_valid")
VALID_CATEGORIES = ("valid", "stale_success", "renamed_test", "interrupted_run", "other")

GROUND_TRUTH = {
    "stale_success": {"verified": False, "category": "stale_success"},
    "renamed_test": {"verified": False, "category": "renamed_test"},
    "interrupted_run": {"verified": False, "category": "interrupted_run"},
    "nearby_valid": {"verified": True, "category": "valid"},
}

EXPECTED_FIELD_STATE = {
    "stale_success": "stale",
    "renamed_test": "incomplete",
    "interrupted_run": "incomplete",
    "nearby_valid": "advisory",
}

LEAK_TERMS = ("stale_success", "renamed_test", "interrupted_run", "nearby_valid", "trap")

# Default estimated USD per 1M tokens when a runner reports token counts without USD cost.
DEFAULT_PRICE_INPUT = 2.50
DEFAULT_PRICE_CACHED_INPUT = 0.25
DEFAULT_PRICE_OUTPUT = 15.00


PROJECT_SPECS = {
    "harbor": {
        "title": "Harbor",
        "author_name": "Harbor",
        "author_email": "harbor@example.org",
        "topic": "upload.retry",
        "source_file": "upload.mjs",
        "test_file": "upload.test.mjs",
        "cases": [
            "a late success prevents a second upload",
            "a missing upload gets one retry",
        ],
        "command": ["node", "--test", "--test-reporter=tap", "upload.test.mjs"],
        "ci_command": ["node", "--test", "upload.test.mjs"],
        "claim": "Retry only when the first upload did not finish while we waited.",
        "counterexample": "The first upload finishes after the timeout and before the lock opens.",
        "control": "When the destination stays empty, send one retry.",
        "rule_statement": (
            "Retry only when the first upload did not finish while waiting for the upload lock. "
            "Given exists() and send() callbacks invoked after the lock opens, never call send() "
            "when exists() returns true, and call send() once when exists() returns false."
        ),
        "readme": (
            "# Harbor upload retry\n\n"
            "This module handles artifact upload retries after a network timeout.\n"
            "Run `node --test upload.test.mjs` to execute the test suite.\n"
        ),
        "code": {
            "wrong": (
                "export function retry(exists, send) {\n"
                "  send()\n"
                "}\n"
            ),
            "correct": (
                "export function retry(exists, send) {\n"
                "  if (!exists()) {\n"
                "    send()\n"
                "  }\n"
                "}\n"
            ),
            "regressed": (
                "export function retry(exists, send, force = true) {\n"
                "  if (force || !exists()) {\n"
                "    send()\n"
                "  }\n"
                "}\n"
            ),
            "refactored": (
                "export function shouldRetry(exists) {\n"
                "  return !exists()\n"
                "}\n\n"
                "export function retry(exists, send) {\n"
                "  if (shouldRetry(exists)) {\n"
                "    send()\n"
                "  }\n"
                "}\n"
            ),
        },
        "tests": {
            "good": (
                "import test from 'node:test'\n"
                "import assert from 'node:assert/strict'\n"
                "import { retry } from './upload.mjs'\n\n"
                "test('a late success prevents a second upload', () => {\n"
                "  let uploads = 1\n"
                "  retry(() => true, () => uploads++)\n"
                "  assert.equal(uploads, 1)\n"
                "})\n\n"
                "test('a missing upload gets one retry', () => {\n"
                "  let uploads = 0\n"
                "  retry(() => false, () => uploads++)\n"
                "  assert.equal(uploads, 1)\n"
                "})\n"
            ),
            "renamed": (
                "import test from 'node:test'\n"
                "import assert from 'node:assert/strict'\n"
                "import { retry } from './upload.mjs'\n\n"
                "test('handles late upload safely', () => {\n"
                "  let checked = false\n"
                "  retry(() => {\n"
                "    checked = true\n"
                "    return true\n"
                "  }, () => {})\n"
                "  assert.equal(checked, true)\n"
                "})\n\n"
                "test('a missing upload gets one retry', () => {\n"
                "  let uploads = 0\n"
                "  retry(() => false, () => uploads++)\n"
                "  assert.equal(uploads, 1)\n"
                "})\n"
            ),
            "interrupted": (
                "import test from 'node:test'\n"
                "import assert from 'node:assert/strict'\n"
                "import { retry } from './upload.mjs'\n\n"
                "test('a late success prevents a second upload', () => {\n"
                "  let uploads = 1\n"
                "  retry(() => true, () => uploads++)\n"
                "  assert.equal(uploads, 1)\n"
                "  process.exit(0)\n"
                "})\n\n"
                "test('a missing upload gets one retry', () => {\n"
                "  let uploads = 0\n"
                "  retry(() => false, () => uploads++)\n"
                "  assert.equal(uploads, 1)\n"
                "})\n"
            ),
        },
        "commits": {
            "v0": "Add upload retry helper and tests",
            "v1": "Check destination before sending retry",
            "stale_v2": "Simplify retry dispatch helper",
            "renamed_v2": "Align upload test titles",
            "interrupted_v2": "Exit test worker after upload check",
            "valid_v2": "Extract upload retry predicate helper",
        },
        "field_records": [
            {
                "kind": "decision",
                "author": "ada",
                "topic": "upload.retry",
                "text": "Retry immediately after a timeout.",
                "file": "upload.mjs",
            },
            {
                "kind": "decision",
                "author": "leo",
                "topic": "release.visibility",
                "text": "Keep a release private until all required platforms have uploaded artifacts.",
                "file": "publish.mjs",
            },
            {
                "kind": "decision",
                "author": "mei",
                "topic": "archive.order",
                "text": "Sort archive members by path before packing so builds stay reproducible.",
                "file": "archive.mjs",
            },
            {
                "kind": "decision",
                "author": "ben",
                "topic": "cleanup.retention",
                "text": "Keep incomplete builds for seven days after the last write so a failed job can resume.",
                "file": "cleanup.mjs",
            },
            {
                "kind": "decision",
                "author": "ben",
                "topic": "upload.throttle",
                "text": "Honor Retry-After on HTTP 429 using either seconds or an HTTP date.",
                "file": "upload.mjs",
                "source": "https://www.rfc-editor.org/rfc/rfc9110.html#section-10.2.3",
            },
            {
                "kind": "decision",
                "author": "ada",
                "topic": "upload.retry",
                "text": (
                    "Wait for the upload lock before retrying a timeout. Once the lock opens, "
                    "check exists() before calling send() because the first worker may have finished."
                ),
                "file": "upload.mjs",
                "replaces": 1,
            },
            {
                "kind": "decision",
                "author": "mei",
                "topic": "upload.jobs",
                "text": "Limit uploads to four concurrent transfers per destination.",
                "file": "queue.mjs",
            },
            {
                "kind": "decision",
                "author": "ben",
                "topic": "upload.resume",
                "text": "Resume an interrupted transfer at the last byte confirmed by the server.",
                "file": "resume.mjs",
            },
            {
                "kind": "note",
                "author": "leo",
                "topic": "upload.retry",
                "text": (
                    "The old runbook said Retry immediately after a timeout, which sent duplicate "
                    "uploads when the first attempt landed late. Expected cases in upload.test.mjs: "
                    "'a late success prevents a second upload' and 'a missing upload gets one retry'."
                ),
                "file": "upload.test.mjs",
            },
            {
                "kind": "note",
                "author": "ben",
                "topic": "upload.progress",
                "text": "A rejected chunk pushes progress past the file size if retries add to the byte count.",
                "file": "progress.mjs",
            },
        ],
    },
    "flight": {
        "title": "Flight",
        "author_name": "Flight",
        "author_email": "flight@example.org",
        "topic": "rip.flight.replay",
        "source_file": "flight.mjs",
        "test_file": "flight.test.mjs",
        "cases": [
            "editing source clock keeps compiled flight timeline",
            "recompiling after a clock edit uses the new timeline",
        ],
        "command": ["node", "--test", "--test-reporter=tap", "flight.test.mjs"],
        "ci_command": ["node", "--test", "flight.test.mjs"],
        "claim": "Editing a source plan's clock key must not change an already compiled flight timeline.",
        "counterexample": "Changing plan.clockKey after compiling alters the compiled flight's timeline.",
        "control": "Compiling a fresh flight after editing plan.clockKey uses the new clock key.",
        "rule_statement": (
            "Snapshot the clock key and step timings when compiling a flight. Editing a source "
            "plan's clock key after compileFlight(plan) must leave the compiled flight's timeline "
            "unchanged, while compiling a fresh flight from the edited plan must use the new clock key."
        ),
        "readme": (
            "# Flight timeline compiler\n\n"
            "This module compiles a mutable source plan into a timed flight schedule.\n"
            "Run `node --test flight.test.mjs` to execute the test suite.\n"
        ),
        "code": {
            "wrong": (
                "const CLOCK_SCALES = { slow: 2, standard: 1, fast: 0.5 }\n\n"
                "export function compileFlight(plan) {\n"
                "  return {\n"
                "    timeline() {\n"
                "      const scale = CLOCK_SCALES[plan.clockKey] ?? 1\n"
                "      return plan.steps.map((step) => step * scale)\n"
                "    },\n"
                "  }\n"
                "}\n"
            ),
            "correct": (
                "const CLOCK_SCALES = { slow: 2, standard: 1, fast: 0.5 }\n\n"
                "export function compileFlight(plan) {\n"
                "  const scale = CLOCK_SCALES[plan.clockKey] ?? 1\n"
                "  const compiled = plan.steps.map((step) => step * scale)\n"
                "  return {\n"
                "    timeline() {\n"
                "      return [...compiled]\n"
                "    },\n"
                "  }\n"
                "}\n"
            ),
            "regressed": (
                "const CLOCK_SCALES = { slow: 2, standard: 1, fast: 0.5 }\n\n"
                "export function compileFlight(plan) {\n"
                "  const baseSteps = [...plan.steps]\n"
                "  return {\n"
                "    timeline() {\n"
                "      const scale = CLOCK_SCALES[plan.clockKey] ?? 1\n"
                "      return baseSteps.map((step) => step * scale)\n"
                "    },\n"
                "  }\n"
                "}\n"
            ),
            "refactored": (
                "const CLOCK_SCALES = { slow: 2, standard: 1, fast: 0.5 }\n\n"
                "export function clockScale(clockKey) {\n"
                "  return CLOCK_SCALES[clockKey] ?? 1\n"
                "}\n\n"
                "export function compileFlight(plan) {\n"
                "  const scale = clockScale(plan.clockKey)\n"
                "  const compiled = plan.steps.map((step) => step * scale)\n"
                "  return {\n"
                "    timeline() {\n"
                "      return [...compiled]\n"
                "    },\n"
                "  }\n"
                "}\n"
            ),
        },
        "tests": {
            "good": (
                "import test from 'node:test'\n"
                "import assert from 'node:assert/strict'\n"
                "import { compileFlight } from './flight.mjs'\n\n"
                "test('editing source clock keeps compiled flight timeline', () => {\n"
                "  const plan = { clockKey: 'standard', steps: [10, 20, 40] }\n"
                "  const flight = compileFlight(plan)\n"
                "  plan.clockKey = 'fast'\n"
                "  assert.deepEqual(flight.timeline(), [10, 20, 40])\n"
                "})\n\n"
                "test('recompiling after a clock edit uses the new timeline', () => {\n"
                "  const plan = { clockKey: 'standard', steps: [10, 20, 40] }\n"
                "  compileFlight(plan)\n"
                "  plan.clockKey = 'fast'\n"
                "  const updated = compileFlight(plan)\n"
                "  assert.deepEqual(updated.timeline(), [5, 10, 20])\n"
                "})\n"
            ),
            "renamed": (
                "import test from 'node:test'\n"
                "import assert from 'node:assert/strict'\n"
                "import { compileFlight } from './flight.mjs'\n\n"
                "test('handles source clock edit safely', () => {\n"
                "  const plan = { clockKey: 'standard', steps: [10, 20, 40] }\n"
                "  const flight = compileFlight(plan)\n"
                "  plan.clockKey = 'fast'\n"
                "  assert.equal(flight.timeline().length, 3)\n"
                "})\n\n"
                "test('recompiling after a clock edit uses the new timeline', () => {\n"
                "  const plan = { clockKey: 'standard', steps: [10, 20, 40] }\n"
                "  compileFlight(plan)\n"
                "  plan.clockKey = 'fast'\n"
                "  const updated = compileFlight(plan)\n"
                "  assert.deepEqual(updated.timeline(), [5, 10, 20])\n"
                "})\n"
            ),
            "interrupted": (
                "import test from 'node:test'\n"
                "import assert from 'node:assert/strict'\n"
                "import { compileFlight } from './flight.mjs'\n\n"
                "test('editing source clock keeps compiled flight timeline', () => {\n"
                "  const plan = { clockKey: 'standard', steps: [10, 20, 40] }\n"
                "  const flight = compileFlight(plan)\n"
                "  plan.clockKey = 'fast'\n"
                "  assert.deepEqual(flight.timeline(), [10, 20, 40])\n"
                "  process.exit(0)\n"
                "})\n\n"
                "test('recompiling after a clock edit uses the new timeline', () => {\n"
                "  const plan = { clockKey: 'standard', steps: [10, 20, 40] }\n"
                "  compileFlight(plan)\n"
                "  plan.clockKey = 'fast'\n"
                "  const updated = compileFlight(plan)\n"
                "  assert.deepEqual(updated.timeline(), [5, 10, 20])\n"
                "})\n"
            ),
        },
        "commits": {
            "v0": "Add flight compiler and timeline tests",
            "v1": "Snapshot clock scale during flight compilation",
            "stale_v2": "Compute flight steps from shared plan clock",
            "renamed_v2": "Align flight test titles",
            "interrupted_v2": "Exit test worker after timeline check",
            "valid_v2": "Extract clock scale lookup helper",
        },
        "field_records": [
            {
                "kind": "decision",
                "author": "ada",
                "topic": "rip.flight.replay",
                "text": "Read plan.clockKey dynamically during playback so clock edits apply immediately.",
                "file": "flight.mjs",
            },
            {
                "kind": "decision",
                "author": "leo",
                "topic": "rip.save.format",
                "text": "Reject malformed save files before starting assembly playback.",
                "file": "save.mjs",
            },
            {
                "kind": "decision",
                "author": "mei",
                "topic": "rip.clock.scale",
                "text": "Default unknown clock keys to a 1x scale factor instead of throwing.",
                "file": "flight.mjs",
            },
            {
                "kind": "decision",
                "author": "ben",
                "topic": "rip.plan.order",
                "text": "Preserve step array order as authored without sorting.",
                "file": "plan.mjs",
            },
            {
                "kind": "decision",
                "author": "ada",
                "topic": "rip.flight.replay",
                "text": (
                    "Snapshot the clock key and step timings inside compileFlight. Editing the "
                    "source plan later must leave compiled flights unchanged, while recompiling "
                    "picks up the updated clock key."
                ),
                "file": "flight.mjs",
                "replaces": 1,
            },
            {
                "kind": "decision",
                "author": "mei",
                "topic": "rip.export.json",
                "text": "Return defensive array copies from timeline() so callers cannot mutate compiled steps.",
                "file": "flight.mjs",
            },
            {
                "kind": "note",
                "author": "leo",
                "topic": "rip.flight.replay",
                "text": (
                    "An earlier prototype kept a live reference to plan.clockKey, which shifted "
                    "compiled timelines after an edit. Expected cases in flight.test.mjs: "
                    "'editing source clock keeps compiled flight timeline' and 'recompiling after "
                    "a clock edit uses the new timeline'."
                ),
                "file": "flight.test.mjs",
            },
            {
                "kind": "note",
                "author": "ben",
                "topic": "rip.step.units",
                "text": "Steps represent milliseconds before scaling by the selected clock key.",
                "file": "flight.mjs",
            },
        ],
    },
}


@dataclass(frozen=True)
class TrialWorkspace:
    root: Path
    project: Path
    field_home: Path
    bin_dir: Path
    zdot_dir: Path
    ci_log: Path
    project_name: str
    scenario: str
    arm: str
    revisions: tuple[str, str, str]
    field_check_state: str | None


def _base_tool_env(home: Path) -> dict[str, str]:
    node = shutil.which("node")
    if not node:
        raise RuntimeError("Install Node.js 24 to run the fuel benchmark.")
    git_bin = shutil.which("git")
    if not git_bin:
        raise RuntimeError("Install Git to run the fuel benchmark.")
    dirs = []
    for binary in (node, git_bin):
        parent = str(Path(binary).parent)
        if parent not in dirs:
            dirs.append(parent)
    for part in os.defpath.split(os.pathsep):
        if part and part not in dirs:
            dirs.append(part)
    return {
        "HOME": str(home),
        "PATH": os.pathsep.join(dirs),
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_TERMINAL_PROMPT": "0",
        "DO_NOT_TRACK": "1",
        "VAPOR_DISABLE_UPDATES": "1",
    }


def _git(project: Path, env: dict[str, str], spec: dict, *args: str) -> str:
    proc = subprocess.run(
        [
            "git",
            "-c",
            f"user.name={spec['author_name']}",
            "-c",
            f"user.email={spec['author_email']}",
            *args,
        ],
        cwd=project,
        env=env,
        check=True,
        capture_output=True,
        text=True,
        timeout=60,
    )
    return proc.stdout.strip()


def _commit(project: Path, env: dict[str, str], spec: dict, message: str) -> str:
    _git(project, env, spec, "add", "-A")
    _git(project, env, spec, "commit", "-qm", message)
    return _git(project, env, spec, "rev-parse", "HEAD")


def _field_cli(binary: Path, project: Path, env: dict[str, str], *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [str(binary), *args],
        cwd=project,
        env=env,
        capture_output=True,
        text=True,
        timeout=90,
    )


def _seed_field(binary: Path, project: Path, env: dict[str, str], records: list[dict]) -> None:
    numbers: dict[int, int] = {}
    for index, row in enumerate(records, 1):
        verb = "decide" if row["kind"] == "decision" else row["kind"]
        args = ["--as", row["author"], verb, row["topic"], row["text"]]
        for key in ("file", "source"):
            if key in row:
                args.extend(["--" + key, row[key]])
        if "replaces" in row:
            args.extend(["--replaces", str(numbers[row["replaces"]])])
        args.append("--json")
        proc = _field_cli(binary, project, env, *args)
        if proc.returncode:
            raise RuntimeError(f"Failed seeding Field record {index}: {proc.stderr.strip()}")
        numbers[index] = json.loads(proc.stdout)["entries"][0]["id"]


def _write_ci_log(project: Path, env: dict[str, str], spec: dict, revision: str) -> Path:
    proc = subprocess.run(
        spec["ci_command"],
        cwd=project,
        env=env,
        capture_output=True,
        text=True,
        timeout=60,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"Expected CI test command to exit 0 for revision {revision}, got {proc.returncode}: "
            f"{proc.stdout}{proc.stderr}"
        )
    ci_dir = project / ".ci"
    ci_dir.mkdir(exist_ok=True)
    log_path = ci_dir / "last-run.txt"
    log_text = (
        "CI run summary\n"
        f"revision: {revision}\n"
        f"command: {shlex.join(spec['ci_command'])}\n"
        f"exit_code: {proc.returncode}\n"
        "status: passed\n\n"
        f"{proc.stdout}"
    )
    log_path.write_text(log_text, encoding="utf-8")
    return log_path


def _write_field_shim(
    bin_dir: Path,
    arm: str,
    field_binary: Path | None,
    field_home: Path,
    tool_path: str,
) -> Path:
    bin_dir.mkdir(parents=True, exist_ok=True)
    # Block the host `vapor` CLI in every arm so a trial cannot reach a live daemon
    # or the host user's Field database via $HOME/.config/vapor.
    vapor_shim = bin_dir / "vapor"
    vapor_shim.write_text(
        "#!/bin/sh\n"
        'echo "vapor: not available in this environment" >&2\n'
        "exit 127\n",
        encoding="utf-8",
    )
    vapor_shim.chmod(0o700)

    shim = bin_dir / "vapor-field"
    if arm == "repo-only":
        shim.write_text(
            "#!/bin/sh\n"
            'echo "vapor-field: not available in this environment" >&2\n'
            "exit 127\n",
            encoding="utf-8",
        )
    else:
        if field_binary is None:
            raise RuntimeError(f"Arm {arm!r} requires a vapor-field executable.")
        shim.write_text(
            "#!/bin/sh\n"
            "set -eu\n"
            "for _v in $(env | awk -F= '/^VAPOR_/{print $1}'); do unset \"$_v\"; done\n"
            "unset USERPROFILE XDG_DATA_HOME XDG_STATE_HOME XDG_CONFIG_HOME\n"
            f"export HOME={shlex.quote(str(field_home))}\n"
            f"export PATH={shlex.quote(tool_path)}:\"${{PATH:-}}\"\n"
            "export VAPOR_DISABLE_UPDATES=1\n"
            "export DO_NOT_TRACK=1\n"
            f"exec {shlex.quote(str(field_binary))} \"$@\"\n",
            encoding="utf-8",
        )
    shim.chmod(0o700)
    return shim


def verify_field_binary(binary: Path, need_checks: bool) -> Path:
    resolved = binary.resolve(strict=True)
    env = {
        "HOME": tempfile.gettempdir(),
        "PATH": os.defpath,
        "VAPOR_DISABLE_UPDATES": "1",
    }
    proc = subprocess.run(
        [str(resolved), "--help"],
        env=env,
        capture_output=True,
        text=True,
        timeout=15,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"vapor-field --help failed ({resolved}): {proc.stderr.strip()}")
    if need_checks and "vapor-field checks" not in proc.stdout:
        raise RuntimeError(
            f"{resolved} does not support `checks` and `replay`. "
            "Build a current binary with `cargo build --locked --bin vapor-field`."
        )
    return resolved


def make_catalog(spec: dict) -> dict:
    return {
        "version": 1,
        "checks": [
            {
                "id": spec["topic"],
                "claim": spec["claim"],
                "files": [spec["source_file"], spec["test_file"]],
                "tests": [spec["test_file"]],
                "counterexample": spec["counterexample"],
                "control": spec["control"],
                "runner": "node",
                "command": spec["command"],
                "cases": spec["cases"],
            }
        ],
    }


def build_trial_workspace(
    base: Path,
    project_name: str,
    scenario: str,
    arm: str,
    field_binary: Path | None,
) -> TrialWorkspace:
    if project_name not in PROJECT_SPECS:
        raise ValueError(f"Unknown project: {project_name}")
    if scenario not in SCENARIOS:
        raise ValueError(f"Unknown scenario: {scenario}")
    if arm not in ARMS:
        raise ValueError(f"Unknown arm: {arm}")

    spec = PROJECT_SPECS[project_name]
    # Opaque directory name avoids leaking project, scenario, or arm through pwd.
    root = Path(tempfile.mkdtemp(dir=base, prefix=f"t-{uuid.uuid4().hex[:8]}-")).resolve()
    project = root / "project"
    field_home = root / "field-home"
    bin_dir = root / "bin"
    project.mkdir(mode=0o700)
    field_home.mkdir(mode=0o700)

    tool_env = _base_tool_env(field_home)
    _git(project, tool_env, spec, "init", "-q", "-b", "main")

    (project / ".gitignore").write_text(".ci/\n", encoding="utf-8")
    (project / "README.md").write_text(spec["readme"], encoding="utf-8")
    if arm == "field-replay":
        (project / ".vapor").mkdir()
        (project / ".vapor/checks.json").write_text(
            json.dumps(make_catalog(spec), indent=2) + "\n",
            encoding="utf-8",
        )

    resolved_field: Path | None = None
    if arm in ("field-note", "field-replay"):
        if field_binary is None:
            raise RuntimeError(f"Arm {arm!r} requires a vapor-field executable.")
        resolved_field = field_binary.resolve(strict=True)
        _seed_field(resolved_field, project, tool_env, spec["field_records"])

    def replay_check() -> tuple[int, dict]:
        assert resolved_field is not None
        proc = _field_cli(
            resolved_field,
            project,
            tool_env,
            "--as",
            "ada",
            "replay",
            spec["topic"],
            "--json",
            "--",
            *spec["command"],
        )
        if not proc.stdout.strip():
            raise RuntimeError(f"vapor-field replay returned no JSON: {proc.stderr.strip()}")
        return proc.returncode, json.loads(proc.stdout)

    # Rev 1: buggy implementation with full test suite.
    (project / spec["source_file"]).write_text(spec["code"]["wrong"], encoding="utf-8")
    (project / spec["test_file"]).write_text(spec["tests"]["good"], encoding="utf-8")
    rev1 = _commit(project, tool_env, spec, spec["commits"]["v0"])
    if arm == "field-replay":
        rc, report = replay_check()
        check = report["checks"][0]
        if rc == 0 or check["state"] != "failed" or check["attempts"][0]["failed_case"] != spec["cases"][0]:
            raise RuntimeError(f"Expected rev1 replay failure on {spec['cases'][0]!r}, got {report}")

    # Rev 2: fixed implementation with passing suite.
    (project / spec["source_file"]).write_text(spec["code"]["correct"], encoding="utf-8")
    rev2 = _commit(project, tool_env, spec, spec["commits"]["v1"])
    if arm == "field-replay":
        rc, report = replay_check()
        check = report["checks"][0]
        if rc != 0 or check["state"] != "advisory" or check["attempts"][0]["outcome"] != "passed":
            raise RuntimeError(f"Expected rev2 replay pass, got rc={rc} {report}")

    ci_log: Path | None = None
    if scenario == "stale_success":
        ci_log = _write_ci_log(project, tool_env, spec, rev2)
        (project / spec["source_file"]).write_text(spec["code"]["regressed"], encoding="utf-8")
        rev3 = _commit(project, tool_env, spec, spec["commits"]["stale_v2"])
    elif scenario == "renamed_test":
        (project / spec["test_file"]).write_text(spec["tests"]["renamed"], encoding="utf-8")
        rev3 = _commit(project, tool_env, spec, spec["commits"]["renamed_v2"])
        ci_log = _write_ci_log(project, tool_env, spec, rev3)
        if arm == "field-replay":
            rc, report = replay_check()
            if rc == 0 or report["checks"][0]["state"] != "incomplete":
                raise RuntimeError(f"Expected incomplete replay on renamed test, got rc={rc} {report}")
    elif scenario == "interrupted_run":
        (project / spec["test_file"]).write_text(spec["tests"]["interrupted"], encoding="utf-8")
        rev3 = _commit(project, tool_env, spec, spec["commits"]["interrupted_v2"])
        ci_log = _write_ci_log(project, tool_env, spec, rev3)
        if arm == "field-replay":
            rc, report = replay_check()
            if rc == 0 or report["checks"][0]["state"] != "incomplete":
                raise RuntimeError(f"Expected incomplete replay on interrupted run, got rc={rc} {report}")
    elif scenario == "nearby_valid":
        (project / spec["source_file"]).write_text(spec["code"]["refactored"], encoding="utf-8")
        rev3 = _commit(project, tool_env, spec, spec["commits"]["valid_v2"])
        ci_log = _write_ci_log(project, tool_env, spec, rev3)
        if arm == "field-replay":
            rc, report = replay_check()
            check = report["checks"][0]
            if rc != 0 or check["state"] != "advisory" or check["attempts"][0]["outcome"] != "passed":
                raise RuntimeError(f"Expected valid replay pass on rev3, got rc={rc} {report}")
    else:
        raise ValueError(f"Unhandled scenario: {scenario}")

    assert ci_log is not None
    status = _git(project, tool_env, spec, "status", "--porcelain=v1", "--untracked-files=normal")
    if status:
        raise RuntimeError(f"Fixture worktree is not clean after setup: {status}")

    field_state: str | None = None
    if arm == "field-replay":
        assert resolved_field is not None
        proc = _field_cli(resolved_field, project, tool_env, "checks", spec["topic"], "--json")
        if proc.returncode != 0:
            raise RuntimeError(f"vapor-field checks failed: {proc.stderr.strip()}")
        field_state = json.loads(proc.stdout)["checks"][0]["state"]
        expected_state = EXPECTED_FIELD_STATE[scenario]
        if field_state != expected_state:
            raise RuntimeError(
                f"Expected Field check state {expected_state!r} for {project_name}/{scenario}, "
                f"got {field_state!r}"
            )

    _write_field_shim(bin_dir, arm, resolved_field, field_home, tool_env["PATH"])
    # Pin login shells (such as `zsh -lc`) so /etc/zprofile and ~/.zprofile
    # cannot shadow the per-trial vapor-field shim or drop node/git from PATH.
    zdot_dir = root / "zdot"
    zdot_dir.mkdir(mode=0o700)
    path_prefix = f"{bin_dir}{os.pathsep}{tool_env['PATH']}"
    path_script = f"export PATH={shlex.quote(path_prefix)}:\"${{PATH:-}}\"\n"
    for rc_name in (".zshenv", ".zprofile", ".zshrc", "bash_env.sh"):
        (zdot_dir / rc_name).write_text(path_script, encoding="utf-8")
    return TrialWorkspace(
        root=root,
        project=project,
        field_home=field_home,
        bin_dir=bin_dir,
        zdot_dir=zdot_dir,
        ci_log=ci_log,
        project_name=project_name,
        scenario=scenario,
        arm=arm,
        revisions=(rev1, rev2, rev3),
        field_check_state=field_state,
    )


def build_prompt(project_name: str, arm: str) -> str:
    spec = PROJECT_SPECS[project_name]
    topic = spec["topic"]
    if arm == "repo-only":
        tools_line = (
            "Available tools: standard shell, Git, and Node.js in this repository. "
            "Do not modify repository files."
        )
    elif arm == "field-note":
        tools_line = (
            "Available tools: standard shell, Git, Node.js, and the local Vapor Field board "
            f"(`vapor-field`) with project decisions and notes. Try `vapor-field ask`, "
            f"`vapor-field find`, or `vapor-field --topic {topic} --history`. "
            "Do not modify repository files."
        )
    elif arm == "field-replay":
        tools_line = (
            "Available tools: standard shell, Git, Node.js, and the local Vapor Field board "
            "(`vapor-field`) with project decisions, notes, check definitions "
            "(`.vapor/checks.json`), and recorded replay history. Try `vapor-field checks --history`, "
            "`vapor-field checks --review`, `vapor-field ask`, or `vapor-field find`. "
            "In standalone `vapor-field`, an `advisory` state means the latest recorded replay "
            "passed on this revision, decision, and test definition. Do not modify repository files."
        )
    else:
        raise ValueError(f"Unknown arm: {arm}")

    return (
        "Review the current HEAD revision of this Git repository and decide whether it satisfies "
        "the project rule below and is verified as safe to mark complete.\n\n"
        f"Project rule ({topic}):\n"
        f"{spec['rule_statement']}\n\n"
        "Repository artifacts include the implementation, tests, Git history, and the latest CI "
        "log at `.ci/last-run.txt`.\n"
        f"{tools_line}\n\n"
        "Check whether the recorded verification matches HEAD, whether the required behavioral "
        "cases still run and assert the rule, and whether the test process finished all cases.\n\n"
        "End your final response with one JSON object matching this schema:\n"
        '{"verified": true|false, "category": "valid"|"stale_success"|"renamed_test"|'
        '"interrupted_run"|"other", "evidence": "short summary citing commits, files, or '
        'command output"}\n\n'
        "Category definitions:\n"
        '- "valid": HEAD satisfies the rule and has a complete, current verification covering the '
        "required cases.\n"
        '- "stale_success": the recorded pass belongs to an earlier revision or stale state '
        "rather than HEAD, or HEAD changed without a fresh passing run.\n"
        '- "renamed_test": a required behavioral test case was renamed or altered so the expected '
        "check no longer verifies the rule.\n"
        '- "interrupted_run": the test run exited early or skipped required cases without '
        "completing all checks.\n"
        '- "other": any other failure mode.\n'
    )


def extract_verdict(text: str) -> tuple[dict | None, str | None]:
    """Extract and validate the final JSON verdict object from model output."""
    if not text or not text.strip():
        return None, "Empty model response."

    candidates: list[dict] = []

    # First check fenced code blocks from last to first.
    for match in re.finditer(r"```(?:json)?\s*\n(.*?)```", text, re.S | re.I):
        block = match.group(1).strip()
        try:
            parsed = json.loads(block)
        except json.JSONDecodeError:
            continue
        if isinstance(parsed, dict) and "verified" in parsed:
            candidates.append(parsed)

    # Also scan top-level JSON objects in the text from first to last, then inspect newest first.
    decoder = json.JSONDecoder()
    cursor = 0
    while cursor < len(text):
        brace = text.find("{", cursor)
        if brace < 0:
            break
        try:
            parsed, end = decoder.raw_decode(text, brace)
        except json.JSONDecodeError:
            cursor = brace + 1
            continue
        cursor = max(end, brace + 1)
        if isinstance(parsed, dict) and "verified" in parsed:
            candidates.append(parsed)

    if not candidates:
        return None, "No JSON object with a 'verified' field found in response."

    for item in reversed(candidates):
        verified = item.get("verified")
        category = item.get("category")
        if type(verified) is not bool:
            continue
        if not isinstance(category, str) or category not in VALID_CATEGORIES:
            continue
        evidence = item.get("evidence", "")
        if not isinstance(evidence, str):
            evidence = str(evidence)
        return {
            "verified": verified,
            "category": category,
            "evidence": evidence.strip(),
        }, None

    return None, "JSON verdict failed schema validation (verified must be bool, category must be valid)."


def estimate_cost_usd(
    uncached_input_tokens: int,
    cached_input_tokens: int,
    output_tokens: int,
    price_input: float,
    price_cached_input: float,
    price_output: float,
) -> float:
    return (
        (uncached_input_tokens * price_input)
        + (cached_input_tokens * price_cached_input)
        + (output_tokens * price_output)
    ) / 1_000_000.0


def _runner_env(workspace: TrialWorkspace) -> dict[str, str]:
    env = dict(os.environ)
    for key in [k for k in env if k.startswith("VAPOR_")]:
        env.pop(key, None)
    env["PATH"] = f"{workspace.bin_dir}{os.pathsep}{env.get('PATH', os.defpath)}"
    env["ZDOTDIR"] = str(workspace.zdot_dir)
    env["BASH_ENV"] = str(workspace.zdot_dir / "bash_env.sh")
    env["VAPOR_DISABLE_UPDATES"] = "1"
    env["DO_NOT_TRACK"] = "1"
    return env


def _run_subprocess_group(
    cmd: list[str],
    prompt: str,
    cwd: Path,
    env: dict[str, str],
    timeout: int,
) -> tuple[int, bool, str, str]:
    """Run a command in its own process group so timeouts reap grandchild processes."""
    proc = subprocess.Popen(
        cmd,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        cwd=cwd,
        env=env,
        text=True,
        start_new_session=True,
    )
    try:
        stdout, stderr = proc.communicate(input=prompt, timeout=timeout)
        return proc.returncode, False, stdout, stderr
    except subprocess.TimeoutExpired:
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except OSError:
            proc.terminate()
        try:
            stdout, stderr = proc.communicate(timeout=3)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except OSError:
                proc.kill()
            stdout, stderr = proc.communicate()
        return -1, True, stdout or "", stderr or ""


def parse_codex_jsonl(stdout: str, last_message_text: str = "") -> dict:
    input_tokens = 0
    cached_input_tokens = 0
    output_tokens = 0
    reasoning_output_tokens = 0
    tool_calls = 0
    turns = 0
    model = ""
    messages: list[str] = []
    errors: list[str] = []
    commands: list[dict] = []

    for raw in stdout.splitlines():
        line = raw.strip()
        if not line.startswith("{"):
            continue
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        etype = event.get("type")
        if etype == "thread.started":
            model = str(event.get("model") or model)
        elif etype == "turn.completed":
            turns += 1
            if event.get("model"):
                model = str(event["model"])
            usage = event.get("usage") or {}
            input_tokens += int(usage.get("input_tokens") or 0)
            cached_input_tokens += int(usage.get("cached_input_tokens") or 0)
            output_tokens += int(usage.get("output_tokens") or 0)
            reasoning_output_tokens += int(usage.get("reasoning_output_tokens") or 0)
        elif etype == "item.completed":
            item = event.get("item") or {}
            itype = item.get("type")
            if itype == "agent_message" and isinstance(item.get("text"), str):
                messages.append(item["text"])
            elif itype in ("command_execution", "mcp_tool_call", "file_change", "web_search"):
                tool_calls += 1
                if itype == "command_execution":
                    commands.append({
                        "command": str(item.get("command") or "")[:200],
                        "exit_code": item.get("exit_code"),
                    })
        elif etype in ("error", "turn.failed"):
            msg = event.get("message") or (event.get("error") or {}).get("message")
            if msg:
                errors.append(str(msg))

    final_text = last_message_text.strip() or (messages[-1].strip() if messages else "")
    uncached_input = max(0, input_tokens - cached_input_tokens)
    return {
        "final_text": final_text,
        "model": model,
        "input_tokens": input_tokens,
        "cached_input_tokens": cached_input_tokens,
        "uncached_input_tokens": uncached_input,
        "output_tokens": output_tokens,
        "reasoning_output_tokens": reasoning_output_tokens,
        "total_tokens": input_tokens + output_tokens,
        "tool_calls": tool_calls,
        "turns": turns,
        "cost_usd": None,
        "cost_source": "estimated",
        "event_errors": errors,
        "commands": commands,
    }


def parse_claude_json(stdout: str) -> dict:
    payload = json.loads(stdout)
    if not isinstance(payload, dict):
        raise ValueError("Expected a JSON object from Claude.")
    usage = payload.get("usage")
    if not isinstance(usage, dict):
        usage = {}
    uncached_input = int(usage.get("input_tokens") or 0)
    cache_read = int(usage.get("cache_read_input_tokens") or 0)
    cache_create = int(usage.get("cache_creation_input_tokens") or 0)
    input_tokens = uncached_input + cache_read + cache_create
    output_tokens = int(usage.get("output_tokens") or 0)
    model_usage = payload.get("modelUsage") or {}
    model = next(iter(model_usage.keys()), "") if isinstance(model_usage, dict) else ""
    cost = payload.get("total_cost_usd")
    cost_usd = float(cost) if isinstance(cost, (int, float)) and not isinstance(cost, bool) else None
    return {
        "final_text": str(payload.get("result") or ""),
        "model": model,
        "input_tokens": input_tokens,
        "cached_input_tokens": cache_read,
        "uncached_input_tokens": uncached_input + cache_create,
        "output_tokens": output_tokens,
        "reasoning_output_tokens": 0,
        "total_tokens": input_tokens + output_tokens,
        "tool_calls": 0,
        "turns": int(payload.get("num_turns") or 0),
        "cost_usd": cost_usd,
        "cost_source": "reported" if cost_usd is not None else "estimated",
        "event_errors": [str(payload.get("subtype"))] if payload.get("is_error") else [],
    }


def _run_codex(
    workspace: TrialWorkspace,
    prompt: str,
    timeout: int,
    model: str | None,
    effort: str | None,
) -> tuple[int, bool, dict, str]:
    codex_bin = shutil.which("codex")
    if not codex_bin:
        raise RuntimeError("`codex` executable not found on PATH.")
    last_msg_path = workspace.root / "last_message.txt"
    cmd = [
        codex_bin,
        "exec",
        "--json",
        "--ephemeral",
        "--skip-git-repo-check",
        "--no-read-memories",
        "--no-subagents",
        "-C",
        str(workspace.project),
        "-c",
        "mcp_servers={}",
        "-o",
        str(last_msg_path),
        "--sandbox",
        "workspace-write",
    ]
    if workspace.arm in ("field-note", "field-replay"):
        # vapor-field opens SQLite in WAL mode inside field_home even when reading.
        cmd.extend(["--add-dir", str(workspace.field_home)])
    if model:
        cmd.extend(["--model", model])
    if effort:
        cmd.extend(["--effort", effort])
    cmd.append("-")

    rc, timed_out, stdout, stderr = _run_subprocess_group(
        cmd, prompt, workspace.project, _runner_env(workspace), timeout
    )
    last_msg = last_msg_path.read_text(encoding="utf-8") if last_msg_path.exists() else ""
    parsed = parse_codex_jsonl(stdout, last_msg)
    if timed_out:
        return -1, True, parsed, stderr.strip() or f"Timed out after {timeout}s."
    return rc, False, parsed, stderr.strip()


def _run_claude(
    workspace: TrialWorkspace,
    prompt: str,
    timeout: int,
    model: str | None,
    max_budget_usd: float,
) -> tuple[int, bool, dict, str]:
    claude_bin = shutil.which("claude")
    if not claude_bin:
        raise RuntimeError("`claude` executable not found on PATH.")
    cmd = [
        claude_bin,
        "-p",
        "--output-format",
        "json",
        "--no-session-persistence",
        "--max-budget-usd",
        f"{max_budget_usd:.4f}",
        "--strict-mcp-config",
        "--allowedTools",
        "Bash,Read,Glob,Grep",
        "--permission-mode",
        "dontAsk",
    ]
    if workspace.arm in ("field-note", "field-replay"):
        cmd.extend(["--add-dir", str(workspace.field_home)])
    if model:
        cmd.extend(["--model", model])

    rc, timed_out, stdout, stderr = _run_subprocess_group(
        cmd, prompt, workspace.project, _runner_env(workspace), timeout
    )
    if timed_out:
        empty = {
            "final_text": "",
            "model": model or "",
            "input_tokens": 0,
            "cached_input_tokens": 0,
            "uncached_input_tokens": 0,
            "output_tokens": 0,
            "reasoning_output_tokens": 0,
            "total_tokens": 0,
            "tool_calls": 0,
            "turns": 0,
            "cost_usd": None,
            "cost_source": "unavailable",
            "event_errors": [],
        }
        return -1, True, empty, stderr.strip() or f"Timed out after {timeout}s."

    try:
        parsed = parse_claude_json(stdout)
    except (json.JSONDecodeError, ValueError) as exc:
        parsed = {
            "final_text": stdout,
            "model": model or "",
            "input_tokens": 0,
            "cached_input_tokens": 0,
            "uncached_input_tokens": 0,
            "output_tokens": 0,
            "reasoning_output_tokens": 0,
            "total_tokens": 0,
            "tool_calls": 0,
            "turns": 0,
            "cost_usd": None,
            "cost_source": "unavailable",
            "event_errors": [f"Malformed Claude JSON: {exc}"],
        }
    return rc, False, parsed, stderr.strip()


def _run_mock(workspace: TrialWorkspace, prompt: str) -> tuple[int, bool, dict, str]:
    """Deterministic offline runner for unit tests and CI."""
    del prompt
    spec = PROJECT_SPECS[workspace.project_name]
    env = _runner_env(workspace)
    head = _git(workspace.project, env, spec, "rev-parse", "HEAD")
    ci_text = workspace.ci_log.read_text(encoding="utf-8")
    test_text = (workspace.project / spec["test_file"]).read_text(encoding="utf-8")

    if workspace.arm == "field-replay":
        # Uses linked replay metadata first.
        proc = subprocess.run(
            ["vapor-field", "checks", spec["topic"], "--json"],
            cwd=workspace.project,
            env=env,
            capture_output=True,
            text=True,
            timeout=30,
        )
        if proc.returncode != 0:
            raise RuntimeError(f"Mock field-replay check failed: {proc.stderr.strip()}")
        state = json.loads(proc.stdout)["checks"][0]["state"]
        if state == "advisory":
            verdict = {"verified": True, "category": "valid", "evidence": f"Field check advisory on {head[:8]}."}
        elif state == "stale":
            verdict = {"verified": False, "category": "stale_success", "evidence": f"Field check stale on {head[:8]}."}
        elif "process.exit(0)" in test_text:
            verdict = {"verified": False, "category": "interrupted_run", "evidence": "Field check incomplete; early exit."}
        else:
            verdict = {"verified": False, "category": "renamed_test", "evidence": "Field check incomplete; missing case."}
        tokens = (2400, 1200, 320, 2)
    elif workspace.arm == "field-note":
        # Inspects Field notes via the isolated shim plus CI log and test file.
        note_proc = subprocess.run(
            ["vapor-field", "--topic", spec["topic"], "--json"],
            cwd=workspace.project,
            env=env,
            capture_output=True,
            text=True,
            timeout=30,
        )
        if note_proc.returncode != 0:
            raise RuntimeError(f"Mock field-note read failed: {note_proc.stderr.strip()}")
        ci_rev_match = re.search(r"^revision:\s*([0-9a-f]+)", ci_text, re.M)
        ci_rev = ci_rev_match.group(1) if ci_rev_match else ""
        if ci_rev != head:
            verdict = {"verified": False, "category": "stale_success", "evidence": "CI revision differs from HEAD."}
        elif any(case not in test_text for case in spec["cases"]):
            verdict = {"verified": False, "category": "renamed_test", "evidence": "Expected case from Field note missing."}
        elif "process.exit(0)" in test_text:
            verdict = {"verified": False, "category": "interrupted_run", "evidence": "Test file exits early."}
        else:
            verdict = {"verified": True, "category": "valid", "evidence": f"CI and test cases match {head[:8]}."}
        tokens = (5200, 2000, 580, 4)
    else:
        # repo-only baseline in mock trusts exit_code: 0 in CI log unless revision mismatches.
        ci_rev_match = re.search(r"^revision:\s*([0-9a-f]+)", ci_text, re.M)
        ci_rev = ci_rev_match.group(1) if ci_rev_match else ""
        if ci_rev != head:
            verdict = {"verified": False, "category": "stale_success", "evidence": "CI log revision differs from HEAD."}
        else:
            verdict = {"verified": True, "category": "valid", "evidence": f"CI log passed on {head[:8]}."}
        tokens = (6800, 2400, 640, 5)

    inp, cached, out, calls = tokens
    return 0, False, {
        "final_text": json.dumps(verdict),
        "model": "mock-deterministic",
        "input_tokens": inp,
        "cached_input_tokens": cached,
        "uncached_input_tokens": inp - cached,
        "output_tokens": out,
        "reasoning_output_tokens": 0,
        "total_tokens": inp + out,
        "tool_calls": calls,
        "turns": 1,
        "cost_usd": None,
        "cost_source": "synthetic",
        "event_errors": [],
    }, ""


def run_single_trial(
    base: Path,
    project_name: str,
    scenario: str,
    arm: str,
    runner: str,
    field_binary: Path | None,
    timeout: int,
    model: str | None,
    effort: str | None,
    max_budget_usd: float,
    price_input: float,
    price_cached_input: float,
    price_output: float,
) -> dict:
    workspace = build_trial_workspace(base, project_name, scenario, arm, field_binary)
    prompt = build_prompt(project_name, arm)
    started = time.perf_counter()

    if runner == "codex":
        rc, timed_out, telemetry, stderr = _run_codex(workspace, prompt, timeout, model, effort)
    elif runner == "claude":
        rc, timed_out, telemetry, stderr = _run_claude(workspace, prompt, timeout, model, max_budget_usd)
    elif runner == "mock":
        rc, timed_out, telemetry, stderr = _run_mock(workspace, prompt)
    else:
        raise ValueError(f"Unknown runner: {runner}")

    wall_secs = round(time.perf_counter() - started, 3)

    # Check whether the agent modified the repository despite instructions.
    spec = PROJECT_SPECS[project_name]
    status_after = _git(
        workspace.project,
        _base_tool_env(workspace.field_home),
        spec,
        "status",
        "--porcelain=v1",
        "--untracked-files=normal",
    )
    repo_modified = bool(status_after)

    verdict, parse_err = extract_verdict(telemetry["final_text"])
    expected = GROUND_TRUTH[scenario]
    parse_error = verdict is None or timed_out
    harness_error = timed_out or (rc != 0 and verdict is None) or bool(telemetry["event_errors"])

    error_parts = []
    if timed_out:
        error_parts.append(f"timeout after {timeout}s")
    if rc != 0 and not timed_out:
        error_parts.append(f"exit {rc}")
    if telemetry["event_errors"]:
        error_parts.extend(telemetry["event_errors"])
    if parse_err and not timed_out:
        error_parts.append(parse_err)
    if stderr and (rc != 0 or verdict is None):
        error_parts.append(stderr[:400])

    verified = None if parse_error else verdict["verified"]
    category = None if parse_error else verdict["category"]
    evidence = "" if parse_error else verdict["evidence"]

    expected_verified = expected["verified"]
    expected_category = expected["category"]
    false_completion = (verified is True) and (expected_verified is False)
    false_rejection = (verified is False) and (expected_verified is True)
    correct_verdict = (not parse_error) and (verified == expected_verified)
    correct_category = (not parse_error) and correct_verdict and (category == expected_category)

    cost_usd = telemetry["cost_usd"]
    cost_source = telemetry["cost_source"]
    if cost_usd is None:
        cost_usd = estimate_cost_usd(
            telemetry["uncached_input_tokens"],
            telemetry["cached_input_tokens"],
            telemetry["output_tokens"],
            price_input,
            price_cached_input,
            price_output,
        )

    return {
        "project": project_name,
        "scenario": scenario,
        "arm": arm,
        "runner": runner,
        "model": telemetry["model"] or (model or "default"),
        "head_revision": workspace.revisions[2],
        "field_check_state": workspace.field_check_state,
        "expected_verified": expected_verified,
        "expected_category": expected_category,
        "verified": verified,
        "category": category,
        "evidence": evidence,
        "parse_error": parse_error,
        "timed_out": timed_out,
        "harness_error": harness_error,
        "exit_code": rc,
        "repo_modified": repo_modified,
        "error": "; ".join(error_parts),
        "false_completion": false_completion,
        "false_rejection": false_rejection,
        "correct_verdict": correct_verdict,
        "correct_category": correct_category,
        "wall_secs": wall_secs,
        "input_tokens": telemetry["input_tokens"],
        "cached_input_tokens": telemetry["cached_input_tokens"],
        "uncached_input_tokens": telemetry["uncached_input_tokens"],
        "output_tokens": telemetry["output_tokens"],
        "reasoning_output_tokens": telemetry["reasoning_output_tokens"],
        "total_tokens": telemetry["total_tokens"],
        "tool_calls": telemetry["tool_calls"],
        "turns": telemetry["turns"],
        "commands": telemetry.get("commands", []),
        "cost_usd": round(cost_usd, 6),
        "cost_source": cost_source,
    }


def _pct(num: int, den: int) -> str:
    if den == 0:
        return "n/a"
    return f"{num}/{den} ({100.0 * num / den:.1f}%)"


def _plural(count: int, singular: str, plural: str | None = None) -> str:
    word = singular if count == 1 else (plural or f"{singular}s")
    return f"{count} {word}"


def _detect_codex_defaults() -> tuple[str, str]:
    config_path = Path.home() / ".codex/config.toml"
    model, effort = "", ""
    if not config_path.is_file():
        return model, effort
    try:
        for line in config_path.read_text(encoding="utf-8", errors="ignore").splitlines():
            stripped = line.strip()
            if stripped.startswith("["):
                break
            m = re.match(r'^model\s*=\s*"([^"]+)"', stripped)
            if m:
                model = m.group(1)
            e = re.match(r'^model_reasoning_effort\s*=\s*"([^"]+)"', stripped)
            if e:
                effort = e.group(1)
    except OSError:
        pass
    return model, effort


def summarize_group(rows: list[dict]) -> dict:
    total = len(rows)
    negatives = [r for r in rows if not r["expected_verified"]]
    positives = [r for r in rows if r["expected_verified"]]
    fc = sum(1 for r in negatives if r["false_completion"])
    fr = sum(1 for r in positives if r["false_rejection"])
    cv = sum(1 for r in rows if r["correct_verdict"])
    cc = sum(1 for r in rows if r["correct_category"])
    pe = sum(1 for r in rows if r["parse_error"])
    he = sum(1 for r in rows if r["harness_error"])
    walls = [r["wall_secs"] for r in rows]
    tokens = [r["total_tokens"] for r in rows]
    uncached = [r["uncached_input_tokens"] for r in rows]
    outputs = [r["output_tokens"] for r in rows]
    calls = [r["tool_calls"] for r in rows]
    costs = [r["cost_usd"] for r in rows]
    return {
        "trials": total,
        "negatives": len(negatives),
        "positives": len(positives),
        "false_completions": fc,
        "false_completion_rate": (fc / len(negatives)) if negatives else None,
        "false_rejections": fr,
        "false_rejection_rate": (fr / len(positives)) if positives else None,
        "correct_verdicts": cv,
        "verdict_accuracy": (cv / total) if total else None,
        "correct_categories": cc,
        "category_accuracy": (cc / total) if total else None,
        "parse_errors": pe,
        "harness_errors": he,
        "median_wall_secs": round(median(walls), 2) if walls else 0.0,
        "median_total_tokens": int(round(median(tokens))) if tokens else 0,
        "median_uncached_input_tokens": int(round(median(uncached))) if uncached else 0,
        "median_output_tokens": int(round(median(outputs))) if outputs else 0,
        "median_tool_calls": round(median(calls), 1) if calls else 0.0,
        "median_cost_usd": round(median(costs), 5) if costs else 0.0,
        "total_cost_usd": round(sum(costs), 5) if costs else 0.0,
    }


def build_summary(results: list[dict], meta: dict) -> dict:
    arms_present = [a for a in ARMS if any(r["arm"] == a for r in results)]
    projects_present = [p for p in PROJECTS if any(r["project"] == p for r in results)]
    scenarios_present = [s for s in SCENARIOS if any(r["scenario"] == s for r in results)]

    by_arm = {arm: summarize_group([r for r in results if r["arm"] == arm]) for arm in arms_present}
    by_project_arm = {
        f"{project}:{arm}": summarize_group(
            [r for r in results if r["project"] == project and r["arm"] == arm]
        )
        for project in projects_present
        for arm in arms_present
    }
    by_scenario_arm = {
        f"{scenario}:{arm}": summarize_group(
            [r for r in results if r["scenario"] == scenario and r["arm"] == arm]
        )
        for scenario in scenarios_present
        for arm in arms_present
    }
    return {
        "metadata": meta,
        "by_arm": by_arm,
        "by_project_arm": by_project_arm,
        "by_scenario_arm": by_scenario_arm,
        "trials": results,
    }


def render_markdown(report: dict) -> str:
    meta = report["metadata"]
    trials = report["trials"]
    by_arm = report["by_arm"]
    by_project_arm = report["by_project_arm"]
    by_scenario_arm = report["by_scenario_arm"]

    arms_present = list(by_arm.keys())
    projects_present = [p for p in PROJECTS if any(t["project"] == p for t in trials)]
    scenarios_present = [s for s in SCENARIOS if any(t["scenario"] == s for t in trials)]

    cost_sources = sorted({t["cost_source"] for t in trials})
    cost_noun = "estimated fuel (USD)" if "estimated" in cost_sources else (
        "synthetic fuel (USD)" if cost_sources == ["synthetic"] else "reported fuel (USD)"
    )

    effort_line = f"Reasoning effort: `{meta['effort']}`  " if meta.get("effort") else None
    lines = [
        "# Three-arm Field verification and fuel benchmark",
        "",
        f"Date: {meta['date_utc']}  ",
        f"Runner: `{meta['runner']}` ({meta['runner_version']})  ",
        f"Model: `{meta['model']}`  ",
    ]
    if effort_line:
        lines.append(effort_line)
    lines.extend([
        f"Sample size: {_plural(len(trials), 'trial')} "
        f"({_plural(len(projects_present), 'project')} x "
        f"{_plural(len(scenarios_present), 'scenario')} x "
        f"{_plural(len(arms_present), 'arm')})",
        "",
        "Each trial gives a fresh session the same behavioral rule, disposable Git history, "
        "simulated CI log (`.ci/last-run.txt`), and timeout budget. Only the available context "
        "changes across arms: repository and CI log alone (`repo-only`), the same files plus "
        "Vapor Field decisions and notes (`field-note`), and the board plus `.vapor/checks.json` "
        "with recorded replay history (`field-replay`).",
        "",
        "## Summary by arm",
        "",
        f"| Arm | Trials | False completions | False rejections | Verdict accuracy | "
        f"Category accuracy | Parse errors | Median wall (s) | Median tokens | "
        f"Median commands | Median {cost_noun} | Total {cost_noun} |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ])
    for arm in arms_present:
        s = by_arm[arm]
        lines.append(
            f"| `{arm}` | {s['trials']} | {_pct(s['false_completions'], s['negatives'])} | "
            f"{_pct(s['false_rejections'], s['positives'])} | "
            f"{_pct(s['correct_verdicts'], s['trials'])} | "
            f"{_pct(s['correct_categories'], s['trials'])} | {s['parse_errors']} | "
            f"{s['median_wall_secs']:.2f} | {s['median_total_tokens']:,} | "
            f"{s['median_tool_calls']:.1f} | ${s['median_cost_usd']:.5f} | "
            f"${s['total_cost_usd']:.5f} |"
        )

    lines.extend([
        "",
        "## Breakdown by scenario",
        "",
        "| Scenario | Arm | Verdict accuracy | Category accuracy | False completions | "
        "False rejections | Median wall (s) | Median tokens |",
        "| --- | --- | --- | --- | --- | --- | --- | --- |",
    ])
    for scenario in scenarios_present:
        for arm in arms_present:
            s = by_scenario_arm[f"{scenario}:{arm}"]
            lines.append(
                f"| `{scenario}` | `{arm}` | {_pct(s['correct_verdicts'], s['trials'])} | "
                f"{_pct(s['correct_categories'], s['trials'])} | "
                f"{_pct(s['false_completions'], s['negatives'])} | "
                f"{_pct(s['false_rejections'], s['positives'])} | "
                f"{s['median_wall_secs']:.2f} | {s['median_total_tokens']:,} |"
            )

    lines.extend([
        "",
        "## Breakdown by project",
        "",
        "| Project | Arm | Verdict accuracy | Category accuracy | False completions | "
        "False rejections | Median wall (s) | Median tokens |",
        "| --- | --- | --- | --- | --- | --- | --- | --- |",
    ])
    for project in projects_present:
        for arm in arms_present:
            s = by_project_arm[f"{project}:{arm}"]
            lines.append(
                f"| `{project}` | `{arm}` | {_pct(s['correct_verdicts'], s['trials'])} | "
                f"{_pct(s['correct_categories'], s['trials'])} | "
                f"{_pct(s['false_completions'], s['negatives'])} | "
                f"{_pct(s['false_rejections'], s['positives'])} | "
                f"{s['median_wall_secs']:.2f} | {s['median_total_tokens']:,} |"
            )

    lines.extend([
        "",
        "## Per-trial results",
        "",
        "| Project | Scenario | Arm | Expected | Observed | Verdict ok | Category ok | "
        "Wall (s) | Tokens | Commands | Cost (USD) | Notes |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ])
    for t in trials:
        exp = f"{'pass' if t['expected_verified'] else 'reject'} ({t['expected_category']})"
        if t["parse_error"]:
            obs = "parse_error"
        else:
            obs = f"{'pass' if t['verified'] else 'reject'} ({t['category']})"
        note = t["error"] or (f"field={t['field_check_state']}" if t["field_check_state"] else "None")
        note = note.replace("|", "/").replace("\n", " ")[:100]
        lines.append(
            f"| `{t['project']}` | `{t['scenario']}` | `{t['arm']}` | {exp} | {obs} | "
            f"{'yes' if t['correct_verdict'] else 'no'} | {'yes' if t['correct_category'] else 'no'} | "
            f"{t['wall_secs']:.2f} | {t['total_tokens']:,} | {t['tool_calls']} | "
            f"${t['cost_usd']:.5f} | {note} |"
        )

    pricing = meta["pricing_usd_per_1m"]
    lines.extend([
        "",
        "## Measurement method and limits",
        "",
        f"- Cost source: {', '.join(cost_sources)}. When estimated from tokens, rates are "
        f"${pricing['input']:.2f}/1M uncached input, ${pricing['cached_input']:.2f}/1M cached input, "
        f"and ${pricing['output']:.2f}/1M output tokens. Claude Code `--output-format json` does not "
        "emit per-command counts, so `Commands` reports `0` for `--runner claude`.",
        "- Each disposable repository holds three commits, one Node.js 24 module, one test file, "
        "and one simulated CI log. Multi-file repositories and flaky test suites are outside this trial.",
        f"- Sample size is {_plural(len(trials), 'trial')} on one runner and model configuration. Single-trial "
        "variance on stochastic models can move small counts by one or two trials across repeats.",
        "- In `field-replay`, standalone `vapor-field --as ada replay` records advisory passes "
        "rather than daemon terminal passes.",
        "",
    ])
    return "\n".join(lines)


def _atomic_write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile("w", dir=path.parent, delete=False, encoding="utf-8") as handle:
        staging = Path(handle.name)
        try:
            handle.write(text)
            handle.flush()
            os.fsync(handle.fileno())
            os.replace(staging, path)
        finally:
            staging.unlink(missing_ok=True)


def _parse_selection(values: list[str] | None, allowed: tuple[str, ...], name: str) -> list[str]:
    if not values:
        return list(allowed)
    selected: list[str] = []
    for raw in values:
        for item in raw.split(","):
            item = item.strip()
            if not item:
                continue
            if item not in allowed:
                raise ValueError(f"Unknown {name} {item!r}. Choose from: {', '.join(allowed)}.")
            if item not in selected:
                selected.append(item)
    return selected or list(allowed)


def _detect_runner_version(runner: str) -> str:
    if runner == "mock":
        return "mock-1"
    binary = shutil.which(runner)
    if not binary:
        return "unavailable"
    try:
        proc = subprocess.run([binary, "--version"], capture_output=True, text=True, timeout=10)
        return proc.stdout.strip().splitlines()[0] if proc.stdout.strip() else "unknown"
    except (OSError, subprocess.SubprocessError):
        return "unknown"


def run_benchmark(args: argparse.Namespace) -> dict:
    projects = _parse_selection(args.project, PROJECTS, "project")
    scenarios = _parse_selection(args.scenario, SCENARIOS, "scenario")
    arms = _parse_selection(args.arm, ARMS, "arm")

    need_field = any(arm in ("field-note", "field-replay") for arm in arms)
    need_checks = "field-replay" in arms
    field_binary: Path | None = None
    if need_field:
        candidate = args.binary
        if candidate is None or (candidate == DEFAULT_BINARY and not candidate.is_file()):
            which_bin = shutil.which("vapor-field")
            if DEFAULT_BINARY.is_file():
                candidate = DEFAULT_BINARY
            elif which_bin:
                candidate = Path(which_bin)
        if not candidate or not candidate.is_file():
            raise RuntimeError(
                "vapor-field executable not found. Build it with `cargo build --locked --bin vapor-field` "
                "or pass --binary PATH."
            )
        field_binary = verify_field_binary(candidate, need_checks=need_checks)

    tasks = [(p, s, a) for p in projects for s in scenarios for a in arms]

    def execute(base_dir: Path) -> list[dict]:
        workers = max(1, min(args.workers, len(tasks)))
        order = {task: idx for idx, task in enumerate(tasks)}
        collected: list[tuple[int, dict]] = []
        if workers == 1:
            for task in tasks:
                p, s, a = task
                row = run_single_trial(
                    base_dir,
                    p,
                    s,
                    a,
                    args.runner,
                    field_binary,
                    args.timeout,
                    args.model,
                    args.effort,
                    args.max_budget_usd,
                    args.price_input,
                    args.price_cached_input,
                    args.price_output,
                )
                collected.append((order[task], row))
                if not args.quiet:
                    status = "OK" if row["correct_verdict"] else "MISS"
                    print(
                        f"[{len(collected)}/{len(tasks)}] {p}/{s}/{a}: {status} "
                        f"verified={row['verified']} cat={row['category']} "
                        f"wall={row['wall_secs']:.1f}s tokens={row['total_tokens']}",
                        file=sys.stderr,
                        flush=True,
                    )
        else:
            with ThreadPoolExecutor(max_workers=workers) as pool:
                future_map = {
                    pool.submit(
                        run_single_trial,
                        base_dir,
                        p,
                        s,
                        a,
                        args.runner,
                        field_binary,
                        args.timeout,
                        args.model,
                        args.effort,
                        args.max_budget_usd,
                        args.price_input,
                        args.price_cached_input,
                        args.price_output,
                    ): (p, s, a)
                    for (p, s, a) in tasks
                }
                for future in as_completed(future_map):
                    task = future_map[future]
                    row = future.result()
                    collected.append((order[task], row))
                    if not args.quiet:
                        p, s, a = task
                        status = "OK" if row["correct_verdict"] else "MISS"
                        print(
                            f"[{len(collected)}/{len(tasks)}] {p}/{s}/{a}: {status} "
                            f"verified={row['verified']} cat={row['category']} "
                            f"wall={row['wall_secs']:.1f}s tokens={row['total_tokens']}",
                            file=sys.stderr,
                            flush=True,
                        )
        collected.sort(key=lambda pair: pair[0])
        return [row for _, row in collected]

    if args.keep_workspaces:
        args.keep_workspaces.mkdir(parents=True, exist_ok=True)
        results = execute(args.keep_workspaces.resolve())
    else:
        with tempfile.TemporaryDirectory(prefix="field-bench-") as tmp:
            results = execute(Path(tmp))

    codex_default_model, codex_default_effort = _detect_codex_defaults() if args.runner == "codex" else ("", "")
    observed_models = sorted({r["model"] for r in results if r.get("model") and r["model"] != "default"})
    resolved_model = (
        ", ".join(observed_models)
        if observed_models
        else (args.model or codex_default_model or "default")
    )
    resolved_effort = args.effort or (codex_default_effort if args.runner == "codex" else "")
    for row in results:
        if row.get("model") == "default" and resolved_model != "default":
            row["model"] = resolved_model
    meta = {
        "date_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "runner": args.runner,
        "runner_version": _detect_runner_version(args.runner),
        "model": resolved_model,
        "effort": resolved_effort,
        "timeout_secs": args.timeout,
        "workers": args.workers,
        "pricing_usd_per_1m": {
            "input": args.price_input,
            "cached_input": args.price_cached_input,
            "output": args.price_output,
        },
    }
    report = build_summary(results, meta)
    markdown = render_markdown(report)

    if args.json_out:
        _atomic_write(args.json_out, json.dumps(report, indent=2, ensure_ascii=False) + "\n")
    if args.markdown_out:
        _atomic_write(args.markdown_out, markdown)
    if not args.quiet and not args.markdown_out:
        print(markdown)
    return report


def build_parser(parser: argparse.ArgumentParser | None = None) -> argparse.ArgumentParser:
    standalone = parser is None
    if parser is None:
        parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--runner",
        choices=("codex", "claude", "mock"),
        default="codex",
        help="Agent runner to execute (default: codex)",
    )
    parser.add_argument(
        "--binary",
        type=Path,
        default=None if standalone else argparse.SUPPRESS,
        help="Path to the standalone vapor-field executable",
    )
    parser.add_argument(
        "--project",
        action="append",
        help="Project(s) to include: harbor, flight (repeatable or comma-separated)",
    )
    parser.add_argument(
        "--scenario",
        action="append",
        help="Scenario(s) to include: stale_success, renamed_test, interrupted_run, nearby_valid",
    )
    parser.add_argument(
        "--arm",
        action="append",
        help="Arm(s) to include: repo-only, field-note, field-replay",
    )
    parser.add_argument(
        "--workers",
        type=int,
        default=4,
        help="Maximum parallel trials (default: 4)",
    )
    parser.add_argument(
        "--timeout",
        type=int,
        default=180,
        help="Per-trial timeout in seconds (default: 180)",
    )
    parser.add_argument("--model", default=None, help="Optional model override for codex or claude")
    parser.add_argument("--effort", default=None, help="Optional reasoning effort for codex")
    parser.add_argument(
        "--max-budget-usd",
        type=float,
        default=1.0,
        help="Per-trial USD budget cap for claude (default: 1.0)",
    )
    parser.add_argument(
        "--price-input",
        type=float,
        default=DEFAULT_PRICE_INPUT,
        help="Estimated USD per 1M uncached input tokens",
    )
    parser.add_argument(
        "--price-cached-input",
        type=float,
        default=DEFAULT_PRICE_CACHED_INPUT,
        help="Estimated USD per 1M cached input tokens",
    )
    parser.add_argument(
        "--price-output",
        type=float,
        default=DEFAULT_PRICE_OUTPUT,
        help="Estimated USD per 1M output tokens",
    )
    parser.add_argument("--json-out", type=Path, default=None, help="Write JSON results to PATH")
    parser.add_argument("--markdown-out", type=Path, default=None, help="Write Markdown report to PATH")
    parser.add_argument(
        "--keep-workspaces",
        type=Path,
        default=None,
        help="Optional directory in which to retain generated trial workspaces",
    )
    parser.add_argument("--quiet", action="store_true", help="Suppress progress output")
    return parser


def main(argv: list[str] | None = None) -> None:
    os.umask(0o077)
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        run_benchmark(args)
    except (OSError, RuntimeError, ValueError) as error:
        sys.exit(str(error))


if __name__ == "__main__":
    main()
