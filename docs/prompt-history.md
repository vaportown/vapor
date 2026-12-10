# Search local prompt history

The History reader finds human prompts and retained turn or chapter summaries on the computer that ran their sessions. Each result identifies its session and source exchange. Search indexes the whole admitted prompt in overlapping passages and shows an excerpt from the best match. A blank query returns the newest entries first. The current reader uses SQLite full-text search.

## Read a page

Run the local CLI as the person who owns the host. The CLI reads a JSON object from standard input.

```sh
echo '{"q":"release notes","limit":25}' | vapor history prompts --query-stdin
```

The optional fields are `project`, `after` (inclusive Unix seconds), `before` (exclusive Unix seconds), and `cursor`. Pages include `items`, `projects`, `next_cursor` and `used_vectors`. An item has `id`, `kind`, `session_id`, `project`, `started_at_secs` and `excerpt`. The project may be null. To continue, send the same query with the returned cursor. If the index or query changed, request the first page again.

## Import native prompts

Run the command on the host that owns the sessions. The installed Vapor command locates its bundled Trail 0.6.0 reader, verifies its release checksum and checks that the running local daemon accepts the person's request. The importer uses Python 3.9 or later. On a new host, run `vapor trail sync` to index native session metadata, or run it again to discover new sessions before importing. Set the start and end of the time window in Unix seconds.

```sh
vapor history import --after "$START_SECONDS" --before "$END_SECONDS"
```

The default run counts each proposed change against existing entries and exclusions. It keeps the candidate text in memory. Read its count of eligible, suppressed and temporarily unavailable exchanges. Add `--apply` to the same command to admit eligible prompts into this host's private index. The host checks caller identity and registered secrets. Trail verifies each source before supplying a human prompt. A continued or changed source can be temporarily unavailable. Run the same command after Trail has indexed it to reconcile that exchange. Add `--refresh-changed-sources` to re-index changed sources once in the temporary metadata snapshot before retrying. The import writes at most 64 exchanges in a transaction. Repeating an interrupted import preserves committed pages and updates rewritten entries.

The source-checkout helper’s `--source-counts-only` option measures the native reader's coverage when a host is awaiting an upgrade. It does not create or update a search index. The source-checkout diagnostic and the installed import command print only counts.

The index lives in the owner's Vapor data directory under `prompt-history/search.db`. Keep it covered by the same private host backup policy as other local application data. The importer preserves existing files with an unknown database identity.

## Forget a session

```sh
vapor history forget "$TRAIL_SESSION_ID"
```

This removes that session's prompts and summaries from search and records the exclusion in the same transaction. Later imports honor it. A verified exchange exclusion removes the prompt and its derived summaries and records a local exclusion. Earlier or repeated import batches cannot re-admit that exchange. The import currently has no revisioned re-admission command. An unavailable or disconnected source preserves previously admitted entries. Original provider transcripts follow the provider's own retention policy.
