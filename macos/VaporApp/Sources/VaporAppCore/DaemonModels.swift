// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import Foundation

/// Wire format version for `GET /v1/home/feed?format=...`, matching `vapor_proto::home::FORMAT`.
public let homeWireFormat: UInt32 = 20

public enum RexState: String, Codable, Equatable, Sendable {
    case connected
    case connecting
    case notRunning = "not_running"
    case notInstalled = "not_installed"
    case tooOld = "too_old"
    case unknown

    public init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        let raw = (try? container.decode(String.self)) ?? ""
        self = RexState(rawValue: raw) ?? .unknown
    }
}

public enum NeedKind: String, Codable, Equatable, Sendable {
    case question
    case checkSession = "check_session"
    case permission
    case signIn = "sign_in"
    case usage
    case review
    case missionResult = "mission_result"
    case unknown

    public init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        let raw = (try? container.decode(String.self)) ?? ""
        self = NeedKind(rawValue: raw) ?? .unknown
    }
}

public struct Answer: Codable, Equatable, Sendable {
    public let id: String
    public let label: String
    public let covers: String?
    public let opens: Bool

    public init(id: String, label: String, covers: String? = nil, opens: Bool = false) {
        self.id = id
        self.label = label
        self.covers = covers
        self.opens = opens
    }

    enum CodingKeys: String, CodingKey {
        case id, label, covers, opens
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        label = try container.decode(String.self, forKey: .label)
        covers = try container.decodeIfPresent(String.self, forKey: .covers)
        opens = try container.decodeIfPresent(Bool.self, forKey: .opens) ?? false
    }
}

public enum NeedReply: Equatable, Sendable, Decodable {
    case one([Answer])
    case several([Answer])
    case text
    case pane
    case unknown

    enum CodingKeys: String, CodingKey {
        case with
        case answers
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let kind = try container.decode(String.self, forKey: .with)
        switch kind {
        case "one":
            self = .one(try container.decodeIfPresent([Answer].self, forKey: .answers) ?? [])
        case "several":
            self = .several(try container.decodeIfPresent([Answer].self, forKey: .answers) ?? [])
        case "text":
            self = .text
        case "pane":
            self = .pane
        default:
            self = .unknown
        }
    }
}

public struct Need: Equatable, Sendable, Decodable {
    public let id: String
    public let kind: NeedKind
    public let from: String
    public let client: String?
    public let session: String?
    public let mission: String?
    public let text: String
    public let detail: String?
    public let held: String?
    public let care: Bool
    public let unchecked: Bool
    public let failed: Bool
    public let reply: NeedReply
    public let since: UInt64
    public let until: UInt64?
    public let seen: String
    private struct Decision: Decodable {
        let requested: Bool
        let original: String?
    }
    let notificationVersion: String
    private let requested: Bool

    public init(
        id: String,
        kind: NeedKind,
        from: String,
        client: String? = nil,
        session: String? = nil,
        mission: String? = nil,
        text: String,
        detail: String? = nil,
        held: String? = nil,
        care: Bool = false,
        unchecked: Bool = false,
        failed: Bool = false,
        reply: NeedReply = .text,
        since: UInt64 = 0,
        until: UInt64? = nil,
        seen: String = "1"
    ) {
        self.id = id
        self.kind = kind
        self.from = from
        self.client = client
        self.session = session
        self.mission = mission
        self.text = text
        self.detail = detail
        self.held = held
        self.care = care
        self.unchecked = unchecked
        self.failed = failed
        self.reply = reply
        self.since = since
        self.until = until
        self.seen = seen
        self.notificationVersion = seen
        self.requested = false
    }

    // [queue.person-answers] Home keeps this item visible while the agent works.
    var waitingForInfo: Bool {
        kind == .question && requested && !care && !unchecked && !failed
    }

    /// True when work is blocked waiting for a person's decision or sign-in.
    public var isBlocking: Bool {
        kind != .review && kind != .missionResult && !waitingForInfo
    }

