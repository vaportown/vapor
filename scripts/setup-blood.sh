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
    digest=f9d08c66232ecf20ac9b57653e9556fd1f21e956e72cae2ba7cf829e303e7e86 ;;
  Linux-x86_64)
    host=linux-x86_64
    digest=9b79537d6096747979ea1d63d92a14aacd4a041ab8e1b4c6e8e74329ab421083 ;;
  Linux-aarch64)
    host=linux-arm64
    digest=7d89c373b932ae318c022644e7101fa9a2cd792ff293e76012c19abcc5b51025 ;;
  *) echo 'Unsupported Blood build host' >&2; exit 1 ;;
esac
if [[ "$host" = linux-* ]] && ! (command -v clang && command -v llvm-ar && command -v ld.lld) >/dev/null; then
  sudo apt-get update -qq
  sudo apt-get install -y --no-install-recommends clang llvm lld
fi
version=0.0.29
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
