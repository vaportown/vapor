#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Build the phone-facing API and generate Kotlin from the arm64 library's own metadata.
set -euo pipefail
: "${RUNNER_TEMP:?}" "${ANDROID_HOME:?}" "${VAPOR_UNIFFI_BINDGEN:?}"
target=aarch64-linux-android
ndk=27.2.12479018
"$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager" "ndk;$ndk"
bin="$ANDROID_HOME/ndk/$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin"
export CC_aarch64_linux_android="$bin/aarch64-linux-android28-clang"
export AR_aarch64_linux_android="$bin/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_aarch64_linux_android"
out=$(mktemp -d "$RUNNER_TEMP/vapor-android-surface.XXXXXXXX")
args=(--locked --target "$target" -p vapor-app-core --no-default-features --features surface)
cargo tree "${args[@]}" --edges normal --format '{p}' > "$out/dependencies"
if grep -E '(rquickjs|wasmi|oxc_[a-z_]+) v[0-9]' "$out/dependencies"; then
  echo "The Android surface unexpectedly includes a plugin engine." >&2
  exit 1
fi
# UniFFI 0.33 reads the ELF symbol table. Keep it until the bindings have been generated.
CARGO_PROFILE_RELEASE_STRIP=none cargo rustc "${args[@]}" --release --lib --crate-type cdylib
library="${CARGO_TARGET_DIR:-target}/$target/release/libvapor_app_core.so"
"$bin/llvm-readelf" --file-header "$library" > "$out/header"
grep 'Machine:.*AArch64' "$out/header"
"$VAPOR_UNIFFI_BINDGEN" generate --metadata-no-deps --language kotlin --no-format --out-dir "$out/kotlin" "$library"
mapfile -t sources < <(find "$out/kotlin" -type f -name '*.kt' | sort)
[[ ${#sources[@]} -gt 0 ]]
# A consumer of the shared session/replica surface must compile against the generated API.
cat > "$out/Consumer.kt" <<'KOTLIN'
import uniffi.vapor_app_core.SurfaceCore
import uniffi.vapor_app_core.SurfaceException
import uniffi.vapor_app_core.SurfaceReplica

fun sessions(core: SurfaceCore): String = core.sessions(360f)
fun forum(replica: SurfaceReplica): String = replica.forum("sample")
fun detail(error: SurfaceException): String = when (error) {
    is SurfaceException.Invalid -> error.detail
    is SurfaceException.Unavailable -> error.detail
}
KOTLIN
kotlinc -cp /usr/share/java/jna.jar "${sources[@]}" "$out/Consumer.kt" -d "$out/consumer.jar"
test -s "$out/consumer.jar"
"$bin/llvm-strip" --strip-unneeded -o "$out/libvapor_app_core.so" "$library"
"$bin/llvm-nm" --dynamic --defined-only "$out/libvapor_app_core.so" > "$out/exports"
grep -F 'uniffi_vapor_app_core_fn_method_surfacecore_sessions' "$out/exports"
grep -F 'uniffi_vapor_app_core_fn_method_surfacereplica_forum' "$out/exports"
wc -c "$out/libvapor_app_core.so" "$out/consumer.jar"
if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
  echo "kotlin=$out/kotlin" >> "$GITHUB_OUTPUT"
fi
