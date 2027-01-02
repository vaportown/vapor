// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit

/// The displayed line break after each Home paragraph is decoration.
/// Copying a block keeps internal newlines and spaces, including in a command.
@MainActor
final class DesktopReader: NSTextView {
    /// A line in the live document, independent of the text size and
    /// window width. No reader or selected text is retained.
    struct Position {
        let character: Int
        let inset: CGFloat
    }

    private func lineTop(at character: Int) -> CGFloat? {
        guard let manager = layoutManager, let container = textContainer,
              character >= 0, character < (textStorage?.length ?? 0) else { return nil }
        manager.ensureLayout(for: container)
        let glyph = manager.glyphIndexForCharacter(at: character)
        guard glyph < manager.numberOfGlyphs else { return nil }
        return textContainerOrigin.y + manager.lineFragmentRect(forGlyphAt: glyph, effectiveRange: nil).minY
    }

    func readingPosition() -> Position? {
        let y = visibleRect.minY
        guard y > 0 else { return nil }
        let character = characterIndexForInsertion(at: NSPoint(x: textContainerOrigin.x + 1, y: y + 1))
        guard let top = lineTop(at: character) else { return nil }
        return Position(character: character, inset: y - top)
    }

    func restore(_ position: Position) {
        guard let scroll = enclosingScrollView, let top = lineTop(at: position.character) else { return }
        let clip = scroll.contentView
        var bounds = clip.bounds
        bounds.origin.y = max(0, top + position.inset)
        clip.scroll(to: clip.constrainBoundsRect(bounds).origin)
        scroll.reflectScrolledClipView(clip)
    }

    struct Block {
        fileprivate let version: UInt64
        fileprivate let range: NSRange
    }

    var copyDestination: NSPasteboard = .general
    private var version: UInt64 = 0
    private var ranges: [NSRange] = []
    var onNavigate: ((String, UInt64, Int) -> Void)?
    private var source: (epoch: String, frame: UInt64)?
    private var links = [String]()

    // [queue.changed] The attributed string contains only local handles.
    // Replacing a request with identical words also replaces its handle.
    func link(epoch: String, frame: UInt64, index: Int) -> String {
        if source?.epoch != epoch || source?.frame != frame {
            source = (epoch, frame)
            links.removeAll()
        }
        while links.count <= index { links.append(UUID().uuidString) }
        return links[index]
    }

    override func clicked(onLink link: Any, at charIndex: Int) {
        guard let token = link as? String, let source, let index = links.firstIndex(of: token),
              charIndex >= 0, charIndex < string.utf16.count,
              textStorage?.attribute(.link, at: charIndex, effectiveRange: nil) as? String == token else { return }
        onNavigate?(source.epoch, source.frame, index)
    }

    /// A reference may copy text blocks, never the actions for a live frame.
    func copyText(to reader: DesktopReader) {
        let copy = NSMutableAttributedString(attributedString: attributedString())
        copy.removeAttribute(.link, range: NSRange(location: 0, length: copy.length))
        reader.display(copy, blocks: ranges)
    }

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

