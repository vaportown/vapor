#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Source this after building the fixture. The caller retains the verified serial until exit.
set -euo pipefail
: "${RUNNER_TEMP:?}" "${ANDROID_HOME:?}"
ANDROID_AVD_HOME=$(mktemp -d "$RUNNER_TEMP/vapor-avd.XXXXXXXX")
export ANDROID_AVD_HOME
avd_name=${ANDROID_AVD_HOME##*/}
sdk="$ANDROID_HOME/cmdline-tools/latest/bin"
adb="$ANDROID_HOME/platform-tools/adb"
emulator="$ANDROID_HOME/emulator/emulator"
image='system-images;android-35;google_apis;x86_64'
"$sdk/sdkmanager" platform-tools emulator "$image"
serial=emulator-5554
if "$adb" devices | awk -v serial="$serial" '$1 == serial { found=1 } END { exit !found }'; then
  echo "The qualification serial is already occupied." >&2
  exit 1
fi
# Check both emulator console/ADB ports, including a previous device still booting.
python3 - <<'PORTS'
import socket
from contextlib import ExitStack
with ExitStack() as stack:
    for port in (5554, 5555):
        sock = stack.enter_context(socket.socket())
        sock.bind(("127.0.0.1", port))
PORTS
printf 'no\n' | "$sdk/avdmanager" create avd --name "$avd_name" --package "$image" --device pixel_6
"$emulator" -avd "$avd_name" -port 5554 -no-window -no-audio -no-boot-anim -no-snapshot -accel on -gpu swiftshader_indirect > "$RUNNER_TEMP/vapor-emulator.log" 2>&1 &
owned_emulator=$!
owns_serial() {
  kill -0 "$owned_emulator" 2>/dev/null &&
    timeout 4 "$adb" -s "$serial" emu avd name 2>/dev/null | tr -d '\r' | grep -Fx "$avd_name" >/dev/null
}
cleanup() {
  if owns_serial; then
    timeout 5 "$adb" -s "$serial" emu kill >/dev/null 2>&1 || true
  fi
  # The owned child can exit before adb ever sees it.
  for ((i = 0; i < 12; i++)); do
    kill -0 "$owned_emulator" 2>/dev/null || break
    sleep 1
  done
  if kill -0 "$owned_emulator" 2>/dev/null; then
    kill -TERM "$owned_emulator" 2>/dev/null || true
  fi
  wait "$owned_emulator" || true
}
trap cleanup EXIT
booted=false
for ((i = 0; i < 120; i++)); do
  if ! kill -0 "$owned_emulator" 2>/dev/null; then
    tail -30 "$RUNNER_TEMP/vapor-emulator.log" >&2
    exit 1
  fi
  if owns_serial && [[ $(timeout 4 "$adb" -s "$serial" shell getprop sys.boot_completed | tr -d '\r') == 1 ]]; then
    booted=true
    break
  fi
  sleep 2
done
if [[ $booted != true ]] || ! owns_serial; then
  echo "The task's Android emulator did not finish booting." >&2
  exit 1
fi
"$adb" -s "$serial" shell getprop ro.build.fingerprint
