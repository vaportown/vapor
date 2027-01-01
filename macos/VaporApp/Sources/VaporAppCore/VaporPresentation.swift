// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit

extension NSWindow {
    /// Login and update launches stay in the menu bar until the person opens a window.
    func presentVaporWindow() {
        if NSApp.activationPolicy() != .regular { NSApp.setActivationPolicy(.regular) }
        NSApp.activate()
        if isMiniaturized { deminiaturize(nil) }
        makeKeyAndOrderFront(nil)
    }
}

/// Each host has its own identity. A late dismissal can only close the host it came from.
@MainActor
final class VaporPresentation: NSObject, NSPopoverDelegate, NSWindowDelegate {
    private let screen: VaporPopoverController
    private let presentPopover: @MainActor (NSPopover) -> Void
    private let presentWindow: @MainActor (NSWindow) -> Void
    private let preferences: UserDefaults?
    private var savedFrame: NSRect?
    private(set) var popover: NSPopover?
    private(set) var window: NSWindow?

    init(
        screen: VaporPopoverController,
        preferences: UserDefaults? = nil,
        presentPopover: @escaping @MainActor (NSPopover) -> Void,
        presentWindow: @escaping @MainActor (NSWindow) -> Void = { $0.presentVaporWindow() }
    ) {
        self.screen = screen
        self.preferences = preferences
        self.savedFrame = Self.loadFrame(from: preferences)
        self.presentPopover = presentPopover
        self.presentWindow = presentWindow
        super.init()
        screen.onRequestShow = { [weak self] in self?.showPopover() }
        screen.onRequestClose = { [weak self] in self?.close() }
        screen.onRequestMove = { [weak self] in
            guard let self else { return }
            if self.window == nil { self.showWindow() } else { self.showPopover() }
        }
        screen.onPresetChanged = { [weak self] preset in
            self?.popover?.contentSize = preset.size
            self?.window?.setContentSize(preset.size)
        }
    }

    static let frameKey = "town.vapor.app.windowFrame"

    static func loadFrame(from preferences: UserDefaults?) -> NSRect? {
        guard let values = preferences?.array(forKey: frameKey) as? [Double],
              values.count == 4, values.allSatisfy(\.isFinite),
              values[2] > 0, values[3] > 0 else { return nil }
        let frame = NSRect(x: values[0], y: values[1], width: values[2], height: values[3])
        return frame.maxX.isFinite && frame.maxY.isFinite ? frame : nil
    }

    // Keep the window on the display containing most of it. If that
    // display was unplugged, center the window on the main display.
    static func fit(_ frame: NSRect, to displays: [NSRect], minimum: NSSize) -> NSRect {
        guard var screen = displays.first else { return frame }
        var largest: CGFloat = 0
        for display in displays {
            let part = display.intersection(frame)
            let area = part.width * part.height
            if area > largest {
                screen = display
                largest = area
            }
        }
        let width = min(screen.width, max(minimum.width, frame.width))
        let height = min(screen.height, max(minimum.height, frame.height))
        let x = largest > 0 ? frame.minX : screen.midX - width / 2
        let y = largest > 0 ? frame.minY : screen.midY - height / 2
        return NSRect(x: max(screen.minX, min(x, screen.maxX - width)),
                      y: max(screen.minY, min(y, screen.maxY - height)),
                      width: width, height: height)
    }

    private func remember(_ desktop: NSWindow) {
        guard !desktop.isMiniaturized, !desktop.styleMask.contains(.fullScreen) else { return }
        let frame = desktop.frame
        guard !frame.isEmpty, savedFrame != frame else { return }
        savedFrame = frame
        preferences?.set([frame.minX, frame.minY, frame.width, frame.height].map { Double($0) },
                         forKey: Self.frameKey)
    }

    func windowDidMove(_ notification: Notification) {
        guard let window, notification.object as? NSWindow === window, !window.inLiveResize else { return }
        remember(window)
    }

