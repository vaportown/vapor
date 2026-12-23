#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""For one run: which of our own words each of many versions holds. Writes our words and 0, 1, or 2 for each."""
import concurrent.futures, importlib.util, json, pathlib, subprocess, sys, tempfile

spec = importlib.util.spec_from_file_location("check", pathlib.Path(__file__).resolve().with_name("check-clients.py"))
check = sys.modules["check"] = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)
CLAUDE = "https://downloads.claude.ai/claude-code-releases/{}/{}/claude"
CODEX = "https://github.com/openai/codex/releases/download/rust-v{}/codex-{}.tar.gz"
WANTED = [("claude", f"2.1.{n}", system, f"curl -fsSL {CLAUDE.format(f'2.1.{n}', system)}")
          for n in (325, 335, *range(345, 358)) for system in ("linux-x64", "darwin-arm64")]
WANTED += [("codex", f"0.{n}.0", system, f"curl -fsSL {CODEX.format(f'0.{n}.0', system)} | tar -xzO codex-{system}")
           for n in range(170, 181) for system in ("x86_64-unknown-linux-musl", "aarch64-apple-darwin")]
NEED = {key: check.ours(key)["word"] for key in ("claude", "codex")}


def one(wanted):
    key, version, system, line = wanted
    with tempfile.TemporaryDirectory() as folder:
        program = pathlib.Path(folder, "program")
        code = subprocess.run(["bash", "-o", "pipefail", "-c", f"{line} >{program}"], stderr=subprocess.DEVNULL).returncode
        return key, version, system, check.has(program, NEED[key]) if code == 0 else None


if __name__ == "__main__":
    out = {"need": NEED, "levels": []}
    with concurrent.futures.ProcessPoolExecutor(4) as pool:
        for key, version, system, levels in pool.map(one, WANTED):
            print(key, version, system, sum(map(bool, levels.values())) if levels else "couldn't be fetched", flush=True)
            out["levels"].append((key, version, system, levels))
    pathlib.Path(sys.argv[1]).write_text(json.dumps(out))
