#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Run check-test-scripts.py over throwaway files: what it must pass and what it must catch."""
from pathlib import Path
import subprocess
import sys
import tempfile

check = Path(__file__).resolve().with_name("check-test-scripts.py")


def verdict(body, path="crates/x/src/t.rs"):
    with tempfile.TemporaryDirectory(prefix="vapor-test-scripts-") as temp:
        (Path(temp) / path).parent.mkdir(parents=True)
        (Path(temp) / path).write_text(body)
        return subprocess.run([sys.executable, "-I", str(check), temp, path],
                              capture_output=True, text=True)


for name, body in (
        ("a data file", 'fs::write(&p, "x").unwrap();\nfs::set_permissions(&p, Permissions::from_mode(0o644)).unwrap();\n'),
        ("a mode read back", 'fs::write(&p, "x").unwrap();\nlet m = fs::metadata(&p).unwrap().mode();\n'),
        ("a private folder", 'fs::write(&p, "x").unwrap();\nDirBuilder::new().mode(0o700).create(&d).unwrap();\n'),
        ("a read-only directory descriptor", 'let dir = OpenOptions::new()\n    .read(true)\n'
         '    .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)\n    .open(&root);\n'
         'dir.set_permissions(Permissions::from_mode(0o700));\n'),
        ("the shared writer", 'vapor_test_support::write_executable(&p, "#!/bin/sh\\n", 0o755);\n'),
        ("the shared copy", 'vapor_test_support::copy_executable(&src, &p);\n'),
        ("fs::copy in production code",
         'std::fs::copy(&src, &p).unwrap();\n#[cfg(test)]\nmod tests {}\n'),
        ("chmod in production code",
         'Command::new("chmod").arg("+x").arg(&p).status().unwrap();\n'),
        ("fs::copy after a test-only function, before the test module",
         '#[cfg(test)]\nfn only_in_tests() {}\nstd::fs::copy(&src, &p).unwrap();\n'
         '#[cfg(test)]\nmod tests {}\n')):
    done = verdict(body)
    assert done.returncode == 0, (name, done.stderr)
    print(f"passes {name}")

for name, body in (
        ("fs::write then chmod", 'fs::write(&p, "x").unwrap();\nfs::set_permissions(&p, Permissions::from_mode(0o755)).unwrap();\n'),
        ("OpenOptions with a mode", 'let f = OpenOptions::new().write(true).create(true).mode(0o755).open(&p);\n'),
        ("a write next to a read-only open", 'let d = OpenOptions::new().read(true).open(&dir);\n'
         'fs::write(&p, "x");\nfs::set_permissions(&p, Permissions::from_mode(0o700));\n'),
        ("File::create then chmod", 'let mut f = File::create(&p).unwrap();\nf.write_all(b"x").unwrap();\nfs::set_permissions(&p, Permissions::from_mode(0o700)).unwrap();\n'),
        ("a four-digit mode", 'fs::write(&p, "x").unwrap();\nfs::set_permissions(&p, Permissions::from_mode(0o0755)).unwrap();\n'),
        ("a mode in a constant", 'const EXEC: u32 = 0o711;\nfs::write(&p, "x").unwrap();\nperms.set_mode(EXEC);\n'),
        ("a mode in a variable", 'fs::write(&p, "x").unwrap();\nperms.set_mode(mode);\n'),
        ("a mode from a nested call", 'fs::write(&p, "x").unwrap();\nperms.set_mode(exec_mode(1));\n'),
        ("a chmod 30 lines on", 'fs::write(&p, "x").unwrap();\n' + '\n' * 30 + 'perms.set_mode(0o755);\n'),
        ("permissions from another file", 'fs::write(&p, "x").unwrap();\nfs::set_permissions(&p, fs::metadata(&src).unwrap().permissions()).unwrap();\n')):
    done = verdict(body)
    assert done.returncode == 1 and "makes it executable" in done.stderr, (name, done.stderr)
    print(f"catches {name}")

for name, body, said in (
        ("fs::copy in a test module",
         '#[cfg(test)]\nmod tests {\nfn t() { std::fs::copy(&src, &p).unwrap(); }\n}\n', "copies a file"),
        ("chmod as a command in a test module",
         '#[cfg(all(test, unix))]\nmod tests {\nfn t() { Command::new("chmod").arg(&p); }\n}\n',
         "runs chmod")):
    done = verdict(body)
    assert done.returncode == 1 and said in done.stderr, (name, done.stderr)
    print(f"catches {name}")

# A test module kept in its own file: `tests.rs`, `..._tests.rs`, or a file in the module's
# own folder.
for name, path in (
        ("fs::copy in a tests.rs file", "crates/x/src/missions/tests.rs"),
        ("fs::copy in a file named after its module", "crates/x/src/missions_tests.rs"),
        ("fs::copy in a test module's folder", "crates/x/src/missions/tests/copy.rs")):
    done = verdict('fn t() { std::fs::copy(&src, &p).unwrap(); }\n', path)
    assert done.returncode == 1 and "copies a file" in done.stderr, (name, done.stderr)
    print(f"catches {name}")
