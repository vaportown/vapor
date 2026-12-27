#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT
"""Compare searches on a temporary Harbor project using the standalone Vapor Field CLI."""

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shlex
import sqlite3
import sys
import tempfile
from threading import Lock
from urllib.parse import parse_qs, urlsplit

from evaluate import evaluate
from retrieve import Index, live
from sample import HARBOR, HERE, Sample, write_snapshot

WEB = HERE / "web"
PAGES = {"/": ("index.html", "text/html"), "/app.js": ("app.js", "text/javascript"),
         "/style.css": ("style.css", "text/css")}


def offline(snapshot):
    # Escape authored text before embedding the snapshot in a script element.
    template = (WEB / "index.html").read_text()
    data = json.dumps(snapshot, ensure_ascii=True).replace("<", "\\u003c")
    return template.replace('<link rel="stylesheet" href="style.css">',
                            "<style>" + (WEB / "style.css").read_text() + "</style>").replace(
        '<script defer src="app.js"></script>',
        "<script>window.FIELD_SNAPSHOT = " + data + ";\n" + (WEB / "app.js").read_text() + "</script>")


def serve(sample, snapshot, index, port):
    lock = Lock()

    def refresh():
        nonlocal snapshot, index
        current = sample.export()
        # Expiring work can change the visible set without changing the revision.
        if (current["board"] != index.board or current["revision"] != index.revision or
                any(not live(row, current["as_of"]) for row in index.rows)):
            index = Index(current, index.helper)
        snapshot = current
        return current

    # The preview never accepts a file, database, writer, or project from the browser.
    class Preview(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            try:
                target = urlsplit(self.path)
            except ValueError:
                self.send_error(400)
                return
            if target.path in PAGES:
                file, mime = PAGES[target.path]
                body = (WEB / file).read_bytes()
            elif target.path in ("/api/field", "/api/search"):
                if target.path == "/api/field":
                    try:
                        with lock:
                            data = refresh()
                    except (sqlite3.Error, OSError):
                        self.send_error(503, "The sample board is unavailable.")
                        return
                else:
                    try:
                        params = parse_qs(target.query, max_num_fields=1, errors="strict")
                        with lock:
                            data = index.search(params.get("q", [""])[0], snapshot["as_of"])
                    except ValueError:
                        self.send_error(400, "Enter one search up to 512 bytes.")
                        return
                body = json.dumps(data).encode()
                mime = "application/json"
            else:
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", mime + "; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Security-Policy", "default-src 'self'; frame-ancestors 'none'")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            try:
                self.wfile.write(body)
            except (BrokenPipeError, ConnectionResetError):
                pass

    with ThreadingHTTPServer(("127.0.0.1", port), Preview) as server:
        print(f"http://127.0.0.1:{server.server_port}/", flush=True)
        print("To add a finding, run this in a separate terminal and press Refresh in Field.",
              file=sys.stderr)
        command = ["env", "-i", f"HOME={sample.root}", "PATH=/usr/bin:/bin",
                   str(sample.binary), "--as", "ada", "note",
                   "upload.retry", "The first upload finished while the retry waited.", "--file", "src/upload.rs"]
        print(f"(cd {shlex.quote(str(sample.project))} && {shlex.join(command)})", file=sys.stderr)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass


def run():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=HERE.parents[1] / "target/debug/vapor-field")
    parser.add_argument("--model", type=Path, help="Optional local MiniLM folder")
    parser.add_argument("--replay", action="store_true",
                        help="Run the two upload examples locally with Git and Node.js 24")
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("evaluate", help="Score the current decision at ranks one and three")
    save = sub.add_parser("save", help="Save the sample JSON and a text-search HTML copy")
    save.add_argument("directory", type=Path, help="New directory")
    ask = sub.add_parser("ask", help="Read the top three records as JSON")
    ask.add_argument("query")
    preview = sub.add_parser("serve", help="Browse a read-only snapshot on this computer")
    preview.add_argument("--port", type=int, default=0)
    from bench_fuel import build_parser as build_bench_parser
    bench = sub.add_parser("bench", help="Run the three-arm verification and fuel benchmark")
    build_bench_parser(bench)
    args = parser.parse_args()

    if args.command == "bench":
        from bench_fuel import run_benchmark
        run_benchmark(args)
        return

    fixture = json.loads(HARBOR.read_text())
    with tempfile.TemporaryDirectory() as base:
        sample = Sample(base, args.binary)
        sample.seed(fixture["records"])
        if args.replay:
            from replay import exercise
            exercise(sample)
        snapshot = sample.export()
        if args.command == "save":
            args.directory.mkdir(mode=0o700)
            write_snapshot(args.directory / "field.json", snapshot)
            (args.directory / "index.html").write_text(offline(snapshot))
            return

        helper = None
        if args.model:
            from model.minilm import MiniLM
            try:
                helper = MiniLM(args.model)
            except Exception as error:
                # Native runtime bindings can raise provider-specific errors at startup.
                if args.command == "evaluate":
                    raise
                print(f"Text search only. {error}", file=sys.stderr)
        if args.command == "evaluate":
            evaluate(sample, snapshot, fixture["queries"], helper)
            return
        index = Index(snapshot, helper)
        if args.command == "serve":
            serve(sample, snapshot, index, args.port)
        else:
            result = index.search(args.query, snapshot["as_of"])
            by_id = {r["id"]: r for r in index.rows}
            result["entries"] = [by_id[key] for key in result.pop("ids")[:3]]
            print(json.dumps(result, ensure_ascii=False))


if __name__ == "__main__":
    os.umask(0o077)
    try:
        run()
    except (OSError, RuntimeError, ValueError, ImportError, sqlite3.Error) as error:
        sys.exit(str(error))
