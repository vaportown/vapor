// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

import Foundation

/// UTF-8 offsets throughout. Only the native text system uses UTF-16.
struct DesktopPacket: Decodable {
    let v: Int
    let epoch: String
    let frame, revision, ack: UInt64
    let error: String?
    let overview: Overview?

    struct ReaderLink: Decodable {
        let paragraph: Int
        let label: String
        let choice: Int?
    }

    struct Delivery: Decodable {
        let title, detail: String
        let waiting, problem: Bool
        let session: String?
        var description: String { title + ". " + detail }
    }

    struct Reference: Decodable, Equatable {
        let source: UInt64
        let session, title, status: String
    }

    struct Visits: Decodable {
        let current: UInt64
        let back, forward: UInt64?

        func target(forward: Bool) -> UInt64? {
            let key = forward ? self.forward : back
            guard current > 0, let key, key > 0, key != current else { return nil }
            return key
        }
    }

    struct Overview: Decodable {
        let visits: Visits?
        let reference: Reference?
        let pinnable: Bool?
        let style: [Int]
        let composer: [Int]?

        var validComposer: Bool {
            guard let composer else { return true }
            return composer.count == 2 && composer[0] > 0 && composer[1] >= composer[0] &&
                composer[1] <= 512
        }
        let connected: Bool
        let draft: Draft
        let query: String
        let filter: Int?
        let filters: [Section]?
        let waiting: Bool?
        let rows: [Row]
        let selected: String?
        let total: Int
        let reader: [Paragraph]
        let launch, question, permission: Bool?
        let controls: Controls?
        let destinations: [Destination]?
        let review: Review?
        let delivery: Delivery?
        let conversation: Conversation?
        let balances: [Balance]?
        let layout: Layout?
        let requests: [RequestChoice]?
        let reveal: Int?
        let workers: [WorkerChoice]?
        let worker: Worker?
        let mission: String?
        let links: [ReaderLink]?
        let actions: [ReaderLink]?

        var pageActions: [ReaderLink] {
            actions ?? links ?? []
        }

        var readerActions: [ReaderLink] {
            if let review { return review.choices ?? [] }
            return pageActions
        }

        var validLinks: Bool {
            if let index = review?.address {
                guard reader.indices.contains(index), reader[index].role == 4,
                      !reader[index].text.isEmpty else { return false }
            }
            if self.actions != nil {
                guard links?.isEmpty != false, let page = controls?.page, [3, 5, 6].contains(page) else { return false }
            }
            if review != nil && !pageActions.isEmpty { return false }
            let actions = readerActions
            guard !actions.isEmpty else { return true }
            guard connected, draft.reply == nil, Set(actions.map(\.paragraph)).count == actions.count,
                  actions.allSatisfy({ reader.indices.contains($0.paragraph) &&
                      !reader[$0.paragraph].text.isEmpty && !$0.label.isEmpty }) else { return false }
            if let review {
                return !review.editing && Set(actions.compactMap(\.choice)).count == actions.count &&
                    actions.allSatisfy { action in
                        guard let choice = action.choice else { return false }
                        return review.options.indices.contains(choice) && choice != review.picked
                    }
            }
            return (self.actions != nil || controls.map { [0, 1, 2, 4].contains($0.page) } == true) &&
                actions.allSatisfy { $0.choice == nil }
        }

        var reading: String? {
            guard review == nil else { return nil }
            return showingSession ? selected : worker?.session
        }

        var currentRequest: Int? { requests?.firstIndex(where: \.selected) }

        var validRequests: Bool {
            if let reveal, reveal != currentRequest || review != nil { return false }
            guard let requests, !requests.isEmpty else { return true }
            return controls?.page == 3 && requests.filter(\.selected).count == 1 &&
                requests.allSatisfy { !$0.label.isEmpty }
        }

        var validWorkers: Bool {
            if worker == nil && workers?.isEmpty != false { return true }
            guard controls?.page == 4, let workers, !workers.isEmpty, workers.allSatisfy({ !$0.label.isEmpty }) else { return false }
            guard let worker else { return true }
            return !worker.session.isEmpty && !worker.mission.isEmpty
        }

