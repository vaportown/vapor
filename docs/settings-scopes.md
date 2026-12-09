# Scoped settings

> **Not yet used.** This page describes the resolver in `vapor-core` (`vapor_core::settings`). No command, route, router, or placement step reads it yet, and every setting below keeps its present source until a later release turns scoped settings on.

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

Fractional settings (grades, thresholds, and fractions of a quota) are stored as integers in hundredths: a grade of 6.5 is `650`.

## Which scope set each value

`resolve` returns the merged settings, the layer that supplied each leaf by JSON pointer, and the nearest layer per key:

```json
{
  "/route/pin": "mission",
  "/route/effort": "mission",
  "/route/thresholds/taste": "default",
  "/placement/rules": "global",
  "/fuel/budgets/0": "mission"
}
```

An unknown key, a value of the wrong type, and a key written at a scope that may not set it are returned as problems, each with its layer and JSON pointer. The resolver ignores that layer's value and keeps reading the others.

## Settings that spend

32 of the 43 keys are spend-bearing: a different value can cost more fuel or more subscription quota. For each, the key table names which direction is wider, for example a higher effort, a lower threshold, or approvals moving from `review` to `auto`. `is_wider` compares the resolved settings before and after a change to a mission's own definition and marks each widening. A key that the definition newly sets counts as wider, unless the new value is the narrowest the key can take.

## Today's files

`from_today` maps the placement rules file (`routing.toml` or `routing.json`), the mission routing preferences (`mission-routing.json`), and the approvals settings (`approvals.json`) to one global settings document. Resolved with only that global layer, the values match what the present readers use. The `VAPOR_APPROVALS` environment variable stays a per-process override and is not copied.
