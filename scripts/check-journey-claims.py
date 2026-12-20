#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Replay source and document edits to the journey map with independent Cumulus scans."""

from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
CASES = ROOT / "scripts/fixtures/terminal-journey-mutations.json"


def probe(item):
    name, case = item
    kind = case.get("kind", "source")
    if kind not in ("source", "document") or case["path"] != "vlint.journeys.json":
        raise ValueError(f"{name} needs a journey source or document edit")
    result = subprocess.run(
        ["cumulus", "probe", case["path"], "--pointer", case["pointer"],
         "--value", json.dumps(case["value"]), "--json"],
        cwd=ROOT, capture_output=True, text=True, timeout=20,
    )
    expected = case["expect"]
    # A quiet control exits 1 with a report. An unreadable input or a
    # missing pointer must fail even when no claim was meant to change.
    if result.returncode != (0 if expected else 1):
        raise ValueError(f"{name} returned {result.returncode}: {result.stderr}")
    report = json.loads(result.stdout)
    source = expected if kind == "source" else []
    if (report["path"] != case["path"] or report["source"] != source
            or report["document"] != (expected if kind == "document" else [])
            or report["affected"] != expected
            or not set(report["broken"]).issubset(source)
            or "expectBroken" in case and report["broken"] != case["expectBroken"]):
        raise ValueError(f"{name} changed the wrong claims: {report}")


def main():
    cases = json.loads(CASES.read_bytes())
    standard = json.loads((ROOT / "cumulus.tests.json").read_bytes())["cases"]
    if not cases or not cases.keys().isdisjoint(standard):
        raise ValueError("Journey cases must be present and distinct from the shared suite")
    with ThreadPoolExecutor(max_workers=3) as workers:
        list(workers.map(probe, cases.items()))
    print(f"{len(cases)} journey claim probes passed")


if __name__ == "__main__":
    main()
