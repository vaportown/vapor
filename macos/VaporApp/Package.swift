// swift-tools-version: 5.10
// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Foundation
import PackageDescription

let ghosttyBinaryTarget: Target = {
    if let localPath = ProcessInfo.processInfo.environment["VAPOR_GHOSTTY_VT_XCFRAMEWORK"],
       !localPath.isEmpty
    {
        return .binaryTarget(
            name: "GhosttyVt",
            path: localPath
        )
    }
    return .binaryTarget(
        name: "GhosttyVt",
        url: "https://release.files.ghostty.org/libghostty-vt/1.1.0/ghostty-vt-1.1.0.xcframework.zip",
        checksum: "b5f38b438b152a9814ecb17b97b8303e61a56533613034f4486af4395def236a"
    )
}()

let package = Package(
    name: "VaporApp",
    platforms: [
        .macOS(.v14),
    ],
    products: [
        .library(name: "VaporAppCore", targets: ["VaporAppCore"]),
        .executable(name: "VaporApp", targets: ["VaporApp"]),
    ],
    targets: [
        ghosttyBinaryTarget,
        .binaryTarget(
            name: "Sparkle",
            url: "https://github.com/sparkle-project/Sparkle/releases/download/2.11.1/Sparkle-for-Swift-Package-Manager.zip",
            checksum: "a2117a9371eae8058cee212525e16c0613b553ab068e66e70642e3b0a3ef9628"
        ),
        .target(
            name: "VaporAppCore",
            dependencies: ["GhosttyVt", "Sparkle"],
            linkerSettings: [
                .linkedFramework("AppKit"),
                .linkedFramework("CoreGraphics"),
                .linkedFramework("CoreText"),
                .linkedFramework("ImageIO"),
                .linkedFramework("ServiceManagement"),
                .linkedFramework("UserNotifications"),
            ]
        ),
        .executableTarget(
            name: "VaporApp",
            dependencies: ["VaporAppCore"]
        ),
        .testTarget(
            name: "VaporAppTests",
            dependencies: ["VaporAppCore"]
        ),
    ]
)
