# Vapor for macOS

Move the running Vapor screen from the menu bar into a resizable window and back with Command+Return. Both views use one terminal, so you can start a draft in the small view and finish it in the window.

```sh
vapor desktop
```

Use this checkout’s app and CLI together. `vapor desktop` opens `/Applications/Vapor.app` at its window. Finder and Spotlight open the Vapor screen in Rex.

## Ask your agent

> Check whether Vapor.app and the CLI both support the desktop window and session layout preview. Tell me which version you found. Leave my running sessions and installed app alone. Show me how to build the matching pair and test the preview with sample data.

## Build and install

On macOS 14 or later, [build the CLI and daemon](../README.md#build-from-source) and use Xcode Command Line Tools to build a signed bundle.

```sh
bash scripts/build-mac-app.sh
```

Vapor.app looks for `vapor` on its path and in common install folders, including `~/.local/bin`. To try the bundle from this checkout with a matching daemon already running, start the app directly. Quit any other copy of the app first.

```sh
VAPOR_BIN="$PWD/target/debug/vapor" ./target/Vapor.app/Contents/MacOS/Vapor --window
```

The script compiles `macos/VaporApp`, verifies the pinned `libghostty-vt` XCFramework checksum, generates the app icon, and writes a signed bundle to `target/Vapor.app`. Add `--install` to copy the bundle to `/Applications/Vapor.app`.

If that path is taken, the installer leaves it alone. Before moving an older app, [check whether Vapor Browser runs from its bundle](https://vapor.town/docs/mac-app) and install a standalone copy if needed. A custom output path must also be free.

```sh
bash scripts/build-mac-app.sh --install
```

Set `VAPOR_SIGN_IDENTITY` to sign with a Developer ID certificate instead of an ad-hoc signature.

## Use the window and menu bar

Click the menu bar icon to open the small view. Press Command+Return to move the screen to a window and back. With a mouse, click **More options** (⋯) and choose **Open window** or **Menu bar**.

Command+1 chooses the narrow preset and Command+2 the wide one. Drag a window edge for another size. Command+W hides the screen.

Click **Layout** or press Ctrl+O to [preview session rows](session-layout.md). Try a check count in both views before applying it. You can move the screen during the review. Finish composing text before opening the review.

Open **More options** and choose **Open Vapor in Rex** or press Command+O to bring the Rex workspace forward. Right-click the menu bar icon for the same menu, including **Restart screen**, size presets, **Launch at login**, **Notification settings…**, and **Quit Vapor**.

## Notifications

The app follows the local service and posts macOS banners for permission prompts, questions, sign-in requests, usage limits, and finished or failed missions. Clicking a banner focuses that session or mission in Rex. Answered or archived items lose their banners.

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
python3 -I scripts/test-mac-app-install.py target/Vapor.app
./target/Vapor.app/Contents/MacOS/Vapor --self-test
```
