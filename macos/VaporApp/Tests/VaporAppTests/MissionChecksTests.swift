// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import AppKit
import Darwin
import Foundation
import SwiftUI
import XCTest
@testable import VaporAppCore

// MARK: - Test Doubles

private final class LockedState<T>: @unchecked Sendable {
    private let lock = NSLock()
    private var storage: T

    init(_ value: T) {
        self.storage = value
    }

    func withLock<R>(_ body: (inout T) -> R) -> R {
        lock.lock()
        defer { lock.unlock() }
        return body(&storage)
    }
}

private struct CapturedHTTPRequest: Sendable {
    let requestLine: String
    let headers: [String: String]
    let body: Data
}

private final class MockUnixHTTPServer: @unchecked Sendable {
    let socketPath: String
    private let listenFD: Int32
    private let queue = DispatchQueue(label: "town.vapor.app.test-unix-server", attributes: .concurrent)
    private let lock = NSLock()
    private var stopped = false
    private let handler: @Sendable (CapturedHTTPRequest, Int32) -> Void

    init(handler: @escaping @Sendable (CapturedHTTPRequest, Int32) -> Void) throws {
        self.handler = handler
        let path = "/tmp/vapor-mc-\(UUID().uuidString.prefix(8)).sock"
        self.socketPath = path
        _ = Darwin.unlink(path)

        let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else {
            throw NSError(domain: "MockUnixHTTPServer", code: Int(errno))
        }
        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(path.utf8)
        let maxLen = MemoryLayout.size(ofValue: addr.sun_path)
        guard bytes.count < maxLen else {
            _ = Darwin.close(fd)
            throw NSError(domain: "MockUnixHTTPServer", code: Int(ENAMETOOLONG))
        }
        withUnsafeMutableBytes(of: &addr.sun_path) { raw in
            raw.copyBytes(from: bytes)
            raw[bytes.count] = 0
        }
        let bound = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) == 0
            }
        }
        guard bound, Darwin.listen(fd, 16) == 0 else {
            let code = errno
            _ = Darwin.close(fd)
            _ = Darwin.unlink(path)
            throw NSError(domain: "MockUnixHTTPServer", code: Int(code))
        }
        self.listenFD = fd
        queue.async { [weak self] in
            self?.acceptLoop()
        }
    }

    deinit {
        stop()
    }

    func stop() {
        lock.lock()
        guard !stopped else {
            lock.unlock()
            return
        }
        stopped = true
        lock.unlock()
        _ = Darwin.shutdown(listenFD, SHUT_RDWR)
        _ = Darwin.close(listenFD)
        _ = Darwin.unlink(socketPath)
    }

    private func acceptLoop() {
        while true {
            var pfd = pollfd(fd: listenFD, events: Int16(POLLIN), revents: 0)
            let ready = Darwin.poll(&pfd, 1, 100)
            lock.lock()
            let isStopped = stopped
            lock.unlock()
            if isStopped { return }
            if ready <= 0 { continue }

            let clientFD = Darwin.accept(listenFD, nil, nil)
            if clientFD < 0 { continue }
            var noSigPipe: Int32 = 1
            _ = setsockopt(clientFD, SOL_SOCKET, SO_NOSIGPIPE, &noSigPipe, socklen_t(MemoryLayout<Int32>.size))
            queue.async { [handler] in
                if let request = Self.readRequest(from: clientFD) {
                    handler(request, clientFD)
                }
                _ = Darwin.close(clientFD)
            }
        }
    }

    private static func readRequest(from fd: Int32) -> CapturedHTTPRequest? {
        var tv = timeval(tv_sec: 3, tv_usec: 0)
        _ = setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))

        var buffer = Data()
        let separator = Data("\r\n\r\n".utf8)
        var chunk = [UInt8](repeating: 0, count: 4096)

        var headerRange: Range<Data.Index>?
        while headerRange == nil {
            let n = Darwin.recv(fd, &chunk, chunk.count, 0)
            if n <= 0 { return nil }
            buffer.append(contentsOf: chunk[0..<n])
            headerRange = buffer.range(of: separator)
        }
        guard let range = headerRange else { return nil }
        let headText = String(decoding: buffer[..<range.lowerBound], as: UTF8.self)
        let lines = headText.components(separatedBy: "\r\n")
        guard let requestLine = lines.first else { return nil }

        var headers: [String: String] = [:]
        for line in lines.dropFirst() {
            guard let colon = line.firstIndex(of: ":") else { continue }
            let key = line[..<colon].trimmingCharacters(in: .whitespaces).lowercased()
            let value = line[line.index(after: colon)...].trimmingCharacters(in: .whitespaces)
            headers[key] = value
        }
        let expectedLength = Int(headers["content-length"] ?? "0") ?? 0
        var body = Data(buffer[range.upperBound...])
        while body.count < expectedLength {
            let n = Darwin.recv(fd, &chunk, chunk.count, 0)
            if n <= 0 { break }
            body.append(contentsOf: chunk[0..<n])
        }
        if body.count > expectedLength {
            body = Data(body.prefix(expectedLength))
        }
        return CapturedHTTPRequest(requestLine: requestLine, headers: headers, body: body)
    }
}

private func writeHTTPResponse(_ fd: Int32, status: String, body: String = "") {
    let payload = Data(body.utf8)
    var head = "HTTP/1.0 \(status)\r\n"
    if !payload.isEmpty {
        head += "Content-Type: application/json\r\n"
        head += "Content-Length: \(payload.count)\r\n"
    }
    head += "\r\n"
    var response = Data(head.utf8)
    response.append(payload)
    response.withUnsafeBytes { raw in
        guard let base = raw.baseAddress else { return }
        var sent = 0
        while sent < raw.count {
            let n = Darwin.send(fd, base.advanced(by: sent), raw.count - sent, 0)
            if n <= 0 { break }
            sent += n
        }
    }
}

