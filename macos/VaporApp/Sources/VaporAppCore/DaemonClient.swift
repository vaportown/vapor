// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit
import Darwin
import Foundation

public let defaultDaemonURLString = "http://127.0.0.1:7845"

/// Local-only endpoint for `vapord` (loopback TCP or Unix domain socket).
public enum DaemonEndpoint: Equatable, Sendable {
    case tcp(host: String, port: UInt16)
    case unix(path: String)

    /// Parses `http://127.0.0.1:<port>`, `http://localhost:<port>`, `http://[::1]:<port>`,
    /// or `unix:///path/to/vapord.sock`. Rejects remote hosts and control characters.
    public static func parse(_ raw: String) -> DaemonEndpoint? {
        let url = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !url.isEmpty else { return nil }
        for scalar in url.unicodeScalars {
            if scalar.value < 0x20 || scalar.value == 0x7F {
                return nil
            }
        }
        if let unixPath = stripPrefix(url, "unix://") ?? stripPrefix(url, "http+unix://") {
            guard unixPath.hasPrefix("/") else { return nil }
            return .unix(path: unixPath)
        }
        guard var address = stripPrefix(url, "http://") else {
            return nil
        }
        while address.hasSuffix("/") {
            address.removeLast()
        }
        let host: String
        let portString: String
        if address.hasPrefix("[") {
            guard let close = address.firstIndex(of: "]") else { return nil }
            host = String(address[address.index(after: address.startIndex)..<close])
            let rest = String(address[address.index(after: close)...])
            if rest.isEmpty {
                portString = "80"
            } else if rest.hasPrefix(":") {
                portString = String(rest.dropFirst())
            } else {
                return nil
            }
        } else if let colon = address.lastIndex(of: ":") {
            host = String(address[..<colon])
            portString = String(address[address.index(after: colon)...])
        } else {
            host = address
            portString = "80"
        }
        guard let port = UInt16(portString), port > 0 else { return nil }
        guard isLoopbackHost(host) else { return nil }
        return .tcp(host: host, port: port)
    }

    public var hostHeader: String {
        switch self {
        case .tcp(let host, let port):
            let formattedHost = host.contains(":") ? "[\(host)]" : host
            return port == 80 ? formattedHost : "\(formattedHost):\(port)"
        case .unix:
            return "localhost"
        }
    }

    public var isDefaultManagedEndpoint: Bool {
        self == DaemonEndpoint.parse(defaultDaemonURLString)
    }

    private static func stripPrefix(_ value: String, _ prefix: String) -> String? {
        guard value.hasPrefix(prefix) else { return nil }
        return String(value.dropFirst(prefix.count))
    }

    private static func isLoopbackHost(_ host: String) -> Bool {
        if host.caseInsensitiveCompare("localhost") == .orderedSame {
            return true
        }
        var addr4 = in_addr()
        if inet_pton(AF_INET, host, &addr4) == 1 {
            let ip = UInt32(bigEndian: addr4.s_addr)
            return (ip & 0xFF00_0000) == 0x7F00_0000
        }
        var addr6 = in6_addr()
        if inet_pton(AF_INET6, host, &addr6) == 1 {
            return withUnsafeBytes(of: &addr6) { bytes in
                for index in 0..<15 where bytes[index] != 0 {
                    return false
                }
                return bytes[15] == 1
            }
        }
        return false
    }
}

public enum DaemonClientError: Error, Equatable, Sendable {
    case invalidEndpoint
    case missingToken
    case connectFailed
    case ioFailed
    case httpError(Int)
    case httpMessage(Int, String)
    case decodeFailed
}

public struct OpenRexError: Error, Equatable, Sendable {
    public let message: String

    public init(_ message: String) {
        self.message = message
    }
}

