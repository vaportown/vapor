#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Run check-clients.py over made-up clients: what it must find, and what it must keep to itself."""
import contextlib, dataclasses, importlib.util, io, json, os, pathlib, sys, tempfile

spec = importlib.util.spec_from_file_location("check", pathlib.Path(__file__).resolve().with_name("check-clients.py"))
check = sys.modules["check"] = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)

# The words of our source.
source = r"""
// "a comment" /* "another" */
const A: &[&str] = &["one \"two\" \u{2026}\n", r#"raw "words""#, b"bytes", "a long \
    line"]; let quote = '"'; fn f<'a>(x: &'a str) { x.find('\'') }
#[cfg(test)]
mod tests { fn t() { let _ = "in a test {"; } }
const B: &str = "after";
"""
found, code = check.literals(source)
assert found == [(3, 'one "two" …\n'), (3, 'raw "words"'), (3, "bytes"), (3, "a long line"), (7, "after")], found
assert "comment" not in code and "in a test" in code
assert check.parts("Press Enter to continue.") == ["Press Enter to", "Enter to continue"]
assert check.parts("of the") == ["of the"] and check.parts("ok") == check.parts("…") == check.parts("-----") == []

# Every reader is there, and Vapor passes what this check starts a client with.
for reader in check.READERS:
    assert (check.CRATES / reader).exists(), f"{reader} is gone. Name the code that took its place in check-clients.py."
for key, client in check.CLIENTS.items():
    passed = {text for _, found, about in check.sources() if key in about for _, text in found}
    unknown = {*" ".join(client.commands).split(), *(word for word in client.start if word.startswith("--"))} - passed
    assert not unknown, f"Vapor doesn't pass {unknown} to {client.name}"


def client(version, words="Press Enter to continue, or say what to do", helps="--model --effort", takes="--model|--effort|--quiet",
           refusal="error: unknown option", second="Select login method:"):
    return f"""#!/bin/bash
# {words}
[ "$*" = --version ] && echo "{version} PRIVATE" && exit
for word in "$@"; do
  case $word in
    --help) echo "PRIVATE {helps}"; exit ;;
    {takes}) ;;
    --*) echo "PRIVATE {refusal} '$word'"; exit 1 ;;
  esac
done
printf 'PRIVATE\\r\\nChoose the text\\r\\nstyle\\r\\n'
read -rn 1
printf '{second}\\r\\n'
read -rn 1 -t 1 # A Mac can lose what a program writes right before it ends.
"""


