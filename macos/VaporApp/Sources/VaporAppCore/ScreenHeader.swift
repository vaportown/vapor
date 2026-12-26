// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import AppKit

/// The popover supplies its own row. In a window AppKit places both groups
/// beside the traffic lights and keeps the title bar draggable.
final class ScreenHeader: NSView {
    private let title = NSTextField(labelWithString: "Vapor")
    private let status = NSTextField(labelWithString: "")
    private let warning = NSImageView()
    let layoutButton = NSButton(title: "Layout", target: nil, action: nil)
    let menuButton = NSButton(title: "⋯", target: nil, action: nil)
    var onBackgroundClick: (() -> Void)?

    private lazy var heading = NSStackView(views: [title, warning, status])
    private lazy var actions = NSStackView(views: [layoutButton, menuButton])
    private lazy var height = heightAnchor.constraint(equalToConstant: 0)

    override init(frame: NSRect) {
        super.init(frame: frame)
        height.isActive = true
        title.font = .systemFont(ofSize: 12.5, weight: .semibold)
        title.setContentCompressionResistancePriority(.required, for: .horizontal)
        status.font = .systemFont(ofSize: 11.5)
        status.textColor = .secondaryLabelColor
        status.lineBreakMode = .byTruncatingTail
        status.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        warning.image = NSImage(systemSymbolName: "exclamationmark.triangle.fill", accessibilityDescription: nil)
        warning.contentTintColor = .systemOrange
        warning.setAccessibilityElement(false)

        for group in [heading, actions] {
            group.orientation = .horizontal
            group.alignment = .centerY
            group.translatesAutoresizingMaskIntoConstraints = false
        }
        heading.spacing = 7
        actions.spacing = 4
        for button in [layoutButton, menuButton] {
            button.bezelStyle = .accessoryBarAction
            button.showsBorderOnlyWhileMouseInside = true
            button.font = .systemFont(ofSize: 12, weight: .medium)
            button.setContentCompressionResistancePriority(.required, for: .horizontal)
            button.heightAnchor.constraint(greaterThanOrEqualToConstant: 22).isActive = true
        }
        layoutButton.toolTip = "Preview the session layout (⌃O)"
        layoutButton.setAccessibilityLabel("Preview the session layout")
        layoutButton.isEnabled = false
        menuButton.toolTip = "More options"
        menuButton.setAccessibilityLabel("More options")
        if let image = NSImage(systemSymbolName: "ellipsis", accessibilityDescription: nil) {
            menuButton.image = image
            menuButton.imagePosition = .imageOnly
        }
        menuButton.widthAnchor.constraint(greaterThanOrEqualToConstant: 26).isActive = true
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func attach(to desktop: NSWindow?) {
        heading.removeFromSuperview()
        actions.removeFromSuperview()
        height.constant = desktop == nil ? 30 : 0
        isHidden = desktop != nil
        if let desktop {
            let actionWidth = ceil(actions.fittingSize.width) + 10
            // Leave room for the native window buttons even at the smallest supported width.
            let titleWidth = desktop.contentMinSize.width - actionWidth - 100
            install(heading, at: .left, width: titleWidth, in: desktop)
            install(actions, at: .right, width: actionWidth, in: desktop)
        } else {
            addSubview(heading)
            addSubview(actions)
            NSLayoutConstraint.activate([
                heading.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 12),
                heading.centerYAnchor.constraint(equalTo: centerYAnchor),
                heading.trailingAnchor.constraint(lessThanOrEqualTo: actions.leadingAnchor, constant: -8),
                actions.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8),
                actions.centerYAnchor.constraint(equalTo: centerYAnchor),
            ])
        }
    }

    private func install(_ group: NSStackView, at edge: NSLayoutConstraint.Attribute,
                         width: CGFloat, in window: NSWindow) {
        let accessory = NSTitlebarAccessoryViewController()
        accessory.layoutAttribute = edge
        let container = NSView(frame: NSRect(x: 0, y: 0, width: width, height: 24))
        container.addSubview(group)
        NSLayoutConstraint.activate([
            group.leadingAnchor.constraint(equalTo: container.leadingAnchor),
            group.trailingAnchor.constraint(lessThanOrEqualTo: container.trailingAnchor),
            group.centerYAnchor.constraint(equalTo: container.centerYAnchor),
        ])
        accessory.view = container
        window.addTitlebarAccessoryViewController(accessory)
    }

    func update(_ badge: BadgeState) {
        let message: String
        let problem: Bool
        switch badge.connection {
        case .connected:
            problem = false
            if badge.blockingCount > 0 {
                message = "Needs you · \(badge.blockingCount)"
            } else if badge.reviewCount > 0 {
                let noun = badge.reviewCount == 1 ? "review" : "reviews"
                message = "\(badge.reviewCount) \(noun)"
            } else {
                message = ""
            }
        case .connecting:
            problem = false
            message = "Connecting"
        case .offline(let reason):
            problem = true
            message = reason
        case .formatMismatch:
            problem = true
            message = "Update Vapor to sync notifications"
        case .authRefused:
            problem = true
            message = "Daemon refused local token"
        }
        status.stringValue = message
        status.isHidden = message.isEmpty
        status.toolTip = message.isEmpty ? nil : message
        warning.isHidden = !problem
    }

    override func mouseDown(with event: NSEvent) {
        onBackgroundClick?()
        super.mouseDown(with: event)
    }

    override func draw(_ dirtyRect: NSRect) {
        NSColor.windowBackgroundColor.setFill()
        bounds.fill()
    }
}
