#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Code-enforced repository hygiene & architectural boundary gate for vaportown/vapor.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
FAIL=0
METADATA_JSON=""
cleanup_verify_repo() {
  if [[ -n "$METADATA_JSON" ]]; then
    rm -f "$METADATA_JSON"
  fi
}
trap cleanup_verify_repo EXIT
if command -v cargo >/dev/null 2>&1; then
  METADATA_JSON="$(mktemp)"
  cargo metadata --manifest-path "$ROOT_DIR/Cargo.toml" --format-version 1 --no-deps > "$METADATA_JSON"
fi
# Python run here must not leave __pycache__ folders in the checkout.
export PYTHONDONTWRITEBYTECODE=1
python3 "$ROOT_DIR/scripts/generate-surface.py" --check || FAIL=1
# 0. No compiled Python and no real home-folder path in tracked files; the test proves the check.
python3 -I "$ROOT_DIR/scripts/test-check-tracked-files.py" || FAIL=1
sh "$ROOT_DIR/scripts/test-pull-image.sh" || FAIL=1
python3 -I "$ROOT_DIR/scripts/test-release-package.py" || FAIL=1
python3 -I -B "$ROOT_DIR/scripts/test-runtime-suites.py" || FAIL=1
python3 -I -B "$ROOT_DIR/scripts/test-sdk-notices.py" || FAIL=1
python3 -I -B "$ROOT_DIR/scripts/test-plugin-contents.py" || FAIL=1
python3 -I "$ROOT_DIR/scripts/test-turn-digest-eval.py" || FAIL=1
python3 -I -B "$ROOT_DIR/scripts/test-field-retrieval-eval.py" || FAIL=1
python3 -I -B "$ROOT_DIR/scripts/test-check-test-hygiene.py" >/dev/null || FAIL=1
python3 -I -B "$ROOT_DIR/scripts/test-time-workspace.py" >/dev/null || FAIL=1
python3 -I -B "$ROOT_DIR/scripts/test-cargo-slot.py" >/dev/null || FAIL=1
python3 -I -B "$ROOT_DIR/scripts/test-sync-budgets-from-run.py" >/dev/null || FAIL=1
python3 -I -B "$ROOT_DIR/scripts/test-check-budgets.py" >/dev/null || FAIL=1
python3 -I -B "$ROOT_DIR/scripts/test-kani.py" >/dev/null || FAIL=1
python3 -I -B "$ROOT_DIR/scripts/test-watch-landing-checks.py" >/dev/null || FAIL=1
python3 -I "$ROOT_DIR/scripts/check-tracked-files.py" "$ROOT_DIR" || FAIL=1
python3 -I -B "$ROOT_DIR/scripts/check-test-hygiene.py" "$ROOT_DIR" || FAIL=1
python3 -I "$ROOT_DIR/crates/vapord/src/test_agy_login.py" || FAIL=1
# Platform conditionals live in crates/vapor-os; elsewhere their count only falls (scripts/platform-ledger.json).
python3 -I "$ROOT_DIR/scripts/test-check-platform-cfg.py" >/dev/null || FAIL=1
# In CI on a pull request, PLATFORM_LEDGER_BASE names the base commit: no count may rise
# against the base's ledger either, so a count raised by hand in the same commit fails.
python3 -I "$ROOT_DIR/scripts/check-platform-cfg.py" ${PLATFORM_LEDGER_BASE:+--base "$PLATFORM_LEDGER_BASE"} "$ROOT_DIR" || FAIL=1

