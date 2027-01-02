# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT

"""A stand-in for `claude`, `codex`, `agy`, and `grok`. It draws the screens that Vapor recognizes, keeps the records that the real
clients keep, and never talks to anybody.

What it does with a prompt comes from ~/.trial/plan.json. The first key that the prompt contains gives a list of steps, and
without one it works for three seconds and says "Done.".
  ["work", seconds, "words"]  ["say", "words"]  ["wait"]  ["end", exit code]
  ["limit"], the five hours or with ["limit", "week"] the week are used up, or ["limit", "five", seconds until the reset]
  ["run", "command", "why", "output"]  ["ask", "question", ["a", "b"]]  ["shell", "command"]
  ["did", "read" | "search" | "ran" | "edit", …]  one step of its work, see `did`
  ["runs", "command", seconds]  a command that its turn waits for
  ["leaves", "command"]  a command that Codex or Antigravity leaves running beside the turn
  ["counts", "name", done, of]  how far Claude's workflow is, or the list that Antigravity keeps
  ["helpers", [["words", seconds], …], "command"]  Claude's agents in the background, and a shell that runs on
`Home.tell` replaces the steps while it runs.

Who is signed in and how much is used comes from trial.json in the login's own folder. There, `free` is when a free reset ends,
and `credits` is what Codex reports about paid credits."""
import base64, codecs, contextlib, datetime, fcntl, json, os, re, secrets, select, shlex, shutil, signal, socket, subprocess, sys, termios, textwrap, time, tty, uuid

NAME, ARGS = sys.argv[1], sys.argv[2:]
HOME = os.environ["HOME"]
X = f"{HOME}/.trial"
CFG = {"claude": os.environ.get("CLAUDE_CONFIG_DIR") or f"{HOME}/.claude",
       "codex": os.environ.get("CODEX_HOME") or f"{HOME}/.codex",
       "grok": os.environ.get("GROK_HOME") or f"{HOME}/.grok",
       "agy": f"{HOME}/.gemini/antigravity-cli"}[NAME]
VERSION = {"claude": "2.1.357 (Claude Code)", "codex": "codex-cli 0.179.0", "agy": "1.14.2",
           "grok": "grok 2.0.31 [unified]"}[NAME]
PROFILE = f"{CFG}/.claude.json" if os.environ.get("CLAUDE_CONFIG_DIR") else f"{HOME}/.claude.json"
# After an answer Claude Code writes into the empty editor what the person could ask next, in dim ink. The real one begins after the
# second or third answer. A letter in dim ink has a number far behind its own here, so that a row keeps its width.
SUGGESTS = NAME == "claude" and os.environ.get("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION") != "false"
DIM = 0xE0000
BORN = time.time()
CWD = os.getcwd()          # the folder may be deleted while it runs, as a worktree is after its merge


def note(what, **more):
    os.makedirs(f"{X}/logs", exist_ok=True)
    with open(f"{X}/logs/calls.jsonl", "a") as f:
        f.write(json.dumps({"at": round(time.time(), 3), "pid": os.getpid(), "client": NAME, "is": what, **more,
                            **({"cwd": CWD} if what == "called" else {})}) + "\n")


def read(path, other=None):
    try:
        return json.load(open(path))
    except (OSError, ValueError):
        return other


def save(what, path):
    """Whole or not at all: several clients of one login write the same file."""
    with open(f"{path}.{os.getpid()}", "w") as f:
        json.dump(what, f)
    os.replace(f.name, path)


