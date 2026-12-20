// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Darwin
import Foundation
import Testing
@testable import VaporAgents

private let ready = LocalAgentStatus(modelID: "model", displayName: "Test", bytes: 123, state: .ready)
private let busy = LocalAgentStatus(modelID: "model", displayName: "Test", bytes: 123, state: .busy)

@Test func everySessionMarkerPreventsASharedHostLaunch() throws {
    #expect(Set(AgentLaunchContext.markers).count == 6)
    for marker in AgentLaunchContext.markers {
        let environment = [marker: ""]
        #expect(throws: AgentError.vaporUnavailable) {
            try AgentLaunchContext.requirePerson { environment.keys.contains($0) }
        }
    }
    try AgentLaunchContext.requirePerson { _ in false }
}

private actor Model: LocalAgentBackend {
    var calls = 0
    var checks = 0
    var delays = [Duration]()
    var preparations = 0
    var lastPrompt: LocalAgentPrompt?
    let reply: String
    let state: LocalAgentStatus
    let pause: Bool
    let delayStatus: Bool
    let sampleIssue: AgentError?
    private var reports: [Result<LocalAgentStatus, AgentError>]
    let (started, begin) = AsyncStream<Void>.makeStream()
    let (finished, end) = AsyncStream<Void>.makeStream()

    init(_ reply: String = "Rain on water", state: LocalAgentStatus = ready, pause: Bool = false,
         delayStatus: Bool = false, sampleIssue: AgentError? = nil,
         reports: [Result<LocalAgentStatus, AgentError>] = []) {
        self.reply = reply
        self.state = state
        self.pause = pause
        self.delayStatus = delayStatus
        self.sampleIssue = sampleIssue
        self.reports = reports
    }

    func status() async throws -> LocalAgentStatus {
        checks += 1
        if delayStatus {
            begin.yield()
            // Simulate a backend that returns stale metadata even after cancellation.
            try? await Task.sleep(for: .seconds(15))
        }
        return reports.isEmpty ? state : try reports.removeFirst().get()
    }

    func recordDelay(_ delay: Duration) { delays.append(delay) }

    func prepare(progress: @escaping @Sendable (Double) -> Void) {
        preparations += 1
        progress(1)
    }

    func generate(_ prompt: LocalAgentPrompt, onText: @escaping @Sendable (String) -> Void) async throws -> String {
        try prompt.validate()
        lastPrompt = prompt
        calls += 1
        begin.yield()
        defer { end.yield() }
        if let sampleIssue { throw sampleIssue }
        if pause { try await Task.sleep(for: .seconds(15)) }
        for part in reply { onText(String(part)) }
        return reply
    }
}

@Test func installationNeverQueriesTheModel() async throws {
    let model = Model()
    let client = AgentClient(local: model)
    let passive = client.installation()
    #expect(passive.action == .checkStatus)
    #expect(passive.provider == .local && passive.local == nil && passive.setupURL == nil)
    #expect(await model.checks == 0)
    let active = try await client.check(.status(.local))
    #expect(active.local == ready && active.action == .verifyLocal)
    #expect(await model.checks == 1)
    #expect(await model.calls == 0)
    #expect(await model.preparations == 0)
    let tested = try await client.check(.verifyLocal)
    #expect(tested.local == ready && tested.action == .useLocal)
    #expect(await model.calls == 1)
    #expect(try await client.check(.startLocal).action == .verifyLocal)
    #expect(await model.calls == 1)
}

@Test func aSleepingHelperOffersStartOnlyBeforeAnExplicitLaunch() {
    func failure(_ check: AgentSetup.Check, installed: Bool, wrapped: Bool = false) -> AgentSetup {
        .failure(.vaporUnavailable, during: check, shared: true, wrapped: wrapped) {
            .installation(.local, installed: installed, shared: true)
        }
    }
    #expect(failure(.status(.local), installed: false).action == .install)
    #expect(failure(.status(.local), installed: true).action == .startLocal)
    #expect(failure(.status(.local), installed: true, wrapped: true).action == .retry)
    for check in [AgentSetup.Check.startLocal, .verifyLocal] {
        let result = failure(check, installed: true)
        #expect(result.action == .retry && result.issue == .vaporUnavailable)
    }
}

