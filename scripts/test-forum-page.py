#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Publish in a disposable wrapper, pin separately, then check both sides of the reader."""

import argparse
import base64
import contextlib
import hashlib
from http.server import BaseHTTPRequestHandler
import json
import os
from pathlib import Path
import runpy
import socketserver
import subprocess
import threading
import time
import sys
import tempfile
from urllib.parse import urlencode

SCRIPT = Path(__file__).resolve()
HOST = runpy.run_path(str(SCRIPT.with_name("test-session-approval.py")))
PNG = base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4zyAIAAMSARFS3YtOAAAAAElFTkSuQmCC")
SKETCH = """```vapor-sketch
{"layout":"sketch","id":"harbor","width":740,"height":218,"ariaLabel":"Take the footpath from Camp to Cove.",
"items":[{"kind":"box","x":44,"y":54,"width":214,"height":90,"copies":2,"text":"Camp"},
{"kind":"arrow","points":[[284,99],[430,99]]},
{"kind":"label","x":356,"y":58,"size":26,"text":"Walk"},
{"kind":"pill","x":462,"y":54,"width":245,"height":90,"color":"purple","text":"Cove"}]}
```"""
MARKDOWN = "# Harbor guide\n\n**Walk** to the *quiet cove* at low tide."


# Synthetic vectors exercise ranking and fallback without loading a model.
MEANING = "sheltered inlet"


class VectorHandler(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_POST(self):
        if self.path != "/v1/ml/embed" or self.server.disabled.is_set():
            self.send_error(503)
            return
        size = int(self.headers["Content-Length"])
        assert 0 < size <= 256 * 1024
        data = json.loads(self.rfile.read(size))
        assert data["dimensions"] == 256
        vectors = []
        for text in data["inputs"]:
            nearby = "quiet cove" in text.lower() or text == MEANING
            vectors.append({"vec_int8": [1 if nearby else -1] * 256,
                            "vec_bits_hex": ("ff" if nearby else "00") * 32})
            if data["purpose"] == "document" and nearby:
                self.server.embedded.set()
        encoded = json.dumps(dict(model_id="embeddinggemma-2", dimensions=256, embeddings=vectors)).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(encoded)))
        self.end_headers()
        self.wfile.write(encoded)


class Vectors(socketserver.UnixStreamServer):
    def get_request(self):
        stream, address = super().get_request()
        stream.settimeout(2)
        return stream, address


