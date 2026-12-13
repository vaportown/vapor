# Review a Field passage before sending it to a session

A musician chose the Lantern preset in Forum. You saved that sentence in Field. If a session revising the guide needs the decision, you can preview the exact line the wrapper would type and choose whether to send it.

## Find the saved passage

Use a local terminal outside a Vapor session. Substitute the host ID, project, and a few words from your saved quote.

```sh
printf '%s\n' '{"host_id":"example-host","project":"demo","q":"Lantern"}' |
  vapor field quotes search --stdin
```

Read `items` and find the passage in `text`. The IDs in the next step do different jobs.

| Field to supply | Where it comes from |
| --- | --- |
| `source.quote_id` | The saved item’s `selection.request_id` |
| `source.revision` | Its `selection.source_revision` |
| `recipient.session_id` | The destination session on this host. Its running wrapper must have enrolled it to receive a passage. |
| `request_id` | A new ID for this proposed delivery. Generate 32 lowercase hexadecimal characters with `openssl rand -hex 16`. |

## Preview the line

Supply your values to `vapor field selection prepare --stdin`. This example uses fictional IDs. Saving the original passage and preparing this preview leave the receiving session untouched.

```json
{
  "host_id": "example-host",
  "project": "demo",
  "request_id": "0123456789abcdef0123456789abcdef",
  "source": {
    "kind": "field_forum_quote",
    "quote_id": "00112233445566778899aabbccddeeff",
    "revision": "ffeeddccbbaa99887766554433221100"
  },
  "recipient": {"session_id": "destination-session"}
}
```

Read `line` and `destination` together. Check the session, provider, requested model, and active payer. A session using its provider’s default may have no recorded model name. The wrapper uses its current child process and login.

The review lasts ten minutes. The 500-character limit includes the `Vapor: ` prefix. If the terminal would alter the passage to fit one line, select a shorter range that preserves the decision.

## Decide whether to send it

To **authorize one attempt**, send this object to `vapor field selection confirm --stdin`. Use the host ID and request ID from the preview request and the receipt the host returned. Confirming the same request again returns its recorded state.

```json
{
  "host_id": "example-host",
  "request_id": "0123456789abcdef0123456789abcdef",
  "receipt": "RECEIPT_FROM_PREPARE",
  "operation": "disclose_to_existing_model"
}
```

To check progress, use `status` with only the host ID and request ID. To withdraw a pending approval, use `cancel` with the same two fields. Once the host has handed off the passage, cancellation cannot recall it.

```sh
printf '%s\n' '{"host_id":"example-host","request_id":"0123456789abcdef0123456789abcdef"}' |
  vapor field selection status --stdin
```

The general inbox carries only a reference. The host reopens the selected range and checks the destination again when it records the single permitted attempt.

| Disposition | Meaning |
| --- | --- |
| `prepared` | The person can inspect and confirm the proposal. |
| `queued` | Consent was recorded. The wrapper can claim it while idle. |
| `outcome_unknown` | The wrapper may already have received the passage. The host will not offer it again. |
| `delivered` | The wrapper saw the selected text submitted to the running model session. |
| `refused` | The approval was canceled, expired, lost authority, or the wrapper declined before typing. |

## If the connection drops

When the status is `outcome_unknown`, inspect the receiving session. Starting over with a new request ID risks sending the same passage twice. Delivery confirms that the wrapper observed submission. It tells you nothing about how the model used the text.

A change to the child process, payer, source revision, or local disclosure policy can invalidate a pending review. A host restart retires prior wrapper enrollments.

For a restore, follow the [host recovery procedure](reviewed-session-views.md#restoring-the-host) and exclude the independent witness. A surviving journal with a mismatched witness reports unresolved attempts as unknown. A matching old database and witness can revive historical authority. A missing journal leaves the outcome unknown.

## Send one reviewed Fuel mark

When the local host advertises `selection-fuel-mark-disclosure-v1`, the prepare command also accepts a mark from a [reviewed fuel chart](reviewed-fuel.md). Supply the original host and project. Set `source` to the object below, replacing all three sample IDs with the references from that chart. A saved citation can supply them while the original source and display grant remain valid.

```json
{"kind":"reviewed_fuel_mark","grant_id":"f-…","mark_id":"m-…","revision":"v-…"}
```

Read the preview before consenting. The UTC interval includes the start and excludes the end. The preview shows measured microfuel and separate counts for priced and unpriced usage. Destination, consent, status, and cancellation follow the same steps as for Forum.

The host looks up the selected revision again in the transaction that records the irreversible handoff. A price change or withdrawal requires another review.

The compact model in `specs/SelectionDisclosure.tla` checks the durable start, late revocation, uncertain outcome, and first observed settlement. One mutant retries an unknown attempt and releases a passage twice. Another delivers after revocation by skipping the final authority check. The process and archive fixtures exercise the corresponding SQLite and wrapper boundaries.
