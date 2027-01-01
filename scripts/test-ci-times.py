#!/usr/bin/env python3
# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Check the timestamps that Cargo sees after CI restores main's build."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

script = Path(__file__).with_name("ci-times.py").resolve()


def run(*args, success=True):
    result = subprocess.run(args, env=env, cwd=repo, capture_output=True)
    assert (result.returncode == 0) == success, (args, result.stderr)
    return result.stdout


def commit():
    run("git", "add", "-A")
    run("git", "-c", "user.name=Tester", "-c", "user.email=test@example.invalid", "commit", "-qm", "Fixture")
    return run("git", "rev-parse", "HEAD")


def stamp(name):
    return (repo / name).lstat().st_mtime_ns


def restore():
    run(sys.executable, "-IB", script, "restore")


with tempfile.TemporaryDirectory() as temp:
    root = Path(temp)
    repo = root / "source tree"
    repo.mkdir()
    env = dict(PATH=os.environ["PATH"], HOME=temp, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    run("git", "init", "-q", "--template=")
    (repo / ".gitignore").write_text("target/\n")
    (repo / "target").mkdir()
    (repo / "app/images").mkdir(parents=True)
    (repo / "store").mkdir()
    for name in ("app/images/a b", "app/helper", "store/build.rs", "store/one", "store/two", "mode", "old\nname"):
        (repo / name).write_text(name)
    outside = root / "outside"
    outside.write_text("unchanged")
    (repo / "scripts").mkdir()
    shutil.copyfile(script, repo / "scripts/ci-times.py")
    marker = repo / "target/.saved-from"
    first = commit().decode().strip()
    saved = {}
    for i, name in enumerate(("app/images", "app/images/a b", "app/helper", "store/build.rs", "store/one",
                              "store/two", "mode", "old\nname")):
        value = 1_600_000_000_000_000_001 + i
        os.utime(repo / name, ns=(value, value), follow_symlinks=False)
        saved[name] = stamp(name)
    external_time = outside.stat().st_mtime_ns
    run(sys.executable, "-IB", script, "save")
    assert marker.read_text().strip() == first

    # Different checkout times alone must not invalidate the image directory or the package.
    for name in saved:
        os.utime(repo / name, follow_symlinks=False)
    restore()
    assert all(stamp(name) == value for name, value in saved.items())

    (repo / "app/helper").write_text("another version")
    (repo / "mode").chmod(0o755)
    (repo / "store/two").unlink()
    (repo / "old\nname").rename(repo / "new\nname")
    (repo / "added").write_text("new")
    commit()
    changed = ("app", "app/helper", "mode", "store", "store/build.rs", "new\nname", "added")
    for name in changed:
        os.utime(repo / name, (10, 10))
    restore()
    for name in changed:
        assert stamp(name) > max(saved.values()), name
    for name in ("app/images", "app/images/a b", "store/one"):
        assert stamp(name) == saved[name], name
    assert outside.stat().st_mtime_ns == external_time
    assert not (repo / "store/two").exists()
    run("git", "diff", "--quiet", "HEAD")

    (repo / "app/helper").write_text("local edit")
    run(sys.executable, "-IB", script, "restore", success=False)
    run(sys.executable, "-IB", script, "save", success=False)
    run("git", "restore", "app/helper")
    times = repo / "target/.source-times.json"
    good = times.read_bytes()
    wrong = json.loads(good)
    wrong["commit"] = "0" * 40
    invalid = json.loads(good)
    invalid["entries"]["store/one"][1] = -1
    for data in (None, b"bad json", json.dumps(wrong).encode(), json.dumps(invalid).encode()):
        if data is None:
            times.unlink()
        else:
            times.write_bytes(data)
        os.utime(repo / "store/one", (10, 10))
        restore()
        assert stamp("store/one") > max(saved.values())

    times.write_bytes(good)
    # Checkout rules can change bytes even when the Git blob ID stays the same.
    (repo / ".gitattributes").write_text("store/one text eol=crlf\n")
    commit()
    restore()
    assert stamp("store/one") > max(saved.values())

    times.unlink()
    times.symlink_to(outside)
    run(sys.executable, "-IB", script, "restore", success=False)
    assert outside.stat().st_mtime_ns == external_time
    times.unlink()

    # Cargo follows a symlink to read its modification time. A newly linked source
    # can therefore look older than an executable built from different contents.
    (repo / ".gitattributes").unlink()
    commit()
    os.utime(repo / "store/one", (10, 10))
    run(sys.executable, "-IB", script, "save")
    run(sys.executable, "-IB", script, "can-restore")
    # No repository or credentials. The shell must stop before querying for a build.
    for target in ("../store/one", "../../outside"):
        (repo / "app/helper").unlink()
        (repo / "app/helper").symlink_to(target)
        commit()
        if target == "../store/one":
            assert (repo / "app/helper").stat().st_mtime == 10
        run(sys.executable, "-IB", script, "restore", success=False)
        result = run("bash", script.with_name("ci.sh"), "restore", "test")
        assert b"compiles everything" in result, result
    assert outside.stat().st_mtime_ns == external_time
    print("CI input times cover edits, removals, links, checkout rules, and older builds.")
