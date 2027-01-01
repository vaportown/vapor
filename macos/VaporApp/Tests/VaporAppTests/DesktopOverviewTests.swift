// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit
import XCTest
@testable import VaporAppCore

@MainActor
final class DesktopOverviewTests: XCTestCase {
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
                        reply: String? = nil) throws -> Data {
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
    func testClearingAFilterReturnsToTheSameRowAndOffsetAfterAnInsertion() throws {
        _ = NSApplication.shared
        let view = DesktopView(defaults: try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString)))
        view.frame = NSRect(x: 0, y: 0, width: 1000, height: 480)
        view.onPresentation = { [weak view] visible in view?.isHidden = !visible }
        view.model.onConnect = nil
        func show(_ frame: Int, _ ids: Range<Int>, query: String = "") throws {
            var packet = try XCTUnwrap(JSONSerialization.jsonObject(with: packet("", frame: frame)) as? [String: Any])
            var page = try XCTUnwrap(packet["overview"] as? [String: Any])
            page["query"] = query
            page["rows"] = ids.map { i in
                ["id": "item\(i)", "title": "Session \(i)", "status": "Idle",
                 "client": "Example", "folder": "Project", "summary": ""]
            }
            page["total"] = ids.count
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
        try show(3, 0..<100)
        XCTAssertEqual(view.table.visibleRect.minY, view.table.rect(ofRow: 21).minY + 7, accuracy: 1)
    }

    // [screen.select]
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