    /// Session or mission ID that opens this item in Rex.
    public var openTarget: String? {
        session ?? mission
    }

    enum CodingKeys: String, CodingKey {
        case id, kind, from, client, session, mission, text, detail, held
        case care, unchecked, failed, reply, since, until, seen, decision
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        kind = try container.decode(NeedKind.self, forKey: .kind)
        from = try container.decode(String.self, forKey: .from)
        client = try container.decodeIfPresent(String.self, forKey: .client)
        session = try container.decodeIfPresent(String.self, forKey: .session)
        mission = try container.decodeIfPresent(String.self, forKey: .mission)
        text = try container.decode(String.self, forKey: .text)
        detail = try container.decodeIfPresent(String.self, forKey: .detail)
        held = try container.decodeIfPresent(String.self, forKey: .held)
        care = try container.decodeIfPresent(Bool.self, forKey: .care) ?? false
        unchecked = try container.decodeIfPresent(Bool.self, forKey: .unchecked) ?? false
        failed = try container.decodeIfPresent(Bool.self, forKey: .failed) ?? false
        reply = try container.decodeIfPresent(NeedReply.self, forKey: .reply) ?? .unknown
        since = try container.decodeIfPresent(UInt64.self, forKey: .since) ?? 0
        until = try container.decodeIfPresent(UInt64.self, forKey: .until)
        seen = try container.decode(String.self, forKey: .seen)
        let decision = try container.decodeIfPresent(Decision.self, forKey: .decision)
        requested = decision?.requested ?? false
        notificationVersion = seen.hasPrefix("question-pane-") ? (decision?.original ?? seen) : seen
    }
}

public enum MissionState: Equatable, Sendable, Decodable {
    case needsYou
    case waitingForUsage(until: UInt64?)
    case working
    case done
    case resting
    case paused
    case archived
    case unknown

    private enum WaitingKeys: String, CodingKey {
        case waitingForUsage = "waiting_for_usage"
    }

    private struct WaitingBody: Decodable {
        let until: UInt64?
    }

    public init(from decoder: Decoder) throws {
        if let single = try? decoder.singleValueContainer(),
           let raw = try? single.decode(String.self)
        {
            switch raw {
            case "needs_you": self = .needsYou
            case "working": self = .working
            case "done": self = .done
            case "resting": self = .resting
            case "paused": self = .paused
            case "archived": self = .archived
            default: self = .unknown
            }
            return
        }
        if let container = try? decoder.container(keyedBy: WaitingKeys.self),
           let body = try? container.decode(WaitingBody.self, forKey: .waitingForUsage)
        {
            self = .waitingForUsage(until: body.until)
            return
        }
        self = .unknown
    }
}

public struct MissionSummary: Equatable, Sendable, Decodable {
    private struct FindingLine: Decodable {
        let text: String
    }

    enum ReportPause: Equatable, Sendable {
        case resume(revision: UInt64, until: UInt64?)
        case limited
    }

    private struct StopPolicy: Decodable {
        let until: UInt64?
    }

    public struct Checks: Equatable, Sendable, Decodable {
        public struct Requirement: Equatable, Sendable, Decodable {
            public let id: String
            public let digest: String

            public init(id: String, digest: String) {
                self.id = id
                self.digest = digest
            }
        }

        public let required: [Requirement]
        public let problem: String?

        public init(required: [Requirement], problem: String? = nil) {
            self.required = required
            self.problem = problem
        }

        public var ids: String {
            required.map(\.id).joined(separator: ", ")
        }

        public var summary: String {
            if let problem {
                return "Required checks (\(ids)) · \(problem)"
            }
            return "Required checks passed (\(ids))"
        }
    }

    public let id: String
    public let title: String
    public let state: MissionState
    public let checks: Checks?
    public let status: String
    public let failed: Bool
    let reportPause: ReportPause?
    let nextCheck: Date?
    let checkIn: MissionCheckIn?
    let findings: String

