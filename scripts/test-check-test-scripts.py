#!/usr/bin/env python3
"""Run check-test-scripts.py over throwaway files: what it must pass and what it must catch."""
from pathlib import Path
import subprocess
import sys
import tempfile

check = Path(__file__).resolve().with_name("check-test-scripts.py")


def verdict(body):
    with tempfile.TemporaryDirectory(prefix="vapor-test-scripts-") as temp:
        (Path(temp) / "crates/x").mkdir(parents=True)
        (Path(temp) / "crates/x/t.rs").write_text(body)
        return subprocess.run([sys.executable, "-I", str(check), temp, "crates/x/t.rs"],
                              capture_output=True, text=True)


for name, body in (
        ("a data file", 'fs::write(&p, "x").unwrap();\nfs::set_permissions(&p, Permissions::from_mode(0o644)).unwrap();\n'),
        ("a mode read back", 'fs::write(&p, "x").unwrap();\nlet m = fs::metadata(&p).unwrap().mode();\n'),
        ("a private folder", 'fs::write(&p, "x").unwrap();\nDirBuilder::new().mode(0o700).create(&d).unwrap();\n'),
        ("the shared writer", 'vapor_test_support::write_executable(&p, "#!/bin/sh\\n", 0o755);\n'),
        ("the shared copy", 'vapor_test_support::copy_executable(&src, &p);\n'),
        ("fs::copy in production code",
         'std::fs::copy(&src, &p).unwrap();\n#[cfg(test)]\nmod tests {}\n'),
        ("chmod in production code",
         'Command::new("chmod").arg("+x").arg(&p).status().unwrap();\n')):
    done = verdict(body)
    assert done.returncode == 0, (name, done.stderr)
    print(f"passes {name}")

for name, body in (
        ("fs::write then chmod", 'fs::write(&p, "x").unwrap();\nfs::set_permissions(&p, Permissions::from_mode(0o755)).unwrap();\n'),
        ("OpenOptions with a mode", 'let f = OpenOptions::new().write(true).create(true).mode(0o755).open(&p);\n'),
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
