// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import AppKit
import Foundation

private final class ScreenHeader: NSView {
    override func draw(_ dirtyRect: NSRect) {
        NSColor.windowBackgroundColor.setFill()
        bounds.fill()
    }
}

public enum PopoverSizePreset: String, CaseIterable, Sendable {
    case narrow
    case wide

    public var size: NSSize {
        switch self {
        case .narrow:
            return NSSize(width: 480, height: 560)
        case .wide:
            return NSSize(width: 880, height: 640)
        }
    }

    public var toggled: PopoverSizePreset {
        self == .narrow ? .wide : .narrow
    }

    public static let defaultsKey = "town.vapor.app.popoverSizePreset"

    public static func load(from defaults: UserDefaults = .standard) -> PopoverSizePreset {
        guard let raw = defaults.string(forKey: defaultsKey),
              let preset = PopoverSizePreset(rawValue: raw)
        else {
            return .narrow
        }
        return preset
    }

    public func save(to defaults: UserDefaults = .standard) {
        defaults.set(rawValue, forKey: Self.defaultsKey)
    }
}

/// One header, terminal, and child process move between the menu bar and the window.
public final class VaporPopoverController: NSViewController {
    public var onRequestOpenInRex: (() -> Void)?
    public var onRequestShow: (() -> Void)?
    public var onRequestClose: (() -> Void)?
    var onRequestMove: (() -> Void)?
    public var onRequestQuit: (() -> Void)?
    public var onRequestToggleLaunchAtLogin: (() -> Void)?
    public var isLaunchAtLoginEnabled: (() -> Bool)?
    public var onPresetChanged: ((PopoverSizePreset) -> Void)?

    public private(set) var sizePreset: PopoverSizePreset
    public var idleTeardownSeconds: TimeInterval = 10.0

    private let daemonClient: DaemonClient
    private let defaults: UserDefaults

    private let headerView = ScreenHeader()
    private let statusDot = NSView()
    private let titleLabel = NSTextField(labelWithString: "Vapor")
    private let statusLabel = NSTextField(labelWithString: "")
    private let widthButton = NSButton()
    let moveButton = NSButton()
    let layoutButton = NSButton()
    private let openRexButton = NSButton()
    private let menuButton = NSButton()
    private let separator = NSBox()
    public let terminalView = TerminalCanvasView(frame: .zero, fontSize: 12.5)
    private let bannerContainer = NSView()
    private let bannerLabel = NSTextField(labelWithString: "")
    private let restartButton = NSButton()

    private(set) var engine: GhosttyTerminalEngine?
    private(set) var pty: PTYSession?
    private var redraw: TerminalRedraw?
    private var sessionGeneration: UInt64 = 0
    private(set) var idleTeardownWorkItem: DispatchWorkItem?
    private var isOpen = false
    private var inDesktopWindow = false
    private var currentBadge = BadgeState()
    var wake: WakeState? {
        didSet { if oldValue != wake { wakeError = nil } }
    }
    private var wakeError: String?
    private var changingWake = false

    public init(
        daemonClient: DaemonClient,
        defaults: UserDefaults = .standard
    ) {
        self.daemonClient = daemonClient
        self.defaults = defaults
        self.sizePreset = PopoverSizePreset.load(from: defaults)
        super.init(nibName: nil, bundle: nil)
    }

    @available(*, unavailable)
    public required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    deinit {
        idleTeardownWorkItem?.cancel()
        idleTeardownWorkItem = nil
        pty?.stop(waitForExit: false)
        pty = nil
        engine?.close()
        engine = nil
        if Thread.isMainThread {
            terminalView.detach()
        }
    }

    public var isTerminalRunning: Bool {
        pty != nil && engine != nil
    }

    public override func loadView() {
        let root = NSView(frame: NSRect(origin: .zero, size: sizePreset.size))
        root.wantsLayer = true
        self.view = root
        buildLayout(in: root)
        updateHeaderAppearance()
        updatePresetButton()
        updateBadge(currentBadge)
    }

