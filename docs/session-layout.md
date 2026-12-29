# Preview session rows before you change them

See which sessions can show a pull request number or check count, and which would lose a model name. Vapor fits the change to the screen in front of you and checks that the same keys, taps, and answers keep their targets.

Try a sample from this checkout. The sample runs without a daemon, account, or graphical desktop.

```sh
cargo build --locked --bin vapor --bin vapord
./target/debug/vapor layout preview checks --size 60x30 --size 92x30 --size 218x60
```

```text
Sample sessions   Default → PR checks
60x30      1 shown · 0 won’t fit · 1 model hidden
           s2   Opus → 2/7
92x30      0 shown · 1 won’t fit · 0 models hidden
218x60     1 shown · 0 won’t fit · 0 models hidden
           s2   space → 2/7
Keys, taps, and answers unchanged. Press Ctrl+O in Vapor to review your rows.
```

At 92 columns, the session grid moves to the right of the prompt. Each title has less room than it had at 60. At 218×60, the card has room for the count beside the title. Try `--size 74x30` to see the count and model together. At 80 columns, two cards share each row and the count has less room. Run the comparison again with `--keep-model` to protect any model names the rows display. With `--search`, the session search has its own layout.

These instructions cover a [source build](../README.md#build-from-source). Run `vapor layout --help` to see whether your installed version has the command. Use `./target/debug/vapor` in place of `vapor` for the local build. A desktop window also needs the matching host and CLI.

## Ask your agent

> Compare PR checks and PR numbers at 60×30 and 218×60 with Vapor’s sample sessions. Repeat with Keep model on. Show which values change, which won’t fit, and whether a key or tap would change targets. Leave my layout alone.

## Try it on your screen

Use `vapor --here` in a terminal, or [open a desktop window](#open-a-desktop-window). For your own sessions, use a running daemon from the same build. You can leave a draft in the prompt.

1. Press Ctrl+O to open **Session rows**. Choose with the arrow keys, the numbered keys, or a click. **1** restores the default. **2** shows passed checks over total checks while they run. **3** shows the pull request number.
2. Read the changes for the visible sessions. A count uses empty space first. It can replace an optional model name. Press M for **Keep model** to allow only empty space. A row without a single matching pull request keeps its usual details.
3. Press Tab to see **Before**, **After**, and the review in turn. In either view, tap a session title or use Up and Down. The last row names the target without opening the session, sending a draft, or answering a request. Esc from either view goes back to the review.
4. From the review, press Enter to apply or Esc to cancel. To undo, press Ctrl+O, choose **Default**, and apply. The preference is local to the machine. Another open screen reads it the next time it starts.

The review follows live changes. If a row changes or you resize, read the updated summary before applying. Vapor ignores Enter and taps for the first 400 ms of a new review. It waits for the session list after a lost update. If the window is too small, enlarge it or press Esc. A change that moves an action is blocked.

If the review shows an example, no visible row would change. Applying can affect later rows. A layout never starts watching a pull request, changes approvals, or requests a merge. If saving fails, the choice lasts for this screen only.

## Open a desktop window

```sh
vapor desktop
```

- **macOS.** [Build and install Vapor.app](mac-app.md) and use the matching CLI. Click **More options** (⋯) and choose **Open window** in the menu bar view or **Menu bar** in the full window. Command+Return moves the running screen between them. The **Layout** button opens the same review as Ctrl+O.
- **Linux.** Run the command in a graphical session with GTK 4, VTE for GTK 4, and PyGObject available to `/usr/bin/python3`. On Ubuntu 24.04, the packages are `python3-gi` and `gir1.2-vte-3.91`. Click **Session rows** to preview or the search icon to find a session. What you copy or cut in the screen, for example with Ctrl+C, goes to the clipboard. Paste it before you close the window, unless your desktop has a clipboard manager. To select text that the screen doesn’t offer, hold Shift while you drag and press Ctrl+Shift+C. Ctrl+Shift+V pastes. After an update, close the window and open it again. The screen in it updates itself, but the window doesn’t.
- **SSH.** Use `vapor --here` to keep the screen in the current terminal. Press Enter to read a session. Ctrl+R needs Rex on the machine running Vapor to open its pane.

The desktop displays the same terminal program and sends it the same input. Resizing changes how many cells fit. No desktop component keeps a second list of sessions.

## Inspect a preview from an agent

```sh
vapor layout list --json
vapor layout show --json
vapor layout preview pull --search --size 218x60 --json
vapor layout preview checks --size 60x30 --keep-model --json
```

`list` returns the choices. `show` reads only the saved choice and `keep_model`. A missing preference means `default`. An unreadable preference returns an error. Choose a layout in the screen to replace it.

`preview` compares fixed sample sessions against `default`, regardless of your saved choice. It reads no personal session data, never applies a layout, and accepts up to 12 sizes from 30×8 to 360×120. Without `--size` it checks six sizes. Use `--keep-model` with `checks` or `pull`.

| Version 1 field | Meaning |
| --- | --- |
| `source`, `applied` | `sample` and `false` for a comparison. |
| `samples[].eligible` | Visible titles with a matching detail. |
| `shown`, `hidden` | How many of those details fit or did not fit. |
| `models_replaced` | How many model names the change would hide. |
| `changes[]` | Sample session ID, zero-based row and column, and the values before and after. A null `before` means free space. `tap_session` identifies the session that would receive a tap at those coordinates. |
| `behavior_unchanged` | The two frames match after reversing the allowed label edits, including action targets, focus, and coordinates. |

A successful comparison exits 0. Exit 1 blocks a change that failed the behavior check. Invalid requests and unreadable preferences return `ok: false` and exit 2 in JSON mode. The person reviews their live rows and applies the choice in Vapor.
