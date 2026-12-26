#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

# Release archives compare the packaged root help byte-for-byte. Catch a stale
# fixture before compiling every target. The CLI test still checks actual output.
echo "==> Checking the CLI help fixture..."
# Expand the same pairs that help_text gets from completions::switches.
python3 -IB - <<'PYTHON' | diff -u "crates/vapor/tests/golden/help.txt" - || exit 1
from pathlib import Path
import re
src = Path("crates/vapor/src")
template = (src / "help.rs").read_text().split("vapor {VERSION} ", 1)[1].split('"\n', 1)[0]
settings = (src / "completions.rs").read_text().split("const SETTING_NAMES:", 1)[1].split("];", 1)[0]
names = re.findall(r'"([a-z-]+)"', settings)[1:]
switches = "\n".join(f"  vapor settings {'|'.join(names[i:i+2])} [<on|off>] [--json]" for i in range(0, len(names), 2))
print("vapor {VERSION} " + template.replace("{switches}", switches))
PYTHON

cargo fmt --all -- --check
bash scripts/verify-repo.sh
