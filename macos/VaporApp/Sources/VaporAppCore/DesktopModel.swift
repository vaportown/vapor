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

    struct Overview: Decodable {
        let style: [Int]
        let connected: Bool
        let draft: Draft
        let query: String
        let rows: [Row]
        let selected: String?
        let total: Int
        let reader: [Paragraph]
    }

    struct Draft: Decodable {
        let text, model, folder: String
        let anchor, caret: Int
        let editable: Bool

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
    }

    struct Paragraph: Decodable, Equatable {
        let text: String
        let role, gap: Int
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
        case terminal(route: String, text: String, anchor: Int, caret: Int)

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
    private(set) var packet: DesktopPacket?
    private(set) var refused = false
    private var next: UInt64 = 0
    private var waiting: Action?
    private var queue: [Action] = []
    private var lastText = ""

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

    func receive(_ data: Data) {
        guard let update = try? JSONDecoder().decode(DesktopPacket.self, from: data),
              update.v == 1, !update.epoch.isEmpty,
              update.overview.map({ view in
                  view.style.count == 8 && view.draft.selection != nil && view.total >= view.rows.count &&
                      view.reader.allSatisfy { (0...4).contains($0.role) && (0...32).contains($0.gap) }
              }) ?? true else { return }
        let fresh = packet?.epoch != update.epoch
        if fresh {
            let recover = unsaved
            detach()
            refused = recover
        } else if update.frame < (packet?.frame ?? 0) || update.ack < (packet?.ack ?? 0) {
            return
        }
        packet = update
        if let action = waiting, update.ack == next {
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
        advance()
    }

    func request(_ intent: Intent) {
        if let op = intent["op"] as? String, ["search", "resize", "visible"].contains(op),
           case let .intent(previous)? = queue.last, previous["op"] as? String == op {
            queue.removeLast()
        }
        enqueue(.intent(intent))
    }

    func edit(_ text: String, typing: Bool) {
        guard packet?.overview?.draft.editable == true,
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
        guard !refused, packet?.overview?.draft.editable == true else { return }
        enqueue(.history(redo: redo))
    }

    func terminal(route: String, text: String, selection: NSRange) {
        guard !refused, let range = Range(selection, in: text) else { return }
        enqueue(.terminal(route: route, text: text, anchor: text[..<range.lowerBound].utf8.count,
                          caret: text[..<range.upperBound].utf8.count))
    }

    func presented(frame: UInt64, rows: [String], reader: String?) {
        var receipt: Intent = ["op": "presented", "frame": frame, "rows": rows]
        if let reader { receipt["reader"] = reader }
        write(receipt, id: 0)
    }

    private func enqueue(_ action: Action) {
        guard packet != nil else { return }
        guard queue.count < 32 else { refuse(); return }
        queue.append(action)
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
        case let .terminal(route, text, anchor, caret):
            guard let draft = packet.overview?.draft, draft.text.utf8.elementsEqual(text.utf8) else { refuse(); return }
            payload = ["op": "terminal", "revision": packet.revision, "frame": packet.frame,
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
