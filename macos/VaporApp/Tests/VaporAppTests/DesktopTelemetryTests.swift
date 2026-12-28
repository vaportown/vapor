// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Sparkle
import XCTest
@testable import VaporAppCore

@MainActor
final class DesktopTelemetryTests: XCTestCase {
    // [screen.tap] Only a click on Try again can repeat a failed save.
    func testRetrySavesOnlyTheChoiceThePersonMade() async {
        for share in [false, true] {
            var commands = [DesktopTelemetry.Command]()
            var offers = 0
            let telemetry = DesktopTelemetry(invoke: { command in
                commands.append(command)
                if command == .notice { return "Disclosure" }
                return commands.count == 2 ? nil : ""
            }, ask: { _ in share }, retrySave: { choice in
                XCTAssertEqual(choice, share)
                offers += 1
                return offers == 1
            })
            await telemetry.start(interactive: true)
            let choice: DesktopTelemetry.Command = share ? .acknowledge : .disable
            XCTAssertEqual(commands, [.notice, choice, choice])
            XCTAssertEqual(offers, 1)
            XCTAssertEqual(telemetry.canRecord, share)
        }
    }

    func testPendingNoticeRequiresAnExplicitChoiceBeforeEvents() async {
        for choice in [true, false] {
            for saved in [true, false] {
                var commands = [DesktopTelemetry.Command]()
                var displayed = [String]()
                var errors = 0
                let telemetry = DesktopTelemetry(invoke: { command in
                    commands.append(command)
                    if command == .notice { return "Disclosure" }
                    return saved ? "" : nil
                }, ask: { disclosure in
                    displayed.append(disclosure)
                    return choice
                }, retrySave: { _ in errors += 1; return false })
                telemetry.record(.rexReady)
                await telemetry.start(interactive: true)
                XCTAssertEqual(commands, [.notice, choice ? .acknowledge : .disable])
                XCTAssertEqual(displayed, ["Disclosure"])
                XCTAssertEqual(errors, saved ? 0 : 1)
                XCTAssertEqual(telemetry.canRecord, choice && saved)
            }
        }
    }

    func testCancellingARetryKeepsThisAppFromSendingReports() async {
        var commands = [DesktopTelemetry.Command]()
        var offers = 0
        let telemetry = DesktopTelemetry(invoke: { command in
            commands.append(command)
            return command == .notice ? "" : nil
        }, retrySave: { share in
            XCTAssertFalse(share)
            offers += 1
            return offers == 1
        })
        await telemetry.start(interactive: true)
        await telemetry.disable()
        telemetry.record(.launch)
        XCTAssertEqual(commands, [.notice, .disable, .disable])
        XCTAssertEqual(offers, 2)
        XCTAssertFalse(telemetry.canRecord)
    }

    func testOnlyInteractiveLaunchCanShowTheSharingNotice() {
        for launch in [VaporLaunch.rex, .window, .menuBar] {
            XCTAssertFalse(launch.isInteractive(login: true, afterUpdate: false))
            XCTAssertFalse(launch.isInteractive(login: false, afterUpdate: true))
            XCTAssertFalse(launch.isInteractive(login: true, afterUpdate: true))
            XCTAssertEqual(launch.isInteractive(login: false, afterUpdate: false), launch != .menuBar)
        }
    }

    func testBackgroundLaunchNeverAcknowledgesAndFailedProbeStaysSilent() async {
        for interactive in [false, true] {
            for response: String? in [nil, ""] {
                var commands = [DesktopTelemetry.Command]()
                let telemetry = DesktopTelemetry(invoke: {
                    commands.append($0)
                    return response
                }, ask: { _ in XCTFail("Unexpected notice"); return true },
                retrySave: { _ in XCTFail("No preference changed"); return false })
                await telemetry.start(interactive: interactive)
                XCTAssertEqual(commands, interactive ? [.notice] : [])
                XCTAssertEqual(telemetry.canRecord, !interactive || response != nil)
            }
        }
    }

