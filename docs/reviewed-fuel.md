# Chart fuel for reviewed Mission passes

Suppose a release check started at 09:55 UTC and finished at 10:10. Which hour should include its fuel? Vapor groups each pass by its start time, so the entire measured amount goes into the 09:00 hour. A pass starting at 10:00 goes into the next bin.

## Choose a day and a set of passes

Start with a [reviewed Sessions profile](reviewed-sessions.md). The host must be able to match the original session creation to the Mission launch in the same local transaction. Imported sessions and older records without that evidence stay outside the chart.

```sh
vapor sessions view read desk.json
```

Copy the `id` and `revision` of each selected row. The example covers 1 January 2026 UTC in 24 one-hour bins. Set `start_secs` to the Unix second at the beginning of your interval. Replace both placeholders and include each row once. The last bin ends at the next midnight, which belongs to the next day.

```sh
vapor fuel view prepare desk.json --stdin <<'JSON'
{
  "rows": [{"id":"ROW_ID_FROM_READ","revision":"REVISION_FROM_READ"}],
  "window": {"start_secs":1767225600,"bucket_secs":3600,"buckets":24}
}
JSON
```

## Read the preview before you approve

Each [chart point](../crates/vapor-proto/src/fuel_views.rs) has a mark ID scoped to this grant, a source revision, a start time, and three fields that explain the amount. Vapor sends the sum as an exact decimal string. One million microfuel equals one fuel.

| `measured_microfuel` | `measured_passes` | `unpriced_passes` | What you can conclude |
| ---: | ---: | ---: | --- |
| `"2500000"` | 2 | 1 | Two measured passes used 2.5 fuel between them. One pass has no price yet, so 2.5 is a subtotal. |
| `"0"` | 1 | 0 | One measured pass used zero fuel. |
| `"0"` | 0 | 1 | A pass started in the bin. Its cost is unknown. |
| `"0"` | 0 | 0 | No selected pass contributed to this bin. |

If the interval and counts match your selection, supply the `grant_id` and `receipt` from the same preview. Choose a new private file for the chart. A change to the source or price can require a fresh preview.

```sh
printf '%s\n' '{"grant_id":"GRANT_FROM_PREVIEW","receipt":"RECEIPT_FROM_PREVIEW"}' |
  vapor fuel view admit desk.json chart.json --stdin
vapor fuel view read chart.json
```

## What can the reader do?

The local reader can request `fuel.window` for this grant. It can display up to 64 bins computed from up to 256 reviewed members. The interval and original selection stay fixed. Removing a Sessions row also removes its contribution. A new row needs a separate review before it can contribute. To withdraw the chart, run `vapor fuel view revoke chart.json` on the issuing host.

The chart reader receives no prompts, source labels, underlying Mission IDs, individual receipts, or permission to spend fuel. Keep credentials out of presentation documents. Use the Swift SDK or pass a local CLI result to a trusted renderer in memory. Scrubbing and text rendering happen locally. Drop live values on disconnect and label any separately permitted saved copy as saved.

Saving a point or sharing one with a named recipient requires another decision. The host looks up the source again.

## Saving a point to Field

A person can select a current chart point, add a comment, review the exact interval and counts, and confirm the save on its issuing host. The host advertises `local-field-fuel-marks-v1` on its local connection. The chart's display profile can only read the chart.

Preparing a save keeps the draft in memory for up to ten minutes. Restarting the host or changing the point can require another preview. Confirmation saves the comment, the source and view revisions, the selected component, and the optional originating session or Mission. Field resolves the value again when you search or reopen it. Withdrawing the underlying source or changing its price can make the saved point unavailable. Forget removes the annotation and seals its request ID against a delayed retry.

Check the save receipt if the host restarts or you lose the reply. Two confirmations of the same preview recover one saved annotation. Searching within the originating session uses the same host, project, and access checks as searching the whole project.

Follow the [host recovery procedure](reviewed-session-views.md#restoring-the-host) when restoring a backup. Restoring both the database and its matching witness from an earlier backup can bring back a forgotten annotation and its chart access.
