# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Exercise signed upgrade requests offline with a private daemon and two missions.

Run python3 -IB scripts/test-work-upgrade.py target/debug after building vapor
and vapord. Requires OpenSSL 3 or later. No guest, client login, or installed
service participates. The fixture signs synthetic observations only.
"""

from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import hashlib
import json
import re
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time


class Fixture:
    def __init__(self, programs, home):
        self.programs = programs
        self.home = home
        self.project = home / "project"
        self.project.mkdir()
        self.socket = home / "v.sock"
        self.config = home / ".config/vapor"
        self.config.mkdir(parents=True, mode=0o700)
        tools = home / "bin"
        tools.mkdir()
        rex = tools / "rex"
        rex.write_text("#!/bin/sh\nexit 1\n")
        rex.chmod(0o700)
        self.env = dict(HOME=str(home), PATH=f"{tools}:/usr/bin:/bin", TMPDIR=f"{home}/",
                        USER="test", SHELL="/bin/sh", REX_SERVER=f"unix://{home}/rex.sock",
                        VAPOR_DAEMON_URL=f"unix://{self.socket}", VAPOR_DISABLE_UPDATES="1",
                        VAPOR_SHEPHERD="0", DO_NOT_TRACK="1")

    @contextmanager
    def daemon(self):
        self.socket.unlink(missing_ok=True)
        cmd = [self.programs / "vapord", "--socket", self.socket, "--state",
               self.config / "pool.json", "--probe-interval-secs", "0"]
        process = subprocess.Popen(cmd, cwd=self.project, env=self.env, stdin=subprocess.DEVNULL,
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            deadline = time.monotonic() + 20
            while True:
                if process.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError("The fixture daemon did not start.")
                if self.socket.is_socket():
                    ready = subprocess.run([self.programs / "vapor", "work", "list", "--json"],
                                           cwd=self.project, env=self.env, capture_output=True,
                                           stdin=subprocess.DEVNULL, timeout=10)
                    if ready.returncode == 0:
                        break
                time.sleep(0.05)
            yield
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
                    raise

    def invoke(self, *args):
        cmd = [self.programs / "vapor", *map(str, args)]
        return subprocess.run(cmd, cwd=self.project, env=self.env, stdin=subprocess.DEVNULL,
                              capture_output=True, timeout=30)

    def cli(self, *args, reject=False):
        done = self.invoke(*args)
        if reject:
            assert done.returncode > 0, f"Expected {args[:2]} to be refused"
        elif done.returncode:
            raise RuntimeError(f"{args[:2]} failed: {done.stderr.decode(errors='replace')}")
        return done.stdout

    def mission(self, brief):
        return json.loads(self.cli("mission", "create", brief, "--every", "1d", "--json"))["id"]

    def record(self, *args):
        item, = json.loads(self.cli("work", *args, "--json"))["items"]
        return item["record"]


class TestRunner:
    def __init__(self, root, env):
        self.directory = root / "runner"
        self.directory.mkdir(mode=0o700)
        self.env = env
        self.openssl = shutil.which("openssl")
        version = self.run("version") if self.openssl else b""
        match = re.match(rb"OpenSSL (\d+)[.]", version)
        if not match or int(match[1]) < 3:
            raise RuntimeError("Put OpenSSL 3 or later on PATH.")
        self.run("genpkey", "-algorithm", "ED25519", "-out", "fixture.pem")
        der = self.run("pkey", "-in", "fixture.pem", "-pubout", "-outform", "DER")
        assert der[:-32] == bytes.fromhex("302a300506032b6570032100")
        self.public = der[-32:].hex()

    def run(self, *args):
        return subprocess.check_output([self.openssl, *args], cwd=self.directory,
                                       env=self.env, stdin=subprocess.DEVNULL, timeout=10)

    def sign(self, statement):
        assert statement and not statement.endswith(b"\n")
        (self.directory / "statement").write_bytes(statement)
        signature = self.run("pkeyutl", "-sign", "-rawin", "-inkey", "fixture.pem",
                             "-in", "statement")
        assert len(signature) == 64
        return signature.hex()


def exercise(host, runner):
    # [work.request] Both proposals share a runner. Their distinct work IDs
    # cannot each spend the display while the first claim is outstanding.
    builds = [hashlib.sha256(s).hexdigest() for s in (b"old", b"new", b"image", b"plan")]

    def proposal(mission, key):
        start = host.record("start", key, "Test an upgrade", "Check the guest", "--mission", mission)
        proposed = host.record("upgrade", start["id"], start["revision"], "test-mac", *builds)
        assert proposed["upgrade"]["phase"] == "proposed"
        assert proposed["project"] == hashlib.sha256(f"dir:{host.project}".encode()).hexdigest()
        return proposed

    def change(r, verb, *args):
        return host.record(verb, r["id"], r["revision"], *args)

    def reject(r, verb, *args):
        host.cli("work", verb, r["id"], r["revision"], *args, reject=True)
        assert host.record("show", r["id"])["revision"] == r["revision"]

    def sign(r, *args):
        statement = host.cli("work", "statement", r["id"], *args)
        assert r["upgrade"]["job"].encode() in statement
        assert all(digest.encode() in statement for digest in builds)
        return runner.sign(statement)

    with host.daemon():
        owner = host.mission("Test signed builds.")
        destination = host.mission("Check the release result.")
        # Saving the preference alone cannot authorize the pending proposal.
        assert json.loads(host.cli("guidance", "--json")) == []
        host.cli("guidance", "set", "release.tests", 0, "claude,codex,agy",
                 "Use a disposable guest for upgrade tests.")
        host.cli("guidance", "set", "release.tests", 0, "all", "Read the plan.", "--global")
        both = json.loads(host.cli("guidance", "--json"))
        assert sorted(row["global"] for row in both) == [False, True]
        project = host.project
        host.project = host.home / "other"
        host.project.mkdir()
        assert json.loads(host.cli("guidance", "--json")) == [row for row in both if row["global"]]
        host.project = project
        first = proposal(owner, "upgrade.first")
        host.cli("work", "statement", first["id"], "claim", reject=True)
        allowed = change(first, "authorize", runner.public)
        claim = sign(allowed, "claim")
        peer = change(proposal(owner, "upgrade.second"), "authorize", runner.public)
        other_claim = sign(peer, "claim")
        reject(allowed, "claim", other_claim)

        # Race identical claims, discard the successful reply, and reopen the database.
        with ThreadPoolExecutor(max_workers=2) as pool:
            attempts = [pool.submit(host.invoke, "work", "claim", allowed["id"],
                                    allowed["revision"], claim) for _ in range(2)]
            first_code, second_code = sorted(t.result().returncode for t in attempts)
            assert first_code == 0 < second_code, (first_code, second_code)

    with host.daemon():
        assert json.loads(host.cli("guidance", "--json")) == both
        host.cli("guidance", "revoke", "release.tests", 2, reject=True)
        job = host.record("show", allowed["id"])
        assert job["upgrade"]["phase"] == "claimed"
        assert job["pending"][0] == allowed["upgrade"]["job"]
        host.cli("work", "claim", allowed["id"], allowed["revision"], claim, reject=True)
        reject(job, "claim", claim)
        reject(job, "resolve", job["pending"][0], "Passed")
        reject(peer, "claim", other_claim)
        result = sign(job, "receipt", "passed", "vm-1")
        moved = change(job, "transfer", "mission", destination)
        assert moved["owner"] == {"mission": destination}
        assert moved["upgrade"] == job["upgrade"]
        assert moved["pending"] == job["pending"]
        reject(moved, "receipt", "failed", "vm-1", result)
        reject(moved, "receipt", "passed", "vm-2", result)
        passed = change(moved, "receipt", "passed", "vm-1", result)
        assert passed["upgrade"]["phase"] == {"settled": "passed"}
        assert passed["pending"] is None
        reject(passed, "pending", allowed["upgrade"]["job"], "Another action")
        reject(passed, "upgrade", "test-mac", *builds)
        change(passed, "finish", "Confirmed the signed upgrade result.")

        # A second job can claim the runner after the first finishes. The same
        # runner's signature for the previous job cannot prove a second pass.
        second = change(peer, "claim", other_claim)
        reject(second, "receipt", "passed", "vm-1", result)
        stopped = sign(second, "receipt", "never_started", "none")
        failed = change(second, "receipt", "never_started", "none", stopped)
        assert failed["upgrade"]["phase"] == {"settled": "never_started"}
        reject(failed, "finish", "Upgrade passed.")

        paused = change(proposal(owner, "upgrade.pause"), "authorize", runner.public)
        before_pause = sign(paused, "claim")
        host.cli("mission", "pause", owner)
        cancelled = host.record("show", paused["id"])
        assert cancelled["upgrade"]["phase"] == "revoked"
        reject(cancelled, "claim", before_pause)
        host.cli("mission", "resume", owner)
        reject(cancelled, "claim", before_pause)

        unused = change(proposal(owner, "upgrade.unused"), "authorize", runner.public)
        before_revoke = sign(unused, "claim")
        revoked = change(unused, "revoke")
        reject(revoked, "claim", before_revoke)

        host.cli("guidance", "revoke", "release.tests", 1)
        host.cli("guidance", "set", "release.tests", 0, "all", "Stale edit.", reject=True)
        host.cli("guidance", "revoke", "release.tests", 1, "--global")
        assert host.record("show", second["id"])["upgrade"] == failed["upgrade"]


def main():
    if not __debug__:
        raise SystemExit("Use Python without -O to run the assertions.")
    if len(sys.argv) != 2:
        raise SystemExit("Usage: test-work-upgrade.py <folder with vapor and vapord>")
    programs = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="vwu-") as temporary:
        root = Path(temporary).resolve()
        host = Fixture(programs, root)
        exercise(host, TestRunner(root, host.env))
    print("PASS: upgrade proposal, signed claim, restart, handoff, runner contention, and revocation")


if __name__ == "__main__":
    main()
