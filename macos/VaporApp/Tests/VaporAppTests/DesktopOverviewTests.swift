// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit
import XCTest
@testable import VaporAppCore

@MainActor
final class DesktopOverviewTests: XCTestCase {
    // [screen.widths] Measure the small labels over their real system backgrounds.
    func testSupportingTextStaysLegibleAcrossAppearances() throws {
        _ = NSApplication.shared
        func luminance(_ color: NSColor, over ground: NSColor) -> CGFloat {
            let alpha = color.alphaComponent
            func linear(_ ink: CGFloat, _ paper: CGFloat) -> CGFloat {
                let x = alpha * ink + (1 - alpha) * paper
                return x <= 0.04045 ? x / 12.92 : pow((x + 0.055) / 1.055, 2.4)
            }
            return 0.2126 * linear(color.redComponent, ground.redComponent)
                + 0.7152 * linear(color.greenComponent, ground.greenComponent)
                + 0.0722 * linear(color.blueComponent, ground.blueComponent)
        }
        for name in [NSAppearance.Name.aqua, .darkAqua, .accessibilityHighContrastAqua,
                     .accessibilityHighContrastDarkAqua] {
            let appearance = try XCTUnwrap(NSAppearance(named: name))
            appearance.performAsCurrentDrawingAppearance {
                for surface in [NSColor.textBackgroundColor, .windowBackgroundColor] {
                    guard let text = NSColor.vaporDetail.usingColorSpace(.sRGB),
                          let background = surface.usingColorSpace(.sRGB) else {
                        XCTFail("Cannot read the colors for \(name.rawValue)")
                        return
                    }
                    let ink = luminance(text, over: background)
                    let base = luminance(background, over: background)
                    let ratio = (max(ink, base) + 0.05) / (min(ink, base) + 0.05)
                    XCTAssertGreaterThanOrEqual(ratio, 4.5, name.rawValue)
                }
            }
        }
    }

    // [screen.widths]
    func testWindowFitsTheRemainingDisplayWithoutLosingItsMinimumSize() {
        let main = NSRect(x: 0, y: 42, width: 1280, height: 704)
        let second = NSRect(x: -1200, y: 150, width: 1200, height: 650)
        let minimum = NSSize(width: 480, height: 348)
        func fit(_ frame: NSRect, displays: [NSRect]? = nil) -> NSRect {
            VaporPresentation.fit(frame, to: displays ?? [main, second], minimum: minimum)
        }
        let left = NSRect(x: -850, y: 180, width: 713, height: 490)
        XCTAssertEqual(fit(left), left)
        XCTAssertTrue(main.contains(fit(left, displays: [main])))
        XCTAssertEqual(fit(left, displays: [main]).size, left.size)
        let straddled = NSRect(x: -480, y: 40, width: 600, height: 600)
        XCTAssertEqual(fit(straddled), NSRect(x: -600, y: 150, width: 600, height: 600))
        XCTAssertEqual(fit(NSRect(x: 20, y: 730, width: 40, height: 70)),
                       NSRect(x: 20, y: main.maxY - minimum.height, width: 480, height: minimum.height))
        XCTAssertEqual(fit(NSRect(x: 10, y: 30, width: 2100, height: 960)), main)
        XCTAssertEqual(fit(left, displays: []), left)
    }

    // [screen.widths] A clean launch gets the last normal window, including a move to Compact.
    func testOnlyWindowGeometrySurvivesASeparatePresentation() throws {
        _ = NSApplication.shared
        let suite = UUID().uuidString
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { preferences.removePersistentDomain(forName: suite) }
        let key = VaporPresentation.frameKey
        for bad in [[Double](), [1, 2, 3], [0, 0, 640, 0], [1, 2, -1, 620], [.nan, 2, 640, 480]] {
            preferences.set(bad, forKey: key)
            XCTAssertNil(VaporPresentation.loadFrame(from: preferences))
        }
        preferences.removeObject(forKey: key)
        let client = DaemonClient(endpoint: .tcp(host: "127.0.0.1", port: 1),
                                  tokenProvider: { nil }, vaporBinaryProvider: { nil }, openRexHandler: { false })
        let compact = NSWindow(contentRect: NSRect(origin: .zero, size: PopoverSizePreset.narrow.size),
                               styleMask: .borderless, backing: .buffered, defer: false)
        let screen = VaporPopoverController(daemonClient: client, defaults: preferences)
        defer { screen.teardownTerminalNow(waitForExit: true) }
        func launch() -> VaporPresentation {
            let host = VaporPresentation(screen: screen, preferences: preferences, presentPopover: { panel in
                compact.contentView = panel.contentViewController?.view
            }, presentWindow: { window in XCTAssertFalse(window.isVisible) })
            host.showWindow()
            return host
        }
        let original = launch()
        let first = try XCTUnwrap(original.window)
        let visible = try XCTUnwrap(first.screen ?? NSScreen.main).visibleFrame
        let proposed = NSRect(x: visible.minX + 12, y: visible.minY + 10, width: 640, height: 452)
        first.setFrame(proposed, display: false)
        original.windowDidEndLiveResize(Notification(name: NSWindow.didEndLiveResizeNotification, object: first))
        let initial = first.frame
        XCTAssertEqual(VaporPresentation.loadFrame(from: preferences), initial)
        first.setFrameOrigin(NSPoint(x: initial.minX + 8, y: initial.minY + 7))
        let moved = first.frame
        original.showPopover()
        XCTAssertEqual(VaporPresentation.loadFrame(from: preferences), moved)
        original.close()
        original.popoverDidClose(Notification(name: NSPopover.didCloseNotification,
                                               object: original.popover))
        let relaunched = launch()
        defer { relaunched.close() }
        let next = try XCTUnwrap(relaunched.window)
        XCTAssertEqual(next.frame, moved)
        XCTAssertEqual(preferences.array(forKey: key)?.count, 4)
        next.setContentSize(NSSize(width: 630, height: 364))
        let resized = next.frame
        relaunched.close()
        XCTAssertEqual(VaporPresentation.loadFrame(from: preferences), resized)
    }