@Test func setupDistinguishesWhoCanPrepareTheModel() async throws {
    let states: [(LocalAgentStatus.State, AgentSetup.Action)] = [
        (.available, .setUp), (.damaged, .repair), (.busy, .wait), (.installing, .wait),
        (.unsupported, .unsupported), (.insufficientSpace, .freeSpace), (.insufficientMemory, .freeMemory),
    ]
    for (state, action) in states {
        let status = LocalAgentStatus(modelID: "clip", displayName: "Clip", bytes: 123, state: state)
        let model = Model(state: status)
        let fixture = try Fixture(model)
        defer { fixture.close() }
        for check in [AgentSetup.Check.status(.local), .startLocal, .verifyLocal] {
            let shared = try await fixture.client.check(check)
            let embedded = try await AgentClient(local: model).check(check)
            for observed in [shared, embedded] {
                #expect(observed.action == action && observed.provider == .local)
                #expect(observed.local == status && observed.issue == status.issue)
                #expect(!observed.guidance.isEmpty)
            }
            #expect(embedded.setupURL == nil)
            let link = action == .setUp || action == .repair ? AgentClient.localSetupURL : nil
            #expect(shared.setupURL == link)
        }
        #expect(await model.calls == 0)
        #expect(await model.preparations == 0)
    }
}

@Test func aFailedSampleCannotConfirmReadiness() async throws {
    let model = Model(" \n")
    let result = try await AgentClient(local: model).check(.verifyLocal)
    #expect(result.action == .retry && result.issue == .invalidResponse)
    #expect(result.setupURL == nil && result.provider == .local)
    #expect(await model.calls == 1)
}

@Test func aColdLoadCanInvalidateAnEarlierStatus() async throws {
    let cases: [(AgentError, AgentSetup.Action)] = [
        (.setupRequired, .checkStatus), (.busy, .wait), (.insufficientMemory, .freeMemory),
    ]
    for (issue, action) in cases {
        let model = Model(sampleIssue: issue)
        let client = AgentClient(local: model)
        #expect(try await client.check(.status(.local)).action == .verifyLocal)
        let result = try await client.check(.verifyLocal)
        #expect(result.action == action && result.issue == issue)
        #expect(result.local == nil && result.setupURL == nil)
        #expect(await model.calls == 1)
        #expect(await model.preparations == 0)
    }
}

@Test func switchingProviderDiscardsALateStatusAndNeverRunsTheSample() async throws {
    for check in [AgentSetup.Check.status(.local), .startLocal, .verifyLocal] {
        let model = Model(delayStatus: true)
        let client = AgentClient(local: model, remote: RemoteAgent(directories: []))
        let pending = Task { try await client.check(check) }
        defer { pending.cancel() }
        try await signal(model.started)
        pending.cancel()
        let selected = client.installation(.codex)
        #expect(selected.action == .install && selected.provider == .codex)
        await #expect(throws: CancellationError.self) { try await pending.value }
        #expect(await model.calls == 0)
        #expect(await model.preparations == 0)
    }
}

@Test func cancellingVerificationStopsTheSharedSample() async throws {
    let model = Model(pause: true)
    let fixture = try Fixture(model)
    defer { fixture.close() }
    let pending = Task { try await fixture.client.check(.verifyLocal) }
    defer { pending.cancel() }
    try await signal(model.started)
    pending.cancel()
    await #expect(throws: CancellationError.self) { try await pending.value }
    try await signal(model.finished)
    #expect(await model.calls == 1)
}

