// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Foundation
import XCTest
@testable import VaporAppCore
#if canImport(CryptoKit)
import CryptoKit
#endif

final class RexDistributionTests: XCTestCase {
    private let sequoia = OperatingSystemVersion(majorVersion: 15, minorVersion: 0, patchVersion: 0)

    func testPicksTheNewestReleaseThisMacCanRunFromSuperlogical() {
        func item(_ build: Int, host: String = "blob.superlogical.com", os: String = "15.0") -> String {
            """
            <item><sparkle:version>\(build)</sparkle:version><sparkle:shortVersionString>1.\(build)</sparkle:shortVersionString>
            <sparkle:minimumSystemVersion>\(os)</sparkle:minimumSystemVersion><sparkle:hardwareRequirements>arm64</sparkle:hardwareRequirements>
            <enclosure url="https://\(host)/Rex-\(build).dmg" length="10" sparkle:edSignature="c2ln"/></item>
            """
        }
        let feed = #"<rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle"><channel>"#
            + item(1) + item(3, host: "evil.example") + item(2) + item(4, os: "16.1") + "</channel></rss>"
        let releases = RexAppcast.releases(in: Data(feed.utf8))
        XCTAssertEqual(releases.map(\.build), [4, 3, 2, 1])
        XCTAssertEqual(RexAppcast.newestInstallable(releases, os: sequoia, isArm64: true)?.build, 2)
        XCTAssertEqual(RexAppcast.newestInstallable(
            releases, os: OperatingSystemVersion(majorVersion: 16, minorVersion: 2, patchVersion: 0), isArm64: true)?.build, 4)
        XCTAssertNil(RexAppcast.newestInstallable(releases, os: sequoia, isArm64: false))
        XCTAssertNil(RexAppcast.newestInstallable(
            releases, os: OperatingSystemVersion(majorVersion: 14, minorVersion: 7, patchVersion: 0), isArm64: true))
        XCTAssertEqual(RexAppcast.releases(in: Data("not xml".utf8)), [])
    }

    func testTakesTheFullImageNotADeltaPatch() {
        let feed = """
            <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle"><channel><item>
            <sparkle:version>9</sparkle:version><sparkle:shortVersionString>1.9</sparkle:shortVersionString>
            <enclosure url="https://blob.superlogical.com/Rex-9.dmg" length="100" sparkle:edSignature="ZnVsbA=="/>
            <sparkle:deltas>
            <enclosure url="https://blob.superlogical.com/Rex9-8.delta" sparkle:deltaFrom="8" length="7" sparkle:edSignature="ZGVsdGE="/>
            </sparkle:deltas>
            </item></channel></rss>
            """
        let release = RexAppcast.releases(in: Data(feed.utf8)).first
        XCTAssertEqual(release?.url.lastPathComponent, "Rex-9.dmg")
        XCTAssertEqual(release?.length, 100)
    }

    #if canImport(CryptoKit)
    func testAcceptsOnlyTheSignedBytes() throws {
        let key = Curve25519.Signing.PrivateKey()
        let publicKey = key.publicKey.rawRepresentation.base64EncodedString()
        let archive = Data("rex disk image".utf8)
        let release = RexRelease(shortVersion: "1.0.0", build: 1, url: URL(string: "https://dl.superlogical.com/Rex.dmg")!,
                                 length: archive.count,
                                 edSignature: try key.signature(for: archive).base64EncodedString())
        XCTAssertNoThrow(try RexAppcast.verify(archive, release: release, publicKey: publicKey))

        var tampered = archive
        tampered[0] ^= 1
        XCTAssertThrowsError(try RexAppcast.verify(tampered, release: release, publicKey: publicKey)) {
            XCTAssertEqual($0 as? RexInstallError, .badSignature)
        }
        XCTAssertThrowsError(try RexAppcast.verify(archive + Data([0]), release: release, publicKey: publicKey)) {
            XCTAssertEqual($0 as? RexInstallError, .lengthMismatch)
        }
        // Signed by someone else: Rex's pinned key rejects it.
        XCTAssertThrowsError(try RexAppcast.verify(archive, release: release)) {
            XCTAssertEqual($0 as? RexInstallError, .badSignature)
        }
    }
    #endif

