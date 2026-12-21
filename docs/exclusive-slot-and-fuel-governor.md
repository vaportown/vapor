# Compare harness health and available fuel

A subscription can have quota left and be unavailable to a session. Start by checking the active sign-in, the available quota, and the model tier Vapor can offer.

```sh
vapor harness status
vapor harness health
vapor harness health --provider agy --json
```

The first command lists the harnesses that can take work. The second shows how much capacity Vapor estimates the pool has before a reset. The third narrows the pool to Antigravity. To investigate a particular switch that already happened, [read the local health report](health.md).

## Host-exclusive login slots

Claude Code and Codex can run separate profiles at the same time. Antigravity (`agy`) keeps one active login per machine profile. One harness holds that slot. Its peers are parked. The host sends new sessions and probes to the active login. A parked harness can therefore show a quota reading from its previous turn in the slot.

### Change the active sign-in

To add another Antigravity harness, substitute the intended email address and a Vapor Browser profile you control. Pick an unused harness ID. By default, the profile name matches the ID.

```sh
vapor harness add --id antigravity:work --provider agy --label "Work AGY" \
  --email work@example.com --browser-profile antigravity:work
```

When you want to change the active sign-in, finish sessions using the slot first. Vapor refuses to sign out while an unexpired lease holds it. The next command signs out of `agy` and opens the Google sign-in page in the selected Browser profile.

```sh
vapor harness switch antigravity:work
vapor harness status
```

Vapor chooses a single matching email tile and checks the email again on the consent page. If Google needs your help, a manual switch brings the window forward. An automatic switch closes the tab and sends a sign-in notification. After the CLI signs in, the host verifies the email on its status line before marking the target active.

## Pool fuel horizon and reserve protection

Suppose you run two healthy harnesses for the same provider and have no scheduled work. Neither quota window has reset.

| Harness | Five-hour use | Weekly use | Smaller remaining allowance |
| --- | ---: | ---: | ---: |
| A | 90% | 10% | 10% |
| B | 20% | 80% | 20% |

The [fuel estimate](../crates/vapor-core/src/fuel_governor.rs) uses the smaller remainder on each harness. It assigns 100 fuel to a full window. In this example, the pool has an estimated 30 fuel. With the default 25-fuel reserve and a 15-fuel margin, Vapor starts conserving. A terminal request for Frontier can use Standard on B.

Set the reserve to 10 in the same example and the threshold drops to 25. The pool has 30, so the request can keep Frontier. B ranks first, but its weekly use prevents it from taking Frontier at 80%. A can take it. At 79% weekly use, B can take it too. The [worked example](https://vapor.town/blog/cross-platform-rust#host) holds the reset times and other inputs equal.

### Read the pressure band

The host skips held and signed-out harnesses. It counts usable active and parked harnesses with more than 5% left. A missing meter starts with an estimate of a full window. The estimate describes capacity for routing. It cannot tell you how much any particular prompt will cost.

The [daemon](../crates/vapord/src/slot_switch.rs) checks up to 200 Missions on the host. For each active Mission, it counts a positive estimate for a pending wake or a scheduled visit due by the earliest known future reset. When the reset is unknown it looks ahead five hours. A Mission waiting for an event, an answer, or a manual wake contributes once it has a pending wake.

| Pressure | When it applies | Effect |
| --- | --- | --- |
| `protected_reserve` | Nothing qualifies, the pool has at most the reserve left, or its last qualifying harness has at most 15% left. | New autonomous Mission passes wait. Automatic tier selection falls to Hydrogen. |
| `conserving` | Outside the reserve, capacity is at or below scheduled demand plus reserve and margin, or the last qualifying harness has at most 40% left. | A Frontier request can drop to Standard. Mission family selection caps routine work at Hydrogen and complex or taste work at Standard. |
| `abundant` | Capacity exceeds those thresholds, or a harness qualifies and the host has no observed meter yet. | Keep the requested tier and the configured family order. |

A single harness with 70% left and no scheduled work can be abundant. A large scheduled pass can make several harnesses conserve. The reserve is separate from [the fuel allowance on a Mission](missions.md#set-the-pace-with-fuel). A grant can refill that allowance while the host waits for a reset.

## Harness health comparison and drain strategy

Use `vapor harness health` or `GET /v1/harnesses/health` on the host to compare two time scales.

- **Five minutes.** The [score](../crates/vapor-core/src/health.rs) uses attempts, transient errors, early limits, sign-in failures, stalls, and time to first output. The report includes median and 95th-percentile latency. A score below 70% puts a harness behind healthy peers.
- **Seven days.** Compare measured fuel delivered, observed resets, earned resets, and time spent cooling down. A busy week can coincide with a recent sign-in problem.

Vapor normally prefers a harness it has started using over an untouched reserve. Health and the five-hour demotion at 90% take precedence. The `spread` strategy removes the preference for a started harness. Other ranking rules can pick the same subscription again.

## Usage reset history

Run `vapor harness resets` to see when each harness's usage windows started over during the last 30 days, and when a session reached a limit. Add `--since 400` for the full history, `--harness <harness-id>` for one harness, and `--json` for the records.

```sh
vapor harness resets --harness codex:team --since 90
```

The daemon compares each usage reading it takes from a provider's own client with the reading before it. A cached reading from `~/.config/vapor/usage.json` never counts, because it can be older than the reading it replaces. A window counts as reset when its use falls by at least 5 percentage points, or when its scheduled reset time has passed and the next reading shows a later window with less use. An unused window whose reset time moves forward on every reading is not a reset, and neither is a smaller fall before the scheduled time. A reset seen more than 15 minutes before its scheduled time is early, and the record keeps how early. A reset the provider confirms after Vapor claims it counts as claimed. A reset found again after a restart compares the same saved reading and adds no record. Several sessions that reach the same limit on one harness add one record, until the window resets.

The history has limits:

- Records belong to the harness ID. A harness renamed or added again under a new ID starts a new history. One added again under the same ID continues the old history, even with another subscription.
- When Vapor clears a Claude Code reading because the profile signed in as someone else, the next reading has nothing to compare with, and a reset at that moment is not recorded.
- History starts with the release that records it.

The host keeps these records for 400 days in its local database. The [event log](events.md) also records each reset as `harness.limit.reset`, for at most 30 days. `GET /v1/harnesses/resets?harness=<id>&since_secs=<unix-time>` returns the same records and totals per harness window.

## Settings

Set these in the environment that starts `vapord`.

| Setting | Default | Effect |
| --- | --- | --- |
| `VAPOR_AUTO_SWITCH_SLOT` | `1` | Allows an idle Antigravity slot to switch to an eligible peer after exhaustion when no earned reset is available. Set to `0` for manual changes. |
| `VAPOR_INTERACTIVE_RESERVE_FUEL` | `25` | Sets the reserve used in the pool calculation, in whole fuel units. |
| `VAPOR_DRAIN_STRATEGY` | `sequential_drain` | Set to `spread` to remove the preference for a started harness during lease selection. |
