# Add a local agent to a Swift app

Give an editor a `duration` tool and ask, “How long is the clip?” The app reads the duration and returns `9`. The agent can answer without opening the video. Run the two-turn example on macOS 14 or later with Xcode 16 or later selected.

<!-- watch[agents.sdk] -->
```bash
git clone --depth 1 https://github.com/vaportown/vapor.git
cd vapor
swift run agent-example demo
```

```text
The app read the sample clip’s duration.
The clip lasts 9 seconds.
```

The [example](../swift/AgentExample/AgentExample.swift) uses a scripted model and a sample duration. You can try it without signing in, downloading a model, or opening a video. Run the commands in this guide from the checkout above. [Vapor 0.7.72](https://github.com/vaportown/vapor/releases/tag/v0.7.72) includes the library for setup, tools, and file review. The follow-up after Undo and the new file example use newer APIs in this checkout.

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

The [manifest](../Package.swift) builds the `VaporAgents` library with Swift 6. The source in this repository targets protocol 1. The [release page](https://github.com/vaportown/vapor/releases) lists published CLI builds. A source checkout does not install the CLI, Vapor for Mac, or any model.

### Ask your agent

```text
Add VaporAgents to my macOS app. Pin the Swift package to a reviewed commit.
Start with the two-turn duration example and a synthetic clip. Use local
inference by default. Show setup and an offline verification step. Offer
only the app's duration tool. Test cancellation, missing weights, an
unknown tool, and an edited request after consent. Do not download weights,
send a prompt to a provider, or change a project without asking me.
```

### Set up by hand

1. Add the package to the app’s `dependencies` array.

   ```swift
   .package(url: "https://github.com/vaportown/vapor.git", exact: "0.7.72")
   ```

2. Add `.product(name: "VaporAgents", package: "vapor")` to the app target’s dependencies.
3. Run `swift build` from the app repository. Check that `Package.resolved` pins `vapor` to [`6d6632e7a897be0adf90b5b1ad523861f3c84a71`](https://github.com/vaportown/vapor/commit/6d6632e7a897be0adf90b5b1ad523861f3c84a71).
4. Test the signed app with its shipping entitlements. An app sandbox can restrict access to other apps’ sockets and executables.

For questions after Apply or Undo and for new files, pin a reviewed revision that includes [`LocalCodingAction`](../swift/VaporAgents/LocalCoding.swift) and [`proposeNewFile`](../swift/VaporAgents/LocalCodingWorkspace.swift). Run `git rev-parse HEAD` in that Vapor checkout. In step 1, replace `exact: "0.7.72"` with `revision: "<full commit hash>"` using that result. In step 3, verify that `Package.resolved` records the same revision.

## Get ready before losing connectivity

<!-- watch[agents.sdk] -->
Try `swift run agent-example verify demo` before installing a model. Press Return to cancel. Run it again and type `prepare` to see progress and a verification reply. The sample calls `prepare(progress:)` on a scripted backend it owns. Only the app managing the model can download its files.

For a real offline request, use an Apple silicon Mac and a signed [Vapor for Mac](https://github.com/vaportown/vapor-mac/releases) build that offers **On this Mac**. Open your app from Applications or run the example in a regular terminal. An app started inside a Vapor session cannot start or use the shared model service. The scripted demo uses its own in-process backend.

<!-- watch[agents.sdk] -->
1. Start with **On this Mac**. Call `await client.status(.local)` for the current state without launching a process. A closed service can look unavailable.
2. When the person selects the local model, call `try await client.startLocal()`. A compatible, signed Vapor for Mac can start in the background. Show the returned model name, byte count, and readiness. If the app is missing or its protocol differs, update Vapor for Mac and retry.
3. For a missing or damaged model, offer **Set up in Vapor**. Open `AgentClient.localSetupURL` only after a click. The link carries no text or file paths. The person chooses whether to download in Vapor. Return to the app and check status again.
4. Run `try await client.verifyLocal()`. This loads the model and checks that it returns a nonempty answer to a short sample. Then test an actual edit with networking turned off. Repeat after an app restart to catch missing files.

Try these checks without opening your project.

```bash
swift run agent-example verify
swift run agent-example ask local
swift run agent-example clip local
```

`verify` reports the model size and checks a short reply. `ask local` requests a title for a description of rain on a lake. `clip local` asks the model to use the duration tool. The example rejects a guessed answer if the app never read the duration. If a step fails, keep the local selection, show **Retry**, and keep manual editing available. [Readiness and recovery](agent-api.md#readiness-and-recovery) lists the states.

## Give the model one app action

<!-- watch[agents.sdk] -->
```swift
import VaporAgents

func describeClip(seconds: Int, client: AgentClient) async throws -> String {
    let duration = try AgentTool(
        name: "duration", description: "Read the selected clip duration in seconds."
    )
    let reply = try await client.run("How long is the clip?", tools: [duration]) { calls in
        guard calls.count == 1, calls.first?.name == "duration" else {
            throw AgentError.invalidResponse
        }
        return [String(seconds)]
    }
    return reply.text
}
```

The app captures a value from its selection. It controls the tool implementation, checks the call count, and returns one result for each call. For a change such as trimming a clip, validate the range against the current selection, display a preview, and wait for approval before writing. Keep undo information. Treat tool results, transcript text, and model output as untrusted data.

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
