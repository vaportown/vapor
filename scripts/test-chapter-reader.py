# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Exercise a packaged chapter reader with a private host and synthetic transcript."""
import base64
import json
import os
from pathlib import Path
import runpy
import select
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlencode

UnixHTTP = runpy.run_path(str(Path(__file__).with_name("test-trail.py")))["UnixHTTP"]


def wrapper_fixture():
    """Register only the child. The parent remains the local reader."""
    home = Path.home()
    headers = {"Content-Type":"application/json", "Authorization":"Bearer " + (home / "local-token").read_text().strip()}
    for message in sys.stdin:
        route, body = json.loads(message)
        assert route in ("/v1/sessions/adopt", "/v2/events/reports")
        if route == "/v1/sessions/adopt":
            body["pid"] = os.getpid()
        client = UnixHTTP(home / "v.sock")
        try:
            client.request("POST", route, json.dumps(body), headers)
            response = client.getresponse()
            assert response.status == 200, (route, response.status)
            result = json.loads(response.read())
        finally:
            client.close()
        if route == "/v1/sessions/adopt":
            # Even a wrapper with the fixture token cannot read as its person.
            client = UnixHTTP(home / "v.sock")
            try:
                fields = {"host_id":body["host_id"], "task_id":result["id"], "session_id":body["session_id"]}
                client.request("GET", "/v1/history/chapters?" + urlencode(fields), headers=headers)
                assert client.getresponse().status == 403
            finally:
                client.close()
        print(json.dumps(result), flush=True)


# spec[verify session.timeline.one-across-harnesses]
def switched_session(api, post, home, host, first, second, turn):
    wrapper = "switch-sample"

    def adopt(name, native, session=wrapper):
        return post("/v1/sessions/adopt", {
            "host_id":host, "provider":name, "account_id":name + ":sample",
            "session_id":session, "native_session_id":native, "cwd":str(home),
        })

    def switch(epoch, before, after):
        post("/v2/events/reports", {
            "id":f"switch-{epoch}", "type":"session.switch.committed", "event":{
                "type":"handoff_committed", "session_id":wrapper, "swap_epoch":epoch,
                "from_account":before + ":sample", "to_account":after + ":sample",
                "to_provider":after, "committed_at_secs":int(time.time()),
            },
        })

    a, prior = first
    b, active = second
    task = adopt("claude", a)
    query = {"task_id":task["id"], "session_id":wrapper, "host_id":host}

    def read(**values):
        return api("GET", "/v1/history/chapters?" + urlencode(query | values))

    assert read(timeline=prior)["earlier"] == []
    switch(1, "claude", "codex")
    assert adopt("codex", b)["id"] == task["id"]
    assert "earlier" not in read()
    denied = {"state":"unavailable", "reason":"scope_changed"}
    assert read(timeline=prior) == denied
    assert read(timeline=active, host_id="other") == denied
    assert read(timeline=active, earlier="codex:" + "f" * 24, expand=1) == denied
    together = read(timeline=active)
    assert [row["trail_session_id"] for row in together["earlier"]] == [prior], together
    older = read(timeline=active, earlier=prior, expand=1)
    assert [row["turn"] for row in older["earlier"][0]["chapters"][0]["turns"]] == [1, 2]
    assert all("turns" not in row for row in older["chapters"])
    neighbor = adopt("codex", b, "switch-neighbor")
    assert neighbor["title"] == task["title"]
    assert read(timeline=active, task_id=neighbor["id"], session_id="switch-neighbor")["earlier"] == []
    switch(2, "codex", "claude")
    assert adopt("claude", a)["id"] == task["id"]
    back = read(timeline=prior)
    assert [row["trail_session_id"] for row in back["earlier"]] == [active], back
    assert back["trail_session_id"] == prior
    assert read(timeline=active, earlier=prior, expand=1) == denied
    assert api("GET", "/v1/history/turn?" + urlencode(turn | query))["state"] == "unavailable"
    api("POST", "/v1/history/forget", {"session_id":active})
    assert read(timeline=prior)["earlier"] == []
    assert read(timeline=prior, earlier=active, expand=1) == denied
    print("Read both conversations, returned to the first once and withdrew the other.")


