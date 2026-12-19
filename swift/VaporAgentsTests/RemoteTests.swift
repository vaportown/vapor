// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Foundation
import Testing
@testable import VaporAgents

private struct RemoteFixture {
    let folder: URL
    let client: AgentClient

    init(greeting: String, respond: Bool) throws {
        let directory = URL(fileURLWithPath: "/tmp/provider-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        let shim = #"""
        #!/usr/bin/python3
        import json, os, pathlib, struct, sys

        def send(value):
            data = json.dumps(value).encode()
            sys.stdout.buffer.write(struct.pack(">I", len(data)) + data)
            sys.stdout.buffer.flush()

        assert len(sys.argv) == 4
        assert sys.argv[1] == 'agent' and sys.argv[3] == '--stdio'
        provider = sys.argv[2]
        pathlib.Path(__file__).with_name('started').write_text(provider)
        send(\#(greeting))
        prefix = sys.stdin.buffer.read(4)
        if prefix:
            payload = sys.stdin.buffer.read(struct.unpack(">I", prefix)[0])
            pathlib.Path(__file__).with_name('sent').touch()
            body = json.loads(payload)
            assert body['version'] == 1 and body['prompt']['user'] == 'Private'
            assert \#(respond ? "True" : "False")
            send({'text': provider})
        """#
        for name in ["vapor", "claude", "codex", "agy"] {
            let url = directory.appendingPathComponent(name)
            try (name == "vapor" ? shim : "#!/bin/sh\nexit 90\n").write(to: url, atomically: false, encoding: .utf8)
            try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: url.path)
        }
        self.folder = directory
        self.client = AgentClient(local: LocalConnection(), remote: RemoteAgent(directories: [directory.path]))
    }

    var sent: Bool { FileManager.default.fileExists(atPath: folder.appendingPathComponent("sent").path) }

    func close() { try? FileManager.default.removeItem(at: folder) }
}

@Test func installationDoesNotInvokeTheCLIAndRuntimeStatusSendsNoPrompt() async throws {
    for available in [false, true] {
        let greeting = available
            ? "{'version':1,'provider':provider,'ready':True}"
            : "{'version':1,'provider':provider,'ready':False,'issue':'providerUnavailable'}"
        let fixture = try RemoteFixture(greeting: greeting, respond: false)
        defer { fixture.close() }
        let started = fixture.folder.appendingPathComponent("started")
        for provider in [AgentProvider.claude, .codex, .agy] {
            let installed = fixture.client.installation(provider)
            #expect(installed.provider == provider && installed.action == .checkStatus)
            #expect(!FileManager.default.fileExists(atPath: started.path))
            let result = try await fixture.client.check(.status(provider))
            #expect(try String(contentsOf: started, encoding: .utf8) == provider.rawValue)
            #expect(result.provider == provider && result.setupURL == nil && result.local == nil)
            #expect(result.action == (available ? .reviewRequest : .checkSignIn))
            #expect(!fixture.sent)
            try FileManager.default.removeItem(at: started)
        }
    }
}

@Test func everyHostedTurnUsesThePinnedProvider() async throws {
    let fixture = try RemoteFixture(greeting: "{'version':1,'provider':provider,'ready':True}", respond: true)
    defer { fixture.close() }
    #expect(await fixture.client.status(.claude).isReady)
    #expect(!fixture.sent)
    for provider in [AgentProvider.codex, .claude, .agy] {
        let preview = try fixture.client.preview(text: "Private", using: provider)
        let reply = try await fixture.client.complete(preview, consentID: preview.id)
        #expect(reply.text == provider.rawValue)
    }
    #expect(fixture.sent)
}

@Test func wrongVersionOrProviderReceivesNoInput() async throws {
    for greeting in [
        "{'version':0,'provider':provider,'ready':True}",
        "{'version':1,'provider':'agy','ready':True}",
    ] {
        let fixture = try RemoteFixture(greeting: greeting, respond: false)
        defer { fixture.close() }
        let preview = try fixture.client.preview(text: "Private", using: .codex)
        await #expect(throws: AgentError.vaporUnavailable) {
            try await fixture.client.complete(preview, consentID: preview.id)
        }
        #expect(!fixture.sent)
    }
}

@Test func anUntrustedFirstExecutableCannotShadowAValidatedProvider() async throws {
    let unsafe = try RemoteFixture(greeting: "{'version':1,'provider':provider,'ready':True}", respond: true)
    let trusted = try RemoteFixture(greeting: "{'version':1,'provider':provider,'ready':True}", respond: true)
    defer { unsafe.close(); trusted.close() }
    try FileManager.default.setAttributes(
        [.posixPermissions: 0o777], ofItemAtPath: unsafe.folder.appendingPathComponent("claude").path
    )
    let client = AgentClient(
        local: LocalConnection(), remote: RemoteAgent(directories: [unsafe.folder.path, trusted.folder.path])
    )
    #expect(!client.isInstalled(.claude))
    #expect(await client.status(.claude).issue == .providerUnavailable)
    let prompt = try client.preview(text: "Private", using: .claude)
    await #expect(throws: AgentError.providerUnavailable) {
        try await client.complete(prompt, consentID: prompt.id)
    }
    #expect(!unsafe.sent && !trusted.sent)
}

/// The Python journey owns the daemon and temporary executable directory.
/// Its scripted providers receive two synthetic turns per destination.
@Test(.enabled(if: ProcessInfo.processInfo.environment["VAPOR_AGENT_TEST_BIN"] != nil))
func swiftViaTheDisposableDaemon() async throws {
    let bin = try #require(ProcessInfo.processInfo.environment["VAPOR_AGENT_TEST_BIN"])
    let client = AgentClient(local: LocalConnection(), remote: RemoteAgent(directories: [bin]))
    let tool = try AgentTool(name: "duration", description: "Read the duration.")
    for provider in [AgentProvider.claude, .codex, .agy] {
        #expect(await client.status(provider).isReady)
        let reply = try await client.run(
            "private message about a clip", tools: [tool], using: provider,
            review: { preview in
                #expect(preview.provider == provider)
                #expect(preview.requiresConsent)
                #expect(preview.text.contains("private message"))
                return preview.id
            }
        ) { calls in
            #expect(calls.map(\.name) == ["duration"])
            return ["SAMPLE_RESULT_9"]
        }
        #expect(reply.text == provider.rawValue + " received 9")
    }
}
