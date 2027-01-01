// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit

/// AppKit interprets the input method and owns the clipboard. The committed
/// document, selection boundaries and undo history belong to Home.
final class DesktopEditor: NSTextView {
    var onCommit: ((Bool) -> Void)?
    var onHistory: ((Bool) -> Void)?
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
            .font: font, .foregroundColor: NSColor.placeholderTextColor
        ])
    }

    override func didChangeText() {
        super.didChangeText()
        needsDisplay = true
        if !hasMarkedText() { onCommit?(!pasting) }
    }

    override func unmarkText() {
        super.unmarkText()
        onCommit?(false)
    }

    override func paste(_ sender: Any?) {
        guard isEditable, let text = pasteSource.string(forType: .string) else { return }
        pasting = true
        defer { pasting = false }
        let clean = text.replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n")
        insertText(clean, replacementRange: selectedRange())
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

private final class SessionCell: NSTableCellView {
    let title = NSTextField(labelWithString: "")
    let detail = NSTextField(labelWithString: "")
    var dense = false

    override init(frame: NSRect) {
        super.init(frame: frame)
        for item in [title, detail] {
            item.lineBreakMode = .byTruncatingTail
            item.maximumNumberOfLines = 1
            addSubview(item)
        }
        textField = title
    }

    required init?(coder: NSCoder) { return nil }

    override var backgroundStyle: NSView.BackgroundStyle {
        didSet {
            title.textColor = backgroundStyle == .emphasized ? .alternateSelectedControlTextColor : .labelColor
            detail.textColor = backgroundStyle == .emphasized ? .alternateSelectedControlTextColor : .secondaryLabelColor
        }
    }

    override func layout() {
        super.layout()
        let line = ceil(title.intrinsicContentSize.height)
        let second = ceil(detail.intrinsicContentSize.height)
        let width = max(0, bounds.width - 24)
        if dense {
            let tail = min(width * 0.42, ceil(detail.attributedStringValue.size().width) + 20)
            detail.alignment = .right
            detail.frame = NSRect(x: 12 + width - tail, y: (bounds.height-second)/2, width: tail, height: second)
            title.frame = NSRect(x: 12, y: (bounds.height-line)/2, width: max(0, width-tail-8), height: line)
        } else {
            detail.alignment = .natural
            let pad = max(0, (bounds.height-line-second)/2)
            title.frame = NSRect(x: 12, y: pad+second, width: width, height: line)
            detail.frame = NSRect(x: 12, y: pad, width: width, height: second)
        }
    }
}

/// The same view moves between the status item and the window. The table and
/// reader retain their native selection and scroll position across feed changes.
@MainActor
final class DesktopView: NSView, NSTableViewDataSource, NSTableViewDelegate, NSSearchFieldDelegate, NSMenuItemValidation {
    let model = DesktopModel()
    let editor = DesktopEditor()
    let reader = NSTextView()
    let table = NSTableView()
    let search = NSSearchField()
    private let sidebar = NSScrollView()
    private let transcript = NSScrollView()
    private let compose = NSScrollView()
    private let info = NSTextField(labelWithString: "")
    private let status = NSTextField(labelWithString: "")
    private let smaller = NSButton(title: "A−", target: nil, action: nil)
    private let larger = NSButton(title: "A+", target: nil, action: nil)
    private let density = NSButton(title: "Compact", target: nil, action: nil)
    private let open = NSButton(title: "Terminal", target: nil, action: nil)
    private let action = NSButton(title: "Review in terminal", target: nil, action: nil)
    private let back = NSButton(title: "Sessions", target: nil, action: nil)
    private let section = NSPopUpButton(frame: .zero, pullsDown: true)
    private var rows: [DesktopPacket.Row] = []
    private var updating = false
    private var narrowReader = false
    private var editorEpoch: String?
    private var previousReader: String?
    private var style: [CGFloat] = [21, 15, 14, 12, 13, 4, 315, 30]
    private var lastWidth = 0
    private var receipt: (UInt64, [String], String?)?
    private var zoom = 100
    private var compact = true
    private let defaults: UserDefaults
    private var attached = false
    private var lastActive: Bool?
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
        NSColor.separatorColor.setFill()
        NSRect(x: 0, y: sidebar.frame.minY - 1, width: bounds.width, height: 1).fill()
        if !sidebar.isHidden && !transcript.isHidden {
            NSRect(x: sidebar.frame.maxX - 1, y: sidebar.frame.minY,
                   width: 1, height: sidebar.frame.height).fill()
        }
    }

    var hasComposition: Bool { editor.hasMarkedText() || (search.currentEditor() as? NSTextView)?.hasMarkedText() == true }
    var preferredResponder: NSResponder { editor.isEditable ? editor : search }

    init(defaults: UserDefaults) {
        self.defaults = defaults
        super.init(frame: .zero)
        zoom = max(100, min(200, defaults.integer(forKey: "VaporTextZoom")))
        compact = !defaults.bool(forKey: "VaporComfortableRows")
        isHidden = true
        setAccessibilityLabel("Vapor overview")

        search.placeholderString = "Find sessions"
        search.setAccessibilityLabel("Find sessions")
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

        for (text, scroll) in [(reader, transcript), (editor as NSTextView, compose)] {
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
        reader.isEditable = false
        reader.usesFindBar = true
        reader.setAccessibilityLabel("Session reader")
        editor.setAccessibilityLabel("New session prompt")
        editor.setAccessibilityHelp("Return adds a line. Review the draft in the terminal to start.")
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
        editor.onHistory = { [weak self] in self?.model.history(redo: $0) }
        compose.borderType = .bezelBorder
        compose.drawsBackground = true
        compose.backgroundColor = .textBackgroundColor
        for (button, selector, label) in [
            (smaller, #selector(decrease), "Decrease text size"),
            (larger, #selector(increase), "Increase text size"),
            (density, #selector(toggleDensity), "Change row spacing"),
            (open, #selector(terminal), "Show terminal"),
            (action, #selector(review), "Review the prompt in the terminal"),
            (back, #selector(showList), "Show sessions")
        ] {
            button.target = self
            button.action = selector
            button.bezelStyle = .rounded
            button.setAccessibilityLabel(label)
            button.toolTip = label
        }
        section.addItems(withTitles: ["Go to", "Needs you", "Missions", "Usage", "Selected session", "Summary"])
        section.target = self
        section.action = #selector(chooseRoute)
        section.setAccessibilityLabel("Open in the terminal")
        status.textColor = .secondaryLabelColor
        for label in [info, status] {
            label.maximumNumberOfLines = 1
            label.lineBreakMode = .byTruncatingMiddle
            label.isSelectable = true
        }
        for item: NSView in [sidebar, transcript, compose, search, section, smaller, larger, density,
                            open, back, action, info, status] { addSubview(item) }
        model.render = { [weak self] in self?.refresh() }
        model.onConnect = { [weak self] in self?.connected() }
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
        sendVisibility()
    }

    func receive(_ data: Data?) {
        if let data { model.receive(data) }
        else { disconnect() }
    }

    func disconnect() {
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
        search.isEnabled = false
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

    @objc private func terminal() {
        defaults.set(true, forKey: "VaporShowTerminal")
        handOff("resume")
    }

    @objc func review() {
        if model.refused {
            model.restore()
            if model.packet == nil { onPresentation?(false) }
            return
        }
        handOff("prompt")
    }

    private func handOff(_ route: String) {
        guard !hasComposition, !model.refused else { NSSound.beep(); return }
        model.terminal(route: route, text: editor.string, selection: editor.selectedRange())
    }

    @objc private func chooseRoute() {
        let routes = ["", "requests", "missions", "usage", "session"]
        let chosen = section.indexOfSelectedItem
        section.selectItem(at: 0)
        if chosen == routes.count { showSummary(nil); return }
        guard chosen > 0, chosen < routes.count else { return }
        handOff(routes[chosen])
    }

    @objc func showList() {
        narrowReader = false
        if style[6] == 0 { table.deselectAll(nil) }
        needsLayout = true
        layoutSubtreeIfNeeded()
        window?.makeFirstResponder(table)
    }

    @objc func findSessions(_ sender: Any?) { focusSearch() }
    @objc func focusPrompt(_ sender: Any?) {
        guard !hasComposition, editor.isEditable else { return }
        window?.makeFirstResponder(editor)
    }
    @objc func enlargeText(_ sender: Any?) { increase() }
    @objc func shrinkText(_ sender: Any?) { decrease() }
    @objc func actualSize(_ sender: Any?) { setZoom(100) }
    @objc func changeDensity(_ sender: Any?) { toggleDensity() }
    @objc func showTerminal(_ sender: Any?) { terminal() }

    @objc func showSummary(_ sender: Any?) {
        guard !hasComposition, let packet = model.packet else { return }
        narrowReader = true
        if packet.overview?.selected != nil {
            model.request(["op": "read", "frame": packet.frame, "session": NSNull()])
        }
        needsLayout = true
        layoutSubtreeIfNeeded()
        window?.makeFirstResponder(reader)
    }

    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        guard !isHidden, !hasComposition, model.packet?.overview != nil else { return false }
        switch menuItem.action {
        case #selector(enlargeText(_:)): return zoom < 200
        case #selector(shrinkText(_:)): return zoom > 100
        case #selector(actualSize(_:)): return zoom != 100
        case #selector(focusPrompt(_:)): return editor.isEditable
        case #selector(changeDensity(_:)): menuItem.state = compact ? .on : .off
        case #selector(showTerminal(_:)): return !model.refused
        case #selector(showSummary(_:)): return model.packet?.overview?.connected == true
        default: break
        }
        return true
    }

    func focusSearch() {
        guard !hasComposition else { return }
        narrowReader = false
        if style[6] == 0 { table.deselectAll(nil) }
        needsLayout = true
        layoutSubtreeIfNeeded()
        window?.makeFirstResponder(search)
        search.selectText(nil)
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        guard !isHidden, !hasComposition, flags == [.command] || flags == [.command, .shift] ||
                (flags == [.command, .option] && event.charactersIgnoringModifiers == "0") else {
            return super.performKeyEquivalent(with: event)
        }
        switch event.charactersIgnoringModifiers {
        case "f": focusSearch()
        case "l": focusPrompt(nil)
        case "+", "=": increase()
        case "-": decrease()
        case "0" where event.modifierFlags.contains(.option): setZoom(100)
        default: return super.performKeyEquivalent(with: event)
        }
        return true
    }

    override func layout() {
        super.layout()
        guard !isHidden, bounds.width > 0, bounds.height > 0 else { return }
        let w = bounds.width, h = bounds.height
        let split = style[6] > 0
        let side = min(w * 0.46, style[6])
        let pad = max(8, style[5])
        let top: CGFloat = 42
        let footer: CGFloat = h < 430 ? 97 : min(h * 0.31, 162)
        let contentWidth = split ? w-side : w
        let origin = split ? side : 0
        let listOnly = !split && !narrowReader
        let showList = split || listOnly
        sidebar.isHidden = !showList
        transcript.isHidden = listOnly
        search.isHidden = !showList
        back.isHidden = showList
        let lineup = (split ? side : w - 270) - 2 * pad
        search.frame = NSRect(x: pad, y: 8, width: max(90, lineup), height: 26)
        back.frame = NSRect(x: pad, y: 7, width: 96, height: 28)
        open.frame = NSRect(x: w-89, y: 7, width: 82, height: 28)
        density.frame = NSRect(x: w-190, y: 7, width: 98, height: 28)
        larger.frame = NSRect(x: w-230, y: 7, width: 39, height: 28)
        smaller.frame = NSRect(x: w-270, y: 7, width: 39, height: 28)
        status.isHidden = !split
        status.frame = NSRect(x: origin+14, y: 11, width: max(0, w-origin-288), height: 23)
        sidebar.frame = NSRect(x: 0, y: top, width: split ? side : w,
                              height: max(1, h-top-(split ? 0 : footer)))
        if table.tableColumns.first?.width != sidebar.contentSize.width, sidebar.contentSize.width > 0 {
            table.sizeLastColumnToFit()
        }
        transcript.frame = NSRect(x: origin, y: top, width: contentWidth, height: max(1,h-top-footer))
        compose.frame = NSRect(x: origin+pad, y: h-footer+4, width: max(1,contentWidth-2*pad), height: footer-44)
        section.frame = NSRect(x: origin+pad, y: h-36, width: 85, height: 30)
        action.frame = NSRect(x: w-165, y: h-36, width: 158, height: 30)
        info.frame = NSRect(x: origin+pad+88, y: h-31, width: max(1,contentWidth-pad-262), height: 25)
        editor.textContainerInset = NSSize(width: 10, height: h < 430 ? 3 : 8)
        needsDisplay = true
        if Int(w.rounded()) != lastWidth { requestMetrics() }
        DispatchQueue.main.async { [weak self] in self?.reportVisible() }
    }

    @objc private func visibleBoundsChanged(_ note: Notification) { reportVisible() }

    private func reportVisible() {
        guard !isHidden, active, !updating, let packet = model.packet, let view = packet.overview,
              view.connected, view.rows == rows else { return }
        let range = table.rows(in: table.visibleRect)
        var ids: [String] = []
        if !sidebar.isHidden, range.location != NSNotFound, NSMaxRange(range) <= rows.count {
            ids = rows[range.location..<NSMaxRange(range)].prefix(512).map(\.id)
        }
        let selected = transcript.isHidden ? nil : view.selected
        if let old = receipt, old.0 == packet.frame, old.1 == ids, old.2 == selected { return }
        receipt = (packet.frame, ids, selected)
        model.presented(frame: packet.frame, rows: ids, reader: selected)
    }

    func controlTextDidChange(_ obj: Notification) {
        guard !updating, let field = obj.object as? NSSearchField,
              (field.currentEditor() as? NSTextView)?.hasMarkedText() != true else { return }
        model.request(["op": "search", "query": field.stringValue])
    }

    func numberOfRows(in tableView: NSTableView) -> Int { rows.count }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        guard rows.indices.contains(row) else { return nil }
        let item = rows[row]
        let name = NSUserInterfaceItemIdentifier("Session")
        let cell = table.makeView(withIdentifier: name, owner: self) as? SessionCell ?? SessionCell(frame: .zero)
        cell.identifier = name
        cell.dense = compact
        cell.title.stringValue = item.title
        cell.detail.stringValue = compact ? item.status : "\(item.client)  ·  \(item.status)"
        cell.title.font = .systemFont(ofSize: style[2], weight: .medium)
        cell.detail.font = .systemFont(ofSize: style[3])
        cell.toolTip = [item.title, item.folder, item.summary].joined(separator: "\n")
        cell.setAccessibilityLabel("\(item.title), \(item.status), \(item.client)")
        cell.needsLayout = true
        return cell
    }

    func tableViewSelectionDidChange(_ notification: Notification) {
        guard !updating, !hasComposition, let packet = model.packet, rows.indices.contains(table.selectedRow) else { return }
        let selected = rows[table.selectedRow].id
        narrowReader = true
        if packet.overview?.selected == selected {
            needsLayout = true
            layoutSubtreeIfNeeded()
            if style[6] == 0 { window?.makeFirstResponder(reader) }
            return
        }
        model.request(["op": "read", "frame": packet.frame, "session": selected])
    }

    private func refresh() {
        guard let packet = model.packet else { return }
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
        guard let view = packet.overview else { return }
        updating = true
        defer { updating = false }
        let newStyle = view.style.map { CGFloat($0) }
        let reflow = style != newStyle
        style = newStyle
        let draft = view.draft
        if reflow || rows != view.rows {
            let top = table.rows(in: table.visibleRect).location
            let anchor = rows.indices.contains(top) ? rows[top].id : nil
            let offset = anchor == nil ? 0 : table.visibleRect.minY - table.rect(ofRow: top).minY
            rows = view.rows
            table.rowHeight = style[7]
            table.reloadData()
            if let anchor, let at = rows.firstIndex(where: { $0.id == anchor }) {
                sidebar.contentView.scroll(to: NSPoint(x: 0, y: table.rect(ofRow: at).minY+offset))
            }
        }
        if style[6] > 0 || narrowReader, let id = view.selected,
           let index = rows.firstIndex(where: { $0.id == id }) {
            if table.selectedRow != index { table.selectRowIndexes(IndexSet(integer: index), byExtendingSelection: false) }
        } else {
            table.deselectAll(nil)
        }
        search.isEnabled = !model.refused
        if search.currentEditor() == nil { search.stringValue = view.query }
        let summary = view.query.isEmpty ? "\(rows.count) sessions" : "\(rows.count) of \(view.total) sessions"
        status.stringValue = view.connected ? summary : "Offline · Saved view"
        status.font = .systemFont(ofSize: min(style[3], 16), weight: .medium)
        info.font = .systemFont(ofSize: min(style[3], 16))
        let route = [draft.model, draft.folder].filter { !$0.isEmpty }.joined(separator: "  ·  ")
        info.stringValue = view.connected ? route : "Offline · \(route)"
        if packet.error != nil { info.stringValue = "The view changed. Try again." }
        if model.refused { info.stringValue = "Unsaved. Copy the draft before restoring." }
        info.toolTip = info.stringValue
        info.textColor = model.refused || packet.error != nil ? .systemRed : .secondaryLabelColor
        action.title = model.refused ? "Restore saved draft" : "Review in terminal"
        action.setAccessibilityLabel(action.title)
        action.isEnabled = model.refused || (draft.editable && view.connected)
        section.isEnabled = draft.editable && view.connected && !model.refused
        section.item(at: 4)?.isEnabled = view.selected != nil
        smaller.isEnabled = zoom > 100
        larger.isEnabled = zoom < 200
        density.title = compact ? "Roomier" : "Compact"
        density.setAccessibilityLabel(compact ? "Use comfortable spacing" : "Use compact spacing")
        open.isEnabled = !model.refused

        editor.isEditable = draft.editable && !model.refused
        if !editor.hasMarkedText() {
            let restore = changed || editorEpoch != packet.epoch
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
        populateReader(view)
        needsLayout = true
        if changed { window?.makeFirstResponder(preferredResponder) }
    }

    private func populateReader(_ view: DesktopPacket.Overview) {
        let body = NSMutableAttributedString()
        func line(_ text: String, _ font: NSFont, secondary: Bool = false, gap: CGFloat = 5) {
            guard !text.isEmpty else { return }
            let paragraph = NSMutableParagraphStyle()
            paragraph.lineBreakMode = .byWordWrapping
            paragraph.paragraphSpacing = gap
            paragraph.lineSpacing = 2
            body.append(NSAttributedString(string: text + "\n", attributes: [
                .font: font, .paragraphStyle: paragraph,
                .foregroundColor: secondary ? NSColor.secondaryLabelColor : NSColor.labelColor
            ]))
        }
        let heading = NSFont.systemFont(ofSize: style[0], weight: .semibold)
        let prose = NSFont.systemFont(ofSize: style[1])
        let label = NSFont.systemFont(ofSize: style[2], weight: .semibold)
        let small = NSFont.systemFont(ofSize: style[3], weight: .medium)
        let code = NSFont.monospacedSystemFont(ofSize: style[4], weight: .regular)
        let fonts = [heading, prose, label, small, code]
        for item in view.reader {
            line(item.text, fonts[item.role], secondary: item.role == 3, gap: CGFloat(item.gap))
        }
        let changed = previousReader != view.selected
        previousReader = view.selected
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
        reader.textStorage?.setAttributedString(body)
        reader.setSelectedRange(range)
        transcript.contentView.scroll(to: changed ? .zero : offset)
    }
}
