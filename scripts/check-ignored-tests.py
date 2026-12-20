# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Every ignored test is run by CI or is run by hand for a stated reason.

An ignored test that no CI step runs is a deleted test. So every test marked ignored
under `crates/`, by `#[ignore]` or by `#[cfg_attr(..., ignore)]`, must sit in a binary
whose long-run guard checks that CI runs its ignored tests (GUARDED), or be named in
BY_HAND with the reason it is run by hand. A BY_HAND entry that names no ignored test
fails too. An ignore written inside a `macro_rules!` body cannot be tied to the tests the
macro makes, so it fails unless BY_HAND names the macro, as `macro_rules! name`.
Comments and string literals (plain, raw, byte and C strings) are blanked before the search,
so text in them is not read. A file without the word ignore or cfg_attr is not read at all.
`ignore` handed to a macro as a parameter (a `$a:meta` written as `#[$a]`) is not seen:
only an ignore written in the macro's own body is. A test
framework's own ignore attribute, such as `#[some_framework::test(ignore)]`, is not read:
the workspace uses no such framework today, so add it here before adopting one.

The ignored tests of the guarded binaries run in the required job only while
scripts/check-budgets.sh calls scripts/long-tests.sh and that script's default runs every
step, so both lines are required as written (WIRING).

Run by scripts/verify-repo.sh with the repository root. It then checks itself on planted
cases (an unguarded ignore, a cfg_attr ignore, an ignore in a macro, each wiring line
removed, and ignore text in comments and strings) and fails if any is judged wrongly.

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

# (file, test function or `macro_rules! name`): why it is run by hand and never by CI.
BY_HAND = {
    ("crates/vapor-app-core/src/sealed_files/http/flight.rs", "paired_flight"):
        "needs a matching relay checkout and workerd; run scripts/check-sealed-flight.sh from relay CI or by hand",
    ("crates/vapor-device/src/tests/fixture.rs", "write_group_fixture"):
        "writes the tracked fixture file; run after changing the cases",
    ("crates/vapor-device/src/tests/props.rs", "every_printable_byte_at_every_position_of_every_valid_record"):
        "exhaustive; run when the record format changes",
    ("crates/vapor-kernel/src/tests/mod.rs", "print_mutation_table"):
        "prints the mutation table for a person to read; it asserts nothing new",
    ("crates/vapor-sim/tests/kernel_sim/mod.rs", "print_seed_search"):
        "prints the lowest qualifying crash and liar seeds for a person to pin; it asserts nothing",
    ("crates/vapor/src/command/opencode/broker/tests.rs", "standalone_openrouter"):
        "scripts/opencode-onboarding.py drives the pinned OpenCode binary in an isolated terminal",
    ("crates/vapor/src/command/opencode/broker/tests.rs", "standalone_workspace"):
        "scripts/opencode-onboarding.py drives first run and Pool recovery in an isolated terminal",
    ("crates/vapor/src/client.rs", "installed_tls_transport_reaches_public_health_from_async_and_blocking_clients"):
        "needs the installed TLS helper and the public health endpoint",
    ("crates/vapord/src/rex_client.rs", "focus_script_on_a_rex_server"):
        "needs a real Rex install (VAPOR_TEST_REX); its guard lists it as by hand too",
}

# Lines the required job depends on, each required as a whole trimmed line.
WIRING = {
    "scripts/check-budgets.sh": 'bash "$ROOT_DIR/scripts/long-tests.sh"',
    "scripts/long-tests.sh": 'if [[ "$#" -eq 0 ]]; then set -- pty engine daemon_api vapord_lib; fi',
}


MAY_IGNORE = re.compile(r"\b(?:ignore|cfg_attr)\b")


# Where a comment, a string or a char literal may begin.
TOKEN = re.compile(r"""//|/\*|(?<![\w])(?:br|cr|r)#*"|(?<![\w])[bc]?"|'""")