    private func buildLayout(in root: NSView) {
        headerView.translatesAutoresizingMaskIntoConstraints = false
        separator.translatesAutoresizingMaskIntoConstraints = false
        terminalView.translatesAutoresizingMaskIntoConstraints = false
        bannerContainer.translatesAutoresizingMaskIntoConstraints = false

        separator.boxType = .separator

        statusDot.wantsLayer = true
        statusDot.translatesAutoresizingMaskIntoConstraints = false
        statusDot.layer?.cornerRadius = 4

        titleLabel.font = .systemFont(ofSize: 12.5, weight: .semibold)
        titleLabel.textColor = .labelColor
        titleLabel.setContentCompressionResistancePriority(.required, for: .horizontal)
        titleLabel.translatesAutoresizingMaskIntoConstraints = false

        statusLabel.font = .systemFont(ofSize: 11.5, weight: .regular)
        statusLabel.textColor = .secondaryLabelColor
        statusLabel.lineBreakMode = .byTruncatingTail
        statusLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        statusLabel.translatesAutoresizingMaskIntoConstraints = false

        widthButton.bezelStyle = .accessoryBarAction
        widthButton.isBordered = true
        widthButton.font = .systemFont(ofSize: 11.5, weight: .medium)
        widthButton.setContentCompressionResistancePriority(.required, for: .horizontal)
        widthButton.target = self
        widthButton.action = #selector(toggleWidthPreset)
        widthButton.translatesAutoresizingMaskIntoConstraints = false

        for button in [layoutButton, moveButton] {
            button.bezelStyle = .accessoryBarAction
            button.isBordered = true
            button.font = .systemFont(ofSize: 11.5, weight: .medium)
            button.setContentCompressionResistancePriority(.required, for: .horizontal)
            button.target = self
            button.translatesAutoresizingMaskIntoConstraints = false
        }
        moveButton.action = #selector(moveClicked)
        layoutButton.title = "Layout"
        layoutButton.toolTip = "Preview the session layout (⌃O)"
        layoutButton.setAccessibilityLabel("Preview the session layout")
        layoutButton.action = #selector(layoutClicked)
        layoutButton.isEnabled = false
        updateMoveButton()

        openRexButton.title = "Open in Rex"
        openRexButton.setAccessibilityLabel(openRexButton.title)
        if let icon = NSImage(systemSymbolName: "terminal", accessibilityDescription: openRexButton.title) {
            openRexButton.image = icon
            openRexButton.imagePosition = .imageOnly
        }
        openRexButton.bezelStyle = .accessoryBarAction
        openRexButton.isBordered = true
        openRexButton.font = .systemFont(ofSize: 11.5, weight: .medium)
        openRexButton.toolTip = "Open the Vapor screen in Rex (⌘O)"
        openRexButton.setContentCompressionResistancePriority(.required, for: .horizontal)
        openRexButton.target = self
        openRexButton.action = #selector(openInRexClicked)
        openRexButton.translatesAutoresizingMaskIntoConstraints = false

        menuButton.title = "⋯"
        menuButton.bezelStyle = .accessoryBarAction
        menuButton.isBordered = true
        menuButton.font = .systemFont(ofSize: 12, weight: .semibold)
        menuButton.toolTip = "More options"
        menuButton.setAccessibilityLabel("More options")
        menuButton.setContentCompressionResistancePriority(.required, for: .horizontal)
        menuButton.target = self
        menuButton.action = #selector(showOptionsMenu(_:))
        menuButton.translatesAutoresizingMaskIntoConstraints = false

        headerView.addSubview(statusDot)
        headerView.addSubview(titleLabel)
        headerView.addSubview(statusLabel)
        headerView.addSubview(moveButton)
        headerView.addSubview(layoutButton)
        headerView.addSubview(widthButton)
        headerView.addSubview(openRexButton)
        headerView.addSubview(menuButton)

        bannerContainer.wantsLayer = true
        bannerContainer.layer?.cornerRadius = 6
        bannerContainer.isHidden = true

        bannerLabel.font = .systemFont(ofSize: 12, weight: .regular)
        bannerLabel.textColor = .labelColor
        bannerLabel.maximumNumberOfLines = 3
        bannerLabel.lineBreakMode = .byWordWrapping
        bannerLabel.translatesAutoresizingMaskIntoConstraints = false

        restartButton.title = "Restart view"
        restartButton.bezelStyle = .rounded
        restartButton.controlSize = .small
        restartButton.target = self
        restartButton.action = #selector(restartTerminalClicked)
        restartButton.translatesAutoresizingMaskIntoConstraints = false

        bannerContainer.addSubview(bannerLabel)
        bannerContainer.addSubview(restartButton)

        root.addSubview(headerView)
        root.addSubview(separator)
        root.addSubview(terminalView)
        root.addSubview(bannerContainer)

        NSLayoutConstraint.activate([
            headerView.topAnchor.constraint(equalTo: root.topAnchor),
            headerView.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            headerView.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            headerView.heightAnchor.constraint(equalToConstant: 36),

            statusDot.leadingAnchor.constraint(equalTo: headerView.leadingAnchor, constant: 12),
            statusDot.centerYAnchor.constraint(equalTo: headerView.centerYAnchor),
            statusDot.widthAnchor.constraint(equalToConstant: 8),
            statusDot.heightAnchor.constraint(equalToConstant: 8),

            titleLabel.leadingAnchor.constraint(equalTo: statusDot.trailingAnchor, constant: 7),
            titleLabel.centerYAnchor.constraint(equalTo: headerView.centerYAnchor),

            statusLabel.leadingAnchor.constraint(equalTo: titleLabel.trailingAnchor, constant: 8),
            statusLabel.centerYAnchor.constraint(equalTo: headerView.centerYAnchor),
            statusLabel.trailingAnchor.constraint(lessThanOrEqualTo: layoutButton.leadingAnchor, constant: -8),

            menuButton.trailingAnchor.constraint(equalTo: headerView.trailingAnchor, constant: -10),
            menuButton.centerYAnchor.constraint(equalTo: headerView.centerYAnchor),

            moveButton.trailingAnchor.constraint(equalTo: menuButton.leadingAnchor, constant: -6),
            moveButton.centerYAnchor.constraint(equalTo: headerView.centerYAnchor),

            openRexButton.trailingAnchor.constraint(equalTo: moveButton.leadingAnchor, constant: -6),
            openRexButton.centerYAnchor.constraint(equalTo: headerView.centerYAnchor),

            widthButton.trailingAnchor.constraint(equalTo: openRexButton.leadingAnchor, constant: -6),
            widthButton.centerYAnchor.constraint(equalTo: headerView.centerYAnchor),

            layoutButton.trailingAnchor.constraint(equalTo: widthButton.leadingAnchor, constant: -6),
            layoutButton.centerYAnchor.constraint(equalTo: headerView.centerYAnchor),

            separator.topAnchor.constraint(equalTo: headerView.bottomAnchor),
            separator.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            separator.trailingAnchor.constraint(equalTo: root.trailingAnchor),

            terminalView.topAnchor.constraint(equalTo: separator.bottomAnchor),
            terminalView.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            terminalView.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            terminalView.bottomAnchor.constraint(equalTo: root.bottomAnchor),

            bannerContainer.leadingAnchor.constraint(equalTo: root.leadingAnchor, constant: 16),
            bannerContainer.trailingAnchor.constraint(equalTo: root.trailingAnchor, constant: -16),
            bannerContainer.centerYAnchor.constraint(equalTo: terminalView.centerYAnchor),

            bannerLabel.topAnchor.constraint(equalTo: bannerContainer.topAnchor, constant: 12),
            bannerLabel.leadingAnchor.constraint(equalTo: bannerContainer.leadingAnchor, constant: 12),
            bannerLabel.trailingAnchor.constraint(equalTo: bannerContainer.trailingAnchor, constant: -12),

            restartButton.topAnchor.constraint(equalTo: bannerLabel.bottomAnchor, constant: 10),
            restartButton.leadingAnchor.constraint(equalTo: bannerContainer.leadingAnchor, constant: 12),
            restartButton.bottomAnchor.constraint(equalTo: bannerContainer.bottomAnchor, constant: -12),
        ])

        terminalView.onWriteInput = { [weak self] data in
            self?.pty?.write(data)
        }
        terminalView.onResizeGrid = { [weak self] cols, rows, cellW, cellH in
            let wPx = UInt16(clamping: UInt32(cols) * cellW)
            let hPx = UInt16(clamping: UInt32(rows) * cellH)
            self?.pty?.resize(cols: cols, rows: rows, widthPx: wPx, heightPx: hPx)
        }
        terminalView.onRequestOpenInRex = { [weak self] in
            self?.onRequestOpenInRex?()
        }
        terminalView.onRequestClosePopover = { [weak self] in
            self?.onRequestClose?()
        }
        terminalView.onRequestMove = { [weak self] in
            self?.onRequestMove?()
        }
        terminalView.onCompositionChange = { [weak self] composing in
            guard let self else { return }
            self.layoutButton.isEnabled = self.isTerminalRunning && !composing
        }
        terminalView.onRequestSizePreset = { [weak self] index in
            self?.applySizePreset(index == 0 ? .narrow : .wide)
        }
        terminalView.onRequestQuit = { [weak self] in
            self?.onRequestQuit?()
        }
    }

