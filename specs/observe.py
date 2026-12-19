#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Run synthetic observations for a pinned rule or a CI job. Check saved results offline."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys

# CI may copy this script from the base commit into a temporary directory.
# The cases and products being compared live in the checkout, never beside that copy.
ROOT = Path.cwd()
CASES = "specs/observations"
# Keep commands here. A case can name an exact Rust test, never a command or an option.
LIBS = {
    "fast": ["--workspace", "--exclude", "vapor-view-peers", "--exclude", "vapor-vocab",
             "--exclude", "vapor-client"],
}
JOBS = ["formal-tla", *LIBS]
FIELDS = {"version", "component", "job", "test", "sources", "scope", "limits", "expect"}


def unique(pairs):
    if len(dict(pairs)) != len(pairs):
        raise ValueError("duplicate JSON key")
    return dict(pairs)


def parse(data):
    return json.loads(data, object_pairs_hook=unique)


def encode(data):
    # Python considers True, 1, and 1.0 equal.
    return json.dumps(data, sort_keys=True, allow_nan=False, separators=(",", ":"))


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT)


def read(path, revision):
    if revision:
        return git("show", f"{revision}:{path}")
    source = ROOT / path
    if source.resolve() != source:
        raise ValueError(f"expected a regular file at {path}")
    return source.read_bytes()


def catalog(revision=None):
    runner = "specs/observe.py"
    observers = [runner]
    if revision:
        paths = git("ls-tree", "-r", "--name-only", revision, "--", CASES).decode().splitlines()
        paths = [p for p in paths if p.endswith(".json")]
        # The quota example shipped before the shared runner.
        if not git("ls-tree", revision, "--", runner):
            observers = []
    else:
        paths = [str(p.relative_to(ROOT)) for p in sorted((ROOT / CASES).rglob("*.json"))]
    lock = parse(read(".spec/lock.json", revision))
    raw = read(".spec/index.json", revision)
    if hashlib.sha256(raw).hexdigest() != lock["sha256"]:
        raise ValueError("spec index differs from its lock")
    rules = parse(raw)["statements"]
    components = parse(read(".spec/repo.json", revision))["components"]
    entries = {}
    for path in paths:
        rule = Path(path).stem
        statement = rules[rule]
        case = parse(read(path, revision))
        bounds = case.get("max_cost", {})
        if (path != f"{CASES}/{rule}.json" or case.keys() - {"max_cost"} != FIELDS
                or not isinstance(bounds, dict)
                or not all(key and type(n) is int and n >= 0 for key, n in bounds.items())
                or "cost" in case["expect"]
                or type(case["version"]) is not int or case["version"] != statement["version"]
                or case["component"] not in components or case["component"] not in statement["applies"]
                or statement["status"] not in ("accepted", "proposed")
                or "test" not in statement["evidence"] or case["job"] not in JOBS
                or not all(isinstance(case[k], str) and case[k].strip() for k in ("scope", "limits"))
                or not isinstance(case["sources"], list) or not case["sources"]
                or not isinstance(case["expect"], dict) or not case["expect"]
                or not all(name and isinstance(row, dict) and row for name, row in case["expect"].items())):
            raise ValueError(f"{path} must name applicable observations for {rule} v{statement['version']}")
        if case["job"] == "formal-tla":
            if case["test"] != "rotation-replay" or "model" not in statement["evidence"]:
                raise ValueError(f"{path} must name the rotation replay and a model")
        elif not re.fullmatch(r"\w+(::\w+)+", case["test"], re.ASCII):
            raise ValueError(f"{path} must name a Rust test")
        # Review the judge separately when the test, an oracle or a model changes.
        sources = {}
        for name in [*observers, *case["sources"]]:
            if (not re.fullmatch(r"(crates|specs)/[\w./-]+", name)
                    or ".." in Path(name).parts or name in sources):
                raise ValueError(f"invalid observer path in {path}")
            sources[name] = hashlib.sha256(read(name, revision)).hexdigest()
        meaning = {k: statement[k] for k in ("text", "hash", "critical", "status", "applies", "evidence")}
        entries[rule] = {**case, "sources": sources, "meaning": meaning}
    return lock["commit"], entries


def difference(old, new, at=""):
    """Show the field separating two answers, including deletions."""
    if isinstance(old, dict) and isinstance(new, dict):
        for key in sorted(old.keys() | new.keys()):
            path = f"{at}.{key}" if at else key
            if key not in new:
                yield f"{path} removed"
            elif key not in old:
                yield f"{path} added"
            else:
                yield from difference(old[key], new[key], path)
    elif encode(old) != encode(new):
        yield f"{at} {encode(old)} -> {encode(new)}"


