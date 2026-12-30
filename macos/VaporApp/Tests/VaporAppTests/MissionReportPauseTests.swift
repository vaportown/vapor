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

    func testMissionStatusKeepsFormattingWithoutLinkOrImageActions() {
        let status = reportText("**Built** *on* `main`.\n[Details](https://example.org/report)")
        XCTAssertEqual(String(status.characters), "Built on main.\nDetails")
        XCTAssertTrue(status.runs.contains { $0.inlinePresentationIntent?.contains(.stronglyEmphasized) == true })
        XCTAssertTrue(status.runs.contains { $0.inlinePresentationIntent?.contains(.emphasized) == true })
        XCTAssertTrue(status.runs.contains { $0.inlinePresentationIntent?.contains(.code) == true })
        XCTAssertTrue(status.runs.allSatisfy { $0.link == nil })

        let media = reportText("[File](file:///tmp/report) ![Chart](https://example.org/chart.png)")
        XCTAssertTrue(media.runs.allSatisfy { $0.link == nil && $0.imageURL == nil })
        XCTAssertFalse(String(media.characters).contains("example.org"))
        XCTAssertEqual(String(reportText("`**literal**` and **unfinished").characters), "**literal** and **unfinished")

        let report = reportText("""
        ## Checks

        - [Review](https://github.com/demo/app/pull/42/files)
        - https://example.org/notes?version=2

        ```sh
        echo '**raw**'
        ```
        """)
        XCTAssertEqual(String(report.characters), "Checks\n• Review #42\n• example.org/notes…\necho '**raw**'")
        XCTAssertTrue(report.runs.allSatisfy { $0.link == nil && $0.imageURL == nil })
        let url = "https://github.com/demo/app/pull/42"
        let named = reportText("[**Review** `main`](\(url)) and [#420](\(url))")
        XCTAssertEqual(String(named.characters), "Review main #42 and #420 #42")
        let local = reportText("http://127.0.0.1:8080/report?view=details#checks")
        XCTAssertEqual(String(local.characters), "http://127.0.0.1:8080/report…")
        let long = reportText("https://example.org/long/path/that/goes/on/through/several/parts/test.rs")
        XCTAssertEqual(String(long.characters), "example.org/…/test.rs")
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
