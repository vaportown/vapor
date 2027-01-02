#!/usr/bin/env python3
# Copyright 2027 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Drive the actual Home and both inherited pipes with a private stand-in."""

import fcntl
import json
import os
from pathlib import Path
import pty
import select
import signal
import struct
import sys
import tempfile
import termios
import time


def identity(fd):
    stat = os.fstat(fd)
    return f"{stat.st_dev}:{stat.st_ino}"


class Window:
    def __init__(self, terminal, profile, width, role="history", receipt="", feedback=True):
        self.feedback = feedback
        self.receipt = receipt
        self.effects = Path(profile) / "saved.effects"
        intents, self.writer = os.pipe()
        self.reader, views = os.pipe()
        self.pid, self.master = pty.fork()
        if not self.pid:
            try:
                os.chdir(profile)
                fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 30, width, 0, 0))
                os.dup2(intents, 60)
                os.dup2(views, 61)
                os.execve(terminal, [terminal, "--exact", "the_program_in_the_terminal", "--nocapture"], {
                    "HOME": profile, "TERM": "xterm-256color", "VAPOR_HOME_TEST_ROLE": role,
                    "VAPOR_HOME_TEST_SAVED": profile + "/saved", "VAPOR_HOME_TEST_RECEIPT": receipt,
                    "VAPOR_DESKTOP_INTENTS": identity(60), "VAPOR_DESKTOP_VIEWS": identity(61),
                    **({"VAPOR_DESKTOP_DELIVERY": identity(61),
                        "VAPOR_DESKTOP_SETUP": identity(61)} if feedback else {}),
                })
            finally:
                os._exit(1)
        os.close(intents)
        os.close(views)
        self.pending = bytearray()
        self.number = 0
        self.packet = None

    def close(self):
        for fd in (self.writer, self.reader, self.master):
            os.close(fd)
        try:
            os.kill(self.pid, signal.SIGHUP)
        except ProcessLookupError:
            pass
        for _ in range(100):
            if os.waitpid(self.pid, os.WNOHANG)[0]:
                return
            time.sleep(0.01)
        os.kill(self.pid, signal.SIGKILL)
        os.waitpid(self.pid, 0)
        raise AssertionError("the private Home did not exit after terminal closure")

    def receive(self, until):
        end = time.monotonic() + 8
        while time.monotonic() < end:
            while b"\n" in self.pending:
                line, _, self.pending = self.pending.partition(b"\n")
                packet = json.loads(line)
                assert packet["v"] == 1 and packet["epoch"]
                if self.packet:
                    for field in ("ack", "revision", "frame"):
                        assert packet[field] >= self.packet[field]
                self.packet = packet
                if until(packet):
                    return packet
            for fd in select.select([self.master, self.reader], [], [], 0.1)[0]:
                data = os.read(fd, 65536)
                assert data, "the stand-in stopped during a request"
                if fd == self.reader:
                    self.pending.extend(data)
        raise AssertionError(f"no reply for input {self.number}")

    def send(self, op, **args):
        self.number += 1
        line = json.dumps({"v": 1, "epoch": self.packet["epoch"], "id": self.number,
                           "intent": {"op": op, **args}}).encode() + b"\n"
        assert os.write(self.writer, line) == len(line)
        return line

    def ask(self, op, error=None, **args):
        self.send(op, **args)
        packet = self.receive(lambda p: p["ack"] == self.number)
        assert packet["error"] == error, (op, packet["error"])
        return packet["overview"]

    # [queue.answer-once] [queue.changed] [screen.guard]
    def answer(self, kind, offer, key):
        text = "SQLite\nfor the café"

        def choose(index):
            return self.ask("choose", frame=self.packet["frame"], key=key, index=index)

        if kind == "several":
            assert self.packet["overview"]["review"]["multiple"]
            for index, checked in [(2, [2]), (1, [1, 2]), (0, [0, 1, 2]), (1, [0, 2])]:
                frame = self.packet["frame"]
                view = choose(index)
                assert view["review"]["selected"] == checked
                assert not view["review"]["ready"] and not view["review"]["writing"]
                self.ask("choose", frame=frame, key=key, index=index, error="stale")
            return key
        if kind == "other":
            choose(1)
            choose(3)
        draft = self.packet["overview"]["draft"]
        assert not draft["text"] and draft["answer"] == key and draft["editable"]
        self.ask("preview", frame=self.packet["frame"], key=key, error="answer")
        view = self.ask("replace", revision=self.packet["revision"], anchor=0, caret=0,
                        insert=text, typing=False)
        assert view["review"]["writing"] and not view["review"]["ready"]
        frame = self.packet["frame"]
        hidden = self.ask("visible", active=False)
        assert hidden["draft"]["text"] == text and not hidden["review"]["ready"]
        self.ask("preview", frame=self.packet["frame"], key=key, error="stale")
        restored = self.ask("visible", active=True)
        assert restored["draft"]["text"] == text and restored["review"]["writing"]
        self.ask("preview", frame=frame, key=key, error="stale")
        self.ask("confirm", frame=self.packet["frame"], key=key, error="not_ready")
        prior = key
        restored = self.ask("cancel", key=key)
        assert restored["draft"]["text"] == "Keep this prompt"
        key = offer()
        assert prior != key
        if kind == "other":
            assert self.packet["overview"]["review"]["selected"] == [1]
            choose(3)
        assert self.packet["overview"]["draft"]["text"] == text
        self.ask("preview", frame=self.packet["frame"], key=prior, error="changed")
        for attempt in range(2):
            view = self.ask("preview", frame=self.packet["frame"], key=key)
            assert view["review"]["written"] and not view["review"]["ready"]
            assert not view["draft"].get("answer") and view["draft"]["text"] == "Keep this prompt"
            expected = "Postgres\n" + text if kind == "other" else text
            assert expected in [row["text"] for row in view["reader"]]
            if attempt == 0:
                assert choose(3 if kind == "other" else 0)["draft"]["text"] == text
        return key

    def review(self, kind, width=1164):
        self.receive(lambda p: p["ack"] == 0)
        self.ask("visible", active=True)
        self.ask("overview", width=width, zoom=100, compact=False)
        if not self.packet["overview"]:
            self.receive(lambda p: p["overview"] is not None)
        answering = kind in ("writing", "other", "several")
        replying = kind in ("reply", "queue", "steer")
        if replying or answering or kind in ("setting", "refresh", "permission"):
            self.ask("replace", revision=self.packet["revision"], anchor=0, caret=0,
                     insert="Keep this prompt", typing=False)
        if replying:
            view = self.ask("read", frame=self.packet["frame"], session="s0")
            assert view["conversation"]["enter"]
            view = self.ask("compose", frame=self.packet["frame"], revision=self.packet["revision"],
                            replying=True, anchor=5, caret=9)
            assert view["draft"]["reply"] == "s0" and not view["draft"]["text"]
            view = self.ask("replace", revision=self.packet["revision"], anchor=0, caret=0,
                            insert="Reply for the café", typing=False)
            button = "send" if kind == "reply" else kind
            if not view["conversation"][button]:
                self.receive(lambda p: p["overview"] and p["overview"]["conversation"][button])
        elif kind == "prompt":
            self.ask("replace", revision=self.packet["revision"], anchor=0, caret=0,
                     insert="Collect the notes\nfor the café", typing=False)
        if kind in ("setting", "refresh"):
            self.ask("browse", frame=self.packet["frame"], page=6 if kind == "setting" else 5)
        elif kind == "permission":
            view = self.ask("browse", frame=self.packet["frame"], page=3)
            assert view["permission"] and not view["question"] and view["controls"]["action"] == 3
            self.ask("review", frame=self.packet["frame"], revision=self.packet["revision"],
                     kind="question", error="terminal")
        elif not replying:
            assert self.packet["overview"]["launch" if kind == "prompt" else "question"]

        def offer():
            if kind == "refresh":
                page = self.packet["overview"]
                assert page["controls"]["page"] == 5 and not page["links"]
                link = page["actions"][0]
                assert link["label"] == "Review refresh…"
                assert "Synthetic reading" in page["reader"][link["paragraph"]]["text"]
                assert "only-recipient" not in json.dumps(page["actions"])
                view = self.ask("follow", frame=self.packet["frame"], index=0)
                assert view["review"]["confirm"] == "Read again" and not view["review"]["ready"]
                assert any("local clients" in p["text"] for p in view["reader"])
                assert view["draft"]["text"] == "Keep this prompt"
                return view["review"]["key"]
            if kind == "setting":
                page = self.packet["overview"]
                assert page["controls"]["page"] == 6 and not page["links"]
                link, = page["actions"]
                assert link["label"] == "Review turning off…"
                assert "Continue incomplete turns" in page["reader"][link["paragraph"]]["text"]
                view = self.ask("follow", frame=self.packet["frame"], index=0)
                assert view["review"]["confirm"] == "Turn off" and not view["review"]["ready"]
                assert view["draft"]["text"] == "Keep this prompt"
                assert any(p["text"] == "After saving · Off" for p in view["reader"])
                return view["review"]["key"]
            name = "question" if answering else "reply" if kind == "queue" else kind
            view = self.ask("review", frame=self.packet["frame"], revision=self.packet["revision"], kind=name)
            assert not view["review"]["ready"] and view["review"]["picked"] is None
            if kind == "permission":
                panel = view["review"]
                assert panel["permission"] and panel["confirm"] == "Send decision"
                assert panel["options"] == ["Allow once", "Reject"] and not panel["selected"]
                assert any(p["text"] == "make **check**\nverify 'café'" and p["role"] == 4
                           and not p.get("runs") for p in view["reader"])
                assert view["draft"]["text"] == "Keep this prompt"
            return view["review"]["key"]

        retired = offer()
        self.ask("visible", active=False)
        self.ask("visible", active=True)
        self.ask("confirm", key=retired, frame=self.packet["frame"], error="not_ready")
        if kind == "writing":
            assert self.packet["overview"]["review"]["writing"]
            self.ask("cancel", key=retired)
        key = offer()
        assert key != retired
        if answering:
            key = self.answer(kind, offer, key)
        frame = self.packet["frame"]
        if kind in ("question", "permission"):
            panel = self.ask("choose", frame=frame, key=key, index=1)["review"]
            assert not panel["ready"] and panel["picked"] == 1
            frame = self.packet["frame"]
        def show(top, bottom):
            self.send("exposed", frame=self.packet["frame"], key=key,
                      area={"top": top, "bottom": bottom, "height": 100, "width": 480})

        show(66, 100)
        self.ask("confirm", key=key, frame=frame, error="not_ready")
        assert not self.effects.exists()
        if kind == "prompt":
            show(0, 55)
            progress = self.receive(lambda p: p["overview"]["review"]["through"] == 55)
            assert not progress["overview"]["review"]["ready"]
            show(52, 100)
        else:
            show(0, 100)
        self.receive(lambda p: p["overview"] and p["overview"]["review"] and p["overview"]["review"]["ready"])
        confirmed = self.packet["frame"]
        duplicate = self.send("confirm", key=key, frame=confirmed)
        assert os.write(self.writer, duplicate) == len(duplicate)
        pending = self.receive(lambda p: p["ack"] == self.number)["overview"]
        if replying:
            assert pending["conversation"]["status"] and not pending["draft"]["editable"]
            assert not pending["review"] and pending["draft"]["reply"] == "s0"
            if self.receipt == "withdraw":
                self.withdraw(pending)
            restored = self.ask("compose", frame=self.packet["frame"], revision=self.packet["revision"],
                                replying=False, anchor=0, caret=0)
            assert restored["draft"]["text"] == "Keep this prompt"
            assert (restored["draft"]["anchor"], restored["draft"]["caret"]) == (5, 9)
        elif not self.feedback:
            assert pending is None, "An older host needs Home to show the result in the terminal"
        else:
            assert not pending["review"] and not pending["draft"]["reply"]
            notice = pending["delivery"]
            if self.receipt:
                if notice["waiting"]:
                    pending = self.receive(lambda p: not p["overview"]["delivery"]["waiting"])["overview"]
                    notice = pending["delivery"]
                title = {"done": "Answer accepted", "started": "Session started",
                         "failed": "Start unconfirmed", "changed": "Question changed or closed"}
                if kind == "setting":
                    title = {"done": "Setting saved", "failed": "Save unconfirmed"}
                    assert pending["draft"]["text"] == "Keep this prompt"
                if kind == "refresh":
                    title = {"done": "Usage check finished", "failed": "Usage check unconfirmed"}
                    assert pending["draft"]["text"] == "Keep this prompt"
                assert notice["title"] == title[self.receipt]
                assert notice["problem"] == (self.receipt in ("failed", "changed"))
                if self.receipt == "failed" and kind == "prompt":
                    assert pending["draft"]["text"] == "Collect the notes\nfor the café" and pending["launch"]
                self.ask("dismiss_delivery", frame=confirmed, error="stale")
                cleared = self.ask("dismiss_delivery", frame=self.packet["frame"])
                assert not cleared["delivery"]
            else:
                assert notice["waiting"] and not notice["session"]
                self.ask("dismiss_delivery", frame=self.packet["frame"], error="stale")
        self.ask("confirm", frame=confirmed, key=key, error="not_ready")
        end = time.monotonic() + 3
        while not self.effects.exists() and time.monotonic() < end:
            time.sleep(0.01)
        effects = self.effects.read_text().splitlines()
        if self.receipt == "withdraw":
            assert "check" in effects and [e for e in effects if e != "check"] == ["queue", "withdraw"]
        else:
            assert effects == [kind]

    # [sessions.open] Check the same queue entry and withdraw it. A repeated
    # confirmation cannot put the recovered draft back on the wire.
    def withdraw(self, view):
        def waiting_for_receipt(packet):
            return (packet["overview"]["conversation"].get("pending") or {}).get("check")
        if not waiting_for_receipt(self.packet):
            view = self.receive(waiting_for_receipt)["overview"]
        assert view["conversation"]["pending"] == {"check": True, "change": "withdraw"}
        old = self.packet["frame"]
        self.ask("check_reply", frame=old)
        if not waiting_for_receipt(self.packet):
            self.receive(waiting_for_receipt)
        page = self.ask("review", frame=self.packet["frame"], revision=self.packet["revision"], kind="resolve")
        panel = page["review"]
        assert panel["resolution"] and panel["confirm"] == "Withdraw reply" and not panel["ready"]
        assert any(p["text"] == "Reply for the café" for p in page["reader"])
        self.ask("confirm", key=panel["key"], frame=self.packet["frame"], error="not_ready")
        self.send("exposed", key=panel["key"], frame=self.packet["frame"],
                  area={"top": 0, "bottom": 100, "height": 100, "width": 480})
        self.receive(lambda p: p["overview"]["review"] and p["overview"]["review"]["ready"])
        frame = self.packet["frame"]
        self.ask("confirm", key=panel["key"], frame=frame)
        if not self.packet["overview"]["draft"]["editable"]:
            self.receive(lambda p: p["overview"]["draft"]["editable"])
        current = self.packet["overview"]
        assert current["draft"]["text"] == "Reply for the café"
        assert "Draft kept" in current["conversation"]["status"]
        assert not current["conversation"].get("pending")
        self.ask("check_reply", frame=old, error="stale")
        self.ask("confirm", key=panel["key"], frame=frame, error="not_ready")

    # [settings.first-run] Use the real first-run list and the real numbered reply.
    def check_defaults(self, later):
        def type_after_setup():
            text = "Write the café notes"
            edited = self.ask("replace", revision=self.packet["revision"], anchor=0, caret=0,
                              insert=text, typing=False)
            assert edited["draft"]["text"] == text and not edited["review"]

        self.receive(lambda p: p["ack"] == 0)
        self.ask("visible", active=True)
        self.ask("overview", width=480, zoom=100, compact=True)
        if not self.packet["overview"]:
            self.receive(lambda p: p["overview"] is not None)
        view = self.packet["overview"]
        panel = view["review"]
        assert panel["defaults"] and not panel["ready"] and not panel["saving"]
        assert any(p["text"] == "Managed" for p in view["reader"])
        assert len(panel["options"]) == len(panel["choices"]) == 1
        assert panel["options"][0].startswith("Turn off ")
        before = panel["key"]
        view = self.ask("choose", frame=self.packet["frame"], key=before, index=0)
        new = view["review"]
        assert not new["ready"] and new["options"][0].startswith("Turn on ")
        assert before != new["key"] and not self.effects.exists()
        if later:
            view = self.ask("cancel", key=new["key"])
            assert not view["review"] and view["draft"]["editable"] and not self.effects.exists()
            type_after_setup()
            assert not self.effects.exists()
            return
        self.ask("confirm", frame=self.packet["frame"], key=new["key"], error="not_ready")
        self.send("exposed", frame=self.packet["frame"], key=new["key"],
                  area={"top": 0, "bottom": 100, "height": 100, "width": 480})
        self.receive(lambda p: p["overview"]["review"]["ready"])
        save = self.send("confirm", frame=self.packet["frame"], key=new["key"])
        assert os.write(self.writer, save) == len(save)
        if self.receipt in ("changed", "failed"):
            title = "Defaults unchanged" if self.receipt == "changed" else "Defaults unconfirmed"
            packet = self.receive(lambda p: p["ack"] == self.number and p["overview"]
                                  and any(line["text"] == title for line in p["overview"]["reader"]))
            current = packet["overview"]["review"]
            assert current["defaults"] and not current["saving"] and not current["ready"]
            assert current["key"] != new["key"] and current["options"] == new["options"]
            self.ask("confirm", frame=packet["frame"], key=current["key"], error="not_ready")
            assert self.effects.read_text().splitlines() == ["defaults"]
            return
        result = self.receive(lambda p: p["ack"] == self.number and p["overview"]
                              and not p["overview"]["review"] and p["overview"]["delivery"]
                              and not p["overview"]["delivery"]["waiting"])
        assert result["overview"]["delivery"]["title"] == "Defaults saved"
        type_after_setup()
        assert self.effects.read_text().splitlines() == ["defaults"]

    def check_mission_reports(self, view):
        # [missions.list] The native overview shares the terminal's latest update.
        overview = "\n".join(p["text"] for p in view["reader"])
        assert "Six answered today, none left." in overview and "problem" in overview
        assert overview.count("4 P1 unassigned") == 1
        assert any("Answer new issues" in p["text"] and "4 P1 unassigned" in p["text"]
                   for p in view["reader"])
        assert "Six issues need a reply" not in overview and "Write the upgrade guide" not in overview
        page = self.ask("browse", frame=self.packet["frame"], page=4)
        assert page["controls"]["page"] == 4
        brief = "\n".join(p["text"] for p in page["reader"])
        assert brief.count("One worker is fixing two screen tests.") == 1
        assert brief.count("4 P1 unassigned") == 1
        assert brief.index("4 P1 unassigned") < brief.index("Six answered today")
        assert "Status without these reports" not in brief
        index = next(i for i, link in enumerate(page["links"])
                     if link["label"] == "Details"
                     and "Answer new issues" in page["reader"][link["paragraph"]]["text"])
        heading = page["reader"][page["links"][index]["paragraph"]]["text"]
        assert "4 P1 unassigned" in heading and "Six answered today" not in heading
        page = self.ask("follow", frame=self.packet["frame"], index=index)
        assert page["mission"] == "m2"
        details = "\n".join(p["text"] for p in page["reader"])
        assert details.index("w1 result #4") < details.index("w1 problem #3")
        assert details.index("w1 problem #3") < details.index("Status without these reports")
        assert details.index("Status without these reports") < details.index("Six issues need a reply")
        assert details.count("Six answered today, none left.") == 1
        assert details.count("Current findings · 4 unassigned · 4 P1 pending") == 1
        assert "4 P1 unassigned" not in details
        assert "Status without these reports · Six issues need a reply" in details
        assert any("w1 result #4" in p["text"] and "Six answered today" in p["text"] for p in page["reader"])
        assert "One worker is fixing two screen tests." not in details
        assert "waits until now" not in details
        assert "scheduled" in details and "Write the upgrade guide" not in details
        assert "The first check timed out." not in details
        for label, visible in [("Show log", True), ("Hide log", False)]:
            index = next(i for i, link in enumerate(page["links"]) if link["label"] == label)
            page = self.ask("follow", frame=self.packet["frame"], index=index)
            assert page["mission"] == "m2"
            assert any("The first check timed out." in p["text"] for p in page["reader"]) == visible
        home = self.ask("browse", frame=self.packet["frame"], page=0)
        assert home["controls"]["page"] == 0 and home["rows"] == view["rows"]

    # [sessions.reopen] The reader never chooses the ID or writes directly to Rex.
    def check_history(self, draft):
        self.receive(lambda p: p["ack"] == 0)
        self.ask("visible", active=True)
        self.ask("overview", width=480, zoom=120, compact=True)
        if not self.packet["overview"]:
            self.receive(lambda p: p["overview"] is not None)
        if draft:
            self.ask("replace", revision=self.packet["revision"], anchor=0, caret=0, insert=draft, typing=False)
        result = self.ask("search", query="caraway")
        if result["waiting"]:
            result = self.receive(lambda p: not p["overview"]["waiting"])["overview"]
        row = next(r for r in result["rows"] if r["title"] == "Caraway notes")
        page = self.ask("read", frame=self.packet["frame"], session=row["id"])
        for cancel in (True, False):
            index = next(i for i, link in enumerate(page["links"]) if link["label"] == "Review reopening…")
            shown = self.ask("follow", frame=self.packet["frame"], index=index)
            panel = shown["review"]
            assert panel["confirm"] == "Open in Rex" and not panel["ready"]
            assert any("current settings" in p["text"] for p in shown["reader"])
            assert not self.effects.exists()
            key = panel["key"]
            self.ask("confirm", key=key, frame=self.packet["frame"], error="not_ready")
            if cancel:
                page = self.ask("cancel", key=key)
                assert page["query"] == "caraway" and page["draft"]["text"] == draft
        self.send("exposed", key=key, frame=self.packet["frame"],
                  area={"top": 0, "bottom": 100, "height": 100, "width": 480})
        self.receive(lambda p: p["overview"]["review"]["ready"])
        commit = self.send("confirm", frame=self.packet["frame"], key=key)
        assert os.write(self.writer, commit) == len(commit)
        reply = self.receive(lambda p: p["ack"] == self.number and p["overview"]
                             and p["overview"]["delivery"] and not p["overview"]["delivery"]["waiting"])["overview"]
        assert reply["delivery"]["title"] == ("Prompt unchanged" if draft else "Request restored")
        assert reply["draft"]["text"] == (draft or "Original request")
        assert not reply["review"] and self.effects.read_text().splitlines() == ["reopen"]

    def check_link(self):
        self.receive(lambda p: p["ack"] == 0)
        self.ask("visible", active=True)
        self.ask("overview", width=480, zoom=120, compact=True)
        if not self.packet["overview"]:
            self.receive(lambda p: p["overview"] is not None)
        self.ask("read", frame=self.packet["frame"], session="s5")
        view = self.ask("browse", frame=self.packet["frame"], page=2)
        source = self.packet["frame"]
        at = next(i for i, link in enumerate(view["links"]) if link["label"] == "Inspect link…")
        shown = self.ask("follow", frame=source, index=at)
        review = shown["review"]
        assert shown["reader"][review["address"]]["text"] == "https://example.invalid/review?tab=1#approval"
        assert review["confirm"] == "Open in browser" and not review["ready"]
        assert shown["draft"] == view["draft"]
        restored = self.ask("cancel", key=review["key"])
        assert restored["reader"] == view["reader"] and restored["draft"] == view["draft"]
        self.ask("follow", frame=source, index=at, error="stale")
        self.ask("confirm", frame=self.packet["frame"], key=review["key"], error="not_ready")

    def exercise(self):
        self.receive(lambda p: p["ack"] == 0)
        self.ask("visible", active=True)
        self.ask("overview", width=480, zoom=100, compact=True)
        if not self.packet["overview"]:
            self.receive(lambda p: p["overview"] is not None)
        view = self.packet["overview"]
        self.check_mission_reports(view)
        assert len(view["rows"]) == 13 and not view["style"][6]
        assert view["controls"]["action"] == 0 and view["composer"][0] < view["composer"][1]
        panes = view["layout"]
        assert panes["sessions"]["list"] and not panes["sessions"]["reader"]
        assert panes["reading"]["back"] and panes["reading"]["reader"]
        assert panes["reading"] == panes["collapsed"]
        assert sum(f["count"] for f in view["filters"][1:]) == len(view["rows"])
        first = self.packet["frame"]
        for choice in view["filters"][1:]:
            shown = self.ask("filter", frame=self.packet["frame"], section=choice["index"])
            # Filtering to one status removes the gap from the preceding
            # group. All other attributes and the ranked order must match.
            expected = [dict(r, cues=r["cues"] & ~1) for r in view["rows"] if r["status"] == choice["label"]]
            assert shown["rows"] == expected, (shown["rows"], expected)
            assert shown["filter"] == choice["index"] and len(shown["rows"]) == choice["count"]
        self.ask("filter", frame=first, section=0, error="stale")
        assert self.ask("filter", frame=self.packet["frame"], section=0)["rows"] == view["rows"]
        # [sessions.open] [queue.changed] A detail link only selects a request.
        session = next(r for r in view["rows"] if r["title"] == "Add rate limits to the public API")
        assert "counters" in session["excerpt"]["text"]
        waiting = self.ask("read", frame=self.packet["frame"], session=session["id"])
        link, = waiting["links"]
        assert set(link) == {"paragraph", "label"} and link["label"] == "Review request"
        assert "counters" in waiting["reader"][link["paragraph"]]["text"]
        assert sum("Needs you" in row["text"] for row in waiting["reader"]) == 1
        frame = self.packet["frame"]
        self.ask("follow", frame=frame, index=1, error="missing")
        assert self.packet["frame"] == frame, "An invalid link retired the unchanged reader"
        request = self.ask("follow", frame=frame, index=0)
        assert request["controls"]["page"] == 3 and request["review"] is None
        assert "counters" in next(r["label"] for r in request["requests"] if r["selected"])
        assert request["draft"] == view["draft"]
        self.ask("follow", frame=frame, index=0, error="stale")
        self.ask("request", frame=self.packet["frame"], index=0)
        self.ask("browse", frame=self.packet["frame"], page=0)
        old_frame = self.packet["frame"]
        # Lose the middle snapshots. The latest reply still carries the entire view.
        self.send("search", query="fl")
        self.send("search", query="flak")
        result = self.ask("search", query="flaky")
        if result["waiting"]:
            result = self.receive(lambda p: not p["overview"]["waiting"])["overview"]
        assert result["query"] == "flaky"
        item = next(r for r in result["rows"] if r["title"] == "Fix the flaky upload test")
        self.ask("read", frame=old_frame, session=item["id"], error="stale")
        detail = self.ask("read", frame=self.packet["frame"], session=item["id"])
        assert detail["reader"][0]["text"] == item["title"]
        revision = self.packet["revision"]
        text = "one 👩🏽‍💻\ncafé 更新"
        duplicate = self.send("replace", revision=revision, anchor=0, caret=0, insert=text, typing=False)
        assert os.write(self.writer, duplicate) == len(duplicate)
        resized = self.ask("resize", width=1164, zoom=115, compact=False)
        assert resized["style"][6] and resized["draft"]["text"] == text
        assert resized["controls"]["action"] in (1, 2)
        saved = self.packet["revision"]
        inbox = self.ask("browse", frame=self.packet["frame"], page=3)
        assert inbox["layout"]["reading"]["picker"] and len(inbox["requests"]) == 4
        # Older v1 windows require all eight flags and know only the Workers control.
        for layout in (panes, inbox["layout"]):
            for mode in ("sessions", "reading", "collapsed"):
                for flag in ("list", "reader", "back", "reply", "workers", "density", "balances", "editor"):
                    assert type(layout[mode][flag]) is bool
                assert not layout[mode]["workers"]
        assert all(set(row) == {"label", "selected"} for row in inbox["requests"])
        index = next(i for i, row in enumerate(inbox["requests"]) if "counters" in row["label"])
        menu = self.packet["frame"]
        self.ask("request", frame=menu, index=len(inbox["requests"]), error="missing")
        chosen = self.ask("request", frame=menu, index=index)
        assert [i for i, row in enumerate(chosen["requests"]) if row["selected"]] == [index]
        assert chosen["review"] is None and chosen["draft"] == resized["draft"]
        assert chosen["selected"] == item["id"] and chosen["query"] == "flaky"
        self.ask("request", frame=menu, index=0, error="stale")
        # All unselected headings still target the original queue after
        # the selected request has moved to the top of the reader.
        assert not chosen["links"] and len(chosen["actions"]) == len(chosen["requests"]) - 1
        other = chosen["actions"][-1]
        number = int(chosen["reader"][other["paragraph"]]["text"].split(".", 1)[0])
        self.ask("follow", frame=menu, index=0, error="stale")
        selected = self.ask("follow", frame=self.packet["frame"], index=len(chosen["actions"]) - 1)
        assert selected["requests"][number - 1]["selected"] and not selected["review"]
        assert selected["draft"] == resized["draft"]
        missions = self.ask("browse", frame=self.packet["frame"], page=4)
        index = next(i for i, w in enumerate(missions["workers"]) if w["label"].startswith("Fix the resize test"))
        assert missions["worker"] is None
        assert missions["layout"]["reading"]["picker"] and missions["layout"]["reading"]["list"]
        assert missions["layout"]["reading"]["workers"]
        # [missions.list] Keep the list short. Open a mission and then read a worker.
        def follow(view, label):
            index = next(i for i, link in enumerate(view["links"]) if link["label"] == label)
            return self.ask("follow", frame=self.packet["frame"], index=index)

        assert not any("Fix the resize test" in row["text"] for row in missions["reader"])
        detail = follow(missions, "Details")
        assert detail["mission"] == "m0" and detail["worker"] is None
        worker = follow(detail, "Read session")
        assert worker["worker"] == {"mission": "m0", "session": "m0-w0"}
        assert worker["draft"] == resized["draft"] and worker["selected"] == item["id"]
        old = self.packet["frame"]
        previous = self.ask("travel", frame=old, forward=False)
        assert previous["mission"] == "m0" and not previous["worker"]
        assert previous["visits"]["current"] == detail["visits"]["current"]
        self.ask("travel", frame=old, forward=True, error="stale")
        returned = self.ask("travel", frame=self.packet["frame"], forward=True)
        assert returned["worker"] == worker["worker"] and returned["reader"] == worker["reader"]
        assert returned["visits"]["current"] == worker["visits"]["current"]
        assert returned["draft"] == resized["draft"] and not returned["review"]
        assert follow(worker, "Mission")["reader"] == detail["reader"]
        assert follow(detail, "All missions")["reader"] == missions["reader"]
        menu = self.packet["frame"]
        self.ask("worker", frame=menu, index=len(missions["workers"]), error="missing")
        worker = self.ask("worker", frame=menu, index=index)
        assert worker["worker"] == {"mission": "m0", "session": "m0-w0"}
        assert worker["reader"][0]["text"] == "Fix the resize test" and not worker["conversation"]["enter"]
        assert worker["selected"] == item["id"] and worker["draft"] == resized["draft"]
        assert worker["layout"]["collapsed"]["picker"] and not worker["layout"]["collapsed"]["reply"]
        self.ask("worker", frame=menu, index=index, error="stale")
        back = self.ask("browse", frame=self.packet["frame"], page=4)
        assert back["reader"] == missions["reader"] and back["worker"] is None
        returned = self.ask("browse", frame=self.packet["frame"], page=1)
        assert returned["selected"] == item["id"] and returned["query"] == "flaky"
        assert self.packet["revision"] == saved
        self.ask("undo", revision=revision, redo=False, error="stale")
        self.ask("visible", active=False)
        self.ask("undo", revision=saved, redo=False, error="stale")
        self.ask("visible", active=True)
        assert self.ask("undo", revision=saved, redo=False)["draft"]["text"] == ""
        assert self.ask("undo", revision=self.packet["revision"], redo=True)["draft"]["text"] == text
        end = len("one 👩🏽‍💻".encode())
        assert self.ask("terminal", frame=self.packet["frame"], revision=self.packet["revision"],
                        anchor=end, caret=4, route="prompt") is None
        self.ask("visible", active=True)
        draft = self.ask("overview", width=480, zoom=100, compact=True)["draft"]
        assert [draft[k] for k in ("text", "anchor", "caret")] == [text, end, 4]


