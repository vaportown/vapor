#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

set -euo pipefail
: "${ANDROID_HOME:?}"
export RUNNER_TEMP=${RUNNER_TEMP:-${TMPDIR:-/tmp}}
work=$(mktemp -d "$RUNNER_TEMP/vapor-apps.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT

# CI supplies both target builds. A developer needs only the phone build.
if [[ $# == 0 ]]; then
  bash scripts/platforms/build-android-surface.sh aarch64-linux-android "$work/phone"
  set -- "$work/phone"
elif [[ $# != 2 ]]; then
  echo "Run bash scripts/platforms/build-android-apps.sh to build for an ARM64 phone." >&2
  exit 2
fi
mkdir "$work/android"
cp -R crates/vapor-app-core/android/{build.gradle,settings.gradle,src,town} "$work/android/"
if [[ $# == 2 ]]; then
  mkdir "$work/tests"
  cp -R crates/vapor-app-core/tests/android-surface "$work/tests/"
fi
"$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager" 'platforms;android-36' 'build-tools;35.0.0'
curl --fail --silent --show-error --location --retry 3 https://services.gradle.org/distributions/gradle-8.14.3-bin.zip -o "$work/gradle.zip"
printf '%s  %s\n' bd71102213493060956ec229d946beee57158dbd89d0e62b91bca0fa2c5f3531 "$work/gradle.zip" | sha256sum --check
unzip -q "$work/gradle.zip" -d "$work"

package_apps() {
  local abi=$1 source=$2 apk
  local tasks=(assemblePreviewDebug)
  if [[ $abi == x86_64 ]]; then tasks+=(assembleFixtureDebug); fi
  mkdir -p "$work/lib/$abi" "target/android/$abi"
  cp "$source/libvapor_app_core.so" "$work/lib/$abi/"
  "$work/gradle-8.14.3/bin/gradle" --no-daemon --console=plain -p "$work/android" \
    -Pabi="$abi" -Pbindings="$source/kotlin" -PnativeLibs="$work/lib" "${tasks[@]}"
  apk="$work/android/build/outputs/apk/preview/debug/vapor-apps-preview-debug.apk"
  verify_apk "$apk" "$abi" town.vapor.apps.preview
  cp "$apk" "target/android/$abi/"
  printf 'Built target/android/%s/vapor-apps-preview-debug.apk\n' "$abi"
  if [[ $abi == x86_64 ]]; then
    apk="$work/android/build/outputs/apk/fixture/debug/vapor-apps-fixture-debug.apk"
    verify_apk "$apk" "$abi" town.vapor.qa.surface
    cp "$apk" "target/android/$abi/"
  fi
}

verify_apk() {
  local apk=$1 abi=$2 package=$3 permissions
  test -s "$apk"
  unzip -tq "$apk" "lib/$abi/libvapor_app_core.so" "lib/$abi/libjnidispatch.so"
  "$ANDROID_HOME/build-tools/35.0.0/apksigner" verify "$apk"
  "$ANDROID_HOME/build-tools/35.0.0/zipalign" -c -P 16 4 "$apk"
  permissions=$("$ANDROID_HOME/build-tools/35.0.0/aapt" dump permissions "$apk")
  local expected="package: $package"
  if [[ $package == town.vapor.apps.preview ]]; then
    expected+=$'\n'"uses-permission: name='android.permission.INTERNET'"
  fi
  [[ "$permissions" == "$expected" ]]
  "$ANDROID_HOME/cmdline-tools/latest/bin/apkanalyzer" manifest print "$apk" > "$work/manifest.xml"
  python3 -I scripts/platforms/check-android-apps.py "$work/manifest.xml" "$apk" "$abi"
}

package_apps arm64-v8a "$1"
if [[ $# == 2 ]]; then package_apps x86_64 "$2"; fi