// MARK: - Fixtures

private func sampleCheckSpec(id: String, runner: FieldCheckRunner = .rust) -> FieldCheckSpec {
    FieldCheckSpec(
        id: id,
        claim: "Check \(id) verifies behavior under replay.",
        tests: ["crates/vapor/tests/\(id).rs"],
        files: ["crates/vapor/src/\(id).rs", "crates/vapor/tests/\(id).rs"],
        counterexample: "Input that fails without the fix.",
        control: "Valid baseline input that passes.",
        runner: runner,
        command: runner == .rust
            ? ["cargo", "test", "--test", id]
            : ["node", "--test", "tests/\(id).test.js"],
        cases: ["case_alpha", "case_beta"]
    )
}

private func sampleReport(
    revision: String = "abcdef1234567890abcdef1234567890abcdef12",
    clean: Bool = true,
    findings: [FieldCheckFinding]? = nil
) -> FieldChecksReport {
    let defaultFindings: [FieldCheckFinding] = [
        FieldCheckFinding(
            check: sampleCheckSpec(id: "dns", runner: .rust),
            digest: "11223344556677889900aabbccddeeff",
            decision: 42,
            state: .passed,
            attempts: [
                FieldCheckAttempt(
                    number: 7,
                    worktree: "wt-1",
                    revision: revision,
                    clean: true,
                    digest: "11223344556677889900aabbccddeeff",
                    decision: 42,
                    author: nil,
                    started: 1_760_000_000,
                    finished: 1_760_000_012,
                    outcome: .passed,
                    failedCase: nil
                ),
            ],
            replayImpact: FieldCheckReplayImpact(
                otherRevision: false,
                otherWorktree: false,
                missions: 1,
                requests: 2,
                inSession: false
            )
        ),
        FieldCheckFinding(
            check: sampleCheckSpec(id: "build", runner: .node),
            digest: "ffeeddccbbaa00998877665544332211",
            decision: nil,
            state: .failed,
            attempts: [
                FieldCheckAttempt(
                    number: 8,
                    worktree: "wt-1",
                    revision: "99887766554433221100fedcba987654",
                    clean: false,
                    digest: "ffeeddccbbaa00998877665544332211",
                    decision: nil,
                    author: "session-alpha",
                    started: 1_760_000_100,
                    finished: 1_760_000_115,
                    outcome: .failed,
                    failedCase: "case_beta"
                ),
            ],
            replayImpact: nil
        ),
    ]
    return FieldChecksReport(
        worktree: "wt-1",
        revision: revision,
        clean: clean,
        checks: findings ?? defaultFindings
    )
}

// MARK: - Tests

final class MissionChecksTests: XCTestCase {

    // MARK: Wire Decoding & Summary Helpers

    func testMissionSummaryChecksIdsAndSummary() {
        let passing = MissionSummary.Checks(
            required: [
                MissionSummary.Checks.Requirement(id: "dns", digest: "1111222233334444"),
                MissionSummary.Checks.Requirement(id: "build", digest: "5555666677778888"),
            ],
            problem: nil
        )
        XCTAssertEqual(passing.ids, "dns, build")
        XCTAssertEqual(passing.summary, "Required checks passed (dns, build)")

        let failing = MissionSummary.Checks(
            required: [
                MissionSummary.Checks.Requirement(id: "dns", digest: "1111222233334444"),
                MissionSummary.Checks.Requirement(id: "build", digest: "5555666677778888"),
            ],
            problem: "Replay dns."
        )
        XCTAssertEqual(failing.ids, "dns, build")
        XCTAssertEqual(failing.summary, "Required checks (dns, build) · Replay dns.")
    }

