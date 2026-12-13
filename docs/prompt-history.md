# Search local prompt history

The History reader finds human prompts and retained turn or chapter summaries on the computer that ran their sessions. Each result identifies its session and source exchange. Search indexes the whole admitted prompt in overlapping passages and shows an excerpt from the best match. A blank query returns the newest entries first. SQLite full-text search is the default. To also search by meaning, request `"hybrid":true` on a machine with the verified local embedding model. A direct local host advertises this request in `/v2/meta` as `history-hybrid-v1`. A result page reports whether it used vectors.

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

<!-- claim[trail.bundle] -->
Vapor ships with Trail 0.6.7. Run `vapor trail --version` to check the bundled reader.

<!-- claim[history.import] -->
Run the command on the host that owns the sessions. The importer verifies the reader's release checksum and checks that the local daemon accepts your request. It uses Python 3.9 or later with SQLite support for reading a write-ahead log (WAL) in read-only mode. On a new host, run `vapor trail sync` to index native session metadata, or run it again to discover new sessions before importing. Set the start and end of the time window in Unix seconds.

```sh
vapor history import --after "$START_SECONDS" --before "$END_SECONDS"
```

The default run compares proposed changes with prior entries and exclusions. It keeps candidate text in memory. Read the counts of eligible, suppressed, and temporarily unavailable exchanges. Add `--apply` to the same command to admit eligible prompts into this host's private index. The host checks caller identity and registered secrets. Trail verifies each source before supplying a human prompt.

<!-- watch[history.import] -->
A continued or changed source can be temporarily unavailable. Add `--refresh-changed-sources` to index changed sources once in the temporary snapshot and retry the original exchange IDs. After a rewrite or append, run `vapor trail sync` and import again to pick up new IDs.

<!-- watch[history.import] -->
Each page contains at most 64 exchanges. If the encoded JSON exceeds 5 MiB, the importer sends smaller requests in order. The host commits each request separately. If an import stops partway through, repeat it with the same time window. The host keeps completed changes and skips matching entries.

<!-- watch[history.import] -->
When Connections is on, the host also checks each prompt and project name for secrets. Each field must fit in 64 KiB as a JSON string, including quotes and escapes. A field over this limit stops the request with HTTP 503 before the host writes it. Splitting the page cannot shrink a single field.

<!-- watch[history.import] -->
If Python cannot open the temporary index in read-only mode, use a Python build with read-only SQLite WAL support. On Apple silicon, if you have Homebrew Python installed in its default location, prefix the preview command above with `PATH="/opt/homebrew/bin:$PATH"` and a space. Check the preview before applying changes.

The source-checkout helper’s `--source-counts-only` option measures the native reader's coverage when a host is awaiting an upgrade. It does not create or update a search index. The source-checkout diagnostic and the installed import command print only counts.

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

The host reads the human prompt and final reply from the verified source, scrubs them, and checks the current chapter against its original turns. A compatible Sonnet subscription needs a fresh usage observation, measured spare capacity, and an exclusive lease. Other providers await qualification.

One call produces the latest turn summary, a short chapter title, and a longer chapter summary. When a turn changes the objective, the same call also writes the preceding chapter’s final title and summary. History publishes the results together after the host rechecks the sources and the predecessor revision. Each chapter keeps one title and summary. A revision replaces the earlier pair in the local index. Forgetting the session or withdrawing a source also bars late publication. A second request using the same request ID reads the same outcome.

The effect receipt records measured Fuel, its price basis and the model's observed outcome. The observation describes what the model inferred. An interrupted call with unknown usage keeps its reservation for reconciliation. The Mission's protected source text stays out of the effect receipt. The vendor receives the scrubbed turn and permitted context under the local person's grant.

## Observe future turns

A local person can ask Vapor to identify future completed turns for summarization on one host. The host records an intent containing the canonical exchange ID, source revision and event sequence. This release keeps unattended dispatch awaiting qualification. Observing a turn reserves zero Fuel.

