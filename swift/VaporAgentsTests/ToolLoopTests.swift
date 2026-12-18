// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Foundation
import Testing
@testable import VaporAgents

private actor Script: LocalAgentBackend {
    var prompts: [LocalAgentPrompt] = []

    func status() -> LocalAgentStatus {
        .init(modelID: "script", displayName: "Test", bytes: 0, state: .ready)
    }

    func prepare(progress: @escaping @Sendable (Double) -> Void) throws { throw AgentError.setupRequired }

    func generate(_ prompt: LocalAgentPrompt, onText: @escaping @Sendable (String) -> Void) throws -> String {
        prompts.append(prompt)
        switch prompts.count {
        case 1: return #"{"text":"","tool_calls":[{"name":"duration","arguments":{}}]}"#
        case 2: return #"{"text":"The clip lasts 9 seconds.","tool_calls":[]}"#
        default: throw AgentError.generationFailed
        }
    }
}

@Test func aValidatedObservationReturnsOnlyToTheSameDestination() async throws {
    let model = Script()
    let tool = try AgentTool(name: "duration", description: "Read the duration in seconds.")
    let reply = try await AgentClient(local: model).run("How long is the clip?", tools: [tool], review: { _ in
        Issue.record("Local generation attempted to send a request")
        return nil
    }) { calls in
        #expect(calls.map(\.name) == ["duration"])
        return ["9"]
    }
    #expect(reply.text == "The clip lasts 9 seconds.")
    let prompts = await model.prompts
    #expect(prompts.count == 2)
    let sent = try AgentJSON.object(Data(prompts[1].user.utf8))
    let messages = try #require(sent["messages"] as? [Object])
    let call = try #require((messages[1]["tool_calls"] as? [Object])?.first)
    #expect(messages[2]["tool_call_id"] as? String == call["id"] as? String)
    #expect(messages[2]["content"] as? String == "9")
}

@Test func structuredTextPersistsAcrossToolObservations() async throws {
    let model = Script()
    let tool = try AgentTool(name: "duration", description: "Read duration.")
    let reply = try await AgentClient(local: model).run(
        "How long?", tools: [tool], using: .local, localToolFormat: .structuredText
    ) { _ in ["9"] }
    #expect(reply.text == "The clip lasts 9 seconds.")
    let prompts = await model.prompts
    #expect(prompts.count == 2)
    #expect(prompts.allSatisfy { $0.nativeSystem == nil && $0.system.contains("exactly one JSON object") })
}

@Test func turnsAndResultsHaveHardLimits() async throws {
    let tool = try AgentTool(name: "duration", description: "Read duration.")
    await #expect(throws: AgentError.roundLimit) {
        try await AgentClient(local: Script()).run("How long?", tools: [tool], maxTurns: 1) { _ in
            Issue.record("Proposals at the turn limit must stay pending")
            return []
        }
    }
    await #expect(throws: AgentError.invalidToolResults) {
        try await AgentClient(local: Script()).run("How long?", tools: [tool]) { _ in [] }
    }
    await #expect(throws: AgentError.consentRequired) {
        try await AgentClient().run("How long?", tools: [tool], using: .claude) { _ in [] }
    }
}
