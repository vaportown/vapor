# Vapor for Linux

Run `vapor desktop` in a graphical session. The window uses GTK 4, VTE for GTK 4, and PyGObject with `/usr/bin/python3`. On Ubuntu 24.04, install `python3-gi` and `gir1.2-vte-3.91`.

## Ask your agent

> Check whether this Linux machine has Vapor’s native overview, GTK 4, and VTE for GTK 4. Tell me what’s missing and how to add Vapor to Applications.

## Open Vapor from Applications

Check which copy of Vapor you’re using before adding it to the menu.

```sh
command -v vapor
vapor desktop --protocol
```

A result of `1` means this build includes the overview. A result of `0` means the window opens the terminal view. You can [build the overview from source](../README.md#open-the-desktop-window).

To add Vapor to Applications for your account, run this once in your own terminal.

```sh
vapor desktop --install-launcher
```

Search Applications for **Vapor**. Open it and pin it to your favorites if your desktop supports that. Opening Vapor again brings the existing window forward. After an update, close and reopen the window to use the new controls.

The launcher follows updates from the Vapor installer. If you add a local build, keep its executable in the same place. The launcher works without a shell profile.

The command adds two files under `$XDG_DATA_HOME`, which defaults to `~/.local/share`. It leaves existing files alone. To remove the shortcut, check these files and delete the ones Vapor added.

- `applications/town.vapor.Desktop.desktop`
- `icons/hicolor/scalable/apps/town.vapor.Desktop.svg`

## Work in the overview

In a wide window, use the buttons at the top to change sections or switch between **Latest answer** and **Activity**. At any width, press Ctrl+K to open **Go to**. Type a section name or part of a title or folder from the current results. Use the arrow keys to choose a row and press Return to open it.

| To | Press |
| --- | --- |
| Find a session and read the first result | Ctrl+F, type a query, then Return |
| Filter sessions by status | Ctrl+Shift+F |
| Find text in the reader | Ctrl+Alt+F |
| Go to the next or previous match | Ctrl+G or Ctrl+Shift+G |
| Show or hide the sidebar | Ctrl+Shift+S |
| Make text larger or smaller | Ctrl+Plus or Ctrl+Minus |
| Focus the prompt | Ctrl+L |
| Reply to the selected session | Ctrl+R |
| Return to the new session draft | Ctrl+N |
| Copy or paste in a text field | Ctrl+C or Ctrl+V |
| Undo or redo a prompt edit | Ctrl+Z or Ctrl+Shift+Z |
| Copy a whole paragraph | Select part of it and press Ctrl+Alt+C |

While writing a reply or reviewing a message, Ctrl+F and the Find button search the reader too. Press Esc once to close Find. The session search stays in place.

Return adds a line in the prompt. Choose **Review prompt** to check the destination and full draft. In **Needs you**, choose **Requests** to switch questions. If Vapor offers **Review in terminal**, finish there.

## Use the terminal

In the terminal view, hold Shift while dragging to select text, then press Ctrl+Shift+C to copy. Ctrl+Shift+V pastes. Over SSH, use `vapor --here` to open the screen in your current terminal.
