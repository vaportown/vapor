#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Fail when Rust code writes a file and makes it executable itself.

A test that writes a script and runs it can fail with "Text file busy" (ETXTBSY on
Linux): another test thread that forks while the file is open for writing carries the
writer into its child until that child execs. Tests write scripts with
`vapor_test_support::write_executable`, whose writer process holds the file instead.

A heuristic over the text. It fails:
- a line that writes a file (`fs::write`, `File::create`, or `OpenOptions`), followed
  within 40 lines by a mode with an execute bit: `set_mode`, `from_mode`, or `.mode` with
  an octal literal of any width, a constant this file defines, or any other name or
  expression (a nested call included), which is assumed executable; or `set_permissions`
  with permissions taken from another file's metadata;
- in test code only, `fs::copy`, which writes the destination in the test process and
  keeps the source's mode (tests use `vapor_test_support::copy_executable`), and `chmod`
  run as a command. Test code is a file under a `tests/` or `benches/` folder (a test
  module's own folder included), a file named `tests.rs`, the test support crate, and
  the lines of any other file from the first `#[cfg(test)]` or `#[cfg(all(test` that
  opens a module (`mod name {`), where Rust code keeps its test module. A `#[cfg(test)]`
  on anything else, such as a test-only function or field, does not start test code.
Read-only opens and lines that make folders are skipped, and so is `plugin_scaffold.rs`, which writes a
plugin's files for a person and runs none.

Known limits of a text heuristic, none of which the tree holds: a mode set more than 40
lines after the write, or inside a helper function the write calls, and a write through a
helper that hides `fs::write` behind another name.
Usage: check-test-scripts.py ROOT [FILE ...]
"""
import re
import sys

ALLOWED = {"crates/vapor/src/plugin_scaffold.rs"}
WRITES = re.compile(r"\bfs::write\(|\bFile::create\(|\bOpenOptions\b")
# Only remove a constructor when its whole builder chain proves it opens read-only.
# Keep all newlines and every other write site for the diagnostic below.
READ_ONLY_OPEN = re.compile(
    r"\bOpenOptions(?=::new\(\)\s*\.read\(true\)\s*"
    r"(?:\.custom_flags\(libc::O_DIRECTORY\s*\|\s*libc::O_NOFOLLOW\)\s*)?\.open\()"
)
MODE_CALL = re.compile(r"(?:\bset_mode|\bfrom_mode|\.mode)\(\s*(?:&mut\s+\w+\s*,\s*)?([^()]*?(?:\(.*\))?[^()]*?)\s*\)")
PERMISSIONS_OF = re.compile(r"\bset_permissions\(.*\bmetadata\(")
COPY = re.compile(r"\bfs::copy\(")
CHMOD = re.compile(r'"chmod"')
WINDOW = 40
CONSTANT = re.compile(r"\bconst\s+(\w+)\s*:\s*\w+\s*=\s*((?:0o|0x|0b)?[0-9a-fA-F_]+)\s*;")
FOLDER = re.compile(r"\bDirBuilder\b|\bcreate_dir")
TEST_FILE = re.compile(r"(^|/)(tests|benches)/|(^|/)tests\.rs$|^crates/vapor-test-support/")
TEST_START = re.compile(r"^\s*#\[cfg\((test|all\(test)\b")
ATTRIBUTE_OR_COMMENT = re.compile(r"^\s*(#\[|//|$)")
OPENS_MODULE = re.compile(r"^\s*(pub(\([^)]*\))?\s+)?mod\s+\w+\s*\{")


def test_code_from(path, lines):
    """The index of the first line of test code in a file, or its length when it has none."""
    if TEST_FILE.search(path):
        return 0
    for i, line in enumerate(lines):
        if not TEST_START.search(line):
            continue
        item = next((l for l in lines[i + 1:] if not ATTRIBUTE_OR_COMMENT.match(l)), "")
        if OPENS_MODULE.match(item):
            return i
    return len(lines)


def executable(arg, constants):
    arg = constants.get(arg.strip(), arg.strip())
    if not arg:
        return False  # a getter such as `metadata.mode()`
    for prefix, base in (("0o", 8), ("0x", 16), ("0b", 2)):
        if arg.startswith(prefix) and re.fullmatch(r"[0-9a-fA-F_]+", arg[2:]):
            return int(arg[2:].replace("_", ""), base) & 0o111 != 0
    if re.fullmatch(r"[0-9_]+", arg):
        return int(arg.replace("_", "")) & 0o111 != 0
    return True


def problems(root, files):
    for path in files:
        if path in ALLOWED:
            continue
        text = open(f"{root}/{path}", encoding="utf-8").read()
        constants = dict(CONSTANT.findall(text))
        lines = READ_ONLY_OPEN.sub("ReadOnlyOpen", text).split("\n")
        tests_from = test_code_from(path, lines)
        for i, line in enumerate(lines):
            if WRITES.search(line) and any(
                    not FOLDER.search(l) and (PERMISSIONS_OF.search(l)
                                              or any(executable(a, constants) for a in MODE_CALL.findall(l)))
                    for l in lines[i:i + WINDOW]):
                yield (f"{path}:{i + 1}: writes a file and makes it executable; "
                       "tests use vapor_test_support::write_executable")
            if i < tests_from:
                continue
            if COPY.search(line):
                yield (f"{path}:{i + 1}: copies a file, keeping its mode; "
                       "tests use vapor_test_support::copy_executable")
            if CHMOD.search(line):
                yield (f"{path}:{i + 1}: runs chmod; "
                       "tests use vapor_test_support::write_executable")


def main():
    errors = list(problems(sys.argv[1], sys.argv[2:]))
    for error in errors:
        print("FAIL:", error, file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
