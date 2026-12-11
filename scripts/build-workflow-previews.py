#!/usr/bin/env python3
"""Rebuild the public client catalog from an offline vapor-spec checkout (Python 3.11+)."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys

# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

SOURCE = "75e8a9abccd1df9ece16f3446c53cf3e5e7f12f7"
READER = "3d588d7d050d9cb5d1b947488a24f8fc6be24a7c6adefbcec5cd5d6463a37a65"
PACKAGES = (
    ("release-guide", "check-a-guide", "Check a guide after each release", "1cad9c42b556bca1b446eb54de8f2602ef2a7e3412d56d906942e0023d375626"),
    ("software-handoff", "review-a-change", "Review a change", "f90992d54b63112be830b17e1f7dfdf5627a9dfbb6e1928622d33752dcd5a17d"),
)
DESTINATION = Path(__file__).resolve().parents[1] / "specs/ui/workflows/catalog.json"


def pinned_file(path, pin):
    # The supplied source tree is private to the build. Bind each consumed byte to its public revision.
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as source:
        if not stat.S_ISREG(os.fstat(source.fileno()).st_mode):
            sys.exit("Expected a regular workflow source file.")
        raw = source.read(128 * 1024 + 1)
    if len(raw) > 128 * 1024 or hashlib.sha256(raw).hexdigest() != pin:
        sys.exit(f"Workflow source differs from vapor-spec {SOURCE}.")
    return raw


def condition(edge, labels):
    guard = edge["guard"]
    label = labels[edge["from"]]
    if "status" in guard:
        return f"{label} succeeds"
    literal = json.dumps(guard["equals"], ensure_ascii=False)
    return f'{label} returns {guard["field"]} = {literal}'


WORK = {
    "mailbox.entry": "Read a mailbox event",
    "mission.pass": "Run a Mission pass",
    "mission.checkpoint": "Checkpoint the Mission",
    "program.task": "Perform a program step",
}
WAITS = {
    "event": "Event",
    "forum_answer": "Answer to the linked Forum question",
    "program_entry": "Program entry",
    "decision": "Decision",
}
PERMISSIONS = {"read": "Read", "disclose": "Disclose", "effect": "Request"}


def step_presentation(step, graph, labels):
    role = step["role"]
    details = [["Work", WORK[step["primitive"]]], ["Role", f'{role} ({graph["roles"][role]})']]
    incoming = [edge for edge in graph["edges"] if edge["to"] == step["id"]]
    if incoming:
        details.append(["Start after all", " and ".join(condition(edge, labels) for edge in incoming)])
        failure = "Skip this step" if step["on_failure"] == "skip" else "Pause this step"
        details.append(["If a prerequisite fails", failure])
    for edge in graph["edges"]:
        if edge["from"] == step["id"]:
            details.append(["Next", f'{labels[edge["to"]]} when {condition(edge, labels)}'])
    if step["wait"]:
        wait = step["wait"]
        value = WAITS[wait["kind"]]
        if (wait["kind"], wait.get("key")) == ("program_entry", "task.done"):
            value = "A recorded program step completion"
        elif wait["kind"] != "forum_answer":
            value += " · " + wait["key"]
        details.append(["Wait for", value])
    for ref in step["inputs"]:
        details.append(["Input", ref])
    for field, kind in step["outputs"].items():
        details.append(["Output", f"{field} ({kind})"])
    for name in step["grants"]:
        grant = graph["grants"][name]
        verb = PERMISSIONS[grant["kind"]]
        details.append(["Permission", f'{verb} {grant["subject"]} for {grant["recipient"]}'])
    for effect in step["effects"]:
        details.append(["Proposed effect", effect["reference"][-1] + " · " + effect["operation"]])
    program = graph["mission"]["program"]
    if program:
        details.append(["Program limit", f'{program["concurrency"]} concurrent steps'])
        for trigger, operation in program["possible_effects"].items():
            if trigger != "ready_task":
                timing = "after every step finishes" if trigger == "all_tasks_terminal" else "on " + trigger.replace("_", " ")
                details.append(["Program effect", f"{operation} {timing}"])
    return {"id": step["id"], "label": step["label"], "details": details}


def build(folder):
    reader = folder / "preview.py"
    reader_source = pinned_file(reader, READER)
    catalog = []
    for directory, slug, title, pin in PACKAGES:
        package = folder / directory
        result = subprocess.check_output([sys.executable, "-I", "-B", "-", package, pin], input=reader_source)
        graph = json.loads(result)
        labels = {step["id"]: step["label"] for step in graph["steps"]}
        steps = [step_presentation(step, graph, labels) for step in graph["steps"]]
        manifest = json.loads(pinned_file(package / "manifest.json", pin))
        if manifest["examples"]["path"] != "examples.json":
            sys.exit("This catalog requires the pinned example source.")
        source = pinned_file(package / "examples.json", manifest["examples"]["sha256"])
        examples = [
            {
                "id": example["name"],
                "observations": [[item["step"], item["status"]] for item in example["observations"]],
                "outcomes": example["outcomes"],
            }
            for example in json.loads(source)
        ]
        edges = [
            {"source": edge["from"], "target": edge["to"], "condition": condition(edge, labels)}
            for edge in graph["edges"]
        ]
        catalog.append({
            "edges": edges,
            "id": graph["package"],
            "slug": slug,
            "revision": pin,
            "title": title,
            "steps": steps,
            "examples": examples,
        })
    return json.dumps(catalog, ensure_ascii=False, indent=2) + "\n"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("spec_fixtures", type=Path, help=f"fixtures/workflows at vapor-spec revision {SOURCE}")
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    generated = build(args.spec_fixtures)
    if args.check:
        if DESTINATION.read_text() != generated:
            sys.exit("Bundled workflow presentations differ from the pinned packages.")
    else:
        DESTINATION.write_text(generated)
