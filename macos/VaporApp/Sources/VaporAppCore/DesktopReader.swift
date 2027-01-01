// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit

/// The displayed line break after each Home paragraph is decoration.
/// Copying a block keeps internal newlines and spaces, including in a command.
@MainActor
final class DesktopReader: NSTextView {
    struct Block {
        fileprivate let version: UInt64
        fileprivate let range: NSRange
    }

    var copyDestination: NSPasteboard = .general
    private var version: UInt64 = 0
    private var ranges: [NSRange] = []

    func display(_ body: NSAttributedString, blocks: [NSRange]) {
        version &+= 1
        ranges = blocks
        textStorage?.setAttributedString(body)
    }

    func block(containing selection: NSRange) -> Block? {
        guard selection.location != NSNotFound, selection.location <= string.utf16.count,
              selection.length <= string.utf16.count - selection.location,
              let range = ranges.first(where: {
                  $0.location <= selection.location && NSMaxRange(selection) <= NSMaxRange($0)
              }) else { return nil }
        return Block(version: version, range: range)
    }

    @discardableResult
    func copyBlock(_ block: Block) -> Bool {
        guard !isHiddenOrHasHiddenAncestor, version == block.version,
              let span = Range(block.range, in: string) else { return false }
        let text = String(string[span])
        guard !text.isEmpty else { return false }
        copyDestination.clearContents()
        return copyDestination.setString(text, forType: .string)
    }

    @objc private func copyClickedBlock(_ item: NSMenuItem) {
        guard let block = item.representedObject as? Block else { return }
        copyBlock(block)
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        let menu = super.menu(for: event)?.copy() as? NSMenu ?? NSMenu()
        let point = convert(event.locationInWindow, from: nil)
        let position = characterIndexForInsertion(at: point)
        guard let clicked = block(containing: NSRange(location: position, length: 0)) else { return menu }
        let item = NSMenuItem(title: "Copy Text Block", action: #selector(copyClickedBlock(_:)), keyEquivalent: "")
        item.representedObject = clicked
        item.target = self
        let copy = menu.items.firstIndex(where: { $0.action == #selector(NSText.copy(_:)) })
        menu.insertItem(item, at: copy.map { $0 + 1 } ?? 0)
        return menu
    }
}
