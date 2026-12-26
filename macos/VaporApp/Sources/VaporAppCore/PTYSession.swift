// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Darwin
import Foundation

public enum PTYSessionError: Error, Equatable {
    case openPTYFailed(Int32)
    case spawnFailed(Int32)
}

/// Manages a child process (`vapor --here`) attached to a real POSIX PTY via `posix_spawn`.
///
/// Uses `POSIX_SPAWN_SETSID` + `FD_CLOEXEC` (never `fork()` in multithreaded Swift), delivers
/// `SIGWINCH` on resize, and reaps the child cleanly on teardown so no zombie processes linger.
public final class PTYSession: @unchecked Sendable {
    private let lock = NSLock()
    private let readQueue = DispatchQueue(label: "town.vapor.app.pty.read", qos: .userInteractive)
    private let writeQueue = DispatchQueue(label: "town.vapor.app.pty.write", qos: .userInteractive)
    private let waitQueue = DispatchQueue(label: "town.vapor.app.pty.wait", qos: .utility)

    private var masterFD: Int32 = -1
    private var childPID: pid_t = -1
    private var readSource: DispatchSourceRead?
    private var readingStarted = false
    private var reaped = false
    private var stopped = false

    private let onOutput: (Data) -> Void
    private let onExit: (Int32) -> Void

    public init(
        executablePath: String,
        arguments: [String],
        environment: [String: String]? = nil,
        workingDirectory: String? = nil,
        cols: UInt16 = 80,
        rows: UInt16 = 24,
        widthPx: UInt16 = 1280,
        heightPx: UInt16 = 816,
        autoStart: Bool = true,
        onOutput: @escaping (Data) -> Void,
        onExit: @escaping (Int32) -> Void
    ) throws {
        self.onOutput = onOutput
        self.onExit = onExit

        var ws = winsize(
            ws_row: max(1, rows),
            ws_col: max(1, cols),
            ws_xpixel: widthPx,
            ws_ypixel: heightPx
        )
        var master: Int32 = -1
        var slave: Int32 = -1
        guard openpty(&master, &slave, nil, nil, &ws) == 0 else {
            throw PTYSessionError.openPTYFailed(errno)
        }
        setCloseOnExec(master)
        setCloseOnExec(slave)

        let masterFlags = fcntl(master, F_GETFL)
        if masterFlags >= 0 {
            _ = fcntl(master, F_SETFL, masterFlags | O_NONBLOCK)
        }

        let resolvedEnv = Self.buildChildEnvironment(overrides: environment)
        let pid: pid_t
        do {
            pid = try Self.spawnChild(
                executablePath: executablePath,
                arguments: arguments,
                environment: resolvedEnv,
                workingDirectory: workingDirectory,
                slaveFD: slave
            )
        } catch {
            _ = Darwin.close(slave)
            _ = Darwin.close(master)
            throw error
        }

        _ = Darwin.close(slave)
        self.masterFD = master
        self.childPID = pid

        startReaper()
        if autoStart {
            start()
        }
    }

    /// Begins streaming PTY output to `onOutput`. Call after wiring `onWritePTY` back to this session
    /// when created with `autoStart: false` so initial terminal capability queries are never dropped.
    public func start() {
        lock.lock()
        guard !readingStarted, !stopped, masterFD >= 0 else {
            lock.unlock()
            return
        }
        readingStarted = true
        let fd = masterFD
        let source = DispatchSource.makeReadSource(fileDescriptor: fd, queue: readQueue)
        readSource = source
        lock.unlock()

        source.setEventHandler { [weak self] in
            self?.drainMasterFD()
        }
        source.resume()
    }

    deinit {
        stop(waitForExit: false)
    }

    public var pid: pid_t {
        lock.lock()
        defer { lock.unlock() }
        return childPID
    }

    public func write(_ data: Data) {
        guard !data.isEmpty else { return }
        writeQueue.async { [weak self] in
            self?.writeSync(data)
        }
    }

