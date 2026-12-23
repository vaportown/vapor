#!/usr/bin/env python3
"""Temporary: how Claude Code asks about a folder that it doesn't know. Prints which of the sentences below stand in which row."""
import codecs, fcntl, importlib.util, json, os, pathlib, pty, re, select, signal, struct, subprocess, sys, termios, time

spec = importlib.util.spec_from_file_location("check", pathlib.Path(__file__).resolve().with_name("check-clients.py"))
check = sys.modules["check"] = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)

KNOWN = """Accessing workspace:
Quick safety check: Is this a project you created or one you trust?
Quick safety check:
Trust this folder?
Trust this repository?
Trust this repository and your home folder?
Trust every worktree listed in this folder, now or later?
Files here can run code without asking.
Yes, I trust this repository and my home folder
Yes, I trust this folder and its repository
Yes, I trust this repository
Yes, I trust this folder
Yes, trust this repository
Yes, trust it and apply them
Yes, trust every listed worktree
No, exit
No, continue without this folder's plugins and agent hooks
No, continue without trusting the repository
No, continue without its permissions
Yes lets it pre-approve tools, add folders and run header commands.
Until you trust it, Claude Code asks each time it reads from git.
Project settings come from
Opened from
This is your home folder, so Yes lasts for this session only.
This is your home directory, so trust lasts for this run only and is not saved.
Trusting it trusts that whole repository, including its other worktrees and subdirectories.
This folder is part of the repository at
This directory is part of the repository at
in a worktree of:
Claude Code'll be able to read, edit, and execute files here.
Claude Code can read, edit, and run files here.
Its settings, hooks, and git config can run commands.
A Yes is saved for later sessions.
Security guide
Enter to confirm
Esc to cancel
Esc to exit
Choose the text style
Select login method
Not logged in
Do you want to use this API key?
Detected a custom API key in your environment
Welcome back
Welcome to Claude Code
? for shortcuts""".splitlines()


def says(row, folders):
    """A row in our own words: the sentences above that it holds, and the number of its other characters."""
    text = re.sub(r"\s+", " ", row.replace("’", "'")).strip()
    if not text:
        return None
    if len(set(text) - {"─", " "}) == 0:
        return "a rule"
    mark = "❯ " if text.startswith("❯") else ""
    text = text.removeprefix("❯").strip()
    for name, folder in folders.items():
        text = text.replace(folder, f"\0{name}\0")
    held = []
    for sentence in sorted(KNOWN, key=len, reverse=True):
        at = text.lower().find(sentence.lower())
        if at >= 0:
            held.append((at, f'"{sentence}"'))
            text = text[:at] + "\1" * len(sentence) + text[at + len(sentence):]
    for m in re.finditer("\0([a-z ]+)\0", text):
        held.append((m.start(), f"<{m[1]}>"))
    rest = len(re.sub("\0[a-z ]+\0|\1|\\s", "", text))
    return mark + " ".join(what for _, what in sorted(held)) + (f" and {rest} other characters" if rest else "")


def screen(home, folder, environment, columns=100, limit=20):
    pid, terminal = pty.fork()
    if pid == 0:
        os.chdir(folder)
        os.execve(check.program(home, "claude"), ["claude", "--model", "opus"], check.surroundings(home) | environment)
    fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 45, columns, 0, 0))
    shown, until, quiet = check.Screen(columns, 45), time.monotonic() + limit, time.monotonic()
    text = codecs.getincrementaldecoder("utf-8")("replace")
    try:
        while time.monotonic() < until and time.monotonic() - quiet < 6:
            if select.select([terminal], [], [], 0.5)[0]:
                data = os.read(terminal, 65536)
                if not data:
                    break
                shown.feed(text.decode(data))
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
    return shown.lines()


root = pathlib.Path(sys.argv[1]).resolve()
versions = sys.argv[2:]
for version in versions:
    home = root / version / "home"
    got = check.install(home, "claude", check.CLIENTS["claude"].given.format(version=version) if version != "newest" else check.CLIENTS["claude"].newest)
    print(f"\n######## Claude Code {got or 'none'}", flush=True)
    work = root / version / "work"
    folders = {"plain": work / "plain", "repository": work / "repository", "subfolder": work / "repository/sub/folder", "worktree": work / "worktree",
               "home": home}
    for name in ("plain", "repository", "subfolder"):
        folders[name].mkdir(parents=True, exist_ok=True)
    git = ["git", "-c", "user.name=somebody", "-c", "user.email=somebody@example.com", "-C", str(folders["repository"])]
    for command in (["init", "-q"], ["commit", "-q", "--allow-empty", "-m", "x"], ["worktree", "add", "-q", str(folders["worktree"])]):
        subprocess.run([*git, *command], check=True)
    names = {name: str(path) for name, path in sorted(folders.items(), key=lambda one: -len(str(one[1])))}
    key = "sk-ant-api03-" + "made-up-" * 10 + "AA"
    for kind, more, environment in (("no sign-in", {}, {}), ("a made-up key", {"customApiKeyResponses": {"approved": [key[-20:]], "rejected": []}}, {"ANTHROPIC_API_KEY": key})):
        for name in ("plain", "repository", "subfolder", "worktree", "home"):
            settings = {"hasCompletedOnboarding": True, "theme": "dark", "numStartups": 5, "lastOnboardingVersion": got, **more}
            (home / ".claude.json").write_text(json.dumps(settings))
            rows = screen(home, folders[name], environment | {"CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"})
            print(f"\n== {kind}, {name}", flush=True)
            for number, row in enumerate(rows):
                if said := says(row if isinstance(row, str) else "".join(row), names):
                    print(f"{number:3} {len(row) - len(row.lstrip()):2} {said}", flush=True)