@contextlib.contextmanager
def profile():
    """Claude's .claude.json, for one client after the other."""
    with open(f"{X}/profile.lock", "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        me = read(PROFILE, {})
        yield me
        save(me, PROFILE)


def alive(pid):
    try:
        os.kill(int(pid), 0)
        return True
    except OSError:
        return False


def repository():
    """The top of this checkout, and the root of the repository that it belongs to. They differ in a worktree."""
    git = shutil.which("git") and subprocess.run(["git", "-C", CWD, "rev-parse", "--path-format=absolute", "--show-toplevel", "--git-common-dir"],
                                                 capture_output=True, text=True)
    top, common = git.stdout.splitlines() if git and git.returncode == 0 else (CWD, f"{CWD}/.git")
    return top, os.path.dirname(common)


def folded(w, pad, *texts):
    """Paragraphs as wide as the pane, behind the same margin."""
    return [row for text in texts for row in textwrap.wrap(text, w - 2, initial_indent=pad, subsequent_indent=pad) or [""]]


def uuid7():
    """Codex's conversations begin with their time. Python has this only since 3.14."""
    n = int(time.time() * 1000) << 80 | 7 << 76 | secrets.randbits(12) << 64 | 2 << 62 | secrets.randbits(62)
    return uuid.UUID(int=n)


def coded(words):
    return base64.b64encode(words.encode()).decode()


LOGIN = read(f"{CFG}/trial.json") or {"signed_in": False}
note("called", args=ARGS)


def stamp(at=None):
    at = datetime.datetime.fromtimestamp(at or time.time(), datetime.timezone.utc)
    return at.strftime("%Y-%m-%dT%H:%M:%S.") + f"{at.microsecond // 1000:03}Z"


def opt(*names, default=None):
    for i, a in enumerate(ARGS):
        if a in names and i + 1 < len(ARGS):
            return ARGS[i + 1]
        for n in names:
            if a.startswith(n + "="):
                return a[len(n) + 1:]
    return default


# ---- What Vapor asks without a terminal ----

def out(o):
    print(json.dumps(o) if not isinstance(o, str) else o, flush=True)


MODELS = {
    "claude": {"default": "claude-opus-5-6", "fable": "claude-fable-5-2", "opus": "claude-opus-5-6[1m]", "sonnet": "claude-sonnet-5-6", **LOGIN.get("models", {})},
    "codex": LOGIN.get("offers", ["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.2-terra"]),
    "agy": ["gemini-4-carbon", "gemini-4-neon", "gemini-helium"],
}
EFFORT = next((a.split("=", 1)[1].strip(chr(34)) for a in sys.argv if a.startswith("model_reasoning_effort=")), "high")
LEVELS = {"claude": ["low", "medium", "high", "xhigh", "max"], "codex": ["low", "medium", "high", "xhigh", "max", "ultra"],
          "agy": ["low", "medium", "high", "xhigh"]}


# Claude Code writes both into its conversation: the level with each answer, and a row of its own when a turn starts with ultracode.
LEVEL = next((b for a, b in zip(sys.argv, sys.argv[1:]) if a == "--effort"), "medium")
ULTRACODE = any('"ultracode":true' in b.replace(" ", "") for a, b in zip(sys.argv, sys.argv[1:]) if a == "--settings")


def permissions():
    """What the options say about them: Claude's mode, or what Codex writes with each turn. Only a journey that sets `modes` is about that."""
    if NAME == "claude" or not read(f"{X}/modes.json", False):
        return opt("--permission-mode")
    named = dict(a.replace('"', "").split("=", 1) for flag, a in zip(ARGS, ARGS[1:]) if flag == "-c" and "=" in a)
    sandbox = named.get("sandbox_mode") or opt("--sandbox", "-s")
    profile = {"read-only": ":read-only", "workspace-write": ":workspace", "danger-full-access": ":danger-full-access"}.get(sandbox)
    return {"approval_policy": opt("--ask-for-approval", "-a", default="on-request"), "approvals_reviewer": named.get("approvals_reviewer", "user"),
            "active_permission_profile": {"id": profile}} if profile else None


def reset(key, other):
    at = int(LOGIN.get(key + "_resets") or BORN + other)
    return at if at > BORN else at + (18000 if key == "five" else 604800)


def used(key):
    """How much is used, in percent. Nothing is after a reset."""
    return LOGIN.get(key, 20) if LOGIN.get(key + "_resets", BORN + 1) > BORN else 0


def claude_words(at):
    d = datetime.datetime.fromtimestamp(at, datetime.timezone.utc)
    clock = d.strftime("%I:%M%p").lstrip("0").lower().replace(":00", "")
    return clock if at - BORN < 86400 / 2 else f"{d.strftime('%b')} {d.day} at {clock}"


def claude_usage():
    if not LOGIN.get("signed_in"):
        out({"type": "result", "subtype": "success", "is_error": True, "num_turns": 0, "result": "Not logged in · Please run /login"})
        return 1
    week = claude_words(reset("week", 300000))
    rows = ["You are currently using your subscription to power your Claude Code usage", "",
            f"Current session: {used('five')}% used · resets {claude_words(reset('five', 9000))} (UTC)",
            f"Current week (all models): {used('week')}% used · resets {week} (UTC)"]
    if "fable" in LOGIN:
        rows.append(f"Current week (Fable): {LOGIN['fable']}% used · resets {week} (UTC)")
    out({"type": "result", "subtype": "success", "is_error": False, "num_turns": 0, "total_cost_usd": 0, "duration_api_ms": 0, "modelUsage": {},
         "usage": {"input_tokens": 0, "output_tokens": 0}, "result": "\n".join(rows)})
    return 0


def claude_quiet():
    if ARGS[:2] == ["auth", "status"]:
        on = bool(LOGIN.get("signed_in"))
        out({"loggedIn": on, "authMethod": "claude.ai" if on else "none", "apiProvider": "firstParty", **({
            "email": LOGIN["email"], "orgId": LOGIN.get("org", "org-" + LOGIN["email"]), "orgName": LOGIN.get("name", "Ana"),
            **({"loginExpiresAt": LOGIN["expires"]} if "expires" in LOGIN else {}),
            "subscriptionType": LOGIN.get("plan", "max"), "planTier": LOGIN.get("tier", "max_20x"), "configDirectory": CFG} if on else {})})
        return 0 if on else 1
    if ARGS[:2] == ["auth", "login"]:
        if "expires" in LOGIN and "BROWSER" in os.environ:
            note("renewal")
            subprocess.run([os.environ["BROWSER"], "https://claude.ai/oauth/authorize"], check=True)
            while read(f"{CFG}/trial.json", {}).get("expires", LOGIN["expires"]) == LOGIN["expires"]:
                time.sleep(0.05)
            return 0
        return sign_in()
    if ARGS[:2] == ["auth", "logout"]:
        LOGIN["signed_in"] = False
        json.dump(LOGIN, open(f"{CFG}/trial.json", "w"))
        return 0
    if opt("-p") == "/usage" or ARGS[-1:] == ["/usage"]:
        return claude_usage()
    if opt("--input-format") == "stream-json" and opt("--max-turns") == "0":
        for line in sys.stdin:
            q = json.loads(line)
            if q.get("type") == "control_request":
                out({"type": "control_response", "response": {"subtype": "success", "request_id": q["request_id"], "response": {
                    "models": [{"value": v, "resolvedModel": m, "displayName": v.title(), "supportedEffortLevels": LEVELS["claude"]}
                               for v, m in MODELS["claude"].items()]}}})
                return 0
        return 0
    if opt("--input-format") == "stream-json":
        return streamed(read_schema(opt("--json-schema")))
    if "--print" in ARGS or "-p" in ARGS:
        return manager(sys.stdin.read() or opt("-p", "--print", default=""), read_schema(opt("--json-schema")))
    return None


def read_schema(text):
    try:
        return json.loads(text) if text.lstrip().startswith("{") else read(text, {})
    except (AttributeError, ValueError):
        return {}


def release(name):
    """What one of Claude's names for a model stands for."""
    return MODELS["claude"].get(name, name).replace("[1m]", "")


def chapter(last):
    turn = json.loads(last)
    title = LOGIN.get("chapter_title", f"Work on {turn['request']}")
    answer = {"turn_summary": f"Finished {turn['request']}", "chapter_title": title, "chapter_summary": turn["response"],
              "starts_chapter": turn["turn"] == 1, "finalized_chapter": None, "outcome": "done", "asks": []}
    answer.update(LOGIN.get("chapters", {}).get(str(turn["turn"]), {}))
    note("summary", answer=answer)
    return answer


def codex_summary(reply, params):
    """An ephemeral app-server turn reports its answer and token counts separately."""
    def event(method, **fields):
        out({"method": method, "params": {"threadId": params["threadId"], "turnId": "turn", **fields}})

    turn = {"id": "turn", "status": "inProgress", "items": []}
    out({**reply, "result": {"turn": turn}})
    event("turn/started", turn=turn)
    answer = chapter(params["input"][0]["text"].strip().rsplit("\n", 1)[-1])
    question = {"type": "userMessage", "id": "question"}
    message = {"type": "agentMessage", "id": "answer", "text": json.dumps(answer)}
    for item in (question, message):
        event("item/started", item={"type": item["type"], "id": item["id"]})
        event("item/completed", item=item)
    counts = dict(inputTokens=1200, cachedInputTokens=0, cacheWriteInputTokens=0, outputTokens=90, reasoningOutputTokens=0, totalTokens=1290)
    event("thread/tokenUsage/updated", tokenUsage={"last": counts, "total": counts})
    event("turn/completed", turn={**turn, "status": "completed", "items": [question, message]})


def codex_server():
    model = None
    for line in sys.stdin:
        try:
            q = json.loads(line)
        except ValueError:
            continue
        way, i = q.get("method"), q.get("id")
        if i is None:
            continue
        a = {"jsonrpc": "2.0", "id": i}
        params = q.get("params", {})
        if way == "initialize":
            a["result"] = {"userAgent": "codex_cli_rs/0.179.0"}
        elif way == "config/read" and "--disable" in ARGS:
            disabled = {name: False for flag, name in zip(ARGS, ARGS[1:]) if flag == "--disable"}
            a["result"] = {"config": dict(model_provider="openai", forced_login_method="chatgpt", chatgpt_base_url="https://chatgpt.com/backend-api/",
                                          model_providers={}, history={"persistence": "none"}, web_search="disabled", notify=[], mcp_servers={},
                                          analytics={"enabled": False}, feedback={"enabled": False}, features=disabled,
                                          otel=dict(log_user_prompt=False, exporter="none", trace_exporter="none", metrics_exporter="none"))}
        elif way == "thread/start" and params.get("ephemeral") and params["model"].endswith("-terra"):
            model = params["model"]
            thread = dict(id="summary", ephemeral=True, modelProvider="openai", path=None)
            out({**a, "result": dict(thread=thread, cwd=CWD, model=model, modelProvider="openai", reasoningEffort="low",
                                     isolatedDynamicTools=params["isolatedDynamicTools"], approvalPolicy=params["approvalPolicy"],
                                     instructionSources=[], runtimeWorkspaceRoots=[], sandbox=dict(type="readOnly", networkAccess=False))})
            out({"method": "thread/started", "params": {"thread": thread}})
            continue
        elif way == "turn/start" and model and params["model"] == model and params["effort"] == "low":
            codex_summary(a, params)
            continue
        elif way == "account/read":
            a["result"] = {"account": {"type": "chatgpt", "email": LOGIN["email"], "accountId": LOGIN.get("id", "acct-" + LOGIN["email"]),
                                       "planType": LOGIN.get("plan", "pro")} if LOGIN.get("signed_in") else None, "requiresOpenaiAuth": True}
        elif way == "account/rateLimits/read" and not LOGIN.get("signed_in"):
            a["error"] = {"code": -32600, "message": "codex account authentication required to read rate limits"}
        elif way == "account/rateLimits/read":
            full = max(used("five"), used("week")) >= 100
            meter = {"limitId": "codex", "primary": {"usedPercent": used("five"), "resetsAt": reset("five", 9000), "windowDurationMins": 300},
                     "secondary": {"usedPercent": used("week"), "resetsAt": reset("week", 300000), "windowDurationMins": 10080},
                     "credits": LOGIN.get("credits") or {"hasCredits": False, "unlimited": False, "balance": "0"}, "planType": LOGIN.get("plan", "pro"),
                     "rateLimitReachedType": "rate_limit_reached" if full else None}
            if LOGIN.get("per_token"):  # It has no limits to tell. Nobody has recorded this answer.
                meter.update(primary=None, secondary=None)
            a["result"] = {"rateLimits": meter, "rateLimitsByLimitId": {"codex": meter}, "ordinaryUsageAllowed": not full,
                           "rateLimitReachedType": meter["rateLimitReachedType"]}
            if LOGIN.get("free"):
                credit = {"creditId": "free-week", "resetType": "codexRateLimits", "status": "available", "expiresAt": LOGIN["free"]}
                a["result"]["rateLimitResetCredits"] = {"availableCount": 1, "credits": [credit]}
        elif way == "account/rateLimitResetCredit/consume":
            note("reset claimed", login=LOGIN["email"])
            a["result"] = {"outcome": "reset" if LOGIN.get("free") else "noCredit"}
            if LOGIN.get("free"):  # Codex begins a new week. Claude keeps the end of the old one.
                now = int(time.time())
                LOGIN.update(free=None, five=0, five_resets=now + 18000, week=0, week_resets=now + 604800)
                save(LOGIN, f"{CFG}/trial.json")
        elif way == "model/list":
            a["result"] = {"data": [{"id": m, "model": m, "displayName": m, "hidden": False, "defaultReasoningEffort": "medium",
                                     "supportedReasoningEfforts": [{"reasoningEffort": e, "description": e} for e in LEVELS["codex"]]}
                                    for m in MODELS["codex"]], "nextCursor": None}
        else:
            note("unknown request", method=way)
            a["error"] = {"code": -32601, "message": f"unknown method {way}"}
        out(a)
    return 0


def codex_quiet():
    if "app-server" in ARGS:
        return codex_server()
    if ARGS[:2] == ["login", "status"]:
        on = bool(LOGIN.get("signed_in"))
        print("Logged in using ChatGPT" if on else "Not logged in", file=sys.stderr)
        return 0 if on else 1
    if ARGS[:1] == ["login"]:
        return sign_in()
    if "exec" in ARGS:
        return manager(sys.stdin.read(), read_schema(opt("--output-schema")))
    return None


def plan(prompt, fallback):
    plans = read(f"{X}/plan.json", {})
    return next((list(steps) for key, steps in plans.items() if key in prompt), fallback)


def question(prompt, choices=(), options=()):
    return ["vapor", "ask", prompt, *[arg for choice in choices for arg in ("--choice", choice)], *options]


def grok():
    """One Grok Build subscription, through the first request in the new pane."""
    if os.environ.get("GROK_DISABLE_API_KEY_AUTH") != "1":
        raise ValueError("A Grok subscription must leave API-key sign-in off")
    if ARGS == ["login"]:
        if os.environ.get("GROK_SIGN_IN_CHOOSER") != "1":
            raise ValueError("Choose the Grok or Cursor account in the client")
        return sign_in()
    signed_in = LOGIN["signed_in"]
    if ARGS == ["whoami", "--format", "json"]:
        out({"status": "authenticated" if signed_in else "unauthenticated", "isAuthenticated": signed_in, "email": LOGIN.get("email")})
    elif not signed_in:
        return 1
    elif ARGS in (["--model", model, "usage", "--json"] for model in ("grok-4.7", "grok-5-beta")):
        out({"status": "ok", "plan": "Pro", "period": "weekly", "usedPercent": used("week"), "resetsAt": stamp(reset("week", 604800)),
             "payAsYouGo": {"mode": LOGIN.get("extra", "disabled")}, "partialFailure": None})
    elif ARGS == ["models"]:
        print("Available models:")
        for model in LOGIN.get("offers", ["grok-4.7", "grok-4.6"]):
            print(f"  - {model}")
    elif "--" in ARGS and sys.stdin.isatty() and opt("--session-id") and os.environ.get("VAPOR_SESSION_ID"):
        prompt = " ".join(ARGS[ARGS.index("--") + 1:])
        steps = plan(prompt, [])
        note("prompt", prompt=prompt, conversation=opt("--session-id"), args=ARGS)
        model = opt("--model")
        if model not in LOGIN.get("offers", ["grok-4.7", "grok-4.6"]):
            raise ValueError("Grok started a model missing from this login")
        name = {"grok-5-beta": "Grok 5 Beta", "grok-4.7": "Grok 4.7"}[model]
        out(f"{name} received {prompt}")
        for what, *more in steps:
            if what == "ask":
                answer = subprocess.check_output(question(*more), stdin=subprocess.DEVNULL, text=True)
                note("program ended", text=answer)
            elif what == "say":
                out(more[0])
            else:
                raise ValueError(f"Grok Build doesn't implement {what}")
        sys.stdin.readline()
    else:
        return 2
    return 0


def agy_quiet():
    if ARGS[:1] == ["conversations"]:
        note("conversations")
        sys.exit(0)
    if ARGS[:1] == ["update"]:
        note("update")
        return 0
    if ARGS[:2] == ["login", "--status"]:
        on = bool(LOGIN.get("signed_in"))
        print(f"Signed in as {LOGIN['email']}" if on else "Not signed in")
        return 0 if on else 1
    if ARGS[:1] == ["models"]:
        if not LOGIN.get("signed_in"):
            print("Error: not signed in. Run agy to sign in.", file=sys.stderr)
            return 1
        print("Available models")
        for m in MODELS["agy"]:
            for e in LEVELS["agy"]:
                print(f"{m}-{e}\t{m.rsplit('-', 1)[1].title()} ({e.title()})")
        return 0
    if ARGS[:1] == ["usage"] or "/usage" in ARGS:
        def bucket(name, window, key, secs):
            return {"id": f"{name}-{window}", "window": window, "remaining_fraction": 1 - used(key) / 100,
                    "reset_time": stamp(reset(key, secs))}
        out({"conversation_id": "", "status": "SUCCESS", "command": {"name": "usage", "data": {"earned_reset_available": False, "groups": [
            {"name": n, "models": ms, "buckets": [bucket(b, "5h", "five", 9000), bucket(b, "weekly", "week", 300000)]}
            for n, ms, b in (("Gemini Models", ["Gemini 4 Carbon", "Gemini 4 Neon"], "gemini"), ("Claude and GPT models", ["Claude Sonnet 5"], "3p"))]}}})
        return 0
    if opt("--input-format") == "stream-json":
        return streamed({})
    if "--print" in ARGS or "-p" in ARGS:
        return manager(sys.stdin.read() or opt("-p", "--print", default=""), {})
    return None


def sign_in():
    """The person signs in on a web page. Here they press Enter."""
    print("Opening browser to sign in…\nIf the browser didn't open, visit: https://example.com/oauth/authorize?code=trial\n", flush=True)
    try:
        input("Paste code here if prompted > ")
    except (EOFError, KeyboardInterrupt):
        return 1
    # Who signs in next, one entry per sign-in: {"email": …, "five": 20}
    turns = read(f"{X}/sign-ins.json", [])
    person = turns.pop(0) if turns else {}
    json.dump(turns, open(f"{X}/sign-ins.json", "w"))
    os.makedirs(CFG, exist_ok=True)
    LOGIN.update({"email": "ana@example.com", **LOGIN, **person, "signed_in": True})
    json.dump(LOGIN, open(f"{CFG}/trial.json", "w"))
    if NAME == "claude":
        with profile() as me:
            me["oauthAccount"] = {"emailAddress": LOGIN["email"], "accountUuid": f"trial-{LOGIN['email']}"}
    print("Login successful.")
    return 0


def manager(prompt, schema):
    """One turn that Vapor asks for on the side: a review, a follow-up, or a mission's manager.
    `manager.json` says what a manager answers, one entry per turn, and `judge.json` what a judge allows."""
    note("manager turn", prompt=prompt[:300] + " … " + prompt[-6000:] if len(prompt) > 6400 else prompt, schema=schema)
    if "whether Vapor approves a coding agent" in prompt:
        # What a judge allows: {"when": words of the request, "decision": "approve", "rationale": …}. All else goes to the person.
        hit = next((t for t in read(f"{X}/judge.json", []) if t["when"] in prompt), {})
        answer = {"decision": hit.get("decision", "escalate"), "rationale": hit.get("rationale", "The person should decide this.")}
        time.sleep(1)
        note("judge answers", answer=answer)
    elif "whether Vapor follows up on a coding agent" in prompt:
        turns = read(f"{X}/follow-ups.json", [])
        hit = next((t for t in turns if t["when"] in prompt), None)
        # A brief reply like “Done.” leaves no next step and proves no completion.
        answer = hit["answer"] if hit else {"independent": "none", "blocked_on": "none", "complete": False,
                                             "request_quote": "", "answer_quote": "", "rationale": "No step remains in the reply."}
        time.sleep(2)
        note("follow-up answers", answer=answer)
    elif '"current_chapter":' in (last := prompt.strip().rsplit("\n", 1)[-1]):
        time.sleep(1)
        answer = chapter(last)
    else:
        time.sleep(1)
        turns = read(f"{X}/manager.json", [])
        hit = next((i for i, t in enumerate(turns) if t.get("when", "") in prompt), None)
        answer = {"status": "Nothing to do right now.", "next_check": 900, "actions": []} if hit is None else turns.pop(hit)
        answer.pop("when", None)
        json.dump(turns, open(f"{X}/manager.json", "w"))
        time.sleep(answer.pop("wait", 2))
        if isinstance(answer.get("next_check"), int):
            answer["next_check"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() + answer["next_check"]))
        note("manager answers", answer=answer)
    text = json.dumps(answer)
    if NAME == "claude":
        out({"type": "result", "subtype": "success", "is_error": False, "num_turns": 1, "result": text, "structured_output": answer,
             "total_cost_usd": 0.01, "usage": {"input_tokens": 1200, "output_tokens": 90, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0},
             "modelUsage": {release(opt("--model", default="default")): {"inputTokens": 1200, "outputTokens": 90, "costUSD": 0.01}}})
    elif NAME == "codex":
        out({"type": "thread.started", "thread_id": str(uuid.uuid4())})
        out({"type": "item.completed", "item": {"id": "item_0", "type": "agent_message", "text": text}})
        out({"type": "turn.completed", "usage": {"input_tokens": 1200, "cached_input_tokens": 0, "output_tokens": 90}})
    else:
        out({"event": "result", "status": "SUCCESS", "result": {"status": "SUCCESS", "response": text}})
    return 0


