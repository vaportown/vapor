// swift-tools-version: 6.0
// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT
import PackageDescription

let package = Package(
    name: "VaporAgents",
    platforms: [.macOS(.v14)],
    products: [
        .library(name: "VaporAgents", targets: ["VaporAgents"]),
        .executable(name: "agent-example", targets: ["AgentExample"]),
    ],
    targets: [
        .target(name: "VaporAgents", path: "swift/VaporAgents"),
        .executableTarget(name: "AgentExample", dependencies: ["VaporAgents"], path: "swift/AgentExample"),
        .testTarget(name: "VaporAgentsTests", dependencies: ["VaporAgents"], path: "swift/VaporAgentsTests"),
    ]
)
