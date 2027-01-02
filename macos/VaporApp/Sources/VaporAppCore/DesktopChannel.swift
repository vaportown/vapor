// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

import Darwin
import Foundation

/// Two private directions, separate from the terminal and the clipboard.
/// The child gets the same descriptor numbers on macOS and Linux.
final class DesktopChannel: @unchecked Sendable {
    static let limit = 8 << 20
    private let commands: FileHandle
    private let views: FileHandle
    private let input: FileHandle
    private let output: FileHandle
    private let writer = DispatchQueue(label: "town.vapor.desktop.input", qos: .userInteractive)

    init?() {
        let intents = Pipe()
        let frames = Pipe()
        commands = intents.fileHandleForWriting
        views = frames.fileHandleForReading
        guard fcntl(commands.fileDescriptor, F_SETNOSIGPIPE, 1) == 0,
              fcntl(commands.fileDescriptor, F_SETFD, FD_CLOEXEC) == 0,
              fcntl(views.fileDescriptor, F_SETFD, FD_CLOEXEC) == 0 else { return nil }
        // A source must not sit where spawn maps the other pipe or motion.
        let readFD = fcntl(intents.fileHandleForReading.fileDescriptor, F_DUPFD_CLOEXEC, 64)
        guard readFD >= 0 else { return nil }
        input = FileHandle(fileDescriptor: readFD, closeOnDealloc: true)
        let writeFD = fcntl(frames.fileHandleForWriting.fileDescriptor, F_DUPFD_CLOEXEC, 64)
        guard writeFD >= 0 else { return nil }
        output = FileHandle(fileDescriptor: writeFD, closeOnDealloc: true)
    }

    func inherit(
        _ actions: inout posix_spawn_file_actions_t?,
        environment: inout [String: String]
    ) throws {
        for (handle, number, key) in [
            (input, Int32(60), "VAPOR_DESKTOP_INTENTS"),
            (output, Int32(61), "VAPOR_DESKTOP_VIEWS")
        ] {
            var info = stat()
            guard fstat(handle.fileDescriptor, &info) == 0 else { throw PTYSessionError.spawnFailed(errno) }
            let result = posix_spawn_file_actions_adddup2(&actions, handle.fileDescriptor, number)
            guard result == 0 else { throw PTYSessionError.spawnFailed(result) }
            environment[key] = "\(info.st_dev):\(info.st_ino)"
        }
        environment["VAPOR_DESKTOP_DELIVERY"] = environment["VAPOR_DESKTOP_VIEWS"]
        environment["VAPOR_DESKTOP_SETUP"] = environment["VAPOR_DESKTOP_VIEWS"]
    }

    func read(_ receive: @escaping (Data?) -> Void) {
        try? input.close()
        try? output.close()
        // The closure retains only the read end. Stopping a PTY reaps the child,
        // closing its write end, even if the channel never negotiated a version.
        DispatchQueue.global(qos: .userInteractive).async { [views] in
            defer { receive(nil) }
            var frame = Data()
            // FileHandle.read(upToCount:) can wait for the entire count on
            // macOS pipes. Home waits for a reply to its short first frame.
            var buffer = [UInt8](repeating: 0, count: 65536)
            while true {
                let count = buffer.withUnsafeMutableBytes {
                    Darwin.read(views.fileDescriptor, $0.baseAddress, $0.count)
                }
                if count < 0 && errno == EINTR { continue }
                guard count > 0 else { return }
                frame.append(contentsOf: buffer.prefix(count))
                while let split = frame.firstIndex(of: 10) {
                    // A blank line retires the native channel while the PTY stays live.
                    guard split != frame.startIndex, frame.distance(from: frame.startIndex, to: split) < Self.limit
                    else { return }
                    receive(Data(frame[..<split]))
                    frame.removeSubrange(...split)
                }
                if frame.count >= Self.limit { return }
            }
        }
    }

    func send(_ packet: Data) {
        guard packet.count < Self.limit else { return }
        writer.async { [commands] in
            var line = packet
            line.append(10)
            try? commands.write(contentsOf: line)
        }
    }
}