def blank(text):
    """The text with comments and the contents of string and char literals replaced by
    spaces, keeping every newline, so offsets and line numbers still match."""
    out = list(text)
    n = len(text)

    def wipe(start, end):
        for k in range(start, min(end, n)):
            if out[k] != "\n":
                out[k] = " "

    i = 0
    while True:
        m = TOKEN.search(text, i)
        if not m:
            break
        i, tok = m.start(), m.group()
        if tok == "//":
            end = text.find("\n", i)
            end = n if end < 0 else end
            wipe(i, end)
            i = end
        elif tok == "/*":
            depth, j = 1, i + 2
            while j < n and depth:
                if text.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif text.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            wipe(i, j)
            i = j
        elif tok.endswith('"') and "r" in tok:
            close = '"' + tok[tok.index("r") + 1:-1]
            start = m.end()
            end = text.find(close, start)
            end = n if end < 0 else end
            wipe(start, end)
            i = end + len(close)
        elif tok.endswith('"'):
            j = m.end()
            while j < n and text[j] != '"':
                j += 2 if text[j] == "\\" else 1
            wipe(m.end(), j)
            i = j + 1
        else:
            # A char literal, or a lifetime or label, which is left alone.
            if text.startswith("\\", i + 1):
                end = text.find("'", i + 3)
                end = n if end < 0 else end
                wipe(i + 1, end)
                i = end + 1
            elif i + 2 < n and text[i + 2] == "'":
                wipe(i + 1, i + 2)
                i += 3
            else:
                i += 1
    return "".join(out)


def matching(text, open_at):
    """The offset just past the bracket that closes the one at `open_at`."""
    pairs = {"(": ")", "[": "]", "{": "}"}
    stack = []
    for k in range(open_at, len(text)):
        ch = text[k]
        if ch in pairs:
            stack.append(pairs[ch])
        elif stack and ch == stack[-1]:
            stack.pop()
            if not stack:
                return k + 1
    return len(text)


def ignored(files):
    """(file, function or `macro_rules! name`) for every test marked ignored."""
    found = []
    for path, raw in files.items():
        # Only an attribute naming ignore or cfg_attr can mark a test ignored, and a
        # comment may sit anywhere inside it, so a file without either word is not
        # blanked.
        if not MAY_IGNORE.search(raw):
            continue
        text = blank(raw)
        macros = []
        for m in re.finditer(r"\bmacro_rules!\s*(\w+)\s*([({\[])", text):
            macros.append((m.start(2), matching(text, m.start(2)), m.group(1)))
        for m in re.finditer(r"#\[", text):
            end = matching(text, m.start() + 1)
            body = text[m.start() + 2:end - 1].strip()
            is_ignore = re.match(r"ignore\b", body) or (
                re.match(r"cfg_attr\s*\(", body) and re.search(r"\bignore\b", body)
            )
            if not is_ignore:
                continue
            inside = [name for start, stop, name in macros if start < m.start() < stop]
            if inside:
                found.append((path, f"macro_rules! {inside[0]}"))
                continue
            fn = re.compile(r"\bfn\s+(\w+)").search(text, end)
            found.append((path, fn.group(1) if fn else "?"))
    return found


def guard_of(path, files):
    if path.startswith(NOT_GUARDED):
        return None
    prefixes = dict(GUARDED)
    text = blank(files.get("crates/vapord/tests/daemon_api.rs", ""))
    for module in re.findall(r"^mod (\w+);", text, re.M):
        prefixes[f"crates/vapord/tests/{module}/"] = GUARDED["crates/vapord/tests/daemon_api.rs"]
    for prefix, guard in prefixes.items():
        if path.startswith(prefix):
            return guard
    return None


def problems(files, scripts):
    errs = []
    for prefix, guard in GUARDED.items():
        if guard not in files:
            errs.append(f"the guard {guard} for {prefix} is missing")
    seen = set()
    for path, name in ignored(files):
        seen.add((path, name))
        if name.startswith("macro_rules! "):
            if (path, name) not in BY_HAND:
                errs.append(
                    f"{path}: {name} writes an ignore into the tests it makes, which no check "
                    "can tie to a CI step: write those tests out, or name the macro in BY_HAND "
                    "in scripts/check-ignored-tests.py with its reason"
                )
        elif guard_of(path, files) is None and (path, name) not in BY_HAND:
            errs.append(
                f"{path}: {name} is ignored, and no CI step runs it: move it to a guarded "
                "binary, or name it in BY_HAND in scripts/check-ignored-tests.py with its reason"
            )
    for key in sorted(set(BY_HAND) - seen):
        errs.append(f"BY_HAND names {key[0]}: {key[1]}, which is not an ignored test")
    for path, line in WIRING.items():
        if not any(l.strip() == line for l in scripts.get(path, "").splitlines()):
            errs.append(f"{path} no longer holds the line {line!r}, so the required job "
                        "may skip the ignored tests")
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
    scripts = {}
    for rel in WIRING:
        try:
            with open(os.path.join(root, rel), encoding="utf-8") as f:
                scripts[rel] = f.read()
        except FileNotFoundError:
            scripts[rel] = ""
    return files, scripts


