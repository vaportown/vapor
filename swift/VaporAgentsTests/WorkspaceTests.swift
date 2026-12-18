// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Darwin
import Foundation
import Testing
@testable import VaporAgents

actor Coder: LocalAgentBackend {
    var responses: [String]
    var requests: [LocalAgentPrompt] = []
    private let beforeReply: @Sendable () throws -> Void

    init(_ responses: [String], beforeReply: @escaping @Sendable () throws -> Void = {}) {
        self.responses = responses
        self.beforeReply = beforeReply
    }

    func status() -> LocalAgentStatus {
        LocalAgentStatus(modelID: "fixture", displayName: "Fixture", bytes: 0, state: .ready)
    }

    func prepare(progress: @escaping @Sendable (Double) -> Void) throws {
        throw AgentError.setupRequired
    }

    func generate(_ prompt: LocalAgentPrompt, onText: @escaping @Sendable (String) -> Void) throws -> String {
        try prompt.validate()
        guard !responses.isEmpty else { throw AgentError.invalidResponse }
        requests.append(prompt)
        let response = responses.removeFirst()
        try beforeReply()
        onText(response)
        return response
    }
}

private let listing = #"{"text":"","tool_calls":[{"name":"list_files","arguments":{}}]}"#
private let search = #"{"text":"","tool_calls":[{"name":"find_text","arguments":{"query":"seconds"}}]}"#
private let reading = #"{"text":"","tool_calls":[{"name":"read_file","arguments":{"path":"src/Clock.swift"}}]}"#
private let edit = #"{"text":"Change the delay.","tool_calls":[{"name":"propose_edit","arguments":{"path":"src/Clock.swift","old":"seconds = 3","new":"seconds = 1"}}]}"#
private let answer = #"{"text":"Three seconds.","tool_calls":[]}"#
private let initial = "// Delay\nlet seconds = 3\nprint(seconds)\n"
private let edited = "// Delay\nlet seconds = 1\nprint(seconds)\n"

struct Project {
    let directory: URL
    let root: URL
    let source: URL
    let workspace: LocalCodingWorkspace

    init() throws {
        directory = URL(fileURLWithPath: "/private/tmp/coding-" + UUID().uuidString, isDirectory: true)
        root = directory.appendingPathComponent("project")
        source = root.appendingPathComponent("src/Clock.swift")
        try FileManager.default.createDirectory(at: source.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data(initial.utf8).write(to: source)
        workspace = try LocalCodingWorkspace(root: root)
    }

    func propose() async throws -> LocalCodingProposal {
        let reply = try await workspace.run("Shorten the delay", client: AgentClient(local: Coder([reading, edit])))
        return try #require(reply.proposal)
    }

    func cleanup() { try? FileManager.default.removeItem(at: directory) }

    func text() throws -> String { try String(contentsOf: source, encoding: .utf8) }
}

@Test func reviewBeforeApplyAndUndo() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let workspace = project.workspace
    let model = Coder([listing, search, reading, edit])
    let reply = try await workspace.run("Shorten the delay", client: AgentClient(local: model))
    let proposal = try #require(reply.proposal)
    #expect(reply.answer == "Change the delay.")
    #expect(proposal.path == "src/Clock.swift")
    #expect(proposal.before == initial)
    #expect(proposal.after == edited)
    #expect(proposal.firstChangedLine == 2)
    #expect(proposal.originalLines == 2...2)
    #expect(proposal.proposedLines == 2...2)
    #expect(proposal.diff.contains("- 2  let seconds = 3\n+ 2  let seconds = 1"))
    #expect(try project.text() == initial)
    #expect(await !workspace.canUndo)
    let prompts = await model.requests
    #expect(prompts.count == 4)
    #expect(prompts.last?.user.contains("src/Clock.swift:2:") == true)
    #expect(prompts.allSatisfy { !$0.user.contains(project.directory.path) && $0.maxTokens <= 1024 })
    await #expect(throws: LocalCodingError.noProposal) { try await workspace.apply("different") }
    try await workspace.apply(proposal.id)
    #expect(try project.text() == edited)
    #expect(await workspace.canUndo)
    await #expect(throws: LocalCodingError.noProposal) { try await workspace.apply(proposal.id) }
    await workspace.discard()
    try await workspace.undo()
    #expect(try project.text() == initial)
    await #expect(throws: LocalCodingError.noUndo) { try await workspace.undo() }
    let names = try FileManager.default.contentsOfDirectory(atPath: project.source.deletingLastPathComponent().path)
    #expect(names == ["Clock.swift"])
}

