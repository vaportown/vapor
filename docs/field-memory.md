# Record an observation or claim in Field

Use `vapor field memory write --stdin` to record what a person or a Mission pass observed. A claim cites exact observation revisions and states whether each supports or challenges it. Field attributes each entry to the authenticated writer and records the producing pass. A person can disagree with an agent by making a claim under their own name for the same proposition. Each writer controls revisions to their own assertions.

The host manages Field memory in its private local SQLite store. The CLI reads JSON from standard input. From the local person's shell, for example:

```sh
vapor field memory write --stdin <<'JSON'
{
  "project": "release-guide",
  "scope": "guide-review",
  "operation_id": "checked-linux-release-1",
  "reference": "observation/linux-check",
  "expected_revision": 0,
  "reported_at": null,
  "effective_at": null,
  "body": {
    "kind": "observation",
    "text": "The first guide command completed on Linux.",
    "source": { "kind": "firsthand" }
  }
}
JSON
```

A saved receipt includes an immutable reference such as `observation/linux-check#r1`, a recording sequence and the host timestamp. Retry a lost reply with the same operation ID and body. A changed intent conflicts. To correct an assertion, supply its current revision and a fresh operation ID. To withdraw it, send a body such as `{"kind":"withdraw","reason":"This check only covered Linux."}`. A withdrawal records a new revision.

For a claim, set the stable reference to `claim/<id>` and use a body like this:

```json
{
  "kind": "claim",
  "proposition": "guide-first-command",
  "statement": "The first command worked on the Linux host we checked.",
  "evidence": [
    { "observation": "observation/linux-check#r1", "relation": "supports" }
  ]
}
```

An observation can cite a saved Field quote with `{"kind":"quote","request_id":"<saved-quote-id>"}` or an earlier observation with `{"kind":"observation","reference":"observation/linux-check#r1"}`. A pass can contribute one unaided firsthand witness per project. Multiple firsthand reports by the local person likewise count as one unaided witness. Summaries and repeated selections of the same source revision and UTF-8 range share an original witness. A historical claim becomes unavailable if an underlying quote is forgotten or protected. A receipt attests to the recorded write. A person's endorsement requires its own attributed assertion.

## Read an assertion as of a particular revision

```sh
vapor field memory read --stdin <<'JSON'
{"project":"release-guide","reference":"observation/linux-check#r1","known_through":null,"effective_at":null,"purpose":null}
JSON
```

Omit the `#r1` suffix to ask for the latest matching revision. `known_through` is a host recording sequence. `effective_at` limits the read to records with a known effective time at or before the supplied Unix timestamp. A missing effective date stays unknown. The host checks current grants, retained sources and protected text before returning any revision, including an older one.

## Admit one Mission pass

From the local person's shell, supply the real active pass ID to `vapor field memory grant --stdin`. The grant names one project and scope, lists exact readable revisions and quote IDs, specifies permission for firsthand observations and claims, and sets a maximum of 0–32 new writes. Set zero for a read-only pass. Set `expires_at` and `retain_until` to absolute Unix timestamps, with retention extending at least to the grant deadline. Agent-created content becomes unreadable at retention expiry. Access opportunistically clears expired payloads in bounded batches. Revision fences and replay identifiers remain local.

`disclosure` is optional. To print memory into a pass, the person supplies an exact purpose, expiry and lists of records and quotes, including every source revision and original occurrence reached through the claim. For the example above, with an admitted readable `observation/linux-check#r1`, the disclosure can take this form:

```json
{
  "purpose": "Check the Linux guide on this host",
  "records": ["observation/linux-check#r1"],
  "quotes": [],
  "expires_at": 1900000000
}
```

The pass uses the same CLI and supplies the exact purpose in its read. A wrapped pass receives only the operations covered by its current launch and Field grants. The person can revoke the Field grant with `vapor field memory revoke --stdin` and an object containing `project` and `run_id`. Completing a pass, changing its admission or retiring its Mission withdraws the grant and advances the host witness. Once revoked, the grant stays revoked across retries and restarts. Restoring a primary database without the matching independent host witness quarantines its prior Field history until the person supplies fresh material.

Each claim accepts up to eight supporting or challenging observations. Source traversal is bounded by depth and total visits. Full-text retrieval, sampled agent grading and cross-device presentation have separate delivery criteria. [Retrieval feedback](field-retrieval-grades.md)

## Find the passage behind a claim

When a repository uses [Cumulus](https://github.com/vaportown/cumulus), an agent can retrieve the text that describes a limit before testing it. From the Vapor repository, inspect the evidence limit in this guide.

```sh
cumulus chunks field.evidence --jsonl
cumulus explain field.evidence
```

The first command returns the paragraph, document path, one-based line range, and review status. The second names the assertion and how to verify it. Open the validator in `crates/vapor-store/src/field_memory.rs` and compare the accepted observation counts with the paragraph.

For a local retrieval index, keep the repository, revision, and locations with each content key. Reuse the text embedding when the key stays the same. Refresh locations and review state on each scan. A source edit can change the claim fingerprint while the words stay the same. A review can expire without a file change.

Run `bash scripts/test-cumulus-field.sh` to replay three edits in a temporary copy. Moving the paragraph updates its citation. Qualifying the sentence changes its embedding key and reopens the review. Raising the limit in the validator invalidates the evidence while preserving the key. The neighboring grant claim stays valid throughout.

Cumulus IDs identify documentation claims. Field references identify attributed records. Reading a chunk grants no access to protected observations and creates no new witness. If you record an observation, describe what you verified and use the applicable Field grant. Keep private results in Field.

## Search reviewed evidence

Use `vapor field memory search --stdin` with up to sixteen exact revision pins. The host examines two input positions per page. When the response contains `next_offset`, repeat the same request with that offset. A page can be empty even when more input positions remain. The person reads from the current local host. Inside a Mission, the pass also needs a current disclosure grant for the purpose and each returned record's complete lineage.

```json
{
  "project": "release/guide",
  "pins": ["claim/setup#r2", "observation/linux-check#r1"],
  "text": "Linux",
  "links_to": {"observation": "observation/linux-check#r1", "relation": "supports"},
  "purpose": "Check the Linux guide on this host"
}
```

`text` matches a literal case-insensitive substring in an observation, a claim's proposition or statement, or a withdrawal reason. `links_to` selects claims with a direct edge to the exact observation. Omit `relation` to match either supporting or challenging evidence. Both filters are optional. Supply `known_through` and `effective_at` for a historical view under current source access. Result order follows the supplied pins. Add `--markdown` after `--stdin` to print a readable report with literal source text and exact references. Searches stay on the host and create no derived index.


Add `"order": "relevance"` and a nonempty `text` to rank matching evidence across the supplied pins. A whole-field literal match comes first, followed by the number of nonoverlapping matches in the record’s visible text. Matching ignores letter case. Equal-strength records keep their original pin order. For a claim, the host examines its proposition and statement. The default order remains `pins`.

Ranked pages return up to two records. Each request checks at most sixteen exact pins and their current source grants, lineage, protected text, and expiry. Only those admitted records can affect the order. Continue using the supplied offset with the same query. Each page is a fresh read, so withdrawals between requests can move a record into an earlier page. Restart at offset zero for an updated first page. The continuation depends only on the number of supplied pins and can lead to an empty page.
