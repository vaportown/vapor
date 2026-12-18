// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Darwin
import Foundation
import VaporAgents

@main
struct AgentExample {
    private struct Declined: Error {}

    static func main() async {
        do { try await run(Array(CommandLine.arguments.dropFirst())) }
        catch is Declined { print("Canceled before sending this request.") }
        catch is CancellationError { print("Canceled.") }
        catch {
            let message = (error as? AgentError)?.localizedDescription
                ?? (error as? LocalCodingError)?.localizedDescription
                ?? "Couldn’t use the temporary sample folder."
            FileHandle.standardError.write(Data((message + "\n").utf8))
            exit(1)
        }
    }

    static func run(_ args: [String]) async throws {
        let client = AgentClient()
        switch args.first {
        case "demo" where args.count == 1, nil:
            try await clip(AgentClient(local: ScriptedModel()), using: .local)
        case "verify" where args == ["verify", "demo"]:
            let example = AgentClient(local: ScriptedModel(ready: false))
            let offer = try await example.localStatus()
            guard offer.state == .available else { throw AgentError.invalidRequest }
            print("\(offer.displayName) needs setup. This simulation downloads nothing.")
            print("Type prepare to simulate setup. Press Return to cancel.")
            guard readLine() == "prepare" else {
                print("Setup canceled.")
                return
            }
            try await example.prepare { print("Setup \(Int($0 * 100))%") }
            try await verify(example)
        case "verify" where args.count == 1:
            try await verify(client)
        case "review":
            guard args == ["review", "demo"] || args == ["review", "local"] else {
                print("Review uses only demo or local. It never sends code to a provider.")
                throw AgentError.invalidRequest
            }
            try await review(args.last == "demo" ? AgentClient(local: ScriptedModel()) : client)
        case "ask", "clip":
            guard args.count <= 2, let provider = AgentProvider(rawValue: args.dropFirst().first ?? "local")
            else { throw AgentError.invalidRequest }
            if args.first == "clip" {
                try await clip(client, using: provider)
            } else {
                let preview = try client.preview(
                    text: "Suggest a title for a clip of rain falling on a lake.", using: provider
                )
                let consent = preview.requiresConsent ? try approve(preview) : nil
                show(try await client.complete(preview, consentID: consent).text)
            }
        case "status" where args.count == 1:
            for provider in AgentProvider.allCases {
                let status = await client.status(provider)
                print("\(provider.displayName)  \(status.guidance)")
            }
        default:
            print("""
            swift run agent-example demo
            swift run agent-example status
            swift run agent-example verify [demo]
            swift run agent-example ask [local|claude|codex|agy]
            swift run agent-example clip [local|claude|codex|agy]
            swift run agent-example review demo|local
            """)
        }
    }

    static func verify(_ client: AgentClient) async throws {
        let model = try await client.startLocal()
        print("\(model.displayName)  \(model.bytes) bytes")
        if let issue = model.issue {
            if issue == .setupRequired {
                let action = model.state == .damaged ? "repair" : "set up"
                print("Open \(AgentClient.localSetupURL) to \(action) the model in Vapor. Then run verify again.")
            }
            throw issue
        }
        let verified = try await client.verifyLocal()
        print("\(verified.displayName) answered on this Mac.")
    }

    /// Print the entire preview as received. Reject hidden terminal controls.
    static func approve(_ preview: AgentPreview) throws -> String {
        guard preview.requiresConsent, preview.text.rangeOfCharacter(from: .controlCharacters) == nil else {
            throw AgentError.invalidRequest
        }
        print("Send this request to \(preview.provider.displayName)? Provider usage limits apply.")
        print(preview.text)
        print("Type send to approve only this request. Press Return to cancel.")
        guard isatty(STDIN_FILENO) == 1, isatty(STDOUT_FILENO) == 1 else {
            print("Review the request in a terminal without redirecting input or output.")
            throw Declined()
        }
        guard readLine() == "send" else { throw Declined() }
        return preview.id
    }

    static func show(_ text: String) {
        let unsafe = CharacterSet.controlCharacters.subtracting(CharacterSet(charactersIn: "\n"))
        print(text.components(separatedBy: unsafe).joined(separator: "�"))
    }

