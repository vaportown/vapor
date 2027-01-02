#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Notice when Claude Code, Codex, Antigravity, or Grok Build changes under Vapor. clients.yml runs this every day.

Vapor reads their screens and records, and passes them options. This installs the newest version of each client and the
one in clients.json, which somebody looked at last, both without a sign-in. It reports what the older one has and the
newest one lacks:
- a word that Vapor's readers look for. The words are the string literals of the readers themselves.
- an option or a Codex setting that Vapor passes.
- a question at the first start with Vapor's own options.
A client puts many sentences together from pieces, so its program doesn't hold them. That's why this also opens some
dialogs of each new client, with local services in place of their models. It reports each one that Vapor's readers
don't find, or find only in part, including a menu whose prompt has gone missing.

Look at each. Then write the new version into clients.json, also after teaching a reader the words of a new version.

It can't see what else comes after a sign-in, or a field of a record that our code reads into a struct. Nothing that a
client writes is passed on: the log, the findings, and the issue hold our own words, their places, and version numbers.

Usage: check-clients.py look FOLDER   installs into FOLDER, compares, and writes findings.json there
       check-clients.py tell FILE...  prints what the findings of all systems come to, and exits with 1 if that is anything.
                                      With TELL set it opens an issue, adds to the open one, or closes it when nothing is
                                      missing any more.
