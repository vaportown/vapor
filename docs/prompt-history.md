# Search local prompt history

The History reader finds human prompts and retained turn or chapter summaries on the computer that ran their sessions. Each result identifies its session and source exchange. Search indexes the whole admitted prompt in overlapping passages and shows an excerpt from the best match. A blank query returns the newest entries first. SQLite full-text search is the default. To also search by meaning, request `"hybrid":true` on a machine with the verified local embedding model. A result page reports whether it used vectors.

## Read a page

Run the local CLI as the person who owns the host. The CLI reads a JSON object from standard input.

```sh
echo '{"q":"release notes","limit":25}' | vapor history prompts --query-stdin
```

The optional fields are `project`, `after` (inclusive Unix seconds), `before` (exclusive Unix seconds), and `cursor`. Pages include `items`, `projects`, `next_cursor` and `used_vectors`. An item has `id`, `kind`, `session_id`, `project`, `started_at_secs` and `excerpt`. The project may be null. To continue, send the same query with the returned cursor. If the index or query changed, request the first page again.

## Search by meaning

After importing, run `vapor history embed --next-batch` as the person who owns the host. Each call checks up to eight passages against the registered-secret rules and sends eligible text to the machine's local model service. The reply distinguishes completed work, unavailable models, and deferred power. Repeat until it reports `current`. Backfill requires external power and a recognized normal power profile. A foreground query can use battery power in a normal profile.

```sh
echo '{"q":"restore damaged data","hybrid":true}' | vapor history prompts --query-stdin
```

The query uses vectors when every passage matching its filters has an embedding from the same verified model generation. The generation identifies the revision, tokenizer, inference library, input formats, dimensions and quantization. A changed source, a larger-than-supported corpus, unavailable inference, or incomplete coverage falls back to lexical results. Search waits for explicit local backfill when a model changes. The host stores the vectors in the private history index and removes them with their source.

This release stores one embedding generation per passage. Before publishing a replacement model generation, verify that the previous qualified index remains queryable throughout re-embedding and that the host switches only after the replacement has full coverage. This requires retaining both generations during the transition.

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