@Test func externalEditsWinOverReviewAndUndo() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let workspace = project.workspace
    let first = try await project.propose()
    try Data(initial.utf8).write(to: project.source, options: .atomic)
    await #expect(throws: LocalCodingError.staleFile) { try await workspace.apply(first.id) }
    let second = try await project.propose()
    try Data("New content".utf8).write(to: project.source)
    await #expect(throws: LocalCodingError.staleFile) { try await workspace.apply(second.id) }
    #expect(try project.text() == "New content")
    try Data(initial.utf8).write(to: project.source)
    let third = try await project.propose()
    try await workspace.apply(third.id)
    try Data("Newer content".utf8).write(to: project.source)
    await #expect(throws: LocalCodingError.staleFile) { try await workspace.undo() }
    #expect(try project.text() == "Newer content")
}

@Test func noEditsWithoutReadingAndReviewingThisTurn() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let workspace = project.workspace
    let first = try await project.propose()
    await workspace.discard()
    await #expect(throws: LocalCodingError.noProposal) { try await workspace.apply(first.id) }
    await #expect(throws: LocalCodingError.invalidEdit) {
        try await workspace.run("Edit that", client: AgentClient(local: Coder([edit])))
    }
    await #expect(throws: AgentError.invalidResponse) {
        try await workspace.run("No edits", client: AgentClient(local: Coder([reading, edit])), mode: .readOnly)
    }
    let second = try await project.propose()
    let model = Coder(["No tools"])
    let reply = try await workspace.run(
        "Suggest another approach", client: AgentClient(local: model),
        history: (0...5).map { LocalCodingExchange(question: "Question \($0)", answer: "Answer \($0)") },
        mode: .chatOnly
    )
    #expect(reply.proposal == nil)
    let prompt = try #require(await model.requests.first)
    #expect(!prompt.user.contains("Question 1"))
    #expect(prompt.user.contains("Question 2"))
    #expect(!prompt.user.contains("read_file"))
    #expect(!prompt.user.contains("let seconds"))
    await #expect(throws: LocalCodingError.noProposal) { try await workspace.apply(second.id) }
    #expect(try project.text() == initial)
}

@Test func workspaceRefusesLinksTraversalSecretsAndSpecialFiles() throws {
    let project = try Project()
    defer { project.cleanup() }
    let files = try WorkspaceFiles(root: project.root)
    let manager = FileManager.default
    let outside = project.directory.appendingPathComponent("outside.txt")
    try Data("Private fixture".utf8).write(to: outside)
    try manager.createSymbolicLink(at: project.root.appendingPathComponent("escape"), withDestinationURL: project.directory)
    try manager.createSymbolicLink(at: project.root.appendingPathComponent("link.txt"), withDestinationURL: outside)
    try manager.linkItem(at: outside, to: project.root.appendingPathComponent("hard.txt"))
    for name in ["secrets.json", "credentials.txt", ".env", "app.png"] {
        try Data("Skip".utf8).write(to: project.root.appendingPathComponent(name))
    }
    #expect(mkfifo(project.root.appendingPathComponent("pipe.txt").path, 0o600) == 0)
    for path in [
        "../outside.txt", outside.path, "src/../../outside.txt", "escape/outside.txt", "link.txt",
        "hard.txt", "secrets.json", "credentials.txt", ".env", "app.png", "pipe.txt", "src/Clock.swift\0x.swift",
    ] {
        #expect(throws: LocalCodingError.pathNotAllowed) { try files.read(path) }
    }
    #expect(throws: LocalCodingError.folderUnavailable) {
        try WorkspaceFiles(root: project.root.appendingPathComponent("escape"))
    }
    #expect(try files.list(".") == ["src/"])
    #expect(WorkspaceFiles.displayFolder(".") == "the project")
    #expect(WorkspaceFiles.displayFolder("src") == "src")
    #expect(try !files.find("Private fixture", in: ".").contains("outside"))
    #expect(try files.find("seconds", in: ".").contains("src/Clock.swift:2"))
}

