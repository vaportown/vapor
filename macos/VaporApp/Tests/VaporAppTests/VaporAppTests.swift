// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit
import CoreGraphics
import Darwin
import Foundation
import GhosttyVt
import UserNotifications
import XCTest
@testable import VaporAppCore

// MARK: - Test Doubles

private final class RecordingDeliverer: NotificationDelivering {
    var authorizedCount = 0
    var delivered: [NotificationPayload] = []
    var removed: [[String]] = []

    func requestAuthorization() {
        authorizedCount += 1
    }

    func deliver(_ payload: NotificationPayload) {
        delivered.append(payload)
    }

    func removeDelivered(identifiers: [String]) {
        removed.append(identifiers)
    }
}

private final class LockedBox<T>: @unchecked Sendable {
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

private final class MockLoopbackServer: @unchecked Sendable {
    private let listenFD: Int32
    let port: UInt16
    private let queue = DispatchQueue(label: "town.vapor.app.test-server", attributes: .concurrent)
    private let lock = NSLock()
    private var stopped = false
    private let handler: @Sendable (String, Int32) -> Void

    init(handler: @escaping @Sendable (String, Int32) -> Void) throws {
        self.handler = handler
        let fd = Darwin.socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { throw NSError(domain: "MockServer", code: Int(errno)) }
        var reuse: Int32 = 1
        _ = setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &reuse, socklen_t(MemoryLayout<Int32>.size))

        var addr = sockaddr_in()
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = 0
        addr.sin_addr.s_addr = inet_addr("127.0.0.1")

        let bindOK = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) == 0
            }
        }
        guard bindOK, Darwin.listen(fd, 16) == 0 else {
            _ = Darwin.close(fd)
            throw NSError(domain: "MockServer", code: Int(errno))
        }

        var boundAddr = sockaddr_in()
        var addrLen = socklen_t(MemoryLayout<sockaddr_in>.size)
        _ = withUnsafeMutablePointer(to: &boundAddr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.getsockname(fd, $0, &addrLen)
            }
        }
        self.listenFD = fd
        self.port = UInt16(bigEndian: boundAddr.sin_port)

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
    }

    private func acceptLoop() {
        while true {
            var pfd = pollfd(fd: listenFD, events: Int16(POLLIN), revents: 0)
            let ready = Darwin.poll(&pfd, 1, 200)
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
                var buf = [UInt8](repeating: 0, count: 4096)
                let n = Darwin.recv(clientFD, &buf, buf.count, 0)
                let req = n > 0 ? String(decoding: buf[0..<n], as: UTF8.self) : ""
                handler(req, clientFD)
                _ = Darwin.close(clientFD)
            }
        }
    }
}

private func sendText(_ fd: Int32, _ text: String) {
    let data = Data(text.utf8)
    data.withUnsafeBytes { raw in
        guard let base = raw.baseAddress else { return }
        var sent = 0
        while sent < raw.count {
            let n = Darwin.send(fd, base.advanced(by: sent), raw.count - sent, 0)
            if n <= 0 { break }
            sent += n
        }
    }
}

private func currentPhysicalFootprintBytes() -> UInt64 {
    var info = task_vm_info_data_t()
    var count = mach_msg_type_number_t(MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<natural_t>.size)
    let result = withUnsafeMutablePointer(to: &info) { ptr in
        ptr.withMemoryRebound(to: integer_t.self, capacity: Int(count)) { intPtr in
            task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), intPtr, &count)
        }
    }
    guard result == KERN_SUCCESS else { return 0 }
    return info.phys_footprint
}

// MARK: - Tests

final class VaporAppTests: XCTestCase {
    func testTerminalFocusUsesPurple() {
        for palette in [TerminalPalette.dark, .light] {
            XCTAssertGreaterThan(palette.cursor.b, palette.cursor.r)
            XCTAssertGreaterThan(palette.cursor.r, palette.cursor.g)
        }
    }

    // MARK: Endpoint & Wire Models

    func testDaemonEndpointAcceptsLocalAndRejectsRemote() {
        XCTAssertEqual(DaemonEndpoint.parse("http://127.0.0.1:7845"), .tcp(host: "127.0.0.1", port: 7845))
        XCTAssertEqual(DaemonEndpoint.parse("http://localhost:8080/"), .tcp(host: "localhost", port: 8080))
        XCTAssertEqual(DaemonEndpoint.parse("http://[::1]:7845"), .tcp(host: "::1", port: 7845))
        XCTAssertEqual(DaemonEndpoint.parse("unix:///tmp/vapord.sock"), .unix(path: "/tmp/vapord.sock"))

        XCTAssertNil(DaemonEndpoint.parse("http://example.com:7845"))
        XCTAssertNil(DaemonEndpoint.parse("http://192.168.1.5:7845"))
        XCTAssertNil(DaemonEndpoint.parse("https://127.0.0.1:7845"))
        XCTAssertNil(DaemonEndpoint.parse("unix://relative.sock"))
        XCTAssertNil(DaemonEndpoint.parse("http://127.0.0.1:7845\r\nX-Injected: 1"))
    }

    // [screen.restart] The daemon refuses a different format with HTTP 426, even for the same release.
    func testMenuBarReplaysTheDaemonsHomeFeed() throws {
        struct Sample: Decodable {
            let format: UInt32
            let events: [HomeEvent]
        }
        let source = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("../../../../crates/vapor-proto/fixtures/home-feed.json").standardizedFileURL
        let sample = try JSONDecoder().decode(Sample.self, from: Data(contentsOf: source))
        XCTAssertEqual(homeWireFormat, sample.format)
        let expected = [["a", "b"], ["a", "b"], [], [], ["c", "d"]]
        // [work.visible] The second event omits work. The third clears it.
        let owners: [[WorkSummary.Owner]] = [[.session("a")], [.session("a")], [], [], [.mission("m")]]
        XCTAssertEqual(sample.events.count, expected.count)
        var state = HomeFeedState()
        for (index, pair) in zip(sample.events, expected).enumerated() {
            XCTAssertEqual(state.apply(pair.0), index != 3)
            XCTAssertEqual(state.needs.map(\.id), pair.1)
            XCTAssertEqual(state.work.map(\.owner), owners[index])
            XCTAssertEqual(state.version, [1, 2, 3, 3, 1][index])
        }
        XCTAssertEqual(state.rex, .connected)
        XCTAssertEqual(state.needs.map(\.kind), [.checkSession, .missionResult])
    }

    // [work.request] A failed read carries references, never instructions a person could act on.
    func testWorkAvailabilityFollowsTheHomeFeed() throws {
        let lines = """
        {"all":{"version":1,"needs":[],"work_status":{"unavailable":[]}}}
        {"change":{"version":2,"work_status":"current","work":[{"owner":{"session":"a"},"id":7,"title":"Review","status":"Waiting","next":"Check CI"}]}}
        {"change":{"version":3,"work":[],"work_status":{"unavailable":[[{"session":"a"},7],[{"mission":"a"},8]]}}}
        {"change":{"version":4,"rex":"connected"}}
        {"change":{"version":5,"work_status":"current"}}
        {"change":{"version":6,"work":[{"owner":{"mission":"a"},"id":8,"title":"Review","status":"Waiting","next":"Check CI"}]}}
        {"change":{"version":7,"work":[]}}
        {"all":{"version":1,"needs":[]}}
        """
        var state = HomeFeedState()
        var stream = HomeFeedStream()
        var frames: [HomeFeedState] = []
        XCTAssertTrue(stream.receive(Data((lines + "\n").utf8), state: &state, decoder: JSONDecoder()) {
            frames.append($0)
        })
        XCTAssertEqual(frames.map(\.version), [1, 2, 3, 4, 5, 6, 7, 1])
        guard frames.count == 8 else { return }
        XCTAssertEqual(frames[0].workStatus, .unavailable([]))
        XCTAssertEqual(frames[1].workStatus, .current)
        XCTAssertEqual(frames[1].work.map(\.id), [7])
        guard case .unavailable(let previous) = frames[2].workStatus else {
            return XCTFail("Expected the last work references")
        }
        XCTAssertEqual(previous.map(\.owner), [.session("a"), .mission("a")])
        XCTAssertEqual(previous.map(\.id), [7, 8])
        XCTAssertTrue(frames[2].work.isEmpty)
        XCTAssertEqual(frames[3].workStatus, frames[2].workStatus)
        XCTAssertEqual(frames[4].workStatus, .current)
        XCTAssertTrue(frames[4].work.isEmpty)
        XCTAssertEqual(frames[5].work.map(\.id), [8])
        XCTAssertTrue(frames[6].work.isEmpty)
        XCTAssertEqual(frames[7].workStatus, .current)
        for bad in [#"{"unavailable":[[{"session":"a"}]]}"#, #"{"unavailable":[[{"mission":"a"},7,8]]}"#, #""unknown""#] {
            XCTAssertThrowsError(try JSONDecoder().decode(WorkStatus.self, from: Data(bad.utf8)))
        }
    }

    // [missions.list]
    func testMissionChecksFollowTheHomeFeed() throws {
        let json = """
        {"id":"m1","title":"Check DNS","state":"resting",
         "checks":{"required":[{"id":"dns","digest":"abc"}],"problem":"Replay dns."}}
        """
        let decoder = JSONDecoder()
        let mission = try decoder.decode(MissionSummary.self, from: Data(json.utf8))
        XCTAssertEqual(mission.checks?.required.first?.id, "dns")
        XCTAssertEqual(mission.checks?.problem, "Replay dns.")
    }

    func testHomeFeedDecodingAndIncrementalApply() throws {
        let allLine = """
        {"all":{"version":1,"rex":"connected","needs":[{"id":"n1","kind":"permission","from":"Rotate keys","session":"s-1","text":"Run make keys","reply":{"with":"one","answers":[{"id":"allow","label":"Allow"}]},"since":100,"seen":"v1"}],"missions":[{"id":"m1","title":"Check DNS","state":{"waiting_for_usage":{"until":999}},"status":"Waiting","failed":false}]}}
        """
        let changeLine = """
        {"change":{"version":2,"needs":[{"id":"n2","kind":"mission_result","from":"Check DNS","mission":"m1","text":"Mission finished","failed":false,"reply":{"with":"one","answers":[{"id":"archive","label":"Archive"}]},"since":200,"seen":"v2"}]}}
        """
        let decoder = JSONDecoder()
        var state = HomeFeedState()

        let first = try decoder.decode(HomeEvent.self, from: Data(allLine.utf8))
        XCTAssertTrue(state.apply(first))
        XCTAssertEqual(state.version, 1)
        XCTAssertEqual(state.rex, .connected)
        XCTAssertEqual(state.needs.count, 1)
        XCTAssertEqual(state.needs[0].kind, .permission)
        XCTAssertEqual(state.needs[0].openTarget, "s-1")
        XCTAssertEqual(state.missions.first?.state, .waitingForUsage(until: 999))
        XCTAssertNil(state.missions.first?.checks)

        let second = try decoder.decode(HomeEvent.self, from: Data(changeLine.utf8))
        XCTAssertTrue(state.apply(second))
        XCTAssertEqual(state.version, 2)
        XCTAssertEqual(state.needs.count, 1)
        XCTAssertEqual(state.needs[0].kind, .missionResult)
        XCTAssertEqual(NotificationCoordinator.makePayload(for: state.needs[0]).subtitle, "Mission result")
        XCTAssertEqual(state.needs[0].openTarget, "m1")

        // Out-of-order version gap is rejected so the watcher reopens cleanly.
        let skipped = HomeEvent.change(HomeChange(version: 4))
        XCTAssertFalse(state.apply(skipped))
        XCTAssertEqual(state.version, 2)
    }