    public init(
        id: String,
        title: String,
        state: MissionState,
        checks: Checks? = nil,
        status: String = "",
        failed: Bool = false
    ) {
        self.id = id
        self.title = title
        self.state = state
        self.checks = checks
        self.status = status
        self.failed = failed
        reportPause = nil
        nextCheck = nil
        checkIn = nil
        findings = ""
    }

    enum CodingKeys: String, CodingKey {
        case id, title, state, status, failed, checks, findings
        case nextCheck = "next_check"
        case checkIn = "summary"
        case reportPause = "report_pause"
        case autoStop = "auto_stop"
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        title = try container.decode(String.self, forKey: .title)
        state = try container.decode(MissionState.self, forKey: .state)
        checks = try container.decodeIfPresent(Checks.self, forKey: .checks)
        status = try container.decodeIfPresent(String.self, forKey: .status) ?? ""
        let seconds = try? container.decode(UInt64.self, forKey: .nextCheck)
        nextCheck = seconds.flatMap(MissionCheckIn.date)
        checkIn = try? container.decode(MissionCheckIn.self, forKey: .checkIn)
        let lines = try? container.decode([FindingLine].self, forKey: .findings)
        findings = lines?.map(\.text).joined(separator: "\n") ?? ""
        failed = try container.decodeIfPresent(Bool.self, forKey: .failed) ?? false
        if state == .paused, !failed, container.contains(.reportPause) {
            reportPause = try? Self.decodeReportPause(container)
        } else {
            reportPause = nil
        }
    }

    private static func decodeReportPause(_ container: KeyedDecodingContainer<CodingKeys>) throws -> ReportPause? {
        if (try? container.decode(String.self, forKey: .reportPause)) == "limited" {
            return .limited
        }
        // Only the exact resume variant can suggest an action. Keep the card for unknown variants.
        let variants = try container.decode([String: [String: UInt64]].self, forKey: .reportPause)
        guard variants.count == 1, let resume = variants["resume"], resume.count == 1,
              let revision = resume["revision"] else { return nil }
        let until = try container.decodeIfPresent(StopPolicy.self, forKey: .autoStop)?.until
        return .resume(revision: revision, until: until)
    }
}

public enum WakeMode: String, Codable, Sendable {
    case automatic, awake, unlocked
}

public struct WakeState: Equatable, Sendable, Decodable {
    public let mode: WakeMode
    public let support: String
}

/// A read-only description of open work in the order supplied by the service.
public struct WorkSummary: Equatable, Sendable, Decodable {
    public enum Owner: Equatable, Sendable, Decodable {
        case session(String)
        case mission(String)

        enum CodingKeys: String, CodingKey {
            case session, mission
        }

        public init(from decoder: Decoder) throws {
            let container = try decoder.container(keyedBy: CodingKeys.self)
            if let session = try container.decodeIfPresent(String.self, forKey: .session) {
                self = .session(session)
            } else {
                self = .mission(try container.decode(String.self, forKey: .mission))
            }
        }
    }

    public let id: UInt64
    public let owner: Owner
    public let title: String
    public let status: String
    public let next: String
}

/// [work.request] Only a current read supplies instructions. Previous references identify the owner and request.
public enum WorkStatus: Equatable, Sendable, Decodable {
    case current
    case unavailable([Reference])

    public struct Reference: Equatable, Sendable, Decodable {
        public let owner: WorkSummary.Owner
        public let id: UInt64

        public init(from decoder: Decoder) throws {
            var pair = try decoder.unkeyedContainer()
            owner = try pair.decode(WorkSummary.Owner.self)
            id = try pair.decode(UInt64.self)
            guard pair.isAtEnd else {
                throw DecodingError.dataCorruptedError(in: pair, debugDescription: "Expected an owner and a request number")
            }
        }
    }