@Test func changedFolderAndSpecialTextAreRejected() throws {
    let project = try Project()
    defer { project.cleanup() }
    let files = try WorkspaceFiles(root: project.root)
    let path = "src/Clock.swift"
    let file = try files.read(path)
    for target in ["", "seconds", "SECONDS"] {
        #expect(throws: LocalCodingError.invalidEdit) { try files.propose(file, old: target, new: "other") }
    }
    #expect(throws: LocalCodingError.notText) { try files.propose(file, old: "3", new: "\u{202E}4") }
    try Data(repeating: 32, count: 16_385).write(to: project.source)
    #expect(throws: LocalCodingError.fileTooLarge) { try files.read(path) }
    try Data([0xff]).write(to: project.source)
    #expect(throws: LocalCodingError.notText) { try files.read(path) }
    try FileManager.default.moveItem(at: project.root, to: project.directory.appendingPathComponent("moved"))
    try FileManager.default.createDirectory(at: project.root, withIntermediateDirectories: true)
    #expect(throws: LocalCodingError.folderUnavailable) { try files.read(path) }
}

@Test func toolBudgetsAndReadOnlyAnswers() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let workspace = project.workspace
    let reply = try await workspace.run(
        "How long?", client: AgentClient(local: Coder([reading, answer])), mode: .readOnly
    )
    #expect(reply.answer == "Three seconds.")
    #expect(reply.proposal == nil)
    let model = Coder(Array(repeating: listing, count: 6))
    await #expect(throws: AgentError.roundLimit) {
        try await workspace.run("Keep going", client: AgentClient(local: model))
    }
    #expect(await model.requests.count == 5)
    await #expect(throws: LocalCodingError.budgetExceeded) {
        try await workspace.run(String(repeating: "x", count: 4097), client: AgentClient(local: model))
    }
}

@Test func namedSourcesAndSymbolsTakeOneTurnWithoutTools() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let model = Coder(["3", #"{"old":"seconds = 3","new":"seconds = 2"}"#])
    let client = AgentClient(local: model)
    let workspace = try LocalCodingWorkspace(root: project.root) { proposal in
        guard proposal.after.contains("seconds = 2") else { throw LocalCodingError.invalidEdit }
        return ["Delay checked"]
    }
    let read = try await workspace.run(
        "Find the symbol seconds in the src folder. What value is it?", client: client, mode: .readOnly
    )
    #expect(read.answer == "3")
    let reply = try await workspace.run("In src/Clock.swift. Reduce the delay.", client: client)
    let proposal = try #require(reply.proposal)
    #expect(proposal.validation.last == "Delay checked")
    let requests = await model.requests
    #expect(requests.count == 2)
    for request in requests {
        #expect(request.nativeSystem == nil)
        #expect(!request.user.contains("tool_calls"))
        #expect(request.user.contains(initial))
    }
    #expect(try project.text() == initial)
    try await workspace.apply(proposal.id)
    #expect(try project.text().contains("seconds = 2"))
    try await workspace.undo()
    #expect(try project.text() == initial)
}

@Test func localCodingRefusesLeakedCallsMalformedEditsAndChangedPaths() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let workspace = project.workspace
    let leaked = #"{"text":"call:read_file{path:\"src/Clock.swift\"}","tool_calls":[]}"#
    await #expect(throws: AgentError.invalidResponse) {
        try await workspace.run("Investigate", client: AgentClient(local: Coder([leaked])))
    }
    for response in [
        "call:read_file{}", #"{"path":"other.swift","old":"3","new":"4"}"#,
        #"{"old":"3","new":"1","new":"2"}"#, #"{"old":"3","new":4}"#, #"{"old":"missing","new":"1"}"#,
    ] {
        await #expect(throws: (any Error).self) {
            try await workspace.run("Change src/Clock.swift", client: AgentClient(local: Coder([response])))
        }
    }
    #expect(try project.text() == initial)
}

