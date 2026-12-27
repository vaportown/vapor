// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import AppKit
import Foundation
import Security

/// How far an in-app Rex install has got.
enum RexInstallPhase: Equatable {
    case idle
    case checking
    case downloading(version: String, fraction: Double?)
    case verifying
    case installing
    case failed(String)

    var isRunning: Bool {
        switch self {
        case .checking, .downloading, .verifying, .installing: return true
        case .idle, .failed: return false
        }
    }

    var label: String {
        switch self {
        case .idle: return "Install Rex"
        case .checking: return "Finding Rex…"
        case .downloading(let version, let fraction):
            if let fraction { return "Downloading Rex \(version)… \(Int(fraction * 100))%" }
            return "Downloading Rex \(version)…"
        case .verifying: return "Checking signature…"
        case .installing: return "Installing…"
        case .failed: return "Try again"
        }
    }
}

/// Downloads Rex from Superlogical, checks it, and puts it in /Applications, where vapord
/// looks for it. Nothing reaches /Applications until the disk image matches Rex's own
/// EdDSA update key and the app inside carries Superlogical's code signature. An existing
/// Rex is never replaced: Rex updates itself.
enum RexInstaller {
    /// Use the managed service’s launchd PATH, then the app helper, in the same order as vapord.
    static func installedURL(application: URL = URL(fileURLWithPath: RexDistribution.applicationPath),
                             searchDirectories: [String] = managedCommandDirectories()) -> URL? {
        let bundled = server(in: application)
        for directory in searchDirectories {
            let command = URL(fileURLWithPath: directory).appendingPathComponent("rex")
            if isExecutableFile(command) {
                return command.resolvingSymlinksInPath().path == bundled.resolvingSymlinksInPath().path ? application : command
            }
        }
        return isExecutableFile(bundled) ? application : nil
    }

    /// Matches default_launch_agent_path in the host’s crates/vapor/src/daemon.rs.
    static func managedCommandDirectories(home: String = FileManager.default.homeDirectoryForCurrentUser.path) -> [String] {
        ["\(home)/.local/bin", "/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin"]
    }

    private static func server(in application: URL) -> URL {
        application.appendingPathComponent("Contents/Helpers/Rex Server.rex/Contents/MacOS/rex")
    }

    private static func isExecutableFile(_ url: URL) -> Bool {
        var info = stat()
        return stat(url.path, &info) == 0 && info.st_mode & S_IFMT == S_IFREG
            && FileManager.default.isExecutableFile(atPath: url.path)
    }

    /// Installation may race another installer. Leave an existing copy in place and
    /// report success only when the host can find an executable server in that copy.
    private static func existingApplication(at url: URL) throws -> URL? {
        var info = stat()
        if lstat(url.path, &info) == 0 {
            if isExecutableFile(server(in: url)) { return url }
        } else if errno == ENOENT {
            return nil
        }
        throw RexInstallError.failed("Vapor couldn’t find a runnable Rex server in Applications. Check the existing Rex.app, move it aside if needed, then try again.")
    }

