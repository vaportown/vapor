// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit

/// An in-window picker. Filtering never changes the index Home assigned
/// to a choice. A selection alone never invokes the action.
@MainActor
final class DesktopPalette: NSView, NSTableViewDataSource, NSTableViewDelegate, NSSearchFieldDelegate {
    enum Target: Equatable {
        case section(Int), session(String), destination(Int), all, worker(Int), request(Int), filter(Int), answer(Int)
        case reference, travel(forward: Bool)
    }

    struct Choice: Equatable {
        let title, group: String
        let selected: Bool
        let target: Target
    }

    struct Source {
        let epoch: String
        let frame: UInt64
        let question: String?
        var checked: [Int]?
        var written: Bool?

        func matches(_ packet: DesktopPacket?) -> Bool {
            guard let packet, packet.epoch == epoch, let view = packet.overview else { return false }
            // Covering a review retires its viewport, changing the frame.
            // The answer list belongs to the offer, whose key must still match.
            if let question {
                guard let panel = view.review, panel.key == question, !panel.editing else { return false }
                return (checked == nil || checked == panel.checked) && written == panel.written
            }
            return view.review == nil && packet.frame == frame
        }
    }

    let search = NSSearchField()
    let table = NSTableView()
    private let title = NSTextField(labelWithString: "")
    private let status = NSTextField(labelWithString: "")
    private let close = DesktopButton(title: "Cancel", target: nil, action: nil)
    private let scroll = DesktopScrollView(frame: .zero)
    private var card = NSRect.zero
    private let measure = ChoiceCell(frame: .zero)
    private var measuredWidth: CGFloat = 0
    private var all: [Choice] = []
    private(set) var visible: [Choice] = []
    private weak var previous: NSResponder?
    private(set) var source: Source?
    var picked: ((Source, Choice) -> Void)?
    var changed: (() -> Void)?

    var composing: Bool { (search.currentEditor() as? NSTextView)?.hasMarkedText() == true }
    override var isFlipped: Bool { true }

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        layerContentsRedrawPolicy = .onSetNeedsDisplay
        isHidden = true
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        title.font = .systemFont(ofSize: 16, weight: .semibold)
        status.font = .systemFont(ofSize: 12, weight: .medium)
        status.textColor = .vaporDetail
        status.lineBreakMode = .byTruncatingTail
        search.delegate = self
        search.sendsSearchStringImmediately = true
        search.setAccessibilityHelp("Type to filter. Use the arrow keys to move and Return to choose. Escape cancels.")
        close.target = self
        close.action = #selector(cancel)
        close.emphasis = .outlined