@Test func independentFileReviewsAndStackedUndo() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let config = project.root.appendingPathComponent("demo.json")
    try Data("[3]".utf8).write(to: config)
    let group = #"{"edits":[{"path":"src/Clock.swift","old":"3","new":"2"},{"path":"demo.json","old":"3","new":"2"}]}"#
    let model = Coder([group, #"{"old":"2","new":"1"}"#])
    let workspace = project.workspace
    let client = AgentClient(local: model)
    let reply = try await workspace.run("Update src/Clock.swift and demo.json", client: client, maxFiles: 2)
    let reviews = reply.proposals
    try #require(reviews.count == 2)
    #expect(reviews[1].validation.contains("Parsed JSON"))
    #expect(try project.text() == initial)
    try await workspace.apply(reviews[0].id)
    #expect(try String(contentsOf: config, encoding: .utf8) == "[3]")
    try await workspace.apply(reviews[1].id)
    #expect(try String(contentsOf: config, encoding: .utf8) == "[2]")
    let next = try await workspace.run("Change src/Clock.swift again", client: client)
    try await workspace.apply(try #require(next.proposal?.id))
    #expect(await workspace.undoPaths == ["src/Clock.swift", "demo.json", "src/Clock.swift"])
    for _ in 0..<3 { try await workspace.undo() }
    #expect(try String(contentsOf: config, encoding: .utf8) == "[3]")
    #expect(try project.text() == initial)
    #expect(await workspace.undoPaths.isEmpty)
}

@Test func groupedEditsRejectDuplicateTargetsConflictMarkersAndBrokenJSON() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let config = project.root.appendingPathComponent("demo.json")
    try Data("[3]".utf8).write(to: config)
    let question = "Change src/Clock.swift and demo.json"
    let workspace = project.workspace
    for group in [
        #"{"edits":[{"path":"demo.json","old":"3","new":"["}]}"#,
        #"{"edits":[{"path":"demo.json","old":"[3]","new":""}]}"#,
        #"{"edits":[{"path":"src/Clock.swift","old":"3","new":"\n<<<<<<< HEAD"}]}"#,
        #"{"edits":[{"path":"demo.json","old":"3","new":"1"},{"path":"demo.json","old":"3","new":"2"}]}"#,
    ] {
        await #expect(throws: LocalCodingError.invalidEdit) {
            try await workspace.run(question, client: AgentClient(local: Coder([group])), maxFiles: 2)
        }
    }
    #expect(try String(contentsOf: config, encoding: .utf8) == "[3]")
    #expect(try project.text() == initial)
}

