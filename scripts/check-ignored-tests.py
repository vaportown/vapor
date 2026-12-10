# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Every ignored test is run by CI or is run by hand for a stated reason.

An ignored test that no CI step runs is a deleted test. So every `#[ignore` under
`crates/` must sit in a binary whose long-run guard checks that CI runs its ignored tests
(GUARDED), or be named in BY_HAND with the reason it is run by hand. A BY_HAND entry that
names no ignored test fails too. Run by scripts/verify-repo.sh with the repository root;
it then checks itself on a planted unguarded test and fails if that is not caught.

To move a test out of the timed run, ignore it in a guarded binary and list it in that
binary's guard (see scripts/long-tests.sh). To ignore a test in any other binary, either
give that binary a guard and a step in scripts/long-tests.sh and add it here, or add the
test to BY_HAND with its reason.
"""

import os
import re
import sys

# Path prefixes of the files of each guarded binary, and the guard that covers it.
GUARDED = {
    "crates/vapord/src/": "crates/vapord/src/long_run.rs",
    "crates/vapord/tests/daemon_api.rs": "crates/vapord/tests/long_run/mod.rs",
    "crates/vapor-program/tests/engine/": "crates/vapor-program/tests/engine/long_run.rs",
    # The engine's unit tests that need its test probe; the same guard lists them.
    "crates/vapor-program/src/engine_probe/": "crates/vapor-program/tests/engine/long_run.rs",
}
# Files under a guarded prefix that belong to another binary.
NOT_GUARDED = ("crates/vapord/src/bin/", "crates/vapord/src/main.rs")

# (file, test function): why it is run by hand and never by CI.
BY_HAND = {
    ("crates/vapor-device/src/tests/fixture.rs", "write_group_fixture"):
        "writes the tracked fixture file; run after changing the cases",
    ("crates/vapor-device/src/tests/props.rs", "every_printable_byte_at_every_position_of_every_valid_record"):
        "exhaustive; run when the record format changes",
    ("crates/vapor-kernel/src/tests/mod.rs", "print_mutation_table"):
        "prints the mutation table for a person to read; it asserts nothing new",
    ("crates/vapor-sim/tests/kernel_sim/mod.rs", "print_seed_search"):
        "prints the lowest qualifying crash and liar seeds for a person to pin; it asserts nothing",
    ("crates/vapor/src/client.rs", "installed_tls_transport_reaches_public_health_from_async_and_blocking_clients"):
        "needs the installed TLS helper and the public health endpoint",
    ("crates/vapord/src/rex_client.rs", "focus_script_on_a_rex_server"):
        "needs a real Rex install (VAPOR_TEST_REX); its guard lists it as by hand too",
}

IGNORE = "#[" + "ignore"


def daemon_api_modules(files):
    """The module folders of daemon_api, from its `mod name;` lines."""
    text = files.get("crates/vapord/tests/daemon_api.rs", "")
    return [f"crates/vapord/tests/{m}/" for m in re.findall(r"^mod (\w+);", text, re.M)]


def guard_of(path, files):
    if path.startswith(NOT_GUARDED):
        return None
    prefixes = dict(GUARDED)
    for folder in daemon_api_modules(files):
        prefixes[folder] = GUARDED["crates/vapord/tests/daemon_api.rs"]
    for prefix, guard in prefixes.items():
        if path.startswith(prefix):
            return guard
    return None


def ignored(files):
    """(file, function) for every test marked ignored."""
    found = []
    for path, text in files.items():
        pending = False
        for line in text.splitlines():
            line = line.strip()
            if line.startswith(IGNORE):
                pending = True
            elif pending:
                m = re.search(r"\bfn (\w+)\s*[(<]", line)
                if m:
                    found.append((path, m.group(1)))
                    pending = False
    return found


def problems(files):
    errs = []
    for prefix, guard in GUARDED.items():
        if guard not in files:
            errs.append(f"the guard {guard} for {prefix} is missing")
    seen = set()
    for path, name in ignored(files):
        seen.add((path, name))
        if guard_of(path, files) is None and (path, name) not in BY_HAND:
            errs.append(
                f"{path}: {name} is ignored, and no CI step runs it: move it to a guarded "
                "binary, or name it in BY_HAND in scripts/check-ignored-tests.py with its reason"
            )
    for key in sorted(set(BY_HAND) - seen):
        errs.append(f"BY_HAND names {key[0]}: {key[1]}, which is not an ignored test")
    return errs


def read_tree(root):
    files = {}
    for folder, dirs, names in os.walk(os.path.join(root, "crates")):
        dirs[:] = [d for d in dirs if d != "target"]
        for name in names:
            if name.endswith(".rs"):
                full = os.path.join(folder, name)
                rel = os.path.relpath(full, root).replace(os.sep, "/")
                with open(full, encoding="utf-8", errors="replace") as f:
                    files[rel] = f.read()
    return files


def main():
    files = read_tree(sys.argv[1])
    errs = problems(files)
    for e in errs:
        print("FAIL: ignored test:", e, file=sys.stderr)
    # Self-check: an ignored test planted in an unguarded binary must be caught.
    planted = dict(files)
    planted["crates/vapord/tests/planted_check.rs"] = (
        "#[test]\n" + IGNORE + ' = "planted"]\nfn planted_unguarded_test() {}\n'
    )
    caught = [e for e in problems(planted) if "planted_unguarded_test" in e]
    if not caught:
        print("FAIL: ignored test: the check missed a planted unguarded ignored test", file=sys.stderr)
        errs.append("self-check")
    sys.exit(1 if errs else 0)


if __name__ == "__main__":
    main()