    func windowDidEndLiveResize(_ notification: Notification) {
        guard let window, notification.object as? NSWindow === window else { return }
        remember(window)
    }

    var hasScreen: Bool { window != nil || popover != nil }

    var isFrontmost: Bool {
        popover?.isShown == true || window?.isKeyWindow == true
    }

    func showPopover() {
        if window != nil && screen.desktopView.hasComposition { return }
        if let popover {
            popover.contentViewController?.view.window?.makeKey()
            if let panel = screen.view.window { screen.restoreScreenFocus(in: panel) }
            return
        }
        // Show an empty container first. AppKit can decline to show a popover
        // when its status item is offscreen. Keep the window intact in that case.
        let panel = NSPopover()
        let container = NSViewController()
        container.view = NSView(frame: NSRect(origin: .zero, size: screen.sizePreset.size))
        panel.contentViewController = container
        panel.behavior = .transient
        panel.animates = false
        panel.delegate = self
        presentPopover(panel)
        guard let panelWindow = container.view.window else {
            panel.close()
            if window == nil { showWindow() }
            return
        }

        let previous = window
        window = nil
        popover = panel
        attach(to: container.view, desktop: nil)
        if let previous {
            remember(previous)
            previous.close()
        }
        panelWindow.makeKey()
    }

    func showWindow() {
        if popover != nil && screen.desktopView.hasComposition { return }
        if let window {
            presentWindow(window)
            screen.restoreScreenFocus(in: window)
            return
        }
        let desktop = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1164, height: 726),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered, defer: false
        )
        desktop.title = "Vapor"
        desktop.titleVisibility = .hidden
        desktop.isReleasedWhenClosed = false
        desktop.tabbingMode = .disallowed
        desktop.contentMinSize = NSSize(width: PopoverSizePreset.narrow.size.width, height: 320)
        desktop.delegate = self
        desktop.acceptsMouseMovedEvents = true
        if savedFrame == nil { desktop.center() }
        let screens = NSScreen.screens
        let primary = NSScreen.main ?? screens.first
        let displays = [primary?.visibleFrame].compactMap { $0 }
            + screens.filter { $0 !== primary }.map(\.visibleFrame)
        let minimum = desktop.frameRect(forContentRect: NSRect(origin: .zero, size: desktop.contentMinSize))
        let frame = Self.fit(savedFrame ?? desktop.frame, to: displays, minimum: minimum.size)
        desktop.setFrame(frame, display: false)
        guard let container = desktop.contentView else { return }
        let previous = popover
        popover = nil
        window = desktop
        attach(to: container, desktop: desktop)
        previous?.close()
        presentWindow(desktop)
    }

    private func attach(to container: NSView, desktop: NSWindow?) {
        // A transfer keeps focus in Vapor. Do not send a terminal blur and focus pair.
        let restoreFocus = screen.desktopView.focusAfterMove()
        screen.terminalView.movingBetweenHosts = screen.view.window != nil
        defer { screen.terminalView.movingBetweenHosts = false }
        screen.view.window?.makeFirstResponder(nil)
        screen.view.removeFromSuperview()
        screen.view.frame = container.bounds
        screen.view.autoresizingMask = [.width, .height]
        container.addSubview(screen.view)
        screen.screenDidOpen(in: desktop)
        restoreFocus?()
    }

    func close() {
        if let window {
            window.close()
        } else {
            popover?.close()
        }
    }

    func popoverDidClose(_ notification: Notification) {
        guard let closed = notification.object as? NSPopover, closed === popover else { return }
        popover = nil
        detach()
    }

    func windowWillClose(_ notification: Notification) {
        guard let closed = notification.object as? NSWindow, closed === window else { return }
        remember(closed)
        window = nil
        detach()
    }

    private func detach() {
        screen.view.window?.makeFirstResponder(nil)
        screen.view.removeFromSuperview()
        screen.screenDidClose()
    }
}