def selected(entries, args):
    if args.job and args.rules:
        raise ValueError("choose a job or a list of rules")
    if args.rules and (missing := set(args.rules) - entries.keys()):
        raise ValueError(f"no observations for {', '.join(sorted(missing))}")
    subset = {k: v for k, v in entries.items()
              if (not args.job or args.job == v["job"]) and (not args.rules or k in args.rules)}
    if not subset:
        raise ValueError("empty observation set")
    return subset


def require_progress(previous, entries):
    """Preserve tested answers for one statement version and never relax a cost limit."""
    for rule, old in previous.items():
        if rule not in entries:
            raise ValueError(f"{rule}: restore the missing observations")
        new = entries[rule]
        if new["version"] < old["version"] or new["job"] != old["job"]:
            raise ValueError(f"{rule}: version moved backwards or replay changed jobs")
        for metric, maximum in old.get("max_cost", {}).items():
            current = new.get("max_cost", {}).get(metric)
            if current is None or current > maximum:
                raise ValueError(f"{rule}: keep {metric} at or below {maximum}")
        if new["version"] == old["version"]:
            for name, expected in old["expect"].items():
                actual = new["expect"].get(name)
                if actual is None:
                    raise ValueError(f"{rule}: restore {name}")
                # A new field is additional evidence. Every older value must match,
                # including array order and the distinction between true and 1.
                kept = {key: actual[key] for key in expected if key in actual}
                first = next(difference(expected, kept, name), None)
                if first:
                    raise ValueError(f"{rule} v{old['version']}: {first}")


def plan(entries, args):
    previous = entries
    if args.base:
        revision = git("rev-parse", "--verify", "--end-of-options", args.base + "^{commit}").decode().strip()
        _, previous = catalog(revision)
        if getattr(args, "preserve", False):
            require_progress(previous, entries)
        if args.job:
            previous = {k: v for k, v in previous.items() if v["job"] == args.job}
            entries = {k: v for k, v in entries.items() if v["job"] == args.job}
    rows = {}
    for rule in sorted(selected({**previous, **entries}, args)):
        old, new = previous.get(rule), entries.get(rule)
        delta = ["added"] if not old else ["removed"] if not new else list(difference(old, new))
        rows[rule] = {**(new or old), "changes": delta}
    return rows


def identity(pin, revision="HEAD"):
    commit, tree = git("show", "-s", "--format=%H %T", revision).decode().split()
    dirty = revision == "HEAD" and bool(git("status", "--porcelain=v1", "-z", "--untracked-files=normal"))
    return {"commit": commit, "tree": tree, "dirty": dirty, "spec": pin}


def collect(command):
    result = subprocess.run(command, cwd=ROOT, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                            text=True, timeout=900)
    if result.returncode:
        print(result.stdout[-4000:], file=sys.stderr)
        raise ValueError(f"{command[0]} exited {result.returncode}")
    return result.stdout.splitlines()


def observations(lines, tests):
    """Tie each answer to the libtest stdout block that produced it."""
    if len(set(tests)) != len(tests):
        raise ValueError("each observation needs a distinct test")
    for test in tests:
        if test != "rotation-replay" and lines.count(f"test {test} ... ok") != 1:
            raise ValueError(f"expected one successful execution of {test}")
    owner = "rotation-replay" if tests == ["rotation-replay"] else None
    answers = {}
    for line in lines:
        if match := re.fullmatch("---- (.+) stdout ----", line):
            owner = match[1]
        elif line.startswith("observation "):
            if owner not in tests or owner in answers:
                raise ValueError(f"unexpected observation from {owner}")
            answers[owner] = parse(line.removeprefix("observation "))
    if missing := set(tests) - answers.keys():
        raise ValueError(f"missing observation from {sorted(missing)}")
    return answers


def run(entries, source):
    version = subprocess.check_output(["rustc", "-vV"], text=True)
    host = re.search(r"^host: (\S+)$", version, re.M)[1]
    report = {"format": 1, "source": source, "host": host, "rustc": version.splitlines()[0], "rules": {}}
    for job in JOBS:
        group = {k: v for k, v in entries.items() if v["job"] == job}
        if not group:
            continue
        tests = [case["test"] for case in group.values()]
        if job == "formal-tla":
            lines = collect([sys.executable, "-B", "specs/rotation-replay.py"])
            for line in lines:
                if not line.startswith("observation "):
                    print(line, file=sys.stderr)
        else:
            # Reuse the job's Cargo features and start each test binary once.
            # Extended scenarios stay outside the timed suite. Run only the exact
            # names in this nonempty group, including its ignored tests.
            lines = collect(["cargo", "test", "--locked", *LIBS[job], "--lib", "--",
                             "--exact", "--include-ignored", "--show-output", "--color", "never", *tests])
        answers = observations(lines, tests)
        for rule, case in group.items():
            report["rules"][rule] = {**case, "observed": answers[case["test"]]}
    return report


