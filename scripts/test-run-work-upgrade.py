# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Test the operator adapter with synthetic artifacts and an ephemeral test key.

Run python3 -IB scripts/test-run-work-upgrade.py target/debug after building
vapor and vapord. Requires OpenSSL 3+. No guest, account, or network needed.
"""

import fcntl
import hashlib
import json
import os
from pathlib import Path
import runpy
import shutil
import sqlite3
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
FIXTURE = runpy.run_path(str(HERE / "test-work-upgrade.py"))
ADAPTER = HERE / "run-work-upgrade.py"


def test_observations():
    read = runpy.run_path(str(ADAPTER))["observation"]
    plan = {"from": "a" * 64, "to": "b" * 64, "image": "c" * 64}
    valid = dict(job="job", clone="clone", outcome="passed", old_sha256=plan["from"],
                 new_sha256=plan["to"], image_sha256=plan["image"], cleaned_up=True,
                 clean_guest=True, gatekeeper="known_developers", signatures_verified=True,
                 in_place=True, opened_project=True)
    data = json.dumps(valid).encode()
    assert read(data, "job", "clone", plan) == valid
    invalid = [b"", data + data, b'{"cleaned_up":false,' + data[1:], data + b" " * 8192]
    for name, value in valid.items():
        invalid.append(json.dumps({k: v for k, v in valid.items() if k != name}).encode())
        invalid.append(json.dumps({**valid, name: 1 if value is True else "other"}).encode())
    for raw in invalid:
        try:
            read(raw, "job", "clone", plan)
        except (ValueError, RuntimeError):
            continue
        raise AssertionError("Accepted an incomplete or altered driver result")


DRIVER = """
import hashlib, json, os, sys
from pathlib import Path
job, clone, old, new, image = sys.argv[1:]
assert not any(k.startswith("VAPOR_") for k in os.environ)
assert all(Path(p).parent == Path.cwd() and not Path(p).stat().st_mode & 0o222
           for p in [old, new, image, __file__])
with marker.open("a") as log:
    print(job, clone, file=log)
