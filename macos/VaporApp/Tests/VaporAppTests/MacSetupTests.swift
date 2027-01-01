// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit
import XCTest
@testable import VaporAppCore

@MainActor
final class MacSetupTests: XCTestCase {
    // [update.signed] A downloaded update must have a way to finish without a manual quit.
    func testMenuBarReceivesSparklesInstallHandler() async {
        let delegate = VaporAppDelegate(openRexOnLaunch: false)
        for callback in [
            "updater:willInstallUpdateOnQuit:immediateInstallationBlock:",
            "updater:didFindValidUpdate:",
            "updater:didDownloadUpdate:",
            "updater:willInstallUpdate:",
            "updater:didAbortWithError:",
        ] {
            XCTAssertTrue(delegate.responds(to: NSSelectorFromString(callback)), callback)
        }
    }

    // [update.signed] Never interrupt the terminal, setup, or a change of preference.
    func testIdleInstallWaitsAgainAfterActivityAndRunsOnce() async throws {
        let suite = UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let update = IdleUpdate(defaults: defaults)
        var installs = 0
        update.schedule(version: "1.2.3", build: "17") { installs += 1 }
        XCTAssertEqual(update.version, "1.2.3")
        update.check(at: 0, idle: true)
        update.check(at: 59, idle: false)
        update.check(at: 60, idle: true)
        update.check(at: 119, idle: true)
        XCTAssertEqual(installs, 0)
        update.check(at: 120, idle: true)
        update.cancel() // Timer cleanup after the installer ran must preserve the background hint.
        update.check(at: 240, idle: true)
        XCTAssertEqual(installs, 1)
        XCTAssertNil(update.version)
        XCTAssertTrue(update.consumeRelaunch(build: "17"))
        XCTAssertFalse(update.consumeRelaunch(build: "17"))
        update.schedule(version: "1.2.4", build: "18") { installs += 1 }
        update.cancel()
        update.check(at: 300, idle: true)
        update.check(at: 400, idle: true)
        XCTAssertEqual(installs, 1)
        XCTAssertFalse(update.consumeRelaunch(build: "18"))
        update.schedule(version: "1.2.5", build: "19") { installs += 1 }
        update.check(at: 500, idle: true)
        update.check(at: 560, idle: true)
        XCTAssertEqual(installs, 2)
        XCTAssertFalse(update.consumeRelaunch(build: "20"))
        XCTAssertFalse(update.consumeRelaunch(build: "19"))
        update.schedule(version: "1.2.6", build: "21") { installs += 1 }
        update.check(at: 600, idle: true)
        update.check(at: 660, idle: true)
        XCTAssertEqual(installs, 3)
        update.abortRelaunch()
        XCTAssertFalse(update.consumeRelaunch(build: "21"))
    }

    // [settings.first-run]
    func testOnlyAnExplicitInstallCanDownloadAndCancellationCanRetry() async {
        let app = URL(fileURLWithPath: "/Applications/Rex.app")
        var events = [DesktopFeature]()
        var counts = [0, 0, 0]
        let setup = MacSetup(locate: { nil }, install: { report in
            counts[0] += 1
            report(.installing)
            return app
        }, open: { url in
            XCTAssertEqual(url, app)
            counts[1] += 1
        }, record: { events.append($0) }, proceed: { counts[2] += 1 })
        XCTAssertEqual(counts, [0, 0, 0])
        setup.start()
        XCTAssertTrue(setup.inProgress)
        XCTAssertTrue(setup.shouldShow(hasScreen: true))
        let first = setup.work
        setup.stop()
        XCTAssertFalse(setup.inProgress)
        XCTAssertTrue(setup.shouldShow(hasScreen: false))
        await first?.value
        XCTAssertEqual(setup.phase, .idle)
        XCTAssertEqual(events, [])
        XCTAssertEqual(counts[1...], [0, 0])
        counts = [0, 0, 0]
        setup.start()
        setup.start()
        await setup.work?.value
        XCTAssertEqual(counts, [1, 1, 1])
        XCTAssertFalse(setup.inProgress)
        XCTAssertFalse(setup.shouldShow(hasScreen: false))
        XCTAssertEqual(events, [.rexInstallStarted, .rexInstalled, .rexReady])
    }

    func testARejectedImageStopsBeforeLaunchAndRetryRechecksApplications() async {
        var events = [DesktopFeature]()
        var present: URL?
        var screens = 0
        var failures = 0
        let setup = MacSetup(locate: { present }, install: { _ in throw RexInstallError.badSignature },
                             open: { url in XCTAssertEqual(url, present) }, record: { events.append($0) },
                             proceed: { screens += 1 })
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
        XCTAssertEqual(events, [.rexInstallStarted, .rexFailed, .rexReady])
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
