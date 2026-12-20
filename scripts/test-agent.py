# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Run the app protocol against a private daemon and three scripted clients."""
import argparse
import contextlib
import json
import os
from pathlib import Path
import platform
import re
import runpy
import select
import struct
import subprocess
import sys
import tempfile
import time

HOST = runpy.run_path(str(Path(__file__).with_name("test-session-approval.py")))

CLIENT = r'''
import json, os, pathlib, sys, time

home = pathlib.Path(os.environ["HOME"])
provider = pathlib.Path(__file__).name
args = sys.argv[1:]
assert "private message" not in " ".join(args)
assert pathlib.Path.cwd().name == "work"
assert not any(pathlib.Path.cwd().iterdir())
assert not any(key in os.environ for key in ("ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY"))
prompt = sys.stdin.read()
assert "private message" in prompt
assert not os.isatty(0)
if provider == "claude":
    assert "--tools" in args and args[args.index("--tools") + 1] == ""
    assert "--strict-mcp-config" in args
    assert "--no-session-persistence" in args
elif provider == "codex":
    assert args[0] == "exec" and "--ephemeral" in args and "read-only" in args
    assert "--ignore-user-config" in args and "shell_tool" in args
    assert "web_search" not in args
    assert "mcp_servers={}" in args and 'web_search="disabled"' in args
else:
    assert "--sandbox" in args and "--no-server" in args
    assert json.loads(prompt)["event"] == "user"
    assert "command(*)" in json.loads(args[args.index("--settings")+1])["permissions"]["deny"]
with (home / "calls").open("a") as output:
    print(provider, file=output)
answer = provider
if "about a clip" in prompt:
    if "SAMPLE_RESULT_9" in prompt:
        answer = json.dumps(dict(text=provider + " received 9", tool_calls=[]))
    else:
        answer = json.dumps(dict(text="", tool_calls=[dict(name="duration", arguments={})]))
if "interrupt" in prompt:
    (home / "pid").write_text(str(os.getpid()))
    time.sleep(20)
elif "malformed" in prompt:
    print('{"type":"result","is_error":true,"result":"bad input"}')
elif provider == "claude":
    print(json.dumps(dict(type="result", subtype="success", num_turns=1, is_error=False, result=answer)))
elif provider == "codex":
    print(json.dumps(dict(type="item.completed",item=dict(type="agent_message",text=answer))))
    print('{"type":"turn.completed"}')
else:
    print(json.dumps(dict(event="result",result=dict(status="SUCCESS",num_turns=1,response=answer))))
'''


def read(stream):
    deadline = time.monotonic() + 8

    def take(size):
        data = bytearray()
        while len(data) < size:
            remaining = deadline - time.monotonic()
            assert remaining > 0 and select.select([stream], [], [], remaining)[0], "app reply timed out"
            part = os.read(stream.fileno(), size - len(data))
            assert part, "app reply ended early"
            data.extend(part)
        return data

    size, = struct.unpack(">I", take(4))
    assert 0 < size <= 800 * 1024
    return json.loads(take(size))


def send(stream, user):
    prompt = dict(system="Name the provider", user="private message " + user, maxTokens=32, temperature=0.2)
    data = json.dumps(dict(version=1, prompt=prompt)).encode()
    stream.write(struct.pack(">I", len(data)) + data)
    stream.flush()


def check_guide(home):
    # Compiling the declarations alone misses Swift 6 isolation errors at
    # the call site. Emit intermediate code and never run the guide.
    snippets = []
    for name in ("agents-swift.md", "agent-api.md"):
        text = (Path(__file__).resolve().parents[1] / "docs" / name).read_text()
        snippets.extend(
            block for block in re.findall(r"```swift\n(.*?)\n```", text, re.S) if "import VaporAgents" in block
        )
    assert len(snippets) >= 5, "Missing Swift guide examples"
    assert any("class AgentPicker" in snippet for snippet in snippets), "Missing cancellation example"
    source = home / "Guide.swift"
    source.write_text("\n\n".join(snippets) + """

@main
private struct ExampleApp {
    static func main() async throws {
        let client = AgentClient()
        _ = try await title("Sample", client: client) { _, _ in false }
    }
}
""")
    output = Path(options.scratch_path or ".build") / "debug"
    subprocess.run(
        ["xcrun", "swiftc", "-swift-version", "6", "-target", f"{platform.machine()}-apple-macosx14.0",
         "-parse-as-library", "-emit-sil",
         "-I", output, "-I", output / "Modules", "-o", os.devnull, source],
        timeout=60, check=True,
    )


