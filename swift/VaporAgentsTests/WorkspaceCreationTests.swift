// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Darwin
import Foundation
import Testing
@testable import VaporAgents

private let fileName = "src/Duration.swift"
private let body = "let minutes = 2\n"
private let response = #"{"content":"let minutes = 2\n"}"#
private let instruction = "Declare a constant called minutes with value 2."

private extension Project {
    var target: URL { root.appendingPathComponent(fileName) }

    func proposeFile(_ coder: Coder = Coder([response])) async throws -> LocalCodingProposal {
        try await workspace.proposeNewFile(at: fileName, instruction: instruction, client: AgentClient(local: coder))
    }

    func saveFile() async throws -> LocalCodingAction {
        let change = try await proposeFile()
        try await workspace.apply(change.id)
        return try #require(await workspace.undoEntries.last)
    }

    func noTemporaryFiles() throws -> Bool {
        try FileManager.default.contentsOfDirectory(atPath: target.deletingLastPathComponent().path)
            .allSatisfy { !$0.hasPrefix(".vapor-edit-") }
    }
}

@Test func creationRequiresItsOwnProposalAndSeparateApprovalToRemove() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let workspace = project.workspace
    let coder = Coder([response, response])
    let refused = try await project.proposeFile(coder)
    #expect(refused.kind == .created)
    #expect(refused.before.isEmpty)
    #expect(refused.after == body)
    #expect(refused.path == fileName)
    #expect(refused.diff.hasPrefix("+ 1  let minutes = 2"))
    #expect(!refused.diff.contains("- 1"))
    #expect(!FileManager.default.fileExists(atPath: project.target.path))
    await workspace.discard(refused.id)
    await #expect(throws: LocalCodingError.noProposal) { try await workspace.apply(refused.id) }
    #expect(!FileManager.default.fileExists(atPath: project.target.path))
    let accepted = try await project.proposeFile(coder)
    let prompt = try #require(await coder.requests.last)
    #expect(prompt.nativeSystem == nil)
    #expect(prompt.user == instruction)
    #expect(!prompt.system.contains("Duration"))
    #expect(!prompt.system.contains(project.root.path))
    #expect(!prompt.user.contains("Clock.swift"))
    #expect(prompt.maxTokens == 1024)
    try await workspace.apply(accepted.id)
    let receipt = try #require(await workspace.lastAction)
    #expect(receipt.kind == .created)
    #expect(receipt.path == fileName)
    #expect(await workspace.undoEntries == [receipt])
    #expect(try Data(contentsOf: project.target) == Data(body.utf8))
    var info = stat()
    #expect(lstat(project.target.path, &info) == 0)
    #expect(info.st_mode & 0o777 == 0o600)
    await #expect(throws: LocalCodingError.confirmRemoval) { try await workspace.undo() }
    await #expect(throws: LocalCodingError.noUndo) { try await workspace.undoCreatedFile(accepted.id) }
    #expect(try Data(contentsOf: project.target) == Data(body.utf8))
    try await workspace.undoCreatedFile(receipt.id)
    #expect(!FileManager.default.fileExists(atPath: project.target.path))
    #expect(await workspace.lastAction == nil)
    #expect(await workspace.undoEntries.isEmpty)
    #expect(try project.noTemporaryFiles())
}

@Test func creationRefusesExistingPathsAndUnsafeNamesBeforeInference() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let folder = project.root.appendingPathComponent("src")
    let outside = project.directory.appendingPathComponent("outside.swift")
    let link = folder.appendingPathComponent("Link.swift")
    try FileManager.default.createSymbolicLink(at: link, withDestinationURL: outside)
    try FileManager.default.createSymbolicLink(at: project.root.appendingPathComponent("escape"), withDestinationURL: project.directory)
    let coder = Coder([response])
    let client = AgentClient(local: coder)
    for path in [
        "", "../outside.swift", outside.path, "escape/outside.swift", "missing/New.swift", "src//Here.swift",
        "./Clock.swift", ".git/File.swift", "src/../Here.swift", "src/.secret.swift", "credentials.json",
        "unknown.bin", "trailing/", "src/Clock.swift\0X.swift", String(repeating: "a", count: 256) + ".swift",
    ] {
        await #expect(throws: LocalCodingError.pathNotAllowed) {
            try await project.workspace.proposeNewFile(at: path, instruction: instruction, client: client)
        }
    }
    for path in ["src/Clock.swift", "src/Link.swift"] {
        await #expect(throws: LocalCodingError.fileExists) {
            try await project.workspace.proposeNewFile(at: path, instruction: instruction, client: client)
        }
    }
    #expect(await coder.requests.isEmpty)
    #expect(!FileManager.default.fileExists(atPath: outside.path))
    #expect(try FileManager.default.destinationOfSymbolicLink(atPath: link.path) == outside.path)
}

