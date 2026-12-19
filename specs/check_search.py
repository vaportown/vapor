# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Check the work of the five bounded searches and two small transition graphs."""

import hashlib
from pathlib import Path
import re
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
# Generated states, including repeats, and distinct states. Measure work in
# visits, since the speed and number of workers vary between runners.
SEARCHES = {
    "GroupChainSmall.cfg": (1722461, 740210),
    "GroupChainLiarSmall.cfg": (431039, 190582),
    "GroupChainHeldLiarSmall.cfg": (557821, 243116),
    "GroupRecoverySmall.cfg": (473661, 149830),
    "GroupRecoveryLiarOrder.cfg": (142279, 14995),
}

# From the models before pruning repeated successors (9ad13ed7). Limit MaxV
# only for the DOT export. The five complete searches use their own bounds.
PROBES = (
    ("GroupChain", "GroupChainSmall.cfg", 4, 2, 606, 989,
     "a9c962693ce8e83155875fa312ef0c8a53fc8020ca7394a1ae639fbb72a8836c"),
    ("GroupRecovery", "GroupRecoveryLiarOrder.cfg", 8, 5, 85, 150,
     "a40bae41b236ef2647eb77793ab4208398bdf4387deb6e6c452629e3cf2cf697"),
)


def check_counts(rows, expected):
    counts = {}
    for row in rows:
        name, generated, distinct = row.split()
        if name in counts:
            raise ValueError(f"duplicate result for {name}")
        counts[name] = (int(generated), int(distinct))
    for name, (limit, states) in expected.items():
        if name not in counts:
            raise ValueError(f"missing search for {name}")
        actual, reached = counts[name]
        if reached != states:
            raise ValueError(f"{name} reached {reached} states, expected {states}. Compare both graphs.")
        if actual > limit:
            raise ValueError(f"{name} generated {actual} states, above {limit}")
        if actual < limit:
            raise ValueError(f"{name} generated fewer states. Verify the graph and lower {limit} to {actual}.")


def graph(lines):
    """Compare state labels, initial membership, and distinct non-stuttering edges."""
    labels, initial, edges = {}, set(), set()
    for line in lines:
        node = re.fullmatch(rb'(-?\d+) \[label="(.+)"(,style = filled)?\];?', line)
        edge = re.fullmatch(rb'(-?\d+) -> (-?\d+) \[.*\];', line)
        if node:
            key, label, first = node.groups()
            if key in labels:
                raise ValueError("duplicate state ID")
            labels[key] = hashlib.sha256(label).digest()
            if first:
                initial.add(key)
        elif edge:
            edges.add(edge.groups())
        elif b" -> " in line or b"[label=" in line or re.match(rb"-?\d", line):
            raise ValueError("unrecognized TLC graph record")
    if not initial or len(set(labels.values())) != len(labels):
        raise ValueError("missing initial state or ambiguous labels")
    if any(key not in labels for edge in edges for key in edge):
        raise ValueError("edge without both endpoints")
    # [Next]_vars already permits every stuttering step. Changes that only
    # duplicate an edge affect the generated count, not the transition set.
    steps = [b"e" + labels[a] + labels[b] for a, b in edges if a != b]
    if not steps:
        raise ValueError("empty transition set")
    states = [(b"i" if key in initial else b"s") + label for key, label in labels.items()]
    digest = hashlib.sha256(b"".join(sorted(states + steps))).hexdigest()
    return len(states), len(steps), digest


def probe(jar, module, config, bound, reduced, states, edges, digest):
    text = (HERE / config).read_text()
    text, edits = re.subn(rf"(?m)^    MaxV = {bound}$", f"    MaxV = {reduced}", text)
    if edits != 1:
        raise ValueError(f"{config} expected MaxV = {bound}")
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder)
        source = module + ".tla"
        (path / source).write_bytes((HERE / source).read_bytes())
        (path / config).write_text(text)
        result = subprocess.run([
            "java", "-XX:TieredStopAtLevel=1", "-Xmx512m", "-cp", str(jar), "tlc2.TLC",
            "-workers", "1", "-fp", "1", "-seed", "713", "-checkpoint", "0", "-deadlock",
            "-cleanup", "-noGenerateSpecTE", "-metadir", "states", "-config", config,
            "-dump", "dot", "graph", source,
        ], cwd=path, timeout=90, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        if result.returncode or result.stdout.count("Model checking completed. No error has been found.") != 1:
            raise ValueError(f"{config} graph export failed\n{result.stdout[-2000:]}")
        actual = graph((path / "graph.dot").read_bytes().splitlines())
        if actual != (states, edges, digest):
            raise ValueError(f"{config} with MaxV = {reduced} changed its graph to {actual}")
        print(f"{module} with MaxV = {reduced} matched {states} states and {edges} transitions")


if __name__ == "__main__":
    try:
        check_counts(Path(sys.argv[2]).read_text().splitlines(), SEARCHES)
        for case in PROBES:
            probe(Path(sys.argv[1]).resolve(strict=True), *case)
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        sys.exit(str(error))
