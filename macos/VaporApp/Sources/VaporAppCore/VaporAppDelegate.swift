// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit
import Carbon
import Foundation
import ServiceManagement
import Sparkle

enum VaporLaunch {
    case menuBar, window, rex

    init(arguments: [String]) {
        self = arguments.contains("--menu-bar-only") ? .menuBar : .window
    }

    func atLaunch(login: Bool, afterUpdate: Bool) -> VaporLaunch {
        login || afterUpdate ? .menuBar : self
    }

    var activationPolicy: NSApplication.ActivationPolicy {
        self == .menuBar ? .accessory : .regular
    }

    // Accept a single presentation request. Never forward URL data to the terminal.
    static func opensWindow(_ urls: [URL]) -> Bool {
        urls.count == 1 && urls[0].absoluteString == "vapor://window"
    }
}

/// Application delegate wiring the menu bar popover, Rex launcher, daemon feed watcher,
/// native macOS notifications, Launch at Login, and memory-pressure teardown.
@MainActor
public final class VaporAppDelegate: NSObject, NSApplicationDelegate, SPUUpdaterDelegate {
    private let daemonClient = DaemonClient()
    private let actionQueue = DispatchQueue(label: "town.vapor.app.actions", qos: .userInitiated)
    private var statusBarController: StatusBarController?
    private var missionChecksController: MissionChecksController?
    private var notificationCoordinator: NotificationCoordinator?
    private var bannerSubmissions: BannerSubmissions?
    private var feedIsLive = false
    private var feedWatcher: HomeFeedWatcher?
    private var deferredFeed: (HomeFeedState, DaemonConnectionState)?
    private var memoryPressureSource: DispatchSourceMemoryPressure?
    private(set) var launch: VaporLaunch
    private var updates: SPUStandardUpdaterController?
    private let pendingUpdate = IdleUpdate()
    private var updateTimer: Timer?
    private let telemetry = DesktopTelemetry()
    private lazy var setup = MacSetup(record: telemetry.record) { [weak self] in
        self?.statusBarController?.showWindow()
    }
    private let bundled = FileManager.default.isExecutableFile(atPath: Bundle.main.bundleURL.appendingPathComponent("Contents/Helpers/vapord").path)

    public override convenience init() {
        self.init(arguments: [])
    }

    public convenience init(openRexOnLaunch: Bool) {
        self.init(arguments: [])
        launch = openRexOnLaunch ? .rex : .menuBar
    }

    public init(arguments: [String]) {
        self.launch = VaporLaunch(arguments: arguments)
        super.init()
    }

    public func application(_ application: NSApplication, open urls: [URL]) {
        if VaporLaunch.opensWindow(urls) {
            showVaporWindow(nil)
        } else if statusBarController == nil {
            launch = .menuBar
        }
    }

    public func applicationDidFinishLaunching(_ notification: Notification) {
        // Capture the launch event before any alert or asynchronous consent check.
        let build = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String
        launch = launch.atLaunch(login: launchedAsLoginItem(), afterUpdate: pendingUpdate.consumeRelaunch(build: build))
        let interactive = launch != .menuBar
        NSApp.setActivationPolicy(launch.activationPolicy)
        let menus = VaporMainMenu(delegate: self)
        NSApp.mainMenu = menus.main
        NSApp.windowsMenu = menus.window

        // A LaunchAgent must never point into a disk image or App Translocation.
        if bundled, Self.temporaryLocation(Bundle.main.bundleURL) {
            let alert = NSAlert()
            alert.messageText = "Move Vapor to Applications"
            alert.informativeText = "Drag Vapor to Applications and open it there so its service can start at login."
            alert.addButton(withTitle: "Quit Vapor")
            NSApp.activate()
            alert.runModal()
            NSApp.terminate(nil)
            return
        }
        guard bundled else {
            finishLaunch()
            return
        }
        Task {
            await telemetry.start(interactive: interactive)
            telemetry.record(.launch)
            finishLaunch()
        }
    }

