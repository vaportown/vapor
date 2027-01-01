// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import Foundation

/// [missions.list] Optional evidence on a Home row. A new kind of report must
/// never hide the mission's required checks or change its controls.
struct MissionCheckIn: Decodable, Equatable, Sendable {
    struct Report: Decodable, Equatable, Sendable {
        enum Kind: String, Decodable, Sendable { case result, problem }
        let seq: UInt64
        let at: UInt64
        let by: String
        let kind: Kind
        let text: String

        var valid: Bool {
            seq > 0 && MissionCheckIn.date(at) != nil && nonempty(by) && nonempty(text)
        }
    }

    struct Review: Decodable, Equatable, Sendable {
        let at: UInt64
        let seq: UInt64?
        let headline: String
        let readThrough: UInt64
        let briefRevision: UInt64

        enum CodingKeys: String, CodingKey {
            case at, seq, headline
            case readThrough = "read_through"
            case briefRevision = "brief_revision"
        }
    }

    struct Objectives: Decodable, Equatable, Sendable {
        struct Step: Decodable, Equatable, Sendable {
            let key: String
            let evidence: String?
            let next: String
            let unchanged: UInt32
            let changedAt: UInt64

            enum CodingKeys: String, CodingKey {
                case key, evidence, next, unchanged
                case changedAt = "changed_at"
            }
        }

        let done, remaining, waiting, uncertain: UInt
        let step: Step?

        var valid: Bool {
            // Check the bounds before adding counts from an unfamiliar sender.
            guard [done, remaining, waiting, uncertain].allSatisfy({ $0 <= 16 }),
                  (1...16).contains(done + remaining), waiting + uncertain <= remaining
            else { return false }
            guard let step else { return true }
            return remaining > 0 && nonempty(step.key) && nonempty(step.next)
        }
    }

    let activity: String?
    let incomplete: Bool
    let reports: [Report]
    let statusFirst: Bool
    let review: Review?
    let objectives: Objectives?

    private enum Key: String, CodingKey {
        case activity, incomplete, latest, earlier, review, objectives
        case statusFirst = "status_first"
    }

    init(from decoder: Decoder) throws {
        let data = try decoder.container(keyedBy: Key.self)
        activity = try? data.decode(String.self, forKey: .activity)
        incomplete = data.contains(.incomplete) && (try? data.decode(Bool.self, forKey: .incomplete)) != false
        var pair: [Report] = []
        if !incomplete, let latest = try? data.decode(Report.self, forKey: .latest), latest.valid {
            pair.append(latest)
            if let earlier = try? data.decode(Report.self, forKey: .earlier), earlier.valid,
               earlier.seq < latest.seq, earlier.kind != latest.kind {
                pair.append(earlier)
            }
        }
        reports = pair
        statusFirst = !pair.isEmpty && (try? data.decode(Bool.self, forKey: .statusFirst)) == true
        let stamp = try? data.decode(Review.self, forKey: .review)
        review = stamp.flatMap { $0.seq != 0 && nonempty($0.headline) && Self.date($0.at) != nil ? $0 : nil }
        let counts = try? data.decode(Objectives.self, forKey: .objectives)
        objectives = counts.flatMap { $0.valid ? $0 : nil }
    }

    static func date(_ seconds: UInt64) -> Date? {
        let instant = Date(timeIntervalSince1970: TimeInterval(seconds))
        return instant < .distantFuture ? instant : nil
    }
}

private func nonempty(_ value: String) -> Bool {
    !value.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
}

extension MissionSummary {
    var statusFirst: Bool {
        failed || checkIn?.incomplete == true || checkIn?.statusFirst == true
    }

    var stateLabel: String {
        switch state {
        case .needsYou: return "Needs you"
        case .waitingForUsage: return "Waiting for usage"
        case .working: return "Working"
        case .done: return nextCheck == nil ? "Brief complete" : "Done, still checking"
        case .resting:
            switch checkIn?.activity {
            case "landing": return "Landing"
            case "blocked", "manager_review": return "Manager follow-up"
            case "scheduled": return "Scheduled"
            default: return "Resting"
            }
        case .paused:
            if failed { return "Paused after failures" }
            return reportPause == nil ? "Paused" : "Paused at report"
        case .archived: return "Archived"
        case .unknown: return "Unknown"
        }
    }

    var checkInLines: [String] {
        var lines: [String] = []
        if let nextCheck, state == .done || state == .resting || state == .working {
            lines.append("Next check · " + nextCheck.formatted(date: .abbreviated, time: .shortened))
        }
        guard let info = checkIn, state != .archived else { return lines }
        if info.incomplete {
            lines.append("History incomplete. New reports may be missing.")
        }
        for report in info.reports {
            guard let date = MissionCheckIn.date(report.at) else { continue }
            let when = date.formatted(date: .abbreviated, time: .shortened)
            lines.append("Unread \(report.kind.rawValue) #\(report.seq) · \(report.by) · \(when)\n\(report.text)")
        }
        if let review = info.review, let date = MissionCheckIn.date(review.at) {
            let note = review.seq.map { " #\($0)" } ?? ""
            let cursor = review.readThrough == 0 ? "" : " · read through #\(review.readThrough)"
            lines.append("Manager review\(note) · \(date.formatted(date: .abbreviated, time: .shortened))\(cursor)")
            if review.headline != status { lines.append(review.headline) }
        }
        if let goals = info.objectives {
            var counts = ["\(goals.done) done", "\(goals.remaining) left"]
            if goals.waiting > 0 { counts.append("\(goals.waiting) waiting") }
            if goals.uncertain > 0 { counts.append("\(goals.uncertain) to verify") }
            lines.append("Objectives · " + counts.joined(separator: " · "))
            if let step = goals.step {
                if let evidence = step.evidence, nonempty(evidence), let date = MissionCheckIn.date(step.changedAt) {
                    lines.append("Evidence for \(step.key) · \(date.formatted(date: .abbreviated, time: .shortened))\n\(evidence)")
                }
                lines.append("Next for \(step.key) · \(step.next)")
                if step.unchanged >= 2 {
                    lines.append("Evidence unchanged for \(step.unchanged) reviews.")
                }
            }
        }
        return lines
    }
}
