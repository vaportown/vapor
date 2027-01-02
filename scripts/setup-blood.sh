#!/usr/bin/env bash
# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT

# CI only. Put the pinned compiler and package cache in the job's temporary directory.
# Cargo builds run offline. Developers can use the same version from their PATH.
set -euo pipefail
: "${RUNNER_TEMP:?expected a CI temporary directory}" "${GITHUB_PATH:?}" "${GITHUB_ENV:?}"
root=$(mktemp -d "$RUNNER_TEMP/vapor-blood.XXXXXXXX")
case "$(uname -s)-$(uname -m)" in
  Darwin-arm64)
    host=macos-arm64
    digest=302e8fa1c7cdf15822870f8c4577eb7fd1f4796f06beedba6f545f2ac55007ed ;;
  Linux-x86_64)
    host=linux-x86_64
    digest=634709a5df3dcea0b6922ad6d48c426cfe92987f1457c4a13e678ab4915cf1ab ;;
  Linux-aarch64)
    host=linux-arm64
    digest=db755c912a1de54152ba1cb7bebcc0cf7266356416df4f29e650df3bae96a387 ;;
  *) echo 'Unsupported Blood build host' >&2; exit 1 ;;
esac
if [[ "$host" = linux-* ]] && ! (command -v clang && command -v llvm-ar && command -v ld.lld) >/dev/null; then
  sudo apt-get update -qq
  sudo apt-get install -y --no-install-recommends clang llvm lld
fi
version=0.0.30
curl --proto '=https' --proto-redir '=https' --retry 3 -fsSL --max-time 180 \
  "https://github.com/anomalyco/blood/releases/download/v$version/blood-$version-$host.tar.gz" \
  -o "$root/compiler.tar.gz"
printf '%s  %s\n' "$digest" "$root/compiler.tar.gz" | shasum -a 256 -c -
tar -C "$root" -xzf "$root/compiler.tar.gz"
export BLOOD_TOOLCHAIN=local BLOOD_TOOLCHAIN_AUTO=0 BLOOD_PKG_CACHE="$root/packages"
"$root/blood" version
(cd blood/policy && "$root/blood" pkg fetch)
echo "$root" >> "$GITHUB_PATH"
printf 'BLOOD_TOOLCHAIN=local\nBLOOD_TOOLCHAIN_AUTO=0\nBLOOD_PKG_CACHE=%s\nBLOOD_OFFLINE=1\n' \
  "$BLOOD_PKG_CACHE" >> "$GITHUB_ENV"
