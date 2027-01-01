// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit

extension NSColor {
    // Small labels carry the session state, source and remaining usage.
    // Resolve the same color again when the window changes appearance.
    @MainActor static let vaporDetail = NSColor(name: nil) { appearance in
        let contrast = appearance.bestMatch(from: [.aqua, .darkAqua, .accessibilityHighContrastAqua,
                                                    .accessibilityHighContrastDarkAqua])
        if contrast == .accessibilityHighContrastAqua || contrast == .accessibilityHighContrastDarkAqua {
            return .labelColor
        }
        return NSColor.labelColor.withAlphaComponent(0.68)
    }
}

/// Use the platform's button tracking, accessibility actions, and key loop.
/// Paint the same compact controls on the toolbar and in the reader.
class DesktopButton: NSButton {
    enum Emphasis { case plain, outlined, primary, selected }
    var emphasis = Emphasis.plain { didSet { needsDisplay = true } }
    private var hovering = false
    private var area: NSTrackingArea?

    override func viewDidMoveToSuperview() {
        super.viewDidMoveToSuperview()
        guard superview != nil else { return }
        wantsLayer = true
        layerContentsRedrawPolicy = .onSetNeedsDisplay
        isBordered = false
        focusRingType = .exterior
        setAccessibilityElement(true)
        setAccessibilityRole(.button)
    }

    override func accessibilityPerformPress() -> Bool {
        guard isEnabled, !isHiddenOrHasHiddenAncestor, window != nil, let action else { return false }
        // An assistive client can retain a button from before a picker appeared.
        var parent = superview
        while let view = parent {
            if let desktop = view as? DesktopView, !desktop.palette.isHidden,
               !isDescendant(of: desktop.palette) { return false }
            parent = view.superview
        }
        return sendAction(action, to: target)
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let area { removeTrackingArea(area) }
        let next = NSTrackingArea(rect: .zero, options: [.inVisibleRect, .activeInKeyWindow, .mouseEnteredAndExited],
                                  owner: self, userInfo: nil)
        area = next
        addTrackingArea(next)
    }

    override func mouseEntered(with event: NSEvent) {
        hovering = true
        needsDisplay = true
    }

    override func mouseExited(with event: NSEvent) {
        hovering = false
        needsDisplay = true
    }

    private var shape: NSBezierPath {
        NSBezierPath(roundedRect: bounds.insetBy(dx: 1, dy: 1), xRadius: 7, yRadius: 7)
    }

    override func drawFocusRingMask() { shape.fill() }
    override var focusRingMaskBounds: NSRect { bounds.insetBy(dx: 1, dy: 1) }

    override func draw(_ dirtyRect: NSRect) {
        let primary = emphasis == .primary && isEnabled
        let pressed = isEnabled && cell?.isHighlighted == true
        let hover = isEnabled && hovering
        let contrast = NSWorkspace.shared.accessibilityDisplayShouldIncreaseContrast
        let path = shape
        if emphasis == .selected {
            NSColor.controlAccentColor.withAlphaComponent(pressed ? 0.26 : 0.14).setFill()
            path.fill()
            let line = NSRect(x: bounds.midX - 9, y: isFlipped ? bounds.maxY - 4 : 2, width: 18, height: 2)
            (contrast ? NSColor.labelColor : .controlAccentColor).setFill()
            NSBezierPath(roundedRect: line, xRadius: 1, yRadius: 1).fill()
        } else if primary {
            NSColor.controlAccentColor.setFill()
            path.fill()
            if pressed || hover {
                NSColor.black.withAlphaComponent(pressed ? 0.22 : 0.1).setFill()
                path.fill()
            }
        } else {
            let base: CGFloat = emphasis == .plain ? 0 : 0.046
            NSColor.labelColor.withAlphaComponent(pressed ? 0.16 : hover ? 0.09 : base).setFill()
            path.fill()
        }
        if contrast || (emphasis == .outlined && !primary) {
            (contrast ? NSColor.secondaryLabelColor : NSColor.separatorColor).setStroke()
            path.lineWidth = 1
            path.stroke()
        }
        let ink = !isEnabled ? NSColor.disabledControlTextColor : primary ? .alternateSelectedControlTextColor : .labelColor
        if let image, imagePosition == .imageOnly || title.isEmpty {
            let symbol = image.withSymbolConfiguration(.init(paletteColors: [ink])) ?? image
            let size = symbol.size
            symbol.draw(in: NSRect(x: floor(bounds.midX - size.width / 2), y: floor(bounds.midY - size.height / 2),
                                   width: size.width, height: size.height))
            return
        }
        let paragraph = NSMutableParagraphStyle()
        paragraph.alignment = .center
        paragraph.lineBreakMode = .byTruncatingTail
        let font = NSFont.systemFont(ofSize: 13, weight: primary || emphasis == .selected ? .semibold : .medium)
        let height = ceil(font.ascender - font.descender + font.leading + 1)
        let box = NSRect(x: 5, y: floor(bounds.midY - height / 2), width: max(1, bounds.width - 10), height: height)
        (title as NSString).draw(in: box, withAttributes: [.foregroundColor: ink, .font: font, .paragraphStyle: paragraph])
    }
}