        var validSections: Bool {
            guard let filters, let filter else { return self.filters == nil && self.filter == nil }
            guard filters.count <= 7, filters.first?.index == 0,
                  let selected = filters.first(where: { $0.index == filter }),
                  selected.count == rows.count,
                  Set(filters.map(\.index)).count == filters.count,
                  filters.allSatisfy({ (0...6).contains($0.index) && !$0.label.isEmpty &&
                      (0...Int(UInt32.max)).contains($0.count) }) else { return false }
            return filters.dropFirst().reduce(0) { $0 + $1.count } == filters.first?.count
        }

        var showingSession: Bool {
            selected != nil && (controls.map { $0.page == 1 || $0.page == 2 } ?? true)
        }
    }

    struct Panes: Decodable {
        let list, reader, back, reply, workers, density, balances, editor: Bool
        private let picker: Bool?
        var showsPicker: Bool { picker ?? workers }
    }

    struct Layout: Decodable {
        let sessions, reading, collapsed: Panes

        func panes(collapsed: Bool, reading: Bool) -> Panes {
            if collapsed { return self.collapsed }
            return reading ? self.reading : sessions
        }
    }

    struct Worker: Decodable {
        let mission, session: String
    }

    struct RequestChoice: Decodable {
        let label: String
        let selected: Bool
    }

    struct WorkerChoice: Decodable {
        let label: String
    }

    struct Section: Decodable {
        let index, count: Int
        let label: String
    }

    struct Balance: Decodable, Equatable {
        let client, label: String
        let left: Int?

        var valid: Bool { !client.isEmpty && !label.isEmpty && (left.map { (0...100).contains($0) } ?? true) }
    }

    struct Conversation: Decodable {
        struct Pending: Decodable {
            enum Change: String, Decodable { case withdraw, new }
            let check: Bool
            let change: Change?
        }
        let pending: Pending?
        let enter, back, send, queue, steer: Bool
        let status: String
    }

    struct Page: Decodable, Equatable {
        let page: Int
        let label: String
    }

    struct Controls: Decodable {
        let page, action: Int
        let choices: [Page]
        let toolbar: [Page]?
        let terminal: String

        private var validToolbar: Bool {
            guard let toolbar else { return true }
            return toolbar.count <= 4 && Set(toolbar.map(\.page)).count == toolbar.count
                && toolbar.allSatisfy { link in
                    !link.label.isEmpty && choices.contains { $0.page == link.page }
                }
        }

        var valid: Bool {
            validToolbar && (0...7).contains(page) && (0...4).contains(action)
                && ["resume", "session", "requests", "missions", "usage", "setup", "keys"].contains(terminal)
                && choices.allSatisfy { (0...7).contains($0.page) && !$0.label.isEmpty }
        }
    }

    struct Destination: Decodable, Equatable {
        let group, label: String
        let selected: Bool
    }

    struct Review: Decodable {
        let key, confirm: String
        let address: Int?
        let subject: String?
        let ready, complete: Bool
        let through: Int
        let options: [String]
        let choices: [ReaderLink]?
        let picked: Int?
        let multiple, writing, written, permission, defaults, saving, resolution: Bool?
        let selected: [Int]?

        var editing: Bool { writing == true }
        var checked: [Int] { selected ?? picked.map { [$0] } ?? [] }
        var question: Bool { defaults != true && (editing || written == true || !options.isEmpty) }
        var instruction: String {
            if let subject { return subject }
            if resolution == true { return "Review pending reply" }
            if saving == true { return "Saving defaults…" }
            return defaults == true ? "Review before saving" : "Review before sending"
        }
        private var validDefaults: Bool {
            guard defaults == true else { return saving != true }
            guard permission != true, !editing, written != true, multiple != true,
                  picked == nil, checked.isEmpty, (choices ?? []).count == options.count else { return false }
            if saving == true { return !ready && options.isEmpty && confirm == "Saving…" }
            return confirm == "Save defaults"
        }
        var valid: Bool {
            if address != nil {
                guard resolution != true, defaults != true, permission != true, !question,
                      !editing, checked.isEmpty, choices?.isEmpty != false,
                      !ready || confirm == "Open in browser" else { return false }
            }
            if resolution == true {
                guard defaults != true, permission != true, !question, !editing, picked == nil,
                      checked.isEmpty, choices?.isEmpty != false,
                      confirm == "Withdraw reply" || confirm == "Start empty" else { return false }
            }
            guard validDefaults, !key.isEmpty, !confirm.isEmpty, options.count <= 17,
                  permission != true || ((2...4).contains(options.count) && multiple != true &&
                                         !editing && written != true && confirm == "Send decision"),
                  options.allSatisfy({ !$0.isEmpty }),
                  multiple != true || !options.isEmpty,
                  Set(checked).count == checked.count, checked.allSatisfy(options.indices.contains),
                  multiple == true ? picked == nil : checked == (picked.map { [$0] } ?? []),
                  !editing || (!ready && written != true && !complete && through == 0),
                  (multiple == true || !editing && written != true) || checked.isEmpty,
                  (0...Int(UInt32.max)).contains(through), !complete || through > 0 else { return false }
            return !ready || (complete && (!question || !checked.isEmpty || written == true))
        }
    }

