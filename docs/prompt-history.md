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

## Summarize a completed turn

A person on the local host can authorize one completed turn and its preceding chapter context for a Mission. Use the pinned Trail binary's `summary-input` with `metadata_only` to obtain the canonical `session_id`, `exchange_id` and `source_revision`. Send a local, person-authenticated command to `POST /v2/missions/{mission}/commands` with a unique request ID. This example permits Claude and caps the reserved cost at one Fuel.

```json
{
  "request_id": "summarize-1",
  "command": "turn.summarize",
  "args": {
    "session_id": "<Trail session ID>",
    "exchange_id": "<canonical exchange ID>",
    "source_revision": "<64-character source revision>",
    "context": "session_chapter_summaries",
    "vendors": ["claude"],
    "retain": "local_summaries",
    "max_microfuel": 1000000
  }
}
```

The host reads the human prompt and final reply from the verified source, scrubs them and checks the current chapter against its original turns. A compatible Sonnet subscription needs a fresh usage observation, measured spare capacity and an exclusive lease. Other providers await qualification. The model returns a short turn summary and a revised chapter summary, including whether this turn starts a new chapter. History publishes both together after the host rechecks the sources and the predecessor revision. Forgetting the session or withdrawing a source also bars late publication. A second request using the same request ID reads the same outcome.

The effect receipt records measured Fuel, its price basis and the model's observed outcome. The observation describes what the model inferred. An interrupted call with unknown usage keeps its reservation for reconciliation. The Mission's protected source text stays out of the effect receipt. The vendor receives the scrubbed turn and permitted context under the local person's grant.

## Forget a session

```sh
vapor history forget "$TRAIL_SESSION_ID"
```

This removes that session's prompts and summaries from search and records the exclusion in the same transaction. Later imports honor it. A verified exchange exclusion removes the prompt and its derived summaries and records a local exclusion. Earlier or repeated import batches cannot re-admit that exchange. The import currently has no revisioned re-admission command. An unavailable or disconnected source preserves previously admitted entries. Original provider transcripts follow the provider's own retention policy.
