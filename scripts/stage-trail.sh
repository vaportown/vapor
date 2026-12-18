#!/bin/sh
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Stage the exact public upstream trail binary for one target from the reviewed release pin.
set -eu
dest=${1:?directory for the Vapor executables}
target=${2:-}
if [ -z "$target" ]; then
  case "$(uname -s)/$(uname -m)" in
    Darwin/arm64) target=aarch64-apple-darwin ;;
    Linux/x86_64) target=x86_64-unknown-linux-gnu ;;
    Linux/aarch64 | Linux/arm64) target=aarch64-unknown-linux-musl ;;
    *) echo "No Vapor Trail release binary for $(uname -s)/$(uname -m); pass a target" >&2; exit 1 ;;
  esac
fi
version=0.6.14
case "$target" in
  x86_64-pc-windows-msvc) suffix=.exe ;;
  aarch64-apple-darwin | x86_64-unknown-linux-gnu | x86_64-unknown-linux-musl | aarch64-unknown-linux-musl) suffix= ;;
  *) echo "No pinned Vapor Trail target for $target" >&2; exit 1 ;;
esac
name=vapor-trail-$version$suffix
asset=trail-$target$suffix
script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
expected=$(awk -v f="$asset" '$2 == f {print $1}' "$script_dir/trail-release.sha256")
[ -n "$expected" ] || { echo "No pinned Vapor Trail digest for $asset" >&2; exit 1; }
mkdir -p "$dest"
stage=$(mktemp "$dest/.trail-stage.XXXXXX")
trap 'rm -f "$stage"' EXIT
curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 "https://github.com/vaportown/vapor-trail/releases/download/v$version/$asset" -o "$stage"
if command -v sha256sum >/dev/null 2>&1; then
  actual=$(sha256sum "$stage" | awk '{print $1}')
else
  actual=$(shasum -a 256 "$stage" | awk '{print $1}')
fi
[ "$actual" = "$expected" ] || { echo "Vapor Trail checksum mismatch" >&2; exit 1; }
chmod 755 "$stage"
mv -f "$stage" "$dest/$name"