    // MARK: - Screen Lifecycle

    func screenDidOpen(inWindow: Bool) {
        inDesktopWindow = inWindow
        isOpen = true
        idleTeardownWorkItem?.cancel()
        idleTeardownWorkItem = nil
        ensureViewLoaded()
        updateMoveButton()
        updatePresetButton()
        view.layoutSubtreeIfNeeded()
        if !isTerminalRunning {
            startTerminal()
        }
        view.window?.makeFirstResponder(terminalView)
    }

    func screenDidClose() {
        guard isOpen else { return }
        inDesktopWindow = false
        isOpen = false
        scheduleIdleTeardown()
    }

    public func handleMemoryPressure() {
        if !isOpen {
            teardownTerminalNow()
        }
    }

    public func updateBadge(_ badge: BadgeState) {
        currentBadge = badge
        guard isViewLoaded else { return }
        switch badge.connection {
        case .connected:
            if badge.blockingCount > 0 {
                statusDot.layer?.backgroundColor = VaporIcons.accentOrange.cgColor
                statusLabel.stringValue = "Needs you · \(badge.blockingCount)"
            } else if badge.reviewCount > 0 {
                statusDot.layer?.backgroundColor = VaporIcons.accentOrange.withAlphaComponent(0.7).cgColor
                let noun = badge.reviewCount == 1 ? "review" : "reviews"
                statusLabel.stringValue = "\(badge.reviewCount) \(noun)"
            } else {
                statusDot.layer?.backgroundColor = VaporIcons.healthyGreen.cgColor
                statusLabel.stringValue = ""
            }
        case .connecting:
            statusDot.layer?.backgroundColor = NSColor.systemYellow.cgColor
            statusLabel.stringValue = "Connecting"
        case .offline(let reason):
            statusDot.layer?.backgroundColor = NSColor.secondaryLabelColor.cgColor
            statusLabel.stringValue = reason
        case .formatMismatch:
            statusDot.layer?.backgroundColor = NSColor.systemOrange.cgColor
            statusLabel.stringValue = "Update Vapor to sync notifications"
        case .authRefused:
            statusDot.layer?.backgroundColor = NSColor.systemRed.cgColor
            statusLabel.stringValue = "Daemon refused local token"
        }
        statusLabel.toolTip = statusLabel.stringValue.isEmpty ? nil : statusLabel.stringValue
    }

