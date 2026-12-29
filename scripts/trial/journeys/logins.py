# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""Whose instructions and tools a session has on each of the person's logins."""
import json

from home import Miss, comes, until
from journeys import journey
from journeys.by_hand import tab, types
from journeys.limits import WORK, moved

RULES, WORK_RULES = "Never push to main.", "Rules of another job."


def two(home, ask=False):
    """A login with instructions, a skill, and a server, whose week ends first, and one with other instructions and a note."""
    ana = home.login("claude", week_resets=30)
    ben = home.login("claude", "ben@example.com", ".claude-ben", week_resets=100)
    note = "projects/-other/memory/MEMORY.md"
    for file, text in ((ana / "CLAUDE.md", RULES), (ana / "skills/review/SKILL.md", "Read it twice."), (ben / "CLAUDE.md", WORK_RULES), (ben / note, "Plan.")):
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)
    # The stand-in reports the same first login with and without CLAUDE_CONFIG_DIR.
    settings = home.root / ".claude.json"
    first = {**json.loads(settings.read_text()), "mcpServers": {"notes": {"command": "notes"}}}
    for folder in (home.root, ana):
        (folder / ".claude.json").write_text(json.dumps(first))
    home.begin()
    if ask:
        home.act(do="set", to={"approve-permissions": False}, confirm=True)
    home.vapor("harness", "add", "--provider", "claude", "--config-dir", str(ben), "--email", "ben@example.com")
    home.plan(**WORK)
    return ana, ben, note


def reads(me, words):
    """The words can go on in the next row, also in the right half of a wide screen."""
    def there():
        rows = me.rows()
        halves = (" ".join(" ".join(row[at:] for row in rows).split()) for at in (0, 54))
        return any(words in half for half in halves)
    until(there, f"no “{words}” on the screen")


def keep_separate(me):
    # The first reading changes this login's buttons, and Vapor ignores a tap on a button that has just changed.
    me.home.wait_for_logins(2)
    me.misses("not read")
    me.tap(" ben ", row=-1)
    me.tap("Keep separate…")
    reads(me, "Shared guidance and automatic switches stop here")
    me.picture("separate")
    me.tap("Keep separate", row=-1)


@journey("usage.same-files", "field.project", "limit.switch", limit=200)
def shared(home):
    """A session that moves finds the rules, skills, servers, and memory of the first login. Kept separate, the other login has its own back."""
    ana, ben, note = two(home, ask=True)
    me = home.screen()
    me.sees("has its own instructions", within=60)
    me.tap("Show actions")  # The question is long, so its answers wait for one more tap.
    me.sees("Use them Keep Later")
    me.picture("asks")
    home.check((ben / "CLAUDE.md").read_text() == WORK_RULES, "the instructions changed before the person said so")
    me.tap(" Use them ")  # The explanation quotes the label and the footer repeats it.
    until(lambda: (ben / "skills/review/SKILL.md").exists(), "the other login doesn't get the first one's skill")
    home.check((ben / "CLAUDE.md").read_text() == RULES, "the other login has other instructions")
    home.check((ben / "before-sharing/CLAUDE.md").read_text() == WORK_RULES, "its own instructions aren't kept")
    home.check((ana / note).read_text() == "Plan.", "the first login doesn't have the other one's note")

    home.start_session("Fix the upload", "opus")
    first = home.client("Fix the upload")
    me.tap("Fix the upload")
    new = moved(home, first, "claude")
    home.check("ben" in str(new["login"]), f"it went on with {new['login']}")
    words = new["args"]
    servers = [word for word in words if word.startswith("--mcp-config=")]
    expected = [f"--mcp-config={folder / '.claude.json'}" for folder in (home.root, ana)]
    home.check(len(servers) == 1 and servers[0] in expected, "the other login didn't get the first login's servers")
    memory = json.loads(words[words.index("--settings") + 1]).get("autoMemoryDirectory", "")
    home.check(memory.startswith(f"{ana}/projects/"), f"its memory is in “{memory}”")

    # The login stops getting shared preferences even while the session keeps its linked files.
    home.vapor("guidance", "set", "report.checks", "0", "claude", "List skipped checks.")
    preview = ("guidance", "--for", new["account"])
    home.check("List skipped checks." in home.vapor(*preview), "the shared login missed a preference")
    keep_separate(me)
    reads(me, "its own instructions and tools once no session runs here")
    home.check("Shared guidance is off" in home.vapor(*preview), "the separate login can read a preference")
    home.check(json.loads(home.vapor(*preview, "--json")) == [], "a separate login received a topic")
    home.check("List skipped checks." in home.vapor("guidance", "--for", first["account"]), "the other login lost the topic")
    home.check((ben / "CLAUDE.md").read_text() == RULES, "the instructions changed under a running session")
    home.tell(new["pid"], "steps", steps=[["end", 0]])
    until(lambda: (ben / "CLAUDE.md").read_text() == WORK_RULES, "the login doesn't get its own instructions back")
    me.picture("after")


