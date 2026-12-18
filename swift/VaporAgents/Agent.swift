// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Foundation

/// Each choice names one destination. Requests cannot rotate between providers.
public enum AgentProvider: String, CaseIterable, Codable, Sendable {
    case local, claude, codex, agy

    public var displayName: String {
        switch self {
        case .local: "On this Mac"
        case .claude: "Claude Code"
        case .codex: "Codex"
        case .agy: "Antigravity"
        }
    }
}

public enum AgentError: String, Error, LocalizedError, Codable, Sendable {
    case invalidRequest, consentRequired, vaporUnavailable, providerUnavailable
    case setupRequired, busy, timeout, invalidResponse, generationFailed, unsupported
    case roundLimit, invalidToolResults
    case insufficientSpace, insufficientMemory

    /// Safe for display. Raw provider diagnostics can contain prompt text.
    public var errorDescription: String? {
        switch self {
        case .invalidRequest: "Check the request size, messages, and tool definitions."
        case .consentRequired: "Review the request and approve sending it to the selected provider."
        case .vaporUnavailable:
            if AgentLaunchContext.wrapped() {
                "Open the app from Applications outside a Vapor session, then try again."
            } else {
                "Install or update Vapor, then try again."
            }
        case .providerUnavailable: "Check the provider’s installation and sign-in with Vapor."
        case .setupRequired: "Open Vapor and prepare the local model while online."
        case .busy: "The model is busy. Try again after the current request finishes."
        case .timeout: "The request timed out. Try a shorter request."
        case .invalidResponse: "The reply was incomplete or contained an invalid tool call. Try again."
        case .generationFailed: "The model stopped without a reply. Check its setup and try again."
        case .unsupported: "On-device generation requires a compatible Mac with Apple silicon."
        case .roundLimit: "The model requested more steps. Review the results before starting another turn."
        case .invalidToolResults: "Return one observation per proposed action, in the same order."
        case .insufficientSpace: "Free disk space for the local model, then resume setup in Vapor."
        case .insufficientMemory: "Close other memory-intensive apps, then try loading the model again."
        }
    }
}

/// An action proposed by the model. The app decides whether and how to perform it.
public struct AgentToolCall: Equatable, Sendable, Identifiable {
    public let id: String
    public let name: String
    /// A JSON object validated against the tool's parameter schema.
    public let arguments: String

    public func decode<T: Decodable>(_ type: T.Type) throws -> T {
        try JSONDecoder().decode(type, from: Data(arguments.utf8))
    }
}

public struct AgentReply: Equatable, Sendable {
    public let text: String
    public let toolCalls: [AgentToolCall]
}

/// An immutable copy of what the app offers to the model. Display the destination
/// and text together. Ask again if either changes, including after a tool result.
public struct AgentPreview: Identifiable, Sendable {
    public let provider: AgentProvider
    public let text: String
    public let id: String
    public var requiresConsent: Bool { provider != .local }
    let request: AgentRequest

    /// Validate output from an app-owned model with the same tool schemas.
    /// Text-only requests take a string. Requests with tools take one complete
    /// {"text":"…","tool_calls":[{"name":"…","arguments":{}}]} response.
    public func validateResponse(_ text: String) throws -> AgentReply {
        try request.reply(text)
    }
}

public struct AgentStatus: Equatable, Sendable {
    public let provider: AgentProvider
    public let local: LocalAgentStatus?
    public let issue: AgentError?
    public var isReady: Bool { issue == nil }

    public var guidance: String {
        switch (provider, issue) {
        case (.local, nil): "Requests run on this Mac. Test a reply before going offline."
        case (.local, .setupRequired) where local?.state == .damaged:
            "Open Vapor to repair the model, then test a reply."
        case (.local, .busy) where local?.state == .installing:
            "Finish the model download in Vapor, then test a reply."
        case (.local, let issue?): issue.localizedDescription
        case (_, .providerUnavailable):
            "Install \(provider.displayName), sign in, and check the harness in Vapor."
        case (_, let issue?): issue.localizedDescription
        case (_, nil):
            "Review each request before sending it to \(provider.displayName). Provider usage limits apply."
        }
    }
}

public struct LocalAgentStatus: Equatable, Codable, Sendable {
    public enum State: String, Codable, Sendable {
        case available, installing, ready, unsupported, busy, damaged
        case insufficientSpace, insufficientMemory
    }

    public let modelID: String
    public let displayName: String
    public let bytes: Int64
    public let state: State

    public init(modelID: String, displayName: String, bytes: Int64, state: State) {
        self.modelID = modelID
        self.displayName = displayName
        self.bytes = bytes
        self.state = state
    }

    public var issue: AgentError? {
        switch state {
        case .available, .damaged: .setupRequired
        case .busy, .installing: .busy
        case .unsupported: .unsupported
        case .insufficientSpace: .insufficientSpace
        case .insufficientMemory: .insufficientMemory
        case .ready: nil
        }
    }
}

/// Choose how a local model proposes calls. The app validates each reply in either mode.
public enum LocalToolFormat: String, Codable, Sendable {
    /// Allow the runtime to use native function proposals when supported.
    case automatic
    /// Ask for the JSON envelope in text, even if the runtime supports native calls.
    case structuredText
}

/// The runtime receives text only. Generation uses installed weights.
public struct LocalAgentPrompt: Codable, Equatable, Sendable {
    public let system: String
    public let user: String
    public let maxTokens: Int
    public let temperature: Double
    // Omit the default from the wire. The hosted CLI accepts only the four fields above.
    private let localToolFormat: LocalToolFormat?

    /// For runtimes that support native function proposals. Validate first.
    /// Decode messages and tools from user and pass this system text in place
    /// of the JSON instructions. The runtime must never dispatch a proposal.
    public var nativeSystem: String? {
        guard localToolFormat != .structuredText else { return nil }
        return try? AgentRequest.nativeSystem(system: system, user: user)
    }

    public init(
        system: String, user: String, maxTokens: Int, temperature: Double = 0.2,
        localToolFormat: LocalToolFormat = .automatic
    ) {
        self.system = system
        self.user = user
        self.maxTokens = maxTokens
        self.temperature = temperature
        self.localToolFormat = localToolFormat == .automatic ? nil : localToolFormat
    }

    public func validate() throws {
        guard !user.isEmpty, (1...2048).contains(maxTokens), (0...2).contains(temperature),
              user.utf8.count + system.utf8.count <= 65_536 else {
            throw AgentError.invalidRequest
        }
        let toolSystem = try AgentRequest.nativeSystem(system: system, user: user)
        if localToolFormat == .structuredText, toolSystem == nil { throw AgentError.invalidRequest }
    }
}

/// Implement this protocol in the process that owns the warm model.
/// Only an explicit call to prepare may download anything. Report progress in 0...1.
/// Check cancellation during loading and generation. Return the concatenated text.
public protocol LocalAgentBackend: Sendable {
    func status() async throws -> LocalAgentStatus
    func prepare(progress: @escaping @Sendable (Double) -> Void) async throws
    func generate(_ prompt: LocalAgentPrompt, onText: @escaping @Sendable (String) -> Void) async throws -> String
}