/// Resolves the local `vapor` CLI binary path without hardcoding personal home directories.
public func discoverVaporBinary(
    environment: [String: String] = ProcessInfo.processInfo.environment,
    bundleURL: URL? = Bundle.main.bundleURL,
    homeDirectory: URL = FileManager.default.homeDirectoryForCurrentUser
) -> String? {
    let fm = FileManager.default
    var candidates: [String] = []
    if let explicit = environment["VAPOR_BIN"]?.trimmingCharacters(in: .whitespacesAndNewlines),
       !explicit.isEmpty
    {
        candidates.append(explicit)
    }
    if let bundleURL, bundleURL.pathExtension == "app" {
        candidates.append(
            bundleURL
                .appendingPathComponent("Contents/Helpers/vapor")
                .path
        )
    }
    if let pathEnv = environment["PATH"] {
        for dir in pathEnv.split(separator: ":") where !dir.isEmpty {
            candidates.append(URL(fileURLWithPath: String(dir)).appendingPathComponent("vapor").path)
        }
    }
    candidates.append(homeDirectory.appendingPathComponent(".local/bin/vapor").path)
    candidates.append("/opt/homebrew/bin/vapor")
    candidates.append("/usr/local/bin/vapor")

    var seen = Set<String>()
    for path in candidates where seen.insert(path).inserted {
        var isDir: ObjCBool = false
        if fm.fileExists(atPath: path, isDirectory: &isDir), !isDir.boolValue,
           fm.isExecutableFile(atPath: path)
        {
            return path
        }
    }
    return nil
}

/// Reads the person's local daemon token freshly on each call. Never caches or logs secrets.
public func readLocalDaemonToken(
    environment: [String: String] = ProcessInfo.processInfo.environment,
    homeDirectory: URL = FileManager.default.homeDirectoryForCurrentUser
) -> String? {
    if let envToken = environment["VAPOR_AUTH_TOKEN"]?.trimmingCharacters(in: .whitespacesAndNewlines),
       !envToken.isEmpty,
       isValidHeaderToken(envToken)
    {
        return envToken
    }
    let tokenURL = homeDirectory.appendingPathComponent(".local/share/vapor/local-token")
    guard let data = try? Data(contentsOf: tokenURL),
          let token = String(data: data, encoding: .utf8)?
            .trimmingCharacters(in: .whitespacesAndNewlines),
          !token.isEmpty,
          isValidHeaderToken(token)
    else {
        return nil
    }
    return token
}

private func isValidHeaderToken(_ token: String) -> Bool {
    !token.unicodeScalars.contains { $0.value < 0x20 || $0.value == 0x7F }
}

/// Cancellable BSD socket wrapper for HTTP/1.0 loopback TCP and Unix domain sockets.
///
/// Cross-thread cancellation calls `cancel()` (`shutdown(fd, SHUT_RDWR)` only, never `close(fd)`),
/// while `close()` is called exclusively by the single I/O-owning thread (or `deinit`).
final class LocalSocket: @unchecked Sendable {
    private let lock = NSLock()
    private var fd: Int32
    private var cancelled = false

    private init(fd: Int32) {
        self.fd = fd
    }

    deinit {
        close()
    }

    static func connect(endpoint: DaemonEndpoint, timeoutSeconds: Double = 2.0) -> LocalSocket? {
        switch endpoint {
        case .unix(let path):
            return connectUnix(path: path, timeoutSeconds: timeoutSeconds)
        case .tcp(let host, let port):
            return connectTCP(host: host, port: port, timeoutSeconds: timeoutSeconds)
        }
    }