@Test func aStaleFileCannotConsumeUnrelatedApprovalsOrUndo() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let config = project.root.appendingPathComponent("demo.json")
    try Data("[3]".utf8).write(to: config)
    let group = #"{"edits":[{"path":"src/Clock.swift","old":"3","new":"2"},{"path":"demo.json","old":"3","new":"2"}]}"#
    let workspace = project.workspace
    let reply = try await workspace.run(
        "Change src/Clock.swift and demo.json", client: AgentClient(local: Coder([group])), maxFiles: 2
    )
    let reviews = reply.proposals
    try #require(reviews.count == 2)
    try Data("Changed".utf8).write(to: project.source)
    await #expect(throws: LocalCodingError.staleFile) { try await workspace.apply(reviews[0].id) }
    await #expect(throws: LocalCodingError.noProposal) { try await workspace.apply(reviews[0].id) }
    #expect(await workspace.undoPaths.isEmpty)
    try await workspace.apply(reviews[1].id)
    #expect(await workspace.undoPaths == ["demo.json"])
    try Data("[4]".utf8).write(to: config)
    await #expect(throws: LocalCodingError.staleFile) { try await workspace.undo() }
    #expect(await workspace.canUndo)
    await workspace.discardUndo()
    #expect(await !workspace.canUndo)
    #expect(try project.text() == "Changed")
    #expect(try String(contentsOf: config, encoding: .utf8) == "[4]")
}

@Test func replacingAParentWithALinkBetweenReviewAndApplyCannotEscape() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let proposal = try await project.propose()
    let parent = project.source.deletingLastPathComponent()
    let moved = project.directory.appendingPathComponent("moved")
    try FileManager.default.moveItem(at: parent, to: moved)
    try FileManager.default.createSymbolicLink(at: parent, withDestinationURL: moved)
    await #expect(throws: LocalCodingError.pathNotAllowed) { try await project.workspace.apply(proposal.id) }
    #expect(try project.text() == initial)
    #expect(await !project.workspace.canUndo)
}

@Test func preservingPermissionsAndRefusingReadOnlyFiles() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let workspace = project.workspace
    #expect(chmod(project.source.path, 0o400) == 0)
    let blocked = try await project.propose()
    await #expect(throws: LocalCodingError.writeFailed) { try await workspace.apply(blocked.id) }
    #expect(try project.text() == initial)
    #expect(chmod(project.source.path, 0o750) == 0)
    let allowed = try await project.propose()
    try await workspace.apply(allowed.id)
    var info = stat()
    #expect(stat(project.source.path, &info) == 0)
    #expect(info.st_mode & 0o777 == 0o750)
    try await workspace.undo()
    #expect(stat(project.source.path, &info) == 0)
    #expect(info.st_mode & 0o777 == 0o750)
}

