#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Build the phone-facing API and generate Kotlin from the target library's metadata.
set -euo pipefail
: "${RUNNER_TEMP:?}" "${ANDROID_HOME:?}"
target=${1:-aarch64-linux-android}
case "$target" in
  aarch64-linux-android) machine=AArch64 ;;
  x86_64-linux-android) machine=X86-64 ;;
  *) echo "Unsupported Android target: $target" >&2; exit 2 ;;
esac
# A partial NDK download can fail during extraction. Retry only the installer.
ndk=27.2.12479018
for attempt in 1 2 3; do
  if "$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager" "ndk;$ndk"; then
    break
  else
    status=$?
    if (( attempt == 3 )); then exit "$status"; fi
    sleep "$((attempt * 5))"
  fi
done
bin="$ANDROID_HOME/ndk/$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin"
env_target=${target//-/_}
export "CC_$env_target=$bin/${target}28-clang"
export "AR_$env_target=$bin/llvm-ar"
export "CARGO_TARGET_${env_target^^}_LINKER=$bin/${target}28-clang"
if [[ -n "${2:-}" ]]; then
  out=$2
  mkdir "$out"
else
  out=$(mktemp -d "$RUNNER_TEMP/vapor-android-surface.XXXXXXXX")
fi
if [[ -z "${VAPOR_UNIFFI_BINDGEN:-}" ]]; then
  cargo install --locked --version 0.33.0 --features cli --bin uniffi-bindgen --root "$out/uniffi" uniffi
  VAPOR_UNIFFI_BINDGEN=$out/uniffi/bin/uniffi-bindgen
fi
args=(--locked --target "$target" -p vapor-app-core --no-default-features --features surface)
cargo tree "${args[@]}" --edges normal,build --format '{p}' > "$out/dependencies"
if grep -E '(vapor-core|rquickjs|wasmi|oxc_[a-z_]+) v[0-9]' "$out/dependencies"; then
  echo "The Android surface unexpectedly includes routing or a plugin engine." >&2
  exit 1
fi
# UniFFI 0.33 reads the ELF symbol table. Keep it until the bindings have been generated.
# NDK r27 needs both flags for phones with 16 KiB pages, including the RELRO boundary.
CARGO_PROFILE_RELEASE_STRIP=none cargo rustc "${args[@]}" --release --lib --crate-type cdylib -- \
  -Dunused-crate-dependencies \
  -C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,-z,common-page-size=16384
library="${CARGO_TARGET_DIR:-target}/$target/release/libvapor_app_core.so"
"$bin/llvm-readelf" --file-header "$library" > "$out/header"
grep "Machine:.*$machine" "$out/header"
"$VAPOR_UNIFFI_BINDGEN" generate --metadata-no-deps --language kotlin --no-format --out-dir "$out/kotlin" "$library"
mapfile -t sources < <(find "$out/kotlin" -type f -name '*.kt' | sort)
[[ ${#sources[@]} -gt 0 ]]
# A consumer of the shared session/replica surface must compile against the generated API.
cat > "$out/Consumer.kt" <<'KOTLIN'
import uniffi.vapor_app_core.SurfaceCore
import uniffi.vapor_app_core.SurfaceException
import uniffi.vapor_app_core.SurfaceReplica
import uniffi.vapor_app_core.nativeApps

fun apps(directory: String, request: String): String = nativeApps(directory, request)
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
grep -F 'uniffi_vapor_app_core_fn_func_native_apps' "$out/exports"
wc -c "$out/libvapor_app_core.so" "$out/consumer.jar"
if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
  printf 'kotlin=%s\nlibrary=%s\ndirectory=%s\nbindgen=%s\n' \
    "$out/kotlin" "$out/libvapor_app_core.so" "$out" "$VAPOR_UNIFFI_BINDGEN" >> "$GITHUB_OUTPUT"
fi