    func setReadTimeout(seconds: Double) {
        lock.lock()
        let currentFD = cancelled ? -1 : fd
        lock.unlock()
        guard currentFD >= 0 else { return }
        let clamped = max(0, seconds)
        var tv = timeval(
            tv_sec: Int(clamped),
            tv_usec: Int32((clamped - floor(clamped)) * 1_000_000)
        )
        _ = setsockopt(currentFD, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
    }

    func writeAll(_ data: Data) -> Bool {
        var total = 0
        let count = data.count
        return data.withUnsafeBytes { raw in
            guard let base = raw.baseAddress else { return true }
            while total < count {
                lock.lock()
                let currentFD = cancelled ? -1 : fd
                lock.unlock()
                if currentFD < 0 { return false }
                let written = Darwin.send(currentFD, base.advanced(by: total), count - total, 0)
                if written > 0 {
                    total += written
                } else if written < 0 && errno == EINTR {
                    continue
                } else {
                    return false
                }
            }
            return true
        }
    }

    func readChunk(maxBytes: Int = 8192) -> (bytes: Data, eof: Bool)? {
        var buffer = [UInt8](repeating: 0, count: maxBytes)
        while true {
            lock.lock()
            let currentFD = cancelled ? -1 : fd
            lock.unlock()
            if currentFD < 0 { return (Data(), true) }
            let n = Darwin.recv(currentFD, &buffer, maxBytes, 0)
            if n > 0 {
                return (Data(buffer[0..<n]), false)
            } else if n == 0 {
                return (Data(), true)
            } else if errno == EINTR {
                continue
            } else {
                return nil
            }
        }
    }

    /// Safely unblocks a blocking `recv`/`send` from another thread without closing the descriptor.
    func cancel() {
        lock.lock()
        cancelled = true
        if fd >= 0 {
            _ = Darwin.shutdown(fd, SHUT_RDWR)
        }
        lock.unlock()
    }

    /// Closes the underlying file descriptor. Must be called only by the I/O-owning thread or `deinit`.
    func close() {
        lock.lock()
        cancelled = true
        let currentFD = fd
        fd = -1
        if currentFD >= 0 {
            _ = Darwin.shutdown(currentFD, SHUT_RDWR)
        }
        lock.unlock()
        if currentFD >= 0 {
            _ = Darwin.close(currentFD)
        }
    }

    private static func configureCommon(_ fd: Int32) {
        var noSigPipe: Int32 = 1
        _ = setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &noSigPipe, socklen_t(MemoryLayout<Int32>.size))
        let flags = fcntl(fd, F_GETFD)
        if flags >= 0 {
            _ = fcntl(fd, F_SETFD, flags | FD_CLOEXEC)
        }
    }

    private static func connectWithTimeout(
        fd: Int32,
        address: UnsafePointer<sockaddr>,
        length: socklen_t,
        timeoutSeconds: Double
    ) -> Bool {
        let origFlags = fcntl(fd, F_GETFL)
        guard origFlags >= 0 else { return false }
        _ = fcntl(fd, F_SETFL, origFlags | O_NONBLOCK)
        let rc = Darwin.connect(fd, address, length)
        if rc == 0 {
            _ = fcntl(fd, F_SETFL, origFlags)
            return true
        }
        if errno != EINPROGRESS {
            return false
        }
        var pfd = pollfd(fd: fd, events: Int16(POLLOUT), revents: 0)
        let timeoutMs = Int32(max(1, Int(timeoutSeconds * 1000)))
        var ready: Int32
        repeat {
            ready = Darwin.poll(&pfd, 1, timeoutMs)
        } while ready < 0 && errno == EINTR
        guard ready > 0 else { return false }
        var soError: Int32 = 0
        var len = socklen_t(MemoryLayout<Int32>.size)
        guard getsockopt(fd, SOL_SOCKET, SO_ERROR, &soError, &len) == 0, soError == 0 else {
            return false
        }
        _ = fcntl(fd, F_SETFL, origFlags)
        return true
    }

    private static func connectUnix(path: String, timeoutSeconds: Double) -> LocalSocket? {
        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let maxLen = MemoryLayout.size(ofValue: addr.sun_path)
        let bytes = Array(path.utf8)
        guard bytes.count < maxLen else { return nil }
        withUnsafeMutableBytes(of: &addr.sun_path) { raw in
            raw.copyBytes(from: bytes)
            raw[bytes.count] = 0
        }
        let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { return nil }
        configureCommon(fd)
        let ok = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sockPtr in
                connectWithTimeout(
                    fd: fd,
                    address: sockPtr,
                    length: socklen_t(MemoryLayout<sockaddr_un>.size),
                    timeoutSeconds: timeoutSeconds
                )
            }
        }
        if ok {
            return LocalSocket(fd: fd)
        }
        _ = Darwin.close(fd)
        return nil
    }

    private static func connectTCP(host: String, port: UInt16, timeoutSeconds: Double) -> LocalSocket? {
        var hints = addrinfo()
        hints.ai_socktype = SOCK_STREAM
        hints.ai_family = AF_UNSPEC
        var result: UnsafeMutablePointer<addrinfo>?
        let status = getaddrinfo(host, String(port), &hints, &result)
        guard status == 0, let head = result else { return nil }
        defer { freeaddrinfo(head) }

        var cursor: UnsafeMutablePointer<addrinfo>? = head
        while let info = cursor {
            let fd = Darwin.socket(info.pointee.ai_family, info.pointee.ai_socktype, info.pointee.ai_protocol)
            if fd >= 0 {
                configureCommon(fd)
                if let addr = info.pointee.ai_addr,
                   connectWithTimeout(
                       fd: fd,
                       address: addr,
                       length: info.pointee.ai_addrlen,
                       timeoutSeconds: timeoutSeconds
                   )
                {
                    return LocalSocket(fd: fd)
                }
                _ = Darwin.close(fd)
            }
            cursor = info.pointee.ai_next
        }
        return nil
    }
}