@Test func creationNeverReplacesAnInterveningEntry() async throws {
    for interruption in ["generation", "approval", "directory", "link", "parent", "parent link"] {
        let project = try Project()
        defer { project.cleanup() }
        let external = Data("Another writer".utf8)
        if interruption == "generation" {
            let coder = Coder([response]) { try external.write(to: project.target) }
            await #expect(throws: LocalCodingError.staleFile) { try await project.proposeFile(coder) }
            #expect(try Data(contentsOf: project.target) == external)
            continue
        }
        let proposal = try await project.proposeFile()
        let manager = FileManager.default
        let parent = project.target.deletingLastPathComponent()
        let moved = project.root.appendingPathComponent("Moved")
        switch interruption {
        case "directory": try manager.createDirectory(at: project.target, withIntermediateDirectories: false)
        case "link": try manager.createSymbolicLink(at: project.target, withDestinationURL: project.source)
        case "parent", "parent link":
            try manager.moveItem(at: parent, to: moved)
            if interruption == "parent" { try manager.createDirectory(at: parent, withIntermediateDirectories: false) }
            else { try manager.createSymbolicLink(at: parent, withDestinationURL: moved) }
        default: try external.write(to: project.target)
        }
        await #expect(throws: LocalCodingError.staleFile) { try await project.workspace.apply(proposal.id) }
        await #expect(throws: LocalCodingError.noProposal) { try await project.workspace.apply(proposal.id) }
        #expect(await !project.workspace.canUndo)
        #expect(try project.noTemporaryFiles())
        switch interruption {
        case "directory": #expect(try manager.contentsOfDirectory(atPath: project.target.path).isEmpty)
        case "link": #expect(try manager.destinationOfSymbolicLink(atPath: project.target.path) == project.source.path)
        case "parent", "parent link":
            #expect(!manager.fileExists(atPath: project.target.path))
            #expect(!manager.fileExists(atPath: moved.appendingPathComponent("Duration.swift").path))
        default: #expect(try Data(contentsOf: project.target) == external)
        }
    }
}

@Test func creationDoesNotPublishIntoAReplacementFolderDuringInstallation() throws {
    let project = try Project()
    defer { project.cleanup() }
    let files = try WorkspaceFiles(root: project.root)
    let target = try files.destination(fileName)
    let original = project.target.deletingLastPathComponent()
    let moved = project.root.appendingPathComponent("Moved")
    let manager = FileManager.default
    #expect(throws: LocalCodingError.staleFile) {
        try files.create(target, data: Data(body.utf8)) {
            try manager.moveItem(at: original, to: moved)
            try manager.createDirectory(at: original, withIntermediateDirectories: false)
        }
    }
    #expect(try manager.contentsOfDirectory(atPath: original.path).isEmpty)
    #expect(try manager.contentsOfDirectory(atPath: moved.path) == ["Clock.swift"])
}

@Test func creationRemovalRefusesChangesLinksAndReplacementInodes() async throws {
    for change in ["different", "same", "link", "hardlink"] {
        let project = try Project()
        defer { project.cleanup() }
        let record = try await project.saveFile()
        switch change {
        case "different": try Data("Replacement".utf8).write(to: project.target)
        case "same": try Data(body.utf8).write(to: project.target, options: .atomic)
        case "link":
            try FileManager.default.removeItem(at: project.target)
            try FileManager.default.createSymbolicLink(at: project.target, withDestinationURL: project.source)
        default:
            try FileManager.default.linkItem(at: project.target, to: project.directory.appendingPathComponent("hard.swift"))
        }
        let data = try Data(contentsOf: project.target)
        await #expect(throws: LocalCodingError.staleFile) { try await project.workspace.undoCreatedFile(record.id) }
        #expect(try Data(contentsOf: project.target) == data)
        #expect(await project.workspace.undoEntries == [record])
        #expect(try project.noTemporaryFiles())
    }
}

