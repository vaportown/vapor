// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import AppKit
import Carbon
import Foundation
import ServiceManagement
import Sparkle

enum VaporLaunch {
    case menuBar, window, rex

    init(arguments: [String]) {
        if arguments.contains("--menu-bar-only") {
            self = .menuBar
        } else {
            self = arguments.contains("--window") ? .window : .rex
        }
    }

    // Accept a single presentation request. Never forward URL data to the terminal.
    static func opensWindow(_ urls: [URL]) -> Bool {
        urls.count == 1 && urls[0].absoluteString == "vapor://window"
    }
}

/// Application delegate wiring the menu bar popover, Rex launcher, daemon feed watcher,
/// native macOS notifications, Launch at Login, and memory-pressure teardown.
@MainActor
public final class VaporAppDelegate: NSObject, NSApplicationDelegate {
    private let daemonClient = DaemonClient()
    private let actionQueue = DispatchQueue(label: "town.vapor.app.actions", qos: .userInitiated)
    private var statusBarController: StatusBarController?
    private var notificationCoordinator: NotificationCoordinator?
    private var bannerSubmissions: BannerSubmissions?
    private var feedIsLive = false
    private var feedWatcher: HomeFeedWatcher?
    private var deferredFeed: (HomeFeedState, DaemonConnectionState)?
    private var memoryPressureSource: DispatchSourceMemoryPressure?
    private var launch: VaporLaunch
    private var updates: SPUStandardUpdaterController?
    private lazy var setup = MacSetup { [weak self] in self?.statusBarController?.showWindow() }
    private let bundled = FileManager.default.isExecutableFile(atPath: Bundle.main.bundleURL.appendingPathComponent("Contents/Helpers/vapord").path)

    public convenience init(openRexOnLaunch: Bool = true) {
        self.init(arguments: openRexOnLaunch ? [] : ["--menu-bar-only"])
    }

    public init(arguments: [String]) {
        self.launch = VaporLaunch(arguments: arguments)
        super.init()
    }

    public func application(_ application: NSApplication, open urls: [URL]) {
        let show = VaporLaunch.opensWindow(urls)
        if statusBarController != nil {
            if show { showScreen(.window) }
        } else {
            // Launch Services can send the opening event before didFinishLaunching.
            launch = show ? .window : .menuBar
        }
    }

    public func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.accessory)

        // A LaunchAgent must never point into a disk image or App Translocation.
        if bundled, Self.temporaryLocation(Bundle.main.bundleURL) {
            let alert = NSAlert()
            alert.messageText = "Move Vapor to Applications"
            alert.informativeText = "Drag Vapor to Applications and open it there so its service can start at login. If you already have Vapor, keep that copy until you’ve reviewed the migration steps."
            alert.addButton(withTitle: "Quit Vapor")
            alert.addButton(withTitle: "Migration steps")
            NSApp.activate()
            if alert.runModal() == .alertSecondButtonReturn {
                NSWorkspace.shared.open(URL(string: "https://vapor.town/docs/mac-app")!)
            }
            NSApp.terminate(nil)
            return
        }
        let deliverer: NotificationDelivering
        if let macDeliverer = MacUserNotificationDeliverer(onActivateTarget: { [weak self] target in
            self?.openTargetInRex(target, fallbackToPopoverOnFailure: true)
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

        let statusBar = StatusBarController(daemonClient: daemonClient)
        statusBar.onRequestOpenInRex = { [weak self] in
            self?.openTargetInRex(nil, fallbackToPopoverOnFailure: true)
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
            statusBar.popoverController.onRequestSetup = { [weak self] in self?.setup.show() }
        }
        if Bundle.main.object(forInfoDictionaryKey: "SUFeedURL") != nil,
           Self.allowsUpdates(Bundle.main.bundleURL) {
            let controller = SPUStandardUpdaterController(startingUpdater: true, updaterDelegate: nil, userDriverDelegate: nil)
            updates = controller
            statusBar.popoverController.updates = controller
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

        switch launch {
        case .window:
            showScreen(.window)
        case .rex where !launchedAsLoginItem():
            showScreen(.rex)
        default:
            break
        }
    }

    public func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        showScreen(.rex)
        return false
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
        let plist = FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/LaunchAgents/town.vapor.vapord.plist")
        if bundled && (setup.busy || RexInstaller.installedURL() == nil ||
            !FileManager.default.fileExists(atPath: plist.path)) {
            setup.show()
        } else if requested == .window {
            statusBarController?.showWindow()
        } else {
            openTargetInRex(nil, fallbackToPopoverOnFailure: true)
        }
    }

    public func applicationWillTerminate(_ notification: Notification) {
        setup.stop()
        memoryPressureSource?.cancel()
        memoryPressureSource = nil
        NSWorkspace.shared.notificationCenter.removeObserver(self)
        NotificationCenter.default.removeObserver(self)
        deferredFeed = nil
        feedIsLive = false
        feedWatcher?.stop()
        feedWatcher = nil
        statusBarController?.shutdown()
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
            if !feedIsLive { coordinator.requestAuthorization() }
            feedIsLive = true
            deferredFeed = coordinator.hasDeferredQuestions ? (feedState, connection) : nil
            bannerSubmissions?.resume()
        } else {
            feedIsLive = false
            deferredFeed = nil
        }
        statusBar.updateBadge(badge)
    }

    private func openTargetInRex(_ target: String?, fallbackToPopoverOnFailure: Bool = false) {
        statusBarController?.closePopover()
        actionQueue.async { [weak self] in
            guard let self else { return }
            let result = self.daemonClient.openInRex(target: target)
            if case .failure = result, fallbackToPopoverOnFailure {
                DispatchQueue.main.async {
                    self.statusBarController?.showPopover()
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
