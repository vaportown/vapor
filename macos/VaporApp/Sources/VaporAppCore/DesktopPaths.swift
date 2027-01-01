// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit

/// A reference is plain text. Do not resolve aliases, enumerate a directory,
/// download a file promise or look at the file's contents to make a preview.
struct DesktopPaths {
    let text: String
    let count: Int

    init?(_ urls: [URL]) {
        guard (1...32).contains(urls.count) else { return nil }
        let unsafe = CharacterSet.controlCharacters.union(.newlines)
        var lines = [String]()
        for url in urls {
            guard url.isFileURL, ["", "localhost"].contains(url.host ?? ""),
                  url.query == nil, url.fragment == nil else { return nil }
            let path = url.path
            guard path.hasPrefix("/"), path.rangeOfCharacter(from: unsafe) == nil else { return nil }
            lines.append(path)
        }
        let output = lines.joined(separator: "\n")
        guard output.utf8.count <= 65_536 else { return nil }
        text = output
        count = lines.count
    }

    /// File URLs can also have a string representation. Either ask about
    /// the entire set or leave the prompt untouched.
    static func read(_ pasteboard: NSPasteboard) -> [URL]? {
        guard pasteboard.types?.contains(.fileURL) == true else { return nil }
        let items = pasteboard.pasteboardItems ?? []
        guard (1...32).contains(items.count) else { return [] }
        let urls = items.compactMap { item in
            item.string(forType: .fileURL).flatMap { URL(string: $0) }
        }
        return urls.count == items.count ? urls : []
    }
}

extension DesktopView {
    /// Carry both the document identity and the original insertion point
    /// across the file panel and its confirmation sheet.
    private struct Insertion {
        let epoch: String
        let revision: UInt64
        let selection: NSRange
    }

    private func insertion() -> Insertion? {
        guard !isHidden, !hasComposition, editor.isEditable, model.canRefreshEditor, !model.switching,
              let packet = model.packet, let draft = packet.overview?.draft, draft.reply == nil,
              packet.overview?.review == nil, editor.string.utf8.elementsEqual(draft.text.utf8)
        else { return nil }
        return Insertion(epoch: packet.epoch, revision: packet.revision, selection: editor.selectedRange())
    }

    var canInsertPaths: Bool { insertion() != nil && window?.attachedSheet == nil }

    @objc func insertPaths(_ sender: Any?) {
        guard let window, window.attachedSheet == nil, let at = insertion() else { return }
        let panel = NSOpenPanel()
        panel.canChooseFiles = true
        panel.canChooseDirectories = true
        panel.allowsMultipleSelection = true
        panel.resolvesAliases = false
        panel.prompt = "Review Paths"
        panel.message = "Choose up to 32 files or folders to reference by path."
        panel.beginSheetModal(for: window) { [weak self] response in
            if response == .OK { self?.offer(panel.urls, at: at) }
        }
    }

    func receivePaths(_ urls: [URL]) -> Bool {
        guard let at = insertion(), let window, window.attachedSheet == nil else { return false }
        offer(urls, at: at)
        return true
    }

    private func offer(_ urls: [URL], at: Insertion) {
        guard let window, window.attachedSheet == nil else { return }
        let sheet = NSAlert()
        guard let paths = DesktopPaths(urls) else {
            sheet.messageText = "These paths cannot be inserted together."
            sheet.informativeText = "Choose up to 32 local paths. Each name must fit on one line."
            sheet.beginSheetModal(for: window)
            return
        }
        sheet.messageText = paths.count == 1 ? "Insert this path?" : "Insert these \(paths.count) paths?"
        sheet.informativeText = "This adds plain text to the draft. The files stay on disk. You can edit the paths before sending."
        let preview = NSScrollView(frame: NSRect(x: 0, y: 0, width: 360, height: 128))
        preview.hasVerticalScroller = true
        preview.borderType = .bezelBorder
        let names = NSTextView(frame: preview.bounds)
        names.isEditable = false
        names.isSelectable = true
        names.isVerticallyResizable = true
        names.autoresizingMask = [.width]
        names.textContainer?.widthTracksTextView = true
        names.textContainerInset = NSSize(width: 6, height: 6)
        names.font = .monospacedSystemFont(ofSize: 13, weight: .regular)
        names.string = paths.text
        names.setAccessibilityLabel("Paths to insert")
        preview.documentView = names
        sheet.accessoryView = preview
        sheet.addButton(withTitle: "Cancel")
        sheet.addButton(withTitle: "Insert")
        sheet.beginSheetModal(for: window) { [weak self, weak window] response in
            guard response == .alertSecondButtonReturn, let self, let window, self.window === window else { return }
            guard let current = self.insertion(), current.epoch == at.epoch, current.revision == at.revision,
                  current.selection == at.selection else {
                let notice = NSAlert()
                notice.messageText = "The draft changed. Choose the paths again."
                notice.beginSheetModal(for: window)
                return
            }
            // Let Home observe the restored key window before delivering the edit.
            window.makeFirstResponder(self.editor)
            self.insertReviewedPaths(paths)
        }
    }
}
