#!/bin/sh
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Stage the release programs in a fresh directory on a single filesystem.
set -eu
build=${1:?expected release binary directory}
stage=${2:?expected new staging directory}
mkdir "$stage"
cp "$build/vapor-runtime" "$stage/vapor"
ln "$stage/vapor" "$stage/vapord"
cp "$build/vapor-plugin-host" "$stage/vapor-plugin-host"
chmod 755 "$stage/vapor" "$stage/vapor-plugin-host"