    private func finishLaunch() {
        let deliverer: NotificationDelivering
        if let macDeliverer = MacUserNotificationDeliverer(onActivateRequest: { [weak self] payload in
            guard let self else { return }
            showVaporWindow(nil)
            statusBarController?.popoverController.desktopView.revealNotice(payload)
        }) {
            macDeliverer.submissions.mayRetry = { [weak self] in
                guard let self, self.feedIsLive, let bar = self.statusBarController else { return false }
                return !bar.isScreenInFront && !Self.isRexFrontmostApp()
            }
            bannerSubmissions = macDeliverer.submissions
            deliverer = macDeliverer
        } else {
            deliverer = NoOpNotificationDeliverer()
        }

        let coordinator = NotificationCoordinator(deliverer: deliverer)
        self.notificationCoordinator = coordinator

        let client = daemonClient
        let missionChecksModel = MissionChecksModel { folder in
            await withCheckedContinuation { continuation in
                DispatchQueue.global(qos: .userInitiated).async {
                    continuation.resume(returning: client.fetchFieldChecks(folder: folder))
                }
            }
        }
        let missionChecks = MissionChecksController(
            model: missionChecksModel,
            onOpenMission: { [weak self] missionID in
                self?.openTargetInRex(missionID, fallbackToPopoverOnFailure: true)
            }
        )
        self.missionChecksController = missionChecks

        let statusBar = StatusBarController(daemonClient: daemonClient)
        statusBar.onRequestWindow = { [weak self] in self?.showVaporWindow(nil) }
        statusBar.onRequestOpenInRex = { [weak self] in
            self?.openTargetInRex(nil, fallbackToPopoverOnFailure: true)
        }
        statusBar.onRequestMissionChecks = { [weak self] in
            self?.statusBarController?.closePopover()
            self?.missionChecksController?.show()
        }
        statusBar.onRequestQuit = {
            NSApp.terminate(nil)
        }
        statusBar.isLaunchAtLoginEnabled = {
            SMAppService.mainApp.status == .enabled
        }
        statusBar.onRequestToggleLaunchAtLogin = { [weak self] in
            self?.toggleLaunchAtLogin()
        }
        self.statusBarController = statusBar
        if bundled {
            statusBar.popoverController.telemetry = telemetry
            statusBar.popoverController.onRequestSetup = { [weak self] in self?.setup.show() }
        }
        if Bundle.main.object(forInfoDictionaryKey: "SUFeedURL") != nil,
           Self.allowsUpdates(Bundle.main.bundleURL) {
            let controller = SPUStandardUpdaterController(startingUpdater: false, updaterDelegate: self, userDriverDelegate: nil)
            updates = controller
            statusBar.popoverController.updates = controller
            statusBar.popoverController.pendingUpdate = pendingUpdate
            controller.startUpdater()
        }

        let watcher = HomeFeedWatcher(client: daemonClient) { [weak self] feedState, connection in
            DispatchQueue.main.async {
                self?.handleFeedUpdate(feedState, connection: connection)
            }
        }
        NSWorkspace.shared.notificationCenter.addObserver(
            self, selector: #selector(visibilityChanged), name: NSWorkspace.didActivateApplicationNotification, object: nil
        )
        for name in [NSWindow.didResignKeyNotification, NSPopover.didCloseNotification] {
            NotificationCenter.default.addObserver(self, selector: #selector(visibilityChanged), name: name, object: nil)
        }
        self.feedWatcher = watcher
        watcher.start()

        installMemoryPressureMonitor()

        if launch != .menuBar { showScreen(launch) }
    }

    public func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        showVaporWindow(nil)
        return false
    }

    @objc func showVaporWindow(_ sender: Any?) {
        // A Dock click or a URL can arrive while startup is waiting for consent.
        guard statusBarController != nil else {
            launch = .window
            return
        }
        showScreen(.window)
    }