    // [settings.first-run] Finder doesn't source a shell profile.
    func testFinderAndSetupUseTheSameRexCommand() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let command = root.appendingPathComponent(".local/bin/rex")
        try FileManager.default.createDirectory(at: command.deletingLastPathComponent(), withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        try Data().write(to: command)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: command.path)
        let finder = ["HOME": root.path, "PATH": "/usr/bin:/bin:/custom"]
        let env = PTYSession.buildChildEnvironment(inherited: finder, bundled: true)
        let path = try XCTUnwrap(env["PATH"]).components(separatedBy: ":")
        XCTAssertEqual(path.first, command.deletingLastPathComponent().path)
        XCTAssertTrue(path.contains("/opt/homebrew/bin"))
        XCTAssertEqual(path.last, "/custom")
        XCTAssertEqual(RexInstaller.installedURL(application: root.appendingPathComponent("Rex.app"),
                                                 searchDirectories: path), command)
        XCTAssertEqual(PTYSession.buildChildEnvironment(inherited: finder, bundled: false)["PATH"], finder["PATH"])
    }

    func testRexDiscoveryAndInstallRequireAnExecutableServer() async throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let app = root.appendingPathComponent("Rex.app")
        let command = root.appendingPathComponent("rex")
        try files.createDirectory(at: app, withIntermediateDirectories: true)
        defer { try? files.removeItem(at: root) }
        try files.createDirectory(at: command, withIntermediateDirectories: false)
        func locate() -> URL? {
            RexInstaller.installedURL(application: app, searchDirectories: [root.path])
        }

        XCTAssertEqual(RexInstaller.managedCommandDirectories(home: root.path),
                       [root.path + "/.local/bin", "/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin"])
        XCTAssertNil(locate(), "A partial app and a searchable directory cannot run a session.")
        do {
            _ = try await RexInstaller.install(destination: app) { _ in XCTFail("An occupied destination must be checked before downloading.") }
            XCTFail("An incomplete copy was reported as installed.")
        } catch RexInstallError.failed(let message) {
            XCTAssertTrue(message.contains("runnable Rex server"))
        }
        XCTAssertEqual(try files.contentsOfDirectory(atPath: app.path), [])

        let server = app.appendingPathComponent("Contents/Helpers/Rex Server.rex/Contents/MacOS/rex")
        try files.createDirectory(at: server.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data().write(to: server)
        try files.setAttributes([.posixPermissions: 0o600], ofItemAtPath: server.path)
        XCTAssertNil(locate())

        let binary = root.appendingPathComponent("local-server")
        try Data().write(to: binary)
        try files.setAttributes([.posixPermissions: 0o700], ofItemAtPath: binary.path)
        try files.removeItem(at: command)
        try files.createSymbolicLink(at: command, withDestinationURL: binary)
        XCTAssertEqual(locate()?.path, command.path)
        try files.setAttributes([.posixPermissions: 0o700], ofItemAtPath: server.path)
        XCTAssertEqual(locate()?.path, command.path, "The host uses its own PATH before the app helper.")
        try files.removeItem(at: command)
        try files.createSymbolicLink(at: command, withDestinationURL: server)
        XCTAssertEqual(locate()?.path, app.path)
        let installed = try await RexInstaller.install(destination: app) { _ in XCTFail("An existing server needs no download.") }
        XCTAssertEqual(installed.path, app.path)
    }

    // [settings.first-run]
    func testRejectsUntrustedAddressesAndMalformedReleaseRequirements() {
        for address in ["http://dl.superlogical.com/a", "https://dl.superlogical.com:444/a",
                        "https://blob.superlogical.com.example/a", "https://name@dl.superlogical.com/a"] {
            XCTAssertFalse(RexDistribution.isAllowed(URL(string: address)!))
        }
        let malformed = RexRelease(shortVersion: "1", build: 1, url: RexDistribution.appcastURL, length: 1,
                                   edSignature: "", minimumSystemVersion: "15.bad")
        XCTAssertFalse(malformed.runs(on: sequoia, isArm64: true))
    }
}