    // [screen.select] [screen.widths]
    func testFilteringThePickerPreservesTheRealIndexAndCancellingDoesNothing() throws {
        _ = NSApplication.shared
        let picker = DesktopPalette(frame: NSRect(x: 0, y: 0, width: 480, height: 320))
        let window = NSWindow(contentRect: picker.bounds, styleMask: .borderless, backing: .buffered, defer: false)
        window.contentView = picker
        let choices = (0..<100).map { i in
            DesktopPalette.Choice(title: "Café \(i)", group: i < 10 ? "Account" : "Folder",
                                  selected: i == 25, target: .destination(i))
        }
        let source = DesktopPalette.Source(epoch: "first", frame: 12, question: nil)
        var picks = [DesktopPalette.Target]()
        picker.picked = { _, choice in picks.append(choice.target) }
        let entry = NSTextView()
        func key(_ command: Selector) {
            XCTAssertTrue(picker.control(picker.search, textView: entry, doCommandBy: command))
        }
        picker.show("Prompt settings", choices: choices, from: source, size: 22)
        XCTAssertEqual(picker.table.selectedRow, 25)
        XCTAssertTrue(picker.table.visibleRect.intersects(picker.table.rect(ofRow: 25)))
        picker.search.stringValue = "folder cafe 9"
        picker.filter()
        XCTAssertFalse(picker.visible.isEmpty)
        XCTAssertTrue(picker.visible.allSatisfy { $0.group == "Folder" && $0.title.contains("9") })
        guard picker.visible.count > 1 else { return XCTFail("Expected multiple matching folders") }
        key(#selector(NSResponder.moveDown(_:)))
        let chosen = picker.visible[1].target
        XCTAssertNotEqual(chosen, .destination(1))
        XCTAssertTrue(picks.isEmpty)
        key(#selector(NSResponder.insertNewline(_:)))
        XCTAssertEqual(picks, [chosen])
        XCTAssertTrue(picker.isHidden)
        picker.show("Prompt settings", choices: choices, from: source, size: 14)
        picker.search.stringValue = "unavailable"
        picker.filter()
        key(#selector(NSResponder.insertNewline(_:)))
        XCTAssertFalse(picker.isHidden)
        key(#selector(NSResponder.cancelOperation(_:)))
        XCTAssertTrue(picker.isHidden)
        XCTAssertEqual(picks, [chosen])
        XCTAssertFalse(window.isVisible)
    }

    // [screen.select] [screen.widths]
    func testPickerShowsDistinctPathsWithoutHoveringAsTheWindowResizes() throws {
        _ = NSApplication.shared
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 820, height: 660), styleMask: .borderless,
                              backing: .buffered, defer: false)
        let host = NSView(frame: window.frame)
        window.contentView = host
        let picker = DesktopPalette(frame: host.bounds)
        host.addSubview(picker)
        let path = "/projects/" + String(repeating: "folder", count: 10)
        let suffix = "/" + String(repeating: "更新", count: 18) + "/repository"
        let options = ["first", "second"].map { key in
            DesktopPalette.Choice(title: path + "/" + key + suffix, group: "Folder",
                                  selected: false, target: .session(key))
        }
        let short = DesktopPalette.Choice(title: "Fix the upload test", group: "Session · Antigravity · /src/vapor",
                                          selected: false, target: .session("work"))
        let source = DesktopPalette.Source(epoch: "first", frame: 10, question: nil)
        picker.show("Go to", choices: [short] + options, from: source, size: 14)
        let table = picker.table
        var heights = [CGFloat]()
        for width in [CGFloat(800), 360, 800] {
            picker.setFrameSize(NSSize(width: width, height: 650))
            picker.layoutSubtreeIfNeeded()
            table.layoutSubtreeIfNeeded()
            for index in 0...2 {
                let cell = try XCTUnwrap(table.view(atColumn: 0, row: index, makeIfNecessary: true) as? NSTableCellView)
                cell.layoutSubtreeIfNeeded()
                let title = try XCTUnwrap(cell.textField)
                let group = try XCTUnwrap(cell.subviews.compactMap { $0 as? NSTextField }.first { $0 !== title })
                XCTAssertEqual(title.stringValue, picker.visible[index].title)
                XCTAssertFalse(title.frame.intersects(group.frame))
                for field in [title, group] {
                    XCTAssertTrue(cell.bounds.contains(field.frame))
                    XCTAssertTrue(field.cell?.wraps == true)
                    let area = NSRect(x: 0, y: 0, width: field.frame.width, height: 10000)
                    XCTAssertGreaterThanOrEqual(field.frame.height, try XCTUnwrap(field.cell).cellSize(forBounds: area).height)
                }
                if index == 0, width == 800 {
                    XCTAssertEqual(cell.bounds.height, table.rowHeight)
                    XCTAssertGreaterThanOrEqual(group.frame.width, group.intrinsicContentSize.width)
                }
                if index == 1 { heights.append(cell.bounds.height) }
            }
        }
        XCTAssertGreaterThan(heights[0], table.rowHeight)
        XCTAssertGreaterThan(heights[1], heights[0])
        XCTAssertEqual(heights[0], heights[2])
        picker.search.stringValue = "second"
        picker.filter()
        XCTAssertEqual(picker.visible.map(\.target), [.session("second")])
        XCTAssertGreaterThan(table.rect(ofRow: 0).height, table.rowHeight)
    }

    // [screen.guard] Upgrading Home and the window independently keeps v1 readable.
    func testAnOlderHomeStillProvidesTheWorkerPicker() throws {
        let model = DesktopModel()
        var message = try XCTUnwrap(JSONSerialization.jsonObject(with: packet("text")) as? [String: Any])
        var view = try XCTUnwrap(message["overview"] as? [String: Any])
        let panes = ["list": true, "reader": true, "back": false, "reply": false,
                     "workers": true, "density": false, "balances": false, "editor": true]
        view["layout"] = ["sessions": panes, "reading": panes, "collapsed": panes]
        view["controls"] = ["page": 4, "action": 4, "terminal": "missions",
                            "choices": [["page": 4, "label": "Missions"]]]
        view["workers"] = [["label": "Fix the resize test"]]
        message["overview"] = view
        model.receive(try JSONSerialization.data(withJSONObject: message))
        let layout = try XCTUnwrap(model.packet?.overview?.layout)
        XCTAssertTrue(layout.reading.showsPicker)
        XCTAssertTrue(layout.sessions.showsPicker)
        XCTAssertTrue(layout.collapsed.showsPicker)
    }

    // [screen.guard] [queue.answer-once] [screen.select]
    func testARefreshedListCannotRedirectAPickerOrConfirmAnAnswer() throws {
        _ = NSApplication.shared
        let view = DesktopView(defaults: try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString)))
        let model = view.model
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        model.onConnect = nil
        var intents = [[String: Any]]()
        model.send = { data in
            if let message = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let intent = message["intent"] as? [String: Any] { intents.append(intent) }
        }
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 960, height: 640),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.contentView = view
        model.receive(try packet("text"))
        view.layoutSubtreeIfNeeded()
        XCTAssertEqual(intents.compactMap { $0["op"] as? String }, ["resize"])
        intents.removeAll()
        XCTAssertTrue(window.makeFirstResponder(view.editor))
        let selection = NSRange(location: 0, length: 4)
        view.editor.setSelectedRange(selection)
        func typeAfterRefresh() throws {
            XCTAssertFalse(view.palette.isHidden)
            XCTAssertNil(view.palette.source)
            XCTAssertTrue(view.palette.visible.isEmpty)
            let field = try XCTUnwrap(window.firstResponder as? NSTextView)
            XCTAssertTrue(field === view.palette.search.currentEditor())
            field.insertText("x", replacementRange: field.selectedRange())
            XCTAssertTrue(field.string.contains("x"))
            XCTAssertEqual(view.editor.string, "text")
            XCTAssertEqual(view.editor.selectedRange(), selection)
            XCTAssertTrue(view.palette.control(view.palette.search, textView: field,
                                               doCommandBy: #selector(NSResponder.insertNewline(_:))))
            XCTAssertFalse(view.palette.isHidden)
            XCTAssertTrue(view.palette.control(view.palette.search, textView: field,
                                               doCommandBy: #selector(NSResponder.cancelOperation(_:))))
            XCTAssertTrue(view.palette.isHidden)
            XCTAssertTrue(intents.isEmpty)
        }
        view.choosePage(nil)
        let old = try XCTUnwrap(view.palette.source)
        let option = try XCTUnwrap(view.palette.visible.last)
        model.receive(try packet("text", ack: 1, frame: 2))
        try typeAfterRefresh()
        view.palette.picked?(old, option)
        XCTAssertTrue(intents.isEmpty)
        var offer: [String: Any] = ["key": "a", "options": ["Alpha", "Beta"], "confirm": "Send",
                                    "ready": false, "complete": false, "through": 0]
        model.receive(try packet("text", ack: 1, frame: 3, review: offer))
        view.chooseAnswer()
        let source = try XCTUnwrap(view.palette.source)
        let second = try XCTUnwrap(view.palette.visible.last)
        offer["key"] = "b"
        model.receive(try packet("text", ack: 1, frame: 4, review: offer))
        try typeAfterRefresh()
        view.palette.picked?(source, second)
        XCTAssertTrue(intents.isEmpty)
        view.chooseAnswer()
        model.receive(try packet("text", ack: 1, frame: 5))
        try typeAfterRefresh()
        model.receive(try packet("text", ack: 1, frame: 6, review: offer))
        view.chooseAnswer()
        view.palette.search.stringValue = "Beta"
        view.palette.filter()
        XCTAssertEqual(view.palette.visible.count, 1)
        XCTAssertTrue(view.palette.control(view.palette.search, textView: NSTextView(),
                                           doCommandBy: #selector(NSResponder.insertNewline(_:))))
        XCTAssertEqual(intents.compactMap { $0["op"] as? String }, ["choose"])
        XCTAssertEqual(intents.last?["index"] as? Int, 1)
        XCTAssertEqual(intents.last?["key"] as? String, "b")
        XCTAssertEqual(model.packet?.overview?.draft.text, "text")
    }

    // [screen.guard] [queue.changed]
    func testBannersNavigateOnlyAfterHomeAcknowledgesTheRequest() throws {
        let model = DesktopModel()
        let payload = NotificationCoordinator.makePayload(for: Need(id: "q1", kind: .question,
            from: "Session", text: "Example", seen: "revision-3"))
        var sent = [[String: Any]]()
        model.send = { data in
            if let message = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let intent = message["intent"] as? [String: Any] { sent.append(intent) }
        }
        var opened = 0
        model.onNotice = { opened += 1 }
        model.showNotice(payload)
        XCTAssertTrue(sent.isEmpty)
        model.receive(try packet("Keep this", frame: 1))
        model.showNotice(payload)
        model.showNotice(payload)
        XCTAssertEqual(sent.compactMap { $0["op"] as? String }, ["notice"])
        XCTAssertEqual(sent.first?["frame"] as? Int, 1)
        XCTAssertEqual(sent.first?["need"] as? String, "q1")
        XCTAssertEqual(sent.first?["seen"] as? String, "revision-3")
        XCTAssertEqual(opened, 0)
        model.receive(try packet("Keep this", ack: 1, frame: 2, error: "missing_request"))
        XCTAssertEqual(opened, 0)
        let review: [String: Any] = ["key": "r", "confirm": "Send", "options": ["One"],
                                     "ready": false, "complete": false, "through": 0]
        model.receive(try packet("Keep this", ack: 1, frame: 3, review: review))
        model.showNotice(payload)
        model.receive(try packet("Reply", ack: 1, frame: 4, reply: "somewhere"))
        model.showNotice(payload)
        XCTAssertEqual(sent.count, 1)
        model.receive(try packet("Keep this", ack: 1, frame: 5))
        model.showNotice(payload)
        XCTAssertFalse(model.preparingWindow)
        var data = try XCTUnwrap(JSONSerialization.jsonObject(with: packet("Keep this", ack: 2, frame: 6)) as? [String: Any])
        var view = try XCTUnwrap(data["overview"] as? [String: Any])
        view["controls"] = ["page": 3, "action": 0, "terminal": "requests",
                            "choices": [["page": 3, "label": "Needs you"]]]
        view["requests"] = [["selected": true, "label": "Example"]]
        data["overview"] = view
        model.receive(try JSONSerialization.data(withJSONObject: data))
        XCTAssertEqual(opened, 1)
        XCTAssertEqual(model.packet?.overview?.draft.text, "Keep this")
        model.edit("Typing", typing: true)
        model.showNotice(payload)
        XCTAssertFalse(model.preparingWindow)
        XCTAssertEqual(sent.compactMap { $0["op"] as? String }, ["notice", "notice", "replace"])
    }

    // [screen.select] [queue.changed] [queue.answer-once]
    func testReaderChoicesAreBoundToTheRenderedQuestionAndNeverSend() throws {
        let view = DesktopView(defaults: try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString)))
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        let model = view.model
        model.onConnect = nil
        var intents = [[String: Any]]()
        model.send = { data in
            if let message = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let intent = message["intent"] as? [String: Any] { intents.append(intent) }
        }
        func question(_ frame: Int, _ paragraph: Int = 0, _ option: Int = 1) throws {
            let action: [String: Any] = ["paragraph": paragraph, "choice": option, "label": "Choose 2"]
            let panel: [String: Any] = ["key": "q\(frame)", "options": ["One", "Two"],
                                        "choices": [action], "confirm": "Send answer",
                                        "ready": false, "complete": false, "through": 0]
            model.receive(try packet("Keep this", frame: frame, review: panel))
        }
        try question(1)
        let reader = view.reader
        let link = (reader.string as NSString).range(of: "Choose 2")
        guard link.location != NSNotFound else { return XCTFail("No answer on the question") }
        func token() throws -> Any {
            try XCTUnwrap(reader.attributedString().attribute(.link, at: link.location, effectiveRange: nil))
        }
        let stale = try token()
        try question(2)
        try question(3, 1)
        try question(4, 0, 2)
        XCTAssertEqual(model.packet?.frame, 2)
        XCTAssertNil(reader.block(containing: link))
        XCTAssertEqual(model.packet?.overview?.draft.text, "Keep this")
        intents.removeAll()
        model.chooseInline(epoch: "old", frame: 2, index: 0)
        model.chooseInline(epoch: "host", frame: 1, index: 0)
        model.chooseInline(epoch: "host", frame: 2, index: 1)
        reader.clicked(onLink: stale, at: link.location)
        XCTAssertTrue(intents.isEmpty)
        reader.clicked(onLink: try token(), at: link.location)
        reader.clicked(onLink: try token(), at: link.location)
        XCTAssertEqual(intents.compactMap { $0["op"] as? String }, ["choose"])
        XCTAssertEqual(intents.first?["key"] as? String, "q2")
        XCTAssertEqual(intents.first?["index"] as? Int, 1)
        XCTAssertEqual(intents.first?["frame"] as? Int, 2)
    }

    // [screen.select] [queue.changed] [queue.answer-once]
    func testAnAnswerFieldRequiresItsOwnQuestionAndOnlyPreviewsAcknowledgedText() throws {
        let model = DesktopModel()
        var sent = [[String: Any]]()
        model.send = { data in
            if let message = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let intent = message["intent"] as? [String: Any] { sent.append(intent) }
        }
        let panel: [String: Any] = ["key": "first", "options": [String](), "confirm": "Review answer…",
                                     "writing": true, "complete": false, "through": 0, "ready": false]
        model.receive(try packet("Keep me"))
        model.receive(try packet("bad", frame: 2, review: panel))
        model.receive(try packet("bad", frame: 2, review: panel, answer: "second"))
        model.receive(try packet("bad", frame: 2, review: panel, reply: "s0", answer: "first"))
        model.receive(try packet("bad", frame: 2, answer: "first"))
        XCTAssertEqual(model.packet?.frame, 1)
        model.receive(try packet("", revision: 2, frame: 2, review: panel, answer: "first"))
        model.previewAnswer("")
        model.edit("Café", typing: false)
        model.previewAnswer("Café")
        model.confirmReview()
        model.receive(try packet("Café", ack: 1, revision: 3, frame: 3, review: panel, answer: "first"))
        model.previewAnswer("Cafe\u{301}")
        XCTAssertEqual(sent.count, 1)
        model.request(["op": "resize", "width": 510, "zoom": 100, "compact": false])
        XCTAssertTrue(model.resizing)
        model.previewAnswer("Café")
        model.receive(try packet("Café", ack: 2, revision: 3, frame: 4, review: panel, answer: "first"))
        XCTAssertFalse(model.resizing)
        XCTAssertEqual(sent.count, 2)
        model.previewAnswer("Café")
        model.edit("Never insert this in the prompt", typing: true)
        model.confirmReview()
        model.previewAnswer("Café")
        XCTAssertEqual(sent.compactMap { $0["op"] as? String }, ["replace", "resize", "preview"])
        XCTAssertEqual(sent.last?["key"] as? String, "first")
        XCTAssertEqual(sent.last?["frame"] as? Int, 4)
    }

    // [queue.changed] [screen.guard] [screen.select]
    func testExpiringAnAnswerWithAnUnacknowledgedEditOrCompositionKeepsItForCopying() throws {
        for marked in [false, true] {
            let model = DesktopModel()
            let panel: [String: Any] = ["key": "abc", "options": [String](), "confirm": "Review answer…",
                                        "writing": true, "complete": false, "through": 0, "ready": false]
            model.receive(try packet("part", review: panel, answer: "abc"))
            if !marked { model.edit("part of an answer", typing: true) }
            model.receive(try packet("part", revision: 2, frame: 2), composing: marked)
            XCTAssertTrue(model.refused)
            XCTAssertFalse(model.canRefreshEditor)
            model.restore()
            XCTAssertTrue(model.canRefreshEditor)
            XCTAssertNil(model.packet?.overview?.draft.answer)
        }
    }

    // [queue.changed] [screen.guard]
    func testChoiceMenusSurviveExposureButNeverApplyAgainstChangedChecks() throws {
        let model = DesktopModel()
        var panel: [String: Any] = ["key": "same", "options": ["A", "B"], "confirm": "Send",
                                    "multiple": true, "selected": [0], "written": false,
                                    "complete": false, "through": 0, "ready": false]
        let menu = DesktopPalette.Source(epoch: "host", frame: 1, question: "same", checked: [0], written: false)
        model.receive(try packet("", frame: 2, review: panel))
        XCTAssertTrue(menu.matches(model.packet))
        for invalid in [[-1], [1, 1], [2]] {
            panel["selected"] = invalid
            model.receive(try packet("", frame: 3, review: panel))
            XCTAssertEqual(model.packet?.frame, 2)
        }
        panel["selected"] = [0, 1]
        model.receive(try packet("", frame: 3, review: panel))
        XCTAssertFalse(menu.matches(model.packet))
    }

    // [screen.guard]
    func testOnlyFullyVisiblePointsCountTowardReview() throws {
        let text = NSRect(x: 10, y: 8.5, width: 440, height: 1000.25)
        var visible = NSRect(x: 0, y: 0, width: 480, height: 400)
        let first = try XCTUnwrap(ReviewArea(text: text, visible: visible))
        XCTAssertEqual(first.fields, ["width": 480, "height": 1001, "top": 0, "bottom": 391])
        visible.origin.y = 750
        let last = try XCTUnwrap(ReviewArea(text: text, visible: visible))
        XCTAssertEqual(last.top, 742)
        XCTAssertEqual(last.bottom, last.height)
        visible.size.width = 449
        XCTAssertNil(ReviewArea(text: text, visible: visible))
        XCTAssertNil(ReviewArea(text: text, visible: .zero))
    }

    // [screen.guard]
    func testAButtonCannotChangeItsMeaningDuringThePress() {
        let button = DesktopActionButton()
        var frame: UInt64 = 1
        var key: String? = nil
        var bounds = NSRect(x: 400, y: 30, width: 120, height: 28)
        var active = true
        button.current = {
            active ? .init(epoch: "first", frame: frame, key: key, label: "Send", bounds: bounds, area: nil) : nil
        }
        var checks = 0
        button.trackPress {
            XCTAssertTrue(button.stillCurrent)
            key = "new review"
            XCTAssertFalse(button.stillCurrent)
            checks += 1
        }
        button.trackPress {
            frame += 1
            XCTAssertFalse(button.stillCurrent)
            checks += 1
        }
        button.trackPress {
            bounds.origin.x += 1
            XCTAssertFalse(button.stillCurrent)
            checks += 1
        }
        button.trackPress {
            active = false
            XCTAssertFalse(button.stillCurrent)
            checks += 1
        }
        XCTAssertEqual(checks, 4)
    }

    // [screen.select]
    func testPathsStayTextAndNeverRequireReadingOrResolvingThem() throws {
        let group = [URL(fileURLWithPath: "/sample/team folder", isDirectory: true),
                     URL(fileURLWithPath: "/sample/写真 1.png", isDirectory: false)]
        let paths = try XCTUnwrap(DesktopPaths(group))
        XCTAssertEqual(paths.text, "/sample/team folder\n/sample/写真 1.png")
        XCTAssertEqual(paths.count, 2)
        XCTAssertNil(DesktopPaths([]))
        XCTAssertNil(DesktopPaths(Array(repeating: group[0], count: 33)))
        XCTAssertNil(DesktopPaths(group + [try XCTUnwrap(URL(string: "https://example.test/document"))]))
        XCTAssertNil(DesktopPaths(group + [URL(fileURLWithPath: "/sample/bad\nline", isDirectory: false)]))
    }

    // [sessions.search]
    func testSearchMarksUseWholeCharactersAndIgnoreStaleByteRanges() {
        let word = "👩🏽‍💻"
        let end = word.utf8.count + 1
        let value = DesktopPacket.Excerpt(text: "a" + word + "b",
            ranges: [[1, end], [2, end], [1, 5], [-1, end], [0, end+2], [0], [end, end]])
        XCTAssertEqual(value.highlights, [NSRange(location: 1, length: word.utf16.count)])
    }

    private func packet(_ text: String, ack: Int = 0, revision: Int = 1, frame: Int = 1,
                        epoch: String = "host", error: String? = nil, review: [String: Any]? = nil,
                        reply: String? = nil, answer: String? = nil) throws -> Data {
        var response: [String: Any] = [
            "v": 1, "epoch": epoch, "frame": frame, "revision": revision, "ack": ack,
            "overview": [
                "style": [21,15,14,12,13,4,315,30],
                "draft": ["model": "Example", "folder": "sample", "editable": true, "text": text,
                          "anchor": text.utf8.count, "caret": text.utf8.count],
                "connected": true, "query": "", "rows": [], "reader": [],
                "total": 0
            ] as [String: Any]
        ]
        var view = try XCTUnwrap(response["overview"] as? [String: Any])
        var draft = try XCTUnwrap(view["draft"] as? [String: Any])
        draft["reply"] = reply
        draft["answer"] = answer
        view["draft"] = draft
        view["conversation"] = ["enter": reply == nil, "back": reply != nil, "send": false,
                                "queue": reply != nil, "steer": reply != nil, "status": ""] as [String: Any]
        view["launch"] = review == nil
        view["question"] = review == nil
        if review == nil {
            view["destinations"] = [["group": "Folder", "label": "Project", "selected": false]]
            view["controls"] = ["page": 0, "action": 2, "terminal": "resume",
                                "choices": [["page": 0, "label": "Overview"], ["page": 3, "label": "Needs you"]]]
        }
        if let review {
            view["review"] = review
            view["reader"] = [["role": 1, "gap": 6, "text": "Review the draft"]]
        }
        response["overview"] = view
        if let error { response["error"] = error }
        return try JSONSerialization.data(withJSONObject: response)
    }

    // [queue.first] The compact reader and a menu can both have no visible sessions.
    func testOnlyTheSelectedRequestCanAppearInTheReadersReceipt() throws {
        var message = try XCTUnwrap(JSONSerialization.jsonObject(with: packet("")) as? [String: Any])
        var view = try XCTUnwrap(message["overview"] as? [String: Any])
        var controls = try XCTUnwrap(view["controls"] as? [String: Any])
        controls["page"] = 3
        view["controls"] = controls
        view["requests"] = [["label": "Build", "selected": true] as [String: Any]]
        let model = DesktopModel()
        var sent: [Data] = []
        model.send = { sent.append($0) }
        for index in [1, 0] {
            view["reveal"] = index
            message["overview"] = view
            model.receive(try JSONSerialization.data(withJSONObject: message))
            XCTAssertEqual(model.packet != nil, index == 0)
        }
        let current = try XCTUnwrap(model.packet)
        model.presented(frame: current.frame, rows: [], reader: nil)
        model.presented(frame: current.frame, rows: [], reader: nil, request: current.overview?.reveal)
        let receipts = try sent.map { data in
            let envelope = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
            return try XCTUnwrap(envelope["intent"] as? [String: Any])
        }
        XCTAssertEqual(receipts.map { $0["request"] as? Int }, [nil, 0])
    }

    // [screen.widths] [screen.select]
    func testPromptGrowsWithWrappedTextAndReturnsSpaceToTheReader() throws {
        _ = NSApplication.shared
        let view = DesktopView(defaults: try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString)))
        view.frame = NSRect(x: 0, y: 0, width: 1164, height: 726)
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        view.model.onConnect = nil
        let window = NSWindow(contentRect: view.bounds, styleMask: .borderless, backing: .buffered, defer: false)
        window.contentView = view
        func show(_ text: String, _ revision: Int) throws -> CGFloat {
            var message = try XCTUnwrap(JSONSerialization.jsonObject(with: packet(text, revision: revision, frame: revision)) as? [String: Any])
            var page = try XCTUnwrap(message["overview"] as? [String: Any])
            page["composer"] = [44, 168]
            message["overview"] = page
            view.model.receive(try JSONSerialization.data(withJSONObject: message))
            view.layoutSubtreeIfNeeded()
            XCTAssertEqual(view.editor.string, text)
            return try XCTUnwrap(view.editor.enclosingScrollView).frame.height
        }
        let small = try show("", 1)
        XCTAssertEqual(small, 44)
        let room = try XCTUnwrap(view.reader.enclosingScrollView).frame.height
        let multiple = try show("One\nTwo\nThree\nFour\n", 2)
        XCTAssertGreaterThan(multiple, small)
        XCTAssertLessThan(multiple, 168)
        XCTAssertGreaterThan(try show(String(repeating: "wrapped text café 更新 ", count: 30), 3), small)
        XCTAssertEqual(try show(String(repeating: "long line\n", count: 3000), 4), 168)
        XCTAssertLessThan(try XCTUnwrap(view.reader.enclosingScrollView).frame.height, room)
        view.editor.setSelectedRange(NSRange(location: 5, length: 4))
        window.setContentSize(NSSize(width: 480, height: 320))
        view.layoutSubtreeIfNeeded()
        XCTAssertLessThanOrEqual(try XCTUnwrap(view.editor.enclosingScrollView).frame.height, 74)
        XCTAssertEqual(view.editor.selectedRange(), NSRange(location: 5, length: 4))
        window.setContentSize(NSSize(width: 1164, height: 726))
        XCTAssertEqual(try show("Short", 5), small)
        XCTAssertEqual(try XCTUnwrap(view.reader.enclosingScrollView).frame.height, room)
    }

    // [queue.answer-once] Dismissal is always about the current result.
    func testDeliveryStaysWithThePromptAndCannotDismissAWritingOrNewerRequest() throws {
        _ = NSApplication.shared
        let view = DesktopView(defaults: try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString)))
        view.frame = NSRect(x: 0, y: 0, width: 480, height: 400)
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        let model = view.model
        model.onConnect = nil
        let window = NSWindow(contentRect: view.bounds, styleMask: .borderless, backing: .buffered, defer: false)
        window.contentView = view
        var sent = [[String: Any]]()
        var resizeAck = 0
        model.send = { data in
            if let message = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let intent = message["intent"] as? [String: Any] {
                sent.append(intent)
                if intent["op"] as? String == "resize", let id = message["id"] as? Int { resizeAck = id }
            }
        }
        func show(_ frame: Int, waiting: Bool) throws {
            // The first layout can request a resize. Home acknowledges
            // that exact intent before the result can be dismissed.
            let data = try packet("Keep me", ack: resizeAck, frame: frame)
            var message = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
            var page = try XCTUnwrap(message["overview"] as? [String: Any])
            page["delivery"] = ["waiting": waiting, "problem": !waiting,
                                "title": waiting ? "Sending answer…" : "Answer unconfirmed",
                                "detail": "Check Needs you."] as [String: Any]
            message["overview"] = page
            model.receive(try JSONSerialization.data(withJSONObject: message))
            view.layoutSubtreeIfNeeded()
            XCTAssertEqual(view.editor.string, "Keep me")
            let control = try XCTUnwrap(view.subviews.compactMap { $0 as? DesktopActionButton }
                .first { $0.title == "Dismiss" })
            XCTAssertEqual(control.isHidden, waiting)
            if !waiting {
                let title = try XCTUnwrap(view.subviews.compactMap { $0 as? NSTextField }
                    .first { $0.stringValue == "Answer unconfirmed" })
                XCTAssertFalse(title.isHidden)
                XCTAssertLessThanOrEqual(title.frame.maxX, control.frame.minX)
            }
        }
        try show(1, waiting: true)
        model.dismissDelivery(epoch: "host", frame: 1)
        try show(2, waiting: false)
        XCTAssertFalse(model.resizing)
        model.dismissDelivery(epoch: "old", frame: 2)
        model.dismissDelivery(epoch: "host", frame: 1)
        XCTAssertFalse(sent.contains { $0["op"] as? String == "dismiss_delivery" })
        model.dismissDelivery(epoch: "host", frame: 2)
        XCTAssertEqual(sent.last?["op"] as? String, "dismiss_delivery")
        XCTAssertEqual(sent.last?["frame"] as? Int, 2)
    }

    // [sessions.open] [screen.select]
    func testReplyChangesCarryTheSelectionAndNeverRetargetEdits() throws {
        let model = DesktopModel()
        var sent = [[String: Any]]()
        model.send = { data in
            if let message = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let intent = message["intent"] as? [String: Any] { sent.append(intent) }
        }
        let draft = "a☕"
        let selection = NSRange(location: 1, length: 1)
        model.receive(try packet(draft))
        XCTAssertFalse(model.compose(replying: true, text: "b", selection: selection))
        XCTAssertTrue(model.compose(replying: true, text: draft, selection: selection))
        XCTAssertTrue(model.switching)
        XCTAssertEqual(sent.last?["anchor"] as? Int, 1)
        XCTAssertEqual(sent.last?["caret"] as? Int, 4)
        model.history(redo: false)
        model.receive(try packet(draft, ack: 1, revision: 2, frame: 2, reply: "a"))
        XCTAssertFalse(model.switching)
        model.beginReview(prompt: true, text: draft)
        XCTAssertFalse(model.pick(frame: 2, index: 0))
        XCTAssertFalse(model.browse(frame: 2, page: 3))
        model.reviewReply(text: "stale", steer: true)
        XCTAssertEqual(sent.count, 1)
        model.reviewReply(text: draft, steer: false)
        XCTAssertTrue(model.switching)
        model.edit(draft + "!", typing: true)
        XCTAssertFalse(model.unsaved)
        XCTAssertEqual(sent.last?["kind"] as? String, "reply")
        model.receive(try packet(draft, ack: 2, revision: 2, frame: 3, reply: "a"))
        model.reviewReply(text: draft, steer: true)
        XCTAssertEqual(sent.last?["kind"] as? String, "steer")
        model.receive(try packet(draft, ack: 3, revision: 2, frame: 4, reply: "a"))
        model.edit("mine", typing: true)
        model.edit("mine!", typing: true)
        XCTAssertFalse(model.compose(replying: false, text: "mine!", selection: selection))
        model.receive(try packet("mine", ack: 4, revision: 4, frame: 5, reply: "b"))
        XCTAssertTrue(model.refused)
        XCTAssertEqual(sent.compactMap { $0["op"] as? String }, ["compose", "review", "review", "replace"])
    }

    // [prompt.names] [screen.guard]
    func testRefreshingAnOpenMenuCannotApplyAnotherDestinationOrBeginAReview() throws {
        let model = DesktopModel()
        var intents = [[String: Any]]()
        model.send = { data in
            if let message = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let intent = message["intent"] as? [String: Any] {
                intents.append(intent)
            }
        }
        model.receive(try packet("draft"))
        model.receive(try packet("draft", frame: 2))
        XCTAssertFalse(model.pick(frame: 1, index: 0))
        XCTAssertFalse(model.pick(frame: 2, index: 1))
        XCTAssertFalse(model.browse(frame: 1, page: 3))
        XCTAssertFalse(model.browse(frame: 2, page: 7))
        XCTAssertTrue(intents.isEmpty)
        XCTAssertTrue(model.browse(frame: 2, page: 3))
        model.receive(try packet("draft", ack: 1, frame: 3))
        XCTAssertTrue(model.pick(frame: 3, index: 0))
        XCTAssertEqual(intents.compactMap { $0["op"] as? String }, ["browse", "pick"])
        XCTAssertEqual(intents.last?["revision"] as? Int, 1)
        XCTAssertEqual(model.packet?.overview?.draft.text, "draft")
    }

    // [screen.guard] [settings.now]
    func testOpeningASettingFreezesTheDraftUntilHomeResponds() throws {
        _ = NSApplication.shared
        let view = DesktopView(defaults: try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString)))
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        let model = view.model
        model.onConnect = nil
        var response = try XCTUnwrap(JSONSerialization.jsonObject(with: packet("draft")) as? [String: Any])
        var settings = try XCTUnwrap(response["overview"] as? [String: Any])
        settings["controls"] = ["page": 6, "action": 0, "terminal": "resume",
                                "choices": [["page": 6, "label": "Settings"]]] as [String: Any]
        settings["reader"] = [["role": 1, "gap": 6, "text": "Continue incomplete turns"]]
        settings["actions"] = [["paragraph": 0, "label": "Review turning off…"]]
        response["overview"] = settings
        model.receive(try JSONSerialization.data(withJSONObject: response))
        XCTAssertTrue(view.editor.isEditable)
        model.request(["op": "resize", "width": 1164, "zoom": 100, "compact": false])
        XCTAssertTrue(model.follow(epoch: "host", frame: 1, index: 0))
        XCTAssertFalse(view.editor.isEditable)
        model.receive(try packet("draft", ack: 1))
        XCTAssertFalse(view.editor.isEditable)
        view.editor.insertPlainText("!")
        model.edit("draft!", typing: true)
        XCTAssertFalse(model.unsaved)
        model.receive(try packet("draft", ack: 2, error: "stale"))
        XCTAssertTrue(view.editor.isEditable)
        XCTAssertFalse(model.refused)
        XCTAssertEqual(view.editor.string, "draft")
    }

    // [screen.guard] [screen.select]
    func testReviewFreezesTypingBeforeItsAcknowledgementAndPreservesVisibilityEdges() throws {
        _ = NSApplication.shared
        let view = DesktopView(defaults: try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString)))
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        let model = view.model
        model.onConnect = nil
        var sent = [[String: Any]]()
        model.send = { data in
            if let message = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let intent = message["intent"] as? [String: Any] { sent.append(intent) }
        }
        model.receive(try packet("hello"))
        XCTAssertTrue(view.editor.isEditable)
        model.request(["op": "resize", "width": 1164, "zoom": 100, "compact": false])
        model.beginReview(prompt: true, text: view.editor.string)
        XCTAssertFalse(view.editor.isEditable)
        view.editor.insertPlainText("!")
        model.edit("hello!", typing: true)
        model.history(redo: false)
        model.beginReview(prompt: true, text: view.editor.string)
        XCTAssertEqual(view.editor.string, "hello")
        XCTAssertFalse(model.unsaved)
        model.receive(try packet("hello", ack: 1))
        XCTAssertFalse(view.editor.isEditable)
        model.request(["op": "visible", "active": false])
        model.request(["op": "visible", "active": true])
        model.receive(try packet("hello", ack: 2, error: "stale"))
        XCTAssertTrue(view.editor.isEditable)
        model.receive(try packet("hello", ack: 3))
        XCTAssertEqual(sent.compactMap { $0["op"] as? String }, ["resize", "review", "visible", "visible"])
        XCTAssertEqual(sent.compactMap { $0["active"] as? Bool }, [false, true])
        XCTAssertFalse(model.refused)
        XCTAssertEqual(view.editor.string, "hello")
    }

    // [screen.guard] [queue.answer-once]
    func testConfirmationCannotFollowAnUnacknowledgedChoiceOrReplayAfterRestart() throws {
        let model = DesktopModel()
        var sent: [[String: Any]] = []
        model.send = { data in
            if let message = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let intent = message["intent"] as? [String: Any] {
                sent.append(intent)
            }
        }
        model.receive(try packet("first"))
        model.beginReview(prompt: true, text: "changed")
        XCTAssertTrue(sent.isEmpty)
        model.beginReview(prompt: false, text: "first")
        XCTAssertEqual(sent.last?["kind"] as? String, "question")
        var review: [String: Any] = ["options": ["One", "Two"], "key": "observed",
                                     "confirm": "Send answer", "ready": false, "complete": false, "through": 0]
        model.receive(try packet("first", ack: 1, frame: 2, review: review))
        model.confirmReview()
        model.choose(2)
        XCTAssertEqual(sent.count, 1)
        model.choose(1)
        XCTAssertEqual(sent.last?["index"] as? Int, 1)
        review["picked"] = 1
        review["ready"] = true
        review["complete"] = true
        review["through"] = 120
        model.receive(try packet("first", ack: 1, frame: 3, review: review))
        model.confirmReview()
        XCTAssertEqual(sent.count, 2)
        model.receive(try packet("first", ack: 2, frame: 4, review: review))
        model.exposeReview(ReviewArea(text: NSRect(x: 20, y: 10, width: 300, height: 120),
                                     visible: NSRect(x: 0, y: 0, width: 340, height: 160)))
        XCTAssertEqual((sent.last?["area"] as? [String: Int])?["bottom"], 120)
        XCTAssertEqual(sent.last?["op"] as? String, "exposed")
        model.confirmReview()
        model.confirmReview()
        XCTAssertEqual(sent.count, 4)
        XCTAssertEqual(sent.last?["key"] as? String, "observed")
        XCTAssertEqual(sent.last?["frame"] as? Int, 4)
        model.receive(try packet("first", epoch: "replacement"))
        model.confirmReview()
        XCTAssertEqual(sent.count, 4)
    }

    // [screen.guard]
    func testAnInactiveWindowCannotConfirmAndCancelReturnsTheSameDraft() throws {
        _ = NSApplication.shared
        let defaults = try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString))
        let view = DesktopView(defaults: defaults)
        view.frame = NSRect(x: 0, y: 0, width: 900, height: 660)
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        view.model.onConnect = nil
        var sent = [Data]()
        view.model.send = { data in sent.append(data) }
        let review: [String: Any] = ["options": [], "key": "observed",
                                     "confirm": "Start session", "ready": true, "complete": true, "through": 120]
        view.model.receive(try packet("draft", review: review))
        view.layoutSubtreeIfNeeded()
        XCTAssertFalse(view.editor.isEditable)
        XCTAssertTrue(view.reader.string.contains("Review the draft"))
        let before = sent.count
        view.review()
        XCTAssertEqual(sent.count, before)
        view.model.receive(try packet("draft", frame: 2))
        XCTAssertTrue(view.editor.isEditable)
        XCTAssertEqual(view.editor.string, "draft")
    }

    // [screen.select]
    func testACommittedEditUsesTheOriginalUTF8Offsets() {
        let change = DesktopSplice(before: "a👩🏽‍💻e\u{301}b", after: "acafé\n更新e\u{301}b")
        XCTAssertEqual(change.anchor, 1)
        XCTAssertEqual(change.caret, 16)
        XCTAssertEqual(change.insert, "café\n更新")
        let accent = DesktopSplice(before: "é", after: "e\u{301}")
        XCTAssertEqual(accent.caret, 2)
        XCTAssertEqual(accent.insert.utf8.count, 3)
        let reversed = DesktopPacket.Draft(text: "a👩🏽‍💻b", model: "", folder: "", anchor: 16, caret: 1, editable: true, reply: nil)
        XCTAssertEqual(reversed.selection, NSRange(location: 1, length: 7))
    }

    // [screen.restart]
    func testTypingPasteAndUndoWaitForTheAcknowledgedDraft() throws {
        let model = DesktopModel()
        var sent: [Data] = []
        model.send = { sent.append($0) }
        func request(_ index: Int) throws -> [String: Any] {
            let root = try XCTUnwrap(JSONSerialization.jsonObject(with: sent[index]) as? [String: Any])
            return try XCTUnwrap(root["intent"] as? [String: Any])
        }
        model.receive(try packet(""))
        model.edit("a", typing: true)
        model.edit("a👩🏽‍💻\n", typing: false)
        model.history(redo: false)
        XCTAssertEqual(sent.count, 1)
        XCTAssertEqual(try request(0)["insert"] as? String, "a")
        model.receive(try packet("", frame: 2))
        XCTAssertFalse(model.canRefreshEditor)
        XCTAssertEqual(sent.count, 1)
        model.receive(try packet("a", ack: 1, revision: 2, frame: 3))
        XCTAssertEqual(try request(1)["anchor"] as? Int, 1)
        XCTAssertEqual(try request(1)["insert"] as? String, "👩🏽‍💻\n")
        model.receive(try packet("a👩🏽‍💻\n", ack: 2, revision: 3, frame: 4))
        XCTAssertEqual(try request(2)["op"] as? String, "undo")
        XCTAssertEqual(try request(2)["revision"] as? Int, 3)
        model.receive(try packet("a", ack: 3, revision: 4, frame: 5))
        XCTAssertTrue(model.canRefreshEditor)
        XCTAssertEqual(model.packet?.overview?.draft.text, "a")
    }

    // [screen.guard] [queue.answer-once]
    func testQueuedTerminalHandoffDoesNotFollowAChangedRequestOrSession() throws {
        for route in ["requests", "session", "prompt"] {
            let model = DesktopModel()
            var sent: [Data] = []
            model.send = { sent.append($0) }
            model.receive(try packet("ab", frame: 9))
            model.request(["op": "visible", "active": true])
            model.terminal(route: route, text: "ab", selection: NSRange(location: 1, length: 1))
            XCTAssertEqual(sent.count, 1)
            model.receive(try packet("ab", ack: 1, frame: 10))
            XCTAssertEqual(sent.count, 2)
            let last = try XCTUnwrap(sent.last)
            let envelope = try XCTUnwrap(JSONSerialization.jsonObject(with: last) as? [String: Any])
            let intent = try XCTUnwrap(envelope["intent"] as? [String: Any])
            XCTAssertEqual(intent["route"] as? String, route)
            XCTAssertEqual(intent["frame"] as? Int, route == "prompt" ? 10 : 9)
        }
    }

    // [screen.guard]
    func testARefusedEditNeverForwardsTheFollowingActionOrOverwritesLocalText() throws {
        let model = DesktopModel()
        var count = 0
        model.send = { _ in count += 1 }
        model.receive(try packet("a"))
        model.edit("ab", typing: true)
        model.terminal(route: "prompt", text: "ab", selection: NSRange(location: 2, length: 0))
        model.receive(try packet("other", ack: 1, revision: 2, frame: 2, error: "stale"))
        XCTAssertEqual(count, 1)
        XCTAssertTrue(model.refused)
        XCTAssertFalse(model.canRefreshEditor)
        model.restore()
        XCTAssertTrue(model.canRefreshEditor)
        XCTAssertEqual(model.packet?.overview?.draft.text, "other")
    }

    // [screen.restart] An interrupted writer must leave the local text selectable.
    func testAClosedChannelKeepsTheUnacknowledgedTextUntilExplicitRestore() throws {
        _ = NSApplication.shared
        let defaults = try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString))
        let view = DesktopView(defaults: defaults)
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        view.model.onConnect = nil
        view.model.receive(try packet("before"))
        view.editor.selectAll(nil)
        view.editor.insertText("after", replacementRange: view.editor.selectedRange())
        XCTAssertTrue(view.model.unsaved)
        view.disconnect()
        XCTAssertEqual(view.editor.string, "after")
        XCTAssertFalse(view.editor.isEditable)
        XCTAssertTrue(view.editor.isSelectable)
        XCTAssertFalse(view.isHidden)
        view.model.receive(try packet("before", epoch: "next"))
        XCTAssertTrue(view.model.refused)
        XCTAssertEqual(view.editor.string, "after")
        view.review()
        XCTAssertTrue(view.editor.isEditable)
        XCTAssertEqual(view.editor.string, "before")
    }

    // [sessions.search]
    func testSearchReturnAndMenusCannotOpenAnOlderMatch() throws {
        _ = NSApplication.shared
        let view = DesktopView(defaults: try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString)))
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        let model = view.model
        model.onConnect = nil
        var intents = [[String: Any]]()
        model.send = { data in
            if let message = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let intent = message["intent"] as? [String: Any] { intents.append(intent) }
        }
        func show(_ frame: Int, _ ack: Int, _ query: String, _ id: String, count: Int = 1, waiting: Bool = false) throws {
            var response = try XCTUnwrap(JSONSerialization.jsonObject(with: packet("draft", ack: ack, frame: frame)) as? [String: Any])
            var page = try XCTUnwrap(response["overview"] as? [String: Any])
            page["query"] = query
            page["waiting"] = waiting
            page["rows"] = [["id": id, "title": id, "status": "Working", "client": "Example", "folder": "", "summary": ""]]
            page["total"] = 1
            page["filter"] = 0
            page["filters"] = [["index": 0, "count": 1, "label": "All"], ["index": 2, "count": count, "label": "Working"]]
            response["overview"] = page
            model.receive(try JSONSerialization.data(withJSONObject: response))
        }
        try show(1, 0, "", "old")
        try show(2, 0, "", "invalid", count: -1)
        XCTAssertEqual(model.packet?.frame, 1)
        XCTAssertFalse(model.filter(epoch: "old", frame: 1, section: 2))
        XCTAssertFalse(model.filter(epoch: "host", frame: 1, section: 1))
        view.search.stringValue = "new"
        let enter = #selector(NSResponder.insertNewline(_:))
        let field = NSTextView()
        XCTAssertTrue(view.control(view.search, textView: field, doCommandBy: enter))
        XCTAssertTrue(intents.isEmpty)
        view.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: view.search))
        XCTAssertTrue(view.control(view.search, textView: field, doCommandBy: enter))
        XCTAssertFalse(model.filter(epoch: "host", frame: 1, section: 2))
        XCTAssertEqual(intents.compactMap { $0["op"] as? String }, ["search"])
        // The acknowledgement can precede the history reply. Its first match can still move.
        try show(3, 1, "new", "provisional", waiting: true)
        XCTAssertFalse(model.pendingSearch)
        XCTAssertTrue(view.control(view.search, textView: field, doCommandBy: enter))
        XCTAssertTrue(view.control(view.search, textView: field, doCommandBy: #selector(NSResponder.moveDown(_:))))
        XCTAssertEqual(intents.compactMap { $0["op"] as? String }, ["search"])
        try show(4, 1, "new", "current")
        XCTAssertFalse(model.filter(epoch: "host", frame: 1, section: 2))
        XCTAssertTrue(view.control(view.search, textView: field, doCommandBy: enter))
        XCTAssertEqual(intents.last?["session"] as? String, "current")
        XCTAssertEqual(intents.compactMap { $0["op"] as? String }, ["search", "read"])
        XCTAssertEqual(view.editor.string, "draft")
    }

    // [sessions.search]
    func testEmptyListClearsOnlyTheChosenFilterAndLeavesTheDraftAlone() throws {
        _ = NSApplication.shared
        let view = DesktopView(defaults: try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString)))
        view.frame = NSRect(x: 0, y: 0, width: 480, height: 320)
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        view.model.onConnect = nil
        var intents = [[String: Any]]()
        view.model.send = { data in
            if let message = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let intent = message["intent"] as? [String: Any] { intents.append(intent) }
        }
        func show(_ frame: Int, _ filter: Int) throws {
            var response = try XCTUnwrap(JSONSerialization.jsonObject(with: packet("draft", ack: frame - 1, frame: frame)) as? [String: Any])
            var page = try XCTUnwrap(response["overview"] as? [String: Any])
            page["style"] = [21, 15, 14, 12, 13, 4, 0, 30]
            page["query"] = "nothing"
            page["filter"] = filter
            page["filters"] = [["index": 0, "count": 0, "label": "All"],
                               ["index": 2, "count": 0, "label": "Working"]]
            response["overview"] = page
            view.model.receive(try JSONSerialization.data(withJSONObject: response))
            view.layoutSubtreeIfNeeded()
        }
        try show(1, 2)
        XCTAssertEqual(intents.last?["op"] as? String, "resize")
        try show(2, 2)
        XCTAssertFalse(view.emptyList.isHidden)
        XCTAssertFalse(view.clearButton.isHidden)
        XCTAssertEqual(view.clearButton.title, "All statuses")
        view.clearResults()
        XCTAssertEqual(intents.last?["section"] as? Int, 0)
        XCTAssertEqual(view.search.stringValue, "nothing")
        try show(3, 0)
        XCTAssertEqual(view.clearButton.title, "Clear search")
        view.clearResults()
        XCTAssertEqual(intents.last?["query"] as? String, "")
        XCTAssertEqual(view.editor.string, "draft")
    }

    // [sessions.search] [screen.widths]
    func testARepeatedTitleCanShowTheSearchHitAndItsFolderAtTheSameTime() throws {
        _ = NSApplication.shared
        let view = DesktopView(defaults: try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString)))
        view.frame = NSRect(x: 0, y: 0, width: 1000, height: 480)
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        view.model.onConnect = nil
        let window = NSWindow(contentRect: view.bounds, styleMask: .borderless, backing: .buffered, defer: false)
        window.contentView = view
        var message = try XCTUnwrap(JSONSerialization.jsonObject(with: packet("")) as? [String: Any])
        var page = try XCTUnwrap(message["overview"] as? [String: Any])
        page["total"] = 2
        page["rows"] = [
            ["id": "s0", "title": "Fix tests", "status": "Needs you", "client": "Example",
             "folder": "/demo/α/api", "summary": "", "context": "α/api", "cues": 6] as [String: Any],
            ["id": "s1", "title": "Fix tests", "status": "Working", "client": "Example",
             "folder": "/demo/β/api", "summary": "", "context": "β/api", "cues": 13,
             "excerpt": ["text": "Replayed a failure", "ranges": [[11, 18]]] as [String: Any]]
        ]
        message["overview"] = page
        view.model.receive(try JSONSerialization.data(withJSONObject: message))
        view.layoutSubtreeIfNeeded()
        func labels(_ row: Int) throws -> [String] {
            let cell = try XCTUnwrap(view.table.view(atColumn: 0, row: row, makeIfNecessary: true))
            cell.layoutSubtreeIfNeeded()
            return cell.subviews.compactMap { ($0 as? NSTextField).flatMap { $0.isHidden ? nil : $0.stringValue } }
        }
        XCTAssertEqual(try labels(0), ["Fix tests", "α/api"])
        XCTAssertEqual(try labels(1), ["Fix tests", "Replayed a failure", "β/api"])
        XCTAssertGreaterThan(view.table.rect(ofRow: 1).height, view.table.rect(ofRow: 0).height)
        XCTAssertTrue(try XCTUnwrap(view.model.packet?.overview?.rows[0]).attention)
        XCTAssertTrue(try XCTUnwrap(view.model.packet?.overview?.rows[1]).beginsGroup)
    }

    // [sessions.search]
    func testClearingAFilterReturnsToTheSameRowAndOffsetAfterAnInsertion() throws {
        _ = NSApplication.shared
        let view = DesktopView(defaults: try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString)))
        view.frame = NSRect(x: 0, y: 0, width: 1000, height: 480)
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        view.model.onConnect = nil
        func show(_ frame: Int, _ ids: Range<Int>, query: String = "", filter: Int = 0) throws {
            var packet = try XCTUnwrap(JSONSerialization.jsonObject(with: packet("", frame: frame)) as? [String: Any])
            var page = try XCTUnwrap(packet["overview"] as? [String: Any])
            page["query"] = query
            page["rows"] = ids.map { i in
                ["id": "item\(i)", "title": "Session \(i)", "status": "Idle",
                 "client": "Example", "folder": "Project", "summary": ""]
            }
            page["total"] = ids.count
            page["filter"] = filter
            page["filters"] = [["index": 0, "count": ids.count, "label": "All"],
                               ["index": 3, "count": ids.count, "label": "Idle"]]
            packet["overview"] = page
            view.model.receive(try JSONSerialization.data(withJSONObject: packet))
            view.layoutSubtreeIfNeeded()
        }
        try show(1, 1..<100)
        let clip = try XCTUnwrap(view.table.enclosingScrollView?.contentView)
        clip.scroll(to: NSPoint(x: 0, y: view.table.rect(ofRow: 20).minY + 7))
        XCTAssertEqual(view.table.rows(in: view.table.visibleRect).location, 20)
        try show(2, 60..<62, query: "session 6")
        XCTAssertEqual(view.table.rows(in: view.table.visibleRect).location, 0)
        XCTAssertTrue(view.table.visibleRect.contains(view.table.rect(ofRow: 0)))
        try show(3, 60..<62, query: "session 6", filter: 3)
        try show(4, 60..<70, filter: 3)
        XCTAssertEqual(view.table.rows(in: view.table.visibleRect).location, 0)
        try show(5, 0..<100)
        XCTAssertEqual(view.table.visibleRect.minY, view.table.rect(ofRow: 21).minY + 7, accuracy: 1)
    }

    // [screen.select]
    func testFocusingThePromptStillRemembersAnExplicitSwitchFromOverviewToTerminal() throws {
        _ = NSApplication.shared
        let suite = UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let view = DesktopView(defaults: defaults)
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1164, height: 726),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.contentView = view
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        view.model.onConnect = nil
        var routes = [String]()
        var sent = 0
        view.model.send = { data in
            if let message = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let intent = message["intent"] as? [String: Any] {
                sent = max(sent, message["id"] as? Int ?? 0)
                if let route = intent["route"] as? String { routes.append(route) }
            }
        }
        view.model.receive(try packet("Continue here"))
        view.layoutSubtreeIfNeeded()
        XCTAssertTrue(window.makeFirstResponder(view.editor))
        XCTAssertFalse(defaults.bool(forKey: "VaporShowTerminal"))
        view.showTerminal(nil)
        // The initial size and visibility can be ahead of the handoff.
        for _ in 0..<3 where routes.isEmpty && sent > 0 {
            view.model.receive(try packet("Continue here", ack: sent))
        }
        XCTAssertEqual(routes, ["prompt"])
        XCTAssertTrue(defaults.bool(forKey: "VaporShowTerminal"))
        XCTAssertFalse(window.isVisible)
    }

    // [screen.widths]
    func testSidebarResizesWithinBoundsAndFindBringsItBack() throws {
        _ = NSApplication.shared
        let defaults = try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString))
        let view = DesktopView(defaults: defaults)
        view.frame = NSRect(x: 0, y: 0, width: 1164, height: 726)
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        view.model.onConnect = nil
        view.model.receive(try packet("hello"))
        view.layoutSubtreeIfNeeded()
        let start = view.search.frame.width
        view.resizeSidebar(to: 480)
        XCTAssertGreaterThan(view.search.frame.width, start)
        view.resizeSidebar(to: 2000)
        XCTAssertGreaterThanOrEqual(view.reader.enclosingScrollView?.frame.width ?? 0, 440)
        view.resizeSidebar(to: 3)
        XCTAssertGreaterThan(view.search.frame.width, 140)
        view.resizeSidebar(to: nil)
        XCTAssertEqual(view.search.frame.width, start)
        view.editor.setSelectedRange(NSRange(location: 1, length: 2))
        view.toggleSessions(nil)
        XCTAssertTrue(view.search.isHidden)
        XCTAssertFalse(view.reader.isHiddenOrHasHiddenAncestor)
        view.findSessions(nil)
        XCTAssertFalse(view.search.isHidden)
        XCTAssertEqual(view.editor.selectedRange(), NSRange(location: 1, length: 2))
        XCTAssertFalse(view.model.unsaved)
    }

    // [screen.select] [screen.widths]
    func testStyledAnswersStaySelectableAndLiteralAcrossFrames() throws {
        _ = NSApplication.shared
        let view = DesktopView(defaults: try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString)))
        view.frame = NSRect(x: 0, y: 0, width: 1100, height: 700)
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        view.model.onConnect = nil
        let text = "🍎\r\n# Read\r\n\r\n**Run** `café`\n[Open](action:1)"
        let command = "# Plain\n+ new\n- old\nFailed  check"
        func display(_ frame: Int, _ runs: [[Int]]) throws {
            var data = try XCTUnwrap(JSONSerialization.jsonObject(with: packet("Draft", frame: frame)) as? [String: Any])
            var overview = try XCTUnwrap(data["overview"] as? [String: Any])
            overview["reader"] = [
                ["role": 1, "gap": 14, "text": text, "runs": runs],
                ["role": 4, "gap": 14, "text": command, "runs": [[8,13,6],[14,19,7],[20,33,8]]]
            ]
            data["overview"] = overview
            view.model.receive(try JSONSerialization.data(withJSONObject: data))
        }
        try display(1, [[6,12,1], [16,23,5], [24,31,4]])
        let reader = view.reader
        let source = reader.string as NSString
        XCTAssertEqual(reader.string, text + "\n" + command + "\n")
        func attribute(_ key: NSAttributedString.Key, _ value: String) -> Any? {
            let range = source.range(of: value)
            guard range.location != NSNotFound else { return nil }
            return reader.attributedString().attribute(key, at: range.location, effectiveRange: nil)
        }
        func font(_ value: String) throws -> NSFont { try XCTUnwrap(attribute(.font, value) as? NSFont) }
        XCTAssertGreaterThan(try font("# Read").pointSize, try font("Open").pointSize)
        XCTAssertTrue(try font("café").isFixedPitch)
        XCTAssertFalse(try font("Open").isFixedPitch)
        XCTAssertNil(attribute(.link, "Open"))
        for part in ["+ new", "- old", "Failed"] { XCTAssertNotNil(attribute(.backgroundColor, part)) }
        XCTAssertNil(attribute(.backgroundColor, "# Plain"))
        XCTAssertEqual((attribute(.paragraphStyle, "# Plain") as? NSParagraphStyle)?.paragraphSpacing, 0)
        XCTAssertEqual((attribute(.paragraphStyle, "Failed") as? NSParagraphStyle)?.paragraphSpacing, 14)
        let selection = source.range(of: "café")
        reader.setSelectedRange(selection)
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        reader.copyDestination = board
        XCTAssertTrue(reader.copyBlock(try XCTUnwrap(reader.block(containing: selection))))
        XCTAssertEqual(board.string(forType: .string), text)
        for (i, bad) in [[[1,2,1]], [[6,12,1],[8,11,1]], [[6,12,8]], [[6,99,1]], [[0,1]]].enumerated() {
            try display(i + 2, bad)
            XCTAssertEqual(view.model.packet?.frame, UInt64(i + 2))
            XCTAssertEqual(reader.selectedRange(), selection)
            XCTAssertEqual(try font("# Read").pointSize, try font("Open").pointSize)
            XCTAssertEqual(reader.string, text + "\n" + command + "\n")
        }
    }

    // [queue.changed] [screen.select] [missions.list]
    func testInlineNavigationUsesOnlyTheDisplayedFrameAndKeepsTheTextBlockSeparate() throws {
        _ = NSApplication.shared
        let view = DesktopView(defaults: try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString)))
        view.frame = NSRect(x: 0, y: 0, width: 1100, height: 700)
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        view.model.onConnect = nil
        var intents = [[String: Any]]()
        view.model.send = { data in
            if let message = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let intent = message["intent"] as? [String: Any] { intents.append(intent) }
        }
        func display(_ frame: Int, paragraph: Int = 0) throws {
            var data = try XCTUnwrap(JSONSerialization.jsonObject(with: packet("Draft", frame: frame)) as? [String: Any])
            var overview = try XCTUnwrap(data["overview"] as? [String: Any])
            overview["controls"] = ["page": 4, "action": 0, "terminal": "missions",
                                    "choices": [["page": 4, "label": "Missions"]]]
            overview["reader"] = [["role": 2, "gap": 6, "text": "Check uploads 🧪"],
                                  ["role": 1, "gap": 6, "text": "Details in a report"]]
            overview["links"] = [["paragraph": paragraph, "label": "Details"]]
            data["overview"] = overview
            view.model.receive(try JSONSerialization.data(withJSONObject: data))
        }
        try display(1)
        let reader = view.reader
        let source = reader.string as NSString
        let link = source.range(of: "Details")
        let old = try XCTUnwrap(reader.attributedString().attribute(.link, at: link.location, effectiveRange: nil))
        XCTAssertNil(reader.attributedString().attribute(.link, at: source.range(of: "Details in").location, effectiveRange: nil))
        XCTAssertNil(reader.block(containing: link))
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        reader.copyDestination = board
        XCTAssertTrue(reader.copyBlock(try XCTUnwrap(reader.block(containing: source.range(of: "uploads")))))
        XCTAssertEqual(board.string(forType: .string), "Check uploads 🧪")
        try display(2)
        try display(3, paragraph: 9)
        XCTAssertEqual(view.model.packet?.frame, 2)
        intents.removeAll()
        reader.clicked(onLink: old, at: link.location)
        reader.clicked(onLink: "Details", at: 0)
        XCTAssertTrue(intents.isEmpty)
        let current = try XCTUnwrap(reader.attributedString().attribute(.link, at: link.location, effectiveRange: nil))
        reader.clicked(onLink: current, at: link.location)
        XCTAssertEqual(intents.compactMap { $0["op"] as? String }, ["follow"])
        XCTAssertEqual(intents.first?["index"] as? Int, 0)
        XCTAssertEqual(intents.first?["frame"] as? Int, 2)
        XCTAssertEqual(view.editor.string, "Draft")
    }

    // [sessions.open] [screen.select]
    func testReturningAfterResizeKeepsTheVisibleLineButNeverRestoresAnOldSelection() throws {
        _ = NSApplication.shared
        let view = DesktopView(defaults: try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString)))
        view.frame = NSRect(x: 0, y: 0, width: 1150, height: 650)
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        view.model.onConnect = nil
        let window = NSWindow(contentRect: view.bounds, styleMask: .borderless, backing: .buffered, defer: false)
        window.contentView = view
        let document = (1...230).map { "Section \($0) · 👩🏽‍💻 café" }.joined(separator: "\n")
        let reader = view.reader
        func display(_ frame: Int, _ visit: Int, epoch: String = "host", large: Bool = false) throws {
            var message = try XCTUnwrap(JSONSerialization.jsonObject(with: packet("Draft", frame: frame, epoch: epoch)) as? [String: Any])
            var page = try XCTUnwrap(message["overview"] as? [String: Any])
            page["visits"] = ["current": visit, "back": visit == 2 ? 1 : 2]
            page["reader"] = [["role": 1, "gap": 6, "text": visit == 1 ? document : "Another page"]]
            if large { page["style"] = [27, 19, 18, 15, 16, 5, 315, 36] }
            message["overview"] = page
            view.model.receive(try JSONSerialization.data(withJSONObject: message))
            view.layoutSubtreeIfNeeded()
            XCTAssertEqual(view.model.packet?.overview?.visits?.current, UInt64(visit))
        }
        try display(1, 1)
        let scroll = try XCTUnwrap(reader.enclosingScrollView)
        let range = (document as NSString).range(of: "Section 86")
        reader.setSelectedRange(range)
        reader.restore(.init(character: range.location, inset: 2))
        let saved = try XCTUnwrap(reader.readingPosition())
        XCTAssertGreaterThan(saved.character, 0)
        let y = scroll.contentView.bounds.minY
        try display(2, 2)
        XCTAssertEqual(scroll.contentView.bounds.minY, 0)
        XCTAssertEqual(reader.selectedRange().length, 0)
        window.setContentSize(NSSize(width: 980, height: 500))
        view.layoutSubtreeIfNeeded()
        try display(3, 1, large: true)
        let restored = try XCTUnwrap(reader.readingPosition())
        XCTAssertEqual(restored.character, saved.character)
        XCTAssertGreaterThan(scroll.contentView.bounds.minY, y)
        XCTAssertEqual(reader.selectedRange().length, 0)
        XCTAssertEqual(view.editor.string, "Draft")
        try display(4, 2)
        try display(1, 1, epoch: "new")
        XCTAssertEqual(scroll.contentView.bounds.minY, 0)
    }

    // [screen.select]
    func testCopyingAnEntireReaderBlockKeepsItsSpacingAndRejectsAnOldMenu() throws {
        _ = NSApplication.shared
        let reader = DesktopReader()
        reader.isEditable = false
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        reader.copyDestination = board
        board.setString("unchanged", forType: .string)
        let path = "/src/👩🏽‍💻"
        let command = "  printf '%s'\n\tcafé  "
        let body = NSAttributedString(string: path + "\n" + command + "\n")
        let start = path.utf16.count + 1
        let ranges = [NSRange(location: 0, length: start - 1), NSRange(location: start, length: command.utf16.count)]
        reader.display(body, blocks: ranges)
        let selection = NSRange(location: start + 3, length: 5)
        reader.setSelectedRange(selection)
        XCTAssertNil(reader.block(containing: NSRange(location: 0, length: start + 2)))
        XCTAssertNil(reader.block(containing: NSRange(location: NSNotFound, length: 0)))
        let chosen = try XCTUnwrap(reader.block(containing: selection))
        XCTAssertEqual(board.string(forType: .string), "unchanged")
        XCTAssertTrue(reader.copyBlock(chosen))
        XCTAssertEqual(board.string(forType: .string), command)
        XCTAssertEqual(reader.selectedRange(), selection)
        let folder = try XCTUnwrap(reader.block(containing: NSRange(location: 0, length: 0)))
        XCTAssertTrue(reader.copyBlock(folder))
        XCTAssertEqual(board.string(forType: .string), path)
        let changes = board.changeCount
        reader.display(NSAttributedString(string: "Another session\n"), blocks: [NSRange(location: 0, length: 15)])
        XCTAssertFalse(reader.copyBlock(chosen))
        XCTAssertEqual(board.changeCount, changes)
        reader.isHidden = true
        let hidden = try XCTUnwrap(reader.block(containing: NSRange(location: 0, length: 0)))
        XCTAssertFalse(reader.copyBlock(hidden))
        XCTAssertEqual(board.string(forType: .string), path)
    }

    // [screen.select] [screen.guard]
    func testReaderSearchWrapsAcrossUnicodeAndNeverChangesTheSessionQuery() throws {
        _ = NSApplication.shared
        let view = DesktopView(defaults: try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString)))
        view.frame = NSRect(x: 0, y: 0, width: 480, height: 320)
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        view.model.onConnect = nil
        var calls = [String]()
        view.model.send = { data in
            if let msg = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let intent = msg["intent"] as? [String: Any], let op = intent["op"] as? String { calls.append(op) }
        }
        func show(_ frame: Int, _ page: Int, _ content: String, epoch: String = "host") throws {
            let data = try packet("keep me", frame: frame, epoch: epoch)
            var packet = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
            var body = try XCTUnwrap(packet["overview"] as? [String: Any])
            var controls = try XCTUnwrap(body["controls"] as? [String: Any])
            controls["page"] = page
            body["controls"] = controls
            body["style"] = [21, 15, 14, 12, 13, 4, 0, 30]
            body["reader"] = [["role": 1, "gap": 4, "text": content]]
            packet["overview"] = body
            view.model.receive(try JSONSerialization.data(withJSONObject: packet))
            view.layoutSubtreeIfNeeded()
        }
        let body = "👩🏽‍💻 café\n茶 CAFÉ"
        try show(1, 0, body)
        view.findInReader(nil)
        let bar = view.findBar
        XCTAssertFalse(bar.isHiddenOrHasHiddenAncestor)
        func query(_ text: String) {
            bar.field.stringValue = text
            bar.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: bar.field))
        }
        let first = (body as NSString).range(of: "café")
        let second = (body as NSString).range(of: "CAFÉ")
        query("💻")
        XCTAssertEqual(view.reader.selectedRange(), (body as NSString).range(of: "👩🏽‍💻"))
        query("cafe\u{301}")
        XCTAssertEqual(view.reader.selectedRange(), first)
        view.findNext(nil)
        XCTAssertEqual(view.reader.selectedRange(), second)
        view.findNext(nil)
        XCTAssertEqual(view.reader.selectedRange(), first)
        XCTAssertEqual(bar.result.stringValue, "Wrapped")
        view.findPrevious(nil)
        XCTAssertEqual(view.reader.selectedRange(), second)
        query("missing")
        XCTAssertEqual(bar.result.stringValue, "No match")
        query("茶")
        XCTAssertEqual(view.reader.selectedRange(), (body as NSString).range(of: "茶"))
        try show(2, 0, "new content")
        XCTAssertEqual(bar.result.stringValue, "")
        view.findNext(nil)
        XCTAssertEqual(bar.result.stringValue, "No match")
        try show(3, 3, "unrelated")
        XCTAssertTrue(bar.isHidden)
        XCTAssertEqual(bar.field.stringValue, "")

        // [screen.restart] A different Home can begin on the very same page.
        try show(4, 0, body)
        view.findInReader(nil)
        query("茶")
        XCTAssertFalse(bar.isHidden)
        try show(1, 0, body, epoch: "new")
        XCTAssertTrue(bar.isHidden)
        XCTAssertEqual(bar.field.stringValue, "")
        XCTAssertEqual(bar.result.stringValue, "")
        XCTAssertEqual(view.reader.selectedRange().length, 0)
        view.findInReader(nil)
        query("private")
        XCTAssertEqual(bar.result.stringValue, "No match")
        view.disconnect()
        XCTAssertTrue(bar.isHidden)
        XCTAssertEqual(bar.field.stringValue, "")
        try show(1, 0, body, epoch: "restored")
        XCTAssertTrue(bar.isHidden)
        XCTAssertEqual(view.editor.string, "keep me")
        XCTAssertEqual(view.search.stringValue, "")
        XCTAssertFalse(calls.contains(where: { ["search", "edit", "choose", "confirm"].contains($0) }))
    }

    // [screen.select]
    func testSelectableReaderAndNativeEditingIgnoreUnrelatedUpdates() throws {
        _ = NSApplication.shared
        let defaults = try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString))
        let view = DesktopView(defaults: defaults)
        view.frame = NSRect(x: 0, y: 0, width: 1164, height: 726)
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        view.model.onConnect = nil
        view.model.receive(try packet("Résumé 👩🏽‍💻"))
        view.layoutSubtreeIfNeeded()
        XCTAssertTrue(view.reader.isSelectable)
        XCTAssertFalse(view.reader.isEditable)
        XCTAssertFalse(view.editor.isRichText)
        XCTAssertEqual(view.editor.font?.pointSize, 15)
        XCTAssertFalse(view.editor.font?.isFixedPitch ?? true)
        view.editor.setSelectedRange(NSRange(location: 0, length: 6))
        view.model.receive(try packet("Résumé 👩🏽‍💻", frame: 2))
        XCTAssertEqual(view.editor.selectedRange(), NSRange(location: 0, length: 6))
        view.editor.insertText("hello\nworld", replacementRange: view.editor.selectedRange())
        XCTAssertEqual(view.editor.string, "hello\nworld 👩🏽‍💻")
        XCTAssertTrue(view.model.unsaved)
    }
}