    // spec[impl update.apps.own-channel]
    static func allowsUpdates(_ url: URL) -> Bool {
        let directories = Set(url.resolvingSymlinksInPath().pathComponents)
        return directories.isDisjoint(with: ["Cellar", "Caskroom", "NixStore"]) && !url.path.hasPrefix("/nix/store/")
    }

    static func temporaryLocation(_ url: URL) -> Bool {
        url.pathComponents.contains("AppTranslocation") ||
            (try? url.resourceValues(forKeys: [.volumeIsReadOnlyKey]).volumeIsReadOnly) == true
    }

    private func showScreen(_ requested: VaporLaunch) {
        if bundled && setup.shouldShow(hasScreen: statusBarController?.hasScreen == true) {
            setup.show()
        } else if requested == .window {
            statusBarController?.showWindow()
        } else {
            openTargetInRex(nil, fallbackToPopoverOnFailure: true)
        }
    }

    public func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard let view = statusBarController?.popoverController.desktopView,
              view.model.unsaved || view.hasComposition else { return .terminateNow }
        let warning = NSAlert()
        warning.messageText = "Your draft has unsaved changes."
        warning.informativeText = "Wait for Vapor to save the draft or copy it before quitting."
        warning.addButton(withTitle: "Return to draft")
        warning.addButton(withTitle: "Quit anyway")
        if warning.runModal() == .alertSecondButtonReturn { return .terminateNow }
        showVaporWindow(nil)
        return .terminateCancel
    }

    public func applicationWillTerminate(_ notification: Notification) {
        stopUpdateTimer()
        setup.stop()
        memoryPressureSource?.cancel()
        memoryPressureSource = nil
        NSWorkspace.shared.notificationCenter.removeObserver(self)
        NotificationCenter.default.removeObserver(self)
        deferredFeed = nil
        feedIsLive = false
        feedWatcher?.stop()
        feedWatcher = nil
        missionChecksController?.close()
        statusBarController?.shutdown()
    }

    public func updater(_ updater: SPUUpdater, didFindValidUpdate item: SUAppcastItem) {
        telemetry.record(.updateAvailable)
    }

    public func updater(_ updater: SPUUpdater, didDownloadUpdate item: SUAppcastItem) {
        telemetry.record(.updateDownloaded)
    }

    public func updater(_ updater: SPUUpdater, willInstallUpdate item: SUAppcastItem) {
        telemetry.installing(build: item.versionString)
    }

    // [update.signed] Only Sparkle can supply the installer for the signed app.
    public func updater(_ updater: SPUUpdater, willInstallUpdateOnQuit item: SUAppcastItem,
                        immediateInstallationBlock install: @escaping () -> Void) -> Bool {
        guard updater.automaticallyChecksForUpdates, updater.automaticallyDownloadsUpdates else { return false }
        stopUpdateTimer()
        pendingUpdate.schedule(version: item.displayVersionString, build: item.versionString, install: install)
        updateTimer = Timer.scheduledTimer(withTimeInterval: 15, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.checkIdleUpdate() }
        }
        checkIdleUpdate()
        return true
    }

    private func checkIdleUpdate() {
        guard let screen = statusBarController?.popoverController else { return }
        let idle = screen.readyForUpdate && !setup.inProgress && missionChecksController?.isVisible != true && NSApp.modalWindow == nil
        pendingUpdate.check(at: ProcessInfo.processInfo.systemUptime, idle: idle)
        if pendingUpdate.version == nil { stopUpdateTimer() }
    }

    public func updater(_ updater: SPUUpdater, didAbortWithError error: Error) {
        stopUpdateTimer()
        pendingUpdate.abortRelaunch()
        if DesktopTelemetry.isUpdateFailure(error as NSError) {
            telemetry.record(.updateFailed)
        } else {
            telemetry.abortUpdate()
        }
    }

    private func stopUpdateTimer() {
        updateTimer?.invalidate()
        updateTimer = nil
        pendingUpdate.cancel()
    }

    // MARK: - Feed & Actions

    // A quiet feed may send nothing after the person leaves the window or Rex.
    @objc private func visibilityChanged(_ notification: Notification) {
        guard deferredFeed != nil || bannerSubmissions?.hasDeferredRetries == true else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            if let (feed, connection) = self.deferredFeed {
                self.handleFeedUpdate(feed, connection: connection)
            } else {
                self.bannerSubmissions?.resume()
            }
        }
    }

    private func handleFeedUpdate(_ feedState: HomeFeedState, connection: DaemonConnectionState) {
        guard let coordinator = notificationCoordinator,
              let statusBar = statusBarController
        else {
            return
        }
        if case .connected = connection, feedState.hasSnapshot {
            statusBar.popoverController.wake = feedState.wake
        } else {
            statusBar.popoverController.wake = nil
        }
        let isRexFront = Self.isRexFrontmostApp()
        let badge = coordinator.process(
            needs: feedState.needs,
            hasSnapshot: feedState.hasSnapshot,
            connection: connection,
            isPopoverVisible: statusBar.isScreenInFront,
            isRexFrontmost: isRexFront
        )
        if case .connected = connection, feedState.hasSnapshot {
            if !feedIsLive {
                telemetry.connected(build: Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String)
                coordinator.requestAuthorization()
            }
            feedIsLive = true
            deferredFeed = coordinator.hasDeferredQuestions ? (feedState, connection) : nil
            bannerSubmissions?.resume()
        } else {
            feedIsLive = false
            deferredFeed = nil
        }
        statusBar.updateBadge(badge)
        missionChecksController?.update(missions: feedState.missions, connection: connection)
        statusBar.popoverController.updateMissionCheckProblems(missionChecksController?.model.problemCount ?? 0)
    }

    private func openTargetInRex(_ target: String?, fallbackToPopoverOnFailure: Bool = false) {
        statusBarController?.closePopover()
        actionQueue.async { [weak self] in
            guard let self else { return }
            let result = self.daemonClient.openInRex(target: target)
            DispatchQueue.main.async {
                switch result {
                case .success: self.telemetry.record(.rexOpened)
                case .failure:
                    self.telemetry.record(.rexOpenFailed)
                    if fallbackToPopoverOnFailure { self.statusBarController?.showPopover() }
                }
            }
        }
    }

    private func toggleLaunchAtLogin() {
        do {
            if SMAppService.mainApp.status == .enabled {
                try SMAppService.mainApp.unregister()
            } else {
                try SMAppService.mainApp.register()
            }
        } catch {
            // Signing or user settings can block registration; leave status unchanged.
        }
    }

    private func installMemoryPressureMonitor() {
        let source = DispatchSource.makeMemoryPressureSource(
            eventMask: [.warning, .critical],
            queue: .main
        )
        source.setEventHandler { [weak self] in
            self?.statusBarController?.handleMemoryPressure()
        }
        source.resume()
        memoryPressureSource = source
    }

    private static func isRexFrontmostApp() -> Bool {
        guard let front = NSWorkspace.shared.frontmostApplication else { return false }
        if front.bundleIdentifier == "com.superlogical.rex" {
            return true
        }
        return front.localizedName == "Rex"
    }

    private func launchedAsLoginItem() -> Bool {
        guard let event = NSAppleEventManager.shared().currentAppleEvent,
              event.eventID == kAEOpenApplication,
              let prop = event.paramDescriptor(forKeyword: keyAEPropData)
        else {
            return false
        }
        // Carbon `keyAELaunchedAsLogInItem` ('lgit').
        let launchedAsLoginItemCode: DescType = 0x6C67_6974
        return prop.enumCodeValue == launchedAsLoginItemCode
    }
}