if __name__ == "__main__":
    for columns in (40, 60, 80):
        with tempfile.TemporaryDirectory() as profile:
            window = Window(str(Path(sys.argv[1]).resolve(strict=True)), profile, columns)
            try:
                window.exercise()
            finally:
                window.close()
            print(f"Home passed at {columns} columns.")
    with tempfile.TemporaryDirectory() as profile:
        window = Window(str(Path(sys.argv[1]).resolve(strict=True)), profile, 60, "article")
        try:
            window.check_link()
        finally:
            window.close()
        print("Inspected a link without opening the browser.")
    for draft in ("", "Keep my notes for café"):
        with tempfile.TemporaryDirectory() as profile:
            window = Window(str(Path(sys.argv[1]).resolve(strict=True)), profile, 60, "reopen", "draft")
            try:
                window.check_history(draft)
            finally:
                window.close()
            print("Reopened a search result once without sending a prompt.")
    for kind in ("question", "prompt", "reply", "queue", "steer", "permission"):
        with tempfile.TemporaryDirectory() as profile:
            window = Window(str(Path(sys.argv[1]).resolve(strict=True)), profile, 144,
                            "review" if kind in ("question", "prompt") else kind)
            try:
                window.review(kind)
            finally:
                window.close()
            print(f"One {kind} reached the stand-in across focus loss and retries.")
    with tempfile.TemporaryDirectory() as profile:
        window = Window(str(Path(sys.argv[1]).resolve(strict=True)), profile, 144, "queue", "withdraw")
        try:
            window.review("queue")
        finally:
            window.close()
        print("A checked, withdrawn reply restored exactly one draft.")
    for width in (480, 784, 1164):
        for kind in ("writing", "several", "other"):
            with tempfile.TemporaryDirectory() as profile:
                window = Window(str(Path(sys.argv[1]).resolve(strict=True)), profile, width // 10, kind)
                try:
                    window.review(kind, width)
                finally:
                    window.close()
                print(f"One {kind} answer at {width} points reached the stand-in.")
    for later, receipt in [(True, "done"), (False, "failed"), (False, "changed"), (False, "done")]:
        with tempfile.TemporaryDirectory() as profile:
            window = Window(str(Path(sys.argv[1]).resolve(strict=True)), profile, 60, "defaults", receipt)
            try:
                window.check_defaults(later)
            finally:
                window.close()
            print("Deferred defaults." if later else f"One save with {receipt} receipt.")
    for kind in ("prompt", "question"):
        with tempfile.TemporaryDirectory() as profile:
            window = Window(str(Path(sys.argv[1]).resolve(strict=True)), profile, 60, "review", feedback=False)
            try:
                window.review(kind, 480)
            finally:
                window.close()
            print(f"Older host saw the {kind} handoff to the same Home.")
    for kind, result in (("prompt", "started"), ("prompt", "failed"), ("question", "done"),
                         ("other", "changed"), ("writing", "done"), ("setting", "done"), ("setting", "failed"),
                         ("refresh", "done"), ("refresh", "failed")):
        with tempfile.TemporaryDirectory() as profile:
            role = "review" if kind in ("prompt", "question") else kind
            window = Window(str(Path(sys.argv[1]).resolve(strict=True)), profile, 60, role, result)
            try:
                window.review(kind, 480)
            finally:
                window.close()
            print(f"Stayed native through {kind} result {result}.")
