# Read browser tables from a Mission

A Mission can collect invoice IDs and a total from open billing pages. Its effect pins the browser function revision, profile, origin, and tab sessions. Replaying the request retrieves the same result.

Start Vapor Browser and a local `vapord` with `VAPOR_KERNEL=on`. Run the commands below in the person's terminal. The Mission host accepts this command from the person. An agent can prepare the request and use the browser's `browser_read` MCP tool directly.

```sh
vapor-browser serve
```

In a second terminal, open the billing pages under the profile that holds the sign-in. Substitute the portal origin and paths. The example uses `jq`.

```sh
origin=https://billing.example
first=$(vapor-browser open "$origin/invoices/1" --profile billing | jq -er .sessionId)
second=$(vapor-browser open "$origin/invoices/2" --profile billing | jq -er .sessionId)
mission=$(echo '{"request_id":"billing-review","kept":true}' |
  vapor mission start --json-stdin | jq -er .mission)

jq -n --arg origin "$origin" --arg first "$first" --arg second "$second" '{
  request_id: "october-invoices", command: "browser.read@1",
  args: {function:"table.sum@1", profile:"billing", origin:$origin,
    pages:[{session:$first,path:"/invoices/1"},{session:$second,path:"/invoices/2"}],
    columns:{id:"Invoice",filter:"Month",amount:"Cents"}, equals:"2026-10"}
}' | vapor mission command "$mission" --json-stdin

vapor mission request "$mission" october-invoices
```

Poll the last command until the effect settles. A successful receipt includes the number of pages and rows inspected, the sorted matches, and their integer total.

```json
{"function":"table.sum@1","pages":2,"rows":4,
 "matches":[{"id":"INV-011","amount":500},{"id":"INV-013","amount":200}],"total":700}
```

## What the function reads

Each supplied tab must be idle in the named persistent profile at its exact URL. The session ID identifies one lifetime of a tab. The page paths are literal paths without queries or fragments. A page must link to the next supplied path with one `rel="next"` link. The last page must have none.

Each page must have one matching HTML table, a header row with three distinct named columns, and one table body. Column order can change. Matching row IDs must be unique. Amounts are nonnegative integers of at most one billion. The function reads up to eight pages with 16,000 DOM nodes and 500 rows per page. Each observation can return up to 100 matches. It collects each page in turn.

`scope` means the tab session, address, profile, or availability changed. `contract` means the table, pagination, or values failed the declared checks. An empty match set is a successful result with a zero total. An older listener can return `not_built`. A listener that refuses authentication returns `grant`.

## Recovery

Vapor records an effect before contacting the local browser. The browser claims that key and saves its result in SQLite before replying. After a lost reply or a restart, the host asks for the recorded outcome. An interrupted read can be fenced before it publishes. A connection refused before dispatch fails with `browser_unavailable`. A lost reply or missing receipt leaves an uncertain request `unknown`. A late receipt can resolve it. An outstanding unknown read blocks another read of the same profile and origin in that Mission.

Use the same request ID to retrieve the original observation. Changing its arguments returns a conflict. Use a fresh ID when you intend to measure the page again. Browser receipts are eligible for cleanup after 31 days, with a limit of 4,096 entries. The host stores its own copy under the Mission journal's retention policy.

The host connects to IPv4 loopback on port 7846. Set `VAPOR_MISSION_BROWSER_PORT` on `vapord` for a separate browser service. A listener that requires authentication uses the host's `VAPOR_BROWSER_TOKEN`. The effect carries the scope and selected values. Sign-in credentials stay with the browser.

## Run the invoice fixture

Build `vapor`, `vapord`, and the macOS Vapor Browser executable. Run the fixture with their paths.

```sh
python3 scripts/test-browser-mission.py --bin-dir target/debug \
  --browser ../vapor-browser/.build/debug/vapor-browser
```

The fixture starts a local billing site and two disposable daemons. It grades the original layout, reordered columns and rows, and a month with no matches against independently specified IDs and totals. It compares browser calls against a per-page baseline on the same open tabs. It also drops one successful reply and restarts both daemons before checking the original receipt.