def digest(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()
report = dict(job=job, clone=clone, outcome="passed", cleaned_up=True)
if mode == "failed":
    report["outcome"] = "failed"
else:
    report.update(old_sha256=digest(old), new_sha256=digest(new), image_sha256=digest(image),
                  gatekeeper="known_developers", clean_guest=True, signatures_verified=True,
                  in_place=True, opened_project=True, cleaned_up=mode != "leftover")
print(json.dumps(report))
"""


def exercise(host, runner):
    root = runner.directory
    adapter = root / ADAPTER.name
    shutil.copyfile(ADAPTER, adapter)
    marker = root / "launched"
    marker.touch()
    old, new, image, plan = [root / name for name in ("old", "new", "image", "driver")]
    for path in (old, new, image):
        path.write_bytes(path.name.encode())
    key = root / "fixture.pem"
    vapor = host.programs / "vapor"
    state = host.home / ".local/state/vapor/upgrade-runner"
    owner = host.mission("Check the approved upgrade.")
    destination = host.mission("Collect the signed result.")

    def approve(name, mode="passed"):
        plan.write_text(f"#!{sys.executable} -I\nfrom pathlib import Path\n"
                        f"marker = Path({str(marker)!r})\nmode = {mode!r}\n" + DRIVER)
        plan.chmod(0o700)
        builds = [hashlib.sha256(p.read_bytes()).hexdigest() for p in (old, new, image, plan)]
        r = host.record("start", name, "Test the upgrade", "Check the guest", "--mission", owner)
        r = host.record("upgrade", r["id"], r["revision"], "test-mac", *builds)
        return host.record("authorize", r["id"], r["revision"], runner.public)

    def invoke(r, *, ok=False, recovery=None, env=None, **change):
        inputs = dict(vapor=vapor, project=r["project"], job=r["upgrade"]["job"])
        if not recovery:
            inputs.update(runner="test-mac", previous=old, candidate=new, image=image,
                          plan=plan, openssl=runner.openssl, key=key)
        inputs.update(change)
        args = [sys.executable, "-IB", adapter, str(r["id"])]
        for k, v in inputs.items():
            args.extend(["--" + k, str(v)])
        if recovery:
            args.append("--" + recovery)
        p = subprocess.run(args, env=env or host.env, cwd=host.project, capture_output=True,
                           timeout=45, stdin=subprocess.DEVNULL)
        assert p.returncode == (0 if ok else 1), (p.stdout, p.stderr)
        assert b"Traceback" not in p.stderr and b"PRIVATE KEY" not in p.stderr
        return p.stderr

    def lost_reply(verb):
        shim = root / "vapor-wrapper"
        shim.write_text(f"#!{sys.executable} -I\nimport subprocess, sys\n"
                        f"if {verb!r} == 'transfer' and sys.argv[2] == 'receipt':\n"
                        f"    subprocess.check_output([{str(vapor)!r}, 'work', 'transfer',"
                        f" *sys.argv[3:5], 'mission', {destination!r}, '--json'])\n"
                        f"p = subprocess.run([{str(vapor)!r}, *sys.argv[1:]], stdout=subprocess.PIPE)\n"
                        f"if sys.argv[2] != {verb!r}: sys.stdout.buffer.write(p.stdout)\n"
                        "sys.exit(p.returncode)\n")
        shim.chmod(0o700)
        return shim

    def inspect(r):
        return host.record("show", r["id"])

    r = approve("operator.good")
    other = host.home / "alternate"
    other.mkdir()
    second = FIXTURE["TestRunner"](other, host.env)
    checkout = host.project / "driver"
    shutil.copy2(plan, checkout)
    changed_plan = root / "changed-driver"
    changed_plan.write_bytes(plan.read_bytes() + b"\n")
    changed_plan.chmod(0o700)
    for changed in (dict(project="a" * 64), dict(job="1" * 32), dict(runner="peer"),
                    dict(previous=new), dict(candidate=old), dict(image=old), dict(plan=checkout),
                    dict(plan=changed_plan), dict(key=second.directory / "fixture.pem")):
        invoke(r, **changed)
    invoke(r, env={**host.env, "VAPOR_SESSION_ID": "test"})
    with (state / "host.lock").open("ab") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        assert b"locked" in invoke(r)
    assert inspect(r)["upgrade"]["phase"] == "authorized"
    assert not marker.read_bytes()
    invoke(r, ok=True)
    passed = inspect(r)["upgrade"]
    assert passed["phase"] == {"settled": "passed"}
    invoke(r)
    assert marker.read_text().split() == [passed["job"], passed["clone_id"]]

    failed = approve("operator.failed", "failed")
    invoke(failed)
    assert inspect(failed)["upgrade"]["phase"] == {"settled": "failed"}

    # A missing response on either side of the driver must not start it again.
    for verb, mode, count in (("claim", "passed", 2), ("cleanup", "leftover", 3),
                              ("receipt", "passed", 4), ("transfer", "passed", 5)):
        r = approve("operator." + verb, mode)
        invoke(r, vapor=lost_reply(verb))
        invoke(r)
        current = inspect(r)
        if verb in ("receipt", "transfer"):
            if verb == "transfer":
                assert current["owner"] == {"mission": destination}
                assert current["upgrade"]["phase"] == "claimed"
            else:
                assert current["upgrade"]["phase"] == {"settled": "passed"}
                # [work.request] The owner can start a different action after settlement.
                current = host.record("pending", r["id"], current["revision"], "package", "Check package")
            invoke(r, recovery="resume-receipt", ok=True)
            after = inspect(r)
            assert after["upgrade"]["phase"] == {"settled": "passed"}
            if verb == "receipt":
                assert after["pending"] == current["pending"] and after["revision"] == current["revision"]
        else:
            assert current["upgrade"]["phase"] == "claimed"
            invoke(r, recovery="confirm-idle")
            invoke(r, recovery="resume-receipt")
            resolved = host.record("inconclusive", r["id"], current["revision"], "Checked the isolated runner.")
            pending = host.record("pending", r["id"], resolved["revision"], "publish", "Check publication")
            assert b"Inspect request" in invoke(r)
            invoke(r, recovery="confirm-idle", ok=True)
            assert inspect(r) == pending
        assert b"already recorded" in invoke(r)
        assert len(marker.read_text().splitlines()) == count

    with sqlite3.connect(state / "runs.db") as db:
        rows = db.execute("SELECT job, state, report FROM runs ORDER BY rowid").fetchall()
    assert len(rows) == 6 and all(row[1] == "done" for row in rows)
    assert json.loads(rows[0][2])["clone"] == passed["clone_id"]
    assert rows[2][2] is None and rows[3][2] is None


def main():
    if not __debug__ or len(sys.argv) != 2:
        raise SystemExit("Run python3 -IB scripts/test-run-work-upgrade.py target/debug")
    os.umask(0o077)
    test_observations()
    programs = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="vwr-") as temp:
        root = Path(temp).resolve()
        host = FIXTURE["Fixture"](programs, root)
        runner = FIXTURE["TestRunner"](root, host.env)
        with host.daemon():
            exercise(host, runner)
    print("PASS: operator inputs, signed results, host lock, cleanup, lost replies, and recovery")


if __name__ == "__main__":
    main()
