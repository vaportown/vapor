# Exclusive-slot harnesses, fuel horizons, and harness health

Vapor manages concurrent-profile harnesses (Claude Code and Codex) alongside host-exclusive login harnesses (such as Antigravity) in one pool. When the last standing harness nears exhaustion before the next quota reset, Vapor protects an interactive reserve and steps routine and complex routing down to mid-tier models.

```console
$ vapor harness add --id antigravity:work --provider agy --label "Work AGY" \
    --email work@example.com --browser-profile antigravity:work
$ vapor harness switch antigravity:work
Switching exclusive login slot to `antigravity:work` via Vapor Browser...
Switched from `antigravity:personal` to `antigravity:work` (work@example.com).
$ vapor harness health
```

## Host-exclusive login slots

Antigravity (`agy`) keeps one active login per machine profile. Vapor models this through `exclusive_host_slot` concurrency so any provider with a single host login follows the same rules:

- **One active harness, parked peers.** One enrolled harness on the host holds the `active` slot; peer enrollments stay `parked` with their last observed quota snapshot and reset timestamp. Leases attach only to the `active` harness, and usage probes target only the `active` harness so parked snapshots are preserved.
- **Drain before switch.** Vapor refuses to sign out of an active slot while any unexpired session lease holds it.
- **Vapor Browser sign-in.** Each enrolled harness maps to a Vapor Browser profile (defaulting to the harness ID, or set with `--browser-profile`). During a switch, Vapor signs out of `agy`, opens the Google OAuth page in that profile, selects only a single matching email tile, and approves consent only when the page displays that same email. If Google asks for a password, 2-step verification, or a passkey, an interactive `vapor harness switch` brings the browser window forward for the person, while an automatic switch closes the tab and opens a `needs_you` authentication notification.
- **Identity verification.** After the CLI finishes signing in, Vapor inspects the active status line and marks the target harness `active` only when the observed email matches.

## Pool fuel horizon and reserve protection

Vapor evaluates fuel pressure across every ready and parked harness in the pool together with scheduled Mission demand due before the earliest known quota reset:

| Pressure band | Condition | Routing and Mission effect |
| --- | --- | --- |
| `abundant` | Headroom exceeds scheduled Mission demand plus interactive reserve and safety margin | Normal owner family preferences and Mission admission |
| `conserving` | Entering the last standing harness or nearing scheduled demand plus interactive reserve | Steps `routine` work down to `hydrogen` tier and `complex` or `taste` work down to `standard` tier |
| `protected_reserve` | Remaining pool headroom is at or below the interactive reserve floor | Pauses autonomous Mission admission and reserves remaining headroom for owner-initiated sessions |

While a parked peer still holds full quota, draining the active harness stays in `abundant`. Conservation triggers only when pool-wide remaining headroom tightens or only one harness remains standing before fuel resets.

## Harness health comparison and drain strategy

Vapor records host-local reliability, responsiveness, and 7-day quota-yield events in `vapor.db`:

- **Rolling 5-minute health:** attempts, transient errors, early rate limits, authentication failures, stalls, and time-to-first-output p50/p95 latency produce an integer health score (`0..=100%`). Harnesses below 70% are marked degraded and ranked behind healthy peers.
- **7-day yield:** measured fuel delivered, observed resets, earned resets, and cooldown time allow side-by-side comparison in `vapor harness health` or `GET /v1/harnesses/health`.
- **Drain strategy:** Vapor defaults to `sequential_drain`, finishing one started healthy harness before touching untouched reserve harnesses. Set `VAPOR_DRAIN_STRATEGY=spread` to distribute sessions across healthy harnesses instead.

## Settings

| Setting | Default | Effect |
| --- | --- | --- |
| `VAPOR_AUTO_SWITCH_SLOT` | `1` | Automatically switches an exhausted exclusive-slot harness to a parked peer when no earned reset is available and the slot is idle. Set to `0` to switch only on `vapor harness switch`. |
| `VAPOR_INTERACTIVE_RESERVE_FUEL` | `25` | Interactive fuel buffer held back on the last standing harness until the next quota reset. |
| `VAPOR_DRAIN_STRATEGY` | `sequential_drain` | Set to `spread` to distribute sessions across healthy harnesses instead of draining sequentially. |
