#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Qualify the extracted CLI and daemon under one disposable OS login profile."""

import ctypes
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from urllib.parse import urlencode


SCRIPT = Path(__file__).resolve()
FIXTURES = SCRIPT.parents[1] / "crates/vapord/tests/fixtures"
NATIVE = "12345678-4321-4000-8000-123456789abc"
SESSION = "wrapped"
ADDRESS = ("127.0.0.1", 7845)
ENROLL = "/v2/events/reports/enroll"
DENIED = (401, 403)


def birth():
    if os.name == "nt":
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel.GetCurrentProcess.restype = ctypes.c_void_p
        handle = ctypes.c_void_p(kernel.GetCurrentProcess())
        fields = [ctypes.c_uint64() for _ in range(4)]
        assert kernel.GetProcessTimes(handle, *(ctypes.byref(item) for item in fields))
        return str(fields[0].value)
    if sys.platform == "darwin":
        # PROC_PIDTBSDINFO ends in the start time, as two uint64 values.
        record = (ctypes.c_uint64 * 17)()
        info = ctypes.CDLL("/usr/lib/libproc.dylib").proc_pidinfo
        assert info(os.getpid(), 3, 0, record, 136) == 136
        return f"{record[-2]}/{record[-1]}"
    boot = Path("/proc/sys/kernel/random/boot_id").read_text().strip()
    ticks = Path("/proc/self/stat").read_text().rsplit(")", 1)[1].split()[19]
    return f"{boot}/{ticks}"


def request(path, token=None, body=None, allowed=(200,)):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = "Bearer " + token
    connection = http.client.HTTPConnection(*ADDRESS, timeout=6)
    try:
        data = json.dumps(body).encode() if body is not None else None
        connection.request("POST" if data else "GET", path, data, headers)
        response = connection.getresponse()
        content = response.read(65537)
        assert response.status in allowed, (path.split("?")[0], response.status)
        assert len(content) <= 65536 and b"HiddenPrivateJasmine618" not in content
        if response.status == 200 and content:
            return json.loads(content)
    finally:
        connection.close()


def command(cli, cwd, env, *args, body=None, reject=False):
    result = subprocess.run([cli, *args], env=env, cwd=cwd, capture_output=True,
                            input=json.dumps(body).encode() if body else b"", timeout=15)
    if reject:
        assert result.returncode != 0 and not result.stdout, args
        return result.stderr
    assert result.returncode == 0, (args, result.returncode)
    assert len(result.stdout) <= 65536
    return json.loads(result.stdout)


def windows_opencode(cli, home, env):
    profile = home / ".local/share/vapor-opencode"
    assert not profile.exists()
    for args in ((), ("status", "--json"), ("install",), ("setup", "local"),
                 ("setup", "auto", "--json"), ("setup", "local", "--json"),
                 ("--local",), ("--auto",), ("login",), ("credits",)):
        error = command(cli, home, env, "opencode", *args, reject=True)
        assert all(part in error for part in (b"macOS", b"Linux", b"vapor opencode")), args
    help_text = subprocess.run([cli, "opencode", "--help"], cwd=home, env=env, input=b"",
                               capture_output=True, timeout=15, check=True).stdout
    assert b"macOS" in help_text and b"Linux" in help_text
    assert command(cli, home, env, "opencode", "benchmarks", "--json")["defaults"]
    assert not profile.exists()
    print("Verified the Windows OpenCode host requirement and bundled benchmark access.")


def wait_for(process, ready, deadline=30):
    until = time.monotonic() + deadline
    while not ready():
        assert process is None or process.poll() is None, "fixture process stopped"
        assert time.monotonic() < until, "fixture deadline"
        time.sleep(.04)


@contextmanager
def process(args, home, env, log):
    with log.open("xb") as output:
        child = subprocess.Popen(args, cwd=home, env=env, stdin=subprocess.DEVNULL,
                                 stdout=output, stderr=subprocess.STDOUT)
        try:
            yield child
        except BaseException:
            # Keep diagnostic line numbers only. The host and client logs
            # can contain process metadata or a bearer credential.
            trace = re.findall(rb'File ".*?test-terminal-profile.py", line (\d+)', log.read_bytes())
            if trace:
                print("Child failed at", trace)
            raise
        finally:
            if child.poll() is None:
                child.kill()
            child.wait(timeout=8)


def selection(host):
    return {"host_id": host, "session_id": SESSION, "task_id": "session-" + SESSION}