    // MARK: Notification Coordinator

    // [queue.unsure] [missions.stop]
    func testBannerOnlyClaimsWhatTheRequestEstablishes() {
        let pane = Need(id: "pane", kind: .checkSession, from: "Build", session: "s",
                        mission: "m", text: "Waiting for your answer", reply: .pane)
        let report = Need(id: "report", kind: .review, from: "Build", mission: "m",
                          text: "Mission report\nTwo workers remain.", reply: .one([]))
        let error = Need(id: "error", kind: .review, from: "Build", session: "s",
                         mission: "m", text: "A worker stopped.", failed: true)
        for (need, expected) in [(pane, "Check the session"), (report, "Ready for review"), (error, "Needs review")] {
            let payload = NotificationCoordinator.makePayload(for: need)
            XCTAssertEqual(payload.subtitle, expected)
            XCTAssertFalse(payload.body.contains("Waiting for your answer"))
            XCTAssertEqual(payload.target, need.session ?? need.mission)
            XCTAssertEqual(payload.isBlocking, need.id == "pane")
        }
    }

    func testLiveQuestionTextStaysOutOfBanners() {
        let need = Need(id: "q", kind: .question, from: "Build", session: "s",
                        text: "private canary", reply: .text, seen: "question-instance-1")
        let banner = NotificationCoordinator.makePayload(for: need)
        XCTAssertFalse(banner.body.contains("canary"))
        XCTAssertEqual(banner.subtitle, "Needs an answer")
    }

    // [queue.changed] No user text belongs in a locked-screen notification.
    func testTheSystemSeesCategoriesAndOpaqueHandlesOnly() {
        let routes = BannerRoutes()
        for kind in [NeedKind.permission, .question, .checkSession, .usage, .signIn, .review, .missionResult, .unknown] {
            let need = Need(id: "secret.id", kind: kind, from: "secret.title", session: "secret.session",
                            mission: "secret.mission", text: "**secret.command**", detail: "secret.detail",
                            held: "secret.held", care: true, unchecked: true, seen: "secret.version")
            let payload = NotificationCoordinator.makePayload(for: need)
            let request = routes.request(payload)
            let content = request.content
            XCTAssertEqual(content.title, "Vapor")
            XCTAssertFalse(content.body.isEmpty || content.subtitle.isEmpty)
            for field in [content.title, content.body, content.subtitle, request.identifier,
                          content.threadIdentifier, String(describing: content.userInfo)] {
                XCTAssertFalse(field.contains("secret"))
            }
            XCTAssertEqual(content.userInfo.count, 1)
            XCTAssertEqual(routes.destination(identifier: request.identifier,
                                               occurrence: content.userInfo["occurrence"] as? String), payload)
        }
    }

    // [queue.changed] A replacement retires its predecessor even when the text is identical.
    func testOnlyTheLiveOccurrenceOfABannerCanLocateAnything() throws {
        let routes = BannerRoutes()
        func banner(_ seen: String) -> NotificationPayload {
            NotificationCoordinator.makePayload(for: Need(id: "p", kind: .permission, from: "Build",
                session: "s", text: "Run tests", seen: seen))
        }
        let first = routes.request(banner("1"))
        let old = try XCTUnwrap(first.content.userInfo["occurrence"] as? String)
        let newer = routes.request(banner("2"))
        let current = try XCTUnwrap(newer.content.userInfo["occurrence"] as? String)
        XCTAssertEqual(newer.identifier, first.identifier)
        XCTAssertNotEqual(old, current)
        XCTAssertNil(routes.destination(identifier: first.identifier, occurrence: old))
        XCTAssertNil(routes.destination(identifier: newer.identifier, occurrence: nil))
        XCTAssertNil(routes.destination(identifier: "wrong", occurrence: current))
        XCTAssertNil(BannerRoutes().destination(identifier: newer.identifier, occurrence: current))
        XCTAssertEqual(routes.destination(identifier: newer.identifier, occurrence: current), banner("2"))
        XCTAssertEqual(routes.remove([banner("2").identifier]), [newer.identifier])
        XCTAssertNil(routes.destination(identifier: newer.identifier, occurrence: current))
        XCTAssertTrue(routes.remove([banner("2").identifier]).isEmpty)
    }

    // [queue.person-answers] The person has asked the agent for evidence.
    func testRequestForEvidenceRetiresTheBannerUntilTheRevisedDecisionArrives() throws {
        let deliverer = RecordingDeliverer()
        let coordinator = NotificationCoordinator(deliverer: deliverer)
        func show(_ items: [Need], front: Bool = false) -> BadgeState {
            coordinator.process(needs: items, connection: .connected(rex: .connected),
                                isPopoverVisible: false, isRexFrontmost: front)
        }
        func item(_ id: String, requested: Bool, kind: String = "question") throws -> Need {
            let raw = """
            {"id":"\(id)","kind":"\(kind)","from":"Build","text":"Which layout?",
             "seen":"\(requested ? "2" : "1")","reply":{"with":"\(requested ? "pane" : "one")"},
             "decision":{"requested":\(requested),"comparison":true}}
            """
            return try JSONDecoder().decode(Need.self, from: Data(raw.utf8))
        }
        let first = try item("q", requested: false)
        let waiting = try item("q", requested: true)
        let next = try item("revised", requested: false)
        _ = show([])
        XCTAssertEqual(show([first]).blockingCount, 1)
        let editing = try JSONDecoder().decode(Need.self, from: Data("""
        {"id":"q","kind":"question","from":"Build","text":"Which layout?",
         "seen":"question-pane-00000000000000000000000000000007","reply":{"with":"one"},
         "decision":{"requested":false,"comparison":true,"original":"1"}}
        """.utf8))
        XCTAssertEqual(show([editing]).blockingCount, 1)
        XCTAssertEqual(NotificationCoordinator.makePayload(for: editing).seen, first.seen)
        XCTAssertEqual(show([first]).blockingCount, 1)
        XCTAssertEqual(deliverer.delivered.count, 1)
        XCTAssertEqual(show([waiting], front: true).totalNeeds, 0)
        XCTAssertFalse(coordinator.hasDeferredQuestions)
        XCTAssertEqual(deliverer.removed, [["vapor.need.q"]])
        XCTAssertEqual(show([waiting]).totalNeeds, 0)
        XCTAssertEqual(deliverer.delivered.count, 1)
        XCTAssertEqual(show([next]).blockingCount, 1)
        XCTAssertEqual(deliverer.delivered.map(\.needID), ["q", "revised"])
        let permission = try item("p", requested: true, kind: "permission")
        XCTAssertEqual(show([waiting, permission]).blockingCount, 1)
        XCTAssertEqual(deliverer.delivered.last?.needID, "p")
    }

    // [queue.changed] Losing a form and waiting for a receipt both retire its banner.
    func testAnAnswerOrDisconnectWithdrawsTheQuestionWithoutAnotherAlert() {
        for answered in [true, false] {
            let deliverer = RecordingDeliverer()
            let coordinator = NotificationCoordinator(deliverer: deliverer)
            func show(_ items: [Need]) {
                coordinator.process(needs: items, connection: .connected(rex: .connected),
                                    isPopoverVisible: false, isRexFrontmost: false)
            }
            func item(_ kind: NeedKind, _ reply: NeedReply, _ seen: String) -> Need {
                Need(id: "q", kind: kind, from: "Build", session: "s",
                     text: "Continue?", reply: reply, seen: seen)
            }
            show([])
            show([item(.question, .text, "question-1")])
            XCTAssertEqual(deliverer.delivered.map(\.subtitle), ["Needs an answer"])
            if answered {
                show([item(.checkSession, .one([]), "question-1")])
                XCTAssertEqual(deliverer.removed, [["vapor.need.q"]])
            }
            show([item(.checkSession, .pane, "1")])
            XCTAssertEqual(deliverer.removed, [["vapor.need.q"]])
            XCTAssertEqual(deliverer.delivered.count, 1)
            if !answered {
                show([item(.question, .text, "question-1")])
                XCTAssertEqual(deliverer.delivered.count, 1)
            }
            show([item(.question, .text, "question-2")])
            XCTAssertEqual(deliverer.delivered.count, 2)
        }
    }

    // [queue.unsure] An interrupted form keeps its version while its controls are away.
    func testSuspendedFormWithdrawsItsBannerAndResumesWithoutAnAlert() {
        let deliverer = RecordingDeliverer()
        let coordinator = NotificationCoordinator(deliverer: deliverer)
        func show(_ items: [Need]) {
            coordinator.process(needs: items, connection: .connected(rex: .connected),
                                isPopoverVisible: false, isRexFrontmost: false)
        }
        let form = Need(id: "q", kind: .question, from: "Build", text: "Which file?", seen: "question-1")
        let pane = Need(id: "q", kind: .checkSession, from: "Build", text: "Open session",
                        reply: .pane, seen: form.seen)
        show([])
        show([form])
        show([pane])
        XCTAssertEqual(deliverer.removed, [["vapor.need.q"]])
        show([pane])
        show([form])
        XCTAssertEqual(deliverer.delivered.count, 1)
        show([Need(id: "q", kind: .question, from: "Build", text: "Which branch?", seen: "question-2")])
        XCTAssertEqual(deliverer.delivered.count, 2)

        // A question first seen in Rex has yet to alert outside it.
        show([])
        coordinator.process(needs: [form], connection: .connected(rex: .connected),
                            isPopoverVisible: false, isRexFrontmost: true)
        show([pane])
        XCTAssertEqual(deliverer.delivered.count, 2)
        show([form])
        XCTAssertEqual(deliverer.delivered.count, 3)
    }

