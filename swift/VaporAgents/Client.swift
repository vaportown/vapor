// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import CryptoKit
import Foundation

/// A stateless client. The app chooses one destination per turn and owns all history.
public struct AgentClient: Sendable {
    public static let protocolVersion = 1
    /// Preflight a complete UTF-8 JSON object from an app-owned stream. Use
    /// this before decoding or reserializing each event or argument object.
    /// The size limit is 128 KiB and the nesting limit is 24 containers.
    public static func validateJSONObject(_ data: Data) throws {
        _ = try AgentJSON.object(data)
    }

    /// Open the setup page only after a local action. Pass no query, context, or credentials.
    /// Opening the page does not authorize or start a model download.
    public static let localSetupURL = URL(string: "vapor://on-device")!
    private let local: any LocalAgentBackend
    private let remote: RemoteAgent
    private let pauseBeforeRecheck: @Sendable (Duration) async throws -> Void
    var usesSharedModel: Bool { local is LocalConnection }

    /// Talk to Vapor for Mac. No connection, download, or CLI invocation happens during initialization.
    public init() {
        self.init(local: LocalConnection(), remote: RemoteAgent())
    }

    /// Embed an in-process runtime. It must honor the same offline and cancellation rules.
    public init(local: any LocalAgentBackend) {
        self.init(local: local, remote: RemoteAgent())
    }

    init(
        local: any LocalAgentBackend, remote: RemoteAgent,
        pauseBeforeRecheck: @escaping @Sendable (Duration) async throws -> Void = { try await Task.sleep(for: $0) }
    ) {
        self.local = local
        self.remote = remote
        self.pauseBeforeRecheck = pauseBeforeRecheck
    }

    /// Check local installation only. Use status to distinguish an outdated CLI from an unavailable harness.
    public func isInstalled(_ provider: AgentProvider) -> Bool {
        if provider == .local { return !usesSharedModel || LocalHost.installed }
        return remote.isInstalled(provider)
    }

    /// Inspect the selected destination without sending a prompt or starting a model.
    public func status(_ provider: AgentProvider) async -> AgentStatus {
        do {
            return try await runtimeStatus(provider)
        } catch {
            return AgentStatus(provider: provider, local: nil, issue: error as? AgentError ?? .vaporUnavailable)
        }
    }

    func runtimeStatus(_ provider: AgentProvider) async throws -> AgentStatus {
        if provider == .local {
            let state = try await localStatus()
            return AgentStatus(provider: provider, local: state, issue: state.issue)
        }
        try await remote.check(provider)
        return AgentStatus(provider: provider, local: nil, issue: nil)
    }

    public func localStatus() async throws -> LocalAgentStatus {
        try Task.checkCancellation()
        return try await local.status()
    }

    /// Start the signed helper on this Mac if needed. No window or model download.
    public func startLocal() async throws -> LocalAgentStatus {
        if let socket = local as? LocalConnection { return try await socket.start() }
        return try await localStatus()
    }

    /// Only the app hosting the model can start a download. Other apps direct the person
    /// to the model setup in Vapor. Call this after showing download size and destination.
    public func prepare(progress: @escaping @Sendable (Double) -> Void = { _ in }) async throws {
        try Task.checkCancellation()
        try await local.prepare(progress: progress)
        try Task.checkCancellation()
    }

    /// Test a short reply before disconnecting. A warm model may already be loaded.
    public func verifyLocal() async throws -> LocalAgentStatus {
        let status = try await startLocal()
        try await testReply(using: status)
        return status
    }

    func testReply(using status: LocalAgentStatus) async throws {
        try Task.checkCancellation()
        if let issue = status.issue { throw issue }
        // Inkling can spend the first tokens on reasoning before producing visible text.
        let probe = LocalAgentPrompt(
            system: "Answer with one word.", user: "Say ready.",
            maxTokens: status.modelID == "inkling-2-mini" ? 96 : 16, temperature: 0
        )
        let reply = try await local.generate(probe, onText: { _ in })
        try Task.checkCancellation()
        guard Self.isUsableSampleReply(reply) else { throw AgentError.invalidResponse }
    }

