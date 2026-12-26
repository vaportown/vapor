// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import AppKit
import Foundation

/// Owns the macOS menu bar `NSStatusItem`, live badge count, right-click menu, and `NSPopover`.
public final class StatusBarController: NSObject, NSPopoverDelegate {
    private let statusItem: NSStatusItem
    private let popover: NSPopover
    public let popoverController: VaporPopoverController
    private var globalClickMonitor: Any?

    public var onRequestOpenInRex: (() -> Void)? {
        didSet { popoverController.onRequestOpenInRex = onRequestOpenInRex }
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
        self.statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        self.popover = NSPopover()
        self.popoverController = VaporPopoverController(daemonClient: daemonClient)
        super.init()

        popover.contentViewController = popoverController
        popover.contentSize = popoverController.sizePreset.size
        popover.behavior = .transient
        popover.animates = true
        popover.delegate = self

        popoverController.onRequestShow = { [weak self] in
            self?.showPopover()
        }
        popoverController.onRequestClose = { [weak self] in
            self?.closePopover()
        }
        popoverController.onPresetChanged = { [weak self] preset in
            self?.popover.contentSize = preset.size
        }

        configureStatusButton()
        updateBadge(BadgeState())
    }

    deinit {
        removeGlobalClickMonitor()
    }

    public var isPopoverShown: Bool {
        popover.isShown
    }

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
        guard let button = statusItem.button else { return }
        if popover.isShown {
            NSApp.activate(ignoringOtherApps: true)
            popover.contentViewController?.view.window?.makeKey()
            popoverController.popoverDidOpen()
            return
        }
        popover.contentSize = popoverController.sizePreset.size
        NSApp.activate(ignoringOtherApps: true)
        popover.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
        popover.contentViewController?.view.window?.makeKey()
        popoverController.popoverDidOpen()
        installGlobalClickMonitor()
    }

    public func closePopover() {
        if popover.isShown {
            popover.performClose(nil)
        }
    }

    public func togglePopover() {
        if popover.isShown {
            closePopover()
        } else {
            showPopover()
        }
    }

    public func handleMemoryPressure() {
        popoverController.handleMemoryPressure()
    }

    public func shutdown() {
        removeGlobalClickMonitor()
        closePopover()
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

    // MARK: - NSPopoverDelegate

    public func popoverDidClose(_ notification: Notification) {
        removeGlobalClickMonitor()
        popoverController.popoverDidClose()
    }

    private func installGlobalClickMonitor() {
        removeGlobalClickMonitor()
        globalClickMonitor = NSEvent.addGlobalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown]) { [weak self] _ in
            self?.closePopover()
        }
    }

    private func removeGlobalClickMonitor() {
        if let monitor = globalClickMonitor {
            NSEvent.removeMonitor(monitor)
            globalClickMonitor = nil
        }
    }
}
