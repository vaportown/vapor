# Find a prompt in local history

You remember asking for a change to the release notes, but you’ve forgotten which session made it. Search the computer that ran the session. History finds imported human prompts and retained summaries. A match points back to the session and the source exchange.

```sh
printf '%s\n' '{"q":"release notes","limit":25}' | vapor history prompts --query-stdin
```

Use a person’s terminal outside a wrapped session, connected to the default local host. History refuses a scoped client or a custom `VAPOR_DAEMON_URL`, including a custom local socket. If a search returns nothing, try a blank query and check whether you’ve [imported the time period](#import-native-prompts).

For a walkthrough without personal data, [read a synthetic turn](#inspect-a-completed-turn-without-sending-it-to-a-model). Search, local embeddings, and authorizing an outside model to write a summary are separate operations.

## Read a page

```sh
printf '%s\n' '{"q":"","limit":5}' | vapor history prompts --query-stdin
```

A blank query lists the newest entries first. A text query searches overlapping passages from the whole admitted prompt. A match deep in a long prompt can supply the excerpt. You get one result for that source.

| Field | How to use it |
| --- | --- |
| `items` | Check `kind` to distinguish a prompt, turn summary, or chapter summary. Use `session_id` and `id` to identify the source. Each row includes `started_at_secs`, `excerpt`, and a `project` that can be null. |
| `projects` | Choose a project name to send as `project` in a narrower search. |
| `next_cursor` | If present, send it as `cursor` with the same query and filters. If the host, index revision, search mode, or page size changes, start from page one. |
| `used_vectors` | Check this flag to see whether the host used semantic matches. |

`limit` defaults to 25 and ranges from 1 to 50. A query can contain up to 512 bytes of text in `q`. The optional `after` and `before` filters take Unix seconds. A prompt at exactly `after` is included. A prompt at exactly `before` belongs to the next window.

## Search by meaning

The default search uses SQLite full-text search. To ask for related wording, such as finding “recover a corrupt file” when you search for “restore damaged data”, check for `history-hybrid-v1` in the local host’s `GET /v2/meta` response.

After importing, run one batch on the local machine.

```sh
vapor history embed --next-batch
```

Each batch checks up to eight passages against the registered-secret rules and passes eligible text to the local model service. Read the reply. Repeat completed batches until the host reports `current`. A missing model needs attention. If the host defers work for power, connect external power and use a recognized normal power profile. Foreground search can run on battery in a normal profile.

```sh
printf '%s\n' '{"q":"restore damaged data","hybrid":true}' |
  vapor history prompts --query-stdin
```

If `used_vectors` is false, you have lexical results. Semantic search needs a vector for every matching passage from the same verified model generation. Partial coverage, a changed source, an oversized set of passages, or unavailable inference can cause a fallback.

The generation identifies the model revision, tokenizer, inference library, input formats, dimensions, and quantization. A passage has room for one generation. After a model change, run the local batches again. Search can fall back during that transition. Keeping the previous generation searchable throughout an upgrade would require retaining both until the replacement covers every passage. The host stores vectors in the private history index and removes them with the source.

## Import native prompts

<!-- claim[trail.bundle] -->
Vapor ships with Trail 0.6.17. Run `vapor trail --version` to check the bundled reader.

<!-- watch[trail.bundle] -->
If you share an index, upgrade every reader before the first sync. [Trail 0.6.16](https://github.com/vaportown/vapor-trail/releases/tag/v0.6.16) reads older sources again and marks them with parser revision 6. Trail 0.6.15 and the reader bundled with Vapor 0.7.76 refuse to sync or rebuild those sources afterward. Usage totals can fall when a reply matches the mail filter.

<!-- claim[history.import] -->
Run the command on the host that owns the sessions. The importer verifies the reader's release checksum and checks that the local daemon accepts your request. It uses Python 3.9 or later with SQLite support for reading a write-ahead log (WAL) in read-only mode. On a new host, run `vapor trail sync` to index native session metadata, or run it again to discover new sessions before importing. Set the start and end of the time window in Unix seconds.

```sh
vapor history import --after "$START_SECONDS" --before "$END_SECONDS"
```

The default run compares proposed changes with entries in the index and your exclusions. It keeps candidate text in memory. Read the counts of eligible, suppressed, and temporarily unavailable exchanges. Add `--apply` to the same command to admit eligible prompts into this host's private index. The host checks caller identity and registered secrets. Trail verifies each source before supplying a human prompt.

<!-- watch[history.import] -->
A continued or changed source can be temporarily unavailable. Add `--refresh-changed-sources` to index changed sources once in the temporary snapshot and retry the original exchange IDs. After a rewrite or append, run `vapor trail sync` and import again to pick up new IDs.

<!-- watch[history.import] -->
Each page contains at most 64 exchanges. If the encoded JSON exceeds 5 MiB, the importer sends smaller requests in order. The host commits each request separately. If an import stops partway through, repeat it with the same time window. The host keeps completed changes and skips matching entries.

<!-- watch[history.import] -->
When Connections is on, the host also checks each prompt and project name for secrets. Each field must fit in 64 KiB as a JSON string, including quotes and escapes. A field over this limit stops the request with HTTP 503 before the host writes it. Splitting the page cannot shrink a single field.

<!-- watch[history.import] -->
If Python cannot open the temporary index in read-only mode, use a Python build with read-only SQLite WAL support. On Apple silicon, if you have Homebrew Python installed in its default location, prefix the preview command above with `PATH="/opt/homebrew/bin:$PATH"` and a space. Check the preview before applying changes.

The source-checkout helper’s `--source-counts-only` option measures the native reader's coverage when a host is awaiting an upgrade. It does not create or update a search index. The source-checkout diagnostic and the installed import command print only counts.

The index lives in the owner's Vapor data directory under `prompt-history/search.db`. Keep it covered by the same private host backup policy as other local application data. If the importer cannot identify a database, it leaves the file untouched.

## Inspect a completed turn without sending it to a model

Try the [two-turn trace](https://vapor.town/blog/agent-tracing-tools) with `curl`, `jq`, and the Trail reader bundled with Vapor. This example downloads synthetic input and uses a temporary index. It asks Trail for metadata only and makes no model call.

```sh
(
  set -eu
  demo=$(mktemp -d)
  sample="$demo/search-retry.jsonl"
  index="$demo/trail.sqlite3"
  curl -fsSL https://vapor.town/examples/search-retry.jsonl -o "$sample"
  vapor trail --db "$index" sync --claude "$sample" > "$demo/sync.json"
  vapor trail --db "$index" list --limit 1 |
    jq -e --arg source "$sample" '.exchanges[0] |
      {session_id, exchange_id: .id, metadata_only: true, source: $source}' |
    vapor trail --db "$index" summary-input |
    jq -e '{action, status, turn, revision_length: (.source_revision | length)}'
)
```

```json
{"action":"ready","status":"Completed","turn":2,"revision_length":64}
```

In the sample, the second turn retried a search. The metadata tells you which revision to review. To inspect your own turn, choose the native session and the first exchange in that turn. Send `session_id`, `exchange_id`, and `metadata_only: true` to `vapor trail summary-input`. A `ready` response includes `source_revision` without the prompt or reply. The sample also passes `source` because the trace lives outside the usual folders.

## Summarize a completed turn

**An authorized summary can send text to Claude.** The local host reads and scrubs the human prompt and final reply. The selected helper receives that turn and permitted chapter context. Review the source, vendor, and allowance before authorizing the work.

On a [host with the actor enabled](mission-actor.md#inspect-the-host), a person can submit a local `POST /v2/missions/{mission}/commands`. The CLI equivalent is `vapor mission command "$mission" --json-stdin`. The template below permits Claude and reserves up to one fuel. Replace the three placeholders with the identifiers from a single verified turn. Use a new request ID for a new authorization.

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

The [host](../crates/vapord/src/mission_digest.rs) checks the current chapter against the original turns. It needs an eligible Sonnet model, a fresh usage observation, measured spare capacity, and an exclusive lease. A changed revision needs fresh authorization.

One model call produces a short turn summary, a chapter title, and a longer chapter summary. A change of objective can also finalize the preceding chapter’s title and summary. The host verifies the sources and preceding revision again, then publishes the changes together. Each chapter keeps one title and summary. A forgotten session or withdrawn source blocks late publication.

To recover a lost reply, [read the receipt](mission-actor.md#read-a-request-on-its-host). It records the model’s assessment, measured fuel, and price basis when available. It omits protected source text. An interruption with unknown usage leaves the reservation open for reconciliation. For a way to test the quality of these summaries, see [Evaluate turn and chapter decisions](turn-digest-evaluation.md).

## Automatically summarize new conversations

On a host that advertises `history-auto-summaries-v1`, the person can opt in locally. This works with the default Mission settings. Check your allowance first.

```sh
vapor history auto-summaries status
vapor history auto-summaries on --source claude --daily-fuel 20 --turn-fuel 2
```

**The example sends selected text to Claude Sonnet.** The example covers local Claude conversations that start after you enable it. Choose `--source all` to also send selected text from Codex and Antigravity to Claude. The host checks the beginning of the conversation, even if the first turn appears in the index much later. Saving the same settings again keeps pending summaries. Changing the settings or turning summaries off and back on starts a new eligibility period.

If you see only reply excerpts, run `vapor history auto-summaries check` inside that Vapor session on its host. If `last_check` says `earlier_conversation`, the first turn started before or in the same second as your permission. Vapor compares whole seconds to protect earlier messages. Wait at least one second after saving, then start a new conversation. Later replies in the earlier conversation remain outside automatic summaries.

After a completed turn, the host sends the scrubbed request and reply, attachment labels, turn number and up to two chapter summaries. It keeps media bytes local. Long turns include the beginning and end with a gap marker. A qualified helper with enough subscription capacity can update the turn and chapter summaries in one call.

If the helper says to continue a chapter and also closes it, automatic summaries keep the checked turn summary and leave the existing chapter text alone. This requires the rest of the reply to pass validation, including any quoted question. When a helper is unavailable, the reader can still show the previous chapter and a permitted reply excerpt. If a reserved automatic call loses its reply or returns unusable text, the host can retain a short, labeled excerpt after verifying the source again. Later turns can continue without paying to repeat the failed call.

When a turn fails or you interrupt it, the host can show a local status in its place. It can also show a size warning when the prompt and reply exceed 64 KiB together or the turn contains more than 32 attachments. Both cases require a verified turn of at most 32 segments. This step uses no fuel. Trail verifies the turn’s position and source revision without returning the partial reply or its attachments. The next completed turn can then receive a summary. A missing, changed or withdrawn source still blocks publication.

The example reserves two fuel per call and allows 20 fuel per UTC day. Status reports millionths of a fuel, including reservations with no receipt yet. The host releases any unused part of a reservation when it receives measured usage. Enabling summaries again preserves today's spending. A lost response leaves its reservation in place and blocks another call for that input.

Use `vapor history auto-summaries off` to stop processing. A call already sent can still consume fuel. A late answer cannot publish after you turn summaries off. Existing summaries stay available until you [forget the session](#forget-a-session).

### Decide who can summarize when Sonnet is busy

**Update the host before enabling backups.** Hosts running 0.7.82 or 0.7.83 could still send a turn if you removed a backup while it was starting. Run `vapor daemon status` to check the running version.

OpenCode sessions are outside the source list. A Mission conversation can qualify when its source segments agree on one eligible session. The same setting can retain a short Mission checkpoint preview locally without making another model call.

The conversation source and the helper are separate choices. `--source all` alone gives no other helper access. Run `vapor history auto-summaries status` on the host you want to change. Check `host_id`, `revision`, `fallbacks` and `supported_fallbacks`. If the last field is missing, update the host first.

**Only enable a helper you trust with the same selected text.** The next example allows Codex, Antigravity and the local model used by OpenCode, in that order. Replace the two quoted values with the host ID and revision you just checked. Run this yourself outside an agent session.

```sh
vapor history auto-summaries on --source all --daily-fuel 20 --turn-fuel 2 \
  --model sonnet --effort low --if-host 'HOST_ID' --if-revision 'REVISION' \
  --fallbacks codex,agy,opencode
```

Remove names to allow fewer helpers. Keep the listed order. A backup requires all conversation sources and Sonnet at low effort. A pinned model stays on that model. If another device changed the settings, check status again before deciding whether to save. A different selection covers new conversations only.

- Codex and Antigravity require a verified personal subscription and available quota. Vapor skips Codex when the CLI reports a pay-as-you-go balance. It disables extra credits for each Antigravity call and skips the helper if the CLI cannot confirm the personal plan. A quota bar alone is insufficient.
- Vapor checks a fuel estimate before sending and records measured use afterward. The estimate can be low. A turn above its reservation pauses automatic calls until midnight UTC.
- If a Codex or Antigravity estimate exceeds the turn limit, Vapor can price a shorter excerpt locally before sending anything. It keeps both chapters and up to 2 KiB of the turn, preserving the start and end of long messages and marking gaps. Each attachment keeps a caption, shortened if needed. Your local preview stays intact. If the price is unknown or still too high, Vapor skips that helper.
- If the available subscriptions all quote more than your turn limit and the next turn has ended, Vapor can show a fuel-limit notice on the expensive turn and move on. That notice contains no reply text. It uses no fuel, leaves your last chapter intact and never counts as a generated summary. You can still open the original reply. A missing price, a busy login or a lone expensive turn stays eligible for another check.
- `opencode` uses eligible small Ollama weights installed on this host through the same checks as OpenCode. Vapor checks up to four installed models for one that can fit the full excerpt. If none fits, it can send the shorter excerpt with both chapters. If neither fits, Vapor sends no conversation text to Ollama. Vapor checks your permission again after verifying the selected model. If you remove the local backup or turn summaries off during that check, Vapor drops the request without reserving fuel or sending the turn. An already authorized call can still finish. It uses no agent tools, launches no OpenCode session and spends no OpenRouter credit. Verified local work costs zero fuel.
- Vapor checks your permission again when the subscription client is ready. If you turn summaries off or remove that helper during startup, the pending turn stays on the host. Turning it back on does not revive the old permission. If startup fails before authorization, Vapor reserves no fuel.
- If a helper is unavailable, Vapor can check the next approved one. Once Vapor authorizes a call, that call can finish. If delivery is uncertain, the reservation stays in place and Vapor will not send the turn to another helper.

To remove the backups, read the latest revision and repeat the command with `--fallbacks none`. To stop all automatic summaries, run `vapor history auto-summaries off`.

## Observe future turns

A local person can ask a host to record which future turns qualify for a summary. Observation saves the exchange ID, source revision, and event sequence. It reserves zero fuel. The worker records an intent and stops before unattended vendor dispatch.

Send a grant to `POST /v1/history/summary-grants` over the authenticated local connection. The host must be able to identify the native session. It records the approval time and the current completed-turn position. A turn that started at or before the approval second stays outside the grant, even if Trail discovers it later.

| Fields | Choice |
| --- | --- |
| `grant_id` | Keep one idempotency key across retries. |
| `host_id`, `record_id`, `wrapper_id` | Use the selected host, Vapor record, and current wrapper. |
| `vendor`, `retention` | Use `claude` and `local_summaries`. |
| `expires_at` | An absolute Unix time in the next seven days. |
| `per_turn_microfuel`, `total_microfuel`, `turn_limit` | Set a positive per-turn maximum, an overall allowance up to 100,000,000 microfuel, and a limit of 1 to 32 turns. |

With an allowance of 2,500,000 microfuel, a maximum of 1,000,000 per turn, and a turn limit of five, [the grant covers two turns](../crates/vapor-store/src/mission_effects/summary_policy.rs). A third could exceed the allowance. Historical and unfinished turns consume none of it.

Each verified local session update wakes a worker. Each pass checks up to eight candidate turns and saves its position. Duplicate updates lead to one unspent intent per eligible turn. If the pinned Trail reader cannot supply metadata, the worker tries up to three times for that event and waits for another update.

Use `GET /v1/history/summary-grants/{id}` for the observed count and last processed event sequence. Send `DELETE` to the same path to withdraw permission and remove the intents. Forgetting the session or suppressing an exchange also withdraws the session grant.

Observation grants stay separate from [automatic summaries](#automatically-summarize-new-conversations). Creating an observation grant never authorizes a model call.

## Forget a session

`vapor history forget` removes a session’s prompts and derived summaries from this host’s search index and records an exclusion in the same transaction. Subsequent imports respect the exclusion. There is no command to reverse it. If that is what you intend, supply the Trail session ID.

```sh
vapor history forget "$TRAIL_SESSION_ID"
```

A verified exclusion for an individual exchange removes that prompt and dependent summaries. Replaying an earlier import cannot restore them. A temporarily disconnected source leaves previously admitted entries in place. The provider controls how long it keeps its original transcript.

## Read a session’s chapters

A search result has a Trail session ID. A chapter request identifies a **Vapor record** on a host and the wrapper you selected. Use the [chapter query fields](../crates/vapor-proto/src/chapters.rs) for that record. Replace the example IDs with the three values from the same selection.

```sh
printf '%s\n' '{"host_id":"desk","task_id":"record-1","session_id":"wrapper-1"}' |
  vapor history chapters --query-stdin
```

Clients can discover each feature through `GET /v2/meta` on the local host.

| Feature | How to read the result |
| --- | --- |
| `history-chapters-v1` | Each chapter has its first and last turn, a summary through the last turn, and a title if available. The chapter describes the current objective. The session keeps its name across chapters. |
| `history-session-timeline-v1` | Include [earlier conversations](#read-across-a-switch) registered by the same local wrapper. |
| `history-turn-original-v1` | Read a complete scrubbed reply and its attachment references. Request each captured attachment separately. |
| `history-turn-completion-v1` | Add `"completion_only":true` with a current wrapper and omit `expand`. A ready result has the bound Trail session. `latest_completed` is null or names an exchange with its original finish time in Unix milliseconds, `ended_at_ms`. A bell can use that timestamp without reading the text. |
| `history-session-summaries-v1` | Ask for the [visible rows](#read-summaries-for-visible-sessions) in one request. |

For a collapsed chapter, the reply also includes the latest summarized turn. Set `expand` to the chapter’s `first_turn` to read the individual short summaries and canonical exchange IDs. An expanded chapter contains the latest turn only once, under `turns`. `pending_from` marks the first turn awaiting a verified summary.

To read an original reply, supply the same three IDs, the returned `trail_session_id`, and the selected turn’s `turn` and `exchange_id`. Send these six fields together on standard input.

```sh
vapor history turn --query-stdin < selected-turn.json
```

A ready result contains `response`, `source_revision`, and an ordered `attachments` list. A reply can contain only media. Add the returned revision as `expected_revision` and one attachment’s `id` as `attachment_id` to the six fields above.

```sh
vapor history attachment --query-stdin < selected-attachment.json
```

The local host checks your access and the original turn on each request. It returns the attachment’s `media_type` and up to 12 MiB of captured bytes encoded in `base64`. Treat the content as untrusted. Keep it out of logs. Discard the result when the selection changes or the source becomes unavailable.

The host needs to match the wrapper to its native conversation. For a Mission with several source segments, those segments must agree. Read the source or reason before choosing what to display.

| Value | What it means |
| --- | --- |
| `supplied_digests` | The host can show retained turn and chapter summaries. |
| `indexed_activity` | The host can show completed activity with fixed labels and counts. |
| `scope_changed` | The host or observed wrapper changed. Refresh the selection. |
| `source_unavailable` | The host could not verify the native conversation. Withhold the old result. |

An unavailable completion check returns `state: "unavailable"`. A forgotten session is unavailable in both reading modes. Withdrawing a turn retracts its summary and dependent chapter updates. The host can show an earlier prefix after Trail verifies it. Trail 0.6.1 and later can verify several turns from the same native file in one read. Trail 0.6.0 can verify one. The host serves chapters locally to the person with `Cache-Control: no-store`.

### Read across a switch

<!-- claim[history.timeline] -->
In Sessions, open the actions menu with the period key and choose **Read chapters**. Press Left to read earlier chapters and Right to return. The provider above an earlier chapter identifies the conversation that supplied its turns. Enter expands that chapter. Originals and attachments are available only for the active conversation.

<!-- claim[history.timeline] -->
For a client, add `timeline` to the chapter request. Set it to the current `trail_session_id` from the selected record. The reply keeps the active chapters at the top level. Its `earlier` array lists up to four verified local conversations, oldest first, with up to 128 chapters and 256 KiB across the array. Returning to a conversation puts it in the active position once.

<!-- claim[history.timeline] -->
Each conversation numbers its turns from one. To expand an earlier chapter, send its own `trail_session_id` as `earlier` and its `first_turn` as `expand`. Keep the current `timeline` value. The [example requests and replies](../crates/vapor-proto/fixtures/session-timeline-v1.json) include the result of losing access. Discard that page when its source becomes unavailable.

## Read summaries for visible sessions

Select 1 to 32 distinct records from one host. Use the observed wrapper ID, or `null` for a record without one. For example, this [summary query](../crates/vapor-proto/src/chapters.rs) selects two records.

```sh
vapor history session-summaries --query-stdin <<'JSON'
{"host_id":"desk","tasks":[
  {"task_id":"record-1","session_id":"wrapper-1"},
  {"task_id":"record-2","session_id":null}
]}
JSON
```

Match the returned `host_id`, then match both record and wrapper IDs in `sessions`. Display `chapter.title` and `chapter.summary` above `latest_turn.summary`. Drop cached text for any omitted row, changed selection, or failed request.

During an authorized call, `pending_turn` can include the scrubbed `request` and final `response`, each limited to 2,048 characters. Show that preview and animate progress only while `pending_turn` is present. A row with `pending_from` alone could be waiting for permission.