    struct Draft: Decodable {
        let text, model, folder: String
        let anchor, caret: Int
        let editable: Bool
        let reply: String?
        var answer: String? = nil

        var selection: NSRange? {
            let bytes = text.utf8
            let start = min(anchor, caret)
            let end = max(anchor, caret)
            guard start >= 0, end <= bytes.count,
                  let a = String.Index(bytes.index(bytes.startIndex, offsetBy: start), within: text),
                  let b = String.Index(bytes.index(bytes.startIndex, offsetBy: end), within: text) else { return nil }
            return NSRange(a..<b, in: text)
        }
    }

    struct Row: Decodable, Equatable {
        let id, title, status, client, folder, summary: String
        let cues: UInt8?
        let context: String?
        let marks: [[Int]]?
        let excerpt: Excerpt?

        var beginsGroup: Bool { (cues ?? 0) & 1 != 0 }
        var attention: Bool { cues.map { $0 & 2 != 0 } ?? (status == "Needs you") }
        var extraContext: Bool { excerpt != nil && context != nil }

        func inline(compact: Bool) -> Bool {
            compact && excerpt == nil && context == nil && (cues ?? 0) & 4 == 0
        }
    }

    struct Excerpt: Decodable, Equatable {
        let text: String
        let ranges: [[Int]]

        /// A malformed range should never split a character or crash the list.
        var highlights: [NSRange] {
            let bytes = text.utf8
            return ranges.compactMap { pair in
                guard pair.count == 2, pair[0] >= 0, pair[0] < pair[1], pair[1] <= bytes.count,
                      let a = String.Index(bytes.index(bytes.startIndex, offsetBy: pair[0]), within: text),
                      let b = String.Index(bytes.index(bytes.startIndex, offsetBy: pair[1]), within: text)
                else { return nil }
                return NSRange(a..<b, in: text)
            }
        }
    }

    struct Paragraph: Decodable, Equatable {
        let text: String
        let role, gap: Int
        let runs: [[Int]]?

        /// Walk forward from the preceding boundary. A malformed plan
        /// displays as plain text. Never split a composed character.
        var typography: [(NSRange, Int)] {
            guard let runs, !runs.isEmpty, runs.count <= 256, role == 1 || role == 4 else { return [] }
            var result: [(NSRange, Int)] = []
            let bytes = text.utf8, size = bytes.count
            var offset = 0, units = 0, start = text.startIndex
            for run in runs {
                guard run.count == 3, run[0] >= offset, run[1] > run[0], run[1] <= size,
                      (role == 1 ? 1...5 : 6...8).contains(run[2]),
                      let a = String.Index(bytes.index(start, offsetBy: run[0] - offset), within: text),
                      let b = String.Index(bytes.index(a, offsetBy: run[1] - run[0]), within: text)
                else { return [] }
                units += text[start..<a].utf16.count
                let length = text[a..<b].utf16.count
                result.append((NSRange(location: units, length: length), run[2]))
                units += length
                start = b
                offset = run[1]
            }
            return result
        }
    }
}

struct DesktopSplice: Equatable {
    let anchor, caret: Int
    let insert: String

    /// A composition may combine with an earlier letter. Compare the complete
    /// grapheme, including the original bytes of canonically equivalent strings.
    init(before: String, after: String) {
        var a = before.startIndex
        var b = after.startIndex
        var z = before.endIndex
        var y = after.endIndex
        while a < z, b < y {
            let next = before.index(after: a)
            let other = after.index(after: b)
            guard before[a..<next].utf8.elementsEqual(after[b..<other].utf8) else { break }
            a = next
            b = other
        }
        while a < z, b < y {
            let previous = before.index(before: z)
            let other = after.index(before: y)
            guard before[previous..<z].utf8.elementsEqual(after[other..<y].utf8) else { break }
            z = previous
            y = other
        }
        anchor = before[..<a].utf8.count
        caret = before[..<z].utf8.count
        insert = String(after[b..<y])
    }
}