def check_example(home):
    example = (Path(options.scratch_path or ".build") / "debug" / "agent-example").resolve(strict=True)
    sample = home / "starter"
    sample.mkdir(mode=0o700)
    # Keep a wrapped context even in CI. The executable must never use a real
    # account or contact the shared model while replaying its public examples.
    env = {"HOME": str(sample), "TMPDIR": str(sample), "VAPOR_SESSION_ID": "example-replay"}

    def run(*args, reply=""):
        result = subprocess.run([example, *args], cwd=sample, env=env, timeout=12, check=True,
                                text=True, input=reply, capture_output=True)
        return result.stdout

    assert "9 seconds" in run("demo")
    for answer, prepared, tested in [
        ("\n", False, False),
        ("check\nwrong\ntest\n", False, False),
        ("check\nprepare\n\n", True, False),
        ("check\nprepare\ntest\n", True, True),
    ]:
        result = run("setup", "demo", reply=answer)
        assert ("Type prepare" in result) == answer.startswith("check")
        assert ("100%" in result) == prepared
        assert ("Type test" in result) == prepared
        assert ("answered" in result) == tested
        assert ("Canceled." in result) == (not tested)
        assert "vapor://" not in result
    assert "100%" not in run("verify", "demo")
    setup = run("verify", "demo", reply="prepare\n")
    assert "100%" in setup and "answered" in setup
    for answer in ("\n", "apply\n"):
        review = run("review", "demo", reply=answer)
        assert "Sources/Harbor.swift" in review
        assert re.search(r"(?m)^- 2 +return minutes \* 16$", review)
        assert re.search(r"(?m)^\+ 2 +return minutes \* 60$", review)
        assert ("Applied" in review) == ("Undo" in review) == (answer == "apply\n")
        assert ("The multiplier is 16." in review) == (answer == "apply\n")
        assert review.count("Read Sources/Harbor.swift") == (2 if answer == "apply\n" else 1)
        assert not list(sample.rglob("Harbor.swift")), "The sample left a project behind"
    for answer in ("\n", "create\n\n", "create\nremove\n"):
        output = run("create", "demo", reply=answer)
        assert "let secondsPerMinute: Int = 60" in output
        assert ("Created Duration.swift" in output) == answer.startswith("create")
        assert ("Undo removed Duration.swift" in output) == ("remove" in answer)
        assert not list(sample.rglob("Duration.swift")), "The sample left a project behind"
    for provider, label in (("claude", "Claude Code"), ("codex", "Codex"), ("agy", "Antigravity")):
        for mode in ("ask", "clip"):
            # Neither EOF nor a piped word may approve a hosted request.
            output = run(mode, provider, reply="" if mode == "ask" else "send\n")
            assert label in output and "Canceled before sending this request." in output
            preview, = [json.loads(line) for line in output.splitlines() if line.startswith("{")]
            roles = ["system", "user"] if mode == "clip" else ["user"]
            assert [m["role"] for m in preview["messages"]] == roles
            assert [t["function"]["name"] for t in preview.get("tools", [])] == (
                ["duration"] if mode == "clip" else []
            )
        for operation in ("review", "create"):
            denied = subprocess.run([example, operation, provider], cwd=sample, env=env, timeout=12,
                                    stdin=subprocess.DEVNULL, text=True, capture_output=True)
            assert denied.returncode != 0 and "Harbor.swift" not in denied.stdout and "Duration.swift" not in denied.stdout
    print("The example exercised setup, cancellation, provider previews, file review, and undo.")


