#!/usr/bin/env python3
"""Temporary: how the clients ask about a folder that belongs to a repository. Prints made-up folders, our own sentences, and shapes."""
import codecs, fcntl, importlib.util, json, os, pathlib, pty, re, select, shutil, signal, struct, subprocess, sys, termios, time

spec = importlib.util.spec_from_file_location("check", pathlib.Path(__file__).resolve().with_name("check-clients.py"))
check = sys.modules["check"] = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)

KNOWN = """Accessing workspace:
Quick safety check: Is this a project you created or one you trust?
Trust this folder?
Trust this repository?
Trust this repository and your home folder?
Trust every worktree listed in this folder, now or later?
Files here can run code without asking.
Yes, I trust this repository and my home folder
Yes, I trust this folder and its repository
Yes, I trust this repository
Yes, I trust this folder
Yes, trust every listed worktree
No, exit
No, continue without trusting the repository
No, continue without its permissions
Yes lets it pre-approve tools, add folders and run header commands.
Until you trust it, Claude Code asks each time it reads from git.
An earlier Yes doesn't cover it.
Opened from
This is your home folder, so Yes lasts for this session only.
This folder is part of the repository at:
Claude Code'll be able to read, edit, and execute files here.
Security guide
Enter to confirm · Esc to cancel
Choose the text style
Select login method
Not logged in
Welcome back
Welcome to Claude Code
? for shortcuts
Folder access
Trust this folder? Codex can read, edit, and run files here, subject to your permission settings.
Folder settings can run code automatically, even without a model request.
Continue only if you trust these files.
Your trust decision will be saved.
Note: You're in a subdirectory of a Git project. Trusting will apply to the repository root:
Trust and continue
enter continue · esc quit
Sign in with ChatGPT
Do you trust the contents of this project?
Antigravity CLI requires permission to read, edit, and execute files here.
Select login method:
Welcome to the Antigravity CLI. You are currently not signed in.
Signing in...""".splitlines()
squeeze = lambda text: re.sub(r"\s+", "", text.replace("’", "'"))
MARK = re.compile(r"^(\s*)([❯›>]\s)?(\s*)")


def says(row, folders):
    """A row of a made-up folder as it is, a row of a sentence above as it is, and the shape of anything else."""
    text = row.replace("\u2019", "'").strip()
    if not text:
        return None
    if not set(text) - {"\u2500", " "}:
        return f"a rule of {len(text)} from column {len(row) - len(row.lstrip())}"
    bare = squeeze(re.sub(r"^[\s\u2502]*(Opened from)?", "", MARK.sub("", row)))
    ours = [squeeze(sentence) for sentence in KNOWN] + [squeeze(str(folder)) for folder in folders]
    if any(bare in one for one in ours):
        return f"{len(row.rstrip()):3} {row.rstrip()!r}"
    start = len(row) - len(row.lstrip())
    for sentence in sorted(KNOWN, key=len, reverse=True):
        at = text.find(sentence)
        if at >= 0:
            shape = lambda part: re.sub(r"[0-9]", "0", re.sub(r"[^\W\d_]", "a", part))
            return f"{len(row.rstrip()):3} from {start}: {shape(text[:at])!r} + {sentence!r} + {shape(text[at + len(sentence):])!r}"
    return f"{len(row.rstrip()):3} from {start}: the shape " + repr(re.sub(r"[0-9]", "0", re.sub(r"[^\W\d_]", "a", text)))


def start(home, client, folder, environment, columns, options=(), answer=(), limit=25):
    """The screen once the client waits, after the keys in `answer`, one at a time."""
    pid, terminal = pty.fork()
    if pid == 0:
        os.chdir(folder)
        os.environ["PWD"] = str(folder)
        os.execve(check.program(home, client), [client, *options], check.surroundings(home) | environment | {"PWD": str(folder)})
    fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 45, columns, 0, 0))
    shown, until, quiet = check.Screen(columns, 45), time.monotonic() + limit, time.monotonic()
    text, answer, first = codecs.getincrementaldecoder("utf-8")("replace"), list(answer), None
    try:
        while time.monotonic() < until:
            if select.select([terminal], [], [], 0.2)[0]:
                data = os.read(terminal, 65536)
                if not data:
                    break
                shown.feed(text.decode(data))
                quiet = time.monotonic()
                continue
            waits = any(word in squeeze("".join(shown.lines())) for word in ("Esctocancel", "escquit", "Entertoconfirm", "forshortcuts"))
            if time.monotonic() - quiet > (1.5 if waits else 6):
                first = first or list(shown.lines())
                if not answer:
                    break
                os.write(terminal, answer.pop(0))
                quiet = time.monotonic()
    except OSError:
        pass
    finally:
        try:
            os.killpg(pid, signal.SIGKILL)
        except OSError:
            pass
        os.close(terminal)
        os.waitpid(pid, 0)
    return first or list(shown.lines())