def streamed(schema):
    """`-p` with stream-json on standard input: the process waits for its question."""
    if NAME == "agy":
        out({"event": "init", "session_id": str(uuid.uuid4())})
    for line in sys.stdin:
        try:
            q = json.loads(line)
        except ValueError:
            continue
        if q.get("type") == "control_request":
            out({"type": "control_response", "response": {"subtype": "success", "request_id": q["request_id"], "response": {}}})
        elif q.get("message"):
            said = q["message"]["content"]
            return manager(said if isinstance(said, str) else "\n".join(c.get("text", "") for c in said), schema)
    return 0


# ---- The client in a terminal ----

class Client:
    def __init__(self):
        self.prompt, self.id, self.old = self.arguments()
        self.first, self.said, self.typed, self.steps = "", [], "", []
        self.state, self.since, self.words, self.until = "idle", time.time(), "", None
        self.menu, self.pointer, self.limited, self.child, self.question, self.title = None, 0, None, None, None, ""
        self.helpers, self.shell, self.held_back, self.whose, self.reports, self.reported = [], None, False, None, False, ""
        self.open, self.left, self.flows = None, 0, {}
        self.code, self.size = None, None
        self.hook, self.unheard, self.slow = None, [], 0
        self.refusal, self.closed, self.drawn = "", 0, (None, 0)
        self.late, self.pasted, self.stirs, self.wrote = None, [], 0, 0
        self.whole, self.marked, self.above, self.last, self.at, self.top, self.split = None, None, "", None, 0, 0, 0
        self.columns, self.moves, self.framed = [], True, False
        if NAME == "claude" and not self.old:
            self.title = read(f"{X}/title.json", "")  # As if the person had typed /rename.
        self.keys, self.decode = "", codecs.getincrementaldecoder("utf-8")("replace")
        self.effort, self.may = EFFORT, permissions()
        self.model = opt("--model", "-m", default={"claude": "opus", "codex": "gpt-6.3-astra", "agy": "gemini-4-carbon-medium"}[NAME])

    def arguments(self):
        """The prompt, the conversation's ID, and whether it goes on from before."""
        takes = {"--model", "-m", "--effort", "-c", "--settings", "--append-system-prompt", "--session-id", "--resume", "-r", "--permission-mode",
                 "--add-dir", "--conversation", "--prompt-interactive", "-i", "--mode", "-s", "--sandbox", "-a", "--ask-for-approval",
                 "--setting-sources", "--mcp-config", "--allowedTools", "--disallowedTools", "-C", "--cd", "--enable", "--disable"}
        rest, i = [], 0
        while i < len(ARGS):
            a = ARGS[i]
            if a == "--":
                rest += ARGS[i + 1:]
                break
            if a in takes:
                i += 2
                continue
            if not a.startswith("-"):
                rest.append(a)
            i += 1
        old = opt("--resume", "-r", "--conversation")
        if NAME == "codex" and rest[:1] == ["resume"]:
            old, rest = (rest[1:2] or [None])[0], rest[2:]
        prompt = opt("--prompt-interactive", "-i") or " ".join(rest)
        return prompt, old or opt("--session-id") or str(uuid7() if NAME == "codex" else uuid.uuid4()), bool(old)

    # The record of the conversation

    def record(self):
        if NAME == "claude":
            folder = f"{CFG}/projects/{re.sub('[^A-Za-z0-9-]', '-', CWD)}"
            return f"{folder}/{self.id}.jsonl"
        if NAME == "codex":
            if self.old:
                for top, _, files in os.walk(f"{CFG}/sessions"):
                    for f in files:
                        if self.id in f:
                            return f"{top}/{f}"
            d = datetime.datetime.fromtimestamp(BORN)
            return f"{CFG}/sessions/{d:%Y/%m/%d}/rollout-{d:%Y-%m-%dT%H-%M-%S}-{self.id}.jsonl"
        return f"{CFG}/brain/{self.id}/.system_generated/logs/transcript.jsonl"

    def write(self, who, text, final=True, limit=False, called=False):
        """`final` is false for words in the middle of a turn: a tool call and its result follow them."""
        if self.late is not None:
            return self.late.append((who, text, final, limit, called))
        path = self.record()
        new = not os.path.exists(path)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        rows = []
        if NAME == "claude":
            row = self.row(type=who)
            row["message"] = {"role": "user", "content": text} if who == "user" else {
                "id": "msg_" + uuid.uuid4().hex[:20], "type": "message", "role": "assistant", "model": release(self.model),
                "content": [{"type": "text", "text": text}], "stop_reason": "end_turn",
                "usage": {"input_tokens": 1200, "output_tokens": 180, "cache_read_input_tokens": 9000, "cache_creation_input_tokens": 0}}
            named = [{"type": "custom-title", "customTitle": self.title, "sessionId": self.id}] if self.title else []
            rows = [self.owner(), *named, row] if new else [row]
            if who == "user" and read(f"{X}/modes.json", False):
                row["permissionMode"] = self.may or "default"
                rows.insert(-1, {"type": "permission-mode", "permissionMode": row["permissionMode"], "sessionId": self.id})
            if who == "user" and ULTRACODE:
                rows.insert(-1, self.row(type="attachment", attachment={"type": "ultra_effort_enter"}))
            elif who != "user":
                row.update({"perTurnEffort": LEVEL, **({} if limit else {"effort": LEVEL})})
            if limit:
                row.update({"isApiErrorMessage": True, "error": "rate_limit", "apiErrorStatus": 429, "apiError": "usage_limit_reached",
                            "message": {"model": "<synthetic>", "role": "assistant", "content": [{"type": "text", "text": text}]}})
            elif who != "user" and called:
                row["message"]["stop_reason"] = "tool_use"
            elif who != "user" and not final:
                call = "toolu_" + uuid.uuid4().hex[:20]
                row["message"]["content"].append({"type": "tool_use", "id": call, "name": "Bash", "input": {"command": "cargo test"}})
                row["message"]["stop_reason"] = "tool_use"
                rows.append(self.row(type="user", parentUuid=row["uuid"], message={"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": call, "content": "ok"}]}))
        elif NAME == "codex":
            if new:
                rows.append({"timestamp": stamp(BORN), "type": "session_meta", "payload": {"id": self.id, "timestamp": stamp(BORN), "cwd": CWD,
                             "originator": "codex_cli_rs", "cli_version": "0.179.0", "source": "cli", "model_provider": "openai"}})
            if limit:
                pass
            elif who == "user":
                self.item({"type": "UserMessage", "content": [{"type": "text", "text": text}]}, rows)
            else:
                self.item({"type": "AgentMessage", "content": [{"type": "Text", "text": text}]}, rows)
            if who == "user":
                self.turn = str(uuid.uuid4())
                rows += [{"timestamp": stamp(), "type": "event_msg", "payload": {"type": "task_started", "turn_id": self.turn}},
                         {"timestamp": stamp(), "type": "turn_context", "payload": {"turn_id": self.turn, "cwd": CWD, "model": self.model,
                                                                                    "effort": self.effort, **(self.may or {})}},
                         {"timestamp": stamp(), "type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]}},
                         {"timestamp": stamp(), "type": "event_msg", "payload": {"type": "user_message", "message": text}}]
            elif limit:
                error = {"message": text, "codex_error_info": "usage_limit_exceeded"}
                rows += [{"timestamp": stamp(), "type": "event_msg", "payload": {"type": "error", **error}},
                         {"timestamp": stamp(), "type": "event_msg", "payload": {"type": "task_complete", "turn_id": getattr(self, "turn", ""),
                                                                                 "last_agent_message": None, "error": error}}]
            elif not final:
                call = "call_" + uuid.uuid4().hex[:20]
                rows += [{"timestamp": stamp(), "type": "event_msg", "payload": {"type": "agent_message", "phase": "commentary", "message": text}},
                         {"timestamp": stamp(), "type": "response_item", "payload": {"type": "message", "role": "assistant", "phase": "commentary",
                                                                                     "content": [{"type": "output_text", "text": text}]}},
                         {"timestamp": stamp(), "type": "response_item", "payload": {"type": "function_call", "name": "shell", "call_id": call, "arguments": "{}"}},
                         {"timestamp": stamp(), "type": "response_item", "payload": {"type": "function_call_output", "call_id": call, "output": "ok"}}]
            else:
                rows += [{"timestamp": stamp(), "type": "event_msg", "payload": {"type": "agent_message", "message": text}},
                         {"timestamp": stamp(), "type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}},
                         {"timestamp": stamp(), "type": "event_msg", "payload": {"type": "task_complete", "turn_id": getattr(self, "turn", ""), "last_agent_message": text}}]
        else:
            rows = [self.step("USER_INPUT" if who == "user" else "PLANNER_RESPONSE", text)]
            self.hold()
        self.keep(path, rows)

    def row(self, **more):
        """What each row of Claude's record has."""
        return {"parentUuid": None, "isSidechain": False, "userType": "external", "cwd": CWD, "sessionId": self.id, "version": VERSION.split()[0],
                "gitBranch": "", "uuid": str(uuid.uuid4()), "timestamp": stamp(), **more}

    def used(self, tool, given, text, result):
        """Claude's rows for one tool: the call, and what came back."""
        call = "toolu_" + uuid.uuid4().hex[:20]
        first = self.row(type="assistant", message={
            "id": "msg_" + uuid.uuid4().hex[:20], "type": "message", "role": "assistant", "model": release(self.model),
            "content": [{"type": "tool_use", "id": call, "name": tool, "input": given}], "stop_reason": "tool_use",
            "usage": {"input_tokens": 1200, "output_tokens": 80, "cache_read_input_tokens": 9000, "cache_creation_input_tokens": 0}})
        back = {"type": "tool_result", "tool_use_id": call, "content": text, "is_error": isinstance(result, str)}
        return [first, self.row(type="user", parentUuid=first["uuid"], toolUseResult=result, message={"role": "user", "content": [back]})]

    def owner(self):
        """The first row of a conversation says whose it is."""
        me = read(PROFILE, {}).get("oauthAccount", {}).get("accountUuid")
        return {"type": "session-owner", "accountUuid": me, "organizationUuid": f"{me}-org", "via": "login", "sessionId": self.id}

    def keep(self, path, rows):
        # Codex and Antigravity keep their file open, and Vapor finds the conversation by that. Claude doesn't.
        f = open(path, "a") if NAME == "claude" else getattr(self, "file", None) or open(path, "a")
        f.writelines(json.dumps(r) + "\n" for r in rows)
        f.flush()
        if NAME == "claude":
            f.close()
        else:
            self.file = f
        if NAME == "agy":
            # The full record stands beside the short one.
            with open(path.replace("transcript.jsonl", "transcript_full.jsonl"), "a") as f:
                f.writelines(json.dumps(r) + "\n" for r in rows)

    def item(self, item, rows):
        rows.append({"timestamp": stamp(), "type": "event_msg", "payload": {"type": "item_completed", "thread_id": self.id, "turn_id": getattr(self, "turn", ""), "item": item}})

    def step(self, kind, text, calls=None, status="DONE"):
        self.count = getattr(self, "count", -1) + 1
        return {"step_index": self.count, "type": kind, "source": "USER" if kind == "USER_INPUT" else "AGENT", "status": status,
                "content": text, "timestamp": stamp(), "created_at": stamp(), **({"tool_calls": calls} if calls else {})}

    def did(self, what, *more):
        """One step of the work, in the client's own record: read PATH [KILOBYTES] | search WORDS WHERE FOUND | ran COMMAND OUTPUT [CODE] |
        edit PATH LINES (" same", "-old", "+new")"""
        at = lambda path: path if path.startswith("/") else f"{CWD}/{path}"
        code = more[2] if what == "ran" and len(more) > 2 else 0
        shown = {"read": lambda: f"Read({more[0]})", "search": lambda: f"Search({more[0]} in {more[1]})", "ran": lambda: f"Bash({more[0]})",
                 "edit": lambda: f"Update({more[0]})"}[what]()
        self.said.append(("agent", shown + (f"\n{more[1]}" if what == "ran" and more[1] else "")))
        path, rows = self.record(), []
        if NAME == "claude":
            rows = self.used(*{
                "read": lambda: ("Read", {"file_path": at(more[0])}, "\n".join(f"{i}\tlet row_{i} = read(table, {i});" for i in range(1, 2 + 28 * (more[1] if len(more) > 1 else 0))), {"type": "text"}),
                "search": lambda: ("Grep", {"pattern": more[0], "path": at(more[1])}, more[2], {"mode": "content"}),
                "ran": lambda: ("Bash", {"command": more[0], "description": "Run it"}, more[1] if not code else f"Exit code {code}\n{more[1]}",
                                {"stdout": more[1], "stderr": "", "isImage": False} if not code else f"Error: Exit code {code}"),
                "edit": lambda: ("Edit", {"file_path": at(more[0]), "old_string": "old", "new_string": "new"}, "Updated.",
                                 {"structuredPatch": [{"oldStart": 1, "lines": more[1]}]}),
            }[what]())
        elif NAME == "codex":
            if what == "edit":
                self.item({"type": "FileChange", "status": "completed", "changes": {at(more[0]): {
                    "type": "update", "unified_diff": "@@ -1,9 +1,9 @@\n" + "\n".join(more[1]) + "\n"}}}, rows)
            else:
                script = {"read": f"cat {more[0]}", "search": f"rg {more[0]!r} {more[1] if len(more) > 1 else ''}", "ran": more[0]}[what]
                parsed = {"type": "read", "cmd": script, "path": more[0]} if what == "read" else {"type": "unknown", "cmd": script}
                output = {"read": "fn main() {}", "search": more[2] if len(more) > 2 else "", "ran": more[1] if len(more) > 1 else ""}[what]
                self.item({"type": "CommandExecution", "command": ["/bin/zsh", "-lc", script], "parsed_cmd": [parsed],
                           "aggregated_output": output, "exit_code": code}, rows)
        else:
            old = "\n".join(l[1:] for l in more[1] if l[0] != "+") if what == "edit" else ""
            new = "\n".join(l[1:] for l in more[1] if l[0] != "-") if what == "edit" else ""
            name, given, text = {
                "read": lambda: ("read_file", {"Path": at(more[0])}, "fn main() {}"),
                "search": lambda: ("search_files", {"query": more[0], "Path": at(more[1])}, more[2]),
                "ran": lambda: ("run_command", {"CommandLine": more[0]}, f"Command exited with code {code}.\nCommand output:\n{more[1]}\n"),
                "edit": lambda: ("edit_file", {"Path": at(more[0]), "Target": old, "Replacement": new}, "Edited."),
            }[what]()
            rows = [self.step("PLANNER_RESPONSE", "", [{"name": name, "args": given}]),
                    self.step("GENERIC", f"Created At: {stamp()}\nCompleted At: {stamp()}\n{text}")]
        self.keep(path, rows)

    def calls(self, asked):
        """Claude and Antigravity write a call into their records before they ask for permission."""
        if NAME == "claude":
            given = {"command": asked["command"], **({"description": asked["why"]} if asked["why"] else {})}
            self.called = self.used("Bash", given, "", {})[0]
            self.keep(self.record(), [self.called])
        elif NAME == "agy":
            self.keep(self.record(), [self.planned(asked["command"])])

    def settled(self, asked, allowed):
        """What the record says after the person has answered. The words for Antigravity's refusal are a guess."""
        command, out = asked["command"], asked.get("out", "ok")
        if NAME == "claude":
            no = ("The user doesn't want to proceed with this tool use. The tool use was rejected (eg. if it was a file edit, the new_string was NOT "
                  "written to the file). STOP what you are doing and wait for the user to tell you how to proceed.")
            row = lambda content, **more: self.row(type="user", parentUuid=self.called["uuid"], message={"role": "user", "content": content}, **more)
            back = lambda text, bad: [{"type": "tool_result", "tool_use_id": self.called["message"]["content"][0]["id"], "content": text, "is_error": bad}]
            self.keep(self.record(), [row(back(out, False), toolUseResult={"stdout": out, "stderr": "", "isImage": False})] if allowed else
                      [row(back(no, True), toolUseResult="User rejected tool use"), row([{"type": "text", "text": "[Request interrupted by user for tool use]"}])])
        elif NAME == "codex":
            rows = []
            self.item({"type": "CommandExecution", "command": ["/bin/zsh", "-lc", command], "parsed_cmd": [{"type": "unknown", "cmd": command}],
                       "status": "completed" if allowed else "declined", "aggregated_output": out if allowed else "", "exit_code": 0 if allowed else None}, rows)
            if not allowed:
                rows.append({"timestamp": stamp(), "type": "event_msg", "payload": {"type": "turn_aborted", "turn_id": getattr(self, "turn", ""), "reason": "interrupted"}})
            self.keep(self.record(), rows)
        else:
            text = f"Command exited with code 0.\nCommand output:\n{out}\n" if allowed else "The user denied permission to run this command."
            self.keep(self.record(), [self.step("GENERIC", f"Created At: {stamp()}\nCompleted At: {stamp()}\n{text}")])

    def planned(self, command):
        """Antigravity's row with a call, which can't name a folder in 1.6.3. What comes back gets a row of its own."""
        return self.step("PLANNER_RESPONSE", "", [{"name": "run_command", "args": {"CommandLine": command}}])

    def hold(self):
        """Antigravity keeps a database and a lock per conversation. Vapor finds the conversation by the lock that is open."""
        for name in (f"conversations/{self.id}.db", f"presence/{self.id}.lock"):
            if name not in getattr(self, "held", {}):
                os.makedirs(os.path.dirname(f"{CFG}/{name}"), exist_ok=True)
                f = open(f"{CFG}/{name}", "a")
                f.write("trial\n")
                f.flush()
                self.held = {**getattr(self, "held", {}), name: f}

    def tell(self):
        """Claude Code's own note about a running session, sessions/<pid>.json. Vapor finds the conversation by it."""
        if NAME != "claude":
            return
        v = {"pid": os.getpid(), "sessionId": self.id, "cwd": CWD, "startedAt": int(BORN * 1000), "version": VERSION.split()[0], "kind": "interactive",
             "entrypoint": "cli", "status": {"idle": "idle", "menu": "waiting", "limit": "waiting", "question": "waiting"}.get(self.state, "busy")}
        if v != getattr(self, "noted", None):
            self.noted, path = v, f"{CFG}/sessions/{os.getpid()}.json"
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path + ".new", "w") as f:
                json.dump(v, f)
            os.replace(path + ".new", path)

    # What Claude Code asks before the conversation goes on

    def come_up(self):
        """Whether it may run what lies in this folder, and whether another account may have a copy of the conversation. Then it takes its prompt."""
        self.question, me = None, LOGIN.get("email")
        # Only a journey that is about trust says what a login of Claude trusts.
        trusted = {f for f, p in read(PROFILE, {})["projects"].items() if p.get("hasTrustDialogAccepted")} if LOGIN.get("asks_trust") else {CWD}
        top, root = (CWD, CWD) if CWD in trusted else repository()
        if not trusted & {CWD, root}:
            def yes(chosen):
                if not chosen:
                    self.code = 1
                    return
                with profile() as me:
                    me["projects"].setdefault(root, {})["hasTrustDialogAccepted"] = True
                self.come_up()
            what = "folder" if root == CWD else "repository"
            beside = [f"Opened from {CWD}"] if top != root and not top.startswith(f"{root}/") else []
            return self.asks(lambda w: ["", "─" * w, *folded(w, " ", f"Trust this {what}?", "", root, *beside, "", "Files here can run code without "
                                                             "asking. Learn more: https://code.claude.com/docs/en/permissions", "")],
                             ["No, exit", f"Yes, I trust this {what}"], 0, " Enter to confirm · Esc to cancel", yes)
        if NAME == "claude" and self.whole is None:
            self.take_screen()
        if NAME == "claude" and self.old and self.whose not in (None, self.owner()["accountUuid"]):
            # An organization with a name of its own stands behind the address.
            me += f" ({LOGIN['organization']})" if "organization" in LOGIN else ""
            rule = "▔" if self.whole else "─"
            def other(chosen):
                if chosen < 2:
                    self.code = 1
                    return
                self.asks(lambda w: [rule * w, *folded(w, "  ", f"Copy this session to {me}?", "", "Continuing this conversation in a new account shares "
                                                       "its history, including the files that Claude read, with that account.", "")],
                          ["Continue", "Go Back"], 1, "  enter to confirm · esc to cancel", lambda back: self.come_up() if back else self.copy(me))
            return self.asks(lambda w: [rule * w, *folded(w, "  ", "This session belongs to another account", "", "Started as    another account",
                                                         f"Logged in as  {me}", "")],
                             ["Exit Claude Code", "Change login", f"Copy to {me} and continue"], 0, "  enter to confirm · esc to exit", other)
        self.go("idle")
        if self.prompt:
            self.start(self.prompt)

    def asks(self, head, choices, safe, hint, chosen):
        """The pointer begins on the safe answer, and Esc gives it."""
        self.question, self.pointer, self.stirs = (head, choices, safe, hint, chosen), safe, 5
        self.go("question")

    def take_screen(self):
        """Claude Code has two screens: the classic one goes on below what the terminal shows, and the other one takes the whole terminal.
        A start with the whole one leaves a mark for ten seconds. A client that is killed before that leaves it for good. The next start
        finds it and is classic, and after the second time every start is."""
        version, env = VERSION.split()[0], lambda name: os.environ.get(name) == "1"
        if env("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN") or env("CLAUDE_CODE_NO_FLICKER"):
            self.whole = not env("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
        elif read(f"{CFG}/settings.json", {}).get("tui") == "default":
            self.whole = False
        else:
            with profile() as me:
                marks = me.pop("fullscreenBootPending", {})
                left = {pid: mark for pid, mark in marks.items() if alive(pid)}
                killed, strikes = len(marks) - len(left), me.get("fullscreenBootStrikes", {}).get("count", 0)
                if killed and strikes + killed > 1:
                    me.pop("fullscreenBootStrikes", None)
                    me["fullscreenAutoDisabled"] = {"version": version, "at": int(time.time() * 1000), "strikes": 2}
                    self.above = ("Claude Code's fullscreen renderer has repeatedly failed to start on this machine, so it has been turned off here. "
                                  "Run /tui fullscreen to try it again (this also resets after an update).")
                elif killed:
                    me["fullscreenBootStrikes"] = {"count": 1, "version": version}
                    self.above = ("Claude Code's fullscreen renderer didn't finish starting last time on this machine, so this launch is using the classic "
                                  "renderer. It will try fullscreen again next launch; /tui classic keeps the classic renderer.")
                self.whole = not killed and me.get("fullscreenAutoDisabled", {}).get("version") != version
                if self.whole:
                    left[str(os.getpid())] = {"startedAt": int(time.time() * 1000), "version": version, "host": "trial", "platform": "macos"}
                    self.marked = time.time() + 10
                if left:
                    me["fullscreenBootPending"] = left
        note("screen", whole=self.whole, above=self.above)
        if self.whole:
            self.last = None
        os.write(1, b"\x1b[?2031h\x1b[?1004h" + (b"\x1b[?1049h\x1b[2J\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h" if self.whole else b""))

    def unmark(self, good):
        """After ten seconds, or at an end of its own. Then the earlier failure is forgotten only after a good start."""
        self.marked = None
        with profile() as me:
            me.get("fullscreenBootPending", {}).pop(str(os.getpid()), None)
            if not me.get("fullscreenBootPending"):
                me.pop("fullscreenBootPending", None)
            if good:
                me.pop("fullscreenBootStrikes", None)

    def copy(self, to):
        """The conversation goes on under a new ID and in a file of its own. The old one stays as it is."""
        rows = [r for r in map(json.loads, open(self.record())) if "uuid" in r]
        old, self.id = self.id, str(uuid.uuid4())
        self.title = next(text for who, text in self.said if who == "user")[:100] + " (Branch)"
        self.keep(self.record(), [self.owner(), *({**r, "sessionId": self.id, "forkedFrom": {"sessionId": old, "messageUuid": r["uuid"]}} for r in rows),
                                  {"type": "custom-title", "customTitle": self.title, "sessionId": self.id}])
        self.whose = self.owner()["accountUuid"]
        self.said.append(("copied", f"Copied to {to}. The original stays with the account that started it."))
        note("copied", old=old, new=self.id)
        self.come_up()

    def leaves(self, command):
        """A command that runs on beside the turn. Codex shows only how many there are, and Antigravity's record names each."""
        self.left += 1
        if NAME == "agy":
            text = f"Tool is running as a background task with task id: {self.id}/task-{self.left}"
            self.keep(self.record(), [self.planned(command), self.step("GENERIC", text, status="RUNNING")])

    def counts(self, name, done, of):
        """Claude's workflow has a folder with a journal, and a file of its own once it is over. Antigravity's list is a call."""
        if NAME == "agy":
            steps = [{"title": f"{name} {n}", "status": "done" if n < done else "pending"} for n in range(of)]
            return self.keep(self.record(), [self.step("PLANNER_RESPONSE", "", [{"name": "update_steps", "args": {"steps": steps}}])])
        home = self.record().removesuffix(".jsonl")
        if name not in self.flows:
            run, task = f"wf_{secrets.token_hex(4)}-{secrets.token_hex(2)[1:]}", "w" + secrets.token_hex(4)
            self.flows[name] = run, task, 0, 0
            self.keep(self.record(), self.used("Workflow", {"name": name}, "It runs in the background.", {
                "status": "async_launched", "runId": run, "workflowName": name, "taskId": task, "taskType": "local_workflow"}))
            os.makedirs(f"{home}/subagents/workflows/{run}")
            self.send(f"state=working:app=claude-code:id={task}:title={coded(name)}")
        run, task, was_done, was_of = self.flows[name]
        self.flows[name] = run, task, done, of
        rows = [("started", n) for n in range(was_of, of)] + [("result", n) for n in range(was_done, done)]
        with open(f"{home}/subagents/workflows/{run}/journal.jsonl", "a") as f:
            f.writelines(json.dumps({"type": says, "key": f"k{n}", "agentId": f"a{n}"}, separators=(",", ":")) + "\n" for says, n in rows)
        if done == of:
            os.makedirs(f"{home}/workflows", exist_ok=True)
            save({"runId": run}, f"{home}/workflows/{run}.json")
            self.send(f"state=clear:id={task}")
            del self.flows[name]

    # What works beside the conversation

    def launch(self, agents, command=None):
        """Claude's agents in the background, each for so many seconds, and a shell that runs until the client ends."""
        for name, secs in agents:
            agent = "a" + secrets.token_hex(8)
            self.keep(self.record(), self.used("Agent", {"description": name, "prompt": name, "run_in_background": True},
                                               [{"type": "text", "text": f"Async agent launched successfully.\nagentId: {agent}"}],
                                               {"isAsync": True, "status": "async_launched", "agentId": agent, "description": name}))
            self.helpers.append((time.time() + secs, agent, name))
            self.send(f"state=working:app=claude-code:id={agent}:title={coded(name)}")
        if agents:
            tree = "\n".join(f"{'└' if n == len(agents) - 1 else '├'} {name}" for n, (name, _) in enumerate(agents))
            self.said.append(("agent", f"{len(agents)} background agents launched (↓ to manage)\n{tree}"))
        if command:
            shell, name = "b" + secrets.token_hex(4), "Run the slow check"
            self.shell = subprocess.Popen(command, shell=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
            self.keep(self.record(), self.used("Bash", {"command": command, "description": name, "run_in_background": True},
                                               f"Command running in background with ID: {shell}.",
                                               {"stdout": "", "stderr": "", "interrupted": False, "isImage": False, "backgroundTaskId": shell}))
            self.send(f"state=working:app=claude-code:id={shell}:title={coded(name)}")

    def helper_ended(self):
        """A helper's result is a message to the agent. When the login is used up, the helpers fail one after the other, and their
        messages wait behind the open menu."""
        _, agent, name = self.helpers.pop(0)
        self.send(f"state=clear:id={agent}")
        full = read(f"{CFG}/trial.json", {}).get("week", 0) >= 100
        note("helper ended", name=name, full=full)
        if self.limited:
            self.held_back = True
            return
        how = f'"{name}" ' + ("failed: Agent terminated early due to an API error: You've hit your weekly limit" if full else "completed")
        self.said.append(("agent", f"Agent {how}"))
        self.keep(self.record(), [self.row(type="user", message={"role": "user", "content": f"<task-notification>\n<task-id>{agent}</task-id>\n"
                                  f"<status>{'failed' if full else 'completed'}</status>\n<summary>Agent {how}</summary>\n</task-notification>"})])

    def send(self, words):
        """Claude Code reports to a terminal that knows OSC 7501."""
        if self.reports:
            os.write(1, f"\x1b]7501;{words}\x07".encode())

    def report(self):
        """What it says about the conversation itself. While helpers work, a refusal and its menu aren't in there."""
        if not self.reports:
            return
        if self.question or self.menu:
            now = f"blocked:msg={coded('dialog open')}"
        elif self.helpers or self.flows or self.state not in ("idle", "limit"):
            now = "working"
        elif self.refusal:
            now = f"error:msg={coded(self.refusal)}"
            if self.limited and self.pointer >= 0 and time.time() >= self.since + 0.6:
                now = f"blocked:msg={coded('dialog open')}"
            elif self.closed and (time.time() < self.closed + 0.1 or read(f"{X}/quiet_menu.json", False)):
                now = None  # It says so again a moment after its menu closed. `quiet_menu` keeps it silent.
        elif self.shell:
            now = f"working:msg={coded('1 shell still running')}"
        else:
            now = "done" if self.first else "idle"
        if now and now != self.reported:
            self.reported, (state, _, more) = now, now.partition(":")
            self.send(f"state={state}:app=claude-code" + (f":{more}" if more else ""))

    # The screen

    def rows(self, w):
        """The conversation, and the panel below it: the prompt, a request, or a question. The classic screen has the title of the
        conversation right under a panel that asks something."""
        rule, title = "─" * w, [self.title_rule(w)] if self.title and self.whole is False else []
        lines = [*textwrap.wrap(self.above, w), ""] if self.above else []
        for who, text in self.said:
            mark = "  ⎿  " if who == "note" else "∷ " if who == "copied" else {"claude": ("❯ ", "⏺ "), "codex": ("› ", "• "), "agy": ("> ", "● ")}[NAME][who != "user"]
            if who == "note" and lines:
                lines.pop()  # It stands right under what it is about.
            for i, part in enumerate(sum((textwrap.wrap(t, max(10, w - 2 - len(mark))) or [""] for t in text.split("\n")), [])):
                lines.append((mark if i == 0 else " " * len(mark)) + part)
            lines.append("")
        secs = int(time.time() - self.since)
        if self.question:
            head, choices, _, hint, _ = self.question
            pad = hint[:len(hint) - len(hint.lstrip())]
            trust = pad == " "
            return [] if trust else lines, [*head(w), *(f"{pad}{'❯' if i == self.pointer else ' '} {c}" for i, c in enumerate(choices)),
                                            *([""] if trust else ["", ""]), hint, *title]
        if self.menu:
            return lines, self.ask(w) + title
        if self.helpers and self.state != "work":
            n = len(self.helpers)
            lines += [f"✻ Waiting for {n} background agent{'s' * (n > 1)} to finish", ""]
        if self.limited:
            if NAME == "claude" and self.pointer < 0 and "hit your" in self.said[-1][1]:
                lines += [f"∷ Usage limit reached · set to continue automatically at {self.clock()}", ""]
            return lines + ["Background update waiting while this panel is open"] * self.held_back, self.at_limit(w) + (title if self.pointer >= 0 else [])
        work, above = self.state == "work", len(lines)
        if NAME == "claude":
            if work:
                lines += [f"✽ {self.words or 'Thinking'}… ({secs}s · ↓ 1.2k tokens)", ""]
            above = len(lines)
            beside = len(self.helpers) + bool(self.shell) + len(self.flows)
            lines += [self.title_rule(w), *self.box(w), rule, "  esc to interrupt" if work else f"  {beside} background task{'s' * (beside > 1)} · ↓ to manage" if beside else "  ? for shortcuts"]
            lines += ["  ⏺ main"] * bool(self.helpers) + [f"  ◯ general-purpose  {name}" for _, _, name in self.helpers]
        elif NAME == "codex":
            # Its number has the command that the turn waits for, too.
            n = self.left + bool(self.open)
            beside = f"{n} background terminal{'s' * (n > 1)} running"
            if self.open:
                lines += [f"    ▸ Running {self.open['command']}"]
            if work:
                lines += [f"• {self.words or 'Working'} ({secs}s • esc to interrupt)" + f" · {beside}" * bool(n), ""]
            elif n:
                lines += [f"  {beside} · /ps to view · /stop to close", ""]
            lines += [*self.box(w), "", f"  GPT-6.2-{self.model.rsplit('-', 1)[-1].title()} high · {CWD.replace(HOME, '~')}", "  ← for agents · ? for shortcuts"]
        else:
            if work:
                lines += [f"{'⣾⣽⣻⢿⡿⣟⣯⣷'[secs % 8]}  Generating..."]
            left = "esc to cancel" if work else "? for shortcuts"
            lines += [rule, *self.box(w), rule, f"{left}{'auto · Gemini 4 Carbon · medium':>{max(33, min(w, 60) - len(left))}}"]
        return lines[:above], lines[above:]

    def title_rule(self, w):
        """The rule above Claude's prompt has the title of the conversation, if somebody or the copy gave it one."""
        title = self.title if len(self.title) <= w - 3 else self.title[:w - 4] + "…"
        return f"{'─' * (w - len(title) - 3)} {title} ─" if title else "─" * w

    def draft(self):
        """A long paste is only a label in the real clients. `folds.json` can say from how many letters on. Nobody has measured that in Antigravity."""
        text = self.typed
        for n, paste in enumerate(self.pasted, 1):
            more = f" +{paste.count(chr(10))} lines" if "\n" in paste else ""
            text = text.replace(paste, {"claude": f"[Pasted text #{n}{more}]", "codex": f"[Pasted Content {len(paste)} chars]",
                                        "agy": f"[Pasted text #{n} {len(paste)} chars]"}[NAME], 1)
        return text

    def box(self, w):
        """The draft. A long one goes on in the next line, as in the real clients: Vapor compares what the box shows with its message."""
        first, *more = sum((textwrap.wrap(t, max(10, w - 3), break_on_hyphens=False, drop_whitespace=False) or [""] for t in self.draft().split("\n")), [])
        mark = {"claude": "❯ ", "codex": "› ", "agy": ("> " if first else ">")}[NAME]
        if self.suggests():
            first = "".join(chr(DIM + ord(c)) for c in "Run the tests again."[:w - 3])
        return [mark + (first or ("Ask Codex to do anything" if NAME == "codex" else ""))] + ["  " + t for t in more]

    def suggests(self):
        return SUGGESTS and self.state == "idle" and not self.limited and not self.typed and self.said[-1:] and self.said[-1][0] == "agent"

    def choices(self):
        what = self.menu["command"].split()[0]
        return {"claude": ["Yes", f"Yes, and don’t ask again for: {what} *", "Yes, and switch to auto mode · auto mode handles these prompts for you", "No"],
                "codex": ["Yes, proceed (y)", f"Yes, and don't ask again for commands that start with `{what}` (p)", "No, and tell Codex what to do differently (esc)"],
                "agy": ["Yes, run command", f"Yes, and always allow in this conversation for commands that start with '{what}'",
                        f"Yes, and always allow for commands that start with '{what}' (Persist to settings.json)", "No, cancel"]}[NAME]

    def ask(self, w):
        command, why, dots = self.menu["command"].split("\n"), self.menu.get("why"), "╌" * w
        pick = "❯" if NAME == "claude" else "›" if NAME == "codex" else ">"
        rows = [f"{pick if i == self.pointer else ' '} {i + 1}. {c}" for i, c in enumerate(self.choices())]
        if NAME == "claude":
            return ["─" * w, " Bash command"] + ([f" {why}"] if why else []) + ["", dots] + [f" {'│ ' * (len(command) > 1)}{c}" for c in command] + [
                dots, "", " Do you want to proceed?"] + [f" {r}" for r in rows] + ["", " tab to amend · esc to cancel"]
        if NAME == "codex":
            return ["  Would you like to run the following command?", ""] + ([f"  Reason: {why}", ""] if why else []) + [
                f"  {'$ ' if i == 0 else '  '}{c}" for i, c in enumerate(command)] + [""] + rows + ["", "  Press enter to confirm or esc to cancel"]
        return ["Command", "─" * w, "", "Requesting permission for:"] + [f"   {c}" for c in command] + ["", "Run this command?"] + rows + [
            "", "  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command", "esc to cancel         auto · Gemini 4 Carbon · medium"]

    def clock(self):
        at = datetime.datetime.fromtimestamp(self.limited)
        clock = at.strftime("%I:%M%p").lstrip("0").lower().replace(":00", "")
        return f"{at:%b} {at.day} at {clock}" if self.limited - time.time() > 43200 else clock

    def at_limit(self, w):
        at, clock = datetime.datetime.fromtimestamp(self.limited), self.clock()
        if NAME == "claude":
            if self.pointer < 0:
                return [self.title_rule(w), *self.box(w), "─" * w, f"  ⚠ Usage limit reached · limit resets {clock}",
                        f"    Continuing automatically at {clock} · esc to cancel · /usage-credits to continue now",
                        "  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents"]
            rows = ["Stop and wait for limit to reset", f"Wait here, then continue automatically at {clock}", "Switch to usage credits"]
            return [("▔" if self.whole else "─") * w, "  What do you want to do?", ""] + [f"  {'❯' if i == self.pointer else ' '} {i + 1}. {r}" for i, r in enumerate(rows)] + [
                "", "  enter to confirm · esc to cancel"]
        if NAME == "codex":
            day = f"{at:%b} {at.day}{'th' if 10 < at.day < 14 else {1: 'st', 2: 'nd', 3: 'rd'}.get(at.day % 10, 'th')}, {at.year} " if self.limited - time.time() > 43200 else ""
            return textwrap.wrap("■ You’ve hit your usage limit. Visit https://chatgpt.com/settings/usage to purchase more credits or try again at "
                                 f"{day}{at.strftime('%I:%M %p').lstrip('0')}.", max(20, w - 1)) + [
                "", *self.box(w), "", "  GPT-6.2-Astra high · ~/work", "  ← for agents · ? for shortcuts"]
        left = max(0, int(self.limited - time.time()))
        return textwrap.wrap("⚠ Individual quota reached. Please upgrade your subscription to increase your limits. "
                             f"Resets in {left // 3600}h{left // 60 % 60}m{left % 60}s.", max(20, w - 1)) + [
            "Error ID: 11111111-2222-4333-8444-555555555555-1234", "", "─" * w, *self.box(w), "─" * w, "? for shortcuts           auto · Gemini 4 Neon · xhigh"]

    def draw(self):
        try:
            w, h = os.get_terminal_size(1)
        except OSError:
            w, h = 80, 24
        lines, panel = self.rows(w)
        if NAME == "claude":
            panel = self.cut(panel, h if self.whole else h - 1) if self.menu else panel
            return self.fill([line[:w] for line in lines], [line[:w] for line in panel], w, h) if self.whole else self.go_on([line[:w] for line in lines + panel], w, h)
        lines = [line[:w] for line in lines + panel][-h:]
        # Like the real clients: a frame is one unit, and only the lines that differ are written.
        # A new size draws everything again.
        had = self.last
        if had is None or had[0] != (w, h):
            body = "\x1b[2J" + "".join(f"\x1b[{i + 1};1H{line}" for i, line in enumerate(lines))
        else:
            old = had[1]
            body = "".join(f"\x1b[{i + 1};1H\x1b[2K{lines[i] if i < len(lines) else ''}" for i in range(max(len(lines), len(old)))
                           if i >= len(old) or i >= len(lines) or old[i] != lines[i])
        if body:
            self.last = ((w, h), lines)
            self.put(f"\x1b[?2026h{body}\x1b[{len(lines)};1H\x1b[?2026l")

    def cut(self, panel, room):
        """A request of Claude that is taller than the terminal shows its end, and how many rows are missing."""
        foot = 1 if self.whole or not self.title else 2
        body, keep = panel[:-foot - 1], max(0, room - foot - 1)
        return panel if len(panel) <= room else [*body[len(body) - keep:], f" ↑ {len(body) - keep} more lines", *panel[-foot:]]

    def put(self, text):
        text = re.sub(f"[{chr(DIM)}-{chr(DIM + 0xffff)}]+", lambda dim: "\x1b[2m" + "".join(chr(ord(c) - DIM) for c in dim[0]) + "\x1b[m", text)
        data, self.wrote = text.encode(), time.time()
        while data:
            data = data[os.write(1, data):]

    def cursor(self, lines, w):
        """The row and the column where Claude leaves it: at the pointer of a question, behind the draft, or before its own words."""
        row = max((i for i, line in enumerate(lines) if line.lstrip().startswith("❯")), default=len(lines) - 1)
        if self.question or self.menu or self.limited and self.pointer >= 0:
            return row, lines[row].find("❯") + 1 or 1
        box = self.box(w)
        return row + len(box) - 1, 3 if self.suggests() else min(w, len(box[-1]) + 1)

    def fill(self, lines, panel, w, h):
        """The screen that takes the whole terminal: the conversation at the top, the panel down to the last row. A frame is one unit, and
        only the letters that differ are written. If the terminal has told the truth about its cursor, the rule of a panel that gets smaller
        moves down first, by one delete and one insert. Who can't follow that has a wrong picture from then on."""
        room = max(0, h - len(panel))
        lines = ["", *lines][-room:] if room else []
        lines = (lines + [""] * (room - len(lines)) + panel)[-h:]
        size, old = self.last or ((w, h), [""] * h)
        body, split, self.split = "", self.split, room
        y, x = -1, 0  # Where the cursor is, if that is known.
        if size != (w, h):
            body, old, y = "\x1b[2J\x1b[H", [""] * h, 0
        elif self.moves and 0 < split < room < h and old[split][:9] == "▔" * 9 == lines[room][:9]:
            n = room - split
            # Two controls take the cursor up. Rex knows both, and Vapor's model of the screen only the first.
            up = read(f"{X}/up.json", "A")
            body, y = f"\x1b[{split + 2}H\x1b[{n}M\x1b[{up}\x1b[{n}L", split
            old = old[:split] + [""] * n + [old[split]] + old[split + 1 + n:]
            note("moves rows", rows=n, up=up)
        for i, (line, was) in enumerate(zip(lines, old)):
            if line != was:
                same = next((n for n, (new, had) in enumerate(zip(line, was)) if new != had), min(len(line), len(was)))
                same = 0 if line[:same].isspace() else same
                if same or i < y or y < 0:
                    body += f"\x1b[{i + 1};{same + 1}H" if same else f"\x1b[{i + 1}H"
                elif i > y:
                    body += "\r" * (x > 0) + (f"\x1b[{i - y}B" if i - y > 1 else "\x1b[B")
                body += line[same:] + "\x1b[K" * (len(line) < len(was))
                y, x = i, len(line)
        if body:
            self.last = (w, h), lines
            row, column = self.cursor(lines, w)
            self.put(f"\x1b[?2026h{body}\x1b[{row + 1};{column}H\x1b[?2026l")

    def go_on(self, lines, w, h):
        """The classic screen knows no row by its number. It goes back to the first row that differs and writes from there on, in one frame if
        the terminal knows frames. What has left the terminal at the top doesn't come back: a change up there writes everything again, and so
        does a new size."""
        lines = [*lines, ""]
        size, old = self.last or ((w, h), [])
        if (size, old) == ((w, h), lines):
            return
        start = next((i for i, (a, b) in enumerate(zip(old, lines)) if a != b), len(lines))
        start = max(0, min(start, len(old) - 1, len(lines) - 1))
        if size != (w, h) or start < self.top:
            data, start, old, self.top = "\x1b[2J\x1b[3J\x1b[H", 0, [], 0
        else:
            data = self.up(self.at - start) + "\r"
        gone = max(0, len(old) - len(lines))
        data += "\r\n".join(line + "\x1b[K" * (len(line) < w) for line in lines[start:]) + "\r\n\x1b[K" * gone + self.up(gone)
        self.last = (w, h), lines
        row, column = self.cursor(lines, w)
        self.top = max(self.top, len(lines) - h)
        self.at = max(row, self.top)
        data += f"\x1b[{column}G{self.up(len(lines) - 1 - self.at)}"
        self.put(f"\x1b[?2026h{data}\x1b[?2026l" if self.framed else data)

    def ask_terminal(self):
        """After its first frame Claude asks for the terminal's name, and whether it takes reports and frames. Then it writes some signs into
        the row of the cursor and asks after each where the cursor is, and draws that row again. If an answer isn't true, it never moves rows.
        Without any answer nobody knows what it does, so here it moves them: that is harder to follow."""
        self.put("\x1b[>0q\x1b[?u\x1b]7501;?\x07\x1b[c\x1b[?2026$p\x1b[c")
        (w, _), lines = self.last
        row, column = self.cursor(lines, w)
        signs = "".join(f"\x1b[16G {sign}\x1b[6n" for sign in "─ é ❤️ 1️⃣ 🇯🇵 👩🏽‍❤️‍💋‍👨🏿 🥱 🫠 🩷 🫩 🫪".split())
        self.put(f"\r\x1b[2K{signs}\x1b[16G ─\x1b[2b\x1b[6n\x1b[16G \x1b[6n\x1b[c\r\x1b[2K{lines[row]}\x1b[{column}G")

    @staticmethod
    def up(rows):
        return f"\x1b[{rows}A" if rows > 0 else f"\x1b[{-rows}B" if rows else ""

    # What happens

    def go(self, state, words="", secs=None):
        self.state, self.words, self.since = state, words, time.time()
        self.until = time.time() + secs if secs is not None else None

    def start(self, prompt):
        # A journey that sees the note may write the next plan at once.
        steps = plan(prompt, [["work", 3], ["say", "Done."]])
        note("prompt", prompt=prompt, conversation=self.id)
        self.first = self.first or prompt
        self.said.append(("user", prompt))
        # Somebody may have signed in or claimed a reset since this client came up.
        login = read(f"{CFG}/trial.json", {})
        full = [(login[key + "_resets"], key) for key in ("five", "week") if login.get(key, 0) >= 100 and login.get(key + "_resets", 0) > time.time()]
        self.save_late(full)
        self.write("user", prompt)
        if full:  # A refusal needs its way from the server, too.
            self.steps = [["work", 0.4], ["refused", *max(full)]]
            return self.next()
        self.steps = steps
        self.next()

    def save_late(self, refused):
        """Claude's classic screen shows a refusal before the request and the refusal are in its file."""
        if refused and NAME == "claude" and self.whole is False:
            self.late = self.late or []

    def refuse(self, until, key):
        """The login is used up. Claude Code waits by itself for a reset within 90 minutes, and it asks when the reset is days away.
        Nobody has recorded what it does in between."""
        self.limited, self.pointer = until, 0
        words = "You've hit your usage limit."
        if NAME == "claude":
            self.pointer = 0 if until - time.time() > 5 * 3600 else -1
            words = f"You've hit your {'weekly' if key == 'week' else '5-hour'} limit · resets {claude_words(until)} (UTC)" + " · out of usage credits" * bool(LOGIN.get("out_of_credits"))
            self.said.append(("note", words))
            self.refusal, self.closed = words, 0
        self.save_late(True)
        self.write("assistant", words, limit=True)
        self.go("limit")

    def next(self):
        self.menu, self.limited, self.held_back = None, None, False
        self.drop_hook()
        if self.open:
            self.settled(self.open, True)
            self.open = None
        if not self.steps:
            return self.go("idle")
        self.refusal = ""
        what, *more = self.steps.pop(0)
        note("step", step=what, more=more)
        if what == "work":
            self.go("work", more[1] if len(more) > 1 else "", more[0])
        elif what == "say":
            self.said.append(("agent", more[0]))
            self.write("assistant", more[0], final=not self.steps or self.steps[0][0] in ("wait", "end"), called=bool(self.steps) and self.steps[0][0] == "did")
            self.next()
        elif what == "did":
            self.did(*more)
            self.next()
        elif what in ("helpers", "leaves", "counts"):
            {"helpers": self.launch, "leaves": self.leaves, "counts": self.counts}[what](*more)
            self.next()
        elif what == "runs":
            self.open = {"command": more[0], "why": None}
            self.calls(self.open)
            self.go("work", secs=more[1])
        elif what == "run":
            asked = {"command": more[0], "why": more[1] if len(more) > 1 else None, "out": more[2] if len(more) > 2 else "ok"}
            self.calls(asked)
            self.ask_hook(asked)
            if NAME == "agy" and self.hook:
                self.go("work", "Checking")
            else:
                self.menu, self.pointer = asked, 0
                self.go("menu")
        elif what == "ask":
            args = question(*more)
            self.child = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            self.go("work", "Asking")
        elif what == "shell":
            self.child = subprocess.Popen(more[0], shell=True, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            self.go("work", "Running")
        elif what == "limit":
            key = more[0] if more else "five"
            # From now on, the login's own numbers say so, too.
            LOGIN.update({key: 100, **({key + "_resets": -int(-(time.time() + more[1]) // 60) * 60} if more[1:] else {})})
            save(LOGIN, f"{CFG}/trial.json")
            self.refuse(LOGIN[key + "_resets"], key)
        elif what == "refused":
            self.refuse(*more)
        elif what == "end":
            self.code = more[0] if more else 0
        elif what == "wait":
            self.go("idle")

    def ask_hook(self, asked):
        self.drop_hook()
        command = None
        if NAME == "claude":
            try:
                command = json.loads(opt("--settings", default="{}"))["hooks"]["PermissionRequest"][0]["hooks"][0]["command"]
            except (KeyError, IndexError, ValueError):
                pass
            what = {"session_id": self.id, "hook_event_name": "PermissionRequest", "tool_name": "Bash", "cwd": CWD,
                    "tool_input": {"command": asked["command"], **({"description": asked["why"]} if asked["why"] else {})}}
        elif NAME == "agy":
            for i, a in enumerate(ARGS):
                hooks = read(f"{ARGS[i + 1]}/.agents/hooks.json", {}) if a == "--add-dir" else {}
                for h in hooks.values():
                    command = h["PreToolUse"][0]["hooks"][0]["command"]
            what = {"cwd": CWD, "hookEventName": "PreToolUse", "lastUserInput": next((t for w, t in self.said[::-1] if w == "user"), ""),
                    "toolCall": {"id": "1", "name": "run_command", "args": {"CommandLine": asked["command"], **({"toolSummary": asked["why"]} if asked["why"] else {})}}}
        if not command:
            return
        plain = not re.search(r"[|&;<>()$`]", command)
        self.hook = subprocess.Popen(shlex.split(command) if plain else command, shell=not plain, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self.hook.asked, self.hook.at = asked, time.time()
        self.hook.stdin.write(json.dumps(what).encode())
        self.hook.stdin.close()

    def drop_hook(self):
        """The client answered by itself, so nobody waits for the hook."""
        if self.hook:
            self.hook.kill()
            self.hook.wait()
            self.hook = None

    def hook_said(self):
        hook, self.hook = self.hook, None
        text = hook.stdout.read().decode(errors="replace").strip()
        hook.wait()
        allow = '"allow"' in text
        note("hook", ms=round((time.time() - hook.at) * 1000), allow=allow, text=text[:300], command=hook.asked["command"])
        if NAME == "claude" and allow and self.menu is hook.asked:
            self.said.append(("agent", f"Ran {hook.asked['command'].splitlines()[0]} (allowed by a hook)"))
            self.next()
        elif NAME == "agy" and self.words == "Checking":
            # Antigravity 1.6.3 shows its menu after a yes, too, unless the person lets it always go on. A no it takes.
            if '"deny"' in text:
                self.said.append(("agent", "I won't run it."))
                self.steps = []
                self.next()
            elif read(f"{CFG}/settings.json", {}).get("toolPermission") == "always-proceed":
                self.said.append(("agent", f"Ran {hook.asked['command'].splitlines()[0]} (allowed by a hook)"))
                self.next()
            else:
                self.menu, self.pointer = hook.asked, 0
                self.go("menu")

    def answer(self, choice):
        last = len(self.choices()) - 1
        if NAME == "claude" and self.hook and choice < last:
            # Claude Code 2.1.357 ends its hook after a no. After a yes the hook runs on, and nobody hears it.
            self.unheard.append(self.hook)
            self.hook = None
        self.drop_hook()
        command = self.menu["command"]
        note("answered", command=command, choice=self.choices()[choice], ms_on_screen=round((time.time() - self.since) * 1000))
        self.said.append(("agent", f"Ran {command.splitlines()[0]}" if choice < last else "I won't run it."))
        self.settled(self.menu, choice < last)
        if choice == last:
            self.steps = []
        self.next()

    def key(self, k):
        note("key", key=k[:40], state=self.state)
        if self.slow:
            time.sleep(self.slow)
        if self.question:
            _, choices, safe, _, chosen = self.question
            if k in ("up", "down"):
                self.pointer = (self.pointer + (1 if k == "down" else -1)) % len(choices)
            elif k in ("enter", "esc"):
                answer = self.pointer if k == "enter" else safe
                note("chose", choice=choices[answer])
                chosen(answer)
            return
        if self.menu:
            if NAME == "claude" and k == "enter" and time.time() < self.drawn[1] + 0.15:
                return note("key too early", key=k)  # Claude Code 2.1.357 loses it. Nobody has measured the other keys yet.
            n = len(self.choices())
            if k in ("up", "down"):
                self.pointer = (self.pointer + (1 if k == "down" else -1)) % n
            elif k == "enter":
                self.answer(self.pointer)
            elif k == "esc" or (NAME == "codex" and k == "n"):
                self.answer(n - 1)
            elif NAME == "codex" and k == "y":
                self.answer(0)
            elif k.isdigit() and 0 < int(k) <= n and NAME != "agy":
                self.answer(int(k) - 1)
            return
        if self.limited and NAME == "claude" and self.pointer >= 0:
            if k in ("enter", "esc"):
                self.closed = time.time()
            if k in ("up", "down"):
                self.pointer = (self.pointer + (1 if k == "down" else -1)) % 3
            elif k == "enter" and self.pointer == 1:
                self.pointer = -1
                self.said += [("user", "/rate-limit-options"), ("note", f"Claude Code will continue automatically at {self.clock()}. Keep this "
                                                                        "session open; it may still pause for permission prompts.")]
            elif k in ("enter", "esc"):
                self.steps = []
                self.next()
            return
        if k == "enter":
            text, self.typed = self.typed.strip(), ""
            if text in ("/exit", "/quit"):
                self.code = 0
            elif text and self.state != "work":
                self.start(text)
            elif text:
                self.steps.append(["work", 2])
        elif k == "esc":
            if NAME == "claude" and self.limited:
                self.steps = []
                self.next()
            elif self.state == "work":
                self.steps = []
                self.said.append(("agent", "Interrupted."))
                self.next()
            self.typed = ""
        elif k == "backspace":
            self.typed = self.typed[:-1]
        elif k == "ctrl+c":
            if self.typed:
                self.typed = ""
            elif time.time() - getattr(self, "asked", 0) < 2:
                self.code = 0
            else:
                self.asked = time.time()
        elif k == "ctrl+d" and not self.typed:
            self.code = 0
        elif len(k) == 1 or k.startswith("paste:"):
            text = k[6:] if k.startswith("paste:") else k
            most = read(f"{X}/folds.json", 800 if NAME == "claude" else 1000)
            if most and len(text) > most:
                note("label", letters=len(text))
                self.pasted.append(text)
            self.typed += text

    def input(self, data):
        self.keys += self.decode.decode(data)
        names = {"\x1b[A": "up", "\x1b[B": "down", "\x1bOA": "up", "\x1bOB": "down", "\r": "enter", "\n": "enter", "\x7f": "backspace",
                 "\x03": "ctrl+c", "\x04": "ctrl+d"}
        while self.keys:
            s = self.keys
            if s.startswith("\x1b[200~"):
                if "\x1b[201~" not in s:
                    return
                text, self.keys = s[6:].split("\x1b[201~", 1)
                self.key("paste:" + text.replace("\r", "\n"))
                continue
            known = next((k for k in names if s.startswith(k)), None)
            if known:
                self.keys = s[len(known):]
                self.key(names[known])
                continue
            m = re.match(r"\x1b(\[[0-9;:<>=?]*[ -/]*[@-~]|O.|[\]_P].*?(\x07|\x1b\\))", s, re.S)
            if m:
                self.reports = self.reports or m[0].startswith("\x1b]7501;?:")
                self.framed = self.framed or re.fullmatch(r"\x1b\[\?2026;[123]\$y", m[0]) is not None
                if place := re.fullmatch(r"\x1b\[\d+;(\d+)R", m[0]):
                    self.columns.append(int(place[1]))
                    if len(self.columns) == 13:
                        self.moves = self.columns == [18] * 2 + [19] * 9 + [20, 17]
                        note("terminal", columns=self.columns, moves=self.moves, framed=self.framed)
                self.keys = s[m.end():]
                continue
            if re.fullmatch(r"\x1b(\[[0-9;:<>=?]*[ -/]*|[\]_P].*)", s, re.S):
                return  # The rest of an answer of the terminal is on its way.
            if s[0] == "\x1b":
                self.keys = s[1:]
                self.key("esc")
                continue
            self.keys = s[1:]
            if s[0] >= " " or s[0] == "\t":
                self.key(s[0])

    def told(self, q):
        """From `Home.tell`."""
        if q["do"] != "look":
            note("told", **q)
        if q["do"] == "steps":
            self.steps = q["steps"]
            self.next()
        elif q["do"] == "menu":
            # The request changes in place, as when the client asks for the next thing.
            self.menu, self.pointer = {"command": q["command"], "why": q.get("why")}, 0
            self.go("menu")
        elif q["do"] == "type":
            self.typed += q["text"]
        elif q["do"] == "key":
            self.key(q["key"])
        elif q["do"] == "slow":
            self.slow = q["secs"]
        elif q["do"] == "pick":
            # The person chose this level in Codex's own menu.
            self.effort = q["level"]
            self.keep(self.record(), [{"timestamp": stamp(), "type": "event_msg", "payload": {
                "type": "thread_settings_applied", "thread_id": self.id,
                "thread_settings": {"model": self.model, "reasoning_effort": self.effort, "collaboration_mode": {"mode": "default"}}}}])
        return {"id": self.id, "pid": os.getpid(), "client": NAME, "state": self.state, "session": os.environ.get("VAPOR_SESSION_ID"),
                "task": os.environ.get("VAPOR_TASK_ID"), "account": os.environ.get("VAPOR_ACCOUNT_ID"), "login": LOGIN.get("email"), "menu": self.menu, "pointer": self.pointer, "first": self.first, "said": self.said[-2:],
                "typed": self.typed, "model": release(self.model), "may": self.may, "args": ARGS, "suggests": SUGGESTS}

    def run(self):
        door = f"{X}/c/{os.getpid()}"
        s = socket.socket(socket.AF_UNIX)
        s.bind(door)
        s.listen(4)
        wake_r, wake_w = os.pipe()
        os.set_blocking(wake_w, False)
        signal.set_wakeup_fd(wake_w)
        signal.signal(signal.SIGWINCH, lambda *_: None)
        for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
            signal.signal(sig, lambda n, _: (note("signal", signal=signal.Signals(n).name), setattr(self, "code", 128 + n)))
        old, asked = termios.tcgetattr(0), None
        tty.setraw(0)
        os.write(1, b"\x1b[?2004h")
        if self.old:
            self.load()
            if NAME == "codex" and self.code is None:
                self.file = open(self.record(), "a")       # the real ones hold their file from the start
            if NAME == "agy":
                self.hold()
        # A real client needs a while. `slow.json` can make that longer.
        time.sleep(read(f"{X}/slow.json", 0))
        if self.code is None:
            self.come_up()
        try:
            while self.code is None:
                self.tell()
                self.draw()
                if self.menu is not self.drawn[0]:
                    self.drawn = self.menu, time.time()
                if self.whole is not None and not asked:
                    asked = True
                    self.ask_terminal()
                self.report()
                if self.late and self.state == "limit":
                    time.sleep(0.07 + secrets.randbelow(31) / 1000)
                    late, self.late = self.late, None
                    for row in late:
                        self.write(*row)
                wait = 1 - time.time() % 1
                # Claude Code goes on by itself a little more than a minute after the reset.
                until = self.limited + 71 if self.limited and self.pointer < 0 else self.until
                if self.marked and time.time() >= self.marked:
                    self.unmark(good=True)
                due = [at for at in (self.since + 0.6, self.closed + 0.1) if self.refusal and at > time.time()]  # The next report.
                # The real one writes something in the very moment of a key. Vapor's comes after a fifth of a second of quiet.
                stir = self.question and self.stirs and self.wrote + 0.2 + secrets.randbelow(100) / 10000
                for at in (self.marked, stir, *due, *(ends for ends, _, _ in self.helpers[:1])):
                    until = min(until or at, at) if at else until
                if until:
                    wait = min(wait, max(0, until - time.time()))
                ready, _, _ = select.select([0, wake_r, s] + ([self.child.stdout] if self.child else []) + (
                    [self.hook.stdout] if self.hook else []), [], [], wait)
                if stir and time.time() >= stir:
                    self.stirs -= 1
                    self.put("\x1b[0m")
                if wake_r in ready:
                    os.read(wake_r, 64)
                    self.last = self.last and ((0, 0), self.last[1])
                if 0 in ready:
                    data = os.read(0, 65536)
                    if not data:
                        self.code = 129
                    self.input(data)
                if s in ready:
                    c, _ = s.accept()
                    with c, c.makefile("rwb") as f:
                        f.write(json.dumps(self.told(json.loads(f.readline()))).encode() + b"\n")
                if self.hook and self.hook.stdout in ready:
                    self.hook_said()
                for hook in [h for h in self.unheard if h.poll() is not None]:
                    self.unheard.remove(hook)
                    note("hook unheard", ms=round((time.time() - hook.at) * 1000), command=hook.asked["command"])
                if self.child and self.child.stdout in ready:
                    text = self.child.stdout.read().decode(errors="replace").strip()
                    code, self.child = self.child.wait(), None
                    note("program ended", code=code, text=text[:3000])
                    self.said.append(("agent", f"Exit code {code}: {text[:300]}"))
                    self.next()
                if self.helpers and time.time() >= self.helpers[0][0]:
                    self.helper_ended()
                if self.until and time.time() >= self.until and self.state == "work":
                    self.next()
                if self.limited and self.pointer < 0 and time.time() >= self.limited + 71:
                    note("goes on by itself")
                    self.next()
        finally:
            for left in [self.shell, *self.unheard]:
                if left:
                    left.terminate()
            if self.marked:
                time.sleep(0.3)  # Right after its start it needs that long to end, and only then the mark is gone.
                self.unmark(good=False)
            os.unlink(door)
            termios.tcsetattr(0, termios.TCSANOW, old)
            os.write(1, b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1049l" * bool(self.whole) + b"\x1b[?1004l\x1b[?2031l\x1b[?2004l\r\n")
            note("ended", code=self.code)
        return self.code

    def load(self):
        try:
            for line in open(self.record()):
                r = json.loads(line)
                p = r.get("payload") or {}
                # Without an option for it, a conversation goes on with the permissions of its last turn.
                if r.get("type") == "permission-mode" and not permissions():
                    self.may = r["permissionMode"]
                if "active_permission_profile" in p and not permissions():
                    self.may = {key: p[key] for key in ("approval_policy", "approvals_reviewer", "active_permission_profile")}
                if r.get("type") == "session-owner":
                    self.whose = r["accountUuid"]
                self.title = r.get("customTitle", self.title)
                if NAME == "claude" and r.get("type") in ("user", "assistant"):
                    c = r["message"]["content"]
                    words = c if isinstance(c, str) else c[0].get("text", "")
                    who = "note" if r.get("isApiErrorMessage") else "user" if r["type"] == "user" else "agent"
                    self.said += [(who, words)] if words and not words.startswith("<task-notification>") else []
                elif p.get("type") in ("user_message", "agent_message"):
                    self.said.append(("user" if p["type"] == "user_message" else "agent", p["message"]))
                elif NAME == "agy":
                    self.count = r.get("step_index", 0)
                    self.said += [("user" if r["source"] == "USER" else "agent", r["content"])] if r["content"] and r["type"] != "GENERIC" else []
        except OSError:
            note("no record", path=self.record())
            print(f"No conversation found with session ID: {self.id}")
            self.code = 1


if __name__ == "__main__":
    if ARGS[:1] in (["--version"], ["-v"], ["-V"]):
        print(VERSION)
        sys.exit(0)
    if ARGS[:1] == ["update"]:
        sys.exit(0)
    code = {"claude": claude_quiet, "codex": codex_quiet, "agy": agy_quiet, "grok": grok}[NAME]()
    if code is None:
        if not (sys.stdin.isatty() and sys.stdout.isatty()):
            note("no terminal")
            print("no terminal", file=sys.stderr)
            code = 2
        else:
            code = Client().run()
    sys.exit(code)
