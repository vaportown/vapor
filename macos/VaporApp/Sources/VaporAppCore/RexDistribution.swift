// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Foundation
#if canImport(FoundationXML)
import FoundationXML
#endif
#if canImport(CryptoKit)
import CryptoKit
#endif

/// Where Rex comes from and how Vapor checks a copy before installing it. Vapor reads
/// Superlogical's stable Sparkle feed, takes the newest build this Mac can run, and accepts
/// the disk image only when its length and EdDSA signature match the feed and the pinned key
/// that Rex itself uses for updates. The app inside must then carry Superlogical's code
/// signature, which the macOS installer checks.
public enum RexDistribution {
    public static let bundleIdentifier = "com.superlogical.rex"
    public static let teamIdentifier = "AG92C3PT77"
    /// The location vapord looks in for Rex's `rex` helper.
    public static let applicationPath = "/Applications/Rex.app"
    public static let appcastURL = URL(string: "https://dl.superlogical.com/public/rex-app/stable-arm64/appcast.xml")!
    public static let downloadPageURL = URL(string: "https://www.superlogical.com/rex/download")!
    /// Rex's own `SUPublicEDKey`, which signs every update it accepts.
    public static let publicEDKey = "jG2oqfrStpD6pfzWIBAHHbER3yTLaZWToni8eZiBzxE="
    /// Hosts the feed and its downloads may live on.
    public static let allowedHosts: Set<String> = ["dl.superlogical.com", "blob.superlogical.com"]
    /// The code requirement the installed app must meet.
    /// Developer ID only: an Apple Development or App Store certificate from the same team fails.
    public static let codeRequirement =
        #"anchor apple generic and identifier "com.superlogical.rex" and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = "AG92C3PT77""#

    public static func isAllowed(_ url: URL) -> Bool {
        url.scheme == "https" && allowedHosts.contains(url.host ?? "")
            && url.user == nil && url.password == nil && (url.port == nil || url.port == 443)
    }
}

public struct RexRelease: Equatable, Sendable {
    public var shortVersion: String
    public var build: Int
    public var url: URL
    public var length: Int
    public var edSignature: String
    public var minimumSystemVersion: String?
    public var hardwareRequirements: String?

    public init(shortVersion: String, build: Int, url: URL, length: Int, edSignature: String,
                minimumSystemVersion: String? = nil, hardwareRequirements: String? = nil) {
        self.shortVersion = shortVersion
        self.build = build
        self.url = url
        self.length = length
        self.edSignature = edSignature
        self.minimumSystemVersion = minimumSystemVersion
        self.hardwareRequirements = hardwareRequirements
    }

    /// Whether a Mac on this macOS version and architecture can run the release.
    public func runs(on os: OperatingSystemVersion, isArm64: Bool) -> Bool {
        if !isArm64 || os.majorVersion < 15 {
            return false
        }
        guard let minimum = minimumSystemVersion else { return true }
        let pieces = minimum.split(separator: ".", omittingEmptySubsequences: false)
        let parts = pieces.compactMap { Int($0) }
        guard (1...3).contains(parts.count), parts.count == pieces.count, parts.allSatisfy({ $0 >= 0 }) else { return false }
        let need = OperatingSystemVersion(majorVersion: parts.first ?? 0,
                                          minorVersion: parts.count > 1 ? parts[1] : 0,
                                          patchVersion: parts.count > 2 ? parts[2] : 0)
        return (os.majorVersion, os.minorVersion, os.patchVersion)
            >= (need.majorVersion, need.minorVersion, need.patchVersion)
    }

    /// The download size for people, such as "49 MB".
    public var sizeLabel: String {
        "\(max(1, Int((Double(length) / 1_048_576).rounded()))) MB"
    }
}

public enum RexInstallError: Error, Equatable, LocalizedError {
    case untrustedLocation
    case feedUnreadable
    case noCompatibleRelease
    case appSignatureInvalid
    case badSignature
    case failed(String)
    case applicationsNotWritable
    case lengthMismatch