    func testIncompatibleTruncatedAndOversizedNoticesNeverCount() async {
        let notice = "Sample disclosure\nhttps://vapor.town/privacy"
        XCTAssertEqual(DesktopTelemetry.parseNotice(Data()), "")
        XCTAssertEqual(DesktopTelemetry.parseNotice(Data("VAPOR_MAC_NOTICE_1\n\(notice)\n".utf8)), notice)
        for invalid in [" ", "usage: vapor telemetry", notice, "VAPOR_MAC_NOTICE_1\n",
                        "VAPOR_MAC_NOTICE_1\ntruncated", "VAPOR_MAC_NOTICE_1\n" + String(repeating: "a", count: 4097) + notice] {
            XCTAssertNil(DesktopTelemetry.parseNotice(Data(invalid.utf8)))
        }
        XCTAssertNil(DesktopTelemetry.parseNotice(Data([0xff])))
    }

    func testOnlyFirstLiveSnapshotCountsAndDisableStopsSubsequentReports() async {
        var commands = [DesktopTelemetry.Command]()
        let ready = expectation(description: "First snapshot")
        let telemetry = DesktopTelemetry(invoke: { command in
            commands.append(command)
            if command == .record(.serviceReady) { ready.fulfill() }
            return ""
        })
        await telemetry.start(interactive: true)
        telemetry.record(.serviceReady)
        telemetry.record(.serviceReady)
        await fulfillment(of: [ready], timeout: 1)
        await telemetry.disable()
        telemetry.record(.rexReady)
        XCTAssertFalse(telemetry.canRecord)
        XCTAssertEqual(commands, [.notice, .record(.serviceReady), .disable])
    }

    func testOnlyFixedLocalHelperArgumentsAndConsentEnvironment() async {
        for feature in DesktopFeature.allCases {
            let args = DesktopTelemetry.Command.record(feature).arguments
            XCTAssertEqual(Array(args.prefix(2)), ["telemetry", "record-mac"])
            XCTAssertEqual(args.count, 3)
            XCTAssertNotNil(feature.rawValue.range(of: "^mac_[a-z_]+$", options: .regularExpression))
        }
        let allowed = ["HOME": "/synthetic", "CI": "", "DO_NOT_TRACK": "1",
                       "VAPOR_TELEMETRY_DISABLED": "true", "VAPOR_TELEMETRY_DEBUG": "1"]
        let environment = allowed.merging(["VAPOR_BIN": "/other", "VAPOR_SESSION_ID": "synthetic",
                                           "PATH": "/other", "VAPOR_TELEMETRY_URL": "https://example.invalid"]) { $1 }
        XCTAssertEqual(DesktopTelemetry.environment(environment), allowed)
    }

    func testSparkleNoChangeCancellationAndDeferralAreNotFailures() async {
        for code in [1001, 4007, 4008] {
            XCTAssertFalse(DesktopTelemetry.isUpdateFailure(NSError(domain: SUSparkleErrorDomain, code: code)))
        }
        for code in [1002, 2001, 3001, 4005] {
            XCTAssertTrue(DesktopTelemetry.isUpdateFailure(NSError(domain: SUSparkleErrorDomain, code: code)))
        }
        XCTAssertFalse(DesktopTelemetry.isUpdateFailure(NSError(domain: NSURLErrorDomain, code: NSURLErrorCancelled)))
    }

    func testSparkleBuildsAreOnlyNumbersAndRelaunchNeedsTheFirstSnapshot() async {
        for bad in ["", "+3", "-7", "03", "0", "1.2.3", "private", "77\n", "999999999999999999999"] {
            XCTAssertEqual(DesktopTelemetry.Command.installing(build: bad), .record(.updateInstalling))
        }
        XCTAssertEqual(DesktopTelemetry.Command.installing(build: "79").arguments,
                       ["telemetry", "record-mac", "mac_update_installing", "79"])
        XCTAssertEqual(DesktopTelemetry.Command.abortUpdate.arguments, ["telemetry", "abort-mac-update"])
        for build in ["79", "idle-relaunch"] {
            var commands = [DesktopTelemetry.Command]()
            let ready = expectation(description: "First connected snapshot")
            let telemetry = DesktopTelemetry(invoke: { command in
                commands.append(command)
                ready.fulfill()
                return ""
            })
            telemetry.connected(build: build)
            await telemetry.start(interactive: false)
            XCTAssertTrue(commands.isEmpty)
            telemetry.connected(build: build)
            telemetry.connected(build: build)
            await fulfillment(of: [ready], timeout: 1)
            XCTAssertEqual(commands.map(\.arguments), [
                ["telemetry", "record-mac", "mac_service_ready"] + (build == "79" ? [build] : []),
            ])
        }
    }
}