    static func clip(_ client: AgentClient, using provider: AgentProvider) async throws {
        let sample = SampleClip()
        let tool = try AgentTool(name: "duration", description: "Read the clip duration in seconds.")
        let answer = try await client.run(
            "How long is this clip?",
            instructions: "Call duration once. When you have a tool result, answer in seconds with no more calls.",
            tools: [tool], using: provider,
            localToolFormat: provider == .local ? .structuredText : .automatic, maxTurns: 2,
            review: { try approve($0) }
        ) { calls in
            guard calls.count == 1, calls.first?.name == "duration" else { throw AgentError.invalidResponse }
            print("The app read the sample clip’s duration.")
            return [await sample.duration()]
        }
        guard await sample.wasRead else { throw AgentError.invalidResponse }
        show(answer.text)
    }

    /// Use a private fixture for both demos. A host app uses a folder selected by the person.
    static func review(_ client: AgentClient) async throws {
        let manager = FileManager.default
        let folder = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try manager.createDirectory(at: folder, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
        defer { try? manager.removeItem(at: folder) }
        try manager.createDirectory(at: folder.appendingPathComponent("Sources"), withIntermediateDirectories: false)
        let file = folder.appendingPathComponent("Sources/Harbor.swift")
        let before = "func seconds(_ minutes: Int) -> Int {\n    return minutes * 16\n}\n"
        let expected = before.replacingOccurrences(of: "* 16", with: "* 60")
        try Data(before.utf8).write(to: file, options: .withoutOverwriting)
        let workspace = try LocalCodingWorkspace(root: folder) { proposal in
            guard proposal.path == "Sources/Harbor.swift", proposal.before.utf8.elementsEqual(before.utf8),
                  proposal.after.utf8.elementsEqual(expected.utf8) else { throw LocalCodingError.invalidEdit }
            return ["Only the multiplier changes from 16 to 60."]
        }

        let reply = try await workspace.run(
            "Read Sources/Harbor.swift. The seconds function multiplies minutes by the wrong number. "
                + "Propose fixing the multiplier to 60. Change nothing else.",
            client: client, mode: .propose, onActivity: { show($0) }
        )
        guard let proposal = reply.proposal else { throw LocalCodingError.noProposal }
        guard try Data(contentsOf: file) == Data(before.utf8) else { throw LocalCodingError.staleFile }
        print(proposal.diff)
        for note in proposal.validation { print(note) }
        print("Type apply to change this temporary file and then undo. Press Return to decline.")
        guard readLine() == "apply" else {
            await workspace.discard(proposal.id)
            print("Declined. The sample stayed unchanged.")
            return
        }
        try await workspace.apply(proposal.id)
        guard try Data(contentsOf: file) == Data(expected.utf8) else { throw LocalCodingError.staleFile }
        print("Applied the change to \(proposal.path).")
        try await workspace.undo()
        guard try Data(contentsOf: file) == Data(before.utf8) else { throw LocalCodingError.staleFile }
        print("Undo restored the original bytes.")
    }
}

/// A duration needs an actual tool result. Reject a guessed answer.
private actor SampleClip {
    private(set) var wasRead = false
    func duration() -> String {
        wasRead = true
        return "9"
    }
}

/// In-process fixtures for developers without an installation, model, or sign-in.
private actor ScriptedModel: LocalAgentBackend {
    private var ready: Bool

    init(ready: Bool = true) { self.ready = ready }

    func status() -> LocalAgentStatus {
        .init(modelID: "sample", displayName: "Sample", bytes: 0, state: ready ? .ready : .available)
    }

    func prepare(progress: @escaping @Sendable (Double) -> Void) {
        progress(0)
        ready = true
        progress(1)
    }

    func generate(_ prompt: LocalAgentPrompt, onText: @escaping @Sendable (String) -> Void) throws -> String {
        try prompt.validate()
        guard ready else { throw AgentError.setupRequired }
        if prompt.user == "Say ready." { return "Ready" }
        if prompt.user.contains("Sources/Harbor.swift") { return #"{"old":"* 16","new":"* 60"}"# }
        guard let input = try JSONSerialization.jsonObject(with: Data(prompt.user.utf8)) as? [String: Any],
              let messages = input["messages"] as? [[String: Any]] else { throw AgentError.invalidRequest }
        if messages.last?["role"] as? String == "tool", messages.last?["content"] as? String == "9" {
            return #"{"text":"The clip lasts 9 seconds.","tool_calls":[]}"#
        }
        return #"{"text":"","tool_calls":[{"name":"duration","arguments":{}}]}"#
    }
}