"""
import codecs, concurrent.futures, contextlib, fcntl, hashlib, http.server, json, multiprocessing, os, pathlib, platform, pty, re, select
import runpy, shutil, signal, struct, subprocess, sys, tempfile, termios, time, traceback
from dataclasses import dataclass, field

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "trial"))
from terminal import Screen

CRATES = HERE.parent / "crates"
LAST = HERE / "clients.json"
# The code that reads screens and records, and that puts the command lines together.
READERS = ["vapor-vt/src", "vapor-providers/src", "vapor/src/autopilot.rs", "vapor/src/approvals.rs", "vapor/src/swap.rs",
           "vapor/src/swap"]
COLUMNS, ROWS = 120, 40
QUIET = 0.5  # A client that has written nothing for so long waits for somebody.
PAUSE = 1  # Claude Code can take an Enter that comes along with the text for a line break.
# Prints what Vapor's readers find in what the client wrote to its terminal.
READ = ["cargo", "run", "--locked", "-q", "-p", "vapor-vt", "--example", "read_screen", "--", str(COLUMNS), str(ROWS)]
MADE_UP = "vapor-has-no-such-option"
VERSION = r"\d+\.\d+\.\d+"
TITLE = "A client changed under Vapor"
SYSTEMS = {"Linux": "Linux", "Darwin": "macOS"}
# What a finding can be about. The last kind is about this check itself.
KINDS = {
    "install": "The maker's own line doesn't install it.",
    "word": "It lacks words that Vapor looks for, so its screen or record may say something that no reader knows.",
    "option": "It refuses an option that it took before.",
    "listed": "It takes an option that its help stopped listing.",
    "setting": "It refuses a setting that it took before.",
    "start": "Its first start with Vapor's own options doesn't ask this question.",
    "dialog": "Vapor's readers don't find it, or not all of it, so Home can't show or answer it. Or this check couldn't open it.",
    "refusal": "It refuses an option that it doesn't know in other words, or not at all.",
    "check": "Nothing could be compared, so this check needs a repair.",
}


@dataclass
class Client:
    name: str
    called: str     # How our code names it.
    newest: str     # The maker's own way to install it.
    given: str      # The same for the version in clients.json.
    commands: list  # Where it takes options from Vapor.
    refusal: str    # What it says about an option that it doesn't know, as a pattern.
    start: list     # Vapor's own options for a session.
    questions: list  # What it asks without a sign-in, and the key that leads to the next question.
    dialogs: dict = field(default_factory=dict)  # The same in a session: see Dialog.


@dataclass
class Dialog:
    typed: str      # What opens it.
    use: tuple      # The tool that the service asks for then, and what for. FOLDER is where the session works.
    found: str      # What our reader prints about it.
    reader: str     # Where our reader is.
    after: tuple = ()  # A key and what the reader must find on the next screen.


AGY = "https://storage.googleapis.com/antigravity-public/antigravity-cli/{version}-{build}/" + {
    ("Darwin", "arm64"): "darwin-arm/cli_mac_arm64", ("Linux", "aarch64"): "linux-arm/cli_linux_arm64",
}.get((platform.system(), platform.machine()), "linux-x64/cli_linux_x64") + ".tar.gz"
AGY_NEWEST = "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/linux_amd64.json"
PARSER = {"question": "Which parser should stay?", "header": "Parser", "multiSelect": False,
          "options": [{"label": "Old", "description": "Use the old one"}, {"label": "New", "description": "Use the new one"}]}
# Even at 120 columns, the words that tell these choices apart wrap.
CODEX_OPTIONS = tuple(f"Keep the current version of the file for the next release on the development {place}"
                      for place in ("server", "client"))
CODEX_ANSWERS = " | " + " | ".join(CODEX_OPTIONS) + " | None of the above"
CLAUDE_ASK = "vapor-vt/src/claude_question.rs"
AGY_QUESTIONS = runpy.run_path(str(HERE / "test-agy-questions.py"))
CLIENTS = {
    "claude": Client(
        "Claude Code", "claude", "curl -fsSL https://claude.ai/install.sh | bash",
        "curl -fsSL https://claude.ai/install.sh | bash -s {version}",
        ["", "auth status", "auth login"], "unknown option '--{}'",
        ["--model", "opus", "--effort", "xhigh", "--permission-mode", "auto", "--append-system-prompt", "Words",
         "--settings", "{}", "--session-id", "0b0f4d3e-6b1f-4d7c-9a55-0d6f0f1c2a3b"],
        [("Choose the text style", "\r"), ("Select login method", "")],
        {"the question about a folder": Dialog("", (), "folder FOLDER", "vapor-vt/src/folder_question.rs"),
         "a question of its own": Dialog("Ask me", ("AskUserQuestion", {"questions": [PARSER]}),
                                         "question Which parser should stay? | Old | New", CLAUDE_ASK),
         "a question with checkboxes": Dialog("Ask with boxes", ("AskUserQuestion", {"questions": [
             dict(PARSER, multiSelect=True)]}), "preview Which parser should stay?", CLAUDE_ASK),
         "a page of questions": Dialog("Ask twice", ("AskUserQuestion", {"questions": [
             PARSER, dict(PARSER, header="Lexer", question="Which lexer should stay?")]}),
             "preview Which parser should stay?", CLAUDE_ASK, ("\x1b[C", "preview Which lexer should stay?")),
         "a request to run a command": Dialog("Count", ("Bash", {"command": "wc -l lines > count", "description": "Count the lines"}),
                                              "request Command wc -l lines > count", "vapor-vt/src/approval.rs"),
         "a request to write a file": Dialog("Write", ("Write", {"file_path": "FOLDER/notes", "content": "One line"}),
                                             "request Edit Create file: notes", "vapor-vt/src/approval.rs"),
         "a side question": Dialog("/btw Which line is empty?", (), "side question", "vapor-vt/src/side_question.rs"),
         "a panel": Dialog("/config", (), "panel Settings", "vapor-vt/src/panel.rs")}),
    "codex": Client(
        "Codex", "codex", "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
        "curl -fsSL https://chatgpt.com/codex/install.sh | sh -s -- --release {version}",
        ["", "exec", "resume", "app-server", "features list"], "unexpected argument '--{}'",
        ["-c", "check_for_update_on_startup=false", "-c", "notice.hide_rate_limit_model_nudge=true", "-c",
         'developer_instructions="Words"', "-c", 'model_reasoning_effort="xhigh"', "-c", 'sandbox_mode="workspace-write"',
         "--ask-for-approval", "on-request", "-c", 'approvals_reviewer="auto_review"'],
        [("Sign in with ChatGPT", "")],
        {"a numbered question": Dialog("Ask me", ("request_user_input", {"questions": [
            dict(id=f"q{i}", header="Scope", question=q,
                 options=[dict(label=label, description="Keep this copy.") for label in CODEX_OPTIONS])
            for i, q in enumerate(("Question about input/output?", "Which lexer should stay?"))]}),
            "question Question about input/output?" + CODEX_ANSWERS,
            "vapor-vt/src/question.rs", ("\x1b[C", "question Which lexer should stay?" + CODEX_ANSWERS)),
         "notes after a numbered list": Dialog("Ask me", ("request_user_input", {"questions": [
             dict(id="q", header="Scope", question=PARSER["question"] + "\n\n1. Read it\n2. Compare it\n3. Test it",
                  options=[dict(label="Old", description="Previous."), dict(label="New", description="Proposed.")])]}),
             "question Which parser should stay? | Old | New | None of the above", "vapor-vt/src/question.rs",
             ("\x1b[B\x1b[B\r", "notes 3 Which parser should stay?")),
         "a question across pages": Dialog("Ask me", ("request_user_input", {"questions": [
             dict(id="q1", header="Lexer", question="Which lexer should stay?", options=PARSER["options"]),
             dict(id="q2", header="Parser", options=PARSER["options"],
                  question=PARSER["question"] + "\n\n" + "\n".join(f"{i}. Compare the samples" for i in range(1, 45)))]}),
             "question Which lexer should stay? | Old | New | None of the above", "vapor-vt/src/question.rs",
             ("\r", "expand Which parser should stay?")),
         "a queued question": Dialog("Ask me", ("request_user_input_async", {"questions": [
            {"title": PARSER["question"], "options": ["Old", "New"]}]}), "queued Which parser should stay?",
            "vapor-vt/src/question.rs", ("\x1b[1;2D", "question Which parser should stay? | Old | New | Other")),
         # Codex formats lists in the prompt before it draws its own options or editor.
         "a list before the answers": Dialog("Ask me", ("request_user_input_async", {"questions": [
             {"title": PARSER["question"] + "\n\n1. Read it\n   - One file\n2. Compare it", "options": ["Old", "New"]}]}),
             "queued Which parser should stay?", "vapor-vt/src/question.rs",
             ("\x1b[1;2D", "question Which parser should stay? | Old | New | Other")),
         "a list before a written answer": Dialog("Ask me", ("request_user_input_async", {"questions": [
             {"title": PARSER["question"] + "\n\n* Previous\n* Proposed\n\nExplain why."}]}),
             "queued Which parser should stay?", "vapor-vt/src/question.rs",
             ("\x1b[1;2D", "text Which parser should stay?")),
         # Up recalls these exact words in ordinary ink. The shortcut
         # belongs to the prompt until the person clears the draft.
         "a queue above recalled text": Dialog("Ask Codex to do anything",
             ("request_user_input_async", {"questions": [{"title": PARSER["question"]}]}),
             "queued Which parser should stay?", "vapor-vt/src/codex_screen.rs",
             ("\x1b[A", "preview Which parser should stay?")),
         # A recalled list starts like a selected menu item.
         "a queue above a numbered draft": Dialog("1. compare",
             ("request_user_input_async", {"questions": [{"title": PARSER["question"]}]}),
             "queued Which parser should stay?", "vapor-vt/src/codex_screen.rs",
             ("\x1b[A", "preview Which parser should stay?")),
         # The question can follow a message that wrapped to the next line.
         "a queued write-in": Dialog(
             "Before you start on the next release, ask me to name the parser we should keep. "
             "Wait for my answer before making any changes to the code.",
             ("request_user_input_async", {"questions": [
                 {"title": PARSER["question"] + "\n\nGive its name."}]}), "queued Which parser should stay?",
             "vapor-vt/src/question.rs", ("\x1b[1;2D", "text Which parser should stay?"))}),
    "agy": Client(
        "Antigravity", "antigravity|agy|gemini", "curl -fsSL https://antigravity.google/cli/install.sh | bash",
        f"mkdir -p ~/.local/bin && curl -fsSL {AGY} | tar -xzO antigravity >~/.local/bin/agy && chmod +x ~/.local/bin/agy",
        ["", "models", "login"], r"flags provided but not defined:.* -{}(?![\w-])",
        ["--effort", "high", "--mode", "auto", "--add-dir", "."],
        [("Select login method", "")],
        {"the active page of a question": Dialog("Ask me", ("ask_question", {"questions": [
            {"question": PARSER["question"], "options": ["Old", "New"]},
            {"question": "Which lexer should stay?\n\n  1. Read the file\n  2. Compare the output",
             "options": ["Old", "New"]}]}), "preview Which parser should stay?",
            "vapor-vt/src/antigravity_screen.rs", ("\x1b[C", "preview Which lexer should stay?"))}),
    "grok": Client(
        "Grok Build", "grok", "curl -fsSL https://x.ai/cli/unified/install.sh | bash",
        "curl -fsSL https://x.ai/cli/unified/install.sh | bash -s {version}",
        ["", "login", "whoami", "about", "models", "usage"], "unexpected argument '--{}'",
        ["--model", "grok-5-beta", "--effort", "high", "--rules", "Words",
         "--session-id", "0b0f4d3e-6b1f-4d7c-9a55-0d6f0f1c2a3b"],
        [("Choose a sign-in method", "")]),
}

# --- Our own words

TOKEN = re.compile(r"""(?P<comment>//[^\n]*|/\*.*?\*/)|b?r(?P<hash>\#*)"(?P<raw>.*?)"(?P=hash)|b?"(?P<text>(?:[^"\\]|\\.)*)"
    |b?'(?:[^'\\\n]|\\[^\n]+?)'|(?P<test>\#\[cfg\((?:all\()?test\b[^\n]*\n(?:\s*\#\[[^\n]*\n)*\s*(?:pub(?:\(\w+\))?\s+)?mod\s+\w+\s*\{)
    |(?P<open>\{)|(?P<close>\})""", re.S | re.X)
ESCAPE = re.compile(r"\\(?:u\{([0-9a-fA-F_]+)\}|x([0-9a-fA-F]{2})|\n\s*|(.))", re.S)
WORD = re.compile(r"[^\W_][\w'’./:-]*[^\W_]|[^\W_]")
OPTION = re.compile(r"--([a-z][a-z0-9-]*[a-z0-9])(?:=.*)?", re.S)
SETTING = re.compile(r"([a-z][a-z_]+(?:\.[a-z_]+)*)=.*", re.S)


def plain(text):
    def one(m):
        return chr(int(m[1] or m[2], 16)) if m[1] or m[2] else {"n": "\n", "r": "\r", "t": "\t", "0": "\0", None: ""}.get(m[3], m[3])
    return ESCAPE.sub(one, text)


def literals(source):
    """The line and text of each string literal outside comments and test modules, and the code without its comments."""
    found, code, depth, test, end = [], [], 0, 0, 0
    for m in TOKEN.finditer(source):
        code.append(source[end:m.start()])
        end = m.end() if m["comment"] else m.start()
        if m["test"] or m["open"]:
            depth += 1
            if m["test"] and not test:
                test = depth
        elif m["close"]:
            test = 0 if depth == test else test
            depth -= 1
        elif not test and (m["raw"] or m["text"]):
            found.append((source.count("\n", 0, m.start()) + 1, m["raw"] or plain(m["text"])))
    return found, "".join(code) + source[end:]


def sources():
    """Each file of the readers: its path, its literals, and the clients that it is about."""
    for reader in (CRATES / name for name in READERS):
        for file in sorted(reader.rglob("*.rs")) if reader.is_dir() else [reader]:
            path = str(file.relative_to(CRATES))
            if "/tests/" not in path and not path.endswith("tests.rs"):
                found, code = literals(file.read_text())
                # Those that its path names, or else those that its code names. vapor-vt reads nothing but their screens.
                about = [key for key, client in CLIENTS.items() if re.search(client.called, path, re.I)] \
                    or [key for key, client in CLIENTS.items() if re.search(client.called, code, re.I)] \
                    or [key for key in CLIENTS if path.startswith("vapor-vt/")]
                yield path, found, about


def ours(key):
    """What Vapor needs from a client, by the kind of finding, each with its places in our source."""
    client = CLIENTS[key]
    words, options, settings = {}, {}, {}
    for path, line, text in ((path, *one) for path, found, about in sources() if key in about for one in found):
        if option := OPTION.fullmatch(text):
            keep = [(options, f"{command} --{option[1]}".strip()) for command in client.commands]
        elif key == "codex" and (setting := SETTING.fullmatch(text)):
            keep = [(settings, setting[1])]
        else:
            keep = [(words, text)] if parts(text) else []
        for needs, what in keep:
            needs.setdefault(what, []).append(f"crates/{path}:{line}")
    return {"install": {"": []}, "word": words, "option": options, "listed": options, "setting": settings,
            "start": {words: [] for words, _ in client.questions}, "refusal": {command: [] for command in client.commands},
            "dialog": {name: [f"crates/{dialog.reader}"] for name, dialog in client.dialogs.items()},
            "check": {what: [] for what in ("the older version", "the words", "the refusal", "the first start", "our readers", "the dialogs", "everything")}}


# --- What a client has

def parts(text):
    """A sentence in pieces of three words, so that one word that changed in it is noticed."""
    text = text.strip()
    if not re.search(r"\s", text):
        return [text] if len(text) >= 5 and re.search(r"[A-Za-z]{3}", text) else []
    words = list(WORD.finditer(text))
    if len(words) < 3:
        return [text[words[0].start():words[-1].end()]] if words and words[-1].end() - words[0].start() >= 5 else []
    return [text[a.start():b.end()] for a, b in zip(words, words[2:])]


def forms(part):
    """How a part can be written in a program. JavaScript often has an escape for what isn't ASCII."""
    escaped = "".join(c if ord(c) < 128 else f"\\x{ord(c):02x}" if ord(c) < 256 else f"\\u{ord(c):04x}" for c in part)
    return {part.encode(), escaped.encode()}


