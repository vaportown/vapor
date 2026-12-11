# Send a reviewed Field passage to an existing session

A person can offer one retained Forum passage to an existing local model session. The host shows the exact line the wrapper would type, the destination session, the provider, its requested model when recorded, and the active payer. A session using its provider's default model may have no recorded model name. The wrapper keeps its own current child and login throughout delivery.

From a terminal outside a wrapped session, run `vapor field quotes search --stdin` to obtain the saved quote’s `request_id` and `source_revision`. Create a fresh 32-character lowercase hexadecimal request ID for this disclosure. For example, send the following object to `vapor field selection prepare --stdin`, replacing the example identifiers with the issuing host, project, quote, revision and destination session.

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

The receiving session must have enrolled from its own live wrapper. Reviews last ten minutes. Choose a shorter or narrower selection if the exact bytes would be altered by the terminal’s one-line input rules. The 500-character line includes the `Vapor: ` prefix. Inspect the returned `line` and `destination`. Preparing the review and saving the original Field quote leave the model session untouched.

To approve that line, run `vapor field selection confirm --stdin` with the same `host_id` and `request_id`, the returned `receipt`, and `"operation":"disclose_to_existing_model"`. Repeating confirmation returns the existing disposition. Use `vapor field selection cancel --stdin` to withdraw a pending approval, or `vapor field selection status --stdin` to inspect it. Both take the host and request ID. The generic inbox carries a content-free reference. The host reopens the current Field range and checks the exact receiver at the point where it records the one permitted delivery attempt.

| Disposition | Meaning |
| --- | --- |
| `prepared` | The person can inspect and confirm the proposal. |
| `queued` | Consent was recorded. The wrapper can claim it while idle. |
| `outcome_unknown` | The wrapper may already have received the passage. The host will not offer it again. |
| `delivered` | The wrapper observed submission to the existing model session. |
| `refused` | The approval was canceled, expired, lost authority, or the wrapper declined before typing. |

After an uncertain attempt, inspect the existing session before taking any further action. A disclosure cannot be recalled after its private handoff. Changing the enrolled child, the current payer, the source revision or its local disclosure policy can invalidate a pending review. A host restart retires previous wrapper enrollments. For a restored installation, follow the Sessions host-grant recovery procedure and exclude the independent witness from the restore. A surviving historical journal with a mismatched witness reports unresolved attempts as unknown. Restoring the product database together with a matching old witness can revive historical authority. An absent journal cannot establish what happened.

The compact model in `specs/SelectionDisclosure.tla` checks the durable start, late revocation, uncertain outcome and first observed settlement. One mutant retries an unknown attempt and releases a passage twice. Another delivers after revocation by skipping the final authority check. The process and archive fixtures exercise the corresponding SQLite and wrapper boundaries.
