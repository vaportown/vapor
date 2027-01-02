// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit

/// Interior logical points only. Rounding a partly visible edge outward
/// would give credit for text that is still below or above the viewport.
struct ReviewArea: Equatable {
    let width, height, top, bottom: Int

    init?(text: NSRect, visible: NSRect) {
        guard !text.isEmpty, !visible.isEmpty,
              visible.minX <= text.minX, visible.maxX >= text.maxX,
              text.intersects(visible),
              let w = Int(exactly: visible.width.rounded(.down)),
              let h = Int(exactly: text.height.rounded(.up)), w > 0, h > 0,
              w <= Int(UInt32.max), h <= Int(UInt32.max) else { return nil }
        let start = Int(ceil(max(0, visible.minY - text.minY)))
        let end = visible.maxY >= text.maxY ? h : Int(floor(visible.maxY - text.minY))
        guard end > start else { return nil }
        (width, height, top, bottom) = (w, h, start, end)
    }

    var fields: [String: Int] {
        ["width": width, "height": height, "top": top, "bottom": bottom]
    }
}

/// Tracking an AppKit button runs a nested event loop. The row, layout or
/// action may have changed by the time the button sends its selector.
final class DesktopActionButton: DesktopButton {
    struct Target: Equatable {
        let epoch: String
        let frame: UInt64
        let key: String?
        let label: String
        let bounds: NSRect
        let area: ReviewArea?
    }

    var current: (() -> Target?)?
    private var pressed: Target?

    func trackPress(_ body: () -> Void) {
        guard pressed == nil, isEnabled, let target = current?() else { return }
        pressed = target
        defer { pressed = nil }
        body()
    }

    var stillCurrent: Bool { pressed == nil || pressed == current?() }

    override func accessibilityPerformPress() -> Bool {
        var sent = false
        trackPress { sent = super.accessibilityPerformPress() }
        return sent
    }

    override func mouseDown(with event: NSEvent) {
        trackPress { super.mouseDown(with: event) }
    }

    override func keyDown(with event: NSEvent) {
        guard !event.isARepeat else { return }
        trackPress { super.keyDown(with: event) }
    }
}

/// AppKit interprets the input method and owns the clipboard. The committed
/// document, selection boundaries and undo history belong to Home.
final class DesktopEditor: NSTextView {
    var onCommit: ((Bool) -> Void)?
    var onHistory: ((Bool) -> Void)?
    var onPaths: (([URL]) -> Bool)?
    override func becomeFirstResponder() -> Bool {
        let accepted = super.becomeFirstResponder()
        if accepted { enclosingScrollView?.superview?.needsDisplay = true }
        return accepted
    }

    override func resignFirstResponder() -> Bool {
        let accepted = super.resignFirstResponder()
        if accepted { enclosingScrollView?.superview?.needsDisplay = true }
        return accepted
    }

    private var pasting = false
    var pasteSource: NSPasteboard = .general

    var hint = "Describe a new task…" {
        didSet { if hint != oldValue { needsDisplay = true } }
    }

    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        guard isEditable, string.isEmpty, !hasMarkedText(), let font else { return }
        let x = textContainerOrigin.x + (textContainer?.lineFragmentPadding ?? 0) + 1
        let line = NSRect(x: x, y: textContainerOrigin.y, width: max(0, bounds.width - 2*x),
                          height: ceil(font.ascender - font.descender + font.leading + 2))
        (hint as NSString).draw(in: line, withAttributes: [
            .font: font, .foregroundColor: NSColor.vaporDetail
        ])
    }

    override func didChangeText() {
        super.didChangeText()
        needsDisplay = true
        enclosingScrollView?.superview?.needsLayout = true
        if !hasMarkedText() { onCommit?(!pasting) }
    }

    override func unmarkText() {
        super.unmarkText()
        onCommit?(false)
    }

    override func paste(_ sender: Any?) {
        guard isEditable else { return }
        if let urls = DesktopPaths.read(pasteSource) {
            if hasMarkedText() || onPaths?(urls) != true { NSSound.beep() }
            return
        }
        guard let text = pasteSource.string(forType: .string) else { return }
        insertPlainText(text)
    }

    func insertPlainText(_ text: String) {
        guard isEditable else { return }
        pasting = true
        defer { pasting = false }
        let clean = text.replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n")
        insertText(clean, replacementRange: selectedRange())
    }

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        if sender.draggingPasteboard.types?.contains(.fileURL) == true {
            return isEditable && !hasMarkedText() ? .copy : []
        }
        return super.draggingEntered(sender)
    }

    override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation {
        if sender.draggingPasteboard.types?.contains(.fileURL) == true {
            return isEditable && !hasMarkedText() ? .copy : []
        }
        return super.draggingUpdated(sender)
    }

    override func prepareForDragOperation(_ sender: NSDraggingInfo) -> Bool {
        if sender.draggingPasteboard.types?.contains(.fileURL) == true { return isEditable && !hasMarkedText() }
        return super.prepareForDragOperation(sender)
    }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        if let urls = DesktopPaths.read(sender.draggingPasteboard) {
            return isEditable && !hasMarkedText() && onPaths?(urls) == true
        }
        return super.performDragOperation(sender)
    }

    @objc func undo(_ sender: Any?) {
        if isEditable, !hasMarkedText() { onHistory?(false) }
    }

    @objc func redo(_ sender: Any?) {
        if isEditable, !hasMarkedText() { onHistory?(true) }
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let modifiers = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        if event.charactersIgnoringModifiers?.lowercased() == "z",
           modifiers == [.command] || modifiers == [.command, .shift] {
            guard !hasMarkedText() else { return super.performKeyEquivalent(with: event) }
            if modifiers.contains(.shift) { redo(nil) } else { undo(nil) }
            return true
        }
        return super.performKeyEquivalent(with: event)
    }
}

private final class SidebarDivider: NSView {
    var resize: ((CGFloat?) -> Void)?

    override func resetCursorRects() {
        addCursorRect(bounds, cursor: .resizeLeftRight)
    }

    override func mouseDown(with event: NSEvent) {
        if event.clickCount == 2 { resize?(nil) }
    }

    override func mouseDragged(with event: NSEvent) {
        if let host = superview {
            resize?(host.convert(event.locationInWindow, from: nil).x)
        }
    }
}

private final class SessionCell: NSTableCellView {
    let title = NSTextField(labelWithString: "")
    let detail = NSTextField(labelWithString: "")
    let origin = NSTextField(labelWithString: "")
    let rule = NSBox()
    private let badge = NSImageView()
    private var tint: NSColor = .secondaryLabelColor
    var dense = false

    override init(frame: NSRect) {
        super.init(frame: frame)
        for item in [title, detail, origin] {
            item.lineBreakMode = .byTruncatingTail
            item.maximumNumberOfLines = 1
            addSubview(item)
        }
        origin.lineBreakMode = .byTruncatingMiddle
        origin.isHidden = true
        rule.boxType = .separator
        rule.setAccessibilityElement(false)
        addSubview(rule)
        textField = title
        badge.setAccessibilityElement(false)
        addSubview(badge)
    }

    func showState(_ state: String, size: CGFloat) {
        let symbol: String
        switch state {
        case "Needs you": (symbol, tint) = ("questionmark.circle.fill", .systemOrange)
        case "Working": (symbol, tint) = ("bolt.circle.fill", .controlAccentColor)
        case "Landing": (symbol, tint) = ("arrow.triangle.merge", .controlAccentColor)
        case "Done": (symbol, tint) = ("checkmark.circle", .systemGreen)
        case "Closed": (symbol, tint) = ("archivebox", .secondaryLabelColor)
        default: (symbol, tint) = ("pause.circle", .secondaryLabelColor)
        }
        badge.image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)
        badge.symbolConfiguration = .init(pointSize: size, weight: .medium)
        applyColors()
    }

    required init?(coder: NSCoder) { return nil }

    func highlight(_ part: DesktopPacket.Excerpt, in field: NSTextField, font: NSFont) {
        let styled = NSMutableAttributedString(string: part.text, attributes: [.font: font])
        for span in part.highlights {
            styled.addAttributes([.underlineStyle: NSUnderlineStyle.single.rawValue,
                                  .font: NSFont.systemFont(ofSize: font.pointSize, weight: .bold)], range: span)
        }
        field.attributedStringValue = styled
    }

    override var backgroundStyle: NSView.BackgroundStyle {
        didSet { applyColors() }
    }

    private func applyColors() {
        let selected = backgroundStyle == .emphasized
        title.textColor = selected ? .alternateSelectedControlTextColor : .labelColor
        detail.textColor = selected ? .alternateSelectedControlTextColor : .vaporDetail
        origin.textColor = detail.textColor
        badge.contentTintColor = selected ? .alternateSelectedControlTextColor : tint
    }

    override func layout() {
        super.layout()
        let line = ceil(title.intrinsicContentSize.height)
        let second = ceil(detail.intrinsicContentSize.height)
        let icon = max(16, line)
        badge.frame = NSRect(x: 9, y: (bounds.height-icon)/2, width: icon, height: icon)
        let left = badge.frame.maxX + 6
        let width = max(0, bounds.width - left - 10)
        rule.frame = NSRect(x: 9, y: bounds.height - 1, width: max(0, bounds.width - 18), height: 1)
        if dense {
            let tail = min(width * 0.42, ceil(detail.attributedStringValue.size().width) + 7)
            detail.alignment = .right
            detail.frame = NSRect(x: left + width - tail, y: (bounds.height-second)/2, width: tail, height: second)
            title.frame = NSRect(x: left, y: (bounds.height-line)/2, width: max(0, width-tail-8), height: line)
        } else {
            detail.alignment = .natural
            let last: CGFloat = origin.isHidden ? 0 : second
            let pad = max(0, (bounds.height-line-second-last)/2)
            title.frame = NSRect(x: left, y: pad+second+last, width: width, height: line)
            detail.frame = NSRect(x: left, y: pad+last, width: width, height: second)
            origin.frame = NSRect(x: left, y: pad, width: width, height: last)
        }
    }
}

