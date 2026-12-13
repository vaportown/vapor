#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

set -euo pipefail
: "${RUNNER_TEMP:?}" "${ANDROID_HOME:?}" "${VAPOR_LIBRARY:?}" "${VAPOR_BINDINGS:?}"
work=$(mktemp -d "$RUNNER_TEMP/vapor-instrumentation.XXXXXXXX")
mkdir -p "$work/lib/x86_64"
cp "$VAPOR_LIBRARY" "$work/lib/x86_64/libvapor_app_core.so"
cp -R crates/vapor-app-core/tests/android-surface "$work/project"
cp -R crates/vapor-app-core/android/town/vapor/apps "$work/project/src/main/java/town/vapor/"
"$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager" 'platforms;android-36' 'build-tools;35.0.0'
curl --fail --silent --show-error --location --retry 3 https://services.gradle.org/distributions/gradle-8.14.3-bin.zip -o "$work/gradle.zip"
printf '%s  %s\n' bd71102213493060956ec229d946beee57158dbd89d0e62b91bca0fa2c5f3531 "$work/gradle.zip" | sha256sum --check
unzip -q "$work/gradle.zip" -d "$work"
"$work/gradle-8.14.3/bin/gradle" --no-daemon --console=plain -p "$work/project" \
  -Pbindings="$VAPOR_BINDINGS" -PnativeLibs="$work/lib" assembleDebug
apk="$work/project/build/outputs/apk/debug/android-surface-fixture-debug.apk"
test -s "$apk"
unzip -tq "$apk" lib/x86_64/libvapor_app_core.so lib/x86_64/libjnidispatch.so
permissions=$("$ANDROID_HOME/build-tools/35.0.0/aapt" dump permissions "$apk")
[[ "$permissions" == 'package: town.vapor.qa.surface' ]]
source scripts/platforms/start-android-emulator.sh
"$adb" -s "$serial" install "$apk"
output=$(timeout 90 "$adb" -s "$serial" shell am instrument -w -r town.vapor.qa.surface/.SurfaceRuntime | tr -d '\r')
printf '%s\n' "$output"
grep -Fxq 'INSTRUMENTATION_RESULT: vapor_checks=session,typed-error,unpaired-forum,sqlite-reopen,apps' <<< "$output"
grep -Fxq 'INSTRUMENTATION_CODE: -1' <<< "$output"