@Test func verificationRequiresAVisibleToolFreeAnswer() async throws {
    let rejected = [
        "", " \r\n", "…", "\u{FFFD}", "Ready\0", "Ready<think>unfinished", "Ready<|channel>unfinished",
        "<think>private\nreasoning</think>", "<think>unfinished", "<|channel>thought\nwait<channel|>",
        "<think><think>hidden</think>still hidden", "<|channel>thought\n<|channel>thought\nx<channel|>still hidden",
        "<start_of_turn>model\n<think><think>x</think>still hidden<end_of_turn>",
        "<think><|channel>mixed</think>still hidden", "<|channel>thought\n</think><channel|>Ready.",
        "<bos>\n<eos>", "<|endoftext|>", "\u{200B}\u{2060}", "call:duration", "<tool_call>duration</tool_call>",
        "<start_of_turn>model\n<end_of_turn>", "<start_of_turn>assistant\r\n \t<end_of_turn>",
        "<start_of_turn>model\n<think>hidden</think><end_of_turn>",
        "<start_of_turn>user\nSay ready.<end_of_turn><start_of_turn>model\n<end_of_turn>",
        "<start_of_turn>user\nSay ready.<end_of_turn>", "<start_of_turn>model\nReady.", "Ready.<end_of_turn>",
        "<start_of_turn>model\nYes<end_of_turn><start_of_turn>model\nNo<end_of_turn>",
        "<start_of_turn>model\ncall:duration<end_of_turn>",
        "duration()", "duration ()", "Ready.\nduration (clip)", "tool_calls: duration", "[TOOL_CALLS] duration",
        #"["Ready"]"#, #"["Ready""#, #"{"text":"Ready""#, #""text":"Ready""#, "```json\nReady\n```",
        #"{"text":"","tool_calls":[{"name":"duration","arguments":{}}]}"#,
        #"{"text":"Done","tool_calls":[{"name":"duration","arguments":{}}]}"#,
    ]
    for raw in rejected {
        #expect(!AgentClient.isUsableSampleReply(raw))
        let model = Model(raw)
        let client = AgentClient(local: model)
        await #expect(throws: AgentError.invalidResponse) { try await client.verifyLocal() }
        let result = try await client.check(.verifyLocal)
        #expect(result.action == .retry && result.issue == .invalidResponse)
        #expect(await model.preparations == 0)
    }
    let accepted = [
        "The clip is ready (9 seconds).", "Der Clip ist bereit.", "¡El clip está listo!",
        "Le clip est prêt.", "Il filmato è pronto.", "O clipe está pronto.",
        "¡Listo!", "準備完了", "✅", "<bos><think>first</think>Prêt.<eos>", "<|channel>thought<channel|>Sim",
        "<bos><start_of_turn>model\nReady.<end_of_turn><eos>",
        "<|channel|>checking<|channel|>Ready.", "<think>2 < 3</think>Ready.",
        "<start_of_turn>assistant\r\n<think>checking</think>¡Listo!<end_of_turn>",
    ]
    for raw in accepted {
        #expect(AgentClient.isUsableSampleReply(raw))
        let client = AgentClient(local: Model(raw))
        #expect(try await client.verifyLocal() == ready)
        #expect(try await client.check(.verifyLocal).action == .useLocal)
    }
    let roundTrips: [(String, AgentError?)] = [
        ("<think>hidden</think>", .invalidResponse), ("duration ()", .invalidResponse), ("¡Listo!", nil),
        ("<start_of_turn>model\n<end_of_turn>", .invalidResponse),
        ("<start_of_turn>model\nPrêt.<end_of_turn>", nil),
    ]
    for (raw, issue) in roundTrips {
        let fixture = try Fixture(Model(raw))
        defer { fixture.close() }
        let result = try await fixture.client.check(.verifyLocal)
        #expect(result.issue == issue)
        #expect(result.action == (issue == nil ? .useLocal : .retry))
    }
}

@Test func ordinaryTextRepliesCanStillContainStructuredData() async throws {
    let raw = #"["Rain", "Sun"]"#
    let client = AgentClient(local: Model(raw))
    let request = try client.preview(text: "Return two titles as a JSON array.")
    #expect(try await client.complete(request).text == raw)
    #expect(!AgentClient.isUsableSampleReply(raw))
}

@Test func sampleReplyLimitCountsUTF8BeforeRemovingMarkers() {
    let limit = String(repeating: "é", count: 65_536)
    #expect(AgentClient.isUsableSampleReply(limit))
    #expect(!AgentClient.isUsableSampleReply(limit + "x"))
    #expect(!AgentClient.isUsableSampleReply("<bos>" + limit))
}

@Test func readinessRequiresVisibleTextWithinTheModelBudget() async throws {
    for (id, limit) in [("gemma-4-e2b", 16), ("inkling-2-mini", 96)] {
        let status = LocalAgentStatus(modelID: id, displayName: id, bytes: 1, state: .ready)
        let model = Model("ready", state: status)
        #expect(try await AgentClient(local: model).verifyLocal() == status)
        let prompt = try #require(await model.lastPrompt)
        #expect(prompt.maxTokens == limit)
        #expect(prompt.temperature == 0)
        let empty = Model(" \n ", state: status)
        await #expect(throws: AgentError.invalidResponse) { try await AgentClient(local: empty).verifyLocal() }
        #expect(await empty.calls == 1)
    }
}

