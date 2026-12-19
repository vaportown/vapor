# VaporAgents Swift API

Use `AgentClient` for a single turn or a short tool loop. The host controls the destination and the actions available to the model. Start with the [two-turn example](agents-swift.md) if the project has no agent yet.

<!-- watch[agents.sdk] -->
```swift
import VaporAgents

func answer(_ question: String) async throws -> String {
    let client = AgentClient()
    let request = try client.preview(text: question)
    return try await client.complete(request).text
}
```

The default provider is `.local`. A missing runtime throws. The client keeps no conversation history. Retain only the turns the person wants to carry forward and remove private data before preparing a hosted request.

## Readiness and recovery

<!-- claim[agents.sdk] -->
The [package revision in the Swift guide](agents-swift.md#set-up-by-hand) includes [`AgentSetup`](../swift/VaporAgents/Setup.swift). Call `client.installation(provider)` when the picker opens. It looks for software on disk without contacting a service or querying an embedded backend. An installed helper can be asleep. Offer **Start** to check it.

<!-- watch[agents.sdk] -->
| When the person chooses | Call | Result |
| --- | --- | --- |
| Check status | `try await client.check(.status(provider))` | Contacts the running helper, embedded backend, or selected provider’s CLI without a prompt. |
| Start | `try await client.check(.startLocal)` | Can start the signed helper. When the model reports `.ready`, offer a test. |
| Test a reply | `try await client.check(.verifyLocal)` | Can start the helper and run a short sample. Only a visible reply without tool calls yields `.useLocal`. |

Each observation describes that check. A test can use an already loaded model. It cannot predict whether a cold load will succeed after a restart. Repeat the test on a fresh launch before a trip.

Read `action` to choose a control. Use `guidance` for a suggested message or supply your own translations. The actions grant no permission to download or send data.

<!-- watch[agents.sdk] -->
| Action | Offer |
| --- | --- |
| `.install`, `.checkStatus`, `.startLocal` | Show installation instructions, check the selected runtime, or offer **Start**, respectively. |
| `.setUp`, `.repair` | Display `local.displayName` and `local.bytes`. If `setupURL` is present, open it after a click. Otherwise ask before calling `prepare(progress:)` on the embedded backend. Recheck after setup. |
| `.wait` | When available, read `local.state` to distinguish a download from a busy model. Offer **Check again**. |
| `.freeSpace`, `.freeMemory`, `.unsupported` | Explain the storage, memory, or hardware requirement. Leave other choices available. |
| `.verifyLocal`, `.useLocal` | Offer a test when the model is found. Report a successful sample only for `.useLocal`. |
| `.checkSignIn`, `.reviewRequest` | Check the hosted client’s sign-in or offer a request preview. Each transfer requires approval. |
| `.retry` | Show the failure in `issue` and keep the selected destination. |

### Discard a late result

Cancel the previous check when someone switches providers, closes the picker, or presses **Stop**. A second check of the same provider can also finish first. This example checks cancellation again on the main actor before updating the selection.

<!-- watch[agents.sdk] -->
```swift
import VaporAgents

@MainActor
final class AgentPicker {
    private let client: AgentClient
    private var pending: Task<Void, Error>?
    private(set) var setup: AgentSetup

    init(client: AgentClient = AgentClient()) {
        self.client = client
        setup = client.installation(.local)
    }

    func choose(_ provider: AgentProvider) {
        stop()
        setup = client.installation(provider)
    }

    func check(_ request: AgentSetup.Check) {
        guard request.provider == setup.provider else { return }
        stop()
        pending = Task { [weak self, client] in
            let result = try await client.check(request)
            try Task.checkCancellation()
            guard let self, result.provider == self.setup.provider else { return }
            self.setup = result
        }
    }

    func stop() {
        pending?.cancel()
        pending = nil
    }
}
```

Call `picker.check(.startLocal)` from **Start** and `picker.check(.verifyLocal)` from **Test a reply**. A hosting app can supply `AgentClient(local: backend)` to the same picker. [Run the simulation](agents-swift.md#get-ready-before-losing-connectivity) without installing a model.

### Use the individual checks

| Operation | What it does |
| --- | --- |
| `client.isInstalled(provider)` | Looks for an app bundle or executables. Does not establish compatibility. |
| `await client.status(provider)` | Checks the running local service or asks the local CLI whether a hosted harness is available. Returns `isReady`, `issue`, `guidance`, and optional `local` model details. Sends no prompt. |
| `try await client.startLocal()` | Connects to the signed service. If needed, starts its background helper and checks the protocol. |
| `try await client.verifyLocal()` | Asks for one word with a limit of 16 tokens, or 96 for Inkling 2 Mini. A visible answer without tool calls confirms generation. Reasoning alone and control markers fail the test. Try a representative request separately. |
| `try await client.prepare(progress:)` | Requests setup from an app-owned backend after user confirmation. The shared socket does not accept downloads. Use `AgentClient.localSetupURL` to open setup in Vapor. |

Display `LocalAgentStatus.displayName` and `bytes` before a download. For `.available` and `.damaged`, offer setup or repair. For `.installing`, show progress in the app managing the download. Wait for `.busy` to clear. Ask the person to free storage or memory for `.insufficientSpace` or `.insufficientMemory`. `.unsupported` means the Mac cannot run this backend. Confirm `.ready` with a sample before leaving connectivity.

When `AgentError.vaporUnavailable` occurs, check the installation and update the app and CLI. For `.providerUnavailable`, check the selected client’s sign-in and usage. For `.invalidRequest`, reduce the context or correct the schema. For `.invalidResponse`, discard the batch. A timeout, cancellation, or failed validation must leave any local changes unapproved. Use the SDK’s display messages instead of logging prompts or client diagnostics.

## Where the data goes

<!-- claim[agents.sdk] -->
An on-device request uses the local backend. The default backend connects through a same-user Unix socket and checks the peer’s Apple signing identity and protocol before sending prompt text. It does not use the hosted CLI. An app that supplies its own `LocalAgentBackend` is responsible for enforcing offline inference.

The shared model accepts text from local processes running as the same user. The SDK refuses to launch the service, connect to it, or serve it when the process inherits a Vapor session marker. This check does not isolate one same-user app from another. Keep private conversation history, project access, and write authority out of the model server. The app owns the files and tools. Keep model setup separate from a turn.

For a hosted request the client checks `consentID == preview.id` before launching the CLI. This ID hashes the protocol, provider, and normalized JSON. It detects changes. It cannot establish that a person reviewed the request. Display `provider.displayName` and the complete `preview.text`, ask the person, and use the ID once in the approval handler. Rebuild the preview for every follow-up. The app controls what it includes in this JSON. Vapor adds fixed response instructions and formats the messages for the selected client.

The CLI locates an eligible harness on the local host. It requests one slot for the selected provider, runs one client in a temporary working directory, and releases the slot on completion or cancellation. A slot expires after 120 seconds if cleanup is interrupted. No conversation history passes to another provider after a failure. The Swift client refuses a mismatched protocol or provider before writing the prompt to the child.

| Provider | How the request runs |
| --- | --- |
| `.claude` | [Claude Code](https://code.claude.com/docs/en/cli-reference) in print mode, one turn, with the tool list empty and session persistence disabled. |
| `.codex` | [Codex](https://developers.openai.com/codex/noninteractive/) in ephemeral read-only mode, with shell, web search, plugins, and subagents disabled. |
| `.agy` | [Antigravity](https://antigravity.google/docs/cli/headless/) with streaming JSON, sandbox mode, and explicit restrictions on command, file, and network tools. |

Use trusted client installations. The SDK limits the command arguments and checks the returned events. It cannot control a client’s internals, profile configuration, or provider retention. A client that rejects an option or emits unsupported events fails the request. Treat hosted use as a transfer of the submitted data to the selected provider. A cancellation cannot recall data it has received.

## Requests and tools

Call `preview(text:using:)` for a question. Call `preview` with UTF-8 JSON for history and tool definitions. The [request decoder](../swift/VaporAgents/Request.swift) accepts this subset of the Chat Completions format.

<!-- watch[agents.sdk] -->
```json
{
  "messages": [
    {"role": "system", "content": "Ask for a duration before answering."},
    {"role": "user", "content": "How long is the clip?"}
  ],
  "tools": [
    {
      "type": "function",
      "function": {
        "name": "duration",
        "description": "Read the clip length in seconds.",
        "parameters": {"type": "object", "properties": {}}
      }
    }
  ],
  "max_tokens": 256,
  "temperature": 0.2
}
```

- Send 1 to 256 messages. An optional system message precedes the first user message. Content is text. Attachments, endpoint overrides, and unknown fields are rejected.
- Assistant `tool_calls` use an ID, a `function` name, and an arguments object encoded as a JSON string. Return one `tool` message per call with matching `tool_call_id` and text `content`. An optional `name` must match.
- The request and the response each have a 128 KiB ceiling. Local generation accepts 65,536 UTF-8 bytes across the final system and user strings, including formatting and tool definitions. Keep room for the next tool result.
- The input accepts `max_tokens` from 1 to 8,192. Local output is capped at 2,048 new tokens and defaults to 1,024. Temperature ranges from 0 through 2. An integer `seed` is accepted for compatibility. The backend controls reproducibility. Hosted clients choose their own generation settings.
- Offer up to 128 functions and accept up to 64 proposals in a single reply. Names and IDs contain 1 to 64 ASCII letters, digits, hyphens, underscores, or dots. Supply unique names.
- Use the [supported schema subset](../swift/VaporAgents/JSON.swift). An object supports `properties`, `required`, and `additionalProperties: false`. The SDK rejects extra properties even when that keyword is omitted. Arrays require `items` and can specify `minItems` and `maxItems`. Strings support `minLength`, `maxLength`, and string `enum` values. Numbers and integers accept inclusive `minimum` and `maximum`. Boolean and null are supported. Type arrays allow alternatives when every constraint applies to each listed type. Descriptions are optional. Unsupported constraints fail registration.

`complete(_:consentID:onText:)` returns an `AgentReply` with `text` and `toolCalls`. A local text-only request streams deltas. Hosted and tool-enabled requests deliver text after validation. Treat deltas as provisional. Update UI on the main actor and ignore events from cancelled requests. Call `cancel()` on the Swift concurrency handle to interrupt generation.

<!-- claim[agents.sdk] -->
After cancellation, the shared model can report `.busy` while it stops. In [this checkout](../swift/VaporAgents/Client.swift), `complete` rechecks only that state before sending a prompt. The delays are 50, 100, 150, and 200 ms (500 ms total, excluding socket time). On `.ready`, the client sends the prompt once. A fourth busy recheck or any `.installing` result throws `AgentError.busy`. Cancellation, another unavailable state, or a thrown error ends the wait without sending. Setup checks and embedded backends skip this wait.

Use `AgentToolCall.decode(_:)` for typed arguments. Validate domain rules such as selection identity, clip bounds, and whether a write is authorized separately. `run` performs up to five turns by default, configurable from 1 through 12. The handler receives the complete validated batch. Return one text observation per call in order. The final turn must produce an answer. A hosted `review` callback must return the current preview ID to continue.

For an app-owned stream, call `AgentClient.validateJSONObject(_:)` on the original event bytes before decoding. It rejects repeated keys, invalid UTF-8, excessive nesting, and objects over 128 KiB. Call `AgentTool.validateArguments(_:)` on each complete argument object. For a model using the SDK’s envelope, call `preview.validateResponse(_:)` with a complete response like the following.

<!-- watch[agents.sdk] -->
```json
{"text":"","tool_calls":[{"name":"duration","arguments":{}}]}
```

## Review code in a selected folder

<!-- watch[agents.sdk] -->
```swift
import Foundation
import VaporAgents

func propose(
    in workspace: LocalCodingWorkspace, question: String
) async throws -> [LocalCodingProposal] {
    let reply = try await workspace.run(
        question, client: AgentClient(), mode: .propose, maxFiles: 2
    )
    return reply.proposals
}
```

Create `LocalCodingWorkspace(root:)` once for a project folder selected by the person. Keep the actor alive while proposals or undo are available. Start with `.readOnly`. Use `.chatOnly` for a retry without file access. Choose `.propose` after the person asks for edits. No mode exposes a shell, build command, or network tool.

The workspace can read an explicitly named relative source file or look up a symbol before asking the model. When a one-file proposal has malformed syntax, the workspace asks for one correction on the same local model using the original file and question. It discards the malformed output. A stale file or a failed content check requires a new request. For other questions it offers `list_files`, `read_file`, and `find_text`. The edit mode adds `propose_edit`. Observe reads and searches with `onActivity`. Requests use the local backend and the latest four supplied `LocalCodingExchange` values. Each run has at most five generations of 1,024 tokens, ten tool calls, and 24 KiB of source observations. A search examines at most 128 entries through four levels of subfolders and returns up to 16 matching lines.

Select a narrow, trusted local folder. Avoid projects with sensitive data. The [file policy](../swift/VaporAgents/WorkspaceFiles.swift) filters hidden entries, known sensitive names, links, special files, and unsupported extensions. It cannot identify every secret in source code. Source files must be resident UTF-8 text on a local volume, at most 16 KiB each. The workspace checks the original folder identity. It cannot prevent another process from moving a directory during a filesystem operation.

Each edit replaces one exact, unique span in a file read during this run. The default limit is one file. Set `maxFiles` up to four for related edits. The workspace rejects duplicate targets, empty files, conflict markers, and malformed JSON edits. To run a local parser, supply a side-effect-free `validate` closure when constructing the workspace. Throw to reject an edit or return short notes. These checks do not compile or run the project.

Show each proposal’s `path`, `diff`, and `validation`. Make the full `before` and `after` available. Only after approval, call `try await workspace.apply(proposal.id)` for that file. Decline one with `await workspace.discard(proposal.id)` or all with `await workspace.discard()`. Starting a new run invalidates pending proposals. Cancel an in-flight request when changing projects.

Applying an edit rechecks the file’s identity and bytes, stages the replacement in the same directory, and swaps it atomically. Each file has its own approval and outcome. A failed apply consumes that proposal. Other proposals stay pending. A stale file requires a fresh review. `undoPaths.last` identifies the latest of up to 16 session changes. Call `try await workspace.undo()` to restore an edited file if unchanged. If another writer has edited that file, undo refuses to overwrite it. `discardUndo()` forgets the last record without writing.

If you receive `LocalCodingError.recoveryNeeded`, the final state is uncertain. Stop automatic retries. Inspect the destination and any hidden `.vapor-edit-` copy in the folder. Keep both copies until the person has checked their contents.

### Answer a question after Apply or Undo

<!-- watch[agents.sdk] -->
After saving or restoring a file, read the `LocalCodingAction` in `workspace.lastAction`. Show its `path` and `isUndo` state. Offer a follow-up about that file. Pass the displayed action only when the person chooses that follow-up.

```swift
import VaporAgents

func checkFile(
    _ question: String, after action: LocalCodingAction,
    in workspace: LocalCodingWorkspace, client: AgentClient
) async throws -> String {
    let reply = try await workspace.run(
        question, client: client, following: action, mode: .readOnly
    )
    return reply.answer
}
```

The workspace accepts only its latest action. It reads the file again and checks its identity and bytes before and after asking the local model. The prompt puts earlier exchanges before the current source and question. If the file changed, show `LocalCodingError.staleFile` and ask the person to select the current file. Check the model’s explanation against the source. The host verifies the saved bytes without running the code or its tests.

The next turn consumes the action, even if the person cancels. An explicit file or symbol takes precedence. Omit `following` to start another topic. In `.chatOnly`, the workspace ignores the action and reads no files. A new Apply or Undo attempt, `discard()`, and `discardUndo()` also clear the previous action. Use `undoEntries.last` to show which change Undo would reverse.

### Propose a new file

<!-- watch[agents.sdk] -->
Keep **New file** separate from suggesting edits. Before calling `proposeNewFile`, ask the person to choose a relative path in an existing folder and describe the contents. The model receives only the instruction and file type. It cannot choose the destination or inspect the project during this request.

```swift
import VaporAgents

func draftConstant(
    in workspace: LocalCodingWorkspace, client: AgentClient
) async throws -> LocalCodingProposal {
    try await workspace.proposeNewFile(
        at: "Sources/Duration.swift",
        instruction: "Declare one Swift constant named secondsPerMinute with the integer value 60. Nothing else.",
        client: client
    )
}
```

The path can use up to 1,024 UTF-8 bytes and 16 existing directory levels. Each name can use up to 255 bytes. The same [file policy](../swift/VaporAgents/WorkspaceFiles.swift) applies to every component. The instruction has a 4,096-byte limit. One local request allows up to 1,024 generated tokens. The backend should return one JSON object with a single `content` string containing the full UTF-8 file, up to 16 KiB. The workspace applies its text and JSON checks and calls the host validator.

For `proposal.kind == .created`, show the relative `path`, the complete `after` text, and `validation`. The preview creates no placeholder. Call `apply(proposal.id)` only after approval or `discard(proposal.id)` to decline. An existing destination raises `fileExists`. If the folder changes or another writer takes the name during review, request a new proposal. An exclusive save cannot overwrite an existing entry.

When `undoEntries.last?.kind == .created`, show the path and ask whether to remove that file. Only after confirmation, call `try await workspace.undoCreatedFile(entry.id)` with that entry’s ID. Calling `undo()` alone returns `confirmRemoval`. A changed file stays in place. Successful removal clears `lastAction`, so a follow-up cannot reread the deleted text.

## Host an offline model

Implement [LocalAgentBackend](../swift/VaporAgents/Agent.swift) in the process managing weights. Return a model status without network access. Download only during explicit `prepare(progress:)` and report progress from zero through one. Check cancellation in both setup and generation. Validate each `LocalAgentPrompt` before loading the model. Stream text with `onText` and return the concatenated result.

For a backend supporting native function calls, `prompt.nativeSystem` supplies system instructions without JSON formatting directions when the request includes tools. Decode `messages` and `tools` from `prompt.user`, disable automatic tool execution, and translate the model’s proposals into the envelope above. Reject malformed or incomplete native calls. A backend using text output can use `prompt.system` and `prompt.user` directly.

Some models follow a short JSON example more reliably than native tool calls. Compare both on representative requests. Use `try client.preview(data, using: .local, localToolFormat: .structuredText)` to require text output. You can also pass `localToolFormat: .structuredText` to `run` for the whole local loop. The backend receives the same messages and tool definitions with `nativeSystem` set to `nil`. The same schema checks apply. Hosted requests accept only the default `.automatic`.

Initialize `AgentClient(local: backend)` to use an in-process model. The default socket is reserved for the signed Vapor for Mac service. Keep an app-owned backend private to its own app. Check the [client](../swift/VaporAgents/Client.swift), [server](../swift/VaporAgents/LocalAgentServer.swift), and [hosted command](../crates/vapor/src/command/agent.rs) for protocol 1 behavior.
