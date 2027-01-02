// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import Darwin
import Foundation

public enum PTYSessionError: Error, Equatable {
    case openPTYFailed(Int32)
    case spawnFailed(Int32)
}

/// Coordinates child process monitoring, signaling, and reaping independently of `PTYSession`
/// so `PTYSession.deinit` never resurrects `self` and async `SIGKILL` escalation always reaps
/// the child after `PTYSession` is dropped.
private final class ProcessReaper: @unchecked Sendable {
    private let lock = NSLock()
    private let waitQueue = DispatchQueue(label: "town.vapor.app.pty.wait", qos: .utility)

    private var childPID: pid_t
    private var reaped = false
    private var stopped = false
    private var processSource: DispatchSourceProcess?
    private var killEscalationWork: DispatchWorkItem?
    private var onExit: ((Int32) -> Void)?
    private var onReaped: (() -> Void)?

    init(
        pid: pid_t,
        onExit: @escaping (Int32) -> Void
    ) {
        self.childPID = pid
        self.onExit = onExit
    }

    var pid: pid_t {
        lock.lock()
        defer { lock.unlock() }
        return childPID
    }

    func start(onReaped: @escaping () -> Void) {
        lock.lock()
        let pid = childPID
        guard pid > 0, !reaped, processSource == nil else {
            lock.unlock()
            return
        }
        self.onReaped = onReaped
        let source = DispatchSource.makeProcessSource(
            identifier: pid,
            eventMask: .exit,
            queue: waitQueue
        )
        processSource = source
        // Retain `self` until `reapIfExited()` collects the child and cancels `source`.
        source.setEventHandler { [self] in
            self.reapIfExited()
        }
        lock.unlock()

        source.resume()
        // Handle the case where the child exited before the kqueue filter attached.
        waitQueue.async { [self] in
            self.reapIfExited()
        }
    }

    func signalWindowChange() {
        lock.lock()
        if !reaped && childPID > 0 {
            _ = Darwin.kill(-childPID, SIGWINCH)
        }
        lock.unlock()
    }