def show(title, rows, folders):
    print(f"\n== {title}", flush=True)
    for number, row in enumerate(rows):
        if said := says(row if isinstance(row, str) else "".join(row), folders):
            print(f"{number:3} {said}", flush=True)


def git(folder, *words):
    subprocess.run(["git", "-c", "user.name=somebody", "-c", "user.email=somebody@example.com", "-c", "protocol.file.allow=always", "-C", str(folder), *words],
                   check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def places(work):
    """Made-up folders of each kind."""
    work.mkdir(parents=True)
    all = {"plain": work / "plain", "repository": work / "repository"}
    for folder in all.values():
        folder.mkdir()
    main = all["repository"]
    git(main, "init", "-q")
    git(main, "commit", "-q", "--allow-empty", "-m", "x")
    all["subfolder"] = main / "sub/folder"
    all["worktree"] = work / "worktree"
    all["worktree inside"] = main / ".claude/worktrees/inside"
    all["worktree beside"] = main / "trees/beside"
    for name in ("worktree", "worktree inside", "worktree beside"):
        git(main, "worktree", "add", "-q", str(all[name]))
    all["subfolder of a worktree"] = all["worktree"] / "sub/folder"
    all["of a bare one"] = work / "of-bare"
    git(work, "clone", "-q", "--bare", str(main), str(work / "bare.git"))
    git(work / "bare.git", "worktree", "add", "-q", str(all["of a bare one"]))
    hidden = work / "hidden"
    hidden.mkdir()
    git(work, "clone", "-q", "--bare", str(main), str(hidden / ".bare"))
    (hidden / ".git").write_text("gitdir: ./.bare\n")
    all["of a hidden bare one"] = hidden / "tree"
    git(hidden, "worktree", "add", "-q", str(all["of a hidden bare one"]))
    outer = work / "outer"
    outer.mkdir()
    git(outer, "init", "-q")
    git(outer, "submodule", "add", "-q", str(main), "module")
    all["submodule"] = outer / "module"
    (work / "link").symlink_to(main)
    all["through a link"] = work / "link/sub/folder"
    long = work / "a folder with a rather long name and spaces/and-another-one-without-any-of-them-at-all"
    long.mkdir(parents=True)
    git(long, "init", "-q")
    git(long, "commit", "-q", "--allow-empty", "-m", "x")
    all["long subfolder"] = long / "sub/folder"
    all["long worktree"] = work / "a worktree whose name is long enough to need more than one row of a pane/and-its-last-part"
    git(long, "worktree", "add", "-q", str(all["long worktree"]))
    for name in ("subfolder", "subfolder of a worktree", "through a link", "long subfolder"):
        all[name].mkdir(parents=True, exist_ok=True)
    return all


def more_places(work, home):
    """What the first measurement left open."""
    all = places(work)
    all["long plain"] = work / "a plain folder that has a rather long name with spaces and no repository/above-it-or-inside-it-anywhere"
    all["one long word"] = work / ("one-word-that-is-longer-than-a-narrow-pane-and-has-no-space-" * 2)[:-1]
    all["subfolder of a submodule"] = all["submodule"] / "sub/folder"
    all["project at home"] = home / "project"
    all["subfolder at home"] = home / "project/sub"
    for name in ("long plain", "one long word", "subfolder of a submodule", "subfolder at home"):
        all[name].mkdir(parents=True, exist_ok=True)
    git(home / "project", "init", "-q")
    git(home / "project", "commit", "-q", "--allow-empty", "-m", "x")
    (work / "tree-link").symlink_to(all["worktree"])
    all["worktree through a link"] = work / "tree-link"
    all["subfolder of a worktree through a link"] = work / "tree-link/sub/folder"
    all["worktree at home"] = home / "tree"
    git(home / "project", "worktree", "add", "-q", str(all["worktree at home"]))
    all["edge"] = work / "edges"
    all["edge"].mkdir()
    for size in range(32, 44):
        name = f"edge {size}"
        one = all["edge"] / ("e" * 3)
        all[name] = pathlib.Path(str(one) + "x" * (size - len(str(one)) - 5) + " tail")
        all[name].mkdir(exist_ok=True)
    return all


root = pathlib.Path(sys.argv[1]).resolve()
root.mkdir(parents=True, exist_ok=True)
what = sys.argv[2]
if what == "claude":
    for version in sys.argv[3:]:
        home = root / version / "home"
        got = check.install(home, "claude", check.CLIENTS["claude"].given.format(version=version))
        print(f"\n######## Claude Code {got or 'none'}", flush=True)
        work = root / version / "w"
        folders = places(work)
        names = [*folders.values(), work, home, *(folder.parent for folder in folders.values()), work / "bare.git", work / "hidden", work / "hidden/.bare", work / "outer"]
        calm = {"hasCompletedOnboarding": True, "theme": "dark", "numStartups": 5, "lastOnboardingVersion": got}
        quiet = {"CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"}
        record = home / ".claude.json"

        def ask(title, name, columns=100, answer=(), projects=None):
            record.write_text(json.dumps(calm | ({"projects": {str(path): {"hasTrustDialogAccepted": True} for path in projects}} if projects else {})))
            show(f"{title}: {name}, {columns} columns", start(home, "claude", folders[name], quiet, columns, answer=answer), names)
            if answer or projects:
                held = json.loads(record.read_text()).get("projects", {})
                print("    trusted afterwards:", [path.replace(str(work), "W") for path, one in held.items() if one.get("hasTrustDialogAccepted")],
                      "known:", [path.replace(str(work), "W") for path in held])

        few = version not in ("2.1.351", "2.1.357")
        for name in (("subfolder", "worktree") if few else folders):
            if not name.startswith("long"):
                ask("asks", name)
        if few:
            continue
        for columns in (100, 80, 60, 40, 30):
            for name in ("long subfolder", "long worktree"):
                ask("narrow", name, columns)
        down, enter = b"\x1b[B", b"\r"
        for name in ("plain", "subfolder", "worktree", "subfolder of a worktree", "of a bare one", "of a hidden bare one", "submodule", "through a link"):
            ask("Yes", name, answer=(down, enter))
        main, tree = folders["repository"], folders["worktree"]
        for title, name, trusted in (("the main repository is trusted", "worktree", [main]), ("the main repository is trusted", "subfolder", [main]),
                                     ("only the worktree is trusted", "worktree", [tree]), ("only the subfolder is trusted", "subfolder", [folders["subfolder"]]),
                                     ("the folder above all is trusted", "worktree", [work]), ("the folder above all is trusted", "subfolder", [work]),
                                     ("the folder above all is trusted", "plain", [work]), ("another worktree is trusted", "worktree", [folders["worktree inside"]]),
                                     ("the folder of a hidden bare one is trusted", "of a hidden bare one", [work / "hidden"])):
            ask(title, name, projects=trusted)
elif what == "claude-more":
    version = sys.argv[3]
    home = root / version / "home"
    got = check.install(home, "claude", check.CLIENTS["claude"].given.format(version=version))
    print(f"\n######## Claude Code {got or 'none'}", flush=True)
    work = root / version / "w"
    folders = more_places(work, home)
    names = [*folders.values(), work, home, *(folder.parent for folder in folders.values()), work / "bare.git", work / "hidden", work / "hidden/.bare", work / "outer"]
    calm = {"hasCompletedOnboarding": True, "theme": "dark", "numStartups": 5, "lastOnboardingVersion": got}
    quiet = {"CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"}

    def ask(name, columns=100):
        (home / ".claude.json").write_text(json.dumps(calm))
        show(f"{name}, {columns} columns", start(home, "claude", folders[name], quiet, columns), names)

    for name in ("subfolder of a submodule", "project at home", "subfolder at home", "worktree at home", "worktree through a link", "subfolder of a worktree through a link"):
        ask(name)
    for columns in (120, 100, 80, 60, 40, 30, 20):
        for name in ("long plain", "one long word", "long subfolder", "long worktree"):
            ask(name, columns)
    # Around the width at which a row begins to wrap.
    for size in range(32, 44):
        ask(f"edge {size}", 40)
elif what == "codex":
    home = root / "home"
    got = check.install(home, "codex", check.CLIENTS["codex"].newest)
    print(f"\n######## Codex {got or 'none'}", flush=True)
    work = root / "w"
    folders = places(work)
    names = [*folders.values(), work, home, *(folder.parent for folder in folders.values())]
    own = home / ".codex"
    own.mkdir(exist_ok=True)
    for title, trusted, columns in (("asks", [], 100), ("the main repository is trusted", [folders["repository"]], 100), ("only the worktree is trusted", [folders["worktree"]], 100),
                                    ("narrow", [], 60)):
        for name in ("plain", "subfolder", "worktree", "subfolder of a worktree", "of a hidden bare one", "through a link", "long worktree"):
            (own / "auth.json").write_text(json.dumps({"OPENAI_API_KEY": "sk-made-up-" + "x" * 40}))
            (own / "config.toml").write_text("".join(f'[projects."{path}"]\ntrust_level = "trusted"\n' for path in trusted))
            show(f"{title}: {name}, {columns} columns", start(home, "codex", folders[name], {}, columns), names)
elif what == "agy":
    home = root / "home"
    got = check.install(home, "agy", check.CLIENTS["agy"].newest)
    print(f"\n######## Antigravity {got or 'none'}", flush=True)
    work = root / "w"
    folders = places(work)
    names = [*folders.values(), work, home, *(folder.parent for folder in folders.values())]
    for name in ("plain", "subfolder", "worktree"):
        show(f"asks: {name}, 100 columns", start(home, "agy", folders[name], {}, 100), names)
    print("files it made:", sorted(str(path.relative_to(home)) for path in home.rglob("*") if path.is_file() and "bin/" not in str(path))[:60])