    func testFieldChecksReportDecodesAllStatesOutcomesAndSnakeCaseFields() throws {
        let json = """
        {
          "worktree": "wt-hash-1",
          "revision": "0123456789abcdef0123456789abcdef01234567",
          "clean": false,
          "checks": [
            {
              "check": {
                "id": "c-missing",
                "claim": "Missing state check.",
                "tests": ["tests/a.rs"],
                "files": ["src/a.rs", "tests/a.rs"],
                "counterexample": "Bad input.",
                "control": "Good input.",
                "runner": "rust",
                "command": ["cargo", "test", "a"],
                "cases": ["case_a"]
              },
              "digest": "aaaa1111bbbb2222",
              "decision": null,
              "state": "missing",
              "attempts": []
            },
            {
              "check": {
                "id": "c-stale",
                "claim": "Stale state check.",
                "tests": ["tests/b.js"],
                "files": ["src/b.js", "tests/b.js"],
                "counterexample": "Stale input.",
                "control": "Fresh input.",
                "runner": "node",
                "command": ["node", "--test", "tests/b.js"],
                "cases": ["case_b1", "case_b2"]
              },
              "digest": "bbbb2222cccc3333",
              "decision": 9,
              "state": "stale",
              "attempts": [
                {
                  "number": 1,
                  "worktree": "wt-old",
                  "revision": "fedcba9876543210",
                  "clean": true,
                  "digest": "bbbb2222cccc3333",
                  "decision": 9,
                  "author": null,
                  "started": 100,
                  "finished": 105,
                  "outcome": "passed",
                  "failed_case": null
                }
              ],
              "replay_impact": {
                "other_revision": true,
                "other_worktree": true,
                "missions": 2,
                "requests": 1,
                "in_session": false
              }
            },
            {
              "check": {
                "id": "c-incomplete",
                "claim": "Incomplete state check.",
                "tests": ["tests/c.rs"],
                "files": ["tests/c.rs"],
                "counterexample": "Truncated output.",
                "control": "Full output.",
                "runner": "rust",
                "command": ["cargo", "test", "c"],
                "cases": ["case_c"]
              },
              "digest": "cccc3333dddd4444",
              "decision": null,
              "state": "incomplete",
              "attempts": [
                {
                  "number": 2,
                  "worktree": "wt-hash-1",
                  "revision": "0123456789abcdef",
                  "clean": false,
                  "digest": "cccc3333dddd4444",
                  "decision": null,
                  "author": "sess-1",
                  "started": 200,
                  "finished": null,
                  "outcome": "incomplete",
                  "failed_case": null
                }
              ]
            },
            {
              "check": {
                "id": "c-failed",
                "claim": "Failed state check.",
                "tests": ["tests/d.rs"],
                "files": ["tests/d.rs"],
                "counterexample": "Regression case.",
                "control": "Baseline case.",
                "runner": "rust",
                "command": ["cargo", "test", "d"],
                "cases": ["case_d"]
              },
              "digest": "dddd4444eeee5555",
              "decision": 12,
              "state": "failed",
              "attempts": [
                {
                  "number": 3,
                  "worktree": "wt-hash-1",
                  "revision": "0123456789abcdef",
                  "clean": true,
                  "digest": "dddd4444eeee5555",
                  "decision": 12,
                  "author": "sess-2",
                  "started": 300,
                  "finished": 310,
                  "outcome": "failed",
                  "failed_case": "case_d"
                }
              ]
            },
            {
              "check": {
                "id": "c-advisory",
                "claim": "Advisory state check.",
                "tests": ["tests/e.js"],
                "files": ["tests/e.js"],
                "counterexample": "Advisory counterexample.",
                "control": "Advisory control.",
                "runner": "node",
                "command": ["node", "--test", "tests/e.js"],
                "cases": ["case_e"]
              },
              "digest": "eeee5555ffff6666",
              "decision": null,
              "state": "advisory",
              "attempts": [],
              "replay_impact": {
                "other_revision": false,
                "other_worktree": false,
                "missions": 1,
                "requests": 0,
                "in_session": true
              }
            },
            {
              "check": {
                "id": "c-passed",
                "claim": "Passed state check.",
                "tests": ["tests/f.rs"],
                "files": ["tests/f.rs"],
                "counterexample": "Passed counterexample.",
                "control": "Passed control.",
                "runner": "rust",
                "command": ["cargo", "test", "f"],
                "cases": ["case_f"]
              },
              "digest": "ffff666600001111",
              "decision": 7,
              "state": "passed",
              "attempts": []
            }
          ]
        }
        """

        let report = try JSONDecoder().decode(FieldChecksReport.self, from: Data(json.utf8))
        XCTAssertEqual(report.worktree, "wt-hash-1")
        XCTAssertEqual(report.revision, "0123456789abcdef0123456789abcdef01234567")
        XCTAssertFalse(report.clean)
        XCTAssertEqual(report.checks.map(\.state), [.missing, .stale, .incomplete, .failed, .advisory, .passed])
        XCTAssertEqual(report.checks[0].check.runner, .rust)
        XCTAssertEqual(report.checks[1].check.runner, .node)
        XCTAssertEqual(report.checks[1].replayImpact, FieldCheckReplayImpact(
            otherRevision: true,
            otherWorktree: true,
            missions: 2,
            requests: 1,
            inSession: false
        ))
        XCTAssertEqual(report.checks[1].attempts.first?.outcome, .passed)
        XCTAssertNil(report.checks[1].attempts.first?.failedCase)
        XCTAssertEqual(report.checks[2].attempts.first?.outcome, .incomplete)
        XCTAssertNil(report.checks[2].attempts.first?.finished)
        XCTAssertEqual(report.checks[3].attempts.first?.outcome, .failed)
        XCTAssertEqual(report.checks[3].attempts.first?.failedCase, "case_d")
        XCTAssertEqual(report.checks[3].attempts.first?.author, "sess-2")
        XCTAssertEqual(report.checks[4].replayImpact?.inSession, true)
        XCTAssertNil(report.checks[5].replayImpact)

        // Omitting `worktree` defaults to empty string, matching `#[serde(default)]`.
        let minimal = #"{"revision":"abc123","clean":true,"checks":[]}"#
        let decodedMinimal = try JSONDecoder().decode(FieldChecksReport.self, from: Data(minimal.utf8))
        XCTAssertEqual(decodedMinimal.worktree, "")
        XCTAssertEqual(decodedMinimal.revision, "abc123")
        XCTAssertTrue(decodedMinimal.clean)
        XCTAssertTrue(decodedMinimal.checks.isEmpty)
    }

    func testFieldChecksReportRejectsMalformedJSON() {
        let invalidPayloads = [
            "{not-json",
            #"{"clean":true,"checks":[]}"#,
            #"{"revision":"abc","clean":"yes","checks":[]}"#,
            #"{"revision":"abc","clean":true,"checks":[{"check":{"id":"a","claim":"c","tests":[],"files":[],"counterexample":"x","control":"y","runner":"python","command":[],"cases":[]},"digest":"d","decision":null,"state":"passed","attempts":[]}]}"#,
            #"{"revision":"abc","clean":true,"checks":[{"check":{"id":"a","claim":"c","tests":[],"files":[],"counterexample":"x","control":"y","runner":"rust","command":[],"cases":[]},"digest":"d","decision":null,"state":"bogus","attempts":[]}]}"#,
            #"{"revision":"abc","clean":true,"checks":[{"check":{"id":"a","claim":"c","tests":[],"files":[],"counterexample":"x","control":"y","runner":"rust","command":[],"cases":[]},"digest":"d","decision":null,"state":"passed","attempts":[{"number":1,"worktree":"w","revision":"r","clean":true,"digest":"d","decision":null,"author":null,"started":1,"finished":2,"outcome":"bogus","failed_case":null}]}]}"#,
        ]
        let decoder = JSONDecoder()
        for payload in invalidPayloads {
            XCTAssertThrowsError(
                try decoder.decode(FieldChecksReport.self, from: Data(payload.utf8)),
                "Expected malformed payload to fail decoding: \(payload)"
            )
        }
    }

