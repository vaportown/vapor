# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Exercise a packaged chapter reader with a private host and synthetic transcript."""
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


def run(binaries):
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
            host = meta["host"]
            native = "00000000-0000-4000-8000-000000000001"
            transcript = home / ".claude" / "projects" / "sample" / (native + ".jsonl")
            transcript.parent.mkdir(parents=True)
            rows = []
            for turn in range(2):
                for role in ("user", "assistant"):
                    i = len(rows)
                    msg = {"role": role, "content": "Synthetic source sentence."}
                    if role == "assistant":
                        msg.update(id="reply" + str(i), model="claude-sonnet-4-6",
                                   stop_reason="end_turn", content=[{"type":"text","text":"Synthetic reply."}])
                    rows.append({"type":role, "timestamp":f"2026-10-01T12:00:0{i}.000Z",
                                 "sessionId": native, "uuid":f"r{i}", "message":msg})
            transcript.write_text("".join(json.dumps(row)+"\n" for row in rows))
            subprocess.run([trail,"sync","--claude",transcript],env=env,
                           stdout=subprocess.DEVNULL,check=True)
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
            api("POST","/v1/history/forget",{"session_id":expanded["trail_session_id"]})
            assert read() == {"state":"unavailable","reason":"withheld"}
            print("Verified person-authenticated live task linkage, compact and expanded chapters, scope changes, and withdrawal.")
        finally:
            daemon.terminate()
            daemon.wait(timeout=15)


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve())