    public func applySizePreset(_ preset: PopoverSizePreset) {
        if !inDesktopWindow {
            guard sizePreset != preset else { return }
            sizePreset = preset
            preset.save(to: defaults)
        }
        onPresetChanged?(preset)
        updatePresetButton()
    }

    public func restartTerminal() {
        teardownTerminalNow()
        if !isOpen {
            onRequestShow?()
            return
        }
        startTerminal()
        view.window?.makeFirstResponder(terminalView)
    }

    public func teardownTerminalNow(waitForExit: Bool = false) {
        sessionGeneration &+= 1
        redraw = nil
        idleTeardownWorkItem?.cancel()
        idleTeardownWorkItem = nil
        terminalView.detach()
        pty?.stop(waitForExit: waitForExit)
        pty = nil
        engine?.close()
        engine = nil
        layoutButton.isEnabled = false
    }

    // MARK: - Terminal Startup

    private func startTerminal() {
        hideBanner()
        guard let vaporPath = daemonClient.vaporBinaryPath() else {
            showBanner("Could not find the `vapor` command. Install Vapor or add it to PATH, then click Restart view.")
            return
        }

        let grid = terminalView.computeGridSize(for: terminalView.bounds.size)
        let metrics = terminalView.metrics
        let isDark = view.effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua

        let newEngine: GhosttyTerminalEngine
        do {
            newEngine = try GhosttyTerminalEngine(
                cols: grid.cols,
                rows: grid.rows,
                cellWidthPx: metrics.widthPx,
                cellHeightPx: metrics.heightPx,
                isDark: isDark
            )
        } catch {
            showBanner("Could not start the embedded terminal renderer.")
            return
        }

        let widthPx = UInt16(clamping: UInt32(grid.cols) * metrics.widthPx)
        let heightPx = UInt16(clamping: UInt32(grid.rows) * metrics.heightPx)
        sessionGeneration &+= 1
        let expectedGeneration = sessionGeneration

        let newPTY: PTYSession
        let updates = TerminalRedraw(engine: newEngine) { [weak terminalView] in
            terminalView?.needsDisplay = true
        }
        let signal = updates.signal
        do {
            newPTY = try PTYSession(
                executablePath: vaporPath,
                arguments: ["--here"],
                workingDirectory: FileManager.default.homeDirectoryForCurrentUser.path,
                cols: grid.cols,
                rows: grid.rows,
                widthPx: widthPx,
                heightPx: heightPx,
                autoStart: false,
                onOutput: { [weak newEngine] data in
                    guard let newEngine else { return }
                    newEngine.writeVT(data)
                    signal()
                },
                onExit: { [weak self] exitCode in
                    DispatchQueue.main.async {
                        self?.handleProcessExit(code: exitCode, generation: expectedGeneration)
                    }
                }
            )
        } catch {
            newEngine.close()
            showBanner("Could not launch `vapor --here`.")
            return
        }

        engine = newEngine
        pty = newPTY
        redraw = updates
        newEngine.onWritePTY = { [weak newPTY] reply in
            newPTY?.write(reply)
        }
        terminalView.attach(engine: newEngine)
        layoutButton.isEnabled = true
        newPTY.start()
    }