    // [queue.changed] A renewal must neither leave the command on screen
    // during the gap nor sound another alert when its choices return.
    func testPermissionPollRenewalWithdrawsTheBannerAndAlertsOnlyForANewMenu() {
        let deliverer = RecordingDeliverer()
        let coordinator = NotificationCoordinator(deliverer: deliverer)
        func show(_ items: [Need]) {
            coordinator.process(needs: items, connection: .connected(rex: .connected),
                                isPopoverVisible: false, isRexFrontmost: false)
        }
        func command(_ number: Int) -> Need {
            Need(id: "p", kind: .permission, from: "Build", session: "s",
                 text: number == 1 ? "Run cargo test" : "Run cargo build",
                 reply: .one([Answer(id: "allow_once", label: "Allow once")]),
                 seen: "permission-instance-\(number)")
        }
        let away = Need(id: "p", kind: .checkSession, from: "Build", session: "s",
                        text: "Open session", reply: .pane, seen: command(1).seen)
        show([])
        show([command(1)])
        show([away])
        XCTAssertEqual(deliverer.removed, [["vapor.need.p"]])
        show([away])
        show([command(1)])
        XCTAssertEqual(deliverer.delivered.count, 1)
        show([command(2)])
        XCTAssertEqual(deliverer.delivered.map(\.subtitle), ["Needs permission", "Needs permission"])
        XCTAssertEqual(deliverer.delivered.last?.seen, "permission-instance-2")
        XCTAssertFalse(deliverer.delivered.last?.body.contains("cargo") == true)
    }

    // [queue.changed] On a broken feed the watcher can supply its previous snapshot.
    func testLostFeedWithdrawsStaleBannersAndWaitsForFreshVersions() {
        for loss in [DaemonConnectionState.offline("Disconnected"), .offline("Feed out of sync."), .formatMismatch] {
            let deliverer = RecordingDeliverer()
            let coordinator = NotificationCoordinator(deliverer: deliverer)
            @discardableResult
            func show(_ items: [Need], _ connection: DaemonConnectionState = .connected(rex: .connected)) -> BadgeState {
                coordinator.process(needs: items, hasSnapshot: connection != .formatMismatch, connection: connection,
                                    isPopoverVisible: false, isRexFrontmost: false)
            }
            let form = Need(id: "q", kind: .question, from: "Build", text: "Which file?", seen: "question-1")
            show([])
            show([form])
            XCTAssertEqual(show(loss == .formatMismatch ? [] : [form], loss).totalNeeds, 0)
            XCTAssertEqual(deliverer.removed, [["vapor.need.q"]])
            XCTAssertEqual(show([form]).blockingCount, 1)
            XCTAssertEqual(deliverer.delivered.count, 1)
            show([Need(id: "q", kind: .question, from: "Build", text: "Which branch?", seen: "question-2")])
            XCTAssertEqual(deliverer.delivered.count, 2)
        }
    }

    // [missions.stop] A temporarily missing mission cannot announce the same result twice.
    func testMissionResultReturnsAfterAnEmptyFrameWithoutAnotherAlert() {
        let deliverer = RecordingDeliverer()
        let coordinator = NotificationCoordinator(deliverer: deliverer)
        func show(_ items: [Need]) {
            coordinator.process(needs: items, connection: .connected(rex: .connected),
                                isPopoverVisible: false, isRexFrontmost: false)
        }
        func result(_ version: String) -> Need {
            Need(id: "m", kind: .missionResult, from: "Build", mission: "one", text: "Done", seen: version)
        }
        show([])
        show([result("1")])
        show([])
        XCTAssertEqual(deliverer.removed, [["vapor.need.m"]])
        show([result("1")])
        XCTAssertEqual(deliverer.delivered.count, 1)
        show([result("2")])
        XCTAssertEqual(deliverer.delivered.count, 2)

        // Startup can list the result before the mission read has warmed up.
        let restored = NotificationCoordinator(deliverer: deliverer)
        for items in [[result("2")], [], [result("2")]] {
            restored.process(needs: items, connection: .connected(rex: .connected),
                             isPopoverVisible: false, isRexFrontmost: false)
        }
        XCTAssertEqual(deliverer.delivered.count, 2)
    }

    // [queue.next] [queue.changed]
    func testBrowserStepReplacesAnEarlierBannerEvenWhileRexIsVisible() {
        let deliverer = RecordingDeliverer()
        let coordinator = NotificationCoordinator(deliverer: deliverer)
        func show(_ items: [Need], inRex: Bool = false) {
            _ = coordinator.process(needs: items, connection: .connected(rex: .connected),
                                    isPopoverVisible: false, isRexFrontmost: inRex)
        }
        func step(_ revision: String) -> Need {
            Need(id: "garden", kind: .signIn, from: "Read the report", session: "tab",
                 text: "Select an element in Vapor Browser.",
                 reply: .one([Answer(id: "open", label: "Open browser", opens: true)]), seen: revision)
        }
        show([])
        show([step("a")])
        XCTAssertEqual(deliverer.delivered.first?.subtitle, "Needs you in Vapor Browser")
        show([step("b")], inRex: true)
        XCTAssertEqual(deliverer.removed, [["vapor.need.garden"]])
        show([step("b")])
        XCTAssertEqual(deliverer.delivered.count, 1)
        show([step("c")])
        XCTAssertEqual(deliverer.delivered.count, 2)
        let login = Need(id: "login", kind: .signIn, from: "Work", text: "Sign in again.")
        XCTAssertEqual(NotificationCoordinator.makePayload(for: login).subtitle, "Needs sign-in")
        let page = Need(id: "login", kind: .signIn, from: "Work",
                        text: "Enter any code on Claude’s page in Vapor Browser.",
                        reply: .one([Answer(id: "open", label: "Open browser", opens: true)]), seen: "waiting")
        show([page])
        XCTAssertEqual(deliverer.delivered.last?.subtitle, "Needs you in Vapor Browser")
        XCTAssertNil(deliverer.delivered.last?.target)
        show([page])
        XCTAssertEqual(deliverer.delivered.count, 3)
        show([login])
        XCTAssertEqual(deliverer.delivered.last?.subtitle, "Needs sign-in")
        XCTAssertEqual(deliverer.delivered.count, 4)
    }

    // [queue.next] A question asked while another pane is in front can outlive that pane.
    func testUnansweredQuestionsReturnOnceAfterLeavingRexOrVapor() {
        for (popover, rex) in [(true, false), (false, true), (true, true)] {
            let deliverer = RecordingDeliverer()
            let coordinator = NotificationCoordinator(deliverer: deliverer)
            func ask(_ id: String, _ seen: String) -> Need {
                Need(id: id, kind: .question, from: "Build", text: "Choose \(seen)", seen: seen)
            }
            func show(_ needs: [Need], quiet: Bool = false, connected: Bool = true) {
                let badge = coordinator.process(
                    needs: needs, connection: connected ? .connected(rex: .connected) : .connecting,
                    isPopoverVisible: quiet && popover, isRexFrontmost: quiet && rex
                )
                XCTAssertEqual(badge.blockingCount, needs.count)
            }

            let old = ask("old", "original")
            show([old])
            show([old, ask("q", "one"), ask("gone", "removed")], quiet: true)
            let pending = [ask("q", "two"), old]
            show(pending, quiet: true)
            show([], connected: false)
            XCTAssertTrue(deliverer.delivered.isEmpty)
            show(pending)
            show(pending)
            show(pending, quiet: true)
            show(pending)
            XCTAssertEqual(deliverer.delivered.map(\.seen), ["two"])
            show([])
            XCTAssertEqual(deliverer.removed, [["vapor.need.q"]])
        }
    }

    // [queue.changed] The first delta after reconnect has no base on that connection.
    func testReconnectCannotApplyADeltaToThePreviousConnection() throws {
        let attempt = LockedBox(0)
        let server = try MockLoopbackServer { _, fd in
            let n = attempt.withLock { $0 += 1; return $0 }
            let headers = "HTTP/1.0 200 OK\r\nContent-Type: application/x-ndjson\r\n\r\n"
            let initial = #"{"all":{"version":1,"rex":"connected","needs":[],"work_status":{"unavailable":[[{"session":"a"},7]]}}}"#
            let update = #"{"change":{"version":2,"needs":[{"id":"q","kind":"question","from":"Test","text":"Which file?","seen":"1"}]}}"#
            switch n {
            case 1: sendText(fd, headers + initial + "\n")
            case 2: sendText(fd, headers + update + "\n")
            default: sendText(fd, headers + initial + "\n" + update + "\n")
            }
        }
        defer { server.stop() }
        let client = DaemonClient(endpoint: .tcp(host: "127.0.0.1", port: server.port), tokenProvider: { "test" })
        let ready = XCTestExpectation(description: "A question after the next full snapshot")
        let received = LockedBox<[Int]>([])
        let connecting = LockedBox(0)
        let watcher = HomeFeedWatcher(client: client) { state, connection in
            if case .offline = connection {
                XCTAssertTrue(state.work.isEmpty)
                XCTAssertEqual(state.workStatus, .current)
            }
            if connection == .connecting { connecting.withLock { $0 += 1 } }
            guard case .connected = connection, state.needs.first?.id == "q" else { return }
            let n = attempt.withLock { $0 }
            received.withLock { $0.append(n) }
            if n == 3 { ready.fulfill() }
        }
        watcher.start()
        defer { watcher.stop() }
        wait(for: [ready], timeout: 8)
        XCTAssertEqual(received.withLock { $0 }, [3])
        XCTAssertEqual(connecting.withLock { $0 }, 1, "Keep the last failure visible during retries")
    }