def replay(vapor, home, env, account, _frame, request, _running, _person):
    assert env["VAPOR_DAEMON_URL"] == "unix://" + str(home / "host.sock")

    @contextlib.contextmanager
    def start(name, **changes):
        child = subprocess.Popen([vapor, "agent", name, "--stdio"], cwd=home,
                                 env=dict(env, **changes), stdin=subprocess.PIPE,
                                 stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        try:
            yield child
            child.stdin.close()
            assert child.wait(timeout=5) == 0
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=3)
            child.stdout.close()
            child.stdin.close()
        assert not request("/v1/snapshot")[1]["leases"]

    for name in ["claude", "codex", "agy"]:
        shim = home / "bin" / name
        shim.write_text("#!" + sys.executable + "\n" + CLIENT)
        shim.chmod(0o700)
        provider = "antigravity" if name == "agy" else name
        fixture = dict(account, id=f"{provider}:fixture", provider=provider)
        if name == "agy":
            fixture["pinned_host"] = "local"
        assert request("/v1/accounts", fixture)[0] // 100 == 2

    # spec[verify harness.slot.exclusive-switching]
    # Two local names point to one login. The legacy name sorts first and
    # uses a different spelling of the local host than the active slot.
    installation = request("/v2/meta")[1]["host"]
    active = dict(account, id="antigravity:work", provider="antigravity",
                  host_id=installation, pinned_host=installation,
                  facets={"vapor-exclusive-slot": {"state": "active"}})
    assert request("/v1/accounts", active)[0] // 100 == 2
    assert request("/v1/accounts/antigravity:work/hold", {"reason": "pause"})[0] // 100 == 2
    with start("agy") as child:
        hello = read(child.stdout)
        assert not hello["ready"] and hello["issue"] == "providerUnavailable", hello
    assert request("/v1/accounts/antigravity:work/unhold", {})[0] // 100 == 2

    with start("codex", VAPOR_SESSION_ID="session") as child:
        assert read(child.stdout)["ready"] is False
    with start("claude") as child:
        assert read(child.stdout)["ready"] is True
    assert not (home / "calls").exists()
    for name in ["claude", "codex", "agy"]:
        with start(name) as child:
            hello = read(child.stdout)
            assert hello["version"] == 1 and hello["provider"] == name and hello["ready"], hello
            send(child.stdin, "run")
            reply = read(child.stdout)
            assert reply == {"text": name}, (name, reply)
    with start("claude") as child:
        assert read(child.stdout)["ready"]
        send(child.stdin, "malformed")
        assert read(child.stdout) == {"issue": "invalidResponse"}
    with start("codex") as child:
        assert read(child.stdout)["ready"]
        send(child.stdin, "interrupt")
        HOST["wait_for"]((home / "pid").is_file, "provider did not start", seconds=5)
    try:
        os.kill(int((home / "pid").read_text()), 0)
    except ProcessLookupError:
        pass
    else:
        raise AssertionError("cancelled provider is running")
    assert (home / "calls").read_text().splitlines() == ["claude", "codex", "agy", "claude", "codex"]
    print("One call per approved request. Readiness, malformed replies, cancellation, and release passed.")
    if options.swift:
        # The test adapter supplies a disposable home and socket to the built
        # command. No app API accepts a home directory or endpoint override.
        adapter = home / "bin" / "vapor"
        adapter.write_text(
            f"#!{sys.executable}\nimport os, sys\n"
            f"os.execve({str(vapor)!r}, sys.argv, {env!r})\n"
        )
        adapter.chmod(0o700)
        # -j limits compilation only. Starting every fixture at once can
        # starve socket greetings on a small runner. Keep the real deadlines
        # and exercise concurrent clients explicitly inside the socket tests.
        command = ["swift", "test", "--no-parallel"]
        if options.scratch_path:
            command.extend(["--scratch-path", options.scratch_path])
        if options.jobs:
            command.extend(["-j", options.jobs])
        subprocess.run(command, check=True, timeout=180,
                       env=dict(os.environ, VAPOR_AGENT_TEST_BIN=str(home / "bin")))
        check_guide(home)
        check_example(home)
        assert (home / "calls").read_text().splitlines()[5:] == ["claude"] * 2 + ["codex"] * 2 + ["agy"] * 2
        assert not request("/v1/snapshot")[1]["leases"]
        print("The Swift app completed a two-turn tool call on each provider.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binaries", type=Path, default=Path("target/debug"))
    parser.add_argument("--swift", action="store_true", help="Run Swift tests against the disposable daemon")
    parser.add_argument("--scratch-path")
    parser.add_argument("--jobs")
    options = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="agent-", dir="/tmp") as folder:
        HOST["exercise"](options.binaries.resolve(), Path(folder).resolve(), None, False, steering=replay)
