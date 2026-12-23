#!/usr/bin/env bash
# Measures only. It goes with the next commit.
set -uo pipefail
to="$RUNNER_TEMP/try" part=$1
mkdir -p "$to"
case "$part" in
  mac-programs) which=(--package={vapor,vapor-runtime,vapor-os,vapord,vapor-store}) ;;
  test-vapor) which=(--package={vapor,vapor-runtime,vapor-os} --features=vapor-os/sqlite-backup) ;;
  test-vapord) which=(--package={vapord,vapor-store}) ;;
esac

# Everything from vapor-proto on, as in most checks. Then the tests.
try() { # name, level package...
  local name=$1 began=$SECONDS with=(); shift
  while (($#)); do with+=(--config "profile.test.package.$2.opt-level=$1"); shift 2; done
  touch crates/vapor-proto/src/lib.rs
  cargo test "${which[@]}" ${with[@]+"${with[@]}"} --no-run --timings --message-format=short > "$to/$name.build.log" 2>&1
  local code=$? built=$((SECONDS - began))
  cp target/cargo-timings/cargo-timing.html "$to/$name.html"
  began=$SECONDS
  cargo test "${which[@]}" ${with[@]+"${with[@]}"} --no-fail-fast > "$to/$name.tests.log" 2>&1
  echo "$part $name: build $built s (exit $code), tests $((SECONDS - began)) s (exit $?)"
}

{
  bash scripts/lane.sh restore "$part"
  try as-it-is
  try two-at-0 0 vapor-providers 0 vapor-home
  try four-at-0 0 vapor-providers 0 vapor-home 0 vapor-core 0 vapor-search
  try three-at-1 1 vapor-providers 1 vapor-home 1 vapor-core
  [[ "$part" != test-vapor ]] || try five-at-0 0 vapor-providers 0 vapor-home 0 vapor-core 0 vapor-search 0 vapor-store
  try as-it-is-again
} 2>&1 | tee "$to/result.txt"
