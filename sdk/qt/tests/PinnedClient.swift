// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Foundation
import Testing
@testable import VaporAgents

// Run in the pinned package using scripts/test-agent-swift.sh. Use the same
// process and frames as the Qt tests. Everything the process sees is synthetic.
@Test func pinnedDesktopClient() async throws {
    let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
        .deletingLastPathComponent().deletingLastPathComponent()
    let folder = URL(fileURLWithPath: "/tmp/vapor-frames-" + UUID().uuidString)
    let fm = FileManager.default
    try fm.createDirectory(at: folder, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
    defer { try? fm.removeItem(at: folder) }
    let program = folder.appendingPathComponent("vapor")
    let python = try String(contentsOf: root.appendingPathComponent("fixture.py"), encoding: .utf8)
        .replacingOccurrences(of: "#!/usr/bin/env python3", with: "#!/usr/bin/python3")
    try python.write(to: program, atomically: false, encoding: .utf8)
    try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: program.path)
    try fm.copyItem(at: root.appendingPathComponent("agent-v1.json"), to: folder.appendingPathComponent("agent-v1.json"))
    let provider = folder.appendingPathComponent("codex")
    try "#!/bin/sh\nexit 90\n".write(to: provider, atomically: false, encoding: .utf8)
    try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: provider.path)
    let client = AgentClient(local: LocalConnection(), remote: RemoteAgent(directories: [folder.path]))
    let text = "What should I cut to?"
    let preview = try client.preview(text: text, using: .codex)
    let events = folder.appendingPathComponent("events")
    func mode(_ value: String) throws {
        try value.write(to: folder.appendingPathComponent("mode"), atomically: false, encoding: .utf8)
        try "".write(to: events, atomically: false, encoding: .utf8)
    }
    func sent() throws -> Int {
        try String(contentsOf: events, encoding: .utf8).split(separator: "\n").filter { $0.contains(text) }.count
    }
    try mode("ready")
    #expect(await client.status(.codex).isReady)
    await #expect(throws: AgentError.consentRequired) { try await client.complete(preview) }
    #expect(try sent() == 0)
    let reply = try await client.complete(preview, consentID: preview.id)
    #expect(reply.text == "<b>Use the wide shot.</b>")
    #expect(try sent() == 1)
    for bad in ["wrong", "old", "oversize", "lost"] {
        try mode(bad)
        await #expect(throws: (any Error).self) { try await client.complete(preview, consentID: preview.id) }
        #expect(try sent() == (bad == "lost" ? 1 : 0))
    }
}