    enum CodingKeys: String, CodingKey { case unavailable }

    public init(from decoder: Decoder) throws {
        if (try? decoder.singleValueContainer().decode(String.self)) == "current" {
            self = .current
        } else {
            let container = try decoder.container(keyedBy: CodingKeys.self)
            self = .unavailable(try container.decode([Reference].self, forKey: .unavailable))
        }
    }
}

public struct HomeSnapshot: Equatable, Sendable, Decodable {
    public let version: UInt64
    public let rex: RexState
    public let wake: WakeState?
    public let needs: [Need]
    public let missions: [MissionSummary]
    public let work: [WorkSummary]
    public let workStatus: WorkStatus

    public init(
        version: UInt64,
        rex: RexState = .connecting,
        wake: WakeState? = nil,
        needs: [Need] = [],
        missions: [MissionSummary] = [],
        work: [WorkSummary] = [],
        workStatus: WorkStatus = .current
    ) {
        self.version = version
        self.rex = rex
        self.wake = wake
        self.needs = needs
        self.missions = missions
        self.work = work
        self.workStatus = workStatus
    }

    enum CodingKeys: String, CodingKey {
        case version, rex, wake, needs, missions, work
        case workStatus = "work_status"
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        version = try container.decode(UInt64.self, forKey: .version)
        wake = try container.decodeIfPresent(WakeState.self, forKey: .wake)
        rex = try container.decodeIfPresent(RexState.self, forKey: .rex) ?? .unknown
        needs = try container.decode([Need].self, forKey: .needs)
        missions = try container.decodeIfPresent([MissionSummary].self, forKey: .missions) ?? []
        work = try container.decodeIfPresent([WorkSummary].self, forKey: .work) ?? []
        workStatus = try container.decodeIfPresent(WorkStatus.self, forKey: .workStatus) ?? .current
    }
}

public struct HomeChange: Equatable, Sendable, Decodable {
    public let version: UInt64
    public let rex: RexState?
    public let wake: WakeState?
    public let needs: [Need]?
    public let missions: [MissionSummary]?
    public let work: [WorkSummary]?
    public let workStatus: WorkStatus?

    enum CodingKeys: String, CodingKey {
        case version, rex, wake, needs, missions, work
        case workStatus = "work_status"
    }

    public init(
        version: UInt64,
        rex: RexState? = nil,
        wake: WakeState? = nil,
        needs: [Need]? = nil,
        missions: [MissionSummary]? = nil,
        work: [WorkSummary]? = nil,
        workStatus: WorkStatus? = nil
    ) {
        self.version = version
        self.rex = rex
        self.wake = wake
        self.needs = needs
        self.missions = missions
        self.work = work
        self.workStatus = workStatus
    }
}

public enum HomeEvent: Equatable, Sendable, Decodable {
    case all(HomeSnapshot)
    case change(HomeChange)

    enum CodingKeys: String, CodingKey {
        case all
        case change
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        if let snapshot = try container.decodeIfPresent(HomeSnapshot.self, forKey: .all) {
            self = .all(snapshot)
            return
        }
        if let delta = try container.decodeIfPresent(HomeChange.self, forKey: .change) {
            self = .change(delta)
            return
        }
        throw DecodingError.dataCorrupted(
            DecodingError.Context(
                codingPath: decoder.codingPath,
                debugDescription: "Expected 'all' or 'change' home event"
            )
        )
    }
}

/// Incremental state tracked from `/v1/home/feed`.
public struct HomeFeedState: Equatable, Sendable {
    public var version: UInt64
    public var rex: RexState
    public var needs: [Need]
    public var missions: [MissionSummary]
    public var work: [WorkSummary]
    public var workStatus: WorkStatus
    public var wake: WakeState?
    public var hasSnapshot: Bool

    public init() {
        self.version = 0
        self.rex = .connecting
        self.needs = []
        self.missions = []
        self.work = []
        self.workStatus = .current
        self.hasSnapshot = false
    }

