#!/bin/sh
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Compile the macOS floating setup guide helper. It needs a Mac with Xcode. Vapor carries it
# inside when VAPOR_GUIDE names this file during the build.
set -eu
out=${1:?expected the file to write}
source=$(dirname "$0")/../crates/vapor-home/src/guide/vapor-guide.swift
xcrun --sdk macosx swiftc -Osize -wmo -swift-version 5 -target arm64-apple-macos14.0 \
  -Xlinker -dead_strip -o "$out" "$source"
strip -x "$out"
# The linker signs it, and strip signs it again. An unsigned program doesn't start on a Mac.
codesign --verify --strict "$out"
shasum -a 256 "$out"
