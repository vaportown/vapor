// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Darwin
import Foundation

extension WorkspaceFiles {
    /// The host chooses a name in an existing folder. Never use a name
    /// supplied by the model or reserve a placeholder during review.
    struct Destination: Sendable, Equatable {
        let path: String
        let parent: Identity
    }

    func destination(_ path: String) throws -> Destination {
        guard path.utf8.count <= 1024, path.components(separatedBy: "/").allSatisfy({
            !$0.isEmpty && $0 != "." && $0 != ".."
        }) else { throw LocalCodingError.pathNotAllowed }
        return try withParent(path) { parent, name in
            var info = stat()
            guard fstat(parent, &info) == 0, info.st_uid == geteuid(),
                  info.st_mode & 0o200 != 0, faccessat(parent, ".", W_OK | X_OK, AT_EACCESS) == 0 else {
                throw LocalCodingError.writeFailed
            }
            let identity = Identity(info)
            guard fstatat(parent, name, &info, AT_SYMLINK_NOFOLLOW) != 0 else { throw LocalCodingError.fileExists }
            guard errno == ENOENT else { throw LocalCodingError.pathNotAllowed }
            return Destination(path: path, parent: identity)
        }
    }

    func requireVacant(_ target: Destination) throws {
        guard (try? destination(target.path)) == target else { throw LocalCodingError.staleFile }
    }

    /// An exclusive rename installs the complete file or leaves the other
    /// writer's entry alone, including a directory or dangling symlink.
    func create(_ target: Destination, data: Data, beforeInstall: () throws -> Void = {}) throws -> Snapshot {
        try Task.checkCancellation()
        try Self.validate(data)
        try requireVacant(target)
        return try withParent(target.path) { parent, name in
            var info = stat()
            guard fstat(parent, &info) == 0, Identity(info) == target.parent else { throw LocalCodingError.staleFile }
            let temporary = ".vapor-edit-" + UUID().uuidString
            let fd = openat(parent, temporary, O_RDWR | O_CLOEXEC | O_CREAT | O_EXCL | O_NOFOLLOW_ANY, 0o600)
            guard fd >= 0 else { throw LocalCodingError.writeFailed }
            defer { close(fd) }
            guard fstat(fd, &info) == 0 else { throw LocalCodingError.writeFailed }
            let staged = Identity(info)
            var installed = false
            defer {
                if !installed, item(parent, temporary).map(Identity.init) == staged {
                    unlinkat(parent, temporary, 0)
                }
            }
            let count = data.withUnsafeBytes { write(fd, $0.baseAddress, $0.count) }
            guard count == data.count, fchmod(fd, 0o600) == 0, fsync(fd) == 0 else {
                throw LocalCodingError.writeFailed
            }
            try Task.checkCancellation()
            try requireVacant(target)
            guard let candidate = item(parent, temporary), Identity(candidate) == staged,
                  try snapshot(target.path, fd: fd, info: candidate).data == data else {
                throw LocalCodingError.staleFile
            }
            // Pin both names to the reviewed directory. Reopening its path at
            // rename time could publish into a replacement folder.
            try beforeInstall()
            try Task.checkCancellation()
            let flags = UInt32(RENAME_EXCL | RENAME_NOFOLLOW_ANY)
            guard renameatx_np(parent, temporary, parent, name, flags) == 0 else {
                throw errno == EEXIST ? LocalCodingError.staleFile : LocalCodingError.writeFailed
            }
            installed = true
            if let result = try? read(target.path), result.identity == staged, result.data == data,
               (try? parentIdentity(of: target.path)) == target.parent {
                return result
            }
            // The selected folder moved during installation. Withdraw only
            // our unchanged file from its original, still-open directory.
            guard let entry = item(parent, name), Identity(entry) == staged,
                  let file = try? snapshot(target.path, fd: fd, info: entry), file.data == data else {
                throw LocalCodingError.recoveryNeeded
            }
            do {
                try withdraw(file, parent: parent, name: name, fd: fd) {
                    item(parent, name) == nil && errno == ENOENT
                }
            } catch { throw LocalCodingError.recoveryNeeded }
            throw LocalCodingError.staleFile
        }
    }

    private func parentIdentity(of path: String) throws -> Identity {
        try withParent(path) { fd, _ in
            var info = stat()
            guard fstat(fd, &info) == 0 else { throw LocalCodingError.staleFile }
            return Identity(info)
        }
    }

    /// Undo only a file this workspace created. Move it aside first and
    /// verify the displaced entry before removing anything. A rollback
    /// never replaces a file another writer has put at the original path.
    func removeCreated(_ expected: Snapshot, from target: Destination) throws {
        try Task.checkCancellation()
        guard (try? read(target.path)) == expected, (try? parentIdentity(of: target.path)) == target.parent else {
            throw LocalCodingError.staleFile
        }
        try withFile(target.path) { parent, name, fd, info in
            var folder = stat()
            guard fstat(parent, &folder) == 0, Identity(folder) == target.parent,
                  try snapshot(target.path, fd: fd, info: info) == expected else { throw LocalCodingError.staleFile }
            try Task.checkCancellation()
            try withdraw(expected, parent: parent, name: name, fd: fd) {
                (try? destination(target.path)) == target
            }
        }
    }

    private func withdraw(
        _ expected: Snapshot, parent: Int32, name: String, fd: Int32, vacant: () -> Bool
    ) throws {
        let temporary = ".vapor-edit-" + UUID().uuidString
        let flags = UInt32(RENAME_EXCL | RENAME_NOFOLLOW_ANY)
        guard renameatx_np(parent, name, parent, temporary, flags) == 0 else { throw LocalCodingError.writeFailed }
        guard let moved = item(parent, temporary) else { throw LocalCodingError.recoveryNeeded }
        if Identity(moved) == expected.identity,
           let actual = try? snapshot(expected.path, fd: fd, info: moved), actual.data == expected.data,
           vacant(), item(parent, temporary).map(Identity.init) == expected.identity,
           unlinkat(parent, temporary, 0) == 0 {
            return
        }
        guard item(parent, temporary).map(Identity.init) == Identity(moved),
              renameatx_np(parent, temporary, parent, name, flags) == 0 else {
            throw LocalCodingError.recoveryNeeded
        }
        throw LocalCodingError.staleFile
    }
}
