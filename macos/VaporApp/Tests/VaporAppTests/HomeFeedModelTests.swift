// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Darwin
import Foundation
import XCTest
@testable import VaporAppCore

// MARK: - Local Test Helpers

private final class FeedRecordingDeliverer: NotificationDelivering {
    var delivered: [NotificationPayload] = []
    var removed: [[String]] = []

    func requestAuthorization() {}

    func deliver(_ payload: NotificationPayload) {
        delivered.append(payload)
    }

    func removeDelivered(identifiers: [String]) {
        removed.append(identifiers)
    }
}

private final class FeedLockedBox<T>: @unchecked Sendable {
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

private final class FeedMockServer: @unchecked Sendable {
    private let listenFD: Int32
    let port: UInt16
    private let queue = DispatchQueue(label: "town.vapor.app.feed-model-test-server", attributes: .concurrent)
    private let lock = NSLock()
    private var stopped = false
    private let handler: @Sendable (String, Int32) -> Void

    init(handler: @escaping @Sendable (String, Int32) -> Void) throws {
        self.handler = handler
        let fd = Darwin.socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { throw NSError(domain: "FeedMockServer", code: Int(errno)) }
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
            throw NSError(domain: "FeedMockServer", code: Int(errno))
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

private func writeAll(_ fd: Int32, _ text: String) {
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

// MARK: - Wire JSON Builders

private enum FeedFixtureJSON {
    static func need(_ id: String, kind: String = "question", text: String, seen: String,
                     failed: Bool = false, mission: String? = nil, session: String? = nil) -> String {
        var fields = [
            "\"id\":\"\(id)\"",
            "\"kind\":\"\(kind)\"",
            "\"from\":\"Task\"",
            "\"text\":\"\(text)\"",
            "\"reply\":{\"with\":\"text\"}",
            "\"since\":1",
            "\"seen\":\"\(seen)\"",
        ]
        if failed { fields.append("\"failed\":true") }
        if let mission { fields.append("\"mission\":\"\(mission)\"") }
        if let session { fields.append("\"session\":\"\(session)\"") }
        return "{\(fields.joined(separator: ","))}"
    }

    static func mission(_ id: String, title: String, state: String, failed: Bool = false) -> String {
        "{\"id\":\"\(id)\",\"title\":\"\(title)\",\"state\":\(state),\"status\":\"\",\"failed\":\(failed)}"
    }

    static func all(version: UInt64, rex: String, needs: [String], missions: [String]) -> String {
        "{\"all\":{\"version\":\(version),\"rex\":\"\(rex)\",\"needs\":[\(needs.joined(separator: ","))],\"missions\":[\(missions.joined(separator: ","))]}}"
    }

    static func change(version: UInt64, rex: String? = nil, needs: [String]? = nil,
                       missions: [String]? = nil, includeUnrelatedLive: Bool = false) -> String {
        var fields = ["\"version\":\(version)"]
        if let rex { fields.append("\"rex\":\"\(rex)\"") }
        if let needs { fields.append("\"needs\":[\(needs.joined(separator: ","))]") }
        if let missions { fields.append("\"missions\":[\(missions.joined(separator: ","))]") }
        if includeUnrelatedLive { fields.append("\"live\":[{\"id\":\"s1\",\"live\":[{\"doing\":\"cargo test\"}]}]") }
        return "{\"change\":{\(fields.joined(separator: ","))}}"
    }
}

// MARK: - Exhaustive State-Space & Reference-Model Tests

final class HomeFeedModelTests: XCTestCase {

    // Pure reference model of `HomeFeedState` + `HomeFeedStream` + daemon coalescing.
    // Has no byte buffers, JSON decoders, or socket machinery.
    private struct ReferenceDaemon {
        var rex: RexState = .connecting
        var needs: [Need] = []
        var missions: [MissionSummary] = []
        var unrelatedCounter: Int = 0

        // Per-connection daemon `Feed::sent` mirror.
        var sentRex: RexState?
        var sentNeeds: [Need]?
        var sentMissions: [MissionSummary]?
        var sentUnrelated: Int?
        var version: UInt64 = 0

        mutating func openConnection() {
            sentRex = nil
            sentNeeds = nil
            sentMissions = nil
            sentUnrelated = nil
            version = 0
        }

        mutating func nextCoalescedEvent() -> HomeEvent? {
            if sentRex == nil {
                version = 1
                sentRex = rex
                sentNeeds = needs
                sentMissions = missions
                sentUnrelated = unrelatedCounter
                return .all(HomeSnapshot(version: version, rex: rex, needs: needs, missions: missions))
            }
            let rexDiff: RexState? = (sentRex != rex) ? rex : nil
            let needsDiff: [Need]? = (sentNeeds != needs) ? needs : nil
            let missionsDiff: [MissionSummary]? = (sentMissions != missions) ? missions : nil
            let unrelatedDiff = (sentUnrelated != unrelatedCounter)
            guard rexDiff != nil || needsDiff != nil || missionsDiff != nil || unrelatedDiff else {
                return nil
            }
            version += 1
            sentRex = rex
            sentNeeds = needs
            sentMissions = missions
            sentUnrelated = unrelatedCounter
            return .change(HomeChange(
                version: version,
                rex: rexDiff,
                needs: needsDiff,
                missions: missionsDiff
            ))
        }
    }

    // Pure reference model of client-side stream acceptance and badge projection.
    private struct ReferenceClient {
        var hasSnapshot = false
        var connHasSnapshot = false
        var version: UInt64 = 0
        var rex: RexState = .connecting
        var needs: [Need] = []
        var missions: [MissionSummary] = []
        var connection: DaemonConnectionState = .connecting

        mutating func disconnect() {
            connHasSnapshot = false
            connection = .offline("Disconnected")
        }

        mutating func formatMismatch() {
            hasSnapshot = false
            connHasSnapshot = false
            version = 0
            rex = .connecting
            needs = []
            missions = []
            connection = .formatMismatch
        }

        mutating func apply(_ event: HomeEvent) -> (accepted: Bool, published: Bool) {
            switch event {
            case .all(let snap):
                hasSnapshot = true
                connHasSnapshot = true
                version = snap.version
                rex = snap.rex
                needs = snap.needs
                missions = snap.missions
                connection = .connected(rex: snap.rex)
                return (true, true)
            case .change(let delta):
                guard connHasSnapshot, hasSnapshot, version < UInt64.max, delta.version == version + 1 else {
                    connHasSnapshot = false
                    connection = .offline("Feed out of sync.")
                    return (false, false)
                }
                version = delta.version
                if let r = delta.rex { rex = r }
                if let n = delta.needs { needs = n }
                if let m = delta.missions { missions = m }
                let visibleChange = delta.needs != nil || delta.rex != nil || delta.missions != nil
                if visibleChange {
                    connection = .connected(rex: rex)
                }
                return (true, visibleChange)
            }
        }
    }

    private func encodeEvent(_ event: HomeEvent, includeUnrelatedLive: Bool = false) -> Data {
        let json: String
        switch event {
        case .all(let snap):
            let needsJSON = snap.needs.map {
                FeedFixtureJSON.need($0.id, kind: $0.kind.rawValue, text: $0.text,
                                     seen: $0.seen, failed: $0.failed,
                                     mission: $0.mission, session: $0.session)
            }
            let missionsJSON = snap.missions.map { m -> String in
                let st: String
                switch m.state {
                case .working: st = "\"working\""
                case .done: st = "\"done\""
                case .needsYou: st = "\"needs_you\""
                case .resting: st = "\"resting\""
                case .paused: st = "\"paused\""
                case .archived: st = "\"archived\""
                case .waitingForUsage(let until):
                    st = until.map { "{\"waiting_for_usage\":{\"until\":\($0)}}" } ?? "{\"waiting_for_usage\":{}}"
                case .unknown: st = "\"unknown\""
                }
                return FeedFixtureJSON.mission(m.id, title: m.title, state: st, failed: m.failed)
            }
            json = FeedFixtureJSON.all(version: snap.version, rex: snap.rex.rawValue,
                                       needs: needsJSON, missions: missionsJSON)
        case .change(let delta):
            let needsJSON = delta.needs?.map {
                FeedFixtureJSON.need($0.id, kind: $0.kind.rawValue, text: $0.text,
                                     seen: $0.seen, failed: $0.failed,
                                     mission: $0.mission, session: $0.session)
            }
            let missionsJSON = delta.missions?.map { m -> String in
                let st: String
                switch m.state {
                case .working: st = "\"working\""
                case .done: st = "\"done\""
                case .needsYou: st = "\"needs_you\""
                case .resting: st = "\"resting\""
                case .paused: st = "\"paused\""
                case .archived: st = "\"archived\""
                case .waitingForUsage(let until):
                    st = until.map { "{\"waiting_for_usage\":{\"until\":\($0)}}" } ?? "{\"waiting_for_usage\":{}}"
                case .unknown: st = "\"unknown\""
                }
                return FeedFixtureJSON.mission(m.id, title: m.title, state: st, failed: m.failed)
            }
            json = FeedFixtureJSON.change(version: delta.version, rex: delta.rex?.rawValue,
                                          needs: needsJSON, missions: missionsJSON,
                                          includeUnrelatedLive: includeUnrelatedLive)
        }
        return Data((json + "\n").utf8)
    }

    // Exhaustive enumeration of 37,800 event orderings comparing `HomeFeedState` +
    // `NotificationCoordinator` + per-connection snapshot guards against the pure reference model.
    // Covers slow-reader coalescing, unrelated activity bursts, disconnect/reconnect,
    // stale pre-snapshot deltas, version gaps, and format mismatches.
    func testEveryFeedStateInterleavingMatchesReferenceModel() {
        enum Event: CaseIterable {
            case addQuestion
            case clearQuestion
            case startMission
            case finishMission
            case rexReady
            case unrelatedBurst
            case disconnect
            case staleDeltaBeforeSnapshot
            case gapOrBadFrame
            case formatMismatch

            var after: Event? {
                switch self {
                case .clearQuestion: return .addQuestion
                case .finishMission: return .startMission
                case .staleDeltaBeforeSnapshot: return .disconnect
                case .gapOrBadFrame: return .staleDeltaBeforeSnapshot
                case .formatMismatch: return .gapOrBadFrame
                default: return nil
                }
            }
        }

        let q1 = Need(id: "q1", kind: .question, from: "Task", session: "s1",
                      text: "Proceed?", reply: .text, since: 1, seen: "1")
        let mWork = MissionSummary(id: "m1", title: "Audit", state: .working, failed: false)
        let mFail = MissionSummary(id: "m1", title: "Audit", state: .done, failed: true)

        var schedule: [Event] = []
        var orderings = 0

        func replay() -> Bool {
            var daemon = ReferenceDaemon()
            var ref = ReferenceClient()
            var actualState = HomeFeedState()
            var connReceivedSnapshot = false
            let deliverer = FeedRecordingDeliverer()
            let coordinator = NotificationCoordinator(deliverer: deliverer)

            // Open initial connection and receive initial snapshot.
            daemon.openConnection()
            guard let initial = daemon.nextCoalescedEvent() else { return false }
            let refInit = ref.apply(initial)
            let okInit = actualState.apply(initial)
            connReceivedSnapshot = okInit
            guard refInit.accepted && okInit else { return false }
            _ = coordinator.process(
                needs: actualState.needs,
                hasSnapshot: actualState.hasSnapshot,
                connection: .connected(rex: actualState.rex),
                isPopoverVisible: false,
                isRexFrontmost: false
            )

            func verifyEquivalent() -> Bool {
                actualState.hasSnapshot == ref.hasSnapshot
                    && actualState.version == ref.version
                    && actualState.rex == ref.rex
                    && actualState.needs == ref.needs
                    && actualState.missions == ref.missions
                    && connReceivedSnapshot == ref.connHasSnapshot
            }

            func deliverCoalescedIfConnected() -> Bool {
                guard connReceivedSnapshot else { return true }
                guard let event = daemon.nextCoalescedEvent() else { return true }
                let refRes = ref.apply(event)
                let before = actualState
                let ok: Bool
                let didPublish: Bool
                switch event {
                case .all:
                    ok = actualState.apply(event)
                    connReceivedSnapshot = ok
                    didPublish = ok
                case .change(let c):
                    ok = connReceivedSnapshot && actualState.apply(event)
                    didPublish = ok && (c.needs != nil || c.rex != nil || c.missions != nil)
                }
                guard ok == refRes.accepted && didPublish == refRes.published else { return false }
                if !ok {
                    guard actualState == before else { return false }
                    connReceivedSnapshot = false
                } else if didPublish {
                    let badge = coordinator.process(
                        needs: actualState.needs,
                        hasSnapshot: actualState.hasSnapshot,
                        connection: .connected(rex: actualState.rex),
                        isPopoverVisible: false,
                        isRexFrontmost: false
                    )
                    let expectedBlocking = ref.needs.filter(\.isBlocking).count
                    guard badge.blockingCount == expectedBlocking else { return false }
                }
                return verifyEquivalent()
            }

            for step in schedule {
                switch step {
                case .addQuestion:
                    daemon.needs = [q1]
                    // Slow reader: only deliver when already connected and not coalescing
                    // across the disconnect boundary; mutations while offline coalesce naturally.
                    if !deliverCoalescedIfConnected() { return false }
                case .clearQuestion:
                    daemon.needs = []
                    if !deliverCoalescedIfConnected() { return false }
                case .startMission:
                    daemon.missions = [mWork]
                case .finishMission:
                    daemon.missions = [mFail]
                    if !deliverCoalescedIfConnected() { return false }
                case .rexReady:
                    daemon.rex = .connected
                case .unrelatedBurst:
                    daemon.unrelatedCounter += 1
                    if !deliverCoalescedIfConnected() { return false }
                case .disconnect:
                    ref.disconnect()
                    connReceivedSnapshot = false
                    // Last good HomeFeedState is retained across transient disconnect.
                    guard verifyEquivalent() else { return false }
                case .staleDeltaBeforeSnapshot:
                    // New connection sends a Change matching `version + 1` BEFORE any All snapshot.
                    let stale = HomeEvent.change(HomeChange(
                        version: actualState.version + 1,
                        rex: .connected,
                        needs: [q1]
                    ))
                    let before = actualState
                    let refRes = ref.apply(stale)
                    let accepted = connReceivedSnapshot && actualState.apply(stale)
                    guard !refRes.accepted && !accepted && actualState == before else { return false }
                    // Now open a healthy connection and receive fresh All snapshot with all coalesced state.
                    daemon.openConnection()
                    guard let snap = daemon.nextCoalescedEvent() else { return false }
                    let r2 = ref.apply(snap)
                    let ok2 = actualState.apply(snap)
                    connReceivedSnapshot = ok2
                    guard r2.accepted && ok2 && verifyEquivalent() else { return false }
                case .gapOrBadFrame:
                    // Out-of-sequence version gap (+2) must fail without modifying state.
                    let gap = HomeEvent.change(HomeChange(
                        version: actualState.version + 2,
                        needs: []
                    ))
                    let before = actualState
                    let refRes = ref.apply(gap)
                    let ok = connReceivedSnapshot && actualState.apply(gap)
                    if !ok { connReceivedSnapshot = false }
                    guard !refRes.accepted && !ok && actualState == before else { return false }
                    // Reconnect and recover via fresh All snapshot.
                    daemon.openConnection()
                    guard let snap = daemon.nextCoalescedEvent() else { return false }
                    let r2 = ref.apply(snap)
                    let ok2 = actualState.apply(snap)
                    connReceivedSnapshot = ok2
                    guard r2.accepted && ok2 && verifyEquivalent() else { return false }
                case .formatMismatch:
                    // HTTP 426 clears stale state and never delivers banners while mismatched.
                    let deliveredBefore = deliverer.delivered.count
                    ref.formatMismatch()
                    actualState = HomeFeedState()
                    connReceivedSnapshot = false
                    let badge = coordinator.process(
                        needs: actualState.needs,
                        hasSnapshot: actualState.hasSnapshot,
                        connection: .formatMismatch,
                        isPopoverVisible: false,
                        isRexFrontmost: false
                    )
                    guard badge.blockingCount == 0
                        && badge.connection == .formatMismatch
                        && deliverer.delivered.count == deliveredBefore
                        && verifyEquivalent()
                    else { return false }
                    // Daemon returns to matching format and sends fresh All snapshot.
                    daemon.openConnection()
                    guard let snap = daemon.nextCoalescedEvent() else { return false }
                    let r2 = ref.apply(snap)
                    let ok2 = actualState.apply(snap)
                    connReceivedSnapshot = ok2
                    guard r2.accepted && ok2 && verifyEquivalent() else { return false }
                }
            }

            // Final flush: client must converge to exact daemon truth.
            if !deliverCoalescedIfConnected() { return false }
            return verifyEquivalent()
                && actualState.rex == daemon.rex
                && actualState.needs == daemon.needs
                && actualState.missions == daemon.missions
        }

        func explore() -> Bool {
            if schedule.count == Event.allCases.count {
                orderings += 1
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

        guard explore() else {
            return XCTFail("Feed state mismatch in ordering \(schedule)")
        }
        // 10! / (4! * 2! * 2!) = 37,800 topological interleavings.
        XCTAssertEqual(orderings, 37_800)
    }

    // Exhaustive enumeration of 7,560 orderings driving REAL `HomeFeedStream.receive`
    // with REAL JSON NDJSON encoding, `JSONDecoder`, split chunks, slow-reader coalescing,
    // stale pre-snapshot deltas, malformed frames, and midstream `All` re-snapshots.
    func testEveryRealNDJSONStreamInterleavingMatchesReferenceModel() {
        enum WireEvent: CaseIterable {
            case mutateNeed
            case mutateMission
            case mutateRex
            case mutateUnrelated
            case disconnect
            case staleDelta
            case corruptFrame
            case midstreamAll
            case flushCoalesced

            var after: WireEvent? {
                switch self {
                case .staleDelta: return .disconnect
                case .corruptFrame: return .staleDelta
                case .midstreamAll: return .corruptFrame
                case .flushCoalesced: return .mutateNeed
                default: return nil
                }
            }
        }

        let q1 = Need(id: "q-wire", kind: .question, from: "Task", session: "s1",
                      text: "Deploy now?", reply: .text, since: 1, seen: "1")
        let m1 = MissionSummary(id: "m-wire", title: "Verify", state: .working, failed: false)
        let decoder = JSONDecoder()

        var schedule: [WireEvent] = []
        var orderings = 0

        func replay() -> Bool {
            var daemon = ReferenceDaemon()
            var ref = ReferenceClient()
            var state = HomeFeedState()
            var stream = HomeFeedStream()

            func feedBytes(_ data: Data, splitAt offset: Int?) -> (ok: Bool, published: [HomeFeedState]) {
                var published: [HomeFeedState] = []
                if let offset, offset > 0, offset < data.count {
                    let first = data[..<offset]
                    let second = data[offset...]
                    guard stream.receive(first, state: &state, decoder: decoder, publish: { published.append($0) }) else {
                        return (false, published)
                    }
                    let ok = stream.receive(second, state: &state, decoder: decoder, publish: { published.append($0) })
                    return (ok, published)
                }
                let ok = stream.receive(data, state: &state, decoder: decoder, publish: { published.append($0) })
                return (ok, published)
            }

            func openAndDeliverSnapshot() -> Bool {
                daemon.openConnection()
                stream = HomeFeedStream()
                guard stream.awaitingFrame && !stream.receivedSnapshot else { return false }
                guard let snap = daemon.nextCoalescedEvent() else { return false }
                let bytes = encodeEvent(snap)
                let res = feedBytes(bytes, splitAt: bytes.count / 2)
                let refRes = ref.apply(snap)
                return res.ok && refRes.accepted
                    && res.published.count == 1
                    && stream.receivedSnapshot
                    && !stream.awaitingFrame
                    && state.version == ref.version
                    && state.rex == ref.rex
                    && state.needs == ref.needs
                    && state.missions == ref.missions
            }

            guard openAndDeliverSnapshot() else { return false }

            for (idx, step) in schedule.enumerated() {
                switch step {
                case .mutateNeed:
                    daemon.needs = [q1]
                case .mutateMission:
                    daemon.missions = [m1]
                case .mutateRex:
                    daemon.rex = .connected
                case .mutateUnrelated:
                    daemon.unrelatedCounter += 1
                    if stream.receivedSnapshot, let ev = daemon.nextCoalescedEvent() {
                        let bytes = encodeEvent(ev, includeUnrelatedLive: true)
                        let res = feedBytes(bytes, splitAt: (idx % max(1, bytes.count - 1)) + 1)
                        let refRes = ref.apply(ev)
                        guard res.ok == refRes.accepted
                            && (res.published.count == (refRes.published ? 1 : 0))
                            && state.version == ref.version
                        else { return false }
                    }
                case .flushCoalesced:
                    if stream.receivedSnapshot, let ev = daemon.nextCoalescedEvent() {
                        let bytes = encodeEvent(ev)
                        let res = feedBytes(bytes, splitAt: bytes.count / 3)
                        let refRes = ref.apply(ev)
                        guard res.ok == refRes.accepted
                            && (res.published.count == (refRes.published ? 1 : 0))
                            && state.version == ref.version
                            && state.needs == ref.needs
                            && state.missions == ref.missions
                        else { return false }
                    }
                case .disconnect:
                    ref.disconnect()
                    stream = HomeFeedStream()
                    guard stream.awaitingFrame && !stream.receivedSnapshot else { return false }
                case .staleDelta:
                    let before = state
                    let stale = HomeEvent.change(HomeChange(version: state.version + 1, rex: .tooOld, needs: []))
                    let res = feedBytes(encodeEvent(stale), splitAt: nil)
                    let refRes = ref.apply(stale)
                    guard !res.ok && !refRes.accepted && res.published.isEmpty && state == before else {
                        return false
                    }
                    guard openAndDeliverSnapshot() else { return false }
                case .corruptFrame:
                    let before = state
                    let bad = Data("{malformed-json\n".utf8)
                    let res = feedBytes(bad, splitAt: 5)
                    guard !res.ok && res.published.isEmpty && state == before else { return false }
                    ref.disconnect()
                    guard openAndDeliverSnapshot() else { return false }
                case .midstreamAll:
                    // Midstream `All` (as after `lost_a_chapter`) replaces full state and keeps connection live.
                    daemon.version += 1
                    let snap = HomeEvent.all(HomeSnapshot(
                        version: daemon.version,
                        rex: daemon.rex,
                        needs: daemon.needs,
                        missions: daemon.missions
                    ))
                    daemon.sentRex = daemon.rex
                    daemon.sentNeeds = daemon.needs
                    daemon.sentMissions = daemon.missions
                    daemon.sentUnrelated = daemon.unrelatedCounter
                    let bytes = encodeEvent(snap)
                    let res = feedBytes(bytes, splitAt: bytes.count / 2)
                    let refRes = ref.apply(snap)
                    guard res.ok && refRes.accepted && res.published.count == 1
                        && state.version == ref.version
                        && state.needs == ref.needs
                        && state.missions == ref.missions
                    else { return false }
                }
            }

            // Final coalesced drain must bring client state into exact equivalence with daemon.
            if let ev = daemon.nextCoalescedEvent() {
                let bytes = encodeEvent(ev)
                let res = feedBytes(bytes, splitAt: bytes.count / 2)
                let refRes = ref.apply(ev)
                guard res.ok == refRes.accepted else { return false }
            }
            return state.version == ref.version
                && state.rex == daemon.rex
                && state.needs == daemon.needs
                && state.missions == daemon.missions
                && !stream.awaitingFrame
        }

        func explore() -> Bool {
            if schedule.count == WireEvent.allCases.count {
                orderings += 1
                return replay()
            }
            for event in WireEvent.allCases where !schedule.contains(event) {
                if let prior = event.after, !schedule.contains(prior) { continue }
                schedule.append(event)
                if !explore() { return false }
                schedule.removeLast()
            }
            return true
        }

        guard explore() else {
            return XCTFail("NDJSON stream mismatch in ordering \(schedule)")
        }
        // 9! / (4! * 2!) = 7,560 topological interleavings, each driving real JSONDecoder + HomeFeedStream.
        XCTAssertEqual(orderings, 7_560)
    }

    // Exhaustively verifies every single-byte split and 1-byte-at-a-time streaming over a
    // multi-event NDJSON stream with UTF-8, blank lines, CRLF, silent unrelated changes,
    // coalesced multi-field deltas, midstream All, and empty-needs clearing.
    func testEveryMultiFrameByteSplitAndAwaitingFrameInvariant() {
        let frames = [
            FeedFixtureJSON.all(version: 1, rex: "connecting", needs: [], missions: []),
            // Unrelated activity-only change advances version without waking main thread.
            FeedFixtureJSON.change(version: 2, includeUnrelatedLive: true),
            // Coalesced delta changing rex, needs (with multi-byte UTF-8), and missions together.
            FeedFixtureJSON.change(
                version: 3,
                rex: "connected",
                needs: [FeedFixtureJSON.need("n1", text: "Café? 🌿", seen: "s1", session: "sess-1")],
                missions: [FeedFixtureJSON.mission("m1", title: "Ship", state: "\"working\"")]
            ),
            // Midstream All re-snapshot (as after chapter withdrawal) keeps stream synchronized.
            FeedFixtureJSON.all(
                version: 4,
                rex: "connected",
                needs: [FeedFixtureJSON.need("n2", kind: "review", text: "Check PR", seen: "s2", mission: "m1")],
                missions: [FeedFixtureJSON.mission("m1", title: "Ship", state: "\"done\"")]
            ),
            // Explicit empty needs array clears the queue.
            FeedFixtureJSON.change(version: 5, needs: []),
        ]
        let wireText = frames[0] + "\n\n"
            + frames[1] + "\r\n"
            + frames[2] + "\n"
            + frames[3] + "\n\n"
            + frames[4] + "\n"
        let bytes = Data(wireText.utf8)
        let decoder = JSONDecoder()

        let expectedPublishedVersions: [UInt64] = [1, 3, 4, 5]

        // 1. Every single split point across the entire byte stream.
        for split in 0...bytes.count {
            var stream = HomeFeedStream()
            var state = HomeFeedState()
            var publishedVersions: [UInt64] = []
            for chunk in [bytes[..<split], bytes[split...]] {
                XCTAssertTrue(
                    stream.receive(chunk, state: &state, decoder: decoder) {
                        publishedVersions.append($0.version)
                    },
                    "Failed at split \(split)"
                )
            }
            XCTAssertEqual(publishedVersions, expectedPublishedVersions, "at split \(split)")
            XCTAssertEqual(state.version, 5, "at split \(split)")
            XCTAssertEqual(state.rex, .connected, "at split \(split)")
            XCTAssertTrue(state.needs.isEmpty, "at split \(split)")
            XCTAssertEqual(state.missions.first?.state, .done, "at split \(split)")
            XCTAssertFalse(stream.awaitingFrame, "at split \(split)")
        }

        // 2. One-byte-at-a-time streaming checking `awaitingFrame` at every single byte.
        var stream = HomeFeedStream()
        var state = HomeFeedState()
        var publishedVersions: [UInt64] = []
        var sawFirstNewline = false
        var partialLen = 0
        for index in bytes.indices {
            let byte = bytes[index]
            let chunk = bytes[index...index]
            XCTAssertTrue(stream.receive(chunk, state: &state, decoder: decoder) {
                publishedVersions.append($0.version)
            })
            if byte == 0x0A {
                if partialLen > 0 { sawFirstNewline = true }
                partialLen = 0
            } else {
                partialLen += 1
            }
            let expectedAwaiting = !sawFirstNewline || partialLen > 0
            XCTAssertEqual(stream.awaitingFrame, expectedAwaiting, "at byte \(index)")
        }
        XCTAssertEqual(publishedVersions, expectedPublishedVersions)
        XCTAssertEqual(state.version, 5)
    }

    // Exhaustive matrix of bad wire frames verifying rejection, zero partial state corruption,
    // line-limit enforcement, and mandatory snapshot-first on a fresh stream.
    func testMalformedGapOversizeAndPreSnapshotFaultMatrix() {
        let decoder = JSONDecoder()
        let q1JSON = FeedFixtureJSON.need("q-keep", text: "Keep me", seen: "1", session: "s1")
        let snap1 = FeedFixtureJSON.all(version: 1, rex: "connected", needs: [q1JSON], missions: [])

        // Case A: Pre-snapshot Change on a brand new stream with prior retained HomeFeedState.
        var retained = HomeFeedState()
        var firstConn = HomeFeedStream()
        XCTAssertTrue(firstConn.receive(Data((snap1 + "\n").utf8), state: &retained, decoder: decoder) { _ in })
        XCTAssertEqual(retained.version, 1)

        for candidateVersion: UInt64 in [0, 1, 2, 3, UInt64.max] {
            var newConn = HomeFeedStream()
            var copy = retained
            var published = 0
            let delta = FeedFixtureJSON.change(version: candidateVersion, needs: [])
            XCTAssertFalse(
                newConn.receive(Data((delta + "\n").utf8), state: &copy, decoder: decoder) { _ in published += 1 },
                "Pre-snapshot delta v\(candidateVersion) must be rejected"
            )
            XCTAssertEqual(copy, retained)
            XCTAssertEqual(published, 0)
            XCTAssertFalse(newConn.receivedSnapshot)
        }

        // Case B: Packed chunk with valid snapshot followed immediately by each bad frame class.
        let badFrames: [(String, String)] = [
            ("truncated", "{\"change\":{\"version\":2"),
            ("malformed_json", "{not-json"),
            ("empty_object", "{}"),
            ("missing_needs_in_all", "{\"all\":{\"version\":2,\"rex\":\"connected\"}}"),
            ("corrupt_need_element", "{\"change\":{\"version\":2,\"needs\":[{\"id\":123}]}}"),
            ("duplicate_version", FeedFixtureJSON.change(version: 1, needs: [])),
            ("zero_version", FeedFixtureJSON.change(version: 0, needs: [])),
            ("skipped_version", FeedFixtureJSON.change(version: 3, needs: [])),
            ("oversize_line", String(repeating: "x", count: 513)),
        ]

        for (label, bad) in badFrames {
            var state = HomeFeedState()
            var stream = HomeFeedStream(limit: 512)
            var published: [UInt64] = []
            let chunk = Data((snap1 + "\n" + bad + "\n").utf8)
            XCTAssertFalse(
                stream.receive(chunk, state: &state, decoder: decoder) { published.append($0.version) },
                "Bad frame '\(label)' must return false"
            )
            // The valid prefix snapshot applied; the bad second frame left state intact.
            XCTAssertEqual(published, [1], "for '\(label)'")
            XCTAssertEqual(state.version, 1, "for '\(label)'")
            XCTAssertEqual(state.needs.map(\.id), ["q-keep"], "for '\(label)'")
        }

        // Case C: Exact line-limit boundary split across chunks.
        let exactLine = FeedFixtureJSON.all(version: 1, rex: "connected", needs: [], missions: [])
        do {
            var state = HomeFeedState()
            var stream = HomeFeedStream(limit: exactLine.utf8.count)
            XCTAssertTrue(stream.receive(Data((exactLine + "\n").utf8), state: &state, decoder: decoder) { _ in })
            XCTAssertEqual(state.version, 1)
        }
        do {
            var state = HomeFeedState()
            var stream = HomeFeedStream(limit: exactLine.utf8.count - 1)
            let raw = Data((exactLine + "\n").utf8)
            XCTAssertFalse(stream.receive(raw, state: &state, decoder: decoder) { _ in })
            XCTAssertFalse(state.hasSnapshot)
        }
    }

    // Real loopback end-to-end test exercising `HomeFeedWatcher` across five connections:
    // coalesced stream -> drop -> stale delta rejected -> malformed frame rejected ->
    // version gap rejected -> full snapshot and delta convergence.
    func testLiveWatcherCoalescingReconnectRecoveryAndBadFrames() throws {
        let attempt = FeedLockedBox<Int>(0)
        let server = try FeedMockServer { request, fd in
            guard request.hasPrefix("GET /v1/home/feed?format=\(homeWireFormat) HTTP/1.0\r\n") else { return }
            let n = attempt.withLock { $0 += 1; return $0 }
            let head = "HTTP/1.0 200 OK\r\nContent-Type: application/x-ndjson\r\n\r\n"
            switch n {
            case 1:
                // Connection 1: initial All + unrelated burst + coalesced delta, then abrupt drop.
                let body = FeedFixtureJSON.all(version: 1, rex: "connecting", needs: [], missions: []) + "\n"
                    + FeedFixtureJSON.change(version: 2, includeUnrelatedLive: true) + "\n"
                    + FeedFixtureJSON.change(
                        version: 3,
                        rex: "connected",
                        needs: [FeedFixtureJSON.need("q1", text: "First?", seen: "1")],
                        missions: [FeedFixtureJSON.mission("m1", title: "Run", state: "\"working\"")]
                    ) + "\n"
                writeAll(fd, head + body)
            case 2:
                // Connection 2: stale delta matching v4 BEFORE any All snapshot -> must reject!
                let stale = FeedFixtureJSON.change(
                    version: 4,
                    needs: [FeedFixtureJSON.need("stale-poison", text: "Bad", seen: "9")]
                ) + "\n"
                writeAll(fd, head + stale)
            case 3:
                // Connection 3: valid All then malformed NDJSON line -> must reject and reconnect.
                let body = FeedFixtureJSON.all(version: 1, rex: "connected", needs: [], missions: []) + "\n"
                    + "{broken-json\n"
                writeAll(fd, head + body)
            case 4:
                // Connection 4: valid All then out-of-sequence v3 gap -> must reject and reconnect.
                let body = FeedFixtureJSON.all(version: 1, rex: "connected", needs: [], missions: []) + "\n"
                    + FeedFixtureJSON.change(version: 3, needs: [FeedFixtureJSON.need("gap-poison", text: "Gap", seen: "1")]) + "\n"
                writeAll(fd, head + body)
            default:
                // Connection 5: full All + v2 delta delivering final state.
                let body = FeedFixtureJSON.all(
                    version: 1,
                    rex: "connected",
                    needs: [FeedFixtureJSON.need("q-final", text: "Done?", seen: "2")],
                    missions: [FeedFixtureJSON.mission("m2", title: "Ship", state: "\"done\"")]
                ) + "\n"
                    + FeedFixtureJSON.change(version: 2, needs: []) + "\n"
                writeAll(fd, head + body)
                Thread.sleep(forTimeInterval: 0.3)
            }
        }
        defer { server.stop() }

        let client = DaemonClient(
            endpoint: .tcp(host: "127.0.0.1", port: server.port),
            tokenProvider: { "test-token" }
        )
        let converged = XCTestExpectation(description: "Watcher converged on connection 5")
        let sawPoison = FeedLockedBox<Bool>(false)
        let watcher = HomeFeedWatcher(client: client) { state, conn in
            if state.needs.contains(where: { $0.id == "stale-poison" || $0.id == "gap-poison" }) {
                sawPoison.withLock { $0 = true }
            }
            if case .connected(.connected) = conn,
               state.version == 2,
               state.needs.isEmpty,
               state.missions.first?.id == "m2"
            {
                converged.fulfill()
            }
        }
        watcher.start()
        defer { watcher.stop() }

        wait(for: [converged], timeout: 8.0)
        XCTAssertFalse(sawPoison.withLock { $0 }, "Stale or gapped delta must never enter client state")
    }

    // Regression test: when a previously connected daemon upgrades to an incompatible wire
    // format (HTTP 426 UPGRADE_REQUIRED), the watcher must clear stale snapshot data instead
    // of continuing to emit stale `needs` with `hasSnapshot == true`, and must ignore any
    // response body on the 426 status.
    func testFormatMismatchClearsStaleSnapshotAndIgnoresErrorBody() throws {
        try assertRejectedFeed(status: "426 Upgrade Required", expected: .formatMismatch)
    }

    func testAccessRefusalClearsStaleSnapshotAndIgnoresErrorBody() throws {
        try assertRejectedFeed(status: "403 Forbidden", expected: .authRefused)
    }

    private func assertRejectedFeed(status: String, expected: DaemonConnectionState) throws {
        let attempt = FeedLockedBox<Int>(0)
        let server = try FeedMockServer { _, fd in
            let n = attempt.withLock { $0 += 1; return $0 }
            if n == 1 {
                let head = "HTTP/1.0 200 OK\r\nContent-Type: application/x-ndjson\r\n\r\n"
                let snap = FeedFixtureJSON.all(
                    version: 1,
                    rex: "connected",
                    needs: [FeedFixtureJSON.need("q-old", text: "Old question?", seen: "1")],
                    missions: [FeedFixtureJSON.mission("m-old", title: "Old", state: "\"working\"")]
                ) + "\n"
                writeAll(fd, head + snap)
            } else {
                // A rejected request can carry a decoy snapshot body.
                let head = "HTTP/1.0 \(status)\r\nContent-Type: application/x-ndjson\r\n\r\n"
                let decoy = FeedFixtureJSON.all(
                    version: 9,
                    rex: "connected",
                    needs: [FeedFixtureJSON.need("q-decoy", text: "Decoy", seen: "9")],
                    missions: []
                ) + "\n"
                writeAll(fd, head + decoy)
            }
        }
        defer { server.stop() }

        let client = DaemonClient(
            endpoint: .tcp(host: "127.0.0.1", port: server.port),
            tokenProvider: { "test-token" }
        )
        let gotInitial = XCTestExpectation(description: "Received initial connected snapshot")
        let gotMismatch = XCTestExpectation(description: "Received \(status) with cleared state")
        let mismatchState = FeedLockedBox<HomeFeedState?>(nil)
        let mismatchBadge = FeedLockedBox<BadgeState?>(nil)
        let deliverer = FeedRecordingDeliverer()
        let coordinator = FeedLockedBox(NotificationCoordinator(deliverer: deliverer))

        let watcher = HomeFeedWatcher(client: client) { state, conn in
            let badge = coordinator.withLock {
                $0.process(
                    needs: state.needs,
                    hasSnapshot: state.hasSnapshot,
                    connection: conn,
                    isPopoverVisible: false,
                    isRexFrontmost: false
                )
            }
            if case .connected = conn, state.needs.first?.id == "q-old" {
                gotInitial.fulfill()
            } else if conn == expected {
                mismatchState.withLock {
                    if $0 == nil {
                        $0 = state
                        mismatchBadge.withLock { $0 = badge }
                        gotMismatch.fulfill()
                    }
                }
            }
        }
        watcher.start()
        defer { watcher.stop() }

        wait(for: [gotInitial, gotMismatch], timeout: 5.0)
        let observed = try XCTUnwrap(mismatchState.withLock { $0 })
        let badge = try XCTUnwrap(mismatchBadge.withLock { $0 })
        XCTAssertFalse(observed.hasSnapshot)
        XCTAssertTrue(observed.needs.isEmpty)
        XCTAssertTrue(observed.missions.isEmpty)
        XCTAssertEqual(badge.blockingCount, 0)
        XCTAssertEqual(badge.connection, expected)
    }
}
