// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Darwin
import Foundation
import Security

/// Pin both the bundle we launch and the peer on each connected socket.
/// The socket's owner and pathname alone cannot authenticate a local helper.
enum LocalHost {
    private static let requirementText = """
    anchor apple generic and identifier "town.vapor.mac" \
    and certificate leaf[subject.OU] = "8AAP53VTW3" \
    and certificate 1[field.1.2.840.113635.100.6.2.6] exists \
    and certificate leaf[field.1.2.840.113635.100.6.1.13] exists
    """

    private static var requirement: SecRequirement? {
        var value: SecRequirement?
        guard SecRequirementCreateWithString(requirementText as CFString, [], &value) == errSecSuccess
        else { return nil }
        return value
    }

    private static var locations: [URL] {
        let home = FileManager.default.homeDirectoryForCurrentUser
        return [home.appendingPathComponent("Applications/Vapor.app"), URL(fileURLWithPath: "/Applications/Vapor.app")]
    }

    static var installed: Bool {
        locations.contains { FileManager.default.fileExists(atPath: $0.path) }
    }

    static var signedHost: Bool {
        var process: SecCode?
        guard let requirement, SecCodeCopySelf([], &process) == errSecSuccess, let process else { return false }
        return SecCodeCheckValidity(process, .noNetworkAccess, requirement) == errSecSuccess
    }

    static func isSignedPeer(_ fd: Int32) -> Bool {
        var token = audit_token_t()
        var length = socklen_t(MemoryLayout.size(ofValue: token))
        guard getsockopt(fd, SOL_LOCAL, LOCAL_PEERTOKEN, &token, &length) == 0,
              length == MemoryLayout.size(ofValue: token), let requirement else { return false }
        let audit = withUnsafeBytes(of: &token) { Data($0) }
        var peer: SecCode?
        let attrs = [kSecGuestAttributeAudit as String: audit] as CFDictionary
        guard SecCodeCopyGuestWithAttributes(nil, attrs, [], &peer) == errSecSuccess, let peer else { return false }
        return SecCodeCheckValidity(peer, .noNetworkAccess, requirement) == errSecSuccess
    }

    private static func executable() throws -> URL {
        guard let requirement else { throw AgentError.vaporUnavailable }
        for location in locations {
            var code: SecStaticCode?
            var info = stat()
            guard lstat(location.path, &info) == 0, info.st_mode & S_IFMT == S_IFDIR,
                  SecStaticCodeCreateWithPath(location as CFURL, [], &code) == errSecSuccess, let code,
                  SecStaticCodeCheckValidity(code, .noNetworkAccess, requirement) == errSecSuccess,
                  let data = try? Data(contentsOf: location.appendingPathComponent("Contents/Info.plist")),
                  let plist = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any],
                  plist["VaporAgentsProtocolVersion"] as? Int == AgentClient.protocolVersion,
                  plist["CFBundleExecutable"] as? String == "Vapor" else { continue }
            return location.appendingPathComponent("Contents/MacOS/Vapor")
        }
        throw AgentError.vaporUnavailable
    }

    actor Launcher {
        static let shared = Launcher()
        private var lastLaunch: ContinuousClock.Instant?

        func start() throws {
            try Task.checkCancellation()
            try AgentLaunchContext.requirePerson()
            if let lastLaunch, lastLaunch.duration(to: .now) < .seconds(5) { return }
            let process = Process()
            process.executableURL = try executable()
            process.arguments = ["--serve-local-agent"]
            process.currentDirectoryURL = URL(fileURLWithPath: "/")
            process.environment = [
                "HOME": FileManager.default.homeDirectoryForCurrentUser.path,
                "TMPDIR": FileManager.default.temporaryDirectory.path,
                "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
            ]
            process.standardInput = FileHandle.nullDevice
            process.standardOutput = FileHandle.nullDevice
            process.standardError = FileHandle.nullDevice
            do { try process.run() } catch { throw AgentError.vaporUnavailable }
            lastLaunch = .now
        }
    }
}

struct LocalConnection: LocalAgentBackend {
    let endpoint: LocalEndpoint

    init(endpoint: LocalEndpoint = .standard) { self.endpoint = endpoint }

    func status() async throws -> LocalAgentStatus {
        let reply = try await exchange(nil, onText: { _ in })
        guard case .status(let status) = reply else { throw AgentError.invalidResponse }
        return status
    }

    func start() async throws -> LocalAgentStatus {
        do { return try await status() } catch AgentError.vaporUnavailable {
            guard endpoint.path == LocalEndpoint.standard.path else { throw AgentError.vaporUnavailable }
        }
        try await LocalHost.Launcher.shared.start()
        let until = ContinuousClock.now.advanced(by: .seconds(5))
        repeat {
            try await Task.sleep(for: .milliseconds(80))
            do { return try await status() } catch AgentError.vaporUnavailable {}
        } while ContinuousClock.now < until
        throw AgentError.vaporUnavailable
    }

    /// The wire has no installation operation. Model downloads need a local action in the hosting app.
    func prepare(progress: @escaping @Sendable (Double) -> Void) async throws {
        let current = try await start()
        if let issue = current.issue { throw issue }
        progress(1)
    }

    func generate(_ prompt: LocalAgentPrompt, onText: @escaping @Sendable (String) -> Void) async throws -> String {
        try prompt.validate()
        let reply = try await exchange(prompt, onText: onText)
        guard case .result(let text) = reply else { throw AgentError.invalidResponse }
        return text
    }

    private func exchange(
        _ prompt: LocalAgentPrompt?, onText: @escaping @Sendable (String) -> Void
    ) async throws -> AgentWireReply {
        if endpoint.path == LocalEndpoint.standard.path { try AgentLaunchContext.requirePerson() }
        let socket = try AgentSocket(timeout: prompt == nil ? .seconds(5) : .seconds(120))
        return try await withTaskCancellationHandler {
            try Task.checkCancellation()
            do {
                let reply = try await agentIO {
                    try socket.connect(to: endpoint)
                    try socket.write(AgentWireRequest(version: AgentClient.protocolVersion, prompt: prompt))
                    var streamed = ""
                    for _ in 0...8192 {
                        let frame: AgentWireReply = try socket.read(within: .seconds(120))
                        switch frame {
                        case .failed(let error): throw error
                        case .status where prompt == nil: return frame
                        case .delta(let text) where prompt != nil:
                            guard !text.isEmpty, streamed.utf8.count + text.utf8.count <= 131_072
                            else { throw AgentError.invalidResponse }
                            streamed += text
                            onText(text)
                        case .result(let text) where prompt != nil:
                            guard text.utf8.count <= 131_072, streamed.isEmpty || streamed.utf8.elementsEqual(text.utf8)
                            else { throw AgentError.invalidResponse }
                            if streamed.isEmpty, !text.isEmpty { onText(text) }
                            return frame
                        default: throw AgentError.invalidResponse
                        }
                    }
                    throw AgentError.invalidResponse
                }
                try Task.checkCancellation()
                return reply
            } catch {
                try Task.checkCancellation()
                throw error
            }
        } onCancel: { socket.interrupt() }
    }
}
