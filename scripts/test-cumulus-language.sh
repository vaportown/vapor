#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# The registry quotes code, including protocol spellings that the glossary
# retired for prose. Keep these file-specific exceptions out of reader text.
set -euo pipefail
jq -e --rawfile dark docs/diagrams/architecture-dark.svg \
      --rawfile light docs/diagrams/architecture-light.svg '
  def check_name($id):
    if test("(^|[^a-z0-9])(accounts?|tasks?)([^a-z0-9]|$)"; "i")
    then error("Retired name in " + $id) else true end;
  def diagram($id):
    gsub("data-card-id=\"accounts\""; "")
    | gsub(">name_task</text>"; "")
    | check_name($id);
  all(.claims | to_entries[];
      .key as $id
      | all(.value | .statement, .review, (.scope // ""); check_name($id)))
  and ($dark | diagram("architecture-dark.svg"))
  and ($light | diagram("architecture-light.svg"))
' cumulus.json > /dev/null