/// Serialize mutations against the last acknowledged document. Typing while
/// a frame is in flight stays local until the preceding edit has committed.
@MainActor
final class DesktopModel {
    typealias Intent = [String: Any]
    private enum Action {
        case intent(Intent)
        case replace(before: String, after: String, typing: Bool)
        case history(redo: Bool)
        case terminal(route: String, targetFrame: UInt64?, text: String, anchor: Int, caret: Int)

        var operation: String? {
            if case let .intent(intent) = self { return intent["op"] as? String }
            return nil
        }

        var changesEditor: Bool {
            if case .terminal = self { return true }
            // A reader link can start a review and replace the editor.
            return ["compose", "review", "follow", "choose", "preview", "cancel"].contains(operation ?? "")
        }

        var edits: Bool {
            switch self {
            case .replace, .history: return true
            default: return false
            }
        }
    }

    var send: ((Data) -> Void)?
    var render: (() -> Void)?
    var onConnect: (() -> Void)?
    var onNotice: (() -> Void)?
    private(set) var packet: DesktopPacket?
    private(set) var refused = false
    private var next: UInt64 = 0
    private var waiting: Action?
    private var queue: [Action] = []
    private var lastText = ""

    var switching: Bool {
        waiting?.changesEditor == true || queue.contains(where: \.changesEditor)
    }

    var resizing: Bool {
        waiting?.operation == "resize" || queue.contains { $0.operation == "resize" }
    }

    var pendingSearch: Bool {
        func changesResults(_ action: Action) -> Bool {
            action.operation == "search" || action.operation == "filter"
        }
        return waiting.map(changesResults) == true || queue.contains(where: changesResults)
    }

    var canRefreshEditor: Bool {
        !refused && waiting?.edits != true && !queue.contains(where: \.edits)
    }

    var unsaved: Bool { !canRefreshEditor }

    func detach(recover: Bool = false) {
        packet = nil
        next = 0
        refused = recover
        waiting = nil
        queue.removeAll()
        lastText = ""
    }

    func receive(_ data: Data, composing: Bool = false) {
        guard let update = try? JSONDecoder().decode(DesktopPacket.self, from: data),
              update.v == 1, !update.epoch.isEmpty,
              update.overview.map({ view in
                  view.draft.answer == (view.review?.editing == true ? view.review?.key : nil) &&
                  (view.draft.answer == nil || view.draft.reply == nil) &&
                  view.validComposer && view.validRequests && view.validWorkers && view.validSections && view.validLinks &&
                  (view.balances?.count ?? 0) <= 3 && view.balances?.allSatisfy(\.valid) != false &&
                  view.controls?.valid != false && view.review?.valid != false && view.style.count == 8 && view.draft.selection != nil && view.total >= view.rows.count &&
                      view.reader.allSatisfy { (0...4).contains($0.role) && (0...32).contains($0.gap) }
              }) ?? true else { return }
        let fresh = packet?.epoch != update.epoch
        if fresh {
            let recover = unsaved || composing
            detach()
            refused = recover
        } else if update.frame < (packet?.frame ?? 0) || update.ack < (packet?.ack ?? 0) {
            return
        }
        // A matching string is insufficient when the document changed.
        // Keep any provisional edits available for copying in that case.
        let changed = packet?.overview?.draft.reply != update.overview?.draft.reply
            || packet?.overview?.draft.answer != update.overview?.draft.answer
        if changed && (unsaved || composing) {
            refused = true
            waiting = nil
            queue.removeAll()
        }
        packet = update
        var openedNotice = false
        if let action = waiting, update.ack == next {
            openedNotice = action.operation == "notice" && update.error == nil &&
                update.overview?.controls?.page == 3 && update.overview?.currentRequest != nil
            waiting = nil
            if action.edits, update.error != nil {
                refused = true
                queue.removeAll()
            }
        }
        if update.overview == nil && unsaved {
            refused = true
            queue.removeAll()
            waiting = nil
        }
        if canRefreshEditor, let draft = update.overview?.draft {
            lastText = draft.text
        }
        render?()
        if fresh { onConnect?() }
        if openedNotice { onNotice?() }
        advance()
    }

