// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Darwin
import Foundation

/// A selected directory is pinned by device and inode. Traverse from a newly
/// verified descriptor for each operation and deny symlinks at every step.
struct WorkspaceFiles: Sendable {
    struct Identity: Sendable, Hashable {
        let device: dev_t
        let inode: ino_t

        init(_ info: stat) {
            device = info.st_dev
            inode = info.st_ino
        }
    }

    struct Snapshot: Sendable, Equatable {
        let path: String
        let identity: Identity
        let data: Data
        let changeSeconds: Int
        let changeNanoseconds: Int

        var text: String { String(decoding: data, as: UTF8.self) }

        init(path: String, info: stat, data: Data) {
            self.path = path
            identity = Identity(info)
            self.data = data
            changeSeconds = info.st_ctimespec.tv_sec
            changeNanoseconds = info.st_ctimespec.tv_nsec
        }
    }

    let root: URL
    private let directory: Identity
    static let sizeLimit = 16_384
    private static let directoryFlags = O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW_ANY | O_NONBLOCK
    private static let extensions: Set<String> = [
        "c", "cc", "cpp", "css", "go", "h", "hpp", "html", "java", "js", "json", "jsx", "kt", "m",
        "md", "mm", "py", "rb", "rs", "sh", "sql", "swift", "toml", "ts", "tsx", "txt", "yaml", "yml",
    ]
    private static let names: Set<String> = ["readme", "makefile", "dockerfile", "license"]
    private static let privateNames = [
        "credentials", "secret", "password", "private-key", "private_key", "token", "auth.json",
    ]

    init(root: URL) throws {
        guard root.isFileURL, root.host?.isEmpty != false, root.path.hasPrefix("/"),
              root.path != "/", !root.pathComponents.contains("..") else { throw LocalCodingError.folderUnavailable }
        // macOS supplies /var and /tmp URLs for caches and test folders.
        let path = root.path
        let normalized = path.hasPrefix("/tmp/") || path.hasPrefix("/var/") ? "/private" + path : path
        let fd = open(normalized, Self.directoryFlags)
        guard fd >= 0 else { throw LocalCodingError.folderUnavailable }
        defer { close(fd) }
        var info = stat(), volume = statfs()
        guard fstat(fd, &info) == 0, fstatfs(fd, &volume) == 0, volume.f_flags & UInt32(MNT_LOCAL) != 0,
              info.st_flags & UInt32(SF_DATALESS) == 0 else { throw LocalCodingError.folderUnavailable }
        self.root = URL(fileURLWithPath: normalized, isDirectory: true)
        directory = Identity(info)
    }

    static func validate(_ data: Data) throws {
        guard data.count <= sizeLimit else { throw LocalCodingError.fileTooLarge }
        guard let text = String(data: data, encoding: .utf8),
              text.unicodeScalars.allSatisfy({ safe($0) || "\n\r\t".unicodeScalars.contains($0) })
        else { throw LocalCodingError.notText }
    }

    private static func safe(_ value: Unicode.Scalar) -> Bool {
        !CharacterSet.controlCharacters.contains(value) && !value.properties.isBidiControl
    }

    private static func allowed(_ name: String, directory: Bool) -> Bool {
        let lower = name.lowercased()
        guard !name.isEmpty, !name.hasPrefix("."), name.utf8.count <= 255,
              name.unicodeScalars.allSatisfy(safe), !name.contains("/"), !name.contains("\\"),
              !privateNames.contains(where: lower.contains) else { return false }
        if directory { return !["node_modules", "target", "vendor", "build"].contains(lower) }
        return names.contains(lower) || extensions.contains((lower as NSString).pathExtension)
    }

    private func acceptable(_ info: stat, directory isDirectory: Bool) -> Bool {
        info.st_dev == directory.device && info.st_flags & UInt32(SF_DATALESS) == 0
            && (info.st_mode & S_IFMT) == (isDirectory ? S_IFDIR : S_IFREG)
            && (isDirectory || (info.st_nlink == 1 && info.st_uid == geteuid()))
    }

