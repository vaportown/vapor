# Write a Vapor plugin

A session reaches its limit. Did Vapor find another subscription? A hook can log `limit_hit` when the limit arrives and `handoff_committed` when Vapor changes harnesses.

On the host running `vapord`, check whether the name `quota-note` is free.

```sh
vapor plugin ls
```

If you find that name, choose another for the commands and paths below. Run `new` once. It creates `plugin.toml` and an executable `run.sh` in `~/.config/vapor/plugins/quota-note/`.

```sh
vapor plugin new quota-note --events limit_hit,handoff_committed
vapor plugin reload
vapor plugin ls
```

Look for a row like this among your plugins.

```text
NAME          MODE   ENABLED   EVENTS                        CAPABILITIES
quota-note    hook   yes       limit_hit,handoff_committed   -
```

## Test the script and the two events

Read the generated script before running it. By default, native plugins run with your permissions. The test sends a [snapshot of the host’s pool](../crates/vapord/src/state.rs) to the script, even when the plugin listens for other events. Use a script you trust.

```sh
vapor plugin test quota-note
tail -n 1 ~/.config/vapor/plugins/quota-note/events.log
```

With the generated script, look for a successful exit and a line ending in `snapshot - -`. That tells you the daemon could launch the script and the script could write its log. You haven’t tested either subscription event yet.

Try the script with two event names in a temporary directory. This exercise uses the generated script’s environment variables. It leaves the plugin’s log and the daemon’s event history alone.

```sh
(
  set -eu
  script="$HOME/.config/vapor/plugins/quota-note/run.sh"
  work=$(mktemp -d)
  cd "$work"
  for name in limit_hit handoff_committed
  do
    printf '%s\n' '{}' | env -i PATH=/usr/bin:/bin VAPOR_EVENT="$name" "$script"
  done
  cat events.log
)
```

You should see a timestamp followed by `limit_hit - -`, then a second line ending in `handoff_committed - -`. The empty JSON object is enough for this script because it reads the event name from `VAPOR_EVENT`. A script that parses the payload needs a matching JSON fixture.