    func testNotificationsDeduplicateSuppressAndClearResolved() {
        let deliverer = RecordingDeliverer()
        let coordinator = NotificationCoordinator(deliverer: deliverer)

        let existing = Need(
            id: "old-1",
            kind: .question,
            from: "Existing session",
            session: "s-old",
            text: "Should we deploy?",
            seen: "1"
        )
        let initialBadge = coordinator.process(
            needs: [existing],
            connection: .connected(rex: .connected),
            isPopoverVisible: false,
            isRexFrontmost: false
        )
        XCTAssertEqual(initialBadge.blockingCount, 1)
        XCTAssertEqual(initialBadge.reviewCount, 0)
        XCTAssertTrue(deliverer.delivered.isEmpty)

        let perm = Need(
            id: "perm-1",
            kind: .permission,
            from: "Fix build",
            session: "s-2",
            text: "Run cargo test",
            held: "Needs approval",
            seen: "1"
        )
        let b2 = coordinator.process(
            needs: [existing, perm],
            connection: .connected(rex: .connected),
            isPopoverVisible: false,
            isRexFrontmost: false
        )
        XCTAssertEqual(b2.blockingCount, 2)
        XCTAssertEqual(deliverer.delivered.count, 1)
        XCTAssertEqual(deliverer.delivered[0].subtitle, "Needs permission")
        XCTAssertEqual(deliverer.delivered[0].target, "s-2")
        XCTAssertFalse(deliverer.delivered[0].body.contains("Run cargo test"))

        // Duplicate snapshot does not re-notify.
        _ = coordinator.process(
            needs: [existing, perm],
            connection: .connected(rex: .connected),
            isPopoverVisible: false,
            isRexFrontmost: false
        )
        XCTAssertEqual(deliverer.delivered.count, 1)

        // Popover open suppresses pop-up banners while keeping badge accurate.
        let finishedMission = Need(
            id: "mis-done",
            kind: .missionResult,
            from: "Check DNS",
            mission: "m-dns",
            text: "DNS records verified",
            failed: false,
            seen: "1"
        )
        let b3 = coordinator.process(
            needs: [existing, perm, finishedMission],
            connection: .connected(rex: .connected),
            isPopoverVisible: true,
            isRexFrontmost: false
        )
        XCTAssertEqual(b3.blockingCount, 2)
        XCTAssertEqual(b3.reviewCount, 1)
        XCTAssertEqual(deliverer.delivered.count, 1)

        // Mission failed notifies and clears resolved `perm-1`.
        let failedMission = Need(
            id: "mis-fail",
            kind: .missionResult,
            from: "Overnight build",
            mission: "m-build",
            text: "Reached check limit",
            failed: true,
            seen: "1"
        )
        let b4 = coordinator.process(
            needs: [failedMission],
            connection: .connected(rex: .connected),
            isPopoverVisible: false,
            isRexFrontmost: false
        )
        XCTAssertEqual(b4.blockingCount, 0)
        XCTAssertEqual(b4.reviewCount, 1)
        XCTAssertEqual(b4.failedCount, 1)
        XCTAssertEqual(deliverer.delivered.count, 2)
        XCTAssertEqual(deliverer.delivered[1].subtitle, "Mission failed")
        XCTAssertEqual(deliverer.delivered[1].target, "m-build")
        XCTAssertEqual(deliverer.removed.last, ["vapor.need.perm-1"])
    }

    // [shepherd.disk]
    func testShepherdReviewKeepsTheBadgeWithoutInterruptingWorkInRex() {
        let item = Need(
            id: "disk",
            kind: .review,
            from: "Vapor",
            text: "Disk space fell below your reserve.",
            seen: "1"
        )
        for (popover, rex) in [(true, false), (false, true), (false, false)] {
            let deliverer = RecordingDeliverer()
            let coordinator = NotificationCoordinator(deliverer: deliverer)
            func show(_ needs: [Need], popover: Bool = false, rex: Bool = false) -> BadgeState {
                coordinator.process(
                    needs: needs,
                    connection: .connected(rex: .connected),
                    isPopoverVisible: popover,
                    isRexFrontmost: rex
                )
            }

            _ = show([])
            let badge = show([item], popover: popover, rex: rex)
            XCTAssertEqual(badge.blockingCount, 0)
            XCTAssertEqual(badge.reviewCount, 1)
            _ = show([item])
            let banners = popover || rex ? 0 : 1
            XCTAssertEqual(deliverer.delivered.count, banners)
            XCTAssertNil(deliverer.delivered.first?.target)
            XCTAssertEqual(show([]).reviewCount, 0)
            XCTAssertEqual(deliverer.removed.count, banners)
        }
    }

    // [queue.changed] Delayed submissions belong to the version that failed.
    func testFailedBannersRetryOnceUnlessReplacedWithdrawnOrDenied() {
        var later: [() -> Void] = []
        let submissions = BannerSubmissions { later.append($0) }
        var attempts: [String] = []
        func send(_ id: String, _ result: BannerSubmissions.Result) {
            submissions.send(id) { completion in
                attempts.append(id)
                completion(result)
            }
        }
        send("retry", .failed)
        send("gone", .failed)
        send("changed", .failed)
        send("denied", .denied)
        send("ok", .accepted)
        submissions.cancel(["gone"])
        send("changed", .accepted)
        XCTAssertEqual(later.count, 3)
        let first = later
        later.removeAll()
        first.forEach { $0() }
        XCTAssertTrue(later.isEmpty)
        XCTAssertEqual(attempts, ["retry", "gone", "changed", "denied", "ok", "changed", "retry"])
    }

    // [queue.changed] Enumerate every order consistent with two asynchronous failures,
    // the two deadlines, a replacement, a withdrawal, a disconnect, and a visibility change.
    // A deadline can pass even if a stale callback correctly scheduled nothing.
    func testEveryBannerRetryInterleaving() {
        enum Event: CaseIterable {
            case failA, dueA, replace, failB, dueB, withdraw, hide, show, disconnect, reconnect

            var after: Event? {
                switch self {
                case .dueA: return .failA
                case .failB, .withdraw: return .replace
                case .dueB: return .failB
                case .show: return .hide
                case .reconnect: return .disconnect
                default: return nil
                }
            }
        }

        var schedule: [Event] = []
        var count = 0
        func replay() -> Bool {
            var quiet = false, online = true
            var current: Int? = 0
            var due = [false, false], used = [false, false]
            var timers: [Int: () -> Void] = [:]
            var responses: [Int: (BannerSubmissions.Result) -> Void] = [:]
            var attempts: [Int] = []
            var responding = 0
            let submissions = BannerSubmissions { timers[responding] = $0 }
            submissions.mayRetry = { online && !quiet }
            func send(_ revision: Int) {
                var first = true
                submissions.send("question") { completion in
                    if first {
                        first = false
                        responses[revision] = completion
                    } else {
                        attempts.append(revision)
                        completion(.failed)
                    }
                }
            }
            send(0)
            for event in schedule {
                switch event {
                case .failA, .failB:
                    responding = event == .failA ? 0 : 1
                    responses.removeValue(forKey: responding)?(.failed)
                case .dueA, .dueB:
                    let index = event == .dueA ? 0 : 1
                    due[index] = true
                    timers.removeValue(forKey: index)?()
                case .replace:
                    current = 1
                    send(1)
                case .withdraw:
                    current = nil
                    submissions.cancel(["question"])
                case .hide: quiet = true
                case .show: quiet = false; submissions.resume()
                case .disconnect: online = false
                case .reconnect: online = true; submissions.resume()
                }

                // The reference rule has no timers, UUIDs, or pending submissions.
                if let i = current, online && !quiet && due[i] && !used[i] {
                    guard attempts == [i] else { return false }
                    used[i] = true
                } else if !attempts.isEmpty {
                    return false
                }
                attempts.removeAll()
            }
            submissions.resume()
            return attempts.isEmpty && timers.isEmpty
        }

        func explore() -> Bool {
            if schedule.count == Event.allCases.count {
                count += 1
                return replay()
            }
            for event in Event.allCases where !schedule.contains(event) {
                if let prior = event.after, !schedule.contains(prior) { continue }
                schedule.append(event)
                if !explore() { return false }
                schedule.removeLast()
            }
            return true
        }
        guard explore() else { return XCTFail("Wrong retry in \(schedule)") }
        XCTAssertEqual(count, 56_700)
    }

    // MARK: Daemon HTTP/1.0 Client & Feed Watcher

    func testDaemonClientOpenInRexHandlesGoneFallbackAndAuthRetry() throws {
        let requests = LockedBox<[String]>([])
        let rexOpened = LockedBox<Int>(0)

        let server = try MockLoopbackServer { request, fd in
            let count = requests.withLock { list -> Int in
                list.append(request)
                return list.count
            }

            if request.hasPrefix("GET /v1/health") {
                sendText(fd, "HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{\"version\":\"0.8.5\"}")
            } else if request.hasPrefix("POST /v1/home/act") {
                if count == 2 {
                    sendText(fd, "HTTP/1.0 401 Unauthorized\r\n\r\n")
                } else if request.contains("\"do\":\"open\"") {
                    sendText(fd, "HTTP/1.0 200 OK\r\n\r\n{\"result\":\"refused\",\"why\":\"gone\",\"say\":\"Already closed\"}")
                } else {
                    sendText(fd, "HTTP/1.0 200 OK\r\n\r\n{\"result\":\"shown\",\"group\":\"g-home\"}")
                }
            }
        }
        defer { server.stop() }

        let client = DaemonClient(
            endpoint: .tcp(host: "127.0.0.1", port: server.port),
            tokenProvider: { "test-local-token" },
            openRexHandler: {
                rexOpened.withLock { $0 += 1 }
                return true
            }
        )

        let result = client.openInRex(target: "s-expired")
        if case .failure(let err) = result {
            XCTFail("Expected openInRex fallback to succeed, got: \(err.message)")
        }
        XCTAssertEqual(rexOpened.withLock { $0 }, 1)
    }

    // [screen.foot] A switch can work while Vapor can't save it. The feed often follows the reply.
    @MainActor
    func testAWakeWarningStaysOnlyBesideTheSwitchThatIsNotSaved() throws {
        _ = NSApplication.shared
        for (why, stays) in [("unsaved", true), ("failed", false), ("changed", false)] {
            let say = "This is the reason."
            let server = try MockLoopbackServer { request, fd in
                sendText(fd, request.hasPrefix("POST /v1/home/act")
                    ? "HTTP/1.0 200 OK\r\n\r\n{\"result\":\"refused\",\"why\":\"\(why)\",\"say\":\"\(say)\"}"
                    : "HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{\"version\":\"0.8.5\"}")
            }
            defer { server.stop() }
            let owner = VaporPopoverController(daemonClient: DaemonClient(
                endpoint: .tcp(host: "127.0.0.1", port: server.port), tokenProvider: { "test-local-token" }))
            func show(_ mode: WakeMode) {
                owner.wake = WakeState(mode: mode, support: "display")
            }
            func warned() -> Bool { owner.buildContextMenu().item(withTitle: say) != nil }

            show(.automatic)
            let keep = try XCTUnwrap(owner.buildContextMenu().item(withTitle: "Keep awake"))
            XCTAssertTrue(NSApplication.shared.sendAction(try XCTUnwrap(keep.action), to: keep.target, from: keep))
            let deadline = Date().addingTimeInterval(10)
            while !warned(), Date() < deadline {
                RunLoop.current.run(until: Date().addingTimeInterval(0.02))
            }
            XCTAssertTrue(warned(), why)
            // A switch that didn't change here can still change elsewhere.
            show(.awake)
            XCTAssertEqual(warned(), stays, why)
            show(.unlocked)
            XCTAssertFalse(warned(), why)
        }
    }