private final class Deltas: @unchecked Sendable {
    private let lock = NSLock()
    private var chunks = [String]()
    var text: String { lock.withLock { chunks.joined() } }
    func append(_ chunk: String) { lock.withLock { chunks.append(chunk) } }
}

private struct Fixture {
    let directory: URL
    let endpoint: LocalEndpoint
    let server: LocalAgentServer
    let client: AgentClient

    init(_ model: Model, beforeRecheck: @escaping @Sendable () async throws -> Void = {}) throws {
        directory = URL(fileURLWithPath: "/tmp/agents-" + UUID().uuidString)
        endpoint = LocalEndpoint(path: directory.appendingPathComponent("test.sock").path, accepts: { _ in true })
        server = LocalAgentServer(backend: model, endpoint: endpoint)
        client = AgentClient(local: LocalConnection(endpoint: endpoint), remote: RemoteAgent(directories: [])) { delay in
            await model.recordDelay(delay)
            try await beforeRecheck()
        }
        try server.start()
    }

    func close() {
        server.stop()
        try? FileManager.default.removeItem(at: directory)
    }
}

private func signal(_ events: AsyncStream<Void>) async throws {
    try await withThrowingTaskGroup(of: Void.self) { group in
        group.addTask {
            var events = events.makeAsyncIterator()
            _ = await events.next()
        }
        group.addTask {
            try await Task.sleep(for: .seconds(4))
            throw AgentError.timeout
        }
        defer { group.cancelAll() }
        try await group.next()
    }
}

@Test func streamingViaPrivateSocketAndExclusiveStart() async throws {
    let model = Model("雨 💧")
    let fixture = try Fixture(model)
    defer { fixture.close() }
    let other = LocalAgentServer(backend: model, endpoint: fixture.endpoint)
    #expect(throws: AgentError.busy) { try other.start() }
    let chunks = Deltas()
    let preview = try fixture.client.preview(text: "Describe the weather")
    let reply = try await fixture.client.complete(preview, onText: chunks.append)
    #expect(reply.text == "雨 💧")
    #expect(chunks.text == reply.text)
    #expect(await model.delays.isEmpty)
    #expect(await model.checks == 2)
    #expect(await model.calls == 1)
    #expect(await model.preparations == 0)
    #expect(try await fixture.client.verifyLocal() == ready)
    fixture.server.stop()
    try other.start()
    other.stop()
}

@Test func disconnectStopsInferenceAndPreventsIdleExitDuringUse() async throws {
    let model = Model(pause: true)
    let fixture = try Fixture(model)
    defer { fixture.close() }
    let request = Task { try await fixture.client.complete(fixture.client.preview(text: "Wait")) }
    defer { request.cancel() }
    try await signal(model.started)
    #expect(!fixture.server.stopIfIdle(for: 0))
    // A second connection must finish its handshake and status check
    // while the first still has a live request, without sending a prompt.
    let status = try await fixture.client.check(.status(.local))
    #expect(status.action == .verifyLocal && status.local == ready)
    #expect(await model.calls == 1)
    #expect(!fixture.server.stopIfIdle(for: 0))
    request.cancel()
    await #expect(throws: CancellationError.self) { try await request.value }
    try await signal(model.finished)
}

@Test func aSharedModelCanFinishStoppingBeforeTheNextPrompt() async throws {
    let model = Model(reports: [.success(busy), .success(busy), .success(busy)])
    let fixture = try Fixture(model)
    defer { fixture.close() }
    let preview = try fixture.client.preview(text: "Continue")
    let chunks = Deltas()
    let reply = try await fixture.client.complete(preview, onText: chunks.append)
    #expect(chunks.text == reply.text)
    #expect(await model.checks == 5) // Four status requests, then one server check on the prompt.
    #expect(await model.delays == [.milliseconds(50), .milliseconds(100), .milliseconds(150)])
    #expect(await model.calls == 1)
    #expect(await model.lastPrompt == preview.request.prompt)
}

@Test func aBusySharedModelGetsOnlyFourRechecks() async throws {
    let model = Model(state: busy)
    let fixture = try Fixture(model)
    defer { fixture.close() }
    let preview = try fixture.client.preview(text: "Continue")
    await #expect(throws: AgentError.busy) { try await fixture.client.complete(preview) }
    #expect(await model.delays == [.milliseconds(50), .milliseconds(100), .milliseconds(150), .milliseconds(200)])
    #expect(await model.checks == 5)
    #expect(await model.calls == 0)
    #expect(await model.preparations == 0)
}