@journey("usage.same-files", "limit.wait", limit=150)
def separate(home):
    """No session moves to a login that is kept separate, although it has room. One starts there when the shell names its folder."""
    _, ben, _ = two(home)
    until(lambda: (ben / "CLAUDE.md").is_symlink(), "the default setup didn't share instructions automatically")
    home.check((ben / "before-sharing/CLAUDE.md").read_text() == WORK_RULES, "automatic setup lost the original file")
    me = home.screen()
    keep_separate(me)
    reads(me, "Shared guidance is off")
    me.key("esc")
    me.misses("Shared guidance is off")
    home.start_session("Fix the upload", "opus")
    first = home.client("Fix the upload")
    home.check("ana" in str(first["login"]), f"it started with {first['login']}")
    me.sees("Fix the upload", "limit", within=40)
    home.check(not comes(lambda: any(c["pid"] != first["pid"] for c in home.clients()), 8), "it left for a login that is kept separate")
    me.picture("waits")
    tab(home, "Mine")
    types(home, f"CLAUDE_CONFIG_DIR={ben} vapor claude 'Name the page'")
    home.check("ben" in str(home.client("Name the page")["login"]), "it didn't start with the login that the shell names")


@journey("limit.wait", "usage.login", limit=230, new=True)
def per_token(home):
    """No session starts on a login that is billed per token, or moves there, before the person names it: on its page, or by its folder in a
    terminal."""
    home.login("codex")
    ben = home.login("codex", "ben@example.com", ".codex-ben", per_token=True)
    home.begin()
    home.vapor("harness", "add", "--provider", "codex", "--config-dir", str(ben), "--email", "ben@example.com")
    home.plan(**{"Fix the upload": [["work", 2], ["limit", "week"]], "Name the page": [["work", 900]], "Weigh the parcels": [["work", 900]]})

    def known():
        rows = json.loads(home.ask("/v1/snapshot"))["accounts"]
        return len(rows) == 2 and all("@" in row["label"] and (row.get("usage") or {}).get("observed_at_secs") for row in rows)
    until(known, "Vapor doesn't read Codex's logins", 100)
    me = home.screen()
    home.start_session("Fix the upload", "astra")
    first = home.client("Fix the upload")
    home.check("ana" in str(first["login"]), f"it started with {first['login']}")
    me.sees("Fix the upload", "limit", within=40)
    home.check(not comes(lambda: any("ben" in str(c["login"]) for c in home.clients()), 8), "it left for a login that is billed per token")
    me.picture("waits")
    try:
        home.start_session("Draw the map", "astra")
        said = "nothing, and it starts"
    except Miss as refused:
        said = str(refused)
    home.check("ben" in said and "New session" in said, f"to a start that names no login, Vapor says: {said}")

    me.tap(" ben ", row=-1)
    reads(me, "each token can cost money")
    me.picture("page")
    me.tap("New session")
    me.type("Name the page")
    me.picture("prompt")
    me.key("enter")
    home.check("ben" in str(home.client("Name the page")["login"]), "it didn't start with the login on whose page the person chose it")
    tab(home, "Mine")
    types(home, f"CODEX_HOME={ben} vapor codex 'Weigh the parcels'")
    home.check("ben" in str(home.client("Weigh the parcels")["login"]), "it didn't start with the login that the shell names")
