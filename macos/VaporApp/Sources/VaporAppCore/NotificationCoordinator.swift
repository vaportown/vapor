// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import AppKit
import Foundation
import UserNotifications

public struct NotificationPayload: Equatable, Sendable {
    public let identifier: String
    public let needID: String
    public let title: String
    public let subtitle: String
    public let body: String
    public let target: String?
    public let isBlocking: Bool

    public init(
        identifier: String,
        needID: String,
        title: String,
        subtitle: String,
        body: String,
        target: String?,
        isBlocking: Bool
    ) {
        self.identifier = identifier
        self.needID = needID
        self.title = title
        self.subtitle = subtitle
        self.body = body
        self.target = target
        self.isBlocking = isBlocking
    }
}

public struct BadgeState: Equatable, Sendable {
    public let blockingCount: Int
    public let reviewCount: Int
    public let failedCount: Int
    public let connection: DaemonConnectionState

    public init(
        blockingCount: Int = 0,
        reviewCount: Int = 0,
        failedCount: Int = 0,
        connection: DaemonConnectionState = .connecting
    ) {
        self.blockingCount = blockingCount
        self.reviewCount = reviewCount
        self.failedCount = failedCount
        self.connection = connection
    }

    public var totalNeeds: Int {
        blockingCount + reviewCount
    }
}

public protocol NotificationDelivering: AnyObject {
    func requestAuthorization()
    func deliver(_ payload: NotificationPayload)
    func removeDelivered(identifiers: [String])
}

/// Pure, testable coordinator that maps live `Home.needs` snapshots into deduplicated
/// native macOS notifications and menu bar badge counts.
public final class NotificationCoordinator {
    private struct SeenKey: Hashable {
        let id: String
        let seen: String
    }

    private let deliverer: NotificationDelivering
    private var seeded = false
    private var seenKeys: Set<SeenKey> = []
    private var deliveredByNeedID: [String: String] = [:]

    public init(deliverer: NotificationDelivering) {
        self.deliverer = deliverer
    }

    public func requestAuthorization() {
        deliverer.requestAuthorization()
    }

    /// Processes a new `needs` list from `vapord`, returning the updated menu bar badge.
    ///
    /// Pre-snapshot updates (`hasSnapshot == false`, such as initial `.connecting`) update only
    /// the badge without seeding deduplication. The first connected daemon snapshot seeds active
    /// items so launching the app never blasts historical banners.
    @discardableResult
    public func process(
        needs: [Need],
        hasSnapshot: Bool = true,
        connection: DaemonConnectionState,
        isPopoverVisible: Bool,
        isRexFrontmost: Bool
    ) -> BadgeState {
        let blockingCount = needs.filter(\.isBlocking).count
        let reviewCount = needs.count - blockingCount
        let failedCount = needs.filter(\.failed).count

        guard hasSnapshot else {
            return BadgeState(
                blockingCount: blockingCount,
                reviewCount: reviewCount,
                failedCount: failedCount,
                connection: connection
            )
        }

        if case .connected = connection {
            // Only seed, prune, and notify against live connected snapshots.
        } else {
            return BadgeState(
                blockingCount: blockingCount,
                reviewCount: reviewCount,
                failedCount: failedCount,
                connection: connection
            )
        }

        let activeIDs = Set(needs.map(\.id))
        let resolvedIdentifiers = deliveredByNeedID.compactMap { needID, identifier in
            activeIDs.contains(needID) ? nil : identifier
        }
        if !resolvedIdentifiers.isEmpty {
            for needID in deliveredByNeedID.keys where !activeIDs.contains(needID) {
                deliveredByNeedID.removeValue(forKey: needID)
            }
            deliverer.removeDelivered(identifiers: resolvedIdentifiers)
        }

        if !seeded {
            seeded = true
            for need in needs {
                seenKeys.insert(SeenKey(id: need.id, seen: need.seen))
            }
            return BadgeState(
                blockingCount: blockingCount,
                reviewCount: reviewCount,
                failedCount: failedCount,
                connection: connection
            )
        }

        // Prune keys for items that disappeared so a future update with the same ID can notify again.
        seenKeys = seenKeys.filter { activeIDs.contains($0.id) }

        let suppressBanners = isPopoverVisible || isRexFrontmost
        for need in needs {
            let key = SeenKey(id: need.id, seen: need.seen)
            guard !seenKeys.contains(key) else { continue }
            seenKeys.insert(key)
            if suppressBanners {
                continue
            }
            let payload = Self.makePayload(for: need)
            deliveredByNeedID[need.id] = payload.identifier
            deliverer.deliver(payload)
        }

        return BadgeState(
            blockingCount: blockingCount,
            reviewCount: reviewCount,
            failedCount: failedCount,
            connection: connection
        )
    }

