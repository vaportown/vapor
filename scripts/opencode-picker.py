#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Run the pinned OpenCode picker in a private terminal with a synthetic OpenRouter.

python3 -I scripts/opencode-picker.py /path/to/opencode [path/to/vapor-test-executable]

Use a verified OpenCode 2.6.4 binary in an environment that allows only loopback.
"""

import base64
import json
import runpy
import secrets
import select
import sqlite3
import subprocess
import sys
import tempfile
import threading
from contextlib import closing, contextmanager
from http.client import HTTPConnection
from http.server import ThreadingHTTPServer
from pathlib import Path

HERE = Path(__file__).resolve().parent
protocol = runpy.run_path(str(HERE / "opencode-protocol.py"))
interact = runpy.run_path(str(HERE / "opencode-onboarding.py"))["interact"]
require, wait_for = protocol["require"], protocol["wait_for"]
SESSION = "ses_" + "a" * 26
FIRST, SECOND = "fixture/one", "fixture/two"


class Router(protocol["Router"]):
    def do_GET(self):
        self.server.paths.append(self.path)
        if self.path != "/api/v1/models/user?output_modalities=all":
            self.send_error(404)
            return
        self.send_json({"data": [{"id": model} for model in self.server.offers]})

    def answer(self, body, attempt):
        self.server.limits.append(body.get("max_completion_tokens"))
        if attempt == 3:
            # A shell call must wait for the person even after changing models.
            return super().answer(body, 1)
        return {"content": f"answer-{attempt}"}, "stop"


def profile(home, router):
    config = json.loads((HERE.parent / "crates/vapor/src/command/opencode/policy.json").read_text())
    config["model"] = "openrouter/" + FIRST
    config["agents"]["build"] = {"model": config["model"]}
    config["enabled_providers"] = ["openrouter"]
    config["provider"] = {"openrouter": {
        "options": {"baseURL": f"http://127.0.0.1:{router.server_port}/api/v1", "apiKey": "fixture"},
        "models": {key: {"name": key.split("/")[1], "limit": {"context": 64000, "output": limit}}
                   for key, limit in router.offers.items()},
    }}
    return dict(PATH="/usr/bin:/bin", TERM="xterm-256color", LANG="en_US.UTF-8", HOME=home, TMPDIR=home,
                XDG_CONFIG_HOME=home+"/config", XDG_DATA_HOME=home+"/data",
                XDG_CACHE_HOME=home+"/cache", XDG_STATE_HOME=home+"/state",
                OPENCODE_DISABLE_AUTOUPDATE="1", OPENCODE_DISABLE_MODELS_FETCH="1",
                OPENCODE_DISABLE_PROJECT_CONFIG="1", OPENCODE_CONFIG_PROJECT_DISABLE="1",
                OPENCODE_DISABLE_CLAUDE_CODE="1", OPENCODE_CONFIG_CONTENT=json.dumps(config),
                HTTP_PROXY="http://127.0.0.1:1", HTTPS_PROXY="http://127.0.0.1:1",
                NO_PROXY="127.0.0.1,localhost")


@contextmanager
def server(binary, home, router):
    env = dict(profile(home, router), OPENCODE_PASSWORD=secrets.token_hex())
    auth = base64.b64encode(("opencode:" + env["OPENCODE_PASSWORD"]).encode()).decode()
    with subprocess.Popen([binary, "serve", "--stdio", "--port", "0"], env=env, cwd=home,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as proc:
        try:
            require(select.select([proc.stdout], [], [], 15)[0], "OpenCode startup timed out")
            url = json.loads(proc.stdout.readline(1024))["url"].rstrip("/")
            port = int(url.rsplit(":", 1)[1])
            require(url == f"http://127.0.0.1:{port}" and 0 < port <= 65535, "Expected a loopback server")

            def api(path, body=None, status=200):
                with closing(HTTPConnection("127.0.0.1", port, timeout=15)) as client:
                    client.request("GET" if body is None else "POST", "/api/" + path,
                                   None if body is None else json.dumps(body),
                                   {"Content-Type": "application/json", "Authorization": "Basic " + auth})
                    response = client.getresponse()
                    require(response.status == status, f"{path} returned {response.status}")
                    return json.loads(response.read() or b"null")

            require(api("info")["version"] == "2.6.4", "Expected OpenCode 2.6.4")
            # The client can offer a built-in model before the selected provider loads.
            wait_for(lambda: api("model/default")["data"],
                     lambda m: m and m["providerID"] == "openrouter" and m["id"] == FIRST)
            rows = api("model")["data"]
            require({(m["providerID"], m["id"]) for m in rows if m["enabled"]} ==
                    {("openrouter", model) for model in router.offers}, "Unexpected model choices")
            yield api, [binary, "--server", url, "--session=" + SESSION], env
        finally:
            proc.stdin.close()
            proc.wait(timeout=15)


def history(home):
    path = Path(home, "data/opencode/opencode.db")
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        row, = db.execute("SELECT directory, model FROM session_v2 WHERE id=?", (SESSION,))
        require(Path(row[0]).samefile(home) and json.loads(row[1])["id"] == SECOND,
                "Session lost its folder or selected model")
        rows = list(db.execute("""
            SELECT m.type, m.data, p.data FROM session_message m
            LEFT JOIN session_part p ON p.message_id=m.id AND p.session_id=m.session_id AND p.type='text'
            WHERE m.session_id=? ORDER BY m.seq, p.ordinal
        """, (SESSION,)))
    require([json.loads(data)["text"] for kind, data, _ in rows if kind == "user"] ==
            ["First", "Next", "Review", "Interrupt"], "Conversation lost or repeated a request")
    turns = [(json.loads(data)["finish"], json.loads(part)["text"] if part else None)
             for kind, data, part in rows if kind == "assistant"]
    require(turns == [("stop", "answer-1"), ("stop", "answer-2"), ("error", None), ("error", "answer-4")],
            "Expected two answers, a blocked tool, and an interrupted text part")
    require([json.loads(data)["outcome"] for kind, data, _ in rows if kind == "idle"] ==
            ["succeeded", "succeeded", "interrupted", "interrupted"], "Unexpected turn outcomes")


def rejected_model(api):
    # OpenCode accepts the session, then reports an unavailable model without an answer.
    result = api("session", {"model": {"providerID": "openrouter", "id": "fixture/missing"}})
    other = "session/" + result["data"]["id"]
    api(other + "/prompt", dict(text="Invalid", id="msg_invalid"))
    rows = wait_for(lambda: api(other + "/message")["data"],
                    lambda rows: rows and rows[0]["type"] == "idle")
    require([row["type"] for row in rows] == ["idle", "user"] and rows[0]["outcome"] == "failed",
            "An unavailable model produced an answer")


# [sessions.reopen] A new default alone cannot replace a session's retired model.
def retire(binary, home, router):
    del router.offers[SECOND]
    path = "session/" + SESSION
    with server(binary, home, router) as (api, _, _):
        before = api(path)["data"]
        require(before["id"] == SESSION and Path(before["location"]["directory"]).samefile(home)
                and not before.get("parentID") and before["model"]["id"] == SECOND
                and before["time"]["idle"] >= before["time"]["busy"], "Expected the original idle session")
        messages = api(path + "/message")["data"]
        choice = {"model": {"providerID": "openrouter", "id": FIRST}}
        api(path + "/model", choice, 204)
        after = api(path)["data"]
        require(after["id"] == SESSION and after["model"]["id"] == FIRST
                and after["model"]["providerID"] == "openrouter", "Selected model did not take effect")
        switch, *prior = api(path + "/message")["data"]
        require(switch["type"] == "model-switched" and prior == messages, "Switch changed the conversation")


# [prompt.choice] [prompt.models] [sessions.open]
def exercise(binary, home, router):
    # The launch choice wins over a conflicting project and recent selection.
    Path(home, "opencode.json").write_text(json.dumps({
        "model": "openrouter/" + SECOND,
        "permissions": [dict(action="*", resource="*", effect="allow")],
    }))
    recent = Path(home, "state/opencode/model.json")
    recent.parent.mkdir(parents=True)
    recent.write_text(json.dumps({"recent": [{"providerID": "openrouter", "modelID": SECOND}]}))
    router.offers = {FIRST: 1024, SECOND: 2048}
    with server(binary, home, router) as (_, command, terminal):
        interact(command + ["--prompt=First"], terminal, home, 120, [
            (b"answer-1", b"/models"), (b"switch model", b"\r"),
            (b"favorite", b"two"), (b"favorite", b"\r"), (b"default", b"\r"),
            (b"commands", b"Next"), (b"next", b"\r"), (b"answer-2", b"\x03\x03"),
        ], 0)
    require(router.models == [FIRST, SECOND], "The picker sent a different model or an extra request")

    path = "session/" + SESSION
    with server(binary, home, router) as (api, _, _):
        rejected_model(api)
        require(api(path)["data"]["model"]["id"] == SECOND, "Restart changed the selected model")
        api(path + "/prompt", dict(text="Review", id="msg_fixture3"))
        request, = wait_for(lambda: api(path + "/permission")["data"], bool)
        require(request["action"] == "shell" and request["metadata"]["required"] and not request.get("save"),
                "Changing the model widened permissions")
        require(api(path + "/interrupt", {})["interrupted"], "Permission did not cancel")
        require(not api(path + "/permission")["data"], "Cancelled permission survived")
        api(path + "/prompt", dict(text="Interrupt", id="msg_fixture4"))
        try:
            require(router.streaming.wait(15), "Missing fourth stream")
            # Wait for OpenCode to copy the fragment before cancelling the stream.
            wait_for(lambda: api(path + "/message")["data"],
                     lambda rows: rows[0].get("content") == [{"type": "text", "text": "answer-4"}])
            require(api(path + "/interrupt", {})["interrupted"], "Stream did not stop")
        finally:
            router.release.set()
        require(router.late.wait(5), "Missing interrupted generation")
        wait_for(lambda: api(path + "/message")["data"],
                 lambda rows: rows[0]["type"] == "idle" and rows[0]["outcome"] == "interrupted")
    history(home)
    retire(binary, home, router)
    require(router.models == [FIRST, SECOND, SECOND, SECOND], "Restart used the wrong model")
    require(router.limits == [1024, 2048, 2048, 2048], "A request used another model's output limit")
    discovery = "/api/v1/models/user?output_modalities=all"
    chat = "/api/v1/chat/completions"
    require(router.paths == [discovery, chat, chat] * 2 + [discovery], "Unexpected provider requests")


def broker(binary, unit, home):
    # Exercise the shipping broker with the test build's loopback OpenRouter.
    staged = Path(home, "bin")
    staged.mkdir()
    (staged / "opencode").symlink_to(binary)
    root = Path(home, "paid")
    env = dict(HOME=home, TMPDIR=home, PATH=f"{staged}:/usr/bin:/bin", TERM="xterm-256color",
               LANG="en_US.UTF-8", VAPOR_TEST_OPENCODE_ROOT=str(root), VAPOR_TEST_OPENCODE_PICKER="1")
    args = [str(unit), "--ignored", "--quiet", "--nocapture", "--exact",
            "command::opencode::broker::tests::standalone_openrouter"]
    interact(args, env, home, 120, [
        (b"more models", b"m\r"), (b"z-ai/glm-5.3-flash", b""),
        (b"allow these switches", b"n\r"),
        (b"more models", b"m\r"), (b"allow these switches", b"y\r"),
        (b"fixture-result", b"/models"), (b"switch model", b"\r"),
        (b"favorite", b"glm"), (b"favorite", b"\r"), (b"default", b"\r"),
        (b"commands", b"Next"), (b"next", b"\r"), (b"switched-result", b"\x03\x03"),
        (b"more models", b"y\r"), (b"switched-result", b"\x03\x03"),
    ], 0)
    receipt = json.loads((root / "allowance.json").read_bytes())
    require(receipt["pending"] is None and receipt["spent"] == 6_000_000
            and receipt["last"]["model"] == "z-ai/glm-5.3-flash", "Incorrect charge after resume")


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory() as home, ThreadingHTTPServer(("127.0.0.1", 0), Router) as router:
        router.provider, router.base = "openrouter", "/api/v1"
        router.paths, router.models, router.receipts, router.limits = [], [], {}, []
        router.streaming, router.release, router.late = threading.Event(), threading.Event(), threading.Event()
        worker = threading.Thread(target=router.serve_forever, daemon=True)
        worker.start()
        try:
            exercise(binary, home, router)
        finally:
            router.shutdown()
            worker.join()
    if len(sys.argv) == 3:
        with tempfile.TemporaryDirectory() as home:
            broker(binary, Path(sys.argv[2]).resolve(strict=True), home)
    print("OpenCode honored model choices across restart, review, interruption, and model retirement.")
