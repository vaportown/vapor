#!/usr/bin/env bash
# Proves every lemma of the Tamarin models of the device join and the group
# chain. Fails on a falsified lemma, an incomplete analysis, or a
# wellformedness warning.
#
# Tools: Tamarin 1.12.0 and Maude 3.5.1, pinned by version and SHA-256. Set
# TAMARIN and MAUDE_DIR to use copies you already have; otherwise, on Linux
# x86_64, the script downloads them into TOOLS_DIR (default
# ~/.cache/vapor-tamarin) and checks their digests first.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TOOLS_DIR="${TOOLS_DIR:-$HOME/.cache/vapor-tamarin}"

TAMARIN_VERSION="1.12.0"
TAMARIN_URL="https://github.com/tamarin-prover/tamarin-prover/releases/download/${TAMARIN_VERSION}/tamarin-prover-${TAMARIN_VERSION}-linux64-ubuntu.tar.gz"
TAMARIN_SHA256="201be06f469e47cff554df6ca93db8366fc2c69d70c61fcbd1370a1074b469c6"
MAUDE_VERSION="3.5.1"
MAUDE_URL="https://github.com/maude-lang/Maude/releases/download/Maude${MAUDE_VERSION}/Maude-${MAUDE_VERSION}-linux-x86_64.zip"
MAUDE_SHA256="72ed1ca87e3b3d0dfc6ee1436baf154bf04c45ff97d521bec040c5e8dfc8f92c"

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        shasum -a 256 "$1" | awk '{print $1}'
    fi
}

fetch() { # url sha256 dest
    local tmp
    tmp="$(mktemp)"
    curl -fsSL -o "$tmp" "$1"
    local got
    got="$(sha256_of "$tmp")"
    if [[ "$got" != "$2" ]]; then
        echo "SHA-256 mismatch for $1: expected $2, got $got" >&2
        rm -f "$tmp"
        exit 1
    fi
    mv "$tmp" "$3"
}

if [[ -z "${TAMARIN:-}" || -z "${MAUDE_DIR:-}" ]]; then
    if [[ "$(uname -s)-$(uname -m)" != "Linux-x86_64" ]]; then
        echo "Set TAMARIN and MAUDE_DIR to run the Tamarin models on this platform." >&2
        exit 1
    fi
    mkdir -p "$TOOLS_DIR"
    if [[ ! -x "$TOOLS_DIR/tamarin-${TAMARIN_VERSION}/tamarin-prover" ]]; then
        fetch "$TAMARIN_URL" "$TAMARIN_SHA256" "$TOOLS_DIR/tamarin.tar.gz"
        mkdir -p "$TOOLS_DIR/tamarin-${TAMARIN_VERSION}"
        tar -xzf "$TOOLS_DIR/tamarin.tar.gz" -C "$TOOLS_DIR/tamarin-${TAMARIN_VERSION}"
        rm -f "$TOOLS_DIR/tamarin.tar.gz"
    fi
    if [[ ! -x "$TOOLS_DIR/maude-${MAUDE_VERSION}/maude" ]]; then
        fetch "$MAUDE_URL" "$MAUDE_SHA256" "$TOOLS_DIR/maude.zip"
        mkdir -p "$TOOLS_DIR/maude-${MAUDE_VERSION}"
        unzip -q -o "$TOOLS_DIR/maude.zip" -d "$TOOLS_DIR/maude-${MAUDE_VERSION}"
        chmod +x "$TOOLS_DIR/maude-${MAUDE_VERSION}/maude"
        rm -f "$TOOLS_DIR/maude.zip"
    fi
    TAMARIN="$TOOLS_DIR/tamarin-${TAMARIN_VERSION}/tamarin-prover"
    MAUDE_DIR="$TOOLS_DIR/maude-${MAUDE_VERSION}"
fi

export PATH="$MAUDE_DIR:$PATH"
"$TAMARIN" --version | head -2

status=0
for theory in join group; do
    echo "==> Proving $theory.spthy..."
    out="$(mktemp)"
    "$TAMARIN" --prove "$SCRIPT_DIR/$theory.spthy" >"$out" 2>&1 || true
    sed -n '/summary of summaries/,$p' "$out"
    if ! grep -q "summary of summaries" "$out" \
        || grep -Eq "falsified|analysis incomplete|wellformedness check failed" "$out"; then
        echo "==> $theory.spthy: not every lemma was proved." >&2
        tail -40 "$out" >&2
        status=1
    fi
    rm -f "$out"
done
exit "$status"
