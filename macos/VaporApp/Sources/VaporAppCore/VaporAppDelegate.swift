// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import AppKit
import Carbon
import Foundation
import ServiceManagement

/// Application delegate wiring the menu bar popover, Rex launcher, daemon feed watcher,
/// native macOS notifications, Launch at Login, and memory-pressure teardown.
public final class VaporAppDelegate: NSObject, NSApplicationDelegate {
    private let daemonClient = DaemonClient()
    private let actionQueue = DispatchQueue(label: "town.vapor.app.actions", qos: .userInitiated)
    private var statusBarController: StatusBarController?
    private var notificationCoordinator: NotificationCoordinator?
    private var notificationDeliverer: NotificationDelivering?
    private var feedWatcher: HomeFeedWatcher?
    private var memoryPressureSource: DispatchSourceMemoryPressure?
    private let openRexOnLaunch: Bool

    public init(openRexOnLaunch: Bool = true) {
        self.openRexOnLaunch = openRexOnLaunch
        super.init()
    }

    public func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.accessory)

        let deliverer: NotificationDelivering
        if let macDeliverer = MacUserNotificationDeliverer(onActivateTarget: { [weak self] target in
            self?.openTargetInRex(target, fallbackToPopoverOnFailure: true)
        }) {
            deliverer = macDeliverer
        } else {
            deliverer = NoOpNotificationDeliverer()
        }
        self.notificationDeliverer = deliverer

        let coordinator = NotificationCoordinator(deliverer: deliverer)
        coordinator.requestAuthorization()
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

        let watcher = HomeFeedWatcher(client: daemonClient) { [weak self] feedState, connection in
            DispatchQueue.main.async {
                self?.handleFeedUpdate(feedState, connection: connection)
            }
        }
        self.feedWatcher = watcher
        watcher.start()

        installMemoryPressureMonitor()

        if openRexOnLaunch && !launchedAsLoginItem() {
            openTargetInRex(nil, fallbackToPopoverOnFailure: true)
        }
    }

    public func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        // Re-opening Vapor.app from Spotlight, Finder, or Applications focuses Rex with the Vapor screen.
        openTargetInRex(nil, fallbackToPopoverOnFailure: true)
        return false
    }

    public func applicationWillTerminate(_ notification: Notification) {
        memoryPressureSource?.cancel()
        memoryPressureSource = nil
        feedWatcher?.stop()
        feedWatcher = nil
        statusBarController?.shutdown()
    }

    // MARK: - Feed & Actions

    private func handleFeedUpdate(_ feedState: HomeFeedState, connection: DaemonConnectionState) {
        guard let coordinator = notificationCoordinator,
              let statusBar = statusBarController
        else {
            return
        }
        let isRexFront = Self.isRexFrontmostApp()
        let badge = coordinator.process(
            needs: feedState.needs,
            hasSnapshot: feedState.hasSnapshot,
            connection: connection,
            isPopoverVisible: statusBar.isPopoverShown,
            isRexFrontmost: isRexFront
        )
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