    /// Check the complete answer to a short, tool-free probe, as `verifyLocal()` does.
    /// This needs no Vapor installation. It checks for visible text within 128 KiB
    /// and rejects common tool syntax. A pass cannot verify facts or authorize actions.
    public static func isUsableSampleReply(_ raw: String) -> Bool {
        guard raw.utf8.count <= 131_072 else { return false }
        var message = raw.replacingOccurrences(
            of: #"(?i)</?(?:eos|bos|pad)>|<\|(?:endoftext|eot_id|end)\|>"#,
            with: "", options: .regularExpression
        )
        // A role header or an echoed user turn must not count as an answer.
        // Accept plain output or exactly one complete assistant turn.
        let turn = #"(?i)</?(?:start_of_turn|end_of_turn)>"#
        if message.range(of: turn, options: .regularExpression) != nil {
            let header = #"(?i)\A\s*<start_of_turn>\h*(?:model|assistant)\h*\R"#
            let footer = #"(?i)<end_of_turn>\s*\z"#
            guard let start = message.range(of: header, options: .regularExpression),
                  let end = message.range(of: footer, options: .regularExpression),
                  start.upperBound <= end.lowerBound else { return false }
            message = String(message[start.upperBound..<end.lowerBound])
            guard message.range(of: turn, options: .regularExpression) == nil else { return false }
        }
        // The next marker must close the first one. Skipping a nested opener
        // could make the tail of an unfinished thought look like an answer.
        let marker = #"(?i)</?think>|<\|channel\|?>|<channel\|>"#
        let text: String
        if let first = message.range(of: marker, options: .regularExpression) {
            guard message[..<first.lowerBound].allSatisfy(\.isWhitespace),
                  let next = message.range(of: marker, options: .regularExpression,
                                           range: first.upperBound..<message.endIndex) else { return false }
            switch (message[first].lowercased(), message[next].lowercased()) {
            case ("<think>", "</think>"), ("<|channel>", "<channel|>"), ("<|channel|>", "<|channel|>"):
                text = String(message[next.upperBound...])
            default: return false
            }
        } else {
            text = message
        }
        let malformed = #"[{}\[\]<>]|\x{FFFD}|```|[\x00-\x08\x0B\x0C\x0E-\x1F]"#
        let fields = #"(?i)"\w+"\s*:|\b(?:tool|function)_calls?\b|\b(?:call|tool|function)\s*[:=]"#
        let invocation = #"(?im)\b[a-z_]\w*\(|^\h*[a-z_]\w*\s+\(|\(\s*\)"#
        guard text.range(of: malformed, options: .regularExpression) == nil,
              text.range(of: fields, options: .regularExpression) == nil,
              text.range(of: invocation, options: .regularExpression) == nil else { return false }
        return text.contains { character in
            (character.isLetter || character.isNumber || character.isSymbol)
                && !character.unicodeScalars.allSatisfy(\.properties.isDefaultIgnorableCodePoint)
        }
    }

    /// Prepare a text-only chat request using messages and optional function tools.
    /// The identifier covers the destination, local tool format, and normalized request.
    public func preview(
        _ body: Data, using provider: AgentProvider = .local,
        localToolFormat: LocalToolFormat = .automatic
    ) throws -> AgentPreview {
        do {
            guard provider == .local || localToolFormat == .automatic else { throw AgentError.invalidRequest }
            let object = try AgentJSON.object(body)
            let request = try AgentRequest(object, for: provider, localToolFormat: localToolFormat)
            let text = try AgentJSON.encode(object)
            guard text.utf8.count <= 131_072 else { throw AgentError.invalidRequest }
            let format = localToolFormat == .structuredText && !request.tools.isEmpty ? "structuredText\n" : ""
            let digest = SHA256.hash(data: Data("v\(Self.protocolVersion)\n\(provider.rawValue)\n\(format)\(text)".utf8))
            let id = provider.rawValue + ":" + digest.map { String(format: "%02x", $0) }.joined()
            return AgentPreview(provider: provider, text: text, id: id, request: request)
        } catch {
            throw AgentError.invalidRequest
        }
    }

    public func preview(text: String, using provider: AgentProvider = .local) throws -> AgentPreview {
        let body = try JSONSerialization.data(withJSONObject: ["messages": [["role": "user", "content": text]]])
        return try preview(body, using: provider)
    }

    /// Cancel the caller’s request to stop generation. Text deltas arrive off the main actor.
    /// With tools, text and proposals are released only after checking the complete reply.
    /// A busy shared model gets up to four status rechecks before the prompt leaves the app.
    /// The delays total 500 ms, excluding socket I/O. The client never resends a prompt.
    public func complete(
        _ preview: AgentPreview, consentID: String? = nil,
        onText: @escaping @Sendable (String) -> Void = { _ in }
    ) async throws -> AgentReply {
        try Task.checkCancellation()
        guard !preview.requiresConsent || consentID == preview.id else { throw AgentError.consentRequired }
        let request = preview.request
        let raw: String
        switch preview.provider {
        case .local:
            var status = try await startLocal()
            // A cancelled client can disconnect before the shared model finishes stopping.
            // Only repeat status reads. An installation also maps to AgentError.busy.
            if status.state == .busy, usesSharedModel {
                for delay in [50, 100, 150, 200] {
                    try await pauseBeforeRecheck(.milliseconds(delay))
                    status = try await localStatus()
                    if status.state != .busy { break }
                }
            }
            if let issue = status.issue { throw issue }
            try Task.checkCancellation()
            raw = try await local.generate(request.prompt) { delta in
                if request.tools.isEmpty, !Task.isCancelled { onText(delta) }
            }
        case .claude, .codex, .agy:
            raw = try await remote.generate(request.prompt, using: preview.provider)
        }
        try Task.checkCancellation()
        let reply = try preview.validateResponse(raw)
        if preview.requiresConsent || !request.tools.isEmpty, !reply.text.isEmpty { onText(reply.text) }
        return reply
    }
}