    private func handleProcessExit(code: Int32, generation: UInt64) {
        guard generation == sessionGeneration else { return }
        teardownTerminalNow()
        if code == 0 {
            if isOpen {
                onRequestClose?()
            }
        } else if isOpen {
            showBanner("`vapor --here` exited with status \(code). Click Restart view to start it again.")
        }
    }

    private func scheduleIdleTeardown() {
        idleTeardownWorkItem?.cancel()
        let work = DispatchWorkItem { [weak self] in
            guard let self, !self.isOpen else { return }
            self.teardownTerminalNow()
        }
        idleTeardownWorkItem = work
        DispatchQueue.main.asyncAfter(deadline: .now() + idleTeardownSeconds, execute: work)
    }

    private func ensureViewLoaded() {
        if !isViewLoaded {
            _ = view
        }
    }

    private func showBanner(_ message: String) {
        bannerLabel.stringValue = message
        bannerContainer.isHidden = false
        updateHeaderAppearance()
    }

    private func hideBanner() {
        bannerContainer.isHidden = true
    }

    private func updateHeaderAppearance() {
        bannerContainer.layer?.backgroundColor = NSColor.controlBackgroundColor.withAlphaComponent(0.95).cgColor
        bannerContainer.layer?.borderWidth = 1
        bannerContainer.layer?.borderColor = NSColor.separatorColor.cgColor
    }

    private var currentWidth: PopoverSizePreset {
        guard inDesktopWindow else { return sizePreset }
        return view.bounds.width >= PopoverSizePreset.wide.size.width ? .wide : .narrow
    }

    func updatePresetButton() {
        let narrow = currentWidth == .narrow
        let title = narrow ? "Wide" : "Narrow"
        guard widthButton.title != title else { return }
        widthButton.title = title
        let icon = narrow ? "rectangle.split.2x1" : "rectangle"
        let label = narrow ? "Switch to wide layout" : "Switch to narrow layout"
        widthButton.setAccessibilityLabel(label)
        if let image = NSImage(systemSymbolName: icon, accessibilityDescription: label) {
            widthButton.image = image
            widthButton.imagePosition = .imageOnly
        }
        widthButton.toolTip = label + (narrow ? " (⌘2)" : " (⌘1)")
    }

    // MARK: - Actions

    private var moveTitle: String {
        inDesktopWindow ? "Menu bar" : "Open window"
    }

    private func updateMoveButton() {
        moveButton.title = moveTitle
        let label = inDesktopWindow ? "Move Vapor to the menu bar" : "Open Vapor in a window"
        moveButton.toolTip = "\(label) (⌘Return)"
        moveButton.setAccessibilityLabel(label)
    }

    @objc private func moveClicked() {
        onRequestMove?()
    }

    @objc private func layoutClicked() {
        view.window?.makeFirstResponder(terminalView)
        terminalView.previewLayout()
    }

    @objc private func toggleWidthPreset() {
        applySizePreset(currentWidth.toggled)
    }

    @objc private func openInRexClicked() {
        onRequestOpenInRex?()
    }

