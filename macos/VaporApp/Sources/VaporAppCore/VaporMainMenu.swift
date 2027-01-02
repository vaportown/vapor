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

        for menu in [app, Self.edit(), Self.session(), Self.reading(), window] {
            main.addItem(withTitle: menu.title, action: nil, keyEquivalent: "").submenu = menu
        }
    }

    static func session() -> NSMenu {
        let menu = NSMenu(title: "Session")
        menu.addItem(withTitle: "Go To…", action: #selector(DesktopView.choosePage(_:)), keyEquivalent: "k")
        menu.addItem(withTitle: "Reply to Session", action: #selector(DesktopView.replyToSelection(_:)), keyEquivalent: "r")
        menu.addItem(withTitle: "Return to Prompt", action: #selector(DesktopView.returnToPrompt(_:)), keyEquivalent: "n")
        menu.addItem(.separator())
        menu.addItem(withTitle: "Choose Destination…", action: #selector(DesktopView.chooseTarget(_:)), keyEquivalent: "")
        menu.addItem(withTitle: "Insert File or Folder Paths…", action: #selector(DesktopView.insertPaths(_:)), keyEquivalent: "o")
            .keyEquivalentModifierMask = [.command, .shift]
        menu.addItem(withTitle: "Review Draft…", action: #selector(DesktopView.previewDraft(_:)), keyEquivalent: "\r")
            .keyEquivalentModifierMask = [.command, .shift]
        return menu
    }

    /// Target the window's responder chain, including its editor and search field.
    static func reading() -> NSMenu {
        let view = NSMenu(title: "View")
        view.addItem(withTitle: "Back", action: #selector(DesktopView.visitPrevious(_:)), keyEquivalent: "[")
        view.addItem(withTitle: "Forward", action: #selector(DesktopView.visitNext(_:)), keyEquivalent: "]")
        view.addItem(.separator())
        view.addItem(withTitle: "Find Sessions…", action: #selector(DesktopView.findSessions(_:)), keyEquivalent: "f")
        view.addItem(withTitle: "Find in Reader…", action: #selector(DesktopView.findInReader(_:)), keyEquivalent: "f")
            .keyEquivalentModifierMask = [.command, .shift]
        view.addItem(withTitle: "Open Reference Copy", action: #selector(DesktopView.pinReader(_:)), keyEquivalent: "p")
            .keyEquivalentModifierMask = [.command, .shift]
        view.addItem(withTitle: "Find Next", action: #selector(DesktopView.findNext(_:)), keyEquivalent: "g")
        view.addItem(withTitle: "Find Previous", action: #selector(DesktopView.findPrevious(_:)), keyEquivalent: "g")
            .keyEquivalentModifierMask = [.command, .shift]
        view.addItem(withTitle: "Filter Sessions…", action: #selector(DesktopView.filterSessions(_:)), keyEquivalent: "f")
            .keyEquivalentModifierMask = [.command, .option]
        view.addItem(withTitle: "Hide Sidebar", action: #selector(DesktopView.toggleSessions(_:)), keyEquivalent: "s")
            .keyEquivalentModifierMask = [.control, .command]
        view.addItem(withTitle: "Narrower Sidebar", action: #selector(DesktopView.narrowerSidebar(_:)), keyEquivalent: "")
        view.addItem(withTitle: "Wider Sidebar", action: #selector(DesktopView.widerSidebar(_:)), keyEquivalent: "")
        view.addItem(withTitle: "Reset Sidebar Width", action: #selector(DesktopView.resetSidebar(_:)), keyEquivalent: "")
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
        edit.addItem(withTitle: "Copy Text Block", action: #selector(DesktopView.copyTextBlock(_:)), keyEquivalent: "c")
            .keyEquivalentModifierMask = [.command, .option]
        edit.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        edit.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        return edit
    }
}
