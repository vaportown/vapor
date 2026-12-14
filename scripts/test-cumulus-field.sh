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
mkdir -p docs
cp "$root/$guide" "$guide"
# Limit the copy to known inputs. Never take paths from review text.
for source in "$validator" crates/vapor-store/src/field_memory/{write.rs,schema.sql} \
  crates/vapor-proto/src/{field_memory,field_evidence}.rs crates/vapor/src/field_cli.rs \
  crates/vapord/src/field_memory.rs crates/vapor-search/examples/cumulus_field.rs \
  scripts/test-cumulus-field.sh; do
  mkdir -p "${source%/*}"
  cp "$root/$source" "$source"
done
jq --arg guide "$guide" '{
  version, documents: [$guide], claims: (.claims | {
    "field.evidence", "field.grants", "field.write"
  })
}' "$root/cumulus.json" > cumulus.json
jq --slurpfile registry cumulus.json 'with_entries(select(.key as $id | $registry[0].claims | has($id)))' \
  "$root/cumulus.reviews.json" > cumulus.reviews.json

# A retrieval cache can keep the embedding across a move, but must refresh
# the citation. The adjacent grant claim gives an independent control.
collect_chunks() {
  cumulus chunks --jsonl "$@" | jq -se --arg guide "$guide" '
    if any(.[]; .path != $guide or .version != 1 or
        (.key | length) != 64 or (.fingerprint | length) != 64) or
        ([.[] | select(.claim == "field.evidence")] | length) != 1 or
        ([.[] | select(.claim == "field.grants") | .key] | unique | length) < 3 then
      error("Expected the evidence limit, grant instructions, and JSON example")
    else sort_by(.startLine, .endLine, .key) end'
}

# Check the raw result before parsing. A successful last pipeline step
# cannot turn a failed export into an empty or partially refreshed index.
expect_withheld() {
  local want="$1" code=0
  shift
  cumulus chunks --require-reviews "$@" > strict.out 2> strict.err || code=$?
  test "$code" -eq "$want"
  test ! -s strict.out
}

collect_chunks --require-reviews > original.json
collect_chunks > ordinary.json
cmp original.json ordinary.json

# Replay the linked lookup with fixed commands. Never execute retrieved text.
grep -Fq '(docs/field-memory.md#find-the-passage-behind-a-claim)' "$root/README.md"
grep -Fxq '## Find the passage behind a claim' "$guide"
grep -Fxq 'cumulus chunks field.evidence --jsonl' "$guide"
grep -Fxq 'cumulus explain field.evidence' "$guide"
grep -Fq 'cumulus chunks --require-reviews --jsonl' "$guide"
expect_withheld 2 absent --json
location="$(cumulus chunks field.evidence --jsonl | jq -ser --slurpfile all original.json --rawfile doc "$guide" '
  select(. == ($all[0] | map(select(.claim == "field.evidence")))) |
  .[0] as $p |
  select($p.status == "ok" and $p.assessment == "supported" and
    ($doc | split("\n") | .[$p.startLine - 1:$p.endLine] | join("\n")) == $p.text) |
  $p.path + ":" + ($p.line | tostring)')"
cumulus explain field.evidence > explanation.txt
grep -Fq "$location " explanation.txt

# A new heading can make a promise outside the reviewed paragraph. Compare
# both revisions so an edit that removes the only search term stays visible.
mkdir -p prior/docs
cp cumulus.json prior/
cp "$guide" "prior/$guide"
heading='## A Field claim accepts eight observations'
printf '\n%s\n' "$heading" >> "$guide"
collect_chunks --require-reviews > unmarked.json
cmp original.json unmarked.json
title_line="$(grep -nFx "$heading" "$guide" | cut -d: -f1)"
compare_headings() {
  cumulus coverage --against prior --candidates --fail-on-loss --json
}
compare_headings | jq -e --arg guide "$guide" --argjson n "$title_line" '
  .gaps == [] and .candidates == [{
    path: $guide, matches: ["field.evidence"], change: "added",
    count: 1, previousLines: [], currentLines: [$n]
  }]' > /dev/null
cp "$guide" "prior/$guide"
sed '$d' "prior/$guide" > "$guide"
printf '%s\n' '## How to read the evidence' >> "$guide"
compare_headings | jq -e --arg guide "$guide" --argjson n "$title_line" '
  .gaps == [] and .candidates == [{
    path: $guide, matches: ["field.evidence"], change: "removed",
    count: 1, previousLines: [$n], currentLines: []
  }]' > /dev/null
cp "$root/$guide" "prior/$guide"
cp "prior/$guide" "$guide"
printf '\n%s\n%s\n' '<!-- watch[field.evidence] -->' "$heading" >> "$guide"
compare_headings | jq -e '.gaps == [] and .candidates == []' > /dev/null
cumulus probe "$guide" --before "$heading" --after '## A Field claim accepts ten observations' --json |
  jq -e '.document == ["field.evidence"]' > /dev/null
expect_withheld 1 field.evidence --jsonl
cp "prior/$guide" "$guide"