    // [queue.first] The socket can split a question or its UTF-8 characters at any byte.
    func testEverySplitOfAQuestionAndItsWithdrawal() {
        let snapshot = #"{"all":{"version":1,"needs":[]}}"#
        let open = #"{"change":{"version":2,"needs":[{"id":"n","kind":"question","from":"Task","text":"Café? 🌿","seen":"1"}]}}"#
        let close = #"{"change":{"version":3,"needs":[]}}"#
        let bytes = Data((snapshot + "\n\n" + open + "\n" + close + "\n").utf8)
        let decoder = JSONDecoder()
        for split in 0...bytes.count {
            var stream = HomeFeedStream(limit: open.utf8.count)
            var state = HomeFeedState()
            var published: [String] = []
            for chunk in [bytes[..<split], bytes[split...]] {
                XCTAssertTrue(stream.receive(chunk, state: &state, decoder: decoder) {
                    published.append($0.needs.first?.text ?? "")
                })
            }
            XCTAssertEqual(published, ["", "Café? 🌿", ""], "at byte \(split)")
        }
    }

    // [queue.changed] An invalid update must not clear a question or wait for a later update.
    func testOnlyACompleteSnapshotOrChangeAllowsAnIndefiniteWait() {
        var stream = HomeFeedStream()
        var state = HomeFeedState()
        let decoder = JSONDecoder()
        func receive(_ text: String) {
            XCTAssertTrue(stream.receive(Data(text.utf8), state: &state, decoder: decoder) { _ in })
        }
        XCTAssertTrue(stream.awaitingFrame)
        receive("\n")
        XCTAssertTrue(stream.awaitingFrame)
        receive("{\"all\":{\"version\":1,\"needs\":[]}}\n")
        XCTAssertFalse(stream.awaitingFrame)
        receive("{\"change\":{\"version\":")
        XCTAssertTrue(stream.awaitingFrame)
        receive("2,\"needs\":[]}}\n")
        XCTAssertFalse(stream.awaitingFrame)
    }

    func testBrokenFeedKeepsLastGoodQueueAndRequiresFreshSnapshot() {
        let snapshot = #"{"all":{"version":1,"needs":[{"id":"n","kind":"question","text":"Wait?","seen":"1","from":"Test"}]}}"#
        let decoder = JSONDecoder()
        for broken in [
            "{bad", #"{"change":{"version":3,"needs":[]}}"#, #"{"all":{"version":2}}"#,
            #"{"change":{"version":2,"needs":[{}]}}"#, String(repeating: "a", count: 201)
        ] {
            var state = HomeFeedState()
            var stream = HomeFeedStream(limit: 200)
            XCTAssertFalse(stream.receive(Data((snapshot + "\n" + broken + "\n").utf8),
                                          state: &state, decoder: decoder) { _ in })
            XCTAssertEqual(state.needs.first?.id, "n")
            XCTAssertEqual(state.version, 1)
        }
        var state = HomeFeedState()
        var stream = HomeFeedStream(limit: 8)
        XCTAssertTrue(stream.receive(Data("12345678".utf8), state: &state, decoder: decoder) { _ in })
        XCTAssertFalse(stream.receive(Data("9".utf8), state: &state, decoder: decoder) { _ in })
        XCTAssertTrue(state.apply(.all(HomeSnapshot(version: .max))))
        XCTAssertFalse(state.apply(.change(HomeChange(version: 0))))
    }

    func testFeedWatcherReopensAfterBadLineAndStopsCleanly() throws {
        let attempt = LockedBox<Int>(0)
        let server = try MockLoopbackServer { request, fd in
            guard request.hasPrefix("GET /v1/home/feed?format=\(homeWireFormat) HTTP/1.0\r\n") else { return }
            let n = attempt.withLock { count -> Int in
                count += 1
                return count
            }
            if n == 1 {
                // First connection sends malformed JSON, a valid snapshot, then drops abruptly.
                sendText(
                    fd,
                    "HTTP/1.0 200 OK\r\nContent-Type: application/x-ndjson\r\n\r\n" +
                    "{not-valid-json\n" +
                    "{\"all\":{\"version\":1,\"rex\":\"connected\",\"needs\":[],\"missions\":[]}}\n"
                )
            } else {
                // Second connection delivers version 2 update after reconnect.
                sendText(
                    fd,
                    "HTTP/1.0 200 OK\r\nContent-Type: application/x-ndjson\r\n\r\n" +
                    "{\"all\":{\"version\":1,\"rex\":\"connected\",\"needs\":[],\"missions\":[]}}\n" +
                    "{\"change\":{\"version\":2,\"needs\":[{\"id\":\"n9\",\"kind\":\"question\",\"from\":\"Session A\",\"text\":\"Continue?\",\"reply\":{\"with\":\"text\"},\"since\":1,\"seen\":\"s1\"}]}}\n"
                )
                Thread.sleep(forTimeInterval: 0.4)
            }
        }
        defer { server.stop() }

        let expectation = XCTestExpectation(description: "Reconnected and received version 2 change")
        let client = DaemonClient(
            endpoint: .tcp(host: "127.0.0.1", port: server.port),
            tokenProvider: { "tok" }
        )
        let watcher = HomeFeedWatcher(client: client) { state, conn in
            if state.version == 2, case .connected(.connected) = conn, state.needs.first?.id == "n9" {
                expectation.fulfill()
            }
        }
        watcher.start()
        wait(for: [expectation], timeout: 4.0)
        watcher.stop()
    }

    // [queue.first] Unrelated session updates advance the feed without redrawing the badge.
    func testQuestionAfterBurstOnlyPublishesChangesTheMenuBarReads() throws {
        let updates = (2...501).map { "{\"change\":{\"version\":\($0),\"live\":[]}}\n" }.joined()
        let server = try MockLoopbackServer { _, fd in
            sendText(fd, "HTTP/1.0 200 OK\r\nContent-Type: application/x-ndjson\r\n\r\n" +
                "{\"all\":{\"version\":1,\"rex\":\"connected\",\"needs\":[]}}\n" + updates +
                "{\"change\":{\"version\":502,\"needs\":[{\"id\":\"q\",\"kind\":\"question\",\"from\":\"Work\",\"text\":\"Choose?\",\"seen\":\"2\"}]}}\n"
            )
        }
        defer { server.stop() }
        let client = DaemonClient(endpoint: .tcp(host: "127.0.0.1", port: server.port), tokenProvider: { "test" })
        let ready = XCTestExpectation(description: "A question after 500 unrelated changes")
        let received = LockedBox(0)
        let watcher = HomeFeedWatcher(client: client) { state, connection in
            guard case .connected = connection else { return }
            received.withLock { $0 += 1 }
            if state.version == 502, state.needs.first?.id == "q" { ready.fulfill() }
        }
        watcher.start()
        defer { watcher.stop() }
        wait(for: [ready], timeout: 5)
        XCTAssertEqual(received.withLock { $0 }, 2)
    }

    // [screen.restart] A missing route does not prove that the formats differ.
    func testMissingFeedDoesNotRecommendAnAppUpdate() throws {
        let server = try MockLoopbackServer { _, fd in
            sendText(fd, "HTTP/1.0 404 Not Found\r\n\r\n")
        }
        defer { server.stop() }
        let client = DaemonClient(endpoint: .tcp(host: "127.0.0.1", port: server.port), tokenProvider: { "test" })
        let rejected = XCTestExpectation(description: "Unavailable feed")
        let watcher = HomeFeedWatcher(client: client) { state, connection in
            guard connection != .connecting else { return }
            defer { rejected.fulfill() }
            XCTAssertFalse(state.hasSnapshot)
            guard case .offline = connection else { return XCTFail("Unexpected state: \(connection)") }
        }
        watcher.start()
        defer { watcher.stop() }
        wait(for: [rejected], timeout: 3)
    }

    func testFeedWatcherReportsFormatMismatchOn426() throws {
        let server = try MockLoopbackServer { _, fd in
            sendText(fd, "HTTP/1.0 426 Upgrade Required\r\n\r\n")
        }
        defer { server.stop() }

        let expectation = XCTestExpectation(description: "Reported formatMismatch")
        let client = DaemonClient(
            endpoint: .tcp(host: "127.0.0.1", port: server.port),
            tokenProvider: { "tok" }
        )
        let watcher = HomeFeedWatcher(client: client) { _, conn in
            if conn == .formatMismatch {
                expectation.fulfill()
            }
        }
        watcher.start()
        wait(for: [expectation], timeout: 3.0)
        watcher.stop()
    }

    // MARK: libghostty-vt Terminal Engine