    // MARK: DaemonClient Unix-Socket Integration

    func testFetchFieldChecksOverUnixSocketRequestDecodeRetryAndErrors() throws {
        let captured = LockedState<[CapturedHTTPRequest]>([])
        let mode = LockedState<String>("ok")

        let validBody = """
        {
          "worktree": "wt-unix",
          "revision": "abcdef0123456789abcdef0123456789abcdef01",
          "clean": true,
          "checks": [
            {
              "check": {
                "id": "dns",
                "claim": "DNS resolves locally.",
                "tests": ["tests/dns.rs"],
                "files": ["src/dns.rs", "tests/dns.rs"],
                "counterexample": "Missing A record.",
                "control": "Valid A record.",
                "runner": "rust",
                "command": ["cargo", "test", "--test", "dns"],
                "cases": ["resolves_a_record"]
              },
              "digest": "1234567890abcdef",
              "decision": 5,
              "state": "passed",
              "attempts": [
                {
                  "number": 1,
                  "worktree": "wt-unix",
                  "revision": "abcdef0123456789abcdef0123456789abcdef01",
                  "clean": true,
                  "digest": "1234567890abcdef",
                  "decision": 5,
                  "author": null,
                  "started": 1700000000,
                  "finished": 1700000002,
                  "outcome": "passed",
                  "failed_case": null
                }
              ]
            }
          ]
        }
        """

        let authAttempts = LockedState<Int>(0)
        let server = try MockUnixHTTPServer { request, fd in
            captured.withLock { $0.append(request) }
            let current = mode.withLock { $0 }
            switch current {
            case "ok":
                writeHTTPResponse(fd, status: "200 OK", body: validBody)
            case "retry401":
                let attempt = authAttempts.withLock { value -> Int in
                    value += 1
                    return value
                }
                if attempt == 1 {
                    writeHTTPResponse(fd, status: "401 Unauthorized")
                } else {
                    writeHTTPResponse(fd, status: "200 OK", body: validBody)
                }
            case "conflict409":
                writeHTTPResponse(
                    fd,
                    status: "409 Conflict",
                    body: #"{"error":"Open a Git worktree with a .vapor/checks.json file"}"#
                )
            case "unauthorized401":
                writeHTTPResponse(
                    fd,
                    status: "401 Unauthorized",
                    body: #"{"error":"unauthorized"}"#
                )
            case "notfound404":
                writeHTTPResponse(fd, status: "404 Not Found")
            case "badjson":
                writeHTTPResponse(fd, status: "200 OK", body: "{truncated")
            case "drop":
                // Close immediately without sending headers.
                break
            default:
                writeHTTPResponse(fd, status: "500 Internal Server Error")
            }
        }
        defer { server.stop() }

        let tokens = LockedState<[String]>(["token-initial"])
        let client = DaemonClient(
            endpoint: .unix(path: server.socketPath),
            tokenProvider: {
                tokens.withLock { list in
                    if list.count > 1 {
                        return list.removeFirst()
                    }
                    return list.first
                }
            }
        )

        // 1. Valid request & decode, verifying exact wire JSON shape.
        let okResult = client.fetchFieldChecks(folder: "/tmp/example-repo", id: nil, file: nil, history: true)
        switch okResult {
        case .success(let report):
            XCTAssertEqual(report.worktree, "wt-unix")
            XCTAssertEqual(report.revision, "abcdef0123456789abcdef0123456789abcdef01")
            XCTAssertTrue(report.clean)
            XCTAssertEqual(report.checks.count, 1)
            XCTAssertEqual(report.checks[0].check.id, "dns")
            XCTAssertEqual(report.checks[0].state, .passed)
        case .failure(let error):
            XCTFail("Expected valid FieldChecksReport, got \(error)")
        }

        let firstRequest = try XCTUnwrap(captured.withLock { $0.first })
        XCTAssertEqual(firstRequest.requestLine, "POST /v1/field/checks HTTP/1.0")
        XCTAssertEqual(firstRequest.headers["authorization"], "Bearer token-initial")
        XCTAssertEqual(firstRequest.headers["content-type"], "application/json")
        let bodyObject = try XCTUnwrap(
            JSONSerialization.jsonObject(with: firstRequest.body) as? [String: Any]
        )
        XCTAssertEqual(bodyObject["folder"] as? String, "/tmp/example-repo")
        let actionObject = try XCTUnwrap(bodyObject["action"] as? [String: Any])
        let inspectObject = try XCTUnwrap(actionObject["inspect"] as? [String: Any])
        XCTAssertTrue(inspectObject["id"] is NSNull)
        XCTAssertTrue(inspectObject["file"] is NSNull)
        XCTAssertEqual(inspectObject["history"] as? Bool, true)

        // 2. 401 refresh-retry sends the refreshed bearer token and succeeds.
        mode.withLock { $0 = "retry401" }
        tokens.withLock { $0 = ["stale-token", "fresh-token"] }
        let retryResult = client.fetchFieldChecks(
            folder: "/tmp/example-repo",
            id: "dns",
            file: "src/dns.rs",
            history: false
        )
        if case .failure(let error) = retryResult {
            XCTFail("Expected 401 retry to succeed, got \(error)")
        }
        let retryRequests = captured.withLock { Array($0.suffix(2)) }
        XCTAssertEqual(retryRequests.count, 2)
        XCTAssertEqual(retryRequests[0].headers["authorization"], "Bearer stale-token")
        XCTAssertEqual(retryRequests[1].headers["authorization"], "Bearer fresh-token")
        let retryBody = try XCTUnwrap(
            JSONSerialization.jsonObject(with: retryRequests[1].body) as? [String: Any]
        )
        let retryInspect = try XCTUnwrap((retryBody["action"] as? [String: Any])?["inspect"] as? [String: Any])
        XCTAssertEqual(retryInspect["id"] as? String, "dns")
        XCTAssertEqual(retryInspect["file"] as? String, "src/dns.rs")
        XCTAssertEqual(retryInspect["history"] as? Bool, false)

        // 3. 409 error response decodes the daemon's error message.
        mode.withLock { $0 = "conflict409" }
        let conflictResult = client.fetchFieldChecks(folder: "/tmp/not-a-repo")
        XCTAssertEqual(
            conflictResult,
            .failure(.httpMessage(409, "Open a Git worktree with a .vapor/checks.json file"))
        )

        // 3b. Persistent 401 JSON error response after retry decodes as .httpMessage(401, ...).
        mode.withLock { $0 = "unauthorized401" }
        tokens.withLock { $0 = ["bad-token", "still-bad-token"] }
        let unauthorizedResult = client.fetchFieldChecks(folder: "/tmp/example-repo")
        XCTAssertEqual(unauthorizedResult, .failure(.httpMessage(401, "unauthorized")))
        XCTAssertEqual(
            MissionChecksModel.describe(.httpMessage(401, "unauthorized")),
            "The local service denied access to Field checks."
        )
        XCTAssertEqual(
            MissionChecksModel.describe(.httpMessage(403, "Use Field from a local terminal or a running Vapor session")),
            "Use Field from a local terminal or a running Vapor session."
        )

        // 4. 404 without JSON error body returns .httpError(404).
        mode.withLock { $0 = "notfound404" }
        XCTAssertEqual(client.fetchFieldChecks(folder: "/tmp/repo"), .failure(.httpError(404)))

        // 5. Malformed 200 JSON returns .decodeFailed.
        mode.withLock { $0 = "badjson" }
        XCTAssertEqual(client.fetchFieldChecks(folder: "/tmp/repo"), .failure(.decodeFailed))

        // 6. Immediate socket close without response returns .connectFailed.
        mode.withLock { $0 = "drop" }
        XCTAssertEqual(client.fetchFieldChecks(folder: "/tmp/repo"), .failure(.connectFailed))

        // 7. Missing token fails without connecting.
        let noTokenClient = DaemonClient(endpoint: .unix(path: server.socketPath), tokenProvider: { nil })
        XCTAssertEqual(noTokenClient.fetchFieldChecks(folder: "/tmp/repo"), .failure(.missingToken))

        // 8. Stopped server / closed socket returns .connectFailed.
        server.stop()
        XCTAssertEqual(client.fetchFieldChecks(folder: "/tmp/repo"), .failure(.connectFailed))
    }

