# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Run a Mission against a disposable, two-page billing site in macOS WebKit."""
import argparse
from collections import Counter
from contextlib import ExitStack, contextmanager
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import threading
import time
from uuid import uuid4


class QuietHTTP(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def send_bytes(self, code, body, media):
        self.send_response(code)
        self.send_header("Content-Type", media)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class Billing(QuietHTTP):
    def do_GET(self):
        pages = {
            "/billing/1": ([("INV-011", "2026-10", 500), ("INV-012", "2026-09", 240)], "/billing/2"),
            "/billing/2": ([("INV-013", "2026-10", 200), ("INV-014", "2026-11", 360)], None),
            "/archive/1": ([("INV-014", "2026-11", 360), ("INV-013", "2026-10", 200)], "/archive/2"),
            "/archive/2": ([("INV-012", "2026-09", 240), ("INV-011", "2026-10", 500)], None),
        }
        if self.path not in pages:
            return self.send_error(404)
        rows, following = pages[self.path]
        order = (2, 0, 1) if self.path.startswith("/archive/") else (0, 1, 2)
        headers = ("Invoice", "Month", "Cents")
        head = "".join(f"<th>{headers[i]}</th>" for i in order)
        body = "".join("<tr>" + "".join(f"<td>{row[i]}</td>" for i in order) + "</tr>" for row in rows)
        next_link = f'<a rel="next" href="{following}">More</a>' if following else ""
        html = f"<!doctype html><title>Billing fixture</title><table><thead><tr>{head}</tr></thead><tbody>{body}</tbody></table>{next_link}"
        self.send_bytes(200, html.encode(), "text/html")


class LoseReply(QuietHTTP):
    """Forward only the fixture's browser effect and drop one acknowledged reply."""
    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        command = json.loads(body)["browserRead"]
        self.server.counts[command["key"], command["recover"]] += 1
        if self.server.reject:
            status, message = self.server.reject
            self.server.reject = None
            return self.send_bytes(status, json.dumps({"ok":False,"error":message}).encode(), "application/json")
        conn = http.client.HTTPConnection("127.0.0.1", self.server.browser_port, timeout=8)
        try:
            conn.request("POST", "/rpc", body, {"Content-Type": "application/json"})
            result = conn.getresponse()
            data = result.read()
            if self.server.lose and not command["recover"] and json.loads(data).get("data", {}).get("state") == "ok":
                self.server.lose = False
                self.server.dropped.set()
                self.close_connection = True
                return
            self.send_bytes(result.status, data, "application/json")
        finally:
            conn.close()


@contextmanager
def server(handler):
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as instance:
        thread = threading.Thread(target=instance.serve_forever, daemon=True)
        thread.start()
        try:
            yield instance
        finally:
            instance.shutdown()
            thread.join()


def port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def eventually(fetch, label, seconds=30):
    until = time.monotonic() + seconds
    while time.monotonic() < until:
        value = fetch()
        if value:
            return value
        time.sleep(0.1)
    raise AssertionError(f"Timed out waiting for {label}")


class Process:
    def __init__(self, args, env, directory, service_port, health):
        self.args, self.env, self.directory = args, env, directory
        self.port, self.health = service_port, health
        self.proc = None

    def start(self):
        self.proc = subprocess.Popen(self.args, cwd=self.directory, env=self.env, stdin=subprocess.DEVNULL,
                                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        def ready():
            if self.proc.poll() is not None:
                raise RuntimeError(f"{Path(self.args[0]).name} exited with {self.proc.returncode}")
            conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=1)
            try:
                conn.request("GET", self.health)
                return conn.getresponse().status == 200
            except OSError:
                return False
            finally:
                conn.close()
        eventually(ready, self.health)

    def stop(self):
        if self.proc is not None and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()


def exercise(bin_dir, browser):
    with tempfile.TemporaryDirectory(prefix="vapor-browser-mission-") as directory, ExitStack() as stack:
        billing = stack.enter_context(server(Billing))
        proxy = stack.enter_context(server(LoseReply))
        browser_port, daemon_port = port(), port()
        proxy.browser_port, proxy.counts = browser_port, Counter()
        proxy.lose, proxy.dropped, proxy.reject = False, threading.Event(), None
        origin = f"http://127.0.0.1:{billing.server_port}"
        profile = "billing-" + uuid4().hex
        env = {"PATH": os.defpath, "HOME": directory, "TMPDIR": tempfile.gettempdir(), "DO_NOT_TRACK": "1",
               "VAPOR_KERNEL": "on", "VAPOR_AUTH_TOKEN": uuid4().hex,
               "VAPOR_MISSION_BROWSER_PORT": str(proxy.server_port),
               "VAPOR_DAEMON_URL": f"http://127.0.0.1:{daemon_port}", "VAPOR_BROWSER_URL": f"http://127.0.0.1:{browser_port}"}
        web = Process([browser, "serve", "--listen", f"127.0.0.1:{browser_port}"], env, directory, browser_port, "/health")
        host = Process([bin_dir / "vapord", "--listen", f"127.0.0.1:{daemon_port}", "--state", str(Path(directory)/"pool.json")],
                       env, directory, daemon_port, "/v1/health")
        for service in (web, host):
            stack.callback(service.stop)
            service.start()

        def cli(exe, *args, body=None):
            out = subprocess.run([exe, *args], input=json.dumps(body) if body is not None else None, capture_output=True,
                                 text=True, cwd=directory, env=env, timeout=30)
            if out.returncode:
                raise AssertionError(f"{exe.name} {args[0]} exited {out.returncode}: {out.stderr.strip()}")
            return json.loads(out.stdout)

        def mission(*args, body=None):
            return cli(bin_dir/"vapor", "mission", *args, body=body)

        mid = mission("start", "--json-stdin", body={"request_id":"invoice-review","kept":True})["mission"]

        def submit(key, scope):
            return mission("command", mid, "--json-stdin", body={"request_id":key, "command":"browser.read@1", "args":scope})

        def receipt(key):
            def done():
                effect = mission("request", mid, key)["effect"]
                return effect if effect and effect["state"] in ("ok", "failed") else None
            return eventually(done, key, seconds=40)

        tab_handles = {}

        def inputs(group, month):
            pages = []
            for number in (1, 2):
                path = f"/{group}/{number}"
                info = cli(browser, "open", origin + path, "--profile", profile)
                tab_handles[info["sessionId"]] = info["tabId"]
                pages.append({"session":info["sessionId"], "path":path})
            return {"function":"table.sum@1", "origin":origin, "profile":profile, "pages":pages,
                    "columns":{"id":"Invoice","filter":"Month","amount":"Cents"},"equals":month}

        def baseline(scope, expected):
            # The fixed fixture baseline is one ordinary browser call per loaded page.
            # Both implementations are graded against declared answers, independent of the DOM.
            matches = []
            expr = """(() => {
                const table = document.querySelector("table");
                const headers = Array.from(table.tHead.rows[0].cells, c => c.textContent.trim());
                const ix = ["Invoice", "Month", "Cents"].map(x => headers.indexOf(x));
                return Array.from(table.tBodies[0].rows, r => Array.from(r.cells, c => c.textContent.trim()))
                    .filter(r => r[ix[1]] === MONTH).map(r => [r[ix[0]], Number(r[ix[2]])]);
            })()""".replace("MONTH", json.dumps(scope["equals"]))
            for page in scope["pages"]:
                found = cli(browser, "eval", tab_handles[page["session"]], expr)["value"]
                matches.extend((key, amount) for key, amount in found)
            assert sorted(matches) == expected, matches

        def verify(key, expected):
            effect = receipt(key)
            assert effect["state"] == "ok", effect
            proof = effect["result"]
            assert proof == {"function":"table.sum@1","pages":2,"rows":4,"matches":[{"id":i,"amount":n} for i,n in expected],
                             "total":sum(n for _,n in expected)}, proof
            print(f"{key}: {len(expected)} matches, {proof['total']} cents")

        october = inputs("billing","2026-10")
        baseline(october,[("INV-011",500),("INV-013",200)])
        submit("october",october)
        verify("october",[("INV-011",500),("INV-013",200)])
        archive = inputs("archive","2026-11")
        baseline(archive,[("INV-014",360)])
        submit("reordered",archive)
        verify("reordered",[("INV-014",360)])
        empty = {**archive,"equals":"2026-08"}
        baseline(empty,[])
        submit("empty",empty)
        verify("empty",[])
        assert sum(count for (_, recover),count in proxy.counts.items() if not recover) == 3
        print("three graded observations: 6 page reads in the baseline, 3 browser function calls; tab setup excluded")
        for key, bad, reason in [
            ("stale-session", {**archive,"pages":[{**archive["pages"][0],"session":str(uuid4())},archive["pages"][1]]}, "scope"),
            ("wrong-profile", {**archive,"profile":"another"}, "scope"),
            ("wrong-origin", {**archive,"origin":origin.replace("127.0.0.1","localhost")}, "scope"),
            ("truncated", {**archive,"pages":archive["pages"][:1]}, "contract"),
            ("changed-header", {**archive,"columns":{**archive["columns"],"amount":"Balance"}}, "contract"),
        ]:
            submit(key,bad)
            assert receipt(key)["reason"] == reason, key
            print(f"{key}: {reason}")

        for key, status, message, reason in [
            ("older-browser",400,"Invalid DaemonCommand JSON: unknown command","not_built"),
            ("protected-listener",401,"Authentication required","grant"),
        ]:
            proxy.reject = status, message
            submit(key,archive)
            assert receipt(key)["reason"] == reason, key
            print(f"{key}: {reason}")
        proxy.lose = True
        first = submit("lost-reply",october)
        assert proxy.dropped.wait(12), "browser never committed the result to drop"
        host.stop()
        web.stop()
        web.start()   # No fixture tabs survive.
        host.start()
        verify("lost-reply",[("INV-011",500),("INV-013",200)])
        assert submit("lost-reply",october) == first
        recovered = [k for k,recover in proxy.counts if recover]
        assert len(recovered) == 1 and proxy.counts[recovered[0],False] == 1, proxy.counts
        print("lost reply: one execution, observed after both daemons restarted")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", required=True, type=Path)
    parser.add_argument("--browser", required=True, type=Path)
    options = parser.parse_args()
    exercise(options.bin_dir.resolve(), options.browser.resolve())
