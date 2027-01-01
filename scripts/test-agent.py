# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Run the app protocol against a private daemon and three scripted clients."""
import argparse
import contextlib
import json
import os
from pathlib import Path
import http.client
import socket
import select
import struct
import subprocess
import sys
import tempfile
import time

CLIENT = r'''
import json, os, pathlib, sys, time

home = pathlib.Path(os.environ["HOME"])
provider = pathlib.Path(__file__).name
args = sys.argv[1:]
if provider == "codex" and args == ["--version"]:
    print("codex-cli 0.181.0")
    sys.exit(0)
if provider == "codex" and args[-2:] == ["features", "list"]:
    sys.exit(0)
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
    # The adapter sets two global preferences before the exec subcommand.
    assert args[:args.index("exec")] == ["-c", "check_for_update_on_startup=false",
                                         "-c", "notice.hide_rate_limit_model_nudge=true"]
    assert "--ephemeral" in args and args[args.index("--sandbox") + 1] == "read-only"
    assert "--ignore-user-config" in args and "shell_tool" in args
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


def replay(vapor, home, env, account, request):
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

    # [usage.order]
    # Two local names point to one login. The legacy name sorts first and
    # uses a different spelling of the local host than the active slot.
    installation = request("/v2/meta")[1]["host"]
    active = dict(account, id="antigravity:work", provider="antigravity",
                  host_id=installation, pinned_host=installation,
                  facets={"vapor-exclusive-slot": {"state": "active"}})
    assert request("/v1/accounts", dict(active, readiness="signed_out"))[0] // 100 == 2
    # The retired route can return 404 as soon as it reads the headers.
    # Send an empty POST so a second write cannot race the closed socket.
    assert request("/v1/accounts/antigravity:work/hold", method="POST")[0] == 404
    with start("agy") as child:
        hello = read(child.stdout)
        assert not hello["ready"] and hello["issue"] == "providerUnavailable", hello
    assert request("/v1/accounts", active)[0] // 100 == 2

    assert subprocess.run([vapor, "agent", "setup"], env=dict(env, VAPOR_SESSION_ID="session"),
                          capture_output=True, timeout=5).returncode != 0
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
        wait_for((home / "pid").is_file, "provider did not start", seconds=5)
    try:
        os.kill(int((home / "pid").read_text()), 0)
    except ProcessLookupError:
        pass
    else:
        raise AssertionError("cancelled provider is running")
    assert (home / "calls").read_text().splitlines() == ["claude", "codex", "agy", "claude", "codex"]
    print("One call per approved request. Readiness, malformed replies, cancellation, and release passed.")


def wait_for(ready, reason, seconds=10):
    deadline = time.monotonic() + seconds
    while not ready():
        assert time.monotonic() < deadline, reason
        time.sleep(0.02)


def exercise(binaries, home):
    (home / "bin").mkdir()
    profile = home / "fixture"
    profile.mkdir()
    endpoint = home / "host.sock"
    env = dict(HOME=str(home), TMPDIR=str(home), PATH=f"{home}/bin:/usr/bin:/bin",
               VAPOR_DAEMON_URL=f"unix://{endpoint}", VAPOR_DISABLE_UPDATES="1",
               LANG="en_US.UTF-8", DO_NOT_TRACK="1")
    account = dict(label="Fixture", config_dir=str(profile), readiness="ready",
                   active_sessions=0, active_frontier_sessions=0, supports_images=True)

    class Local(http.client.HTTPConnection):
        def connect(self):
            self.sock = socket.socket(socket.AF_UNIX)
            self.sock.settimeout(self.timeout)
            self.sock.connect(str(endpoint))

    def request(path, body=None, *, method=None, timeout=5):
        with contextlib.closing(Local("localhost", timeout=timeout)) as connection:
            # Only this disposable daemon and its synthetic logins exist in home.
            headers = {"Content-Type": "application/json"}
            token = home / ".local/share/vapor/local-token"
            headers["Authorization"] = "Bearer " + token.read_text().strip()
            connection.request(method or ("GET" if body is None else "POST"), path,
                               None if body is None else json.dumps(body), headers)
            response = connection.getresponse()
            raw = response.read()
            return response.status, json.loads(raw) if raw.startswith((b"{", b"[")) else None

    command = [binaries / "vapord", "--state", home / ".config/vapor/pool.json",
               "--probe-interval-secs", "0", "--socket", endpoint]
    with subprocess.Popen(command, cwd=home, env=env, stdin=subprocess.DEVNULL,
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as daemon:
        try:
            def ready():
                # The daemon binds its socket before it starts serving requests.
                assert daemon.poll() is None, "disposable daemon exited during startup"
                if not endpoint.exists() or not (home / ".local/share/vapor/local-token").exists():
                    return False
                try:
                    status, reply = request("/v1/health", timeout=1)
                except (ConnectionError, TimeoutError, FileNotFoundError):
                    return False
                assert status == 200 and isinstance(reply, dict) and reply.get("status") == "ok", (
                    "unexpected daemon health response")
                return True

            wait_for(ready, "disposable daemon did not start")
            replay(binaries / "vapor", home, env, account, request)
        finally:
            daemon.terminate()
            try:
                daemon.wait(timeout=5)
            except subprocess.TimeoutExpired:
                daemon.kill()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binaries", type=Path, default=Path("target/debug"))
    with tempfile.TemporaryDirectory(prefix="agent-", dir="/tmp") as folder:
        exercise(parser.parse_args().binaries.resolve(), Path(folder).resolve())
