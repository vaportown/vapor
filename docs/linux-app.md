# Vapor for Linux

Run `vapor desktop` in a graphical session. The window uses GTK 4, VTE for GTK 4, and PyGObject with `/usr/bin/python3`. On Ubuntu 24.04, install `python3-gi` and `gir1.2-vte-3.91`.

Vapor uses your desktop fonts. If you see boxes in place of Chinese, Japanese, or Korean text or emoji, install fonts for those characters and reopen Vapor. On Ubuntu the packages are `fonts-noto-cjk` and `fonts-noto-color-emoji`.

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

Use **Back** and **Forward** to return to a session, request, mission or worker without losing your prompt. Vapor remembers the first visible line where possible. It skips sessions outside the current filter and requests that have changed. History clears when you return to the terminal or the connection resets.

In a wide window, use the buttons at the top to change sections or switch between **Latest answer** and **Activity**. At any width, press Ctrl+K to open **Go to**. Type a section name or part of a title or folder from the current results. Use the arrow keys to choose a row and press Return to open it.

| To | Press |
| --- | --- |
| Go Back or Forward | Alt+Left or Alt+Right |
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

Choose **Inspect link…** under a reply or progress update to see the full web address, including the part after a question mark or #. **Copy link** leaves your browser closed. After you read the address, **Open in browser** hands it to your browser once. Choose **Done** to return to your draft.

Choose **Check status** to look up a pending reply. **Withdraw** lets you review a request to remove the reply from the queue. If the session has already taken it, the message may still go through. A confirmed withdrawal restores the draft for editing.

For an unconfirmed delivery, check the conversation in Rex first. **New reply** shows the text before you decide whether to stop tracking it and clear this local copy. Neither checking status nor starting fresh sends the old message again.

When two sessions have the same title, look under it for the folder or branch. To compare a reply with other work, open **Latest answer** or **Activity** and press Ctrl+Shift+P when available. The second window keeps a read-only copy of the text you opened. Its status follows the original session. Press the shortcut in the main window again to replace the copy.

While writing a reply or reviewing a message, Ctrl+F and the Find button search the reader too. Press Esc once to close Find. The session search stays in place.

Return adds a line in the prompt. Choose **Review prompt** to check the destination and full draft. If Vapor offers **Review in terminal**, finish there.

In **Needs you**, use **Select request** beside a heading to bring it to the top. The **Requests** list also lets you search. Choose **Review answer** to see the options. Select or remove answers beside the text. When you can write your own, review the text before sending. Only **Send answer** submits the response.

For a permission, choose **Review permission** when available. Check the sender and full request. Select a decision and check whether it also applies to future requests. **Send decision** becomes available after you’ve seen the complete review. Choosing another option starts the review again. **Cancel** leaves the request open. Some clients require you to finish in **Terminal**.

After you send, wait for confirmation from Home. If the connection drops and the result is unclear, check **Needs you** or **Sessions** before trying again. Vapor keeps the prompt separate from the answer.

## Return to a closed session

Search for words you remember from the session, then select a result. For a closed personal session, choose **Review reopening…**. Check the folder and the session name. If no settings were saved, the review says that Vapor will use your current settings. Choose **Cancel** to return to the search or **Open in Rex** to continue.

If there’s no conversation to resume, Vapor can restore the original request to an empty prompt. It won’t send it. If you’re already writing, your draft stays in place. If reopening is unconfirmed, check Rex before you try again.

## Check a reading or sign in

Open **Usage** and check the time next to the login. **Review refresh** lets you check which login you selected. Choose **Read again** to ask local clients for new readings. They may contact their services. After **Usage check finished**, check the time again. A client can still show an old reading.

If you see **Review sign-in**, check the login, choose **Open sign-in** and finish in the Rex pane. **Open private sign-in** uses a separate Antigravity folder and keeps the shared sign-in available. Return to **Usage** to check the result. If the connection drops, look for the pane before you try again.

Choose **Cancel** to go back without changing anything. If the login or reading changes while you’re reviewing it, open the review again. For account changes such as sharing or removal, use **Terminal**.

## Choose your defaults

When **Vapor defaults** opens, read the descriptions and select a change next to a choice. You can also open **Change a default** to find a choice by name. The review updates after each change. Read through the revised list and choose **Save defaults** once, or choose **Later** to return to the prompt without saving.

Use **Terminal** for other setup steps such as signing in, setting up Rex, or downloading a local model. If the window can’t show the list, Home continues setup in the terminal.

## Review a setting

Open **Go to** and choose **Settings**. Select the review link next to a switch to compare the current value with the proposed one. Read what will change, then choose **Turn on**, **Turn off**, or **Cancel**. The change applies to open sessions too. A fixed switch shows why you can’t edit it. Use **Terminal** to change the default model later.

## Use the terminal

In the terminal view, hold Shift while dragging to select text, then press Ctrl+Shift+C to copy. Ctrl+Shift+V pastes. Over SSH, use `vapor --here` to open the screen in your current terminal.