@contextlib.contextmanager
def embeddings(home):
    path = home / ".local/state/vapor/ml.sock"
    path.parent.mkdir(mode=0o700, parents=True)
    stop = threading.Event()
    with Vectors(str(path), VectorHandler) as server:
        server.timeout = .2
        server.socket.settimeout(1)
        server.disabled = threading.Event()
        server.embedded = threading.Event()

        def serve():
            deadline = time.monotonic() + 180
            while not stop.is_set() and time.monotonic() < deadline:
                server.handle_request()

        thread = threading.Thread(target=serve, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            stop.set()
            thread.join(timeout=4)
            assert not thread.is_alive()


def command(*args, body=None, reject=False):
    cmd = [os.environ["FIXTURE_CLI"], *args]
    if body is not None:
        cmd.append("--json-stdin")
    result = subprocess.run(cmd, timeout=7, capture_output=True,
                            input=json.dumps(body).encode() if body is not None else b"")
    if reject:
        assert result.returncode and not result.stdout, args
        return None
    assert not result.returncode, (args, result.stderr[-180:])
    return result.stdout


def cli(*args, body=None):
    return json.loads(command(*args, body=body))


# spec[verify forum.page.rich] spec[verify library.reader.markdown]
def author():
    home = Path(os.environ["HOME"])
    assert os.environ.get("VAPOR_SESSION_ID") and os.environ["VAPOR_DAEMON_URL"] == "unix://" + str(home / "host.sock")
    task = HOST["wait_for"](lambda: (home / "task").is_file() and json.loads((home / "task").read_text()),
                            "missing task")
    panel = cli("panel", "read")
    subject = {k: panel[k] for k in ("host_id", "kind", "id")}
    assert subject == dict(host_id="fixture-host", kind="session", id=task["id"])
    article = cli("links", "save", body=dict(subject=subject, url="https://example.org/guide",
                  title="Harbor guide", format="article", markdown=MARKDOWN))
    assert not article["kept"] and article["markdown"] == MARKDOWN
    image = home / "marker.png"
    image.write_bytes(PNG)
    file = command("files", "add", str(image)).decode().strip()
    meta = cli("files", "meta", file)
    assert meta["id"] == file and meta["mime"] == "image/png"
    media = {key: meta[key] for key in ("mime", "bytes", "sha256")}
    assert media["sha256"] == hashlib.sha256(PNG).hexdigest()
    media.update(file=file, alt="A red square marks the quiet cove.")
    page = ("# Quiet cove\n\n**Low tide** is the best time to visit. Pack a *light lunch*.\n\n"
            + SKETCH + "\n\n```vapor-image\n" + json.dumps(media, separators=(",", ":")) + "\n```"
            + "\n\n[Read the harbor guide](vapor://library/" + article["id"] + ")")
    draft = dict(subject=subject, project=task["project"], request_id="a" * 32, title="Harbor walk", body_md=page)
    for change in (dict(subject=dict(subject, id="different")), dict(subject=dict(subject, host_id="other")),
                   dict(project="elsewhere"), dict(author_label="Owner"), dict(request_id=""),
                   dict(body_md="x" * 16384)):
        command("forum", "post", body=dict(draft, **change), reject=True)
    original = cli("forum", "post", body=draft)
    assert original == cli("forum", "post", body=draft)
    assert original["body"] == page and original["author"].startswith("claude · ")
    assert original["project"] == draft["project"]
    command("forum", "post", body=dict(draft, body_md="Changed"), reject=True)
    assert cli("panel", "read") == panel
    thread = original["thread_id"]
    tab = dict(id="harbor", app="forum", title="Harbor", target=thread, pinned=True)
    changed = dict(panel, tabs=[*panel["tabs"], tab], focus="harbor")
    pinned = cli("panel", "set", body=changed)
    assert pinned["revision"] == panel["revision"] + 1 and pinned["tabs"] == changed["tabs"]
    command("panel", "set", body=panel, reject=True)
    update = dict(draft, thread_id=thread, request_id="b" * 32, body_md=page.replace("light lunch", "packed lunch"))
    del update["title"]
    version = cli("forum", "post", body=update)
    reply = cli("forum", "post", body=dict(update, request_id="c" * 32, body_md="I will bring water."))
    assert version["thread_id"] == reply["thread_id"] == thread
    assert version["id"] != original["id"] and version["body"] == update["body_md"]
    for post in (original, version, reply):
        opened = cli("forum", "show", "post/" + post["id"], "--json")
        assert opened["host"] == subject["host_id"] and opened["post"] == post
    assert cli("panel", "read") == pinned
    return dict(media=media, article=article, page=page, thread=thread, draft=draft,
                posts=[p["id"] for p in (original, version, reply)], pinned=pinned)


def child():
    if not os.isatty(0) or any(a in ("auth", "--version", "--print", "-p") for a in sys.argv[1:]):
        return
    home = Path(os.environ["HOME"])
    try:
        answer = author()
    except Exception:
        import traceback
        answer = {"error": traceback.format_exc()[-900:]}
    (home / "writing").write_text(json.dumps(answer))
    (home / "writing").rename(home / "answer")
    if "posts" in answer:
        try:
            HOST["wait_for"]((home / "search").is_file, "reader did not search", 100)
            content = {}
            for phrase in ("quiet cove", MEANING):
                hits = cli("search", phrase, "--project", answer["draft"]["project"])
                content[phrase] = dict(model=hits["model_id"], ids=[hit["doc_id"] for hit in hits["hits"]])
            report = json.dumps(content)
        except Exception:
            import traceback
            report = traceback.format_exc()[-700:]
        (home / "draft-results").write_text(report)
        (home / "draft-results").rename(home / "results")
        HOST["wait_for"]((home / "offline").is_file, "reader did not switch off search vectors", 21)
        fallback = cli("search", "quiet cove", "--project", answer["draft"]["project"])
        (home / "draft-offline").write_text(json.dumps([hit["doc_id"] for hit in fallback["hits"]]))
        (home / "draft-offline").rename(home / "offline-results")
    HOST["wait_for"]((home / "stop").is_file, "reader did not finish", 28)


def replay(vectors, vapor, home, env, account, frame, request, running, person):
    assert env["VAPOR_DAEMON_URL"] == "unix://" + str(home / "host.sock")
    assert request("/v1/accounts", account)[0] // 100 == 2
    fixture = Path(env["VAPOR_CLAUDE_BIN"])
    fixture.write_text(f"#!{sys.executable}\nimport runpy\nrunpy.run_path({str(SCRIPT)!r})['child']()\n")
    with HOST["process"]([vapor, "claude", "--no-primer", "--approvals", "off"], home / "project", env) as wrapper:
        task = HOST["wait_for"](lambda: running(wrapper.pid), "missing Forum wrapper")
        (home / "task-new").write_text(json.dumps({k:task[k] for k in ("id","project")}))
        (home / "task-new").rename(home / "task")
        HOST["wait_for"]((home / "answer").is_file, "Forum author did not finish", 60)
        record = json.loads((home / "answer").read_text())
        assert "error" not in record, record.get("error")
        subject = record["draft"]["subject"]
        assert request("/v1/panel/read", subject, True) == (200, record["pinned"])
        assert request("/v1/panel/forum", record["draft"], True)[0] == 403
        scope = dict(project=task["project"], host_id=task["host_id"])
        code, listing = request("/v1/forum/snapshot?" + urlencode(scope), owner=True)
        assert code == 200 and {p["id"] for p in listing["posts"]} == set(record["posts"])
        assert len(listing["threads"]) == 1 and listing["threads"][0]["id"] == record["thread"]
        assert next(p for p in listing["posts"] if p["id"] == record["posts"][0])["body"] == record["page"]
        image = dict(record["media"], host=task["host_id"], task=task["id"], session=task["session_id"],
                     provider=task["provider"], created_at_secs=task["created_at_secs"], index=0)
        del image["alt"]
        path = "/v2/files/preview"
        assert request(path, image, owner=True, raw=True) == (200, PNG)
        for change in (dict(host="other"), dict(task="other"), dict(session="other"),
                       dict(bytes=12), dict(sha256="0" * 64), dict(index=1)):
            assert request(path, dict(image, **change), owner=True, raw=True)[0] != 200
        assert request(path, image, raw=True)[0] != 200
        article = record["article"]
        target = dict(subject=subject, id=article["id"], revision=article["revision"])
        code, kept = request("/v1/links/keep", target, True)
        assert code == 200 and kept["kept"] and kept["markdown"] == MARKDOWN
        code, read = request("/v1/links/read", dict(subject=subject, id=article["id"]), True)
        assert code == 200 and read == kept and read["url"] == "https://example.org/guide"
        revised = dict(target, revision=kept["revision"], edit={"markdown": MARKDOWN + "\n\nBring water."})
        code, edited = request("/v1/links/edit", revised, True)
        assert code == 200 and edited["markdown"] == revised["edit"]["markdown"]
        assert edited["revision"] > kept["revision"] and edited["url"] == kept["url"]
        assert request("/v1/links/edit", revised, True)[0] == 409

        pdf = dict(subject=subject, url="https://example.org/tides.pdf", title="Tide tables",
                   format="pdf", markdown="Cover\f# Harbor\n\n**Low tide** near the lighthouse.")
        code, saved = request("/v1/links/save", pdf, True)
        assert code == 200 and saved["kept"] and saved["markdown"] == pdf["markdown"]
        code, result = request("/v1/links/search",
                               dict(subject=subject, filter={"q": "lighthouse", "format": "pdf"}), True)
        hit, = result["hits"]
        assert code == 200 and hit["page"] == 2 and hit["headings"] == ["Harbor"]
        assert hit["item"]["id"] == saved["id"] and not hit["item"]["markdown"]
        assert request("/v1/links/read", dict(subject=subject, id=saved["id"]), True) == (200, saved)

        def search(semantic):
            query = urlencode(dict(scope, q="quiet cove", semantic=semantic))
            code, matches = request("/v1/forum/search/posts?" + query, owner=True)
            assert code == 200 and matches["mode"] == "lexical"
            assert matches["host_id"] == scope["host_id"] and matches["project"] == scope["project"]
            ids = {p["id"] for p in matches["hits"]}
            assert ids <= set(record["posts"][:2]), (ids, record["posts"])
            for post in matches["hits"]:
                snippet = post["snippet"]
                assert "Drawing · Take the footpath from Camp to Cove." in snippet, snippet
                assert "Image · A red square marks the quiet cove." in snippet, snippet
                assert not any(key in snippet for key in ("ariaLabel", "sha256", "vapor-image", "vapor-sketch"))
            return len(ids) == 2

        # The derived index refreshes independently of a committed post.
        HOST["wait_for"](lambda: search("false"), "the two authored passages were not indexed", 12)
        # macOS hosts build the real document index. Linux also proves safe fallback.
        if sys.platform == "darwin":
            assert vectors.embedded.wait(71), "no document vectors"

            def semantic_match():
                query = urlencode(dict(scope, q=MEANING, semantic="true"))
                code, page = request("/v1/forum/search/posts?" + query, owner=True)
                assert code == 200
                return page["mode"] == "semantic" and record["posts"][0] in {hit["id"] for hit in page["hits"]}

            HOST["wait_for"](semantic_match, "semantic result not indexed", 9)
        (home / "search").touch()
        HOST["wait_for"]((home / "results").is_file, "missing agent search", 21)
        searches = json.loads((home / "results").read_text())
        assert "forum_post:" + record["posts"][0] in searches["quiet cove"]["ids"], searches
        if sys.platform == "darwin":
            assert searches[MEANING]["model"] == "embeddinggemma-2"
            assert "forum_post:" + record["posts"][0] in searches[MEANING]["ids"], searches
        vectors.disabled.set()
        assert search("true")
        (home / "offline").touch()
        HOST["wait_for"]((home / "offline-results").is_file, "missing offline search", 14)
        assert "forum_post:" + record["posts"][0] in json.loads((home / "offline-results").read_text())
        (home / "stop").touch()
    print("Published once after retry, pinned the exact thread, posted an update and a reply, recovered local reading and verified the image.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binaries", type=Path, nargs="?", default=os.environ.get("VAPOR_FORUM_BINARIES", "target/debug"))
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="forum-") as tmp:
        home = Path(tmp).resolve()
        with embeddings(home) as vectors:
            HOST["exercise"](args.binaries.resolve(), home, None, False,
                             steering=lambda *rest: replay(vectors, *rest))


if __name__ == "__main__":
    main()
