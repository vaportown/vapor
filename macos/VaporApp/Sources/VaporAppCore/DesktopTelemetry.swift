// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import AppKit
import Sparkle

// The CLI checks this vocabulary again at the spool boundary.
enum DesktopFeature: String, CaseIterable, Sendable {
    case launch = "mac_launch"
    case setupShown = "mac_setup_shown"
    case rexInstallStarted = "mac_rex_install_started"
    case rexInstalled = "mac_rex_installed"
    case rexReady = "mac_rex_ready"
    case rexFailed = "mac_rex_failed"
    case setupSkipped = "mac_setup_skipped"
    case serviceReady = "mac_service_ready"
    case rexOpened = "mac_rex_opened"
    case rexOpenFailed = "mac_rex_open_failed"
    case terminalStarted = "mac_terminal_started"
    case terminalFailed = "mac_terminal_failed"
    case updateAvailable = "mac_update_available"
    case updateDownloaded = "mac_update_downloaded"
    case updateInstalling = "mac_update_installing"
    case updateFailed = "mac_update_failed"
}

/// The signed helper owns the preference, policy, and local spool. The desktop has
/// no second install ID, sender, or copy of what the notice promises.
@MainActor
final class DesktopTelemetry {
    enum Command: Equatable, Sendable {
        case notice, acknowledge, disable, record(DesktopFeature)
        case target(UInt64), ready(UInt64), abortUpdate

        private static func number(_ value: String?) -> UInt64? {
            guard let value, let number = UInt64(value), number > 0, String(number) == value else { return nil }
            return number
        }

        static func installing(build: String) -> Self {
            number(build).map(Self.target) ?? .record(.updateInstalling)
        }

        static func connected(build: String?) -> Self {
            return number(build).map(Self.ready) ?? .record(.serviceReady)
        }

        var arguments: [String] {
            switch self {
            case .notice: return ["telemetry", "notice-mac"]
            case .acknowledge: return ["telemetry", "acknowledge-mac"]
            case .disable: return ["telemetry", "disable"]
            case .record(let feature): return ["telemetry", "record-mac", feature.rawValue]
            case .target(let build): return Self.record(.updateInstalling).arguments + [String(build)]
            case .ready(let build): return Self.record(.serviceReady).arguments + [String(build)]
            case .abortUpdate: return ["telemetry", "abort-mac-update"]
            }
        }
    }

    private let invoke: (Command) async -> String?
    private let ask: @MainActor (String) -> Bool
    private let retrySave: @MainActor (Bool) -> Bool
    private(set) var canRecord = false
    private var serviceReady = false

    init(invoke: @escaping (Command) async -> String? = { await DesktopTelemetry.run($0) },
         ask: @escaping @MainActor (String) -> Bool = { notice in
             let alert = NSAlert()
             alert.messageText = "Share usage and crash data?"
             alert.informativeText = notice
             alert.addButton(withTitle: "Share data")
             alert.addButton(withTitle: "Turn off sharing").keyEquivalent = "\u{1b}"
             NSApp.activate()
             return alert.runModal() == .alertFirstButtonReturn
         }, retrySave: @escaping @MainActor (Bool) -> Bool = { share in
             let alert = NSAlert()
             alert.messageText = "Vapor couldn’t confirm your choice"
             alert.informativeText = share
                 ? "Try again to save “Share data” for usage and crash reports."
                 : "Try again to turn off sharing. You can also run vapor telemetry disable in a terminal."
             alert.addButton(withTitle: "Try again")
             alert.addButton(withTitle: "Cancel").keyEquivalent = "\u{1b}"
             return alert.runModal() == .alertFirstButtonReturn
         }) {
        self.invoke = invoke
        self.ask = ask
        self.retrySave = retrySave
    }

    func start(interactive: Bool) async {
        // A login item must never display or acknowledge a notice. The helper checks
        // the current consent on each record, including after a change from the CLI.
        if interactive {
            guard let notice = await invoke(.notice) else { return }
            if !notice.isEmpty {
                let share = ask(notice)
                guard await saveSharing(share), share else { return }
            }
        }
        canRecord = true
    }

    func disable() async {
        canRecord = false
        _ = await saveSharing(false)
    }

    private func saveSharing(_ share: Bool) async -> Bool {
        while await invoke(share ? .acknowledge : .disable) == nil {
            guard retrySave(share) else { return false }
        }
        return true
    }

    func record(_ feature: DesktopFeature) {
        if feature == .serviceReady {
            connected(build: nil)
        } else {
            send(.record(feature))
        }
    }

    func connected(build: String?) {
        guard canRecord, !serviceReady else { return }
        serviceReady = true
        send(.connected(build: build))
    }

    func installing(build: String) {
        send(.installing(build: build))
    }

    func abortUpdate() {
        send(.abortUpdate)
    }

    private func send(_ command: Command) {
        guard canRecord else { return }
        Task { [invoke] in _ = await invoke(command) }
    }

    private static let queue = DispatchQueue(label: "town.vapor.app.telemetry", qos: .utility)

    nonisolated static func environment(_ values: [String: String]) -> [String: String] {
        values.filter { ["HOME", "CI", "DO_NOT_TRACK", "VAPOR_TELEMETRY_DISABLED", "VAPOR_TELEMETRY_DEBUG"].contains($0.key) }
    }

    private static func run(_ command: Command) async -> String? {
        await withCheckedContinuation { continuation in
            queue.async { continuation.resume(returning: execute(command)) }
        }
    }

    private nonisolated static func execute(_ command: Command) -> String? {
        let helper = Bundle.main.bundleURL.resolvingSymlinksInPath().appendingPathComponent("Contents/Helpers/vapor")
        guard helper.resolvingSymlinksInPath().path == helper.path else { return nil }
        let process = Process()
        process.executableURL = helper
        process.arguments = command.arguments
        process.environment = environment(ProcessInfo.processInfo.environment)
        process.standardInput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        let pipe = command == .notice ? Pipe() : nil
        if let pipe { process.standardOutput = pipe } else { process.standardOutput = FileHandle.nullDevice }
        let finished = DispatchSemaphore(value: 0)
        process.terminationHandler = { _ in finished.signal() }
        do { try process.run() } catch { return nil }
        guard finished.wait(timeout: .now() + 3) == .success else {
            if process.isRunning { process.terminate() }
            return nil
        }
        guard process.terminationReason == .exit, process.terminationStatus == 0 else { return nil }
        guard let pipe else { return "" }
        let bytes = pipe.fileHandleForReading.readData(ofLength: 4097)
        return parseNotice(bytes)
    }

    nonisolated static func parseNotice(_ bytes: Data) -> String? {
        if bytes.isEmpty { return "" }
        let marker = "VAPOR_MAC_NOTICE_1\n"
        guard bytes.count <= 4096, let text = String(data: bytes, encoding: .utf8),
              text.hasPrefix(marker) else { return nil }
        let notice = text.dropFirst(marker.count).trimmingCharacters(in: .whitespacesAndNewlines)
        guard notice.hasSuffix("https://vapor.town/privacy") else { return nil }
        return notice
    }

    nonisolated static func isUpdateFailure(_ error: NSError) -> Bool {
        // Sparkle uses its error delegate for "up to date", cancel, and authorize later.
        error.domain == SUSparkleErrorDomain && ![1001, 4007, 4008].contains(error.code)
    }
}