/// Parsed HTTP/1.0 response header + any already-buffered body prefix bytes.
struct HTTPResponseHead {
    let status: Int
    let bodyPrefix: Data
}

private let maxHeaderBytes = 32 * 1024
private let maxBodyBytes = 64 * 1024 * 1024

private func readHTTPResponseHead(from socket: LocalSocket) -> HTTPResponseHead? {
    var buffer = Data()
    let separator = Data("\r\n\r\n".utf8)
    let lfSeparator = Data("\n\n".utf8)
    while buffer.count < maxHeaderBytes {
        guard let chunk = socket.readChunk(maxBytes: 4096) else { return nil }
        if !chunk.bytes.isEmpty {
            buffer.append(chunk.bytes)
        }
        if let range = buffer.range(of: separator) {
            let headData = buffer[..<range.lowerBound]
            let rest = Data(buffer[range.upperBound...])
            guard let status = parseHTTPStatus(headData) else { return nil }
            return HTTPResponseHead(status: status, bodyPrefix: rest)
        }
        if let range = buffer.range(of: lfSeparator) {
            let headData = buffer[..<range.lowerBound]
            let rest = Data(buffer[range.upperBound...])
            guard let status = parseHTTPStatus(headData) else { return nil }
            return HTTPResponseHead(status: status, bodyPrefix: rest)
        }
        if chunk.eof {
            return nil
        }
    }
    return nil
}

private func parseHTTPStatus(_ headerData: Data) -> Int? {
    guard let text = String(data: headerData, encoding: .utf8) else { return nil }
    guard let firstLine = text.split(whereSeparator: { $0 == "\r" || $0 == "\n" }).first else {
        return nil
    }
    let parts = firstLine.split(separator: " ")
    guard parts.count >= 2, parts[0] == "HTTP/1.0" || parts[0] == "HTTP/1.1" else {
        return nil
    }
    return Int(parts[1])
}

/// Client for local `vapord` HTTP/1.0 APIs and Rex launch/focus orchestration.
public final class DaemonClient: @unchecked Sendable {
    public let endpoint: DaemonEndpoint
    private let tokenProvider: @Sendable () -> String?
    private let vaporBinaryProvider: @Sendable () -> String?
    private let openRexHandler: @Sendable () -> Bool

    public init(
        endpoint: DaemonEndpoint = DaemonEndpoint.parse(
            ProcessInfo.processInfo.environment["VAPOR_DAEMON_URL"] ?? defaultDaemonURLString
        ) ?? .tcp(host: "127.0.0.1", port: 7845),
        tokenProvider: @escaping @Sendable () -> String? = { readLocalDaemonToken() },
        vaporBinaryProvider: @escaping @Sendable () -> String? = { discoverVaporBinary() },
        openRexHandler: @escaping @Sendable () -> Bool = { DaemonClient.defaultOpenRex() }
    ) {
        self.endpoint = endpoint
        self.tokenProvider = tokenProvider
        self.vaporBinaryProvider = vaporBinaryProvider
        self.openRexHandler = openRexHandler
    }

    public func readToken() -> String? {
        tokenProvider()
    }

    public func vaporBinaryPath() -> String? {
        vaporBinaryProvider()
    }