Send `POST /v1/history/summary-grants` over the authenticated local connection. Supply `grant_id` as an idempotency key, the selected `host_id`, `record_id` and `wrapper_id`, `vendor` set to `claude`, and `retention` set to `local_summaries`. Supply an absolute `expires_at` within seven days and explicit `per_turn_microfuel`, `total_microfuel` and `turn_limit` bounds. A grant covers up to 32 eligible future turns. The effective count fits within the total allowance at the maximum cost per turn. Each worker pass checks up to eight candidate turns and persists its progress. Historical or unfinished work uses none of the allowance. The host must already be able to identify the native session. The host records the current finished-turn position and its approval time. A turn whose native start time is at or before the approval second stays outside the grant even if Trail indexes it later.

A verified local session update wakes an existing Mission worker. Duplicate reports converge on one unspent intent for each eligible turn. The worker independently reads completed-turn metadata from the pinned Trail executable. Temporarily unavailable source metadata gets three attempts for that event, then waits for another update. Read the observed count and last processed event sequence with `GET /v1/history/summary-grants/{id}`. Use `DELETE` on that path to withdraw consent and its intents. Forgetting the session or suppressing an exchange withdraws the session grant as well.

Unattended vendor dispatch still requires separate live provider qualification, a labeled short-lived Rex pane with recovery, and validation of per-subscription routing and spend. The current one-turn Mission uses a person-authorized Sonnet helper. Native app controls for standing consent and other Light model families remain to be integrated.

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

For a completion bell, first check for `history-turn-completion-v1` in the local host's feature list.
Send `completion_only: true` with all three identifiers. A ready reply includes the bound Trail session and `latest_completed`.
That value is either null or an exchange ID with its original Unix finish time in milliseconds (`ended_at_ms`).
An unavailable or withheld source returns `state: "unavailable"`. Clients can keep prompts, titles, and summaries out of their notifications.


Each chapter carries its first and last turn, the summary through its last turn, and a title when available. The latest chapter supplies the automatic session title. The collapsed view also includes the latest summarized turn. Set `expand` to a chapter’s `first_turn` to include each turn’s short summary and canonical exchange ID. If the latest turn is inside the expanded chapter it appears once, inside `turns`. `pending_from` identifies the first turn awaiting a verified digest.

The `source` field identifies what the host could read. `supplied_digests` presents retained turn and chapter summaries. `indexed_activity` presents completed activity using fixed labels and counts. The host resolves the current wrapper to its native conversation. A Mission with several source segments must agree on the conversation across those segments. A changed host or wrapper returns `scope_changed`. An older session without a verified native conversation returns `source_unavailable`.

Forgetting the session prevents both reading modes. Withdrawing a turn retracts its summary and all chapter updates that depend on it. The host can display an eligible earlier prefix once it verifies that prefix with Trail. Trail 0.6.1 and later verify a multi-turn text prefix in one reading of its native file. Trail 0.6.0 can verify one turn. These responses are local, person-authenticated, and carry `Cache-Control: no-store`.

## Read summaries for visible sessions

On a host that advertises `history-session-summaries-v1`, the person’s local client can request up to 32 visible sessions together. Build a [session summary query](../crates/vapor-proto/src/chapters.rs) with the host ID, each record ID, and its current wrapper session ID. Use `null` for a session without a wrapper.

```sh
vapor history session-summaries --query-stdin < visible-sessions.json
```

The reply echoes `host_id`. Match each entry in `sessions` by both the record ID and the wrapper session ID. Display its `chapter.title` and `chapter.summary` above `latest_turn.summary`. The host omits rows it cannot verify. Drop cached summaries for missing rows, a changed selection, or a failed request.

During an authorized call, `pending_turn` can carry the scrubbed `request` and final `response`, each limited to 2,048 characters. Show that text while the helper works. A `pending_from` value alone can mean a turn is awaiting authorization. Animate progress only while the host supplies `pending_turn`.
