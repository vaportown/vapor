# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Exercise an unpacked candidate against the releases and Rex pinned in this directory."""
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

import old
import rex


def programs(root, version):
    old.fetch(root, root / "cache", version)
    name = f"vapor-v{version}-{old.TARGET}"
    with tarfile.open(root / old.PAGE / f"v{version}" / f"{name}.tar.gz") as archive:
        archive.extractall(root, filter="data")
    return root / name


def rehearse(candidate):
    fixture = Path(__file__).resolve().parents[1] / "test-rex-recovery.py"
    with tempfile.TemporaryDirectory(prefix="vapor-upgrade-") as folder:
        root = Path(folder)
        terminal = rex.fetch(root / "cache")
        env = dict(os.environ, PATH=f"{terminal.parent}:{os.environ['PATH']}")

        def run(message, *options):
            print(message, flush=True)
            subprocess.run([sys.executable, "-B", fixture, candidate, *options], env=env, check=True)

        run("Recover with the candidate.")
        for previous in dict.fromkeys((old.STABLE, "0.8.14", "0.8.7")):
            run(f"Replace both programs from {previous}.", "--from-stable", programs(root, previous))
        run("Replace the service from 0.7.35.", programs(root, "0.7.35"))


if __name__ == "__main__":
    os.umask(0o077)
    rehearse(Path(sys.argv[1]).resolve())