def tree(words):
    """One pattern that finds the longest of many words at every place."""
    top = {}
    for word in words:
        node = top
        for c in word:
            node = node.setdefault(c, {})
        node[None] = {}

    def pattern(node):
        kids = [re.escape(bytes([c])) + pattern(kid) for c, kid in node.items() if c is not None]
        if not kids:
            return b""
        text = kids[0] if len(kids) == 1 else b"(?:" + b"|".join(kids) + b")"
        return b"(?:" + text + b")?" if None in node else text
    sys.setrecursionlimit(20_000)
    return re.compile(b"(?=(" + pattern(top) + b"))")


def has(program, words):
    """For each part of our words: 2 if the program holds it, 1 if it does with other capitals, 0 if not."""
    want = {part: forms(part) for text in words for part in parts(text)}
    needles = {form.lower() for some in want.values() for form in some}
    text = b"\0".join(dict.fromkeys(re.findall(rb"[\t\n -~\x80-\xf4]{5,}", program.read_bytes())))
    longest = {text[m.start(1):m.end(1)] for m in tree(needles).finditer(text.lower())}
    found = {word[:n] for word in longest for n in range(1, len(word) + 1)}
    lower = {word.lower() for word in found}
    return {part: 2 if some & found else 1 if {form.lower() for form in some} & lower else 0 for part, some in want.items()}