# 1. Every GitHub Action in .github/workflows/*.yml must be pinned to a 40-hex commit SHA
#    and every workflow must declare top-level `permissions:`.
# Extract the reference in this shell instead of launching a filter per action.
workflow_action_pattern='^[[:space:]]*(-[[:space:]]*)?uses:[[:space:]]*([^[:space:]#]+)'
for wf in "$ROOT_DIR"/.github/workflows/*.yml "$ROOT_DIR"/.github/workflows/*.yaml; do
  [[ -f "$wf" ]] || continue
  rel="${wf#"$ROOT_DIR/"}"
  if ! grep -q '^permissions:' "$wf"; then
    echo "FAIL: $rel missing top-level 'permissions:' declaration" >&2
    FAIL=1
  fi
  while IFS= read -r line; do
    [[ "$line" =~ $workflow_action_pattern ]] || continue
    ref="${BASH_REMATCH[2]}"
    [[ "$ref" == ./* ]] && continue
    if ! [[ "$ref" =~ ^[^@]+@[0-9a-f]{40}$ ]]; then
      echo "FAIL: $rel uses unpinned action '$ref' (must be 40-hex SHA)" >&2
      FAIL=1
    fi
  done < <(grep -E '^[[:space:]]*(-[[:space:]]*)?uses:' "$wf" || true)
done

# 2. Enforce zero-I/O crate boundary: vapor-proto, vapor-events, vapor-triggers, vapor-kernel, vapor-notify, vapor-core, vapor-vt, vapor-view, and vapor-device must never depend
#    on async/network/PTY runtimes (tokio, axum, reqwest, portable-pty).
if command -v python3 >/dev/null 2>&1 && command -v cargo >/dev/null 2>&1; then
  python3 -c '
import json, sys
data = json.load(sys.stdin)
pure = {"vapor-proto", "vapor-events", "vapor-triggers", "vapor-kernel", "vapor-notify", "vapor-vocab", "vapor-core", "vapor-vt", "vapor-view", "vapor-device", "vapor-tls"}
forbidden = {"tokio", "axum", "reqwest", "portable-pty"}
errs = []
for pkg in data["packages"]:
    if pkg["name"] in pure:
        for dep in pkg["dependencies"]:
            if dep["name"] in forbidden and dep.get("kind") is None:
                p_name = pkg["name"]
                d_name = dep["name"]
                errs.append(f"pure crate {p_name} depends on forbidden runtime crate {d_name}")
if errs:
    for e in errs:
        print("FAIL:", e, file=sys.stderr)
    sys.exit(1)
' < "$METADATA_JSON" || FAIL=1
fi

# 3. The daemon, the CLI, and the shipped app core never link the remote view transport:
#    its WebRTC and TURN code runs in a separate helper and, later, in the viewer apps.
#    A `cargo tree` that fails is a failure, never an empty match.
if command -v cargo >/dev/null 2>&1; then
  for spec in "vapord" "vapor" "vapor-runtime" "vapor-app-core --features native-session"; do
    # shellcheck disable=SC2086
    if ! TREE="$(cargo tree --manifest-path "$ROOT_DIR/Cargo.toml" -p $spec -e normal --target all --prefix none)"; then
      echo "FAIL: cargo tree failed for ${spec%% *}" >&2
      FAIL=1
    elif grep -Eq '^(vapor-view|str0m|turn-client-proto) ' <<<"$TREE"; then
      echo "FAIL: ${spec%% *} links the remote view transport" >&2
      FAIL=1
    fi
  done

  # 4. The peer tests' pure-Rust crypto (and the aws-lc it brings) lives in the
  #    test-only crate vapor-view-peers as a dev-dependency: it never appears in a
  #    normal or build graph of any workspace crate, no other crate's graph (dev
  #    included) has it, and no crate depends on vapor-view-peers. The timed
  #    workspace run excludes vapor-view-peers, so it never builds that crypto.
  if ! TREE="$(cargo tree --manifest-path "$ROOT_DIR/Cargo.toml" --workspace -e normal,build --target all --prefix none)"; then
    echo "FAIL: cargo tree failed for the workspace graph" >&2
    FAIL=1
  elif grep -Eq '^(str0m-rust-crypto|aws-lc-rs|aws-lc-sys) ' <<<"$TREE"; then
    echo "FAIL: test-only crypto reaches a normal or build graph" >&2
    FAIL=1
  fi
  if ! TREE="$(cargo tree --manifest-path "$ROOT_DIR/Cargo.toml" --workspace --exclude vapor-view-peers -e normal,build,dev --target all --prefix none)"; then
    echo "FAIL: cargo tree failed for the workspace graph without vapor-view-peers" >&2
    FAIL=1
  elif grep -Eq '^vapor-view-peers ' <<<"$TREE"; then
    echo "FAIL: a workspace crate depends on the test-only vapor-view-peers" >&2
    FAIL=1
  elif grep -Eq '^(str0m-rust-crypto|aws-lc-rs|aws-lc-sys) ' <<<"$TREE"; then
    echo "FAIL: test-only crypto reaches a crate outside vapor-view-peers" >&2
    FAIL=1
  fi
fi

# The runtime contains the CLI and daemon, and vapord's package builds the plugin
# host. None of their normal/build graphs (including optional features) may link
# the client SDK. The Apple app core is shipped independently.
if ! tree="$(cargo tree --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor -p vapord -p vapor-runtime -p vapor-app-core --all-features -e normal,build --target all --prefix none)"; then
  echo "FAIL: cargo tree failed while checking client dependencies" >&2
  FAIL=1
elif grep -Eq '^(vapor-vocab|vapor-client|vapor-mcp) ' <<<"$tree"; then
  echo "FAIL: a shipped program depends on a client crate" >&2
  FAIL=1
elif grep -Eq '^oxc_sourcemap ' <<<"$tree"; then
  # Plugin registration consumes only JavaScript. Oxc enables maps by default.
  echo "FAIL: the plugin compiler builds unused source map support" >&2
  FAIL=1
fi

# 5. Every workspace crate's tests run in a timed step. The timed workspace run in
#    scripts/check-budgets.sh may leave a crate out only if a budget names it with
#    "crate", and that budget's step must run the crate's tests: a "cargo test" command
#    line (not a comment) in its runner's script that selects the crate with -p.
#    Test builds open SQLite only through vapor-store's sqlite_ffi, which turns off
#    memory statistics before the first connection (open_raw_for_tests for raw ones).
if command -v python3 >/dev/null 2>&1 && command -v cargo >/dev/null 2>&1; then
  python3 -c '
import json, re, sys
members = {p["name"] for p in json.load(sys.stdin)["packages"]}
budgets = json.load(open(sys.argv[1]))["budgets"]
scripts = {"linux-peers": sys.argv[2], "linux-vocab": sys.argv[3], "linux-client": sys.argv[4]}
def commands(path):
    # Shell lines without comments, with backslash continuations joined.
    text = re.sub(r"\\\n", " ", open(path).read())
    return [re.sub(r"(^|\s)#.*", "", line).strip() for line in text.splitlines()]
errs, seen = [], {}
for key, spec in budgets.items():
    crate = spec.get("crate")
    if crate is None:
        continue
    runner = spec.get("runner", "linux")
    if crate not in members:
        errs.append(f"budget {key} names {crate}, which is not a workspace crate")
    if crate in seen:
        errs.append(f"budgets {seen[crate]} and {key} both name {crate}")
    seen[crate] = key
    script = scripts.get(runner)
    if script is None:
        errs.append(f"budget {key} names {crate} on runner {runner}, where no step tests it")
        continue
    runs = [c for c in commands(script)
            if re.match(r"cargo test\b", c) and re.search(rf"(^|\s)-p\s+\"?{re.escape(crate)}\"?(\s|$)", c) and "--no-run" not in c]
    if not runs:
        errs.append(f"budget {key}: {script} has no cargo test command that runs {crate}")
for line in commands(sys.argv[5]):
    for crate in re.findall(r"--exclude(?:=|\s+)(\S+)", line):
        if crate not in seen:
            errs.append(f"scripts/check-budgets.sh leaves {crate} out of the timed workspace run, and no budget names it")
for path, line in ((p, l) for p in sys.argv[6:] for l in open(p)):
    if re.search(r"Connection::open", line) and not path.endswith("sqlite_ffi.rs"):
        errs.append(f"{path} opens SQLite directly; use vapor_store::sqlite_ffi::open_raw_for_tests")
for e in errs:
    print("FAIL:", e, file=sys.stderr)
sys.exit(1 if errs else 0)
' "$ROOT_DIR/budgets.json" "$ROOT_DIR/scripts/check-view-peers.sh" "$ROOT_DIR/scripts/check-vocab.sh" "$ROOT_DIR/scripts/check-client.sh" "$ROOT_DIR/scripts/check-budgets.sh" $(git -C "$ROOT_DIR" ls-files -- 'crates/*.rs' | sed "s|^|$ROOT_DIR/|") < "$METADATA_JSON" || FAIL=1
fi

# 6. Tests write the scripts they run with vapor_test_support::write_executable. A file
#    a test writes and makes executable itself can be run while another test thread's
#    fork holds it open for writing, which fails with "Text file busy" (ETXTBSY) on
#    Linux; check-test-scripts.py says what it matches, and its test proves it.
#    vapor-test-support itself is for tests only: no crate may depend on it outside its
#    dev-dependencies. A missing python3 or cargo fails the check, never skips it.
for tool in python3 cargo; do
  command -v "$tool" >/dev/null 2>&1 || { echo "FAIL: $tool is missing, so the test-script checks cannot run" >&2; FAIL=1; }
done
if command -v python3 >/dev/null 2>&1; then
  python3 -I "$ROOT_DIR/scripts/test-check-test-scripts.py" >/dev/null || FAIL=1
  python3 -I "$ROOT_DIR/scripts/check-test-scripts.py" "$ROOT_DIR" $(git -C "$ROOT_DIR" ls-files -- 'crates/*.rs') || FAIL=1
fi
if command -v cargo >/dev/null 2>&1 && command -v python3 >/dev/null 2>&1; then
  if python3 -c '
import json, sys
bad = [p["name"] for p in json.load(sys.stdin)["packages"]
       for d in p["dependencies"] if d["name"] == "vapor-test-support" and d.get("kind") != "dev"]
print(*bad, sep="\n")
sys.exit(1 if bad else 0)
' < "$METADATA_JSON" >/dev/null; then :; else
    echo "FAIL: a crate depends on vapor-test-support outside its dev-dependencies" >&2
    FAIL=1
  fi
fi

# 7. The program engine (vapor-program) runs only inside the confined worker, never in
#    the daemon or the CLI: no crate may depend on it, in any dependency kind, unless it
#    is named here. None is yet. A missing python3 or cargo fails the check (above).
PROGRAM_ENGINE_USERS=""
if command -v cargo >/dev/null 2>&1 && command -v python3 >/dev/null 2>&1; then
  if python3 -c '
import json, sys
allowed = set(sys.argv[1].split())
bad = sorted({p["name"] for p in json.load(sys.stdin)["packages"]
              for d in p["dependencies"] if d["name"] == "vapor-program" and p["name"] not in allowed})
print(*bad, sep="\n", file=sys.stderr)
sys.exit(1 if bad else 0)
' "$PROGRAM_ENGINE_USERS" < "$METADATA_JSON"; then :; else
    echo "FAIL: a crate depends on vapor-program, which only the confined worker may use" >&2
    FAIL=1
  fi
fi

# 8. The engine's C is built one way in every profile, because how deep a program can
#    recurse depends on it: the root manifest sets exactly opt-level = "z" and
#    debug = false for rquickjs-sys in dev and release, and no other profile setting for
#    it (a section, a dotted key, or a "*" package override that would reach it) appears
#    in any manifest or Cargo config. vapor-program's build id also fingerprints the
#    result.
if ! python3 -I - "$ROOT_DIR" <<'PY'
import pathlib, re, sys
root = pathlib.Path(sys.argv[1])
expected = {"profile.dev.package.rquickjs-sys", "profile.release.package.rquickjs-sys"}
problems = []
files = [root / "Cargo.toml", *sorted(root.glob("crates/*/Cargo.toml")),
         *sorted(root.glob(".cargo/config*")), *sorted(root.glob("crates/*/.cargo/config*"))]
