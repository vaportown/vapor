#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

set -euo pipefail
: "${RUNNER_TEMP:?}" "${ANDROID_HOME:?}"
source scripts/platforms/start-android-emulator.sh

# spec[verify app.native.local+3]
apks=target/android/x86_64
"$adb" -s "$serial" install "$apks/vapor-apps-preview-debug.apk"
# A home screen queries MAIN/LAUNCHER and starts the discovered component.
# An implicit start would require an unrelated DEFAULT category.
launcher=$(timeout 30 "$adb" -s "$serial" shell cmd package query-activities --components --user current \
  -a android.intent.action.MAIN -c android.intent.category.LAUNCHER -p town.vapor.apps.preview | tr -d '\r')
case "$launcher" in
  town.vapor.apps.preview/.Launcher|town.vapor.apps.preview/town.vapor.apps.preview.Launcher) ;;
  *) echo "Expected one Apps launcher. Found $launcher" >&2; exit 1 ;;
esac
timeout 30 "$adb" -s "$serial" shell am start -W -a android.intent.action.MAIN \
  -c android.intent.category.LAUNCHER -n "$launcher"
python3 -I - "$adb" "$serial" <<'PY'
import subprocess, sys, xml.etree.ElementTree as ET
device = [sys.argv[1], "-s", sys.argv[2]]
# The first frame can precede the library opening on the worker.
for attempt in range(3):
    path = "/data/local/tmp/apps.xml"
    subprocess.run([*device, "shell", "uiautomator", "dump", path], check=True, timeout=30)
    tree = ET.fromstring(subprocess.check_output([*device, "exec-out", "cat", path], timeout=10))
    buttons = {node.get("text") for node in tree.iter("node")
               if node.get("package") == "town.vapor.apps.preview" and node.get("clickable") == "true"}
    if {"New app", "Open app", "Shared spaces"} <= buttons:
        print("The launcher opened Apps with New app, Open app, and Shared spaces.")
        break
else:
    raise SystemExit("The preview did not open the app library.")
PY

"$adb" -s "$serial" install "$apks/vapor-apps-fixture-debug.apk"
output=$(timeout 90 "$adb" -s "$serial" shell am instrument -w -r town.vapor.qa.surface/.SurfaceRuntime | tr -d '\r')
printf '%s\n' "$output"
grep -Fxq 'INSTRUMENTATION_RESULT: vapor_checks=session,typed-error,unpaired-forum,sqlite-reopen,apps,spaces' <<< "$output"
grep -Fxq 'INSTRUMENTATION_CODE: -1' <<< "$output"
