#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Run check-tracked-files.py over throwaway repositories: what it must pass and what it must catch."""
from pathlib import Path
import subprocess
import sys
import tempfile

check = Path(__file__).resolve().with_name("check-tracked-files.py")


def verdict(files):
    with tempfile.TemporaryDirectory(prefix="vapor-tracked-") as temp:
        repo = Path(temp)
        subprocess.run(["git", "init", "-q", str(repo)], check=True)
        for name, body in files.items():
            (repo / name).parent.mkdir(parents=True, exist_ok=True)
            (repo / name).write_bytes(body)
        subprocess.run(["git", "-C", str(repo), "add", "-f", "--", *files], check=True)
        return subprocess.run([sys.executable, "-I", str(check), str(repo)], capture_output=True, text=True)


CLEAN = {
    "src/new.rs": b"// Copyright 2026 XTE Industries LLC\n// SPDX-License-Identifier: MIT\n",
    "vendor/lib.rs": b"// Copyright 2026 Example\n// SPDX-License-Identifier: FSL-1.1-MIT\n",
    "src/lib.rs": b'let cwd = "/Users/dev/src/vapor";\nlet home = "/home/alice/repo";\n',
    "docs/guide.md": b"Your files live in `/Users/you/` or `/home/you/`.\n",
    "crates/x/proptest-regressions/t.txt": b'cc 1 # shrinks to "/Users/zqaaaaa/a.rs"\n',
    "image.bin": b"\0binary /Users/somebody/ bytes",
    "src/opt.rs": b'"/opt/homebrew/bin" and "/home" alone\n',
}
done = verdict(CLEAN)
assert done.returncode == 0, done.stderr
print("passes: placeholder names, generated proptest inputs, binary files, paths without a home folder")

for name, files, expected in (
        ("old license in a new file",
         {"scripts/task.py": b"#!/usr/bin/env python3\n# Copyright 2026 XTE Industries LLC\n# SPDX-License-Identifier: FSL-1.1-MIT\n"},
         "scripts/task.py:3: replace the old Vapor license header"),
        ("compiled Python", {"scripts/__pycache__/x.cpython-315.pyc": b"\x00"}, "compiled Python must not be tracked"),
        ("a stray .pyc", {"tool.pyc": b"x"}, "compiled Python must not be tracked"),
        ("a macOS home path", {"src/a.rs": b'let p = "/Users/jsmith/src/app";\n'},
         "src/a.rs:1: home-folder path /Users/jsmith/"),
        ("a Linux home path", {"notes.md": b"ok\nsee /home/runner7/work/x\n"},
         "notes.md:2: home-folder path /home/runner7/")):
    done = verdict({**CLEAN, **files})
    assert done.returncode == 1 and expected in done.stderr, (name, done.stderr)
    print(f"catches {name}: {done.stderr.strip().splitlines()[0]}")