@Test func cancellingTheWaitSkipsTheRecheckAndPrompt() async throws {
    let model = Model(reports: [.success(busy)])
    let (waiting, entered) = AsyncStream<Void>.makeStream()
    let fixture = try Fixture(model) {
        entered.yield()
        try await Task.sleep(for: .seconds(15))
    }
    defer { fixture.close() }
    let preview = try fixture.client.preview(text: "Continue")
    let pending = Task { try await fixture.client.complete(preview) }
    defer { pending.cancel() }
    try await signal(waiting)
    pending.cancel()
    await #expect(throws: CancellationError.self) { try await pending.value }
    #expect(await model.checks == 1)
    #expect(await model.calls == 0)
}

@Test func onlyABusyStatusDelaysTheSharedRequest() async throws {
    let installing = LocalAgentStatus(modelID: "model", displayName: "Test", bytes: 123, state: .installing)
    let damaged = LocalAgentStatus(modelID: "model", displayName: "Test", bytes: 123, state: .damaged)
    let cases: [([Result<LocalAgentStatus, AgentError>], AgentError)] = [
        ([.success(installing)], .busy),
        ([.success(busy), .success(installing)], .busy),
        ([.success(busy), .success(damaged)], .setupRequired),
        ([.failure(.busy)], .busy),
        ([.success(busy), .failure(.busy)], .busy),
        ([.success(busy), .failure(.timeout)], .timeout),
        ([.success(busy), .failure(.vaporUnavailable)], .vaporUnavailable),
    ]
    for (reports, issue) in cases {
        let model = Model(reports: reports)
        let fixture = try Fixture(model)
        defer { fixture.close() }
        let preview = try fixture.client.preview(text: "Continue")
        await #expect(throws: issue) { try await fixture.client.complete(preview) }
        #expect(await model.checks == reports.count)
        #expect(await model.delays.count == reports.count - 1)
        #expect(await model.calls == 0)
    }
}

@Test func aBusyErrorAfterSendingThePromptNeverReplaysIt() async throws {
    // The server can reject a prompt at admission or the backend can fail during generation.
    for atAdmission in [true, false] {
        let model = atAdmission
            ? Model(reports: [.success(busy), .success(ready), .success(busy)])
            : Model(sampleIssue: .busy, reports: [.success(busy)])
        let fixture = try Fixture(model)
        defer { fixture.close() }
        let preview = try fixture.client.preview(text: "Continue")
        await #expect(throws: AgentError.busy) { try await fixture.client.complete(preview) }
        #expect(await model.checks == 3)
        #expect(await model.delays == [.milliseconds(50)])
        #expect(await model.calls == (atAdmission ? 0 : 1))
    }
}

@Test func busyChecksAndEmbeddedRequestsReturnImmediately() async throws {
    let model = Model(state: busy)
    let fixture = try Fixture(model)
    defer { fixture.close() }
    for check in [AgentSetup.Check.status(.local), .startLocal, .verifyLocal] {
        #expect(try await fixture.client.check(check).action == .wait)
    }
    #expect(await model.delays.isEmpty)
    #expect(await model.checks == 3)
    let embedded = AgentClient(local: model)
    await #expect(throws: AgentError.busy) { try await embedded.complete(embedded.preview(text: "Continue")) }
    #expect(await model.checks == 4)
    #expect(await model.calls == 0)
}

@Test func untrustedEndpointReceivesNoPrompt() async throws {
    let model = Model()
    let fixture = try Fixture(model)
    defer { fixture.close() }
    let untrusted = LocalEndpoint(path: fixture.endpoint.path, accepts: LocalHost.isSignedPeer)
    let client = AgentClient(local: LocalConnection(endpoint: untrusted))
    await #expect(throws: AgentError.vaporUnavailable) { try await client.complete(client.preview(text: "Private")) }
    #expect(await model.calls == 0)
}

@Test func noModelInstallOverTheSocket() async throws {
    let available = LocalAgentStatus(modelID: "small", displayName: "Test", bytes: 123, state: .available)
    let model = Model(state: available)
    let fixture = try Fixture(model)
    defer { fixture.close() }
    #expect(try await fixture.client.localStatus() == available)
    await #expect(throws: AgentError.setupRequired) { try await fixture.client.prepare() }
    await #expect(throws: AgentError.setupRequired) { try await fixture.client.complete(fixture.client.preview(text: "A")) }
    #expect(await model.calls == 0)
    #expect(await model.preparations == 0)
    try await AgentClient(local: model).prepare()
    #expect(await model.preparations == 1)
}