    func copyAddress(at index: Int, matching expected: String) -> Bool {
        guard ranges.indices.contains(index), let span = Range(ranges[index], in: string),
              string[span].utf8.elementsEqual(expected.utf8) else { return false }
        return copyBlock(Block(version: version, range: ranges[index]))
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

/// Search only the text in this window. Nothing enters the session query,
/// Home's edit history, or the system find pasteboard.
@MainActor
final class ReaderFindBar: NSView, NSSearchFieldDelegate {
    let field = NSSearchField()
    let result = NSTextField(labelWithString: "")
    private let previous = DesktopButton(title: "↑", target: nil, action: nil)
    private let next = DesktopButton(title: "↓", target: nil, action: nil)
    private let done = DesktopButton(title: "Done", target: nil, action: nil)
    private weak var reader: DesktopReader?
    private var match: NSRange?
    var composing: Bool { (field.currentEditor() as? NSTextView)?.hasMarkedText() == true }

    init(reader: DesktopReader) {
        self.reader = reader
        super.init(frame: .zero)
        isHidden = true
        field.placeholderString = "Find in reader"
        field.setAccessibilityLabel("Find in reader")
        field.setAccessibilityHelp("Return finds the next match. Shift Return finds the previous match. Escape closes Find.")
        field.delegate = self
        field.sendsSearchStringImmediately = true
        result.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        result.textColor = .secondaryLabelColor
        result.alignment = .center
        previous.setAccessibilityLabel("Previous match")
        next.setAccessibilityLabel("Next match")
        previous.toolTip = "Previous match (Shift Command G)"
        next.toolTip = "Next match (Command G)"
        done.setAccessibilityLabel("Close Find")
        previous.action = #selector(goBack)
        next.action = #selector(goForward)
        done.action = #selector(finish)
        for button in [previous, next, done] { button.target = self }
        for item: NSView in [field, result, previous, next, done] { addSubview(item) }
        invalidateMatch()
    }

    required init?(coder: NSCoder) { nil }

    override func layout() {
        super.layout()
        let y = (bounds.height - 26) / 2
        let span = max(70, bounds.width - 226)
        field.frame = NSRect(x: 12, y: y, width: span, height: 26)
        result.frame = NSRect(x: field.frame.maxX + 2, y: y + 5, width: 68, height: 17)
        previous.frame = NSRect(x: result.frame.maxX, y: y - 1, width: 34, height: 28)
        next.frame = NSRect(x: previous.frame.maxX, y: y - 1, width: 34, height: 28)
        done.frame = NSRect(x: next.frame.maxX, y: y - 1, width: 66, height: 28)
    }

    func open() {
        isHidden = false
        superview?.needsLayout = true
        superview?.layoutSubtreeIfNeeded()
        window?.makeFirstResponder(field)
        field.selectText(nil)
    }

    func close(returnFocus: Bool = false) {
        guard !isHidden else { return }
        if returnFocus { window?.makeFirstResponder(reader) }
        else { _ = field.abortEditing() }
        isHidden = true
        field.stringValue = ""
        invalidateMatch()
        superview?.needsLayout = true
    }

    func invalidateMatch() {
        match = nil
        result.stringValue = ""
        previous.isEnabled = !field.stringValue.isEmpty
        next.isEnabled = previous.isEnabled
    }

    @objc private func goBack() { move(backwards: true) }
    @objc private func goForward() { move() }
    @objc private func finish() { if !composing { close(returnFocus: true) } }

    func controlTextDidChange(_ obj: Notification) {
        guard !composing else { return }
        invalidateMatch()
        move()
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy command: Selector) -> Bool {
        guard !composing else { return false }
        switch command {
        case #selector(NSResponder.cancelOperation(_:)): finish()
        case #selector(NSResponder.insertNewline(_:)), #selector(NSResponder.insertNewlineIgnoringFieldEditor(_:)):
            move(backwards: NSApp.currentEvent?.modifierFlags.contains(.shift) == true)
        default: return false
        }
        return true
    }

    func move(backwards: Bool = false) {
        guard !isHidden, !composing, let reader, !field.stringValue.isEmpty else { return }
        let value = reader.string as NSString
        let options: NSString.CompareOptions = backwards ? [.backwards, .caseInsensitive] : [.caseInsensitive]
        let current = match.flatMap { $0 == reader.selectedRange() && NSMaxRange($0) <= value.length ? $0 : nil }
        let start = backwards ? 0 : current.map { NSMaxRange($0) } ?? 0
        let end = backwards ? current?.location ?? value.length : value.length
        var found = value.range(of: field.stringValue, options: options, range: NSRange(location: start, length: end - start))
        let wrap = found.location == NSNotFound && current != nil
        if wrap { found = value.range(of: field.stringValue, options: options) }
        if found.location != NSNotFound && found.length > 0 {
            found = value.rangeOfComposedCharacterSequences(for: found)
            match = found
            reader.setSelectedRange(found)
            reader.scrollRangeToVisible(found)
            result.stringValue = wrap ? "Wrapped" : "Found"
        } else {
            match = nil
            result.stringValue = "No match"
        }
        previous.isEnabled = match != nil
        next.isEnabled = previous.isEnabled
        NSAccessibility.post(element: result, notification: .valueChanged)
    }
}
