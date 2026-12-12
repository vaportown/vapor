# Using the reviewed Sessions terminal

Use a read-only Sessions table to follow selected work in one project. The person on the host chooses which rows appear. The [host guide](reviewed-session-views.md) describes local source verification, retention and restoring a database.

Run the management commands from a local terminal outside a wrapped agent session. Set `host_id` to the issuing host's ID and `project` to the exact project. Choose a new, private profile file.

```sh
printf '%s\n' '{"host_id":"example-host","project":"demo","instance_id":"desk"}' |
  vapor sessions view create desk.json --stdin
printf '%s\n' '{"session_id":"example-session","mode":"live","name":"Library","project_label":"Demo"}' |
  vapor sessions view prepare desk.json --stdin
```

Read the returned row. To approve it, submit the exact receipt the host returned.

```sh
printf '%s\n' '{"receipt":"RECEIPT_FROM_PREPARE"}' | vapor sessions view admit desk.json --stdin
vapor sessions view open desk.json
```

A live row follows the authorized local session. Saved mode retains just the reviewed labels and status. `vapor sessions view read desk.json` prints one authorized page. In the terminal, use the arrow keys to focus a row, **s** to keep its reference for this window, and **r** to ask the host for that exact row revision. Page Up and Page Down change the window. Losing the connection clears the table while the reader reconnects. A source with a new revision needs a new selection.

To withdraw one row, send its `row_id` to `vapor sessions view forget desk.json --stdin`. To withdraw the entire profile, run `vapor sessions view revoke desk.json` on its issuing host. The local profile contains its bearer and needs an owner-only file on a supported local file system. A phone uses a separately issued device grant.

## Draw a personal table

`vapor sessions view open desk.json --layout table.json` accepts the version-one Vapor UI Sessions document. Start with the [shipped layout](../specs/ui/sessions-view.json). A package may choose a title, rename or reorder columns, and display any combination of the authorized name, status and project fields. The terminal also accepts the effective document exported from a personal Vapor UI edition. It validates the whole document before opening the reader. Omit `--layout` to restore the shipped table.

The local reader opens a scoped socket. A host with only scoped HTTP support supplies timed snapshots. A host that offers neither reports the view unavailable. Each page contains at most 50 reviewed rows, with 256 per view. Terminal and native clients keep one current page per mounted view. The host rechecks the grant when locating a saved reference.

A reviewed local Mission can also contribute to a [Fuel chart](reviewed-fuel.md). The person selects the sources and interval independently.

### Review a Fuel window for one phone

On the signed-in host, use `vapor fuel view prepare-paired SESSIONS_PROFILE DEVICE_ID --stdin` with the same row and UTC-window JSON as a local review. The response includes the device ID, grant ID, receipt, and exact preview. After reviewing those values, pass the grant ID and receipt to `vapor fuel view admit-paired SESSIONS_PROFILE DEVICE_ID LOCATOR --stdin`. Transfer the saved public locator to that phone. Run `vapor fuel view revoke LOCATOR` on the host to withdraw it.

The phone SDK uses `readPairedReviewedFuel(deviceCredential:locatorJson:)` with the current device sign-in and the locator. Its result is the bounded `FuelSeries` used by the local reader. The issuing host rechecks the reviewed rows, disclosure rules, and financial values before release. The paired relay rechecks entitlement and current device membership before replying. A local Fuel profile, a Sessions locator, and a saved chart point have separate purposes. Changing or restoring a chart layout carries no charge, cached amount, or grant.
