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
        case "setup":
            guard args.count <= 2 else { throw AgentError.invalidRequest }
            if args.last == "demo" {
                try await setup(AgentClient(local: ScriptedModel(ready: false)), provider: .local, simulated: true)
            } else if args.count == 1 {
                for provider in AgentProvider.allCases { showSetup(client.installation(provider)) }
            } else {
                guard let provider = AgentProvider(rawValue: args[1]) else { throw AgentError.invalidRequest }
                try await setup(client, provider: provider, simulated: false)
            }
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
        case "review", "create":
            guard args.count == 2, args[1] == "demo" || args[1] == "local" else {
                print("File examples use only demo or local. They never send code to a provider.")
                throw AgentError.invalidRequest
            }
            let local = args.last == "demo" ? AgentClient(local: ScriptedModel()) : client
            if args.first == "create" { try await create(local) }
            else { try await review(local) }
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
            swift run agent-example setup [demo|local|claude|codex|agy]
            swift run agent-example status
            swift run agent-example verify [demo]
            swift run agent-example ask [local|claude|codex|agy]
            swift run agent-example clip [local|claude|codex|agy]
            swift run agent-example review demo|local
            swift run agent-example create demo|local
            """)
        }
    }

    static func showSetup(_ setup: AgentSetup) {
        print("\(setup.provider.displayName)  \(setup.guidance)")
        if let model = setup.local { show("\(model.displayName)  \(model.bytes) bytes") }
    }

    /// Check only the chosen destination. A shared installation delegates
    /// downloads to Vapor. The scripted backend demonstrates app-owned setup.
    static func setup(_ client: AgentClient, provider: AgentProvider, simulated: Bool) async throws {
        func confirm(_ action: String) throws {
            print("Type \(action) to continue. Press Return to cancel.")
            guard simulated || (isatty(STDIN_FILENO) == 1 && isatty(STDOUT_FILENO) == 1),
                  readLine() == action else { throw CancellationError() }
        }
        if simulated { print("Scripted model. This example downloads nothing.") }
        var observation = client.installation(provider)
        showSetup(observation)
        switch observation.action {
        case .startLocal:
            try confirm("start")
            observation = try await client.check(.startLocal)
        case .checkStatus:
            try confirm("check")
            observation = try await client.check(.status(provider))
        default: return
        }
        showSetup(observation)
        if observation.action == .setUp || observation.action == .repair {
            if let url = observation.setupURL {
                print("Open \(url) after approval. Return here and check again.")
                return
            }
            guard simulated else { return }
            try confirm("prepare")
            try await client.prepare { print("Setup \(Int($0 * 100))%") }
            observation = try await client.check(.status(.local))
            showSetup(observation)
        }
        guard observation.action == .verifyLocal else { return }
        try confirm("test")
        showSetup(try await client.check(.verifyLocal))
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

    /// The examples work only in a private fixture. An app uses a folder selected by the person.
    static func temporaryFolder() throws -> URL {
        let manager = FileManager.default
        let folder = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try manager.createDirectory(at: folder, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
        return folder
    }

    static func create(_ client: AgentClient) async throws {
        let folder = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: folder) }
        let name = "Duration.swift"
        let file = folder.appendingPathComponent(name)
        let workspace = try LocalCodingWorkspace(root: folder) { proposal in
            let allowed = ["let secondsPerMinute = 60", "let secondsPerMinute: Int = 60"]
            guard proposal.kind == .created, proposal.path == name,
                  allowed.contains(where: { proposal.after == $0 || proposal.after == $0 + "\n" })
            else { throw LocalCodingError.invalidCreation }
            return ["Only the secondsPerMinute constant."]
        }
        let proposal = try await workspace.proposeNewFile(
            at: name, instruction: "Declare one Swift constant named secondsPerMinute with the integer value 60. Nothing else.",
            client: client
        )
        print("Create \(proposal.path) in a temporary folder")
        show(proposal.after)
        for note in proposal.validation { show(note) }
        print("This example cleans up its folder on exit. Type create to save or press Return to decline.")
        guard readLine() == "create" else {
            await workspace.discard(proposal.id)
            print("Declined. No file was created.")
            return
        }
        try await workspace.apply(proposal.id)
        guard try Data(contentsOf: file) == Data(proposal.after.utf8),
              let entry = await workspace.undoEntries.last, entry.kind == .created, entry.path == name else {
            throw LocalCodingError.staleFile
        }
        print("Created \(entry.path). Type remove to confirm Undo or press Return to skip Undo.")
        guard readLine() == "remove" else {
            print("Skipped Undo.")
            return
        }
        try await workspace.undoCreatedFile(entry.id)
        guard !FileManager.default.fileExists(atPath: file.path) else { throw LocalCodingError.staleFile }
        print("Undo removed \(entry.path).")
    }

    static func review(_ client: AgentClient) async throws {
        let folder = try temporaryFolder()
        defer { try? FileManager.default.removeItem(at: folder) }
        try FileManager.default.createDirectory(at: folder.appendingPathComponent("Sources"), withIntermediateDirectories: false)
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
        print("Type apply to change this file, undo and ask the local model to check it. Press Return to decline.")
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
        guard let restored = await workspace.lastAction, restored.isUndo, restored.path == proposal.path else {
            throw LocalCodingError.staleFile
        }
        print("Checking the multiplier in \(restored.path) after Undo.")
        let check = try await workspace.run(
            "What multiplier is in the file now?", client: client, following: restored,
            mode: .readOnly, onActivity: { show($0) }
        )
        show(check.answer)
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
        if prompt.user.contains("secondsPerMinute") { return #"{"content":"let secondsPerMinute: Int = 60\n"}"# }
        if prompt.user.hasSuffix("What multiplier is in the file now?") {
            guard prompt.user.contains("return minutes * 16"), !prompt.user.contains("return minutes * 60") else {
                throw AgentError.invalidRequest
            }
            return "The multiplier is 16."
        }
        if prompt.user.contains("Sources/Harbor.swift") { return #"{"old":"* 16","new":"* 60"}"# }
        guard let input = try JSONSerialization.jsonObject(with: Data(prompt.user.utf8)) as? [String: Any],
              let messages = input["messages"] as? [[String: Any]] else { throw AgentError.invalidRequest }
        if messages.last?["role"] as? String == "tool", messages.last?["content"] as? String == "9" {
            return #"{"text":"The clip lasts 9 seconds.","tool_calls":[]}"#
        }
        return #"{"text":"","tool_calls":[{"name":"duration","arguments":{}}]}"#
    }
}