def wrapper(cli):
    home = Path.cwd()
    token = (home / ".local/share/vapor/local-token").read_text()
    host = (home / ".config/vapor/host-id").read_text().strip()
    task = request("/v1/sessions/adopt", token, {
        "pid": os.getpid(), "host_id": host, "session_id": SESSION, "cwd": str(home),
        "provider": "claude", "account_id": "claude:fixture", "native_session_id": NATIVE,
    })
    assert task["id"] == selection(host)["task_id"]
    # Even possession of the person credential cannot open the person's
    # original reader from the enrolled wrapper.
    request("/v1/history/chapters?" + urlencode(selection(host)), token, allowed=(403,))
    enroll = dict(host_id=host, session_id=SESSION, report_id="launch-1",
                  instance="1" * 32, birth=birth())
    request(ENROLL, token, dict(enroll, birth="stale"), (403,))
    pair = request(ENROLL, token, enroll)
    assert pair["wrapper_token"].startswith("vapor-wrapper-")
    assert pair["session_token"].startswith("vapor-session-")
    assert request(ENROLL, token, enroll) == pair
    env = dict(os.environ, VAPOR_SESSION_ID=SESSION, VAPOR_SESSION_CREDENTIAL=pair["session_token"])
    context = command(cli, home, env, "panel", "context")
    assert context["session_id"] == SESSION
    page = context["panel"]
    assert page["host_id"] == host and page["id"] == task["id"] and page["kind"] == "session"
    design = json.loads((SCRIPT.parents[1] / "crates/vapor-tui/tests/documents/app-proposal.json").read_text())
    edit = dict(page, tabs=[*page["tabs"], design], focus=design["id"])
    command(cli, home, env, "panel", "set", "--json-stdin", body=dict(edit, id="other"), reject=True)
    saved = command(cli, home, env, "panel", "set", "--json-stdin", body=edit)
    assert saved["tabs"] == edit["tabs"] and saved["revision"] > page["revision"]
    assert command(cli, home, env, "panel", "read") == saved
    command(cli, home, dict(env, VAPOR_SESSION_ID="other"), "panel", "read", reject=True)
    # Only non-secret request fields cross back to the parent.
    (home / "caller.tmp").write_text(json.dumps(enroll))
    (home / "caller.tmp").rename(home / "caller.json")
    wait_for(None, (home / "restarted").is_file, 65)
    command(cli, home, env, "panel", "read", reject=True)


def require_free_port():
    with socket.socket() as guard:
        if os.name == "nt":
            guard.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        else:
            guard.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        guard.bind(ADDRESS)  # Never attach to an already running daemon.


@contextmanager
def daemon(cli, home, env, attempt):
    require_free_port()
    binary = cli.with_name("vapord" + cli.suffix)
    args = [binary, "--probe-interval-secs", "0"]
    log = home / f"host-{attempt}.log"
    with process(args, home, env, log) as server:
        wait_for(server, lambda: b"listening on http://127.0.0.1:7845" in log.read_bytes())
        identity = home / ".config/vapor/host-id"
        host = identity.read_text().strip()
        assert re.fullmatch(r"host_[0-9a-f]{32}", host) and identity.stat().st_nlink == 1
        assert not list(identity.parent.glob(".host-id.*"))
        assert request("/v2/meta")["host"] == host
        data = home / ".local/share/vapor"
        assert (data / "vapor.db").stat().st_size > 0
        token = (data / "local-token").read_text()
        assert re.fullmatch(r"[0-9a-f]{64}", token)
        if os.name == "nt":
            duplicate = subprocess.run([*args, "--listen", "127.0.0.1:0"], cwd=home,
                                       env=env, capture_output=True, timeout=12, stdin=subprocess.DEVNULL)
            assert duplicate.returncode and b"private, unlocked Vapor profile" in duplicate.stderr
            assert (data / "local-token").read_text() == token
        yield host, token


def launch_wrapper(cli, qualifier, home, env, token):
    project, profile = home / "project", home / "profile"
    project.mkdir(mode=0o700)
    profile.mkdir(mode=0o700)
    (project / ".isolated-terminal-test").write_text("wrapper")
    # A project must not provide the fallback account file, even if HOME is absent.
    decoy = project / ".config/vapor/pool.json"
    decoy.parent.mkdir(parents=True)
    decoy.write_text("invalid account file")
    request("/v1/accounts", token, {
        "id": "claude:fixture", "label": "Fixture", "provider": "claude",
        "config_dir": str(profile), "readiness": "ready", "usage": None,
        "active_sessions": 0, "active_frontier_sessions": 0, "supports_images": True,
    }, (200, 201, 204))
    # The provider launches "claude" from PATH. VAPOR_CLAUDE_BIN also
    # keeps the separate authentication probe on this synthetic program.
    shim = home / "bin"
    shim.mkdir(mode=0o700)
    shutil.copy2(qualifier, shim / ("claude" + cli.suffix))
    local = dict(env, PATH=str(shim) + os.pathsep + env["PATH"])
    subprocess.run([qualifier, cli, "--profile-wrapper"], cwd=project, env=local,
                   check=True, stdin=subprocess.DEVNULL, timeout=40)
    assert decoy.read_text() == "invalid account file"


