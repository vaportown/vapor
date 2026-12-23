#!/bin/sh
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Compile the program that listens to a spoken prompt. It needs a Mac with Xcode. Vapor carries it
# inside when VAPOR_VOICE names this file during the build.
set -eu
out=${1:?expected the file to write}
source=$(dirname "$0")/../crates/vapor-home/src/voice/vapor-voice.swift
xcrun --sdk macosx swiftc -Osize -wmo -swift-version 5 -target arm64-apple-macos26.0 \
  -Xlinker -dead_strip -o "$out" "$source"
strip -x "$out"
# The linker signs it, and strip signs it again. An unsigned program doesn't start on a Mac.
codesign --verify --strict "$out"
shasum -a 256 "$out"
