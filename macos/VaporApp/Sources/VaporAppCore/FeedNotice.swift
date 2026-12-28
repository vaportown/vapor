// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import AppKit
import Combine
import Sparkle

/// The two windows read the same feed. Name what stopped in the current window
/// and offer only a step the app can perform there.
struct FeedNotice {
    enum Feature {
        case notifications, missions

        var title: String {
            switch self {
            case .notifications: return "Mac notifications paused"
            case .missions: return "Live mission checks paused"
            }
        }

        var fallback: String {
            switch self {
            case .notifications: return "In Rex, open “Needs you” to see requests."
            case .missions: return "In Rex, open Missions to see requirements."
            }
        }
    }

    enum Action: Equatable {
        case check, busy, restart(version: String, build: String), openRex

        var title: String {
            switch self {
            case .check: return "Check for updates…"
            case .busy: return "Checking for updates"
            case .restart: return "Restart to update…"
            case .openRex: return "Open in Rex"
            }
        }
    }

    enum Status { case connecting, reconnecting, paused }

    let status: Status
    let title: String
    let detail: String?
    let action: Action?

    init?(_ connection: DaemonConnectionState, for feature: Feature, offering available: Action?) {
        action = connection == .formatMismatch ? available : nil
        switch connection {
        case .connected:
            return nil
        case .connecting:
            status = .connecting
            title = "Connecting to Vapor"
            detail = nil
        case .offline(let reason):
            status = .reconnecting
            title = "Reconnecting to Vapor"
            detail = reason.isEmpty ? nil : reason
        case .authRefused:
            status = .paused
            title = feature.title
            detail = "The local service denied access. Vapor will retry automatically."
        case .formatMismatch:
            status = .paused
            title = feature.title
            let next: String
            switch available {
            case .check, .busy: next = feature.fallback
            case .restart(let version, _): next = "Vapor \(version) is ready to install."
            case .openRex: next = "Use Rex until you install matching versions."
            case nil: next = "Install both from the same Vapor release."
            }
            detail = "The app and local service use different data formats. \(next)"
        }
    }
}

/// Sparkle, the menu, and both windows share one current offer.
@MainActor
final class FeedRecovery: ObservableObject {
    struct UpdateCheck {
        var enabled: Bool
        let perform: () -> Void
    }

    @Published private(set) var action: FeedNotice.Action?
    var openRex: (() -> Void)? { didSet { refresh() } }
    var updateCheck: UpdateCheck? { didSet { refresh() } }
    private var observation: NSKeyValueObservation?
    weak var updates: SPUStandardUpdaterController? {
        didSet {
            observation = updates?.updater.observe(\.canCheckForUpdates) { [weak self] _, _ in
                DispatchQueue.main.async { [weak self] in self?.refreshCheck() }
            }
            refreshCheck()
        }
    }
    weak var pendingUpdate: IdleUpdate? {
        didSet {
            oldValue?.onChange = nil
            pendingUpdate?.onChange = { [weak self] in self?.refresh() }
            refresh()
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

    private func refreshCheck() {
        guard let updates else { updateCheck = nil; return }
        updateCheck = UpdateCheck(enabled: updates.updater.canCheckForUpdates) { [weak updates] in
            guard let updates, updates.updater.canCheckForUpdates else { return }
            updates.checkForUpdates(nil)
        }
    }

    private func refresh() {
        if let version = pendingUpdate?.version, let build = pendingUpdate?.build {
            action = .restart(version: version, build: build)
        } else if let updateCheck {
            action = updateCheck.enabled ? .check : .busy
        } else {
            action = openRex == nil ? nil : .openRex
        }
    }

    func recover(_ requested: FeedNotice.Action, connection: DaemonConnectionState) {
        guard connection == .formatMismatch else { return }
        perform(requested)
    }

    func perform(_ requested: FeedNotice.Action) {
        guard requested == action else { return }
        switch requested {
        case .check: updateCheck?.perform()
        case .busy: break
        case .restart: pendingUpdate?.installIfConfirmed(confirmRestart)
        case .openRex: openRex?()
        }
    }
}
