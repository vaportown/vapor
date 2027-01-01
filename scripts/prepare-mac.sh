#!/usr/bin/env bash
# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT

# Download the pinned compiler while Swift builds and verifies the two programs.
set -euo pipefail
: "${RUNNER_TEMP:?}" "${GITHUB_ENV:?}"

# Give each build a process group so cancellation reaches its children.
declare leader
trap '
  trap "" HUP INT TERM
  for leader in $(jobs -p); do
    kill -TERM -- "-$leader" 2>/dev/null || true
  done
  wait
  exit 1
' HUP INT TERM
set -m
bash scripts/setup-blood.sh &
compiler=$!
(
  sh scripts/build-voice.sh "$RUNNER_TEMP/vapor-voice" &&
    sh scripts/build-guide.sh "$RUNNER_TEMP/vapor-guide"
) &
helpers=$!
failed=0
wait "$helpers" || failed=1
wait "$compiler" || failed=1
set +m
trap - HUP INT TERM
((failed == 0)) || exit 1

# Cargo watches the two files by time. Keep the programs we built here and
# reuse a saved time only when the entire signed file matches byte for byte.
if [[ ${BUILD:-} == mac-rest && ! -L target ]]; then
  for name in vapor-voice vapor-guide; do
    output="$RUNNER_TEMP/$name"
    saved="target/.ci-$name"
    [[ -f "$output" && ! -L "$output" && -s "$output" ]]
    if [[ "$GITHUB_EVENT_NAME $GITHUB_REF" == "push refs/heads/main" ]]; then
      mkdir -p target
      [[ ! -e "$saved" && ! -L "$saved" ]]
      cp -p "$output" "$saved"
    elif [[ $GITHUB_EVENT_NAME == pull_request && -f target/.saved-from && ! -L target/.saved-from &&
            -f "$saved" && ! -L "$saved" ]] && cmp -s "$saved" "$output"; then
      touch -h -r "$saved" "$output"
      echo "Reused the build time for $name."
    fi
  done
fi

printf 'VAPOR_VOICE=%s/vapor-voice\nVAPOR_GUIDE=%s/vapor-guide\n' \
  "$RUNNER_TEMP" "$RUNNER_TEMP" >> "$GITHUB_ENV"
