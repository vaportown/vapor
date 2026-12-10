#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Run check-platform-cfg.py over throwaway repositories: what it must pass and what it must catch."""
from pathlib import Path
import json
import subprocess
import sys
import tempfile

check = Path(__file__).resolve().with_name("check-platform-cfg.py")
LEDGER = "scripts/platform-ledger.json"


def git(repo, *args):
    subprocess.run(["git", "-C", str(repo), *args], check=True, capture_output=True)


def write(repo, files, ledger):
    for name, body in files.items():
        (repo / name).parent.mkdir(parents=True, exist_ok=True)
        (repo / name).write_text(body)
    git(repo, "add", "-f", "--", *files)
    if ledger is not None:
        (repo / "scripts").mkdir(exist_ok=True)
        (repo / LEDGER).write_text(json.dumps({"files": ledger}))
        git(repo, "add", "-f", "--", LEDGER)


def run(files, ledger, *flags, base=None):
    """Check `files` with `ledger`; with `base`, a first commit holds (files, ledger) of the base."""
    with tempfile.TemporaryDirectory(prefix="vapor-platform-cfg-") as temp:
        repo = Path(temp)
        git(repo, "init", "-q")
        if base is not None:
            write(repo, *base)
            git(repo, "-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-qm", "base")
            flags = (*flags, "--base", "HEAD")
            for name in base[0]:
                if name not in files:
                    git(repo, "rm", "-q", "--", name)
        write(repo, files, ledger)
        done = subprocess.run([sys.executable, "-I", str(check), *flags, str(repo)], capture_output=True, text=True)
        written = repo / LEDGER
        return done, json.loads(written.read_text())["files"] if written.exists() else None


FILES = {
    "crates/a/src/lib.rs": '#[cfg(unix)]\nfn a() {}\n#[cfg(not(target_os = "macos"))]\nfn b() {}\n#[cfg(test)]\nmod t {}\n',
    "crates/a/Cargo.toml": "[target.'cfg(target_os = \"linux\")'.dependencies]\n",
    "crates/b/src/main.rs": 'let mac = cfg!(target_os = "macos");\n#[cfg_attr(windows, allow(x))]\n',
    # Not counted: the platform crate, a crate's integration tests, and text outside crates/.
    "crates/vapor-os/src/lib.rs": "#[cfg(unix)]\n#[cfg(windows)]\n",
    "crates/a/tests/it.rs": "#[cfg(unix)]\n",
    "crates/a/tests/deep/it.rs": "#[cfg(unix)]\n",
    "docs/x.md": "#[cfg(unix)]\n",
}
EXACT = {"crates/a/src/lib.rs": 2, "crates/a/Cargo.toml": 1, "crates/b/src/main.rs": 2}

done, _ = run(FILES, EXACT)
assert done.returncode == 0, done.stderr
print("passes: counts that match, with vapor-os, tests/ folders, and files outside crates/ left out")

done, _ = run({**FILES, "crates/a/src/lib.rs": FILES["crates/a/src/lib.rs"] + "#[cfg(windows)]\n"}, EXACT)
assert done.returncode == 1 and "crates/a/src/lib.rs: 3 platform conditionals, the ledger allows 2" in done.stderr, done.stderr
print("catches: a count that rises")

done, _ = run({**FILES, "crates/c/src/new.rs": "#[cfg(target_family = \"wasm\")]\n"}, EXACT)
assert done.returncode == 1 and "crates/c/src/new.rs: 1 platform conditionals, the ledger allows 0" in done.stderr, done.stderr
print("catches: a new file with a conditional")

# Shapes a line-by-line count missed: a cfg split over lines (rustfmt's form for a long
# all(...)), target_vendor, cfg! with its argument on the next line, and a build-script
# alias with the cfg that uses it.
ESCAPES = {
    "crates/d/src/split.rs": '#[cfg(all(\n    target_os = "linux",\n    target_arch = "x86_64"\n))]\nfn f() {}\n',
    "crates/d/src/vendor.rs": '#[cfg(target_vendor = "apple")]\nfn g() {}\n',
    "crates/d/src/macro.rs": "let w = cfg!(\n    windows\n);\n",
    "crates/d/build.rs": 'fn main() { println!("cargo:rustc-cfg=mac"); }\n',
    "crates/d/src/alias.rs": "#[cfg(mac)]\nfn h() {}\n#[cfg(not(mac))]\nfn i() {}\n",
}
for name in ESCAPES:
    done, _ = run({**FILES, name: ESCAPES[name], "crates/d/build.rs": ESCAPES["crates/d/build.rs"]}, EXACT)
    assert done.returncode == 1 and f"{name}: " in done.stderr, (name, done.stderr)
done, written = run({**FILES, **ESCAPES}, None, "--update")
assert written == {**EXACT, "crates/d/src/split.rs": 1, "crates/d/src/vendor.rs": 1, "crates/d/src/macro.rs": 1,
                   "crates/d/build.rs": 1, "crates/d/src/alias.rs": 2}, written
print("catches: a cfg split over lines, target_vendor, cfg! over two lines, and a build-script alias")