    public func healthVersion() -> String? {
        guard let token = tokenProvider() else { return nil }
        guard let (status, body) = sendOneShot(method: "GET", path: "/v1/health", token: token, jsonBody: nil),
              status == 200
        else {
            return nil
        }
        struct Health: Decodable { let version: String }
        return (try? JSONDecoder().decode(Health.self, from: body))?.version
    }

    public func act(_ request: HomeRequest) -> Result<HomeReply, DaemonClientError> {
        guard let json = try? JSONEncoder().encode(request) else {
            return .failure(.decodeFailed)
        }
        let response: (Int, Data)
        switch sendAuthenticatedJSON(path: "/v1/home/act", jsonBody: json) {
        case .success(let pair):
            response = pair
        case .failure(let error):
            return .failure(error)
        }
        guard response.0 == 200 else {
            return .failure(.httpError(response.0))
        }
        guard let reply = try? JSONDecoder().decode(HomeReply.self, from: response.1) else {
            return .failure(.decodeFailed)
        }
        return .success(reply)
    }

    public func fetchFieldChecks(
        folder: String,
        id: String? = nil,
        file: String? = nil,
        history: Bool = true
    ) -> Result<FieldChecksReport, DaemonClientError> {
        let payload = FieldChecksRequestPayload(
            folder: folder,
            action: FieldChecksActionPayload(
                inspect: FieldChecksInspectPayload(id: id, file: file, history: history)
            )
        )
        guard let json = try? JSONEncoder().encode(payload) else {
            return .failure(.decodeFailed)
        }
        let response: (Int, Data)
        switch sendAuthenticatedJSON(path: "/v1/field/checks", jsonBody: json) {
        case .success(let pair):
            response = pair
        case .failure(let error):
            return .failure(error)
        }
        guard response.0 == 200 else {
            if let message = Self.decodeDaemonErrorMessage(from: response.1) {
                return .failure(.httpMessage(response.0, message))
            }
            return .failure(.httpError(response.0))
        }
        guard let report = try? JSONDecoder().decode(FieldChecksReport.self, from: response.1) else {
            return .failure(.decodeFailed)
        }
        return .success(report)
    }

    private func sendAuthenticatedJSON(path: String, jsonBody: Data) -> Result<(Int, Data), DaemonClientError> {
        guard let token = tokenProvider() else {
            return .failure(.missingToken)
        }
        guard let first = sendOneShot(method: "POST", path: path, token: token, jsonBody: jsonBody) else {
            return .failure(.connectFailed)
        }
        if first.0 == 401, let refreshed = tokenProvider(),
           let retry = sendOneShot(method: "POST", path: path, token: refreshed, jsonBody: jsonBody)
        {
            return .success(retry)
        }
        return .success(first)
    }

