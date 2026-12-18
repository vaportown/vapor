// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Foundation

/// A function the app can offer to the model. The description and parameter
/// schema are visible to the selected provider. Keep private app data out of both.
public struct AgentTool: Sendable {
    public let name: String
    public let description: String
    public let parameters: Data

    /// Parameters use the subset of JSON Schema in the SDK guide.
    public init(
        name: String, description: String,
        parameters: Data = Data(#"{"type":"object","properties":{}}"#.utf8)
    ) throws {
        let shape = try AgentJSON.object(parameters)
        guard shape["type"] as? String == "object", description.utf8.count <= 8192 else {
            throw AgentError.invalidRequest
        }
        _ = try Parameter.parse(shape)
        self.name = try AgentJSON.identifier(name)
        self.description = description
        self.parameters = parameters
    }

    fileprivate func definition() throws -> Object {
        let function: Object = [
            "name": name, "description": description, "parameters": try AgentJSON.object(parameters),
        ]
        return ["type": "function", "function": function]
    }

    /// For app-owned runtimes with native tool calling. Validate the original
    /// argument bytes before decoding into the host's domain type.
    public func validateArguments(_ data: Data) throws {
        let schema = try Parameter.parse(AgentJSON.object(parameters))
        guard let object = try? AgentJSON.object(data), schema.accepts(object) else {
            throw AgentError.invalidResponse
        }
    }
}

extension AgentToolCall {
    fileprivate var message: Object {
        ["id": id, "type": "function", "function": ["name": name, "arguments": arguments]]
    }
}

enum AgentBatch: Sendable {
    case observations([String])
    case stop
}

extension AgentClient {
    /// Run a bounded conversation in memory. Each hosted turn needs fresh consent for its
    /// preview. The app handles each validated batch and returns one observation per proposal.
    /// Keep effects pending until your app's own review, authorization, and undo checks pass.
    public func run(
        _ question: String, instructions: String = "", tools: [AgentTool],
        using provider: AgentProvider = .local, localToolFormat: LocalToolFormat = .automatic,
        maxTurns: Int = 5,
        review: @escaping @Sendable (AgentPreview) async throws -> String? = { _ in nil },
        onText: @escaping @Sendable (String) -> Void = { _ in },
        handle: @escaping @Sendable ([AgentToolCall]) async throws -> [String]
    ) async throws -> AgentReply {
        try await drive(
            question, instructions: instructions, tools: tools, using: provider,
            localToolFormat: localToolFormat, maxTurns: maxTurns,
            review: review, onText: onText
        ) { reply in .observations(try await handle(reply.toolCalls)) }
    }

    func drive(
        _ question: String, instructions: String, tools: [AgentTool],
        using provider: AgentProvider, localToolFormat: LocalToolFormat = .automatic, maxTurns: Int,
        review: @escaping @Sendable (AgentPreview) async throws -> String?,
        onText: @escaping @Sendable (String) -> Void,
        handle: @escaping @Sendable (AgentReply) async throws -> AgentBatch
    ) async throws -> AgentReply {
        guard (1...12).contains(maxTurns), (1...128).contains(tools.count) else { throw AgentError.invalidRequest }
        let definitions = try tools.map { try $0.definition() }
        var messages: [Object] = []
        if !instructions.isEmpty { messages.append(["role": "system", "content": instructions]) }
        messages.append(["role": "user", "content": question])
        for turn in 1...maxTurns {
            try Task.checkCancellation()
            let request = try JSONSerialization.data(withJSONObject: ["messages": messages, "tools": definitions])
            let pending = try preview(request, using: provider, localToolFormat: localToolFormat)
            let approved = pending.requiresConsent ? try await review(pending) : nil
            let reply = try await complete(pending, consentID: approved, onText: onText)
            guard !reply.toolCalls.isEmpty else { return reply }
            // Reserve a turn for the model to acknowledge the application's result.
            guard turn < maxTurns else { throw AgentError.roundLimit }
            try Task.checkCancellation()
            let batch = try await handle(reply)
            try Task.checkCancellation()
            guard case let .observations(observations) = batch else { return reply }
            guard observations.count == reply.toolCalls.count else { throw AgentError.invalidToolResults }
            messages.append([
                "role": "assistant", "content": reply.text, "tool_calls": reply.toolCalls.map(\.message),
            ])
            for (call, observation) in zip(reply.toolCalls, observations) {
                guard observation.utf8.count <= 131_072 else { throw AgentError.invalidToolResults }
                messages.append([
                    "role": "tool", "tool_call_id": call.id, "name": call.name, "content": observation,
                ])
            }
        }
        throw AgentError.roundLimit
    }
}
