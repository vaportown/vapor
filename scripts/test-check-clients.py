#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Run check-clients.py over made-up clients: what it must find, and what it must keep to itself."""
import contextlib, dataclasses, importlib.util, io, json, os, pathlib, re, signal, socket, subprocess, sys, tempfile, time

spec = importlib.util.spec_from_file_location("check", pathlib.Path(__file__).resolve().with_name("check-clients.py"))
check = sys.modules["check"] = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)

# A missed dialog should tell us which step failed without quoting a
# client, even when the reader saw part of the question.
shown = "PRIVATE\n• Queued follow-up inputs\n  ? 1 question\n    ⇧← to answer"
assert check.codex_progress(shown.replace("\n", "\r\n").encode(), ["preview PRIVATE"]) == (
    "Screen had queue, count, shortcut. Reader found preview.")
assert check.codex_progress(b"PRIVATE", ["PRIVATE"]) == "Screen had no known markers. Reader found no form."

# Codex can ask for a session title before its first turn. Even a title
# request that repeats the prompt must leave the dialog for that turn.
for dialog in check.CLIENTS["codex"].dialogs.values():
    pending = {dialog.typed: dialog.use}
    user = dict(role="user", content=[dict(type="input_text", text=dialog.typed)])
    turn = dict(input=[user, dict(role="developer", content=[])])
    title = dict(turn, text={"format": {"type": "json_schema"}})
    assert check.codex_dialog(pending, title) is None
    other = dict(role="user", content=[dict(type="input_text", text="Title for " + dialog.typed)])
    assert check.codex_dialog(pending, dict(input=[user, other])) is None
    assert check.codex_dialog(pending, turn) == dialog.use
    assert check.codex_dialog(pending, turn) is None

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
for client in check.CLIENTS.values():
    for dialog in client.dialogs.values():
        assert (check.CRATES / dialog.reader).exists(), f"{dialog.reader} is gone. Name the reader that took its place in check-clients.py."
sources = list(check.sources())
for key, client in check.CLIENTS.items():
    passed = {text for _, found, about in sources if key in about for _, text in found}
    unknown = {*" ".join(client.commands).split(), *(word for word in client.start if word.startswith("--"))} - passed
    assert not unknown, f"Vapor doesn't pass {unknown} to {client.name}"

# The workflow passes on the files of two systems, and that of one, which GitHub puts a level higher.
root = pathlib.Path(__file__).resolve().parents[1]
files = re.search(r"check-clients\.py tell (.+)", (root / ".github/workflows/clients.yml").read_text())[1]
for places in ("clients-a", "clients-b"), (".",):
    with tempfile.TemporaryDirectory() as temp:
        made = {pathlib.Path(temp, "clients", place, "findings.json") for place in places}
        for file in made:
            file.parent.mkdir(parents=True)
            file.touch()
        ran = subprocess.run(["bash", "-c", f"printf '%s\\n' {files}"], env=os.environ | {"RUNNER_TEMP": temp}, stdout=subprocess.PIPE, text=True)
        assert {*map(pathlib.Path, ran.stdout.split())} == made, (places, ran)
ran = subprocess.run([sys.executable, "-IB", root / "scripts/check-clients.py", "tell"], stderr=subprocess.PIPE, text=True)
assert ran.returncode == 1 and "Usage:" in ran.stderr, "without a file, nothing was looked at"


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


# In a session it writes what our reader would find. For three of the dialogs it needs an answer of the service.
# It draws nothing without what keeps the real one on this machine, or in its home, where the real one asks something else.
# Like the real one it loses what is typed too early, and what is typed into the question about a folder.
# The first session of all ends at once, so its dialog needs the second attempt.
SESSION = """#!/bin/bash
[ -e "$0.began" ] || { touch "$0.began"; exit; }
[ "$ANTHROPIC_AUTH_TOKEN$CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC$CLAUDE_CODE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL" = sample11 ] || exit
grep -q '"disableDeepLinkRegistration": "disable"' "$CLAUDE_CONFIG_DIR/settings.json" && [ "$HOME" != "$PWD" ] || exit
grep -q '"hasCompletedOnboarding": true' "$CLAUDE_CONFIG_DIR/.claude.json" && [ "$*" = "--permission-mode default" ] || exit
grep -q 'Accepted": false' "$CLAUDE_CONFIG_DIR/.claude.json" && echo "folder $PWD" && read -r typed && exit
[ -e "$0.moves" ] && while sleep 0.02; do echo -n .; done &
stty -icanon min 0 time 3
[ "$(head -c 1)" ] && exit
stty icanon
echo ❯
read -r typed
answer=$(curl -s -d '{}' "$ANTHROPIC_BASE_URL/v1/messages?beta=true")
case $typed in
  "Ask me") [[ $answer = *AskUserQuestion*"Which parser should stay"* ]] && echo "question Which parser should stay? | Old | New" ;;
  "Ask with boxes") [[ $answer = *AskUserQuestion*multiSelect*true* ]] && echo "preview Which parser should stay?" ;;
  "Ask twice") [[ $answer = *AskUserQuestion*"Which lexer should stay"* ]] && echo "preview Ask" && exit ;;
  Write) [[ $answer = *Write*"$PWD/notes"* ]] && echo "request Edit Create file: notes" ;;
  /config)
    curl -s "${ANTHROPIC_BASE_URL%/*}/PRIVATE"
    curl -s -d '{}' "${ANTHROPIC_BASE_URL%/*}/PRIVATE/v1/messages"
    [[ $answer = *Done.* ]] && echo "panel Settings too" && sleep 0.5 && exit ;;
  /help) printf '\\npanel Help\\n' ;;
esac
read -r typed
"""