    /// Applies an event. Returns `false` when a `change` skipped a version and the feed must reopen.
    @discardableResult
    public mutating func apply(_ event: HomeEvent) -> Bool {
        switch event {
        case .all(let snapshot):
            version = snapshot.version
            rex = snapshot.rex
            wake = snapshot.wake
            needs = snapshot.needs
            missions = snapshot.missions
            workStatus = snapshot.workStatus
            work = workStatus == .current ? snapshot.work : []
            hasSnapshot = true
            return true
        case .change(let delta):
            guard hasSnapshot, version < UInt64.max, delta.version == version + 1 else {
                return false
            }
            version = delta.version
            if let rex = delta.rex {
                self.rex = rex
            }
            if let wake = delta.wake { self.wake = wake }
            if let needs = delta.needs {
                self.needs = needs
            }
            if let status = delta.workStatus { workStatus = status }
            if workStatus != .current {
                work = []
            } else if let cards = delta.work {
                work = cards
            }
            if let missions = delta.missions {
                self.missions = missions
            }
            return true
        }
    }
}

public enum HomeRequest: Encodable, Equatable, Sendable {
    case show(from: String? = nil, folder: String? = nil, front: Bool = true)
    case open(session: String, from: String? = nil)
    case setWake(from: WakeMode, to: WakeMode)

    enum CodingKeys: String, CodingKey {
        case action = "do"
        case to
        case from
        case folder
        case front
        case session
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .setWake(let from, let to):
            try container.encode("set_wake", forKey: .action)
            try container.encode(from, forKey: .from)
            try container.encode(to, forKey: .to)
        case .show(let from, let folder, let front):
            try container.encode("show", forKey: .action)
            try container.encodeIfPresent(from, forKey: .from)
            try container.encodeIfPresent(folder, forKey: .folder)
            if front {
                try container.encode(true, forKey: .front)
            }
        case .open(let session, let from):
            try container.encode("open", forKey: .action)
            try container.encode(session, forKey: .session)
            try container.encodeIfPresent(from, forKey: .from)
        }
    }
}

public enum HomeReply: Equatable, Sendable, Decodable {
    case done
    case shown(group: String, say: String?)
    case refused(why: String, say: String)
    case other(String)

    enum CodingKeys: String, CodingKey {
        case result
        case group
        case say
        case why
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let result = try container.decode(String.self, forKey: .result)
        switch result {
        case "done":
            self = .done
        case "shown":
            let group = try container.decode(String.self, forKey: .group)
            let say = try container.decodeIfPresent(String.self, forKey: .say)
            self = .shown(group: group, say: say)
        case "refused":
            let why = try container.decodeIfPresent(String.self, forKey: .why) ?? "failed"
            let say = try container.decodeIfPresent(String.self, forKey: .say) ?? "Vapor refused the request."
            self = .refused(why: why, say: say)
        default:
            self = .other(result)
        }
    }
}

public enum DaemonConnectionState: Equatable, Sendable {
    case connecting
    case connected(rex: RexState)
    case offline(String)
    case formatMismatch
    case authRefused
}

// MARK: - Field Checks Wire Models

public enum FieldCheckRunner: String, Equatable, Sendable, Decodable {
    case node
    case rust
}

public enum FieldCheckOutcome: String, Equatable, Sendable, Decodable {
    case passed
    case failed
    case incomplete
}

public enum FieldCheckState: String, Equatable, Sendable, Decodable {
    case missing
    case stale
    case incomplete
    case failed
    case advisory
    case passed
}

public struct FieldCheckSpec: Equatable, Sendable, Decodable {
    public let id: String
    public let claim: String
    public let tests: [String]
    public let files: [String]
    public let counterexample: String
    public let control: String
    public let runner: FieldCheckRunner
    public let command: [String]
    public let cases: [String]