    public func resize(cols: UInt16, rows: UInt16, widthPx: UInt16, heightPx: UInt16) {
        lock.lock()
        let fd = masterFD
        let pid = childPID
        lock.unlock()
        guard fd >= 0 else { return }

        var ws = winsize(
            ws_row: max(1, rows),
            ws_col: max(1, cols),
            ws_xpixel: widthPx,
            ws_ypixel: heightPx
        )
        _ = ioctl(fd, TIOCSWINSZ, &ws)
        if pid > 0 {
            _ = Darwin.kill(-pid, SIGWINCH)
        }
    }

    /// Stops the child cleanly (`SIGHUP` to its process group, escalating to `SIGKILL` after 400 ms)
    /// and closes the PTY master descriptor.
    public func stop(waitForExit: Bool = false) {
        lock.lock()
        if stopped {
            lock.unlock()
            if waitForExit {
                waitUntilReaped(timeoutSeconds: 1.0)
            }
            return
        }
        stopped = true
        let source = readSource
        readSource = nil
        let fd = masterFD
        masterFD = -1
        let pid = childPID
        lock.unlock()

        source?.cancel()
        if fd >= 0 {
            _ = Darwin.close(fd)
        }

        if pid > 0 {
            _ = Darwin.kill(-pid, SIGHUP)
            if waitForExit {
                if !waitUntilReaped(timeoutSeconds: 0.4) {
                    _ = Darwin.kill(-pid, SIGKILL)
                    _ = waitUntilReaped(timeoutSeconds: 1.0)
                }
            } else {
                waitQueue.asyncAfter(deadline: .now() + 0.4) { [weak self] in
                    guard let self else { return }
                    self.lock.lock()
                    let stillAlive = !self.reaped && self.childPID > 0
                    let target = self.childPID
                    self.lock.unlock()
                    if stillAlive {
                        _ = Darwin.kill(-target, SIGKILL)
                    }
                }
            }
        }
    }

    // MARK: - Internal I/O & Reaping

    private func drainMasterFD() {
        var buffer = [UInt8](repeating: 0, count: 16_384)
        var aggregated = Data()

        while true {
            lock.lock()
            let fd = masterFD
            lock.unlock()
            guard fd >= 0 else { break }

            let n = Darwin.read(fd, &buffer, buffer.count)
            if n > 0 {
                aggregated.append(buffer, count: n)
                if aggregated.count >= 65_536 {
                    break
                }
            } else if n == 0 {
                closeMasterOnEOF()
                break
            } else if errno == EAGAIN || errno == EWOULDBLOCK {
                break
            } else if errno == EINTR {
                continue
            } else {
                closeMasterOnEOF()
                break
            }
        }

        if !aggregated.isEmpty {
            onOutput(aggregated)
        }
    }

    private func closeMasterOnEOF() {
        lock.lock()
        let source = readSource
        readSource = nil
        let fd = masterFD
        masterFD = -1
        lock.unlock()

        source?.cancel()
        if fd >= 0 {
            _ = Darwin.close(fd)
        }
    }

    private func writeSync(_ data: Data) {
        data.withUnsafeBytes { raw in
            guard let base = raw.baseAddress else { return }
            var offset = 0
            let total = raw.count
            while offset < total {
                lock.lock()
                let fd = masterFD
                lock.unlock()
                guard fd >= 0 else { return }

                let written = Darwin.write(fd, base.advanced(by: offset), total - offset)
                if written > 0 {
                    offset += written
                } else if written < 0 && errno == EINTR {
                    continue
                } else if written < 0 && (errno == EAGAIN || errno == EWOULDBLOCK) {
                    var pfd = pollfd(fd: fd, events: Int16(POLLOUT), revents: 0)
                    let ready = Darwin.poll(&pfd, 1, 250)
                    if ready <= 0 {
                        return
                    }
                } else {
                    return
                }
            }
        }
    }

