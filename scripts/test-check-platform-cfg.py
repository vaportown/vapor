#!/usr/bin/env python3
"""Run check-platform-cfg.py over throwaway repositories: what it must pass and what it must catch."""
from pathlib import Path
import json
import subprocess
import sys
import tempfile

check = Path(__file__).resolve().with_name("check-platform-cfg.py")


def run(files, ledger, *flags):
    with tempfile.TemporaryDirectory(prefix="vapor-platform-cfg-") as temp:
        repo = Path(temp)
        subprocess.run(["git", "init", "-q", str(repo)], check=True)
        for name, body in files.items():
            (repo / name).parent.mkdir(parents=True, exist_ok=True)
            (repo / name).write_text(body)
        subprocess.run(["git", "-C", str(repo), "add", "-f", "--", *files], check=True)
        if ledger is not None:
            (repo / "scripts").mkdir(exist_ok=True)
            (repo / "scripts/platform-ledger.json").write_text(json.dumps({"files": ledger}))
        done = subprocess.run([sys.executable, "-I", str(check), *flags, str(repo)], capture_output=True, text=True)
        written = repo / "scripts/platform-ledger.json"
        return done, json.loads(written.read_text())["files"] if written.exists() else None


FILES = {
    "crates/a/src/lib.rs": '#[cfg(unix)]\nfn a() {}\n#[cfg(not(target_os = "macos"))]\nfn b() {}\n#[cfg(test)]\nmod t {}\n',
    "crates/a/Cargo.toml": "[target.'cfg(target_os = \"linux\")'.dependencies]\n",
    "crates/b/src/main.rs": 'let mac = cfg!(target_os = "macos");\n#[cfg_attr(windows, allow(x))]\n',
    # Not counted: the platform crate, integration tests, and text outside crates/.
    "crates/vapor-os/src/lib.rs": "#[cfg(unix)]\n#[cfg(windows)]\n",
    "crates/a/tests/it.rs": "#[cfg(unix)]\n",
    "crates/a/src/tests/inner.rs": "#[cfg(unix)]\n",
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
