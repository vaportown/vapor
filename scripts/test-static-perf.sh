#!/usr/bin/env bash
# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT

# [screen.fast] Exercise the release script and its metric reader without compiling.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")"
fixture=$(mktemp -d)
trap 'rm -rf "$fixture"' EXIT

strace() { return 1; }
python3() {
  if [[ $1 == - ]]; then
    echo budgets >> "$fixture/order"
  else
    command python3 "$@"
  fi
}

cargo() {
  local argv="$*" part
  case " $argv " in
    *" -p vapor-home "*)
      [[ " $* " == *" --release --locked --target $target -p vapor-home --features desktop --no-fail-fast -- --ignored --nocapture --test-threads=1 "* ]] || return 2
      case "${argv##*--test-threads=1 }" in
        "--skip thousands_of")
          part=metrics
          echo 'PERF_METRIC home_first_frame_ms_p95=1'
          if [[ $fault != missing ]]; then echo 'PERF_METRIC home_key_to_frame_ms_p95=1'; fi ;;
        "thousands_of_days") part=days ;;
        "thousands_of --skip thousands_of_days") part=walks ;;
        *) return 2 ;;
      esac
      echo "$part" >> "$fixture/order"
      [[ $fault != "$part" ]] ;;
    *" -p vapor-store "*) echo store >> "$fixture/order" ;;
    *" -p vapor-sim "*) echo '{"reason":"compiler-artifact","executable":"/usr/bin/true","target":{"name":"perf_budgets"}}' ;;
    *) return 2 ;;
  esac
}

run() {
  local target=$1 fault=$2 GITHUB_REF_TYPE=$3 status=0
  : > "$fixture/order"
  ( source ./check-static-perf.sh "$target" ) > "$fixture/log" 2>&1 || status=$?
  if [[ $fault == none ]]; then
    [[ $status == 0 ]] || { cat "$fixture/log"; exit 1; }
  else
    [[ $status == 1 ]]
  fi
  order=$(paste -sd ' ' "$fixture/order")
  if [[ $GITHUB_REF_TYPE == tag ]]; then
    [[ $order == "metrics store store budgets" ]]
  else
    [[ $order == "metrics days walks store store budgets" || $order == "metrics walks days store store budgets" ]]
  fi
}

for arch in x86_64 aarch64; do
  run "$arch-unknown-linux-musl" none tag
  for error in none metrics missing days walks; do
    run "$arch-unknown-linux-musl" "$error" branch
  done
done
