// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Foundation

/// One observation of one destination. An action suggests what to offer the
/// person. It never grants permission to download a model or send a request.
public struct AgentSetup: Equatable, Sendable {
    public enum Check: Equatable, Sendable {
        /// Contact the running service or the provider's CLI without sending a prompt.
        case status(AgentProvider)
        /// Permit the signed helper to start. An embedded backend only reports status.
        case startLocal
        /// Permit startup and a short sample reply without any application data.
        case verifyLocal

        public var provider: AgentProvider {
            switch self {
            case .status(let provider): provider
            case .startLocal, .verifyLocal: .local
            }
        }
    }

    public enum Action: Equatable, Sendable {
        case install, checkStatus, startLocal, setUp, repair, wait
        case freeSpace, freeMemory, unsupported, retry
        case verifyLocal, useLocal, reviewRequest, checkSignIn
    }

    public let provider: AgentProvider
    public let action: Action
    public let local: LocalAgentStatus?
    public let issue: AgentError?
    /// Only shared model setup and repair have a URL. For an embedded
    /// backend, show the offer and ask before calling prepare(progress:).
    public let setupURL: URL?

    init(_ provider: AgentProvider, _ action: Action, model: LocalAgentStatus? = nil,
         issue: AgentError? = nil, shared: Bool = false) {
        self.provider = provider
        self.action = action
        self.local = model
        self.issue = issue ?? model?.issue
        self.setupURL = shared && (action == .setUp || action == .repair) ? AgentClient.localSetupURL : nil
    }

    /// Suggested copy. Apps can localize the action and display the model's
    /// name and byte count without interpreting diagnostic strings.
    public var guidance: String {
        switch action {
        case .install:
            provider == .local
                ? "Install Vapor for Mac to use its shared model."
                : "Check that the Vapor CLI and \(provider.displayName) are installed."
        case .checkStatus:
            provider == .local ? "Check this app’s local model." : "Check \(provider.displayName) with Vapor."
        case .startLocal: "Start the Vapor helper to check the model on this Mac."
        case .setUp: setupURL == nil ? "Set up the model in this app." : "Open Vapor to set up the model."
        case .repair: setupURL == nil ? "Repair the model in this app." : "Open Vapor to repair the model."
        case .wait:
            local?.state == .installing ? "Wait for the download to finish, then check again."
                : "Wait for the current request to finish, then check again."
        case .freeSpace: "Free disk space, then check the model again."
        case .freeMemory: "Close memory-intensive apps, then check the model again."
        case .unsupported: "This Mac cannot run the selected model."
        case .retry: issue?.localizedDescription ?? "Check this destination again."
        case .verifyLocal: "Model found. Test a reply before going offline."
        case .useLocal: "The model answered a sample on this Mac."
        case .reviewRequest: "Review each request before sending it to \(provider.displayName)."
        case .checkSignIn: "Check the installation and sign-in for \(provider.displayName)."
        }
    }

    static func installation(_ provider: AgentProvider, installed: Bool, shared: Bool) -> Self {
        guard installed else { return Self(provider, .install) }
        return Self(provider, provider == .local && shared ? .startLocal : .checkStatus)
    }

    static func failure(
        _ issue: AgentError, during check: Check, shared: Bool, wrapped: Bool, installation: () -> Self
    ) -> Self {
        guard check.provider == .local else {
            return Self(check.provider, issue == .providerUnavailable ? .checkSignIn : .retry, issue: issue)
        }
        if case .status = check, shared, issue == .vaporUnavailable, !wrapped {
            // A closed helper looks unavailable until the person chooses Start.
            return installation()
        }
        let action: Action = switch issue {
        case .busy: .wait
        case .insufficientMemory: .freeMemory
        case .insufficientSpace: .freeSpace
        case .unsupported: .unsupported
        case .setupRequired: .checkStatus // The model may have changed since the sample started.
        case .vaporUnavailable where !shared: .checkStatus
        default: .retry
        }
        return Self(.local, action, issue: issue)
    }

    static func model(_ model: LocalAgentStatus, shared: Bool, tested: Bool) -> Self {
        let action: Action = switch model.state {
        case .available: .setUp
        case .damaged: .repair
        case .installing, .busy: .wait
        case .insufficientMemory: .freeMemory
        case .insufficientSpace: .freeSpace
        case .unsupported: .unsupported
        case .ready: tested ? .useLocal : .verifyLocal
        }
        return Self(.local, action, model: model, shared: shared)
    }
}

extension AgentClient {
    /// Look only for installed software. This does not open a socket, invoke
    /// a client, query an embedded backend, or establish runtime readiness.
    public func installation(_ provider: AgentProvider = .local) -> AgentSetup {
        .installation(provider, installed: isInstalled(provider), shared: usesSharedModel)
    }

    /// Run only the requested check. Cancellation throws even if a backend
    /// returns a late result. Other failures carry a suggested recovery.
    public func check(_ check: AgentSetup.Check) async throws -> AgentSetup {
        try Task.checkCancellation()
        do {
            let model: LocalAgentStatus
            switch check {
            case .status(let provider):
                let observed = try await runtimeStatus(provider)
                try Task.checkCancellation()
                guard let status = observed.local else {
                    return AgentSetup(provider, .reviewRequest)
                }
                model = status
            case .startLocal, .verifyLocal:
                model = try await startLocal()
                try Task.checkCancellation()
            }
            if case .verifyLocal = check, model.issue == nil {
                try await testReply(using: model)
                try Task.checkCancellation()
                return .model(model, shared: usesSharedModel, tested: true)
            }
            return .model(model, shared: usesSharedModel, tested: false)
        } catch is CancellationError {
            throw CancellationError()
        } catch {
            try Task.checkCancellation()
            let issue = error as? AgentError ?? .generationFailed
            return .failure(issue, during: check, shared: usesSharedModel, wrapped: AgentLaunchContext.wrapped()) {
                installation(.local)
            }
        }
    }
}