def selected_media(api, home, host, provider, native, session, caption):
    task = api("POST", "/v1/sessions/adopt", {"pid":0, "provider":provider, "account_id":"example",
               "host_id":host, "session_id":session, "native_session_id":native, "cwd":str(home)})
    selection = {"task_id":task["id"], "session_id":session}
    ready = api("GET", "/v1/history/chapters?" + urlencode(selection | {"host_id":host}))
    assert ready["state"] == "ready" and ready["trail_session_id"].startswith(provider + ":"), ready
    selection["trail_session_id"] = ready["trail_session_id"]
    compact = api("POST", "/v1/history/session-summaries",
                  {"host_id":host, "tasks":[selection | {"reply_excerpt":True}]})
    excerpt = compact["sessions"][0]["reply_excerpt"]
    assert excerpt["summary"] == caption, excerpt
    assert excerpt["exchange_id"] == ready["latest_turn"]["exchange_id"]
    turn = selection | {"host_id":host, "turn":1, "exchange_id":excerpt["exchange_id"]}
    full = api("GET", "/v1/history/turn?" + urlencode(turn))
    assert full["state"] == "ready"
    assert "base64" not in json.dumps([full, compact])
    return turn, full


def codex_media(api, home, host, trail, env, image, claude):
    # spec[verify summary.media.extract] spec[verify summary.final.fallback]
    native = "00000000-0000-4000-8000-000000000088"
    video = base64.b64encode(b"\x00\x00\x00\x10ftypisom0000").decode()
    placeholder = "Unable to render here."
    content = [
        {"type":"output_text", "text":placeholder},
        {"type":"output_video", "video_url":"data:video/mp4;base64," + video, "caption":"Flow over time"},
        {"type":"output_text", "text":"```mermaid\ngraph LR\nA-->B\n```"},
        {"type":"image", "image_url":"https://example.invalid/image.png", "alt":"External preview"},
    ]
    records = [
        ("session_meta", {"id":native}),
        ("turn_context", {"turn_id":"one"}),
        ("event_msg", {"type":"user_message", "id":"prompt", "message":"Present the results."}),
        ("response_item", {"type":"image_generation_call", "status":"completed", "result":image}),
        ("response_item", {"type":"message", "role":"assistant", "phase":"commentary", "content":[
            {"type":"output_image", "image_url":"data:image/png;base64," + image, "alt":"Old preview"}]}),
        ("response_item", {"type":"message", "role":"assistant", "phase":"final_answer", "content":content}),
        # A text-only completion can follow the native answer in a block array.
        ("event_msg", {"type":"turn_complete", "turn_id":"one",
                       "last_agent_message":[{"type":"output_text", "text":placeholder}]}),
    ]
    transcript = home / ".codex" / "sessions" / ("rollout-" + native + ".jsonl")
    transcript.parent.mkdir(parents=True, exist_ok=True)
    transcript.write_text("".join(
        json.dumps({"type":kind, "timestamp":f"2026-12-15T00:00:{i:02}Z", "payload":payload}) + "\n"
        for i, (kind, payload) in enumerate(records)))
    subprocess.run([trail, "sync", "--codex", transcript], env=env,
                   stdout=subprocess.DEVNULL, check=True, timeout=15)
    turn, full = selected_media(api, home, host, "codex", native, "codex-media", "3 attachments · Flow over time")
    assert full["response"] == placeholder
    assert [(a["kind"], a["label"]) for a in full["attachments"]] == [
        ("image", "Image"), ("video", "Flow over time"), ("diagram", "Diagram")]
    for attachment in full["attachments"]:
        captured = turn | {"expected_revision":full["source_revision"], "attachment_id":attachment["id"]}
        body = api("GET", "/v1/history/attachment?" + urlencode(captured))
        assert body["state"] == "ready" and body["kind"] == attachment["kind"]
        if body["kind"] == "diagram":
            assert b"A-->B" in base64.b64decode(body["base64"])
        else:
            assert body["base64"] == (image if body["kind"] == "image" else video)
    sample = subprocess.Popen([sys.executable, "-IB", __file__, "--sample-wrapper"], env=env,
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    try:
        def wrapper_post(route, body):
            print(json.dumps((route, body)), file=sample.stdin, flush=True)
            if not select.select([sample.stdout], [], [], 20)[0]:
                raise TimeoutError("The fixture wrapper did not register")
            reply = sample.stdout.readline()
            assert reply, ("The fixture wrapper exited", route)
            return json.loads(reply)

        switched_session(api, wrapper_post, home, host, claude, (native, turn["trail_session_id"]), turn)
    finally:
        sample.stdin.close()
        try:
            sample.wait(timeout=3)
        except subprocess.TimeoutExpired:
            sample.kill()
            sample.wait(timeout=3)
        sample.stdout.close()
    assert api("GET", "/v1/history/turn?" + urlencode(turn))["state"] == "unavailable"
    print("Verified the Codex compact caption, unchanged original, three local attachments and withdrawal.")


def antigravity_media(api, home, host, trail, env, image):
    # spec[verify summary.media.extract] spec[verify summary.media.context]
    native = "00000000-0000-4000-8000-000000000089"
    logs = home / ".gemini/antigravity-cli/brain" / native / ".system_generated/logs"
    logs.mkdir(parents=True)
    transcript = logs / "transcript.jsonl"
    # These bytes exercise the host's format signature checks. The viewer
    # separately validates a document or sound before rendering or playback.
    audio = base64.b64encode(b"RIFF\x24\x00\x00\x00WAVE").decode()
    document = base64.b64encode(b"%PDF-1.7\n%%EOF\n").decode()
    parts = [
        {"type":"text", "thought":True, "text":"Hidden"},
        {"inlineData":{"mimeType":"image/png", "data":image}, "alt":"Day one"},
        {"inline_data":{"mime_type":"audio/wav", "data":audio}, "caption":"Sample"},
        {"inlineData":{"mimeType":"application/pdf", "data":document}, "caption":"Report"},
        {"type":"image_url", "image_url":{"url":"https://example.invalid/skip.png"}},
        {"type":"image", "source":{"type":"base64", "media_type":"image/png", "data":document, "hidden":True}},
    ]
    rows = [
        {"step_index":0, "type":"USER_INPUT", "source":"USER", "created_at":"2026-12-15T01:00:00Z",
         "content":"<USER_REQUEST>Show the result.</USER_REQUEST>"},
        {"step_index":1, "type":"PLANNER_RESPONSE", "source":"MODEL", "created_at":"2026-12-15T01:00:01Z",
         "is_final":True, "status":"DONE", "content":parts},
    ]
    transcript.write_text("".join(json.dumps(row) + "\n" for row in rows))
    subprocess.run([trail, "sync", "--agy", transcript], env=env,
                   stdout=subprocess.DEVNULL, check=True, timeout=15)
    turn, full = selected_media(api, home, host, "antigravity", native, "agy-media", "3 attachments · Day one")
    assert full["response"] == ""
    assert not any(value in json.dumps(full) for value in ("Hidden", image, audio, document))
    expected = [("image", "Day one", "image/png", image), ("audio", "Sample", "audio/wav", audio),
                ("document", "Report", "application/pdf", document)]
    assert len(full["attachments"]) == len(expected)
    for attachment, (kind, label, mime, payload) in zip(full["attachments"], expected):
        assert (attachment["kind"], attachment["label"]) == (kind, label)
        captured = turn | {"expected_revision":full["source_revision"], "attachment_id":attachment["id"]}
        body = api("GET", "/v1/history/attachment?" + urlencode(captured))
        assert (body["state"], body["kind"], body["media_type"], body["base64"]) == ("ready", kind, mime, payload)
    transcript.write_text(transcript.read_text().replace("Day one", "Day two"))
    assert api("GET", "/v1/history/attachment?" + urlencode(captured))["state"] == "unavailable"
    print("Verified the Antigravity media-only reply, inline image, audio, PDF and stale revision.")


def run(binaries, completion_reader=None):
    trail, = binaries.glob("vapor-trail-*")
    with tempfile.TemporaryDirectory(prefix="vc-") as temporary:
        home = Path(temporary).resolve()
        sock = home / "v.sock"
        env = {"HOME": str(home), "PATH": os.defpath, "XDG_DATA_HOME": str(home / "data")}
        daemon = subprocess.Popen(
            [binaries / "vapord", "--socket", sock, "--state", home / "pool.json",
             "--probe-interval-secs", "0"],
            env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        try:
            deadline = time.monotonic() + 20
            credential = home / "local-token"
            while not (sock.exists() and credential.exists()):
                if daemon.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError("Fixture daemon did not start")
                time.sleep(0.05)
            person = credential.read_text().strip()

            def api(method, route, body=None):
                client = UnixHTTP(sock)
                try:
                    client.request(method, route, body=json.dumps(body) if body is not None else None,
                                   headers={"Authorization": "Bearer " + person,
                                            "Content-Type": "application/json"})
                    response = client.getresponse()
                    assert response.status == 200, (route, response.status)
                    return json.loads(response.read())
                finally:
                    client.close()

            meta = api("GET", "/v2/meta")
            assert "history-chapters-v1" in [feature["name"] for feature in meta["features"]]
            assert "history-session-timeline-v1" in [feature["name"] for feature in meta["features"]]
            assert "history-turn-completion-v1" in [feature["name"] for feature in meta["features"]]
            assert "history-turn-original-v1" in [feature["name"] for feature in meta["features"]]
            host = meta["host"]
            native = "00000000-0000-4000-8000-000000000001"
            transcript = home / ".claude" / "projects" / "sample" / (native + ".jsonl")
            transcript.parent.mkdir(parents=True)
            image = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
            long_reply = "Work report. " * 3200 + "Ready for review?"
            rows = []
            for turn in range(2):
                for role in ("user", "assistant"):
                    i = len(rows)
                    msg = {"role": role, "content": "Synthetic source sentence."}
                    if role == "assistant":
                        msg.update(id="reply" + str(i), model="claude-sonnet-4-6",
                                   stop_reason="end_turn", content=[{"type":"text","text":"Synthetic reply."}])
                        if turn == 1:
                            msg["content"] = [
                                {"type": "text", "text": long_reply},
                                {"type": "image", "alt": "Sample output", "source": {
                                    "type": "base64", "media_type": "image/png", "data": image
                                }}
                            ]
                    rows.append({"type":role, "timestamp":f"2001-01-01T12:00:0{i}.000Z",
                                 "sessionId": native, "uuid":f"r{i}", "message":msg})
            transcript.write_text("".join(json.dumps(row)+"\n" for row in rows))
            subprocess.run([trail,"sync","--claude",transcript],env=env,
                           stdout=subprocess.DEVNULL,check=True,timeout=15)
            task = api("POST","/v1/sessions/adopt",
                       {"pid": 0, "provider":"claude", "account_id":"example",
                        "host_id":host, "session_id":"synthetic-wrapper",
                        "native_session_id":native,"cwd":str(home)})

            def read(**overrides):
                query = {"host_id":host, "task_id":task["id"], "session_id":"synthetic-wrapper"}
                return api("GET", "/v1/history/chapters?" + urlencode(query | overrides))

            assert read(host_id="other") == {"state":"unavailable","reason":"scope_changed"}
            assert read(session_id="earlier") == {"state":"unavailable","reason":"scope_changed"}
            compact = read()
            assert compact["state"] == "ready" and compact["source"] == "indexed_activity", compact
            assert compact["task_id"] == task["id"] and compact["session_id"] == task["session_id"]
            assert compact["latest_turn"]["turn"] == 2 and compact["pending_from"] is None
            expanded = read(expand=1)
            turns = expanded["chapters"][0]["turns"]
            assert [t["turn"] for t in turns] == [1,2]
            assert expanded["latest_turn"] is None
            assert all(t["exchange_id"].startswith("e_") for t in turns)
            assert "Synthetic source sentence" not in json.dumps(expanded)
            selected = {k: expanded[k] for k in ("host_id", "task_id", "session_id", "trail_session_id")}
            selected.update(turn=2, exchange_id=turns[-1]["exchange_id"])

            def original(**changes):
                return api("GET", "/v1/history/turn?" + urlencode(selected | changes))

            full = original()
            assert full["state"] == "ready" and full["response"] == long_reply
            assert "Synthetic source sentence" not in json.dumps(full) and image not in json.dumps(full)
            attachment, = full["attachments"]
            assert attachment["kind"] == "image" and attachment["label"] == "Sample output"
            captured = selected | {"expected_revision":full["source_revision"], "attachment_id":attachment["id"]}

            def media(**changes):
                return api("GET", "/v1/history/attachment?" + urlencode(captured | changes))

            assert media() == selected | {"state":"ready", "source_revision":full["source_revision"],
                "id":attachment["id"], "kind":"image", "media_type":"image/png", "base64":image}
            assert media(expected_revision="0"*64)["state"] == "unavailable"
            assert media(attachment_id="0"*64)["state"] == "unavailable"
            assert original(turn=1)["state"] == "unavailable"
            assert original(session_id="older")["state"] == "unavailable"
            antigravity_media(api, home, host, trail, env, image)
            codex_media(api, home, host, trail, env, image, (native, expanded["trail_session_id"]))
            query = {"completion_only":"true"}
            if completion_reader is None:
                # A newer packaged helper must provide working receipts. Taking the
                # expectation from its help output would mask a missing capability.
                completion_reader = trail.name not in {"vapor-trail-0.6.0","vapor-trail-0.6.1"}
            completion = read(**query)
            if completion_reader:
                assert completion == {"state":"ready","host_id":host,"task_id":task["id"],
                    "session_id":"synthetic-wrapper","trail_session_id":expanded["trail_session_id"],
                    "latest_completed":{"exchange_id":turns[-1]["exchange_id"],"ended_at_ms":978350403000}}, completion
                # A successful completion during the same open wrapper comes from the
                # appended native bytes, without a second sync or any process exit.
                later = [rows[0] | {"uuid":"later","timestamp":"2001-01-01T12:00:04Z"},
                         rows[1] | {"uuid":"answer","timestamp":"2001-01-01T12:00:05Z"}]
                with transcript.open("a") as source:
                    source.writelines(json.dumps(row)+"\n" for row in later)
                assert media()["state"] == "unavailable"
                next_receipt = read(**query)["latest_completed"]
                assert next_receipt["ended_at_ms"] == 978350405000 and next_receipt["exchange_id"] != turns[-1]["exchange_id"]
            else:
                assert completion == {"state":"unavailable","reason":"source_unavailable"}, completion
            assert read(host_id="other", **query) == {"state":"unavailable","reason":"scope_changed"}
            assert read(session_id="old", **query) == {"state":"unavailable","reason":"scope_changed"}
            api("POST","/v1/history/forget",{"session_id":expanded["trail_session_id"]})
            assert read() == {"state":"unavailable","reason":"withheld"}
            assert original() == {"state":"unavailable","reason":"withheld"}
            assert media() == {"state":"unavailable","reason":"withheld"}
            assert read(**query) == {"state":"unavailable","reason":"withheld"}
            print("Verified person-authenticated live task linkage, compact and expanded chapters, scope changes, and withdrawal.")
        finally:
            daemon.terminate()
            daemon.wait(timeout=15)


if __name__ == "__main__":
    if sys.argv[1:] == ["--sample-wrapper"]:
        wrapper_fixture()
    else:
        run(Path(sys.argv[1]).resolve(), True if "--require-completion" in sys.argv[2:] else None)