    private static func decodeDaemonErrorMessage(from data: Data) -> String? {
        struct ErrorEnvelope: Decodable {
            let error: String
        }
        guard let decoded = try? JSONDecoder().decode(ErrorEnvelope.self, from: data) else {
            return nil
        }
        let trimmed = decoded.error.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    /// Ensures the local daemon is reachable, then shows the Vapor screen or opens a target session/mission in Rex.
    @discardableResult
    public func openInRex(target: String? = nil) -> Result<String?, OpenRexError> {
        if !ensureDaemonRunning() {
            return .failure(OpenRexError("Vapor's daemon is not running. Run `vapor daemon start`."))
        }
        let primaryRequest: HomeRequest = {
            if let target, !target.isEmpty {
                return .open(session: target, from: nil)
            }
            return .show(from: nil, folder: nil, front: true)
        }()
        return sendOpenWithRexStart(request: primaryRequest, allowShowFallback: target != nil)
    }

    private func sendOpenWithRexStart(request: HomeRequest, allowShowFallback: Bool) -> Result<String?, OpenRexError> {
        var startedRex = false
        var allowFallback = allowShowFallback
        var deadline = Date()
        var currentRequest = request

        while true {
            switch act(currentRequest) {
            case .success(.done):
                _ = openRexHandler()
                return .success(nil)
            case .success(.shown(_, let say)):
                _ = openRexHandler()
                return .success(say)
            case .success(.refused(let why, let say)):
                if why == "gone", allowFallback {
                    allowFallback = false
                    currentRequest = .show(from: nil, folder: nil, front: true)
                    continue
                }
                if why == "rex" {
                    if !startedRex {
                        startedRex = true
                        guard openRexHandler() else {
                            return .failure(OpenRexError("Could not launch Rex. Install Rex from superlogical.com/rex."))
                        }
                        deadline = Date().addingTimeInterval(12.0)
                    } else if Date() > deadline {
                        return .failure(OpenRexError(say))
                    }
                    Thread.sleep(forTimeInterval: 0.25)
                    continue
                }
                return .failure(OpenRexError(say))
            case .success(.other):
                return .failure(OpenRexError("The daemon answered something unexpected."))
            case .failure(.missingToken), .failure(.connectFailed):
                return .failure(OpenRexError("Vapor's daemon is not running. Run `vapor daemon start`."))
            case .failure(.httpError(let status)):
                return .failure(OpenRexError("The daemon refused the request (HTTP \(status))."))
            case .failure:
                return .failure(OpenRexError("Could not reach Vapor's daemon."))
            }
        }
    }

    private func ensureDaemonRunning() -> Bool {
        if healthVersion() != nil {
            return true
        }
        guard endpoint.isDefaultManagedEndpoint, let vaporBin = vaporBinaryProvider() else {
            return false
        }
        let process = Process()
        process.executableURL = URL(fileURLWithPath: vaporBin)
        process.arguments = ["daemon", "start"]
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        var env = ProcessInfo.processInfo.environment
        for key in strippedSessionEnvKeys {
            env.removeValue(forKey: key)
        }
        process.environment = env
        do {
            try process.run()
        } catch {
            return false
        }
        let deadline = Date().addingTimeInterval(8.0)
        while Date() < deadline {
            if healthVersion() != nil {
                return true
            }
            if !process.isRunning && process.terminationStatus != 0 {
                return healthVersion() != nil
            }
            Thread.sleep(forTimeInterval: 0.15)
        }
        return healthVersion() != nil
    }

    private func sendOneShot(method: String, path: String, token: String, jsonBody: Data?) -> (Int, Data)? {
        guard let socket = LocalSocket.connect(endpoint: endpoint, timeoutSeconds: 2.0) else {
            return nil
        }
        defer { socket.close() }
        socket.setReadTimeout(seconds: 10.0)

        var head = "\(method) \(path) HTTP/1.0\r\n"
        head += "Host: \(endpoint.hostHeader)\r\n"
        head += "Authorization: Bearer \(token)\r\n"
        head += "x-vapor-process: \(ProcessInfo.processInfo.processIdentifier)\r\n"
        if let jsonBody {
            head += "Content-Type: application/json\r\n"
            head += "Content-Length: \(jsonBody.count)\r\n"
        }
        head += "\r\n"

        var payload = Data(head.utf8)
        if let jsonBody {
            payload.append(jsonBody)
        }
        guard socket.writeAll(payload) else { return nil }
        guard let responseHead = readHTTPResponseHead(from: socket) else { return nil }

        var body = responseHead.bodyPrefix
        while body.count < maxBodyBytes {
            guard let chunk = socket.readChunk(maxBytes: 8192) else { return nil }
            if !chunk.bytes.isEmpty {
                body.append(chunk.bytes)
            }
            if chunk.eof {
                break
            }
        }
        return (responseHead.status, body)
    }

    public static func defaultOpenRex() -> Bool {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/open")
        process.arguments = ["-a", "Rex"]
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
            process.waitUntilExit()
            return process.terminationStatus == 0
        } catch {
            return false
        }
    }
}

private struct FieldChecksInspectPayload: Encodable {
    let id: String?
    let file: String?
    let history: Bool

    enum CodingKeys: String, CodingKey {
        case id, file, history
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(id, forKey: .id)
        try container.encode(file, forKey: .file)
        try container.encode(history, forKey: .history)
    }
}

private struct FieldChecksActionPayload: Encodable {
    let inspect: FieldChecksInspectPayload
}

private struct FieldChecksRequestPayload: Encodable {
    let folder: String
    let action: FieldChecksActionPayload
}

