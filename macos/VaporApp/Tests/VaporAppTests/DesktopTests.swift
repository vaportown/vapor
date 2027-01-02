// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit
import Foundation
import GhosttyVt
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

    /// A canvas in a window that is never ordered in, with the input modes of `vapor --here`.
    private func hiddenCanvas() throws -> (canvas: TerminalCanvasView, engine: GhosttyTerminalEngine, window: NSWindow) {
        let window = hiddenWindow()
        let canvas = TerminalCanvasView()
        window.contentView = canvas
        let engine = try GhosttyTerminalEngine(cols: 60, rows: 30, cellWidthPx: 16, cellHeightPx: 34, isDark: false)
        canvas.attach(engine: engine)
        engine.writeVT(Data("\u{1b}[?1000h\u{1b}[?1003h\u{1b}[?1006h\u{1b}[>1uFirst".utf8))
        return (canvas, engine, window)
    }

    /// The pointer in the middle of a cell. Columns and rows start at zero, and the grid doesn't limit them.
    private func mouse(_ type: NSEvent.EventType, in view: TerminalCanvasView, _ col: CGFloat = 2, _ row: CGFloat = 0,
                       modifiers: NSEvent.ModifierFlags = []) throws -> NSEvent {
        let local = NSPoint(x: view.contentPadding.x + (col + 0.5) * view.metrics.widthPt,
                            y: view.contentPadding.y + (row + 0.5) * view.metrics.heightPt)
        return try XCTUnwrap(NSEvent.mouseEvent(with: type, location: view.convert(local, to: nil),
                                               modifierFlags: modifiers, timestamp: 0,
                                               windowNumber: view.window!.windowNumber,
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

    // The program selects text from these bytes, so it needs the press before the pointer moves.
    func testDragSendsThePressEachNewCellAndTheRelease() throws {
        let (canvas, engine, _) = try hiddenCanvas()
        defer { canvas.detach(); engine.close() }
        var sent = ""
        canvas.onWriteInput = { sent += String(decoding: $0, as: UTF8.self) }
        try display(canvas)
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas))
        XCTAssertEqual(sent, "\u{1b}[<0;3;1M")
        sent = ""
        for (col, row) in [(2.4, 0), (3, 0), (3.4, 0.4), (5, 0), (5, 4)] as [(CGFloat, CGFloat)] {
            canvas.mouseDragged(with: try mouse(.leftMouseDragged, in: canvas, col, row))
        }
        XCTAssertEqual(sent, "\u{1b}[<32;4;1M\u{1b}[<32;6;1M\u{1b}[<32;6;5M")
        sent = ""
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas, 5, 4))
        XCTAssertEqual(sent, "\u{1b}[<0;6;5m")

        sent = ""
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas, modifiers: .shift))
        canvas.mouseDragged(with: try mouse(.leftMouseDragged, in: canvas, 3, modifiers: .shift))
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas, 3, modifiers: .shift))
        XCTAssertEqual(sent, "\u{1b}[<4;3;1M\u{1b}[<36;4;1M\u{1b}[<4;4;1m")
    }

    // The program scrolls while the pointer is past an edge, so it needs the nearest cell and the release.
    func testDragPastEveryEdgeStaysInTheGridUntilTheRelease() throws {
        let (canvas, engine, _) = try hiddenCanvas()
        defer { canvas.detach(); engine.close() }
        var sent = ""
        canvas.onWriteInput = { sent += String(decoding: $0, as: UTF8.self) }
        try display(canvas)
        let (cols, rows) = (engine.currentGeometry.cols, engine.currentGeometry.rows)
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas, 2, 2))
        for (col, row, cell) in [(-20, 2, "1;3"), (2, -20, "3;1"), (500, 2, "\(cols);3"),
                                 (2, 500, "3;\(rows)")] as [(CGFloat, CGFloat, String)] {
            sent = ""
            canvas.mouseDragged(with: try mouse(.leftMouseDragged, in: canvas, col, row))
            XCTAssertEqual(sent, "\u{1b}[<32;\(cell)M")
        }
        sent = ""
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas, 500, 500))
        XCTAssertEqual(sent, "\u{1b}[<0;\(cols);\(rows)m")
    }

    // A press without its release would leave the program selecting text with no button held.
    func testEveryPressGetsExactlyOneRelease() throws {
        let (canvas, engine, small) = try hiddenCanvas()
        let large = hiddenWindow()
        defer { canvas.detach(); engine.close() }
        var sent = ""
        canvas.onWriteInput = { sent += String(decoding: $0, as: UTF8.self) }
        try display(canvas)
        // AppKit keeps the press that only activates the window.
        canvas.mouseDragged(with: try mouse(.leftMouseDragged, in: canvas, 4))
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas, 4))
        XCTAssertEqual(sent, "")
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas))
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas))
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas))
        XCTAssertEqual(sent, "\u{1b}[<0;3;1M\u{1b}[<0;3;1m")

        // The next press ends a drag whose release never arrived.
        sent = ""
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas))
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas, 4))
        XCTAssertEqual(sent, "\u{1b}[<0;3;1M\u{1b}[<0;3;1m\u{1b}[<0;5;1M")
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas, 4))

        // A drag outlives a resize. The grid that the program has by then limits it.
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas))
        small.setContentSize(PopoverSizePreset.wide.size)
        sent = ""
        canvas.mouseDragged(with: try mouse(.leftMouseDragged, in: canvas, 500))
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas, 500))
        let cols = engine.currentGeometry.cols
        XCTAssertGreaterThan(cols, 92)
        XCTAssertEqual(sent, "\u{1b}[<32;\(cols);1M\u{1b}[<0;\(cols);1m")

        // Between the menu bar and the window, the program lives on but the drag can't.
        try display(canvas)
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas))
        canvas.mouseDragged(with: try mouse(.leftMouseDragged, in: canvas, 6))
        sent = ""
        small.contentView = nil
        large.contentView = canvas
        XCTAssertEqual(sent, "\u{1b}[<0;7;1m")
        canvas.mouseDragged(with: try mouse(.leftMouseDragged, in: canvas, 8))
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas, 8))
        XCTAssertEqual(sent, "\u{1b}[<0;7;1m")

        // A program that starts during a drag never got the press.
        try display(canvas)
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas))
        let (other, next, _) = try hiddenCanvas()
        defer { other.detach(); next.close() }
        canvas.attach(engine: next)
        sent = ""
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas))
        XCTAssertEqual(sent, "")
    }

    // [screen.tap] A press counts for the row that was on screen when you made it.
    func testPressWaitsForTheRowUnderItToBeOnScreen() throws {
        let (canvas, engine, _) = try hiddenCanvas()
        defer { canvas.detach(); engine.close() }
        var sent = ""
        canvas.onWriteInput = { sent += String(decoding: $0, as: UTF8.self) }
        func click() throws {
            sent = ""
            canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas))
            canvas.mouseDragged(with: try mouse(.leftMouseDragged, in: canvas, 3))
            canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas, 3))
        }
        let complete = "\u{1b}[<0;3;1M\u{1b}[<32;4;1M\u{1b}[<0;4;1m"
        try click()
        XCTAssertEqual(sent, "", "Nothing is on screen yet")
        try display(canvas)
        engine.writeVT(Data("\rSecond".utf8))
        try click()
        XCTAssertEqual(sent, "", "The screen shows the previous text of this row")
        try display(canvas)
        try click()
        XCTAssertEqual(sent, complete)
        // [screen.tap] The sign of a running session must not swallow a press or the second one of a
        // double click, on a different row or on this one.
        for sign in ["\u{1b}[2;1H⡱", "\u{1b}[1;9H⡱", "\u{1b}[1;9H⡜"] {
            engine.writeVT(Data(sign.utf8))
            for _ in 0..<2 {
                try click()
                XCTAssertEqual(sent, complete)
            }
        }
        for words in ["\u{1b}[1;9H2", "\u{1b}[1;9H仮", "\u{1b}[1;9He\u{301}", "\u{1b}[2K"] {
            engine.writeVT(Data(words.utf8))
            try click()
            XCTAssertEqual(sent, "", "This row has different words by now")
            try display(canvas)
            try click()
            XCTAssertEqual(sent, complete)
        }
    }

    // [screen.tap] A row can hold several columns. Only the words around the pointer count.
    func testPressComparesTheWordsAroundThePointer() throws {
        let (canvas, engine, _) = try hiddenCanvas()
        defer { canvas.detach(); engine.close() }
        var sent = ""
        canvas.onWriteInput = { sent += String(decoding: $0, as: UTF8.self) }
        let row = "\r\u{1b}[2K[ ] Archive old\u{1b}[1;30H12 out\u{1b}[1;50H仮名"
        // Columns count from 1 here, and the pointer is over the cells 9, 32, and 50, or in a gap.
        let cases: [(change: String, dropped: [CGFloat])] = [
            ("\u{1b}[1;1H[✓]", [8, 20]), ("\u{1b}[1;30H13", [31, 20, 40]), ("\u{1b}[1;50H仮仮", [49, 40]),
            ("\u{1b}[1;17Hones", [8, 20]), ("\u{1b}[1;1H   ", [8, 20]), ("\u{1b}[1;18H⡱", []),
        ]
        for (change, dropped) in cases {
            for col in [8, 20, 31, 40, 49] as [CGFloat] {
                engine.writeVT(Data(row.utf8))
                try display(canvas)
                engine.writeVT(Data(change.utf8))
                sent = ""
                canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas, col))
                canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas, col))
                let click = "\u{1b}[<0;\(Int(col) + 1);1M\u{1b}[<0;\(Int(col) + 1);1m"
                XCTAssertEqual(sent, dropped.contains(col) ? "" : click, "\(change.debugDescription), cell \(col)")
            }
        }
    }

    // [screen.tap] A click ends an open composition. The letters after it move then, so a click on
    // them gives only its text. A click anywhere else acts at once, as in other Mac apps.
    func testClickEndsAnOpenComposition() throws {
        let (canvas, engine, _) = try hiddenCanvas()
        defer { canvas.detach(); engine.close() }
        var sent = ""
        canvas.onWriteInput = { sent += String(decoding: $0, as: UTF8.self) }
        let noRange = NSRange(location: NSNotFound, length: 0)
        // The cursor stands after `First`. The last click is below the last row.
        for (col, row, reports) in [(4, 0, "\u{1b}[<0;5;1M\u{1b}[<0;5;1m"), (5, 0, ""), (8, 0, ""),
                                    (8, 1, "\u{1b}[<0;9;2M\u{1b}[<0;9;2m"), (2, 500, "")] as [(CGFloat, CGFloat, String)] {
            canvas.setMarkedText("か🔎", selectedRange: NSRange(location: 1, length: 0), replacementRange: noRange)
            try display(canvas)
            canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas, col, row))
            XCTAssertFalse(canvas.hasMarkedText())
            canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas, col, row))
            XCTAssertEqual(sent, "か🔎" + reports, "\(col), \(row)")
            sent = ""
        }
    }

    // Pinyin shows a blank between two syllables, and gives its text without it.
    func testInputMethodGivesItsOwnTextForAClick() throws {
        let (canvas, engine, _) = try hiddenCanvas()
        let noRange = NSRange(location: NSNotFound, length: 0)
        let handle = try XCTUnwrap(class_getInstanceMethod(NSTextInputContext.self, #selector(NSTextInputContext.handleEvent(_:))))
        let insert: @convention(block) (NSTextInputContext, NSEvent) -> Bool = { context, _ in
            context.client.insertText("nihao", replacementRange: noRange)
            return false
        }
        let original = method_setImplementation(handle, imp_implementationWithBlock(insert))
        defer { method_setImplementation(handle, original); canvas.detach(); engine.close() }
        var sent = ""
        canvas.onWriteInput = { sent += String(decoding: $0, as: UTF8.self) }
        canvas.setMarkedText("ni hao", selectedRange: NSRange(location: 6, length: 0), replacementRange: noRange)
        try display(canvas)
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas, 8))
        XCTAssertEqual(sent, "nihao")
        XCTAssertFalse(canvas.hasMarkedText())
    }

    func testTextOfAnEndedCompositionGoesInOnce() throws {
        let (canvas, engine, _) = try hiddenCanvas()
        let noRange = NSRange(location: NSNotFound, length: 0)
        let discard = try XCTUnwrap(class_getInstanceMethod(NSTextInputContext.self, #selector(NSTextInputContext.discardMarkedText)))
        var discarded = 0
        let insert: @convention(block) (NSTextInputContext) -> Void = {
            discarded += 1
            $0.client.insertText("か", replacementRange: noRange)
        }
        let original = method_setImplementation(discard, imp_implementationWithBlock(insert))
        defer { method_setImplementation(discard, original); canvas.detach(); engine.close() }
        var sent = ""
        canvas.onWriteInput = { sent += String(decoding: $0, as: UTF8.self) }
        try display(canvas)
        canvas.setMarkedText("か", selectedRange: NSRange(location: 1, length: 0), replacementRange: noRange)
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas, 8))
        XCTAssertEqual(discarded, 1)
        XCTAssertEqual(sent, "か")
        XCTAssertFalse(canvas.hasMarkedText())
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
        XCTAssertEqual(VaporLaunch(arguments: []), .window)
        XCTAssertEqual(VaporLaunch(arguments: ["/Applications/Vapor.app/Contents/MacOS/Vapor"]), .window)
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

    func testVaporHasADockIconAndReopensItsWindowEvenDuringStartup() throws {
        let app = NSApplication.shared
        XCTAssertEqual(VaporAppDelegate().launch.activationPolicy, .regular)
        XCTAssertEqual(VaporLaunch.window.atLaunch(login: true, afterUpdate: false).activationPolicy, .accessory)
        XCTAssertEqual(VaporLaunch.window.atLaunch(login: false, afterUpdate: true).activationPolicy, .accessory)
        XCTAssertEqual(VaporAppDelegate(openRexOnLaunch: true).launch, .rex)
        for visible in [true, false] {
            let delegate = VaporAppDelegate(arguments: ["--menu-bar-only"])
            XCTAssertEqual(delegate.launch.activationPolicy, .accessory)
            XCTAssertFalse(delegate.applicationShouldHandleReopen(app, hasVisibleWindows: visible))
            XCTAssertEqual(delegate.launch, .window)
            XCTAssertEqual(delegate.launch.activationPolicy, .regular)
        }
        let delegate = VaporAppDelegate()
        delegate.application(app, open: [try XCTUnwrap(URL(string: "vapor://window?text=invalid"))])
        XCTAssertEqual(delegate.launch, .menuBar)
        delegate.application(app, open: [try XCTUnwrap(URL(string: "vapor://window"))])
        XCTAssertEqual(delegate.launch, .window)
    }

    func testMenuBarOpensTheWindowAndKeepsCompactAndOptionsClicks() {
        XCTAssertEqual(StatusBarController.clickAction(type: .leftMouseUp, modifiers: []), .window)
        XCTAssertEqual(StatusBarController.clickAction(type: nil, modifiers: []), .window)
        XCTAssertEqual(StatusBarController.clickAction(type: .leftMouseUp, modifiers: .option), .compact)
        XCTAssertEqual(StatusBarController.clickAction(type: .leftMouseUp, modifiers: .control), .options)
        XCTAssertEqual(StatusBarController.clickAction(type: .rightMouseUp, modifiers: .option), .options)
    }

    // [settings.first-run] Closing the small view must not silently choose Later.
    func testReopeningAfterAQuickLookOffersSetupUntilThePersonChoosesLater() throws {
        let compact = hiddenWindow()
        let client = DaemonClient(endpoint: .tcp(host: "127.0.0.1", port: 1), tokenProvider: { nil },
                                  vaporBinaryProvider: { nil }, openRexHandler: { false })
        let screen = VaporPopoverController(daemonClient: client)
        let host = VaporPresentation(screen: screen, presentPopover: { panel in
            compact.contentView = panel.contentViewController?.view
        }, presentWindow: { _ in })
        defer { host.close() }
        let setup = MacSetup(locate: { nil }, proceed: { host.showWindow() })
        func needsSetup() -> Bool { setup.shouldShow(hasScreen: host.hasScreen) }
        XCTAssertTrue(needsSetup())
        host.showPopover()
        XCTAssertFalse(needsSetup(), "Keep an open draft accessible")
        let panel = try XCTUnwrap(host.popover)
        host.popoverDidClose(Notification(name: NSPopover.didCloseNotification, object: panel))
        XCTAssertTrue(needsSetup())

        setup.later()
        XCTAssertNotNil(host.window)
        host.close()
        XCTAssertNil(host.window)
        XCTAssertFalse(needsSetup(), "Remember Later until quit")
    }

    // [screen.select] The same commands reach the first responder in any window.
    func testMainMenuRoutesEditsToTheResponderAndReopenToVapor() throws {
        _ = NSApplication.shared
        let delegate = VaporAppDelegate(arguments: ["--menu-bar-only"])
        let menus = VaporMainMenu(delegate: delegate)
        let edit = try XCTUnwrap(menus.main.item(withTitle: "Edit")?.submenu)
        let commands = edit.items.filter { !$0.isSeparatorItem }
        XCTAssertEqual(commands.map(\.keyEquivalent), ["z", "z", "x", "c", "c", "v", "a"])
        XCTAssertEqual(commands.map { $0.action.map(NSStringFromSelector) },
                       ["undo:", "redo:", "cut:", "copy:", "copyTextBlock:", "paste:", "selectAll:"])
        for item in commands {
            XCTAssertNil(item.target)
            let modifiers: NSEvent.ModifierFlags
            switch item.title {
            case "Redo": modifiers = [.command, .shift]
            case "Copy Text Block": modifiers = [.command, .option]
            default: modifiers = .command
            }
            XCTAssertEqual(item.keyEquivalentModifierMask, modifiers)
        }
        let view = try XCTUnwrap(menus.main.item(withTitle: "View")?.submenu)
        let find = try XCTUnwrap(view.item(withTitle: "Find Sessions…"))
        XCTAssertNil(find.target)
        XCTAssertEqual(find.keyEquivalent, "f")
        XCTAssertEqual(find.action, #selector(DesktopView.findSessions(_:)))
        let back = try XCTUnwrap(view.item(withTitle: "Back"))
        XCTAssertNil(back.target)
        XCTAssertEqual(back.keyEquivalent, "[")
        XCTAssertEqual(back.keyEquivalentModifierMask, .command)
        XCTAssertEqual(back.action, #selector(DesktopView.visitPrevious(_:)))
        let forward = try XCTUnwrap(view.item(withTitle: "Forward"))
        XCTAssertNil(forward.target)
        XCTAssertEqual(forward.keyEquivalent, "]")
        XCTAssertEqual(forward.keyEquivalentModifierMask, .command)
        XCTAssertEqual(forward.action, #selector(DesktopView.visitNext(_:)))
        let pin = try XCTUnwrap(view.item(withTitle: "Open Reference Copy"))
        XCTAssertNil(pin.target)
        XCTAssertEqual(pin.keyEquivalent, "p")
        XCTAssertEqual(pin.keyEquivalentModifierMask, [.command, .shift])
        XCTAssertEqual(pin.action, #selector(DesktopView.pinReader(_:)))
        let reset = try XCTUnwrap(view.item(withTitle: "Actual Size"))
        XCTAssertEqual(reset.keyEquivalentModifierMask, [.command, .option])
        let reopen = try XCTUnwrap(menus.window.item(withTitle: "Show Vapor"))
        XCTAssertTrue(reopen.target === delegate)
        XCTAssertEqual(reopen.action, #selector(VaporAppDelegate.showVaporWindow(_:)))
    }

    private func key(_ characters: String, code: UInt16, in view: NSView,
                     modifiers: NSEvent.ModifierFlags = .command, withoutCommand: String? = nil,
                     isARepeat: Bool = false) throws -> NSEvent {
        try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers,
                                      timestamp: 0, windowNumber: view.window!.windowNumber,
                                      context: nil, characters: characters,
                                      charactersIgnoringModifiers: withoutCommand ?? characters,
                                      isARepeat: isARepeat, keyCode: code))
    }

    // [screen.select] The first responder must accept the same actions as a native text field.
    func testEditActionsReachTheFocusedTerminal() throws {
        let (canvas, engine, window) = try hiddenCanvas()
        let board = NSPasteboard.withUniqueName()
        defer { canvas.detach(); engine.close(); board.releaseGlobally() }
        canvas.pasteboard = board
        window.makeFirstResponder(canvas)
        engine.writeVT(Data("\u{1b}[?2004h".utf8))
        var sent = [Data]()
        canvas.onWriteInput = { sent.append($0) }
        let text = "First line\nSecond café"
        board.setString(text, forType: .string)
        for (name, bytes) in [
            ("selectAll:", "[97;9u"), ("copy:", "[99;9u"), ("cut:", "[120;9u"),
            ("paste:", "[200~" + text + "\u{1b}[201~"), ("undo:", "[122;9u"), ("redo:", "[122;10u")
        ] {
            sent.removeAll()
            let action = NSSelectorFromString(name)
            XCTAssertTrue(window.firstResponder?.tryToPerform(action, with: nil) == true, name)
            XCTAssertEqual(sent, [Data(("\u{1b}" + bytes).utf8)], name)
        }

        sent.removeAll()
        board.clearContents()
        board.setData(Data([1, 2]), forType: .png)
        _ = canvas.tryToPerform(#selector(NSText.paste(_:)), with: nil)
        XCTAssertTrue(sent.isEmpty)
        board.clearContents()
        board.setString("unrelated", forType: .string)
        window.makeFirstResponder(nil)
        _ = canvas.tryToPerform(#selector(NSText.paste(_:)), with: nil)
        _ = canvas.tryToPerform(#selector(NSText.selectAll(_:)), with: nil)
        XCTAssertTrue(sent.isEmpty)
    }

    // [screen.select] Right-clicking an input must not move its cursor or clear its selection.
    func testEditMenuIsAvailableInTheCanvasWithoutSendingAMousePress() throws {
        let (canvas, engine, window) = try hiddenCanvas()
        let board = NSPasteboard.withUniqueName()
        defer { canvas.detach(); engine.close(); board.releaseGlobally() }
        canvas.pasteboard = board
        var sent = [Data]()
        canvas.onWriteInput = { sent.append($0) }
        let edit = try XCTUnwrap(canvas.menu(for: try mouse(.rightMouseDown, in: canvas)))
        XCTAssertTrue(window.firstResponder === canvas)
        XCTAssertTrue(sent.isEmpty)
        let paste = try XCTUnwrap(edit.item(withTitle: "Paste"))
        let select = try XCTUnwrap(edit.item(withTitle: "Select All"))
        XCTAssertFalse(canvas.validateMenuItem(paste))
        board.setString("keep", forType: .string)
        XCTAssertTrue(canvas.validateMenuItem(paste))
        XCTAssertTrue(canvas.validateMenuItem(select))
        canvas.setMarkedText("か", selectedRange: NSRange(location: 1, length: 0),
                             replacementRange: NSRange(location: NSNotFound, length: 0))
        for item in [paste, select] {
            XCTAssertFalse(canvas.validateMenuItem(item))
            _ = canvas.tryToPerform(try XCTUnwrap(item.action), with: item)
        }
        XCTAssertTrue(canvas.hasMarkedText())
        XCTAssertTrue(sent.isEmpty)
    }

    // [screen.select] Adding menu actions must not apply a Command key twice.
    func testEditActionsDeliveredDirectlyToTheFirstResponder() throws {
        let (canvas, engine, window) = try hiddenCanvas()
        let original = NSApp.mainMenu
        defer { NSApp.mainMenu = original }
        NSApp.mainMenu = VaporMainMenu(delegate: VaporAppDelegate()).main
        let board = NSPasteboard.withUniqueName()
        defer { canvas.detach(); engine.close(); board.releaseGlobally() }
        canvas.pasteboard = board
        board.setString("New draft", forType: .string)
        window.makeFirstResponder(canvas)
        var sent = [String]()
        canvas.onWriteInput = { sent.append(String(decoding: $0, as: UTF8.self)) }
        canvas.keyDown(with: try key("a", code: 0x00, in: canvas))
        canvas.keyDown(with: try key("v", code: 0x09, in: canvas))
        XCTAssertEqual(sent, ["\u{1b}[97;9u", "New draft"])
    }

    // The program edits its text with these keys.
    func testCommandEditingKeysReachTheProgram() throws {
        let (canvas, engine, window) = try hiddenCanvas()
        defer { canvas.detach(); engine.close() }
        var sent = ""
        canvas.onWriteInput = { sent += String(decoding: $0, as: UTF8.self) }
        window.makeFirstResponder(canvas)
        // AppKit marks the arrows as function and keypad keys.
        let arrow: NSEvent.ModifierFlags = [.command, .function, .numericPad]
        let keys: [(characters: String, code: UInt16, modifiers: NSEvent.ModifierFlags, bytes: String)] = [
            ("a", 0x00, .command, "[97;9u"), ("c", 0x08, .command, "[99;9u"), ("x", 0x07, .command, "[120;9u"),
            ("z", 0x06, .command, "[122;9u"), ("z", 0x06, [.command, .shift], "[122;10u"),
            ("\u{7f}", 0x33, .command, "[127;9u"),
            ("\u{f702}", 0x7b, arrow, "[1;9D"), ("\u{f702}", 0x7b, arrow.union(.shift), "[1;10D"),
            ("\u{f703}", 0x7c, arrow, "[1;9C"), ("\u{f703}", 0x7c, arrow.union(.shift), "[1;10C"),
            ("\u{f700}", 0x7e, arrow, "[1;9A"), ("\u{f700}", 0x7e, arrow.union(.shift), "[1;10A"),
            ("\u{f701}", 0x7d, arrow, "[1;9B"), ("\u{f701}", 0x7d, arrow.union(.shift), "[1;10B"),
        ]
        for key in keys {
            // Caps Lock changes the letter that AppKit reports, never the shortcut.
            for lock in [[], .capsLock] as [NSEvent.ModifierFlags] {
                let characters = lock.isEmpty ? key.characters : key.characters.uppercased()
                for held in [false, true] {
                    sent = ""
                    XCTAssertTrue(canvas.performKeyEquivalent(with: try self.key(
                        characters, code: key.code, in: canvas, modifiers: key.modifiers.union(lock), isARepeat: held)))
                    XCTAssertEqual(sent, "\u{1b}" + key.bytes)
                }
            }
        }

        // The letter counts, not its place on the keyboard: A on a French layout, C on a Russian one,
        // and X where only Command turns a Dvorak Q into it. The last must never quit the app.
        canvas.onRequestQuit = { XCTFail("Command+X quit the app") }
        for (characters, code, plain, bytes) in [("a", 0x0c, "a", "[97;9u"), ("c", 0x08, "\u{441}", "[99;9u"),
                                                 ("x", 0x07, "q", "[120;9u")] as [(String, UInt16, String, String)] {
            sent = ""
            XCTAssertTrue(canvas.performKeyEquivalent(with: try key(characters, code: code, in: canvas, withoutCommand: plain)))
            XCTAssertEqual(sent, "\u{1b}" + bytes)
        }
    }

    func testOtherCommandKeysStayWithTheApp() throws {
        let (canvas, engine, window) = try hiddenCanvas()
        let pasteboard = NSPasteboard.withUniqueName()
        defer { canvas.detach(); engine.close(); pasteboard.releaseGlobally() }
        canvas.pasteboard = pasteboard
        var sent = ""
        var actions: [String] = []
        canvas.onWriteInput = { sent += String(decoding: $0, as: UTF8.self) }
        canvas.onRequestOpenInRex = { actions.append("rex") }
        canvas.onRequestMove = { actions.append("move") }
        canvas.onRequestClosePopover = { actions.append("close") }
        canvas.onRequestQuit = { actions.append("quit") }
        canvas.onRequestSizePreset = { actions.append("size \($0)") }
        window.makeFirstResponder(canvas)
        for (characters, code) in [("o", 0x1f), ("\r", 0x24), ("w", 0x0d), ("q", 0x0c), ("1", 0x12), ("2", 0x13)]
            as [(String, UInt16)] {
            XCTAssertTrue(canvas.performKeyEquivalent(with: try key(characters, code: code, in: canvas)))
        }
        XCTAssertEqual(actions, ["rex", "move", "close", "quit", "size 0", "size 1"])
        XCTAssertEqual(sent, "")
        pasteboard.clearContents()
        pasteboard.setString("pasted", forType: .string)
        XCTAssertTrue(canvas.performKeyEquivalent(with: try key("v", code: 0x09, in: canvas)))
        XCTAssertEqual(sent, "pasted")

        // On other layouts, too, the letter that Command gives counts. The key for a comma is W
        // where only Command turns Dvorak into QWERTY.
        sent = ""
        actions = []
        for (characters, code, plain) in [("v", 0x09, "\u{43c}"), ("v", 0x09, "k"), ("o", 0x1f, "\u{449}"),
                                          ("w", 0x0d, ","), ("q", 0x0c, "'")] as [(String, UInt16, String)] {
            XCTAssertTrue(canvas.performKeyEquivalent(with: try key(characters, code: code, in: canvas, withoutCommand: plain)))
        }
        XCTAssertFalse(canvas.performKeyEquivalent(with: try key(",", code: 0x2b, in: canvas, withoutCommand: "w")))
        XCTAssertEqual(sent, "pastedpasted")
        XCTAssertEqual(actions, ["rex", "close", "quit"])

        sent = ""
        for (characters, code, modifiers) in [
            ("s", 0x01, .command), ("a", 0x00, [.command, .shift]), ("c", 0x08, [.command, .shift]),
            ("x", 0x07, [.command, .option]), ("z", 0x06, [.command, .control]), ("\u{7f}", 0x33, [.command, .shift]),
            ("\u{f702}", 0x7b, [.command, .option]), ("\u{f702}", 0x7b, [.command, .control]), ("a", 0x00, .control),
        ] as [(String, UInt16, NSEvent.ModifierFlags)] {
            XCTAssertFalse(canvas.performKeyEquivalent(with: try key(characters, code: code, in: canvas, modifiers: modifiers)))
        }
        let selectAll = try key("a", code: 0x00, in: canvas)
        // The program doesn't have the text of an open composition yet. Selecting around it would lose text.
        canvas.setMarkedText("か", selectedRange: NSRange(location: 1, length: 0),
                             replacementRange: NSRange(location: NSNotFound, length: 0))
        XCTAssertFalse(canvas.performKeyEquivalent(with: selectAll))
        XCTAssertFalse(canvas.performKeyEquivalent(with: try key("x", code: 0x07, in: canvas, withoutCommand: "q")))
        XCTAssertEqual(actions, ["rex", "close", "quit"], "Command+X quit the app")
        XCTAssertTrue(canvas.hasMarkedText())
        canvas.unmarkText()
        window.makeFirstResponder(nil)
        XCTAssertFalse(canvas.performKeyEquivalent(with: selectAll))
        window.makeFirstResponder(canvas)
        engine.writeVT(Data("\u{1b}[<u".utf8))
        XCTAssertFalse(canvas.performKeyEquivalent(with: selectAll), "The program didn't ask for these keys")
        XCTAssertEqual(sent, "")
    }

    // The child stands in for `vapor --here`, which copies with OSC 52.
    func testTextCopiedInTheTerminalReachesThePasteboard() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: folder) }
        let copied = "First line\nひとつ 🔎"
        let program = folder.appendingPathComponent("program")
        let source = """
        #!/bin/sh
        printf '\\033]52;c;%s\\033\\\\Copied' '\(Data(copied.utf8).base64EncodedString())'
        exec /bin/cat
        """
        try Data(source.utf8).write(to: program)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: program.path)
        let pasteboard = NSPasteboard.withUniqueName()
        defer { pasteboard.releaseGlobally() }
        pasteboard.declareTypes([.string, .html], owner: nil)
        pasteboard.setString("Older", forType: .string)
        pasteboard.setString("<b>Older</b>", forType: .html)
        let compact = hiddenWindow()
        let client = DaemonClient(endpoint: .tcp(host: "127.0.0.1", port: 1), tokenProvider: { nil },
                                  vaporBinaryProvider: { program.path }, openRexHandler: { false })
        let owner = VaporPopoverController(daemonClient: client)
        defer { owner.teardownTerminalNow(waitForExit: true) }
        owner.terminalView.pasteboard = pasteboard
        let host = VaporPresentation(screen: owner, presentPopover: { panel in
            compact.contentView = panel.contentViewController?.view
        }, presentWindow: { _ in })
        defer { host.close() }
        host.showPopover()
        awaitText("Copied", in: try XCTUnwrap(owner.engine))
        let deadline = Date().addingTimeInterval(5)
        while pasteboard.string(forType: .string) != copied, Date() < deadline {
            _ = RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
        }
        XCTAssertEqual(pasteboard.string(forType: .string), copied)
        XCTAssertNil(pasteboard.string(forType: .html), "An editor would paste the older text")
    }

    // [screen.select] [screen.guard] One Home, one pasteboard and two presentations.
    func testOneNativeDraftFollowsTheRealScreen() throws {
        try followScreen(role: "history")
        try followScreen(role: "review")
    }

    // [queue.answer-once] [queue.person-answers] [screen.select]
    func testNativeAnswersUseTheQueueWithoutReplacingThePrompt() throws {
        for role in ["writing", "several", "other", "permission"] {
            try followScreen(role: role)
        }
    }

    // [screen.select] [screen.widths]
    func testNativeSetupCanChangeOneDefaultAndDeferIt() throws {
        try followScreen(role: "defaults")
    }

    // [sessions.open] [screen.guard]
    func testNativeQueueCanWithdrawWithoutSendingAgain() throws {
        try followScreen(role: "queue")
    }

    // [screen.select] [screen.widths]
    func testNativeReaderKeepsTheSourceThroughZoomAndCopy() throws {
        try followScreen(role: "article")
    }

    private func followScreen(role: String) throws {
        guard !(ProcessInfo.processInfo.environment["VAPOR_MAC_TEST_NATIVE_TERMINAL"] ?? "").isEmpty else {
            return
        }
        let application = NSApplication.shared
        if application.activationPolicy() != .prohibited {
            application.setActivationPolicy(.prohibited)
        }
        guard application.activationPolicy() == .prohibited, !application.isActive else {
            XCTFail("The offscreen test host must stay inactive (policy \(application.activationPolicy().rawValue))")
            return
        }
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: folder) }
        let program = folder.appendingPathComponent("program")
        let source = #"""
        #!/bin/sh
        set -eu
        cd "$(dirname "$0")"
        export HOME="$PWD" VAPOR_HOME_TEST_ROLE=\#(role) VAPOR_HOME_TEST_SAVED="$PWD/saved"
        if [ "$VAPOR_HOME_TEST_ROLE" = queue ]; then export VAPOR_HOME_TEST_RECEIPT=withdraw; fi
        exec "$VAPOR_MAC_TEST_NATIVE_TERMINAL" --exact the_program_in_the_terminal --nocapture
        """#
        try Data(source.utf8).write(to: program)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: program.path)
        let suite = UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let pasteboard = NSPasteboard.withUniqueName()
        defer { pasteboard.releaseGlobally() }
        let compact = hiddenWindow()
        let client = DaemonClient(endpoint: .tcp(host: "127.0.0.1", port: 1), tokenProvider: { nil },
                                  vaporBinaryProvider: { program.path }, openRexHandler: { false })
        let owner = VaporPopoverController(daemonClient: client, defaults: defaults)
        defer { owner.teardownTerminalNow(waitForExit: true) }
        let host = VaporPresentation(screen: owner, presentPopover: { panel in
            compact.contentView = panel.contentViewController?.view
        }, presentWindow: { window in XCTAssertFalse(window.isVisible) })
        defer { host.close() }
        host.showPopover()
        let engine = try XCTUnwrap(owner.engine)
        let pid = try XCTUnwrap(owner.pty?.pid)
        let desktop = owner.desktopView
        let model = desktop.model
        desktop.editor.pasteSource = pasteboard
        func wait(_ reason: String, until condition: () -> Bool) throws {
            let deadline = Date().addingTimeInterval(8)
            while !condition(), Date() < deadline {
                _ = RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
            }
            _ = try XCTUnwrap(condition() ? true : nil, reason)
        }
        try wait("Home did not open") {
            guard let view = model.packet?.overview else { return false }
            return role == "defaults" ? view.review?.defaults == true : view.draft.editable
        }
        XCTAssertFalse(desktop.isHidden)
        XCTAssertTrue(owner.terminalView.isHidden)
        host.showWindow()
        let window = try XCTUnwrap(host.window)
        func checkpoint(_ name: String) throws {
            XCTAssertFalse(window.isVisible)
            XCTAssertFalse(window.isKeyWindow)
            XCTAssertFalse(desktop.isHidden)
            window.contentView?.layoutSubtreeIfNeeded()
            guard let output = ProcessInfo.processInfo.environment["VAPOR_MAC_TEST_SNAPSHOTS"] else { return }
            let bounds = desktop.bounds
            let bitmap = try XCTUnwrap(NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(bounds.width),
                pixelsHigh: Int(bounds.height), bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0))
            desktop.effectiveAppearance.performAsCurrentDrawingAppearance {
                desktop.cacheDisplay(in: bounds, to: bitmap)
            }
            let image = try XCTUnwrap(bitmap.representation(using: .png, properties: [:]))
            try image.write(to: URL(fileURLWithPath: output, isDirectory: true)
                .appendingPathComponent(name + ".png"), options: .withoutOverwriting)
        }
        window.appearance = NSAppearance(named: .aqua)
        window.setContentSize(NSSize(width: 1164, height: 726))
        window.contentView?.layoutSubtreeIfNeeded()
        try wait("wide overview") { (model.packet?.overview?.style[6] ?? 0) > 0 }
        // No test window becomes key on the developer's desktop. Report the simulated focus
        // separately from the native controls under test.
        model.request(["op": "visible", "active": true])
        if role == "queue" {
            let text = "Reply for the café"
            let packet = try XCTUnwrap(model.packet)
            XCTAssertTrue(model.readSession(epoch: packet.epoch, frame: packet.frame, id: "s0"))
            try wait("find session") { model.packet?.overview?.conversation?.enter == true && model.readyForNotice }
            XCTAssertTrue(model.compose(replying: true, text: "", selection: NSRange(location: 0, length: 0)))
            try wait("edit the reply") {
                model.packet?.overview?.draft.reply == "s0" && desktop.editor.isEditable && !model.switching
            }
            pasteboard.setString(text, forType: .string)
            desktop.editor.paste(nil)
            try wait("prepare a queued reply") { model.packet?.overview?.conversation?.queue == true && model.readyForNotice }
            func confirm(_ expected: String) throws {
                try wait("open the review") {
                    model.packet?.overview?.review?.confirm == expected && model.readyForNotice
                }
                window.contentView?.layoutSubtreeIfNeeded()
                let span = try XCTUnwrap(desktop.reviewArea)
                XCTAssertEqual(span.top, 0)
                XCTAssertEqual(span.bottom, span.height)
                model.exposeReview(span)
                try wait("read the displayed review") {
                    model.packet?.overview?.review?.ready == true && model.readyForNotice
                }
                model.confirmReview()
            }
            desktop.review()
            try confirm("Queue reply")
            try wait("wait for the queue receipt") { model.canCheckReply }
            XCTAssertEqual(desktop.editor.string, text)
            XCTAssertFalse(desktop.editor.isEditable)
            XCTAssertFalse(model.checkReply(text: "different", reviewChange: true))
            XCTAssertTrue(model.checkReply(text: text, reviewChange: false))
            XCTAssertFalse(model.checkReply(text: text, reviewChange: true))
            try wait("check without submitting") { model.canCheckReply }
            window.setContentSize(NSSize(width: 480, height: 510))
            window.contentView?.layoutSubtreeIfNeeded()
            try wait("reply on a narrow screen") {
                model.packet?.overview?.style[6] == 0 && !model.resizing && model.canCheckReply
            }
            try checkpoint("queued")
            let buttons = desktop.subviews.compactMap { $0 as? NSButton }.filter { !$0.isHidden }
            let withdraw = try XCTUnwrap(buttons.first { $0.title == "Withdraw…" })
            let check = try XCTUnwrap(buttons.first { $0.title == "Check status" })
            XCTAssertTrue(withdraw.isEnabled && check.isEnabled)
            XCTAssertFalse(withdraw.frame.intersects(check.frame))
            window.setContentSize(NSSize(width: 1164, height: 726))
            window.contentView?.layoutSubtreeIfNeeded()
            try wait("wide reply") { (model.packet?.overview?.style[6] ?? 0) > 0 && model.canCheckReply }
            withdraw.performClick(nil)
            try wait("withdrawal is a separate decision") { model.packet?.overview?.review?.resolution == true }
            XCTAssertEqual(desktop.reader.accessibilityLabel(), "Review pending reply")
            try checkpoint("withdraw-reply")
            try confirm("Withdraw reply")
            try wait("withdrawal restores the draft") {
                model.packet?.overview?.conversation?.status.contains("Draft kept") == true && desktop.editor.isEditable
            }
            XCTAssertEqual(desktop.editor.string, text)
            let records = try String(contentsOf: folder.appendingPathComponent("saved.effects"), encoding: .utf8)
            XCTAssertEqual(records.split(separator: "\n").filter { $0 != "check" }, ["queue", "withdraw"])
            return
        }
        if role == "defaults" {
            try wait("layout of defaults") { !model.resizing && !model.switching && model.packet?.overview?.review?.defaults == true }
            let packet = try XCTUnwrap(model.packet)
            let panel = try XCTUnwrap(packet.overview?.review)
            XCTAssertEqual(panel.confirm, "Save defaults")
            XCTAssertFalse(panel.ready)
            XCTAssertFalse(desktop.editor.isEditable)
            XCTAssertTrue(desktop.reader.isSelectable)
            XCTAssertEqual(desktop.reader.accessibilityLabel(), "Review before saving")
            XCTAssertTrue(desktop.reader.string.contains("Managed"))
            XCTAssertEqual(panel.options.count, 1)
            let label = try XCTUnwrap(panel.options.first)
            XCTAssertTrue(label.hasPrefix("Turn off "))
            try checkpoint("defaults")
            let range = (desktop.reader.string as NSString).range(of: label)
            guard range.location != NSNotFound else { return XCTFail("Missing action for the editable default") }
            let action = try XCTUnwrap(desktop.reader.attributedString().attribute(.link, at: range.location, effectiveRange: nil))
            desktop.reader.clicked(onLink: action, at: range.location)
            try wait("changed default") {
                guard let updated = model.packet?.overview?.review else { return false }
                return updated.key != panel.key && updated.options.first?.hasPrefix("Turn on ") == true && !model.switching
            }
            model.chooseInline(epoch: packet.epoch, frame: packet.frame, index: 0)
            XCTAssertFalse(model.switching)
            window.setContentSize(NSSize(width: 510, height: 402))
            window.contentView?.layoutSubtreeIfNeeded()
            try wait("narrow setup") { model.packet?.overview?.style[6] == 0 && !model.resizing && !model.switching }
            try checkpoint("defaults-narrow")
            let buttons = desktop.subviews.compactMap { $0 as? NSButton }.filter { !$0.isHidden }
            let later = try XCTUnwrap(buttons.first { $0.title == "Later" })
            let save = try XCTUnwrap(buttons.first { $0.title == "Save defaults" })
            XCTAssertFalse(save.isEnabled)
            XCTAssertFalse(save.frame.intersects(later.frame))
            XCTAssertTrue(buttons.contains { $0.title == "Change a default…" })
            later.performClick(nil)
            try wait("deferred setup") { model.packet?.overview?.review == nil && desktop.editor.isEditable }
            XCTAssertFalse(FileManager.default.fileExists(atPath: folder.appendingPathComponent("saved.effects").path))
            XCTAssertEqual(owner.pty?.pid, pid)
            return
        }
        if role == "article" {
            let original = "🍇 café\n# Release plan\n\nTry **local mode** with `vapor home`.\n\n## Checks\n\n```sh\nvapor --version\n```\n\nVerify the preview before sending."
            let list = try XCTUnwrap(model.packet)
            XCTAssertTrue(model.readSession(epoch: list.epoch, frame: list.frame, id: "s5"))
            try wait("open release notes") { model.packet?.overview?.reading == "s5" && model.canPin }
            let initial = desktop.reader.string
            let revision = model.packet?.revision
            desktop.pinReader(nil)
            try wait("open a read-only copy") { desktop.reference != nil }
            let copy = try XCTUnwrap(desktop.reference)
            XCTAssertFalse(copy.reader.isEditable)
            XCTAssertEqual(copy.reader.string, initial)
            XCTAssertFalse(copy.window.isVisible, "Keep the offscreen test inactive")
            XCTAssertEqual(model.packet?.revision, revision)
            let marker = NSRange(location: 0, length: 1)
            copy.reader.setSelectedRange(marker)
            XCTAssertTrue(model.browse(frame: try XCTUnwrap(model.packet?.frame), page: 2))
            let reader = desktop.reader
            try wait("formatted activity") { reader.string.contains(original) && reader.string.contains("Failed  No preview") }
            let address = "https://example.invalid/review?tab=1#approval"
            let inspect = (reader.string as NSString).range(of: "Inspect link…")
            guard inspect.location != NSNotFound else { return XCTFail("Missing link review") }
            let link = try XCTUnwrap(reader.attributedString().attribute(.link, at: inspect.location, effectiveRange: nil))
            reader.clicked(onLink: link, at: inspect.location)
            try wait("review full address") { model.packet?.overview?.review?.address != nil }
            let index = try XCTUnwrap(model.packet?.overview?.review?.address)
            XCTAssertEqual(model.packet?.overview?.reader[index].text, address)
            XCTAssertEqual(model.packet?.overview?.review?.confirm, "Open in browser")
            reader.copyDestination = pasteboard
            let copyLink = try XCTUnwrap(desktop.subviews.compactMap { $0 as? NSButton }.first {
                !$0.isHidden && $0.title == "Copy link"
            })
            copyLink.performClick(nil)
            XCTAssertEqual(pasteboard.string(forType: .string), address)
            XCTAssertEqual(model.packet?.revision, revision)
            try checkpoint("link-review")
            model.cancelReview()
            try wait("return from address") {
                model.packet?.overview?.review == nil && reader.string.contains(original)
            }
            XCTAssertFalse(reader.copyAddress(at: index, matching: address))
            XCTAssertEqual(copy.reader.string, initial)
            func attribute(_ key: NSAttributedString.Key, _ phrase: String) -> Any? {
                let range = (reader.string as NSString).range(of: phrase)
                guard range.location != NSNotFound else { return nil }
                return reader.attributedString().attribute(key, at: range.location, effectiveRange: nil)
            }
            func font(_ phrase: String) throws -> NSFont {
                try XCTUnwrap(attribute(.font, phrase) as? NSFont)
            }
            let size = try font("Try **").pointSize
            XCTAssertGreaterThan(try font("# Release plan").pointSize, size)
            XCTAssertFalse(try font("Try **").isFixedPitch)
            XCTAssertTrue(try font("vapor home").isFixedPitch)
            XCTAssertTrue(try font("vapor --version").isFixedPitch)
            for phrase in ["+ REVIEW", "- DRAFT", "Failed  No preview"] {
                XCTAssertNotNil(attribute(.backgroundColor, phrase))
            }
            XCTAssertTrue(try font("# just a command").isFixedPitch)
            try checkpoint("article")
            let selection = (reader.string as NSString).range(of: "café")
            reader.setSelectedRange(selection)
            desktop.increase()
            try wait("reflow with larger type") { ((try? font("Try **").pointSize) ?? 0) > size }
            XCTAssertEqual(reader.selectedRange(), selection)
            reader.copyDestination = pasteboard
            XCTAssertTrue(reader.copyBlock(try XCTUnwrap(reader.block(containing: selection))))
            XCTAssertEqual(pasteboard.string(forType: .string), original)
            desktop.toggleSessions(nil)
            window.appearance = NSAppearance(named: .darkAqua)
            window.setContentSize(NSSize(width: 480, height: 560))
            try wait("one reader column") { !model.resizing && desktop.bounds.width == 480 }
            XCTAssertFalse(reader.isHiddenOrHasHiddenAncestor)
            try checkpoint("article-narrow")
            XCTAssertEqual(copy.reader.selectedRange(), marker)
            XCTAssertEqual(copy.reader.string, initial)
            XCTAssertTrue(copy === desktop.reference)
            try wait("activity can replace the copy") { model.canPin && model.packet?.overview?.style[6] == 0 }
            let menu = NSMenuItem(title: "", action: #selector(DesktopView.pinReader(_:)), keyEquivalent: "p")
            XCTAssertTrue(desktop.validateMenuItem(menu))
            desktop.showList()
            XCTAssertTrue(reader.isHiddenOrHasHiddenAncestor)
            XCTAssertFalse(desktop.validateMenuItem(menu))
            desktop.pinReader(nil)
            XCTAssertTrue(copy === desktop.reference)
            copy.window.close()
            try wait("release reference") { desktop.reference == nil && model.packet?.overview?.reference == nil }
            XCTAssertTrue(copy.reader.string.isEmpty)
            XCTAssertEqual(reader.selectedRange(), selection)
            XCTAssertEqual(owner.pty?.pid, pid)
            return
        }
        if ["writing", "several", "other", "permission"].contains(role) {
            let prompt = "Keep this prompt"
            let words = "SQLite\nfor the café"
            let written = role == "other" ? "Postgres\n" + words : words
            pasteboard.setString(prompt, forType: .string)
            desktop.editor.paste(nil)
            try wait("the prompt and the question") {
                guard let view = model.packet?.overview else { return false }
                return view.draft.text == prompt && (role == "permission" ? view.permission : view.question) == true
            }
            func begin() throws {
                model.beginReview(prompt: false, text: prompt)
                try wait("open the question") { model.packet?.overview?.review != nil && !model.switching }
                window.contentView?.layoutSubtreeIfNeeded()
            }
            func pick(_ index: Int, selected: [Int]) throws {
                desktop.chooseAnswer()
                let palette = desktop.palette
                let choice = try XCTUnwrap(palette.visible.firstIndex { $0.target == .answer(index) })
                palette.search.stringValue = palette.visible[choice].title
                palette.filter()
                XCTAssertEqual(palette.visible.count, 1)
                XCTAssertTrue(palette.control(palette.search, textView: NSTextView(),
                                               doCommandBy: #selector(NSResponder.insertNewline(_:))))
                try wait("apply the choice") {
                    model.packet?.overview?.review?.checked == selected && !model.switching
                }
            }
            func tapAnswer(_ label: String, selected: [Int], writing: Bool = false) throws {
                let reader = desktop.reader
                let range = (reader.string as NSString).range(of: label)
                guard range.location != NSNotFound else { return XCTFail("Missing answer action \(label)") }
                let action = try XCTUnwrap(reader.attributedString().attribute(.link, at: range.location, effectiveRange: nil))
                reader.clicked(onLink: action, at: range.location)
                try wait("choose in the reader") {
                    model.packet?.overview?.review?.checked == selected &&
                        model.packet?.overview?.review?.editing == writing && !model.switching
                }
            }
            try begin()
            if role == "permission" {
                let panel = try XCTUnwrap(model.packet?.overview?.review)
                XCTAssertEqual(panel.permission, true)
                XCTAssertEqual(panel.confirm, "Send decision")
                XCTAssertTrue(panel.checked.isEmpty)
                XCTAssertFalse(panel.ready)
                XCTAssertTrue(desktop.reader.string.contains("make **check**\nverify 'café'"))
                XCTAssertTrue(desktop.reader.string.contains("could not verify"))
                desktop.review()
                try tapAnswer("Choose 1", selected: [0])
                try pick(1, selected: [1])
                XCTAssertTrue(desktop.reader.string.contains("Your decision · Reject"))
            } else if role == "several" {
                try tapAnswer("Select 3", selected: [2])
                try pick(1, selected: [1, 2])
                try tapAnswer("Select 1", selected: [0, 1, 2])
                try tapAnswer("Remove 2", selected: [0, 2])
                XCTAssertFalse(desktop.editor.isEditable)
                XCTAssertTrue(desktop.reader.string.contains("✓ 1. Redis"))
                XCTAssertTrue(desktop.reader.string.contains("✓ 3. In memory"))
            } else {
                if role == "other" {
                    try pick(1, selected: [1])
                    try tapAnswer("Write…", selected: [1], writing: true)
                }
                try wait("the queue field") { desktop.editor.isEditable && desktop.editor.string.isEmpty }
                XCTAssertTrue(window.firstResponder === desktop.editor)
                XCTAssertTrue(desktop.editor.accessibilityLabel()?.hasPrefix("Answer to ") == true)
                _ = pasteboard.clearContents()
                pasteboard.setString(words, forType: .string)
                desktop.editor.paste(nil)
                try wait("the pasted answer") { model.packet?.overview?.draft.text == words && model.canRefreshEditor }
                desktop.editor.selectAll(nil)
                XCTAssertEqual(desktop.editor.selectedRange(), NSRange(location: 0, length: words.utf16.count))
                model.history(redo: false)
                try wait("undo the answer") { desktop.editor.string.isEmpty && model.canRefreshEditor }
                model.history(redo: true)
                try wait("restore the answer") { desktop.editor.string == words && model.canRefreshEditor }
                window.setContentSize(NSSize(width: 510, height: 402))
                window.contentView?.layoutSubtreeIfNeeded()
                try wait("the answer field at the narrower width") {
                    model.packet?.overview?.style[6] == 0 && !model.resizing
                }
                try checkpoint(role + "-field")
                XCTAssertFalse(desktop.editor.isHiddenOrHasHiddenAncestor)
                XCTAssertGreaterThan(desktop.editor.visibleRect.height, 10)
                XCTAssertFalse(desktop.reader.isHiddenOrHasHiddenAncestor)
                desktop.previewDraft(nil)
                try wait("the whole answer") {
                    model.packet?.overview?.review?.written == true && desktop.reader.string.contains(written)
                }
                XCTAssertFalse(desktop.editor.isEditable)
                XCTAssertTrue(window.firstResponder === desktop.reader)
                desktop.previewDraft(nil)
                if role == "writing" {
                    desktop.chooseAnswer()
                    try wait("edit the same answer") { desktop.editor.isEditable && desktop.editor.string == words }
                    desktop.previewDraft(nil)
                    try wait("the changed preview") { model.packet?.overview?.review?.written == true }
                }
            }
            try checkpoint(role + "-review")
            XCTAssertFalse(model.packet?.overview?.review?.ready ?? true)
            XCTAssertEqual(model.packet?.overview?.draft.text, prompt)
            XCTAssertTrue(desktop.editor.isHiddenOrHasHiddenAncestor)
            model.cancelReview()
            try wait("the original document") { desktop.editor.isEditable && desktop.editor.string == prompt }
            if role == "writing" {
                try begin()
                XCTAssertEqual(desktop.editor.string, words)
            }
            XCTAssertFalse(FileManager.default.fileExists(atPath: folder.appendingPathComponent("saved.effects").path))
            XCTAssertEqual(owner.pty?.pid, pid)
            return
        }
        if role == "review" {
            let draft = (1...75).map { "Line \($0) · Check the next item" }.joined(separator: "\n")
            pasteboard.setString(draft, forType: .string)
            desktop.editor.paste(nil)
            try wait("reviewable draft") {
                model.packet?.overview?.draft.text == draft && model.packet?.overview?.launch == true
            }
            desktop.previewDraft(nil)
            try wait("review") { model.packet?.overview?.review != nil }
            try checkpoint("review")
            XCTAssertTrue(desktop.subviews.compactMap { $0 as? NSTextField }.contains {
                $0.stringValue == "Review before sending" && !$0.isHidden
            })
            let start = try XCTUnwrap(desktop.reviewArea)
            XCTAssertEqual(start.top, 0)
            XCTAssertLessThan(start.bottom, start.height)
            XCTAssertFalse(desktop.editor.isEditable)
            desktop.reader.scrollToEndOfDocument(nil)
            let skipped = try XCTUnwrap(desktop.reviewArea)
            XCTAssertGreaterThan(skipped.top, start.bottom)
            // The window stays offscreen. Present its actual measured spans
            // explicitly and check the same Home that owns the draft.
            model.exposeReview(skipped)
            let afterHold = Date().addingTimeInterval(0.55)
            try wait("hold at end") { Date() >= afterHold }
            XCTAssertEqual(model.packet?.overview?.review?.through, 0)
            XCTAssertFalse(model.packet?.overview?.review?.ready ?? true)
            for _ in 0..<10 {
                let panel = try XCTUnwrap(model.packet?.overview?.review)
                if panel.complete { break }
                desktop.showUnread()
                window.contentView?.layoutSubtreeIfNeeded()
                let span = try XCTUnwrap(desktop.reviewArea)
                XCTAssertLessThanOrEqual(span.top, panel.through)
                XCTAssertGreaterThan(span.bottom, panel.through)
                model.exposeReview(span)
                try wait("present the next section") {
                    model.packet?.overview?.review?.through == span.bottom
                }
            }
            XCTAssertTrue(model.packet?.overview?.review?.ready == true)
            desktop.review()
            XCTAssertFalse(FileManager.default.fileExists(atPath: folder.appendingPathComponent("saved.effects").path))
            model.cancelReview()
            try wait("cancel without delivery") { model.packet?.overview?.review == nil }
            XCTAssertEqual(desktop.editor.string, draft)
            XCTAssertFalse(FileManager.default.fileExists(atPath: folder.appendingPathComponent("saved.effects").path))
            return
        }
        try checkpoint("overview")
        let toolbar = desktop.toolbar
        func pages() -> [String] { toolbar.buttons.map(\.title) }
        func visit(_ index: Int) {
            window.contentView?.layoutSubtreeIfNeeded()
            XCTAssertFalse(toolbar.isHidden, "Link \(index) needs \(toolbar.intrinsicContentSize) in \(desktop.bounds)")
            XCTAssertTrue(toolbar.isEnabled)
            guard toolbar.buttons.indices.contains(index) else { return XCTFail("Missing shortcut") }
            toolbar.buttons[index].performClick(nil)
        }
        XCTAssertEqual(pages(), ["Overview", "Needs you", "Missions", "Usage"])
        XCTAssertEqual(toolbar.buttons.first?.accessibilityLabel(), "Overview, current page")
        let controls = toolbar.subviews.compactMap { $0 as? DesktopActionButton }
        XCTAssertEqual(controls.map(\.title), pages())
        let usage = try XCTUnwrap(controls.last)
        XCTAssertEqual(usage.accessibilityLabel(), "Usage and connections")
        XCTAssertTrue(usage.isAccessibilityElement())
        XCTAssertEqual(usage.accessibilityRole(), .button)
        XCTAssertTrue(usage.isAccessibilityEnabled())
        XCTAssertTrue(usage.wantsLayer)
        let initialFrame = model.packet?.frame
        usage.trackPress {
            let frame = usage.frame
            usage.frame.origin.x += 20
            XCTAssertFalse(usage.stillCurrent)
            _ = usage.sendAction(usage.action, to: usage.target)
            usage.frame = frame
        }
        XCTAssertEqual(model.packet?.frame, initialFrame)
        XCTAssertTrue(usage.accessibilityPerformPress())
        try wait("usage shortcut") { model.packet?.overview?.controls?.page == 5 }
        XCTAssertEqual(usage.accessibilityLabel(), "Usage and connections, current page")
        visit(0)
        try wait("overview shortcut") { model.packet?.overview?.controls?.page == 0 }
        desktop.choosePage(nil)
        XCTAssertFalse(desktop.palette.isHidden)
        try checkpoint("go-to")
        XCTAssertEqual(desktop.accessibilityChildren()?.count, 1)
        XCTAssertTrue(desktop.accessibilityChildren()?.first as? NSView === desktop.palette)
        XCTAssertTrue(desktop.palette.isAccessibilityElement())
        XCTAssertEqual(desktop.palette.accessibilityLabel(), "Go to")
        XCTAssertFalse(usage.accessibilityPerformPress())
        desktop.palette.dismiss()
        XCTAssertTrue(usage.isEnabled)
        XCTAssertEqual(desktop.editor.accessibilityLabel(), "Prompt")
        XCTAssertEqual(desktop.search.accessibilityLabel(), "Find sessions")
        XCTAssertEqual(desktop.table.accessibilityLabel(), "Sessions")
        XCTAssertEqual(desktop.reader.accessibilityLabel(), "Session reader")
        XCTAssertGreaterThan(desktop.accessibilityChildren()?.count ?? 0, 1)
        let balances = try XCTUnwrap(desktop.subviews.compactMap { $0 as? NSStackView }.first {
            !$0.isHidden && $0.arrangedSubviews.count == 3
        })
        desktop.toggleSessions(nil)
        XCTAssertTrue(desktop.search.isHidden)
        XCTAssertFalse(balances.isHidden)
        XCTAssertEqual(balances.arrangedSubviews.count, 3)
        try checkpoint("collapsed")
        desktop.toggleSessions(nil)
        XCTAssertFalse(desktop.search.isHidden)
        XCTAssertFalse(balances.isHidden)
        XCTAssertEqual(desktop.table.numberOfRows, 13)
        XCTAssertTrue(desktop.table.visibleRect.contains(desktop.table.rect(ofRow: 12)))
        XCTAssertGreaterThan(desktop.table.rect(ofRow: 1).height, desktop.table.rect(ofRow: 12).height)
        for row in 0..<desktop.table.numberOfRows {
            let cell = try XCTUnwrap(desktop.table.view(atColumn: 0, row: row, makeIfNecessary: true))
            cell.layoutSubtreeIfNeeded()
            let item = try XCTUnwrap(model.packet?.overview?.rows[row])
            let labels = cell.subviews.compactMap { $0 as? NSTextField }.filter { !$0.isHidden }
            XCTAssertEqual(labels.count, item.extraContext ? 3 : 2)
            if item.extraContext { XCTAssertEqual(labels.last?.stringValue, item.context) }
            let badge = try XCTUnwrap(cell.subviews.compactMap { $0 as? NSImageView }.first)
            XCTAssertNotNil(badge.image)
            XCTAssertTrue(labels.allSatisfy { $0.frame.minX >= badge.frame.maxX })
            for label in labels {
                let text = ceil(label.attributedStringValue.size().width)
                XCTAssertGreaterThanOrEqual(label.visibleRect.width, text, label.stringValue)
                let field = try XCTUnwrap(label.cell)
                XCTAssertGreaterThanOrEqual(field.drawingRect(forBounds: label.bounds).width, text, label.stringValue)
            }
        }
        let reviewButton = try XCTUnwrap(desktop.subviews.compactMap { $0 as? NSButton }.first {
            !$0.isHidden && $0.title == "Review prompt…"
        })
        XCTAssertFalse(reviewButton.isEnabled)
        let phrase = "draft 123 👩🏽‍💻\ncafé 更新"
        pasteboard.setString(phrase, forType: .string)
        desktop.editor.paste(nil)
        try wait("paste") { model.packet?.overview?.draft.text == phrase }
        desktop.editor.undo(nil)
        try wait("undo") { model.packet?.overview?.draft.text == "" && desktop.editor.string.isEmpty }
        desktop.editor.redo(nil)
        try wait("redo") { model.packet?.overview?.draft.text == phrase && desktop.editor.string == phrase }
        let page = try XCTUnwrap(model.packet)
        let choice = try XCTUnwrap(page.overview?.filters?.first(where: { $0.label == "Needs you" }))
        XCTAssertFalse(desktop.filterButton.isHidden)
        XCTAssertNotNil(desktop.filterButton.image)
        XCTAssertLessThanOrEqual(desktop.search.frame.maxX, desktop.filterButton.frame.minX)
        XCTAssertTrue(model.filter(epoch: page.epoch, frame: page.frame, section: choice.index))
        try wait("show only sessions needing attention") { model.packet?.overview?.filter == choice.index }
        XCTAssertEqual(desktop.table.numberOfRows, choice.count)
        XCTAssertTrue(model.packet?.overview?.rows.allSatisfy { $0.status == choice.label } == true)
        XCTAssertEqual(desktop.editor.string, phrase)
        try checkpoint("filtered")
        func follow(_ label: String, after heading: String? = nil) throws {
            let text = desktop.reader.string as NSString
            let start = heading.map { NSMaxRange(text.range(of: $0)) } ?? 0
            guard start <= text.length else { return XCTFail("Missing reader heading") }
            let range = text.range(of: label, options: [], range: NSRange(location: start, length: text.length - start))
            guard range.location != NSNotFound else { return XCTFail("Missing reader action \(label)") }
            let action = try XCTUnwrap(desktop.reader.attributedString().attribute(.link, at: range.location, effectiveRange: nil))
            desktop.reader.clicked(onLink: action, at: range.location)
        }
        let list = try XCTUnwrap(model.packet)
        let waiting = try XCTUnwrap(list.overview?.rows.first { $0.excerpt?.text.contains("counters") == true })
        XCTAssertTrue(model.readSession(epoch: list.epoch, frame: list.frame, id: waiting.id))
        try wait("open the session with its request") { model.packet?.overview?.reading == waiting.id }
        try checkpoint("session-request")
        try follow("Review request")
        try wait("review this session's question") { model.packet?.overview?.currentRequest == 1 }
        XCTAssertEqual(desktop.editor.string, phrase)
        XCTAssertNil(model.packet?.overview?.review)
        let request = try XCTUnwrap(model.packet)
        XCTAssertTrue(model.selectRequest(epoch: request.epoch, frame: request.frame, index: 0))
        try wait("return to the first request") { model.packet?.overview?.currentRequest == 0 }
        visit(0)
        try wait("go back to the overview") { model.packet?.overview?.controls?.page == 0 }
        let filtered = try XCTUnwrap(model.packet)
        XCTAssertTrue(model.filter(epoch: filtered.epoch, frame: filtered.frame, section: 0))
        try wait("restore sessions") { desktop.table.numberOfRows == 13 }
        desktop.search.stringValue = "flaky"
        desktop.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: desktop.search))
        try wait("find") {
            model.packet?.overview?.query == "flaky" && model.packet?.overview?.waiting == false
        }
        let title = "Fix the flaky upload test"
        let session = try XCTUnwrap(model.packet?.overview?.rows.first(where: { $0.title == title }))
        let index = try XCTUnwrap(model.packet?.overview?.rows.firstIndex(of: session))
        XCTAssertEqual(index, 0)
        XCTAssertTrue(desktop.control(desktop.search, textView: NSTextView(), doCommandBy: #selector(NSResponder.insertNewline(_:))))
        try wait("read") { model.packet?.overview?.selected == session.id }
        XCTAssertEqual(pages(), ["Overview", "Latest answer", "Activity"])
        XCTAssertFalse(usage.accessibilityPerformPress(), "A retired shortcut must not change pages")
        try checkpoint("session-links")
        visit(2)
        try wait("direct activity") { model.packet?.overview?.controls?.page == 2 }
        XCTAssertEqual(model.packet?.overview?.selected, session.id)
        XCTAssertEqual(desktop.editor.string, phrase)
        let activity = try XCTUnwrap(model.packet)
        XCTAssertFalse(model.readSession(epoch: "expired", frame: activity.frame, id: session.id))
        XCTAssertFalse(model.readSession(epoch: activity.epoch, frame: page.frame, id: session.id))
        XCTAssertFalse(model.readSession(epoch: activity.epoch, frame: activity.frame, id: "absent"))
        desktop.choosePage(nil)
        desktop.palette.search.stringValue = "upload test \(session.folder)"
        desktop.palette.filter()
        XCTAssertEqual(desktop.palette.visible.map(\.target), [.session(session.id)])
        try checkpoint("jump-to-session")
        XCTAssertTrue(desktop.palette.control(desktop.palette.search, textView: NSTextView(),
                                             doCommandBy: #selector(NSResponder.insertNewline(_:))))
        try wait("back to latest") { model.packet?.overview?.controls?.page == 1 }
        XCTAssertEqual(model.packet?.overview?.selected, session.id)
        XCTAssertEqual(model.packet?.overview?.query, "flaky")
        XCTAssertEqual(model.packet?.revision, activity.revision)
        XCTAssertEqual(desktop.editor.string, phrase)
        visit(2)
        try wait("reopen activity") { model.packet?.overview?.controls?.page == 2 }
        visit(1)
        try wait("latest answer link") { model.packet?.overview?.controls?.page == 1 }
        let beforeRequests = try XCTUnwrap(model.packet)
        XCTAssertTrue(model.browse(frame: beforeRequests.frame, page: 3))
        try wait("matching request list") { model.packet?.overview?.requests?.count == 4 }
        let inbox = try XCTUnwrap(model.packet)
        let requests = try XCTUnwrap(desktop.subviews.compactMap { $0 as? NSButton }.first {
            !$0.isHidden && $0.isEnabled && $0.title == "Requests…"
        })
        XCTAssertFalse(model.selectRequest(epoch: "expired", frame: inbox.frame, index: 1))
        XCTAssertFalse(model.selectRequest(epoch: inbox.epoch, frame: beforeRequests.frame, index: 1))
        XCTAssertFalse(model.selectRequest(epoch: inbox.epoch, frame: inbox.frame, index: 4))
        requests.performClick(nil)
        desktop.palette.search.stringValue = "counters"
        desktop.palette.filter()
        XCTAssertEqual(desktop.palette.visible.map(\.target), [.request(1)])
        XCTAssertTrue(desktop.palette.control(desktop.palette.search, textView: NSTextView(),
                                             doCommandBy: #selector(NSResponder.insertNewline(_:))))
        try wait("second request selected") { model.packet?.overview?.currentRequest == 1 }
        XCTAssertEqual(model.packet?.overview?.selected, session.id)
        XCTAssertEqual(model.packet?.revision, beforeRequests.revision)
        XCTAssertEqual(desktop.editor.string, phrase)
        XCTAssertNil(model.packet?.overview?.review)
        XCTAssertTrue(desktop.reader.string.contains("Which store should hold the counters?"))
        try checkpoint("requests")
        // [queue.changed] [settings.now] Follow the heading itself.
        // A settings link can only open a preview. Cancel keeps the draft.
        try follow("Select request")
        try wait("return through the first heading") { model.packet?.overview?.currentRequest == 0 }
        XCTAssertNil(model.packet?.overview?.review)
        let updated = try XCTUnwrap(model.packet)
        XCTAssertTrue(model.browse(frame: updated.frame, page: 6))
        try wait("settings") { model.packet?.overview?.controls?.page == 6 }
        XCTAssertTrue(model.packet?.overview?.links?.isEmpty == true)
        try checkpoint("settings")
        let settingsStop = try XCTUnwrap(model.packet?.overview?.visits?.current)
        try wait("go back available") { model.canTravel(forward: false) }
        XCTAssertTrue(desktop.performKeyEquivalent(with: try key("[", code: 0x21, in: desktop)))
        try wait("return to the first request") {
            model.packet?.overview?.controls?.page == 3 &&
                model.packet?.overview?.currentRequest == 0 && model.canTravel(forward: true)
        }
        XCTAssertEqual(desktop.editor.string, phrase)
        XCTAssertTrue(desktop.performKeyEquivalent(with: try key("]", code: 0x1E, in: desktop)))
        try wait("return to the same settings page") {
            model.packet?.overview?.controls?.page == 6 &&
                model.packet?.overview?.visits?.current == settingsStop && model.canTravel(forward: false)
        }
        XCTAssertFalse(model.travel(forward: true))
        try follow("Review turning off…", after: "Continue incomplete turns")
        try wait("review one change") { model.packet?.overview?.review?.confirm == "Turn off" }
        XCTAssertTrue(desktop.reader.string.contains("Continue incomplete turns"))
        XCTAssertTrue(desktop.reader.string.contains("After saving · Off"))
        try checkpoint("setting-review")
        XCTAssertFalse(model.travel(forward: false))
        model.cancelReview()
        try wait("cancel the change") { model.packet?.overview?.review == nil }
        XCTAssertEqual(model.packet?.overview?.controls?.page, 6)
        XCTAssertEqual(desktop.editor.string, phrase)
        let currentPage = try XCTUnwrap(model.packet)
        XCTAssertTrue(model.browse(frame: currentPage.frame, page: 5))
        try wait("usage") { model.packet?.overview?.controls?.page == 5 }
        try checkpoint("usage")
        try follow("Review refresh…")
        try wait("usage review") { model.packet?.overview?.review?.confirm == "Read again" }
        XCTAssertTrue(desktop.reader.string.contains("local clients"))
        try checkpoint("usage-review")
        model.cancelReview()
        try wait("cancel usage review") { model.packet?.overview?.review == nil }
        XCTAssertEqual(model.packet?.overview?.controls?.page, 5)
        XCTAssertEqual(desktop.editor.string, phrase)
        let original = try XCTUnwrap(model.packet)
        XCTAssertTrue(model.browse(frame: original.frame, page: 4))
        try wait("mission reader") { model.packet?.overview?.workers?.isEmpty == false }
        let summaries = desktop.reader.string as NSString
        XCTAssertTrue(desktop.reader.string.split(separator: "\n").contains {
            $0.contains("Answer new issues") && $0.contains("4 P1 unassigned")
        })
        let unassigned = summaries.range(of: "4 P1 unassigned")
        let triage = summaries.range(of: "Six answered today")
        XCTAssertLessThan(unassigned.location, triage.location)
        XCTAssertNotEqual(triage.location, NSNotFound)
        try checkpoint("missions")
        try follow("Details")
        try wait("open the first mission") { model.packet?.overview?.mission == "m0" }
        try checkpoint("mission-detail")
        try follow("Read session")
        try wait("read the worker from its mission") { model.packet?.overview?.reading == "m0-w0" }
        try follow("Mission")
        try wait("return to the worker's mission") { model.packet?.overview?.mission == "m0" }
        try follow("All missions")
        try wait("return to the summaries") { model.packet?.overview?.mission == nil }
        try follow("Details", after: "Answer new issues")
        try wait("read the latest worker reports") { model.packet?.overview?.mission == "m2" }
        let reports = desktop.reader.string as NSString
        XCTAssertTrue(desktop.reader.string.contains("Current findings · 4 unassigned · 4 P1 pending"))
        let result = reports.range(of: "w1 result #4")
        let problem = reports.range(of: "w1 problem #3")
        let review = reports.range(of: "Status without these reports")
        XCTAssertLessThan(result.location, problem.location)
        XCTAssertLessThan(problem.location, review.location)
        XCTAssertNotEqual(review.location, NSNotFound)
        try checkpoint("mission-reports")
        XCTAssertFalse(desktop.reader.string.contains("The first check timed out."))
        try follow("Show log")
        try wait("read the problem in the log") { desktop.reader.string.contains("The first check timed out.") }
        try checkpoint("mission-log")
        try follow("Hide log")
        try wait("return to the summary") { !desktop.reader.string.contains("The first check timed out.") }
        try follow("All missions")
        try wait("back from the reports") { model.packet?.overview?.mission == nil }
        let missions = try XCTUnwrap(model.packet)
        let worker = try XCTUnwrap(missions.overview?.workers?.firstIndex(where: { $0.label.hasPrefix("Fix the resize test") }))
        XCTAssertTrue(desktop.subviews.compactMap { $0 as? NSButton }.contains {
            !$0.isHidden && $0.isEnabled && $0.title == "Workers…"
        })
        XCTAssertFalse(model.inspectWorker(epoch: "retired", frame: missions.frame, index: worker))
        XCTAssertFalse(model.inspectWorker(epoch: missions.epoch, frame: original.frame, index: worker))
        XCTAssertFalse(model.inspectWorker(epoch: missions.epoch, frame: missions.frame, index: -1))
        XCTAssertTrue(model.inspectWorker(epoch: missions.epoch, frame: missions.frame, index: worker))
        try wait("read one worker") { model.packet?.overview?.reading == "m0-w0" }
        XCTAssertTrue(desktop.reader.string.hasPrefix("Fix the resize test"))
        XCTAssertEqual(model.packet?.overview?.selected, session.id)
        XCTAssertEqual(model.packet?.revision, original.revision)
        XCTAssertEqual(model.packet?.overview?.draft.text, phrase)
        try checkpoint("worker")
        let back = try XCTUnwrap(desktop.subviews.compactMap { $0 as? NSButton }.first {
            !$0.isHidden && $0.isEnabled && $0.title == "Missions"
        })
        back.performClick(nil)
        try wait("return to missions") { model.packet?.overview?.worker == nil }
        let restored = try XCTUnwrap(model.packet)
        XCTAssertEqual(restored.overview?.controls?.page, 4)
        XCTAssertTrue(model.browse(frame: restored.frame, page: 1))
        try wait("same session") { model.packet?.overview?.reading == session.id }
        XCTAssertTrue(desktop.reader.string.hasPrefix(title))
        let selection = NSRange(location: 0, length: title.utf16.count)
        desktop.reader.setSelectedRange(selection)
        desktop.setZoom(130)
        try wait("zoom") { (model.packet?.overview?.style[1] ?? 0) > 15 }
        XCTAssertEqual(desktop.reader.selectedRange(), selection)
        try checkpoint("reader")
        XCTAssertTrue(desktop.subviews.compactMap { $0 as? NSTextField }.contains {
            $0.stringValue.hasPrefix("1 match") && !$0.stringValue.contains("matches") && !$0.isHidden
        })
        XCTAssertTrue(window.makeFirstResponder(desktop.reader))
        desktop.reader.copyDestination = pasteboard
        let copyBlock = try XCTUnwrap(VaporMainMenu.edit().item(withTitle: "Copy Text Block"))
        let partial = NSRange(location: 4, length: 3)
        desktop.reader.setSelectedRange(partial)
        host.showWindow()
        XCTAssertTrue(window.firstResponder === desktop.reader)
        XCTAssertEqual(desktop.reader.selectedRange(), partial)
        XCTAssertTrue(desktop.validateMenuItem(copyBlock))
        desktop.copyTextBlock(copyBlock)
        XCTAssertEqual(pasteboard.string(forType: .string), title)
        XCTAssertEqual(desktop.editor.string, phrase)
        desktop.reader.setSelectedRange(selection)
        owner.restoreScreenFocus(in: window)
        XCTAssertTrue(window.firstResponder === desktop.reader)
        window.makeFirstResponder(nil)
        owner.restoreScreenFocus(in: window)
        XCTAssertTrue(window.firstResponder === desktop.editor)

        window.appearance = NSAppearance(named: .darkAqua)
        window.setContentSize(NSSize(width: max(480, window.contentMinSize.width), height: 320))
        window.contentView?.layoutSubtreeIfNeeded()
        try wait("compact reader") { model.packet?.overview?.style[6] == 0 }
        window.contentView?.layoutSubtreeIfNeeded()
        XCTAssertTrue(toolbar.isHidden)
        desktop.choosePage(nil)
        XCTAssertFalse(desktop.palette.isHidden)
        desktop.palette.search.stringValue = "mis"
        desktop.palette.filter()
        XCTAssertEqual(desktop.palette.visible.first?.target, .section(4))
        try checkpoint("compact-picker")
        desktop.palette.dismiss()
        desktop.showList()
        XCTAssertEqual(desktop.table.selectedRow, -1)
        XCTAssertFalse(desktop.table.isHiddenOrHasHiddenAncestor)
        try checkpoint("compact-list")
        let smallDraft = try XCTUnwrap(model.packet?.overview?.draft)
        let details = try XCTUnwrap(desktop.subviews.compactMap { $0 as? NSTextField }.first {
            $0.stringValue.contains(smallDraft.folder) && $0.stringValue.contains(smallDraft.model)
        })
        XCTAssertFalse(details.isHidden)
        XCTAssertGreaterThanOrEqual(details.frame.width, details.intrinsicContentSize.width)
        XCTAssertGreaterThanOrEqual(details.frame.minY, try XCTUnwrap(desktop.editor.enclosingScrollView).frame.maxY)
        desktop.table.selectRowIndexes(IndexSet(integer: index), byExtendingSelection: false)
        XCTAssertFalse(desktop.reader.isHiddenOrHasHiddenAncestor)
        XCTAssertEqual(desktop.reader.selectedRange(), selection)
        XCTAssertTrue(desktop.reader.string.hasPrefix(title))
        try checkpoint("compact-reader")
        let emoji = (phrase as NSString).range(of: "👩🏽‍💻")
        XCTAssertEqual(model.packet?.overview?.controls?.terminal, "session")
        XCTAssertTrue(window.makeFirstResponder(desktop.editor))
        desktop.editor.setSelectedRange(emoji)
        desktop.showTerminal(nil)
        try wait("return to terminal") { desktop.isHidden && !owner.terminalView.isHidden }
        awaitText("draft 123", in: engine)
        desktop.showOverview()
        try wait("return to overview") { model.packet?.overview?.draft.text == phrase }
        XCTAssertEqual(desktop.editor.selectedRange(), emoji)

        // Cmd-Tab, reopening and changing hosts should keep Copy on the reader.
        XCTAssertTrue(window.makeFirstResponder(desktop.reader))
        desktop.reader.setSelectedRange(partial)
        host.showPopover()
        XCTAssertTrue(compact.firstResponder === desktop.reader)
        host.showPopover()
        XCTAssertTrue(compact.firstResponder === desktop.reader)
        XCTAssertEqual(desktop.reader.selectedRange(), partial)
        desktop.findInReader(nil)
        let find = desktop.findBar.field
        let fieldEditor = try XCTUnwrap(find.currentEditor())
        fieldEditor.string = "flaky"
        let subrange = NSRange(location: 1, length: 2)
        fieldEditor.selectedRange = subrange
        host.showPopover()
        XCTAssertTrue(compact.firstResponder === fieldEditor)
        host.showWindow()
        let moved = try XCTUnwrap(find.currentEditor())
        XCTAssertTrue(host.window?.firstResponder === moved)
        XCTAssertEqual(moved.string, "flaky")
        XCTAssertEqual(moved.selectedRange, subrange)
        XCTAssertEqual(owner.pty?.pid, pid)
        XCTAssertTrue(owner.engine === engine)
    }

    // [screen.select] The real screen gets the drag and puts the words on the pasteboard.
    func testTextSelectedInTheRealScreenReachesThePasteboard() throws {
        guard !(ProcessInfo.processInfo.environment["VAPOR_MAC_TEST_TERMINAL"] ?? "").isEmpty else {
            return
        }
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: folder) }
        let program = folder.appendingPathComponent("program")
        let source = #"""
        #!/bin/sh
        set -eu
        cd "$(dirname "$0")"
        unset VAPOR_HOME_TEST_SAVED
        export VAPOR_HOME_TEST_ROLE="work 0"
        exec "$VAPOR_MAC_TEST_TERMINAL" --exact the_program_in_the_terminal --nocapture
        """#
        try Data(source.utf8).write(to: program)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: program.path)
        let pasteboard = NSPasteboard.withUniqueName()
        defer { pasteboard.releaseGlobally() }
        let compact = hiddenWindow()
        let client = DaemonClient(endpoint: .tcp(host: "127.0.0.1", port: 1), tokenProvider: { nil },
                                  vaporBinaryProvider: { program.path }, openRexHandler: { false })
        let owner = VaporPopoverController(daemonClient: client)
        defer { owner.teardownTerminalNow(waitForExit: true) }
        let terminal = owner.terminalView
        terminal.pasteboard = pasteboard
        let host = VaporPresentation(screen: owner, presentPopover: { panel in
            compact.contentView = panel.contentViewController?.view
        }, presentWindow: { _ in })
        defer { host.close() }
        host.showPopover()
        let engine = try XCTUnwrap(owner.engine)
        awaitText("Describe the work", in: engine)
        terminal.insertText("Review the upload test", replacementRange: NSRange(location: NSNotFound, length: 0))
        awaitText("Review the upload test", in: engine)

        let lines = engine.plainTextLines()
        let row = try XCTUnwrap(lines.firstIndex { $0.contains("Review the upload test") })
        let word = try XCTUnwrap(lines[row].range(of: "upload"))
        let first = CGFloat(lines[row].distance(from: lines[row].startIndex, to: word.lowerBound))
        try display(owner.view)
        terminal.mouseDown(with: try mouse(.leftMouseDown, in: terminal, first, CGFloat(row)))
        terminal.mouseDragged(with: try mouse(.leftMouseDragged, in: terminal, first + 5, CGFloat(row)))
        terminal.mouseUp(with: try mouse(.leftMouseUp, in: terminal, first + 5, CGFloat(row)))
        awaitText("6 letters", in: engine)
        XCTAssertTrue(compact.performKeyEquivalent(with: try key("c", code: 0x08, in: terminal)))
        let deadline = Date().addingTimeInterval(5)
        while pasteboard.string(forType: .string) == nil, Date() < deadline {
            _ = RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
        }
        XCTAssertEqual(pasteboard.string(forType: .string), "upload")

        // Paste over the selection, then continue editing the same draft in the full window.
        pasteboard.clearContents()
        pasteboard.setString("export", forType: .string)
        XCTAssertTrue(compact.performKeyEquivalent(with: try key("v", code: 0x09, in: terminal)))
        awaitText("Review the export test", in: engine)
        host.showWindow()
        let desktop = try XCTUnwrap(host.window)
        XCTAssertTrue(desktop.firstResponder === terminal)
        XCTAssertTrue(desktop.performKeyEquivalent(with: try key("a", code: 0x00, in: terminal)))
        pasteboard.clearContents()
        pasteboard.setString("Proofread café\nCheck the index", forType: .string)
        XCTAssertTrue(terminal.tryToPerform(#selector(NSText.paste(_:)), with: nil))
        awaitText("Proofread café", in: engine)
        awaitText("Check the index", in: engine)
        XCTAssertFalse(engine.plainTextLines().contains { $0.contains("Review the export test") })

        // Select the last word with Shift+Left. Opening the menu must preserve that range.
        for _ in 0..<5 {
            terminal.keyDown(with: try key("\u{f702}", code: 0x7b, in: terminal, modifiers: [.function, .numericPad, .shift]))
        }
        awaitText("5 letters", in: engine)
        pasteboard.clearContents()
        pasteboard.setString("guide", forType: .string)
        for (command, expected) in [("Paste", "Check the guide"), ("Undo", "Check the index"), ("Redo", "Check the guide")] {
            let menu = try XCTUnwrap(terminal.menu(for: try mouse(.rightMouseDown, in: terminal)))
            let item = try XCTUnwrap(menu.item(withTitle: command))
            XCTAssertTrue(terminal.validateMenuItem(item))
            XCTAssertTrue(terminal.tryToPerform(try XCTUnwrap(item.action), with: item))
            awaitText(expected, in: engine)
        }
        XCTAssertTrue(owner.engine === engine)
    }

    // [screen.select] [screen.tap] Words to read, a double click, and a button that is slid off.
    func testTheRealScreenTellsAClickFromASelection() throws {
        guard !(ProcessInfo.processInfo.environment["VAPOR_MAC_TEST_TERMINAL"] ?? "").isEmpty else {
            return
        }
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: folder) }
        let program = folder.appendingPathComponent("program")
        let source = #"""
        #!/bin/sh
        set -eu
        cd "$(dirname "$0")"
        unset VAPOR_HOME_TEST_SAVED
        export VAPOR_HOME_TEST_ROLE="busy"
        exec "$VAPOR_MAC_TEST_TERMINAL" --exact the_program_in_the_terminal --nocapture
        """#
        try Data(source.utf8).write(to: program)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: program.path)
        let pasteboard = NSPasteboard.withUniqueName()
        defer { pasteboard.releaseGlobally() }
        let compact = hiddenWindow()
        let client = DaemonClient(endpoint: .tcp(host: "127.0.0.1", port: 1), tokenProvider: { nil },
                                  vaporBinaryProvider: { program.path }, openRexHandler: { false })
        let owner = VaporPopoverController(daemonClient: client)
        defer { owner.teardownTerminalNow(waitForExit: true) }
        let terminal = owner.terminalView
        terminal.pasteboard = pasteboard
        let host = VaporPresentation(screen: owner, presentPopover: { panel in
            compact.contentView = panel.contentViewController?.view
        }, presentWindow: { _ in })
        defer { host.close() }
        host.showPopover()
        let engine = try XCTUnwrap(owner.engine)
        awaitText("Rotate the signing keys", in: engine)
        awaitText("Settings", in: engine)

        func place(_ words: String) throws -> (CGFloat, CGFloat) {
            let lines = engine.plainTextLines()
            let row = try XCTUnwrap(lines.lastIndex { $0.contains(words) },
                                    "No '\(words)' in:\n" + lines.joined(separator: "\n"))
            let found = try XCTUnwrap(lines[row].range(of: words))
            return (CGFloat(lines[row].distance(from: lines[row].startIndex, to: found.lowerBound)), CGFloat(row))
        }
        // A visible window paints each frame. A press counts on what it shows.
        func drag(_ from: (CGFloat, CGFloat), _ to: (CGFloat, CGFloat)) throws {
            try display(owner.view)
            terminal.mouseDown(with: try mouse(.leftMouseDown, in: terminal, from.0, from.1))
            if from != to {
                terminal.mouseDragged(with: try mouse(.leftMouseDragged, in: terminal, to.0, to.1))
            }
            terminal.mouseUp(with: try mouse(.leftMouseUp, in: terminal, to.0, to.1))
        }
        func copied(_ words: String, file: StaticString = #filePath, line: UInt = #line) {
            let deadline = Date().addingTimeInterval(5)
            while pasteboard.string(forType: .string) != words, Date() < deadline {
                _ = RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
            }
            XCTAssertEqual(pasteboard.string(forType: .string), words, file: file, line: line)
        }
        func shows(_ words: String) -> Bool { engine.plainTextLines().contains { $0.contains(words) } }
        func wait(_ seconds: TimeInterval) {
            let end = Date().addingTimeInterval(seconds)
            while Date() < end {
                _ = RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
            }
        }
        terminal.insertText("Water the tulip bed", replacementRange: NSRange(location: NSNotFound, length: 0))
        awaitText("Water the tulip bed", in: engine)

        // Words of a row that opens something. The drag copies them, and nothing opens.
        let title = try place("Rotate the signing keys")
        try drag((title.0 + 7, title.1), (title.0 + 17, title.1))
        copied("the signing")
        awaitText("Copied 11 letters", in: engine)
        XCTAssertTrue(shows("SESSIONS"))

        // A double click takes a word of the prompt, and Command-C copies it.
        let word = try place("tulip")
        for _ in 0..<2 { try drag((word.0 + 1, word.1), (word.0 + 1, word.1)) }
        awaitText("5 letters", in: engine)
        XCTAssertTrue(terminal.performKeyEquivalent(with: try key("c", code: 0x08, in: terminal)))
        copied("tulip")

        // A button acts when the pointer is still on it at the end.
        wait(0.6)
        let button = try place("Settings")
        try drag((button.0 + 2, button.1), (button.0 + 2, button.1 - 6))
        wait(0.6)
        XCTAssertTrue(shows("SESSIONS"), engine.plainTextLines().joined(separator: "\n"))
        let again = try place("Settings")
        try drag((again.0 + 2, again.1), (again.0 + 2, again.1))
        let deadline = Date().addingTimeInterval(5)
        while shows("SESSIONS"), Date() < deadline { wait(0.01) }
        XCTAssertFalse(shows("SESSIONS"), engine.plainTextLines().joined(separator: "\n"))
    }

    private func withHiddenScreen(_ role: String, _ check: (TerminalCanvasView, GhosttyTerminalEngine) throws -> Void) throws {
        guard let binary = ProcessInfo.processInfo.environment["VAPOR_MAC_TEST_TERMINAL"], !binary.isEmpty else {
            throw XCTSkip("Set VAPOR_MAC_TEST_TERMINAL with scripts/desktop-fixture.py.")
        }
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: home, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: home) }
        let (canvas, engine, window) = try hiddenCanvas()
        defer { canvas.detach(); engine.close() }
        let grid = engine.currentGeometry
        let session = try PTYSession(
            executablePath: binary, arguments: ["--exact", "the_program_in_the_terminal", "--nocapture"],
            environment: ["VAPOR_HOME_TEST_ROLE": role, "HOME": home.path,
                          "VAPOR_HOME_TEST_SAVED": home.appendingPathComponent("screen").path],
            workingDirectory: home.path, cols: grid.cols, rows: grid.rows,
            widthPx: UInt16(clamping: grid.cellWidthPx * UInt32(grid.cols)),
            heightPx: UInt16(clamping: grid.cellHeightPx * UInt32(grid.rows)),
            autoStart: false, onOutput: { engine.writeVT($0) }, onExit: { _ in }
        )
        defer { session.stop(waitForExit: true) }
        engine.onWritePTY = { [weak session] in session?.write($0) }
        canvas.onWriteInput = session.write
        session.start()
        try check(canvas, engine)
        XCTAssertFalse(window.isVisible)
    }

    // [queue.show-all] [screen.guard] Use the same arrow events as the window and menu bar.
    func testUpReachesTheAnswersAboveALongRequest() throws {
        try withHiddenScreen("long-request") { canvas, engine in
            let arrows: NSEvent.ModifierFlags = [.function, .numericPad]
            awaitText("Allow once", in: engine)
            canvas.keyDown(with: try key("\u{f701}", code: 0x7d, in: canvas, modifiers: arrows))
            awaitText("↵ read", in: engine)
            // Give the newly focused row its 400 ms before pressing Return.
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
            canvas.keyDown(with: try key("\r", code: 36, in: canvas, modifiers: []))
            awaitText("▸   Read this line.", in: engine)
            canvas.keyDown(with: try key("\u{f700}", code: 0x7e, in: canvas, modifiers: arrows))
            awaitText("▸   Allow once", in: engine)
            canvas.keyDown(with: try key("\u{f701}", code: 0x7d, in: canvas, modifiers: arrows))
            awaitText("▸   Read this line.", in: engine)
        }
    }

    // [sessions.chapters] Read an agent's answer through the same PTY and canvas as the menu bar.
    func testAgentMarkdownReachesTheCanvas() throws {
        try withHiddenScreen("markdown", checkMarkdown)
    }

    private func checkMarkdown(_ canvas: TerminalCanvasView, _ engine: GhosttyTerminalEngine) throws {
        awaitText("Release", in: engine)
        // [screen.guard] The session row must stay put for 400 ms before it accepts a click.
        RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        try display(canvas)
        let lines = engine.plainTextLines()
        let row = try XCTUnwrap(lines.firstIndex { $0.contains("Release") })
        let start = try XCTUnwrap(lines[row].range(of: "Release")?.lowerBound)
        let col = CGFloat(lines[row].distance(from: lines[row].startIndex, to: start))
        canvas.mouseDown(with: try mouse(.leftMouseDown, in: canvas, col, CGFloat(row)))
        canvas.mouseUp(with: try mouse(.leftMouseUp, in: canvas, col, CGFloat(row)))
        awaitText("Latest answer", in: engine)
        awaitText("#412", in: engine)
        try display(canvas)
        let answer = engine.plainTextLines().joined(separator: "\n")
        XCTAssertTrue(answer.contains("upload lock"))
        for syntax in ["## Done", "**", "`upload lock`", "[#412]", "https://github.com"] {
            XCTAssertFalse(answer.contains(syntax), answer)
        }

        // Read the same bold and underline bits as TerminalCanvasView.
        var cache: [KittyImageCacheKey: CGImage] = [:]
        var bold = "", underlined = ""
        engine.drawFrame(imageCache: &cache) { state, rows, cells, _, _, _, _, _, _, _, _ in
            var iter = rows, rowCells = cells
            var scratch = [UInt8](repeating: 0, count: 64)
            guard ghostty_render_state_get(state, GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR, &iter) == GHOSTTY_SUCCESS
            else { return }
            while ghostty_render_state_row_iterator_next(iter) {
                guard ghostty_render_state_row_get(iter, GHOSTTY_RENDER_STATE_ROW_DATA_CELLS, &rowCells) == GHOSTTY_SUCCESS
                else { continue }
                while ghostty_render_state_row_cells_next(rowCells) {
                    var style = GhosttyStyle()
                    let result = ghostty_render_state_row_cells_get(rowCells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE, &style)
                    guard result == GHOSTTY_SUCCESS else { continue }
                    let text = readCellUTF8(rowCells, scratch: &scratch)
                    if style.flags & 1 != 0 { bold.append(text) }
                    if style.flags & (7 << 8) != 0 { underlined.append(text) }
                }
            }
        }
        XCTAssertTrue(bold.contains("nothing") && bold.contains("changed"), bold)
        XCTAssertFalse(bold.contains("The notes"), bold)
        XCTAssertTrue(underlined.contains("#412"), underlined)
        XCTAssertFalse(underlined.contains("upload"), underlined)
    }

    private func awaitText(_ text: String, in engine: GhosttyTerminalEngine,
                           file: StaticString = #filePath, line: UInt = #line) {
        let deadline = Date().addingTimeInterval(5)
        while true {
            let shown = engine.plainTextLines().joined(separator: "\n")
            if shown.localizedCaseInsensitiveContains(text) { return }
            if Date() >= deadline {
                XCTFail("Expected '\(text)' in:\n\(shown)", file: file, line: line)
                return
            }
            _ = RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
        }
    }

    private func visibleSubviews(in view: NSView) -> [NSView] {
        if view.isHidden { return [] }
        return [view] + view.subviews.flatMap { visibleSubviews(in: $0) }
    }

    // [screen.widths] Keep both hosts usable at the narrow preset, including when the feed fails.
    func testHeaderKeepsOneRowAndPutsSecondaryActionsInMore() throws {
        let compact = hiddenWindow()
        let client = DaemonClient(endpoint: .tcp(host: "127.0.0.1", port: 1), tokenProvider: { nil },
                                  vaporBinaryProvider: { nil }, openRexHandler: { false })
        let screen = VaporPopoverController(daemonClient: client)
        let host = VaporPresentation(screen: screen, presentPopover: { panel in
            compact.contentView = panel.contentViewController?.view
        }, presentWindow: { _ in })
        defer { host.close() }
        var openedRex = false
        screen.onRequestOpenInRex = { openedRex = true }
        screen.updateBadge(BadgeState(connection: .connected(rex: .connected)))
        host.showPopover()

        func headerViews() -> [NSView] {
            let roots = host.window?.titlebarAccessoryViewControllers.map(\.view)
                ?? screen.view.subviews.filter { $0 is ScreenHeader }
            return roots.flatMap { visibleSubviews(in: $0) }
        }
        func labels() -> [NSTextField] {
            headerViews().compactMap { $0 as? NSTextField }
        }
        func checkControls(_ window: NSWindow, line: UInt = #line) throws -> NSButton {
            window.contentView?.superview?.layoutSubtreeIfNeeded()
            XCTAssertEqual(screen.view.frame.width, window.contentView?.bounds.width, line: line)
            let buttons = headerViews().compactMap { $0 as? NSButton }
            XCTAssertEqual(buttons.count, 1)
            let more = try XCTUnwrap(buttons.first { $0.toolTip == "More options" })
            XCTAssertTrue(more.window === window)
            let rect = more.convert(more.bounds, to: nil)
            XCTAssertLessThanOrEqual(rect.maxX, window.frame.width, line: line)
            XCTAssertGreaterThanOrEqual(rect.width, 22)
            XCTAssertGreaterThanOrEqual(rect.height, 20)
            return more
        }
        _ = try checkControls(compact)
        let compactTitle = try XCTUnwrap(labels().first { $0.stringValue == "Vapor" })
        XCTAssertEqual(labels().count, 1)
        XCTAssertLessThanOrEqual(compactTitle.convert(compactTitle.bounds, to: nil).minX, 14)
        XCTAssertLessThanOrEqual(screen.view.bounds.height - screen.terminalView.frame.height, 32)
        let menu = screen.buildContextMenu()
        let rex = try XCTUnwrap(menu.item(withTitle: "Open Vapor in Rex"))
        XCTAssertEqual(rex.keyEquivalent, "o")
        menu.performActionForItem(at: menu.index(of: rex))
        XCTAssertTrue(openedRex)
        let move = try XCTUnwrap(menu.item(withTitle: "Open window"))
        XCTAssertEqual(move.keyEquivalent, "\r")
        menu.performActionForItem(at: menu.index(of: move))

        let window = try XCTUnwrap(host.window)
        XCTAssertEqual(window.title, "Vapor")
        XCTAssertEqual(window.titleVisibility, .hidden)
        let zoom = try XCTUnwrap(window.standardWindowButton(.zoomButton))
        for size in [PopoverSizePreset.narrow.size, PopoverSizePreset.wide.size] {
            window.setContentSize(size)
            screen.updateBadge(BadgeState(connection: .offline("Reconnecting to Vapor.")))
            let more = try checkControls(window)
            let title = try XCTUnwrap(labels().first { $0.stringValue == "Vapor" })
            let status = try XCTUnwrap(labels().first { $0.stringValue.contains("Reconnecting") })
            let lights = zoom.convert(zoom.bounds, to: nil)
            XCTAssertGreaterThan(title.convert(title.bounds, to: nil).minX, lights.maxX)
            for view in [title, status, more] {
                XCTAssertEqual(view.convert(view.bounds, to: nil).midY, lights.midY, accuracy: 1)
            }
            XCTAssertGreaterThanOrEqual(status.frame.width + 1, status.intrinsicContentSize.width)
            XCTAssertLessThan(status.convert(status.bounds, to: nil).maxX,
                              more.convert(more.bounds, to: nil).minX)
            XCTAssertEqual(screen.terminalView.frame, screen.view.bounds)
            XCTAssertEqual(screen.buildContextMenu().item(withTitle: "Wide layout")?.state,
                           size == PopoverSizePreset.wide.size ? .on : .off)
        }
        screen.updateBadge(BadgeState(connection: .connected(rex: .connected)))
        XCTAssertFalse(labels().contains { $0.stringValue.contains("notifications") })
        let back = screen.buildContextMenu()
        let returnItem = try XCTUnwrap(back.item(withTitle: "Menu bar"))
        back.performActionForItem(at: back.index(of: returnItem))
        XCTAssertNil(host.window)
        _ = try checkControls(compact)
        screen.updateBadge(BadgeState(reviewCount: 1, connection: .connected(rex: .connected)))
        XCTAssertTrue(labels().contains { $0.stringValue == "1 review" })
    }

    // [screen.widths] [screen.restart] A rejected feed must explain the interruption
    // beside an action, even if the first rejection predates the window.
    func testNotificationRecoveryInBothHosts() throws {
        for size in [PopoverSizePreset.narrow.size, PopoverSizePreset.wide.size] {
            let compact = hiddenWindow()
            compact.setContentSize(size)
            let client = DaemonClient(tokenProvider: { nil }, vaporBinaryProvider: { nil })
            let screen = VaporPopoverController(daemonClient: client)
            let host = VaporPresentation(screen: screen, presentPopover: { panel in
                compact.contentView = panel.contentViewController?.view
            }, presentWindow: { _ in })
            defer { host.close() }
            var opens = 0
            screen.onRequestOpenInRex = { opens += 1 }
            screen.updateBadge(BadgeState(connection: .formatMismatch))
            host.showPopover()
            for desktop in [false, true] {
                if desktop { host.showWindow() }
                let window = host.window ?? compact
                window.setContentSize(size)
                screen.updateBadge(BadgeState(connection: .formatMismatch))
                window.contentView?.superview?.layoutSubtreeIfNeeded()
                let titlebar = host.window?.titlebarAccessoryViewControllers.flatMap { visibleSubviews(in: $0.view) } ?? []
                let views = visibleSubviews(in: screen.view) + titlebar
                let labels = views.compactMap { $0 as? NSTextField }
                let title = try XCTUnwrap(labels.first { $0.stringValue.contains("notifications paused") })
                let reason = try XCTUnwrap(labels.first { $0.stringValue.contains("service") })
                let action = try XCTUnwrap(views.compactMap { $0 as? NSButton }.first { $0.title == "Open in Rex" })
                let button = action.convert(action.bounds, to: nil)
                XCTAssertLessThanOrEqual(button.maxX, size.width)
                XCTAssertGreaterThanOrEqual(button.width + 1, action.intrinsicContentSize.width)
                let text = reason.convert(reason.bounds, to: nil)
                XCTAssertLessThan(text.maxX, button.minX)
                XCTAssertGreaterThanOrEqual(title.frame.width + 1, title.intrinsicContentSize.width)
                for label in [title, reason] {
                    let box = label.convert(label.bounds, to: nil)
                    XCTAssertGreaterThanOrEqual(box.minY, screen.terminalView.convert(screen.terminalView.bounds, to: nil).maxY)
                    XCTAssertGreaterThanOrEqual(box.height + 1, label.intrinsicContentSize.height)
                }
                action.performClick(nil)
                XCTAssertEqual(opens, desktop ? 2 : 1)
                screen.updateBadge(BadgeState(blockingCount: 1, connection: .connected(rex: .connected)))
                window.contentView?.superview?.layoutSubtreeIfNeeded()
                XCTAssertTrue(action.isHiddenOrHasHiddenAncestor)
                XCTAssertEqual(screen.view.bounds.height - screen.terminalView.frame.height, desktop ? 0 : 30)
                action.performClick(nil)
                XCTAssertEqual(opens, desktop ? 2 : 1)
            }
        }
    }

    // [update.signed] A check can become a downloaded update while the panel is open.
    func testNotificationUpdateUsesTheAvailableActionAndHonorsCancellation() throws {
        let window = hiddenWindow()
        let screen = VaporPopoverController(daemonClient: DaemonClient(tokenProvider: { nil }, vaporBinaryProvider: { nil }))
        let suite = UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let pending = IdleUpdate(defaults: defaults)
        screen.pendingUpdate = pending
        var checks = 0
        screen.updateCheck = .init(enabled: true) { checks += 1 }
        window.contentView = screen.view
        screen.screenDidOpen(in: nil)
        defer { screen.screenDidClose() }
        screen.updateBadge(BadgeState(connection: .formatMismatch))
        window.contentView?.layoutSubtreeIfNeeded()
        let button = try XCTUnwrap(visibleSubviews(in: screen.view).compactMap { $0 as? NSButton }
            .first { $0.title == "Check for updates…" })
        XCTAssertLessThanOrEqual(button.convert(button.bounds, to: nil).maxX, window.frame.width)
        XCTAssertGreaterThanOrEqual(button.frame.width + 1, button.intrinsicContentSize.width)
        button.performClick(nil)
        XCTAssertEqual(checks, 1)
        screen.updateCheck?.enabled = false
        XCTAssertFalse(button.isEnabled)
        var installs = 0
        pending.schedule(version: "1.2.3", build: "17") { installs += 1 }
        XCTAssertTrue(button.isEnabled)
        XCTAssertTrue(button.title.contains("Restart"))
        screen.confirmRestart = { _ in false }
        button.performClick(nil)
        XCTAssertEqual(installs, 0)
        XCTAssertEqual(pending.version, "1.2.3")
        screen.confirmRestart = { _ in
            pending.cancel()
            return true
        }
        button.performClick(nil)
        XCTAssertEqual(installs, 0)
        XCTAssertFalse(button.isEnabled)
        pending.schedule(version: "1.2.4", build: "18") { installs += 1 }
        screen.confirmRestart = { _ in
            pending.schedule(version: "1.2.4", build: "19") { installs += 1 }
            return true
        }
        button.performClick(nil)
        XCTAssertEqual(installs, 0)
        screen.confirmRestart = { $0 == "1.2.4" }
        button.performClick(nil)
        XCTAssertEqual(installs, 1)
        XCTAssertTrue(pending.consumeRelaunch(build: "19"))
        XCTAssertNil(pending.version)
        XCTAssertEqual(checks, 1)
        screen.updateCheck?.enabled = true
        screen.updateBadge(BadgeState(connection: .authRefused))
        XCTAssertTrue(button.isHiddenOrHasHiddenAncestor)
        button.performClick(nil)
        XCTAssertEqual(checks, 1)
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
        awaitText(rust ? "Rotate the signing keys" : "Ready", in: engine)
        let narrowCols = engine.currentGeometry.cols
        XCTAssertLessThan(narrowCols, 92)
        owner.updateBadge(BadgeState(blockingCount: 4, connection: .connected(rex: .connected)))
        owner.view.layoutSubtreeIfNeeded()
        let labels = visibleSubviews(in: owner.view).compactMap { $0 as? NSTextField }
        XCTAssertTrue(labels.contains { $0.stringValue == "Needs you · 4" })
        for label in labels {
            XCTAssertGreaterThanOrEqual(label.frame.width + 1, label.intrinsicContentSize.width)
        }
        try display(owner.view)
        let draft = "Review the upload test 🔎"
        let noRange = NSRange(location: NSNotFound, length: 0)
        terminal.insertText(draft, replacementRange: noRange)
        awaitText(draft, in: engine)
        let selected = NSRange(location: 1, length: 0)
        terminal.setMarkedText("かな", selectedRange: selected, replacementRange: noRange)
        XCTAssertTrue(terminal.hasMarkedText())
        let write = terminal.onWriteInput
        var bytes = Data()
        terminal.onWriteInput = { bytes.append($0); write?($0) }
        let menu = owner.buildContextMenu()
        let open = try XCTUnwrap(menu.item(withTitle: "Open window"))
        menu.performActionForItem(at: menu.index(of: open))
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
        // The text grid leaves a blank cell after each double-width character.
        let composed = draft + " 仮 名"
        if rust { awaitText(composed, in: engine) }
        XCTAssertTrue(terminal.performKeyEquivalent(with: try key("\r", code: 36, in: terminal)))
        XCTAssertTrue(compact.firstResponder === terminal)
        XCTAssertTrue(owner.engine === engine && owner.terminalView === terminal)
        XCTAssertEqual(engine.currentGeometry.cols, narrowCols)
        host.windowWillClose(Notification(name: NSWindow.willCloseNotification, object: desktop))
        XCTAssertNil(owner.idleTeardownWorkItem)
        XCTAssertEqual(owner.pty?.pid, pid)
        bytes.removeAll()
        terminal.keyDown(with: try key("f", code: 3, in: terminal, modifiers: .control))
        XCTAssertEqual(bytes, rust ? Data("\u{1b}[102;5u".utf8) : Data([0x06]))
        if rust {
            awaitText("Find in titles", in: engine)
            terminal.keyDown(with: try key("\u{1b}", code: 53, in: terminal, modifiers: []))
            terminal.insertText(".", replacementRange: noRange)
            awaitText(composed + " .", in: engine)
        }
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

    // [screen.tap] Clicking canvas padding or popover header background restores terminal focus.
    func testClickingCanvasPaddingAndPopoverHeaderFocusesTerminalWithoutSendingBytes() throws {
        let compact = hiddenWindow()
        let client = DaemonClient(endpoint: .tcp(host: "127.0.0.1", port: 1), tokenProvider: { nil },
                                  vaporBinaryProvider: { nil }, openRexHandler: { false })
        let screen = VaporPopoverController(daemonClient: client)
        let host = VaporPresentation(screen: screen, presentPopover: { panel in
            compact.contentView = panel.contentViewController?.view
        }, presentWindow: { _ in })
        defer { host.close() }
        host.showPopover()
        compact.contentView?.layoutSubtreeIfNeeded()

        let canvas = screen.terminalView
        let engine = try GhosttyTerminalEngine(cols: 60, rows: 30, cellWidthPx: 16, cellHeightPx: 34, isDark: true)
        defer { canvas.detach(); engine.close() }
        canvas.attach(engine: engine)
        engine.writeVT(Data("\u{1b}[?1003h\u{1b}[?1006hReady".utf8))
        var bytes = Data()
        canvas.onWriteInput = { bytes.append($0) }
        try display(canvas)

        func click(_ view: NSView, at local: NSPoint) throws {
            let point = view.convert(local, to: nil)
            let down = try XCTUnwrap(NSEvent.mouseEvent(
                with: .leftMouseDown, location: point, modifierFlags: [],
                timestamp: 0, windowNumber: compact.windowNumber,
                context: nil, eventNumber: 1, clickCount: 1, pressure: 1))
            let up = try XCTUnwrap(NSEvent.mouseEvent(
                with: .leftMouseUp, location: point, modifierFlags: [],
                timestamp: 0, windowNumber: compact.windowNumber,
                context: nil, eventNumber: 2, clickCount: 1, pressure: 0))
            view.mouseDown(with: down)
            view.mouseUp(with: up)
        }

        // Top-left padding and bottom-right padding outside the terminal grid.
        for point in [NSPoint(x: 1, y: 1), NSPoint(x: canvas.bounds.width - 1, y: canvas.bounds.height - 1)] {
            compact.makeFirstResponder(nil)
            XCTAssertFalse(compact.firstResponder === canvas)
            try click(canvas, at: point)
            XCTAssertTrue(compact.firstResponder === canvas)
            XCTAssertTrue(bytes.isEmpty, "Padding click must not emit mouse bytes")
        }

        // Empty background of the popover header restores focus to the terminal.
        let header = try XCTUnwrap(screen.view.subviews.first { $0 is ScreenHeader })
        compact.makeFirstResponder(nil)
        try click(header, at: NSPoint(x: header.bounds.midX, y: header.bounds.midY))
        XCTAssertTrue(compact.firstResponder === canvas)
        XCTAssertTrue(bytes.isEmpty)
    }

    // [screen.tap] Clicking empty space below the prompt refocuses it in menu bar and window.
    func testClickingEmptySpaceBelowPromptRefocusesInputInPopoverAndWindow() throws {
        guard !(ProcessInfo.processInfo.environment["VAPOR_MAC_TEST_TERMINAL"] ?? "").isEmpty else {
            return
        }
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
        unset VAPOR_HOME_TEST_SAVED
        export VAPOR_HOME_TEST_ROLE="work 0"
        exec "$VAPOR_MAC_TEST_TERMINAL" --exact the_program_in_the_terminal --nocapture
        """#
        try Data(source.utf8).write(to: fixture)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: fixture.path)
        let client = DaemonClient(endpoint: .tcp(host: "127.0.0.1", port: 1), tokenProvider: { nil },
                                  vaporBinaryProvider: { fixture.path }, openRexHandler: { false })
        let compact = hiddenWindow()
        let defaults = try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString))
        let owner = VaporPopoverController(daemonClient: client, defaults: defaults)
        defer { owner.teardownTerminalNow(waitForExit: true) }
        let host = VaporPresentation(screen: owner, presentPopover: { panel in
            compact.contentView = panel.contentViewController?.view
        }, presentWindow: { _ in })
        defer { host.close() }
        host.showPopover()

        let terminal = owner.terminalView
        let engine = try XCTUnwrap(owner.engine)
        awaitText("Describe the work", in: engine)
        awaitText("USAGE", in: engine)

        let noRange = NSRange(location: NSNotFound, length: 0)
        func awaitNoText(_ text: String, in engine: GhosttyTerminalEngine,
                         file: StaticString = #filePath, line: UInt = #line) {
            let deadline = Date().addingTimeInterval(5)
            while engine.plainTextLines().joined(separator: "\n").contains(text) {
                if Date() >= deadline {
                    XCTFail("Expected '\(text)' to clear", file: file, line: line)
                    return
                }
                _ = RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
            }
        }
        func clickBlankBelowPrompt(marker: String, in window: NSWindow) throws {
            owner.view.layoutSubtreeIfNeeded()
            try display(owner.view)
            let lines = engine.plainTextLines()
            let promptRow = try XCTUnwrap(lines.firstIndex { $0.contains(marker) })
            let usageRow = try XCTUnwrap(lines.firstIndex { $0.contains("USAGE") })
            let blankRow = try XCTUnwrap(((promptRow + 2)..<usageRow).first { row in
                lines[row].trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            })
            let local = NSPoint(
                x: terminal.contentPadding.x + (4 + 0.5) * terminal.metrics.widthPt,
                y: terminal.contentPadding.y + (CGFloat(blankRow) + 0.5) * terminal.metrics.heightPt
            )
            let point = terminal.convert(local, to: nil)
            let down = try XCTUnwrap(NSEvent.mouseEvent(
                with: .leftMouseDown, location: point, modifierFlags: [],
                timestamp: 0, windowNumber: window.windowNumber,
                context: nil, eventNumber: 10, clickCount: 1, pressure: 1))
            let up = try XCTUnwrap(NSEvent.mouseEvent(
                with: .leftMouseUp, location: point, modifierFlags: [],
                timestamp: 0, windowNumber: window.windowNumber,
                context: nil, eventNumber: 11, clickCount: 1, pressure: 0))
            terminal.mouseDown(with: down)
            terminal.mouseUp(with: up)
        }

        // Menu bar popover: put cursor at start, move focus to Usage, click empty space below
        // prompt, confirm the click itself moved focus off Usage, then type at the end.
        terminal.insertText("abc", replacementRange: noRange)
        awaitText("abc", in: engine)
        owner.pty?.write(Data("\u{1b}[H\u{1b}[B".utf8))
        awaitText("▸", in: engine)
        try clickBlankBelowPrompt(marker: "abc", in: compact)
        awaitNoText("▸", in: engine)
        terminal.insertText("Z", replacementRange: noRange)
        awaitText("abcZ", in: engine)

        // Desktop window: put cursor at start, move focus to Usage, click empty space below
        // prompt, confirm the click itself moved focus off Usage, then type at the end.
        let menu = owner.buildContextMenu()
        let open = try XCTUnwrap(menu.item(withTitle: "Open window"))
        menu.performActionForItem(at: menu.index(of: open))
        let desktop = try XCTUnwrap(host.window)
        awaitText("abcZ", in: engine)
        owner.pty?.write(Data("\u{1b}[H\u{1b}[B".utf8))
        awaitText("▸", in: engine)
        try clickBlankBelowPrompt(marker: "abcZ", in: desktop)
        awaitNoText("▸", in: engine)
        terminal.insertText("!", replacementRange: noRange)
        awaitText("abcZ!", in: engine)
    }
}
