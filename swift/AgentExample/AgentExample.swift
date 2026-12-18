// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Foundation
import VaporAgents

@main
struct AgentExample {
    static func main() async {
        do { try await run() }
        catch {
            FileHandle.standardError.write(Data((error.localizedDescription + "\n").utf8))
            exit(1)
        }
    }

    static func run() async throws {
        let client = AgentClient()
        let args = CommandLine.arguments.dropFirst()
        switch args.first {
        case "demo", nil:
            let sample = AgentClient(local: ScriptedModel())
            let tool = try AgentTool(name: "duration", description: "Read the clip duration in seconds.")
            let answer = try await sample.run("How long is the clip?", tools: [tool]) { calls in
                guard calls.count == 1, calls.first?.name == "duration" else { throw AgentError.invalidResponse }
                print("The app read the sample clip’s duration.")
                return ["9"]
            }
            print(answer.text)
        case "verify":
            let status = try await client.verifyLocal()
            print("\(status.displayName) answered on this Mac.")
        case "ask":
            guard let provider = AgentProvider(rawValue: args.dropFirst().first ?? "local") else {
                throw AgentError.invalidRequest
            }
            let preview = try client.preview(text: "Suggest a title for a clip of rain falling on a lake.", using: provider)
            var consent: String?
            if preview.requiresConsent {
                print("Send this request to \(provider.displayName)? Provider usage limits apply.")
                print(preview.text)
                print("Type send to continue. Press Return to cancel.")
                guard readLine() == "send" else { return }
                consent = preview.id
            }
            let reply = try await client.complete(preview, consentID: consent)
            print(reply.text)
        case "status":
            for provider in AgentProvider.allCases {
                let status = await client.status(provider)
                print("\(provider.displayName)  \(status.guidance)")
            }
        default: print("Usage: agent-example [demo|status|verify|ask [local|claude|codex|agy]]")
        }
    }
}

/// A deterministic, two-turn fixture for developers without a model installation.
private struct ScriptedModel: LocalAgentBackend {
    func status() -> LocalAgentStatus {
        .init(modelID: "sample", displayName: "Sample", bytes: 0, state: .ready)
    }

    func prepare(progress: @escaping @Sendable (Double) -> Void) { progress(1) }

    func generate(_ prompt: LocalAgentPrompt, onText: @escaping @Sendable (String) -> Void) throws -> String {
        guard let input = try JSONSerialization.jsonObject(with: Data(prompt.user.utf8)) as? [String: Any],
              let messages = input["messages"] as? [[String: Any]] else { throw AgentError.invalidRequest }
        if messages.last?["role"] as? String == "tool", messages.last?["content"] as? String == "9" {
            return #"{"text":"The clip lasts 9 seconds.","tool_calls":[]}"#
        }
        return #"{"text":"","tool_calls":[{"name":"duration","arguments":{}}]}"#
    }
}
