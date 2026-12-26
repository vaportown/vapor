# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""An offline example for two revisions of the sample upload decision."""

import json
import os
from pathlib import Path
import shutil
import subprocess

TOPIC = "upload.retry"
COMMAND = ["node", "--test", "--test-reporter=tap", "upload.test.mjs"]
CASES = ["a late success prevents a second upload", "a missing upload gets one retry"]
CATALOG = {"version": 1, "checks": [{
    "id": TOPIC,
    "claim": "Retry only when the first upload did not finish while we waited.",
    "files": ["src/upload.rs", "upload.mjs", "upload.test.mjs"],
    "tests": ["upload.test.mjs"],
    "counterexample": "The first upload finishes after the timeout and before the lock opens.",
    "control": "When the destination stays empty, send one retry.",
    "runner": "node", "command": COMMAND, "cases": CASES,
}]}
TEST = """import test from 'node:test'
import assert from 'node:assert/strict'
import {retry} from './upload.mjs'
test('a late success prevents a second upload', () => {
  let uploads = 1
  retry(() => true, () => uploads++)
  assert.equal(uploads, 1)
})
test('a missing upload gets one retry', () => {
  let uploads = 0
  retry(() => false, () => uploads++)
  assert.equal(uploads, 1)
})
"""
WRONG = "export function retry(exists, send) { send() }\n"
CORRECT = "export function retry(exists, send) { if (!exists()) send() }\n"


def environment(home):
    node = shutil.which("node")
    if not node:
        raise RuntimeError("Install Node.js 24 for the upload replay.")
    return dict(HOME=str(home), PATH=f"{Path(node).parent}:{os.defpath}",
                GIT_CONFIG_NOSYSTEM="1", DO_NOT_TRACK="1", VAPOR_DISABLE_UPDATES="1")


def git(project, env, *args):
    return subprocess.run(
        ["git", "-c", "user.name=Harbor", "-c", "user.email=harbor@example.org", *args],
        cwd=project, env=env, check=True, capture_output=True, text=True, timeout=60
    ).stdout.strip()


def revision(project, env, code, message):
    (project / "upload.mjs").write_text(code)
    git(project, env, "add", ".")
    git(project, env, "commit", "-qm", message)
    return git(project, env, "rev-parse", "HEAD")


def prepare(project, env):
    git(project, env, "init", "-q")
    (project / ".vapor").mkdir()
    (project / ".vapor/checks.json").write_text(json.dumps(CATALOG))
    (project / "upload.test.mjs").write_text(TEST)
    return revision(project, env, WRONG, "Retry every timeout")


def exercise(sample):
    env = environment(sample.root)
    first = prepare(sample.project, env)

    def run():
        return subprocess.run(
            [sample.binary, "--as", "ada", "replay", TOPIC, "--json", "--", *COMMAND],
            cwd=sample.project, env=env, text=True, capture_output=True, timeout=90)

    before = run()
    if not before.returncode or json.loads(before.stdout)["checks"][0]["state"] != "failed":
        raise RuntimeError("The duplicate upload was missed.")
    last = revision(sample.project, env, CORRECT, "Check the destination after waiting")
    after = run()
    if after.returncode:
        raise RuntimeError(after.stderr or "The fixed upload failed its replay.")
    report = sample.run("checks", TOPIC, "--history")
    check = report["checks"][0]
    if (check["state"] != "advisory" or
            [a["revision"] for a in check["attempts"]] != [last, first] or
            check["attempts"][1]["failed_case"] != CASES[0]):
        raise RuntimeError("The two revisions lost their upload results.")
    summary = subprocess.run([sample.binary, "checks", TOPIC, "--review"], cwd=sample.project,
                             env=env, text=True, capture_output=True, check=True, timeout=60)
    if not all(part in summary.stdout for part in (first, last, "advisory", CASES[0])):
        raise RuntimeError("The review lost the earlier failure or its scope.")
    sample.show_checks = True