def surroundings(home):
    return {"HOME": str(home), "PATH": f"{home}/.local/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin", "SHELL": "/bin/bash",
            "USER": "somebody", "LOGNAME": "somebody", "LANG": "en_US.UTF-8", "TERM": "xterm-256color", "COLORTERM": "truecolor",
            "CODEX_NON_INTERACTIVE": "1", "DISABLE_AUTOUPDATER": "1", "AGY_CLI_DISABLE_AUTO_UPDATE": "true",
            "GROK_DISABLE_AUTOUPDATER": "1", "GROK_DISABLE_API_KEY_AUTH": "1", "GROK_SIGN_IN_CHOOSER": "1"}


def program(home, key):
    return str(home / ".local/bin" / key)


def run(home, *command, limit=20):
    """The exit code and output of a command in a home of its own."""
    p = subprocess.Popen(command, env=surroundings(home), cwd=home, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                         stderr=subprocess.STDOUT, start_new_session=True)
    try:
        text = p.communicate(timeout=limit)[0]
    except subprocess.TimeoutExpired:
        os.killpg(p.pid, signal.SIGKILL)
        return None, p.communicate()[0].decode("utf-8", "replace")
    return p.returncode, text.decode("utf-8", "replace")


def install(home, key, line, pauses=(0, 20, 60)):
    """Installs a client into an empty home, and returns its version."""
    for pause in pauses:
        time.sleep(pause)
        shutil.rmtree(home, ignore_errors=True)
        home.mkdir(parents=True)
        if run(home, "bash", "-o", "pipefail", "-c", line, limit=240)[0] == 0:
            version = re.search(VERSION, run(home, program(home, key), "--version")[1])
            if version:
                return version[0]
    return ""


