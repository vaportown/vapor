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
    private var savedFrame: NSRect?
    private(set) var popover: NSPopover?
    private(set) var window: NSWindow?

    init(
        screen: VaporPopoverController,
        presentPopover: @escaping @MainActor (NSPopover) -> Void,
        presentWindow: @escaping @MainActor (NSWindow) -> Void = { $0.presentVaporWindow() }
    ) {
        self.screen = screen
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

    var hasScreen: Bool { window != nil || popover != nil }

    var isFrontmost: Bool {
        popover?.isShown == true || window?.isKeyWindow == true
    }

    func showPopover() {
        if window != nil && screen.desktopView.hasComposition { return }
        if let popover {
            popover.contentViewController?.view.window?.makeKey()
            screen.view.window?.makeFirstResponder(screen.screenResponder)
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
            savedFrame = previous.frame
            previous.close()
        }
        panelWindow.makeKey()
    }

    func showWindow() {
        if popover != nil && screen.desktopView.hasComposition { return }
        if let window {
            presentWindow(window)
            window.makeFirstResponder(screen.screenResponder)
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
        if let savedFrame {
            desktop.setFrame(savedFrame, display: false)
        } else {
            desktop.center()
        }
        if let visible = desktop.screen?.visibleFrame ?? NSScreen.main?.visibleFrame {
            var frame = desktop.frame
            frame.size.width = min(frame.width, visible.width)
            frame.size.height = min(frame.height, visible.height)
            frame.origin.x = max(visible.minX, min(frame.minX, visible.maxX - frame.width))
            frame.origin.y = max(visible.minY, min(frame.minY, visible.maxY - frame.height))
            desktop.setFrame(frame, display: false)
        }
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
        screen.terminalView.movingBetweenHosts = screen.view.window != nil
        defer { screen.terminalView.movingBetweenHosts = false }
        screen.view.window?.makeFirstResponder(nil)
        screen.view.removeFromSuperview()
        screen.view.frame = container.bounds
        screen.view.autoresizingMask = [.width, .height]
        container.addSubview(screen.view)
        screen.screenDidOpen(in: desktop)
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
        savedFrame = closed.frame
        window = nil
        detach()
    }

    private func detach() {
        screen.view.window?.makeFirstResponder(nil)
        screen.view.removeFromSuperview()
        screen.screenDidClose()
    }
}
