// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Darwin
import Foundation

/// Serve the warm model to apps running as the same local user.
/// There is no TCP listener, download method, tool executor, or provider fallback.
public final class LocalAgentServer: @unchecked Sendable {
    /// Only the signed Vapor app may occupy the shared socket. Other builds can
    /// use AgentClient(local:) with their in-process backend.
    public static var canServeSignedClients: Bool { !AgentLaunchContext.wrapped() && LocalHost.signedHost }

    private let backend: any LocalAgentBackend
    private let endpoint: LocalEndpoint
    /// This serial queue protects every listener, client, and idle-time transition.
    private let queue = DispatchQueue(label: "town.vapor.agents")
    private var listener: Listener?
    private var clients: [Int32: Task<Void, Never>] = [:]
    private var idleSince = ContinuousClock.now

    public convenience init(backend: any LocalAgentBackend) {
        self.init(backend: backend, endpoint: .standard)
    }

    init(backend: any LocalAgentBackend, endpoint: LocalEndpoint) {
        self.backend = backend
        self.endpoint = endpoint
    }

    deinit {
        listener?.stop()
        for client in clients.values { client.cancel() }
    }

    public func start() throws {
        try queue.sync {
            guard listener == nil else { return }
            if endpoint.path == LocalEndpoint.standard.path, !Self.canServeSignedClients {
                throw AgentError.vaporUnavailable
            }
            let lease = try Listener(endpoint: endpoint, queue: queue)
            listener = lease
            idleSince = .now
            lease.source.setEventHandler { [weak self, weak lease] in
                guard let self, let lease, listener === lease else { return }
                acceptClients(lease.socket.fd)
            }
            lease.source.resume()
        }
    }

    public func stop() {
        queue.sync { stopLocked() }
    }

    /// A helper can exit after a quiet interval without racing an admitted request.
    @discardableResult
    public func stopIfIdle(for interval: TimeInterval) -> Bool {
        queue.sync {
            guard interval.isFinite, interval >= 0, clients.isEmpty,
                  idleSince.duration(to: .now) >= .seconds(interval) else { return false }
            stopLocked()
            return true
        }
    }

    private func stopLocked() {
        listener?.stop()
        listener = nil
        for client in clients.values { client.cancel() }
    }

    private func acceptClients(_ descriptor: Int32) {
        for _ in 0..<8 {
            let fd = Darwin.accept(descriptor, nil, nil)
            guard fd >= 0 else { return }
            guard let socket = try? AgentSocket(fd), socket.sameUser, clients.count < 8 else { continue }
            let backend = self.backend
            clients[fd] = Task { [weak self] in
                await Self.handle(socket, backend: backend)
                self?.queue.async { [weak self] in
                    self?.clients.removeValue(forKey: fd)
                    self?.idleSince = .now
                }
            }
        }
    }

    private static func handle(_ socket: AgentSocket, backend: any LocalAgentBackend) async {
        await withTaskCancellationHandler {
            do {
                let request: AgentWireRequest = try await agentIO {
                    try socket.write(AgentWireReply.hello(AgentClient.protocolVersion))
                    return try socket.read(within: .seconds(5))
                }
                guard request.version == AgentClient.protocolVersion else { throw AgentError.vaporUnavailable }
                try Task.checkCancellation()
                let work = Task {
                    guard let prompt = request.prompt else { return AgentWireReply.status(try await backend.status()) }
                    try prompt.validate()
                    if let issue = try await backend.status().issue { throw issue }
                    try Task.checkCancellation()
                    let writer = DeltaWriter(socket: socket)
                    let text = try await backend.generate(prompt, onText: writer.send)
                    try Task.checkCancellation()
                    guard writer.finish(), text.utf8.count <= 131_072 else { throw AgentError.invalidResponse }
                    return AgentWireReply.result(text)
                }

                // The client writes exactly one frame. EOF (or extra input) stops generation.
                let watch = DispatchSource.makeReadSource(fileDescriptor: socket.fd, queue: .global())
                watch.setEventHandler { work.cancel() }
                watch.setCancelHandler { _ = socket }
                watch.resume()
                let timeout = Task {
                    do { try await Task.sleep(for: request.prompt == nil ? .seconds(5) : .seconds(120)) }
                    catch { return }
                    work.cancel()
                }
                defer {
                    watch.cancel()
                    timeout.cancel()
                }
                let reply = try await withTaskCancellationHandler {
                    try await work.value
                } onCancel: { work.cancel() }
                try Task.checkCancellation()
                try await agentIO { try socket.write(reply) }
            } catch {
                let issue = error as? AgentError ?? (error is CancellationError ? .timeout : .generationFailed)
                try? await agentIO { try socket.write(AgentWireReply.failed(issue)) }
            }
        } onCancel: { socket.interrupt() }
    }
}

