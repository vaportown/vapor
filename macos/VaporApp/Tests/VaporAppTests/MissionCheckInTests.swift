// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit
import SwiftUI
import XCTest
@testable import VaporAppCore

final class MissionCheckInTests: XCTestCase {
    private let result = #"{"seq":6,"at":104,"by":"w3","kind":"result","text":"Ready · 日本語 🍐"}"#
    private let problem = #"{"seq":4,"at":105,"by":"w4","kind":"problem","text":"See log entry 4."}"#
    private let review = #"{"at":101,"brief_revision":2,"read_through":2,"seq":3,"headline":"Checked."}"#
    private let counts = #"""
    {"done":1,"remaining":3,"waiting":1,"uncertain":1,
     "step":{"key":"publish","evidence":"Recorded.","next":"Verify the destination.","unchanged":2,"changed_at":100}}
    """#

    private func mission(
        _ summary: String? = nil, state: String = "resting", extra: String = ""
    ) throws -> MissionSummary {
        let note = summary.map { #","summary":\#($0)"# } ?? ""
        let json = #"""
        {"id":"m-1","title":"Keep the release working after an interrupted transfer",
         "state":"\#(state)","status":"Checked.",
         "checks":{"required":[{"id":"build","digest":"0123456789abcdef"}]}
         \#(note)\#(extra)}
        """#
        return try JSONDecoder().decode(MissionSummary.self, from: Data(json.utf8))
    }

    private var paired: String {
        #"{"latest":\#(result),"earlier":\#(problem),"review":\#(review),"objectives":\#(counts),"activity":"manager_review"}"#
    }

    // [missions.list] A second worker's clock can be ahead of the first.
    func testEvidenceUsesLogOrderAndPreservesTheNextCheck() throws {
        let row = try mission(paired, extra: #","next_check":150"#)
        XCTAssertEqual(row.stateLabel, "Manager follow-up")
        XCTAssertEqual(row.checkIn?.reports.map(\.seq), [6, 4])
        XCTAssertFalse(row.statusFirst)
        let text = row.checkInLines.joined(separator: "\n")
        for phrase in ["Next check", "Unread result #6 · w3", "Ready · 日本語 🍐",
                       "Unread problem #4 · w4", "See log entry 4.", "Manager review #3",
                       "read through #2", "1 done · 3 left · 1 waiting · 1 to verify",
                       "Recorded.", "Next for publish · Verify the destination.", "unchanged for 2 reviews"] {
            XCTAssertTrue(text.contains(phrase), phrase)
        }
        XCTAssertFalse(text.contains(row.status))
        let newer = result.replacingOccurrences(of: "6,", with: "7,")
        let reversed = problem.replacingOccurrences(of: "4,", with: "8,")
        let other = try mission(#"{"latest":\#(reversed),"earlier":\#(newer),"status_first":true}"#)
        XCTAssertTrue(other.statusFirst)
        XCTAssertEqual(other.checkIn?.reports.map(\.kind), [.problem, .result])
    }

    // [missions.list] Descriptive metadata has no say in whether a mission can act.
    func testActivityCannotReplaceTheRealStateOrOfferToResume() throws {
        let scheduled = #"{"activity":"scheduled"}"#
        for (hint, label) in [("scheduled","Scheduled"), ("landing","Landing"), ("later","Resting"),
                              ("blocked","Manager follow-up"), ("manager_review","Manager follow-up")] {
            let json = #"{"activity":"\#(hint)"}"#
            XCTAssertEqual(try mission(json).stateLabel, label)
            for (state, actual) in [("working","Working"), ("needs_you","Needs you"), ("paused","Paused"),
                                   ("done","Brief complete"), ("archived","Archived"), ("future","Unknown")] {
                let row = try mission(json, state: state)
                XCTAssertEqual(row.stateLabel, actual)
                XCTAssertNil(row.reportPause)
            }
        }
        let done = try mission(paired, state: "done", extra: #","next_check":200"#)
        XCTAssertEqual(done.stateLabel, "Done, still checking")
        XCTAssertTrue(done.checkInLines.contains { $0.contains("Ready") })
        let paused = try mission(scheduled, state: "paused", extra: #","report_pause":{"resume":{"revision":7}}"#)
        XCTAssertEqual(paused.stateLabel, "Paused at report")
        XCTAssertEqual(paused.reportPause, .resume(revision: 7, until: nil))
        XCTAssertTrue(try mission(paired, state: "archived").checkInLines.isEmpty)
    }

    // [missions.list] A reading gap hides unverifiable reports, never required checks.
    func testMalformedOptionalEvidenceDoesNotHideTheCard() throws {
        let original = try mission()
        for field in ["null", "3", "[]", #""next version""#] {
            XCTAssertEqual(try mission(field), original)
        }
        for gap in ["true", "null", "5"] {
            let summary = #"{"incomplete":\#(gap),"latest":\#(result),"earlier":\#(problem),"review":\#(review)}"#
            let row = try mission(summary)
            XCTAssertEqual(row.checkIn?.reports, [])
            XCTAssertTrue(row.statusFirst)
            XCTAssertTrue(row.checkInLines.contains { $0.contains("incomplete") })
            XCTAssertEqual(row.checkIn?.review?.seq, 3)
            XCTAssertEqual(row.checks, original.checks)
        }
        for earlier in [result, "0", problem.replacingOccurrences(of: "4,", with: "9,")] {
            let row = try mission(#"{"latest":\#(result),"earlier":\#(earlier)}"#)
            XCTAssertEqual(row.checkIn?.reports.map(\.seq), [6])
        }
        let invalid = result.replacingOccurrences(of: "result", with: "unknown")
        let row = try mission(#"{"activity":"landing","latest":\#(invalid),"earlier":\#(problem),"review":[]}"#)
        XCTAssertEqual(row.stateLabel, "Landing")
        XCTAssertTrue(row.checkInLines.isEmpty)
        for bad in [counts.replacingOccurrences(of: "3,", with: "18446744073709551615,"),
                    counts.replacingOccurrences(of: "3,", with: "1,"),
                    counts.replacingOccurrences(of: "publish", with: "  ")] {
            let row = try mission(#"{"objectives":\#(bad),"latest":\#(result)}"#)
            XCTAssertNil(row.checkIn?.objectives)
            XCTAssertEqual(row.checkIn?.reports.count, 1)
        }
    }

    // [missions.stop] A stored next step does not start a new review after a stop.
    func testStoppedMissionsKeepEvidenceWithoutPromisingAnotherReview() throws {
        let summary = #"{"objectives":\#(counts),"activity":"manager_review"}"#
        let report = try mission(summary, state: "paused", extra: #","report_pause":{"resume":{"revision":3}}"#)
        let failed = try mission(summary, state: "paused", extra: #","failed":true"#)
        XCTAssertEqual(report.stateLabel, "Paused at report")
        XCTAssertEqual(failed.stateLabel, "Paused after failures")
        XCTAssertTrue(failed.statusFirst)
        XCTAssertNil(failed.reportPause)
        for row in [report, failed] {
            XCTAssertNil(row.nextCheck)
            XCTAssertEqual(row.checkInLines.last, "Evidence unchanged for 2 reviews.")
            XCTAssertFalse(row.checkInLines.contains { $0.contains("Next check") })
        }
    }

    @MainActor
    func testTheSameStatusCanHaveNewEvidenceAndTheCardWrapsIt() async throws {
        _ = NSApplication.shared
        let model = MissionChecksModel { _ in .failure(.connectFailed) }
        let original = try mission()
        let update = try mission(paired)
        for row in [original, update, original] {
            model.apply(missions: [row], connection: .connected(rex: .connected))
            XCTAssertEqual(model.checkedMissions, [row])
            XCTAssertEqual(model.problemCount, 0)
        }
        XCTAssertEqual(original.status, update.status)
        XCTAssertNotEqual(original, update)
        func height(_ row: MissionSummary, width: CGFloat) throws -> CGFloat {
            let card = MissionRequirementCard(mission: row, checks: try XCTUnwrap(row.checks)) {
                XCTFail("Rendering opened Rex")
            }
            let view = NSHostingView(rootView: card.frame(width: width).fixedSize(horizontal: false, vertical: true))
            let size = view.fittingSize
            XCTAssertEqual(size.width, width, accuracy: 1)
            XCTAssertGreaterThan(size.height, 0)
            return size.height
        }
        for width: CGFloat in [320, 520, 800] {
            XCTAssertGreaterThan(try height(update, width: width), try height(original, width: width))
        }
    }
}
