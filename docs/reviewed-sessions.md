# Follow one session in a terminal

You can put a project’s status on a second screen without showing its prompts, titles, or paths. The [host](reviewed-session-views.md) gives the viewer only the rows you approve. In this example the viewer sees a session called **Library** in **Demo**.

## Create a private profile

Use a local terminal on the issuing host, outside a Vapor session. Choose a private directory outside your checkout. The new `desk.json` file holds a credential. Keep it on the host in a file only you can read. A phone uses its [own grant](reviewed-session-views.md#a-view-for-one-paired-iphone).

Substitute the host ID and exact project name. Use an unused filename. A new view starts empty.

```sh
printf '%s\n' '{"host_id":"example-host","project":"demo","instance_id":"desk"}' |
  vapor sessions view create desk.json --stdin
vapor sessions view read desk.json
```

## Preview one row

Run `vapor sessions` on the host to identify the session. Replace `example-session` with its ID. Choose the two labels that someone looking at the screen should see.

```sh
printf '%s\n' '{"session_id":"example-session","mode":"live","name":"Library","project_label":"Demo"}' |
  vapor sessions view prepare desk.json --stdin
```

Read the returned `row`. A `live` row follows the status of a session whose creation the host can verify. For a snapshot of the state you reviewed, use `"mode":"saved"`. An older record can qualify for a saved row even when the host lacks the evidence for live updates.

If the preview shows what you want to display, replace `RECEIPT_FROM_PREPARE` with the exact `receipt` from that response. This step adds the row to the view.

```sh
printf '%s\n' '{"receipt":"RECEIPT_FROM_PREPARE"}' |
  vapor sessions view admit desk.json --stdin
vapor sessions view open desk.json
```

## Follow the same revision

| Key | Action |
| --- | --- |
| Arrow keys | Focus a row. |
| `s` | Keep a reference to that row and revision for this window. |
| `r` | Ask the host to locate that revision. Select the row again if its revision changed. |
| Page Up or Page Down | Read the previous or next page. |

The terminal clears its rows if it loses the connection. When a live session changes state it can move to another page. Use `vapor sessions view read desk.json` for a single page in JSON.

## Withdraw access

To remove one row, copy its `id` from the view into `row_id` below. The underlying session ID identifies a different record.

```sh
printf '%s\n' '{"row_id":"ROW_ID_FROM_READ"}' |
  vapor sessions view forget desk.json --stdin
vapor sessions view read desk.json
```

To withdraw the whole view, run `vapor sessions view revoke desk.json` on the issuing host.

## Draw a personal table

`vapor sessions view open desk.json --layout table.json` accepts the version-one Vapor UI Sessions document. Start with the [shipped layout](../specs/ui/sessions-view.json). A package may choose a title, rename or reorder columns, and display any combination of the authorized name, status and project fields. The terminal also accepts the effective document exported from a personal Vapor UI edition. It validates the whole document before opening the reader. Omit `--layout` to restore the shipped table.

The local reader opens a scoped socket. A host with only scoped HTTP support supplies timed snapshots. A host that offers neither reports the view unavailable. Each page contains at most 50 reviewed rows, with 256 per view. Terminal and native clients keep one current page per mounted view. The host rechecks the grant when locating a saved reference.

A reviewed local Mission can also contribute to a [fuel chart](reviewed-fuel.md). The person selects the sources and interval independently.

### Review a fuel window for one phone

On the signed-in host, use `vapor fuel view prepare-paired SESSIONS_PROFILE DEVICE_ID --stdin` with the same row and UTC-window JSON as a local review. The response includes the device ID, grant ID, receipt, and exact preview. After reviewing those values, pass the grant ID and receipt to `vapor fuel view admit-paired SESSIONS_PROFILE DEVICE_ID LOCATOR --stdin`. Transfer the saved public locator to that phone. Run `vapor fuel view revoke LOCATOR` on the host to withdraw it.

The phone SDK uses `readPairedReviewedFuel(deviceCredential:locatorJson:)` with the current device sign-in and the locator. Its result is the bounded `FuelSeries` used by the local reader. The issuing host rechecks the reviewed rows, disclosure rules, and financial values before release. The paired relay rechecks entitlement and current device membership before replying. A local Fuel profile, a Sessions locator, and a saved chart point have separate purposes. Changing or restoring a chart layout carries no charge, cached amount, or grant.
