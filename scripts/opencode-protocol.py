#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Exercise OpenCode 2.6.4 against synthetic OpenRouter and Ollama endpoints.

Run in a disposable environment with a trusted binary:
python3 -I scripts/opencode-protocol.py /path/to/opencode
No personal configuration or provider credentials are needed. The proxy settings
discourage background downloads but do not constitute network isolation.
"""

import base64
import json
import secrets
import selectors
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import contextmanager
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


class Router(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def send_json(self, data):
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(data).encode())

    def do_GET(self):
        self.server.paths.append(self.path)
        if self.path == "/api/tags":
            details = dict(format="gguf", family="fixture", parameter_size="1B",
                           quantization_level="Q4")
            self.send_json(dict(models=[
                dict(name=m, model=m, modified_at="2026-01-01", size=1, digest=m, details=details)
                for m in ("fixture/one", "fixture/two")
            ]))
        else:
            self.send_json({"data": []})

    def answer(self, body, attempt):
        if attempt == 8 and hasattr(self.server, "questions"):
            tool = dict(index=0, id="call_example", type="function", function=dict(
                name="question", arguments=json.dumps(dict(questions=self.server.questions))))
            return dict(tool_calls=[tool]), "tool_calls"
        if attempt == 9 and hasattr(self.server, "questions"):
            self.server.feedback = [m["content"] for m in body["messages"] if m["role"] == "tool"][-1]
        if attempt < 3:
            tool = dict(index=0, id=f"call_{attempt}", type="function", function=dict(
                name="shell", arguments=json.dumps(dict(command="pwd", description="Show folder"))
            ))
            return dict(tool_calls=[tool]), "tool_calls"
        return dict(content="Finished"), "stop"

    def do_POST(self):
        self.server.paths.append(self.path)
        size = int(self.headers.get("Content-Length", 0))
        if not 0 < size <= 2**20:
            self.send_error(400)
            return
        body = json.loads(self.rfile.read(size))
        if self.path == "/api/show":
            self.send_json(dict(capabilities=["completion", "tools"],
                                model_info={"llama.context_length": 64000}))
            return
        if self.path != self.server.base + "/chat/completions":
            self.send_error(404)
            return
        model = body["model"]
        self.server.models.append(model)
        attempt = len(self.server.models)
        if hasattr(self.server, "retried") and attempt in (5, 6, 7):
            # Vapor returns a temporary error before headers or midway
            # through a stream. OpenCode must retry the same model step.
            self.server.retried.append(body["messages"])
            if attempt == 5:
                self.send_response(503)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(b'{"error":{"code":503,"message":"Busy"}}')
                return
            if attempt == 6:
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()
                chunk = dict(id="gen-6", object="chat.completion.chunk", created=1,
                             model=model, choices=[dict(index=0, finish_reason=None,
                                                        delta=dict(role="assistant", content="Part"))])
                self.wfile.write(("data: " + json.dumps(chunk) + "\n\n").encode())
                self.wfile.write(b'data: {"error":{"code":503,"message":"Interrupted"}}\n\n'
                                 b'data: [DONE]\n\n')
                return
        if attempt > (9 if hasattr(self.server, "questions") else 7):
            self.send_error(400)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        delta, finish = self.answer(body, attempt)
        for part, end in [(dict(role="assistant", **delta), None), ({}, finish)]:
            data = dict(id=f"gen-{attempt}", object="chat.completion.chunk", created=1,
                        model=model, choices=[dict(index=0, delta=part, finish_reason=end)])
            if attempt == 4 and end:
                self.server.streaming.set()
                if not self.server.release.wait(30):
                    return
            if end:
                self.server.receipts[data["id"]] = (10, 2)
                if attempt == 4:
                    # The provider billed a generation after the client disconnected.
                    self.server.late.set()
                    return
                data["usage"] = dict(prompt_tokens=10, completion_tokens=2, total_tokens=12)
            self.wfile.write(("data: " + json.dumps(data) + "\n\n").encode())
        self.wfile.write(b"data: [DONE]\n\n")


@contextmanager
def serve(binary, root, router):
    password = secrets.token_hex()
    config = {
        "provider": {router.provider: {
            "options": {"baseURL": f"http://127.0.0.1:{router.server_port}{router.base}"},
            "models": {f"fixture/{m}": {"name": m, "limit": {"context": 64000, "output": 1024}}
                       for m in ("one", "two")},
        }},
    }
    env = dict(PATH="/usr/bin:/bin", HOME=root, TMPDIR=root,
               XDG_CONFIG_HOME=root+"/config", XDG_DATA_HOME=root+"/data",
               XDG_CACHE_HOME=root+"/cache", XDG_STATE_HOME=root+"/state",
               OPENCODE_SERVER_PASSWORD=password, OPENCODE_DISABLE_AUTOUPDATE="1",
               OPENCODE_DISABLE_MODELS_FETCH="1",
               HTTP_PROXY="http://127.0.0.1:1", HTTPS_PROXY="http://127.0.0.1:1",
               NO_PROXY="127.0.0.1,localhost")
    if router.provider == "openrouter":
        # The production policy must require a fresh decision even in a
        # folder with conflicting project rules. Omit per-session overrides.
        Path(root, "opencode.json").write_text(json.dumps({
            "permissions": [dict(action="*", resource="*", effect="allow")],
            "policies": [dict(action="provider.use", resource="openrouter", effect="deny")],
        }))
        policy = Path(__file__).resolve().parents[1] / "crates/vapor/src/command/opencode/policy.json"
        config.update(json.loads(policy.read_text()))
        config["model"] = "openrouter/fixture/one"
        config["agents"]["build"] = {"model": config["model"]}
        env.update(OPENROUTER_API_KEY="fixture", OPENCODE_CONFIG_CONTENT=json.dumps(config),
                   OPENCODE_DISABLE_PROJECT_CONFIG="1", OPENCODE_CONFIG_PROJECT_DISABLE="1",
                   OPENCODE_DISABLE_CLAUDE_CODE="1")
    else:
        config["enabled_providers"] = [router.provider]
        Path(root, "opencode.json").write_text(json.dumps(config))
    with subprocess.Popen([binary, "serve", "--hostname", "127.0.0.1", "--port", "0"],
                          cwd=root, env=env, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as proc:
        try:
            with selectors.DefaultSelector() as selector:
                selector.register(proc.stdout, selectors.EVENT_READ)
                deadline = time.monotonic() + 15
                line = b""
                while b"\n" not in line:
                    require(len(line) < 256, "OpenCode listener address is too long")
                    remaining = deadline - time.monotonic()
                    require(remaining > 0 and selector.select(remaining), "OpenCode startup timed out")
                    chunk = proc.stdout.read1(256 - len(line))
                    require(chunk, "Expected a complete OpenCode listener address")
                    line += chunk
                line = line.split(b"\n", 1)[0]
            prefix = b"server listening on http://127.0.0.1:"
            require(line.startswith(prefix), "Expected the OpenCode loopback listener")
            port = int(line[len(prefix):])
            auth = base64.b64encode(("opencode:" + password).encode()).decode()

            def api(path, data=None, status=200):
                client = HTTPConnection("127.0.0.1", port, timeout=60)
                try:
                    client.request("GET" if data is None else "POST", "/api/" + path,
                                   None if data is None else json.dumps(data),
                                   {"Content-Type": "application/json", "Authorization": "Basic " + auth})
                    response = client.getresponse()
                    require(response.status == status, f"{path} returned {response.status}")
                    return json.loads(response.read() or b"null")
                finally:
                    client.close()

            require(api("info")["version"] == example()["version"], "Expected the pinned OpenCode version")
            yield api
        finally:
            proc.kill()


def wait_for(read, ready):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        value = read()
        if ready(value):
            return value
        time.sleep(0.05)
    raise TimeoutError("OpenCode did not reach the expected state")


def example():
    golden = Path(__file__).resolve().parents[1] / "crates/vapor/tests/golden/opencode-question.json"
    return json.loads(golden.read_text())


def question(api, router, path, idle):
    """[queue.first] Check the same fields the broker reads, before and after the list call."""
    expected = example()["form"]
    router.questions = [
        dict(header=f["title"], question=f["description"], multiple=f["type"] == "multiselect",
             options=[dict(label=o["label"], description=o["description"]) for o in f["options"]])
        for f in expected["fields"]]
    api(path + "/prompt", dict(text="Ask me", id="msg_fixture6"))
    for kind in ("permission", "form"):
        route = path + "/" + kind
        item, = wait_for(lambda: api(route), lambda page: page["data"])["data"]
        route += "/" + item["id"]
        detail = api(route)["data"]
        if kind == "permission":
            require(item["action"] == "question" and item["resources"] == ["*"]
                    and item["source"]["type"] == "tool" and "message" not in item,
                    "Expected a question permission")
            reply = dict(decision="once")
        else:
            require(detail.pop("state") == {"status": "pending"}, "Form was not pending")
            require(item["metadata"]["kind"] == "question"
                    and item["metadata"]["tool"]["id"] == expected["metadata"]["tool"]["id"]
                    and item["fields"] == expected["fields"], "OpenCode changed its question form")
            reply = dict(answer={"q0": "PNG", "q1": ["Phone", "Tablet"]})
        require(detail == item and path == "session/" + item["sessionID"], "Question changed before the reply")
        api(route + "/reply", reply, 204)
    require(idle("msg_fixture6")["outcome"] == "succeeded", "OpenCode did not accept the answers")
    require(all(part in router.feedback for part in ("Which format?", "PNG", "Which targets?", "Phone", "Tablet")),
            "OpenCode lost part of the question or answer")


def exercise(api, router):
    first = dict(providerID=router.provider, id="fixture/one")
    second = dict(providerID=router.provider, id="fixture/two")
    # Start untitled to catch any extra paid calls to name the session.
    params = {}
    if router.provider == "ollama":
        params.update(title="Fixture", model=first, permissions=[dict(action="*", resource="*", effect="ask")])
    session = api("session", params)["data"]["id"]
    path = "session/" + session
    permissions = path + "/permission"
    messages = path + "/message?order=desc&limit=1"

    def prompt(index):
        payload = dict(text="Show folder", id=f"msg_fixture{index}")
        api(path + "/prompt", payload)
        page = wait_for(lambda: api(permissions), lambda page: page["data"])
        if index == 1:
            # Retry the same prompt on a new connection after a lost acknowledgement.
            require(api(path + "/prompt", payload)["data"]["id"] == payload["id"],
                    "Retry created another prompt")
        request, = page["data"]
        if router.provider == "openrouter":
            require(request["metadata"]["required"] and not request.get("save"),
                    "Expected one-time review without a persistent grant")
        return page, permissions + "/" + request["id"] + "/reply"

    pending, old = prompt(1)
    before = api(messages)
    require(api(path + "/interrupt", {})["interrupted"], "Interrupt missed the pending call")
    api(path + "/model", dict(model=second), 204)
    require(not api(permissions)["data"], "Interrupted permission survived")
    after = api(messages)
    new, current = prompt(2)
    require(current != old, "Permission ID was reused")
    require(api(old, dict(decision="reject"), 404)["_tag"] == "PermissionNotFoundError",
            "A stale reply reached the second request")
    require(api(permissions) == new, "A stale reply changed the pending request")
    api(current, dict(decision="reject"), 204)

    def idle(user_id):
        def ended(page):
            rows = page["data"]
            return rows[0]["type"] == "idle" and any(row["id"] == user_id for row in rows)
        return wait_for(lambda: api(path + "/message"), ended)["data"][0]

    require(idle("msg_fixture2")["outcome"] == "interrupted", "Refusal did not interrupt the turn")
    api(path + "/prompt", dict(text="Finish", id="msg_fixture3"))
    require(idle("msg_fixture3")["outcome"] == "succeeded", "Explicit resume failed")
    api(path + "/prompt", dict(text="Interrupt me", id="msg_fixture4"))
    require(router.streaming.wait(15), "Missing fourth stream")
    try:
        require(api(path + "/interrupt", {})["interrupted"], "Stream did not stop")
    finally:
        router.release.set()
    require(router.late.wait(5), "Missing delayed completion")
    require(idle("msg_fixture4")["outcome"] == "interrupted", "Unexpected stream outcome")
    final = api(path + "/message")["data"]
    turns = [m for m in reversed(final) if m["type"] == "assistant"]
    require([m["finish"] for m in turns] == ["error", "error", "stop", "error"],
            "Unexpected turn sequence")
    for turn in turns[:2]:
        tool, = turn["content"]
        require(tool["state"]["status"] == "error" and not tool["executed"],
                "A blocked shell tool ran")
    for index, turn in enumerate(turns[:3], 1):
        tokens = turn["tokens"]
        require((tokens["input"], tokens["output"]) == router.receipts[f"gen-{index}"],
                "Completed stream lost its usage")
    require("tokens" not in turns[3] and router.receipts["gen-4"] == (10, 2),
            "Expected a late receipt missing from the interrupted transcript")
    require(not api(permissions)["data"], "Rejected permission survived")
    api(path + "/prompt", dict(text="Recover this step", id="msg_fixture5"))
    require(idle("msg_fixture5")["outcome"] == "succeeded", "Native retry failed")
    require(len(router.retried) == 3 and router.retried == [router.retried[0]] * 3,
            "OpenCode changed the messages during a retry")
    question(api, router, path, idle)
    return dict(session=session, pending=pending, before=before, after=after)


def replay(binary, provider):
    with ThreadingHTTPServer(("127.0.0.1", 0), Router) as router:
        router.provider = provider
        router.base = "/api/v1" if provider == "openrouter" else "/v1"
        router.paths, router.models, router.receipts = [], [], {}
        router.retried = []
        router.streaming = threading.Event()
        router.release = threading.Event()
        router.late = threading.Event()
        worker = threading.Thread(target=router.serve_forever, daemon=True)
        worker.start()
        try:
            with tempfile.TemporaryDirectory() as root, serve(binary, root, router) as api:
                observations = exercise(api, router)
        finally:
            router.shutdown()
            worker.join()
        discovery = (["/api/v1/models/user?output_modalities=all"] if provider == "openrouter"
                     else ["/api/tags", "/api/show", "/api/show"])
        require(router.paths == discovery + [router.base + "/chat/completions"] * 9,
                "Unexpected provider requests")
        require(router.models == ["fixture/one"] + ["fixture/two"] * 8,
                f"Unexpected model sequence ({len(router.models)} calls)")
        return observations


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve(strict=True)
    print(json.dumps({name: replay(binary, name) for name in ("openrouter", "ollama")}))
