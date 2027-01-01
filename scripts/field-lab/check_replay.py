#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT
"""Exercise Field against both CLIs and a private daemon. No model or live credentials."""

import argparse
import json
from pathlib import Path
import runpy
import shutil
import subprocess
import tempfile

from replay import CASES, COMMAND, CORRECT, TOPIC, environment, exercise, git, revision
from sample import HARBOR, HERE, Sample


def move_head_during_read(binary, home, folder):
    """Commit between the status read and the return of an earlier pass."""
    env = environment(home)
    env["LAB_GIT"] = shutil.which("git", path=env["PATH"])
    tools = home / "git-stand-in"
    tools.mkdir()
    wrapper = tools / "git"
    wrapper.write_text("""#!/bin/sh
set -eu
for arg do
  if [ "$arg" = ls-files ]; then
    "$LAB_GIT" -c user.name=Harbor -c user.email=harbor@example.org commit --allow-empty -qm advance
    break
  fi
done
exec "$LAB_GIT" "$@"
""")
    wrapper.chmod(0o700)
    before = git(folder, env, "rev-parse", "HEAD")
    result = subprocess.run([binary, "checks", TOPIC, "--json"], cwd=folder, text=True,
                            env={**env, "PATH": f"{tools}:{env['PATH']}"},
                            capture_output=True, timeout=90)
    assert before != git(folder, env, "rev-parse", "HEAD")
    assert result.returncode and "changed while" in result.stderr, result.stdout or result.stderr