# Every other shape the count must see, each as a new file the ledger does not name.
SHAPES = {
    "crates/e/src/env.rs": ('#[cfg(target_env = "musl")]\nfn a() {}\n', 1),
    "crates/e/src/not.rs": ("#[cfg(not(windows))]\nfn a() {}\n", 1),
    "crates/e/src/attr.rs": ('#[cfg_attr(\n    target_os = "linux",\n    path = "linux.rs"\n)]\nmod imp;\n', 1),
    "crates/e/src/family.rs": ('#[cfg(any(target_family = "wasm", test))]\nfn a() {}\n', 1),
    "crates/e/src/spaced.rs": ("let u = cfg ! ( unix );\n", 1),
    # A cfg( left open inside a string must not hide the conditionals after it.
    "crates/e/src/open.rs": ('let s = "cfg(";\n#[cfg(unix)]\nfn a() {}\n#[cfg(windows)]\nfn b() {}\n', 2),
    # A module folder named tests/ inside src/ is part of the crate's own code.
    "crates/e/src/tests/inner.rs": ("#[cfg(unix)]\nfn a() {}\n", 1),
    # A build script that sets a cfg it builds the name of, or reads the target.
    "crates/e/build.rs": ('fn main() {\n    let name = "mac";\n    println!("cargo::rustc-cfg={name}");\n'
                          '    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {}\n}\n', 2),
    # A dependency table for one target triple, in single, double, or no quotes.
    "crates/e/Cargo.toml": ('[target.x86_64-unknown-linux-gnu.dependencies]\nlibc = "1"\n'
                            '[target."aarch64-apple-darwin".dependencies]\n', 2),
    # A build script that generates code from the target it builds for.
    "crates/f/build.rs": ('fn main() {\n    let t = std::env::var("TARGET").unwrap();\n'
                          '    let h = env!("TARGET");\n}\n', 2),
    # A cfg flag set for the whole repository, with or without a target table.
    ".cargo/config.toml": ('[target.x86_64-unknown-linux-gnu]\nrustflags = ["--cfg", "glibc"]\n'
                           '[build]\nrustflags = ["--cfg=mac"]\n', 3),
}
for name, (body, n) in SHAPES.items():
    done, _ = run({**FILES, name: body}, EXACT)
    assert done.returncode == 1 and f"{name}: {n} platform conditionals, the ledger allows 0" in done.stderr, (name, done.stderr)
print("catches: target_env, not(windows), a multi-line cfg_attr, target_family, cfg ! ( ), a cfg( left open in a string, "
      "src/tests/, and a build script's computed rustc-cfg and CARGO_CFG_TARGET_OS; "
      "target-triple tables, TARGET reads, and --cfg in .cargo/config.toml")

done, _ = run(FILES, {**EXACT, "crates/a/src/lib.rs": 3, "crates/gone.rs": 1})
assert done.returncode == 1 and "crates/a/src/lib.rs: the ledger says 3, the code has 2" in done.stderr, done.stderr
assert "crates/gone.rs: the ledger says 1, the code has 0" in done.stderr, done.stderr
print("catches: a ledger higher than the code")

done, written = run(FILES, {**EXACT, "crates/a/src/lib.rs": 3}, "--update")
assert done.returncode == 0 and written == EXACT, (done.stderr, written)
print("--update lowers the ledger to the code")

done, written = run(FILES, {**EXACT, "crates/a/src/lib.rs": 1}, "--update")
assert done.returncode == 1 and written["crates/a/src/lib.rs"] == 1, (done.stderr, written)
print("--update never raises a count")

done, written = run(FILES, None, "--update")
assert done.returncode == 0 and written == EXACT, (done.stderr, written)
done, _ = run(FILES, None)
assert done.returncode == 1 and "the ledger allows 0" in done.stderr, done.stderr
print("--update with no ledger records the counts; the check without one fails")

# Against the base commit's ledger.
RAISED = {**FILES, "crates/a/src/lib.rs": FILES["crates/a/src/lib.rs"] + "#[cfg(windows)]\n"}
done, _ = run(RAISED, {**EXACT, "crates/a/src/lib.rs": 3}, base=(FILES, EXACT))
assert done.returncode == 1 and "crates/a/src/lib.rs: the ledger says 3, above the base's 2" in done.stderr, done.stderr
NEW = {**FILES, "crates/c/src/new.rs": "#[cfg(unix)]\n"}
done, _ = run(NEW, {**EXACT, "crates/c/src/new.rs": 1}, base=(FILES, EXACT))
assert done.returncode == 1 and "crates/c/src/new.rs: the ledger says 1, above the base's 0" in done.stderr, done.stderr
print("catches against the base: a count raised by hand in the same commit, and a new name")

LOWER = {**FILES, "crates/a/src/lib.rs": "#[cfg(unix)]\nfn a() {}\n"}
done, _ = run(LOWER, {**EXACT, "crates/a/src/lib.rs": 1}, base=(FILES, EXACT))
assert done.returncode == 0, done.stderr
done, _ = run(LOWER, EXACT, base=(FILES, EXACT))
assert done.returncode == 1 and "the ledger says 2, the code has 1" in done.stderr, done.stderr
done, _ = run(FILES, EXACT, base=(FILES, None))
assert done.returncode == 0 and "nothing to compare with" in done.stdout, done.stdout + done.stderr
done = subprocess.run([sys.executable, "-I", str(check), "--base", "0" * 40, str(Path(__file__).resolve().parent.parent)],
                      capture_output=True, text=True)
assert done.returncode != 0 and "is not in this checkout" in done.stderr, done.stderr
print("against the base: a lowered count passes once written down, a base without a ledger is skipped, a missing base fails")
