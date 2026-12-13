#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Exercise the packaged person CLI on loopback in a verified private Linux network namespace."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import time


# spec[verify app.install.binding]
def check_app(tools, home, env, own, other):
    """Render identical pins from two homes with the signed app fixture."""
    def field(*args, data=None, **context):
        return subprocess.run([tools / "vapor", "field", *args], cwd=home, env=env | context,
                              input=json.dumps(data) if data is not None else "", text=True,
                              capture_output=True, timeout=8)

    query = {"project": "reading", "pins": ["observation/first#r1"]}
    for key, text in [("first", own), ("second", "Unselected note")]:
        entry = {"project": query["project"], "scope": "reading", "operation_id": key,
                 "reference": f"observation/{key}", "expected_revision": 0,
                 "body": {"kind": "observation", "text": text, "source": {"kind": "firsthand"}}}
        write = field("memory", "write", "--stdin", data=entry)
        write.check_returncode()
        assert json.loads(write.stdout)["receipt"]["reference"] == f"observation/{key}#r1"

    fixture = Path(__file__).resolve().parents[1] / "crates/vapor-proto/fixtures/portable-app-v1.json"
    versions = json.loads(fixture.read_bytes())
    path = home / "reading.vapor-app.json"
    search = ["memory", "search", "--stdin", "--app", path, "--digest"]
    for key in ("release", "update"):
        app = versions[key]
        path.write_bytes(json.dumps(app, separators=(",", ":"), ensure_ascii=False).encode())
        preview = field("app", "inspect", path)
        preview.check_returncode()
        assert app["digest"] in preview.stdout and app["publisher"] in preview.stdout
        assert own not in preview.stdout and other not in preview.stdout
        if key == "update":
            stale = field(*search, versions["release"]["digest"], data=query)
            assert stale.returncode != 0 and not stale.stdout and "reviewed digest" in stale.stderr
        denied = field(*search, app["digest"], data=query, VAPOR_SESSION_ID="wrapped-fixture")
        assert denied.returncode != 0 and not denied.stdout
        result = field(*search, app["digest"], data=query)
        result.check_returncode()
        assert query["pins"][0] in result.stdout and own in result.stdout
        assert other not in result.stdout and "Unselected note" not in result.stdout
        assert ("Group by author" in result.stdout) == (key == "update")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("archive", type=Path)
    parser.add_argument("parent_netns", type=int)
    args = parser.parse_args()
    if sys.platform != "linux" or args.parent_netns <= 0 or os.stat("/proc/self/ns/net").st_ino == args.parent_netns:
        raise RuntimeError("A separate Linux network namespace is required")
    devices = {row.split(":")[0].strip() for row in Path("/proc/net/dev").read_text().splitlines()[2:]}
    if devices != {"lo"}:
        raise RuntimeError("Only the fixture loopback may exist")
    with tempfile.TemporaryDirectory(prefix="vapor-field-package-") as stage:
        with tarfile.open(args.archive) as archive:
            archive.extractall(stage, filter="data")
        (tools,) = Path(stage).iterdir()
        for name, own, other in [("north", "Harbor note", "Valley note"), ("south", "Valley note", "Harbor note")]:
            exercise(tools, name, own, other)
        print("Both packaged hosts showed their own selected revision in both signed app versions.")


def exercise(tools, name, own, other):
    with tempfile.TemporaryDirectory(prefix="vapor-feedback-") as directory:
        home = Path(directory)
        config = home / ".config" / "vapor"
        config.mkdir(parents=True, mode=0o700)
        (config / "host-id").write_text(f"feedback-{name}\n")
        (config / "host-id").chmod(0o600)
        env = {"HOME": directory, "TMPDIR": directory, "PATH": os.defpath, "VAPOR_TELEMETRY_DISABLED": "1", "DO_NOT_TRACK": "1"}
        host = subprocess.Popen([tools / "vapord", "--state", config / "pool.json", "--probe-interval-secs", "0"],
                                env=env, cwd=home, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            def run(op, data):
                return subprocess.run([tools / "vapor", "field", "feedback", op, "--stdin"],
                                      input=json.dumps(data), text=True, cwd=home, env=env,
                                      capture_output=True, timeout=5)

            project = {"project": "offline-feedback"}
            for _ in range(100):
                if host.poll() is not None:
                    raise RuntimeError("Disposable host exited")
                read = run("coverage", project)
                if read.returncode == 0:
                    break
                time.sleep(0.05)
            # The managed state layout puts the person file where the unmodified CLI expects it.
            assert (home / ".local/share/vapor/local-token").is_file()
            assert read.returncode == 0 and json.loads(read.stdout)["mode"] is None
            assert run("enroll", {**project, "mode": "intensive", "until": int(time.time()) + 60}).returncode == 0
            cohort = run("export", project)
            assert cohort.returncode == 0
            scorer = Path(__file__).with_name("eval-field-retrieval.py")
            sample = subprocess.run([sys.executable, scorer, "sample"], input=cohort.stdout, text=True,
                                    check=True, capture_output=True, timeout=5)
            digest = json.loads(sample.stdout)["cohort_digest"]
            scores = subprocess.run([sys.executable, scorer, "score", "--cohort", digest], input=cohort.stdout,
                                    text=True, check=True, capture_output=True, timeout=5)
            assert json.loads(scores.stdout)["eligible"] == 0
            assert run("enroll", {**project, "mode": "off"}).returncode == 0
            assert run("export", project).returncode != 0
            check_app(tools, home, env, own, other)
        finally:
            host.terminate()
            try:
                host.wait(timeout=5)
            except subprocess.TimeoutExpired:
                host.kill()
                host.wait()


if __name__ == "__main__":
    main()
