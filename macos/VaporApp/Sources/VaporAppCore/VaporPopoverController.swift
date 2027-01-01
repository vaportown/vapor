// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit
import Sparkle
import Foundation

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
    var onRequestSetup: (() -> Void)?
    weak var telemetry: DesktopTelemetry?
    struct UpdateCheck {
        var enabled: Bool
        let perform: () -> Void
    }

    private var updateObservation: NSKeyValueObservation?
    var updateCheck: UpdateCheck? { didSet { refreshHeader() } }
    weak var updates: SPUStandardUpdaterController? {
        didSet {
            updateObservation = updates?.updater.observe(\.canCheckForUpdates) { [weak self] _, _ in
                DispatchQueue.main.async { [weak self] in self?.refreshUpdateCheck() }
            }
            refreshUpdateCheck()
        }
    }
    weak var pendingUpdate: IdleUpdate? {
        didSet {
            oldValue?.onChange = nil
            pendingUpdate?.onChange = { [weak self] in self?.refreshHeader() }
            refreshHeader()
        }
    }
    var confirmRestart: (String) -> Bool = { version in
        let alert = NSAlert()
        alert.messageText = "Restart Vapor to install \(version)?"
        alert.informativeText = "This closes the Vapor screen. Save any unsent text before restarting."
        alert.addButton(withTitle: "Restart and install")
        alert.addButton(withTitle: "Cancel")
        return alert.runModal() == .alertFirstButtonReturn
    }

    private var automaticUpdates: Bool {
        guard let updater = updates?.updater else { return false }
        return updater.automaticallyChecksForUpdates && updater.automaticallyDownloadsUpdates
    }

    var readyForUpdate: Bool {
        automaticUpdates && !isOpen && !isTerminalRunning && !changingWake
            && !desktopView.model.unsaved && !desktopView.hasComposition
    }
    public var onRequestOpenInRex: (() -> Void)?
    public var onRequestMissionChecks: (() -> Void)?
    public var onRequestShow: (() -> Void)?
    public var onRequestClose: (() -> Void)?
    var onRequestMove: (() -> Void)?
    public var onRequestQuit: (() -> Void)?
    public var onRequestToggleLaunchAtLogin: (() -> Void)?
    public var isLaunchAtLoginEnabled: (() -> Bool)?
    public var onPresetChanged: ((PopoverSizePreset) -> Void)?

    public private(set) var sizePreset: PopoverSizePreset
    public private(set) var missionCheckProblemCount: Int = 0
    public var idleTeardownSeconds: TimeInterval = 10.0

    private let daemonClient: DaemonClient
    private let defaults: UserDefaults

    private let headerView = ScreenHeader()
    public let terminalView = TerminalCanvasView(frame: .zero, fontSize: 12.5)
    private(set) lazy var desktopView = DesktopView(defaults: defaults)
    var screenResponder: NSResponder {
        desktopView.isHidden ? terminalView : desktopView.preferredResponder
    }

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
        // The feed can show a change after the reply that came with a warning about it.
        didSet { if oldValue != wake, wake?.mode != wakeError?.unsaved { wakeError = nil } }
    }
    private var wakeError: (unsaved: WakeMode?, say: String)?
    private var changingWake = false

    public init(
        daemonClient: DaemonClient,
        defaults: UserDefaults = .standard
    ) {
        self.daemonClient = daemonClient
        self.defaults = defaults
        self.sizePreset = PopoverSizePreset.load(from: defaults)
        super.init(nibName: nil, bundle: nil)
        NSWorkspace.shared.notificationCenter.addObserver(
            self, selector: #selector(motionChanged),
            name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil
        )
        for name in [NSWindow.didBecomeKeyNotification, NSWindow.didResignKeyNotification,
                     NSWindow.didChangeOcclusionStateNotification] {
            NotificationCenter.default.addObserver(self, selector: #selector(motionChanged), name: name, object: nil)
        }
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
        updateBannerAppearance()
        refreshHeader()
    }

    private func buildLayout(in root: NSView) {
        headerView.translatesAutoresizingMaskIntoConstraints = false
        terminalView.translatesAutoresizingMaskIntoConstraints = false
        desktopView.translatesAutoresizingMaskIntoConstraints = false
        desktopView.model.send = { [weak self] data in self?.pty?.sendDesktop(data) }
        desktopView.onPresentation = { [weak self] visible in
            guard let self else { return }
            self.desktopView.isHidden = !visible
            self.terminalView.isHidden = visible
            self.view.layoutSubtreeIfNeeded()
            if self.isOpen {
                self.view.window?.makeFirstResponder(self.screenResponder)
            }
        }
        bannerContainer.translatesAutoresizingMaskIntoConstraints = false

        headerView.menuButton.target = self
        headerView.menuButton.action = #selector(showOptionsMenu(_:))
        headerView.recoveryButton.target = self
        headerView.recoveryButton.action = #selector(recoverNotifications)
        headerView.onBackgroundClick = { [weak self] in
            guard let self else { return }
            self.view.window?.makeFirstResponder(self.screenResponder)
        }

        bannerContainer.wantsLayer = true
        bannerContainer.layer?.cornerRadius = 6
        bannerContainer.isHidden = true

        bannerLabel.font = .systemFont(ofSize: 12, weight: .regular)
        bannerLabel.textColor = .labelColor
        // A long recovery message must wrap before it can widen the terminal past the window.
        bannerLabel.setContentCompressionResistancePriority(.fittingSizeCompression, for: .horizontal)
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
        root.addSubview(terminalView)
        root.addSubview(desktopView)
        root.addSubview(bannerContainer)

        NSLayoutConstraint.activate([
            headerView.topAnchor.constraint(equalTo: root.topAnchor),
            headerView.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            headerView.trailingAnchor.constraint(equalTo: root.trailingAnchor),

            desktopView.topAnchor.constraint(equalTo: headerView.bottomAnchor),
            desktopView.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            desktopView.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            desktopView.bottomAnchor.constraint(equalTo: root.bottomAnchor),

            terminalView.topAnchor.constraint(equalTo: headerView.bottomAnchor),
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
        terminalView.onRequestSizePreset = { [weak self] index in
            self?.applySizePreset(index == 0 ? .narrow : .wide)
        }
        terminalView.onRequestQuit = { [weak self] in
            self?.onRequestQuit?()
        }
    }

    // MARK: - Screen Lifecycle

    private var reduceMotion: Bool {
        guard isOpen, let window = view.window, window.isKeyWindow,
              window.occlusionState.contains(.visible) else { return true }
        return NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
    }

    @objc private func motionChanged(_ notification: Notification) {
        if let window = notification.object as? NSWindow, window !== terminalView.window { return }
        pty?.reduceMotion(reduceMotion)
    }

    func screenDidOpen(in desktop: NSWindow?) {
        inDesktopWindow = desktop != nil
        isOpen = true
        idleTeardownWorkItem?.cancel()
        idleTeardownWorkItem = nil
        ensureViewLoaded()
        headerView.attach(to: desktop)
        view.layoutSubtreeIfNeeded()
        if !isTerminalRunning {
            startTerminal()
        } else {
            pty?.reduceMotion(reduceMotion)
        }
        desktopView.attach(true)
        view.window?.makeFirstResponder(screenResponder)
    }

    func screenDidClose() {
        guard isOpen else { return }
        inDesktopWindow = false
        isOpen = false
        pty?.reduceMotion(true)
        desktopView.attach(false)
        scheduleIdleTeardown()
    }

    public func handleMemoryPressure() {
        if !isOpen && !desktopView.model.unsaved && !desktopView.hasComposition {
            teardownTerminalNow()
        }
    }

    public func updateBadge(_ badge: BadgeState) {
        guard currentBadge != badge else { return }
        currentBadge = badge
        refreshHeader()
    }

    private func refreshUpdateCheck() {
        guard let updates else { updateCheck = nil; return }
        updateCheck = UpdateCheck(enabled: updates.updater.canCheckForUpdates) { [weak updates] in
            guard let updates, updates.updater.canCheckForUpdates else { return }
            updates.checkForUpdates(nil)
        }
    }

    private var recoveryAction: ScreenHeader.Recovery {
        if let version = pendingUpdate?.version { return .restart(version) }
        guard let updateCheck else { return .openRex }
        return updateCheck.enabled ? .check : .busy
    }

    private func refreshHeader() {
        if isViewLoaded { headerView.update(currentBadge, recoveryAction: recoveryAction) }
    }

    @objc private func recoverNotifications() {
        guard currentBadge.connection == .formatMismatch else { return }
        switch recoveryAction {
        case .check: updateCheck?.perform()
        case .busy: break
        case .restart: pendingUpdate?.installIfConfirmed(confirmRestart)
        case .openRex: onRequestOpenInRex?()
        }
    }

    public func updateMissionCheckProblems(_ count: Int) {
        missionCheckProblemCount = max(0, count)
    }

    public func applySizePreset(_ preset: PopoverSizePreset) {
        if !inDesktopWindow {
            guard sizePreset != preset else { return }
            sizePreset = preset
            preset.save(to: defaults)
        }
        onPresetChanged?(preset)
    }

    public func restartTerminal() {
        teardownTerminalNow()
        if !isOpen {
            onRequestShow?()
            return
        }
        startTerminal()
        if !desktopView.hasComposition { view.window?.makeFirstResponder(screenResponder) }
    }

    public func teardownTerminalNow(waitForExit: Bool = false) {
        sessionGeneration &+= 1
        redraw = nil
        idleTeardownWorkItem?.cancel()
        idleTeardownWorkItem = nil
        desktopView.disconnect()
        terminalView.detach()
        pty?.stop(waitForExit: waitForExit)
        pty = nil
        engine?.close()
        engine = nil
    }

    // MARK: - Terminal Startup

    private func startTerminal() {
        hideBanner()
        guard let vaporPath = daemonClient.vaporBinaryPath() else {
            telemetry?.record(.terminalFailed)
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
            telemetry?.record(.terminalFailed)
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
                reduceMotion: reduceMotion,
                onDesktop: { [weak self] data in
                    DispatchQueue.main.async {
                        guard let self, self.sessionGeneration == expectedGeneration else { return }
                        self.desktopView.receive(data)
                    }
                },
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
            telemetry?.record(.terminalFailed)
            showBanner("Could not launch `vapor --here`.")
            return
        }

        engine = newEngine
        pty = newPTY
        redraw = updates
        newEngine.onWritePTY = { [weak newPTY] reply in
            newPTY?.write(reply)
        }
        newEngine.onClipboardWrite = { [weak terminalView] text in
            DispatchQueue.main.async { terminalView?.copyToClipboard(text) }
        }
        terminalView.attach(engine: newEngine)
        newPTY.start()
        telemetry?.record(.terminalStarted)
    }

    private func handleProcessExit(code: Int32, generation: UInt64) {
        guard generation == sessionGeneration else { return }
        teardownTerminalNow()
        if code == 0 {
            if isOpen && !desktopView.model.unsaved {
                onRequestClose?()
            }
        } else if isOpen {
            showBanner("`vapor --here` exited with status \(code). Click Restart view to start it again.")
        }
    }

    private func scheduleIdleTeardown() {
        idleTeardownWorkItem?.cancel()
        let work = DispatchWorkItem { [weak self] in
            guard let self, !self.isOpen, !self.desktopView.model.unsaved,
                  !self.desktopView.hasComposition else { return }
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
        updateBannerAppearance()
    }

    private func hideBanner() {
        bannerContainer.isHidden = true
    }

    private func updateBannerAppearance() {
        bannerContainer.layer?.backgroundColor = NSColor.controlBackgroundColor.withAlphaComponent(0.95).cgColor
        bannerContainer.layer?.borderWidth = 1
        bannerContainer.layer?.borderColor = NSColor.separatorColor.cgColor
    }

    private var currentWidth: PopoverSizePreset {
        guard inDesktopWindow else { return sizePreset }
        return view.bounds.width >= PopoverSizePreset.wide.size.width ? .wide : .narrow
    }

    // MARK: - Actions

    private var moveTitle: String {
        inDesktopWindow ? "Menu bar" : "Open window"
    }

    @objc private func moveClicked() {
        onRequestMove?()
    }

    @objc private func overviewClicked() {
        guard !terminalView.hasMarkedText() else { return }
        desktopView.showOverview()
    }

    @objc private func openInRexClicked() {
        onRequestOpenInRex?()
    }

    @objc private func missionChecksClicked() {
        onRequestMissionChecks?()
    }

    var missionChecksMenuTitle: String {
        switch missionCheckProblemCount {
        case 0:
            return "Mission checks…"
        case 1:
            return "Mission checks (1 issue)…"
        default:
            return "Mission checks (\(missionCheckProblemCount) issues)…"
        }
    }

    @objc private func restartTerminalClicked() {
        restartTerminal()
    }

    @objc private func stopSharing() {
        Task { await telemetry?.disable() }
    }

    @objc private func setupClicked() { onRequestSetup?() }

    @objc private func toggleUpdates() {
        guard let updater = updates?.updater else { return }
        let enable = !automaticUpdates
        updater.automaticallyChecksForUpdates = enable
        updater.automaticallyDownloadsUpdates = enable
    }

    @objc private func showOptionsMenu(_ sender: NSButton) {
        let menu = buildContextMenu()
        menu.popUp(positioning: nil, at: NSPoint(x: 0, y: sender.bounds.height + 4), in: sender)
        if isOpen, let window = view.window, window.isKeyWindow {
            restoreScreenFocus(in: window)
        }
    }

    func restoreScreenFocus(in window: NSWindow) {
        guard !desktopView.hasComposition else { return }
        if !desktopView.isHidden, let focused = window.firstResponder as? NSView,
           !focused.isHiddenOrHasHiddenAncestor {
            // Search fields share AppKit's field editor, outside the desktop view.
            if focused.isDescendant(of: desktopView) || desktopView.focusedField(in: window) != nil { return }
        }
        window.makeFirstResponder(screenResponder)
    }

    public func buildContextMenu() -> NSMenu {
        let menu = NSMenu()

        let move = NSMenuItem(title: moveTitle, action: #selector(moveClicked), keyEquivalent: "\r")
        move.target = self
        menu.addItem(move)

        if desktopView.isHidden, desktopView.model.packet != nil {
            let overview = NSMenuItem(title: "Show overview", action: #selector(overviewClicked), keyEquivalent: "")
            overview.target = self
            menu.addItem(overview)
        }

        let openRex = NSMenuItem(title: "Open Vapor in Rex", action: #selector(openInRexClicked), keyEquivalent: "o")
        openRex.target = self
        menu.addItem(openRex)

        let missionChecks = NSMenuItem(title: missionChecksMenuTitle, action: #selector(missionChecksClicked), keyEquivalent: "")
        missionChecks.target = self
        menu.addItem(missionChecks)
        if onRequestSetup != nil, RexInstaller.installedURL() == nil {
            let install = NSMenuItem(title: "Set up Rex…", action: #selector(setupClicked), keyEquivalent: "")
            install.target = self
            menu.addItem(install)
        }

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
                help: "Keep this Mac awake until you turn this off.")
            if awake && wake.support == "display" {
                let lit = wake.mode == .unlocked
                add("Keep unlocked", on: lit, to: lit ? .awake : .unlocked,
                    help: "Keep the display on while idle. Your Mac can lock for other reasons.")
            }
            if let wakeError {
                menu.addItem(NSMenuItem(title: wakeError.say, action: nil, keyEquivalent: ""))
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
        if telemetry != nil {
            let sharing = NSMenuItem(title: "Turn off usage and crash reports", action: #selector(stopSharing), keyEquivalent: "")
            sharing.target = self
            menu.addItem(sharing)
        }
        if let updates {
            menu.addItem(.separator())
            if let version = pendingUpdate?.version {
                let when = automaticUpdates ? "when idle" : "on quit"
                menu.addItem(NSMenuItem(title: "Vapor \(version) will install \(when)", action: nil, keyEquivalent: ""))
            } else {
                let check = NSMenuItem(title: "Check for updates…",
                                       action: #selector(SPUStandardUpdaterController.checkForUpdates(_:)), keyEquivalent: "")
                check.target = updates
                menu.addItem(check)
            }
            let automatic = NSMenuItem(title: "Automatic updates", action: #selector(toggleUpdates), keyEquivalent: "")
            automatic.target = self
            automatic.state = automaticUpdates ? .on : .off
            menu.addItem(automatic)
        }

        menu.addItem(.separator())

        let quit = NSMenuItem(title: "Quit Vapor", action: #selector(quitClicked), keyEquivalent: "q")
        quit.target = self
        menu.addItem(quit)

        return menu
    }

    @objc private func changeWake(_ sender: NSMenuItem) {
        guard !changingWake, let request = sender.representedObject as? HomeRequest,
              case .setWake(let from, let to) = request, wake?.mode == from else { return }
        changingWake = true
        DispatchQueue.global(qos: .userInitiated).async { [daemonClient] in
            let result = daemonClient.act(request)
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                self.changingWake = false
                switch result {
                case .success(.done):
                    self.wakeError = nil
                case .success(.refused(let why, let say)):
                    self.wakeError = (unsaved: why == "unsaved" ? to : nil, say: say)
                default:
                    self.wakeError = (unsaved: nil, say: "Check the switches and try again.")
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