    public init(
        id: String,
        claim: String,
        tests: [String],
        files: [String],
        counterexample: String,
        control: String,
        runner: FieldCheckRunner,
        command: [String],
        cases: [String]
    ) {
        self.id = id
        self.claim = claim
        self.tests = tests
        self.files = files
        self.counterexample = counterexample
        self.control = control
        self.runner = runner
        self.command = command
        self.cases = cases
    }
}

public struct FieldCheckAttempt: Equatable, Sendable, Decodable {
    public let number: UInt64
    public let worktree: String
    public let revision: String
    public let clean: Bool
    public let digest: String
    public let decision: UInt64?
    public let author: String?
    public let started: UInt64
    public let finished: UInt64?
    public let outcome: FieldCheckOutcome
    public let failedCase: String?

    public init(
        number: UInt64,
        worktree: String,
        revision: String,
        clean: Bool,
        digest: String,
        decision: UInt64? = nil,
        author: String? = nil,
        started: UInt64,
        finished: UInt64? = nil,
        outcome: FieldCheckOutcome,
        failedCase: String? = nil
    ) {
        self.number = number
        self.worktree = worktree
        self.revision = revision
        self.clean = clean
        self.digest = digest
        self.decision = decision
        self.author = author
        self.started = started
        self.finished = finished
        self.outcome = outcome
        self.failedCase = failedCase
    }

    enum CodingKeys: String, CodingKey {
        case number, worktree, revision, clean, digest, decision, author, started, finished, outcome
        case failedCase = "failed_case"
    }
}

public struct FieldCheckReplayImpact: Equatable, Sendable, Decodable {
    public let otherRevision: Bool
    public let otherWorktree: Bool
    public let missions: Int
    public let requests: Int
    public let inSession: Bool

    public init(
        otherRevision: Bool = false,
        otherWorktree: Bool = false,
        missions: Int = 0,
        requests: Int = 0,
        inSession: Bool = false
    ) {
        self.otherRevision = otherRevision
        self.otherWorktree = otherWorktree
        self.missions = missions
        self.requests = requests
        self.inSession = inSession
    }

    enum CodingKeys: String, CodingKey {
        case otherRevision = "other_revision"
        case otherWorktree = "other_worktree"
        case missions
        case requests
        case inSession = "in_session"
    }
}

public struct FieldCheckFinding: Equatable, Sendable, Decodable {
    public let check: FieldCheckSpec
    public let digest: String
    public let decision: UInt64?
    public let state: FieldCheckState
    public let attempts: [FieldCheckAttempt]
    public let replayImpact: FieldCheckReplayImpact?

    public init(
        check: FieldCheckSpec,
        digest: String,
        decision: UInt64? = nil,
        state: FieldCheckState,
        attempts: [FieldCheckAttempt] = [],
        replayImpact: FieldCheckReplayImpact? = nil
    ) {
        self.check = check
        self.digest = digest
        self.decision = decision
        self.state = state
        self.attempts = attempts
        self.replayImpact = replayImpact
    }

    enum CodingKeys: String, CodingKey {
        case check, digest, decision, state, attempts
        case replayImpact = "replay_impact"
    }
}

public struct FieldChecksReport: Equatable, Sendable, Decodable {
    public let worktree: String
    public let revision: String
    public let clean: Bool
    public let checks: [FieldCheckFinding]

    public init(
        worktree: String = "",
        revision: String,
        clean: Bool,
        checks: [FieldCheckFinding]
    ) {
        self.worktree = worktree
        self.revision = revision
        self.clean = clean
        self.checks = checks
    }

    enum CodingKeys: String, CodingKey {
        case worktree, revision, clean, checks
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        worktree = try container.decodeIfPresent(String.self, forKey: .worktree) ?? ""
        revision = try container.decode(String.self, forKey: .revision)
        clean = try container.decode(Bool.self, forKey: .clean)
        checks = try container.decode([FieldCheckFinding].self, forKey: .checks)
    }
}
