#!/usr/bin/env bash
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Replay the read-only retrieval example using the guide and validator from this
# checkout. No daemon, embedding service, or Field store participates.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
scratch="$(mktemp -d)"
trap 'rm -rf -- "$scratch"' EXIT
cd "$scratch"
guide=docs/field-memory.md
validator=crates/vapor-store/src/field_memory.rs
mkdir -p docs crates/vapor-store/src/field_memory
cp "$root/$guide" "$guide"
cp "$root/$validator" "$validator"
cp "$root/crates/vapor-store/src/field_memory/write.rs" crates/vapor-store/src/field_memory/
jq 'with_entries(select(.key == "field.evidence" or .key == "field.grants"))' \
  "$root/cumulus.reviews.json" > cumulus.reviews.json
jq --arg guide "$guide" '{
  version, documents: [$guide],
  claims: (.claims | with_entries(select(.key == "field.evidence" or .key == "field.grants")))
}' "$root/cumulus.json" > cumulus.json

# A retrieval cache can keep the embedding across a move, but must refresh
# the citation. The adjacent grant claim gives an independent control.
collect_chunks() {
  cumulus chunks --jsonl | jq -se --arg guide "$guide" '
    if length != 2 or any(.[]; .path != $guide or .version != 1 or
        (.key | length) != 64 or (.fingerprint | length) != 64) then
      error("Expected the evidence and grant passages from the guide")
    else INDEX(.[]; .claim) end'
}
cumulus check --require-reviews --summary
collect_chunks > original.json
printf '\n\n' > "$guide"
cat "$root/$guide" >> "$guide"
collect_chunks > moved.json
jq -se '
  .[0] as $before | .[1] as $after |
  all(["field.evidence", "field.grants"][];
    . as $id | $before[$id] as $old | $after[$id] as $new |
    $old.status == "ok" and $new.status == "ok" and
    $old.key == $new.key and $old.fingerprint == $new.fingerprint and
    $old.startLine + 2 == $new.startLine and $old.endLine + 2 == $new.endLine)
' original.json moved.json > /dev/null

# The quote remains intact. A new qualifier changes the meaning of the
# paragraph, so the review and the embedding both have to be refreshed.
cp "$guide" original.md
sed 's/Each claim accepts up to eight/Only on Fridays. Each claim accepts up to eight/' original.md > "$guide"
result=0
cumulus check --require-reviews --summary --json > findings.json || result=$?
test "$result" -eq 1
jq -e 'map([.id, .status]) == [["field.evidence", "review"]]' findings.json > /dev/null
collect_chunks > edited.json
jq -se '.[0]["field.evidence"].key != .[1]["field.evidence"].key and
  .[0]["field.grants"] == .[1]["field.grants"]' moved.json edited.json > /dev/null
cp original.md "$guide"

# The words did not move again. A higher evidence limit must invalidate only
# their support, even with the original expression left in a comment.
sed 's|(1\.\.=8)\.contains(&evidence\.len())|(1..=9).contains(\&evidence.len()) // &|' \
  "$root/$validator" > "$validator"
result=0
cumulus check --require-reviews --summary --json > findings.json || result=$?
test "$result" -eq 1
jq -e 'map(.id) == ["field.evidence"]' findings.json > /dev/null
collect_chunks > changed.json
jq -se '
  .[0] as $before | .[1] as $after |
  $before["field.grants"] == $after["field.grants"] and
  ($before["field.evidence"] as $a | $after["field.evidence"] as $b |
    $b.status == "failed" and $a.fingerprint != $b.fingerprint and
    $a.key == $b.key and $a.text == $b.text)
' moved.json changed.json > /dev/null
echo "Verified Field citations, reusable text keys, and evidence invalidation."
