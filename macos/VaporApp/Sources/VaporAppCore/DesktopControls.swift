// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit

/// Use the platform's button tracking, accessibility actions, and key loop.
/// Paint the same compact controls on the toolbar and in the reader.
class DesktopButton: NSButton {
    enum Emphasis { case plain, outlined, primary }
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
        if primary {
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
        let font = NSFont.systemFont(ofSize: 13, weight: primary ? .semibold : .medium)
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