def exercise(cli, home, qualifier):
    env = {k: os.environ[k] for k in ("SystemRoot", "SystemDrive", "WINDIR") if k in os.environ}
    env.update(USERPROFILE=str(home), TEMP=str(home), TMP=str(home), TMPDIR=str(home),
               VAPOR_TELEMETRY_DISABLED="1", DO_NOT_TRACK="1")
    if os.name != "nt":
        env.update(HOME=str(home), CFFIXED_USER_HOME=str(home), PATH=os.defpath)
    else:
        env.update(PATH=str(Path(env["SystemRoot"]) / "System32"))
        assert "HOME" not in env
        windows_opencode(cli, home, env)
    require_free_port()
    transcript = home / ".claude/projects/sample" / (NATIVE + ".jsonl")
    transcript.parent.mkdir(parents=True)
    data = (FIXTURES / "mixed-reply-source.jsonl").read_bytes().replace(b"\r\n", b"\n")
    assert b"HiddenPrivateJasmine618" in data
    transcript.write_bytes(data)
    assert command(cli, home, env, "trail", "sync", "--claude", transcript)["indexed"] == 1
    expected = json.loads((FIXTURES / "mixed-reply.json").read_text())["turn"]
    receipt = home / "caller.json"
    args = [sys.executable, "-I", SCRIPT, cli, "--fixture-wrapper"]
    with process(args, home, env, home / "caller.log") as child:
        with daemon(cli, home, env, 1) as (host, token):
            (home / "ready").touch()
            wait_for(child, receipt.is_file, 45)
            assert child.poll() is None
            request(ENROLL, token, json.loads(receipt.read_text()), (403,))
            turn = dict(expected, host_id=host)
            query = selection(host) | {key: turn[key] for key in ("turn", "exchange_id", "trail_session_id")}
            url = "/v1/history/turn?" + urlencode(query)
            request(url, "wrong-token", allowed=DENIED)
            assert request(url, token) == turn
            subject = {"host_id": host, "id": turn["task_id"], "kind": "session"}
            panel = command(cli, home, env, "panel", "read", "--json-stdin", body=subject)
            assert panel["focus"] == "reading"
            if os.name == "nt":
                # Revoke the one-name guarantee while the daemon is live.
                # The installed CLI must refuse the credential without any
                # replacement or fallback, then recover after the alias goes.
                path = home / ".local/share/vapor/local-token"
                alias = path.with_name("private-alias")
                os.link(path, alias)
                try:
                    assert path.stat().st_nlink == 2
                    command(cli, home, env, "panel", "read", "--json-stdin", body=subject, reject=True)
                finally:
                    alias.unlink()
                assert command(cli, home, env, "panel", "read", "--json-stdin", body=subject) == panel
                print("Verified exclusive Windows profile and live local-token access loss.")
            transcript.unlink()
            withheld = request(url, token)
            assert withheld["state"] == "unavailable" and not {"response", "attachments"} & withheld.keys()
        with daemon(cli, home, env, 2) as (same, fresh):
            assert same == host and fresh != token
            request(url, token, allowed=DENIED)
            assert command(cli, home, env, "panel", "read", "--json-stdin", body=subject) == panel
            (home / "restarted").touch()
            assert child.wait(timeout=18) == 0
            if qualifier:
                launch_wrapper(cli, qualifier, home, env, fresh)
    print("Verified token rotation, wrapper ownership, panel write, original reply and withdrawal.")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run with assertions enabled.")
    if sys.argv[1:] == ["--journey"]:
        binaries = Path(os.environ.get("VAPOR_TERMINAL_BINARIES", "target/debug"))
        suffix = ".exe" if os.name == "nt" else ""
        helper = Path("target/debug/examples/qualify_session_reader" + suffix)
        sys.argv[1:] = [str(binaries / ("vapor" + suffix)), "--wrapper",
                        os.environ.get("VAPOR_TERMINAL_QUALIFIER", str(helper))]
    cli = Path(sys.argv[1]).resolve(strict=True)
    if sys.argv[2:] == ["--fixture-wrapper"]:
        wait_for(None, (Path.cwd() / "ready").is_file)
        wrapper(cli)
    else:
        extra = sys.argv[2:]
        assert not extra or len(extra) == 2 and extra[0] == "--wrapper"
        qualifier = Path(extra[1]).resolve(strict=True) if extra else None
        # A Unix session link must fit the platform's sockaddr_un even
        # when the caller has a deeply nested temporary directory.
        short = "/tmp" if os.name == "posix" and qualifier else None
        with tempfile.TemporaryDirectory(prefix="vpr-", dir=short) as directory:
            exercise(cli, Path(directory).resolve(), qualifier)