with tempfile.TemporaryDirectory(prefix="vapor-clients-") as folder:
    folder = pathlib.Path(folder)
    check.CRATES = folder / "crates"
    reader = check.CRATES / "vapor-vt/src/claude.rs"
    reader.parent.mkdir(parents=True)
    reader.write_text('const A: &[&str] = &["press enter to continue, or say", "Say what to do", "never seen in it", "ultracode",\n    "--model", "--effort", "--quiet", "--other"];\n')
    check.READERS = ["vapor-vt/src"]
    check.LAST = folder / "clients.json"
    check.LAST.write_text(json.dumps({key: {"version": "1.0.0"} for key in check.CLIENTS}))
    check.CLIENTS["claude"] = dataclasses.replace(
        check.CLIENTS["claude"], newest=f"mkdir -p ~/.local/bin && cp {folder}/new ~/.local/bin/claude",
        given=f"mkdir -p ~/.local/bin && cp {folder}/old ~/.local/bin/claude # {{version}}", start=["--model", "opus"])
    check.install.__defaults__ = ((0,),)
    said = io.StringIO()

    def lacks(old=client("1.0.0"), **new):
        for name, text in ("old", old), ("new", client("1.0.1", **new) if new.get("version", 1) else "#!/bin/bash\nexit 1\n"):
            (folder / name).write_text(text)
            (folder / name).chmod(0o755)
        with contextlib.redirect_stdout(said):
            return check.compare("claude", folder, {"version": "1.0.0"})

    ours = ["press enter to continue, or say", "Say what to do"]
    assert lacks() == {"version": "1.0.1", "words": ours, "gone": []}, "nothing is missing"
    assert "2 of our words, 9 options" in said.getvalue(), said.getvalue()
    cases = {
        "a word": (dict(words="Press Enter to go on, or say what to do"), [("word", "press enter to continue, or say")]),
        "its capitals": (dict(words="Press Enter to continue, or say What to do"), [("word", "Say what to do")]),
        "an option": (dict(helps="--model", takes="--model|--quiet"), [("option", f"{command}--effort") for command in ("", "auth status ", "auth login ")]),
        "a listed option": (dict(helps="--model"), [("listed", f"{command}--effort") for command in ("", "auth status ", "auth login ")]),
        "a question": (dict(second="Welcome"), [("start", "Select login method")]),
        "a refusal": (dict(refusal="error: what is"), [("refusal", command) for command in ("", "auth status", "auth login")]),
        "an installer": (dict(version=""), [("install", "")]),
    }
    results = {}
    for name, (new, expected) in cases.items():
        results[name] = lacks(**new)
        assert results[name]["gone"] == expected, (name, results[name])
    # When the older one hasn't what this check knows it by, nothing can be compared.
    for what, old in {"the older version": client("1.0.2"), "the words": client("1.0.0", words="Something else"),
                      "the refusal": client("1.0.0", refusal="error: what is"), "the first start": client("1.0.0", second="Welcome")}.items():
        assert ("check", what) in lacks(old)["gone"], what

    # Words count as gone when no system kept them, and a single word only when both had it.
    nothing = {key: {"version": "1.0.0", "words": [], "gone": []} for key in check.CLIENTS}
    for what, linux, mac, expected in (
            ("Say what to do", "gone", "gone", ["Linux", "Darwin"]), ("Say what to do", "gone", "never", ["Linux"]), ("Say what to do", "gone", "kept", None),
            ("ultracode", "gone", "gone", ["Linux", "Darwin"]), ("ultracode", "gone", "never", None), ("ultracode", "gone", "kept", None)):
        states = {system: nothing | {"claude": {"version": "1.0.1", "words": [what] * (state != "never"), "gone": [["word", what]] * (state == "gone")}}
                  for system, state in (("Linux", linux), ("Darwin", mac))}
        lacks_it = check.missing(states)["claude"]
        assert lacks_it == ({("word", what): expected} if expected else {}), (what, linux, mac, lacks_it)

    # Two systems found it, one of them more, and one file says what our source doesn't.
    files = {"Linux": results["a word"], "Darwin": results["a word"] | {"gone": [*results["a word"]["gone"], *results["a question"]["gone"]]},
             "nothing": nothing["claude"],
             "a lie": {"version": "1.0.1 `rm`", "words": ["@somebody"], "gone": [("word", "@somebody"), ("word", "Something else"), ("made up", ""), ("option", "--other")]}}
    for system, found in files.items():
        (folder / system).write_text(json.dumps({"system": system if system in check.SYSTEMS else "Linux", **nothing, "claude": found}))
    (folder / "bin").mkdir()
    (folder / "bin/gh").write_text(f'#!/bin/bash\n[ "$2" = list ] && exec cat {folder}/issues\n(echo "$@"; cat) >>{folder}/calls\n')
    (folder / "bin/gh").chmod(0o755)
    os.environ |= {"PATH": f"{folder}/bin:{os.environ['PATH']}", "GITHUB_STEP_SUMMARY": f"{folder}/summary"}
    os.environ.pop("TELL", None)

    def tells(*systems, issues=(), fails=1):
        (folder / "calls").write_text("")
        (folder / "issues").write_text(json.dumps(issues))
        with contextlib.redirect_stdout(io.StringIO()) as out:
            assert check.tell([folder / system for system in systems]) == fails
        said.write(out.getvalue())
        return (folder / "summary").read_text(), (folder / "calls").read_text()

    summary, calls = tells("Linux", "Darwin")
    assert not calls and "## Claude Code 1.0.1" in summary and '"press enter to continue, or say" `` at `crates/vapor-vt/src/claude.rs:1`' in summary, summary
    assert summary.count("only on macOS") == 1 and '"claude": {"version": "1.0.1"}' in summary and said.getvalue().endswith(summary), summary
    os.environ["TELL"] = "yes"
    assert tells("nothing", fails=0) == ("Nothing is missing.\n", ""), "there is nothing to tell"
    _, calls = tells("Linux", "Darwin")
    head, _, body = calls.partition("\n")
    assert head == f"issue create --title {check.TITLE} --body-file -" and body.startswith(summary), calls
    issue = {"number": 7, "title": check.TITLE, "body": body, "comments": []}
    assert not tells("Linux", "Darwin", issues=[issue])[1], "it's told once"
    by = {name: issue | {"body": "", "comments": [{"author": {"login": name}, "body": body}]} for name in ("github-actions", "somebody")}
    assert not tells("Linux", "Darwin", issues=[by["github-actions"]])[1], "a comment has told it"
    assert tells("Linux", "Darwin", issues=[by["somebody"]])[1].startswith("issue comment 7 --body-file -\n"), "somebody else's comment doesn't count"
    assert tells("Linux", issues=[issue])[1].startswith("issue comment 7"), "something else is told again"
    lie = tells("a lie")[1]
    assert "--other" in lie and not any(text in lie for text in ("@somebody", "Something else", "made up", "`rm`")), lie
    assert "PRIVATE" not in said.getvalue() + json.dumps(results) + body, "what a client writes stays here"
