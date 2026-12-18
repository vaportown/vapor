// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Darwin
import Foundation

/// One request per connection. The server speaks first so an older helper
/// never receives a prompt it cannot interpret.
struct AgentWireRequest: Codable {
    let version: Int
    let prompt: LocalAgentPrompt?
}

enum AgentWireReply: Codable {
    case hello(Int)
    case status(LocalAgentStatus)
    case delta(String)
    case result(String)
    case failed(AgentError)
}

struct LocalEndpoint: Sendable {
    let path: String
    let accepts: @Sendable (Int32) -> Bool

    static var standard: Self {
        Self(path: FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent(".local/state/vapor/agents.sock").path, accepts: LocalHost.isSignedPeer)
    }

    func verifyDirectory(create: Bool) throws {
        let folder = URL(fileURLWithPath: path).deletingLastPathComponent()
        if create {
            try FileManager.default.createDirectory(
                at: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        }
        var info = stat()
        guard lstat(folder.path, &info) == 0, info.st_mode & S_IFMT == S_IFDIR,
              info.st_uid == getuid(), info.st_mode & 0o022 == 0 else { throw AgentError.vaporUnavailable }
    }

    func address(_ action: (UnsafePointer<sockaddr>, socklen_t) -> Int32) throws -> Int32 {
        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        addr.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        let bytes = path.utf8CString.map { UInt8(bitPattern: $0) }
        guard bytes.count <= MemoryLayout.size(ofValue: addr.sun_path) else { throw AgentError.vaporUnavailable }
        withUnsafeMutableBytes(of: &addr.sun_path) { $0.copyBytes(from: bytes) }
        return withUnsafePointer(to: &addr) { pointer in
            pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                action($0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
    }
}

/// Each descriptor has one reader and one writer. Cancellation shuts it down
/// without closing it underneath a syscall. Only the last owner closes it.
final class AgentSocket: @unchecked Sendable {
    let fd: Int32
    private let deadline: ContinuousClock.Instant

    init(_ descriptor: Int32 = Darwin.socket(AF_UNIX, SOCK_STREAM, 0), timeout: Duration = .seconds(120)) throws {
        guard descriptor >= 0 else { throw AgentError.vaporUnavailable }
        fd = descriptor
        deadline = .now.advanced(by: timeout)
        var yes: Int32 = 1
        guard fcntl(fd, F_SETFD, FD_CLOEXEC) == 0,
              fcntl(fd, F_SETFL, O_NONBLOCK) == 0,
              setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &yes, socklen_t(MemoryLayout.size(ofValue: yes))) == 0
        else { throw AgentError.vaporUnavailable }
    }

    deinit { Darwin.close(fd) }

    func interrupt() { _ = shutdown(fd, SHUT_RDWR) }

    var sameUser: Bool {
        var uid: uid_t = 0
        var gid: gid_t = 0
        return getpeereid(fd, &uid, &gid) == 0 && uid == getuid()
    }

    func connect(to endpoint: LocalEndpoint) throws {
        try endpoint.verifyDirectory(create: false)
        var info = stat()
        guard lstat(endpoint.path, &info) == 0, info.st_mode & S_IFMT == S_IFSOCK,
              info.st_uid == getuid(), info.st_mode & 0o077 == 0 else { throw AgentError.vaporUnavailable }
        if try endpoint.address({ Darwin.connect(fd, $0, $1) }) != 0 {
            guard errno == EINPROGRESS else { throw AgentError.vaporUnavailable }
            try wait(for: POLLOUT, until: .now.advanced(by: .seconds(2)))
            var error: Int32 = 0
            var length = socklen_t(MemoryLayout.size(ofValue: error))
            guard getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &length) == 0, error == 0 else {
                throw AgentError.vaporUnavailable
            }
        }
        guard sameUser, endpoint.accepts(fd) else { throw AgentError.vaporUnavailable }
        let greeting: AgentWireReply = try read(within: .seconds(3))
        guard case .hello(AgentClient.protocolVersion) = greeting else { throw AgentError.vaporUnavailable }
    }

    private func wait(for event: Int32, until limit: ContinuousClock.Instant) throws {
        let end = min(deadline, limit)
        var descriptor = pollfd(fd: fd, events: Int16(event), revents: 0)
        while true {
            let remaining = ContinuousClock.now.duration(to: end)
            guard remaining > .zero else { throw AgentError.timeout }
            let (seconds, attoseconds) = remaining.components
            let ms = Int32(clamping: seconds * 1000 + attoseconds / 1_000_000_000_000_000 + 1)
            let result = Darwin.poll(&descriptor, 1, ms)
            if result > 0 { return }
            if result == 0 { throw AgentError.timeout }
            if errno != EINTR { throw AgentError.vaporUnavailable }
        }
    }

    /// Binary size prefix outside JSON. Allow for escaping a 128 KiB result.
    private static let frameLimit = 800 * 1024

    func write<T: Encodable>(_ frame: T) throws {
        let body = try JSONEncoder().encode(frame)
        guard body.count <= Self.frameLimit else { throw AgentError.invalidResponse }
        let length = UInt32(body.count).bigEndian
        var bytes = withUnsafeBytes(of: length) { Data($0) }
        bytes.append(body)
        let limit = ContinuousClock.now.advanced(by: .seconds(5))
        try bytes.withUnsafeBytes { buffer in
            var sent = 0
            while sent < buffer.count {
                try wait(for: POLLOUT, until: limit)
                let n = Darwin.send(fd, buffer.baseAddress?.advanced(by: sent), buffer.count - sent, 0)
                if n > 0 { sent += n }
                else if n == 0 || (errno != EAGAIN && errno != EINTR) { throw AgentError.vaporUnavailable }
            }
        }
    }

    func read<T: Decodable>(within: Duration) throws -> T {
        let limit = ContinuousClock.now.advanced(by: within)
        let header = try bytes(4, until: limit)
        let size = header.reduce(0) { ($0 << 8) | Int($1) }
        guard (1...Self.frameLimit).contains(size) else { throw AgentError.invalidResponse }
        let data = try bytes(size, until: limit)
        guard let value = try? JSONDecoder().decode(T.self, from: data) else { throw AgentError.invalidResponse }
        return value
    }

    private func bytes(_ count: Int, until limit: ContinuousClock.Instant) throws -> Data {
        var bytes = Data(count: count)
        try bytes.withUnsafeMutableBytes { buffer in
            var offset = 0
            while offset < count {
                try wait(for: POLLIN, until: limit)
                let size = recv(fd, buffer.baseAddress?.advanced(by: offset), count - offset, 0)
                if size > 0 { offset += size }
                else if size == 0 || (errno != EAGAIN && errno != EINTR) { throw AgentError.vaporUnavailable }
            }
        }
        return bytes
    }
}

/// Blocking descriptor work stays off Swift's cooperative executor.
func agentIO<T: Sendable>(_ body: @escaping @Sendable () throws -> T) async throws -> T {
    try await withCheckedThrowingContinuation { continuation in
        DispatchQueue.global(qos: .userInitiated).async { continuation.resume(with: Result { try body() }) }
    }
}