    // [screen.restart] Failed inspections do not establish whether a service restart or update helps.
    func testInspectionFailuresDescribeOnlyWhatTheRequestEstablished() {
        for error: DaemonClientError in [.missingToken, .connectFailed, .httpError(401),
                                         .httpMessage(401, "unauthorized"), .httpError(403), .httpError(404)] {
            let message = MissionChecksModel.describe(error)
            XCTAssertFalse(message.contains("not running"), message)
            XCTAssertFalse(message.contains("Restart"), message)
            XCTAssertFalse(message.contains("Update"), message)
            XCTAssertFalse(message.contains("token"), message)
        }
    }

    // MARK: MissionChecksModel Behavior

    @MainActor
    func testModelFreshStartFeedUpdatesOrderingAndErrorPreservation() async {
        let fetchedFolders = LockedState<[String]>([])
        let model = MissionChecksModel { folder in
            fetchedFolders.withLock { $0.append(folder) }
            if folder == "/tmp/bad" {
                return .failure(.httpMessage(409, "Open a Git worktree with a .vapor/checks.json file"))
            }
            return .success(sampleReport())
        }

        // Fresh start defaults.
        XCTAssertEqual(model.connection, .connecting)
        XCTAssertTrue(model.missions.isEmpty)
        XCTAssertTrue(model.checkedMissions.isEmpty)
        XCTAssertEqual(model.problemCount, 0)
        XCTAssertFalse(model.loading)
        XCTAssertNil(model.report)
        XCTAssertNil(model.errorMessage)

        let unchecked = MissionSummary(id: "m0", title: "Unchecked mission", state: .working, checks: nil)
        let alphaPassing = MissionSummary(
            id: "m-b",
            title: "Alpha",
            state: .working,
            checks: MissionSummary.Checks(
                required: [MissionSummary.Checks.Requirement(id: "build", digest: "aaaa1111bbbb2222")],
                problem: nil
            )
        )
        let alphaTie = MissionSummary(
            id: "m-a",
            title: "Alpha",
            state: .resting,
            checks: MissionSummary.Checks(
                required: [MissionSummary.Checks.Requirement(id: "lint", digest: "cccc3333dddd4444")],
                problem: nil
            )
        )
        let zebraProblem = MissionSummary(
            id: "m-z",
            title: "Zebra",
            state: .needsYou,
            checks: MissionSummary.Checks(
                required: [MissionSummary.Checks.Requirement(id: "dns", digest: "eeee5555ffff6666")],
                problem: "Replay dns."
            )
        )

        // Problem mission sorts first, followed by title then id.
        model.apply(
            missions: [unchecked, alphaPassing, alphaTie, zebraProblem],
            connection: .connected(rex: .connected)
        )
        XCTAssertEqual(model.connection, .connected(rex: .connected))
        XCTAssertEqual(model.checkedMissions.map(\.id), ["m-z", "m-a", "m-b"])
        XCTAssertEqual(model.problemCount, 1)

        // Clearing the problem drops problemCount to 0 and resorts alphabetically by title then id.
        let zebraPassing = MissionSummary(
            id: "m-z",
            title: "Zebra",
            state: .working,
            checks: MissionSummary.Checks(
                required: [MissionSummary.Checks.Requirement(id: "dns", digest: "eeee5555ffff6666")],
                problem: nil
            )
        )
        let archivedProblem = MissionSummary(
            id: "m-archived",
            title: "Old archived mission",
            state: .archived,
            checks: MissionSummary.Checks(
                required: [MissionSummary.Checks.Requirement(id: "dns", digest: "ffff000011112222")],
                problem: "Waiting for Field results."
            )
        )
        model.apply(
            missions: [unchecked, archivedProblem, alphaPassing, alphaTie, zebraPassing],
            connection: .connected(rex: .connected)
        )
        XCTAssertEqual(model.problemCount, 0)
        XCTAssertEqual(model.checkedMissions.map(\.id), ["m-a", "m-b", "m-z"])

        // Offline transition preserves live mission rows.
        model.apply(missions: [alphaPassing, zebraProblem], connection: .offline("Daemon is not running."))
        XCTAssertEqual(model.connection, .offline("Daemon is not running."))
        XCTAssertEqual(model.checkedMissions.map(\.id), ["m-z", "m-b"])

        // Empty and whitespace folders reject without calling fetcher, preserving missions.
        model.inspect(folder: "   \n\t ")
        XCTAssertFalse(model.loading)
        XCTAssertEqual(model.errorMessage, "Enter a project folder path to inspect Field checks.")
        XCTAssertTrue(fetchedFolders.withLock { $0.isEmpty })
        XCTAssertEqual(model.checkedMissions.map(\.id), ["m-z", "m-b"])

        // Whitespace around a valid path is trimmed before fetching.
        model.inspect(folder: "  /tmp/good-repo \n")
        await model.inspectTask?.value
        XCTAssertEqual(fetchedFolders.withLock { $0 }, ["/tmp/good-repo"])
        XCTAssertEqual(model.folder, "/tmp/good-repo")
        XCTAssertNotNil(model.report)
        XCTAssertNil(model.errorMessage)
        XCTAssertEqual(model.inspectionTitle, "Refresh")

        // [screen.tap] The action follows the typed path, even before the next inspection.
        model.folder = "/tmp/another-repo"
        XCTAssertNil(model.currentReport)
        XCTAssertEqual(model.inspectionTitle, "Inspect")
        model.folder = " /tmp/good-repo "
        XCTAssertEqual(model.currentReport, model.report)
        XCTAssertEqual(model.inspectionTitle, "Refresh")

        // Fetch error surfaces message, clears stale report, and preserves live mission rows.
        model.inspect(folder: "/tmp/bad")
        await model.inspectTask?.value
        XCTAssertEqual(model.errorMessage, "Open a Git worktree with a .vapor/checks.json file.")
        XCTAssertNil(model.report)
        XCTAssertEqual(model.checkedMissions.map(\.id), ["m-z", "m-b"])
        XCTAssertEqual(model.inspectionTitle, "Try again")
        model.folder = "/tmp/good-repo"
        XCTAssertNil(model.errorMessage)
        XCTAssertEqual(model.inspectionTitle, "Inspect")
    }