IGNORE = "#[" + "ignore"
PLANT = "crates/vapord/tests/planted_check.rs"


def self_check(files, scripts):
    """Each planted case must be judged as stated; returns what was judged wrongly."""
    wrong = []

    # Judged on the planted file alone (with the real scripts), not the whole tree.
    def caught(extra, needle, new_scripts=None):
        return any(needle in e for e in problems(dict(extra), new_scripts or scripts))

    cases = {
        "a plain ignore": "#[test]\n" + IGNORE + ' = "planted"]\nfn planted_plain() {}\n',
        "a cfg_attr ignore": "#[test]\n#[cfg_attr(unix, " + 'ignore = "planted")]\nfn planted_cfg_attr() {}\n',
        "a multi-line cfg_attr ignore": "#[test]\n#[cfg_attr(\n    target_os = \"linux\",\n    ignore\n)]\nfn planted_split() {}\n",
        "an ignore after C strings": 'const P: &CStr = cr"C:\\";\nconst Q: &CStr = cr#"a"b"#;\n'
        'const R: &CStr = c"x\\"";\n#[test]\n' + IGNORE + ']\nfn planted_after_c() {}\n',
        "an ignore with a block comment in it": "#[test]\n#[/* why */ " + 'ignore]\nfn planted_block() {}\n',
        "an ignore split by a line comment": "#[test]\n#[ // why\n    " + 'ignore]\nfn planted_line() {}\n',
        "a cfg_attr with a comment before it": "#[test]\n#[/*c*/ cfg_attr(unix, " + 'ignore)]\nfn planted_cfg_comment() {}\n',
        "an ignore in a macro": "macro_rules! planted_macro {\n    ($n:ident) => {\n        #[test]\n        "
        + IGNORE + "]\n        fn $n() {}\n    };\n}\nplanted_macro!(made);\n",
    }
    needles = {
        "a plain ignore": "planted_plain",
        "a cfg_attr ignore": "planted_cfg_attr",
        "a multi-line cfg_attr ignore": "planted_split",
        "an ignore after C strings": "planted_after_c",
        "an ignore with a block comment in it": "planted_block",
        "an ignore split by a line comment": "planted_line",
        "a cfg_attr with a comment before it": "planted_cfg_comment",
        "an ignore in a macro": "macro_rules! planted_macro",
    }
    for label, text in cases.items():
        if not caught({PLANT: text}, needles[label]):
            wrong.append(f"missed {label}")
    quiet = (
        "// " + IGNORE + "]\n/* " + IGNORE + "]\n/* nested */ fn in_block() {} */\n"
        'const A: &str = r#"' + IGNORE + ']\nfn in_raw() {}"#;\n'
        'const B: &str = "' + IGNORE + ']\\" fn in_string() {}";\n'
        'const C: &CStr = cr#"' + IGNORE + '] a"b"#;\n'
        'const D: &CStr = c"' + IGNORE + '] fn in_c() {}";\n'
        "#[test]\nfn plain<'a>() { let _c = '#'; }\n"
    )
    noise = [e for e in problems({PLANT: quiet}, scripts) if PLANT in e]
    if noise:
        wrong.append(f"read ignore text in comments or strings: {noise}")
    for path, line in WIRING.items():
        cut = dict(scripts)
        cut[path] = "\n".join(l for l in scripts[path].splitlines() if l.strip() != line)
        if not caught({}, f"{path} no longer holds", cut):
            wrong.append(f"missed {path} without its line {line!r}")
    return wrong


def main():
    files, scripts = read_tree(sys.argv[1])
    errs = problems(files, scripts)
    for e in errs:
        print("FAIL: ignored test:", e, file=sys.stderr)
    for w in self_check(files, scripts):
        print(f"FAIL: ignored test: the check {w}", file=sys.stderr)
        errs.append(w)
    sys.exit(1 if errs else 0)


if __name__ == "__main__":
    main()