@Test func creationCanBeEditedAndUndoneInOrder() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let created = try await project.saveFile()
    let workspace = project.workspace
    let client = AgentClient(local: Coder([#"{"old":"2","new":"3"}"#]))
    let edit = try await workspace.run("Set the value to three", client: client, following: created)
    let proposal = try #require(edit.proposal)
    #expect(proposal.kind == .edited)
    try await workspace.apply(proposal.id)
    await #expect(throws: LocalCodingError.noUndo) { try await workspace.undoCreatedFile(created.id) }
    #expect(try String(contentsOf: project.target, encoding: .utf8).contains("minutes = 3"))
    try await workspace.undo()
    #expect(try String(contentsOf: project.target, encoding: .utf8) == body)
    #expect(await workspace.undoEntries == [created])
    try await workspace.undoCreatedFile(created.id)
    let next = try await project.saveFile()
    await #expect(throws: LocalCodingError.noUndo) { try await workspace.undoCreatedFile(created.id) }
    #expect(await workspace.undoEntries == [next])
    #expect(try project.noTemporaryFiles())
}

@Test func creationRejectsUnexpectedFieldsAndRunsHostValidation() async throws {
    let project = try Project()
    defer { project.cleanup() }
    for raw in [
        "No JSON", #"{"content":"hello","path":"elsewhere"}"#, #"{"content":"ok","content":"extra"}"#,
        #"{"content":"   "}"#, #"{"content":"<<<<<<< ours"}"#, #"{"content":"call:read_file{}"}"#,
        #"{"content":["bad"]}"#, #"{"content":"no JSON"}"#,
    ] {
        let model = Coder([raw])
        await #expect(throws: LocalCodingError.invalidCreation) {
            try await project.workspace.proposeNewFile(at: "sample.json", instruction: instruction, client: AgentClient(local: model))
        }
    }
    let tool = Coder([response])
    let workspace = try LocalCodingWorkspace(root: project.root) { candidate in
        #expect(candidate.kind == .created)
        throw LocalCodingError.invalidCreation
    }
    await #expect(throws: LocalCodingError.invalidCreation) {
        try await workspace.proposeNewFile(at: fileName, instruction: instruction, client: AgentClient(local: tool))
    }
    #expect(!FileManager.default.fileExists(atPath: project.target.path))
    #expect(await !workspace.canUndo)
}

@Test func creationRespectsTheSizeAndTextLimitsAndLeavesNoCanceledProposal() async throws {
    let project = try Project()
    defer { project.cleanup() }
    for prompt in ["\n\t", String(repeating: "é", count: 2049)] {
        let model = Coder([response])
        await #expect(throws: LocalCodingError.budgetExceeded) {
            try await project.workspace.proposeNewFile(at: fileName, instruction: prompt, client: AgentClient(local: model))
        }
        #expect(await model.requests.isEmpty)
    }
    for (text, error) in [(String(repeating: "x", count: 16_385), LocalCodingError.fileTooLarge), ("a\u{202E}b", .notText)] {
        let raw = try AgentJSON.encode(["content": text])
        await #expect(throws: error) { try await project.proposeFile(Coder([raw])) }
    }
    let canceled = Coder([response]) { throw CancellationError() }
    await #expect(throws: CancellationError.self) {
        try await project.proposeFile(canceled)
    }
    #expect(await canceled.requests.count == 1)
    #expect(!FileManager.default.fileExists(atPath: project.target.path))
    #expect(await !project.workspace.canUndo)
    let proposal = try await project.proposeFile()
    await #expect(throws: CancellationError.self) {
        try await withThrowingTaskGroup(of: Void.self) { group in
            group.cancelAll()
            group.addTask { try await project.workspace.apply(proposal.id) }
            try await group.waitForAll()
        }
    }
    #expect(!FileManager.default.fileExists(atPath: project.target.path))
    #expect(try project.noTemporaryFiles())
}

@Test func creationWithTwoApprovedWritersHasOneWinner() async throws {
    let project = try Project()
    defer { project.cleanup() }
    let first = try await project.proposeFile()
    let secondWorkspace = try LocalCodingWorkspace(root: project.root)
    let other = "let minutes = 3\n"
    let second = try await secondWorkspace.proposeNewFile(
        at: fileName, instruction: "Use three minutes.",
        client: AgentClient(local: Coder([try AgentJSON.encode(["content": other])]))
    )
    let saved = try await withThrowingTaskGroup(of: String?.self) { group in
        for (workspace, proposal) in [(project.workspace, first), (secondWorkspace, second)] {
            group.addTask {
                do {
                    try await workspace.apply(proposal.id)
                    return proposal.after
                } catch LocalCodingError.staleFile { return nil }
            }
        }
        var successes: [String] = []
        for try await result in group { if let result { successes.append(result) } }
        return successes
    }
    #expect(saved == [try String(contentsOf: project.target, encoding: .utf8)])
    #expect(try project.noTemporaryFiles())
}
