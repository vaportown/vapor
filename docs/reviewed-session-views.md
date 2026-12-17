# Reviewed Sessions views

When you [open a Sessions table](reviewed-sessions.md), the host decides which rows the reader can see. Run this command on the machine with the private profile to check one page.

```sh
vapor sessions view read desk.json
```

## What changes after review?

Suppose you approve a running session under the label **Library**. An hour later it finishes and a second session starts in the same project.

| What the host can verify | What the reader sees |
| --- | --- |
| A live row for Library | Its current status. New activity can move the row. |
| A saved row for Library | The status at review time, in its original activity order. The saved row can keep showing the state you saw an hour ago. |
| A new session in that project | No additional row until you review and admit one. |
| Withdrawal of the source or a move to another project | The host removes either kind of row. A new review creates a new reference. |

The host can verify the original creation of newly dispatched ordinary and Mission sessions. Records without that evidence can qualify for saved rows. The reader receives only the labels, state, mode, and opaque row and revision IDs. The session’s title, prompt, project path, and underlying record ID stay on the host.

## Read and refresh a page

Each local profile belongs to one host, one grant, and one installation of the Sessions view. Its credential goes in the authorization header for the subscription socket or timed read. The host checks the same grant on both. See the [request and response types](../crates/vapor-proto/src/session_views.rs).

A page holds up to 50 of at most 256 reviewed sources. A stale cursor takes the reader back to the first page. Looking up a row moves to its current page only while that exact revision remains available. If the owner withdraws access or the host disconnects, remove those rows before displaying another result.

## A view for one paired iPhone

On a signed-in host, the local person can create a separate view for an active iOS device paired under the same sign-in. Send the local person request to `POST /v2/session-views/create-paired` with `host_id`, `project`, `instance_id` and the phone’s `device_id`. Review, admit, forget and revoke rows through the same local routes. A new grant starts empty. The host checks the issuer and both currently paired devices. Copy only the returned public locator to the phone. It contains the version, issuer, audience, host and grant ID.

A reusable view stays available when you forget its last row. To end a new view with that row, first check local host metadata for `sessions-paired-while-shared-v1`. If present, wrap the usual `create-paired` request in a single `while_shared` field.

```json
{"while_shared":{"host_id":"studio","project":"books","instance_id":"sessions","device_id":"phone"}}
```

When the person forgets a row, the host also retires this grant if no rows remain. A pending review keeps the grant open. If creation or review stops before admission, revoke the new view with its original grant ID. Older hosts reject the wrapper. Check sharing after a lost reply before issuing another request.

The phone opens the locator with its own signed-in device credential. The relay routes only the typed Sessions read and subscription to the selected online host. Each request checks the issuing identity, host connection, receiving phone and reviewed grant. Sessions labels, source membership and host reader credentials stay out of cloud storage. Without the supported paired reader on the chosen host and relay, the phone cannot open the view.

## Restoring the host

The host keeps an independent authority stamp beside its store in `vapor.db.session-views`. Normal restarts preserve reviewed views. Restoring only the database or only the stamp invalidates old grants and source receipts if the stamps disagree. Restoring a matching database and witness from the same backup can revive grants withdrawn after that backup. The host cannot detect this coordinated rollback.

For a local launch with a request ID, the host stores a digest of the host and request ID beside the stamp. The digest contains no prompt, project, folder, or harness details. The host compares it with the original session record to recognize a used ID after a restart or a partial restore. If that record is missing or conflicts with the request, the launch stays unconfirmed.

After a restore, check the original request with `--check-receipt` and inspect Rex before sending another prompt. Restoring both files to an earlier state can erase the record of a later launch.

During a full restore, stop all processes that open the host database. Restore the product database consistently, including its own SQLite journal files as required. Before reopening Vapor, omit or move aside the restored `vapor.db.session-views` and its SQLite sidecars (`-wal`, `-shm`, or `-journal` if present). On first open the host creates a fresh stamp and discards old grants and live source receipts. The person can review eligible restored rows as saved snapshots. Newly created host sessions can be reviewed as live rows.
