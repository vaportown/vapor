#!/usr/bin/env python3
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Notice when Claude Code, Codex, or Antigravity changes under Vapor. clients.yml runs this every day.

Vapor reads their screens and records, and passes them options. This installs the newest version of each client and the
one in clients.json, which somebody looked at last, both without a sign-in. It reports what the older one has and the
newest one lacks:
- a word that Vapor's readers look for. The words are the string literals of the readers themselves.
- an option or a Codex setting that Vapor passes.
- a question at the first start with Vapor's own options.

Look at each. Then write the new version into clients.json, also after teaching a reader the words of a new version.

It can't see what comes after a sign-in, a sentence that a client puts together from pieces, or a field of a record that
our code reads into a struct. Nothing that a client writes is passed on: the log, the findings, and the issue hold our
own words, their places, and version numbers.

Usage: check-clients.py look FOLDER   installs into FOLDER, compares, and writes findings.json there
       check-clients.py tell FILE...  prints what the findings of all systems come to, and exits with 1 if that is anything.
                                      With TELL set it opens an issue, or adds to the open one.
"""
import codecs, concurrent.futures, fcntl, hashlib, json, os, pathlib, platform, pty, re, select, shutil, signal, struct, subprocess, sys
import termios, time, traceback
from dataclasses import dataclass

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "trial"))
from terminal import Screen

CRATES = HERE.parent / "crates"
LAST = HERE / "clients.json"
# The code that reads screens and records, and that puts the command lines together.
READERS = ["vapor-vt/src", "vapor-providers/src", "vapor/src/autopilot.rs", "vapor/src/approvals.rs", "vapor/src/swap.rs",
           "vapor/src/swap"]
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


AGY = "https://storage.googleapis.com/antigravity-public/antigravity-cli/{version}-{build}/" + {
    ("Darwin", "arm64"): "darwin-arm/cli_mac_arm64", ("Linux", "aarch64"): "linux-arm/cli_linux_arm64",
}.get((platform.system(), platform.machine()), "linux-x64/cli_linux_x64") + ".tar.gz"
AGY_NEWEST = "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/linux_amd64.json"
CLIENTS = {
    "claude": Client(
        "Claude Code", "claude", "curl -fsSL https://claude.ai/install.sh | bash",
        "curl -fsSL https://claude.ai/install.sh | bash -s {version}",
        ["", "auth status", "auth login"], "unknown option '--{}'",
        ["--model", "opus", "--effort", "xhigh", "--permission-mode", "auto", "--append-system-prompt", "Words",
         "--settings", "{}", "--session-id", "0b0f4d3e-6b1f-4d7c-9a55-0d6f0f1c2a3b"],
        [("Choose the text style", "\r"), ("Select login method", "")]),
    "codex": Client(
        "Codex", "codex", "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
        "curl -fsSL https://chatgpt.com/codex/install.sh | sh -s -- --release {version}",
        ["", "exec", "resume", "app-server", "features list"], "unexpected argument '--{}'",
        ["-c", "check_for_update_on_startup=false", "-c", "notice.hide_rate_limit_model_nudge=true", "-c",
         'developer_instructions="Words"', "-c", 'model_reasoning_effort="xhigh"', "-c", 'sandbox_mode="workspace-write"',
         "--ask-for-approval", "on-request", "-c", 'approvals_reviewer="auto_review"'],
        [("Sign in with ChatGPT", "")]),
    "agy": Client(
        "Antigravity", "antigravity|agy|gemini", "curl -fsSL https://antigravity.google/cli/install.sh | bash",
        f"mkdir -p ~/.local/bin && curl -fsSL {AGY} | tar -xzO antigravity >~/.local/bin/agy && chmod +x ~/.local/bin/agy",
        ["", "models", "login"], r"flags provided but not defined:.* -{}(?![\w-])",
        ["--effort", "high", "--mode", "auto", "--add-dir", "."],
        [("Select login method", "")]),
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
            "check": {what: [] for what in ("the older version", "the words", "the refusal", "the first start", "everything")}}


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
            "CODEX_NON_INTERACTIVE": "1", "DISABLE_AUTOUPDATER": "1", "AGY_CLI_DISABLE_AUTO_UPDATE": "true"}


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


def asks(home, key, limit=25):
    """The questions that a first start with Vapor's own options shows."""
    client, seen = CLIENTS[key], []
    pid, terminal = pty.fork()
    if pid == 0:
        os.chdir(home)
        os.execve(program(home, key), [key, *client.start], surroundings(home))
    fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
    screen, until = Screen(120, 40), time.monotonic() + limit
    text = codecs.getincrementaldecoder("utf-8")("replace")
    try:
        while time.monotonic() < until and len(seen) < len(client.questions):
            if not select.select([terminal], [], [], 0.5)[0]:
                continue
            data = os.read(terminal, 65536)
            if not data:
                break
            # Codex waits for the answers of a terminal.
            for question, answer in ((b"\x1b[6n", b"\x1b[1;1R"), (b"\x1b[c", b"\x1b[?62;22c")):
                os.write(terminal, answer * data.count(question))
            screen.feed(text.decode(data))
            words, answer = client.questions[len(seen)]
            if words in re.sub(r"\s+", " ", screen.text()):
                seen.append(words)
                os.write(terminal, answer.encode())
    except OSError:
        pass  # It ended.
    finally:
        try:
            os.killpg(pid, signal.SIGKILL)
        except OSError:
            pass
        os.close(terminal)
        os.waitpid(pid, 0)
    return seen