    @MainActor
    func testModelSupersededAndCancelledRequestsNeverOverwriteNewerState() async {
        let pending = LockedState<[String: CheckedContinuation<Result<FieldChecksReport, DaemonClientError>, Never>]>([:])
        let startedFirst = expectation(description: "First inspect started")
        let startedSecond = expectation(description: "Second inspect started")
        let startedThird = expectation(description: "Third inspect started")
        let startedFourth = expectation(description: "Inspection before path edit")

        let model = MissionChecksModel { folder in
            await withCheckedContinuation { continuation in
                pending.withLock { $0[folder] = continuation }
                if folder == "/repo/first" { startedFirst.fulfill() }
                if folder == "/repo/second" { startedSecond.fulfill() }
                if folder == "/repo/third" { startedThird.fulfill() }
                if folder == "/repo/fourth" { startedFourth.fulfill() }
            }
        }

        let secondReport = sampleReport(revision: "2222222222222222")
        let thirdReport = sampleReport(revision: "3333333333333333")

        // Start slow first request, then supersede with second request.
        model.inspect(folder: "/repo/first")
        XCTAssertTrue(model.loading)
        await fulfillment(of: [startedFirst], timeout: 2.0)
        let firstTask = model.inspectTask

        model.inspect(folder: "/repo/second")
        await fulfillment(of: [startedSecond], timeout: 2.0)

        // Resolve second request first.
        pending.withLock { $0.removeValue(forKey: "/repo/second") }?.resume(returning: .success(secondReport))
        await model.inspectTask?.value
        XCTAssertFalse(model.loading)
        XCTAssertEqual(model.report, secondReport)
        XCTAssertNil(model.errorMessage)

        // Now resolve the older slow first request with a failure; it must be ignored.
        pending.withLock { $0.removeValue(forKey: "/repo/first") }?.resume(returning: .failure(.httpError(500)))
        await firstTask?.value
        XCTAssertEqual(model.report, secondReport)
        XCTAssertNil(model.errorMessage)
        XCTAssertFalse(model.loading)

        // Start third request, cancel via cancelPending(), then resolve late; state must remain unchanged.
        model.inspect(folder: "/repo/third")
        XCTAssertTrue(model.loading)
        await fulfillment(of: [startedThird], timeout: 2.0)
        let thirdTask = model.inspectTask
        model.cancelPending()
        XCTAssertFalse(model.loading)
        pending.withLock { $0.removeValue(forKey: "/repo/third") }?.resume(returning: .success(thirdReport))
        await thirdTask?.value
        XCTAssertEqual(model.report, secondReport)
        XCTAssertNil(model.currentReport)
        XCTAssertEqual(model.inspectionTitle, "Inspect")
        XCTAssertNil(model.errorMessage)
        XCTAssertFalse(model.loading)

        model.inspect(folder: "/repo/fourth")
        await fulfillment(of: [startedFourth], timeout: 2.0)
        let fourthTask = model.inspectTask
        model.folder = "/repo/other"
        pending.withLock { $0.removeValue(forKey: "/repo/fourth") }?.resume(returning: .failure(.httpError(404)))
        await fourthTask?.value
        XCTAssertFalse(model.loading)
        XCTAssertNil(model.errorMessage)
        XCTAssertNotEqual(model.inspectionTitle, "Try again")
    }

