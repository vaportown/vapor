#!/usr/bin/env bash
# Code-enforced repository hygiene & architectural boundary gate for vaportown/vapor.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
FAIL=0
# Python run here must not leave __pycache__ folders in the checkout.
export PYTHONDONTWRITEBYTECODE=1
python3 "$ROOT_DIR/scripts/generate-surface.py" --check || FAIL=1
# 0. No compiled Python and no real home-folder path in tracked files; the test proves the check.
python3 -I "$ROOT_DIR/scripts/test-check-tracked-files.py" || FAIL=1
python3 -I "$ROOT_DIR/scripts/check-tracked-files.py" "$ROOT_DIR" || FAIL=1
python3 -I "$ROOT_DIR/crates/vapord/src/test_agy_login.py" || FAIL=1

# 1. Every GitHub Action in .github/workflows/*.yml must be pinned to a 40-hex commit SHA
#    and every workflow must declare top-level `permissions:`.
for wf in "$ROOT_DIR"/.github/workflows/*.yml "$ROOT_DIR"/.github/workflows/*.yaml; do
  [[ -f "$wf" ]] || continue
  rel="${wf#"$ROOT_DIR/"}"
  if ! grep -q '^permissions:' "$wf"; then
    echo "FAIL: $rel missing top-level 'permissions:' declaration" >&2
    FAIL=1
  fi
  while IFS= read -r line; do
    ref="$(printf '%s\n' "$line" | sed -nE 's/^[[:space:]]*(-[[:space:]]*)?uses:[[:space:]]*([^[:space:]#]+).*/\2/p')"
    [[ -z "$ref" || "$ref" == ./* ]] && continue
    if ! [[ "$ref" =~ ^[^@]+@[0-9a-f]{40}$ ]]; then
      echo "FAIL: $rel uses unpinned action '$ref' (must be 40-hex SHA)" >&2
      FAIL=1
    fi
  done < <(grep -E '^[[:space:]]*(-[[:space:]]*)?uses:' "$wf" || true)
done

# 2. Enforce zero-I/O crate boundary: vapor-proto, vapor-events, vapor-triggers, vapor-notify, vapor-core, vapor-vt, and vapor-view must never depend
#    on async/network/PTY runtimes (tokio, axum, reqwest, portable-pty).
if command -v python3 >/dev/null 2>&1 && command -v cargo >/dev/null 2>&1; then
  cargo metadata --manifest-path "$ROOT_DIR/Cargo.toml" --format-version 1 --no-deps | python3 -c '
import json, sys
data = json.load(sys.stdin)
pure = {"vapor-proto", "vapor-events", "vapor-triggers", "vapor-notify", "vapor-core", "vapor-vt", "vapor-view"}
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
' || FAIL=1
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

# 5. Every workspace crate's tests run in a timed step: the workspace run, or the step a
#    budget names it for. A budget with a "crate" takes it out of the workspace run
#    (scripts/check-budgets.sh), so each such crate must be a workspace member, be named
#    by one budget only, and be timed: a "linux" budget by scripts/check-budgets.sh, a
#    "linux-peers" one by scripts/check-view-peers.sh, which must name the crate.
if command -v python3 >/dev/null 2>&1 && command -v cargo >/dev/null 2>&1; then
  cargo metadata --manifest-path "$ROOT_DIR/Cargo.toml" --format-version 1 --no-deps | python3 -c '
import json, sys
members = {p["name"] for p in json.load(sys.stdin)["packages"]}
budgets = json.load(open(sys.argv[1]))["budgets"]
peers = open(sys.argv[2]).read()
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
    if runner == "linux-peers" and f"-p {crate} " not in peers:
        errs.append(f"budget {key} runs on linux-peers but scripts/check-view-peers.sh does not test {crate}")
    elif runner not in ("linux", "linux-peers"):
        errs.append(f"budget {key} names {crate} on runner {runner}, where no step tests it")
for e in errs:
    print("FAIL:", e, file=sys.stderr)
sys.exit(1 if errs else 0)
' "$ROOT_DIR/budgets.json" "$ROOT_DIR/scripts/check-view-peers.sh" || FAIL=1
  if grep -n -- '--exclude' "$ROOT_DIR/scripts/check-budgets.sh" | grep -v 'EXCLUDES' >/dev/null; then
    echo "FAIL: scripts/check-budgets.sh leaves a crate out of the workspace run by name, not by its budget" >&2
    FAIL=1
  fi
fi

if [[ "$FAIL" -ne 0 ]]; then
  exit 1
fi
echo "verify-repo OK (no compiled Python or home-folder paths tracked; workflows SHA-pinned with permissions; pure crate boundaries intact; no view transport in the daemon or CLI; test-only crypto in dev graphs only; every crate in a timed test step)."
