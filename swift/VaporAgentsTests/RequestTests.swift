// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Foundation
import Testing
@testable import VaporAgents

@Test func aPreviewCoversTheProviderAndTheRequest() throws {
    let client = AgentClient()
    let local = try client.preview(text: "Name a lake")
    let first = try client.preview(text: "Name a lake", using: .codex)
    let other = try client.preview(text: "Name a river", using: .codex)
    let dest = try client.preview(text: "Name a lake", using: .claude)
    #expect(!local.requiresConsent)
    #expect(first.requiresConsent)
    #expect(Set([local.id, first.id, other.id, dest.id]).count == 4)
    #expect(try client.preview(Data(first.text.utf8), using: .codex).id == first.id)
}

@Test func rejectsDuplicateNamesAndAttachments() {
    for text in [
        #"{"messages":[{"role":"user","content":"a","cont\u0065nt":"b"}]}"#,
        #"{"messages":[{"role":"user","content":"a","image":"b"}]}"#,
        #"{"messages":[{"role":"user","content":"a"}],"endpoint":"https://example.org"}"#,
    ] {
        #expect(throws: AgentError.invalidRequest) { try AgentClient().preview(Data(text.utf8)) }
    }
}

@Test func aQuestionWithNoToolsAlwaysUsesText() throws {
    for provider in AgentProvider.allCases {
        for request in [
            #"{"messages":[{"role":"user","content":"Question"}]}"#,
            #"{"messages":[{"role":"user","content":"Question"}],"tools":[]}"#,
        ] {
            let preview = try AgentClient().preview(Data(request.utf8), using: provider)
            let answer = try preview.validateResponse("Reply")
            #expect(answer.text == "Reply")
            #expect(answer.toolCalls.isEmpty)
            #expect(preview.request.prompt.nativeSystem == nil)
        }
    }
}

@Test func appOwnedModelUsesTheSameValidation() throws {
    let shape = #"{"type":"object","required":["line"],"properties":{"line":{"type":"integer","minimum":1}}}"#
    let tool = try AgentTool(name: "show", description: "Show a line", parameters: Data(shape.utf8))
    let request = #"{"messages":[{"role":"user","content":"Show the first line"}],"tools":[{"type":"function","function":{"name":"show","parameters":\#(shape)}}]}"#
    let preview = try AgentClient().preview(Data(request.utf8))
    try preview.request.prompt.validate()
    let native = try #require(preview.request.prompt.nativeSystem)
    #expect(!native.contains("Reply with exactly one JSON object"))
    #expect(native.contains("The app performs actions only after checking your proposals"))
    #expect(try AgentClient().preview(text: "Question").request.prompt.nativeSystem == nil)
    let malformed = LocalAgentPrompt(
        system: preview.request.prompt.system, user: #"{"messages":[],"tools":[]}"#, maxTokens: 64
    )
    #expect(malformed.nativeSystem == nil)
    #expect(throws: AgentError.invalidRequest) { try malformed.validate() }
    let text = #"{"text":"","tool_calls":[{"name":"show","arguments":{"line":1}}]}"#
    try AgentClient.validateJSONObject(Data(text.utf8))
    try tool.validateArguments(Data(#"{"line":1}"#.utf8))
    #expect(try preview.validateResponse(text).toolCalls.first?.name == "show")
    for data in [
        Data(#"{"line":1,"lin\u0065":2}"#.utf8), Data(#"{"line":1,}"#.utf8),
        Data((String(repeating: " ", count: 131_072) + "{}").utf8), Data("[]".utf8),
    ] {
        #expect(throws: AgentError.invalidRequest) { try AgentClient.validateJSONObject(data) }
        #expect(throws: AgentError.invalidResponse) { try tool.validateArguments(data) }
    }
    #expect(throws: AgentError.invalidResponse) { try tool.validateArguments(Data(#"{"line":0}"#.utf8)) }
    #expect(throws: AgentError.invalidResponse) {
        try preview.validateResponse(text.replacingOccurrences(of: "show", with: "delete"))
    }
}