    // MARK: SwiftUI Narrow & Wide Rendering

    // [screen.tap] [update.signed] The same update must stay actionable in each window.
    @MainActor
    func testFeedNoticesShareTheOfferAndRetireItOnRecovery() throws {
        let model = MissionChecksModel { _ in .failure(.connectFailed) }
        let screen = VaporPopoverController(daemonClient: DaemonClient(tokenProvider: { nil }))
        model.recovery = screen.recovery
        var checks = 0
        var opens = 0
        screen.onRequestOpenInRex = { opens += 1 }
        model.apply(missions: [], connection: .formatMismatch)
        XCTAssertFalse(model.hasLiveRequirements)
        func banner() throws -> FeedNotice {
            try XCTUnwrap(FeedNotice(model.connection, for: .missions, offering: model.recovery.action))
        }
        let fallback = try banner()
        XCTAssertTrue(fallback.title.contains("mission checks"))
        XCTAssertEqual(fallback.action, .openRex)
        model.recovery.recover(.openRex, connection: model.connection)
        XCTAssertEqual(opens, 1)
        screen.recovery.updateCheck = .init(enabled: true) { checks += 1 }
        let check = try XCTUnwrap(banner().action)
        XCTAssertEqual(check, .check)
        XCTAssertTrue(try banner().detail?.contains("Missions") == true)
        model.recovery.recover(check, connection: model.connection)
        XCTAssertEqual(checks, 1)
        screen.recovery.updateCheck?.enabled = false
        XCTAssertEqual(try banner().action, .busy)
        model.recovery.recover(check, connection: model.connection)
        screen.recovery.updateCheck?.enabled = true
        for state: DaemonConnectionState in [.connecting, .offline("Disconnected"), .authRefused] {
            model.apply(missions: [], connection: state)
            XCTAssertFalse(model.hasLiveRequirements)
            XCTAssertNil(try banner().action)
        }
        model.apply(missions: [], connection: .connected(rex: .connected))
        XCTAssertTrue(model.hasLiveRequirements)
        XCTAssertNil(FeedNotice(model.connection, for: .missions, offering: model.recovery.action))
        model.recovery.recover(check, connection: model.connection)
        XCTAssertEqual(checks, 1)
    }

    @MainActor
    func testMissionChecksViewRendersAtNarrowAndWideSizes() async throws {
        _ = NSApplication.shared

        func render(_ model: MissionChecksModel, size: NSSize) throws {
            let view = MissionChecksView(
                model: model,
                onOpenMission: { _ in },
                onChooseFolder: { nil }
            )
            let hosting = NSHostingView(rootView: view)
            hosting.frame = NSRect(origin: .zero, size: size)
            let window = NSWindow(
                contentRect: NSRect(origin: .zero, size: size),
                styleMask: .borderless,
                backing: .buffered,
                defer: false
            )
            window.contentView = hosting
            hosting.layoutSubtreeIfNeeded()
            XCTAssertEqual(hosting.bounds.width, size.width, accuracy: 1.0)
            XCTAssertEqual(hosting.bounds.height, size.height, accuracy: 1.0)
            let rep = try XCTUnwrap(hosting.bitmapImageRepForCachingDisplay(in: hosting.bounds))
            hosting.cacheDisplay(in: hosting.bounds, to: rep)
            XCTAssertGreaterThan(rep.pixelsWide, 0)
            XCTAssertGreaterThan(rep.pixelsHigh, 0)
        }

        // Fresh start at narrow (360x480) and wide (860x640).
        let freshModel = MissionChecksModel { _ in .failure(.connectFailed) }
        for size in [NSSize(width: 360, height: 480), NSSize(width: 860, height: 640)] {
            freshModel.apply(missions: [], connection: .connecting)
            try render(freshModel, size: size)
            freshModel.apply(missions: [], connection: .formatMismatch)
            freshModel.recovery.updateCheck = .init(enabled: true) {}
            try render(freshModel, size: size)
        }

        // Populated with active missions, all Field check states, attempt history, and offline banner.
        let populatedModel = MissionChecksModel(
            missions: [
                MissionSummary(
                    id: "m-dns",
                    title: "Verify DNS and TLS certificate renewal across staging hosts",
                    state: .needsYou,
                    checks: MissionSummary.Checks(
                        required: [
                            MissionSummary.Checks.Requirement(id: "dns", digest: "abcdef1234567890"),
                            MissionSummary.Checks.Requirement(id: "tls", digest: "0987654321fedcba"),
                        ],
                        problem: "Replay dns and tls outside a session."
                    ),
                    status: "Waiting for replay on latest revision."
                ),
                MissionSummary(
                    id: "m-build",
                    title: "Nightly build",
                    state: .working,
                    checks: MissionSummary.Checks(
                        required: [
                            MissionSummary.Checks.Requirement(id: "build", digest: "1122334455667788"),
                        ],
                        problem: nil
                    )
                ),
            ],
            connection: .offline("Reconnecting to Vapor."),
            folder: "/Users/example/src/project"
        ) { _ in
            let allStateFindings: [FieldCheckFinding] = [
                FieldCheckFinding(
                    check: sampleCheckSpec(id: "dns"),
                    digest: "1122334455667788",
                    decision: 4,
                    state: .passed,
                    attempts: sampleReport().checks[0].attempts,
                    replayImpact: FieldCheckReplayImpact(missions: 1, requests: 1)
                ),
                FieldCheckFinding(
                    check: sampleCheckSpec(id: "advisory-check", runner: .node),
                    digest: "2233445566778899",
                    state: .advisory,
                    attempts: []
                ),
                FieldCheckFinding(
                    check: sampleCheckSpec(id: "build"),
                    digest: "3344556677889900",
                    state: .failed,
                    attempts: sampleReport().checks[1].attempts
                ),
                FieldCheckFinding(check: sampleCheckSpec(id: "stale-check"), digest: "4455667788990011", state: .stale),
                FieldCheckFinding(check: sampleCheckSpec(id: "incomplete-check"), digest: "5566778899001122", state: .incomplete),
                FieldCheckFinding(check: sampleCheckSpec(id: "missing-check"), digest: "6677889900112233", state: .missing),
            ]
            return .success(sampleReport(clean: false, findings: allStateFindings))
        }

        populatedModel.inspect()
        await populatedModel.inspectTask?.value
        XCTAssertEqual(populatedModel.report?.checks.count, 6)

        for size in [NSSize(width: 360, height: 480), NSSize(width: 860, height: 640)] {
            try render(populatedModel, size: size)
        }
    }

