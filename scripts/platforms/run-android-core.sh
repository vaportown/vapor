#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Run existing routing and activity tests inside a disposable Android emulator.
set -euo pipefail
: "${RUNNER_TEMP:?}" "${ANDROID_HOME:?}"
ndk=27.2.12479018
"$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager" "ndk;$ndk"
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
source scripts/platforms/start-android-emulator.sh
dest=/data/local/tmp/vapor-core-tests
"$adb" -s "$serial" push "$binary" "$dest"
"$adb" -s "$serial" shell chmod 700 "$dest"
for case in dispatch::tests::short_routes_preserve_case_spill_and_trailing_directory_precedence rotation::tests::no_stale_original_stop_withdraws_and_preserves_queued_prompts; do
  output=$("$adb" -s "$serial" shell "$dest" --exact "$case")
  printf '%s\n' "$output"
  grep -Fq '1 passed; 0 failed' <<< "$output"
done
