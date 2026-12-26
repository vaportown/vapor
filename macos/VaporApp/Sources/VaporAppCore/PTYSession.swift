// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Darwin
import Foundation

public enum PTYSessionError: Error, Equatable {
    case openPTYFailed(Int32)
    case spawnFailed(Int32)
}

/// Manages a child process (`vapor --here`) attached to a POSIX PTY via `posix_spawn`.
///
/// Uses `POSIX_SPAWN_SETSID` + `FD_CLOEXEC` (no `fork()` in multithreaded Swift), acquires a
/// controlling terminal via the slave device path, coordinates `waitpid` and `kill` under one
/// lock to prevent PID reuse, and closes the master descriptor only after read/write queues drain.
public final class PTYSession: @unchecked Sendable {
    private let lock = NSLock()
    private let readQueue = DispatchQueue(label: "town.vapor.app.pty.read", qos: .userInteractive)
    private let writeQueue = DispatchQueue(label: "town.vapor.app.pty.write", qos: .userInteractive)
    private let waitQueue = DispatchQueue(label: "town.vapor.app.pty.wait", qos: .utility)

    private var masterFD: Int32 = -1
    private var childPID: pid_t = -1
    private var readSource: DispatchSourceRead?
    private var processSource: DispatchSourceProcess?
    private var killEscalationWork: DispatchWorkItem?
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