    private func startReaper() {
        waitQueue.async { [weak self] in
            guard let self else { return }
            self.lock.lock()
            let pid = self.childPID
            self.lock.unlock()
            guard pid > 0 else { return }

            var status: Int32 = 0
            while true {
                let rc = Darwin.waitpid(pid, &status, 0)
                if rc == -1 && errno == EINTR {
                    continue
                }
                break
            }

            let exitCode: Int32
            if (status & 0x7F) == 0 {
                exitCode = (status >> 8) & 0xFF
            } else {
                exitCode = 128 + (status & 0x7F)
            }

            self.lock.lock()
            self.reaped = true
            let wasStopped = self.stopped
            self.lock.unlock()

            self.closeMasterOnEOF()
            if !wasStopped {
                self.onExit(exitCode)
            }
        }
    }

    @discardableResult
    private func waitUntilReaped(timeoutSeconds: Double) -> Bool {
        let deadline = Date().addingTimeInterval(timeoutSeconds)
        while Date() < deadline {
            lock.lock()
            let done = reaped
            lock.unlock()
            if done {
                return true
            }
            Thread.sleep(forTimeInterval: 0.01)
        }
        lock.lock()
        let done = reaped
        lock.unlock()
        return done
    }

    // MARK: - Spawning

    public static func buildChildEnvironment(overrides: [String: String]? = nil) -> [String: String] {
        var env = ProcessInfo.processInfo.environment
        for key in strippedSessionEnvKeys {
            env.removeValue(forKey: key)
        }
        env["TERM"] = "xterm-256color"
        env["COLORTERM"] = "truecolor"
        env["TERM_PROGRAM"] = "vapor-app"
        if env["LANG"]?.localizedCaseInsensitiveContains("UTF-8") != true {
            env["LANG"] = "en_US.UTF-8"
        }
        if let overrides {
            for (k, v) in overrides {
                env[k] = v
            }
        }
        return env
    }

    private static func spawnChild(
        executablePath: String,
        arguments: [String],
        environment: [String: String],
        workingDirectory: String?,
        slaveFD: Int32
    ) throws -> pid_t {
        var fileActions: posix_spawn_file_actions_t?
        posix_spawn_file_actions_init(&fileActions)
        defer { posix_spawn_file_actions_destroy(&fileActions) }

        posix_spawn_file_actions_adddup2(&fileActions, slaveFD, STDIN_FILENO)
        posix_spawn_file_actions_adddup2(&fileActions, slaveFD, STDOUT_FILENO)
        posix_spawn_file_actions_adddup2(&fileActions, slaveFD, STDERR_FILENO)
        if let workingDirectory, !workingDirectory.isEmpty {
            workingDirectory.withCString { cdir in
                _ = posix_spawn_file_actions_addchdir_np(&fileActions, cdir)
            }
        }

        var attr: posix_spawnattr_t?
        posix_spawnattr_init(&attr)
        defer { posix_spawnattr_destroy(&attr) }

        // Put the child in its own session and process group so resize/cleanup signals target it cleanly.
        let flags = Int16(POSIX_SPAWN_SETSID | POSIX_SPAWN_SETSIGDEF)
        posix_spawnattr_setflags(&attr, flags)
        var defaultSignals = sigset_t()
        sigfillset(&defaultSignals)
        posix_spawnattr_setsigdefault(&attr, &defaultSignals)

        let argvStrings = [executablePath] + arguments
        let envStrings = environment.map { "\($0.key)=\($0.value)" }

        let cArgv = argvStrings.map { strdup($0) } + [nil]
        let cEnvp = envStrings.map { strdup($0) } + [nil]
        defer {
            for ptr in cArgv { free(ptr) }
            for ptr in cEnvp { free(ptr) }
        }

        var childPID: pid_t = -1
        let rc = executablePath.withCString { cExec in
            cArgv.withUnsafeBufferPointer { argvBuf in
                cEnvp.withUnsafeBufferPointer { envpBuf in
                    posix_spawn(
                        &childPID,
                        cExec,
                        &fileActions,
                        &attr,
                        argvBuf.baseAddress,
                        envpBuf.baseAddress
                    )
                }
            }
        }
        guard rc == 0 else {
            throw PTYSessionError.spawnFailed(rc)
        }
        return childPID
    }
}

private func setCloseOnExec(_ fd: Int32) {
    let flags = fcntl(fd, F_GETFD)
    if flags >= 0 {
        _ = fcntl(fd, F_SETFD, flags | FD_CLOEXEC)
    }
}
