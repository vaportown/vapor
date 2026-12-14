# Trace a routing decision to its settings

To change which Rex tab receives a prompt, edit [the placement rules](programmable-routing.md). To find out which version of those rules a dispatch used, start a foreground host with versioned routing enabled.

```sh
VAPOR_ROUTING_SCOPED=1 vapord
```

Use this command when starting the host. If a service already owns the host, starting a second daemon can fail. The switch is off by default. With it on, `GET /v2/meta` lists `routing.scoped` and the session record can identify the settings used at dispatch.

**The daemon reads the global layer only.** You can use project names in placement rules. The [resolver example](#how-a-value-is-chosen) below tests finer scopes in Rust. Vapor has no command to apply those overrides to a project, Mission, or session.

## The `routing.scoped` switch

The variable accepts `1`, `on`, `true`, or `yes`, ignoring case and surrounding whitespace. Any other value, including an unset variable, leaves versioned routing off.

| Decision | With the switch off | With the switch on |
| --- | --- | --- |
| Project, window, pane, and provider | Read `routing.toml` or `routing.json` | Read the resolved placement rules, buckets, default provider, and pane limit from the global definition |
| Model family order for a Mission | Read `mission-routing.json` | Read `route.class_orders` from the global definition |
| How the wrapper answers an approval | Read `approvals.json` and the per-process `VAPOR_APPROVALS` override | Read those same inputs directly |

Look at the `vapor.settings` field on the session record. In this example the global definition supplies the rules and pane limit. The provider comes from a built-in default. The hash is abbreviated.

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

### Which version does a session keep?

Suppose a dispatch records version 3. You then change your model preferences before the session starts. The wrapper asks the local daemon for the recorded family orders at `GET /v1/routing/launch/{id}`. It uses version 3 through subsequent login switches. If the recorded version is missing, launch stops.

A session admitted without a settings record reads the preferences file. A wrapper talking to a daemon that predates this endpoint also uses the file.

### How the host imports files

The daemon checks for changes when it needs settings for a dispatch or a Mission model choice. The first successful import writes version 1 to `vapor.db`. The tables are `definitions`, `definition_versions`, and `definition_heads`.

- While every version came from files, the next read after a change writes a version and an RFC 6902 patch against its predecessor. Saving a file with the same settings adds no version.
- After a different writer saves a version, the daemon follows that definition and stops importing the files.
- The database keeps every version. Switching the feature off returns routing to the files. The import leaves them untouched.

The conversion, `from_today`, carries the placement rules, Mission model preferences, and approval settings into one global document. It keeps pane counts of at least one and represents approval judges as provider and model pairs. It copies `approvals.mode` and `approvals.judge`. The environment override belongs to the process.

The dispatch tests compare the bucket, Rex session, window, pane, provider, and family order for each work class across both paths. The CLI tests compare the two readings of the approval fixtures.

### When the host falls back to files

For a new dispatch, check `routingScopedFallback` in `GET /v2/meta`. It names the file or cause without disclosing the setting’s value. The daemon logs the reason and uses the file readers for that decision.

Examples include a pane count above 2^53, a definition over 64 KiB, an unreadable `mission-routing.json`, a pipe in place of `approvals.json`, or an unreadable version saved by another writer. Malformed `routing.toml` uses the placement defaults with either switch setting.

## How a value is chosen

Run the [resolver test](../crates/vapor-core/src/settings/tests.rs) from a source checkout. It builds two sets of settings in memory. The second adds a Mission to a machine that already has placement rules.

```sh
cargo test -p vapor-core stable_domain_example_reports_the_mission_for_its_keys_and_global_for_the_rest
```

The test supplies these three overrides as part of its Mission fixture.

```json
{
  "route": {"pin": {"harness": "codex"}, "effort": "high"},
  "placement": {"bucket": "billing"}
}
```

The Mission supplies the Codex pin, high effort, and `billing` bucket. Its parent supplies the rules for matching a prompt to a window. Changing one field leaves the rest of the parent’s settings in place.

The resolver reads the following layers in order. The nearest layer allowed to set a key wins, subject to the merge rules below.

| Layer | Scope | Input to the resolver |
| --- | --- | --- |
| `default` | Built in | Default for each key |
| `global` | Host | Machine settings |
| `project` | Project | Project entry in the global document |
| `mission` | Mission | Pinned Mission definition |
| `child` | Session | Session template in that definition |
| `start` | Session | Settings supplied when starting a session |
| `session` | Session | Overrides on a running session |

- Objects merge key by key at every depth. Setting `route.thresholds.taste` preserves the parent’s `complexity` and `parallel` thresholds.
- A `route.pin` replaces the entire parent pin. A harness from one layer cannot accidentally inherit a model pinned at another.
- A list, string, number, or boolean replaces the previous value. `fuel.budgets` collects budgets from the global, project, and Mission layers. An ephemeral Mission under the built-in definition with no rules or program skips outer global and project budgets.
- To inherit a value, omit the key. The resolver rejects `null`.

The resolver stores grades, thresholds, and quota fractions in hundredths. A grade of 6.5 becomes `650`. Conversion reads the decimal text and rounds halves away from zero, so `1.005` becomes `101`.

## Which scope set each value

`resolve` returns the merged settings, the nearest layer for each key, and a `set_by` map for individual leaves. It uses JSON pointers. For example, `/hooks/session.route` treats the hook name as one segment. An empty object counts as a leaf.

Here is part of the map for the full test fixture, which also supplies a daily budget.

```json
{
  "/route/pin": "mission",
  "/route/effort": "mission",
  "/route/thresholds/taste": "default",
  "/placement/rules": "global",
  "/fuel/budgets/0": "mission"
}
```

An unknown key, a wrong type, or a forbidden scope (such as `manager.mode` in `global`) produces a problem with the layer and pointer. The resolver skips that value and keeps reading other layers. It also reports a manager whose selected model set includes a family outside `mid` and skips the offending setting.

## Settings that spend

Of the 44 keys in the [settings table](../crates/vapor-core/src/settings/table.rs), 37 can increase fuel, storage, or subscription use, or select a provider that does. The table defines which changes widen each setting. Examples include higher effort, a lower threshold, a reordered model list, a different working folder, and moving approvals from `review` to `auto`.

`wider` compares two values for one key. It treats an invalid type, an unknown word, or an incomparable number as wider.

- `compare_definition` checks the resolved settings before and after a change to a Mission definition or its child template.
- `compare_start` applies the same comparison to settings a rule supplies at session start.

Pinning a value can increase what a session may spend later. For example, a Mission that sets a lower parallel limit will keep it even if the host reduces the limit further. A newly set key counts as wider unless it takes the narrowest possible value. Adding a deadline where there was none narrows the setting because an unlimited run had the widest allowance.

## File admission

The global `files.max_file_bytes` accepts 1 through 1,073,741,824 bytes. The default is 1 GiB. An upload reads the verified global definition and confirms the version before committing. When an upload exceeds the cap, the error reports the cap and the observed byte count. For an unfinished stream that count is a lower bound.
