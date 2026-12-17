# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Exercise a packaged chapter reader with a private host and synthetic transcript."""
import base64
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlencode

UnixHTTP = runpy.run_path(str(Path(__file__).with_name("test-trail.py")))["UnixHTTP"]


def codex_media(api, home, host, trail, env, image):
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
        ("event_msg", {"type":"turn_complete", "turn_id":"one", "last_agent_message":placeholder}),
    ]
    transcript = home / ".codex" / "sessions" / ("rollout-" + native + ".jsonl")
    transcript.parent.mkdir(parents=True, exist_ok=True)
    transcript.write_text("".join(
        json.dumps({"type":kind, "timestamp":f"2026-12-15T00:00:{i:02}Z", "payload":payload}) + "\n"
        for i, (kind, payload) in enumerate(records)))
    subprocess.run([trail, "sync", "--codex", transcript], env=env,
                   stdout=subprocess.DEVNULL, check=True, timeout=15)
    task = api("POST", "/v1/sessions/adopt", {"pid":0, "provider":"codex", "account_id":"example",
               "host_id":host, "session_id":"codex-media", "native_session_id":native, "cwd":str(home)})
    selection = {"task_id":task["id"], "session_id":"codex-media"}
    ready = api("GET", "/v1/history/chapters?" + urlencode(selection | {"host_id":host}))
    selection["trail_session_id"] = ready["trail_session_id"]
    compact = api("POST", "/v1/history/session-summaries",
                  {"host_id":host, "tasks":[selection | {"reply_excerpt":True}]})
    excerpt = compact["sessions"][0]["reply_excerpt"]
    assert excerpt["summary"] == "3 attachments · Flow over time", excerpt
    assert excerpt["exchange_id"] == ready["latest_turn"]["exchange_id"]
    turn = selection | {"host_id":host, "turn":1, "exchange_id":excerpt["exchange_id"]}
    full = api("GET", "/v1/history/turn?" + urlencode(turn))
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
    api("POST", "/v1/history/forget", {"session_id":selection["trail_session_id"]})
    assert api("GET", "/v1/history/turn?" + urlencode(turn))["state"] == "unavailable"
    print("Verified the Codex compact caption, unchanged original, three local attachments and withdrawal.")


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
            codex_media(api, home, host, trail, env, image)
        finally:
            daemon.terminate()
            daemon.wait(timeout=15)


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve(), True if "--require-completion" in sys.argv[2:] else None)
