// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import AppKit
import XCTest
@testable import VaporAppCore

@MainActor
final class MacSetupTests: XCTestCase {
    // [settings.first-run]
    func testOnlyAnExplicitInstallCanDownloadAndCancellationCanRetry() async {
        let app = URL(fileURLWithPath: "/Applications/Rex.app")
        var counts = [0, 0, 0]
        let setup = MacSetup(locate: { nil }, install: { report in
            counts[0] += 1
            report(.checking)
            return app
        }, open: { url in
            XCTAssertEqual(url, app)
            counts[1] += 1
        }, proceed: { counts[2] += 1 })
        XCTAssertEqual(counts, [0, 0, 0])
        setup.start()
        let first = setup.work
        setup.stop()
        await first?.value
        XCTAssertEqual(setup.phase, .idle)
        XCTAssertEqual(counts[1...], [0, 0])
        counts = [0, 0, 0]
        setup.start()
        setup.start()
        await setup.work?.value
        XCTAssertEqual(counts, [1, 1, 1])
    }

    func testARejectedImageStopsBeforeLaunchAndRetryRechecksApplications() async {
        var present: URL?
        var screens = 0
        var failures = 0
        let setup = MacSetup(locate: { present }, install: { _ in throw RexInstallError.badSignature },
                             open: { url in XCTAssertEqual(url, present) }, proceed: { screens += 1 })
        setup.onFailure = { failures += 1 }
        setup.start()
        await setup.work?.value
        XCTAssertEqual(failures, 1)
        XCTAssertEqual(screens, 0)
        XCTAssertEqual(setup.phase, .failed(RexInstallError.badSignature.localizedDescription))
        present = URL(fileURLWithPath: "/Applications/Rex.app")
        setup.show()
        await setup.work?.value
        XCTAssertEqual(screens, 1)
        XCTAssertEqual(failures, 1)
    }

    // spec[test update.apps.own-channel]
    func testUpdateLocationAndLaunchFromAnImage() async {
        func url(_ path: String) -> URL { URL(fileURLWithPath: path) }
        XCTAssertFalse(VaporAppDelegate.allowsUpdates(url("/opt/homebrew/Caskroom/vapor/1/Vapor.app")))
        XCTAssertTrue(VaporAppDelegate.allowsUpdates(url("/Applications/Vapor.app")))
        XCTAssertTrue(VaporAppDelegate.temporaryLocation(url("/tmp/AppTranslocation/123/d/Vapor.app")))
    }

    // The live admission check runs only on a disposable qualification host.
    func testPublisherDownloadInstallsIntoTemporaryApplications() async throws {
        try XCTSkipUnless(ProcessInfo.processInfo.environment["VAPOR_VERIFY_REX_DOWNLOAD"] == "1")
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: folder) }
        let target = folder.appendingPathComponent("Rex.app")
        let installed = try await RexInstaller.install(destination: target) { _ in }
        XCTAssertEqual(installed, target)
        try RexInstaller.checkSignature(of: installed)
        XCTAssertEqual(RexInstaller.installedURL(application: target, searchDirectories: []), target)
        let second = try await RexInstaller.install(destination: target) { _ in XCTFail("Downloaded again") }
        XCTAssertEqual(second, target)
    }
}