def takes(home, key, need):
    """For each option: 2 if the help lists it, 1 if it's only accepted, 0 if it's refused. For the others: 1 or 0."""
    client, made_up = CLIENTS[key], f"--{MADE_UP}"

    def says(*arguments):
        return run(home, program(home, key), *arguments)
    with concurrent.futures.ThreadPoolExecutor(os.cpu_count()) as pool:
        helps = {command: pool.submit(says, *command.split(), "--help") for command in client.commands}

        def option(what):
            command, _, name = what.rpartition("--")
            if re.search(rf"--{name}(?![\w-])", helps[command.strip()].result()[1]):
                return 2
            # The last option makes every client refuse, so none starts. The one before it is there for an option that takes a value.
            return not re.search(client.refusal.format(name), says(*command.split(), f"--{name}", made_up, made_up)[1])

        def setting(name):
            return "unknown configuration field" not in says("-c", f"{name}=1", "features", "list")[1]

        def refusal(command):
            code, text = says(*command.split(), made_up)
            return bool(re.search(client.refusal.format(MADE_UP), text)) and code not in (0, None)
        asked = {(kind, what): pool.submit(ask, what) for kind, ask in (("option", option), ("setting", setting), ("refusal", refusal))
                 for what in need[kind]}
        return {what: int(answer.result()) for what, answer in asked.items()}


@contextlib.contextmanager
def terminal(home, *command, **more):
    """Runs a command in a terminal. Gives what reads the next of its output, or nothing after half a second, and what types."""
    pid, end = pty.fork()
    if pid == 0:
        os.chdir(home)
        os.execve(command[0], command, surroundings(home) | more)
    fcntl.ioctl(end, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLUMNS, 0, 0))

    def read():
        if not select.select([end], [], [], QUIET)[0]:
            return b""
        if not (data := os.read(end, 65536)):
            raise OSError("It ended.")
        # Codex waits for the answers of a terminal.
        for question, answer in ((b"\x1b[6n", b"\x1b[1;1R"), (b"\x1b[c", b"\x1b[?62;22c")):
            os.write(end, answer * data.count(question))
        return data
    try:
        yield read, lambda keys: os.write(end, keys.encode())
    except OSError:
        pass  # It ended.
    finally:
        try:
            os.killpg(pid, signal.SIGKILL)
        except OSError:
            pass
        os.close(end)
        os.waitpid(pid, 0)


def asks(home, key, limit=25):
    """The questions that a first start with Vapor's own options shows."""
    client, seen, until = CLIENTS[key], [], time.monotonic() + limit
    screen, text = Screen(COLUMNS, ROWS), codecs.getincrementaldecoder("utf-8")("replace")
    with terminal(home, program(home, key), *client.start) as (read, types):
        while time.monotonic() < until and len(seen) < len(client.questions):
            screen.feed(text.decode(read()))
            words, answer = client.questions[len(seen)]
            if words in re.sub(r"\s+", " ", screen.text()):
                seen.append(words)
                types(answer)
    return seen


# --- What the clients show in a session

