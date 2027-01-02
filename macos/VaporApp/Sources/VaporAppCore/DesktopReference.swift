// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit

/// [screen.guard] One in-memory copy of a frame Home acknowledged. Only
/// the title and live status can change. The editor belongs to DesktopView.
@MainActor
final class DesktopReference: NSObject, NSWindowDelegate {
    let window: NSWindow
    let session: String
    let source: UInt64
    private let page: ReferencePage
    var reader: DesktopReader { page.reader }
    var dismissed: (() -> Void)?

    init(_ value: DesktopPacket.Reference, copying original: DesktopReader, beside parent: NSWindow?) {
        session = value.session
        source = value.source
        let content = ReferencePage(frame: NSRect(x: 0, y: 0, width: 530, height: 580))
        page = content
        let panel = NSWindow(contentRect: content.bounds, styleMask: [.titled, .closable, .miniaturizable, .resizable],
                             backing: .buffered, defer: false)
        window = panel
        super.init()
        panel.isReleasedWhenClosed = false
        panel.isRestorable = false
        panel.contentMinSize = NSSize(width: 360, height: 230)
        panel.contentView = page
        panel.delegate = self
        original.copyText(to: reader)
        update(value)
        panel.center()
        if let parent {
            let bounds = parent.screen?.visibleFrame ?? parent.frame
            let right = parent.frame.maxX + 8
            let left = parent.frame.minX - 8 - panel.frame.width
            if right + panel.frame.width <= bounds.maxX || left >= bounds.minX {
                let x = right + panel.frame.width <= bounds.maxX ? right : left
                panel.setFrameTopLeftPoint(NSPoint(x: x, y: min(parent.frame.maxY, bounds.maxY)))
            } else {
                panel.setFrameTopLeftPoint(NSPoint(x: bounds.maxX - panel.frame.width, y: bounds.maxY))
            }
        }
        panel.makeFirstResponder(reader)
    }

    func present() {
        if NSApp.activationPolicy() != .prohibited { window.makeKeyAndOrderFront(nil) }
    }

    func update(_ value: DesktopPacket.Reference) {
        window.title = value.title + " — Reference"
        page.status.stringValue = "Text as opened    ·    " + value.status
        page.status.setAccessibilityLabel("Text as opened. Current session status. " + value.status)
    }

    func retire() {
        dismissed = nil
        window.close()
    }

    func windowWillClose(_ notification: Notification) {
        page.find.close()
        reader.display(NSAttributedString(string: ""), blocks: [])
        let done = dismissed
        dismissed = nil
        done?()
    }
}

@MainActor
private final class ReferencePage: NSView {
    override var isFlipped: Bool { true }
    let reader = DesktopReader()
    lazy var find = ReaderFindBar(reader: reader)
    let status = NSTextField(labelWithString: "")
    private let scroll = NSScrollView()
    private let button = NSButton(title: "Find", target: nil, action: nil)

    override init(frame: NSRect) {
        super.init(frame: frame)
        status.textColor = .secondaryLabelColor
        status.font = .systemFont(ofSize: 13, weight: .medium)
        status.lineBreakMode = .byTruncatingMiddle
        reader.isEditable = false
        reader.isSelectable = true
        reader.isVerticallyResizable = true
        reader.isHorizontallyResizable = false
        reader.autoresizingMask = .width
        reader.maxSize = NSSize(width: CGFloat.greatestFiniteMagnitude, height: CGFloat.greatestFiniteMagnitude)
        reader.textContainer?.widthTracksTextView = true
        reader.textContainer?.containerSize = NSSize(width: 0, height: CGFloat.greatestFiniteMagnitude)
        reader.textContainerInset = NSSize(width: 16, height: 12)
        reader.usesFindPanel = false
        reader.setAccessibilityLabel("Reference text")
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.documentView = reader
        button.target = self
        button.action = #selector(findInReader(_:))
        button.toolTip = "Find in this copy (⌘F)"
        addSubview(scroll)
        addSubview(status)
        addSubview(button)
        addSubview(find)
    }

    required init?(coder: NSCoder) { return nil }

    override func layout() {
        super.layout()
        let width = bounds.width
        status.frame = NSRect(x: 16, y: 11, width: max(0, width - 110), height: 22)
        button.frame = NSRect(x: width - 86, y: 6, width: 76, height: 28)
        let height: CGFloat = find.isHidden ? 0 : 36
        find.frame = NSRect(x: 0, y: 40, width: width, height: height)
        scroll.frame = NSRect(x: 0, y: 40 + height, width: width, height: max(0, bounds.height - 40 - height))
    }

    @objc func findSessions(_ sender: Any?) { find.open() }
    @objc func findInReader(_ sender: Any?) { find.open() }
    @objc func findNext(_ sender: Any?) { find.move() }
    @objc func findPrevious(_ sender: Any?) { find.move(backwards: true) }
    @objc func copyTextBlock(_ sender: Any?) {
        if let block = reader.block(containing: reader.selectedRange()) { _ = reader.copyBlock(block) }
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        if !find.composing {
            if event.keyCode == 53 && flags.isEmpty && !find.isHidden {
                find.close(returnFocus: true)
                return true
            }
            if flags == .command || flags == [.command, .shift] {
                switch event.charactersIgnoringModifiers?.lowercased() {
                case "f": find.open(); return true
                case "g" where !find.isHidden: find.move(backwards: flags.contains(.shift)); return true
                default: break
                }
            }
        }
        return super.performKeyEquivalent(with: event)
    }
}
