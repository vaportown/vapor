# Add a local agent to a Swift app

Give an editor a `duration` tool and ask, “How long is the clip?” The app reads the duration and returns `9`. The agent can answer without opening the video. Run the two-turn example on macOS 14 or later with Xcode 16 or later selected. If `xcode-select -p` points to Command Line Tools, run `export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` in this shell to use Xcode and its Swift Testing framework.

<!-- watch[agents.sdk] -->
```bash
git clone --filter=blob:none --no-checkout https://github.com/vaportown/vapor.git &&
cd vapor && git switch --detach ffba75fe7df152826fd72ed3dee970355d8f922f &&
swift run agent-example demo
```

```text
The app read the sample clip’s duration.
The clip lasts 9 seconds.
```

The [example](../swift/AgentExample/AgentExample.swift) uses a scripted model and a sample duration. You can try it without signing in, downloading a model, or opening a video. Run each `agent-example` command from this checkout. To [add the library to your app](#set-up-by-hand), you can skip the clone.

<!-- watch[agents.sdk] -->
Once you have the checkout, you can repeat the scripted examples offline. Run `printf 'prepare\n' | swift run agent-example verify demo` to test a simulated model. To preview a hosted request without sending it, run `swift run agent-example clip codex </dev/null`. Expect “Canceled before sending this request.” after the preview.

<!-- claim[agents.sdk] -->
VaporAgents gives Swift apps one interface for on-device requests, Claude Code, Codex, and Antigravity. The app chooses a destination for each request. A missing model, failed sign-in, or usage limit ends the attempt. Hosted requests require approval for that provider and the normalized request, including any tool results.

## Choose where the answer runs

| If the app needs to… | Start with… |
| --- | --- |
| Answer about a clip while offline | `AgentClient()` and the shared model in Vapor for Mac. Set up and test the model while online. |
| Ship its own weights or manage its own memory budget | `AgentClient(local: backend)` with an app-owned [MLX Swift](https://github.com/ml-explore/mlx-swift-lm) runtime. For a system-managed model, check [Apple Foundation Models](https://developer.apple.com/documentation/foundationmodels) availability on each device. |
| Send a question to a signed-in client | Choose `.claude`, `.codex`, or `.agy`. Show the request and confirm each transfer. The client needs a network connection and uses its own subscription. |
| Let a provider manage project access and a continuing session | [Start a Vapor session](../README.md#start-a-session) in the project. That client manages its own tools and history. |

For the duration example, the app can send the question, tool definition, and answer. The app can also skip the model and show `9 seconds` directly when it already knows what to look up.

## Add the package

<!-- claim[agents.sdk] -->
The [Swift 6 package](../Package.swift) at [`v0.7.77`](https://github.com/vaportown/vapor/commit/ffba75fe7df152826fd72ed3dee970355d8f922f) includes [`AgentSetup`](../swift/VaporAgents/Setup.swift), tools, and file review. It also supports [questions after Apply or Undo](agent-api.md#answer-a-question-after-apply-or-undo) and [new files](agent-api.md#propose-a-new-file). The library uses protocol 1. The [Vapor CLI](https://github.com/vaportown/vapor/releases), Vapor for Mac, and model files install separately.

### Ask your agent

<!-- watch[agents.sdk] -->
```text
Add VaporAgents from https://github.com/vaportown/vapor.git to my macOS app.
Pin revision ffba75fe7df152826fd72ed3dee970355d8f922f in Package.swift.
Link the VaporAgents product to my app target and verify Package.resolved.
Start with the two-turn duration example and a synthetic clip. Use local
inference by default. Keep the picker offline. Ask before starting the
helper or testing a reply. Discard results if I change providers. Offer
only the app's duration tool. Test cancellation, missing weights, an
unknown tool, and an edited request after consent. Do not download weights,
send a prompt to a provider, or change a project without asking me.
```

### Set up by hand

<!-- watch[agents.sdk] -->
If your app has a `Package.swift`, copy the `.package` entry below into its dependencies. Add the `.product` entry to your app target’s dependencies. Run `swift build` and check that `Package.resolved` lists the same revision for `vapor`.

To try the library in a new command-line app, save this `Package.swift` in an empty folder outside the Vapor checkout.

<!-- watch[agents.sdk] -->
```swift
// swift-tools-version: 6.0
import PackageDescription
let package = Package(
    name: "ClipCheck",
    platforms: [.macOS(.v14)],
    dependencies: [
        .package(
            url: "https://github.com/vaportown/vapor.git",
            revision: "ffba75fe7df152826fd72ed3dee970355d8f922f"
        )
    ],
    targets: [
        .executableTarget(
            name: "ClipCheck",
            dependencies: [
                .product(name: "VaporAgents", package: "vapor")
            ]
        )
    ]
)
```

From that folder, create the app’s entry point and run it.

<!-- watch[agents.sdk] -->
```bash
mkdir Sources && cat > Sources/main.swift <<'SWIFT'
import VaporAgents
let setup: AgentSetup = AgentClient().installation()
print(setup.guidance)
SWIFT
swift run ClipCheck
```

<!-- claim[agents.sdk] -->
If `ClipCheck` finds Vapor for Mac, it suggests starting the helper. Otherwise, it suggests installing Vapor for Mac. The check looks for files without starting the helper or sending a prompt. [Test a reply](#get-ready-before-losing-connectivity) before relying on the model offline.

<!-- watch[agents.sdk] -->
For an offline build with a checkout at `../vapor`, replace the URL and revision entry with `.package(path: "../vapor")`. Test your signed app with its shipping entitlements. An app sandbox can restrict access to other apps’ sockets and executables.

## Get ready before losing connectivity

<!-- watch[agents.sdk] -->
Run this simulation from the source checkout. It uses an embedded model with scripted replies and downloads nothing.

```sh
swift run agent-example setup demo
```

1. Type `check`. The example shows the model name and download size.
2. Type `prepare`. The simulation reports progress and offers to test a reply.
3. Press Return to cancel. Expect “Canceled.” The simulated model is ready. No sample has run.
4. Run the example again. Type `check`, `prepare`, and `test` on separate lines. Expect “The model answered a sample on this Mac.”

<!-- watch[agents.sdk] -->
Run `swift run agent-example setup` to list local installations. The picker checks files without connecting to a service. For the shared model, run `swift run agent-example setup local` in an interactive terminal. Type `start` to check the helper, then `test` when offered. If a download or repair is needed, the example prints the setup link. Open it in Vapor and approve the download there.

For a hosted client, try `swift run agent-example setup claude`, replacing `claude` with `codex` or `agy` as needed. Type `check` to ask the Vapor CLI about the selected client without sending a prompt.

To handle changes of selection, [cancel a pending check and discard a late result](agent-api.md#discard-a-late-result).

For a real offline request, use an Apple silicon Mac and a signed [Vapor for Mac](https://github.com/vaportown/vapor-mac/releases) build that offers **On this Mac**. Open your app from Applications or run the example in a regular terminal. An app started inside a Vapor session cannot start or use the shared model service. The scripted demo uses its own in-process backend.

<!-- watch[agents.sdk] -->
1. Start with **On this Mac**. Use `client.isInstalled(.local)` to check for Vapor. A closed helper can report `vaporUnavailable` when you ask for runtime status.
2. When the person selects the local model, call `try await client.startLocal()`. A compatible, signed Vapor for Mac can start in the background. Show the returned model name, byte count, and readiness. If the app is missing or its protocol differs, update Vapor for Mac and retry.
3. For a missing or damaged model, offer **Set up in Vapor**. Open `AgentClient.localSetupURL` only after a click. The link carries no text or file paths. The person chooses whether to download in Vapor. Return to the app and check status again.
4. Run `try await client.verifyLocal()`. This loads the model if needed and checks for a visible answer without tool calls. Then test an actual edit with networking turned off. Repeat after an app restart to catch missing files.

Try these checks without opening your project.

```bash
swift run agent-example verify
swift run agent-example ask local
swift run agent-example clip local
```

`verify` reports the model size and checks a short reply. `ask local` requests a title for a description of rain on a lake. `clip local` asks the model to use the duration tool. The example rejects a guessed answer if the app never read the duration. If a step fails, keep the local selection, show **Retry**, and keep manual editing available. [Readiness and recovery](agent-api.md#readiness-and-recovery) lists the states.

### Check an embedded model’s answer

<!-- watch[agents.sdk] -->
The `v0.7.77` pin above predates this helper. Use a local checkout containing the [new method](../swift/VaporAgents/Client.swift). Once a release includes it, pin that release’s commit in your package.

<!-- claim[agents.sdk] -->
If your app loads its own weights, for example from a GGUF file, ask for a short answer without offering tools. Pass the complete reply to `AgentClient.isUsableSampleReply(text)`. This runs the same text check as `verifyLocal()` without starting a service or requiring a Vapor installation.

<!-- claim[agents.sdk] -->
The check looks for visible content after a reasoning prefix. For output wrapped in `<start_of_turn>` and `<end_of_turn>`, it accepts one complete model or assistant turn. A role name alone or an echoed user turn fails. It rejects empty answers, common tool syntax, JSON objects and arrays, and replies over 128 KiB. A pass cannot establish accuracy or authorize an action. Keep the reply untrusted.

## Give the model one app action

<!-- watch[agents.sdk] -->
```swift
import VaporAgents

private actor DurationRead {
    private(set) var seconds: Int?

    func read(_ value: Int) -> String {
        seconds = value
        return String(value)
    }
}

func describeClip(seconds: Int, client: AgentClient) async throws -> String {
    let reading = DurationRead()
    let duration = try AgentTool(
        name: "duration", description: "Read the selected clip duration in seconds."
    )
    _ = try await client.run(
        "How long is the clip?",
        instructions: "Call duration once. Then answer in seconds without another call.",
        tools: [duration], localToolFormat: .structuredText, maxTurns: 2
    ) { calls in
        guard calls.count == 1, calls.first?.name == "duration" else {
            throw AgentError.invalidResponse
        }
        return [await reading.read(seconds)]
    }
    guard let measured = await reading.seconds else { throw AgentError.invalidResponse }
    return "The clip lasts \(measured) seconds."
}
```

<!-- claim[agents.sdk] -->
The app captures a value from its selection. It allows one tool call and one follow-up answer. A guess without a call fails, even if the model guesses correctly. The app formats the duration it actually read, so the model cannot change the displayed value.

For a change such as trimming a clip, validate the range against the current selection, display a preview, and wait for approval before writing. Keep undo information. Treat tool results, transcript text, and model output as untrusted data.

## Offer a hosted request

Install the [Vapor CLI and service](../README.md#quickstart) and sign in to the selected client. Check `vapor --version` in a regular terminal. The hosted examples need CLI 0.7.72 or later. For an older installation, [update Vapor](../README.md#update) and retry.

Run `swift run agent-example status` to check for an eligible sign-in without sending a prompt. A wrapped agent session cannot issue requests for the person. The provider can reject the next request if its credentials, settings, or available usage have changed.

<!-- watch[agents.sdk] -->
Choose one provider and start with `ask`. The three `ask` commands preview the same synthetic request for a title. Press Return to cancel before the CLI starts. To use the selected subscription, review the full request in the terminal and type `send`. Redirected input or output cancels the request.

| Provider | One question | Question with a tool |
| --- | --- | --- |
| Claude Code | `swift run agent-example ask claude` | `swift run agent-example clip claude` |
| Codex | `swift run agent-example ask codex` | `swift run agent-example clip codex` |
| Antigravity | `swift run agent-example ask agy` | `swift run agent-example clip agy` |

The `clip` example permits up to two requests. The first preview contains the question, instructions, and duration tool. If the provider asks for the duration, the app reads the sample value. Check the second preview for a `tool` message containing `9`. Press Return to keep that result on the Mac. The provider has already received the first request. Approving the second can use additional subscription capacity.

<!-- watch[agents.sdk] -->
```swift
import VaporAgents

func title(
    _ question: String, client: AgentClient,
    approve: @MainActor @Sendable (AgentProvider, String) async -> Bool
) async throws -> String? {
    let preview = try client.preview(text: question, using: .codex)
    guard await approve(preview.provider, preview.text) else { return nil }
    return try await client.complete(preview, consentID: preview.id).text
}
```

Display the provider name and the complete `preview.text` without truncation. The app decides which text to include. Omit project paths, media, credentials, and unrelated history. Approval applies to the request the person saw. If the text or provider changes, make a new preview and ask again. For a tool loop, use `run` with a `review` callback before each outgoing request.

Vapor runs the selected client in a temporary working directory. The provider receives the prompt, tool definitions, and any results included in that turn. Its client can add instructions, configuration, and sign-in metadata. Provider storage, usage limits, and charges apply. [Read the transport and trust boundary](agent-api.md#where-the-data-goes) before enabling hosted use.

## Review and undo an offline code change

<!-- watch[agents.sdk] -->
Run `swift run agent-example review demo`. The example creates a temporary Swift file with an incorrect conversion from minutes to seconds. It accepts only the expected one-line fix. Check the diff, then press Return to discard the proposal.

```diff
- 2      return minutes * 16
+ 2      return minutes * 60
```

Run it again and type `apply`. The example checks the written bytes, calls `undo()`, and checks the original bytes. Then it asks about the multiplier. You should see a second read of `Sources/Harbor.swift` and the answer `16`. The example removes the sample folder when it finishes.

Run `swift run agent-example review local` to try the same edit and follow-up with the installed model. Neither command opens your project or runs the generated code.

In your app, start with a folder the person selects and use `.readOnly` for questions. For changes, show the whole proposal and its validation notes. Approve each file separately. If the file changed during review, discard the stale proposal and ask for a new one. [See the workspace limits and recovery steps](agent-api.md#review-code-in-a-selected-folder).

## Review a new file

<!-- watch[agents.sdk] -->
Run `swift run agent-example create demo`. The example chooses `Duration.swift` in a private folder. Read the complete proposed file. Press Return to decline, or type `create` to save. To undo the creation, check the path and type `remove`. The example removes the temporary folder when it exits.

Use `swift run agent-example create local` to try the same request with the installed model. In your app, ask the person to choose the destination before generating text. [See the new file API](agent-api.md#propose-a-new-file) for validation, approval, and recovery.

## Test the failure paths

Run `swift test` in the Vapor checkout. [Request tests](../swift/VaporAgentsTests/RequestTests.swift) reject malformed objects and changed approvals. [Transport tests](../swift/VaporAgentsTests/LocalTests.swift) cover an untrusted local service and cancellation. [Workspace tests](../swift/VaporAgentsTests/WorkspaceTests.swift) check review, apply, undo, and external changes. They use synthetic data. They cannot confirm the quality of an installed model or the status of a provider sign-in.

Continue with the [Swift API reference](agent-api.md) for supported tool parameters, local code review, and request limits.
