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
    with tempfile.TemporaryDirectory(prefix="vapor-feedback-") as directory:
        home = Path(directory)
        config = home / ".config" / "vapor"
        config.mkdir(parents=True, mode=0o700)
        (config / "host-id").write_text("feedback-fixture\n")
        (config / "host-id").chmod(0o600)
        with tarfile.open(args.archive) as archive:
            archive.extractall(home / "package", filter="data")
        (tools,) = (home / "package").iterdir()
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
        finally:
            host.terminate()
            try:
                host.wait(timeout=5)
            except subprocess.TimeoutExpired:
                host.kill()
                host.wait()


if __name__ == "__main__":
    main()
