# Vapor for macOS

Vapor.app is a thin macOS companion app for the Vapor CLI and daemon. Opening it brings Rex forward with the Vapor screen open, delivers macOS Notification Center alerts for **Needs you** items, and keeps a menu bar popover running `vapor --here`.

## Build and install

Build a signed bundle on macOS 14 or later with Xcode Command Line Tools installed.

```sh
bash scripts/build-mac-app.sh
```

The script compiles `macos/VaporApp`, verifies the pinned `libghostty-vt` XCFramework checksum, generates the app icon, and writes a signed bundle to `target/Vapor.app`. Add `--install` to copy the bundle to `/Applications/Vapor.app`.

If that path is taken, the installer leaves it alone. Before moving an older app, [check whether Vapor Browser runs from its bundle](https://vapor.town/docs/mac-app) and install a standalone copy if needed. A custom output path must also be free.

```sh
bash scripts/build-mac-app.sh --install
```

Set `VAPOR_SIGN_IDENTITY` to sign with a Developer ID certificate instead of an ad-hoc signature.

## What the app does

- **Open in Rex:** Launching Vapor.app from Spotlight or Finder ensures the local daemon is running and asks it to open the Vapor screen in Rex. When Rex is unavailable, the app opens the menu bar popover instead.
- **Notifications:** The app watches the local daemon feed (`GET /v1/home/feed`) and posts macOS banners for new permission prompts, questions, sign-in requests, usage limits, and finished or failed missions. Clicking a banner focuses that session or mission in Rex. Answered or archived items remove their banners automatically. Banners stay quiet while the popover or Rex is in front.
- **Menu bar screen:** Left-click the menu bar icon to open an embedded terminal running `vapor --here`. It supports 24-bit color, Kitty graphics, mouse hover, trackpad scrolling, and automatic macOS light and dark appearance switching. Switch between narrow (`480x560`, `⌘1`) and wide (`880x640`, `⌘2`) layouts from the popover header. Right-click the menu bar icon for **Open Vapor in Rex**, **Restart menu bar screen**, **Narrow layout**, **Wide layout**, **Launch at login**, **Notification settings…**, and **Quit Vapor**.

## Memory and terminal lifecycle

Vapor.app embeds `libghostty-vt` 1.1.0 directly with zero scrollback and native CoreGraphics and CoreText rendering. Closing the menu bar popover starts a 10-second idle timer, then terminates the embedded `vapor --here` process and frees all terminal buffers and decoded Kitty images. Memory pressure signals release idle terminal state immediately.

## Tests

Run the Swift package test suite on macOS with Xcode installed:

```sh
swift test --package-path macos/VaporApp
```

Run the bundle self-test (30 create, Kitty PNG decode, draw, and teardown cycles plus PTY resize and reap verification):

```sh
./target/Vapor.app/Contents/MacOS/Vapor --self-test
```
