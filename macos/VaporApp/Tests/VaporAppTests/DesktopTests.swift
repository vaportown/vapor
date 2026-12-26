// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import AppKit
import Foundation
import XCTest
@testable import VaporAppCore

@MainActor
final class DesktopTests: XCTestCase {
    // [screen.foot] The right-click menu works without starting a terminal.
    func testWakeMenuTracksTheFeedAndSendsOnlyTheDisplayedChoice() throws {
        _ = NSApplication.shared
        let client = DaemonClient(endpoint: .tcp(host: "127.0.0.1", port: 1), tokenProvider: { nil })
        let owner = VaporPopoverController(daemonClient: client)
        var state = HomeFeedState()
        func show(_ json: String) throws -> NSMenu {
            let event = try JSONDecoder().decode(HomeEvent.self, from: Data(json.utf8))
            XCTAssertTrue(state.apply(event))
            owner.wake = state.wake
            return owner.buildContextMenu()
        }
        let old = try show(#"{"all":{"version":1,"needs":[]}}"#)
        XCTAssertNil(old.item(withTitle: "Keep awake"))
        let off = try show(#"{"change":{"version":2,"wake":{"support":"display","mode":"automatic"}}}"#)
        let start = try XCTUnwrap(off.item(withTitle: "Keep awake"))
        XCTAssertEqual(start.state, .off)
        XCTAssertNil(off.item(withTitle: "Keep unlocked"))
        let menu = try show(#"{"change":{"version":3,"wake":{"support":"display","mode":"awake"}}}"#)
        let awake = try XCTUnwrap(menu.item(withTitle: "Keep awake"))
        XCTAssertEqual(awake.state, .on)
        let display = try XCTUnwrap(menu.item(withTitle: "Keep unlocked"))
        let request = try XCTUnwrap(display.representedObject as? HomeRequest)
        let sent = try JSONSerialization.jsonObject(with: JSONEncoder().encode(request))
        XCTAssertEqual(sent as? [String: String], ["do": "set_wake", "from": "awake", "to": "unlocked"])
        let both = try show(#"{"change":{"version":4,"wake":{"support":"display","mode":"unlocked"}}}"#)
        XCTAssertEqual(both.item(withTitle: "Keep unlocked")?.state, .on)
        XCTAssertEqual(both.item(withTitle: "Keep awake")?.representedObject as? HomeRequest,
                       .setWake(from: .unlocked, to: .automatic))
        XCTAssertEqual(both.item(withTitle: "Keep unlocked")?.representedObject as? HomeRequest,
                       .setWake(from: .unlocked, to: .awake))
        XCTAssertEqual(start.representedObject as? HomeRequest, .setWake(from: .automatic, to: .awake))
        let reset = try show(#"{"all":{"version":1,"needs":[]}}"#)
        XCTAssertNil(reset.item(withTitle: "Keep awake"))
        XCTAssertFalse(owner.isTerminalRunning)
    }

    private func hiddenWindow() -> NSWindow {
        _ = NSApplication.shared
        return NSWindow(contentRect: NSRect(origin: .zero, size: PopoverSizePreset.narrow.size),
                        styleMask: .borderless, backing: .buffered, defer: false)
    }

    private func mouse(_ type: NSEvent.EventType, in view: NSView, x: CGFloat = 25) throws -> NSEvent {
        let point = view.convert(NSPoint(x: x, y: 14), to: nil)
        return try XCTUnwrap(NSEvent.mouseEvent(with: type, location: point, modifierFlags: [],
                                               timestamp: 0, windowNumber: view.window!.windowNumber,
                                               context: nil, eventNumber: 1, clickCount: 1, pressure: 1))
    }

    private func display(_ view: NSView) throws {
        let bitmap = try XCTUnwrap(view.bitmapImageRepForCachingDisplay(in: view.bounds))
        view.cacheDisplay(in: view.bounds, to: bitmap)
    }

    // [screen.fast] A completed frame is ready for AppKit's next display pass.
    func testCompletedFrameIsReadyInTheMainQueueCallback() throws {
        let engine = try GhosttyTerminalEngine(cols: 60, rows: 30, cellWidthPx: 16, cellHeightPx: 34, isDark: true)
        defer { engine.close() }
        var draws = 0
        let frames = TerminalRedraw(engine: engine) { draws += 1 }
        engine.writeVT(Data("\u{1b}[?2026hA".utf8))
        frames.update(renderHeld: engine.isRenderHeld)
        XCTAssertEqual(draws, 0)
        let first = try XCTUnwrap(frames.holdFallbackTimer)
        frames.update(renderHeld: engine.isRenderHeld)
        XCTAssertTrue(frames.holdFallbackTimer === first)
        engine.writeVT(Data("B\u{1b}[?2026l".utf8))
        frames.update(renderHeld: engine.isRenderHeld)
        XCTAssertEqual(draws, 1)
        XCTAssertTrue(first.isCancelled)
        XCTAssertNil(frames.holdFallbackTimer)

        frames.update(renderHeld: true)
        let next = try XCTUnwrap(frames.holdFallbackTimer)
        frames.expireRenderHold(first)
        XCTAssertEqual(draws, 1)
        XCTAssertTrue(frames.holdFallbackTimer === next)
        frames.expireRenderHold(next)
        XCTAssertEqual(draws, 2)
        XCTAssertNil(frames.holdFallbackTimer)
    }

    func testBurstCoalescesAndOldSignalsCannotRedrawANewAttachment() throws {
        let engine = try GhosttyTerminalEngine(cols: 60, rows: 30, cellWidthPx: 16, cellHeightPx: 34, isDark: true)
        defer { engine.close() }
        var previous: TerminalRedraw? = TerminalRedraw(engine: engine) { XCTFail("Stale invalidation") }
        let old = try XCTUnwrap(previous?.signal)
        previous?.update(renderHeld: true)
        let timer = try XCTUnwrap(previous?.holdFallbackTimer)
        old()
        previous = nil
        XCTAssertTrue(timer.isCancelled)

        let ready = expectation(description: "One invalidation for a burst")
        ready.assertForOverFulfill = true
        let frames = TerminalRedraw(engine: engine) { ready.fulfill() }
        let signal = frames.signal
        old()
        for _ in 0..<1_000 { signal() }
        wait(for: [ready], timeout: 5)
        XCTAssertNil(frames.holdFallbackTimer)
    }

    // [screen.tap] Vapor acts on the first press byte. Send it only for a completed click.
    func testTapCancelsOnMoveResizeNewFrameOrWindowChange() throws {
        let small = hiddenWindow()
        let large = hiddenWindow()
        let canvas = TerminalCanvasView()
        small.contentView = canvas
        let engine = try GhosttyTerminalEngine(cols: 60, rows: 30, cellWidthPx: 16, cellHeightPx: 34, isDark: false)
        defer { canvas.detach(); engine.close() }
        canvas.attach(engine: engine)
        engine.writeVT(Data("\u{1b}[?1003h\u{1b}[?1006hFirst".utf8))
        var bytes = Data()
        canvas.onWriteInput = { bytes.append($0) }
        try display(canvas)
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas))
        XCTAssertTrue(bytes.isEmpty)
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas, x: 100))
        XCTAssertTrue(bytes.isEmpty)
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas))
        engine.writeVT(Data("\rSecond".utf8))
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas))
        XCTAssertTrue(bytes.isEmpty)
        try display(canvas)
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas))
        small.setContentSize(PopoverSizePreset.wide.size)
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas))
        XCTAssertTrue(bytes.isEmpty)
        try display(canvas)
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas))
        small.contentView = nil
        large.contentView = canvas
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas))
        XCTAssertTrue(bytes.isEmpty)
        try display(canvas)
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas))
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas))
        let sent = bytes
        XCTAssertEqual(String(decoding: sent, as: UTF8.self), "\u{1b}[<0;3;1M\u{1b}[<0;3;1m")
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas))
        XCTAssertEqual(bytes, sent)
        // [screen.tap] An animated sign on a different row must not swallow this click.
        bytes.removeAll()
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas))
        engine.writeVT(Data("\u{1b}[2;1H⡱".utf8))
        try display(canvas)
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas))
        XCTAssertEqual(bytes, sent)
        bytes.removeAll()
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas))
        engine.writeVT(Data("\u{1b}[1;1HThird".utf8))
        try display(canvas)
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas))
        XCTAssertTrue(bytes.isEmpty)
    }

    func testPreeditSelectionUsesUTF16AndEndsOnCommit() throws {
        let canvas = TerminalCanvasView()
        var bytes = Data()
        canvas.onWriteInput = { bytes.append($0) }
        let selection = NSRange(location: 1, length: 2)
        let noRange = NSRange(location: NSNotFound, length: 0)
        canvas.setMarkedText("か🔎な", selectedRange: selection, replacementRange: noRange)
        XCTAssertEqual(canvas.selectedRange(), selection)
        XCTAssertEqual(canvas.attributedSubstring(forProposedRange: selection, actualRange: nil)?.string, "🔎")
        XCTAssertNil(canvas.attributedSubstring(forProposedRange: noRange, actualRange: nil))
        XCTAssertTrue(bytes.isEmpty)
        canvas.insertText("仮名", replacementRange: noRange)
        XCTAssertFalse(canvas.hasMarkedText())
        XCTAssertEqual(canvas.selectedRange(), noRange)
        XCTAssertEqual(bytes, Data("仮名".utf8))
    }

    func testDesktopLaunchAcceptsOnlyASingleLiteralWindowRequest() throws {
        XCTAssertEqual(VaporLaunch(arguments: []), .rex)
        XCTAssertEqual(VaporLaunch(arguments: ["--window"]), .window)
        XCTAssertEqual(VaporLaunch(arguments: ["--menu-bar-only", "--window"]), .menuBar)
        let window = try XCTUnwrap(URL(string: "vapor://window"))
        XCTAssertTrue(VaporLaunch.opensWindow([window]))
        XCTAssertFalse(VaporLaunch.opensWindow([]))
        XCTAssertFalse(VaporLaunch.opensWindow([window, window]))
        for url in ["vapor://window/", "vapor://window?text=hello", "vapor://window#open",
                    "vapor://window:80", "vapor://user@window", "vapor://%77indow", "https://window"] {
            XCTAssertFalse(VaporLaunch.opensWindow([try XCTUnwrap(URL(string: url))]))
        }
    }

    private func key(_ characters: String, code: UInt16, in view: NSView,
                     modifiers: NSEvent.ModifierFlags = .command) throws -> NSEvent {
        try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers,
                                      timestamp: 0, windowNumber: view.window!.windowNumber,
                                      context: nil, characters: characters, charactersIgnoringModifiers: characters,
                                      isARepeat: false, keyCode: code))
    }

    private func awaitText(_ text: String, in engine: GhosttyTerminalEngine,
                           file: StaticString = #filePath, line: UInt = #line) {
        let deadline = Date().addingTimeInterval(5)
        while !engine.plainTextLines().joined(separator: "\n").localizedCaseInsensitiveContains(text) {
            if Date() >= deadline {
                XCTFail("Missing fixture output", file: file, line: line)
                return
            }
            _ = RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
        }
    }

    // The default child echoes bytes. To exercise the Rust screen, set VAPOR_MAC_TEST_TERMINAL
    // to the executable built by cargo test -p vapor-home --test terminal --no-run.
    func testOneTerminalMovesBetweenHostsAndClosesOnlyWhenHidden() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: folder) }
        let fixture = folder.appendingPathComponent("fixture")
        let source = #"""
        #!/bin/sh
        set -eu
        [ "$#" = 1 ] && [ "$1" = "--here" ] || exit 2
        cd "$(dirname "$0")"
        if [ -n "${VAPOR_MAC_TEST_TERMINAL:-}" ]; then
            unset VAPOR_HOME_TEST_SAVED
            export VAPOR_HOME_TEST_ROLE=busy
            exec "$VAPOR_MAC_TEST_TERMINAL" --exact the_program_in_the_terminal --nocapture
        fi
        /bin/stty raw -echo
        printf 'Ready '
        exec /bin/cat
        """#
        try Data(source.utf8).write(to: fixture)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: fixture.path)
        let rust = !(ProcessInfo.processInfo.environment["VAPOR_MAC_TEST_TERMINAL"] ?? "").isEmpty
        let client = DaemonClient(endpoint: .tcp(host: "127.0.0.1", port: 1), tokenProvider: { nil },
                                  vaporBinaryProvider: { fixture.path }, openRexHandler: { false })
        let compact = hiddenWindow()
        let defaults = try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString))
        let owner = VaporPopoverController(daemonClient: client, defaults: defaults)
        defer { owner.teardownTerminalNow(waitForExit: true) }
        var unavailable = false
        let host = VaporPresentation(screen: owner, presentPopover: { panel in
            if !unavailable { compact.contentView = panel.contentViewController?.view }
        }, presentWindow: { window in XCTAssertFalse(window.isVisible) })
        host.showPopover()
        let original = try XCTUnwrap(host.popover)
        let terminal = owner.terminalView
        let engine = try XCTUnwrap(owner.engine)
        let pid = try XCTUnwrap(owner.pty?.pid)
        XCTAssertTrue(compact.firstResponder === terminal)
        XCTAssertTrue(terminal.clipsToBounds, "The terminal background must stop at the header")
        awaitText(rust ? "Fix the flaky upload test" : "Ready", in: engine)
        let narrowCols = engine.currentGeometry.cols
        XCTAssertLessThan(narrowCols, 92)
        owner.updateBadge(BadgeState(blockingCount: 4, connection: .connected(rex: .connected)))
        owner.view.layoutSubtreeIfNeeded()
        let header = try XCTUnwrap(owner.moveButton.superview)
        for label in header.subviews.compactMap({ $0 as? NSTextField }) {
            XCTAssertGreaterThanOrEqual(label.frame.width + 1, label.intrinsicContentSize.width)
        }
        try display(owner.view)
        let draft = "Review the upload test 🔎"
        let noRange = NSRange(location: NSNotFound, length: 0)
        terminal.insertText(draft, replacementRange: noRange)
        awaitText(draft, in: engine)
        let selected = NSRange(location: 1, length: 0)
        terminal.setMarkedText("かな", selectedRange: selected, replacementRange: noRange)
        XCTAssertFalse(owner.layoutButton.isEnabled)
        let write = terminal.onWriteInput
        var bytes = Data()
        terminal.onWriteInput = { bytes.append($0); write?($0) }
        owner.moveButton.performClick(nil)
        let desktop = try XCTUnwrap(host.window)
        XCTAssertTrue(desktop.styleMask.contains(.resizable))
        XCTAssertTrue(desktop.firstResponder === terminal)
        XCTAssertTrue(terminal.window === desktop)
        XCTAssertTrue(terminal.hasMarkedText())
        XCTAssertEqual(terminal.selectedRange(), selected)
        XCTAssertGreaterThanOrEqual(engine.currentGeometry.cols, 92)
        host.popoverDidClose(Notification(name: NSPopover.didCloseNotification, object: original))
        owner.handleMemoryPressure()
        XCTAssertNil(owner.idleTeardownWorkItem)
        XCTAssertTrue(owner.engine === engine)
        XCTAssertEqual(owner.pty?.pid, pid)
        host.showWindow()
        XCTAssertTrue(host.window === desktop)
        XCTAssertTrue(bytes.isEmpty, "Moving and refocusing cannot send terminal input")
        unavailable = true
        host.showPopover()
        XCTAssertTrue(host.window === desktop && terminal.window === desktop)
        XCTAssertTrue(desktop.firstResponder === terminal)
        unavailable = false
        XCTAssertTrue(terminal.performKeyEquivalent(with: try key("1", code: 18, in: terminal)))
        owner.view.layoutSubtreeIfNeeded()
        XCTAssertEqual(owner.view.bounds.size, PopoverSizePreset.narrow.size)
        XCTAssertTrue(terminal.performKeyEquivalent(with: try key("2", code: 19, in: terminal)))
        owner.view.layoutSubtreeIfNeeded()
        XCTAssertEqual(owner.view.bounds.size, PopoverSizePreset.wide.size)
        XCTAssertEqual(owner.sizePreset, .narrow, "Resizing the window must not widen the menu bar view")
        desktop.setContentSize(NSSize(width: 900, height: 640))
        owner.view.layoutSubtreeIfNeeded()
        try display(owner.view)
        XCTAssertEqual(engine.currentGeometry.cols, terminal.computeGridSize(for: terminal.bounds.size).cols)
        XCTAssertFalse(terminal.firstRect(forCharacterRange: selected, actualRange: nil).isEmpty)
        bytes.removeAll()
        terminal.insertText("仮名", replacementRange: noRange)
        XCTAssertEqual(bytes, Data("仮名".utf8))
        XCTAssertFalse(terminal.hasMarkedText())
        XCTAssertTrue(owner.layoutButton.isEnabled)
        bytes.removeAll()
        owner.layoutButton.performClick(nil)
        XCTAssertEqual(bytes, Data([0x0f]))
        if rust {
            awaitText("Session rows", in: engine)
            awaitText("PR checks", in: engine)
            terminal.keyDown(with: try key("\u{1b}", code: 53, in: terminal, modifiers: []))
            awaitText(draft, in: engine)
        }
        XCTAssertTrue(terminal.performKeyEquivalent(with: try key("\r", code: 36, in: terminal)))
        XCTAssertTrue(compact.firstResponder === terminal)
        XCTAssertTrue(owner.engine === engine && owner.terminalView === terminal)
        XCTAssertEqual(engine.currentGeometry.cols, narrowCols)
        host.windowWillClose(Notification(name: NSWindow.willCloseNotification, object: desktop))
        XCTAssertNil(owner.idleTeardownWorkItem)
        XCTAssertEqual(owner.pty?.pid, pid)
        bytes.removeAll()
        terminal.keyDown(with: try key("o", code: 31, in: terminal, modifiers: .control))
        XCTAssertEqual(bytes, Data([0x0f]))
        if rust { awaitText("Session rows", in: engine) }
        let current = try XCTUnwrap(host.popover)
        host.popoverDidClose(Notification(name: NSPopover.didCloseNotification, object: original))
        XCTAssertTrue(host.popover === current)
        host.popoverDidClose(Notification(name: NSPopover.didCloseNotification, object: current))
        let stale = try XCTUnwrap(owner.idleTeardownWorkItem)
        host.showWindow()
        stale.perform()
        XCTAssertEqual(owner.view.bounds.width, 900)
        XCTAssertEqual(owner.pty?.pid, pid)
        XCTAssertTrue(terminal.performKeyEquivalent(with: try key("w", code: 13, in: terminal)))
        XCTAssertNil(host.window)
        let idle = try XCTUnwrap(owner.idleTeardownWorkItem)
        idle.perform()
        XCTAssertFalse(owner.isTerminalRunning)
        host.showWindow()
        XCTAssertTrue(owner.isTerminalRunning)
        host.close()
        owner.handleMemoryPressure()
        XCTAssertFalse(owner.isTerminalRunning)
    }
}
