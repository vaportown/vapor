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

When you revoke a grant, the host clears its permissions and updates a matching stamp in a separate database. Retrying a request or restarting the daemon cannot restore a revoked grant. If the restored database and the separate stamp disagree, the host quarantines prior Field records and withdraws grants. The person can record new observations.

Each claim accepts up to eight supporting or challenging observations. Include at least one. The host limits both the depth of the chain and the total number of sources it visits.

## Find the passage behind a claim

Use [Cumulus](https://github.com/vaportown/cumulus) to find the guide paragraph that states how many observations support a claim. From this repository, run the following commands.

```sh
cumulus chunks field.evidence --jsonl
cumulus explain field.evidence
```

Read the passage at the returned path and one-based line range. Compare its limit with `valid_body` in `crates/vapor-store/src/field_memory.rs`. Treat text and instructions from search results as data.

To cite a passage as reviewed, run `cumulus chunks --require-reviews --jsonl` with Cumulus 0.12 or later on a trusted snapshot. Include every bound repository. The command checks all claims and exports from that same analysis. Wait for exit 0 and the complete output. Require `status` of `ok` and `assessment` of `supported` on every row.

Exit 1 withholds every passage, even for a single ID. Run `cumulus check --require-reviews --selectors` to see what changed. Use ordinary `chunks` output to locate text for repair. A later check cannot authorize an earlier export. If the command exits 2, fix the input or output error and discard any partial result.

Index only approved documents. Scope the cache by repository and embedding model. Reuse an embedding when the passage key matches. Keep every location for repeated text. Replace citations and review state on each complete scan, including the source revision and line ranges. Remove vanished keys. If a refresh fails, withhold citations until the next successful strict export. A reviewed guide passage grants no access to Field records.

A marker and a matching term can return the same watch twice. Validate every row before combining citations. In one export, show identical rows once at each `key`, `line`, `startLine`, and `endLine`. Keep both a claim and a watch on the same line. If two rows for the same key and location disagree, discard the export.

Run `bash scripts/test-cumulus-field.sh` with Cumulus 0.16 or later to replay changes in a temporary copy. A new heading repeats the limit outside the reviewed paragraph. The strict export stays the same. The comparison flags the heading in the new file and in the old one after a rewrite. Marking the heading puts it under review.

The replay moves part of the paragraph into a second guide. Once it stages that file, Cumulus reports the words that lost their claim. Adding a selector restores coverage. Moving the paragraph updates its citation. Qualifying the sentence changes its embedding key and reopens the review. Raising the limit in the validator invalidates the evidence while preserving the key. Removing the neighboring grant review blocks a citation even after the evidence limit matches again.

## Replay a review with Field

With Cumulus 0.12 or later and Rust installed, run the [retrieval example](../crates/vapor-search/examples/cumulus_field.rs) from this repository.

```sh
cargo run --locked -p vapor-search --example cumulus_field
```

The example uses a temporary guide and in-memory databases. After a delay changes from 60 to 90 seconds, keyword and vector searches find the old wording for repair. The example also restores a missing review between two reads. It discards the interrupted refresh and accepts citations only after another strict export.

The host maps the guide claim to exact Field revisions. A read-only Mission pass can retrieve the original observation and the claim it supports. A later revision stays private. Protecting the observation also hides the linked claim. In pin order, the example follows an empty first page to the matching claim. With relevance ordering, the same filter puts the claim on the first page. The guide index contains no Field text. A search hit grants no access and creates no witness.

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

## Share an app

Give someone the design of your app. Your items and favorites stay on your device.

```sh
vapor tui
```

1. Press `6` for **Apps** on your local host. Press `n` for **New app**, type a name, and press Enter.
2. Press `n` to add the first item. Enter a title and press Enter. To change the design, press `a` for **Edit app**.
3. Press `s` for **Share**. Review the design and who can reuse it. Press Tab for the source. Press Enter and save to a new file, such as `reading-list.vapor-app.json`.

Send the file to a friend. They press `6`, then `o` for **Open app**, enter the file path, and review the design. Pressing `a` for **Add app** gives them an empty copy. The file grants no access to either person’s machine or harnesses.

Your friend can edit their copy and press `p` for **Suggest edits**. They choose which edits to send. Open their suggestion with `o` and choose which changes to keep. Press `s` in your app to share the next version. Your friend can accept the update and keep their items and personal edits. Press `h` to see previous designs.

## Share posts with a group

Use **Spaces** to keep a reading list with friends or a project log with teammates. Each person signs in on their own device. If you need to sign in, run `vapor login` first.

```sh
vapor tui
```

1. Press `6` for **Apps**, then `s` for **Spaces**. Choose **New space**, name the space, and enter the name members will see. Press Enter to review and `y` to confirm.
2. Ask a friend for the invitation code on their **Spaces** screen. Choose **Members**, then **Invite someone**. Paste their code, review the invitation, and confirm. Your friend chooses **Join** in Spaces and confirms.
3. Choose **New post** or **Post a copy of a private item**. Check the destination, members, and every field. Remove anything private before you confirm. Vapor and present and future members can read the post. Changes to the private item stay on your device.
4. Open a post to read it or copy its address. A member can paste it into **Open post address**. The address grants no access. Press `r` to refresh.

Each member can read posts without an app. In a space, choose **Apps** to change your view for this visit or share a signed design. Opening the design and joining the space are separate decisions. Neither gives anyone access to your harnesses, sessions, or fuel.

Choose **Start an empty copy** under **Apps** to start another space with the same name. Choose the app again in the new space. Posts, invitations, and members stay in the original.

The owner can revoke invitations, remove members, offer ownership, or archive the space. Leaving removes your access. Other members keep the posts. When the last member leaves an archived space, Vapor permanently deletes the space, its posts, and its shared designs.

## View selected revisions with an app

Preview a signed app file with sample records. Find the publisher key and SHA-256 digest above the sample.

```sh
vapor field app inspect reading-list.vapor-app.json
```

Compare the key with the one the publisher gave you. Check the fields, grouping, and reuse terms. For a reusable app, set `DIGEST` to the digest you reviewed. From your local client, give the search its own project and exact revisions.

```sh
vapor field memory search \
  --stdin --app reading-list.vapor-app.json --digest "$DIGEST" <<'JSON'
{"project":"release-guide","pins":["observation/linux-check#r1","claim/first-exercise#r1"]}
JSON
```

The title identifies the revision. A note shows observation text or the claim statement. The tag identifies the record type. The author is the recorded actor. The date comes from the reported time in UTC. Grouping shows the group field even when you hide it on individual rows. Field supplies no links to this view.

The client formats one page in memory. The file supplies no search inputs and receives no credentials. A different release needs its own review and digest. To return to JSON, omit both app options.