    public static func makePayload(for need: Need) -> NotificationPayload {
        let subtitle: String
        switch need.kind {
        case .permission:
            subtitle = "Needs permission"
        case .question:
            subtitle = "Needs an answer"
        case .signIn:
            subtitle = "Needs sign-in"
        case .usage:
            subtitle = "Usage limit reached"
        case .review:
            if need.mission != nil {
                subtitle = need.failed ? "Mission failed" : "Mission finished"
            } else {
                subtitle = need.failed ? "Needs review" : "Ready for review"
            }
        case .unknown:
            subtitle = "Needs attention"
        }

        var summary = compactSingleLine(need.text)
        if let held = need.held?.trimmingCharacters(in: .whitespacesAndNewlines),
           !held.isEmpty,
           !summary.localizedCaseInsensitiveContains(held)
        {
            summary = summary.isEmpty ? held : "\(summary) (\(held))"
        }
        if summary.count > 220 {
            summary = String(summary.prefix(217)) + "..."
        }
        if summary.isEmpty {
            summary = subtitle
        }

        return NotificationPayload(
            identifier: "vapor.need.\(need.id)",
            needID: need.id,
            title: need.from.isEmpty ? "Vapor" : need.from,
            subtitle: subtitle,
            body: summary,
            target: need.openTarget,
            isBlocking: need.isBlocking
        )
    }

    private static func compactSingleLine(_ text: String) -> String {
        text
            .replacingOccurrences(of: "\r\n", with: " ")
            .replacingOccurrences(of: "\n", with: " ")
            .replacingOccurrences(of: "\t", with: " ")
            .split(whereSeparator: \.isWhitespace)
            .joined(separator: " ")
    }
}

/// No-op deliverer used when running outside a `.app` bundle (such as `swift run` or tests).
public final class NoOpNotificationDeliverer: NotificationDelivering {
    public init() {}
    public func requestAuthorization() {}
    public func deliver(_ payload: NotificationPayload) {}
    public func removeDelivered(identifiers: [String]) {}
}

/// Real `UNUserNotificationCenter` deliverer active when running inside `Vapor.app`.
public final class MacUserNotificationDeliverer: NSObject, NotificationDelivering, UNUserNotificationCenterDelegate {
    private let center: UNUserNotificationCenter
    private let onActivateTarget: (String?) -> Void

    public static var isAvailableInCurrentProcess: Bool {
        Bundle.main.bundleURL.pathExtension == "app" && Bundle.main.bundleIdentifier != nil
    }

    public init?(onActivateTarget: @escaping (String?) -> Void) {
        guard Self.isAvailableInCurrentProcess else { return nil }
        self.center = UNUserNotificationCenter.current()
        self.onActivateTarget = onActivateTarget
        super.init()
        center.delegate = self
    }

    public func requestAuthorization() {
        center.requestAuthorization(options: [.alert, .sound, .badge]) { _, _ in }
    }

    public func deliver(_ payload: NotificationPayload) {
        let content = UNMutableNotificationContent()
        content.title = payload.title
        content.subtitle = payload.subtitle
        content.body = payload.body
        content.sound = .default
        content.interruptionLevel = .active
        content.threadIdentifier = payload.isBlocking ? "vapor.needs" : "vapor.missions"
        var info: [String: Any] = ["needID": payload.needID]
        if let target = payload.target {
            info["target"] = target
        }
        content.userInfo = info

        let request = UNNotificationRequest(
            identifier: payload.identifier,
            content: content,
            trigger: nil
        )
        center.add(request, withCompletionHandler: nil)
    }

    public func removeDelivered(identifiers: [String]) {
        guard !identifiers.isEmpty else { return }
        center.removeDeliveredNotifications(withIdentifiers: identifiers)
    }

    public func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        completionHandler([.banner, .sound, .list])
    }

    public func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        guard response.actionIdentifier == UNNotificationDefaultActionIdentifier else {
            completionHandler()
            return
        }
        let target = response.notification.request.content.userInfo["target"] as? String
        DispatchQueue.main.async { [onActivateTarget] in
            onActivateTarget(target)
        }
        completionHandler()
    }
}
