// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Darwin
import Foundation

/// Match the person-only boundary in the CLI and Vapor for Mac. Check
/// presence, including empty values. Never copy a credential into a child.
enum AgentLaunchContext {
    static let markers = [
        "VAPOR_SESSION_ID", "VAPOR_ACCOUNT_ID", "VAPOR_TASK_ID",
        "VAPOR_SESSION_TOKEN", "VAPOR_SESSION_CREDENTIAL", "VAPOR_SESSION_LINK_CREDENTIAL",
    ]

    static func wrapped(present: (String) -> Bool = { getenv($0) != nil }) -> Bool {
        markers.contains(where: present)
    }

    static func requirePerson(present: (String) -> Bool = { getenv($0) != nil }) throws {
        if wrapped(present: present) { throw AgentError.vaporUnavailable }
    }
}

struct RemoteAgent: Sendable {
    private let directories: [String]

    init(directories: [String]? = nil) {
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        self.directories = directories ?? [
            "\(home)/.local/bin", "/opt/homebrew/bin", "/usr/local/bin", "\(home)/.bun/bin",
            "\(home)/.cargo/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin",
        ]
    }

    private func executable(_ name: String) -> URL? {
        for folder in directories {
            let url = URL(fileURLWithPath: folder).appendingPathComponent(name)
            var info = stat()
            guard stat(url.path, &info) == 0, info.st_mode & S_IFMT == S_IFREG,
                  access(url.path, X_OK) == 0 else { continue }
            // The child resolves the provider from this same search path.
            // Never validate a later copy while the first one shadows it.
            guard info.st_mode & 0o022 == 0, info.st_uid == getuid() || info.st_uid == 0,
                  stat(folder, &info) == 0, info.st_mode & 0o002 == 0 else { return nil }
            return url
        }
        return nil
    }

    func isInstalled(_ provider: AgentProvider) -> Bool {
        provider != .local && executable("vapor") != nil && executable(provider.rawValue) != nil
    }

    func check(_ provider: AgentProvider) async throws {
        _ = try await exchange(nil, using: provider)
    }

    func generate(_ prompt: LocalAgentPrompt, using provider: AgentProvider) async throws -> String {
        try await exchange(prompt, using: provider)
    }

    private struct Greeting: Decodable {
        let version: Int
        let provider: AgentProvider
        let ready: Bool
        let issue: AgentError?
    }

    private struct Response: Decodable {
        let text: String?
        let issue: AgentError?
    }

    private func exchange(_ prompt: LocalAgentPrompt?, using provider: AgentProvider) async throws -> String {
        guard provider != .local else { throw AgentError.invalidRequest }
        guard let vapor = executable("vapor") else { throw AgentError.vaporUnavailable }
        guard executable(provider.rawValue) != nil else { throw AgentError.providerUnavailable }
        var descriptors: [Int32] = [-1, -1]
        guard socketpair(AF_UNIX, SOCK_STREAM, 0, &descriptors) == 0 else { throw AgentError.vaporUnavailable }
        let child = FileHandle(fileDescriptor: descriptors[1], closeOnDealloc: true)
        let socket = try AgentSocket(descriptors[0])
        return try await withTaskCancellationHandler {
            try Task.checkCancellation()
            do {
                let result = try await agentIO {
                    try run(vapor, child: child, socket: socket, provider: provider, prompt: prompt)
                }
                try Task.checkCancellation()
                return result
            } catch {
                try Task.checkCancellation()
                throw error
            }
        } onCancel: { socket.interrupt() }
    }

    /// The CLI receives the prompt only after it confirms the selected provider and wire version.
    /// An interactive wrapper can switch providers at a usage limit, so there is no fallback to it.
    private func run(
        _ vapor: URL, child: FileHandle, socket: AgentSocket, provider: AgentProvider, prompt: LocalAgentPrompt?
    ) throws -> String {
        let process = Process()
        process.executableURL = vapor
        process.arguments = ["agent", provider.rawValue, "--stdio"]
        process.standardInput = child
        process.standardOutput = child
        process.standardError = FileHandle.nullDevice
        process.currentDirectoryURL = URL(fileURLWithPath: "/")
        var environment = [
            "HOME": FileManager.default.homeDirectoryForCurrentUser.path,
            "TMPDIR": FileManager.default.temporaryDirectory.path,
            "PATH": directories.joined(separator: ":"),
        ]
        // Preserve restrictions inherited from a session without forwarding credentials.
        if AgentLaunchContext.wrapped() {
            environment["VAPOR_SESSION_ID"] = "inherited"
        }
        process.environment = environment
        let done = DispatchSemaphore(value: 0)
        process.terminationHandler = { _ in done.signal() }
        do { try process.run() } catch { throw AgentError.vaporUnavailable }
        try? child.close()
        defer {
            // EOF also cancels an in-flight model call and releases its Vapor lease.
            socket.interrupt()
            if done.wait(timeout: .now() + 2) == .timedOut, process.isRunning {
                process.terminate()
                if done.wait(timeout: .now() + 1) == .timedOut, process.isRunning {
                    kill(process.processIdentifier, SIGKILL)
                }
            }
        }
        guard let greeting: Greeting = try? socket.read(within: .seconds(8)),
              greeting.version == AgentClient.protocolVersion, greeting.provider == provider
        else { throw AgentError.vaporUnavailable }
        guard greeting.ready else { throw greeting.issue ?? AgentError.providerUnavailable }
        guard let prompt else { return "" }
        try socket.write(AgentWireRequest(version: AgentClient.protocolVersion, prompt: prompt))
        let reply: Response = try socket.read(within: .seconds(110))
        if let issue = reply.issue { throw issue }
        guard let text = reply.text else { throw AgentError.invalidResponse }
        return text
    }
}