/// The same view moves between the status item and the window. The table and
/// reader retain their native selection and scroll position across feed changes.
@MainActor
final class DesktopView: NSView, NSTableViewDataSource, NSTableViewDelegate, NSSearchFieldDelegate, NSMenuItemValidation {
    let model = DesktopModel()
    let editor = DesktopEditor()
    let reader = DesktopReader()
    private(set) lazy var findBar = ReaderFindBar(reader: reader)
    let table = NSTableView()
    let search = NSSearchField()
    let filterButton = DesktopButton(title: "", target: nil, action: nil)
    let emptyList = NSTextField(labelWithString: "")
    let clearButton = DesktopButton(title: "", target: nil, action: nil)
    private let sidebar = DesktopScrollView(frame: .zero)
    private let divider = SidebarDivider()
    private let collapse = DesktopButton(title: "Hide", target: nil, action: nil)
    private var collapsed = false
    private var preferredWidth: CGFloat?
    private let balances = NSStackView()
    private var readings: [DesktopPacket.Balance] = []
    private let transcript = DesktopScrollView(frame: .zero)
    private let compose = DesktopScrollView(frame: .zero)
    private let info = NSTextField(labelWithString: "")
    private let status = NSTextField(labelWithString: "")
    private let result = NSTextField(labelWithString: "")
    private let advice = NSTextField(labelWithString: "")
    private let showStart = DesktopActionButton(title: "Show session", target: nil, action: nil)
    private let dismissResult = DesktopActionButton(title: "Dismiss", target: nil, action: nil)
    private var announced: String?
    let toolbar = DesktopSections()
    private let smaller = DesktopButton(title: "A−", target: nil, action: nil)
    private let larger = DesktopButton(title: "A+", target: nil, action: nil)
    private let density = DesktopButton(title: "Compact", target: nil, action: nil)
    private let open = DesktopButton(title: "Terminal", target: nil, action: nil)
    private let action = DesktopActionButton(title: "Review in terminal", target: nil, action: nil)
    private let unread = DesktopButton(title: "Show unread text", target: nil, action: nil)
    private let cancel = DesktopButton(title: "Cancel", target: nil, action: nil)
    let palette = DesktopPalette(frame: .zero)
    private let answers = DesktopActionButton(title: "Choose an answer…", target: nil, action: nil)
    private var document: String?
    private let itemPicker = DesktopButton(title: "Workers…", target: nil, action: nil)
    private let respond = DesktopButton(title: "Reply…", target: nil, action: nil)
    private let resolve = DesktopButton(title: "Withdraw…", target: nil, action: nil)
    private let steer = DesktopButton(title: "Steer…", target: nil, action: nil)
    private var reviewing: String?
    private var answering: String?
    private var exposure: (UInt64, ReviewArea?)?
    private let back = DesktopButton(title: "Sessions", target: nil, action: nil)
    private let previousPage = DesktopActionButton(title: "", target: nil, action: nil)
    private let nextPage = DesktopActionButton(title: "", target: nil, action: nil)
    private let destination = DesktopButton(title: "Model…", target: nil, action: nil)
    private let section = DesktopButton(title: "Go to…", target: nil, action: nil)
    private var rows: [DesktopPacket.Row] = []
    private var listQuery = ""
    private var listFilter = 0
    private var unfilteredPosition: (String, CGFloat)?
    private var updating = false
    private var narrowReader = false
    private var editorEpoch: String?
    private var readerEpoch: String?
    private(set) var reference: DesktopReference?
    private var referenceSource: (frame: UInt64, session: String)?
    private var previousReader: String?
    private var readerVisit: UInt64 = 0
    private var savedPositions: [UInt64: (identity: Int, position: DesktopReader.Position)] = [:]
    private var style: [CGFloat] = [21, 15, 14, 12, 13, 4, 315, 30]
    private var lastWidth = 0
    private var receipt: (UInt64, [String], String?, Int?)?
    private var zoom = 100
    private var compact = true
    private let defaults: UserDefaults
    private var attached = false
    private var lastActive: Bool?
    private var pendingNotice: (payload: NotificationPayload, until: TimeInterval)?
    var onPresentation: ((Bool) -> Void)?

    override var isFlipped: Bool { true }
    override var isOpaque: Bool { true }

    override func draw(_ dirtyRect: NSRect) {
        NSColor.windowBackgroundColor.setFill()
        dirtyRect.fill()
        if !transcript.isHidden {
            NSColor.textBackgroundColor.setFill()
            transcript.frame.fill()
        }
        if !compose.isHidden {
            let focus = window?.firstResponder === editor && editor.isEditable
            let shape = NSBezierPath(roundedRect: compose.frame.insetBy(dx: -1, dy: -1), xRadius: 10, yRadius: 10)
            NSColor.textBackgroundColor.setFill()
            shape.fill()
            let contrast = NSWorkspace.shared.accessibilityDisplayShouldIncreaseContrast
            let stroke = contrast ? NSColor.secondaryLabelColor : NSColor.separatorColor
            (focus ? NSColor.controlAccentColor : stroke).setStroke()
            shape.lineWidth = focus ? 2 : 1
            shape.stroke()
        }
        NSColor.separatorColor.setFill()
        NSRect(x: 0, y: sidebar.frame.minY - 1, width: bounds.width, height: 1).fill()
        if !balances.isHidden {
            NSRect(x: transcript.frame.minX, y: transcript.frame.minY - 1, width: transcript.frame.width, height: 1).fill()
        }
        if !sidebar.isHidden && !transcript.isHidden {
            NSRect(x: divider.frame.midX.rounded(), y: sidebar.frame.minY,
                   width: 1, height: sidebar.frame.height).fill()
        }
    }

    var hasComposition: Bool { palette.composing || editor.hasMarkedText() || findBar.composing || (search.currentEditor() as? NSTextView)?.hasMarkedText() == true }
    func focusedField(in window: NSWindow) -> NSTextField? {
        guard let responder = window.firstResponder else { return nil }
        return [search, findBar.field, palette.search].first {
            !$0.isHiddenOrHasHiddenAncestor && $0.currentEditor() === responder
        }
    }

    // A field editor belongs to its window. Move the field and reselect
    // its text in the new editor, never move the old editor itself.
    func focusAfterMove() -> (@MainActor () -> Void)? {
        guard !isHidden, let window, let responder = window.firstResponder else { return nil }
        if let field = focusedField(in: window), let editor = field.currentEditor() {
            let text = editor.string
            let range = editor.selectedRange
            return {
                guard field.isEnabled, !field.isHiddenOrHasHiddenAncestor,
                      field.window?.makeFirstResponder(field) == true,
                      let next = field.currentEditor(), next.string == text,
                      range.location != NSNotFound, NSMaxRange(range) <= text.utf16.count else { return }
                next.selectedRange = range
            }
        }
        guard let target = responder as? NSView, target === reader || target === editor || target === table else {
            return nil
        }
        return {
            if !target.isHiddenOrHasHiddenAncestor { target.window?.makeFirstResponder(target) }
        }
    }

    var preferredResponder: NSResponder {
        if !palette.isHidden { return palette.search }
        if answering != nil && editor.isEditable { return editor }
        if reviewing != nil || (document != nil && !editor.isEditable) { return reader }
        return editor.isEditable ? editor : search
    }