with tempfile.TemporaryDirectory(prefix="vapor-clients-") as folder:
    folder = pathlib.Path(folder).resolve()
    check.CRATES, dialogs = folder / "crates", check.CLIENTS["claude"].dialogs
    reader = check.CRATES / "vapor-vt/src/claude.rs"
    reader.parent.mkdir(parents=True)
    reader.write_text('const A: &[&str] = &["press enter to continue, or say", "Say what to do", "never seen in it", "ultracode",\n    "--model", "--effort", "--quiet", "--other"];\n')
    check.READERS = ["vapor-vt/src"]
    check.LAST = folder / "clients.json"
    check.LAST.write_text(json.dumps({key: {"version": "1.0.0"} for key in check.CLIENTS}))
    check.CLIENTS["claude"] = dataclasses.replace(
        check.CLIENTS["claude"], newest=f"mkdir -p ~/.local/bin && cp {folder}/new ~/.local/bin/claude",
        given=f"mkdir -p ~/.local/bin && cp {folder}/old ~/.local/bin/claude # {{version}}", start=["--model", "opus"], dialogs={})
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

    # A session of the newest one, with a reader that repeats what it gets.
    home = folder / "home"
    (home / ".local/bin").mkdir(parents=True)
    (home / ".local/bin/claude").write_text(SESSION)
    (home / ".local/bin/claude").chmod(0o755)
    check.PAUSE, check.QUIET, check.READ = 0.1, 0.1, ["sh", "-c", "cat; echo PRIVATE >&2"]
    drawn = ("the question about a folder", "a question of its own", "a question with checkboxes",
             "a page of questions", "a request to write a file", "a panel")
    check.CLIENTS["claude"].dialogs.update({name: dialogs[name] for name in drawn})
    check.opens.__defaults__ = (10,)
    # The first arrow can belong to a folder question. Even the test client
    # must never get a prompt or an Enter meant for the message editor.
    real_terminal, pressed = check.terminal, []
    @contextlib.contextmanager
    def trust(work, *args, **kwargs):
        assert not work.is_relative_to(home)
        output = iter(["folder /work\n❯ Yes, I trust this folder\n".encode(), b""])
        def read_next():
            value = next(output, None)
            if value is None:
                raise OSError("ended")
            return value
        with contextlib.suppress(OSError):
            yield read_next, pressed.append
    check.terminal = trust
    assert not check.found_dialog(home, "claude", "a question of its own")
    assert not pressed, "the folder question took the message"
    check.terminal = real_terminal

    # Starting a version comparison inside a checkout must leave it alone.
    kept_file = home / "session" / "keep"
    kept_file.parent.mkdir(exist_ok=True)
    kept_file.touch()
    # The service runs in a process of its own, so its log is only seen in the file.
    with open(folder / "log", "w+") as log, contextlib.redirect_stdout(said):
        kept = os.dup(2)
        os.dup2(log.fileno(), 2)
        try:
            assert check.unread(home) == [("dialog", "a page of questions"), ("dialog", "a panel")], "a heading alone loses the prompt"
        finally:
            os.dup2(kept, 2)
            os.close(kept)
        log.seek(0)
        assert log.read().count("PRIVATE") == 1, "only what the reader says while it is built"
    assert "find 4 of 6 dialogs" in said.getvalue(), said.getvalue()
    assert kept_file.is_file(), "checking a dialog replaced an existing session folder"
    check.READ = ["sh", "-c", "cat"]
    # A count instead of a prompt or an unchanged first page must be a failure,
    # even if the other page is correct.
    terminal, quiet = check.terminal, check.QUIET
    check.QUIET = 0
    for key, setup in (("codex", []), ("agy", ["[Next]", "[ ] [Done]", "buttons", ">  Done ", "Yes, I trust this folder"])):
        for dialog in check.CLIENTS[key].dialogs.values():
            move, second = dialog.after
            for first, last, ok in ((dialog.found, second, True), ("queued 1 question", second, False),
                                    (dialog.found, dialog.found, False)):
                @contextlib.contextmanager
                def page(*args, **kwargs):
                    drawn = list(setup) + [first, last]
                    pressed = []
                    def read():
                        if not drawn:
                            raise OSError("ended")
                        return (drawn.pop(0) + "\n").encode()
                    with contextlib.suppress(OSError):
                        yield read, pressed.append
                    assert pressed[len(setup):] == ([move] if first == dialog.found else []), (key, first, last, pressed)
                check.terminal = page
                with tempfile.TemporaryDirectory() as session:
                    assert check.pages(home, key, dialog, 1, pathlib.Path(session)) == ok
    check.terminal, check.QUIET = terminal, quiet
    check.CLIENTS["claude"].dialogs.clear()
    check.CLIENTS["claude"].dialogs["a panel"] = dataclasses.replace(dialogs["a panel"], typed="/help", found="panel Help")
    (home / ".local/bin/claude.moves").touch()
    check.opens.__defaults__, check.QUIET = (3,), 2  # A busy machine can stop what moves for a moment.
    with contextlib.redirect_stdout(said):
        assert check.unread(home) == [], "it is there while something moves"
    check.QUIET = 0.1
    told, tells = os.pipe()
    if not (stopped := os.fork()):
        check.opens = lambda home, name, port, session: os.write(tells, b"%d" % port) and signal.pause()
        os._exit(bool(check.unread(home)))
    os.close(tells)
    port, until = int(os.read(told, 9)), time.monotonic() + 20
    os.kill(stopped, signal.SIGTERM)
    while socket.socket().connect_ex(("127.0.0.1", port)) == 0:
        assert time.monotonic() < until, "its service stays when somebody stops the check"
        time.sleep(0.1)
    os.waitpid(stopped, 0)
    check.opens.__defaults__ = (0,)
    for read, what in {"false": "our readers", "/no/such/cargo": "our readers", "true": "the dialogs"}.items():
        check.READ = [read]
        with contextlib.redirect_stderr(io.StringIO()):
            found = lacks()
        assert found["version"] == "1.0.1" and found["gone"] == [("check", what)], (read, found)
        assert check.missing({"Linux": {key: found if key == "claude" else {"gone": []} for key in check.CLIENTS}})["claude"], "it's told"
    lost = {"version": "1.0.1", "words": [], "gone": [["dialog", "a panel"], ["dialog", "something else"]]}
    gone = check.missing({"Linux": {key: lost if key == "claude" else {"gone": []} for key in check.CLIENTS}})
    assert gone["claude"] == {("dialog", "a panel"): ["Linux"]}, gone
    assert '- `` "a panel" `` at `crates/vapor-vt/src/panel.rs`' in check.report({"Linux": {"claude": lost}}, gone)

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
    (folder / "nor here").write_text(json.dumps({"system": "Darwin", **nothing}))
    (folder / "bin").mkdir()
    (folder / "bin/gh").write_text(f"""#!/bin/bash
# GitHub finds no issue of this app by "--app github-actions".
[ "$2" = list ] && exec cat $([[ "$*" = *"--author github-actions[bot]"* ]] && echo {folder}/issues || echo {folder}/none)
(echo "$@"; cat) >>{folder}/calls
""")
    (folder / "none").write_text("[]")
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
    assert tells("nothing", "nor here", fails=0) == ("Nothing is missing.\n", ""), "there is nothing to tell or close"
    _, calls = tells("Linux", "Darwin")
    head, _, body = calls.partition("\n")
    assert head == f"issue create --title {check.TITLE} --body-file -" and body.startswith(summary), calls
    issue = {"number": 7, "title": check.TITLE, "body": body, "comments": []}
    assert not tells("Linux", "Darwin", issues=[issue])[1], "it's told once"
    by = {name: issue | {"body": "", "comments": [{"author": {"login": name}, "body": body}]} for name in ("github-actions", "somebody")}
    assert not tells("Linux", "Darwin", issues=[by["github-actions"]])[1], "a comment has told it"
    assert tells("Linux", "Darwin", issues=[by["somebody"]])[1].startswith("issue comment 7 --body-file -\n"), "somebody else's comment doesn't count"
    assert tells("Linux", issues=[issue])[1].startswith("issue comment 7"), "something else is told again"
    since = issue | {"comments": [{"author": {"login": "github-actions"}, "body": "Something else is missing."}]}
    assert tells("Linux", "Darwin", issues=[since])[1].startswith("issue comment 7"), "what was found in between is told again"
    another = issue | {"number": 8, "title": "Something else"}
    assert tells("nothing", "nor here", issues=[another, issue], fails=0)[1].startswith("issue close 7"), "so the same can be told again"
    assert not tells("nothing", issues=[issue], fails=0)[1], "the other system may lack it"
    lie = tells("a lie")[1]
    assert "--other" in lie and not any(text in lie for text in ("@somebody", "Something else", "made up", "`rm`")), lie
    assert "PRIVATE" not in said.getvalue() + json.dumps(results) + body, "what a client writes stays here"