    func request(_ intent: Intent) {
        if let op = intent["op"] as? String, ["search", "resize"].contains(op),
           case let .intent(previous)? = queue.last, previous["op"] as? String == op {
            queue.removeLast()
        }
        enqueue(.intent(intent))
    }

    func edit(_ text: String, typing: Bool) {
        guard !switching, packet?.overview?.draft.editable == true,
              !text.utf8.elementsEqual(lastText.utf8), !refused else { return }
        let before = lastText
        lastText = text
        if typing, case let .replace(start, _, true)? = queue.last {
            queue.removeLast()
            enqueue(.replace(before: start, after: text, typing: true))
        } else {
            enqueue(.replace(before: before, after: text, typing: typing))
        }
    }

    func history(redo: Bool) {
        guard !switching, !refused, packet?.overview?.draft.editable == true else { return }
        enqueue(.history(redo: redo))
    }

    func terminal(route: String, text: String, selection: NSRange) {
        guard !switching, !refused, let range = Range(selection, in: text) else { return }
        // Draft edits can advance the revision. Never rebind a selected
        // request or session to a replacement during that wait.
        let target = route == "requests" || route == "session" ? packet?.frame : nil
        enqueue(.terminal(route: route, targetFrame: target, text: text,
                          anchor: text[..<range.lowerBound].utf8.count,
                          caret: text[..<range.upperBound].utf8.count))
    }

    @discardableResult
    func pick(frame: UInt64, index: Int) -> Bool {
        guard let packet, packet.frame == frame, let view = packet.overview,
              view.connected, view.draft.editable, view.draft.reply == nil, view.review == nil, canRefreshEditor,
              view.destinations?.indices.contains(index) == true else { return false }
        request(["op": "pick", "frame": frame, "revision": packet.revision, "index": index])
        return true
    }

    func canTravel(forward: Bool) -> Bool {
        guard canChooseSession, !unsaved, waiting == nil, queue.isEmpty,
              let view = packet?.overview, view.connected, view.draft.editable else { return false }
        return view.visits?.target(forward: forward) != nil
    }

    func travel(forward: Bool) -> Bool {
        guard canTravel(forward: forward), let packet else { return false }
        request(["op": "travel", "frame": packet.frame, "forward": forward])
        return true
    }

    var canPin: Bool {
        canChooseSession && !unsaved && waiting == nil && queue.isEmpty &&
            packet?.overview?.pinnable == true && packet?.overview?.reading != nil
    }

    func pin() {
        guard canPin, let packet else { return }
        request(["op": "pin", "frame": packet.frame])
    }

    func unpin(_ source: UInt64) {
        guard packet?.overview?.reference?.source == source else { return }
        request(["op": "unpin", "source": source])
    }

    var canChooseSession: Bool {
        guard let view = packet?.overview else { return false }
        return !refused && !switching && !pendingSearch && view.review == nil && view.draft.reply == nil
    }

    @discardableResult
    func filter(epoch: String, frame: UInt64, section: Int) -> Bool {
        guard canChooseSession, let packet, packet.epoch == epoch, packet.frame == frame,
              packet.overview?.filters?.contains(where: { $0.index == section }) == true else { return false }
        request(["op": "filter", "frame": frame, "section": section])
        return true
    }

    @discardableResult
    func readSession(epoch: String, frame: UInt64, id: String) -> Bool {
        guard canChooseSession, let packet, packet.epoch == epoch, packet.frame == frame,
              let view = packet.overview, view.connected, view.rows.contains(where: { $0.id == id }) else { return false }
        request(["op": "read", "frame": frame, "session": id])
        return true
    }

    @discardableResult
    func follow(epoch: String, frame: UInt64, index: Int) -> Bool {
        guard canChooseSession, let packet, packet.epoch == epoch, packet.frame == frame,
              packet.overview?.pageActions.indices.contains(index) == true else { return false }
        request(["op": "follow", "frame": frame, "index": index])
        return true
    }

    // Allow the window's opening handshake to finish. Any action from
    // the person takes priority over an incoming notification.
    var preparingWindow: Bool {
        func passive(_ action: Action) -> Bool {
            ["visible", "overview", "resize"].contains(action.operation ?? "")
        }
        return !refused && waiting.map(passive) != false && queue.allSatisfy(passive)
    }