private let sample = Data(#"""
{"messages":[{"role":"user","content":"Move the title"}],"tools":[{"type":"function","function":{"name":"move","description":"Set the title position","parameters":{"type":"object","properties":{"x":{"type":"integer","minimum":1,"maximum":20},"id":{"type":["number","string"]},"values":{"type":"array","items":{"type":"boolean"}}},"required":["x"],"additionalProperties":false}}}]}
"""#.utf8)

@Test func structuredTextCrossesTheSocketWithoutLosingTheSchema() async throws {
    let model = Model(#"{"text":"","tool_calls":[{"name":"move","arguments":{"x":2}}]}"#)
    let fixture = try Fixture(model)
    defer { fixture.close() }
    let native = try fixture.client.preview(sample)
    let text = try fixture.client.preview(sample, using: .local, localToolFormat: .structuredText)
    #expect(native.id != text.id)
    #expect(native.text == text.text)
    #expect(native.request.prompt.nativeSystem != nil)
    let reply = try await fixture.client.complete(text)
    #expect(reply.toolCalls.first?.name == "move")
    let prompt = try #require(await model.lastPrompt)
    #expect(prompt.nativeSystem == nil)
    #expect(prompt.system == native.request.prompt.system)
    #expect(prompt.user == native.request.prompt.user)
    #expect(throws: AgentError.invalidResponse) {
        try text.validateResponse(#"{"text":"","tool_calls":[{"name":"move","arguments":{"x":0}}]}"#)
    }
    #expect(throws: AgentError.invalidRequest) {
        try LocalAgentPrompt(
            system: prompt.system, user: #"{"messages":[],"tools":[]}"#,
            maxTokens: 64, localToolFormat: .structuredText
        ).validate()
    }
    #expect(throws: AgentError.invalidRequest) {
        try fixture.client.preview(sample, using: .codex, localToolFormat: .structuredText)
    }
}

@Test func acceptOnlyCompleteValidatedProposals() async throws {
    let model = Model(#"{"text":"Review this edit","tool_calls":[{"name":"move","arguments":{"x":2,"id":"abc","values":[true]}}]}"#)
    let client = AgentClient(local: model)
    let chunks = Deltas()
    let reply = try await client.complete(client.preview(sample), onText: chunks.append)
    #expect(reply.text == "Review this edit")
    #expect(chunks.text == reply.text)
    let proposal = try #require(reply.toolCalls.first)
    struct Position: Decodable { let x: Int }
    #expect(try proposal.decode(Position.self).x == 2)
    #expect(proposal.name == "move")

    for bad in [
        #"{"name":"move","arguments":{"x":0}}"#,
        #"{"name":"move","arguments":{"x":true}}"#,
        #"{"name":"move","arguments":{"x":2.2}}"#,
        #"{"name":"move","arguments":{"x":1,"x":3}}"#,
        #"{"name":"move","arguments":{"x":1,"values":[1]}}"#,
        #"{"name":"move","arguments":{"x":1,"file":"x"}}"#,
        #"{"name":"delete","arguments":{}}"#,
        #"{"name":"move","arguments":{}}"#,
    ] {
        let response = #"{"text":"No partial edits","tool_calls":[{"name":"move","arguments":{"x":3}},\#(bad)]}"#
        let client = AgentClient(local: Model(response))
        let chunks = Deltas()
        await #expect(throws: AgentError.invalidResponse) {
            try await client.complete(client.preview(sample), onText: chunks.append)
        }
        #expect(chunks.text.isEmpty)
    }
}

@Test func consentBeforeProviderDiscovery() async throws {
    let model = Model()
    let client = AgentClient(local: model, remote: RemoteAgent(directories: []))
    let first = try client.preview(text: "A", using: .codex)
    for other in [try client.preview(text: "B", using: .codex), try client.preview(text: "A", using: .agy)] {
        await #expect(throws: AgentError.consentRequired) { try await client.complete(other, consentID: first.id) }
    }
    await #expect(throws: AgentError.consentRequired) { try await client.complete(first) }
    await #expect(throws: AgentError.vaporUnavailable) { try await client.complete(first, consentID: first.id) }
    #expect(await model.checks == 0)
    #expect(await model.calls == 0)
}