    func testGhosttyEngineTextColorsZeroScrollbackAndKittyGraphics() throws {
        let engine = try GhosttyTerminalEngine(cols: 40, rows: 10, cellWidthPx: 16, cellHeightPx: 32, isDark: true)
        defer { engine.close() }

        var ptyReplies: [String] = []
        engine.onWritePTY = { data in
            ptyReplies.append(String(decoding: data, as: UTF8.self))
        }

        let flood = (0..<50).map { "line-\($0)\r\n" }.joined()
        engine.writeVT(Data(flood.utf8))
        XCTAssertEqual(engine.scrollbackRowCount(), 0)

        engine.writeVT(Data("\u{1b}[?1049h\u{1b}[2J\u{1b}[H\u{1b}[1;38;2;232;93;42mVapor\u{1b}[0m ready".utf8))
        let lines = engine.plainTextLines()
        XCTAssertEqual(lines.first, "Vapor ready")

        // Malformed escapes & random binary bytes never crash or corrupt state.
        let badBytes = Data([0x1B, 0x5B, 0xFF, 0xFE, 0x1B, 0x5F, 0x47, 0x00, 0x9B, 0x39, 0x39, 0x39, 0x7A])
        engine.writeVT(badBytes)

        // Kitty graphics capability query (`pictures::ASK`).
        engine.writeVT(Data("\u{1b}_Gi=1,s=1,v=1,a=q,t=d,f=24;AAAA\u{1b}\\".utf8))
        XCTAssertTrue(
            ptyReplies.contains { $0.contains("i=1;OK") },
            "Expected Kitty graphics OK reply, got: \(ptyReplies)"
        )

        // 2x2 RGBA Kitty image transmit & placement.
        let rgba2x2 = Data([
            232, 93, 42, 255,   255, 255, 255, 128,
            0, 0, 0, 255,       52, 199, 89, 255,
        ]).base64EncodedString()
        engine.writeVT(Data("\u{1b}[2;1H\u{1b}_Ga=T,f=32,s=2,v=2,i=7,c=2,r=1,z=-1,q=2;\(rgba2x2)\u{1b}\\".utf8))

        var imageCache: [KittyImageCacheKey: CGImage] = [:]
        var foundPlacements: [KittyPlacement] = []
        engine.drawFrame(imageCache: &imageCache) { _, _, _, _, _, _, _, _, placements, images, _ in
            foundPlacements = placements
            XCTAssertEqual(images.count, 1)
            if let placement = placements.first {
                let key = KittyImageCacheKey(id: placement.imageID, generation: placement.imageGeneration)
                let cg = images[key]
                XCTAssertEqual(cg?.width, 2)
                XCTAssertEqual(cg?.height, 2)
            }
        }
        XCTAssertEqual(foundPlacements.count, 1)
        XCTAssertEqual(foundPlacements.first?.imageID, 7)

        // Clear pictures evicts cached CGImage immediately.
        engine.writeVT(Data("\u{1b}_Ga=d,d=A,q=2\u{1b}\\".utf8))
        engine.drawFrame(imageCache: &imageCache) { _, _, _, _, _, _, _, _, placements, images, _ in
            XCTAssertTrue(placements.isEmpty)
            XCTAssertTrue(images.isEmpty)
        }
        XCTAssertTrue(imageCache.isEmpty)

        // PNG (`f=100`) Kitty image transmission (the format `vapor --here` uses for marks, pills, and bars).
        let rep = NSBitmapImageRep(
            bitmapDataPlanes: nil,
            pixelsWide: 4,
            pixelsHigh: 4,
            bitsPerSample: 8,
            samplesPerPixel: 4,
            hasAlpha: true,
            isPlanar: false,
            colorSpaceName: .deviceRGB,
            bytesPerRow: 0,
            bitsPerPixel: 0
        )!
        rep.setColor(NSColor(srgbRed: 0.91, green: 0.365, blue: 0.165, alpha: 1.0), atX: 0, y: 0)
        let pngBase64 = rep.representation(using: .png, properties: [:])!.base64EncodedString()
        engine.writeVT(Data("\u{1b}[1;1H\u{1b}_Ga=t,i=11,f=100,q=2,m=0;\(pngBase64)\u{1b}\\".utf8))
        engine.writeVT(Data("\u{1b}[1;1H\u{1b}_Ga=p,i=11,p=1,c=2,r=1,z=-1,C=1,q=2\u{1b}\\".utf8))
        engine.drawFrame(imageCache: &imageCache) { _, _, _, _, _, _, _, _, placements, images, _ in
            XCTAssertEqual(placements.count, 1)
            XCTAssertEqual(placements.first?.imageID, 11)
            XCTAssertEqual(images.count, 1)
            if let placement = placements.first {
                let key = KittyImageCacheKey(id: placement.imageID, generation: placement.imageGeneration)
                XCTAssertEqual(images[key]?.width, 4)
                XCTAssertEqual(images[key]?.height, 4)
            }
        }

        // Non-PNG bytes sent with `f=100` must be rejected by the PNG signature check.
        let fakeTiff = Data("II*\0fake-non-png-payload".utf8).base64EncodedString()
        engine.writeVT(Data("\u{1b}[1;1H\u{1b}_Ga=T,i=12,f=100,c=2,r=1,z=-1,q=2;\(fakeTiff)\u{1b}\\".utf8))
        engine.drawFrame(imageCache: &imageCache) { _, _, _, _, _, _, _, _, placements, _, _ in
            XCTAssertFalse(placements.contains { $0.imageID == 12 })
        }
    }

    func testGhosttyEngineKeyEncodingForShiftEnterShiftTabCtrlCAndOptionArrow() throws {
        let engine = try GhosttyTerminalEngine(cols: 80, rows: 24, cellWidthPx: 16, cellHeightPx: 32, isDark: true)
        defer { engine.close() }

        // Enable Kitty disambiguate mode (`CSI > 1 u`), matching `vapor-home/src/guard.rs`.
        engine.writeVT(Data("\u{1b}[>1u".utf8))

        let shiftEnter = engine.encodeKey(
            key: GHOSTTY_KEY_ENTER,
            mods: GhosttyMods(GHOSTTY_MODS_SHIFT),
            consumedMods: 0,
            utf8: nil
        )
        XCTAssertEqual(String(decoding: shiftEnter, as: UTF8.self), "\u{1b}[13;2u")

        let shiftTab = engine.encodeKey(
            key: GHOSTTY_KEY_TAB,
            mods: GhosttyMods(GHOSTTY_MODS_SHIFT),
            consumedMods: 0,
            utf8: nil
        )
        XCTAssertEqual(String(decoding: shiftTab, as: UTF8.self), "\u{1b}[9;2u")

        let ctrlC = engine.encodeKey(
            key: GHOSTTY_KEY_C,
            mods: GhosttyMods(GHOSTTY_MODS_CTRL),
            consumedMods: 0,
            utf8: nil,
            unshiftedCodepoint: UInt32(UnicodeScalar("c").value)
        )
        XCTAssertEqual(String(decoding: ctrlC, as: UTF8.self), "\u{1b}[99;5u")

        let optionLeft = engine.encodeKey(
            key: GHOSTTY_KEY_ARROW_LEFT,
            mods: GhosttyMods(GHOSTTY_MODS_ALT),
            consumedMods: 0,
            utf8: nil
        )
        XCTAssertEqual(String(decoding: optionLeft, as: UTF8.self), "\u{1b}[1;3D")
    }

    func testGhosttyEngineConcurrentDrawWriteAndCloseIsSafe() throws {
        for _ in 0..<8 {
            let engine = try GhosttyTerminalEngine(cols: 80, rows: 24, cellWidthPx: 16, cellHeightPx: 32, isDark: true)
            let group = DispatchGroup()

            group.enter()
            DispatchQueue.global(qos: .userInteractive).async {
                for i in 0..<25 {
                    _ = engine.writeVT(Data("\u{1b}[HLine \(i)\r\n".utf8))
                }
                group.leave()
            }

            group.enter()
            DispatchQueue.global(qos: .userInitiated).async {
                var cache: [KittyImageCacheKey: CGImage] = [:]
                for _ in 0..<25 {
                    engine.drawFrame(imageCache: &cache) { rstate, riter, _, _, _, _, _, _, _, _, _ in
                        var iter = riter
                        if ghostty_render_state_get(rstate, GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR, &iter) == GHOSTTY_SUCCESS {
                            while ghostty_render_state_row_iterator_next(iter) {}
                        }
                    }
                }
                group.leave()
            }

            Thread.sleep(forTimeInterval: 0.002)
            engine.close()
            group.wait()
        }
    }

    func testGhosttyEngineMouseScrollAndBracketedPasteEncoding() throws {
        let engine = try GhosttyTerminalEngine(cols: 80, rows: 24, cellWidthPx: 16, cellHeightPx: 32, isDark: true)
        defer { engine.close() }

        engine.writeVT(Data("\u{1b}[?1000h\u{1b}[?1003h\u{1b}[?1006h\u{1b}[?1004h\u{1b}[?2004h\u{1b}[?2031h\u{1b}[>1u".utf8))

        let click = engine.encodeMouse(
            action: GHOSTTY_MOUSE_ACTION_PRESS,
            button: GHOSTTY_MOUSE_BUTTON_LEFT,
            mods: 0,
            positionPx: CGPoint(x: 24, y: 40),
            anyButtonPressed: true
        )
        XCTAssertEqual(String(decoding: click, as: UTF8.self), "\u{1b}[<0;2;2M")

        let wheelUp = engine.encodeMouse(
            action: GHOSTTY_MOUSE_ACTION_PRESS,
            button: GHOSTTY_MOUSE_BUTTON_FOUR,
            mods: 0,
            positionPx: CGPoint(x: 24, y: 40),
            anyButtonPressed: false
        )
        XCTAssertEqual(String(decoding: wheelUp, as: UTF8.self), "\u{1b}[<64;2;2M")

        let wheelDown = engine.encodeMouse(
            action: GHOSTTY_MOUSE_ACTION_PRESS,
            button: GHOSTTY_MOUSE_BUTTON_FIVE,
            mods: 0,
            positionPx: CGPoint(x: 24, y: 40),
            anyButtonPressed: false
        )
        XCTAssertEqual(String(decoding: wheelDown, as: UTF8.self), "\u{1b}[<65;2;2M")

        let paste = engine.encodePaste("hello\nworld")
        XCTAssertEqual(String(decoding: paste, as: UTF8.self), "\u{1b}[200~hello\nworld\u{1b}[201~")

        let focusIn = engine.encodeFocus(gained: true)
        let focusOut = engine.encodeFocus(gained: false)
        XCTAssertEqual(String(decoding: focusIn, as: UTF8.self), "\u{1b}[I")
        XCTAssertEqual(String(decoding: focusOut, as: UTF8.self), "\u{1b}[O")

        var reports: [String] = []
        engine.onWritePTY = { reports.append(String(decoding: $0, as: UTF8.self)) }
        engine.setAppearance(isDark: false)
        XCTAssertEqual(reports, ["\u{1b}[?997;2n"])
    }

    // The program copies with OSC 52. Only whole text may replace what is on the clipboard.
    func testGhosttyEngineHandsOverCopiedTextAndRefusesReads() throws {
        let engine = try GhosttyTerminalEngine(cols: 80, rows: 24, cellWidthPx: 16, cellHeightPx: 32, isDark: true)
        defer { engine.close() }
        var copied: [String] = []
        var replies = Data()
        engine.onClipboardWrite = { copied.append($0) }
        engine.onWritePTY = { replies.append($0) }
        func copy(_ base64: String, to target: String = "c", end: String = "\u{1b}\\") -> [String] {
            copied = []
            engine.writeVT(Data("\u{1b}]52;\(target);\(base64)\(end)".utf8))
            return copied
        }
        func base64(_ text: String) -> String { Data(text.utf8).base64EncodedString() }

        let text = "First line\n\tひとつ 🔎"
        XCTAssertEqual(copy(base64(text)), [text])
        XCTAssertEqual(copy(base64(text), end: "\u{07}"), [text])
        copied = []
        for byte in "\u{1b}]52;c;\(base64(text))\u{1b}\\".utf8 { engine.writeVT(Data([byte])) }
        XCTAssertEqual(copied, [text], "The PTY can split a copy anywhere")
        XCTAssertFalse(engine.writeVT(Data("\u{1b}[?2026h".utf8)))
        XCTAssertEqual(copy(base64(text)), [text], "A held frame must not hold the clipboard")
        engine.writeVT(Data("\u{1b}[?2026l".utf8))

        for (payload, target, reason) in [
            ("Q2Fm6Q==", "c", "Latin-1 bytes are not UTF-8"), ("Q2Fm@@@@", "c", "not Base64"), ("", "c", "a request to clear"),
            (base64(text), "p", "the X11 selection, which a Mac does not have"), ("?", "c", "a request to read"),
        ] {
            XCTAssertEqual(copy(payload, to: target), [], reason)
        }
        XCTAssertEqual(replies, Data(), "The program can never read the clipboard")

        // OSC 5522 shares the callback. It can offer more than one text, and it shows the engine's reply.
        func offer(_ parts: [(mime: String, text: String)]) -> String {
            (copied, replies) = ([], Data())
            let data = parts.map { "\u{1b}]5522;type=wdata:mime=\(base64($0.mime));\(base64($0.text))\u{1b}\\" }.joined()
            engine.writeVT(Data("\u{1b}]5522;type=write\u{1b}\\\(data)\u{1b}]5522;type=wdata\u{1b}\\".utf8))
            return String(decoding: replies, as: UTF8.self)
        }
        XCTAssertEqual(offer([("text/plain", text)]), "\u{1b}]5522;type=write:status=DONE\u{1b}\\")
        XCTAssertEqual(copied, [text])
        for (parts, status) in [([("text/plain", "")], "EINVAL"), ([("text/html", text)], "ENOSYS"),
                                ([("text/plain", text), ("text/html", text)], "ENOSYS")] {
            XCTAssertEqual(offer(parts), "\u{1b}]5522;type=write:status=\(status)\u{1b}\\")
            XCTAssertEqual(copied, [])
        }

        let large = String(repeating: "é", count: 512 * 1024)
        XCTAssertTrue(copy(base64(large)) == [large])
        // libghostty-vt drops an oversized sequence whole, so half a text never lands on the clipboard.
        XCTAssertTrue(copy(base64(String(repeating: large, count: 16))).isEmpty)
        XCTAssertEqual(copy(base64("next")), ["next"])
    }