    var readyForNotice: Bool { waiting == nil && queue.isEmpty && packet?.overview != nil }

    func showNotice(_ notice: NotificationPayload) {
        guard canChooseSession, readyForNotice, let packet, packet.overview?.connected == true,
              !notice.needID.isEmpty, !notice.seen.isEmpty else { return }
        request(["op": "notice", "frame": packet.frame, "need": notice.needID, "seen": notice.seen])
    }

    @discardableResult
    func selectRequest(epoch: String, frame: UInt64, index: Int) -> Bool {
        guard canChooseSession, let packet, packet.epoch == epoch, packet.frame == frame,
              let view = packet.overview, view.connected, view.controls?.page == 3,
              view.controls?.choices.contains(where: { $0.page == 3 }) == true,
              view.requests?.indices.contains(index) == true else { return false }
        request(["op": "request", "frame": frame, "index": index])
        return true
    }

    @discardableResult
    func inspectWorker(epoch: String, frame: UInt64, index: Int) -> Bool {
        guard canChooseSession, let packet, packet.epoch == epoch, packet.frame == frame,
              let view = packet.overview, view.connected, view.controls?.page == 4,
              view.controls?.choices.contains(where: { $0.page == 4 }) == true,
              view.workers?.indices.contains(index) == true else { return false }
        request(["op": "worker", "frame": frame, "index": index])
        return true
    }

    @discardableResult
    func browse(frame: UInt64, page: Int) -> Bool {
        guard let packet, packet.frame == frame, let view = packet.overview, view.connected,
              view.review == nil, view.draft.reply == nil, !refused, view.controls?.choices.contains(where: { $0.page == page }) == true
        else { return false }
        request(["op": "browse", "frame": frame, "page": page])
        return true
    }

    @discardableResult
    func compose(replying: Bool, text: String, selection: NSRange) -> Bool {
        guard let packet, canRefreshEditor, waiting == nil, queue.isEmpty,
              let view = packet.overview, view.review == nil, let buttons = view.conversation,
              (replying ? buttons.enter : buttons.back), view.draft.text.utf8.elementsEqual(text.utf8),
              let range = Range(selection, in: text) else { return false }
        request(["op": "compose", "frame": packet.frame, "revision": packet.revision,
                 "replying": replying, "anchor": text[..<range.lowerBound].utf8.count,
                 "caret": text[..<range.upperBound].utf8.count])
        return true
    }

    var canCheckReply: Bool {
        guard let view = packet?.overview, view.connected, view.draft.reply != nil, !view.draft.editable,
              view.review == nil, let buttons = view.conversation, buttons.pending?.check == true,
              !buttons.send, !buttons.queue, !buttons.steer else { return false }
        return canRefreshEditor && waiting == nil && queue.isEmpty
    }

    @discardableResult
    func checkReply(text: String, reviewChange: Bool) -> Bool {
        guard canCheckReply, let packet, let view = packet.overview,
              view.draft.text.utf8.elementsEqual(text.utf8) else { return false }
        if reviewChange {
            guard view.conversation?.pending?.change != nil else { return false }
            request(["op": "review", "kind": "resolve", "frame": packet.frame, "revision": packet.revision])
        } else {
            request(["op": "check_reply", "frame": packet.frame])
        }
        return true
    }

    func reviewReply(text: String, steer: Bool) {
        guard let packet, canRefreshEditor, !switching, let view = packet.overview, view.review == nil,
              view.connected, view.draft.reply != nil, view.draft.text.utf8.elementsEqual(text.utf8),
              let buttons = view.conversation, steer ? buttons.steer : (buttons.queue || buttons.send)
        else { return }
        request(["op": "review", "kind": steer ? "steer" : "reply", "frame": packet.frame,
                 "revision": packet.revision])
    }

    func beginReview(prompt: Bool, text: String) {
        guard let packet, canRefreshEditor, !switching, let view = packet.overview, view.review == nil,
              view.connected, view.draft.reply == nil, view.draft.text.utf8.elementsEqual(text.utf8),
              prompt ? view.launch == true : (view.question == true) != (view.permission == true) else { return }
        let kind = prompt ? "prompt" : (view.permission == true ? "permission" : "question")
        request(["op": "review", "kind": kind, "frame": packet.frame,
                 "revision": packet.revision])
    }

