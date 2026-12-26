// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import AppKit
import CoreGraphics

/// Vector rendering of the three-wisp Vapor mark for the macOS menu bar and status UI.
public enum VaporIcons {
    public static let accentOrange = NSColor(
        srgbRed: 232.0 / 255.0,
        green: 93.0 / 255.0,
        blue: 42.0 / 255.0,
        alpha: 1.0
    )

    public static let healthyGreen = NSColor(
        srgbRed: 52.0 / 255.0,
        green: 199.0 / 255.0,
        blue: 89.0 / 255.0,
        alpha: 1.0
    )

    /// Crisp 18x18 pt template icon matching macOS menu bar light/dark appearances.
    public static func menuBarTemplateImage(showAttentionDot: Bool = false) -> NSImage {
        let size = NSSize(width: 18, height: 18)
        let image = NSImage(size: size, flipped: false) { rect in
            NSColor.black.setFill()
            drawWisps(in: rect.insetBy(dx: 1.5, dy: 1.5))
            if showAttentionDot {
                let dotRect = NSRect(x: rect.maxX - 5.2, y: rect.minY + 1.0, width: 4.4, height: 4.4)
                NSColor.black.setFill()
                NSBezierPath(ovalIn: dotRect).fill()
            }
            return true
        }
        image.isTemplate = true
        return image
    }

    /// Draws the three flowing Vapor wisps normalized inside `rect` (standard AppKit bottom-left origin).
    public static func drawWisps(in rect: NSRect) {
        let sX = rect.width / 24.0
        let sY = rect.height / 24.0
        let tx = rect.minX
        let ty = rect.minY

        func pt(_ x: CGFloat, _ y: CGFloat) -> NSPoint {
            NSPoint(x: tx + x * sX, y: ty + y * sY)
        }

        // Left shorter wisp
        let left = NSBezierPath()
        left.move(to: pt(4.2, 2.2))
        left.curve(to: pt(6.6, 11.4), controlPoint1: pt(2.2, 6.2), controlPoint2: pt(4.6, 8.2))
        left.curve(to: pt(5.0, 18.8), controlPoint1: pt(8.6, 14.6), controlPoint2: pt(7.2, 17.6))
        left.curve(to: pt(8.7, 11.6), controlPoint1: pt(9.0, 16.4), controlPoint2: pt(10.0, 14.0))
        left.curve(to: pt(5.6, 2.0), controlPoint1: pt(7.2, 8.8), controlPoint2: pt(4.2, 6.0))
        left.close()
        left.fill()

        // Center tall dominant wisp
        let center = NSBezierPath()
        center.move(to: pt(10.0, 1.0))
        center.curve(to: pt(12.2, 12.6), controlPoint1: pt(6.6, 5.8), controlPoint2: pt(9.8, 9.0))
        center.curve(to: pt(10.2, 23.0), controlPoint1: pt(15.0, 16.8), controlPoint2: pt(13.2, 21.0))
        center.curve(to: pt(15.2, 12.8), controlPoint1: pt(15.8, 20.4), controlPoint2: pt(17.2, 16.6))
        center.curve(to: pt(11.6, 0.8), controlPoint1: pt(12.8, 8.8), controlPoint2: pt(9.4, 5.4))
        center.close()
        center.fill()

        // Right secondary wisp
        let right = NSBezierPath()
        right.move(to: pt(17.2, 4.4))
        right.curve(to: pt(18.8, 13.6), controlPoint1: pt(14.8, 8.0), controlPoint2: pt(16.8, 10.8))
        right.curve(to: pt(17.2, 21.2), controlPoint1: pt(21.0, 16.6), controlPoint2: pt(19.6, 19.6))
        right.curve(to: pt(21.2, 13.8), controlPoint1: pt(21.6, 18.8), controlPoint2: pt(22.6, 16.4))
        right.curve(to: pt(18.6, 4.2), controlPoint1: pt(19.4, 10.6), controlPoint2: pt(17.0, 7.8))
        right.close()
        right.fill()
    }
}
