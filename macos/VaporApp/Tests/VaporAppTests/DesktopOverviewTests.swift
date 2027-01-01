// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit
import XCTest
@testable import VaporAppCore

@MainActor
final class DesktopOverviewTests: XCTestCase {
    private func packet(_ text: String, ack: Int = 0, revision: Int = 1, frame: Int = 1,
                        epoch: String = "host", error: String? = nil) throws -> Data {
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
        if let error { response["error"] = error }
        return try JSONSerialization.data(withJSONObject: response)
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
        let reversed = DesktopPacket.Draft(text: "a👩🏽‍💻b", model: "", folder: "", anchor: 16, caret: 1, editable: true)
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
