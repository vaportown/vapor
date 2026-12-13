# Record evidence for a claim in Field

You ran the first command in a synthesizer guide on Linux and heard the Lantern preset. Another editor wants to tell readers that all the exercises work. Record the part you tried as an **observation**. A **claim** states what you think that observation establishes and cites the exact revision you read.

To try this distinction without saving anything to your project, run the [store test](../crates/vapor-store/src/field_memory/tests.rs) from the repository root. It creates an observation and a claim in memory, searches both, and checks what happens when the source becomes unavailable.

```sh
cargo test -p vapor-store explicit_pins_match_only_current_authorized_text_and_typed_backlinks
```

## Record what you tried

The CLI examples below write to the private SQLite store on the default local host. Run them from the person’s shell on a test installation. In a project, use your own observations, project name, and unused IDs. A Mission pass needs [its own grant](#admit-one-mission-pass).

```sh
vapor field memory write --stdin <<'JSON'
{
  "project": "release-guide",
  "scope": "guide-review",
  "operation_id": "play-lantern",
  "reference": "observation/linux-check",
  "expected_revision": 0,
  "body": {
    "kind": "observation",
    "text": "On Linux, the first command in the guide played the Lantern preset.",
    "source": {"kind": "firsthand"}
  }
}
JSON
```

Find `observation/linux-check#r1` in `receipt.reference`. Keep the sequence and host timestamp with it. A receipt confirms that the host saved the observation. Anyone endorsing it can record a claim in their own name.

## Say what the evidence supports

The second write uses a new operation ID and its own reference. The evidence points to the first revision, so a correction to the observation cannot silently change what the claim cites.

```sh
vapor field memory write --stdin <<'JSON'
{
  "project": "release-guide",
  "scope": "guide-review",
  "operation_id": "review-lantern",
  "reference": "claim/first-exercise",
  "expected_revision": 0,
  "body": {
    "kind": "claim",
    "proposition": "guide-first-command",
    "statement": "The first command played Lantern on the Linux host used for this review.",
    "evidence": [
      {"observation": "observation/linux-check#r1", "relation": "supports"}
    ]
  }
}
JSON
```

An editor who saw a different result can make a separate claim under their own reference with the same `proposition`. Use `challenges` for evidence that contradicts the statement. The authenticated writer controls revisions to their own assertions. Field records the writer and the producing pass.

| What happened | What to send |
| --- | --- |
| The reply went missing | Retry the original operation ID and body. A changed request under that ID conflicts. |
| You left out the sound pack version | Keep the observation reference, set `expected_revision` to the current revision number, and use a fresh operation ID. Include the corrected observation in full. |
| You ran a different command | Use the same correction procedure with a withdrawal body such as `{"kind":"withdraw","reason":"The shell ran a local alias."}`. The withdrawal gets its own revision. |

An observation may cite a saved Field quote with `{"kind":"quote","request_id":"<saved-quote-id>"}` or another observation with `{"kind":"observation","reference":"observation/linux-check#r1"}`. Summaries and repeated selections from the same revision and UTF-8 range share a witness. One pass contributes one unaided firsthand witness per project. Repeated firsthand reports from the same local person also count as one.

## Read an assertion as of a particular revision

```sh
vapor field memory read --stdin <<'JSON'
{"project":"release-guide","reference":"observation/linux-check#r1"}
JSON
```

Omit `#r1` to ask for the latest matching revision. Two optional filters answer different questions.

- `known_through` limits a read to what the host had recorded by a given sequence.
- `effective_at` asks what applied by a particular Unix timestamp. A record needs a known effective time at or before that timestamp. The example leaves the date unknown.

A historical read uses the permissions and text protections in force when you read it. Forgetting or protecting an underlying quote can make a historical claim unavailable.

## Admit one Mission pass

The local person grants one active pass access with `vapor field memory grant --stdin`. A grant names a project and scope and lists the exact readable revisions and saved quote IDs. Use the pass’s own `run_id`, set its expiry and retention deadlines in Unix seconds, and grant only the rights that pass needs. Only the person can manage the grant.

A grant allows 0–32 new writes. Set `max_writes` to zero for read-only access. Use `allow_firsthand` and `allow_claims` to control which assertions the pass can make. The retention deadline must cover the grant period. Content written by the pass becomes unreadable at retention expiry. Later access removes expired payloads in batches. The host keeps local revision and replay records.

Disclosure controls what the host can print into the session. To show this claim, include its observation too. For a chain of sources, include every revision and original quote it reaches. The purpose must match the read exactly and the disclosure cannot outlast the grant.

Here is a read-only [grant](../crates/vapor-proto/src/field_memory.rs) for the pair above. Replace the pass ID and example dates before sending it. Both expiry fields and `retain_until` are absolute deadlines.

```json
{
  "project":"release-guide",
  "scope":"guide-review",
  "run_id":"replace-with-active-run-id",
  "readable":["claim/first-exercise#r1","observation/linux-check#r1"],
  "quotes":[],
  "allow_firsthand":false,
  "allow_claims":false,
  "max_writes":0,
  "expires_at":1900000000,
  "retain_until":1900000000,
  "disclosure":{
    "purpose":"Review the first command",
    "records":["claim/first-exercise#r1","observation/linux-check#r1"],
    "quotes":[],
    "expires_at":1900000000
  }
}
```

The pass supplies `"purpose":"Review the first command"` in its read or search. Both the launch and the Field grant must cover the operation. To revoke access, send `project` and `run_id` to `vapor field memory revoke --stdin`. Completing the pass, changing its admission, or retiring the Mission also withdraws the grant.

The host keeps a separate record of revocations. Retrying a request or restarting the daemon cannot restore a revoked grant. Restoring a primary database without the matching independent record quarantines prior Field history until the person supplies fresh material.

Each claim accepts up to eight supporting or challenging observations. Include at least one. The host limits both the depth of the chain and the total number of sources it visits.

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

Which statements cite the Linux observation in support? Supply the exact revisions you want to inspect. This search considers the observation and the claim, in that order.

```sh
vapor field memory search --stdin <<'JSON'
{
  "project": "release-guide",
  "pins": ["observation/linux-check#r1","claim/first-exercise#r1"],
  "text": "Linux",
  "links_to": {"observation":"observation/linux-check#r1","relation":"supports"},
  "purpose": "Review the first command"
}
JSON
```

Expect one row for `claim/first-exercise#r1`. Both records mention Linux. Only the claim has a direct supporting link to that observation. Change `supports` to `challenges` and the example returns no rows. Omit `relation` to include both kinds of link.

`text` matches a literal substring, ignoring case, in an observation, a claim’s proposition or statement, or a withdrawal reason. Both filters are optional. The time filters for a [historical read](#read-an-assertion-as-of-a-particular-revision) work here too.

You can give the host up to 16 pins. In pin order, the host examines two positions per page, including pins that have no visible match. If you receive `next_offset`, set `offset` to that value and repeat the request even if this page was empty. Add `--markdown` after `--stdin` to print the source text with exact references. The lookup stays on the host and creates no separate search index.

Add `"order": "relevance"` and a nonempty `text` to rank matching evidence across the supplied pins. A whole-field literal match comes first, followed by the number of nonoverlapping matches in the record’s visible text. Matching ignores letter case. Equal-strength records keep their original pin order. For a claim, the host examines its proposition and statement. The default order remains `pins`.

Ranked pages return up to two records. Each request checks at most sixteen exact pins and their current source grants, lineage, protected text, and expiry. Only those admitted records can affect the order. Continue using the supplied offset with the same query. Each page is a fresh read, so withdrawals between requests can move a record into an earlier page. Restart at offset zero for an updated first page. The continuation depends only on the number of supplied pins and can lead to an empty page.

For a sample of many lookups, see [how to grade retrievals](field-retrieval-grades.md).