    public var errorDescription: String? {
        switch self {
        case .feedUnreadable: return "Couldn’t read the list of Rex releases. Check your connection and try again."
        case .noCompatibleRelease: return "Rex needs a Mac with Apple silicon and macOS 15 or later."
        case .untrustedLocation: return "The Rex download wasn’t on Superlogical’s servers, so Vapor didn’t use it."
        case .lengthMismatch, .badSignature:
            return "The Rex download didn’t match Superlogical’s signature, so Vapor didn’t install it."
        case .appSignatureInvalid: return "The Rex app wasn’t signed by Superlogical, so Vapor didn’t install it."
        case .applicationsNotWritable: return "Vapor can’t write to /Applications. Drag Rex into Applications from the opened disk image."
        case .failed(let detail): return detail
        }
    }
}

public enum RexAppcast {
    /// Every release in a Sparkle feed that names a download, newest build first.
    public static func releases(in data: Data) -> [RexRelease] {
        guard data.count <= 4 * 1024 * 1024 else { return [] }
        let reader = Reader()
        let parser = XMLParser(data: data)
        parser.delegate = reader
        parser.shouldProcessNamespaces = false
        parser.shouldResolveExternalEntities = false
        guard parser.parse() else { return [] }
        return reader.releases.sorted { $0.build > $1.build }
    }

    /// The newest release this Mac can run from Superlogical's servers.
    public static func newestInstallable(_ releases: [RexRelease], os: OperatingSystemVersion,
                                         isArm64: Bool) -> RexRelease? {
        releases
            .filter { RexDistribution.isAllowed($0.url) && $0.runs(on: os, isArm64: isArm64) }
            .max { $0.build < $1.build }
    }

    #if canImport(CryptoKit)
    /// Checks a downloaded disk image against its feed entry: the length, then the EdDSA
    /// signature over its bytes under the given public key (Rex's own by default).
    public static func verify(_ archive: Data, release: RexRelease,
                              publicKey: String = RexDistribution.publicEDKey) throws {
        guard archive.count == release.length else { throw RexInstallError.lengthMismatch }
        guard let keyData = Data(base64Encoded: publicKey),
              let key = try? Curve25519.Signing.PublicKey(rawRepresentation: keyData),
              let signature = Data(base64Encoded: release.edSignature),
              key.isValidSignature(signature, for: archive)
        else { throw RexInstallError.badSignature }
    }
    #endif

    private final class Reader: NSObject, XMLParserDelegate {
        var releases: [RexRelease] = []
        private var inItem = false
        /// Inside `<sparkle:deltas>`, whose enclosures are patches, not disk images.
        private var inDeltas = false
        private var text = ""
        private var shortVersion: String?
        private var build: Int?
        private var minimumSystemVersion: String?
        private var hardware: String?
        private var enclosure: [String: String]?

        func parser(_ parser: XMLParser, didStartElement name: String, namespaceURI: String?,
                    qualifiedName: String?, attributes: [String: String] = [:]) {
            text = ""
            if name == "item" {
                inItem = true
                shortVersion = nil; build = nil; minimumSystemVersion = nil; hardware = nil; enclosure = nil
            } else if inItem, name == "sparkle:deltas" {
                inDeltas = true
            } else if inItem, !inDeltas, name == "enclosure", attributes["sparkle:deltaFrom"] == nil {
                enclosure = attributes
            }
        }

        func parser(_ parser: XMLParser, foundCharacters string: String) { text += string }

        func parser(_ parser: XMLParser, didEndElement name: String, namespaceURI: String?, qualifiedName: String?) {
            guard inItem else { return }
            let value = text.trimmingCharacters(in: .whitespacesAndNewlines)
            switch name {
            case "sparkle:shortVersionString": shortVersion = value
            case "sparkle:version": build = Int(value)
            case "sparkle:minimumSystemVersion": minimumSystemVersion = value
            case "sparkle:hardwareRequirements": hardware = value
            case "sparkle:deltas": inDeltas = false
            case "item":
                inItem = false
                // Sparkle puts the version on the enclosure in older feeds.
                let attrs = enclosure ?? [:]
                if let urlString = attrs["url"], let url = URL(string: urlString),
                   let length = attrs["length"].flatMap(Int.init), (1...512_000_000).contains(length),
                   let signature = attrs["sparkle:edSignature"],
                   let build = build ?? attrs["sparkle:version"].flatMap(Int.init) {
                    releases.append(RexRelease(
                        shortVersion: shortVersion ?? attrs["sparkle:shortVersionString"] ?? String(build),
                        build: build, url: url, length: length, edSignature: signature,
                        minimumSystemVersion: minimumSystemVersion, hardwareRequirements: hardware))
                }
            default: break
            }
            text = ""
        }
    }
}