    init(defaults: UserDefaults) {
        self.defaults = defaults
        super.init(frame: .zero)
        zoom = max(100, min(200, defaults.integer(forKey: "VaporTextZoom")))
        compact = !defaults.bool(forKey: "VaporComfortableRows")
        isHidden = true
        wantsLayer = true
        layerContentsRedrawPolicy = .onSetNeedsDisplay
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        setAccessibilityLabel("Vapor overview")

        if let icon = NSImage(systemSymbolName: "sidebar.left", accessibilityDescription: nil) {
            collapse.image = icon
            collapse.imagePosition = .imageOnly
        }
        divider.resize = { [weak self] width in self?.resizeSidebar(to: width) }
        divider.toolTip = "Drag to resize the sidebar. Double-click to reset."
        search.placeholderString = "Find sessions"
        search.setAccessibilityLabel("Find sessions")
        search.setAccessibilityHelp("Return opens the first result. Down Arrow moves to the list.")
        search.delegate = self
        search.sendsSearchStringImmediately = true
        let column = NSTableColumn(identifier: .init("sessions"))
        column.resizingMask = .autoresizingMask
        table.addTableColumn(column)
        table.headerView = nil
        table.style = .fullWidth
        table.allowsMultipleSelection = false
        table.allowsEmptySelection = true
        table.columnAutoresizingStyle = .uniformColumnAutoresizingStyle
        table.intercellSpacing = .zero
        table.dataSource = self
        table.delegate = self
        table.setAccessibilityLabel("Sessions")
        sidebar.documentView = table
        sidebar.hasVerticalScroller = true
        sidebar.autohidesScrollers = true
        sidebar.contentView.postsBoundsChangedNotifications = true
        NotificationCenter.default.addObserver(self, selector: #selector(visibleBoundsChanged(_:)),
            name: NSView.boundsDidChangeNotification, object: sidebar.contentView)

        for (text, scroll) in [(reader as NSTextView, transcript), (editor as NSTextView, compose)] {
            text.isSelectable = true
            text.isVerticallyResizable = true
            text.isHorizontallyResizable = false
            text.autoresizingMask = .width
            text.maxSize = NSSize(width: CGFloat.greatestFiniteMagnitude, height: CGFloat.greatestFiniteMagnitude)
            text.textContainer?.widthTracksTextView = true
            text.textContainer?.containerSize = NSSize(width: 0, height: CGFloat.greatestFiniteMagnitude)
            text.drawsBackground = false
            text.textContainerInset = text === reader ?
                NSSize(width: 15, height: 16) : NSSize(width: 10, height: 8)
            scroll.hasVerticalScroller = true
            scroll.autohidesScrollers = true
            scroll.documentView = text
            scroll.drawsBackground = false
        }
        transcript.contentView.postsBoundsChangedNotifications = true
        NotificationCenter.default.addObserver(self, selector: #selector(visibleBoundsChanged(_:)),
            name: NSView.boundsDidChangeNotification, object: transcript.contentView)
        reader.isEditable = false
        reader.onNavigate = { [weak self] epoch, frame, index in
            guard let self, !hasComposition else { return }
            if model.packet?.overview?.review != nil {
                model.chooseInline(epoch: epoch, frame: frame, index: index)
            } else if model.follow(epoch: epoch, frame: frame, index: index) { showReader() }
        }
        reader.usesFindPanel = false
        reader.setAccessibilityLabel("Session reader")
        reader.setAccessibilityHelp("Select any part of a block and press Option Command C to copy the entire block.")
        editor.setAccessibilityLabel("New session prompt")
        editor.setAccessibilityHelp("Return adds a line. Review the draft before you start a session.")
        editor.isRichText = false
        editor.allowsUndo = false
        editor.isAutomaticQuoteSubstitutionEnabled = false
        editor.isAutomaticDashSubstitutionEnabled = false
        editor.isAutomaticTextReplacementEnabled = false
        editor.isAutomaticSpellingCorrectionEnabled = false
        editor.isContinuousSpellCheckingEnabled = false
        editor.onCommit = { [weak self] typing in
            guard let self, !updating, !editor.hasMarkedText() else { return }
            model.edit(editor.string, typing: typing)
        }
        editor.registerForDraggedTypes([.fileURL, .string])
        editor.onPaths = { [weak self] urls in self?.receivePaths(urls) == true }
        editor.onHistory = { [weak self] in self?.model.history(redo: $0) }
        action.emphasis = .primary
        for button in [respond, itemPicker, steer, unread, back, clearButton, open] { button.emphasis = .outlined }
        compose.verticalScrollElasticity = .none
        for (button, selector, label) in [
            (smaller, #selector(decrease), "Decrease text size"),
            (larger, #selector(increase), "Increase text size"),
            (collapse, #selector(toggleSessions(_:)), "Hide sidebar"),
            (filterButton, #selector(filterSessions(_:)), "Filter sessions by status"),
            (clearButton, #selector(clearResults), "Clear filter"),
            (density, #selector(toggleDensity), "Change row spacing"),
            (open, #selector(terminal), "Show terminal"),
            (showStart, #selector(openStart), "Show the new session"),
            (dismissResult, #selector(clearResult), "Dismiss delivery status"),
            (action, #selector(review), "Review the prompt"),
            (destination, #selector(chooseDestination), "Choose a model, effort, login, or folder"),
            (itemPicker, #selector(chooseItem), "Read a mission worker"),
            (respond, #selector(beginReply), "Reply to this session"),
            (resolve, #selector(reviewPending), "Review pending reply"),
            (steer, #selector(reviewSteer), "Review a change to the current turn"),
            (cancel, #selector(cancelReview), "Cancel review"),
            (unread, #selector(showUnread), "Show the first unread part of the review"),
            (back, #selector(showList), "Show sessions")
        ] {
            button.target = self
            button.action = selector
            button.setAccessibilityLabel(label)
            button.toolTip = label
        }
        for (button, forward) in [(previousPage, false), (nextPage, true)] {
            let name = forward ? "Forward" : "Back"
            button.image = NSImage(systemSymbolName: forward ? "chevron.forward" : "chevron.backward",
                                   accessibilityDescription: name)
            button.imagePosition = .imageOnly
            button.setAccessibilityLabel(name)
            button.toolTip = forward ? "Forward (⌘])" : "Back (⌘[)"
            button.target = self
            button.action = forward ? #selector(visitNext(_:)) : #selector(visitPrevious(_:))
            button.current = { [weak self, weak button] in
                guard let self, let button, !button.isHidden, button.isEnabled, palette.isHidden,
                      let window, let packet = model.packet,
                      let key = packet.overview?.visits?.target(forward: forward) else { return nil }
                let rect = window.convertToScreen(button.convert(button.bounds, to: nil))
                return .init(epoch: packet.epoch, frame: packet.frame, key: String(key), label: name, bounds: rect, area: nil)
            }
            addSubview(button)
        }
        for button in [showStart, dismissResult] {
            button.current = { [weak self, weak button] in
                guard let self, let button, active, !button.isHidden, button.isEnabled, palette.isHidden,
                      let window, let packet = model.packet, let delivery = packet.overview?.delivery else { return nil }
                let rect = window.convertToScreen(button.convert(button.bounds, to: nil))
                return .init(epoch: packet.epoch, frame: packet.frame, key: delivery.session,
                             label: delivery.title, bounds: rect, area: nil)
            }
        }
        for field in [result, advice] {
            field.lineBreakMode = .byTruncatingTail
            field.maximumNumberOfLines = 1
        }
        advice.textColor = .secondaryLabelColor
        unread.isHidden = true
        action.current = { [weak self] in
            guard let self, active, palette.isHidden, action.isEnabled, let window, let packet = model.packet else { return nil }
            let rect = window.convertToScreen(action.convert(action.bounds, to: nil))
            return .init(epoch: packet.epoch, frame: packet.frame, key: packet.overview?.review?.key,
                         label: action.title, bounds: rect, area: reviewing == nil ? nil : reviewArea)
        }
        itemPicker.isHidden = true
        respond.isHidden = true
        steer.isHidden = true
        resolve.isHidden = true
        cancel.isHidden = true
        answers.isHidden = true
        answers.emphasis = .outlined
        answers.target = self
        answers.current = { [weak self] in
            guard let self, active, palette.isHidden, answers.isEnabled, !answers.isHidden, let window,
                  let packet = model.packet, let panel = packet.overview?.review else { return nil }
            let rect = window.convertToScreen(answers.convert(answers.bounds, to: nil))
            return .init(epoch: packet.epoch, frame: packet.frame, key: panel.key, label: answers.title,
                         bounds: rect, area: nil)
        }
        answers.action = #selector(chooseAnswer)
        answers.setAccessibilityLabel("Choose an answer")
        section.target = self
        section.action = #selector(chooseRoute)
        section.setAccessibilityLabel("Go to")
        emptyList.textColor = .vaporDetail
        emptyList.alignment = .center
        status.textColor = .vaporDetail
        toolbar.setAccessibilityElement(true)
        toolbar.setAccessibilityRole(.group)
        toolbar.setAccessibilityLabel("Pages")
        toolbar.navigate = { [weak self] page in self?.changePage(page) }
        for label in [info, status] {
            label.maximumNumberOfLines = 1
            label.lineBreakMode = .byTruncatingMiddle
            label.isSelectable = true
        }
        balances.orientation = .horizontal
        balances.distribution = .fillEqually
        balances.spacing = 18
        balances.alignment = .top
        balances.setAccessibilityLabel("Weekly usage remaining")
        for item: NSView in [sidebar, emptyList, clearButton, divider, collapse, balances, findBar, transcript, compose, search, filterButton, section, destination,
                            toolbar, smaller, larger, density,
                            result, advice, showStart, dismissResult,
                            open, back, action, info, status, cancel, answers, respond, itemPicker, steer, resolve, unread] { addSubview(item) }
        palette.picked = { [weak self] source, choice in self?.pick(source, choice) }
        palette.changed = { [weak self] in
            guard let self else { return }
            if !palette.isHidden && reviewing != nil {
                action.isEnabled = false
                exposure = nil
            }
            reportVisible()
        }
        addSubview(palette)
        model.render = { [weak self] in self?.refresh() }
        model.onConnect = { [weak self] in self?.connected() }
        model.onNotice = { [weak self] in
            guard let self, active, !hasComposition, palette.isHidden, model.canChooseSession,
                  model.canRefreshEditor, window?.attachedSheet == nil else { return }
            showReader()
        }
        for name in [NSWindow.didBecomeKeyNotification, NSWindow.didResignKeyNotification,
                     NSWindow.didChangeOcclusionStateNotification, NSWindow.didMiniaturizeNotification,
                     NSWindow.didDeminiaturizeNotification] {
            NotificationCenter.default.addObserver(self, selector: #selector(visibilityChanged(_:)), name: name, object: nil)
        }
    }

    required init?(coder: NSCoder) { return nil }
    deinit { NotificationCenter.default.removeObserver(self) }

    func attach(_ active: Bool) {
        attached = active
        if !active {
            pendingNotice = nil
            reference?.window.close()
        }
        sendVisibility()
    }

    func receive(_ data: Data?) {
        if let data {
            model.receive(data, composing: editor.hasMarkedText())
            openPendingNotice()
        } else { disconnect() }
    }

    func revealNotice(_ payload: NotificationPayload?) {
        pendingNotice = payload.map { ($0, ProcessInfo.processInfo.systemUptime + 5) }
        openPendingNotice()
    }

    private func openPendingNotice() {
        guard let notice = pendingNotice else { return }
        guard attached, notice.until >= ProcessInfo.processInfo.systemUptime, model.preparingWindow,
              !hasComposition, palette.isHidden, window?.attachedSheet == nil,
              !defaults.bool(forKey: "VaporShowTerminal") else {
            pendingNotice = nil
            return
        }
        guard active, model.readyForNotice else { return }
        pendingNotice = nil
        model.showNotice(notice.payload)
    }

    func disconnect() {
        pendingNotice = nil
        clearReference()
        palette.dismiss(restore: false)
        resetReader()
        lastActive = nil
        receipt = nil
        lastWidth = 0
        model.detach(recover: model.unsaved || editor.hasMarkedText())
        if model.refused { keepDraft() } else { onPresentation?(false) }
    }

    private func keepDraft() {
        onPresentation?(true)
        editor.isEditable = false
        editor.isSelectable = true
        info.stringValue = "Unsaved. Copy the draft before restoring."
        info.toolTip = info.stringValue
        info.textColor = .systemRed
        action.title = "Restore saved draft"
        action.setAccessibilityLabel(action.title)
        action.isEnabled = true
        open.isEnabled = false
        section.isEnabled = false
        itemPicker.isEnabled = false
        respond.isEnabled = false
        steer.isEnabled = false
        resolve.isEnabled = false
        destination.isEnabled = false
        search.isEnabled = false
        filterButton.isEnabled = false
        clearButton.isEnabled = false
    }

    private func connected() {
        lastActive = nil
        sendVisibility()
        if !defaults.bool(forKey: "VaporShowTerminal") { showOverview() }
    }

    @objc private func visibilityChanged(_ note: Notification) {
        if note.object as? NSWindow === window { sendVisibility() }
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        sendVisibility()
    }

    private var active: Bool {
        attached && window?.isKeyWindow == true && window?.isMiniaturized != true
            && window?.occlusionState.contains(.visible) == true
    }

    private func sendVisibility(force: Bool = false) {
        guard model.packet != nil, force || lastActive != active else { return }
        lastActive = active
        receipt = nil
        exposure = nil
        if !active {
            pendingNotice = nil
            palette.dismiss()
        }
        if !active, reviewing != nil { action.isEnabled = false }
        model.request(["op": "visible", "active": active])
        if active { reportVisible() }
    }

    func showOverview() {
        guard !hasComposition else { return }
        defaults.set(false, forKey: "VaporShowTerminal")
        requestMetrics("overview")
    }

    private func requestMetrics(_ op: String = "resize") {
        guard model.packet != nil else { return }
        lastWidth = max(1, Int(bounds.width.rounded()))
        model.request(["op": op, "width": lastWidth, "zoom": zoom, "compact": compact])
    }

    func setZoom(_ value: Int) {
        zoom = min(max(value, 100), 200)
        defaults.set(zoom, forKey: "VaporTextZoom")
        requestMetrics()
    }

    @objc func decrease() { setZoom(zoom - 10) }
    @objc func increase() { setZoom(zoom + 10) }

    @objc private func toggleDensity() {
        compact.toggle()
        defaults.set(!compact, forKey: "VaporComfortableRows")
        requestMetrics()
    }

    private func changeDocument(replying: Bool) {
        guard !hasComposition, model.compose(replying: replying, text: editor.string,
                                           selection: editor.selectedRange()) else { NSSound.beep(); return }
    }

    @objc private func beginReply() { changeDocument(replying: true) }

    @objc private func reviewPending() {
        guard !hasComposition, palette.isHidden, resolve.isEnabled else { return }
        model.checkReply(text: editor.string, reviewChange: true)
    }

    @objc private func reviewSteer() {
        guard !hasComposition else { NSSound.beep(); return }
        model.reviewReply(text: editor.string, steer: true)
    }

    @objc private func terminal() {
        if document != nil { handOff("resume"); return }
        if let panel = model.packet?.overview?.review {
            handOff(panel.defaults == true ? "resume" : (panel.question ? "requests" : "prompt"))
            return
        }
        let route = model.packet?.overview?.controls?.terminal ?? "resume"
        if route == "resume" { defaults.set(true, forKey: "VaporShowTerminal") }
        // A selected reader can sit behind a focused new-session draft.
        // Continue that draft in the terminal with the same selection.
        if window?.firstResponder === editor, editor.isEditable, !editor.string.isEmpty,
           model.packet?.overview?.connected == true {
            handOff("prompt")
            return
        }
        handOff(route)
    }

    @objc func review() {
        guard palette.isHidden, action.stillCurrent else { return }
        if model.refused {
            model.restore()
            if model.packet == nil { onPresentation?(false) }
            return
        }
        guard !hasComposition else { NSSound.beep(); return }
        if let packet = model.packet, let panel = packet.overview?.review {
            if panel.editing {
                model.previewAnswer(editor.string)
                return
            }
            guard panel.ready, exposure?.0 == packet.frame, let area = reviewArea, exposure?.1 == area,
                  active, panel.through == area.height else { return }
            model.confirmReview()
        } else if let view = model.packet?.overview {
            if view.draft.reply != nil {
                if view.conversation?.pending != nil {
                    model.checkReply(text: editor.string, reviewChange: false)
                } else {
                    model.reviewReply(text: editor.string, steer: false)
                }
                return
            }
            switch view.controls?.action ?? (view.launch == true ? 2 : 1) {
            case 1: handOff("prompt")
            case 2: model.beginReview(prompt: true, text: editor.string)
            case 3: model.beginReview(prompt: false, text: editor.string)
            case 4: handOff("requests")
            default: break
            }
        }
    }

    @objc private func cancelReview() {
        guard !hasComposition, !model.switching else { return }
        model.cancelReview()
    }

    private typealias Choice = DesktopPalette.Choice

    private func offer(_ title: String, _ choices: [Choice], _ packet: DesktopPacket) {
        guard !hasComposition, !model.refused, !model.switching else { return }
        let panel = packet.overview?.review
        let source = DesktopPalette.Source(epoch: packet.epoch, frame: packet.frame, question: panel?.key,
                                           checked: panel?.checked, written: panel?.written)
        palette.show(title, choices: choices, from: source, size: style[2])
    }

    private func pick(_ source: DesktopPalette.Source, _ choice: Choice) {
        guard source.matches(model.packet), !hasComposition, !model.refused, !model.switching else { return }
        switch choice.target {
        case let .section(page):
            if model.browse(frame: source.frame, page: page) { showReader() }
        case .reference:
            pinReader(nil)
        case let .travel(forward):
            travel(forward: forward)
        case let .session(id):
            if model.readSession(epoch: source.epoch, frame: source.frame, id: id) { showReader() }
        case let .request(index):
            if model.selectRequest(epoch: source.epoch, frame: source.frame, index: index) { showReader() }
        case let .worker(index):
            if model.inspectWorker(epoch: source.epoch, frame: source.frame, index: index) { showReader() }
        case let .filter(index):
            model.filter(epoch: source.epoch, frame: source.frame, section: index)
        case let .destination(index):
            if model.pick(frame: source.frame, index: index) { window?.makeFirstResponder(editor) }
        case .all:
            if model.canRefreshEditor { handOff("prompt") }
        case let .answer(index):
            guard let panel = model.packet?.overview?.review, panel.options.indices.contains(index),
                  panel.options[index] == choice.title else { return }
            action.isEnabled = false
            model.choose(index)
        }
    }

    @objc func chooseAnswer() {
        guard !updating, !hasComposition, answers.stillCurrent, let packet = model.packet,
              let view = packet.overview, let panel = view.review, !panel.editing else { return }
        if let index = panel.address {
            guard answers.isEnabled, !answers.isHidden, !model.switching,
                  view.reader.indices.contains(index),
                  reader.copyAddress(at: index, matching: view.reader[index].text) else { return }
            info.stringValue = "Link copied"
            if let window {
                NSAccessibility.post(element: window, notification: .announcementRequested,
                                     userInfo: [.announcement: "Link copied",
                                                .priority: NSAccessibilityPriorityLevel.medium.rawValue])
            }
            return
        }
        if panel.options.isEmpty && panel.written == true {
            model.choose(0)
            return
        }
        let choices = panel.options.enumerated().map { index, label in
            let selected = panel.checked.contains(index)
            let detail = panel.multiple == true ? (selected ? "Remove" : "Select") : "Option \(index + 1)"
            return Choice(title: label, group: detail, selected: selected, target: .answer(index))
        }
        let title = panel.permission == true ? "Choose a decision" : (panel.multiple == true ? "Change answers" : "Choose an answer")
        offer(panel.defaults == true ? "Change a default" : title, choices, packet)
    }

    private func handOff(_ route: String) {
        guard !hasComposition, !model.refused else { NSSound.beep(); return }
        model.terminal(route: route, text: editor.string, selection: editor.selectedRange())
    }

    @objc private func chooseDestination() {
        guard model.canRefreshEditor, let packet = model.packet,
              let items = packet.overview?.destinations, !items.isEmpty else { return }
        var choices = items.enumerated().map { index, option in
            Choice(title: option.label, group: option.group, selected: option.selected, target: .destination(index))
        }
        choices.append(Choice(title: "All choices in terminal", group: "", selected: false, target: .all))
        offer("Prompt settings", choices, packet)
    }

    @objc func clearResults() {
        guard !hasComposition, model.canChooseSession, let packet = model.packet,
              let view = packet.overview, view.rows.isEmpty else { return }
        if (view.filter ?? 0) != 0 {
            model.filter(epoch: packet.epoch, frame: packet.frame, section: 0)
        } else if !view.query.isEmpty, search.stringValue == view.query {
            search.stringValue = ""
            model.request(["op": "search", "query": ""])
        }
    }

    @objc func filterSessions(_ sender: Any?) {
        guard !hasComposition, model.canChooseSession, let packet = model.packet,
              let view = packet.overview, let filters = view.filters else { return }
        if filterButton.isHidden { focusSearch() }
        offer("Filter sessions", filters.map { item in
            Choice(title: item.label, group: String(item.count), selected: view.filter == item.index, target: .filter(item.index))
        }, packet)
    }

    private func workerChoices(_ packet: DesktopPacket) -> [Choice] {
        (packet.overview?.workers ?? []).enumerated().map { index, entry in
            Choice(title: entry.label, group: "Worker", selected: false, target: .worker(index))
        }
    }

    private func requestChoices(_ packet: DesktopPacket) -> [Choice] {
        (packet.overview?.requests ?? []).enumerated().map { index, entry in
            Choice(title: entry.label, group: "Request", selected: entry.selected, target: .request(index))
        }
    }

    @objc private func chooseItem() {
        guard !hasComposition, let packet = model.packet, let view = packet.overview else { return }
        if view.requests?.isEmpty == false {
            offer("Requests", requestChoices(packet), packet)
            return
        }
        if view.worker != nil {
            if model.browse(frame: packet.frame, page: 4) { showReader() }
            return
        }
        offer("Mission workers", workerChoices(packet), packet)
    }

    @objc private func chooseRoute() {
        if document != nil { changeDocument(replying: false); return }
        guard let packet = model.packet, let controls = packet.overview?.controls else { return }
        let pages = controls.choices.map { entry in
            let returning = entry.page == 4 && packet.overview?.worker != nil
            return Choice(title: returning ? "Back to Missions" : entry.label, group: "",
                          selected: !returning && controls.page == entry.page, target: .section(entry.page))
        }
        var choices = pages + requestChoices(packet) + workerChoices(packet)
        for forward in [false, true] where model.canTravel(forward: forward) {
            choices.append(Choice(title: forward ? "Forward" : "Back", group: forward ? "Reading · ⌘]" : "Reading · ⌘[",
                                  selected: false, target: .travel(forward: forward)))
        }
        if canPinReader {
            choices.append(Choice(title: reference == nil ? "Open Reference Copy" : "Replace Reference Copy",
                                  group: "Read only · ⇧⌘P", selected: false, target: .reference))
        }
        if model.canChooseSession, let view = packet.overview, view.connected {
            choices += view.rows.map { row in
                Choice(title: row.title, group: "Session · \(row.client) · \(row.folder)",
                       selected: false, target: .session(row.id))
            }
        }
        offer("Go to", choices, packet)
    }

    @objc private func openStart() {
        guard showStart.stillCurrent, !hasComposition, palette.isHidden, !model.resizing,
              let packet = model.packet, let delivery = packet.overview?.delivery,
              !delivery.waiting, !delivery.problem, let id = delivery.session,
              model.readSession(epoch: packet.epoch, frame: packet.frame, id: id) else { return }
        showReader()
    }

    @objc private func clearResult() {
        guard dismissResult.stillCurrent, !hasComposition, palette.isHidden, let packet = model.packet else { return }
        model.dismissDelivery(epoch: packet.epoch, frame: packet.frame)
    }

    private func showReader() {
        narrowReader = true
        needsLayout = true
        layoutSubtreeIfNeeded()
        window?.makeFirstResponder(reader)
    }

    private var canSplit: Bool { style[6] > 0 && reviewing == nil && document == nil }
    private func boundedWidth(_ width: CGFloat) -> CGFloat {
        min(max(250, width), max(250, bounds.width - 440)).rounded()
    }

    func resizeSidebar(to width: CGFloat?) {
        guard canSplit, !collapsed else { return }
        preferredWidth = width.map(boundedWidth)
        needsLayout = true
        layoutSubtreeIfNeeded()
    }

    @objc func narrowerSidebar(_ sender: Any?) { resizeSidebar(to: divider.frame.maxX - 40) }
    @objc func widerSidebar(_ sender: Any?) { resizeSidebar(to: divider.frame.maxX + 40) }
    @objc func resetSidebar(_ sender: Any?) { resizeSidebar(to: nil) }

    @objc func toggleSessions(_ sender: Any?) {
        guard canSplit, !hasComposition else { return }
        if collapsed { showList(); return }
        let focus = window?.firstResponder
        let inList = focus === table || focus === search || search.currentEditor() != nil
        collapsed = true
        narrowReader = true
        needsLayout = true
        layoutSubtreeIfNeeded()
        if inList { window?.makeFirstResponder(reader) }
    }

    @objc func showList() {
        collapsed = false
        narrowReader = false
        if style[6] == 0 { table.deselectAll(nil) }
        needsLayout = true
        layoutSubtreeIfNeeded()
        window?.makeFirstResponder(table)
    }

    func insertReviewedPaths(_ paths: DesktopPaths) {
        sendVisibility(force: true)
        editor.insertPlainText(paths.text)
    }

    @objc func choosePage(_ sender: Any?) { if section.isEnabled { chooseRoute() } }
    @objc func chooseTarget(_ sender: Any?) { if destination.isEnabled { chooseDestination() } }
    @objc func replyToSelection(_ sender: Any?) { if respond.isEnabled { beginReply() } }
    @objc func returnToPrompt(_ sender: Any?) { if document != nil { changeDocument(replying: false) } }

    /// A shortcut may open review, never confirm it, including on key repeat.
    @objc func previewDraft(_ sender: Any?) {
        guard action.isEnabled, !model.refused, !hasComposition,
              let view = model.packet?.overview else { return }
        if view.review?.editing == true {
            model.previewAnswer(editor.string)
        } else if reviewing != nil { return }
        else if document != nil {
            model.reviewReply(text: editor.string, steer: false)
        } else if view.launch == true {
            model.beginReview(prompt: true, text: editor.string)
        }
    }

    private var currentBlock: DesktopReader.Block? {
        guard window?.firstResponder === reader, !reader.isHiddenOrHasHiddenAncestor,
              reader.selectedRange().length > 0 else { return nil }
        return reader.block(containing: reader.selectedRange())
    }

    @objc func copyTextBlock(_ sender: Any?) {
        if let block = currentBlock { reader.copyBlock(block) }
    }

    private var canPinReader: Bool {
        model.canPin && referenceSource != nil && !reader.isHiddenOrHasHiddenAncestor && !hasComposition
    }

    @objc func pinReader(_ sender: Any?) {
        guard canPinReader, palette.isHidden else { return }
        model.pin()
    }

    private func clearReference() {
        reference?.retire()
        reference = nil
        referenceSource = nil
    }

    private func showReference(_ packet: DesktopPacket) {
        guard packet.epoch == readerEpoch, let info = packet.overview?.reference else {
            if reference != nil || packet.epoch != readerEpoch { clearReference() }
            return
        }
        if let reference, reference.source == info.source && reference.session == info.session {
            reference.update(info)
            return
        }
        // Copy only the last displayed frame, before drawing the next one.
        let same = referenceSource?.frame == info.source && referenceSource?.session == info.session
        clearReference()
        guard same, !reader.isHiddenOrHasHiddenAncestor else {
            model.unpin(info.source)
            return
        }
        let copy = DesktopReference(info, copying: reader, beside: window)
        reference = copy
        copy.dismissed = { [weak self, weak copy] in
            guard let self, let copy, reference === copy else { return }
            reference = nil
            model.unpin(copy.source)
        }
        copy.present()
    }

    @objc func findSessions(_ sender: Any?) { focusSearch() }
    @objc func findInReader(_ sender: Any?) {
        guard !isHidden, model.packet?.overview != nil, !hasComposition, !reader.string.isEmpty else { return }
        showReader()
        findBar.open()
    }
    @objc func findNext(_ sender: Any?) { findBar.move() }
    @objc func findPrevious(_ sender: Any?) { findBar.move(backwards: true) }
    @objc func focusPrompt(_ sender: Any?) {
        guard !hasComposition, editor.isEditable else { return }
        window?.makeFirstResponder(editor)
    }
    @objc func enlargeText(_ sender: Any?) { increase() }
    @objc func shrinkText(_ sender: Any?) { decrease() }
    @objc func actualSize(_ sender: Any?) { setZoom(100) }
    @objc func changeDensity(_ sender: Any?) { toggleDensity() }
    @objc func showTerminal(_ sender: Any?) { terminal() }

    private func travel(forward: Bool) {
        guard !isHidden, !hasComposition, palette.isHidden, model.travel(forward: forward) else { return }
        showReader()
    }

    @objc func visitPrevious(_ sender: Any?) {
        if previousPage.stillCurrent { travel(forward: false) }
    }

    @objc func visitNext(_ sender: Any?) {
        if nextPage.stillCurrent { travel(forward: true) }
    }

    private func changePage(_ page: Int) {
        guard !hasComposition, palette.isHidden, model.canChooseSession, let packet = model.packet,
              model.browse(frame: packet.frame, page: page) else { return }
        showReader()
    }

    @objc func showSummary(_ sender: Any?) {
        guard !hasComposition, let packet = model.packet else { return }
        if packet.overview?.controls != nil {
            guard model.browse(frame: packet.frame, page: 0) else { return }
        } else if packet.overview?.selected != nil {
            model.request(["op": "read", "frame": packet.frame, "session": NSNull()])
        }
        showReader()
    }

    override func accessibilityChildren() -> [Any]? {
        if !palette.isHidden { return [palette] }
        return super.accessibilityChildren()
    }

    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        guard !isHidden, palette.isHidden, !hasComposition, model.packet?.overview != nil else { return false }
        switch menuItem.action {
        case #selector(enlargeText(_:)): return zoom < 200
        case #selector(shrinkText(_:)): return zoom > 100
        case #selector(actualSize(_:)): return zoom != 100
        case #selector(copyTextBlock(_:)): return currentBlock != nil
        case #selector(focusPrompt(_:)): return editor.isEditable
        case #selector(insertPaths(_:)): return canInsertPaths
        case #selector(choosePage(_:)): return reviewing == nil && document == nil && section.isEnabled
        case #selector(chooseTarget(_:)): return !destination.isHidden && destination.isEnabled
        case #selector(replyToSelection(_:)): return !respond.isHidden && respond.isEnabled
        case #selector(returnToPrompt(_:)): return reviewing == nil && document != nil && section.isEnabled
        case #selector(previewDraft(_:)):
            return action.isEnabled && !model.refused && (answering != nil ||
                (reviewing == nil && (document != nil || model.packet?.overview?.launch == true)))
        case #selector(changeDensity(_:)): menuItem.state = compact ? .on : .off
        case #selector(showTerminal(_:)): return !model.refused
        case #selector(showSummary(_:)): return document == nil && reviewing == nil && model.packet?.overview?.connected == true
        case #selector(visitPrevious(_:)): return model.canTravel(forward: false)
        case #selector(visitNext(_:)): return model.canTravel(forward: true)
        case #selector(pinReader(_:)):
            menuItem.title = reference == nil ? "Open Reference Copy" : "Replace Reference Copy"
            return canPinReader
        case #selector(findInReader(_:)): return !reader.string.isEmpty
        case #selector(findNext(_:)), #selector(findPrevious(_:)):
            return !findBar.isHidden && !findBar.field.stringValue.isEmpty
        case #selector(findSessions(_:)): return document == nil && reviewing == nil
        case #selector(filterSessions(_:)): return model.canChooseSession && model.packet?.overview?.filters != nil
        case #selector(toggleSessions(_:)):
            menuItem.title = collapsed ? "Show Sidebar" : "Hide Sidebar"
            return canSplit && !hasComposition
        case #selector(resetSidebar(_:)): return canSplit && !collapsed && preferredWidth != nil
        case #selector(narrowerSidebar(_:)): return canSplit && !collapsed && divider.frame.maxX > 250
        case #selector(widerSidebar(_:)): return canSplit && !collapsed && divider.frame.maxX < bounds.width - 440
        default: break
        }
        return true
    }

    func focusSearch() {
        guard document == nil, reviewing == nil, !hasComposition else { return }
        collapsed = false
        narrowReader = false
        if style[6] == 0 { table.deselectAll(nil) }
        needsLayout = true
        layoutSubtreeIfNeeded()
        window?.makeFirstResponder(search)
        search.selectText(nil)
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        if !palette.isHidden {
            return palette.handle(event) || super.performKeyEquivalent(with: event)
        }
        if !isHidden, !findBar.isHidden, flags.isEmpty, event.keyCode == 53, !hasComposition {
            findBar.close(returnFocus: true)
            return true
        }
        if !isHidden, reviewing != nil, flags.isEmpty, event.keyCode == 53, !hasComposition {
            cancelReview()
            return true
        }
        guard !isHidden, !hasComposition, flags == [.command] || flags == [.command, .shift] ||
                (flags == [.command, .option] && event.charactersIgnoringModifiers == "0") else {
            return super.performKeyEquivalent(with: event)
        }
        switch event.charactersIgnoringModifiers?.lowercased() {
        case "[", "]":
            let forward = event.charactersIgnoringModifiers == "]"
            guard flags == [.command], model.canTravel(forward: forward) else {
                return super.performKeyEquivalent(with: event)
            }
            if !event.isARepeat { travel(forward: forward) }
        case "p" where flags.contains(.shift): pinReader(nil)
        case "f" where flags.contains(.shift): findInReader(nil)
        case "g" where !findBar.isHidden: findBar.move(backwards: flags.contains(.shift))
        case "f": focusSearch()
        case "l": focusPrompt(nil)
        case "+", "=": increase()
        case "-": decrease()
        case "0" where event.modifierFlags.contains(.option): setZoom(100)
        default: return super.performKeyEquivalent(with: event)
        }
        return true
    }

    private func promptHeight(width: CGFloat, height: CGFloat) -> CGFloat {
        guard let limits = model.packet?.overview?.composer else {
            return height < 430 ? 53 : min(height * 0.31, 162) - 44
        }
        let cap = min(CGFloat(limits[1]), floor(height * (height < 430 ? 0.23 : 0.32)))
        let base = min(CGFloat(limits[0]), cap)
        guard let storage = editor.textStorage, storage.length > 0 else { return base }
        // Avoid measuring an entire long paste to decide if it needs a scrollbar.
        guard storage.length < 8192, let container = editor.textContainer,
              let manager = editor.layoutManager else { return cap }
        if compose.frame.width != width {
            compose.setFrameSize(NSSize(width: width, height: max(1, compose.frame.height)))
        }
        manager.ensureLayout(forBoundingRect: NSRect(x: 0, y: 0, width: width, height: cap), in: container)
        let end = max(manager.usedRect(for: container).maxY, manager.extraLineFragmentUsedRect.maxY)
        return min(cap, max(base, ceil(end + 2 * editor.textContainerInset.height + 2)))
    }

    override func layout() {
        super.layout()
        guard !isHidden, bounds.width > 0, bounds.height > 0 else { return }
        palette.frame = bounds
        let w = bounds.width, h = bounds.height
        let panel = model.packet?.overview?.review
        let reviewing = panel != nil
        let writing = panel?.editing == true
        let replying = document != nil
        // Home supplies all three local choices in the same snapshot.
        // The fallback keeps an earlier v1 host usable during an update.
        let panes = model.packet?.overview?.layout?.panes(collapsed: collapsed, reading: narrowReader)
        let split = panes.map { $0.list && $0.reader } ?? (canSplit && !collapsed)
        let side = boundedWidth(preferredWidth ?? min(w * 0.46, style[6]))
        let pad = max(8, style[5])
        let header: CGFloat = 42
        let top = header + layoutDelivery(y: header, width: w, pad: pad)
        let hasChoices = !writing && (panel?.options.isEmpty == false || panel?.written == true || panel?.address != nil)
        let contentWidth = split ? w-side : w
        let inset = NSSize(width: 10, height: h < 430 ? 3 : 8)
        if editor.textContainerInset != inset { editor.textContainerInset = inset }
        let editorWidth = max(1, contentWidth - 2 * pad)
        let composeHeight: CGFloat = reviewing && !writing ? 0 : promptHeight(width: editorWidth, height: h)
        let sectionWidth: CGFloat = replying ? 114 : 85
        let narrowLabel = contentWidth - pad - sectionWidth - (replying || model.packet?.overview?.destinations?.isEmpty == false ? 94 : 0) - 175
        let extraLine: CGFloat = !reviewing && info.intrinsicContentSize.width > narrowLabel
            ? max(23, ceil(info.intrinsicContentSize.height) + 4) : 0
        let footer: CGFloat = reviewing ? (hasChoices ? 82 : 44 + composeHeight) : composeHeight + 44 + extraLine
        let origin = split ? side : 0
        let listOnly = panes.map { !$0.reader } ?? (!split && !narrowReader && !reviewing && !replying)
        let showList = panes?.list ?? (split || listOnly)
        divider.isHidden = !split
        collapse.isHidden = !split
        sidebar.isHidden = !showList
        transcript.isHidden = listOnly
        if listOnly { findBar.close() }
        search.isHidden = !showList
        filterButton.isHidden = !showList || model.packet?.overview?.filters == nil
        back.isHidden = !(panes?.back ?? (!showList && !reviewing && !replying))
        compose.isHidden = !(panes?.editor ?? !reviewing)
        section.isHidden = reviewing
        let canPick = !reviewing && model.packet?.overview?.destinations?.isEmpty == false
        destination.isHidden = !canPick
        cancel.isHidden = !reviewing || panel?.saving == true
        cancel.title = panel?.address != nil ? "Done" : (panel?.defaults == true ? "Later" : "Cancel")
        cancel.toolTip = panel?.address != nil ? "Return to the reader" :
            (panel?.defaults == true ? "Return to the prompt without saving" : "Cancel review")
        cancel.setAccessibilityLabel(cancel.title)
        cancel.setAccessibilityHelp(cancel.toolTip)
        unread.isHidden = writing || panel?.complete != false
        let canReply = panes?.reply ?? (!listOnly && !reviewing && model.packet?.overview?.conversation?.enter == true)
        let canSteer = !reviewing && model.packet?.overview?.conversation?.steer == true
        respond.isHidden = !canReply
        steer.isHidden = !canSteer
        resolve.isHidden = !replying || reviewing || canSteer || model.packet?.overview?.conversation?.pending?.change == nil
        itemPicker.isHidden = panes?.showsPicker != true
        density.isHidden = !(panes?.density ?? (!reviewing && !canReply && !replying))
        answers.isHidden = !hasChoices
        let lineup = (split ? side : w - 270) - 2 * pad
        let space: CGFloat = split ? 42 : 0
        collapse.frame = NSRect(x: pad, y: 7, width: 39, height: 28)
        let filterWidth: CGFloat = filterButton.isHidden ? 0 : 38
        search.frame = NSRect(x: pad + space, y: 8, width: max(90, lineup - space - filterWidth), height: 26)
        filterButton.frame = NSRect(x: search.frame.maxX + 3, y: 7, width: 35, height: 28)
        back.frame = NSRect(x: pad, y: 7, width: 96, height: 28)
        open.frame = NSRect(x: w-89, y: 7, width: 82, height: 28)
        density.frame = NSRect(x: w-190, y: 7, width: 98, height: 28)
        respond.frame = density.frame
        itemPicker.frame = density.frame
        larger.frame = NSRect(x: w-230, y: 7, width: 39, height: 28)
        smaller.frame = NSRect(x: w-270, y: 7, width: 39, height: 28)
        status.isHidden = !split && !reviewing && !replying
        status.frame = NSRect(x: origin+14, y: 11, width: max(0, w-origin-288), height: 23)
        let first = split ? status.frame.minX + ceil(status.intrinsicContentSize.width) + 14 : back.frame.maxX + 12
        let last = smaller.frame.minX - 12
        let size = toolbar.intrinsicContentSize
        toolbar.isHidden = toolbar.buttons.isEmpty || size.width <= 0 || size.width > last - first ||
            reviewing || replying || (!split && back.isHidden)
        if !toolbar.isHidden {
            toolbar.frame = NSRect(x: floor(last - size.width), y: floor((header - size.height) / 2),
                                   width: size.width, height: size.height)
            if split { status.frame.size.width = max(0, toolbar.frame.minX - status.frame.minX - 8) }
        }
        // Keep the primary page shortcuts and the status readable. On a
        // narrow window both directions stay in View and Go to.
        let edge = toolbar.isHidden ? last : toolbar.frame.minX - 6
        let room = (split || !back.isHidden) && edge - first >= 70
        let visits = model.packet?.overview?.visits
        let hidden = !room || reviewing || replying || visits == nil
        previousPage.isHidden = hidden
        nextPage.isHidden = hidden
        if !hidden {
            previousPage.frame = NSRect(x: floor(edge) - 68, y: 7, width: 33, height: 28)
            nextPage.frame = NSRect(x: floor(edge) - 34, y: 7, width: 33, height: 28)
            if split { status.frame.size.width = max(0, previousPage.frame.minX - status.frame.minX - 8) }
        }
        sidebar.frame = NSRect(x: 0, y: top, width: split ? side - 7 : w,
                               height: max(1, h-top-(split ? 0 : footer)))
        emptyList.isHidden = !showList || !rows.isEmpty || reviewing || replying
        emptyList.frame = NSRect(x: pad, y: top + 15, width: max(1, sidebar.frame.width - 2 * pad), height: 23)
        clearButton.isHidden = emptyList.isHidden || (listQuery.isEmpty && listFilter == 0) || sidebar.frame.height < 77
        clearButton.frame = NSRect(x: sidebar.frame.midX - 76, y: top + 41, width: 152, height: 29)
        divider.frame = NSRect(x: side - 7, y: top, width: 7, height: sidebar.frame.height)
        if table.tableColumns.first?.width != sidebar.contentSize.width, sidebar.contentSize.width > 0 {
            table.sizeLastColumnToFit()
        }
        let findHeight: CGFloat = findBar.isHidden ? 0 : 36
        let bar: CGFloat = readings.isEmpty || !(panes?.balances ?? split) || (findHeight > 0 && h < 450) ? 0 : ceil(3.2 * style[3] + 30)
        balances.isHidden = bar == 0
        balances.frame = NSRect(x: origin+18, y: top+9, width: max(1, contentWidth-36), height: max(0, bar-9))
        findBar.frame = NSRect(x: origin, y: top+bar, width: contentWidth, height: findHeight)
        transcript.frame = NSRect(x: origin, y: top+bar+findHeight, width: contentWidth, height: max(1,h-top-bar-findHeight-footer))
        if !reviewing || writing {
            compose.frame = NSRect(x: origin+pad, y: h-footer+4, width: editorWidth, height: composeHeight)
        }
        section.frame = NSRect(x: origin+pad, y: h-36, width: sectionWidth, height: 30)
        action.frame = NSRect(x: w-165, y: h-36, width: 158, height: 30)
        destination.frame = NSRect(x: section.frame.maxX+2, y: h-36, width: 92, height: 30)
        steer.frame = destination.frame
        resolve.frame = destination.frame
        let labelX = (canPick || canSteer || !resolve.isHidden ? destination.frame.maxX : section.frame.maxX) + 5
        info.frame = NSRect(x: labelX, y: h-31, width: max(1, action.frame.minX-labelX-5), height: 25)
        info.isHidden = false
        if extraLine > 0 {
            if status.isHidden && listOnly && status.intrinsicContentSize.width <= info.frame.width {
                status.frame = info.frame
                status.isHidden = false
            }
            info.frame = NSRect(x: origin + pad + 2, y: compose.frame.maxY + 3,
                                width: max(1, contentWidth - 2 * pad - 4), height: extraLine)
        }
        if reviewing {
            cancel.frame = section.frame
            unread.frame = NSRect(x: cancel.frame.maxX + 6, y: h-36,
                                  width: min(166, max(1, action.frame.minX - cancel.frame.maxX - 12)), height: 30)
            info.isHidden = !unread.isHidden || info.frame.width < 140
            answers.frame = NSRect(x: pad, y: h-footer+4, width: max(1, w-2*pad), height: 30)
        }
        needsDisplay = true
        if Int(w.rounded()) != lastWidth { requestMetrics() }
        DispatchQueue.main.async { [weak self] in self?.reportVisible() }
    }

    @objc private func visibleBoundsChanged(_ note: Notification) { reportVisible() }

    private var reviewTextBounds: NSRect? {
        guard !transcript.isHidden, !reader.string.isEmpty,
              let manager = reader.layoutManager, let container = reader.textContainer else { return nil }
        manager.ensureLayout(for: container)
        return manager.usedRect(for: container).offsetBy(dx: reader.textContainerOrigin.x,
                                                         dy: reader.textContainerOrigin.y)
    }

    var reviewArea: ReviewArea? {
        guard let bounds = reviewTextBounds else { return nil }
        return ReviewArea(text: bounds, visible: reader.visibleRect)
    }

    @objc func showUnread() {
        guard let panel = model.packet?.overview?.review, !panel.complete,
              let text = reviewTextBounds else { return }
        let overlap = min(32, reader.visibleRect.height / 4)
        let y = max(0, text.minY + CGFloat(panel.through) - overlap)
        let clip = transcript.contentView
        var bounds = clip.bounds
        bounds.origin.y = y
        clip.scroll(to: clip.constrainBoundsRect(bounds).origin)
        transcript.reflectScrolledClipView(clip)
        window?.makeFirstResponder(reader)
        reportVisible()
    }

    private func reportVisible() {
        guard !isHidden, active, !updating, let packet = model.packet, let view = packet.overview,
              view.connected, view.rows == rows else { return }
        if !palette.isHidden {
            if view.review != nil {
                if exposure?.0 != packet.frame || exposure?.1 != nil {
                    exposure = (packet.frame, nil)
                    model.exposeReview(nil)
                }
                action.isEnabled = false
            }
            if receipt?.0 != packet.frame || receipt?.1.isEmpty == false || receipt?.2 != nil || receipt?.3 != nil {
                receipt = (packet.frame, [], nil, nil)
                model.presented(frame: packet.frame, rows: [], reader: nil)
            }
            return
        }
        if view.review?.editing == true {
            // Drafting earns no reading time. Only the separate preview can be sent.
            exposure = nil
        } else if let panel = view.review {
            let area = reviewArea
            if exposure?.0 != packet.frame || exposure?.1 != area {
                exposure = (packet.frame, area)
                model.exposeReview(area)
            }
            action.isEnabled = panel.ready && area?.height == panel.through && !model.switching && !model.refused
            if let area {
                unread.isEnabled = !panel.complete && (area.top > panel.through || area.bottom <= panel.through)
                status.stringValue = panel.complete || panel.saving == true ? panel.instruction :
                    "\(100 * min(panel.through, area.height) / area.height)% shown"
            } else {
                unread.isEnabled = false
                status.stringValue = "Enlarge the window or use Terminal"
            }
            status.toolTip = status.stringValue
            status.setAccessibilityLabel(status.stringValue)
        }
        let range = table.rows(in: table.visibleRect)
        var ids: [String] = []
        if !sidebar.isHidden, range.location != NSNotFound, NSMaxRange(range) <= rows.count {
            ids = rows[range.location..<NSMaxRange(range)].prefix(512).map(\.id)
        }
        let selected = transcript.isHidden ? nil : view.reading
        let request = transcript.isHidden || transcript.visibleRect.isEmpty ? nil : view.reveal
        if let old = receipt, old.0 == packet.frame, old.1 == ids, old.2 == selected, old.3 == request { return }
        receipt = (packet.frame, ids, selected, request)
        model.presented(frame: packet.frame, rows: ids, reader: selected, request: request)
    }

    func controlTextDidChange(_ obj: Notification) {
        guard !updating, let field = obj.object as? NSSearchField,
              (field.currentEditor() as? NSTextView)?.hasMarkedText() != true else { return }
        model.request(["op": "search", "query": field.stringValue])
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy command: Selector) -> Bool {
        guard control === search, !textView.hasMarkedText(), !hasComposition,
              command == #selector(NSResponder.insertNewline(_:)) || command == #selector(NSResponder.moveDown(_:))
        else { return false }
        // Acknowledging the query can precede the history reply that ranks its matches.
        guard model.canChooseSession, let page = model.packet?.overview, page.waiting != true, !rows.isEmpty,
              page.query.utf8.elementsEqual(search.stringValue.utf8) else { return true }
        table.scrollRowToVisible(0)
        if table.selectedRow == 0 {
            tableViewSelectionDidChange(Notification(name: NSTableView.selectionDidChangeNotification, object: table))
        } else {
            table.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)
        }
        if style[6] > 0 {
            window?.makeFirstResponder(command == #selector(NSResponder.moveDown(_:)) ? table : reader)
        }
        return true
    }

    func numberOfRows(in tableView: NSTableView) -> Int { rows.count }

    // A search excerpt must never displace a path that distinguishes two titles.
    func tableView(_ tableView: NSTableView, heightOfRow row: Int) -> CGFloat {
        guard rows.indices.contains(row), !rows[row].inline(compact: compact) else { return style[7] }
        let lines = rows[row].extraContext ? 2 : 1
        return max(style[7], ceil(1.35 * (style[2] + CGFloat(lines) * style[3])) + 6)
    }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        guard rows.indices.contains(row) else { return nil }
        let item = rows[row]
        let name = NSUserInterfaceItemIdentifier("Session")
        let cell = table.makeView(withIdentifier: name, owner: self) as? SessionCell ?? SessionCell(frame: .zero)
        cell.identifier = name
        cell.showState(item.status, size: style[3])
        cell.rule.isHidden = !item.beginsGroup
        cell.dense = item.inline(compact: compact)
        cell.origin.isHidden = !item.extraContext
        cell.origin.font = .systemFont(ofSize: style[3])
        cell.origin.stringValue = item.context ?? ""
        cell.detail.lineBreakMode = item.context != nil && item.excerpt == nil ? .byTruncatingMiddle : .byTruncatingTail
        let title = DesktopPacket.Excerpt(text: item.title, ranges: item.marks ?? [])
        let detail = cell.dense ? item.status : "\(item.client)  ·  \(item.status)"
        let weight: NSFont.Weight = item.attention ? .semibold : .regular
        cell.highlight(title, in: cell.title, font: .systemFont(ofSize: style[2], weight: weight))
        let second = item.excerpt ?? DesktopPacket.Excerpt(text: item.context ?? detail, ranges: [])
        cell.highlight(second, in: cell.detail, font: .systemFont(ofSize: style[3]))
        let description = [item.title, item.status, item.client, item.context, item.excerpt?.text].compactMap { $0 }
        cell.toolTip = (description + [item.folder, item.summary]).joined(separator: "\n")
        cell.setAccessibilityLabel(description.joined(separator: ", "))
        cell.needsLayout = true
        return cell
    }

    func tableViewSelectionDidChange(_ notification: Notification) {
        guard !updating, !hasComposition, model.canChooseSession, let packet = model.packet,
              rows.indices.contains(table.selectedRow) else { return }
        let selected = rows[table.selectedRow].id
        narrowReader = true
        if packet.overview?.showingSession == true, packet.overview?.selected == selected {
            needsLayout = true
            layoutSubtreeIfNeeded()
            if style[6] == 0 { window?.makeFirstResponder(reader) }
            return
        }
        model.request(["op": "read", "frame": packet.frame, "session": selected])
    }

    private func resetReader() {
        referenceSource = nil
        findBar.close()
        previousReader = nil
        readerVisit = 0
        savedPositions.removeAll()
        readerEpoch = nil
    }

    private func layoutDelivery(y: CGFloat, width: CGFloat, pad: CGFloat) -> CGFloat {
        guard !result.isHidden else { return 0 }
        let height = max(30, ceil(result.intrinsicContentSize.height) + 6)
        var trailing = width - pad
        for (button, size) in [(dismissResult, 75.0 as CGFloat), (showStart, 111.0)] where !button.isHidden {
            trailing -= size
            button.frame = NSRect(x: trailing, y: y, width: size, height: height)
            trailing -= 4
        }
        let labelHeight = ceil(result.intrinsicContentSize.height)
        result.frame = NSRect(x: pad, y: y + floor((height-labelHeight)/2),
                              width: max(1, trailing-pad), height: labelHeight)
        if advice.isHidden { return height + 2 }
        let help = ceil(advice.intrinsicContentSize.height)
        advice.frame = NSRect(x: pad, y: y+height, width: width-pad*2, height: help)
        return height + help + 6
    }

    private func showDelivery(_ packet: DesktopPacket) {
        guard let view = packet.overview, let delivery = view.delivery, view.review == nil,
              view.draft.reply == nil else {
            for item in [result, advice, showStart, dismissResult] as [NSView] { item.isHidden = true }
            announced = nil
            return
        }
        let available = model.canChooseSession && !model.resizing && !model.unsaved
        showStart.isHidden = delivery.waiting || delivery.problem || delivery.session == nil
        showStart.isEnabled = available && view.connected
        dismissResult.isHidden = delivery.waiting
        dismissResult.isEnabled = available
        result.isHidden = false
        result.font = .systemFont(ofSize: style[2], weight: .semibold)
        result.stringValue = delivery.title
        result.toolTip = delivery.description
        result.setAccessibilityHelp(delivery.detail)
        advice.isHidden = !delivery.problem
        advice.font = .systemFont(ofSize: style[3])
        advice.stringValue = delivery.detail
        advice.toolTip = delivery.detail
        if announced != delivery.description, active, let window, window.isKeyWindow {
            announced = delivery.description
            NSAccessibility.post(element: window, notification: .announcementRequested,
                                 userInfo: [.announcement: delivery.description,
                                            .priority: NSAccessibilityPriorityLevel.medium.rawValue])
        }
    }

    private func refresh() {
        guard let packet = model.packet else { return }
        showReference(packet)
        if packet.overview == nil {
            palette.dismiss(restore: false)
        } else if let source = palette.source, !source.matches(packet) || model.refused {
            palette.expire()
        }
        if packet.overview == nil || readerEpoch != packet.epoch { resetReader() }
        if packet.overview == nil && model.refused { keepDraft(); return }
        let changed = isHidden == (packet.overview != nil)
        if changed {
            onPresentation?(packet.overview != nil)
            receipt = nil
            if packet.overview == nil {
                DispatchQueue.main.async { [weak self] in
                    self?.window?.displayIfNeeded()
                    self?.sendVisibility(force: true)
                }
            }
        }
        let changedReview = reviewing != packet.overview?.review?.key
        reviewing = packet.overview?.review?.key
        if changedReview { exposure = nil }
        guard let view = packet.overview else { return }
        updating = true
        defer { updating = false }
        let newStyle = view.style.map { CGFloat($0) }
        let reflow = style != newStyle
        style = newStyle
        showDelivery(packet)
        let draft = view.draft
        let changedDocument = document != draft.reply || answering != draft.answer
        let replying = draft.reply != nil
        document = draft.reply
        answering = draft.answer
        let writing = answering != nil
        let buttons = view.conversation
        let filter = view.filter ?? 0
        let filtering = listQuery != view.query || listFilter != filter
        if reflow || rows != view.rows || filtering {
            let top = table.rows(in: table.visibleRect).location
            var position = rows.indices.contains(top)
                ? (rows[top].id, table.visibleRect.minY - table.rect(ofRow: top).minY) : nil
            if filtering {
                if listQuery.isEmpty && listFilter == 0 { unfilteredPosition = position }
                listQuery = view.query
                listFilter = filter
                let cleared = listQuery.isEmpty && listFilter == 0
                position = cleared ? unfilteredPosition : nil
                if cleared { unfilteredPosition = nil }
            }
            rows = view.rows
            table.rowHeight = style[7]
            table.reloadData()
            if let (anchor, offset) = position, let at = rows.firstIndex(where: { $0.id == anchor }) {
                let row = table.rect(ofRow: at)
                let y = row.minY + min(offset, row.height - 1)
                sidebar.contentView.scroll(to: NSPoint(x: 0, y: y))
            } else if filtering && !rows.isEmpty {
                table.scrollRowToVisible(0)
            }
        }
        if style[6] > 0 || narrowReader, view.showingSession, let id = view.selected,
           let index = rows.firstIndex(where: { $0.id == id }) {
            if table.selectedRow != index { table.selectRowIndexes(IndexSet(integer: index), byExtendingSelection: false) }
        } else {
            table.deselectAll(nil)
        }
        search.isEnabled = !model.refused && reviewing == nil && !replying
        if search.currentEditor() == nil && !model.pendingSearch { search.stringValue = view.query }
        filterButton.isEnabled = model.canChooseSession
        clearButton.isEnabled = model.canChooseSession
        clearButton.title = filter == 0 ? "Clear search" : "All statuses"
        clearButton.setAccessibilityLabel(clearButton.title)
        clearButton.toolTip = clearButton.title
        emptyList.font = .systemFont(ofSize: min(style[2], 16))
        emptyList.stringValue = view.waiting == true ? "Searching history…" :
            (filter == 0 && view.query.isEmpty ? "No sessions yet" : "No matching sessions")
        let filterLabel = view.filters?.first(where: { $0.index == filter })?.label ?? "All"
        let symbol = "line.3.horizontal.decrease.circle" + (filter == 0 ? "" : ".fill")
        filterButton.image = NSImage(systemSymbolName: symbol, accessibilityDescription: filterLabel)
        filterButton.contentTintColor = filter == 0 ? nil : .controlAccentColor
        let description = "Filter sessions by status. Showing \(filterLabel), \(rows.count)"
        filterButton.setAccessibilityLabel(description)
        filterButton.toolTip = description + " (⌥⌘F)"
        search.placeholderString = filter == 0 ? "Find sessions" : "Search these sessions"
        let unit = view.query.isEmpty ? (rows.count == 1 ? "session" : "sessions") : (rows.count == 1 ? "match" : "matches")
        var summary = "\(rows.count) \(unit)"
        if !view.query.isEmpty {
            summary += " in \(view.total) " + (view.total == 1 ? "session" : "sessions")
        } else if filter != 0 {
            summary = "\(rows.count) of \(view.total) sessions"
        }
        if filter != 0 { summary += " · " + filterLabel }
        // A background search must not move the navigation controls out
        // from under the pointer. Keep the count in the shorter label.
        let searching = view.waiting == true
        let progress = "\(rows.count) \(unit) in \(view.total) · Searching…"
        status.stringValue = view.connected ? (searching ? progress : summary) : "Offline · Saved view"
        if view.connected {
            if writing { status.stringValue = "Write an answer" }
            else if let panel = view.review { status.stringValue = panel.instruction }
            else if replying { status.stringValue = draft.model }
        }
        let fullStatus = searching && view.connected && !replying && view.review == nil
            ? summary + " · Searching history…" : status.stringValue
        status.toolTip = fullStatus
        status.setAccessibilityLabel(fullStatus)
        status.font = .systemFont(ofSize: min(style[3], 16), weight: .medium)
        toolbar.update(packet)
        toolbar.isEnabled = model.canChooseSession && view.connected
        previousPage.isEnabled = model.canTravel(forward: false)
        nextPage.isEnabled = model.canTravel(forward: true)
        info.font = .systemFont(ofSize: min(style[3], 16))
        let route = [draft.model, draft.folder].filter { !$0.isEmpty }.joined(separator: "  ·  ")
        info.stringValue = view.connected ? route : "Offline · \(route)"
        if let note = buttons?.status, !note.isEmpty { info.stringValue = note }
        reader.setAccessibilityLabel(view.review?.instruction ?? "Session reader")
        if let panel = view.review {
            action.title = panel.confirm
            // Home already names the exact review, including settings.
            let heading = view.reader.first.flatMap { $0.role == 0 ? $0.text : nil }
            info.stringValue = writing ? draft.model : (heading ?? "Review")
            if panel.address != nil {
                answers.title = "Copy link"
            } else if panel.defaults == true {
                info.stringValue = "Vapor defaults"
                answers.title = "Change a default…"
            } else if panel.permission == true {
                info.stringValue = "Review the full request and your decision"
                answers.title = panel.picked.map { panel.options[$0] } ?? "Choose a decision…"
            } else if panel.written == true && panel.options.isEmpty {
                answers.title = "Edit answer…"
            } else if panel.multiple == true {
                answers.title = panel.checked.isEmpty ? "Choose answers…" : "Change answers… (\(panel.checked.count) selected)"
            } else {
                answers.title = panel.picked.map { "\($0 + 1). \(panel.options[$0])" } ?? "Choose an answer…"
            }
            answers.isEnabled = !model.refused && !model.switching && !model.resizing
            answers.toolTip = answers.title
            answers.setAccessibilityLabel(answers.title)
        } else {
            let names = ["Review prompt…", "Review in terminal", "Review prompt…", "Review answer…", "Open in terminal"]
            let index = view.controls?.action ?? (view.launch == true ? 2 : 1)
            action.title = index == 3 && view.permission == true ? "Review permission…" : names[index]
        }
        if replying && reviewing == nil && !model.refused {
            if let pending = buttons?.pending {
                action.title = pending.check ? "Check status" : (view.connected ? "Checking…" : "Offline")
                let withdraw = pending.change == .withdraw
                resolve.title = withdraw ? "Withdraw…" : "New reply…"
                resolve.toolTip = withdraw ? "Review withdrawing this queued reply" : "Review clearing this unconfirmed reply"
                resolve.setAccessibilityLabel(resolve.toolTip)
            } else {
                action.title = !draft.editable ? "Waiting…" : (buttons?.queue == true ? "Review queue…" : "Review reply…")
            }
        }
        if packet.error == "missing_request" {
            info.stringValue = "That request is no longer available. Check Needs you."
        } else if packet.error != nil { info.stringValue = "The view changed. Try again." }
        if model.refused {
            action.title = "Restore saved draft"
            info.stringValue = "Unsaved. Copy the draft before restoring."
        }
        info.toolTip = info.stringValue
        info.textColor = model.refused || packet.error != nil ? .systemRed : .vaporDetail
        action.toolTip = action.title
        action.setAccessibilityLabel(action.title)
        let available = !model.refused && !model.switching
        let canReview = replying ? (buttons?.send == true || buttons?.queue == true) : view.controls?.action != 0
        if writing {
            action.isEnabled = model.refused || (available && !model.resizing && draft.editable && view.connected && model.canRefreshEditor
                && !draft.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        } else {
            action.isEnabled = reviewing == nil && (model.refused || model.canCheckReply ||
                (available && draft.editable && view.connected && canReview))
        }
        section.title = replying ? "New prompt" : "Go to…"
        section.setAccessibilityLabel(replying ? "Return to the new prompt" : "Go to")
        section.isEnabled = available && (replying ? buttons?.back == true : view.controls?.choices.isEmpty == false)
        let requests = view.requests?.isEmpty == false
        itemPicker.isEnabled = model.canChooseSession && view.connected && (requests || view.workers?.isEmpty == false)
        itemPicker.title = requests ? "Requests…" : (view.worker == nil ? "Workers…" : "Missions")
        itemPicker.toolTip = requests ? "Select a request" : (view.worker == nil ? "Read a mission worker" : "Back to Missions")
        itemPicker.setAccessibilityLabel(itemPicker.toolTip)
        respond.isEnabled = available && buttons?.enter == true
        steer.isEnabled = available && buttons?.steer == true
        resolve.isEnabled = model.canCheckReply && buttons?.pending?.change != nil
        destination.isEnabled = draft.editable && view.connected && model.canRefreshEditor && available && !hasComposition
        destination.toolTip = route.isEmpty ? "Choose a destination" : route
        smaller.isEnabled = zoom > 100
        larger.isEnabled = zoom < 200
        density.title = compact ? "Roomier" : "Compact"
        density.setAccessibilityLabel(compact ? "Use comfortable spacing" : "Use compact spacing")
        open.isEnabled = available

        editor.isEditable = (reviewing == nil || writing) && draft.editable && available
        editor.hint = writing ? "Write your answer…" : (replying ? "Write a reply…" : "Describe a new task…")
        editor.setAccessibilityLabel(replying || writing ? draft.model : "Prompt")
        editor.setAccessibilityHelp(writing ? "Return adds a line. Review the answer before sending." :
            "Return adds a line. Review the draft before sending.")
        if !editor.hasMarkedText() {
            let restore = changed || editorEpoch != packet.epoch || changedDocument
            if model.canRefreshEditor && (restore || !editor.string.utf8.elementsEqual(draft.text.utf8)) {
                editorEpoch = packet.epoch
                editor.string = draft.text
                if let range = draft.selection {
                    editor.setSelectedRange(range)
                    editor.scrollRangeToVisible(range)
                }
            }
            editor.font = .systemFont(ofSize: style[1])
            editor.textColor = .textColor
            editor.typingAttributes = [.font: NSFont.systemFont(ofSize: style[1]), .foregroundColor: NSColor.textColor]
        }
        if readings != (view.balances ?? []) || reflow { setBalances(view.balances ?? []) }
        readerEpoch = packet.epoch
        referenceSource = view.pinnable == true ? view.reading.map { (packet.frame, $0) } : nil
        populateReader(view)
        needsLayout = true
        if changed || changedReview || changedDocument { window?.makeFirstResponder(preferredResponder) }
    }

    private func setBalances(_ values: [DesktopPacket.Balance]) {
        readings = values
        for group in balances.arrangedSubviews {
            balances.removeArrangedSubview(group)
            group.removeFromSuperview()
        }
        for value in values {
            let title = NSTextField(labelWithString: value.client)
            title.font = .systemFont(ofSize: style[3], weight: .medium)
            title.textColor = .vaporDetail
            let amount = NSTextField(labelWithString: value.label)
            amount.font = .systemFont(ofSize: style[2], weight: .semibold)
            let column = NSStackView(views: [title, amount])
            column.orientation = .vertical
            column.spacing = 2
            column.alignment = .leading
            column.toolTip = "\(value.client)  ·  \(value.label)"
            if let remaining = value.left {
                let gauge = NSProgressIndicator()
                gauge.controlSize = .small
                gauge.isIndeterminate = false
                gauge.minValue = 0
                gauge.maxValue = 100
                gauge.doubleValue = Double(remaining)
                gauge.setAccessibilityLabel("\(value.client) weekly usage remaining")
                column.addArrangedSubview(gauge)
                gauge.widthAnchor.constraint(equalTo: column.widthAnchor).isActive = true
            }
            balances.addArrangedSubview(column)
        }
    }

    private func populateReader(_ view: DesktopPacket.Overview) {
        let body = NSMutableAttributedString()
        var blocks: [NSRange] = []
        let heading = NSFont.systemFont(ofSize: style[0], weight: .semibold)
        let prose = NSFont.systemFont(ofSize: style[1])
        let label = NSFont.systemFont(ofSize: style[2], weight: .semibold)
        let small = NSFont.systemFont(ofSize: style[3], weight: .medium)
        let code = NSFont.monospacedSystemFont(ofSize: style[4], weight: .regular)
        let fonts = [heading, prose, label, small, code]
        let strong = NSFont.systemFont(ofSize: style[1], weight: .semibold)
        let subhead = NSFont.systemFont(ofSize: (style[0] + style[1]) / 2, weight: .semibold)
        let ink = NSColor.labelColor
        let formats: [[NSAttributedString.Key: Any]] = [
            [.font: heading], [.font: subhead],
            [.font: code, .backgroundColor: ink.withAlphaComponent(0.055)],
            [.font: code, .backgroundColor: ink.withAlphaComponent(0.10)],
            [.font: strong],
            [.backgroundColor: NSColor.systemGreen.withAlphaComponent(0.16)],
            [.backgroundColor: NSColor.systemRed.withAlphaComponent(0.14)],
            [.font: NSFont.monospacedSystemFont(ofSize: style[4], weight: .semibold),
             .backgroundColor: NSColor.systemOrange.withAlphaComponent(0.18)]
        ]
        let actions = view.readerActions
        let links = Dictionary(uniqueKeysWithValues: actions.enumerated().map { ($1.paragraph, $0) })
        for (number, item) in view.reader.enumerated() where !item.text.isEmpty {
            let paragraph = NSMutableParagraphStyle()
            paragraph.lineBreakMode = .byWordWrapping
            paragraph.lineSpacing = 2
            let start = body.length
            let attributes: [NSAttributedString.Key: Any] = [
                .font: fonts[item.role], .paragraphStyle: paragraph,
                .foregroundColor: item.role == 3 ? NSColor.vaporDetail : NSColor.labelColor
            ]
            blocks.append(NSRange(location: body.length, length: item.text.utf16.count))
            body.append(NSAttributedString(string: item.text, attributes: attributes))
            for (run, format) in item.typography {
                let range = NSRange(location: start + run.location, length: run.length)
                body.addAttributes(formats[format - 1], range: range)
            }
            if let index = links[number], let packet = model.packet {
                let link = actions[index]
                body.append(NSAttributedString(string: "   ", attributes: attributes))
                body.append(NSAttributedString(string: link.label, attributes: [
                    .font: label, .paragraphStyle: paragraph,
                    .link: reader.link(epoch: packet.epoch, frame: packet.frame, index: index)
                ]))
            }
            body.append(NSAttributedString(string: "\n", attributes: attributes))
            // Home's gap separates messages, not every line of a listing.
            let last = body.mutableString.paragraphRange(for: NSRange(location: body.length - 1, length: 1))
            let tail = NSMutableParagraphStyle()
            tail.lineBreakMode = .byWordWrapping
            tail.lineSpacing = paragraph.lineSpacing
            tail.paragraphSpacing = CGFloat(item.gap)
            body.addAttribute(.paragraphStyle, value: tail, range: last)
        }
        let identity = view.review.map { $0.key + ($0.editing ? "/write" : "/read") } ?? "\(view.controls?.page ?? 0)/\(view.mission ?? "")/\(view.reading ?? "")/\(view.currentRequest ?? -1)"
        let visit = view.visits?.current ?? 0
        let changed = previousReader != identity || readerVisit != visit
        let returning = changed && visit != 0 ? savedPositions.removeValue(forKey: visit) : nil
        if changed, readerVisit != 0, let previousReader, let position = reader.readingPosition() {
            if savedPositions.count >= 32, let oldest = savedPositions.keys.min() {
                savedPositions[oldest] = nil
            }
            savedPositions[readerVisit] = (previousReader.hashValue, position)
        }
        previousReader = identity
        readerVisit = visit
        if !changed, reader.attributedString().isEqual(to: body) { return }
        let old = reader.string as NSString
        let selection = reader.selectedRange()
        let offset = transcript.contentView.bounds.origin
        var range = NSRange(location: 0, length: 0)
        if !changed, selection.length > 0, NSMaxRange(selection) <= old.length {
            let part = old.substring(with: selection)
            let new = body.string as NSString
            if NSMaxRange(selection) <= new.length, new.substring(with: selection) == part {
                range = selection
            } else {
                let match = new.range(of: part, options: .literal)
                if match.location != NSNotFound { range = match }
            }
        }
        if changed {
            findBar.close()
        } else if body.string != reader.string {
            findBar.invalidateMatch()
        }
        reader.display(body, blocks: blocks)
        reader.setSelectedRange(range)
        transcript.contentView.scroll(to: changed ? .zero : offset)
        if let returning, returning.identity == identity.hashValue {
            reader.restore(returning.position)
        }
    }
}
