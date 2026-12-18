// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Foundation

/// Capabilities offered on this turn. No mode can run commands or approve changes.
public enum LocalCodingMode: Sendable, Equatable {
    case chatOnly, readOnly, propose
}

/// Previous dialogue supplied by the host. File contents and tool outputs are
/// scoped to the current run and excluded from this history.
public struct LocalCodingExchange: Sendable, Equatable {
    public let question: String
    public let answer: String

    public init(question: String, answer: String) {
        self.question = question
        self.answer = answer
    }
}

public struct LocalCodingReply: Sendable, Equatable {
    public let answer: String
    public let proposals: [LocalCodingProposal]
    public var proposal: LocalCodingProposal? { proposals.first }
}

/// A completed file operation. Show the path with Apply or Undo before
/// passing the action to the same workspace for the next question.
public struct LocalCodingAction: Sendable, Equatable, Identifiable {
    public enum Kind: Sendable, Equatable { case edited, created }

    public let id: String = UUID().uuidString
    public let path: String
    public let kind: Kind
    public let isUndo: Bool
}

/// Show this review before accepting its identifier. The diff includes two
/// context lines. Both line ranges start at one and include their end points.
public struct LocalCodingProposal: Sendable, Equatable, Identifiable {
    public let id: String
    public let path: String
    public let kind: LocalCodingAction.Kind
    public let before: String
    public let after: String
    public let diff: String
    public let firstChangedLine: Int
    public let originalLines: ClosedRange<Int>
    public let proposedLines: ClosedRange<Int>
    /// In-memory checks performed on this candidate. No build or test was run.
    public internal(set) var validation: [String]

    init(path: String, before: String, after: String, validation: [String], kind: LocalCodingAction.Kind = .edited) {
        self.id = UUID().uuidString
        self.kind = kind
        self.validation = validation
        self.path = path
        self.before = before
        self.after = after
        let old = before.components(separatedBy: "\n")
        let new = after.components(separatedBy: "\n")
        let length = min(old.count, new.count)
        var start = 0, end = 0
        while start < length - 1 && old[start].utf8.elementsEqual(new[start].utf8) {
            start += 1
        }
        while end < length - start - 1 && old[old.count - 1 - end].utf8.elementsEqual(new[new.count - 1 - end].utf8) {
            end += 1
        }
        firstChangedLine = start + 1
        originalLines = (start + 1)...(old.count - end)
        proposedLines = (start + 1)...(new.count - end)
        var rows: [String] = []
        func add(_ prefix: String, _ lines: [String], _ indices: Range<Int>) {
            for index in indices {
                let line = lines[index].replacingOccurrences(of: "\r", with: "␍")
                rows.append("\(prefix) \(index + 1)  \(line)")
            }
        }
        add(" ", old, max(0, start - 2)..<start)
        if kind == .edited { add("-", old, start..<(old.count - end)) }
        add("+", new, start..<(new.count - end))
        add(" ", new, (new.count - end)..<min(new.count, new.count - end + 2))
        diff = rows.joined(separator: "\n")
    }
}

public enum LocalCodingError: Error, Sendable, Equatable, LocalizedError {
    case folderUnavailable, pathNotAllowed, fileTooLarge, notText, staleFile
    case invalidEdit, noProposal, noUndo, busy, writeFailed, recoveryNeeded, budgetExceeded
    case fileExists, invalidCreation, confirmRemoval

    public var errorDescription: String? {
        switch self {
        case .folderUnavailable: "Select the local project folder again."
        case .pathNotAllowed: "Choose a regular source file inside the selected folder."
        case .fileTooLarge: "Choose a source file up to 16 KiB."
        case .notText: "Choose a UTF-8 text file without hidden controls."
        case .staleFile: "The file changed. Review its contents and ask for a new edit."
        case .invalidEdit: "Ask for one replacement in a file the model has read."
        case .fileExists: "That name is already in use. Choose a new file name."
        case .invalidCreation: "Ask for a single file with complete, valid text."
        case .confirmRemoval: "Confirm removal of the file you created to undo this change."
        case .noProposal: "Request a new edit before applying it."
        case .noUndo: "There is no change to undo."
        case .busy: "Wait for this project’s current request to finish."
        case .writeFailed: "Check file permissions and free space before trying again."
        case .recoveryNeeded: "Check the file and any hidden .vapor-edit- copy in its folder before continuing."
        case .budgetExceeded: "Narrow the request to a smaller file or fewer steps."
        }
    }
}
