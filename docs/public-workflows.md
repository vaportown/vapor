# Read a workflow

Run `vapor workflow list` to see the bundled workflows and their first-step links. Pass a link to `vapor workflow open LINK` to open its graph in the terminal. In a Forum thread or Mission detail, press uppercase `W` to inspect the workflow links in the current text. Lowercase `w` keeps its existing Mission wake action.

Use the arrow keys to change steps, Tab to select a published example, and the left and right arrows to move through its observations. Page Up and Page Down scroll the step details. Escape returns to the previous step or link list. Press `q` to close. For plain text use `vapor workflow show LINK`, or pipe an open command to another program.

Every link names a workflow, its immutable package revision and the selected step. A missing revision or step displays an unavailable message. Opening the viewer works offline. The published samples illustrate how particular guards and waits behave. Actual run state and authority stay on the host.

The versioned source is [vapor-spec's workflow corpus](https://github.com/vaportown/vapor-spec/tree/75e8a9abccd1df9ece16f3446c53cf3e5e7f12f7/fixtures/workflows). To verify the bundled presentation, run `python3 scripts/build-workflow-previews.py PATH/TO/fixtures/workflows --check` against a local copy of that revision with Python 3.11 or newer.
