# Search local prompt history

The History reader finds human prompts and retained turn or chapter summaries on the computer that ran their sessions. Each result identifies its session and source exchange. Search indexes the whole admitted prompt in overlapping passages and shows an excerpt from the best match. A blank query returns the newest entries first. The current reader uses SQLite full-text search.

## Read a page

Run the local CLI as the person who owns the host. The CLI reads a JSON object from standard input.

```sh
echo '{"q":"release notes","limit":25}' | vapor history prompts --query-stdin
```

The optional fields are `project`, `after` (inclusive Unix seconds), `before` (exclusive Unix seconds), and `cursor`. Pages include `items`, `projects`, `next_cursor` and `used_vectors`. An item has `id`, `kind`, `session_id`, `project`, `started_at_secs` and `excerpt`. The project may be null. To continue, send the same query with the returned cursor. If the index or query changed, request the first page again.

## Import native prompts

Use the version of `vapor` that serves the local History API and the platform binary from the immutable Trail 0.5.0 release. Match that binary to its published SHA-256 digest. The helper needs Python 3.11 or later. Set the following shell variables to the local binaries, published digest and an explicit time window.

```sh
python3 scripts/backfill-prompt-history.py \
  --trail "$TRAIL_BINARY" --trail-sha256 "$TRAIL_SHA256" --vapor "$VAPOR_BINARY" \
  --after "$START_SECONDS" --before "$END_SECONDS"
```

The default run counts each proposed change against existing entries and exclusions. It keeps the candidate text in memory. Read its count of eligible, suppressed and temporarily unavailable exchanges. Add `--apply` to the same command to admit eligible prompts into this host's private index. The host checks caller identity and registered secrets. Trail verifies each source before supplying a human prompt. A continued or changed source can be temporarily unavailable. Run the same command after Trail has indexed it to reconcile that exchange. Add `--refresh-changed-sources` to re-index changed sources once in the temporary metadata snapshot before retrying. The import writes at most 64 exchanges in a transaction. Repeating an interrupted import preserves committed pages and updates rewritten entries.

`--source-counts-only` measures the native reader's coverage when a host is awaiting an upgrade. It does not create or update a search index. All three modes print only counts.

The index lives in the owner's Vapor data directory under `prompt-history/search.db`. Keep it covered by the same private host backup policy as other local application data. The importer preserves existing files with an unknown database identity.

## Forget a session

```sh
vapor history forget "$TRAIL_SESSION_ID"
```

This removes that session's prompts and summaries from search and records the exclusion in the same transaction. Later imports honor it. A verified exchange exclusion removes the prompt and its derived summaries and records a local exclusion. Earlier or repeated import batches cannot re-admit that exchange. The import currently has no revisioned re-admission command. An unavailable or disconnected source preserves previously admitted entries. Original provider transcripts follow the provider's own retention policy.

## Read a session’s chapters

Select the Vapor session on its own host. The local daemon advertises `history-chapters-v1` in `GET /v2/meta`. Pass its host, record ID, and current wrapper session ID using the [chapter query fields](../crates/vapor-proto/src/chapters.rs).

```sh
vapor history chapters --query-stdin < selected-session.json
```

Each chapter carries its first and last turn and the summary through its last turn. The collapsed view also includes the latest summarized turn. Set `expand` to a chapter’s `first_turn` to include each turn’s short summary and canonical exchange ID. If the latest turn is inside the expanded chapter it appears once, inside `turns`. `pending_from` identifies the first turn awaiting a verified digest.

The `source` field identifies what the host could read. `supplied_digests` presents retained turn and chapter summaries. `indexed_activity` presents completed activity using fixed labels and counts. The host resolves the current wrapper to its native conversation. A Mission with several source segments must agree on the conversation across those segments. A changed host or wrapper returns `scope_changed`. An older session without a verified native conversation returns `source_unavailable`.

Forgetting the session prevents both reading modes. Withdrawing a turn retracts its summary and all chapter updates that depend on it. The host can display an eligible earlier prefix once it verifies that prefix with Trail. Trail 0.6.1 verifies a multi-turn text prefix in one reading of its native file. Trail 0.6.0 can verify one turn. These responses are local, person-authenticated, and carry `Cache-Control: no-store`.
