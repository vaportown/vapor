#!/bin/sh
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Fail unless each file is a statically linked ELF executable.
# A static executable has no program interpreter and needs no shared library, so it
# starts on any Linux of its architecture, whatever C library the system has.
# Usage: check-static-binary.sh EXECUTABLE...
set -eu
[ "$#" -gt 0 ] || { echo "usage: check-static-binary.sh EXECUTABLE..." >&2; exit 2; }
for binary in "$@"; do
  description=$(file -b "$binary")
  echo "$binary: $description"
  case $description in
    ELF*", static-pie linked"* | ELF*", statically linked"*) ;;
    *) echo "$binary: file does not report a statically linked ELF executable" >&2; exit 1 ;;
  esac
  # Run readelf on its own so a missing or failing readelf fails the check.
  headers=$(LC_ALL=C readelf --program-headers --wide "$binary")
  dynamic=$(LC_ALL=C readelf --dynamic --wide "$binary")
  if printf '%s\n' "$headers" | grep -q 'INTERP'; then
    echo "$binary: requests a program interpreter" >&2
    exit 1
  fi
  if printf '%s\n' "$dynamic" | grep -q '(NEEDED)'; then
    printf '%s\n' "$dynamic" | grep '(NEEDED)' >&2
    echo "$binary: needs shared libraries" >&2
    exit 1
  fi
  echo "$binary: no program interpreter and no needed shared libraries"
done
