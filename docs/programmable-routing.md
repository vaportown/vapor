# Programmable routing

Vapor can choose a model for a single session and open it in the project’s Rex window. It classifies an unpinned prompt as taste, complex, or routine work, then checks the host’s model preferences against its eligible harnesses.

```sh
vapor dispatch --project studio "Draft the release notes for the new presets"
```

This prompt uses the taste preferences. Run `vapor routing setup` to change the family order or `vapor routing preview taste` from the project to see eligible models. Mission passes use the same preferences with the work class in the brief or checkpoint. [Model preferences and defaults](missions.md#choose-the-model)

<!-- claim[dispatch.provider] -->
For `vapor dispatch`, `--provider` selects the first client even when a matching rule and a plugin name other providers. Both can change where Rex opens the session.

<!-- claim[dispatch.provider] -->
Without `--provider`, the first matching rule can replace `default_provider` with `set_provider`. A `route_dispatch` hook can replace either choice. If none of these names a provider, Vapor uses your model preferences.

## How Vapor chooses a harness

Run `vapor pool status` to see which harnesses are ready and how many sessions each one has. When you run `vapor claude`, `vapor codex`, or `vapor agy` directly, Vapor starts with the named provider.

<!-- watch[pool.ranking] -->
Suppose two healthy Claude harnesses qualify for the same model. One has used 35% of its current 5-hour quota and the other has seen no use. By default, `vapord` prefers the first so it can save the second for later. At 90% usage in the 5-hour window, that preference reverses.

<!-- claim[pool.ranking] -->
When comparing harnesses, `vapord` weighs health, quota remaining, time until reset, and active sessions. It uses the weekly window for the quota comparison when available and the 5-hour window otherwise. A missing usage reading alone doesn’t exclude a harness.

<!-- watch[pool.ranking] -->
Set `VAPOR_DRAIN_STRATEGY=spread` when starting `vapord` to remove the preference for harnesses already in use. A [selection hook](#capability-hooks) can suggest a harness within the same provider and tier. It must pass the same eligibility checks.

## Dispatch rules

Create `~/.config/vapor/routing.toml` (or `routing.json`). The daemon reads it for each dispatch, so saving a policy changes the next dispatch without a restart. With the `routing.scoped` switch on, the daemon carries the file into its global settings before each dispatch and places from those, with the same result. [Scoped settings](settings-scopes.md#the-routingscoped-switch)

```toml
max_panes_per_window = 4
default_provider = "claude"

[buckets]
release = ["release", "deploy"]

[[rules]]
project = "my-app"
prompt_contains = ["migration"]
set_window = "database"
set_provider = "codex"
max_panes_per_window = 1
```

<!-- claim[dispatch.placement] -->
`max_panes_per_window` defaults to four panes in a 2×2 grid. Vapor fills the first matching Rex window with room. If every matching window is full, Vapor can reuse a finished session’s pane after Rex confirms that the process exited. Otherwise, Vapor opens another window in the same bucket. In the `database` example, the rule allows one pane per window, so two concurrent sessions use `database` and `database-2`.

<!-- claim[dispatch.placement] -->
Custom buckets run before the built-in `ci`, `ui`, `auth`, and `main` buckets. Vapor tries bucket names in alphabetical order. A keyword made of ASCII letters and digits matches a whole word. Other keywords match substrings. Rules run in file order; the first matching rule applies. All specified matchers must match:

| Matcher | Meaning |
| --- | --- |
| `project` | Case-insensitive exact resolved project name |
| `cwd_prefix` | Working directory prefix, on a `/` path-component boundary |
| `prompt_contains` | Any listed case-insensitive substring; omitted/empty matches all prompts |
| `provider` | Matches `--provider` if supplied, otherwise `default_provider`, or `claude` if neither is set |

A rule can set `set_project`, `set_cwd`, `set_session`, `set_window`, `set_pane`, `set_provider`, and `max_panes_per_window`. Changing `set_project` changes the label. Set `set_cwd` as well to change the working directory. The daemon ignores a directory override if the directory is missing on its host. Labels are sanitized, and pane labels are capped at 28 characters. Placement always uses the live Rex topology and effective pane cap, under the dispatch lock.

<!-- claim[dispatch.provider] -->
With this policy and no routing plugin, the following command requests Claude Code in the `database` window. Omit `--provider claude` and the rule selects Codex for that window.

```sh
vapor dispatch --project my-app --provider claude "Review the migration"
```

The TOML subset supports string/integer keys, single- or double-quoted strings, string arrays, comments, `[buckets]`, and `[[rules]]`. Double-quoted strings support `\"`, `\\`, `\n`, `\r`, and `\t`. Unsupported or duplicate keys are errors. JSON uses the same fields. Policies are limited to 64 KiB. TOML takes precedence when both files exist; a missing or invalid policy falls back to deterministic defaults and an invalid policy emits a warning.

`set_account` and `set_host` are not dispatch-policy fields. Use the harness hook below for subscription preferences. Device eligibility stays governed by harness host pins and the configured fleet setup. Dispatch runs on the daemon's Rex host; these rules do not transfer credentials or launch work on another machine.

## Capability hooks

Place an executable and its manifest in `~/.config/vapor/plugins/<name>/`. For example:

```toml
name = "my-router"
mode = "hook"
capabilities = ["route_dispatch"]
command = ["/absolute/path/to/my-router"]
timeout_secs = 2
max_concurrency = 1
```

Plugins load at daemon startup and again whenever the plugins folder changes; [extensions](extensions.md) describes the folder, the environment a plugin runs in, and the other capabilities. Each invocation receives one JSON object on stdin and returns one JSON object on stdout. A final JSON line after diagnostic lines is also accepted. Hooks are owner-controlled executables: a dispatch hook receives the prompt, harness metadata, and local paths. Do not print credentials or secrets. Output streams are limited to 1 MiB each.

For `route_dispatch`, the request contains `action: "route_dispatch"`, `prompt`, `explicit_project`, `explicit_cwd`, `provider`, `known_projects`, `rex_sessions`, the host’s harnesses, and `default_plan`. See [the request fields](../crates/vapord/src/state.rs) in `RouteDispatchPluginRequest`. The plan describes placement after the rules run. A hook can override one or more fields, as in this reply.

```json
{"window_label":"release","pane_label":"ship","provider":"antigravity"}
```

<!-- claim[dispatch.provider] -->
For the migration example, this reply moves the session to the `release` window. With `--provider claude`, the hook receives `"provider":"claude"` and Vapor starts with Claude Code. Without the flag, the hook receives `"provider":"codex"` from the rule and selects Antigravity.

Other fields are `project`, `cwd`, `session_label`, and `max_panes_per_window`; `session`, `window`, and `pane` are aliases for their label fields. Arbitrary session/window/block IDs and placement objects are not accepted. The daemon sanitizes overrides and recalculates placement from its live snapshot. The deadline is the smaller of the manifest timeout and **1500 ms**, including time waiting for the plugin's concurrency slot.

For `select_account`, declare `capabilities = ["select_account"]`. The request is `{ "action": "select_account", "request": <AcquireLeaseRequest>, "accounts": [...] }`; return:

```json
{"account_id":"claude:work"}
```

The suggestion prefers an eligible harness within the standard provider and tier selection passes. It cannot bypass readiness, host pins, exclusions, image support, frontier limits, or request/policy fallback flags. The ledger rechecks eligibility under its write lock after the hook returns. The deadline, including slot wait, is at most **1000 ms**. An unknown/ineligible harness, invalid JSON, nonzero exit, or timeout falls back to the normal ranking. Dispatch-hook failure similarly keeps the declarative/default plan.

On macOS and Linux, a timed-out or canceled hook stops the invocation's process group, including descendants that keep its pipes open. Cleanup fits within the same deadline. Each output stream is limited to 1 MiB. Successful hooks may start independent services that detach and close their inherited streams.

## Inspect active policy

`GET /v1/routing` reports the selected file, parsed rule and bucket counts, and active capability hooks:

```json
{"config_path":null,"rule_count":0,"bucket_count":0,"route_dispatch_plugin":null,"select_account_plugin":null}
```

The endpoint contains no prompt or credentials. It reports zero rules/buckets when policy parsing fails; the daemon warning explains the failure. For a configured instance:

```sh
curl -fsS http://127.0.0.1:7845/v1/routing
```