/// Environment variables cleared whenever `Vapor.app` spawns `vapor` on the person's behalf.
public let strippedSessionEnvKeys: [String] = [
    "VAPOR_SESSION_ID",
    "VAPOR_SESSION_TOKEN",
    "VAPOR_SESSION_CREDENTIAL",
    "VAPOR_SESSION_LINK_CREDENTIAL",
    "VAPOR_SESSION_LINK",
    "VAPOR_SESSION_LINES",
    "VAPOR_ACCOUNT_ID",
    "VAPOR_TASK_ID",
    "VAPOR_HOME_RESTARTED",
    "REX_BLOCK",
    "REX_SESSION",
    "REX_SERVER",
    "REX_WINDOW",
    "OSC7577_TOKEN",
    "TMUX",
    "STY",
    "NO_COLOR",
]

// Each connection starts with a full snapshot. Keep the last good state on a
// disconnect, but never use it as the base for a new connection's first delta.
struct HomeFeedStream {
    private var fragment = Data()
    private let newline = Data([0x0A])
    private let limit: Int
    private(set) var receivedSnapshot = false
    var awaitingFrame: Bool { !receivedSnapshot || !fragment.isEmpty }

    init(limit: Int = maxBodyBytes) {
        self.limit = limit
    }

    // Scan only new bytes, even when a snapshot spans thousands of reads.
    // A bad frame can contain the only update for a question. Reopen the feed
    // immediately instead of waiting for another change to reveal a gap.
    mutating func receive(
        _ bytes: Data, state: inout HomeFeedState, decoder: JSONDecoder,
        publish: (HomeFeedState) -> Void
    ) -> Bool {
        var start = bytes.startIndex
        while start < bytes.endIndex {
            let end = bytes.range(of: newline, in: start..<bytes.endIndex)?.lowerBound
            let piece = bytes[start..<(end ?? bytes.endIndex)]
            guard piece.count <= limit - fragment.count else { return false }
            fragment.append(piece)
            guard let end else { break }
            start = bytes.index(after: end)
            if fragment.isEmpty { continue }
            guard let event = try? decoder.decode(HomeEvent.self, from: fragment) else { return false }
            fragment = Data()
            switch event {
            case .all:
                guard state.apply(event) else { return false }
                receivedSnapshot = true
            case .change(let change):
                guard receivedSnapshot, state.apply(event) else { return false }
                // Consume every version, but avoid waking the main thread for
                // unrelated activity, text, and usage changes.
                if change.needs == nil && change.rex == nil && change.missions == nil
                    && change.work == nil && change.workStatus == nil { continue }
            }
            publish(state)
        }
        return true
    }
}

/// Persistent background subscriber to `GET /v1/home/feed` using `homeWireFormat` (NDJSON).
public final class HomeFeedWatcher: @unchecked Sendable {
    private let client: DaemonClient
    private let queue = DispatchQueue(label: "town.vapor.app.home-feed", qos: .utility)
    private let lock = NSLock()
    private var running = false
    private var activeSocket: LocalSocket?
    private let onStateChange: @Sendable (HomeFeedState, DaemonConnectionState) -> Void

    public init(
        client: DaemonClient,
        onStateChange: @escaping @Sendable (HomeFeedState, DaemonConnectionState) -> Void
    ) {
        self.client = client
        self.onStateChange = onStateChange
    }

    deinit {
        stop()
    }

    public func start() {
        lock.lock()
        guard !running else {
            lock.unlock()
            return
        }
        running = true
        lock.unlock()

        queue.async { [weak self] in
            self?.runLoop()
        }
    }

    public func stop() {
        lock.lock()
        running = false
        let sock = activeSocket
        lock.unlock()
        // Only shutdown here; `streamOnce`'s `defer` closes the descriptor on its owning queue.
        sock?.cancel()
    }

