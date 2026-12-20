#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Replay setup and local inference with synthetic data. Allow only loopback in the test environment.

python3 -I scripts/opencode-onboarding.py target/debug/vapor /path/to/opencode

For the synthetic paid route, append the test executable printed by
cargo test --locked -p vapor --lib --no-run. The test build contains the local
OpenRouter server. The shipping CLI always uses OpenRouter's public endpoints.

For vlint walk opencode-session on macOS or Linux, build the CLI with
cargo build --locked -p vapor --bin vapor. Set VAPOR_TEST_OPENCODE to the
pinned executable and VAPOR_TEST_OPENCODE_UNIT to the test binary above.
Use a runner with port 11434 free. Leave running Ollama services alone.
"""

import errno
import fcntl
import json
import os
from http.server import ThreadingHTTPServer
import runpy
import signal
import threading
from pathlib import Path
import pty
import re
import select
import struct
import subprocess
import sys
import tempfile
import termios
import time


def require(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def interact(command, env, home, width, steps, status):
    """Drive the visible prompts only. Never copy terminal output into a log."""
    main, slave = pty.openpty()
    try:
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, width, 0, 0))
        child = subprocess.Popen(command, cwd=home, env=env, start_new_session=True,
                                 stdin=slave, stdout=slave, stderr=slave)
    finally:
        os.close(slave)
    try:
        deadline = time.monotonic() + 120
        frame = b""
        while time.monotonic() < deadline:
            if not select.select([main], [], [], 0.2)[0]:
                if child.poll() is not None:
                    break
                continue
            try:
                block = os.read(main, 65536)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                break
            if not block:
                break
            if b"\x1b[6n" in block:
                os.write(main, b"\x1b[1;1R")
            if b"\x1b[c" in block:
                os.write(main, b"\x1b[?1;2c")
            frame = (frame + block)[-131072:]
            visible = re.sub(rb"\x1b\[[0-?]*[ -/]*[@-~]", b"", frame).lower()
            while steps and steps[0][0] in visible:
                expected, answer = steps.pop(0)
                if answer is None:
                    require(not steps, "Stopped before the last expected prompt")
                    return
                if answer:
                    os.write(main, answer)
                    frame = b""
                    break
                # Status and the next control can be painted in one read.
                visible = visible.split(expected, 1)[1]
                frame = visible
        if steps:
            raise RuntimeError(f"Missing prompt {steps[0][0]!r} at width {width}")
        require(child.wait(timeout=5) == status, "Unexpected setup exit")
    finally:
        os.close(main)
        if child.poll() is None:
            os.killpg(child.pid, signal.SIGTERM)
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                os.killpg(child.pid, signal.SIGKILL)
                child.wait()


def replay(vapor, opencode, home, unit):
    command = [str(vapor), "opencode"]
    bin_dir = Path(home, "bin")
    bin_dir.mkdir()
    (bin_dir / "opencode").symlink_to(opencode)
    env = dict(HOME=home, TMPDIR=home, PATH=f"{bin_dir}:/usr/bin:/bin",
               TERM="xterm-256color", LANG="en_US.UTF-8",
               OPENROUTER_API_KEY="ignored", OPENCODE_CONFIG_CONTENT="invalid")

    def check(*args, status=0):
        result = subprocess.run(command + list(args), env=env, cwd=home, timeout=90,
                                stdin=subprocess.DEVNULL, capture_output=True)
        require(result.returncode == status, f"Unexpected exit for {args}")
        return result

    def play(steps, *args, width=60, status=0):
        interact(command + list(args), env, home, width, steps, status)

    def agent(*args, status=0):
        child_env = dict(env, VAPOR_SESSION_ID="session-fixture", VAPOR_ACCOUNT_ID="fixture")
        result = subprocess.run(command + list(args), env=child_env, cwd=home, timeout=90,
                                stdin=subprocess.DEVNULL, capture_output=True)
        require(result.returncode == status, f"Unexpected agent exit for {args}")
        return result

    help_text = agent("--help").stdout
    require(b"setup auto --min-terminal-score <percent>" in help_text
            and b"OpenRouter bills per request" in help_text
            and b"outside the subscription pool" in help_text, "Missing launch or billing guidance")
    benchmarks = json.loads(agent("benchmarks", "--json").stdout)
    require(benchmarks["defaults"][0]["run"]["accuracy"] == 59.7
            and benchmarks["defaults"][1]["run"]["accuracy"] == 56.97
            and benchmarks["defaults"][2]["run"] is None,
            "Expected dated benchmark results independent of the account")
    before = json.loads(agent("status", "--json").stdout)
    require(not before["installed"] and before["openrouter"] == "disconnected",
            "Unexpected state in a fresh profile")
    require(not Path(home, ".local/share/vapor-opencode").exists(),
            "Status created a profile")
    require(b"disconnected" in check("models", status=1).stderr,
            "Fresh setup used an ambient credential")
    agent("install")
    state = json.loads(agent("status", "--json").stdout)
    require(state["installed"] and len(state["defaults"]) == 3 and
            {m["tier"] for m in state["defaults"]} == {"light"}, "Wrong defaults")
    agent("usage", status=1)
    agent("login", status=1)
    agent("--auto", status=1)
    require(b"No bundled Terminal-Bench result" in
            check("--min-terminal-score", "60", status=1).stderr,
            "Unmet benchmark minimum requested a sign-in")
    require(b"No bundled Terminal-Bench result" in
            agent("setup", "auto", "--min-terminal-score", "60", status=1).stderr,
            "Unmet benchmark minimum requested a separate terminal")
    check("--min-terminal-score", "57.5", status=2)
    for tier in ("standard", "frontier"):
        require(b"No open-weight defaults" in check("--choice", tier, status=1).stderr,
                "Unavailable tier requested a sign-in")
    check("--auto", status=1)
    check("--model", "example/model", status=1)
    check("budget", "1.999", status=2)
    check("credits", status=1)
    play([(b"weekly usd", b"oops\r"), (b"weekly usd", b"8.50\r"),
          (b"in your browser?", b"n\r")], "login")
    require(b"disconnected" in check("models", status=1).stderr,
            "Cancelled sign-in left a connection")
    after = json.loads(agent("status", "--json").stdout)
    require(after == state, "Cancelled sign-in changed the setup status")
    play([(b"weekly limit", b"")], "budget", "8.50")
    require(b"weekly limit $8.50" in check("usage", status=1).stderr, "Missing stored allowance")
    # A saved profile is enough for an idempotent setup. There is no
    # password-store entry or desktop in this test.
    path = Path(home, ".local/share/vapor-opencode/allowance.json")
    original = path.read_bytes()
    saved = dict(json.loads(original), connection="24" * 16)
    path.write_text(json.dumps(saved))
    snapshot = path.read_bytes()
    require(b"sign-in saved" in agent("setup").stdout, "Setup replaced a saved login")
    require(json.loads(agent("status", "--json").stdout)["openrouter"] == "saved",
            "Saved sign-in missing from status")
    require(path.read_bytes() == snapshot, "Setup wrote to the saved account")
    hold = dict(number=1, model="fixture/private", maximum=50_000_000,
                generation="gen-private", canonical=None)
    pending = dict(saved, next=2, pending=hold)
    path.write_text(json.dumps(pending))
    with path.with_name("request.lock").open("r+b") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        for page in ([], ["auto"], ["credits"]):
            require(b"in progress" in agent("setup", *page).stdout,
                    "Setup offered recovery during an active request")
    for ledger in (dict(saved, paused=True), pending, dict(pending, connection=None)):
        path.write_text(json.dumps(ledger))
        snapshot = path.read_bytes()
        require(json.loads(agent("status", "--json").stdout)["review_required"],
                "Missing review flag")
        guidance = agent("status").stdout
        require(b"vapor opencode resolve" in guidance and b"private" not in guidance
                and b"$" not in guidance, "Status omitted recovery or exposed the ledger")
        for page in ([], ["login"], ["auto"], ["auto", "--min-terminal-score", "57"], ["credits"]):
            blocked = agent("setup", *page, status=1)
            require(b"vapor opencode resolve" in blocked.stderr and b"private" not in blocked.stderr
                    and not blocked.stdout, "Setup ignored a charge or exposed receipt details")
        require(path.read_bytes() == snapshot, "Setup changed a pending review")
    require(b"vapor opencode --local" in agent("setup", "local", status=1).stderr,
            "A pending OpenRouter charge blocked the local setup handoff")
    # Logout leaves the hold intact. Login cannot recover this generation.
    disconnected = check("usage", status=1).stderr
    require(b"vapor opencode resolve" in disconnected and b"vapor opencode login" not in disconnected,
            "Disconnected account sent the person back through login")
    play([(b"count the full hold", b"n\r")], "resolve")
    require(path.read_bytes() == snapshot, "Declining settled the hold")
    play([(b"count the full hold", b"y\r")], "resolve")
    settled = json.loads(path.read_bytes())
    require(settled["pending"] is None and settled["spent"] == hold["maximum"]
            and settled["last"]["estimated"], "Expected a single explicit estimate")
    path.write_bytes(original)
    Path(home, "opencode.json").write_text("invalid")

    for width in (60, 120):
        play([(b"choose a source", b"q\r")], width=width)
    if unit:
        # The fixture checks each selected model, rate, and reservation.
        # The fifth prompt has $0.015 left. Even the cheapest model
        # needs $0.0151552, so the provider must see only four calls.
        for width in (60, 120):
            root = Path(home, f"paid-{width}")
            paid = dict(env, VAPOR_TEST_OPENCODE_ROOT=str(root))
            args = [str(unit), "--ignored", "--quiet", "--nocapture", "--exact",
                    "command::opencode::broker::tests::standalone_openrouter"]
            interact(args, paid, home, width, [
                (b"kimi k3.1 pro", b""), (b"deepseek v4.1 flash 1214", b""),
                (b"mistral 5 flash", b""), (b"choose a number", b"v\r"),
                (f"snapshot {benchmarks['benchmark']['snapshot_date']}".encode(), b""),
                (b"hosted reference runs", b""),
                (b"1  kimi k3.1 pro", b""), (b"59.7% \xc2\xb7 claude code", b""),
                (b"2  deepseek v4.1 flash 1214", b""),
                (b"choose a number", b"4\r"), (b"from the list", b"2\r"), (b"deepseek v4.1 flash 1214", b""),
                (b"start in this folder", b"\r"),
                (b"at least 57%", b""), (b"all tasks", b""),
                (b"59.7%", b""), (b"start in this folder", b"\r"),
                (b"private checkout", b"\r"),
                # An unchanged balance offers a refresh. Enter cannot start
                # another checkout, even after refreshing at zero.
                (b"refresh balance", b"\r"), (b"refresh balance", b"c\r"),
                (b"balance \xc2\xb7 $9.00", b""), (b"match the model", b"\r"),
                (b"kimi k3.1 pro", b""), (b"light", b""), (b"deepseek v4.1 flash 1214", b""),
                (b"mistral 5 flash", b""), (b"charges can exceed", b""),
                (b"providers can also bill", b""), (b"folder", b""),
                (b"start in this folder", b"y\r"),
                (b"openrouter", b"show folder"), (b"folder", b"\r"),
                (b"fixture-result", b"write release notes"), (b"notes", b"\r"),
                (b"writing-reply", b"investigate concurrency"), (b"concurrency", b"\r"),
                (b"expert-reply", b"investigate races"), (b"races", b"\r"),
                (b"budget-reply", b"lastcheck"), (b"lastcheck", b"\r"),
                (b"would exceed", b"\x03\x03"),
            ], 0)
            receipt = json.loads((root / "allowance.json").read_bytes())
            require(receipt["pending"] is None and receipt["spent"] == 985000000 and
                    receipt["limit"] == 1000000000 and
                    receipt["last"]["model"] == "mistralai/mistral-5-flash",
                    "Wrong Auto route or receipt")
        print("Model picker, all three Auto routes, four receipts, and an allowance stop passed at 60 and 120 columns.", flush=True)

    # Bind the local path before starting the client. Never send a prompt to
    # a person's Ollama service or use their model catalog.
    path.write_text(json.dumps(pending))
    snapshot = path.read_bytes()
    with ThreadingHTTPServer(("127.0.0.1", 11434), Local) as local:
        local.provider, local.base = "ollama", "/v1"
        local.parameters, local.finish = 32_000_000_000, "tool_calls"
        local.models, local.paths, local.receipts = [], [], {}
        local.incomplete = None
        threading.Thread(target=local.serve_forever, daemon=True).start()
        try:
            for path_name in ("/api/tags", "/api/show"):
                local.incomplete = path_name
                play([(b"could not read model details from ollama", b"")],
                     "--local", "fixture/one", status=1)
            require(not local.models, "Incomplete metadata led to inference")
            local.incomplete = None
            local.paths.clear()
            for width in (60, 120):
                play([(b"choose a source", b"l\r"), (b"number or filter", b"1\r"),
                      (b"start in this folder", b"y\r"), (b"ollama", b"show folder"),
                      (b"folder", b"\r"), (b"pwd", None)], width=width)
            require(local.models == ["fixture/one", "fixture/one"], "Local model did not stay pinned")
            require(local.paths.count("/api/show") >= 4, "Missing local metadata recheck")

            # A blocked tool, an output limit and an incomplete stream must
            # all stop in OpenCode without an automatic second request.
            local.parameters = 1_500_000_000
            for finish, message in [("tool_calls", b"vapor blocked"), ("length", b"output limit"),
                                    (None, b"ollama did not complete")]:
                local.finish = finish
                local.models.clear()
                play([(b"read-only tools", b""), (b"start in this folder", b"y\r"),
                      (b"ollama", b"show folder"), (b"folder", b"\r"),
                      (message, b"\x03\x03")], "--local", "fixture/one", width=120)
                require(local.models == ["fixture/one"], "Unexpected continuation")
            require(path.read_bytes() == snapshot, "Local sessions changed an OpenRouter hold")
        finally:
            local.shutdown()


class Local(runpy.run_path(str(Path(__file__).with_name("opencode-protocol.py")))["Router"]):
    def send_json(self, data):
        if self.path == self.server.incomplete:
            self.send_response(200)
            self.send_header("Content-Length", "20")
            self.end_headers()
            self.wfile.write(b"{}")
            self.close_connection = True
            return
        super().send_json(data)

    def answer(self, body, attempt):
        tools = {tool["function"]["name"] for tool in body.get("tools", [])}
        if self.server.parameters == 1_500_000_000:
            require(tools == {"read", "grep", "glob", "question"}, "Unexpected read-only tools")
        else:
            require("shell" in tools, "Missing supervised shell")
        if self.server.finish != "tool_calls":
            return dict(content="Partial answer"), self.server.finish
        return super().answer(body, attempt)

    def do_GET(self):
        self.server.paths.append(self.path)
        if self.path != "/api/tags":
            self.send_error(404)
            return
        self.send_json({"models": [
            {"name": name, "model": name, "size": 1000, "digest": "a"*64}
            for name in ["fixture/cloud", "fixture/one"]
        ]})

    def do_POST(self):
        if self.path == "/api/show":
            self.server.paths.append(self.path)
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            require(body["model"] == "fixture/one", "Wrong model metadata")
            self.send_json({"capabilities": ["completion", "tools"], "model_info": {
                "llama.context_length": 65536, "general.parameter_count": self.server.parameters,
            }})
        else:
            require("Authorization" not in self.headers, "Local request carried a credential")
            super().do_POST()


if __name__ == "__main__":
    paths = sys.argv[1:]
    if not paths:
        # The mapped journey always includes the simulated paid route.
        paths = ["target/debug/vapor", os.environ.get("VAPOR_TEST_OPENCODE"),
                 os.environ.get("VAPOR_TEST_OPENCODE_UNIT")]
        require(all(paths), "Set VAPOR_TEST_OPENCODE and VAPOR_TEST_OPENCODE_UNIT as in AGENTS.md")
    require(len(paths) in (2, 3), "Pass the Vapor and OpenCode paths and an optional test executable")
    vapor, opencode, *tests = (Path(path).resolve(strict=True) for path in paths)
    with tempfile.TemporaryDirectory() as home:
        replay(vapor, opencode, home, tests[0] if tests else None)
    print("OpenCode setup, cancellation, allowance, local tool review, and model pinning passed at 60 and 120 columns.")
