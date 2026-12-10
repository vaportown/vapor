#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Run existing routing and activity tests inside a disposable Android emulator.
set -euo pipefail
: "${RUNNER_TEMP:?}" "${ANDROID_HOME:?}"
export ANDROID_AVD_HOME="$RUNNER_TEMP/vapor-avd"
mkdir -p "$ANDROID_AVD_HOME"
sdk="$ANDROID_HOME/cmdline-tools/latest/bin"
adb="$ANDROID_HOME/platform-tools/adb"
emulator="$ANDROID_HOME/emulator/emulator"
image='system-images;android-35;google_apis;x86_64'
ndk=27.2.12479018
"$sdk/sdkmanager" 'platform-tools' 'emulator' "$image" "ndk;$ndk"
export CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER="$ANDROID_HOME/ndk/$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/x86_64-linux-android28-clang"
rustup target add x86_64-linux-android
cargo test --locked --target x86_64-linux-android -p vapor-core --lib --no-run --message-format=json > "$RUNNER_TEMP/vapor-core-build.jsonl"
binary=$(python3 - "$RUNNER_TEMP/vapor-core-build.jsonl" <<'PY'
import json, sys
tests = [msg["executable"] for line in open(sys.argv[1]) for msg in [json.loads(line)]
         if msg.get("reason") == "compiler-artifact" and msg.get("executable")
         and msg["target"]["name"] == "vapor_core" and msg["profile"]["test"]]
assert len(tests) == 1, "Expected the vapor-core test executable"
print(tests[0])
PY
)
printf 'no\n' | "$sdk/avdmanager" create avd --name vapor-ci --package "$image" --device pixel_6
"$emulator" -avd vapor-ci -port 5554 -no-window -no-audio -no-boot-anim -no-snapshot -accel on -gpu swiftshader_indirect > "$RUNNER_TEMP/vapor-emulator.log" 2>&1 &
owned_emulator=$!
serial=emulator-5554
cleanup() {
  "$adb" -s "$serial" emu kill >/dev/null 2>&1 || true
  wait "$owned_emulator" || true
}
trap cleanup EXIT
"$adb" -s "$serial" wait-for-device
for ((i = 0; i < 120; i++)); do
  if [[ $("$adb" -s "$serial" shell getprop sys.boot_completed | tr -d '\r') == 1 ]]; then break; fi
  kill -0 "$owned_emulator" || { tail -30 "$RUNNER_TEMP/vapor-emulator.log"; exit 1; }
  sleep 2
done
[[ $("$adb" -s "$serial" shell getprop sys.boot_completed | tr -d '\r') == 1 ]]
"$adb" -s "$serial" shell getprop ro.build.fingerprint
dest=/data/local/tmp/vapor-core-tests
"$adb" -s "$serial" push "$binary" "$dest"
"$adb" -s "$serial" shell chmod 700 "$dest"
for case in dispatch::tests::short_routes_preserve_case_spill_and_trailing_directory_precedence rotation::tests::no_stale_original_stop_withdraws_and_preserves_queued_prompts; do
  output=$("$adb" -s "$serial" shell "$dest" --exact "$case")
  printf '%s\n' "$output"
  grep -Fq '1 passed; 0 failed' <<< "$output"
done
