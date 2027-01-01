// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit
import Foundation

/// Routes the menu bar item, live badge count, and right-click menu to the active screen.
@MainActor
public final class StatusBarController: NSObject {
    private let statusItem: NSStatusItem
    private let presentation: VaporPresentation
    private let clickHelp = "Click to open the window. Option-click for the small view. Right-click for options."
    public let popoverController: VaporPopoverController
    var onRequestWindow: (() -> Void)?

    public var onRequestOpenInRex: (() -> Void)? {
        didSet { popoverController.onRequestOpenInRex = onRequestOpenInRex }
    }
    public var onRequestMissionChecks: (() -> Void)? {
        didSet { popoverController.onRequestMissionChecks = onRequestMissionChecks }
    }
    public var onRequestQuit: (() -> Void)? {
        didSet { popoverController.onRequestQuit = onRequestQuit }
    }
    public var onRequestToggleLaunchAtLogin: (() -> Void)? {
        didSet { popoverController.onRequestToggleLaunchAtLogin = onRequestToggleLaunchAtLogin }
    }
    public var isLaunchAtLoginEnabled: (() -> Bool)? {
        didSet { popoverController.isLaunchAtLoginEnabled = isLaunchAtLoginEnabled }
    }

    public init(daemonClient: DaemonClient) {
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        self.statusItem = item
        let screen = VaporPopoverController(daemonClient: daemonClient)
        self.popoverController = screen
        self.presentation = VaporPresentation(screen: screen, preferences: .standard, presentPopover: { [weak item] panel in
            guard let button = item?.button, button.window != nil else { return }
            NSApp.activate()
            panel.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
        })
        super.init()

        configureStatusButton()
        updateBadge(BadgeState())
    }

    public var isPopoverShown: Bool {
        presentation.popover?.isShown == true
    }

    var isScreenInFront: Bool { presentation.isFrontmost }
    var hasScreen: Bool { presentation.hasScreen }

    private func configureStatusButton() {
        guard let button = statusItem.button else { return }
        button.image = VaporIcons.menuBarTemplateImage(showAttentionDot: false)
        button.imagePosition = .imageLeading
        button.target = self
        button.action = #selector(handleStatusItemClick(_:))
        button.sendAction(on: [.leftMouseUp, .rightMouseUp])
        button.setAccessibilityLabel("Vapor")
        button.setAccessibilityHelp(clickHelp)
    }

    public func updateBadge(_ badge: BadgeState) {
        popoverController.updateBadge(badge)
        guard let button = statusItem.button else { return }

        let showDot = badge.blockingCount == 0 && badge.reviewCount > 0
        button.image = VaporIcons.menuBarTemplateImage(showAttentionDot: showDot)

        let summary: String
        if badge.blockingCount > 0 {
            button.title = " \(badge.blockingCount)"
            summary = "Vapor: \(badge.blockingCount) waiting for you"
        } else if badge.reviewCount > 0 {
            button.title = ""
            summary = "Vapor: \(badge.reviewCount) ready for review"
        } else {
            button.title = ""
            summary = "Vapor"
        }
        button.toolTip = summary + "\n" + clickHelp
    }

    public func showPopover() {
        presentation.showPopover()
    }

    public func showWindow() {
        presentation.showWindow()
    }

    public func closePopover() {
        presentation.popover?.close()
    }

    public func togglePopover() {
        if isPopoverShown {
            closePopover()
        } else {
            showPopover()
        }
    }

    public func handleMemoryPressure() {
        popoverController.handleMemoryPressure()
    }

    public func shutdown() {
        presentation.close()
        popoverController.teardownTerminalNow(waitForExit: true)
    }

    @objc private func handleStatusItemClick(_ sender: NSStatusBarButton) {
        let event = NSApp.currentEvent
        switch Self.clickAction(type: event?.type, modifiers: event?.modifierFlags ?? []) {
        case .options:
            closePopover()
            let menu = popoverController.buildContextMenu()
            statusItem.menu = menu
            sender.performClick(nil)
            statusItem.menu = nil
        case .compact:
            togglePopover()
        case .window:
            if let onRequestWindow { onRequestWindow() } else { showWindow() }
        }
    }

    enum ClickAction { case window, compact, options }

    static func clickAction(type: NSEvent.EventType?, modifiers: NSEvent.ModifierFlags) -> ClickAction {
        if type == .rightMouseUp || (type == .leftMouseUp && modifiers.contains(.control)) { return .options }
        if type == .leftMouseUp && modifiers.contains(.option) { return .compact }
        return .window
    }
}