    func testGhosttyEngineSynchronizedRenderHoldAndRepeatedLifecycleCycles() throws {
        let rgba1x1 = Data([232, 93, 42, 255]).base64EncodedString()
        for cycle in 0..<20 {
            let engine = try GhosttyTerminalEngine(cols: 80, rows: 24, cellWidthPx: 16, cellHeightPx: 32, isDark: cycle.isMultiple(of: 2))
            let held = engine.writeVT(Data("\u{1b}[?2026hFrame \(cycle)".utf8))
            XCTAssertFalse(held, "Mode 2026 must hold rendering until reset")
            XCTAssertTrue(engine.isRenderHeld)

            let released = engine.writeVT(Data(" done\u{1b}_Ga=T,f=32,s=1,v=1,i=1,c=1,r=1,z=-1,q=2;\(rgba1x1)\u{1b}\\\u{1b}[?2026l".utf8))
            XCTAssertTrue(released)
            XCTAssertFalse(engine.isRenderHeld)

            var cache: [KittyImageCacheKey: CGImage] = [:]
            engine.drawFrame(imageCache: &cache) { _, _, _, _, _, _, _, _, placements, _, _ in
                XCTAssertEqual(placements.count, 1)
            }
            XCTAssertEqual(engine.plainTextLines().first, "Frame \(cycle) done")
            engine.close()
        }
    }

    // MARK: Narrow & Wide Offscreen Rendering

