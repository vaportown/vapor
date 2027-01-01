// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit

@MainActor
struct VaporMainMenu {
    let main = NSMenu()
    let window = NSMenu(title: "Window")

    init(delegate: VaporAppDelegate) {
        let app = NSMenu(title: "Vapor")
        app.addItem(withTitle: "About Vapor", action: #selector(NSApplication.orderFrontStandardAboutPanel(_:)), keyEquivalent: "")
        app.addItem(.separator())
        app.addItem(withTitle: "Hide Vapor", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        app.addItem(withTitle: "Hide Others", action: #selector(NSApplication.hideOtherApplications(_:)), keyEquivalent: "h")
            .keyEquivalentModifierMask = [.command, .option]
        app.addItem(withTitle: "Show All", action: #selector(NSApplication.unhideAllApplications(_:)), keyEquivalent: "")
        app.addItem(.separator())
        app.addItem(withTitle: "Quit Vapor", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")

        window.addItem(withTitle: "Show Vapor", action: #selector(VaporAppDelegate.showVaporWindow(_:)), keyEquivalent: "0")
            .target = delegate
        window.addItem(.separator())
        window.addItem(withTitle: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        window.addItem(withTitle: "Zoom", action: #selector(NSWindow.performZoom(_:)), keyEquivalent: "")
        window.addItem(withTitle: "Close", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")

        for menu in [app, Self.edit(), Self.reading(), window] {
            main.addItem(withTitle: menu.title, action: nil, keyEquivalent: "").submenu = menu
        }
    }

    /// Target the window's responder chain, including its editor and search field.
    static func reading() -> NSMenu {
        let view = NSMenu(title: "View")
        view.addItem(withTitle: "Find Sessions…", action: #selector(DesktopView.findSessions(_:)), keyEquivalent: "f")
        view.addItem(withTitle: "Show Summary", action: #selector(DesktopView.showSummary(_:)), keyEquivalent: "")
        view.addItem(withTitle: "Focus Prompt", action: #selector(DesktopView.focusPrompt(_:)), keyEquivalent: "l")
        view.addItem(.separator())
        view.addItem(withTitle: "Larger Text", action: #selector(DesktopView.enlargeText(_:)), keyEquivalent: "+")
        view.addItem(withTitle: "Smaller Text", action: #selector(DesktopView.shrinkText(_:)), keyEquivalent: "-")
        view.addItem(withTitle: "Actual Size", action: #selector(DesktopView.actualSize(_:)), keyEquivalent: "0")
            .keyEquivalentModifierMask = [.command, .option]
        view.addItem(withTitle: "Compact Rows", action: #selector(DesktopView.changeDensity(_:)), keyEquivalent: "")
        view.addItem(.separator())
        view.addItem(withTitle: "Show Terminal", action: #selector(DesktopView.showTerminal(_:)), keyEquivalent: "")
        return view
    }

    /// Leave the target unset so a text field in another window handles its own edits.
    static func edit() -> NSMenu {
        let edit = NSMenu(title: "Edit")
        edit.addItem(withTitle: "Undo", action: #selector(TerminalCanvasView.undo(_:)), keyEquivalent: "z")
        edit.addItem(withTitle: "Redo", action: #selector(TerminalCanvasView.redo(_:)), keyEquivalent: "z")
            .keyEquivalentModifierMask = [.command, .shift]
        edit.addItem(.separator())
        edit.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        edit.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        edit.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        edit.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        return edit
    }
}