    func withDirectory<T>(_ path: String, _ action: (Int32) throws -> T) throws -> T {
        var fd = open(root.path, Self.directoryFlags)
        guard fd >= 0 else { throw LocalCodingError.folderUnavailable }
        defer { close(fd) }
        var info = stat()
        guard fstat(fd, &info) == 0, Identity(info) == directory, acceptable(info, directory: true) else {
            throw LocalCodingError.folderUnavailable
        }
        if !path.isEmpty && path != "." {
            let parts = path.components(separatedBy: "/")
            guard parts.count <= 16 else { throw LocalCodingError.pathNotAllowed }
            for part in parts {
                guard Self.allowed(part, directory: true), let expected = item(fd, part),
                      acceptable(expected, directory: true) else { throw LocalCodingError.pathNotAllowed }
                let next = openat(fd, part, Self.directoryFlags)
                guard next >= 0 else { throw LocalCodingError.pathNotAllowed }
                close(fd)
                fd = next
                guard fstat(fd, &info) == 0, Identity(info) == Identity(expected),
                      acceptable(info, directory: true) else { throw LocalCodingError.pathNotAllowed }
            }
        }
        return try action(fd)
    }

    func item(_ fd: Int32, _ name: String) -> stat? {
        var info = stat()
        return fstatat(fd, name, &info, AT_SYMLINK_NOFOLLOW) == 0 ? info : nil
    }

    func withParent<T>(_ path: String, _ action: (Int32, String) throws -> T) throws -> T {
        guard !path.hasPrefix("/"), path.utf8.count <= 1024 else { throw LocalCodingError.pathNotAllowed }
        var parts = path.components(separatedBy: "/")
        let name = parts.removeLast()
        guard Self.allowed(name, directory: false) else { throw LocalCodingError.pathNotAllowed }
        return try withDirectory(parts.joined(separator: "/")) { try action($0, name) }
    }

    func withFile<T>(_ path: String, _ action: (Int32, String, Int32, stat) throws -> T) throws -> T {
        try withParent(path) { parent, name in
            guard let expected = item(parent, name), acceptable(expected, directory: false)
            else { throw LocalCodingError.pathNotAllowed }
            let fd = openat(parent, name, O_RDONLY | O_CLOEXEC | O_NOFOLLOW_ANY | O_NONBLOCK)
            guard fd >= 0 else { throw LocalCodingError.pathNotAllowed }
            defer { close(fd) }
            var info = stat()
            guard fstat(fd, &info) == 0, Identity(info) == Identity(expected), acceptable(info, directory: false)
            else { throw LocalCodingError.pathNotAllowed }
            return try action(parent, name, fd, info)
        }
    }

    func read(_ path: String) throws -> Snapshot {
        try withFile(path) { _, _, fd, info in
            try snapshot(path, fd: fd, info: info)
        }
    }

    func snapshot(_ path: String, fd: Int32, info: stat) throws -> Snapshot {
        guard (0...Int64(Self.sizeLimit)).contains(info.st_size) else { throw LocalCodingError.fileTooLarge }
        var data = Data(count: Int(info.st_size) + 1)
        let bytes = data.withUnsafeMutableBytes { pread(fd, $0.baseAddress, $0.count, 0) }
        var end = stat()
        guard bytes == info.st_size, fstat(fd, &end) == 0, acceptable(end, directory: false),
              Snapshot(path: path, info: info, data: data) == Snapshot(path: path, info: end, data: data)
        else { throw LocalCodingError.staleFile }
        data.removeLast()
        try Self.validate(data)
        return Snapshot(path: path, info: end, data: data)
    }

    /// Names are relative to the selection. A trailing slash identifies a folder.
    func list(_ path: String) throws -> [String] {
        try withDirectory(path) { fd in
            let other = dup(fd)
            guard other >= 0 else { throw LocalCodingError.folderUnavailable }
            guard let stream = fdopendir(other) else {
                close(other)
                throw LocalCodingError.folderUnavailable
            }
            defer { closedir(stream) }
            var result: [String] = []
            for _ in 0..<512 {
                guard result.count < 64, let entry = readdir(stream) else { break }
                let count = Int(entry.pointee.d_namlen)
                let name = withUnsafeBytes(of: entry.pointee.d_name) { String(bytes: $0.prefix(count), encoding: .utf8) }
                guard let name, !name.hasPrefix("."), let info = item(fd, name) else { continue }
                let folder = (info.st_mode & S_IFMT) == S_IFDIR
                guard Self.allowed(name, directory: folder), acceptable(info, directory: folder) else { continue }
                let prefix = path == "." || path.isEmpty ? "" : path + "/"
                result.append(prefix + name + (folder ? "/" : ""))
            }
            return result.sorted()
        }
    }

