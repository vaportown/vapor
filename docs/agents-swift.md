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

The [example](../swift/AgentExample/AgentExample.swift) uses a scripted model and a sample duration. You can try it without signing in, a model download, or a video. Run `swift run agent-example ask codex` and press Return at the prompt to exercise cancellation. The example exits before it starts Vapor.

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

1. From the cloned repository, run `git rev-parse HEAD` and review that revision. Add this entry to the app package’s `dependencies` array, replacing the revision with the full commit ID.

   ```swift
   .package(url: "https://github.com/vaportown/vapor.git", revision: "<reviewed-commit>")
   ```

2. Add `.product(name: "VaporAgents", package: "vapor")` to the app target’s dependencies. Run `swift build` from the app repository. Check the resolved commit in `Package.resolved`.
3. Test the integration from a macOS process that can reach the local service. An app sandbox can restrict access to other apps’ sockets and executables. Test the signed app with its shipping entitlements.

## Get ready before losing connectivity

Open the app from Applications or run the example in a regular terminal. An app started inside a Vapor session cannot start or use the shared model service. The scripted demo uses its own in-process backend.

<!-- watch[agents.sdk] -->
1. Start with **On this Mac**. Call `await client.status(.local)` for the current state without launching a process. A closed service can look unavailable.
2. When the person selects the local model, call `try await client.startLocal()`. A compatible, signed Vapor for Mac can start in the background. Show the returned model name, byte count, and readiness. If the app is missing or its protocol differs, update Vapor for Mac and retry.
3. For a missing or damaged model, offer **Set up in Vapor**. Open `AgentClient.localSetupURL` only after a click. The link carries no text or file paths. The person chooses whether to download in Vapor. Return to the app and check status again.
4. Run `try await client.verifyLocal()`. This loads the model and checks that it returns a nonempty answer to a short sample. Then test an actual edit with networking turned off. Repeat after an app restart to catch missing files.

From this checkout you can run both checks without opening your project.

```bash
swift run agent-example verify
swift run agent-example ask local
```

`verify` reports that the installed model answered. `ask local` requests a title for a short description of rain on a lake. If a step fails, keep the local selection and show the error with **Retry**. Keep manual editing available. [Readiness and recovery](agent-api.md#readiness-and-recovery) lists the states.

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

Install the [Vapor CLI and service](../README.md#quickstart) and sign in to the selected client. Run `swift run agent-example status` from a regular terminal. A wrapped agent session cannot issue requests for the person. Status checks for an eligible sign-in. The provider can reject the next request if its credentials, settings, or available usage have changed.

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

## Test the failure paths

Run `swift test` in the Vapor checkout. [Request tests](../swift/VaporAgentsTests/RequestTests.swift) reject malformed objects and changed approvals. [Transport tests](../swift/VaporAgentsTests/LocalTests.swift) cover an untrusted local service and cancellation. [Workspace tests](../swift/VaporAgentsTests/WorkspaceTests.swift) check review, apply, undo, and external changes. They use synthetic data. They cannot confirm the quality of an installed model or the status of a provider sign-in.

Continue with the [Swift API reference](agent-api.md) for supported tool parameters, local code review, and request limits.