for path in files:
    if not path.is_file():
        continue
    section, seen = "", {}
    for line in path.read_text().splitlines():
        text = line.strip()
        header = re.match(r"\[\s*([^\]]+?)\s*\]$", text)
        if header:
            section = header.group(1).replace('"', "").replace("'", "")
            if section.startswith("profile.") and ("rquickjs" in section or section.endswith(".package.*")):
                if path != root / "Cargo.toml" or section not in expected:
                    problems.append(f"{path.relative_to(root)}: [{section}]")
                seen.setdefault(section, [])
            continue
        key = text.split("=", 1)[0].strip().replace('"', "")
        if key.startswith("profile.") and "rquickjs" in key:
            problems.append(f"{path.relative_to(root)}: {text}")
        if section in expected and path == root / "Cargo.toml" and text and not text.startswith("#"):
            seen.setdefault(section, []).append(text)
    if path == root / "Cargo.toml":
        for name in sorted(expected):
            if sorted(seen.get(name, [])) != ['debug = false', 'opt-level = "z"']:
                problems.append(f"Cargo.toml: [{name}] must hold exactly opt-level = \"z\" and debug = false")
for problem in problems:
    print(f"FAIL: engine build override: {problem}", file=sys.stderr)
sys.exit(1 if problems else 0)
PY
then
  FAIL=1
fi

# Every ignored test is run by CI after the timed run (it sits in a binary whose long-run
# guard checks that) or is named with the reason it is run by hand. The check also proves
# it catches a planted unguarded ignored test.
if command -v python3 >/dev/null 2>&1; then
  python3 -I "$ROOT_DIR/scripts/check-ignored-tests.py" "$ROOT_DIR" || FAIL=1
fi

if [[ "$FAIL" -ne 0 ]]; then
  exit 1
fi
echo "verify-repo OK (every ignored test run by CI or named as run by hand; no compiled Python or home-folder paths tracked; workflows SHA-pinned with permissions; pure crate boundaries intact; no view transport in the daemon or CLI; test-only crypto in dev graphs only; every crate in a timed test step; test scripts written without ETXTBSY races; the program engine used by no other crate; its C built one way in every profile)."