    @objc private func restartTerminalClicked() {
        restartTerminal()
    }

    @objc private func showOptionsMenu(_ sender: NSButton) {
        let menu = buildContextMenu()
        menu.popUp(positioning: nil, at: NSPoint(x: 0, y: sender.bounds.height + 4), in: sender)
    }

    public func buildContextMenu() -> NSMenu {
        let menu = NSMenu()

        let move = NSMenuItem(title: moveTitle, action: #selector(moveClicked), keyEquivalent: "\r")
        move.target = self
        menu.addItem(move)

        let openRex = NSMenuItem(title: "Open Vapor in Rex", action: #selector(openInRexClicked), keyEquivalent: "o")
        openRex.target = self
        menu.addItem(openRex)

        let restart = NSMenuItem(title: "Restart screen", action: #selector(restartTerminalClicked), keyEquivalent: "")
        restart.target = self
        menu.addItem(restart)

        menu.addItem(.separator())

        let narrowItem = NSMenuItem(title: "Narrow layout", action: #selector(selectNarrowPreset), keyEquivalent: "1")
        narrowItem.target = self
        narrowItem.state = currentWidth == .narrow ? .on : .off
        menu.addItem(narrowItem)

        let wideItem = NSMenuItem(title: "Wide layout", action: #selector(selectWidePreset), keyEquivalent: "2")
        wideItem.target = self
        wideItem.state = currentWidth == .wide ? .on : .off
        menu.addItem(wideItem)

        menu.addItem(.separator())

        if let wake, wake.support == "display" || wake.support == "system" {
            func add(_ title: String, on: Bool, to: WakeMode, help: String) {
                let item = NSMenuItem(title: title, action: #selector(changeWake(_:)), keyEquivalent: "")
                item.target = self
                item.state = on ? .on : .off
                item.toolTip = help
                // The feed can advance while the menu is open.
                item.representedObject = HomeRequest.setWake(from: wake.mode, to: to)
                menu.addItem(item)
            }
            let awake = wake.mode != .automatic
            add("Keep awake", on: awake, to: awake ? .automatic : .awake,
                help: "Keep this Mac awake until you turn this off or the Vapor service restarts.")
            if awake && wake.support == "display" {
                let lit = wake.mode == .unlocked
                add("Keep unlocked", on: lit, to: lit ? .awake : .unlocked,
                    help: "Keep the display on while idle. Your Mac can lock for other reasons.")
            }
            if let wakeError {
                menu.addItem(NSMenuItem(title: wakeError, action: nil, keyEquivalent: ""))
            }
            menu.addItem(.separator())
        }

        let loginItem = NSMenuItem(title: "Launch at login", action: #selector(toggleLaunchAtLogin), keyEquivalent: "")
        loginItem.target = self
        loginItem.state = (isLaunchAtLoginEnabled?() ?? false) ? .on : .off
        menu.addItem(loginItem)

        let notifSettings = NSMenuItem(title: "Notification settings…", action: #selector(openNotificationSettings), keyEquivalent: "")
        notifSettings.target = self
        menu.addItem(notifSettings)

        menu.addItem(.separator())

        let quit = NSMenuItem(title: "Quit Vapor", action: #selector(quitClicked), keyEquivalent: "q")
        quit.target = self
        menu.addItem(quit)

        return menu
    }

    @objc private func changeWake(_ sender: NSMenuItem) {
        guard !changingWake, let request = sender.representedObject as? HomeRequest,
              case .setWake(let from, _) = request, wake?.mode == from else { return }
        changingWake = true
        DispatchQueue.global(qos: .userInitiated).async { [daemonClient] in
            let result = daemonClient.act(request)
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                self.changingWake = false
                switch result {
                case .success(.done):
                    self.wakeError = nil
                case .success(.refused(_, let say)):
                    self.wakeError = say
                default:
                    self.wakeError = "Check the switches and try again."
                }
            }
        }
    }

    @objc private func selectNarrowPreset() {
        applySizePreset(.narrow)
    }

    @objc private func selectWidePreset() {
        applySizePreset(.wide)
    }

    @objc private func toggleLaunchAtLogin() {
        onRequestToggleLaunchAtLogin?()
    }

    @objc private func openNotificationSettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.Notifications-Settings.extension") {
            NSWorkspace.shared.open(url)
        }
    }

    @objc private func quitClicked() {
        onRequestQuit?()
    }
}
