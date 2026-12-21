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


def interact(command, env, home, width, steps, status, *, restore=False, read_after_exit=False):
    """Drive the visible prompts only. Never copy terminal output into a log."""
    main, slave = pty.openpty()
    try:
        original = termios.tcgetattr(slave) if restore else None
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, width, 0, 0))
        child = subprocess.Popen(command, cwd=home, env=env, start_new_session=True,
                                 stdin=slave, stdout=slave, stderr=slave)
    except BaseException:
        os.close(slave)
        os.close(main)
        raise
    # Darwin may discard unread output when the last slave closes.
    # Keep this copy until the final frame has been checked.
    try:
        deadline = time.monotonic() + 120
        if read_after_exit:
            child.wait(timeout=120)
        frame = b""
        while time.monotonic() < deadline:
            # A process can print and exit just after select times out.
            # Observe the exit first, then drain any output still waiting.
            exited = child.poll() is not None
            if not select.select([main], [], [], 0 if exited else 0.2)[0]:
                if exited:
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
            if steps and steps[0][0] == b"ollama ps":
                require(b"private fixture detail" not in visible, "Displayed a raw Ollama error")
                require(b"ollama did not complete" not in visible, "Missing context recovery")
            while steps and steps[0][0] in visible:
                expected, answer = steps.pop(0)
                if answer is None:
                    require(not steps, "Stopped before the last expected prompt")
                    return
                if answer:
                    if isinstance(answer, tuple):
                        # Model separate terminal writes during a slow paste.
                        delay, first, *rest = answer
                        os.write(main, first)
                        for piece in rest:
                            time.sleep(delay)
                            os.write(main, piece)
                    else:
                        os.write(main, answer)
                    frame = b""
                    break
                # Status and the next control can be painted in one read.
                visible = visible.split(expected, 1)[1]
                frame = visible
        if steps:
            raise RuntimeError(f"Missing prompt {steps[0][0]!r} at width {width}")
        require(child.wait(timeout=5) == status, "Unexpected setup exit")
        if restore:
            require(b"weekly usd" not in frame.lower() and b"in your browser" not in frame.lower(),
                    "Trailing input opened a second prompt")
            require(frame.rfind(b"\x1b[?2004l") > frame.rfind(b"\x1b[?2004h"),
                    "Setup left bracketed paste active")
            # Read an independent line before comparing modes. Darwin
            # clears PENDIN on this first read after restoring ICANON.
            os.write(main, b"next prompt\n")
            require(select.select([slave], [], [], 2)[0]
                    and os.read(slave, 256) == b"next prompt\n",
                    "Setup left input for the next prompt")
            require(termios.tcgetattr(slave) == original, "Setup left raw mode active")
    finally:
        os.close(slave)
        os.close(main)
        if child.poll() is None:
            os.killpg(child.pid, signal.SIGTERM)
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                os.killpg(child.pid, signal.SIGKILL)
                child.wait(timeout=5)