def preserved(entries, args):
    """From a trusted checkout, read candidate blobs as data. Never start the candidate here."""
    if not re.fullmatch("[0-9a-f]{40}", args.commit):
        raise ValueError("--commit needs the full integration commit ID")
    pin, candidate = catalog(args.commit)
    before, after = selected(entries, args), selected(candidate, args)
    changes = list(difference(before, after))
    if changes:
        raise ValueError("review the changed expectations or observer\n" + "\n".join(changes[:12]))
    return identity(pin, args.commit)


def check(report, entries, source, *, saved, host=None):
    if saved and source["dirty"]:
        raise ValueError("saved results require a clean checkout")
    if (report.keys() != {"format", "source", "host", "rustc", "rules"}
            or type(report["format"]) is not int or report["format"] != 1
            or not re.fullmatch(r"[\w.-]+", report["host"], re.ASCII)
            or not report["rustc"].startswith("rustc ")):
        raise ValueError("invalid observation report")
    if host and report["host"] != host:
        raise ValueError(f"expected results from {host}")
    if encode(report["source"]) != encode(source):
        raise ValueError("source changed, run the observations again")
    expected = {key: {**case, "observed": case["expect"]} for key, case in entries.items()}
    # Evaluate costs only for complete, correct output. Never let zero work
    # compensate for missing icons or a lost prompt.
    comparable, costs = {}, {}
    for name, row in report["rules"].items():
        facts = row["observed"].copy()
        if entries.get(name, {}).get("max_cost"):
            costs[name] = facts.pop("cost", None)
        comparable[name] = {**row, "observed": facts}
    changes = list(difference(expected, comparable))
    if changes:
        raise ValueError("unexpected observations\n" + "\n".join(changes[:12]))
    for name, actual in costs.items():
        bounds = entries[name]["max_cost"]
        if not isinstance(actual, dict) or actual.keys() != bounds.keys():
            raise ValueError(f"{name} expected costs for {sorted(bounds)}")
        for key, limit in bounds.items():
            if type(actual[key]) is not int or not 0 <= actual[key] <= limit:
                raise ValueError(f"{name} {key} expected 0..{limit}, got {actual[key]}")
            if actual[key] < limit:
                raise ValueError(f"{name}: record the lower limit for {key} in "
                                 f"{CASES}/{name}.json ({limit} -> {actual[key]})")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("plan", "run", "check"))
    parser.add_argument("rules", nargs="*", help="pinned statement IDs, default all")
    parser.add_argument("--job", choices=JOBS)
    parser.add_argument("--base", help="show changes to cases and observers since this commit (plan)")
    parser.add_argument("--preserve", action="store_true",
                        help="require earlier answers and cost limits across all jobs (plan --base)")
    parser.add_argument("--commit", help="check a candidate against this trusted checkout (check)")
    parser.add_argument("--host", help="require a particular rustc host triple (check)")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_intermixed_args()
    if args.action != "check" and (args.commit or args.host):
        parser.error("--commit and --host require check")
    if args.preserve and (args.action != "plan" or not args.base):
        parser.error("--preserve requires plan --base")
    pin, catalog_entries = catalog()
    if args.action == "plan":
        rows = plan(catalog_entries, args)
        result = {"spec": pin, "rules": rows}
    else:
        if args.base:
            parser.error("--base requires plan")
        entries = selected(catalog_entries, args)
        source = identity(pin)
        saved = args.action == "check"
        result = parse(sys.stdin.buffer.read()) if saved else run(entries, source)
        if args.commit and source["dirty"]:
            raise ValueError("use a clean trusted checkout")
        expected = preserved(catalog_entries, args) if args.commit else identity(pin)
        check(result, entries, expected, saved=saved, host=args.host)
        if expected["dirty"] and not args.json:
            print("Local run with uncommitted changes. Saved results require a clean checkout.")
        rows = result["rules"]
    if args.json:
        print(encode(result))
        return
    for rule, row in rows.items():
        print(f"{rule} v{row['version']} ({row['meaning']['status']}, {row['component']}, {row['job']})")
        print("  " + row["meaning"]["text"])
        print("  " + row["scope"])
        for name, value in row.get("observed", {}).items():
            print(f"  {name} {encode(value)}")
        if row.get("max_cost"):
            print("  cost limits " + encode(row["max_cost"]))
        for change in row.get("changes", []):
            print(f"  review {change}")
        print("  " + row["limits"])


if __name__ == "__main__":
    try:
        main()
    except (AttributeError, KeyError, OSError, TypeError, ValueError, subprocess.SubprocessError) as error:
        sys.exit(f"observe: {error}")