    /// Installs the newest stable Rex and returns where it went.
    static func install(session: URLSession = .shared,
                        destination: URL = URL(fileURLWithPath: RexDistribution.applicationPath),
                        progress: @escaping @MainActor (RexInstallPhase) -> Void) async throws -> URL {
        if let installed = try existingApplication(at: destination) { return installed }

        try Task.checkCancellation()
        await progress(.checking)
        let (feed, feedResponse) = try await session.data(from: RexDistribution.appcastURL, delegate: DownloadProgress { _ in })
        guard let finalURL = feedResponse.url, RexDistribution.isAllowed(finalURL),
              (feedResponse as? HTTPURLResponse)?.statusCode == 200
        else { throw RexInstallError.feedUnreadable }
        var arm64 = false
        #if arch(arm64)
        arm64 = true
        #endif
        guard let release = RexAppcast.newestInstallable(
            RexAppcast.releases(in: feed), os: ProcessInfo.processInfo.operatingSystemVersion, isArm64: arm64)
        else { throw RexInstallError.noCompatibleRelease }

        await progress(.downloading(version: release.shortVersion, fraction: 0))
        let tracker = DownloadProgress { fraction in
            Task { @MainActor in progress(.downloading(version: release.shortVersion, fraction: fraction)) }
        }
        let (downloaded, response) = try await session.download(from: release.url, delegate: tracker)
        // The download is ours to remove on every path, including the early refusals.
        defer { try? FileManager.default.removeItem(at: downloaded) }
        guard let landed = response.url, RexDistribution.isAllowed(landed) else {
            throw RexInstallError.untrustedLocation
        }
        guard (response as? HTTPURLResponse)?.statusCode == 200 else {
            throw RexInstallError.failed("Rex’s download server answered with an error. Try again shortly.")
        }

        let work = FileManager.default.temporaryDirectory
            .appendingPathComponent("vapor-rex-install-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: work, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: work) }
        let dmg = work.appendingPathComponent("Rex.dmg")
        try FileManager.default.copyItem(at: downloaded, to: dmg)

        try Task.checkCancellation()
        await progress(.verifying)
        try RexAppcast.verify(try Data(contentsOf: dmg, options: .mappedIfSafe), release: release)

        try Task.checkCancellation()
        await progress(.installing)
        return try await Task.detached(priority: .userInitiated) {
            try copyApp(fromImage: dmg, work: work, to: destination)
        }.value
    }

    private static func copyApp(fromImage dmg: URL, work: URL, to destination: URL) throws -> URL {
        let mount = work.appendingPathComponent("mount", isDirectory: true)
        try FileManager.default.createDirectory(at: mount, withIntermediateDirectories: true)
        let attach = run("/usr/bin/hdiutil", ["attach", dmg.path, "-nobrowse", "-readonly", "-noautoopen",
                                              "-mountpoint", mount.path], timeout: 120)
        guard attach.status == 0 else {
            _ = run("/usr/bin/hdiutil", ["detach", mount.path, "-force", "-quiet"], timeout: 30)
            throw RexInstallError.failed("Couldn’t open the Rex disk image.")
        }
        defer {
            // Spotlight can hold a fresh volume for a moment; force it if a plain detach fails.
            if run("/usr/bin/hdiutil", ["detach", mount.path, "-quiet"], timeout: 30).status != 0 {
                _ = run("/usr/bin/hdiutil", ["detach", mount.path, "-force", "-quiet"], timeout: 30)
            }
        }

        let source = mount.appendingPathComponent("Rex.app")
        guard isExecutableFile(server(in: source)) else {
            throw RexInstallError.failed("The Rex disk image is missing its runnable server.")
        }
        try checkSignature(of: source)

        let applications = destination.deletingLastPathComponent()
        guard FileManager.default.isWritableFile(atPath: applications.path) else {
            // Leave the person with the image open in Finder so they can drag Rex across.
            let kept = FileManager.default.temporaryDirectory.appendingPathComponent("Rex-\(UUID().uuidString).dmg")
            try FileManager.default.copyItem(at: dmg, to: kept)
            DispatchQueue.main.async { NSWorkspace.shared.open(kept) }
            throw RexInstallError.applicationsNotWritable
        }
        // Copy beside the destination, check the copy, then move it into place in one step.
        let staging = applications.appendingPathComponent(".Rex-\(UUID().uuidString).app")
        defer { try? FileManager.default.removeItem(at: staging) }
        let copy = run("/usr/bin/ditto", [source.path, staging.path], timeout: 300)
        guard copy.status == 0 else {
            throw RexInstallError.failed("Couldn’t copy Rex to Applications.")
        }
        try checkSignature(of: staging)
        guard isExecutableFile(server(in: staging)) else {
            throw RexInstallError.failed("The copied Rex server cannot run. Try installing Rex again.")
        }
        if let installed = try existingApplication(at: destination) { return installed }
        do {
            try FileManager.default.moveItem(at: staging, to: destination)
        } catch let error as CocoaError where error.code == .fileWriteFileExists {
            guard let installed = try existingApplication(at: destination) else { throw error }
            return installed
        }
        return destination
    }

    /// Accepts only an app signed by Superlogical's Developer ID with Rex's identifier,
    /// checked strictly across every nested helper.
    static func checkSignature(of app: URL) throws {
        var code: SecStaticCode?
        var requirement: SecRequirement?
        guard SecStaticCodeCreateWithPath(app as CFURL, [], &code) == errSecSuccess, let code,
              SecRequirementCreateWithString(RexDistribution.codeRequirement as CFString, [], &requirement) == errSecSuccess,
              let requirement
        else { throw RexInstallError.appSignatureInvalid }
        let flags = SecCSFlags(rawValue: kSecCSCheckAllArchitectures | kSecCSStrictValidate | kSecCSCheckNestedCode)
            .union(.enforceRevocationChecks)
        guard SecStaticCodeCheckValidity(code, flags, requirement) == errSecSuccess else {
            throw RexInstallError.appSignatureInvalid
        }
    }

    /// Runs a tool and gives up after `timeout` seconds, so a stuck disk image can't leave
    /// the install running forever.
    private static func run(_ executable: String, _ arguments: [String],
                            timeout: TimeInterval) -> (status: Int32, output: String) {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = arguments
        let pipe = Pipe()
        // hdiutil would wait for a license answer on stdin; there is none to give.
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = pipe
        process.standardError = pipe
        do { try process.run() } catch { return (-1, error.localizedDescription) }
        let deadline = DispatchWorkItem { if process.isRunning { process.terminate() } }
        DispatchQueue.global().asyncAfter(deadline: .now() + timeout, execute: deadline)
        defer { deadline.cancel() }
        let output = String(data: pipe.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) ?? ""
        process.waitUntilExit()
        return (process.terminationStatus, output)
    }

    /// Reports download progress by watching the task's own progress; the async download
    /// API does not deliver per-chunk delegate calls.
    private final class DownloadProgress: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
        private let report: @Sendable (Double) -> Void
        private let lock = NSLock()
        private var observation: NSKeyValueObservation?
        private var lastPercent = -1

        init(report: @escaping @Sendable (Double) -> Void) { self.report = report }

        func urlSession(_ session: URLSession, task: URLSessionTask,
                        willPerformHTTPRedirection response: HTTPURLResponse,
                        newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
            completionHandler(request.url.map(RexDistribution.isAllowed) == true ? request : nil)
        }

        func urlSession(_ session: URLSession, didCreateTask task: URLSessionTask) {
            let observation = task.progress.observe(\.fractionCompleted) { [weak self] progress, _ in
                self?.update(progress.fractionCompleted)
            }
            lock.withLock { self.observation = observation }
        }

        private func update(_ fraction: Double) {
            let percent = Int(fraction * 100)
            let changed: Bool = lock.withLock {
                guard percent > lastPercent else { return false }
                lastPercent = percent
                return true
            }
            if changed { report(Double(percent) / 100) }
        }
    }
}
