# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""browser.py PORT LOGIN FOLDER: a stand-in for Vapor Browser, in which one Claude login is signed in on its settings pages.

It answers what `claude_reset.rs` asks, in the words of the pages that the tests of that file have recorded. `free` in the
login's `trial.json` is the end of a free reset. A press uses it up and empties the week, which ends when it would have."""
import http.server, itertools, json, socket, sys, time
from pathlib import Path

PORT, LOGIN, FILE = int(sys.argv[1]), sys.argv[2], Path(sys.argv[3]) / "trial.json"
LOG = Path.home() / ".trial/logs/calls.jsonl"
tabs = {}
ids = itertools.count()
socket.getfqdn = lambda name: name  # A server asks for the computer's name before it listens, and a Mac can take 35 s to answer.


def note(what, **more):
    with open(LOG, "a") as log:
        log.write(json.dumps({"at": time.time(), "is": what, **more}) + "\n")


def when(at):
    return time.strftime("%b ", at := time.localtime(at)) + f"{at.tm_mday} at " + time.strftime("%I:%M %p", at).lstrip("0")


def page(tab, press=None):
    """What the script reads in this tab, or whether it found the row to press."""
    login = json.loads(FILE.read_text())
    if not login.get("web_signed_in", True):
        return False if press else json.dumps({"url": "https://claude.ai/login", "title": "Sign in", "text": "Sign in"})
    rows = [f"Weekly reset Expires {when(login['free'])} Reset for free"] if login.get("free") else []
    if press:
        if [press] != rows:
            return False
        FILE.write_text(json.dumps({**login, "week": 0, "free": None}))
        tab["dialogs"] = [f"Limits reset. Your weekly limits start fresh. Your week still resets {when(login['week_resets'])}."]
        note("reset claimed")
        return True
    words = f"Account Profile Full name Ana Organization ID {login['org']} Two-step verification" if "account" in tab["url"] else (
        "Usage Limit resets " + (rows or ["No resets right now When you get one, it shows up here with its expiry date."])[0])
    return json.dumps({"url": tab["url"], "title": "Settings", "loaded": True, "text": "Settings General " + words,
                       "rows": [] if "account" in tab["url"] else rows, "dialogs": tab["dialogs"]})


class Browser(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        profile = LOGIN if json.loads(FILE.read_text()).get("web_signed_in", True) else "default"
        here = [{"profile": profile, "persisted": True, "openTabs": 0}]
        self.answer({"profiles": here} if self.path == "/profiles" else None)

    def do_POST(self):
        (what, more), = json.loads(self.rfile.read(int(self.headers["Content-Length"]))).items()
        if what == "listTabs":
            return self.answer([{"tabId": key, "profile": tab["profile"], "sessionId": f"page-{key}"} for key, tab in tabs.items()
                                if tab["profile"] == more["profile"]])
        if what == "openTab":
            tab = f"tab-{next(ids)}"
            tabs[tab] = {"url": more["url"], "profile": more["profile"], "dialogs": []}
            note("page opened", url=more["url"], profile=more["profile"])
            return self.answer({"tabId": tab, "profile": more["profile"], "sessionId": f"page-{tab}"})
        if what not in ("closeTab", "showWindow", "presentWindow", "awaitHandoff", "eval"):
            return self.answer({})
        key = more["tabId"]
        if what == "closeTab":
            tabs.pop(key)
            note("tab closed", tab=key)
            return self.answer({})
        tab = tabs[key]
        if what == "presentWindow" or what == "showWindow" and more["visible"]:
            note("window shown", tab=key, url=tab["url"], profile=tab["profile"], focus=more.get("now"))
            mode = "waitingForTypingPause" if more.get("now") is False else "shown"
            return self.answer({"tabId": key, "profile": tab["profile"], "waitToken": key, "presentation": {"mode": mode}})
        if what == "awaitHandoff":
            return self.answer({"tabId": key, "status": "needsYou", "waitToken": key} if more["token"] == key else None)
        if what == "eval":
            if tab["url"] == "https://claude.ai/oauth/authorize":
                login = json.loads(FILE.read_text())
                if ".focus(" in more["expression"]:
                    if login.get("email_step") == "codeField":
                        note("code field focused", tab=key)
                    return self.answer({"value": True})
                if "el.click()" in more["expression"]:
                    if not login["web_signed_in"]:
                        return self.answer({"value": False})
                    note("authorized", tab=key)
                    FILE.write_text(json.dumps({**login, "expires": "2099-01-01T00:00:00Z"}))
                    return self.answer({"value": True})
                if login["web_signed_in"]:
                    state = {"path": "/oauth/authorize", "loggedInAs": [login["email"]], "buttons": [{"text": "Authorize"}]}
                elif step := login.get("email_step"):
                    state = {"path": "/magic-link" if step == "codeShown" else "/login", "isLoginPage": True, "emailStep": step}
                elif tab.get("redirect"):
                    state = {"path": "/verify", "isChallengePage": True}
                else:
                    state = {"path": "/login", "isLoginPage": True}
                    tab["redirect"] = True
                return self.answer({"value": json.dumps({"origin": "https://claude.ai", **state})})
            words = more["expression"].rsplit(")(", 1)[1][:-1]
            return self.answer({"value": page(tab, json.loads(words) if words else None)})
        self.answer({})

    def answer(self, data):
        body = json.dumps({"ok": data is not None, "data": data}).encode()
        self.send_response(200 if data is not None else 404)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


http.server.ThreadingHTTPServer(("127.0.0.1", PORT), Browser).serve_forever()
