// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit
import SwiftUI
import XCTest
@testable import VaporAppCore

final class MissionReportPauseTests: XCTestCase {
    private let resume = #"{"resume":{"revision":7}}"#
    private let limited = #""limited""#
    private let assigned = #"[{"text":"Current findings · 1 open"},{"text":"Owner m-fix · working","mission":"m-fix"}]"#

    private func mission(
        _ pause: String? = nil, state: String = "paused", failed: Bool = false, until: UInt64? = nil,
        findings: String? = nil
    ) throws -> MissionSummary {
        let report = pause.map { #","report_pause":\#($0)"# } ?? ""
        let stop = until.map { #","auto_stop":{"until":\#($0)}"# } ?? ""
        let current = findings.map { #","findings":\#($0)"# } ?? ""
        let json = #"""
        {
            "id":"m-1", "title":"Check updates", "state":"\#(state)", "failed":\#(failed),
            "checks":{"required":[{"id":"dns","digest":"0123456789abcdef"}]},
            "status":"Review changes."\#(report)\#(stop)\#(current)
        }
        """#
        return try JSONDecoder().decode(MissionSummary.self, from: Data(json.utf8))
    }

    // [missions.list]
    func testScheduledPauseChangesTheCardEvenWhenTheStatusIsUnchanged() throws {
        let scheduled = try mission(resume)
        XCTAssertNotEqual(scheduled, try mission())
        XCTAssertNotEqual(scheduled, try mission(limited))
        XCTAssertNotEqual(scheduled, try mission(#"{"resume":{"revision":8}}"#))
    }

    // [missions.stop] The saved report can stay the same as a repair changes hands.
    func testTheCardKeepsCurrentFindingsBesideTheDatedReport() throws {
        let report = try mission(state: "done")
        let owner = try mission(state: "done", findings: assigned)
        let verified = try mission(state: "done", findings: #"[{"text":"Current findings · 1 verified"}]"#)
        XCTAssertNotEqual(report, owner)
        XCTAssertNotEqual(owner, verified)
        XCTAssertEqual(owner.findings, "Current findings · 1 open\nOwner m-fix · working")
        XCTAssertEqual(verified.findings, "Current findings · 1 verified")
        XCTAssertEqual(report.status, verified.status)
        XCTAssertEqual(report, try mission(state: "done", findings: #"[{"unexpected":1}]"#))
    }

    func testUnknownOrMalformedPauseKeepsTheOrdinaryCard() throws {
        let ordinary = try mission()
        XCTAssertNil(ordinary.reportPause)
        for input in [
            "null", "true", #""future""#, #"{"resume":{}}"#, #"{"resume":{"revision":-1}}"#,
            #"{"resume":{"revision":"7"}}"#, #"{"resume":{"revision":7},"future":{}}"#,
            #"{"resume":{"revision":7,"command":"ignore"}}"#,
        ] {
            XCTAssertEqual(try mission(input), ordinary, input)
        }
        XCTAssertNil(try mission(resume, state: "working").reportPause)
        XCTAssertNil(try mission(limited, state: "unknown").reportPause)
        XCTAssertNil(try mission(resume, failed: true).reportPause)
    }

    // [missions.chat]
    func testSeparateStopLimitReplacesResumeGuidanceAtTheDeadline() throws {
        let pause = try XCTUnwrap(mission(resume, until: 100).reportPause)
        XCTAssertEqual(pause, .resume(revision: 7, until: 100))
        let before = pause.guidance(at: Date(timeIntervalSince1970: 99))
        XCTAssertTrue(before.contains("paused automatically"))
        XCTAssertTrue(before.contains("Resume past report"))
        let atDeadline = pause.guidance(at: Date(timeIntervalSince1970: 100))
        let blocked = try XCTUnwrap(mission(limited).reportPause)
        XCTAssertEqual(blocked, .limited)
        XCTAssertEqual(atDeadline, blocked.guidance(at: Date(timeIntervalSince1970: 99)))
        XCTAssertTrue(atDeadline.contains("stop limit"))
        XCTAssertFalse(atDeadline.contains("Resume past report"))
    }

    @MainActor
    func testCardDropsGuidanceAfterResumeOrManualPause() async throws {
        let model = MissionChecksModel { _ in .failure(.connectFailed) }
        let connection = DaemonConnectionState.connected(rex: .connected)
        for update in try [mission(resume), mission(limited), mission(state: "working"), mission()] {
            model.apply(missions: [update], connection: connection)
            XCTAssertEqual(model.checkedMissions, [update])
        }
        XCTAssertNil(model.checkedMissions.first?.reportPause)
    }

    @MainActor
    func testCardWrapsGuidanceAtNarrowAndWideSizes() async throws {
        _ = NSApplication.shared

        func render(_ item: MissionSummary, width: CGFloat) throws -> CGFloat {
            let card = MissionRequirementCard(mission: item, checks: try XCTUnwrap(item.checks)) {
                XCTFail("Rendering opened Rex")
            }
            let hosting = NSHostingView(rootView: card.frame(width: width).fixedSize(horizontal: false, vertical: true))
            let rect = NSRect(origin: .zero, size: hosting.fittingSize)
            let window = NSWindow(contentRect: rect, styleMask: .borderless, backing: .buffered, defer: false)
            window.contentView = hosting
            hosting.layoutSubtreeIfNeeded()
            XCTAssertEqual(hosting.bounds.width, width, accuracy: 1)
            let bitmap = try XCTUnwrap(hosting.bitmapImageRepForCachingDisplay(in: hosting.bounds))
            hosting.cacheDisplay(in: hosting.bounds, to: bitmap)
            XCTAssertGreaterThan(bitmap.pixelsHigh, 0)
            return hosting.bounds.height
        }

        for width: CGFloat in [320, 800] {
            let ordinary = try render(mission(), width: width)
            XCTAssertGreaterThan(try render(mission(resume), width: width), ordinary)
            XCTAssertGreaterThan(try render(mission(limited), width: width), ordinary)
            let report = try render(mission(state: "done"), width: width)
            let owner = try render(mission(state: "done", findings: assigned), width: width)
            XCTAssertGreaterThan(owner, report)
        }
    }
}