    func testTerminalCanvasViewRendersAtNarrowAndWideSizes() throws {
        let engine = try GhosttyTerminalEngine(cols: 60, rows: 24, cellWidthPx: 16, cellHeightPx: 32, isDark: true)
        defer { engine.close() }

        let view = TerminalCanvasView(frame: NSRect(origin: .zero, size: PopoverSizePreset.narrow.size))
        view.attach(engine: engine)
        engine.writeVT(Data("\u{1b}[1;38;2;232;93;42mVapor\u{1b}[0m narrow and wide test".utf8))

        for preset in PopoverSizePreset.allCases {
            view.setFrameSize(preset.size)
            let grid = view.computeGridSize(for: preset.size)
            XCTAssertGreaterThan(grid.cols, preset == .narrow ? 45 : 95)
            XCTAssertGreaterThan(grid.rows, 20)

            guard let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) else {
                XCTFail("Failed to allocate bitmap rep for \(preset)")
                return
            }
            view.cacheDisplay(in: view.bounds, to: rep)
            XCTAssertGreaterThan(rep.pixelsWide, 0)
            XCTAssertGreaterThan(rep.pixelsHigh, 0)
        }
        view.detach()
    }

    // MARK: PTY Lifecycle & Interruption

    // [screen.fast] Only the draft reaches the terminal, including across live preference changes.
    func testMotionUpdatesBypassThePTYAndRespectTheEnvironment() throws {
        let child = """
        import os, stat
        assert os.environ["VAPOR_DESKTOP_REDUCE_MOTION"] == "1"
        if os.environ.get("VAPOR_REDUCE_MOTION"):
            assert "VAPOR_DESKTOP_MOTION_PIPE" not in os.environ
        else:
            pipe = os.fstat(63)
            assert stat.S_ISFIFO(pipe.st_mode) and not os.get_blocking(63)
            assert os.environ["VAPOR_DESKTOP_MOTION_PIPE"] == f"{pipe.st_dev}:{pipe.st_ino}"
        assert input(">") == "draft"
        if not os.environ.get("VAPOR_REDUCE_MOTION"):
            assert os.read(63, 128) == b"01"
        """
        for override in ["", "1", "0"] {
            let ready = XCTestExpectation(description: "Child is reading from its terminal")
            let done = XCTestExpectation(description: "Child received only the draft on its terminal")
            let session = try PTYSession(
                executablePath: "/usr/bin/python3", arguments: ["-I", "-c", child],
                environment: ["VAPOR_REDUCE_MOTION": override], reduceMotion: true,
                onOutput: { data in
                    if data.first == UInt8(ascii: ">") { ready.fulfill() }
                },
                onExit: { code in
                    XCTAssertEqual(code, 0)
                    done.fulfill()
                }
            )
            defer { session.stop(waitForExit: true) }
            // The first Python on a busy Mac can need more than five seconds to start.
            // That says nothing about the round trip, which keeps a limit of its own.
            guard XCTWaiter.wait(for: [ready], timeout: 30) == .completed else {
                return XCTFail("The child did not reach the input prompt.")
            }
            session.reduceMotion(false)
            session.reduceMotion(false)
            session.reduceMotion(true)
            session.write(Data("draft\n".utf8))
            wait(for: [done], timeout: 5)
            session.reduceMotion(false)
        }
    }

    func testPTYSessionRunsResizesAndReapsCleanlyOnInterruption() throws {
        let captured = LockedBox<String>("")
        let gotOutput = XCTestExpectation(description: "Received PTY output")

        let session = try PTYSession(
            executablePath: "/bin/sh",
            arguments: ["-c", "printf 'PTY_READY\\n'; sleep 30"],
            cols: 60,
            rows: 20,
            widthPx: 960,
            heightPx: 640,
            onOutput: { data in
                let ready = captured.withLock { text -> Bool in
                    text += String(decoding: data, as: UTF8.self)
                    return text.contains("PTY_READY")
                }
                if ready {
                    gotOutput.fulfill()
                }
            },
            onExit: { _ in }
        )

        wait(for: [gotOutput], timeout: 3.0)
        let pid = session.pid
        XCTAssertGreaterThan(pid, 0)

        session.resize(cols: 100, rows: 35, widthPx: 1600, heightPx: 1120)
        session.stop(waitForExit: true)

        XCTAssertEqual(Darwin.kill(pid, 0), -1)
        XCTAssertEqual(errno, ESRCH)
    }

    func testDaemonClientOpenInRexDoesNotLoopWhenShowAlsoRefusesGone() throws {
        let countBox = LockedBox<Int>(0)
        let server = try MockLoopbackServer { request, fd in
            if request.hasPrefix("GET /v1/health") {
                sendText(fd, "HTTP/1.0 200 OK\r\n\r\n{\"version\":\"0.8.5\"}")
            } else if request.hasPrefix("POST /v1/home/act") {
                countBox.withLock { $0 += 1 }
                sendText(fd, "HTTP/1.0 200 OK\r\n\r\n{\"result\":\"refused\",\"why\":\"gone\",\"say\":\"Gone\"}")
            }
        }
        defer { server.stop() }

        let client = DaemonClient(
            endpoint: .tcp(host: "127.0.0.1", port: server.port),
            tokenProvider: { "tok" },
            openRexHandler: { true }
        )
        let result = client.openInRex(target: "s-gone")
        if case .success = result {
            XCTFail("Expected refusal when both open and fallback show return gone")
        }
        XCTAssertEqual(countBox.withLock { $0 }, 2)
    }

    func testFeedWatcherAndNotificationCoordinatorDoNotBlastPreExistingNeedsOnConnect() throws {
        let server = try MockLoopbackServer { request, fd in
            guard request.hasPrefix("GET /v1/home/feed?format=\(homeWireFormat) HTTP/1.0\r\n") else { return }
            sendText(
                fd,
                "HTTP/1.0 200 OK\r\nContent-Type: application/x-ndjson\r\n\r\n" +
                "{\"all\":{\"version\":1,\"rex\":\"connected\",\"needs\":[{\"id\":\"existing-1\",\"kind\":\"permission\",\"from\":\"Old session\",\"text\":\"Already waiting\",\"reply\":{\"with\":\"pane\"},\"since\":1,\"seen\":\"v1\"}],\"missions\":[]}}\n" +
                "{\"change\":{\"version\":2,\"needs\":[{\"id\":\"existing-1\",\"kind\":\"permission\",\"from\":\"Old session\",\"text\":\"Already waiting\",\"reply\":{\"with\":\"pane\"},\"since\":1,\"seen\":\"v1\"},{\"id\":\"fresh-2\",\"kind\":\"review\",\"from\":\"DNS mission\",\"mission\":\"m-dns\",\"text\":\"Completed\",\"failed\":false,\"reply\":{\"with\":\"pane\"},\"since\":2,\"seen\":\"v2\"}]}}\n"
            )
            Thread.sleep(forTimeInterval: 0.4)
        }
        defer { server.stop() }

        let deliverer = RecordingDeliverer()
        let coordinatorBox = LockedBox(NotificationCoordinator(deliverer: deliverer))
        let gotVersion2 = XCTestExpectation(description: "Processed initial snapshot and v2 change")

        let client = DaemonClient(
            endpoint: .tcp(host: "127.0.0.1", port: server.port),
            tokenProvider: { "tok" }
        )
        let watcher = HomeFeedWatcher(client: client) { state, conn in
            DispatchQueue.main.async {
                coordinatorBox.withLock { coordinator in
                    _ = coordinator.process(
                        needs: state.needs,
                        hasSnapshot: state.hasSnapshot,
                        connection: conn,
                        isPopoverVisible: false,
                        isRexFrontmost: false
                    )
                }
                if state.version == 2, case .connected = conn {
                    gotVersion2.fulfill()
                }
            }
        }
        watcher.start()
        wait(for: [gotVersion2], timeout: 3.0)
        watcher.stop()

        // Pre-existing `existing-1` must NOT fire; only newly arriving `fresh-2` fires.
        XCTAssertEqual(deliverer.delivered.map(\.needID), ["fresh-2"])
    }

    func testPTYSessionStopAsyncEscalatesSigkillOnSighupIgnoringChild() throws {
        let captured = LockedBox<String>("")
        let ready = XCTestExpectation(description: "Child armed SIGHUP trap")

        var session: PTYSession? = try PTYSession(
            executablePath: "/bin/sh",
            arguments: ["-c", "trap '' HUP; printf 'TRAPPED\\n'; sleep 30"],
            cols: 60,
            rows: 20,
            widthPx: 960,
            heightPx: 640,
            onOutput: { data in
                let matched = captured.withLock { acc -> Bool in
                    acc += String(decoding: data, as: UTF8.self)
                    return acc.contains("TRAPPED")
                }
                if matched {
                    ready.fulfill()
                }
            },
            onExit: { _ in }
        )

        wait(for: [ready], timeout: 3.0)
        let pid = session!.pid
        XCTAssertGreaterThan(pid, 0)

        // Drop `PTYSession` immediately after async stop (mirroring popover teardown):
        // the detached reaper must still escalate to SIGKILL after 400 ms and reap the zombie.
        session?.stop(waitForExit: false)
        session = nil

        let deadline = Date().addingTimeInterval(2.5)
        while Date() < deadline {
            if Darwin.kill(pid, 0) == -1 && errno == ESRCH {
                break
            }
            Thread.sleep(forTimeInterval: 0.02)
        }
        XCTAssertEqual(Darwin.kill(pid, 0), -1)
        XCTAssertEqual(errno, ESRCH)
    }

    func testPTYSessionDeinitWithoutExplicitStopDoesNotCrashAndReapsChild() throws {
        let captured = LockedBox<String>("")
        let ready = XCTestExpectation(description: "Unstopped child armed SIGHUP trap")
        var pid: pid_t = -1

        try autoreleasepool {
            let session = try PTYSession(
                executablePath: "/bin/sh",
                arguments: ["-c", "trap '' HUP; printf 'ALIVE\\n'; sleep 30"],
                cols: 60,
                rows: 20,
                widthPx: 960,
                heightPx: 640,
                onOutput: { data in
                    let matched = captured.withLock { acc -> Bool in
                        acc += String(decoding: data, as: UTF8.self)
                        return acc.contains("ALIVE")
                    }
                    if matched {
                        ready.fulfill()
                    }
                },
                onExit: { _ in }
            )
            wait(for: [ready], timeout: 3.0)
            pid = session.pid
            XCTAssertGreaterThan(pid, 0)
            // Intentionally let `session` deallocate without calling `stop()`.
        }

        let deadline = Date().addingTimeInterval(2.5)
        while Date() < deadline {
            if Darwin.kill(pid, 0) == -1 && errno == ESRCH {
                break
            }
            Thread.sleep(forTimeInterval: 0.02)
        }
        XCTAssertEqual(Darwin.kill(pid, 0), -1)
        XCTAssertEqual(errno, ESRCH)
    }

    func testPTYChildEnvironmentStripsAgentSessionVars() {
        let env = PTYSession.buildChildEnvironment(overrides: nil)
        XCTAssertEqual(env["TERM"], "xterm-256color")
        XCTAssertEqual(env["COLORTERM"], "truecolor")
        XCTAssertEqual(env["TERM_PROGRAM"], "vapor-app")
        for key in strippedSessionEnvKeys {
            XCTAssertNil(env[key], "Expected \(key) to be stripped from embedded terminal env")
        }
    }

    // MARK: Env-Gated Live `vapor --here` Visual & Performance Benchmark

    func testLiveVaporHereVisualAndBenchmarkWhenRequested() throws {
        guard let outDir = ProcessInfo.processInfo.environment["VAPOR_APP_BENCH_DIR"],
              !outDir.isEmpty,
              let vaporBin = discoverVaporBinary()
        else {
            return
        }

        let outURL = URL(fileURLWithPath: outDir)
        try FileManager.default.createDirectory(at: outURL, withIntermediateDirectories: true)

        func renderVaporHere(
            name: String,
            size: NSSize,
            isDark: Bool,
            isolatedFreshHome: Bool
        ) throws -> (placements: Int, linesCount: Int, p50Ms: Double, p95Ms: Double, maxMs: Double) {
            let view = TerminalCanvasView(frame: NSRect(origin: .zero, size: size))
            view.appearance = NSAppearance(named: isDark ? .darkAqua : .aqua)
            let grid = view.computeGridSize(for: size)
            let metrics = view.metrics

            let engine = try GhosttyTerminalEngine(
                cols: grid.cols,
                rows: grid.rows,
                cellWidthPx: metrics.widthPx,
                cellHeightPx: metrics.heightPx,
                isDark: isDark
            )
            defer {
                view.detach()
                engine.close()
            }

            var envOverrides: [String: String] = [:]
            var tempHome: URL?
            if isolatedFreshHome {
                let dir = FileManager.default.temporaryDirectory.appendingPathComponent("vapor-fresh-\(UUID().uuidString)")
                try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
                tempHome = dir
                envOverrides["HOME"] = dir.path
                envOverrides["VAPOR_DAEMON_URL"] = "http://127.0.0.1:1"
            }
            defer {
                if let tempHome { try? FileManager.default.removeItem(at: tempHome) }
            }

            var ptyRef: PTYSession?
            engine.onWritePTY = { data in
                ptyRef?.write(data)
            }

            let session = try PTYSession(
                executablePath: vaporBin,
                arguments: ["--here"],
                environment: envOverrides,
                cols: grid.cols,
                rows: grid.rows,
                widthPx: UInt16(clamping: UInt32(grid.cols) * metrics.widthPx),
                heightPx: UInt16(clamping: UInt32(grid.rows) * metrics.heightPx),
                autoStart: false,
                onOutput: { data in
                    _ = engine.writeVT(data)
                },
                onExit: { _ in }
            )
            ptyRef = session
            view.attach(engine: engine)
            session.start()

            // Allow `vapor --here` to negotiate OSC 10/11 + Kitty graphics + draw initial screen.
            Thread.sleep(forTimeInterval: 1.2)

            guard let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) else {
                XCTFail("Could not allocate bitmap rep")
                return (0, 0, 0, 0, 0)
            }

            // Measure 40 full redraws through AppKit's real flipped display pipeline.
            var samplesMs: [Double] = []
            samplesMs.reserveCapacity(40)
            for _ in 0..<40 {
                let start = CFAbsoluteTimeGetCurrent()
                view.cacheDisplay(in: view.bounds, to: rep)
                samplesMs.append((CFAbsoluteTimeGetCurrent() - start) * 1000.0)
            }
            samplesMs.sort()

            if let png = rep.representation(using: .png, properties: [:]) {
                try png.write(to: outURL.appendingPathComponent("\(name).png"))
            }

            let placements = engine.kittyPlacementCount()
            let lines = engine.plainTextLines().filter { !$0.isEmpty }
            session.stop(waitForExit: true)

            let p50 = samplesMs[samplesMs.count / 2]
            let p95 = samplesMs[Int(Double(samplesMs.count - 1) * 0.95)]
            let maxV = samplesMs.last ?? 0
            return (placements, lines.count, p50, p95, maxV)
        }

        let narrowFresh = try renderVaporHere(
            name: "fresh-narrow-dark",
            size: PopoverSizePreset.narrow.size,
            isDark: true,
            isolatedFreshHome: true
        )
        let wideFresh = try renderVaporHere(
            name: "fresh-wide-dark",
            size: PopoverSizePreset.wide.size,
            isDark: true,
            isolatedFreshHome: true
        )
        let wideLight = try renderVaporHere(
            name: "fresh-wide-light",
            size: PopoverSizePreset.wide.size,
            isDark: false,
            isolatedFreshHome: true
        )

        // Memory stability across 40 + 40 open/feed/Kitty-image/draw/close cycles (plateau vs leak check).
        let rgba4x4 = Data(repeating: 200, count: 4 * 4 * 4).base64EncodedString()
        func runCycles(_ count: Int) {
            for cycle in 0..<count {
                autoreleasepool {
                    let view = TerminalCanvasView(frame: NSRect(origin: .zero, size: PopoverSizePreset.wide.size))
                    if let eng = try? GhosttyTerminalEngine(cols: 110, rows: 35, cellWidthPx: 16, cellHeightPx: 32, isDark: true) {
                        view.attach(engine: eng)
                        var vt = "\u{1b}[?1049h\u{1b}[2J\u{1b}[H"
                        for row in 1...30 {
                            vt += "\u{1b}[\(row);1H\u{1b}[38;2;232;93;42mRow \(row)\u{1b}[0m cycle \(cycle) status: working smoothly on macOS"
                        }
                        vt += "\u{1b}[1;1H\u{1b}_Ga=T,f=32,s=4,v=4,i=3,c=2,r=1,z=-1,q=2;\(rgba4x4)\u{1b}\\"
                        eng.writeVT(Data(vt.utf8))
                        if let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) {
                            view.cacheDisplay(in: view.bounds, to: rep)
                        }
                        view.detach()
                        eng.close()
                    }
                }
            }
            RunLoop.current.run(until: Date().addingTimeInterval(0.05))
        }
        runCycles(5) // warm up CoreText/AppKit one-time caches
        let fpAfterWarmup = currentPhysicalFootprintBytes()
        runCycles(40)
        let fpAfter40 = currentPhysicalFootprintBytes()
        runCycles(40)
        let fpAfter80 = currentPhysicalFootprintBytes()

        let report = """
        fresh-narrow-dark: placements=\(narrowFresh.placements) lines=\(narrowFresh.linesCount) p50=\(String(format: "%.2f", narrowFresh.p50Ms))ms p95=\(String(format: "%.2f", narrowFresh.p95Ms))ms max=\(String(format: "%.2f", narrowFresh.maxMs))ms
        fresh-wide-dark:   placements=\(wideFresh.placements) lines=\(wideFresh.linesCount) p50=\(String(format: "%.2f", wideFresh.p50Ms))ms p95=\(String(format: "%.2f", wideFresh.p95Ms))ms max=\(String(format: "%.2f", wideFresh.maxMs))ms
        fresh-wide-light:  placements=\(wideLight.placements) lines=\(wideLight.linesCount) p50=\(String(format: "%.2f", wideLight.p50Ms))ms p95=\(String(format: "%.2f", wideLight.p95Ms))ms max=\(String(format: "%.2f", wideLight.maxMs))ms
        footprint: warmup=\(fpAfterWarmup / 1024) KB after40=\(fpAfter40 / 1024) KB after80=\(fpAfter80 / 1024) KB delta40to80=\((Int64(fpAfter80) - Int64(fpAfter40)) / 1024) KB
        """
        try report.write(to: outURL.appendingPathComponent("benchmark.txt"), atomically: true, encoding: .utf8)
        XCTAssertGreaterThan(narrowFresh.linesCount, 0)
        XCTAssertGreaterThan(wideFresh.linesCount, 0)
        XCTAssertGreaterThan(wideLight.linesCount, 0)
    }
}