    // MARK: Controller Reuse & Popover Menu

    @MainActor
    func testMissionChecksControllerReusesWindowAndCancelsOnClose() async throws {
        _ = NSApplication.shared
        let pending = LockedState<CheckedContinuation<Result<FieldChecksReport, DaemonClientError>, Never>?>(nil)
        let started = expectation(description: "Inspect started inside controller")

        let model = MissionChecksModel { _ in
            await withCheckedContinuation { continuation in
                pending.withLock { $0 = continuation }
                started.fulfill()
            }
        }
        var presentedCount = 0
        let controller = MissionChecksController(
            model: model,
            presentWindow: { _ in presentedCount += 1 }
        )

        XCTAssertNil(controller.window)
        controller.show()
        let firstWindow = try XCTUnwrap(controller.window)
        XCTAssertEqual(presentedCount, 1)
        XCTAssertEqual(firstWindow.title, "Mission checks")
        XCTAssertFalse(firstWindow.isReleasedWhenClosed)
        XCTAssertTrue(firstWindow.styleMask.contains(.resizable))
        XCTAssertEqual(firstWindow.minSize, NSSize(width: 360, height: 420))
        XCTAssertEqual(firstWindow.contentView?.bounds.size, NSSize(width: 680, height: 560))

        // Showing again reuses the exact same NSWindow instance.
        controller.show()
        XCTAssertTrue(controller.window === firstWindow)
        XCTAssertEqual(presentedCount, 2)

        // Feed updates forward to the model.
        let mission = MissionSummary(
            id: "m1",
            title: "DNS check",
            state: .working,
            checks: MissionSummary.Checks(
                required: [MissionSummary.Checks.Requirement(id: "dns", digest: "1234567890ab")],
                problem: "Replay dns."
            )
        )
        controller.update(missions: [mission], connection: .connected(rex: .connected))
        XCTAssertEqual(controller.model.problemCount, 1)

        // Closing the window triggers windowWillClose and cancels any pending inspect request.
        model.inspect(folder: "/tmp/project")
        await fulfillment(of: [started], timeout: 2.0)
        XCTAssertTrue(model.loading)
        let task = model.inspectTask
        firstWindow.close()
        XCTAssertFalse(model.loading)

        pending.withLock { cont -> CheckedContinuation<Result<FieldChecksReport, DaemonClientError>, Never>? in
            defer { cont = nil }
            return cont
        }?.resume(returning: .success(sampleReport()))
        await task?.value
        XCTAssertNil(model.report)

        // Reopening after close reuses the same window instance.
        controller.show()
        XCTAssertTrue(controller.window === firstWindow)
        XCTAssertEqual(presentedCount, 3)
    }

    @MainActor
    func testPopoverMenuMissionChecksTitleReflectsIssueCountAndInvokesAction() throws {
        _ = NSApplication.shared
        let client = DaemonClient(endpoint: .tcp(host: "127.0.0.1", port: 1), tokenProvider: { nil })
        let controller = VaporPopoverController(daemonClient: client)

        var openedCount = 0
        controller.onRequestMissionChecks = { openedCount += 1 }

        // 0 issues
        XCTAssertEqual(controller.missionCheckProblemCount, 0)
        let menu0 = controller.buildContextMenu()
        let item0 = try XCTUnwrap(menu0.item(withTitle: "Mission checks…"))
        menu0.performActionForItem(at: menu0.index(of: item0))
        XCTAssertEqual(openedCount, 1)

        // 1 issue
        controller.updateMissionCheckProblems(1)
        XCTAssertEqual(controller.missionCheckProblemCount, 1)
        let menu1 = controller.buildContextMenu()
        let item1 = try XCTUnwrap(menu1.item(withTitle: "Mission checks (1 issue)…"))
        XCTAssertNil(menu1.item(withTitle: "Mission checks…"))
        menu1.performActionForItem(at: menu1.index(of: item1))
        XCTAssertEqual(openedCount, 2)

        // 2 issues
        controller.updateMissionCheckProblems(2)
        XCTAssertEqual(controller.missionCheckProblemCount, 2)
        let menu2 = controller.buildContextMenu()
        let item2 = try XCTUnwrap(menu2.item(withTitle: "Mission checks (2 issues)…"))
        menu2.performActionForItem(at: menu2.index(of: item2))
        XCTAssertEqual(openedCount, 3)

        // Negative counts clamp to 0.
        controller.updateMissionCheckProblems(-3)
        XCTAssertEqual(controller.missionCheckProblemCount, 0)
        XCTAssertNotNil(controller.buildContextMenu().item(withTitle: "Mission checks…"))
    }
}
