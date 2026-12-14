# Read browser tables from a Mission

Which invoices make up the October total? A Mission can read two open pages in Vapor Browser and return the matching invoice IDs alongside the sum. The [local example](#run-the-invoice-fixture) reads four rows and finds two matches.

<!-- watch[mission.table] -->
```text
october: 2 matches, 700 cents
reordered: 1 matches, 360 cents
empty: 0 matches, 0 cents
```

<!-- claim[mission.table] -->
The third line is a useful control. A month with no invoices should return zero. A missing second page should fail the request, because the browser cannot prove it saw the whole list.

## Run the invoice fixture

On a Mac, build `vapor`, `vapord`, and Vapor Browser. From the Vapor checkout, give the [test script](../scripts/test-browser-mission.py) the paths to the binaries. It serves the billing pages on loopback and uses a disposable browser profile and host.

<!-- watch[mission.table] -->
```sh
python3 scripts/test-browser-mission.py --bin-dir target/debug \
  --browser ../vapor-browser/.build/debug/vapor-browser
```

<!-- watch[mission.table] -->
| Page | Invoice | Month | Cents | Counts toward October |
| --- | --- | --- | ---: | --- |
| 1 | INV-011 | 2026-10 | 500 | Yes |
| 1 | INV-012 | 2026-09 | 240 | No |
| 2 | INV-013 | 2026-10 | 200 | Yes |
| 2 | INV-014 | 2026-11 | 360 | No |

<!-- claim[mission.table] -->
The test queries October, then November and August on an archive with the rows and columns rearranged. It compares both readers against the expected IDs and totals. One browser call per page takes six calls for these three questions. `table.sum@1` takes three. Both read six pages. This count excludes opening the tabs.

<!-- claim[mission.table] -->
The test also drops a successful reply and restarts both daemons. It recovers the original 700 cents after the tabs have closed and checks that the browser executed the read once.

## Submit a read on your host

Use a local `vapord` started with `VAPOR_KERNEL=on`. Run the Mission commands yourself, outside an agent session. An agent can prepare the request or use the browser’s `browser_read` MCP tool directly. The Mission host reserves this command for the person.

Start Vapor Browser unless it is already running.

```sh
vapor-browser serve
```

In another terminal, choose the origin of your billing site and a persistent profile signed in there. Replace the example origin, paths, and column names with your own. Keep the same shell for all three steps. These commands use `jq`.

### 1. Open the pages and start a Mission

```sh
origin=https://billing.example
profile=billing
first_path=/billing/1
second_path=/billing/2
first=$(vapor-browser open "$origin$first_path" --profile "$profile" | jq -er .sessionId) &&
second=$(vapor-browser open "$origin$second_path" --profile "$profile" | jq -er .sessionId) &&
mission=$(printf '%s\n' '{"request_id":"billing-review","kept":true}' |
  vapor mission start --json-stdin | jq -er .mission)
```

Wait for both tables to load. Leave the tabs open. Each `sessionId` identifies one lifetime of a tab. A new tab at the same address has a different ID.

### 2. Ask for October invoices

<!-- claim[mission.table] -->
The command pins the browser function revision, profile, origin, and tab sessions. Supply the pages in the order of the site’s Next links. The browser reads each page in turn. Balances can change between reads.

<!-- watch[mission.table] -->
```sh
jq -n --arg origin "$origin" --arg profile "$profile" \
  --arg first "$first" --arg first_path "$first_path" \
  --arg second "$second" --arg second_path "$second_path" '{
  request_id: "october-invoices", command: "browser.read@1",
  args: {function:"table.sum@1", profile:$profile, origin:$origin,
    pages:[{session:$first,path:$first_path},{session:$second,path:$second_path}],
    columns:{id:"Invoice",filter:"Month",amount:"Cents"}, equals:"2026-10"}
}' | vapor mission command "$mission" --json-stdin
```

### 3. Read the receipt

<!-- watch[mission.table] -->
```sh
vapor mission request "$mission" october-invoices | jq .effect
```

<!-- claim[mission.table] -->
Repeat that lookup while the read is pending. For `state: "ok"`, inspect `result`. The rows count covers all inspected rows. The matches are sorted by ID. The total uses the same units as the amount column.

<!-- watch[mission.table] -->
```json
{
  "function": "table.sum@1",
  "pages": 2,
  "rows": 4,
  "matches": [
    {"id": "INV-011", "amount": 500},
    {"id": "INV-013", "amount": 200}
  ],
  "total": 700
}
```

## What the function reads

The [browser implementation](https://github.com/vaportown/vapor-browser/blob/v0.9.2/Sources/VaporBrowser/BrowserReadDocument.swift) looks up columns by header text. A different order works. A repeated header name can make a column ambiguous.

| Check | Requirement |
| --- | --- |
| Tabs | One to eight distinct, idle tabs in the named profile at the exact addresses. Give each a distinct literal path without a query or fragment. |
| Pagination | Each page has one `rel="next"` link to the next supplied page. The final page has none. |
| Page | Up to 16,000 DOM nodes and 16 tables. Exactly one table matches the three distinct requested headings. |
| Table | One header row with at most 32 cells, one table body, and at most 500 rows per page. Body rows must match the header width. Cells cannot span rows or columns. |
| Matches | At most 100 across all pages. IDs are unique and use 1 to 64 ASCII letters, digits, periods, underscores, or hyphens. |
| Amount | A whole number from 0 through 1,000,000,000. Use `500` for five dollars in cents. A currency symbol, decimal point, or leading zero on a longer number fails the check. |

## Recovery

Read `state` before `reason`. A failed request and an unknown outcome can both mention `browser_unavailable`. If the state is `unknown`, the host cannot tell whether the browser completed the read.

| Result | What to check |
| --- | --- |
| `unknown` | Look up the same request again. A late receipt can settle it. The Mission blocks another read of that profile and origin while the outcome is unknown. |
| `failed` with `scope` | Check the open tab, its session ID, profile, exact URL, and availability. |
| `failed` with `contract` | Check pagination and the table requirements above. A partial sum would be misleading. |
| `failed` with `browser_unavailable` | The host could not start the read. Check the local service and port. |
| `failed` with `not_built` or `grant` | Check the browser version or the listener’s authentication requirement, respectively. |
| `failed` with `interrupted` | Recovery stopped an unfinished read from publishing a result. Start a new observation if you need one. |

<!-- claim[mission.table] -->
Vapor records the request before contacting the browser. The browser claims the key and saves its result in SQLite before replying. On recovery, the host asks what happened to that key. Reusing a request ID with different arguments causes a conflict. Choose a fresh ID for a new observation.

The browser can remove receipts older than 31 days when admitting another read. If 4,096 entries remain, it refuses a new read. The host keeps its copy under the Mission journal’s retention policy.

The host connects to `127.0.0.1:7846`. Set `VAPOR_MISSION_BROWSER_PORT` on `vapord` for a separate listener. If the listener requires authentication, the host uses `VAPOR_BROWSER_TOKEN`. Site credentials stay with the browser. The Mission records the scope and selected values.