        let slavePath = ptsname(master).map { String(cString: $0) }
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
                slaveFD: slave,
                slavePath: slavePath
            )
        } catch {
            _ = Darwin.close(slave)
            _ = Darwin.close(master)
            throw error
        }

        _ = Darwin.close(slave)
        self.masterFD = master
        self.childPID = pid

        startProcessMonitor()
        if autoStart {
            start()
        }
    }

    deinit {
        stop(waitForExit: false)
    }

    public var pid: pid_t {
        lock.lock()
        defer { lock.unlock() }
        return childPID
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
        source.setEventHandler { [weak self] in
            self?.drainMasterFD()
        }
        // Close `fd` only after kqueue unregisters it on `readQueue` and any in-flight write on
        // `writeQueue` finishes, preventing FD reuse races.
        let wQueue = writeQueue
        source.setCancelHandler {
            wQueue.async {
                _ = Darwin.close(fd)
            }
        }
        lock.unlock()

        source.resume()
    }

    public func write(_ data: Data) {
        guard !data.isEmpty else { return }
        writeQueue.async { [weak self] in
            self?.writeSync(data)
        }
    }

    public func resize(cols: UInt16, rows: UInt16, widthPx: UInt16, heightPx: UInt16) {
        lock.lock()
        defer { lock.unlock() }
        guard masterFD >= 0 else { return }

        var ws = winsize(
            ws_row: max(1, rows),
            ws_col: max(1, cols),
            ws_xpixel: widthPx,
            ws_ypixel: heightPx
        )
        _ = ioctl(masterFD, TIOCSWINSZ, &ws)
        if !reaped && childPID > 0 {
            _ = Darwin.kill(-childPID, SIGWINCH)
        }
    }

    /// Stops the child (`SIGHUP` to its process group, escalating to `SIGKILL` after 400 ms)
    /// and schedules safe closure of the PTY master descriptor.
    public func stop(waitForExit: Bool = false) {
        var shouldWait = false

        lock.lock()
        if !stopped {
            stopped = true
            closeMasterFDLocked()
            if !reaped && childPID > 0 {
                _ = Darwin.kill(-childPID, SIGHUP)
                if !waitForExit {
                    // Retain `self` in the escalation item until the process exits or SIGKILL runs
                    // so `deinit`/teardown never orphans a SIGHUP-ignoring child.
                    let work = DispatchWorkItem { [self] in
                        self.escalateKill()
                    }
                    killEscalationWork = work
                    waitQueue.asyncAfter(deadline: .now() + 0.4, execute: work)
                }
            }
        }
        shouldWait = waitForExit && !reaped
        lock.unlock()

        if shouldWait {
            if !waitUntilReaped(timeoutSeconds: 0.4) {
                escalateKill()
                _ = waitUntilReaped(timeoutSeconds: 1.0)
            }
        }
    }

    // MARK: - Internal I/O & Reaping

    private func escalateKill() {
        lock.lock()
        killEscalationWork = nil
        if !reaped && childPID > 0 {
            _ = Darwin.kill(-childPID, SIGKILL)
        }
        lock.unlock()
    }

    private func closeMasterFDLocked() {
        let fd = masterFD
        guard fd >= 0 else { return }
        masterFD = -1
        if let source = readSource {
            readSource = nil
            source.cancel()
        } else {
            // `start()` was never called, so no read source owns `fd`.
            writeQueue.async {
                _ = Darwin.close(fd)
            }
        }
    }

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
                lock.lock()
                closeMasterFDLocked()
                lock.unlock()
                break
            } else if errno == EAGAIN || errno == EWOULDBLOCK {
                break
            } else if errno == EINTR {
                continue
            } else {
                lock.lock()
                closeMasterFDLocked()
                lock.unlock()
                break
            }
        }

        if !aggregated.isEmpty {
            onOutput(aggregated)
        }
    }

    private func writeSync(_ data: Data) {
        // Because `Darwin.close(fd)` is dispatched onto `writeQueue`, `fd` remains valid for the
        // duration of this synchronous closure on `writeQueue`.
        lock.lock()
        let fd = masterFD
        lock.unlock()
        guard fd >= 0 else { return }

        data.withUnsafeBytes { raw in
            guard let base = raw.baseAddress else { return }
            var offset = 0
            let total = raw.count
            while offset < total {
                lock.lock()
                let stillOpen = (masterFD == fd)
                lock.unlock()
                guard stillOpen else { return }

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

    private func startProcessMonitor() {
        lock.lock()
        let pid = childPID
        guard pid > 0 else {
            lock.unlock()
            return
        }
        let source = DispatchSource.makeProcessSource(
            identifier: pid,
            eventMask: .exit,
            queue: waitQueue
        )
        processSource = source
        source.setEventHandler { [weak self] in
            self?.reapIfExited()
        }
        lock.unlock()

        source.resume()
        // Handle the edge case where the child exited before the kqueue filter attached.
        waitQueue.async { [weak self] in
            self?.reapIfExited()
        }
    }

    @discardableResult
    private func reapIfExited() -> Bool {
        var exitCodeToReport: Int32?

        lock.lock()
        if reaped {
            lock.unlock()
            return true
        }
        let pid = childPID
        guard pid > 0 else {
            reaped = true
            lock.unlock()
            return true
        }

        var status: Int32 = 0
        var rc: pid_t
        repeat {
            rc = Darwin.waitpid(pid, &status, WNOHANG)
        } while rc == -1 && errno == EINTR

        if rc == pid || (rc == -1 && errno == ECHILD) {
            reaped = true
            childPID = -1
            let pSource = processSource
            processSource = nil
            killEscalationWork?.cancel()
            killEscalationWork = nil
            closeMasterFDLocked()
            let wasStopped = stopped
            if !wasStopped {
                if (status & 0x7F) == 0 {
                    exitCodeToReport = (status >> 8) & 0xFF
                } else {
                    exitCodeToReport = 128 + (status & 0x7F)
                }
            }
            lock.unlock()
            pSource?.cancel()
            if let exitCodeToReport {
                onExit(exitCodeToReport)
            }
            return true
        }

        lock.unlock()
        return false
    }

    @discardableResult
    private func waitUntilReaped(timeoutSeconds: Double) -> Bool {
        let deadline = Date().addingTimeInterval(timeoutSeconds)
        while Date() < deadline {
            if reapIfExited() {
                return true
            }
            Thread.sleep(forTimeInterval: 0.01)
        }
        return reapIfExited()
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
        slaveFD: Int32,
        slavePath: String?
    ) throws -> pid_t {
        var fileActions: posix_spawn_file_actions_t?
        posix_spawn_file_actions_init(&fileActions)
        defer { posix_spawn_file_actions_destroy(&fileActions) }

        // Opening the slave device without O_NOCTTY after POSIX_SPAWN_SETSID makes it the
        // child's controlling terminal (/dev/tty), so external editors work inside `vapor --here`.
        if let slavePath, !slavePath.isEmpty {
            slavePath.withCString { cPath in
                _ = posix_spawn_file_actions_addopen(&fileActions, STDIN_FILENO, cPath, O_RDWR, 0)
            }
            posix_spawn_file_actions_adddup2(&fileActions, STDIN_FILENO, STDOUT_FILENO)
            posix_spawn_file_actions_adddup2(&fileActions, STDIN_FILENO, STDERR_FILENO)
        } else {
            posix_spawn_file_actions_adddup2(&fileActions, slaveFD, STDIN_FILENO)
            posix_spawn_file_actions_adddup2(&fileActions, slaveFD, STDOUT_FILENO)
            posix_spawn_file_actions_adddup2(&fileActions, slaveFD, STDERR_FILENO)
        }
        if let workingDirectory, !workingDirectory.isEmpty {
            workingDirectory.withCString { cdir in
                _ = posix_spawn_file_actions_addchdir_np(&fileActions, cdir)
            }
        }

        var attr: posix_spawnattr_t?
        posix_spawnattr_init(&attr)
        defer { posix_spawnattr_destroy(&attr) }

        // Put the child in its own session and process group so resize and teardown signals target it.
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