    func exposeReview(_ area: ReviewArea?) {
        guard let packet, let panel = packet.overview?.review else { return }
        var intent: Intent = ["op": "exposed", "frame": packet.frame, "key": panel.key]
        if let area { intent["area"] = area.fields }
        write(intent, id: 0)
    }

    func dismissDelivery(epoch: String, frame: UInt64) {
        guard canChooseSession, !resizing, !unsaved, let packet,
              packet.epoch == epoch, packet.frame == frame,
              packet.overview?.delivery?.waiting == false else { return }
        request(["op": "dismiss_delivery", "frame": frame])
    }

    func chooseInline(epoch: String, frame: UInt64, index: Int) {
        guard let packet, packet.epoch == epoch, packet.frame == frame,
              let panel = packet.overview?.review, let actions = panel.choices,
              actions.indices.contains(index), let choice = actions[index].choice else { return }
        choose(choice)
    }

    func choose(_ index: Int) {
        guard let packet, let panel = packet.overview?.review, !switching, !resizing, !refused, !panel.editing,
              panel.options.indices.contains(index) || (panel.options.isEmpty && panel.written == true && index == 0)
        else { return }
        request(["op": "choose", "key": panel.key, "frame": packet.frame, "index": index])
    }

    func previewAnswer(_ text: String) {
        guard let packet, let view = packet.overview, let panel = view.review,
              panel.editing, canRefreshEditor, !switching, !resizing, view.draft.answer == panel.key,
              !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              view.draft.text.utf8.elementsEqual(text.utf8) else { return }
        request(["op": "preview", "key": panel.key, "frame": packet.frame])
    }

    func cancelReview() {
        guard let panel = packet?.overview?.review, panel.saving != true else { return }
        request(["op": "cancel", "key": panel.key])
    }

    /// A confirmation is never queued behind another choice or rebound to
    /// a newer frame. A second click waits for a genuinely new decision.
    func confirmReview() {
        guard let packet, let panel = packet.overview?.review, panel.ready,
              waiting == nil, queue.isEmpty, !refused else { return }
        request(["op": "confirm", "key": panel.key, "frame": packet.frame])
    }

    func presented(frame: UInt64, rows: [String], reader: String?, request: Int? = nil) {
        var receipt: Intent = ["op": "presented", "frame": frame, "rows": rows]
        if let reader { receipt["reader"] = reader }
        if let request { receipt["request"] = request }
        write(receipt, id: 0)
    }

    private func enqueue(_ action: Action) {
        guard packet != nil else { return }
        guard queue.count < 32 else { refuse(); return }
        queue.append(action)
        // Freeze typing before the first asynchronous write. A preceding
        // update may still be waiting for its acknowledgement.
        if action.changesEditor { render?() }
        advance()
    }

    private func advance() {
        guard let packet, waiting == nil, !queue.isEmpty else { return }
        let action = queue.removeFirst()
        let payload: Intent
        switch action {
        case let .intent(intent):
            payload = intent
        case let .replace(before, after, typing):
            guard let draft = packet.overview?.draft, draft.editable, draft.text.utf8.elementsEqual(before.utf8),
                  after.utf8.count <= 1 << 20 else { refuse(); return }
            let delta = DesktopSplice(before: before, after: after)
            payload = ["op": "replace", "revision": packet.revision, "anchor": delta.anchor,
                       "caret": delta.caret, "insert": delta.insert, "typing": typing]
        case let .history(redo):
            payload = ["op": "undo", "revision": packet.revision, "redo": redo]
        case let .terminal(route, targetFrame, text, anchor, caret):
            guard let draft = packet.overview?.draft, draft.text.utf8.elementsEqual(text.utf8) else { refuse(); return }
            payload = ["op": "terminal", "revision": packet.revision, "frame": targetFrame ?? packet.frame,
                       "route": route, "anchor": anchor, "caret": caret]
        }
        next += 1
        waiting = action
        write(payload, id: next)
    }

    private func refuse() {
        refused = true
        queue.removeAll()
        render?()
    }

    /// Called only after an explicit choice to put Home's saved text back.
    func restore() {
        refused = false
        lastText = packet?.overview?.draft.text ?? ""
        render?()
    }

    private func write(_ intent: Intent, id: UInt64) {
        guard let packet,
              let data = try? JSONSerialization.data(withJSONObject: [
                  "v": 1, "epoch": packet.epoch, "id": id, "intent": intent
              ]) else { return }
        send?(data)
    }
}