    static func displayFolder(_ path: String) -> String {
        path == "." || path.isEmpty ? "the project" : path
    }

    func find(_ query: String, in path: String) throws -> String {
        let hits = try search(query, in: path)
        return hits.isEmpty ? "No matches in the files searched." : hits.map {
            "\($0.path):\($0.number): \($0.content)"
        }.joined(separator: "\n")
    }

    private func search(_ query: String, in path: String) throws -> [(path: String, number: Int, content: String)] {
        guard (1...256).contains(query.utf8.count), query.unicodeScalars.allSatisfy(Self.safe)
        else { throw LocalCodingError.invalidEdit }
        var todo = [(path, 0)]
        var hits: [(String, Int, String)] = []
        var remaining = 128
        while !todo.isEmpty && remaining > 0 && hits.count < 16 {
            try Task.checkCancellation()
            let (folder, depth) = todo.removeFirst()
            let names = try list(folder)
            for name in names {
                guard remaining > 0, hits.count < 16 else { break }
                remaining -= 1
                if name.hasSuffix("/") {
                    if depth < 4 { todo.append((String(name.dropLast()), depth + 1)) }
                    continue
                }
                guard let source = try? read(name) else { continue }
                for (index, line) in source.text.components(separatedBy: "\n").enumerated() where line.contains(query) {
                    hits.append((name, index + 1, String(line.prefix(200))))
                    if hits.count == 16 { break }
                }
            }
        }
        return hits
    }

    /// Use only the person's latest question for read-ahead. Files, dialogue
    /// history, and model output cannot redirect this selection.
    /// Return nil when the question leaves file selection to the host.
    /// A failed explicit lookup must never substitute a previously edited file.
    func context(
        for question: String, limit: Int, onActivity: @Sendable (String) -> Void
    ) throws -> [Snapshot]? {
        let words = question.split(whereSeparator: \.isWhitespace).map {
            var word = $0.trimmingCharacters(in: CharacterSet(charactersIn: "\u{60}'\"()[]{},:;!?<>"))
            if word.hasSuffix(".") { word.removeLast() }
            return word.trimmingCharacters(in: CharacterSet(charactersIn: "\u{60}'\""))
        }
        var sources: [Snapshot] = []
        var seen = Set<Identity>()
        func include(_ path: String) throws {
            let file = try read(path)
            guard seen.insert(file.identity).inserted else { return }
            guard sources.count < limit else { throw LocalCodingError.budgetExceeded }
            sources.append(file)
            onActivity("Read \(path) (\(file.data.count) bytes)")
        }
        var namedFile = false
        for word in words {
            let lower = word.lowercased() as NSString
            guard Self.names.contains(lower.lastPathComponent) || Self.extensions.contains(lower.pathExtension) else {
                // A decimal in a follow-up, such as “Is it 1.5 seconds?”,
                // does not select another file.
                if word.contains("/") || word.contains("\\") || (word.contains(".") && Double(word) == nil) {
                    namedFile = true
                }
                continue
            }
            namedFile = true
            let name = word.hasPrefix("./") ? String(word.dropFirst(2)) : word
            if name.contains("/") {
                try include(name)
            } else if try list(".").contains(name) {
                try include(name)
            }
        }
        guard sources.isEmpty else { return sources }
        let kinds = ["function", "func", "class", "struct", "enum", "method", "symbol", "interface", "trait"]
        guard let index = words.indices.dropLast().first(where: { kinds.contains(words[$0].lowercased()) }) else {
            return namedFile ? [] : nil
        }
        let term = words[index + 1]
        guard (2...80).contains(term.utf8.count),
              term.allSatisfy({ $0.isLetter || $0.isNumber || $0 == "_" }) else { return [] }
        let folders = try list(".").filter { $0.hasSuffix("/") }.map { String($0.dropLast()) }
        let folder = folders.first(where: words.contains) ?? "."
        onActivity("Searched \(Self.displayFolder(folder)) for “\(term)”")
        let hits = try search(term, in: folder)
        for hit in hits where !["md", "txt", "json"].contains((hit.path as NSString).pathExtension.lowercased()) {
            try include(hit.path)
            if sources.count == limit { break }
        }
        return sources
    }
}