    func stop(waitForExit: Bool) {
        var shouldWait = false

        lock.lock()
        if !stopped {
            stopped = true
            onExit = nil
            onReaped = nil
            if !reaped && childPID > 0 {
                _ = Darwin.kill(-childPID, SIGHUP)
                if !waitForExit {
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

    private func escalateKill() {
        lock.lock()
        killEscalationWork = nil
        if !reaped && childPID > 0 {
            _ = Darwin.kill(-childPID, SIGKILL)
        }
        lock.unlock()
    }

    @discardableResult
    private func reapIfExited() -> Bool {
        var exitCodeToReport: Int32?
        var exitCallback: ((Int32) -> Void)?
        var reapedCallback: (() -> Void)?

        lock.lock()
        if reaped {
            lock.unlock()
            return true
        }
        let pid = childPID
        guard pid > 0 else {
            reaped = true
            let pSource = processSource
            processSource = nil
            killEscalationWork?.cancel()
            killEscalationWork = nil
            onExit = nil
            onReaped = nil
            lock.unlock()
            pSource?.setEventHandler(handler: nil)
            pSource?.cancel()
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
            if !stopped {
                if (status & 0x7F) == 0 {
                    exitCodeToReport = (status >> 8) & 0xFF
                } else {
                    exitCodeToReport = 128 + (status & 0x7F)
                }
                exitCallback = onExit
                reapedCallback = onReaped
            }
            onExit = nil
            onReaped = nil
            lock.unlock()

            pSource?.setEventHandler(handler: nil)
            pSource?.cancel()
            reapedCallback?()
            if let exitCodeToReport {
                exitCallback?(exitCodeToReport)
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
}

/// Manages a child process (`vapor --here`) attached to a POSIX PTY via `posix_spawn`.
///
/// Uses `POSIX_SPAWN_SETSID` + `FD_CLOEXEC` (no `fork()` in multithreaded Swift), acquires a
/// controlling terminal via the slave device path, coordinates `waitpid` and `kill` under one
/// lock to prevent PID reuse, and closes the master descriptor only after read/write queues drain.
public final class PTYSession: @unchecked Sendable {
    // The --here child reserves descriptor 63 for this pipe, outside the PTY.
    // A change while an editor is open must never be typed into the editor.
    private struct MotionPipe {
        let reader: FileHandle
        let writer: FileHandle
        let identity: String

        init?() {
            var pair = [Int32](repeating: -1, count: 2)
            guard Darwin.pipe(&pair) == 0 else { return nil }
            let reader = FileHandle(fileDescriptor: pair[0], closeOnDealloc: true)
            let writer = FileHandle(fileDescriptor: pair[1], closeOnDealloc: true)
            var metadata = stat()
            guard fcntl(pair[0], F_SETFD, FD_CLOEXEC) == 0,
                  fcntl(pair[1], F_SETFD, FD_CLOEXEC) == 0,
                  fcntl(pair[0], F_SETFL, O_NONBLOCK) == 0,
                  fcntl(pair[1], F_SETFL, O_NONBLOCK) == 0,
                  fcntl(pair[1], F_SETNOSIGPIPE, 1) == 0,
                  fstat(pair[0], &metadata) == 0 else { return nil }
            self.reader = reader
            self.writer = writer
            identity = "\(metadata.st_dev):\(metadata.st_ino)"
        }
    }

    private let lock = NSLock()
    private let readQueue = DispatchQueue(label: "town.vapor.app.pty.read", qos: .userInteractive)
    private let writeQueue = DispatchQueue(label: "town.vapor.app.pty.write", qos: .userInteractive)

    private var masterFD: Int32 = -1
    private var readSource: DispatchSourceRead?
    private var readingStarted = false
    private var closed = false
    private let reaper: ProcessReaper
    private let desktop: DesktopChannel?
    private let motionWriter: FileHandle?
    private var reduced: Bool?

    private let onOutput: (Data) -> Void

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
        reduceMotion: Bool? = nil,
        onDesktop: ((Data?) -> Void)? = nil,
        onOutput: @escaping (Data) -> Void,
        onExit: @escaping (Int32) -> Void
    ) throws {
        self.onOutput = onOutput

        var ws = winsize(
            ws_row: max(1, rows),
            ws_col: max(1, cols),
            ws_xpixel: widthPx,
            ws_ypixel: heightPx
        )
        var master: Int32 = -1
        var slave: Int32 = -1
        var nameBuf = [CChar](repeating: 0, count: Int(PATH_MAX))
        guard openpty(&master, &slave, &nameBuf, nil, &ws) == 0 else {
            throw PTYSessionError.openPTYFailed(errno)
        }
        setCloseOnExec(master)
        setCloseOnExec(slave)

        let slavePath = nameBuf[0] != 0 ? String(cString: nameBuf) : nil
        let masterFlags = fcntl(master, F_GETFL)
        if masterFlags >= 0 {
            _ = fcntl(master, F_SETFL, masterFlags | O_NONBLOCK)
        }

        var resolvedEnv = Self.buildChildEnvironment(overrides: environment)
        var motion: MotionPipe?
        if let reduceMotion {
            resolvedEnv["VAPOR_DESKTOP_REDUCE_MOTION"] = reduceMotion ? "1" : "0"
            if (resolvedEnv["VAPOR_REDUCE_MOTION"] ?? "").isEmpty {
                motion = MotionPipe()
            }
        }
        defer { try? motion?.reader.close() }
        desktop = onDesktop == nil ? nil : DesktopChannel()
        motionWriter = motion?.writer
        reduced = reduceMotion
        let pid: pid_t
        do {
            pid = try Self.spawnChild(
                executablePath: executablePath,
                arguments: arguments,
                environment: resolvedEnv,
                motion: motion,
                desktop: desktop,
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
        if let onDesktop { desktop?.read(onDesktop) }
        self.masterFD = master
        self.reaper = ProcessReaper(pid: pid, onExit: onExit)

        reaper.start { [weak self] in
            self?.closeMasterFD()
        }
        if autoStart {
            start()
        }
    }

    deinit {
        closeMasterFD()
        reaper.stop(waitForExit: false)
    }

    public var pid: pid_t {
        reaper.pid
    }

    /// Begins streaming PTY output to `onOutput`. Call after wiring `onWritePTY` back to this session
    /// when created with `autoStart: false` so initial terminal capability queries are never dropped.
    public func start() {
        lock.lock()
        guard !readingStarted, !closed, masterFD >= 0 else {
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

    func sendDesktop(_ packet: Data) { desktop?.send(packet) }

    public func write(_ data: Data) {
        guard !data.isEmpty else { return }
        writeQueue.async { [weak self] in
            self?.writeSync(data)
        }
    }

    func reduceMotion(_ reduce: Bool) {
        lock.lock()
        defer { lock.unlock() }
        guard let motionWriter, !closed, reduced != reduce else { return }
        var byte = UInt8(ascii: reduce ? "1" : "0")
        if Darwin.write(motionWriter.fileDescriptor, &byte, 1) == 1 {
            reduced = reduce
        }
    }

    public func resize(cols: UInt16, rows: UInt16, widthPx: UInt16, heightPx: UInt16) {
        lock.lock()
        let fd = masterFD
        if fd >= 0 {
            var ws = winsize(
                ws_row: max(1, rows),
                ws_col: max(1, cols),
                ws_xpixel: widthPx,
                ws_ypixel: heightPx
            )
            _ = ioctl(fd, TIOCSWINSZ, &ws)
        }
        lock.unlock()

        if fd >= 0 {
            reaper.signalWindowChange()
        }
    }

    /// Stops the child (`SIGHUP` to its process group, escalating to `SIGKILL` after 400 ms)
    /// and schedules safe closure of the PTY master descriptor.
    public func stop(waitForExit: Bool = false) {
        closeMasterFD()
        reaper.stop(waitForExit: waitForExit)
    }

    // MARK: - Internal I/O

    private func closeMasterFD() {
        lock.lock()
        closed = true
        closeMasterFDLocked()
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
            let wQueue = writeQueue
            wQueue.async {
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
                closeMasterFD()
                break
            } else if errno == EAGAIN || errno == EWOULDBLOCK {
                break
            } else if errno == EINTR {
                continue
            } else {
                closeMasterFD()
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

    // MARK: - Spawning

    public static func buildChildEnvironment(
        overrides: [String: String]? = nil,
        inherited: [String: String] = ProcessInfo.processInfo.environment,
        bundled: Bool = FileManager.default.isExecutableFile(
            atPath: Bundle.main.bundleURL.appendingPathComponent("Contents/Helpers/vapor").path)
    ) -> [String: String] {
        var env = inherited
        if bundled {
            // Finder has no shell profile. Keep Rex discovery in the embedded
            // screen consistent with setup and the managed service.
            let home = env["HOME"] ?? FileManager.default.homeDirectoryForCurrentUser.path
            let managed = RexInstaller.managedCommandDirectories(home: home)
            let extra = (env["PATH"] ?? "").split(separator: ":").map(String.init).filter { !managed.contains($0) }
            env["PATH"] = (managed + extra).joined(separator: ":")
        }
        for key in strippedSessionEnvKeys {
            env.removeValue(forKey: key)
        }
        env.removeValue(forKey: "VAPOR_DESKTOP_INTENTS")
        env.removeValue(forKey: "VAPOR_DESKTOP_VIEWS")
        env.removeValue(forKey: "VAPOR_DESKTOP_DELIVERY")
        env.removeValue(forKey: "VAPOR_DESKTOP_SETUP")
        env.removeValue(forKey: "VAPOR_DESKTOP_MOTION_PIPE")
        env.removeValue(forKey: "VAPOR_DESKTOP_REDUCE_MOTION")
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
        motion: MotionPipe?,
        desktop: DesktopChannel?,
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
        var environment = environment
        if let motion, posix_spawn_file_actions_adddup2(&fileActions, motion.reader.fileDescriptor, 63) == 0 {
            environment["VAPOR_DESKTOP_MOTION_PIPE"] = motion.identity
        }
        try desktop?.inherit(&fileActions, environment: &environment)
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
