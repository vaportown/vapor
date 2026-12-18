// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Darwin
import Foundation

extension WorkspaceFiles {
    /// Replace exactly one occurrence of a literal UTF-8 byte sequence. Foundation
    /// string equality can consider distinct Unicode byte sequences equivalent.
    func propose(_ file: Snapshot, old: String, new: String) throws -> LocalCodingProposal {
        let target = Data(old.utf8)
        let replacement = Data(new.utf8)
        guard !target.isEmpty, target != replacement, let found = file.data.range(of: target),
              file.data.range(of: target, in: found.lowerBound.advanced(by: 1)..<file.data.endIndex) == nil else {
            throw LocalCodingError.invalidEdit
        }
        var edited = file.data
        edited.replaceSubrange(found, with: replacement)
        let review = try Self.review(path: file.path, before: file.text, edited: edited, kind: .edited)
        guard try read(file.path) == file else { throw LocalCodingError.staleFile }
        return review
    }

    static func review(
        path: String, before: String, edited: Data, kind: LocalCodingAction.Kind
    ) throws -> LocalCodingProposal {
        try Self.validate(edited)
        let text = String(decoding: edited, as: UTF8.self)
        guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              !text.split(whereSeparator: \.isNewline).contains(where: {
                  $0.hasPrefix("<<<<<<< ") || $0.hasPrefix(">>>>>>> ")
              }) else { throw LocalCodingError.invalidEdit }
        let target = kind == .created ? "New file in an existing folder" : "One exact match"
        var checks = [target, "Nonempty UTF-8", "No conflict markers"]
        if path.lowercased().hasSuffix(".json") {
            let wrapper = Data(#"{"candidate":"#.utf8) + edited + Data("}".utf8)
            guard let object = try? AgentJSON.object(wrapper), object.count == 1 else {
                throw LocalCodingError.invalidEdit
            }
            checks.append("Parsed JSON")
        }
        return LocalCodingProposal(path: path, before: before, after: text, validation: checks, kind: kind)
    }

    /// Both apply and undo compare the reviewed snapshot, stage in the same
    /// directory and atomically swap. Check the displaced inode before deleting it.
    func replace(_ expected: Snapshot, with data: Data) throws -> Snapshot {
        try Task.checkCancellation()
        try Self.validate(data)
        guard try read(expected.path) == expected else { throw LocalCodingError.staleFile }
        return try withFile(expected.path) { parent, name, original, source in
            guard source.st_mode & 0o6200 == 0o0200,
                  faccessat(parent, name, W_OK, AT_EACCESS) == 0 else { throw LocalCodingError.writeFailed }
            let temporary = ".vapor-edit-" + UUID().uuidString
            let staged = openat(parent, temporary, O_RDWR | O_CLOEXEC | O_CREAT | O_EXCL | O_NOFOLLOW_ANY, 0o600)
            guard staged >= 0 else { throw LocalCodingError.writeFailed }
            defer { close(staged) }
            var stagedInfo = stat()
            guard fstat(staged, &stagedInfo) == 0 else { throw LocalCodingError.writeFailed }
            let stagedID = Identity(stagedInfo)
            var removeStage = true
            defer {
                if removeStage, item(parent, temporary).map(Identity.init) == stagedID {
                    unlinkat(parent, temporary, 0)
                }
            }
            let count = data.withUnsafeBytes { write(staged, $0.baseAddress, $0.count) }
            guard count == data.count,
                  source.st_gid == stagedInfo.st_gid || fchown(staged, geteuid(), source.st_gid) == 0,
                  fcopyfile(original, staged, nil, copyfile_flags_t(COPYFILE_ACL | COPYFILE_XATTR)) == 0,
                  fchmod(staged, source.st_mode & 0o0777) == 0, fsync(staged) == 0 else {
                throw LocalCodingError.writeFailed
            }
            try Task.checkCancellation()
            guard try read(expected.path) == expected,
                  item(parent, temporary).map(Identity.init) == stagedID,
                  item(parent, name).map(Identity.init) == expected.identity else { throw LocalCodingError.staleFile }
            let flags = UInt32(RENAME_SWAP | RENAME_NOFOLLOW_ANY)
            guard renameatx_np(parent, temporary, parent, name, flags) == 0 else {
                throw LocalCodingError.writeFailed
            }
            removeStage = false
            let displaced = item(parent, temporary)
            if let displaced, Identity(displaced) == expected.identity,
               let prior = try? snapshot(expected.path, fd: original, info: displaced), prior.data == expected.data,
               let result = try? read(expected.path), result.identity == stagedID, result.data == data,
               item(parent, temporary).map(Identity.init) == expected.identity,
               unlinkat(parent, temporary, 0) == 0 {
                return result
            }
            // Another writer raced the swap. Restore the displaced entry only
            // while both sides are identifiable. Otherwise retain both copies.
            guard let displaced, item(parent, temporary).map(Identity.init) == Identity(displaced),
                  let installed = item(parent, name), Identity(installed) == stagedID,
                  let current = try? snapshot(expected.path, fd: staged, info: installed), current.data == data,
                  renameatx_np(parent, temporary, parent, name, flags) == 0 else {
                throw LocalCodingError.recoveryNeeded
            }
            removeStage = true
            throw LocalCodingError.staleFile
        }
    }
}