    private func isRunning() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return running
    }

    private func installActiveSocket(_ socket: LocalSocket) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard running else { return false }
        activeSocket = socket
        return true
    }

    private func clearActiveSocket(_ socket: LocalSocket) {
        lock.lock()
        if activeSocket === socket {
            activeSocket = nil
        }
        lock.unlock()
    }

    private func runLoop() {
        var backoff: TimeInterval = 0.25
        var state = HomeFeedState()
        let decoder = JSONDecoder()

        // Keep the last diagnosis and its action visible until the retry has a result.
        guard isRunning() else { return }
        onStateChange(state, .connecting)
        while isRunning() {
            let result = streamOnce(state: &state, decoder: decoder)
            if !isRunning() {
                break
            }
            // [work.request] References belong to the connection that supplied them.
            state.work = []
            state.workStatus = .current
            switch result {
            case .receivedData:
                backoff = 0.25
                onStateChange(state, .offline("Reconnecting to Vapor."))
            case .offline(let reason):
                onStateChange(state, .offline(reason))
            case .rejected(let reason):
                // Neither a missing route nor an incompatible feed can supply a current badge.
                state = HomeFeedState()
                onStateChange(state, reason)
                backoff = min(max(backoff, 5.0), 15.0)
            case .authRefused:
                onStateChange(state, .authRefused)
                backoff = min(max(backoff, 2.0), 10.0)
            }
            sleepInterruptibly(seconds: backoff)
            backoff = min(backoff * 2.0, 5.0)
        }
    }

    private enum StreamOutcome {
        case receivedData
        case offline(String)
        case rejected(DaemonConnectionState)
        case authRefused
    }

    private func streamOnce(state: inout HomeFeedState, decoder: JSONDecoder) -> StreamOutcome {
        guard let token = client.readToken() else {
            return .offline("Daemon is not running.")
        }
        guard let socket = LocalSocket.connect(endpoint: client.endpoint, timeoutSeconds: 2.0) else {
            return .offline("Daemon is not running.")
        }
        defer {
            clearActiveSocket(socket)
            socket.close()
        }
        guard installActiveSocket(socket) else {
            return .offline("Stopped.")
        }

        // Bound the HTTP response header read so a stalled handshake never hangs `stop()`.
        socket.setReadTimeout(seconds: 10.0)

        let requestText =
            "GET /v1/home/feed?format=\(homeWireFormat) HTTP/1.0\r\n" +
            "Host: \(client.endpoint.hostHeader)\r\n" +
            "Authorization: Bearer \(token)\r\n" +
            "x-vapor-process: \(ProcessInfo.processInfo.processIdentifier)\r\n\r\n"
        guard socket.writeAll(Data(requestText.utf8)) else {
            return .offline("Lost connection to Vapor.")
        }

        guard let head = readHTTPResponseHead(from: socket) else {
            return .offline("Lost connection to Vapor.")
        }
        switch head.status {
        case 200:
            break
        case 404:
            return .rejected(.offline("Notifications unavailable. Retrying."))
        case 426:
            return .rejected(.formatMismatch)
        case 401, 403:
            return .authRefused
        default:
            return .offline("Daemon error (HTTP \(head.status)).")
        }

        // Keep the handshake timeout through the first snapshot. A feed can
        // stay quiet between frames, but a partial question must finish.
        var timed = true
        var stream = HomeFeedStream()
        func receive(_ bytes: Data) -> Bool {
            stream.receive(bytes, state: &state, decoder: decoder) { snapshot in
                onStateChange(snapshot, .connected(rex: snapshot.rex))
            }
        }

        guard receive(head.bodyPrefix) else { return .offline("Feed out of sync.") }
        while isRunning() {
            if timed != stream.awaitingFrame {
                timed = stream.awaitingFrame
                socket.setReadTimeout(seconds: timed ? 10 : 0)
            }
            guard let chunk = socket.readChunk(maxBytes: 8192) else { break }
            guard receive(chunk.bytes) else { return .offline("Feed out of sync.") }
            if chunk.eof { break }
        }
        return stream.receivedSnapshot ? .receivedData : .offline("Lost connection to Vapor.")
    }

    private func sleepInterruptibly(seconds: TimeInterval) {
        let deadline = Date().addingTimeInterval(seconds)
        while isRunning(), Date() < deadline {
            Thread.sleep(forTimeInterval: min(0.1, max(0.01, deadline.timeIntervalSinceNow)))
        }
    }
}
