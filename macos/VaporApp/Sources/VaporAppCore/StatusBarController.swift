// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import AppKit
import Foundation

/// Routes the menu bar item, live badge count, and right-click menu to the active screen.
@MainActor
public final class StatusBarController: NSObject {
    private let statusItem: NSStatusItem
    private let presentation: VaporPresentation
    public let popoverController: VaporPopoverController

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
        self.presentation = VaporPresentation(screen: screen, presentPopover: { [weak item] panel in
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

    private func configureStatusButton() {
        guard let button = statusItem.button else { return }
        button.image = VaporIcons.menuBarTemplateImage(showAttentionDot: false)
        button.imagePosition = .imageLeading
        button.target = self
        button.action = #selector(handleStatusItemClick(_:))
        button.sendAction(on: [.leftMouseUp, .rightMouseUp])
        button.setAccessibilityLabel("Vapor")
    }

    public func updateBadge(_ badge: BadgeState) {
        popoverController.updateBadge(badge)
        guard let button = statusItem.button else { return }

        let showDot = badge.blockingCount == 0 && badge.reviewCount > 0
        button.image = VaporIcons.menuBarTemplateImage(showAttentionDot: showDot)

        if badge.blockingCount > 0 {
            button.title = " \(badge.blockingCount)"
            button.toolTip = "Vapor: \(badge.blockingCount) waiting for you"
        } else if badge.reviewCount > 0 {
            button.title = ""
            button.toolTip = "Vapor: \(badge.reviewCount) ready for review"
        } else {
            button.title = ""
            button.toolTip = "Vapor"
        }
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
        guard let event = NSApp.currentEvent else {
            togglePopover()
            return
        }
        let isRightClick = event.type == .rightMouseUp ||
            (event.type == .leftMouseUp && event.modifierFlags.contains(.control))
        if isRightClick {
            closePopover()
            let menu = popoverController.buildContextMenu()
            statusItem.menu = menu
            sender.performClick(nil)
            statusItem.menu = nil
        } else {
            togglePopover()
        }
    }
}