def verify(bins):
    daemon = runpy.run_path(str(HERE.parent / "bench-field.py"))["daemon"]
    with tempfile.TemporaryDirectory(prefix="vr-") as tmp:
        sample = Sample(tmp, bins / "vapor-field")
        sample.seed(json.loads(HARBOR.read_text())["records"])
        exercise(sample)
        home, folder = sample.root, sample.project
        snapshot = sample.export()
        assert str(home) not in json.dumps(snapshot)
        assert [r["outcome"] for r in snapshot["checks"][0]["attempts"]] == ["passed", "failed"]
        env = environment(home)
        # The mission can try to open a chat. This private daemon has no
        # logins and sees only stand-ins for Rex and the model clients.
        programs = home / "stand-ins"
        programs.mkdir()
        for name in ("rex", "codex", "claude", "agy", "opencode"):
            program = programs / name
            program.write_text("#!/bin/sh\nexit 1\n")
            program.chmod(0o700)
        env["PATH"] = f"{programs}:{env['PATH']}"
        env["VAPOR_DAEMON_URL"] = f"unix://{home}/d.sock"
        (home / ".config/vapor").mkdir(mode=0o700, parents=True, exist_ok=True)

        def cli(*args, cwd=folder):
            return subprocess.run([bins / "vapor", *args], env=env, cwd=cwd, text=True,
                                  capture_output=True, timeout=90)

        # Help must be usable before a daemon exists.
        for help_result in (cli("field", "find", "--help"),
                            subprocess.run([sample.binary, "find", "-h"], env=env, cwd=folder,
                                           text=True, capture_output=True, timeout=10)):
            assert not help_result.returncode and "--kind" in help_result.stdout
            assert "--session" in help_result.stdout and "--history" in help_result.stdout

        def field(*args, cwd=folder, passed=True):
            result = cli("field", *args, cwd=cwd)
            if bool(result.returncode) == passed:
                raise RuntimeError(result.stderr or result.stdout)
            return json.loads(result.stdout)["checks"][0]

        def state(expected, cwd=folder):
            item = field("checks", "--history", "--file", "src/upload.rs", "--json", cwd=cwd)
            assert item["state"] == expected, (item["state"], expected)
            return item

        def mission(*args):
            result = cli("mission", *args, "--json")
            if result.returncode:
                raise RuntimeError(result.stderr or result.stdout)
            return json.loads(result.stdout)

        def require(detail, problem=None):
            assert detail["id"] == mid and not detail["done"]
            assert detail["checks"]["required"] == pins
            why = detail["checks"]["problem"]
            if problem is None:
                assert why is None, why
            else:
                assert why and problem in why.lower(), why

        run = ["replay", TOPIC, "--json", "--", *COMMAND]
        with daemon(bins, home, env, lambda: cli("field", "--json")):
            advisory = state("advisory")
            create = ["create", "Verify the upload retry.", "--until-done", "--require-checks", TOPIC]
            assert cli("mission", *create[:-1], "unknown").returncode
            assert not mission("list")
            started = mission(*create)
            mid = started["id"]
            pins = [{"id": TOPIC, "digest": advisory["digest"]}]
            require(started, "advisory")
            paused = cli("mission", "pause", mid)
            assert not paused.returncode, paused.stderr
            require(mission(*create), "advisory")
            assert cli("field", *run, "extra").returncode
            state("advisory")
            inspect = cli("field", *run)
            assert inspect.returncode == 0 and "Required by 1 mission" in inspect.stderr, inspect.stderr
            first = state("passed")
            require(mission("show", mid))
            diagnostic = ["replay", TOPIC, "--diagnostic", "--json", "--", *COMMAND]
            assert cli("field", *diagnostic, "extra").returncode
            tested = cli("field", *diagnostic)
            assert not tested.returncode, tested.stderr
            result = json.loads(tested.stdout)
            assert result["recorded"] is False and result["outcome"] == "passed"
            assert state("passed")["attempts"] == first["attempts"]
            peer = home / "peer"
            git(folder, env, "worktree", "add", "-q", "--detach", str(peer))
            # [field.project] A standalone writer on a linked worktree
            # changes the same live inventory. Check both transports.
            paths = ["--file", "one.rs", "--file", "two.rs"]
            preview = cli("field", "status", *paths, "--json")
            token = json.loads(preview.stdout)["status"]["cursor"]
            claim = sample.run("--as", "ada", "work", "batch", "Test changes.", *paths, folder=peer)
            conflict = cli("field", "work", "batch", "Competing edit.", *paths, "--json")
            assert conflict.returncode and len(json.loads(conflict.stderr)["conflicts"]) == 2
            changes = cli("field", "status", *paths, "--after", token, "--json")
            delta = json.loads(changes.stdout)
            assert delta["entries"] == list(reversed(claim["entries"]))
            ids = [e["id"] for e in claim["entries"]]
            sample.run("--as", "ada", "renew", *(f"{n}:1" for n in ids))
            stale = cli("field", "done", str(ids[0]), "--json")
            assert stale.returncode and json.loads(stale.stderr)["conflicts"][0]["kind"] == "stale"
            finished = cli("field", "done", *(f"{n}:2" for n in ids), "--json", cwd=peer)
            assert not finished.returncode, finished.stderr
            assert not sample.run("status", *paths)["entries"]
            state("passed", peer)
            (peer / "upload.mjs").write_text("invalid")
            state("stale", peer)
            tested = cli("field", *diagnostic, cwd=peer)
            assert tested.returncode and json.loads(tested.stdout)["outcome"] != "passed"
            local = subprocess.run([sample.binary, "--as", "ada", *diagnostic], cwd=peer,
                                   env=env, text=True, capture_output=True, timeout=90)
            assert local.returncode and json.loads(local.stdout)["recorded"] is False
            assert state("passed")["attempts"] == first["attempts"]
            require(mission("show", mid))
            changed = cli("board", "decide", TOPIC, "Wait and check the destination.",
                          "--replaces", str(first["decision"]), "--json")
            assert changed.returncode == 0, changed.stderr
            assert state("stale")["attempts"] == first["attempts"]
            # A decision write retires the cached pass before any fresh show.
            assert mission("list")[0]["checks"]["problem"]
            require(mission("show", mid), "stale")
            field(*run)
            state("passed")
            require(mission("show", mid))
            revision(folder, env, "process.exit(0)\n", "Exit before running the tests")
            state("stale")
            assert field(*run, passed=False)["state"] in ("incomplete", "failed")
            # Neither the start nor the failed replay may leave a pass in the list.
            assert mission("list")[0]["checks"]["problem"]
            revision(folder, env, CORRECT, "Restore the upload")
            field(*run)
            state("passed")
            path = folder / "upload.test.mjs"
            original = path.read_text()
            path.write_text(original.replace(CASES[0], "different case"))
            revision(folder, env, CORRECT, "Rename one case")
            require(mission("show", mid), "changed")
            assert field(*run, passed=False)["state"] == "incomplete"
            path.write_text(original)
            revision(folder, env, CORRECT, "Restore the expected names")
            field(*run)
            state("passed")
            catalog = folder / ".vapor/checks.json"
            catalog.write_text(catalog.read_text().replace("upload.test.mjs", "../upload.test.mjs"))
            assert cli("field", "checks").returncode
            git(folder, env, "restore", ".vapor/checks.json")
            state("passed")
        with daemon(bins, home, env, lambda: cli("field", "--json")):
            state("passed")
            require(mission("show", mid))
            assert "checks" not in mission("edit", mid, "--clear-checks")
            require(mission("edit", mid, "--require-checks", TOPIC))
            assert TOPIC in cli("mission", "show", mid).stdout
        move_head_during_read(sample.binary, home, folder)
        print("Field replay passed across both CLIs, a mission, a concurrent commit, two worktrees, and a daemon restart.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bins", type=Path, default=HERE.parents[1] / "target/debug")
    verify(parser.parse_args().bins.resolve())