# The text after the first sentence can move to another guide while the
# original quote stays intact. Project globs see the destination once staged.
(
  mkdir -p coverage/docs/limits
  cd coverage
  unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR GIT_OBJECT_DIRECTORY
  git init -q
  jq --slurpfile project "$root/cumulus.json" '
    .documents = [$project[0].documents[] | select(. == "*.md")] |
    if .documents == ["*.md"] then . else error("Expected tracked Markdown") end
  ' ../cumulus.json > cumulus.json
  extra=docs/limits/evidence.md
  cp "../$guide" "$guide"
  git add -- "$guide"
  cumulus coverage --against .. --fail-on-loss > /dev/null
  sed -n 's/^Each claim accepts .*\. \(Include at least one\..*\)$/\1/p' "../$guide" > "$extra"
  grep -q 'Include at least one\.' "$extra"
  sed '/^Each claim accepts /s/ Include at least one\..*//' "../$guide" > "$guide"
  cumulus coverage --against .. --fail-on-loss > /dev/null
  git add -- "$extra"
  result=0
  cumulus coverage --against .. --fail-on-loss --json > loss.json || result=$?
  test "$result" -eq 1
  jq -e --arg from "$guide" --arg to "$extra" '
    .unregistered == [] and .currentDocuments == 2 and (.gaps | length) == 1 and
    (.gaps[0] | .previous.path == $from and .current.path == $to and
      .current.startLine == 1 and .claims == ["field.evidence"] and .words >= 6)
  ' loss.json > /dev/null
  jq --arg path "$extra" '
    .claims["field.evidence"].targets += [{path: $path, quote: "Include at least one."}]
  ' cumulus.json > repaired.json
  mv repaired.json cumulus.json
  cumulus coverage --against .. --fail-on-loss > /dev/null
)

printf '\n\n' > "$guide"
cat "$root/$guide" >> "$guide"
collect_chunks --require-reviews > moved.json
jq -se '
  .[0] as $before | .[1] as $after |
  ($before | length) == ($after | length) and
  all($before | keys[];
    . as $i | $before[$i] as $old | $after[$i] as $new |
    $old.status == "ok" and $new.status == "ok" and
    $old.claim == $new.claim and $old.key == $new.key and
    $old.fingerprint == $new.fingerprint and $old.text == $new.text and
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
expect_withheld 1 --jsonl
expect_withheld 1 field.grants --json
collect_chunks > edited.json
jq -se '
  def grants: map(select(.claim == "field.grants"));
  def evidence: .[] | select(.claim == "field.evidence");
  (.[0] | evidence) as $old | (.[1] | evidence) as $new |
  ($new.status == "review" and $old.key != $new.key and $old.text != $new.text) and
  (.[0] | grants) == (.[1] | grants)
' moved.json edited.json > /dev/null
cp original.md "$guide"

# The words did not move again. A higher evidence limit must invalidate only
# their support, even with the original expression left in a comment.
sed 's|(1\.\.=8)\.contains(&evidence\.len())|(1..=9).contains(\&evidence.len()) // &|' \
  "$root/$validator" > "$validator"
result=0
cumulus check --require-reviews --summary --json > findings.json || result=$?
test "$result" -eq 1
jq -e 'map(.id) == ["field.evidence"]' findings.json > /dev/null
expect_withheld 1 field.evidence --jsonl
collect_chunks > changed.json
jq -se '
  def grants: map(select(.claim == "field.grants"));
  def evidence: .[] | select(.claim == "field.evidence");
  (.[0] | evidence) as $a | (.[1] | evidence) as $b |
  (.[0] | grants) == (.[1] | grants) and
  $b.status == "failed" and $a.fingerprint != $b.fingerprint and
  $a.key == $b.key and $a.text == $b.text
' moved.json changed.json > /dev/null

cp "$root/$validator" "$validator"
cp cumulus.reviews.json supported.json
jq 'del(."field.grants")' supported.json > cumulus.reviews.json
expect_withheld 1 field.evidence --json
collect_chunks > missing.json
jq -se '
  def evidence: .[] | select(.claim == "field.evidence");
  (.[0] | evidence) == (.[1] | evidence)
' moved.json missing.json > /dev/null
cp supported.json cumulus.reviews.json
collect_chunks --require-reviews > restored.json
cmp moved.json restored.json
sed 's/Each claim accepts/Each claim can use/' original.md > "$guide"
expect_withheld 2 field.evidence --jsonl
grep -Fq 'quote missing or ambiguous' strict.err

# Reject a split or partial example. Decode both requests as data.
jq -e --arg command "vapor field memory write --stdin <<'JSON'" '
  [ .[] | select(.claim == "field.write") | .text | split("\n")
    | select(.[1] == $command) | .[2:-2] | join("\n") | fromjson
  ] | length == 2 and all(.[]; .operation_id | type == "string") and
      (.[0].operation_id != .[1].operation_id)
' original.json > /dev/null
sed 's/review-lantern/play-lantern/' "$root/$guide" > "$guide"
expect_withheld 1 field.evidence --jsonl
cumulus chunks field.write --json | jq -e 'map(.status) | unique == ["review"]' > /dev/null
cp "$root/$guide" "$guide"
collect_chunks --require-reviews > repaired.json
cmp original.json repaired.json
echo "Verified Field citations, reusable text keys, and evidence invalidation."
