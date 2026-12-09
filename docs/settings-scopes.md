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

## Settings that spend

36 of the 43 keys are spend-bearing: a different value can cost more fuel or more subscription quota, or reach a provider that does. For each, the key table names which direction is wider, for example a higher effort, a lower threshold, a reordered model list, a different working folder, or approvals moving from `review` to `auto`. `wider` compares one key's values and fails closed: a value of the wrong type, a word it does not know, and a number it cannot compare are all wider.

`compare_definition` compares the resolved settings before and after a change to a mission's own definition (the mission and child layers) and marks each widening. `compare_start` does the same for the settings a rule passes when it starts a session, so the start arguments are judged exactly as the mission's own settings are. A key that the compared layers newly set counts as wider, unless the new value is the narrowest the key can take; a deadline set where there was none is narrower, since no deadline is the widest value.

## Today's files

`from_today` maps the placement rules file (`routing.toml` or `routing.json`), the mission routing preferences (`mission-routing.json`), and the approvals settings (`approvals.json`) to one global settings document. Resolved with only that global layer, the values match what the present readers use, including any pane count of at least 1 and the judges as provider and model pairs. A test in the CLI reads every approvals file through both paths and compares them. The `VAPOR_APPROVALS` environment variable stays a per-process override and is not copied.
