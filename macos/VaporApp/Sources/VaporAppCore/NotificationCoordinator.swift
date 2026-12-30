// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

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
    private var lastSeen: [String: String] = [:]
    private var delivered: [SeenKey: String] = [:]
    private var recentResults: [SeenKey] = []
    private(set) var hasDeferredQuestions = false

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
        // [queue.changed] A lost feed can carry the last snapshot. Withdraw its
        // banners and keep the versions for the first live snapshot after it.
        guard hasSnapshot, case .connected = connection else {
            if !delivered.isEmpty {
                deliverer.removeDelivered(identifiers: Array(delivered.values))
                delivered.removeAll()
            }
            hasDeferredQuestions = false
            return BadgeState(connection: connection)
        }

        var blockingCount = 0
        var failedCount = 0
        for need in needs {
            if need.isBlocking { blockingCount += 1 }
            if need.failed { failedCount += 1 }
        }
        let badge = BadgeState(
            blockingCount: blockingCount,
            reviewCount: needs.count - blockingCount,
            failedCount: failedCount,
            connection: connection
        )

        // [queue.changed] Keep a new unanswered question eligible while the screen is
        // in front. A replacement or withdrawal retires the previous version.
        let quiet = isPopoverVisible || isRexFrontmost
        var seen: [String: String] = [:]
        var active: Set<SeenKey> = []
        var fresh: Set<SeenKey> = []
        hasDeferredQuestions = false
        for need in needs {
            let key = SeenKey(id: need.id, seen: need.seen)
            let previous = lastSeen[need.id]
            // [queue.changed] Withdraw the banner during confirmation or
            // a disconnect. Remember the form or menu in case it returns.
            if need.kind == .checkSession && need.reply == .pane &&
                (need.seen.hasPrefix("question-") || need.seen.hasPrefix("permission-")) {
                seen[need.id] = previous
                continue
            }
            if need.kind == .checkSession &&
                (need.reply == .one([]) || (previous != nil && previous != need.seen)) {
                seen[need.id] = previous ?? need.seen
                continue
            }
            if previous != need.seen {
                if seeded && quiet && need.kind == .question {
                    hasDeferredQuestions = true
                    continue
                }
                // [missions.stop] A missing mission read hides a result until
                // the next successful read. Keep only recent result versions.
                let result = need.kind == .missionResult
                let repeated = result && recentResults.contains(key)
                if result && !repeated {
                    recentResults.append(key)
                    if recentResults.count > 256 { recentResults.removeFirst() }
                }
                if seeded && !quiet && !repeated { fresh.insert(key) }
            }
            seen[need.id] = need.seen
            active.insert(key)
        }
        let replacing = Set(fresh.map(\.id))
        let stale = delivered.keys.filter { !active.contains($0) }
        let removed = stale.compactMap { key -> String? in
            let identifier = delivered.removeValue(forKey: key)
            return replacing.contains(key.id) ? nil : identifier
        }
        if !removed.isEmpty {
            deliverer.removeDelivered(identifiers: removed)
        }
        lastSeen = seen
        seeded = true
        for need in needs {
            let key = SeenKey(id: need.id, seen: need.seen)
            guard fresh.remove(key) != nil else { continue }
            let payload = Self.makePayload(for: need)
            delivered[key] = payload.identifier
            deliverer.deliver(payload)
        }

        return badge
    }

    public static func makePayload(for need: Need) -> NotificationPayload {
        let subtitle: String
        switch need.kind {
        case .permission:
            subtitle = "Needs permission"
        case .question:
            subtitle = "Needs an answer"
        case .checkSession:
            subtitle = "Check the session"
        case .signIn:
            if need.session != nil, case .one(let answers) = need.reply,
               answers.contains(where: { $0.opens && $0.id == "open" }) {
                subtitle = "Needs you in Vapor Browser"
            } else {
                subtitle = "Needs sign-in"
            }
        case .usage:
            subtitle = "Usage limit reached"
        case .review:
            subtitle = need.failed ? "Needs review" : "Ready for review"
        case .missionResult:
            subtitle = need.failed ? "Mission failed" : "Mission result"
        case .unknown:
            subtitle = "Needs attention"
        }

        let privatePrompt = need.kind == .checkSession || need.seen.hasPrefix("question-")
        var summary: String
        if privatePrompt {
            summary = subtitle
        } else if !need.care, !need.unchecked, need.kind == .missionResult || need.kind == .review {
            summary = compactSingleLine(String(reportText(need.text).characters))
        } else {
            summary = compactSingleLine(need.text)
        }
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

/// Retry an explicit failure once. Reuse the request identifier so a replacement
/// can cancel a delayed attempt. All callbacks run on the main queue.
final class BannerSubmissions {
    enum Result { case accepted, denied, failed }
    typealias Submit = (@escaping (Result) -> Void) -> Void

    private var pending: [String: UUID] = [:]
    private var ready: [String: Submit] = [:]
    private let schedule: (@escaping () -> Void) -> Void
    var mayRetry: () -> Bool = { true }
    var hasDeferredRetries: Bool { !ready.isEmpty }

    init(schedule: @escaping (@escaping () -> Void) -> Void) {
        self.schedule = schedule
    }

    func cancel(_ identifiers: [String]) {
        for id in identifiers {
            pending.removeValue(forKey: id)
            ready.removeValue(forKey: id)
        }
    }

    // The timer can fire after the feed disconnects or the person opens Rex.
    // A new snapshot retires obsolete requests before it releases retries.
    func resume() {
        guard !ready.isEmpty, mayRetry() else { return }
        let batch = ready
        ready.removeAll()
        for submit in batch.values { submit { _ in } }
    }

    func send(_ id: String, submit: @escaping Submit) {
        let version = UUID()
        ready.removeValue(forKey: id)
        pending[id] = version
        submit { [weak self] result in
            guard let self, self.pending[id] == version else { return }
            guard case .failed = result else {
                self.pending.removeValue(forKey: id)
                return
            }
            self.schedule { [weak self] in
                guard let self, self.pending[id] == version else { return }
                self.pending.removeValue(forKey: id)
                self.ready[id] = submit
                self.resume()
            }
        }
    }
}

/// Real `UNUserNotificationCenter` deliverer active when running inside `Vapor.app`.
public final class MacUserNotificationDeliverer: NSObject, NotificationDelivering, UNUserNotificationCenterDelegate {
    private let center: UNUserNotificationCenter
    let submissions = BannerSubmissions { retry in
        DispatchQueue.main.asyncAfter(deadline: .now() + 1, execute: retry)
    }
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
        submissions.send(request.identifier) { [center] finish in
            center.add(request) { error in
                let result: BannerSubmissions.Result
                if let error {
                    result = (error as? UNError)?.code == .notificationsNotAllowed ? .denied : .failed
                } else {
                    result = .accepted
                }
                DispatchQueue.main.async { finish(result) }
            }
        }
    }

    public func removeDelivered(identifiers: [String]) {
        guard !identifiers.isEmpty else { return }
        submissions.cancel(identifiers)
        center.removePendingNotificationRequests(withIdentifiers: identifiers)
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