/// Leave wheel and trackpad events with AppKit, including inertia. Do
/// not reserve a permanent gutter in a small window.
final class DesktopScrollView: NSScrollView {
    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        layerContentsRedrawPolicy = .onSetNeedsDisplay
        borderType = .noBorder
        drawsBackground = false
        autohidesScrollers = true
        scrollerStyle = .overlay
        hasVerticalScroller = true
        horizontalScrollElasticity = .none
    }

    required init?(coder: NSCoder) { nil }
}

/// Home owns navigation. Reuse the same guarded button as a prompt
/// action so moving or replacing a shortcut during tracking cancels it.
@MainActor
final class DesktopSections: NSView {
    private var pages = [DesktopPacket.Page]()
    private var current: DesktopPalette.Source?
    private(set) var buttons = [DesktopActionButton]()
    private var widths = [CGFloat]()
    var isEnabled = false {
        didSet { for button in buttons { button.isEnabled = isEnabled } }
    }
    var navigate: ((Int) -> Void)?

    override var intrinsicContentSize: NSSize {
        NSSize(width: widths.reduce(0, +), height: 29)
    }

    override func layout() {
        super.layout()
        var x: CGFloat = 0
        for (button, width) in zip(buttons, widths) {
            button.frame = NSRect(x: x, y: 0, width: width, height: bounds.height)
            x += width
        }
    }

    func update(_ packet: DesktopPacket) {
        let controls = packet.overview?.controls
        let entries = controls?.toolbar ?? []
        current = DesktopPalette.Source(epoch: packet.epoch, frame: packet.frame, question: nil)
        if pages != entries {
            for button in buttons { button.removeFromSuperview() }
            pages = entries
            widths = pages.map { entry in
                let size = (entry.label as NSString).size(withAttributes: [.font: NSFont.systemFont(ofSize: 13, weight: .semibold)])
                return ceil(size.width) + 18
            }
            buttons = pages.map { entry in
                let button = DesktopActionButton(title: entry.label, target: self, action: #selector(visit(_:)))
                button.tag = entry.page
                button.isEnabled = isEnabled
                button.current = { [weak self, weak button] in
                    guard let self, let current, let button, button.superview === self,
                          !button.isHiddenOrHasHiddenAncestor, let window else { return nil }
                    let rect = window.convertToScreen(button.convert(button.bounds, to: nil))
                    return .init(epoch: current.epoch, frame: current.frame, key: nil, label: button.title,
                                 bounds: rect, area: nil)
                }
                addSubview(button)
                return button
            }
            invalidateIntrinsicContentSize()
            needsLayout = true
        }
        for button in buttons {
            let title = controls?.choices.first { $0.page == button.tag }?.label ?? button.title
            let selected = button.tag == controls?.page
            button.emphasis = selected ? .selected : .plain
            button.toolTip = title
            button.setAccessibilityLabel(selected ? title + ", current page" : title)
        }
    }

    @objc private func visit(_ sender: DesktopActionButton) {
        guard sender.superview === self, !sender.isHiddenOrHasHiddenAncestor, sender.isEnabled,
              sender.stillCurrent else { return }
        navigate?(sender.tag)
    }
}