def replay(vapor, opencode, home, unit):
    command = [str(vapor), "opencode"]
    bin_dir = Path(home, "bin")
    bin_dir.mkdir()
    (bin_dir / "opencode").symlink_to(opencode)
    env = dict(HOME=home, TMPDIR=home, PATH=f"{bin_dir}:/usr/bin:/bin",
               TERM="xterm-256color", LANG="en_US.UTF-8",
               OPENROUTER_API_KEY="ignored", OPENCODE_CONFIG_CONTENT="invalid")

    def check(*args, status=0, project=None):
        caller = env if project is None else dict(env, VAPOR_OPENCODE_PROJECT_ID=project)
        result = subprocess.run(command + list(args), env=caller, cwd=home, timeout=90,
                                stdin=subprocess.DEVNULL, capture_output=True)
        require(result.returncode == status, f"Unexpected exit for {args}")
        return result

    def play(steps, *args, width=60, status=0, restore=False, read_after_exit=False):
        interact(command + list(args), env, home, width, steps, status,
                 restore=restore, read_after_exit=read_after_exit)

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
    def app_flags(page):
        return ("setup", "--json") if page == "choose" else ("setup", page, "--json")

    def app_handoff(page, status, project=None):
        result = check(*app_flags(page), project=project)
        source = {"choose": "choose", "local": "ollama", "auto": "openrouter"}[page]
        line = json.dumps(dict(version=1, source=source, status=status), separators=(",", ":"))
        require(result.stdout == (line + "\n").encode() and not result.stderr,
                f"Unexpected {page} terminal receipt")

    # The alternate home blocks desktop access. No successful process exit
    # can stand in for a script acknowledging the requested project.
    for page in ("choose", "local", "auto"):
        flags = app_flags(page)
        require(any(line.strip().startswith((" ".join(flags) + " ").encode())
                    for line in help_text.splitlines()), "Missing app handoff in help")
        app_handoff(page, "blocked")
        rejected = agent(*flags, status=1)
        require(b"person's local client" in rejected.stderr and not rejected.stdout,
                "A session could request an app receipt")
        tool = subprocess.run(command + list(flags), env=dict(env, VAPOR_OPENCODE_CHILD="1"),
                              cwd=home, timeout=90, stdin=subprocess.DEVNULL, capture_output=True)
        require(tool.returncode == 1 and b"no Vapor session access" in tool.stderr and not tool.stdout,
                "An OpenCode tool could request an app receipt")
    for args in (("choose",), ("--json",), ("credits",), ("login",), ("auto", "--min-terminal-score", "57"),
                 ("local", "--model", "example/model"), ("auto", "--json"), ("--auto",)):
        require(not check("setup", *args, "--json", status=2).stdout, "Ambiguous terminal request")
    benchmarks = json.loads(agent("benchmarks", "--json").stdout)
    require(benchmarks["defaults"][0]["run"]["accuracy"] == 59.7
            and benchmarks["defaults"][1]["run"]["accuracy"] == 56.97
            and benchmarks["defaults"][2]["run"] is None,
            "Expected dated benchmark results independent of the account")
    # A person can choose Ollama without signing in. This offline
    # snapshot knows about the managed client, not running local models.
    def both_sources(text):
        require(b"Ollama" in text and b"vapor opencode --local" in text
                and b"OpenRouter" in text and b"billed per request" in text,
                "Status must separate Ollama selection from a paid request")
        require(b"checked at launch" in text and b"No OpenRouter sign-in needed" in text,
                "Status claimed to verify a local model or required a login")
        require(b"personal terminal" in text and b"vapor opencode setup local" in text,
                "Status confused the agent handoff with the person's launch")

    both_sources(check("status").stdout)
    before = json.loads(agent("status", "--json").stdout)
    require(set(before) == {"version", "opencode", "installed", "openrouter", "weekly_limit_set",
                            "busy", "review_required", "defaults"} and before["version"] == 1,
            "Changed the offline agent snapshot")
    require(not before["installed"] and before["openrouter"] == "disconnected",
            "Unexpected state in a fresh profile")
    require(not Path(home, ".local/share/vapor-opencode").exists(),
            "Status created a profile")
    path = Path(home, ".local/share/vapor-opencode/allowance.json")
    for flags in ((), ("--all",)):
        result = check("models", *flags, status=1)
        require(b"disconnected" in result.stderr and not result.stdout,
                "Fresh setup used an ambient credential or listed models")
        blocked = agent("models", *flags, status=1)
        require(b"person's local client" in blocked.stderr and not blocked.stdout,
                "An agent could read the account catalog")
        tool = subprocess.run(command + ["models", *flags], env=dict(env, VAPOR_OPENCODE_CHILD="1"),
                              cwd=home, timeout=90, stdin=subprocess.DEVNULL, capture_output=True)
        require(tool.returncode == 1 and b"no Vapor session access" in tool.stderr and not tool.stdout,
                "An OpenCode tool could read the account catalog")
    require(not path.parent.exists(), "Listing models created a profile")
    play([(b"choose a source", b"\r")], restore=True)
    for choice in (b"o\r", b"m\r"):
        play([(b"choose a source", choice), (b"weekly usd", b"q\r")])
    require(not path.exists(), "Cancelling first setup wrote an allowance")
    agent("install")
    state = json.loads(agent("status", "--json").stdout)
    require(state["installed"] and len(state["defaults"]) == 3 and
            {m["tier"] for m in state["defaults"]} == {"light"}, "Wrong defaults")
    both_sources(agent("status").stdout)
    agent("usage", status=1)
    agent("login", status=1)
    agent("--auto", status=1)
    require(b"person's local client" in agent("--local", status=1).stderr,
            "An agent could start the local session")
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
    original = path.read_bytes()
    for key in (b"q\r", b"\x1b", b"\x04", b"\x03"):
        play([(b"press enter to keep $8.50", b""), (b"weekly usd", key)], "--auto")
        play([(b"weekly usd", b"off\r"), (b"allow spending", key)], "login")
        require(path.read_bytes() == original, "Cancelled setup changed the saved allowance")
    play([(b"weekly usd", b"\r"), (b"in your browser?", b"n\r")], "login")
    require(path.read_bytes() == original, "Declining sign-in changed the saved allowance")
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
        app_handoff("auto", "busy")
        app_handoff("local", "blocked")
        app_handoff("choose", "blocked")
        # Use the paid lock to distinguish a valid folder expectation from
        # one that must stop before probing the paid profile or the desktop.
        stat = os.stat(home)
        device = stat.st_dev & 0xffffffff if sys.platform == "darwin" else stat.st_dev
        identity = f"{device}:{stat.st_ino}"
        app_handoff("auto", "busy", identity)
        for wrong in ("", "0" + identity, "+" + identity, identity + " ", identity + ":0",
                      f"{device}:{stat.st_ino + 1}", f"{device + 1}:{stat.st_ino}", os.fsdecode(b"\xff")):
            app_handoff("auto", "blocked", wrong)
            app_handoff("local", "blocked", wrong)
            app_handoff("choose", "blocked", wrong)
        require(b"in progress" in check("setup", "auto", project="invalid").stdout,
                "A local app precondition changed the plain setup command")
        busy = agent("status").stdout
        both_sources(busy)
        require(b"in progress" in busy and b"vapor opencode resolve" not in busy,
                "Status offered to settle a busy request")
        for page in ([], ["auto"], ["credits"]):
            require(b"in progress" in agent("setup", *page).stdout,
                    "Setup offered recovery during an active request")
    for ledger in (dict(saved, paused=True), pending, dict(pending, connection=None)):
        path.write_text(json.dumps(ledger))
        snapshot = path.read_bytes()
        require(json.loads(agent("status", "--json").stdout)["review_required"],
                "Missing review flag")
        app_handoff("auto", "review_required")
        app_handoff("local", "blocked")
        app_handoff("choose", "blocked")
        guidance = agent("status").stdout
        both_sources(guidance)
        require(b"vapor opencode resolve" in guidance and b"private" not in guidance
                and b"$" not in guidance, "Status omitted recovery or exposed the ledger")
        for page in ([], ["login"], ["auto"], ["auto", "--min-terminal-score", "57"], ["credits"]):
            blocked = agent("setup", *page, status=1)
            require(b"vapor opencode resolve" in blocked.stderr and b"private" not in blocked.stderr
                    and not blocked.stdout, "Setup ignored a charge or exposed receipt details")
        require(path.read_bytes() == snapshot, "Setup changed a pending review")
    for flags in ((), ("--all",)):
        blocked = check("models", *flags, status=1)
        require(b"vapor opencode resolve" in blocked.stderr and b"private" not in blocked.stderr
                and not blocked.stdout and path.read_bytes() == snapshot,
                "Listing models changed or exposed a disconnected hold")
    require(b"vapor opencode --local" in agent("setup", "local", status=1).stderr,
            "A pending OpenRouter charge blocked the local setup handoff")
    # A damaged paid ledger blocks paid setup. The alternate home keeps
    # the local handoff on its manual fallback without opening a window.
    path.write_bytes(b"{")
    app_handoff("auto", "blocked")
    app_handoff("local", "blocked")
    app_handoff("choose", "blocked")
    require(b"unreadable" in agent("setup", status=1).stderr,
            "Setup ignored a damaged OpenRouter ledger")
    require(b"vapor opencode --local" in agent("setup", "local", status=1).stderr
            and path.read_bytes() == b"{", "Local setup depended on the OpenRouter ledger")
    path.write_bytes(snapshot)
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
        for keys in (b"q\r", b"\x1b[A", b"\x1b[200~7\r", (0.015, b"\r", b"\n7\r"),
                     (0.045, b"\x1b", b"[200~", b"\r7\r\nq", b"\r\x1b[201~")):
            play([(b"choose a source", keys)], width=width, restore=True)
        play([(b"choose a source", b"o\r"), (b"weekly usd", (0.015, b"5\r", b"\nq\r"))],
             width=width, restore=True)
    if unit:
        for width in (60, 120):
            cancel_setup(unit, env, home, width)
            require(path.read_bytes() == original, "The workspace changed the allowance")
        # The fixture checks each selected model, rate, and reservation.
        # The fifth prompt has $0.015 left. Even the cheapest model
        # needs $0.0151552, so the provider must see only four calls.
        for width in (60, 120):
            root = Path(home, f"paid-{width}")
            paid = dict(env, VAPOR_TEST_OPENCODE_ROOT=str(root))
            args = [str(unit), "--ignored", "--quiet", "--nocapture", "--exact",
                    "command::opencode::broker::tests::standalone_openrouter"]
            interact(args, paid, home, width, [
                (b"vapor opencode --model", b""), (b"lab/unlisted", b""),
                (b"pin only", b""), (b"read-only tools", b""), (b"2 steps", b""),
                (b"auto or pin", b""), (b"8 steps", b""),
                (b"review each file request", b""), (b"up to 2 model steps", b""),
                (b"start in this folder", b"\r"),
                (b"kimi k3.1 pro", b""), (b"deepseek v4.1 flash 1214", b""),
                (b"mistral 5 flash", b""), (b"vapor opencode models --all", b""),
                (b"choose a number", b"v\r"),
                (f"snapshot {benchmarks['benchmark']['snapshot_date']}".encode(), b""),
                (b"hosted reference runs", b""),
                (b"1  kimi k3.1 pro", b""), (b"59.7% \xc2\xb7 claude code", b""),
                (b"2  deepseek v4.1 flash 1214", b""),
                (b"choose a number", b"4\r"), (b"from the list", b"2\r"), (b"deepseek v4.1 flash 1214", b""),
                (b"start in this folder", b"\r"),
                (b"at least 57%", b""), (b"all tasks", b""),
                (b"59.7%", b""), (b"start in this folder", b"\r"),
                # Auto skips the paid menu only for a ready account. A blank
                # answer starts neither a session nor a checkout.
                (b"auto shortcut \xc2\xb7 ready", b""), (b"start in this folder", b"\r"),
                (b"auto shortcut \xc2\xb7 empty", b""), (b"private checkout", b"\r"),
                (b"private checkout", b"c\r"),
                (b"refresh balance", b"u\r"), (b"refresh balance", b"c\r"),
                (b"balance \xc2\xb7 $9.00", b""), (b"match the model", b"a\r"),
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
            local_picker(play, local)
            require(not local.models and path.read_bytes() == snapshot,
                    "Local selection sent a prompt or changed a paid hold")
            local.paths.clear()
            if unit:
                path.write_text(json.dumps(dict(pending, connection=None)))
                local.alternative = "tools"
                for width in (60, 120):
                    workspace(unit, env, home, width)
                    require(json.loads(path.read_bytes()) == dict(pending, connection=None),
                            "Workspace handoff changed a signed-out OpenRouter hold")
                require(local.models == ["fixture/one", "fixture/one"],
                        "Workspace launch sent an unexpected request")
                print("Cancellation, draft recovery, and local handoff passed at 60 and 120 columns.",
                      flush=True)
                local.models.clear()
                local.alternative = None
                path.write_bytes(snapshot)
            for width in (60, 120):
                play([(b"choose a source", b"l\r"), (b"ollama \xc2\xb7 fixture/one", b""),
                      (b"start in this folder", b"\r")], width=width)
                play([(b"choose a source", b"l\r"), (b"ollama \xc2\xb7 fixture/one", b""),
                      (b"start in this folder", b"y\r"), (b"ollama", b"show folder"),
                      (b"folder", b"\r"), (b"pwd", None)], width=width)
            require(local.models == ["fixture/one", "fixture/one"], "Local model did not stay pinned")
            require(local.paths.count("/api/show") >= 4, "Missing local metadata recheck")

            # The active Ollama window can be smaller than the installed model.
            # Input and output limits require different recovery, with no retry.
            local.parameters = 1_500_000_000
            for finish, message in [("tool_calls", b"vapor blocked"), ("length", b"output limit"),
                                    (None, b"ollama did not complete"),
                                    ("small_context", b"ollama ps")]:
                local.finish = finish
                local.models.clear()
                play([(b"read-only tools", b""), (b"start in this folder", b"y\r"),
                      (b"ollama", b"show folder"), (b"folder", b"\r"),
                      (message, b"\x03\x03")], "--local", "fixture/one", width=120)
                require(local.models == ["fixture/one"], "Unexpected continuation")
            require(path.read_bytes() == snapshot, "Local sessions changed an OpenRouter hold")
        finally:
            local.shutdown()


def local_picker(play, local):
    # Both tags look valid until Ollama describes the selected weights.
    first = (b"number or filter", b"1\r")
    retry = b"choose another local model"
    rejected = [first, (b"fixture/alternative", b""), (b"does not support tools", b"")]
    lookup = ["/api/tags", "/api/show"]
    for width in (60, 120):
        local.alternative = "tools"
        for cancel in (b"\r", b"q\r", b"\x1b", b"\x04", b"\x03"):
            local.paths.clear()
            play(rejected + [(retry, cancel)], "--local", width=width, restore=True)
            require(local.paths == lookup, "Cancelled selection refreshed or probed another model")
        local.paths.clear()
        # A pinned rejection is short and needs no input. At one width
        # let the client exit before the first read, as on a busy machine.
        play([(b"does not support tools", b"")], "--local", "fixture/alternative",
             status=1, width=width, read_after_exit=width == 120)
        require(local.paths == lookup, "A pin selected a different local model")
        local.paths.clear()
        play([(b"choose a source", b"l\r")] + rejected + [(retry, b"y\r"),
              (b"number or filter", b"2\r"), (b"ollama \xc2\xb7 fixture/one", b""),
              (b"start in this folder", b"n\r")], width=width)
        require(local.paths == lookup * 2, "Expected one fresh lookup per selection")
    local.alternative = "withdrawn"
    local.paths.clear()
    play([first, (b"no longer available", b""), (retry, b"y\r"),
          (b"ollama \xc2\xb7 fixture/one", b""), (b"start in this folder", b"n\r")], "--local")
    require(local.paths == lookup * 2, "Picker reused a stale model list")
    local.alternative = "malformed"
    local.paths.clear()
    play([first, (b"could not read model details", b"")], "--local", status=1)
    require(local.paths == lookup, "Invalid metadata led to a retry")
    local.alternative = None


def cancel_setup(unit, env, home, width):
    command = [str(unit), "--ignored", "--quiet", "--nocapture", "--exact",
               "command::opencode::broker::tests::standalone_workspace"]
    steps = [(b"o opencode", b"\x1b"), (b"new prompt", b"ndraft-fixture"),
             (b"draft-fixture", b"\x1b"), (b"open draft", b"2"),
             (b"o opencode", b"o"), (b"choose a source", b"\r")]
    for key in (b"q\r", b"\x1b", b"\x04", b"\x03"):
        steps.extend([(b"o opencode", b"o"), (b"choose a source", key),
                      (b"o opencode", b"o"), (b"choose a source", b"o\r"),
                      (b"weekly usd", key), (b"o opencode", b"o"),
                      (b"choose a source", b"o\r"), (b"weekly usd", b"7\r"),
                      (b"in your browser?", key)])
    for keys in (b"\x1b[A", b"\x03\r\n", b"5\r\nq\r", b"\x1b[200~8\r",
                 (0.015, b"\r", b"\n7\r"), (0.015, b"5\r", b"\nq\r"),
                 (0.045, b"\x1b", b"[200~", b"\r7\r\nq", b"\r\x1b[201~")):
        steps.extend([(b"o opencode", b"o"), (b"choose a source", keys),
                      (b"o opencode", b"o"), (b"choose a source", b"o\r"),
                      (b"weekly usd", keys)])
    # Pasting a single-line amount fills the field for review. Only a
    # separate Enter can submit it. Backspace and cancel without saving.
    steps.extend([(b"o opencode", b"o"), (b"choose a source", b"o\r"),
                  (b"weekly usd", b"\x1b[200~7.12\x1b[201~"),
                  (b"7.12", b"\x7f\x03")])
    steps.extend([(b"o opencode", b"n"), (b"draft-fixture", None)])
    interact(command, env, home, width, steps, 0)


def workspace(unit, env, home, width):
    command = [str(unit), "--ignored", "--quiet", "--nocapture", "--exact",
               "command::opencode::broker::tests::standalone_workspace"]
    interact(command, env, home, width, [
        (b"o opencode", b"o"), (b"cancel to keep your draft", b""),
        (b"you review tool requests", b""),
        (b"l  ollama", b""), (b"local models on this computer", b""),
        (b"o  openrouter auto", b""), (b"paid per request", b""),
        (b"m  openrouter models, usage and credits", b""),
        (b"choose a source", b""), (b"enter cancels", b"q\r"),
        (b"o opencode", b"\x1b"), (b"new prompt", b"ndraft-fixture"),
        (b"draft-fixture", b"\x1b"), (b"open draft", b"2"),
        (b"o opencode", b"o"), (b"choose a source", b"o\r"),
        (b"vapor opencode resolve", b""), (b"return to vapor", b"\r"),
        (b"o opencode", b"o"), (b"choose a source", b"l\r"),
        (b"number or filter", b"\x1b"),
        (b"o opencode", b"o"), (b"choose a source", b"l\r"),
        (b"number or filter", b"1\r"), (b"choose another local model", b"\x04"),
        (b"o opencode", b"n"), (b"draft-fixture", b"\x1b"), (b"open draft", b"2"),
        (b"o opencode", b"o"), (b"choose a source", b"l\r"),
        (b"number or filter", b"2\r"), (b"start in this folder", b"y\x03"),
        (b"o opencode", b"n"), (b"draft-fixture", b"\x1b"),
        (b"open draft", b"2"), (b"o opencode", b"o"),
        (b"choose a source", b"l\r"), (b"number or filter", b"2\r"),
        (b"start in this folder", b"n\r"), (b"o opencode", b"o"),
        (b"choose a source", b"l\r"), (b"number or filter", b"2\r"),
        (b"start in this folder", b"y\r"), (b"ollama", b"show folder"),
        (b"folder", b"\r"), (b"pwd", None),
    ], 0)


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
        names = ["fixture/cloud", "fixture/one"]
        if getattr(self.server, "alternative", None):
            names.append("fixture/alternative")
        self.send_json({"models": [
            {"name": name, "model": name, "size": 1000, "digest": "a"*64}
            for name in names
        ]})

    def do_POST(self):
        if self.path == "/api/show":
            self.server.paths.append(self.path)
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            if body["model"] == "fixture/alternative":
                if self.server.alternative == "withdrawn":
                    self.server.alternative = None
                    self.send_error(404)
                elif self.server.alternative == "malformed":
                    self.send_json({"capabilities": "private fixture detail"})
                else:
                    self.send_json({"capabilities": ["completion"]})
                return
            require(body["model"] == "fixture/one", "Wrong model metadata")
            self.send_json({"capabilities": ["completion", "tools"], "model_info": {
                "llama.context_length": 65536, "general.parameter_count": self.server.parameters,
            }})
        else:
            require("Authorization" not in self.headers, "Local request carried a credential")
            if self.server.finish == "small_context" and self.path == "/v1/chat/completions":
                self.server.paths.append(self.path)
                size = int(self.headers.get("Content-Length", 0))
                require(0 < size <= 2**20, "Expected one local prompt")
                self.server.models.append(json.loads(self.rfile.read(size))["model"])
                data = json.dumps({"error": {"type": "invalid_request_error", "code": None,
                                   "message": "the prompt is longer than the context length currently "
                                              "available to the model; private fixture detail"}}).encode()
                self.send_response(400)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
                return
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
