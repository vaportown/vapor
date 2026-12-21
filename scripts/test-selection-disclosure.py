#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Exercise one Forum selection on the local host and a real wrapper with a synthetic child."""

import argparse
import base64
import contextlib
import hashlib
import http.client
import json
import os
from pathlib import Path
import runpy
import select
import signal
import socket
import subprocess
import sys
import tarfile
import tempfile
import time

PASSAGE = "Recommended tide table"
ADJACENT = "Private unselected source."

# A real PTY child draws the provider's empty prompt, echoes its draft, and records
# every Enter. There is no external client, inference, credential or outbound access.
CHILD = r"""
import os, select, sys, time, tty
from pathlib import Path
if "app-server" in sys.argv:
    sys.exit(1)
home = Path(os.environ["HOME"])
assert Path.cwd() == home / "project"
tty.setraw(0)
def screen(line, heading="• Done."):
    frame = "\x1b[2J\x1b[H" + heading + "\r\n\r\n› " + line + "\r\n\r\n  GPT-6.2-Astra high · ~/work\r\n  ← for agents · ? for shortcuts"
    os.write(1, frame.encode())
screen("Ask Codex to do anything")
(home / "child-ready").touch()
line = ""
while True:
    if not select.select([0], [], [], .25)[0]:
        continue
    data = os.read(0, 1024)
    if not data:
        break
    with (home / "input").open("ab") as out:
        out.write(data)
    for char in data.decode():
        if char in "\r\n":
            with (home / "turns").open("a") as out:
                out.write(line + "\n")
            line = ""
            screen("Ask Codex to do anything", "• Working (12s • esc to interrupt)")
            time.sleep(.8)
            screen("Ask Codex to do anything")
        else:
            line += char
    if line:
        screen(line)
"""


class UnixHost(http.client.HTTPConnection):
    def __init__(self, path):
        super().__init__("localhost", timeout=3)
        self.path = path

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(3)
        self.sock.connect(str(self.path))


def wait_for(action, description, seconds=30):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        result = action()
        if result:
            return result
        time.sleep(0.05)
    raise RuntimeError(description)


