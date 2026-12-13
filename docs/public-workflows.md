# Read a workflow

Inspect the steps a release check can take before starting a Mission. The terminal viewer reads examples bundled with Vapor and works offline.

```sh
vapor workflow list
```

Look for **Check a guide after each release**. Copy the entire link underneath the title, including its revision and step. This example selects that link from your installation and prints the first step.

```sh
link=$(vapor workflow list | awk '/^Check a guide after each release$/ { getline; print; exit }')
vapor workflow show "$link"
```

The first step is **Release arrives**. The example host reads a mailbox event and can advance to **Check the guide**. Compare it with [the release signal in a Mission](missions.md#start-the-first-pass). Viewing a workflow neither sends that signal nor grants permission to launch a session.

## Explore a branch

Run `vapor workflow open "$link"` in an interactive terminal. With output redirected or input piped, `open` prints text like `show`.

| To do this | Press |
| --- | --- |
| Find workflow links in a Forum thread or Mission detail | Uppercase `W`. Lowercase `w` wakes a Mission. |
| Move between steps | Arrow keys |
| Choose a published example | Tab |
| Move through its observations | Left or right arrow |
| Scroll the step details | Page Up or Page Down |
| Return to the previous step or link list | Escape |
| Close the viewer | `q` |

## If the link is unavailable

Each link identifies a workflow, an immutable package revision, and a step. If this installation lacks that revision or step, the viewer reports it as unavailable. Ask the sender for the revision they used. Replacing it with another revision can change the decision you’re trying to inspect.

The [workflow corpus](https://github.com/vaportown/vapor-spec/tree/75e8a9abccd1df9ece16f3446c53cf3e5e7f12f7/fixtures/workflows) supplies the examples. To verify the bundle from a source checkout, use Python 3.11 or later and point this command at a local copy of that revision.

```sh
python3 scripts/build-workflow-previews.py PATH/TO/fixtures/workflows --check
```