When `vapord` reports `handoff_committed`, a hook can announce the change of harness. The replacement may have an unsent prompt in the editor. Check the session for a response before announcing that work resumed. For counts across sessions, see [how Vapor confirms a continuation](health.md#did-the-session-continue).

Edit `run.sh` in place. Each invocation starts a new process, so your next test picks up the change. Vapor watches plugin directories and manifests and usually reloads them within one to two seconds. Run `vapor plugin reload` to request a reread before testing. If a hook fails, check its last error with `vapor plugin ls`.

## Choose where the code should run

| What you need | Where it belongs |
| --- | --- |
| Run a script after Vapor sees a session change | An [event hook](#events), like the one above |
| Choose a name or route before Vapor proceeds | A [capability](#capabilities) that returns an answer on standard output |
| Match a recorded event and inspect each firing | A [trigger](triggers.md) attached to the host’s [event log](events.md) |
| Act on a Claude Code tool call inside a session | A [Claude Code hook](https://code.claude.com/docs/en/hooks) |
| Add a page or an action to the workspace | A [signed package](#install-a-signed-workspace-package) with permissions approved on that device |

## The manifest

The generated `plugin.toml` selects the two events. The expanded example below spells out the defaults for a hook. You can also supply `plugin.json` with the same fields.

```toml
name = "quota-note"
command = ["./run.sh"]
mode = "hook"
events = ["limit_hit", "handoff_committed"]
capabilities = []
timeout_secs = 60
max_concurrency = 1
enabled = true
```

Give the plugin a name and a command. A path starting with `./` resolves inside the plugin folder. A bare command name uses `PATH`. The daemon runs `hook` plugins. It accepts `worker` and `mcp` as metadata but doesn’t start either mode.

### Confining a native helper

Set `sandbox = "read-only"` for a single-process helper that reads its package, system executables, and runtime libraries. Set `sandbox = "private-data"` to also allow writes inside the package's `data/` directory. Vapor passes the event over stdin and exposes the documented request variables and a system `PATH`. Both policies block network access and spawning child processes while enforcing the configured timeout and output limit.

macOS applies a Seatbelt profile. Linux on x86-64 or ARM64 requires Landlock ABI 3 or later and seccomp. If the requested sandbox is unavailable, the host fails the invocation before running the plugin. To opt in, add the `sandbox` field to the manifest.

## How a plugin runs

Vapor starts the program in its plugin directory. Stdin carries one line of JSON with the event or request. A shell hook that needs only the event name or a few session fields can use environment variables.

| Variable | Meaning |
| --- | --- |
| `VAPOR_EVENT` | The event or capability that started the run, such as `limit_hit` |
| `VAPOR_PLUGIN_DIR` | The plugin's folder |
| `VAPOR_PLUGIN_NAME` | The plugin's name |
| `VAPOR_DAEMON_URL` | Where the Vapor service listens. Commands such as `vapor sessions` use the same service inside a plugin. |
| `VAPOR_TASK_ID`, `VAPOR_TASK_TITLE` | The session record ID and title for record updates, lifecycle changes, and naming requests |
| `VAPOR_TASK_PROMPT`, `VAPOR_TASK_CWD` | Initial prompt and working directory for the session |
| `VAPOR_TASK_STATE` | One of `launching`, `working`, `waiting`, `idle`, `exited`, or `failed` |
| `VAPOR_TASK_PROJECT`, `VAPOR_TASK_PROVIDER`, `VAPOR_TASK_HEADLINE` | Project, provider, and session headline |
| `VAPOR_TRANSITION` | What changed in the session. See [events](#events) below. |
| `VAPOR_TERMINAL_TITLE` | The last window title without its status glyph, for lifecycle and naming runs |
| `VAPOR_NAME_REASON` | Why `name_task` ran (`created`, `terminal_title`, or `idle`) |

Vapor strips null characters from session text fields in the environment and truncates them at a UTF-8 boundary within 4,096 bytes. Read stdin when you need the full prompt.

<!-- claim[plugin.output] -->
A plugin can receive prompts, folders, and harness names. Treat its logs as you would a session transcript. Each output stream has a 1 MiB limit. On timeout Vapor stops the invocation and its process group on macOS and Linux.

## Events

Event plugins run asynchronously. Vapor ignores their stdout. If a plugin exits with a nonzero status or exceeds its timeout, check `vapor plugin ls` for the error.

| Event | When to use it |
| --- | --- |
| `task_lifecycle` | React to a change such as a session waiting for you or finishing a turn |
| `task_updated`, `task_removed` | Follow each change to a session record or its removal, including updates between lifecycle transitions |
| `session_started`, `session_ended` | Observe the beginning or end of a wrapped session |
| `limit_hit`, `handoff_committed` | Distinguish reaching a usage limit from switching to another harness |
| `native_session_copied` | Identify [which copy of a native session](events.md#which-copy-did-the-session-use) the client followed |
| `approval_updated` | Record a change to an approval request |
| `reset_eligible` | Learn when a harness has a reset to claim |
| `lease_acquired`, `lease_released` | Count when a session takes and returns a harness lease |
| `account_updated`, `usage_observed`, `snapshot` | Track changes to a harness, usage readings, or a pool snapshot |
| `*` | Subscribe to all plugin events |

For example, a session can move from working to idle. A lifecycle hook can run twice for that update, once for `state_changed` and once for `idle`. To count completed turns, filter on `VAPOR_TRANSITION=idle`. The other transitions are `created`, `needs_you`, `exited`, and `renamed`.

The lifecycle payload includes `event`, `transition`, `task` (the session record), `previous_state`, `previous_title`, and `terminal_title`. The daemon folds raw status and title reports into local state. To follow activity through a hook, subscribe to the lifecycle or record changes.

## Capabilities

A capability answers a question before Vapor proceeds. The first enabled hook declaring the capability handles the request. Read one JSON object from stdin and write the reply to stdout. The shorter of the manifest timeout and the capability deadline applies.

| Capability | Reply | Deadline | If the invocation fails |
| --- | --- | --- | --- |
| `name_task` | `{"title":"Review the migration"}` or the first nonempty line of text. Empty output or `{}` keeps the name | 10 s | Use the built-in namer |
| `route_dispatch` | [Placement or provider preferences](programmable-routing.md#move-the-review-to-a-release-window) | 1.5 s | Keep the plan from dispatch rules |
| `select_account` | [An eligible harness ID](programmable-routing.md#prefer-one-harness) | 1 s | Use the usual ranking |
| `claim_reset:<provider>` | A result such as `{"status":"not_offered"}` | Manifest timeout | A failed call returns `not_claimed` with a reason |

A reset hook that submits a claim can return `submitted`. Vapor requests another usage reading. Wait for confirmation before treating the harness as ready.

### Naming sessions

Vapor names sessions automatically. The local Sessions view uses the latest verified chapter title. Until a chapter is available, it shows the session's topic, the opening words of the prompt, or the working directory for an interactive session.

The `name_task` capability supplies that fallback when a session starts, the client changes the terminal title, or a turn finishes. The built-in namer (`builtin:session-namer`) strips status glyphs, client names, and directory prefixes. Vapor updates the matching Rex pane label at most once every few seconds per session. Private chapter text stays outside the plugin request.

A naming request carries `action`, `reason`, the session record, and `signals`. Look under `signals` for `terminal_title`, `prompt`, `cwd`, `headline`, and `state`.

### Change the built-in session namer

Run `vapor plugin ls` to find `builtin:session-namer`. If you want to replace it, create an editable copy.

```sh
vapor plugin eject session-namer
```

Edit `~/.config/vapor/plugins/session-namer/name.sh`. When Vapor loads the replacement, `vapor plugin ls` marks the built-in as `replaced`. To restore the built-in, move the replacement out of the plugins directory and reload. The eject command refuses to overwrite a directory unless you pass `--force`.

## Examples

The [example plugins](../examples/plugins) include a desktop notification, a project prefix for session names, and a dated session journal. To write a separate namer, start with `vapor plugin new namer --capability name_task`. Use one namer at a time.

This script prints a title only when the client supplies one. With no title it exits successfully and leaves the name alone.

```sh
#!/bin/sh
if [ -n "$VAPOR_TERMINAL_TITLE" ]; then
  printf '%s\n' "${VAPOR_TASK_PROJECT:+$VAPOR_TASK_PROJECT: }$VAPOR_TERMINAL_TITLE"
fi
```

## Over HTTP, UI slots, and signed packages

These three plugin routes run on the host. Cloud Relay does not forward them.

| Route | Result |
| --- | --- |
| `GET /v1/plugins` | Plugins and built-ins, including `builtin`, `enabled`, `last_error`, and `last_run_secs` |
| `POST /v1/plugins/reload` | Reread the plugin directory |
| `POST /v1/plugins/{name}/test` | Invoke one plugin with a sample event |

A lens with `session.detail.footer` can add a summary under the selected session. With `composer.text_transforms` it can offer `ActionButton` nodes for `composer.trim`, `composer.quote`, and `composer.bullets`. The terminal shows the corresponding **F3**, **F4**, or **F5** shortcut. Choosing an action edits the draft. Use the usual send action when you're ready.

A page or slot that also has the `web.surface` grant can return an `isolated_web_surface` with a title, HTML, and `height_pt`. The runtime binds the document to its publisher and limits the title to 160 UTF-8 bytes, the HTML to 32 KiB, and the height to 64 through 600 points. Apple clients use a temporary custom scheme with networking disabled. The terminal displays the title.

### Harness, project, and Forum post facets

Use a facet to associate a value such as a color with one entity. Snapshots expose these values in an optional `facets` map. Choose the entity before writing to `/v1/facets/{kind}/{id}?namespace=example%2Fcolor`.

| Kind | ID |
| --- | --- |
| `account` | Harness ID |
| `forum_post` | Forum post ID |
| `project` | Opaque `facet_id` returned by `/v1/projects`. Checkouts under `$HOME` keep their identity across machines with the same relative path |

Use `GET` to read the entry. A missing entry returns 404. Send `PATCH` with `{"value":{"color":"purple"}}` to replace it or `{"value":null}` to remove it. A successful write returns 204. Authenticated host routes accept an optional `host_id`.

Each namespace has a separate last-write clock and outbox entry. Updating a facet leaves a Forum post's body intact. Sync carries the entity key, namespace, and value. It omits harness settings, configuration folders, and filesystem paths. Before sending or applying an update, the sync worker verifies the relay's binding to the signed-in identity.

### Review a built-in package before signing

From the repository root, preview the authored source, requested permissions, and digest for a proposed version. The preview reads one declared file. It leaves local Field records, view settings, and grants on the host.

```sh
python3 scripts/verify-plugin-registry.py --preview --package @vapor/forum --version 1.0.0
```

Inspect the named source for private text, including example content. A reviewer can pass the returned `payload_sha256` to `--reviewed-sha256` when signing that package. A different version, source, or permission set invalidates the review. The payload digest covers the signing input. The registry also hashes the entire signed file.

Vapor rechecks queued packages before sending them. If an earlier build accepted an undeclared permission field, the original bytes stay on that host. Other packages can sync. Review and sign a replacement with the declared fields to share that package.

### Install a signed workspace package

Run `vapor plugin registry list`. Choose an ID, version, and SHA-256 digest from the same entry. The version, publisher, and digest identify one immutable bundle.

```text
vapor plugin registry preview <id> <version> <sha256>
vapor plugin registry install <id> <version> <sha256> <approval-token> --approve
```

Read the preview before installing. It lists the capabilities and permissions requested on this device. Use the approval token from that preview only if you agree to the grants. The token reflects the current grants. Clients verify the digest, Ed25519 signature, declared permissions, and pinned publisher against `https://registry.vapor.town/index.json`.

With sync enabled, each paired device gets an offer and can approve its own copy. Clients can download the bundle from `GET /v1/registry/blobs/<sha256>.vpkg` or the public registry.

To verify the bundles in a Vapor checkout, run the registry check from the repository root. It verifies package identities, digests, and signatures without installing a plugin.

```sh
python3 scripts/verify-plugin-registry.py
```

For a detached signature, place `blobs/<sha256>.vpkg.minisig` beside its bundle. With `registry/publisher.minisign.pub` from the repository and the two files in the same directory, run `minisign -V -H -p publisher.minisign.pub -m <sha256>.vpkg`.

### Open an approved workspace page

In `vapor tui`, press **4** for Plugins, select a page with **j/k**, open it with **Enter**, and return to the catalog with **Esc**. Refreshing the catalog removes uninstalled pages, while lifecycle hook plugins stay listed below workspace pages. On a paired relay, select a host session first or set `VAPOR_HOST_ID` so the catalog and opened page target the same host.

When only a few shortcuts fit, press **?** or **F1** in the workspace. Scroll the guide with the wheel or **PgUp** and **PgDn**. Press **Esc** to return to the same page. The last section shows whether the terminal uses Kitty graphics or Unicode.

Run `NO_COLOR=1 vapor tui` to use your terminal’s default colors. The selected Pool row and scroll thumb use reverse video. Canvas previews use shaded characters. Press **g** in the workspace to toggle Kitty images. Use `vapor tui --no-graphics` to keep colored text and Unicode previews on a terminal without Kitty support.

Native clients discover pages with `GET /v1/ui/pages`. Each entry has an `id`, `title`, and `plugin_id` and requires a local `workspace.pages` grant. To render one, clients use `GET /v1/ui/pages/{id}`. The plugin receives `{"page_id":"<id>"}` and returns a `ViewNode`. Cloud Relay exposes these routes under `/api/relay` with `host_id`.

The reserved `forum` page can render a private snapshot for the bundled Forum or a signed personal fork with the local `@vapor/forum` read grant.

Use the mouse to select sessions or pages, scroll, open a session menu with a right-click, or go back from a compact detail view. On a verified Mac loopback or selected paired host, the terminal offers **Open in Vapor** for isolated web pages. The signed catalog supplies the destination.