        let column = NSTableColumn(identifier: .init("choice"))
        column.resizingMask = .autoresizingMask
        table.addTableColumn(column)
        table.style = .fullWidth
        table.headerView = nil
        table.columnAutoresizingStyle = .uniformColumnAutoresizingStyle
        table.rowHeight = 35
        table.intercellSpacing = .zero
        table.backgroundColor = .clear
        table.allowsMultipleSelection = false
        table.allowsEmptySelection = true
        table.dataSource = self
        table.delegate = self
        table.target = self
        table.action = #selector(clicked)
        table.doubleAction = #selector(clicked)
        scroll.documentView = table
        for item: NSView in [title, search, close, scroll, status] { addSubview(item) }
    }

    required init?(coder: NSCoder) { nil }

    func show(_ heading: String, choices: [Choice], from stamp: Source, size: CGFloat) {
        guard !choices.isEmpty, isHidden else { return }
        source = stamp
        title.stringValue = heading
        close.title = "Cancel"
        setAccessibilityLabel(heading)
        search.setAccessibilityLabel("Filter " + heading.lowercased())
        search.placeholderString = "Filter choices"
        table.setAccessibilityLabel(heading)
        table.rowHeight = ceil(max(35, size * 1.85 + 8))
        previous = window?.firstResponder
        if let editor = previous as? NSTextView, editor.isFieldEditor {
            previous = editor.delegate as? NSResponder
        }
        search.stringValue = ""
        all = choices
        isHidden = false
        needsLayout = true
        layoutSubtreeIfNeeded()
        filter()
        window?.makeFirstResponder(search)
        changed?()
    }

    /// A background change must never redirect typing into a selected
    /// draft. Retire all actions but keep the filter until the user leaves.
    func expire() {
        guard source != nil else { return }
        source = nil
        all = []
        visible = []
        table.reloadData()
        title.stringValue = "Choices changed"
        setAccessibilityLabel(title.stringValue)
        close.title = "Close"
        status.stringValue = "Press Esc and reopen to see the current choices."
        search.setAccessibilityLabel(title.stringValue + ". " + status.stringValue)
        needsLayout = true
    }

    func dismiss(restore: Bool = true) {
        guard !isHidden else { return }
        let focus = previous
        previous = nil
        source = nil
        all = []
        visible = []
        isHidden = true
        if restore, let focus { window?.makeFirstResponder(focus) }
        search.stringValue = ""
        table.reloadData()
        changed?()
    }

    @objc private func cancel() { if !composing { dismiss() } }

    override func layout() {
        super.layout()
        let width = min(588, max(1, bounds.width - 28))
        let height = min(max(1, bounds.height - 32), 125 + min(10, CGFloat(all.count)) * table.rowHeight)
        card = NSRect(x: floor(bounds.midX - width / 2), y: floor((bounds.height - height) * 0.38),
                      width: width, height: height)
        title.frame = NSRect(x: card.minX + 17, y: card.minY + 15, width: max(1, width - 124), height: 24)
        close.frame = NSRect(x: card.maxX - 86, y: card.minY + 9, width: 73, height: 29)
        search.frame = NSRect(x: card.minX + 14, y: card.minY + 47, width: max(1, width - 28), height: 26)
        scroll.frame = NSRect(x: card.minX + 8, y: card.minY + 82, width: max(1, width - 16),
                              height: max(1, height - 118))
        if scroll.contentSize.width > 0 { table.sizeLastColumnToFit() }
        if measuredWidth != table.tableColumns[0].width {
            measuredWidth = table.tableColumns[0].width
            NSAnimationContext.runAnimationGroup { context in
                context.duration = 0
                table.noteHeightOfRows(withIndexesChanged: IndexSet(visible.indices))
            }
            if table.selectedRow >= 0 { table.scrollRowToVisible(table.selectedRow) }
        }
        status.frame = NSRect(x: card.minX + 16, y: card.maxY - 27, width: max(1, width - 32), height: 20)
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        NSColor.black.withAlphaComponent(0.23).setFill()
        dirtyRect.fill()
        let panel = NSBezierPath(roundedRect: card, xRadius: 15, yRadius: 15)
        NSGraphicsContext.saveGraphicsState()
        let shadow = NSShadow()
        shadow.shadowOffset = NSSize(width: 0, height: -5)
        shadow.shadowBlurRadius = 16
        shadow.shadowColor = NSColor.black.withAlphaComponent(0.2)
        shadow.set()
        NSColor.textBackgroundColor.setFill()
        panel.fill()
        NSGraphicsContext.restoreGraphicsState()
        NSColor.separatorColor.setStroke()
        panel.stroke()
    }

    override func mouseDown(with event: NSEvent) {
        if !card.contains(convert(event.locationInWindow, from: nil)) { cancel() }
    }

    func filter() {
        guard source != nil, !composing else { return }
        let words = search.stringValue.split(whereSeparator: { $0.isWhitespace }).map(String.init)
        visible = all.filter { entry in
            words.allSatisfy { entry.title.localizedStandardContains($0) || entry.group.localizedStandardContains($0) }
        }
        table.reloadData()
        let start = words.isEmpty ? visible.firstIndex(where: \.selected) ?? 0 : 0
        if !visible.isEmpty { move(to: start) }
        else { table.deselectAll(nil) }
        let count = visible.count == 1 ? "1 choice" : "\(visible.count) choices"
        status.stringValue = visible.isEmpty ? "No matches. Try another word." : count + "    ↑ ↓ Move     ↩ Choose     Esc Cancel"
    }

    private func move(to row: Int) {
        guard !visible.isEmpty else { return }
        let index = min(max(row, 0), visible.count - 1)
        table.selectRowIndexes(IndexSet(integer: index), byExtendingSelection: false)
        table.scrollRowToVisible(index)
    }

    private func choose(row: Int) {
        guard let source, visible.indices.contains(row), !composing else { return }
        let choice = visible[row]
        dismiss()
        picked?(source, choice)
    }

    @objc private func clicked() {
        guard table.clickedColumn >= 0, table.clickedRow >= 0 else { return }
        choose(row: table.clickedRow)
    }

    func controlTextDidChange(_ notification: Notification) { filter() }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        guard !composing else { return false }
        switch selector {
        case #selector(NSResponder.moveUp(_:)): move(to: table.selectedRow - 1)
        case #selector(NSResponder.moveDown(_:)): move(to: table.selectedRow + 1)
        case #selector(NSResponder.insertNewline(_:)): choose(row: table.selectedRow)
        case #selector(NSResponder.cancelOperation(_:)): cancel()
        default: return false
        }
        return true
    }

    func handle(_ event: NSEvent) -> Bool {
        guard !isHidden, !composing else { return false }
        let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        if flags == [] && event.keyCode == 53 { cancel(); return true }
        if flags == [] && (event.keyCode == 36 || event.keyCode == 76) {
            if !event.isARepeat {
                if window?.firstResponder === close { cancel() }
                else { choose(row: table.selectedRow) }
            }
            return true
        }
        if event.keyCode == 48 && (flags == [] || flags == [.shift]) {
            let items: [NSResponder] = [search, table, close]
            let focus = window?.firstResponder
            let index = items.firstIndex { $0 === focus } ?? 0
            window?.makeFirstResponder(items[(index + (flags.isEmpty ? 1 : 2)) % 3])
            return true
        }
        return false
    }

    func numberOfRows(in tableView: NSTableView) -> Int { visible.count }

    private var choiceSize: CGFloat { min(23, floor((table.rowHeight - 8) / 1.85)) }

    func tableView(_ tableView: NSTableView, heightOfRow row: Int) -> CGFloat {
        guard visible.indices.contains(row) else { return table.rowHeight }
        measure.configure(visible[row], size: choiceSize)
        return max(table.rowHeight, measure.dimensions(table.tableColumns[0].width).height + 12)
    }

    func tableView(_ tableView: NSTableView, viewFor column: NSTableColumn?, row: Int) -> NSView? {
        guard visible.indices.contains(row) else { return nil }
        let option = visible[row]
        let key = NSUserInterfaceItemIdentifier("choice")
        let cell = table.makeView(withIdentifier: key, owner: nil) as? ChoiceCell ?? ChoiceCell(frame: .zero)
        cell.identifier = key
        cell.show(option, size: choiceSize)
        return cell
    }

    func tableView(_ tableView: NSTableView, rowViewForRow row: Int) -> NSTableRowView? {
        let id = NSUserInterfaceItemIdentifier("choiceRow")
        let view = tableView.makeView(withIdentifier: id, owner: nil) as? ChoiceRow ?? ChoiceRow()
        view.identifier = id
        return view
    }

    /// Keep the target of Return visible while focus stays in the search field.
    private final class ChoiceRow: NSTableRowView {
        override var interiorBackgroundStyle: NSView.BackgroundStyle { .normal }

        override func drawSelection(in dirtyRect: NSRect) {
            let line = bounds.insetBy(dx: 1, dy: 1)
            let shape = NSBezierPath(roundedRect: line, xRadius: 7, yRadius: 7)
            NSColor.controlAccentColor.withAlphaComponent(0.17).setFill()
            shape.fill()
            NSColor.controlAccentColor.setFill()
            let bar = NSRect(x: line.minX + 2, y: line.minY + 5, width: 3, height: line.height - 10)
            NSBezierPath(roundedRect: bar, xRadius: 1.5, yRadius: 1.5).fill()
            if NSWorkspace.shared.accessibilityDisplayShouldIncreaseContrast {
                NSColor.labelColor.setStroke()
                shape.stroke()
            }
        }
    }

    private final class ChoiceCell: NSTableCellView {
        private let name = NSTextField(wrappingLabelWithString: "")
        private let group = NSTextField(wrappingLabelWithString: "")
        override var isFlipped: Bool { true }
        override init(frame: NSRect) {
            super.init(frame: frame)
            group.textColor = .vaporDetail
            addSubview(name)
            addSubview(group)
            textField = name
        }
        required init?(coder: NSCoder) { nil }
        func configure(_ choice: Choice, size: CGFloat) {
            name.stringValue = (choice.selected ? "✓  " : "") + choice.title
            name.font = .systemFont(ofSize: size, weight: choice.selected ? .semibold : .regular)
            group.stringValue = choice.group
            group.font = .systemFont(ofSize: max(12, size - 2), weight: .medium)
        }
        func show(_ choice: Choice, size: CGFloat) {
            configure(choice, size: size)
            toolTip = [choice.group, choice.title].filter { !$0.isEmpty }.joined(separator: "\n")
            setAccessibilityLabel([choice.title, choice.group, choice.selected ? "Current" : ""]
                .filter { !$0.isEmpty }.joined(separator: ", "))
            needsLayout = true
        }
        // Keep short choices on one line. Show all of both labels when
        // two folders or answers differ only in the middle.
        func dimensions(_ width: CGFloat) -> (title: NSRect, detail: NSRect, height: CGFloat) {
            let available = max(1, width - 20)
            func measured(_ field: NSTextField, _ width: CGFloat) -> NSSize {
                let area = NSRect(x: 0, y: 0, width: width, height: 1_000_000)
                let size = field.cell?.cellSize(forBounds: area) ?? field.intrinsicContentSize
                return NSSize(width: ceil(size.width), height: ceil(size.height))
            }
            let a = measured(name, available)
            let title = NSRect(x: 10, y: 0, width: available, height: a.height)
            if group.stringValue.isEmpty { return (title, .zero, a.height) }
            let b = measured(group, available)
            if a.width + b.width + 18 <= available {
                let h = max(a.height, b.height)
                let left = NSRect(x: 10, y: floor((h - a.height) / 2), width: available - b.width - 14, height: a.height)
                let right = NSRect(x: width - b.width - 14, y: floor((h - b.height) / 2),
                                   width: b.width + 4, height: b.height)
                return (left, right, h)
            }
            let next = NSRect(x: 10, y: a.height + 2, width: available, height: b.height)
            return (title, next, next.maxY)
        }
        override func layout() {
            super.layout()
            let row = dimensions(bounds.width)
            let y = floor((bounds.height - row.height) / 2)
            name.frame = row.title.offsetBy(dx: 0, dy: y)
            group.frame = row.detail.offsetBy(dx: 0, dy: y)
        }
    }
}
