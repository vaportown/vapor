// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit

/// AppKit moves the title and controls beside the traffic lights in a window.
/// Only an incompatible feed needs space below that row in either host.
final class ScreenHeader: NSView {
    private let title = NSTextField(labelWithString: "Vapor")
    private let status = NSTextField(labelWithString: "")
    private let warning = NSImageView()
    let menuButton = NSButton(title: "⋯", target: nil, action: nil)
    let recoveryButton = NSButton(title: "", target: nil, action: nil)
    var onBackgroundClick: (() -> Void)?

    private lazy var heading = NSStackView(views: [title, warning, status])
    private lazy var height = heightAnchor.constraint(equalToConstant: 0)
    private let explanation = NSTextField(wrappingLabelWithString: "")
    private lazy var recovery = NSStackView(views: [explanation, recoveryButton])
    private lazy var recoveryTop = recovery.topAnchor.constraint(equalTo: topAnchor)
    private lazy var recoveryBottom = recovery.bottomAnchor.constraint(equalTo: bottomAnchor)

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

        heading.orientation = .horizontal
        heading.alignment = .centerY
        heading.translatesAutoresizingMaskIntoConstraints = false
        heading.spacing = 7
        menuButton.translatesAutoresizingMaskIntoConstraints = false
        menuButton.bezelStyle = .accessoryBarAction
        menuButton.showsBorderOnlyWhileMouseInside = true
        menuButton.font = .systemFont(ofSize: 12, weight: .medium)
        menuButton.setContentCompressionResistancePriority(.required, for: .horizontal)
        menuButton.heightAnchor.constraint(greaterThanOrEqualToConstant: 22).isActive = true
        menuButton.toolTip = "More options"
        menuButton.setAccessibilityLabel("More options")
        if let image = NSImage(systemSymbolName: "ellipsis", accessibilityDescription: nil) {
            menuButton.image = image
            menuButton.imagePosition = .imageOnly
        }
        menuButton.widthAnchor.constraint(greaterThanOrEqualToConstant: 26).isActive = true

        explanation.font = .systemFont(ofSize: 12)
        explanation.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        explanation.setContentHuggingPriority(.defaultLow, for: .horizontal)
        recoveryButton.controlSize = .small
        recoveryButton.bezelStyle = .rounded
        recoveryButton.setContentCompressionResistancePriority(.required, for: .horizontal)
        recovery.orientation = .horizontal
        recovery.alignment = .centerY
        recovery.distribution = .fill
        recovery.spacing = 12
        recovery.edgeInsets = NSEdgeInsets(top: 5, left: 12, bottom: 9, right: 10)
        recovery.translatesAutoresizingMaskIntoConstraints = false
        recovery.isHidden = true
        addSubview(recovery)
        NSLayoutConstraint.activate([
            recoveryTop,
            recovery.leadingAnchor.constraint(equalTo: leadingAnchor),
            recovery.trailingAnchor.constraint(equalTo: trailingAnchor),
        ])
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func attach(to desktop: NSWindow?) {
        heading.removeFromSuperview()
        menuButton.removeFromSuperview()
        height.constant = desktop == nil ? 30 : 0
        recoveryTop.constant = height.constant
        isHidden = desktop != nil && recovery.isHidden
        if let desktop {
            let menuWidth = ceil(menuButton.fittingSize.width) + 10
            // Leave room for the native window buttons even at the smallest supported width.
            let titleWidth = desktop.contentMinSize.width - menuWidth - 100
            install(heading, at: .left, width: titleWidth, in: desktop)
            install(menuButton, at: .right, width: menuWidth, in: desktop)
        } else {
            addSubview(heading)
            addSubview(menuButton)
            NSLayoutConstraint.activate([
                heading.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 12),
                heading.centerYAnchor.constraint(equalTo: topAnchor, constant: height.constant / 2),
                heading.trailingAnchor.constraint(lessThanOrEqualTo: menuButton.leadingAnchor, constant: -8),
                menuButton.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8),
                menuButton.centerYAnchor.constraint(equalTo: heading.centerYAnchor),
            ])
        }
    }

    private func install(_ group: NSView, at edge: NSLayoutConstraint.Attribute,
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

    enum Recovery: Equatable {
        case check, busy, restart(String), openRex
    }

    func update(_ badge: BadgeState, recoveryAction: Recovery) {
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
            message = "Mac notifications paused"
            showRecovery(recoveryAction)
        case .authRefused:
            problem = true
            message = "Daemon refused local token"
        }
        status.stringValue = message
        status.isHidden = message.isEmpty
        status.toolTip = message.isEmpty ? nil : message
        warning.isHidden = !problem
        let collapsed = badge.connection != .formatMismatch
        guard recovery.isHidden != collapsed else { return }
        recovery.isHidden = collapsed
        if collapsed {
            recoveryBottom.isActive = false
            height.isActive = true
        } else {
            height.isActive = false
            recoveryBottom.isActive = true
        }
        isHidden = collapsed && height.constant == 0
    }

    private func showRecovery(_ action: Recovery) {
        let reason = "The app and local service use different alert formats."
        let next: String
        switch action {
        case .check, .busy:
            next = "In Rex, open “Needs you” to see requests."
            recoveryButton.title = action == .check ? "Check for updates…" : "Checking for updates"
        case .restart(let version):
            next = "Vapor \(version) is ready to install."
            recoveryButton.title = "Restart to update…"
        case .openRex:
            next = "Install both from the same Vapor release."
            recoveryButton.title = "Open in Rex"
        }
        explanation.stringValue = "\(reason) \(next)"
        recoveryButton.isEnabled = action != .busy
        recoveryButton.setAccessibilityHelp(explanation.stringValue)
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