@Test func oneLocalFormatRetryNeverExecutesOrEchoesBrokenInput() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let malformed = #"{"edit":{"old":"seconds = 3","new":"seconds = 8")}}"#
    let model = Coder([malformed, #"{"2":"let seconds = 1"}"#])
    let workspace = project.workspace
    let reply = try await workspace.run("Change src/Clock.swift", client: AgentClient(local: model))
    let requests = await model.requests
    #expect(requests.count == 2)
    #expect(requests.last?.user.contains("seconds = 8") == false)
    #expect(requests.last?.user.contains("2|let seconds = 3") == true)
    #expect(reply.proposal?.after == edited)
    #expect(try project.text() == initial)
    let again = Coder([malformed, #"{"1":"replace","2":"twice"}"#, #"{"2":"let seconds = 1"}"#])
    await #expect(throws: AgentError.invalidResponse) {
        try await workspace.run("Change src/Clock.swift", client: AgentClient(local: again))
    }
    #expect(await again.requests.count == 2)
    #expect(try project.text() == initial)
    let stale = Coder([#"{"old":"wrong source","new":"changed"}"#, #"{"2":"let seconds = 1"}"#])
    await #expect(throws: LocalCodingError.invalidEdit) {
        try await workspace.run("Change src/Clock.swift", client: AgentClient(local: stale))
    }
    #expect(await stale.requests.count == 1)
    #expect(try project.text() == initial)
}

@Test func aQuestionInEditModeCanStayAQuestionOnBothAttempts() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let response = #"{"answer":"The delay is three seconds."}"#
    for replies in [[response], ["invalid", response]] {
        let coder = Coder(replies)
        let reply = try await project.workspace.run(
            "What does src/Clock.swift do?", client: AgentClient(local: coder), mode: .propose
        )
        #expect(reply.answer == "The delay is three seconds.")
        #expect(reply.proposals.isEmpty)
        let prompts = await coder.requests
        #expect(prompts.count == replies.count)
        for prompt in prompts {
            #expect(prompt.system.contains(#"{"answer":"#))
            #expect(prompt.system.contains("tests"))
        }
    }
    #expect(try project.text() == initial)
    #expect(await !project.workspace.canUndo)
}

@Test func aVisibleActionGroundsOneFollowUpInTheSavedOrRestoredFile() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let workspace = project.workspace
    let proposal = try await project.propose()
    #expect(await workspace.lastAction == nil)
    try await workspace.apply(proposal.id)
    let saved = try #require(await workspace.lastAction)
    #expect(!saved.isUndo)
    #expect(saved.path == proposal.path)
    #expect(await workspace.undoEntries == [saved])
    let model = Coder([#"{"answer":"One second."}"#, "Three seconds."])
    let history = [LocalCodingExchange(question: "Look at src/Missing.swift", answer: "The delay was 9.")]
    let client = AgentClient(local: model)
    let check = try await workspace.run(
        "Is the delay 1.5 seconds now?", client: client, history: history, following: saved, mode: .propose
    )
    #expect(check.proposals.isEmpty)
    #expect(check.answer == "One second.")
    #expect(await workspace.lastAction == nil)
    let request = try #require(await model.requests.last)
    #expect(request.user.contains(edited))
    #expect(!request.user.contains(initial))
    let oldAnswer = try #require(request.user.range(of: "The delay was 9."))
    let currentSource = try #require(request.user.range(of: edited))
    #expect(oldAnswer.upperBound < currentSource.lowerBound)
    #expect(request.user.hasSuffix("Question\nIs the delay 1.5 seconds now?"))
    #expect(request.system.contains("applied"))
    #expect(!request.user.contains(saved.id))
    #expect(!request.user.contains(project.root.path))
    #expect(request.nativeSystem == nil)
    await #expect(throws: LocalCodingError.staleFile) {
        try await workspace.run("Try again", client: client, following: saved)
    }
    try await workspace.undo()
    let restored = try #require(await workspace.lastAction)
    #expect(restored.isUndo)
    #expect(restored.path == saved.path)
    #expect(restored.id != saved.id)
    #expect(await workspace.undoEntries.isEmpty)
    let afterUndo = try await workspace.run(
        "Was it undone?", client: client, history: history, following: restored, mode: .readOnly
    )
    #expect(afterUndo.answer == "Three seconds.")
    let prompts = await model.requests
    #expect(prompts.count == 2)
    #expect(prompts.last?.system.contains("Undo") == true)
    #expect(prompts.last?.user.contains(initial) == true)
    #expect(prompts.last?.user.contains(edited) == false)
    #expect(prompts.last?.user.hasSuffix("Question\nWas it undone?") == true)
    #expect(try project.text() == initial)
}

@Test func followUpNeverImportsAnotherWorkspaceOrTrustsASwappedFile() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let workspace = project.workspace
    let other = try LocalCodingWorkspace(root: project.root)
    let proposal = try await project.propose()
    try await workspace.apply(proposal.id)
    let saved = try #require(await workspace.lastAction)
    let model = Coder(["Should not run"])
    let client = AgentClient(local: model)
    await #expect(throws: LocalCodingError.staleFile) {
        try await other.run("Did that work?", client: client, following: saved)
    }
    // A new inode with identical bytes still belongs to another writer.
    try Data(edited.utf8).write(to: project.source, options: .atomic)
    await #expect(throws: LocalCodingError.staleFile) {
        try await workspace.run("Did that work?", client: client, following: saved)
    }
    #expect(await model.requests.isEmpty)
    #expect(await workspace.lastAction == nil)
    #expect(try project.text() == edited)
}

