# Vapor for macOS

Open Vapor from Finder, Spotlight, or the menu bar. Press Command+Tab to switch back to your draft. If you close the window, click Vapor in the Dock to open it again.

```sh
vapor desktop
```

Use this checkout’s app and CLI together. From your terminal, `vapor desktop` opens the same window in `/Applications/Vapor.app`.

## Ask your agent

> Check whether Vapor.app and the CLI both support the desktop window. Tell me which version you found. Leave my running sessions and installed app alone. Show me how to build the matching pair and switch between the menu bar and window.

## Build and install

The [signed app](https://vapor.town/docs/mac-app) and the native overview require Apple silicon and macOS 15 or later. A local terminal-only build can run on macOS 14. Rex requires macOS 15 or later.

On an Apple silicon Mac with Rust and Xcode Command Line Tools, build the app and its matching CLI, daemon, plugin host, and Trail helper together.

```sh
bash scripts/build-mac-app.sh
```

That command builds the terminal view with the Rust toolchain. To add the native overview, put Blood 0.0.30 on your path, fetch the locked packages, and enable the desktop feature.

```sh
(cd blood/policy && blood pkg fetch)
VAPOR_BLOOD_DESKTOP=1 bash scripts/build-mac-app.sh
./target/Vapor.app/Contents/Helpers/vapor desktop --protocol
```

A result of `1` means the runtime can show the overview. A result of `0` means the window uses the terminal view. An older runtime can still open that view.

Open the app from Applications. If Vapor can’t find Rex, choose **Install Rex** to download it from Superlogical. Vapor verifies the disk image and the app before copying it to Applications. Choose **Later** to open the Vapor screen without installing Rex. Vapor remembers that choice until you quit. From the screen, set up the service, choose a client, sign in or use a login on this Mac, and start a session.

For development, pass `--app-only` to use a separate CLI from your path or `~/.local/bin`. To override the bundled CLI for one launch, quit any other copy of the app and run

```sh
VAPOR_BIN="$PWD/target/debug/vapor" ./target/Vapor.app/Contents/MacOS/Vapor --window
```

The script compiles `macos/VaporApp`, verifies the pinned checksums for `libghostty-vt` and Sparkle, generates the app icon, and writes a signed bundle to `target/Vapor.app`. Add `--install` to copy the bundle to `/Applications/Vapor.app`.

If that path is taken, the installer leaves it alone. If `vapor-browser` points inside `Vapor.app`, [install Vapor Browser separately](https://vapor.town/browser#install) before moving the app. A custom output path must also be free.

```sh
bash scripts/build-mac-app.sh --install
```

Local builds use an ad hoc signature and leave update checks off. Distribution builds set `VAPOR_MAC_BUILD` to an increasing build number and sign the app and disk image with Developer ID. Sparkle checks the signed Mac feed for updates. Use **Check for updates…** in the menu to check by hand.

## Use the window and menu bar

Click the menu bar icon to bring the window forward. When Vapor starts at login or restarts after an update, it stays in the menu bar until you open a window.

Option-click the menu bar icon for the small view. Press Command+Return to move the same draft between the two views. With a mouse, click **More options** (⋯) and choose **Open window** or **Menu bar**.

Command+1 chooses the narrow preset and Command+2 the wide one. Drag a window edge for another size. Vapor remembers where you left the window and fits it to a remaining display if you unplug a monitor.

Command+W closes the screen and leaves Vapor running. Press Command+0 in Vapor to bring the window back. Command+Tab returns to Vapor from another app. Command+Q quits Vapor.

## Read and edit in the overview

Press Command+F to find a session by its title or by words from its history. Press Return in the search field to read the first result. Press Option+Command+F to see match counts by status. Choose **Needs you** to see only sessions waiting for you. **All** keeps the search and clears the status filter.

Press Shift+Command+F to find text in the reader. Command+G moves to the next match and Shift+Command+G moves to the previous one. Press Esc to close the search.

Select part of a reply, command, or path in the reader and press Option+Command+C to copy its whole text block. Command+C copies only your selection. Both keep the original line breaks.

Choose **Inspect link…** under a reply or progress update to see the full web address, including the part after a question mark or #. **Copy link** leaves your browser closed. After you read the address, **Open in browser** hands it to your browser once. Choose **Done** to return to your draft.

A wide window shows shortcuts to **Overview**, **Needs you**, **Missions**, and **Usage**. When reading a session, switch between **Latest answer** and **Activity** in the same spot.

Press Command+[ to go **Back** or Command+] to go **Forward**. You can also use **View** or **Go to**. Return to a session, request, mission or worker without losing your prompt. Vapor remembers the first visible line where possible. If a session no longer matches the filter or a request has changed, Vapor skips that stop. History clears when you leave the overview for the terminal or the connection resets.

Press Command+K to open **Go to** at any window width. Choose a section, including **Settings** and **Keyboard shortcuts**, or type part of a title or folder to open a session from the current results. Clear the session search and status filter to return to the full list.

Type part of a name to narrow a list of sections, workers, models, or answers. Use the arrow keys to move the highlight. Return picks the highlighted row. A checkmark shows your current choice. Esc closes the list. Your session search stays in place.

Drag the divider to resize the sidebar. Double-click the divider to reset it. Control+Command+S hides or shows the sidebar. In a narrow window, choose **Sessions** to return to the list.

Use **View** to change row spacing or adjust text size. Command+Plus and Command+Minus change the size. Command+Option+0 restores the original size.

Press Command+L to focus the prompt. Return inserts a line. The prompt grows as you type, then scrolls to leave the reader in view. Choose **Model** to check the model, effort, login, and folder. Press Shift+Command+O to insert file or folder paths. Review the paths before adding them as plain text. This step leaves the files on disk.

With a session selected, press Command+R to write a reply. Command+N takes you back to your new session draft. If the agent is working, **Review queue** lets you send a message for the next turn. **Steer** can change the current turn.

Choose **Check status** to look up a pending reply. **Withdraw** lets you review a request to remove the reply from the queue. If the session has already taken it, the message may still go through. A confirmed withdrawal restores the draft for editing.

For an unconfirmed delivery, check the conversation in Rex first. **New reply** shows the text before you decide whether to stop tracking it and clear this local copy. Neither checking status nor starting fresh sends the old message again.

When two sessions have the same title, look under it for the folder or branch. To compare a reply with other work, open **Latest answer** or **Activity** and press Shift+Command+P when available. The second window keeps a read-only copy of the text you opened. Its status follows the original session. Press the shortcut in the main window again to replace the copy.

## Review a draft or answer

Choose **Review prompt** or press Shift+Command+Return when a preview is available. Check the destination, login order, and full text. Use **Show unread text** to return to a part you skipped. Esc cancels the review.

In **Needs you**, use **Select request** beside a heading to bring it to the top. The **Requests** list also lets you search. Choose **Review answer** to see the options. Select or remove answers beside the text. When you can write your own, review the text before sending. Only **Send answer** submits the response.

For a permission, choose **Review permission** when available. Check the sender and full request. Select a decision and check whether it also applies to future requests. **Send decision** becomes available after you’ve seen the complete review. Choosing another option starts the review again. **Cancel** leaves the request open. Some clients require you to finish in **Terminal**.

After you send, wait for confirmation from Home. If the connection drops and the result is unclear, check **Needs you** or **Sessions** before trying again. Vapor keeps the prompt separate from the answer.

If Vapor offers **Review in terminal**, finish the checks there with the same draft. Choose **Terminal** for the full set of controls. To come back, choose **More options** and **Show overview**. If a change cannot be saved, copy the text you want to keep before restoring the saved draft.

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

## Select and copy text

Drag over your prompt, or hold Shift and press the arrow keys, to select part of it. Command+A selects all of it. Press Command+C to copy, Command+X to cut, and Command+V to paste over the selection. You can also right-click the prompt or use the **Edit** menu. Pasting multiple lines keeps them in your draft.

Command+Z undoes your last edit, and Command+Shift+Z brings it back. Command+Delete removes the text between the last line break and the cursor. In the reader, select text and press Command+C to copy it. In the terminal view, dragging over an answer or a list row copies the text when you let go.

Click an underlined link in an answer or summary to check the full address. In the [reader](prompt-history.md), press Ctrl+P to see the links on screen. Tab moves to the next link. Press Enter to open it, Ctrl+C to copy it, or Esc to go back.

Open **More options** and choose **Open Vapor in Rex** or press Command+O to bring the Rex workspace forward. Right-click the menu bar icon for the same menu, including **Restart screen**, size presets, **Launch at login**, **Notification settings…**, and **Quit Vapor**.

## Notifications

The app follows the local service and posts macOS banners for permission prompts, questions, sign-in requests, usage limits, and failed missions. Completed briefs stay in **Missions** without a banner. A banner names the type of request. The command, question, and session title stay in Vapor. Click a banner to bring Vapor forward. In the native view, **Needs you** selects the same request if it is still open. A click cannot answer it or switch away from a reply or review. If the request changed or you restarted Vapor, check **Needs you** for the current list. Answered or archived items lose their banners.

The first connection updates the badge without announcing earlier requests. Banners stay quiet with the menu bar view open or the window or Rex in front. If a new question arrives then, the app requests a banner when you leave those views, provided the question remains open. Check **Needs you** for the full queue even when macOS silences banners.

## Memory and terminal lifecycle

Vapor.app embeds `libghostty-vt` with zero scrollback and draws text with Core Graphics and Core Text. Moving the screen preserves its `vapor --here` process and input focus. Hiding the screen starts a 10-second idle timer. When it expires, the app releases the terminal process, buffers, and decoded Kitty images. Memory pressure can release a hidden screen sooner.

## Tests

Run the Swift tests with the same Rust screen as the Linux window tests. The fixture uses synthetic sessions and a stand-in for the daemon.

```sh
terminal=$(python3 -I scripts/desktop-fixture.py)
VAPOR_MAC_TEST_TERMINAL="$terminal" swift test --package-path macos/VaporApp
```

Verify a disposable copy of the bundle and exercise graphics, resizing, and terminal cleanup.

```sh
python3 -I scripts/test-mac-app-install.py target/Vapor.app --bundled
VAPOR_TEST_MAC_BUNDLE="$PWD/target/Vapor.app" cargo test --locked -p vapor --test first_session -- --ignored someone_
./target/Vapor.app/Contents/MacOS/Vapor --self-test
```