class Service(http.server.BaseHTTPRequestHandler):
    """Takes the place of Anthropic's service, which would want a sign-in. The first part of a path names the dialog to open."""
    def log_message(self, *_):
        pass

    def do_HEAD(self):
        self.send_error(404)
    do_GET = do_HEAD

    def do_POST(self):
        self.rfile.read(int(self.headers["content-length"]))
        tool, given = self.server.uses[int(self.path.split("/")[1])] or ("", "")
        block = {"type": "tool_use", "id": "toolu_1", "name": tool, "input": {}} if tool else {"type": "text", "text": ""}
        delta = {"type": "input_json_delta", "partial_json": json.dumps(given)} if tool else {"type": "text_delta", "text": "Done."}
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()
        for event in (
                {"type": "message_start", "message": {
                    "id": "msg_1", "type": "message", "role": "assistant", "model": "sample", "content": [], "stop_reason": None,
                    "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 1}}},
                {"type": "content_block_start", "index": 0, "content_block": block},
                {"type": "content_block_delta", "index": 0, "delta": delta},
                {"type": "content_block_stop", "index": 0},
                {"type": "message_delta", "delta": {"stop_reason": "tool_use" if tool else "end_turn", "stop_sequence": None},
                 "usage": {"output_tokens": 1}},
                {"type": "message_stop"}):
            self.wfile.write(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n".encode())


def codex_dialog(pending, request):
    """Reserve the fixture for the actual prompt, even if Codex asks for a title first."""
    if (request.get("text", {}).get("format") or {}).get("type") == "json_schema":
        return None
    for item in reversed(request.get("input", [])):
        if item.get("role") == "user":
            content = item.get("content", [])
            if isinstance(content, str):
                return pending.pop(content, None)
            if len(content) == 1:
                return pending.pop(content[0].get("text"), None)
            break
    return None


class Responses(Service):
    """Keep Codex working while it shows the queue above its editor."""
    def do_POST(self):
        if not self.path.endswith("/responses"):
            return self.send_error(404)
        request = json.loads(self.rfile.read(int(self.headers["content-length"])))
        dialog = codex_dialog(self.server.pending, request)
        if dialog is None:
            # A completed turn would close the queue. The test ends this process after the dialog.
            time.sleep(30)
            return
        tool, given = dialog
        item = dict(type="function_call", name=tool, arguments=json.dumps(given), id="fc_1", call_id="call_1", status="completed")
        response = dict(id="resp_1", object="response", output=[], status="in_progress")
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()
        for event in (
                dict(type="response.created", response=response),
                dict(type="response.output_item.done", item=item, output_index=0),
                dict(type="response.completed", response=dict(response, status="completed", output=[item]))):
            self.wfile.write(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n".encode())


def reads(output, log=subprocess.DEVNULL, key="claude"):
    """What our readers find in the output of a client, or nothing if they can't be run."""
    # Only the first invocation builds the reader. Bound a stalled build
    # separately from the short reads inside a live dialog.
    p = subprocess.run([*READ, key], input=output, stdout=subprocess.PIPE, stderr=log, cwd=HERE.parent,
                       timeout=20 if output else 300)
    return None if p.returncode else p.stdout.decode().splitlines()


def opens(home, name, port, session, limit=20):
    """Whether our readers find a dialog that Claude Code opens in a session."""
    dialogs, folder, config = CLIENTS["claude"].dialogs, session / "work", session / "settings"
    folder.mkdir()
    config.mkdir()
    dialog, output, typed, until = dialogs[name], b"", False, time.monotonic() + limit
    found, after = dialog.found.replace("FOLDER", str(folder)), dialog.after
    (config / ".claude.json").write_text(json.dumps({"hasCompletedOnboarding": True, "projects": {
        str(folder): {"hasTrustDialogAccepted": bool(dialog.typed)}}}))
    (config / "settings.json").write_text(json.dumps({"disableDeepLinkRegistration": "disable"}))
    with terminal(folder, program(home, "claude"), "--permission-mode", "default", CLAUDE_CONFIG_DIR=str(config),
                  ANTHROPIC_BASE_URL=f"http://127.0.0.1:{port}/{list(dialogs).index(name)}", ANTHROPIC_AUTH_TOKEN="sample",
                  CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1", CLAUDE_CODE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL="1",
                  HOME=str(session)) as (read, types):
        while time.monotonic() < until:
            new = read()
            output += new
            if dialog.typed and not typed:
                # The start screen can keep moving.
                if "❯".encode() in output and (not new or time.monotonic() > until - limit * 3 / 4):
                    # A folder question uses the same arrow as the editor.
                    shown = reads(output)
                    if shown is None or any(row.startswith("folder ") for row in shown):
                        return False
                    types(dialog.typed)
                    time.sleep(PAUSE)
                    types("\r")
                    typed = True
            elif not new and found in (reads(output) or ()):
                if not after:
                    return True
                keys, found = after
                types(keys)
                after = ()
        return not after and found in (reads(output) or ())  # A screen that never stands still can show it too.
    return False


def codex_progress(output, readings):
    """Identify a missing step without logging client text or a draft."""
    screen = Screen(COLUMNS, ROWS)
    screen.feed(output.decode("utf-8", "replace"))
    drawn = screen.text()
    parts = {"prompt": PARSER["question"], "working": "esc to interrupt", "queue": "Queued follow-up inputs",
             "count": "? 1 question", "shortcut": " to answer", "editor": "› ", "hint": "Ask Codex to do anything",
             "model": "Astra persistent", "answer": " submit ", "notes": "clear notes", "page": "pgup",
             "search": "reverse-i-search", "warning": "⚠", "limit": "Usage limit", "sign-in": "Sign in"}
    seen = [name for name, words in parts.items() if words in drawn]
    states = ["queued", "preview", "question", "notes", "expand", "text", "request", "folder"]
    found = [name for name in states if any(row.startswith(name + " ") for row in readings)]
    return f"Screen had {', '.join(seen) or 'no known markers'}. Reader found {', '.join(found) or 'no form'}."


def pages(home, key, dialog, port, session, limit=20):
    """Read the prompt before and after opening the queue or moving to the next question."""
    folder = session / "work"
    folder.mkdir()
    url = f"http://127.0.0.1:{port}"
    env = dict(HOME=str(folder.parent), HTTP_PROXY="http://127.0.0.1:1", HTTPS_PROXY="http://127.0.0.1:1",
               NO_PROXY="localhost,127.0.0.1", DO_NOT_TRACK="1")
    if key == "codex":
        config = folder.parent / ".codex"
        config.mkdir()
        (config / "config.toml").write_text(f"""
check_for_update_on_startup = false
cli_auth_credentials_store = "file"
model_provider = "fixture"
model = "gpt-6.3-astra"
model_reasoning_effort = "persistent"
notice.hide_rate_limit_model_nudge = true
analytics.enabled = false
features.daemon_auto_start = false
features.daemon_updates = false
features.default_mode_request_user_input = true
features.send_message_to_user_async = true
[model_providers.fixture]
name = "Fixture"
base_url = "{url}/v1"
wire_api = "responses"
requires_openai_auth = false
[projects.{json.dumps(str(folder))}]
trust_level = "trusted"
""")
        env.update(CODEX_HOME=str(config))
        args, setup = ["--no-alt-screen", dialog.typed], ()
    else:
        env.update(GEMINI_API_KEY="fixture", GOOGLE_GEMINI_BASE_URL=url)
        args = ["--no-server", "--settings", '{"modelProvider":"gemini"}', "-i", dialog.typed]
        setup = AGY_QUESTIONS["onboarding"]()
    until, output = time.monotonic() + limit, b""
    with terminal(folder, program(home, key), *args, **env) as (read, types):
        for _, ready, keys in setup:
            while not ready(output):
                if time.monotonic() >= until:
                    return False
                output += read()
            types(keys.decode())
            output = b""
        move, next_page = dialog.after
        for expected in (dialog.found, next_page):
            # Codex updates a clock even when waiting for an answer.
            check, readings = 0, ()
            while time.monotonic() < until:
                output += read()
                if time.monotonic() >= check:
                    readings = reads(output, key=key) or ()
                    if expected in readings:
                        break
                    check = time.monotonic() + QUIET
            else:
                if key == "codex":
                    when = "before" if expected == dialog.found else "after"
                    print(f"Codex timed out {when} the key. {codex_progress(output, readings)}", flush=True)
                return False
            if expected == dialog.found:
                types(move)
        return True
    return False


def unread(home, key="claude"):
    """The dialogs of this client that our readers don't find."""
    try:
        return lost_dialogs(home, key)
    except Exception:
        traceback.print_exc()
        return [("check", "our readers")]


def found_dialog(home, key, name):
    dialogs = CLIENTS[key].dialogs
    handler = {"claude": Service, "codex": Responses, "agy": AGY_QUESTIONS["Gemini"]}[key]
    # A checkout can change which folder the client asks about. Keep the
    # work and profile separate from the download, even on a retry.
    with (tempfile.TemporaryDirectory(prefix="vapor-dialog-") as path,
          http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler) as server):
        session = pathlib.Path(path).resolve()
        if key == "claude":
            server.uses = json.loads(json.dumps([dialog.use for dialog in dialogs.values()]).replace("FOLDER", str(session / "work")))
        elif key == "codex":
            server.pending = {dialogs[name].typed: dialogs[name].use}
        else:
            server.sent = False
            server.answers, server.fields = [], dialogs[name].use[1]["questions"]
        # The exception could quote the client.
        server.handle_error = lambda *_: print("The service couldn't answer a request.", flush=True)
        # In a process of its own, because one with threads can't start a program in a terminal safely. It ends with this one.
        owner = os.getpid()
        server.service_actions = lambda: os.getppid() == owner or os._exit(0)
        service = multiprocessing.get_context("fork").Process(target=server.serve_forever, daemon=True)
        service.start()
        try:
            if key == "claude":
                return opens(home, name, server.server_port, session)
            return pages(home, key, dialogs[name], server.server_port, session)
        finally:
            service.terminate()
            service.join(timeout=3)
            if service.is_alive():
                service.kill()
                service.join(timeout=3)


def lost_dialogs(home, key):
    # What they say while they are built belongs in the log. Later it could quote the client.
    if reads(b"", None, key) is None:
        return [("check", "our readers")]
    dialogs = CLIENTS[key].dialogs
    # A busy machine can take too long once.
    lost = [("dialog", name) for name in dialogs if not any(found_dialog(home, key, name) for _ in range(2))]
    print(f"Our readers find {len(dialogs) - len(lost)} of {len(dialogs)} dialogs of the newest {CLIENTS[key].name}.", flush=True)
    return [("check", "the dialogs")] if key == "claude" and len(lost) == len(dialogs) else lost


# --- What the newest version lacks

def compare(key, folder, last):
    """What the version in clients.json has and the newest one doesn't, and the newest one's dialogs that our readers don't find."""
    client, need = CLIENTS[key], ours(key)
    old, new = folder / key / "last", folder / key / "newest"
    version = install(new, key, client.newest)
    found = {"version": version, "gone": [] if version else [("install", "")]}
    if key == "agy":
        # A given version of it can only be fetched with its build number.
        found["build"] = (re.search(rf"/{re.escape(version)}-(\d+)/", run(new, "curl", "-fsS", AGY_NEWEST)[1]) or ["", ""])[1]
    # Also when both are the same version: then they have to be alike, and so this check shows every day that it works.
    if not version:
        return found
    if install(old, key, client.given.format(**last)) != last["version"]:
        return found | {"gone": [("check", "the older version")]}
    found["words"], found["gone"] = lost_words(need["word"], *(has(pathlib.Path(program(home, key)), need["word"]) for home in (old, new)))
    before = takes(old, key, need)
    after = takes(new, key, {kind: [what for what in need[kind] if before.get((kind, what))] for kind in need})
    found["gone"] += [("listed" if after[kind, what] else kind, what) for kind, what in after if after[kind, what] < before[kind, what]]
    first, asked = asks(old, key), asks(new, key)
    found["gone"] += [("start", words) for words in first if words not in asked]
    found["gone"] += unread(new, key) if client.dialogs else []
    if not all(before["refusal", command] for command in client.commands):
        found["gone"].append(("check", "the refusal"))
    if len(first) < len(client.questions):
        found["gone"].append(("check", "the first start"))
    options, settings = (sum(level > 0 for (k, _), level in before.items() if k == kind) for kind in ("option", "setting"))
    print(f"{client.name} {last['version']} has {len(found['words'])} of our words, {options} options, and {settings} settings.", flush=True)
    return found


def lost_words(words, old, new):
    """Those of our words that the older version has, and what of them the newest one lacks."""
    # Every part of it: a sentence of our own often has some words in common with a client.
    has = [text for text in words if all(old[part] for part in parts(text))]
    gone = [("word", text) for text in has if any(new[part] < old[part] for part in parts(text))]
    return has, [("check", "the words")] if len(gone) * 2 > len(has) or len(has) * 5 < len(words) else gone


def safely(key, folder, last):
    try:
        return compare(key, folder, last)
    except Exception:
        traceback.print_exc()
        return {"version": "", "gone": [("check", "everything")]}


# --- Telling it

def missing(results):
    """What the newest version of each client lacks, with the systems where it does. Only what our own source holds counts."""
    out = {}
    for key in CLIENTS:
        need, where = ours(key), {}
        for system, found in results.items():
            for kind, what in found[key]["gone"]:
                if kind in KINDS and what in need[kind]:
                    where.setdefault((kind, what), []).append(system)
        # Strings lie side by side in a program, so one of our words can stand where two of them meet, and go with the next
        # version. The programs of two systems seldom agree in that. So words are gone when no system kept them, and a single
        # word also has to have been in the programs of all systems.
        for kind, what in [found for found in where if found[0] == "word"]:
            had = [system for system in results if what in results[system][key].get("words", [])]
            if where[kind, what] != had or not re.search(r"\s", what.strip()) and len(had) < len(SYSTEMS):
                del where[kind, what]
        out[key] = where
    return out


def report(results, lacks):
    """What to look at."""
    text, last = [], json.loads(LAST.read_text())
    for key, where in lacks.items():
        if not where:
            continue
        need, name = ours(key), CLIENTS[key].name
        version = max(re.fullmatch(VERSION, found[key]["version"]) and found[key]["version"] or "" for found in results.values())
        build = max(re.fullmatch(r"\d*", found[key].get("build", "")) and found[key].get("build", "") or "" for found in results.values())
        text.append(f"## {name} {version}\n\nLook at this. The version to compare with is {last[key]['version']}.")
        for kind, meaning in KINDS.items():
            lines = []
            for (k, what), systems in where.items():
                if k == kind and what:
                    places = ", ".join(f"`{place}`" for place in need[kind][what][:3])
                    only = f" (only on {SYSTEMS[systems[0]]})" if len(systems) < len(results) else ""
                    lines.append(f"- `` {json.dumps(what, ensure_ascii=False)[:120]} ``{' at ' * bool(places)}{places}{only}")
            if any(k == kind for k, _ in where):
                more = [f"- and {len(lines) - 60} more"] if len(lines) > 60 else []
                text.append("\n".join([meaning, "", *lines[:60], *more]).rstrip())
        entry = {"version": version, **({"build": build} if build else {})}
        text.append(f"After looking at each, put this into `scripts/clients.json`: `{json.dumps(key)}: {json.dumps(entry)}`")
    return "\n\n".join(text)[:60_000]


def look(folder):
    last, folder = json.loads(LAST.read_text()), pathlib.Path(folder).resolve()
    # A process for each, because a search keeps the interpreter busy.
    with concurrent.futures.ProcessPoolExecutor(len(CLIENTS)) as pool:
        found = dict(zip(CLIENTS, pool.map(safely, CLIENTS, [folder] * len(CLIENTS), [last[key] for key in CLIENTS])))
    (folder / "findings.json").write_text(json.dumps({"system": platform.system(), **found}, indent=1) + "\n")
    for key, client in CLIENTS.items():
        print(f"{client.name}: {found[key]['version'] or 'none'} is the newest, and {last[key]['version']} is in clients.json.")


def tell(files):
    results = {}
    for file in files:
        # The file comes from a machine that ran the makers' programs, so only what our own source holds is taken from it.
        found = json.loads(pathlib.Path(file).read_text())
        if found["system"] in SYSTEMS:
            results[found["system"]] = found
    lacks = missing(results)
    text = report(results, lacks) or "Nothing is missing."
    print(text)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        pathlib.Path(summary).write_text(text + "\n")
    # Without the versions, so that a newer one that lacks the same isn't told again.
    told = sorted((key, *what) for key, where in lacks.items() for what in where)
    mark = f"<!-- {hashlib.sha256(json.dumps(told).encode()).hexdigest()} -->"
    text = f"{text}\n\n[scripts/check-clients.py](../blob/main/scripts/check-clients.py) says how this is found.\n\n{mark}\n"

    def gh(*command, text=""):
        return subprocess.run(["gh", "issue", *command], input=text, stdout=subprocess.PIPE, text=True, check=True).stdout
    if os.environ.get("TELL"):
        issues = json.loads(gh("list", "--author", "github-actions[bot]", "--state", "open", "--limit", "100", "--json", "number,title,body,comments"))
        issue = next((issue for issue in issues if issue["title"] == TITLE), None)
        if not told:
            # An open one would keep the same from being told when it comes back.
            if issue and len(results) == len(SYSTEMS):
                print(gh("close", str(issue["number"]), "--comment", "Nothing is missing any more."))
        elif not issue:
            print(gh("create", "--title", TITLE, "--body-file", "-", text=text))
        # What was repaired can go missing again, so only what the issue said last counts.
        elif mark not in [issue["body"], *(c["body"] for c in issue["comments"] if c["author"]["login"] == "github-actions")][-1]:
            print(gh("comment", str(issue["number"]), "--body-file", "-", text=text))
        else:
            print(f"Issue {issue['number']} says it already.")
    return int(bool(told))


if __name__ == "__main__":
    if sys.argv[1:2] == ["look"] and len(sys.argv) == 3:
        sys.exit(look(sys.argv[2]))
    if sys.argv[1:2] == ["tell"] and len(sys.argv) > 2:
        sys.exit(tell(sys.argv[2:]))
    sys.exit(__doc__[__doc__.index("Usage:"):])
