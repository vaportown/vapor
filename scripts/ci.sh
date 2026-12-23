#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# A pull request starts from the last build of main and compiles only what changed.
# Main always compiles everything, then saves its build. Nothing else saves one: a pull
# request can hold anyone's code, so its build must never reach another run.
set -euo pipefail

restore() { # part
  local id base
  # A fork's branch can be called main too, so the run has to belong to this repository.
  id=$(gh api "repos/$GITHUB_REPOSITORY/actions/artifacts?name=build-$1&per_page=100" --jq '
    [.artifacts[] | select(.expired | not)
      | select(.workflow_run | .head_branch == "main" and .head_repository_id == .repository_id)]
    | sort_by(.created_at) | last | .id // empty')
  [[ -n "$id" ]] || { echo "There is no saved build. This run compiles everything."; return 0; }
  # A download that stalls for 30 seconds starts again once.
  if ! curl -fsSL --retry 1 --retry-all-errors --speed-limit 1000000 --speed-time 30 --config - \
    -o "$RUNNER_TEMP/build.zip" "$GITHUB_API_URL/repos/$GITHUB_REPOSITORY/actions/artifacts/$id/zip" \
    <<< "header = \"Authorization: Bearer $GH_TOKEN\""; then
    rm -f "$RUNNER_TEMP/build.zip"
    echo "The saved build didn't arrive. This run compiles everything."; return 0
  fi
  unzip -p "$RUNNER_TEMP/build.zip" build.tar.zst | zstd -dc | tar -xf - -C "$HOME"
  rm "$RUNNER_TEMP/build.zip"
  # Cargo compiles a file again when it is newer than its last build. Make every file old,
  # then mark those that differ from the saved commit as new.
  base=$(cat target/.saved-from)
  git fetch -q --no-tags --depth=1 origin "$base"
  git ls-files -z | xargs -0 touch -h -t 202001010000 --
  git diff --name-only --no-renames --diff-filter=d -z "$base" HEAD | xargs -0 touch -h -- target/.saved-from
  echo "Started from $base. Files changed since then: $(git diff --name-only "$base" HEAD | wc -l)"
}

pack() {
  [[ "$GITHUB_EVENT_NAME $GITHUB_REF" == "push refs/heads/main" ]] || { echo "Only main saves its build." >&2; exit 1; }
  git rev-parse HEAD > target/.saved-from
  tar -cf - -C "$HOME" "${PWD#"$HOME"/}/target" .cargo/registry/cache .cargo/registry/index |
    zstd -T0 -3 -q -o "$RUNNER_TEMP/build.tar.zst"
  ls -lh "$RUNNER_TEMP/build.tar.zst"
}

"$@"
