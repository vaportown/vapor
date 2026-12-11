# Scoped settings

> **Off by default.** Placement and the mission model route read these settings only while the `routing.scoped` switch is on (see [the switch](#the-routingscoped-switch)). With it off, `vapord` reads `routing.toml` and `mission-routing.json` directly. Today the switch reads only the global scope: commands that write a project, mission, or session scope are not built yet.

Set a value once for the whole machine, override it for one project or one mission, and override it again for one session. Vapor reads the nearest value and records which scope supplied it, so a routing decision can say why it picked a harness.

```json
{
  "route": {"pin": {"harness": "codex"}, "effort": "high"},
  "placement": {"bucket": "billing"}
}
```

Written in a mission's settings, this pins the mission's sessions to Codex at high effort and opens them in the `billing` window bucket. Every other setting comes from the project or global scope, or from the built-in default.

## How a value is chosen

The resolver reads seven layers, farthest first, and the nearest layer that sets a key wins:

| Layer | Scope | Where it comes from |
| --- | --- | --- |
| `default` | | The built-in default of each key |
| `global` | global | The machine's global settings |
| `project` | project | The global settings' section for the session's project |
| `mission` | mission | The mission's pinned definition |
| `child` | session | The mission definition's template for this session |
| `start` | session | The settings passed when the session started |
| `session` | session | Overrides set on the running session |

Values combine by these rules:

- An object merges key by key at every depth. A mission that sets `route.thresholds.taste` keeps the global `complexity` and `parallel` thresholds.
- `route.pin` replaces whole, so a harness pinned at one scope never combines with a model pinned at another.
- A list, string, number, or boolean replaces whole.
- `fuel.budgets` collects the budgets of every layer; each applies.
- `null` is refused. A scope removes its value by leaving the key out.

Fractional settings (grades, thresholds, and fractions of a quota) are stored as integers in hundredths: a grade of 6.5 is `650`. The conversion works on the number's decimal text and rounds halves away from zero, so `1.005` is `101`.

A manager whose model set holds a family outside the `mid` set is reported against the layer that wrote it, and that layer's value is ignored: the next layer's value applies.

## Which scope set each value

Every key and every leaf is named by its JSON pointer, in `set_by` and everywhere else: `/route/pin`, not `route.pin`. A hook point is one pointer segment, as in `/hooks/session.route`. `resolve` returns the merged settings, the layer that supplied each leaf, and the nearest layer per key:

```json
{
  "/route/pin": "mission",
  "/route/effort": "mission",
  "/route/thresholds/taste": "default",
  "/placement/rules": "global",
  "/fuel/budgets/0": "mission"
}
```

An empty object is a leaf of its own, so `set_by` names a layer for it too. An unknown key, a value of the wrong type, and a key written at a scope that may not set it are returned as problems, each with its layer and JSON pointer. The resolver ignores that layer's value and keeps reading the others.

## File admission

The global `files.max_file_bytes` setting accepts 1 through 1,073,741,824 bytes and defaults to 1 GiB. File uploads use the verified global definition and check its version before committing. An oversize upload reports the size and cap. For an unfinished stream, the size is a lower bound.

## Settings that spend

37 of the 44 keys are spend-bearing. A change can increase fuel, storage, or subscription quota usage, or reach a provider that does. For each, the key table names which direction is wider, for example a higher effort, a lower threshold, a reordered model list, a different working folder, or approvals moving from `review` to `auto`. `wider` compares one key's values and fails closed: a value of the wrong type, a word it does not know, and a number it cannot compare are all wider.

`compare_definition` compares the resolved settings before and after a change to a mission's own definition (the mission and child layers) and marks each widening. `compare_start` does the same for the settings a rule passes when it starts a session, so the start arguments are judged exactly as the mission's own settings are. A key that the compared layers newly set counts as wider, unless the new value is the narrowest the key can take; a deadline set where there was none is narrower, since no deadline is the widest value.

## Today's files

`from_today` maps the placement rules file (`routing.toml` or `routing.json`), the mission routing preferences (`mission-routing.json`), and the approvals settings (`approvals.json`) to one global settings document. Resolved with only that global layer, the values match what the present readers use, including any pane count of at least 1 and the judges as provider and model pairs. A test in the CLI reads every approvals file through both paths and compares them. The `VAPOR_APPROVALS` environment variable stays a per-process override and is not copied.

## The `routing.scoped` switch

Start `vapord` with `VAPOR_ROUTING_SCOPED=1` (`on`, `true`, and `yes` work too) to have placement and the mission model route read the global settings instead of the files. Any other value, or none, leaves the switch off, and `vapord` behaves exactly as it does without this page. While the switch is on, `GET /v2/meta` lists the feature `routing.scoped`.

```sh
VAPOR_ROUTING_SCOPED=1 vapord
```

With the switch on, each dispatch and each mission's model choice first carries the three files into the host's global definition in `vapor.db` (the `definitions`, `definition_versions`, and `definition_heads` tables). The first read writes version 1. A later edit to a file writes the next version, with the RFC 6902 patch from the one before, for as long as every version came from the files; a save that leaves the settings as they were writes none. Once a version comes from another writer, the files are no longer carried or read: placement and the model route follow that version. The files are never written or deleted, so turning the switch off, or running an older release, reads them as before.

No retention applies yet: every version is kept, so while the switch carries the files, versions grow by one with each save that changes them. A later part adds retention.

An unreadable version from another writer falls back to the files for a new dispatch. Once dispatch records a version, the session wrapper asks the local daemon for that version’s family orders at `GET /v1/routing/launch/{id}` and keeps them across login rotations. A missing recorded version stops launch. A session admitted without a settings record, and a wrapper running against a daemon from before this endpoint, use the preferences file.

Placement reads `placement.buckets`, `placement.rules`, `placement.default_provider`, and `placement.max_panes_per_window`, and the mission model route reads `route.class_orders`, from the definition's resolved settings. Only the global layer applies: the seeding leaves the project sections and hook points at their defaults, and no mission has a definition yet. A test over a generated corpus of dispatches checks that both readings give the same bucket, Rex session, window, pane, and provider, and the same family order for every work class.

If a file holds a value that no setting carries unchanged, such as a pane count above 2^53, a definition over 64 KiB, a `mission-routing.json` that the model route cannot read, or anything but a regular file at `approvals.json`, `vapord` logs one line naming the file and key and reads the files for that dispatch. While it does, `GET /v2/meta` names the file or the cause in `routingScopedFallback`, without any value from it. A malformed `routing.toml` is read as the defaults, as it is with the switch off.

A session record placed this way carries the settings it read in its `vapor.settings` facet: the definition's hash and the scope that supplied each key.

```json
{
  "config": {"global": "sha256:3f1c…"},
  "set_by": {
    "/placement/buckets": "global",
    "/placement/default_provider": "default",
    "/placement/max_panes_per_window": "global",
    "/placement/rules": "global"
  }
}
```

`approvals.json` is copied into `approvals.mode` and `approvals.judge`, but the session wrapper reads `approvals.json` and `VAPOR_APPROVALS` directly, with the switch on or off.
