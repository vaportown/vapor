# Choose a client and a Rex window for a session

Suppose you want a second opinion on a database migration. You usually send migrations to Codex, but this time you want Claude Code to read the change. From your project folder, you can keep the same window rule and choose the client for one dispatch.

```sh
vapor dispatch --project my-app --provider claude "Review the migration"
```

<!-- claim[dispatch.provider] -->
This starts work through Rex. Use the project on the execution host and check `vapor pool status` for an eligible harness first. With the policy below, Vapor requests Claude Code in the `database` window. Leave out `--provider claude` and it requests Codex there.

<!-- claim[dispatch.provider] -->
For `vapor dispatch`, `--provider` selects the first client even when a matching rule and a plugin name other providers. Both can change where Rex opens the session.

<!-- claim[dispatch.provider] -->
Without `--provider`, the first matching rule can replace `default_provider` with `set_provider`. A `route_dispatch` hook can replace either choice. If none of these names a provider, Vapor uses your model preferences.

## Dispatch rules

The daemon reads `~/.config/vapor/routing.toml` or `routing.json` for each dispatch. Save a change to use it on the next one. With [versioned routing](settings-scopes.md#the-routingscoped-switch) enabled, the daemon records the file in its global settings and reads the same rules from that definition.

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

Here's how three dispatches use this file. Each starts with empty windows in `my-app` and no routing plugin.

| Prompt | Client flag | First client | Rex window | Why |
| --- | --- | --- | --- | --- |
| Review the migration | Omitted | Codex | `database` | The project and prompt match the rule |
| Review the migration | `--provider claude` | Claude Code | `database` | The flag wins for the client. The rule places the pane |
| Review the release | Omitted | Claude Code | `release` | The custom bucket catches `release` before the built-in `ci` bucket. The provider comes from the file default |

<!-- claim[dispatch.placement] -->
The migration rule allows one pane per window. If the first review is running when you request the second, look for `database-2`. With the default limit of four, Rex splits the second pane to the right of the first, the third below the first, and the fourth below the second. Vapor fills the earliest window with space. If all are full, it can reuse a pane from a dispatched session once Rex confirms its process has exited.

### Which rule matches?

Vapor checks rules in file order and stops at the first one whose conditions all match.

| Matcher | How Vapor tests it |
| --- | --- |
| `project` | Match the entire resolved project name, ignoring ASCII case |
| `cwd_prefix` | Match a directory or a descendant. `/src/app` matches `/src/app/db` and excludes `/src/apple` |
| `prompt_contains` | Find any listed substring, ignoring ASCII case. An empty or omitted list accepts any prompt |
| `provider` | Look at `--provider`, then `default_provider`, then `claude`, before applying the rule |

<!-- watch[dispatch.provider] -->
That last test can match `claude` even when you left the client choice open. Without a flag, a configured default, or a provider chosen by a rule or hook, Vapor classifies the work as taste, complex, or routine and checks your model preferences against eligible harnesses. A rule that only sets the window leaves that choice open.

Run `vapor routing preview taste` from the project to inspect one class. Use `vapor routing setup` to change the order. [Mission passes](missions.md#choose-the-model) use the class in the brief or checkpoint. Starting `vapor claude`, `vapor codex`, or `vapor agy` directly selects the named provider and uses the usual harness and tier policy.

### Where the pane goes

<!-- watch[dispatch.panel] -->
For prompts you send from [Sessions in a local Rex pane](../README.md#rex-session-dispatch-and-routingtoml), Vapor tries the tab that holds the list first. Use `set_window` or `max_panes_per_window` to choose the placement yourself.

<!-- claim[dispatch.placement] -->
A bucket groups prompts into windows. Vapor checks custom buckets in order by name before trying `ci`, `ui`, `auth`, and the fallback `main`. A keyword made of ASCII letters and digits matches a whole token, so `deploy` skips `deployment`. A phrase or a keyword containing punctuation matches a substring. A rule can replace the bucket with `set_window`.

A rule can set `set_project`, `set_cwd`, `set_session`, `set_window`, `set_pane`, `set_provider`, and `max_panes_per_window`. To run in a different directory, set `set_cwd` as well as the project label. The daemon ignores a directory it cannot find on its host. Vapor sanitizes labels, limits pane labels to 28 characters, and checks the live window layout and pane limit under the dispatch lock.

A rule cannot send work or credentials to another machine. Host pins and fleet configuration constrain where a harness can run. Use the [harness hook](#prefer-one-harness) to request a subscription. The policy parser rejects `set_account` and `set_host`.

### File format and errors

Keep the file within 64 KiB. JSON uses the same fields. The TOML subset accepts string and integer values, string arrays, comments, `[buckets]`, and `[[rules]]`. Quote strings with single or double quotes. In double quotes, you can write `\"`, `\\`, `\n`, `\r`, and `\t`. Unknown or duplicate keys are errors in TOML.

If both files exist, Vapor reads TOML. An invalid file causes a warning and a return to built-in defaults. A valid JSON file alongside broken TOML won't take over. With neither file present, Vapor uses the defaults without a warning.

## Capability hooks

Use a hook for decisions that depend on information outside the policy file. For example, a release manager might want to group all reviews in one window during a release. A `route_dispatch` hook can change the window even when a caller pins the client.

Install only code you trust. A dispatch hook sees prompts, local paths, and harness metadata. Keep secrets out of its output and logs. Save the manifest as `~/.config/vapor/plugins/my-router/plugin.toml` and point `command` at your executable.

```toml
name = "my-router"
mode = "hook"
capabilities = ["route_dispatch"]
command = ["/absolute/path/to/my-router"]
timeout_secs = 2
max_concurrency = 1
```

Vapor loads plugins at startup and when the plugins folder changes. See [how a plugin runs](extensions.md#how-a-plugin-runs) for the environment. Read one JSON object on stdin. Write one JSON object on stdout. The daemon also accepts a final JSON line after diagnostic lines.

### Move the review to a release window

The [`route_dispatch` request](../crates/vapord/src/state.rs) carries `action`, `prompt`, `explicit_project`, `explicit_cwd`, `provider`, `known_projects`, `rex_sessions`, `accounts` (the harnesses), and `default_plan`. The plan includes the rule's placement. With `--provider claude`, the request's `provider` is `claude`. Suppose the hook replies with this line.

```json
{"window_label":"release","pane_label":"ship","provider":"antigravity"}
```

<!-- watch[dispatch.provider] -->
Without the flag, the hook receives `"provider":"codex"` for the migration. Run the same three cases with this hook and an empty window each time.

| Prompt | Client flag | First client | Rex window |
| --- | --- | --- | --- |
| Review the migration | Omitted | Antigravity | `release` |
| Review the migration | `--provider claude` | Claude Code | `release` |
| Review the release | Omitted | Antigravity | `release` |

Return only fields you want to change. A hook can also supply `project`, `cwd`, `session_label`, or `max_panes_per_window`. Use `session`, `window`, and `pane` as aliases for the corresponding labels. Vapor takes labels, sanitizes them, and computes placement from the live layout. The hook cannot choose arbitrary Rex IDs or supply a placement object.

<!-- watch[dispatch.placement] -->
The manifest gives the plugin two seconds, but Vapor caps routing at **1,500 ms**, including time waiting for a concurrency slot. A shorter manifest timeout applies. If the hook fails, the dispatch keeps its plan.

### Prefer one harness

Declare `capabilities = ["select_account"]` to suggest which eligible harness to use. The request contains `action` set to the capability name, `request` (an `AcquireLeaseRequest`), and `accounts` (the harnesses). Return a harness ID.

```json
{"account_id":"claude:work"}
```

Vapor considers the suggestion within each provider and tier pass. The ledger checks readiness, host pins, exclusions, image support, frontier limits, and fallback permissions under its write lock. For example, a hook that always returns `claude:work` cannot make a held harness eligible.

<!-- watch[pool.ranking] -->
This hook has at most **1,000 ms**, including the wait for a slot. An unknown or ineligible ID, invalid JSON, a nonzero exit, or a timeout sends the choice back to normal ranking.

<!-- claim[plugin.output] -->
Each output stream has a 1 MiB limit. On macOS and Linux, a timeout or cancellation stops the invocation's process group, including descendants holding its pipes open. Cleanup shares the same deadline. A successful invocation can leave a service running if it detaches and closes its inherited streams.

## How Vapor chooses a harness

Run `vapor pool status` to see which harnesses are ready and how many sessions each one has. When you run `vapor claude`, `vapor codex`, or `vapor agy` directly, Vapor starts with the named provider.

<!-- watch[pool.ranking] -->
Suppose two healthy Claude harnesses qualify for the same model. One has used 35% of its current 5-hour quota and the other has seen no use. By default, `vapord` prefers the first so it can save the second for later. At 90% usage in the 5-hour window, that preference reverses.

<!-- claim[pool.ranking] -->
When comparing harnesses, `vapord` weighs health, quota remaining, time until reset, and active sessions. It uses the weekly window for the quota comparison when available and the 5-hour window otherwise. A missing usage reading alone doesn’t exclude a harness.

<!-- watch[pool.ranking] -->
Set `VAPOR_DRAIN_STRATEGY=spread` when starting `vapord` to remove the preference for harnesses already in use. A [selection hook](#prefer-one-harness) can suggest a harness within the same provider and tier. It must pass the same eligibility checks.

## Inspect active policy

If the review opens in `main`, check which file the daemon read on the execution host.

```sh
curl -fsS http://127.0.0.1:7845/v1/routing
```

With the example policy, expect `rule_count` and `bucket_count` to be `1`. With the hook installed, also look for `"route_dispatch_plugin":"my-router"`. A host with no policy file or routing hooks returns this response.

```json
{"config_path":null,"rule_count":0,"bucket_count":0,"route_dispatch_plugin":null,"select_account_plugin":null}
```

A path with zero rules and buckets can mean a parse error. Read the daemon warning for the cause. The endpoint leaves out prompts and credentials. If Rex opened the expected window but the pane says `No eligible harness`, check `vapor pool status` for that provider. Placement can succeed before a client starts.

To exercise the rule and hook paths from a Vapor checkout with a test Rex client, run the two daemon tests together.

```sh
cargo test -p vapord --test daemon_api -- \
  declarative_routing_toml_overrides_window_pane_and_provider \
  route_dispatch_hook_plugin_overrides_routing_and_is_reported_by_routing_endpoint
```