/// The backend may produce deltas from arbitrary queues. A failed write cannot
/// turn a partial response into a successful proposal.
private final class DeltaWriter: @unchecked Sendable {
    private let lock = NSLock()
    private let socket: AgentSocket
    private var count = 0
    private var ended = false

    init(socket: AgentSocket) { self.socket = socket }

    func send(_ text: String) {
        lock.withLock {
            guard !ended, !text.isEmpty else { return }
            count += text.utf8.count
            do {
                guard count <= 131_072 else { throw AgentError.invalidResponse }
                try socket.write(AgentWireReply.delta(text))
            } catch {
                ended = true
                socket.interrupt()
            }
        }
    }

    func finish() -> Bool {
        lock.withLock {
            defer { ended = true }
            return !ended
        }
    }
}

private final class Listener {
    let source: DispatchSourceRead
    let socket: AgentSocket
    let lock: Int32
    let path: String
    let inode: ino_t

    init(endpoint: LocalEndpoint, queue: DispatchQueue) throws {
        try endpoint.verifyDirectory(create: true)
        let path = endpoint.path
        let fd = Darwin.open(path + ".lock", O_WRONLY | O_CREAT | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK, 0o600)
        guard fd >= 0 else { throw AgentError.vaporUnavailable }
        var info = stat()
        var acquired = false
        defer { if !acquired { Darwin.close(fd) } }
        guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG, info.st_uid == getuid()
        else { throw AgentError.vaporUnavailable }
        guard flock(fd, LOCK_EX | LOCK_NB) == 0 else { throw AgentError.busy }
        if lstat(path, &info) == 0 {
            guard info.st_mode & S_IFMT == S_IFSOCK, info.st_uid == getuid() else {
                throw AgentError.vaporUnavailable
            }
            let probe = try AgentSocket()
            guard try endpoint.address({ Darwin.connect(probe.fd, $0, $1) }) < 0, errno == ECONNREFUSED
            else { throw AgentError.busy }
            guard unlink(path) == 0 else { throw AgentError.vaporUnavailable }
        } else if errno != ENOENT { throw AgentError.vaporUnavailable }

        let socket = try AgentSocket()
        guard try endpoint.address({ Darwin.bind(socket.fd, $0, $1) }) == 0 else { throw AgentError.vaporUnavailable }
        guard chmod(path, 0o600) == 0, lstat(path, &info) == 0, Darwin.listen(socket.fd, 8) == 0 else {
            unlink(path)
            throw AgentError.vaporUnavailable
        }
        self.socket = socket
        self.path = path
        self.inode = info.st_ino
        self.lock = fd
        self.source = DispatchSource.makeReadSource(fileDescriptor: socket.fd, queue: queue)
        source.setCancelHandler { _ = socket }
        acquired = true
    }

    func stop() {
        source.cancel()
        var info = stat()
        if lstat(path, &info) == 0, info.st_mode & S_IFMT == S_IFSOCK, info.st_ino == inode {
            unlink(path)
        }
        Darwin.close(lock)
    }
}