@Test func aFollowUpRejectsAnOutsideEditDuringGeneration() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let workspace = project.workspace
    let proposal = try await project.propose()
    try await workspace.apply(proposal.id)
    let saved = try #require(await workspace.lastAction)
    let model = Coder(["One second."]) {
        try Data("Another writer".utf8).write(to: project.source, options: .atomic)
    }
    await #expect(throws: LocalCodingError.staleFile) {
        try await workspace.run(
            "Did that work?", client: AgentClient(local: model), following: saved, mode: .readOnly,
            onText: { _ in Issue.record("An answer based on outdated content reached the host") }
        )
    }
    #expect(try project.text() == "Another writer")
    #expect(await model.requests.count == 1)
}

@Test func aFollowUpChecksAgainAfterAnnouncingTheRead() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let proposal = try await project.propose()
    try await project.workspace.apply(proposal.id)
    let saved = try #require(await project.workspace.lastAction)
    let model = Coder(["Should not run"])
    await #expect(throws: LocalCodingError.staleFile) {
        try await project.workspace.run(
            "Did that work?", client: AgentClient(local: model), following: saved, mode: .readOnly,
            onActivity: { _ in
                do { try Data("A newer edit".utf8).write(to: project.source) }
                catch { Issue.record(error) }
            }
        )
    }
    #expect(await model.requests.isEmpty)
    #expect(try project.text() == "A newer edit")
}

@Test func aFollowUpDoesNotExpandAnExplicitSelectionOrAChatOnlyTurn() async throws {
    for question in ["Read Other.swift", "Find the symbol missing", "Check Absent.swift", "Just chat", "No action"] {
        let project = try Project()
        defer { project.cleanup() }
        let workspace = project.workspace
        let proposal = try await project.propose()
        try await workspace.apply(proposal.id)
        try Data("let other = 8".utf8).write(to: project.root.appendingPathComponent("Other.swift"))
        let action = try #require(await workspace.lastAction)
        let model = Coder([question == "Read Other.swift" || question == "Just chat" ? "Eight" : answer])
        _ = try await workspace.run(
            question, client: AgentClient(local: model), following: question == "No action" ? nil : action,
            mode: question == "Just chat" ? .chatOnly : .readOnly
        )
        let prompt = try #require(await model.requests.last)
        #expect(!prompt.user.contains(edited))
        #expect(!prompt.user.contains("Clock.swift"))
        #expect(!prompt.system.contains("applied"))
        #expect(await workspace.lastAction == nil)
        if question == "Read Other.swift" { #expect(prompt.user.contains("let other = 8")) }
    }
}

@Test func namedBuildFilesAndUnsupportedSuffixesNeverSubstituteThePriorFile() async throws {
    for (name, present) in [
        ("Dockerfile", true), ("README", true), ("README", false), ("LICENSE", false),
        ("Makefile", true), ("secrets.env", false), ("settings.unknown", false),
    ] {
        let project = try Project()
        defer { project.cleanup() }
        let workspace = project.workspace
        let proposal = try await project.propose()
        try await workspace.apply(proposal.id)
        let saved = try #require(await workspace.lastAction)
        if present {
            try Data("The requested file".utf8).write(to: project.root.appendingPathComponent(name))
        }
        let model = Coder([present ? "Source read." : answer])
        _ = try await workspace.run(
            "Explain \(name).", client: AgentClient(local: model), following: saved, mode: .readOnly
        )
        let request = try #require(await model.requests.last)
        #expect(!request.user.contains("Clock.swift"))
        #expect(!request.user.contains(edited))
        #expect(request.user.contains("The requested file") == present)
        #expect((request.nativeSystem == nil) == present)
    }
}