# --- What the newest version lacks

def compare(key, folder, last):
    """What the version in clients.json has, and the newest one doesn't."""
    client, need = CLIENTS[key], ours(key)
    old, new = folder / key / "last", folder / key / "newest"
    version = install(new, key, client.newest)
    found = {"version": version, "gone": [] if version else [("install", "")]}
    if key == "agy":
        # A given version of it can only be fetched with its build number.
        found["build"] = (re.search(rf"/{re.escape(version)}-(\d+)/", run(new, "curl", "-fsS", AGY_NEWEST)[1]) or ["", ""])[1]
    # Also when both are the same version: then this check has to find nothing, and so it shows every day that it works.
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
    if not any(lacks.values()):
        return 0
    # Without the versions, so that a newer one that lacks the same isn't told again.
    told = sorted((key, *what) for key, where in lacks.items() for what in where)
    mark = f"<!-- {hashlib.sha256(json.dumps(told).encode()).hexdigest()} -->"
    text = f"{text}\n\n[scripts/check-clients.py](../blob/main/scripts/check-clients.py) says how this is found.\n\n{mark}\n"

    def gh(*command, text=None):
        return subprocess.run(["gh", "issue", *command], input=text, stdout=subprocess.PIPE, text=True, check=True).stdout
    if os.environ.get("TELL"):
        issues = json.loads(gh("list", "--app", "github-actions", "--state", "open", "--limit", "100", "--json", "number,title,body,comments"))
        issue = next((issue for issue in issues if issue["title"] == TITLE), None)
        if not issue:
            print(gh("create", "--title", TITLE, "--body-file", "-", text=text))
        elif not any(mark in body for body in [issue["body"], *(c["body"] for c in issue["comments"] if c["author"]["login"] == "github-actions")]):
            print(gh("comment", str(issue["number"]), "--body-file", "-", text=text))
        else:
            print(f"Issue {issue['number']} says it already.")
    return 1


if __name__ == "__main__":
    if sys.argv[1:2] == ["look"] and len(sys.argv) == 3:
        sys.exit(look(sys.argv[2]))
    if sys.argv[1:2] == ["tell"] and len(sys.argv) > 2:
        sys.exit(tell(sys.argv[2:]))
    sys.exit(__doc__[__doc__.index("Usage:"):])