@contextlib.contextmanager
def process(command, directory, environment):
    child = subprocess.Popen(
        command,
        cwd=directory,
        env=environment,
        start_new_session=True,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        yield child
    finally:
        if child.poll() is None:
            with contextlib.suppress(ProcessLookupError):
                os.killpg(child.pid, signal.SIGTERM)
            try:
                child.wait(timeout=3)
            except subprocess.TimeoutExpired:
                os.killpg(child.pid, signal.SIGKILL)
                child.wait()


def check_namespace(parent_namespace):
    # Default-port person commands can run only in a separate Linux net namespace
    # containing loopback alone. The default mode uses a unique Unix socket on other hosts.
    if (
        sys.platform != "linux"
        or parent_namespace <= 0
        or os.stat("/proc/self/ns/net").st_ino == parent_namespace
    ):
        raise RuntimeError("--person-cli requires its own Linux network namespace")
    devices = {
        line.split(":")[0].strip()
        for line in Path("/proc/net/dev").read_text().splitlines()[2:]
    }
    if devices != {"lo"}:
        raise RuntimeError("the personal CLI fixture needs loopback alone")


def check_person_mailbox(vapor, project, environment, host_id):
    """Use the installed CLI at its actual person endpoint in the isolated namespace."""
    def cli(words, payload=None, extra_env=None):
        return subprocess.run(
            [vapor, *words], cwd=project, env=environment | (extra_env or {}),
            input=json.dumps(payload) if payload is not None else None,
            capture_output=True, text=True, timeout=8,
        )

    # Only the personal client in this isolated namespace can clear the order.
    arrange = ["rex", "arrange", "--stdin"]
    grid = {"host_id": host_id, "rows": []}
    denied = cli(arrange, grid, {"VAPOR_SESSION_ID": "wrapped-fixture"})
    assert denied.returncode != 0 and "person's local client" in denied.stderr
    wrong_host = cli(arrange, grid | {"host_id": "other-host"})
    assert wrong_host.returncode != 0 and not wrong_host.stdout
    invalid = cli(arrange, grid | {"title": "Unexpected label"})
    assert invalid.returncode != 0 and "session order is invalid" in invalid.stderr
    applied = cli(arrange, grid)
    applied.check_returncode()
    assert not applied.stdout

    edit = ["mission", "edit"]
    caps = cli([*edit, "--capabilities"])
    caps.check_returncode()
    assert json.loads(caps.stdout)["feature"] == "mission-edit-v1"
    preview = {"id": "missing", "host": host_id, "revision": 1, "request_id": "1" * 32,
               "action": "preview", "prompt": "Inspect the missing Mission."}
    refused = cli([*edit, "--json-stdin"], preview, {"VAPOR_SESSION_ID": "wrapped-fixture"})
    assert refused.returncode != 0 and not refused.stdout
    stale = cli([*edit, "--json-stdin"], preview)
    stale.check_returncode()
    assert json.loads(stale.stdout)["kind"] == "stale"

    opened = cli(["ask", "Which sample?", "--choice", "First", "--choice", "Second", "--no-wait"])
    opened.check_returncode()
    record = json.loads(opened.stdout)
    binding = {"host_id": host_id}
    form = ["notification", "form"]
    page = cli([*form, "list", "--stdin"], binding)
    page.check_returncode()
    assert record["id"] in [item["id"] for item in json.loads(page.stdout)["items"]]
    answer = [*form, "answer", record["id"], "--stdin"]
    selection = {**binding, "request_id": "3" * 32, "seen_updated": record["updated"],
                 "action": "choose", "value": "First"}
    denied = cli(answer, selection, {"VAPOR_SESSION_ID": "wrapped-fixture"})
    assert denied.returncode != 0 and not denied.stdout
    current = cli([*form, "show", record["id"], "--stdin"], binding)
    current.check_returncode()
    assert json.loads(current.stdout)["resolution"] is None
    accepted = cli(answer, selection)
    accepted.check_returncode()
    result = json.loads(accepted.stdout)
    assert result["state"] == "resolved" and result["resolution"]["value"] == "First"
    for attempt in (selection, {**selection, "request_id": "4" * 32, "value": "Second"}):
        settled = cli(answer, attempt)
        settled.check_returncode()
        assert json.loads(settled.stdout) == result


# spec[verify files.preview.directory]
def check_person_directory(vapor, home, environment):
    """Exercise the real default loopback admission and one process-bound handle."""
    root = home / "sample"
    root.mkdir(mode=0o700)
    note = root / "review.md"
    content = b"# Trial draft\n"
    note.write_bytes(content)
    command = [vapor, "files", "directory", "--stdin"]
    with subprocess.Popen(
        command, cwd=root, env=environment, stdin=subprocess.PIPE, stdout=subprocess.PIPE
    ) as child:
        def exchange(op, **fields):
            child.stdin.write(json.dumps(dict(op=op, **fields)).encode() + b"\n")
            child.stdin.flush()
            line = bytearray()
            deadline = time.monotonic() + 7
            while not line.endswith(b"\n"):
                remaining = deadline - time.monotonic()
                if remaining <= 0 or not select.select([child.stdout], [], [], remaining)[0]:
                    raise TimeoutError("directory " + op)
                block = os.read(child.stdout.fileno(), 4096)
                assert block and len(line) + len(block) <= 32768
                line.extend(block)
            return json.loads(line)

        try:
            page = exchange("open")
            assert page["kind"] == "page" and page["name"] == "Selected folder"
            entry, = page["entries"]
            assert entry["kind"] == "file" and entry["name"] == note.name
            handle = entry["handle"]
            assert exchange("check", handle=handle) == {"kind": "current", "handle": handle}
            assert exchange("read", handle=handle, index=0) == {
                "kind": "block", "handle": handle, "index": 0,
                "data": base64.b64encode(content).decode(),
            }
            note.write_bytes(b"Replacement\n")
            assert exchange("read", handle=handle, index=0) == {"kind": "unavailable"}
            assert child.wait(timeout=3) == 1
        finally:
            if child.poll() is None:
                child.kill()


def check_opencode_chooser(vapor):
    """Exercise first use with no sign-in, client, models or public network."""
    interact = runpy.run_path(Path(__file__).with_name("opencode-onboarding.py"))["interact"]
    for width in (60, 120):
        with tempfile.TemporaryDirectory(prefix="vapor-opencode-") as home:
            env = dict(HOME=home, TMPDIR=home, PATH="/usr/bin:/bin",
                       TERM="xterm-256color", LANG="C.UTF-8")
            menu = [(b"ollama", b""), (b"openrouter auto", b""), (b"paid per request", b""),
                    (b"openrouter models, usage and credits", b""), (b"choose a source", b"")]
            for answer in (b"\r", b"q\r", b"l\r", b"o\r", b"m\r"):
                steps = [*menu, (b"enter cancels", answer)]
                if answer == b"l\r":
                    # The isolated namespace deliberately has no Ollama server.
                    steps.append((b"start ollama and try again", b""))
                elif answer in (b"o\r", b"m\r"):
                    steps.append((b"weekly usd", b"q\r"))
                interact([str(vapor), "opencode"], env, home, width, steps,
                         1 if answer == b"l\r" else 0, restore=answer in (b"\r", b"q\r"))
                if Path(home, ".local/share/vapor-opencode/allowance.json").exists():
                    raise RuntimeError("Cancelled OpenCode setup saved an allowance")
        print(f"Packaged OpenCode chooser passed at {width} columns.", flush=True)


def run(directory, parent_namespace):
    person_cli = parent_namespace is not None
    if person_cli:
        check_namespace(parent_namespace)
        check_opencode_chooser(directory / "vapor")
        # The edit replay owns this namespace's default loopback port until its host exits.
        lifecycle = Path(__file__).with_name("test-mission-lifecycle.py")
        subprocess.run([sys.executable, lifecycle, directory, "--case", "edit",
                        "--edit-netns", str(parent_namespace)], timeout=170, check=True)
    vapor, daemon = [directory / name for name in ("vapor", "vapord")]
    with tempfile.TemporaryDirectory(prefix="vapor-selection-") as temporary:
        home = Path(temporary).resolve()
        config, profile, project, shim = (
            home / ".config/vapor",
            home / "profile",
            home / "project",
            home / "bin",
        )
        for path in (config, profile, project, shim):
            path.mkdir(parents=True, mode=0o700)
        (config / "host-id").write_text("fixture-host\n")
        (config / "host-id").chmod(0o600)
        fake = shim / "codex"
        fake.write_text(f"#!{sys.executable}\n" + CHILD)
        fake.chmod(0o700)
        # The host creates the genuine local task and launch incarnation. This isolated
        # Rex fixture records placement; the test starts the resulting ordinary wrapper.
        rex = shim / "rex"
        rex.write_text(
            "#!/bin/sh\ncase \" $* \" in *' session ls '*) echo '[]';; *) echo '{}';; esac\n"
        )
        rex.chmod(0o700)
        endpoint = home / "host.sock"
        environment = {
            "HOME": str(home),
            "PATH": str(shim) + os.pathsep + os.defpath,
            "TERM": "xterm",
            "TMPDIR": temporary,
            "TRAIL_DB": str(home / "trail.db"),
            "VAPOR_CODEX_BIN": str(fake),
            "VAPOR_TELEMETRY_DISABLED": "1",
            "DO_NOT_TRACK": "1",
        }
        command = [
            daemon,
            "--state",
            config / "pool.json",
            "--probe-interval-secs",
            "0",
        ]
        if person_cli:
            # The isolated host needs an implicit Mission for its synthetic wrapper.
            environment["VAPOR_KERNEL"] = "on"
        else:
            environment["VAPOR_DAEMON_URL"] = "unix://" + str(endpoint)
            command += ["--socket", endpoint]

        def request(route, body=None, bearer=None):
            conn = (
                http.client.HTTPConnection("127.0.0.1", 7845, timeout=3)
                if person_cli
                else UnixHost(endpoint)
            )
            headers = {"Content-Type": "application/json"}
            if bearer:
                headers["Authorization"] = "Bearer " + bearer
            try:
                conn.request(
                    "GET" if body is None else "POST",
                    route,
                    None if body is None else json.dumps(body),
                    headers,
                )
                reply = conn.getresponse()
                raw = reply.read()
                return reply.status, json.loads(raw) if raw[:1] in (
                    b"{",
                    b"[",
                    b"n",
                ) else None
            finally:
                conn.close()

        with process(command, project, environment):
            token = wait_for(
                lambda: next(
                    (
                        path.read_text().strip()
                        for path in (
                            home / ".local/share/vapor/local-token",
                            config / "local-token",
                        )
                        if path.exists()
                    ),
                    None,
                ),
                "private daemon did not start",
            )
            status, meta = request("/v2/meta")
            assert status == 200 and "selection-disclosure-v1" in {
                f["name"] for f in meta["features"]
            }
            if person_cli:
                assert "local-session-keep-v1" in {f["name"] for f in meta["features"]}
                assert "rex-session-grid-v1" in {f["name"] for f in meta["features"]}
                check_person_mailbox(vapor, project, environment, meta["host"])
                check_person_directory(vapor, home, environment)
            scope = {"host_id": meta["host"], "project": "demo"}
            account = {
                "id": "codex:fixture",
                "provider": "codex",
                "label": "Fixture",
                "config_dir": str(profile),
                "readiness": "ready",
                "active_sessions": 0,
                "active_frontier_sessions": 0,
                "supports_images": True,
            }
            assert request("/v1/accounts", account, token)[0] in (200, 201)
            status, launched = request(
                "/v1/dispatch",
                {
                    **scope,
                    "cwd": str(project),
                    "prompt": "Synthetic setup",
                    "provider": "codex",
                },
                token,
            )
            assert status == 200, ("disposable session setup", status, launched)
            target = launched["task"]["id"]
            scope["project"] = launched["task"]["project"]

            def field(group, verb, body):
                if person_cli:
                    answer = subprocess.run(
                        [vapor, "field", group, verb, "--stdin"],
                        env=environment,
                        cwd=project,
                        input=json.dumps(body),
                        text=True,
                        capture_output=True,
                        timeout=6,
                    )
                    return (
                        (200, json.loads(answer.stdout))
                        if answer.returncode == 0
                        else (400, None)
                    )
                prefix = (
                    "/v1/field/forum-quotes/"
                    if group == "quotes"
                    else "/v2/selection-effects/"
                )
                return request(prefix + verb, body, token)

            body = PASSAGE + ". " + ADJACENT
            status, post = request(
                "/v1/forum/posts?project=" + scope["project"],
                {"title": "Maps", "author_label": "Reader", "body_md": body},
                token,
            )
            assert status == 200
            source = {
                **scope,
                "post_id": post["id"],
                "thread_id": post["thread_id"],
                "body_sha256": hashlib.sha256(body.encode()).hexdigest(),
            }
            status, revision = field("quotes", "prepare", source)
            assert status == 200
            quote = "1" * 32
            assert (
                field(
                    "quotes",
                    "save",
                    {
                        **source,
                        **revision,
                        "request_id": quote,
                        "surface": {
                            "view_id": "forum",
                            "instance_id": "desk",
                            "revision": 1,
                            "component_id": "post",
                        },
                        "start_utf8": 0,
                        "end_utf8": len(PASSAGE.encode()),
                        "comment": "",
                    },
                )[0]
                == 200
            )
            key = {"host_id": scope["host_id"], "request_id": "2" * 32}
            review = {
                **scope,
                **key,
                "source": {
                    "kind": "field_forum_quote",
                    "quote_id": quote,
                    "revision": revision["source_revision"],
                },
                "recipient": {"session_id": target},
            }
            assert field("selection", "prepare", review)[0] != 200
            with process(
                [
                    vapor,
                    "codex",
                    "--task",
                    target,
                    "--no-primer",
                    "--no-auto-approve",
                    "--no-auto-continue",
                    "--approvals",
                    "off",
                ],
                project,
                environment,
            ):
                wait_for(
                    (home / "child-ready").exists, "synthetic recipient did not start"
                )
                preview = wait_for(
                    lambda: field("selection", "prepare", review)[1],
                    "wrapper did not enroll",
                )
                assert preview["line"] == "Vapor: " + PASSAGE
                assert preview["destination"]["payer"] == "codex:fixture"
                assert not (home / "input").exists()
                consent = {
                    **key,
                    "receipt": preview["receipt"],
                    "operation": "disclose_to_existing_model",
                }
                assert field("selection", "confirm", consent)[1]["phase"] == "queued"
                wait_for(
                    lambda: field("selection", "status", key)[1]["phase"]
                    == "delivered",
                    "missing wrapper settlement",
                )
                assert field("selection", "confirm", consent)[1]["phase"] == "delivered"
                assert (home / "turns").read_text().splitlines() == [
                    "Vapor: " + PASSAGE
                ]
                assert ADJACENT.encode() not in (home / "input").read_bytes()
                # spec[verify list.one]
                if person_cli:
                    # Keep this synthetic wrapper only after its disclosure is settled.
                    code, tasks = request("/v1/tasks", bearer=token)
                    assert code == 200
                    current, = [task for task in tasks if task["id"] == target]
                    subject = {
                        "host_id": meta["host"],
                        "task_id": target,
                        "session_id": current["session_id"],
                        "created_at_secs": current["created_at_secs"],
                    }
                    code, kept = request(
                        "/v2/missions/keep",
                        {"request_id": "keep-one-list", "subject": subject},
                        token,
                    )
                    assert code == 200 and kept["subject"] == subject
                    marker = "kept/" + kept["mission"]
                    args = [vapor, "sessions"]
                    listed = subprocess.check_output(
                        args, env=environment, cwd=project, text=True, timeout=10,
                    )
                    ids = [line.split()[0] for line in listed.splitlines() if line.strip()]
                    assert ids.count(marker) == 1 and ids.count(target) == 1
                    # Session processes cannot discover a person's kept Missions.
                    scoped = subprocess.run(
                        args, env=environment | {"VAPOR_SESSION_ID": subject["session_id"]},
                        cwd=project, text=True, capture_output=True, timeout=10,
                    )
                    assert marker not in scoped.stdout and marker not in scoped.stderr
                    assert (home / "turns").read_text().splitlines() == ["Vapor: " + PASSAGE]
                    print("Verified a kept Mission and live session in one packaged CLI list.")
    print(
        "The reviewed Field selection reached exactly one existing wrapper turn; replay returned its original disposition."
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "package",
        type=Path,
        help="extracted binary directory or verified release archive",
    )
    parser.add_argument(
        "--person-cli",
        type=int,
        metavar="PARENT_NETNS_INODE",
        help="exercise the personal CLI after unshare; supply the calling network namespace inode",
    )
    args = parser.parse_args()
    package = args.package.resolve()
    if package.is_dir():
        run(package, args.person_cli)
    else:
        with tempfile.TemporaryDirectory(prefix="vapor-selection-package-") as folder:
            with tarfile.open(package) as archive:
                archive.extractall(folder, filter="data")
            (directory,) = Path(folder).iterdir()
            run(directory, args.person_cli)

        # The workflow can run against a checkout from before session approval.
        # Keep the archive journeys in the checkout and share its isolated namespace.
        approval = Path(__file__).with_name("test-session-approval.py")
        subprocess.run([sys.executable, approval, *sys.argv[1:]], check=True)
        if args.person_cli is not None:
            feedback = Path(__file__).with_name("test-field-feedback-package.py")
            subprocess.run([sys.executable, feedback, str(package), str(args.person_cli)], check=True)


if __name__ == "__main__":
    main()
