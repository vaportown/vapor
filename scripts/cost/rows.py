"""Made-up records in the forms and sizes of the three clients. No real words."""
import json, random, time

WORDS = "parser queue retry window ledger buffer socket shard token frame index route field cache merge probe".split()

def text(r, size):
    out, n = [], 0
    while n < size:
        w = r.choice(WORDS); out.append(w); n += len(w) + 1
    return " ".join(out)[:max(1, size)]

def lines(r, size, width=70):
    out, n = [], 0
    while n < size: l = text(r, r.randint(10, width)); out.append(l); n += len(l) + 1
    return "\n".join(out)

def stamp(t): return time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime(t))

def claude(r, avg):
    """Rows of a working session, forever. Their mean size is about `avg` bytes."""
    base = lambda kind, m, **k: {"parentUuid": "0", "isSidechain": False, "type": kind, "message": m, "timestamp": stamp(time.time()), "sessionId": "0", "cwd": "/work/app", **k}
    n = 0
    while True:
        n += 1; i = f"toolu_{r.random()}"
        if n % 4 == 1:
            yield base("assistant", {"role": "assistant", "content": [{"type": "thinking", "thinking": text(r, 300), "signature": "x" * 400}]})
            yield base("assistant", {"role": "assistant", "content": [{"type": "text", "text": text(r, 400)}]})
        yield {"type": "api-request-blob", "data": "x" * int(avg * 1.6)}
        if n % 3:
            yield base("assistant", {"role": "assistant", "content": [{"type": "tool_use", "id": i, "name": "Bash", "input": {"command": "cargo test " + text(r, 60), "description": text(r, 40)}}]})
            out = lines(r, int(avg * .5))
            yield base("user", {"role": "user", "content": [{"type": "tool_result", "tool_use_id": i, "content": out, "is_error": False}]}, toolUseResult={"stdout": out, "stderr": "", "interrupted": False, "isImage": False})
        else:
            path, old, new = f"/work/app/src/{r.choice(WORDS)}.rs", lines(r, 200), lines(r, 300)
            yield base("assistant", {"role": "assistant", "content": [{"type": "tool_use", "id": i, "name": "Edit", "input": {"file_path": path, "old_string": old, "new_string": new}}]})
            hunk = {"oldStart": 1, "oldLines": 9, "newStart": 1, "newLines": 9, "lines": [" same"] + ["-" + l for l in old.split("\n")] + ["+" + l for l in new.split("\n")]}
            yield base("user", {"role": "user", "content": [{"type": "tool_result", "tool_use_id": i, "content": "The file has been updated."}]}, toolUseResult={"filePath": path, "oldString": old, "newString": new, "originalFile": lines(r, int(avg)), "structuredPatch": [hunk]})

def codex(r, avg):
    row = lambda kind, p: {"timestamp": stamp(time.time()), "ordinal": 1, "type": kind, "payload": p}
    item = lambda i: row("event_msg", {"type": "item_completed", "thread_id": "0", "turn_id": "0", "item": i, "started_at_ms": 1, "completed_at_ms": 2})
    n = 0
    while True:
        n += 1
        yield row("response_item", {"type": "reasoning", "id": "0", "summary": [], "encrypted_content": "x" * int(avg)})
        yield item({"type": "Reasoning", "id": "0", "summary_text": [], "raw_content": []})
        if n % 5 == 1: yield item({"type": "AgentMessage", "id": "0", "content": [{"type": "Text", "text": text(r, 400)}], "phase": "commentary"})
        out = lines(r, int(avg * 1.8))
        yield row("response_item", {"type": "custom_tool_call", "id": "0", "name": "exec", "input": text(r, 200)})
        yield row("response_item", {"type": "custom_tool_call_output", "id": "0", "output": [{"type": "input_text", "text": out}]})
        if n % 4:
            yield item({"type": "CommandExecution", "id": "0", "command": ["/bin/zsh", "-lc", "cargo test " + text(r, 60)], "cwd": "file:///work/app", "parsed_cmd": [{"type": "unknown", "cmd": "cargo test"}], "source": "agent", "status": "completed", "aggregated_output": out, "exit_code": 0})
        else:
            diff = "@@ -1,9 +1,9 @@\n same\n" + "\n".join("-" + l for l in lines(r, 200).split("\n")) + "\n" + "\n".join("+" + l for l in lines(r, 300).split("\n")) + "\n"
            yield item({"type": "FileChange", "id": "0", "status": "completed", "changes": {f"/work/app/src/{r.choice(WORDS)}.rs": {"type": "update", "unified_diff": diff, "move_path": None}}})
        yield row("event_msg", {"type": "token_count", "info": {"total_token_usage": {"input_tokens": 1}}})
        yield row("token_usage_record", {"thread_id": "0", "usage": {"input_tokens": 1}})

def agy(r, avg):
    n = 0
    while True:
        step = lambda kind, **k: {"step_index": n, "source": "MODEL", "type": kind, "status": "DONE", "created_at": stamp(time.time())[:19] + "Z", **k}
        yield step("PLANNER_RESPONSE", thinking=text(r, 400), content=text(r, 200), tool_calls=[{"name": "run_command", "args": {"CommandLine": "cargo test " + text(r, 60), "Cwd": "/work/app"}}])
        n += 1
        yield step("GENERIC", content="Created At: 2026-12-22T10:00:00Z\nCompleted At: 2026-12-22T10:00:01Z\nCommand exited with code 0.\nCommand output:\n" + lines(r, int(avg * 1.5)))
        n += 1

MAKE = {"claude": claude, "codex": codex, "antigravity": agy}
KINDS = ["claude"] * 5 + ["codex"] * 4 + ["antigravity"] + ["claude"] * 15 + ["codex"] * 10 + ["antigravity"] * 5   # the first ten write
DAY = 0x01a29d318d00

def talk(n): return f"01a29d31-8d00-7000-8000-{n:012x}"

def place(home, n):
    kind, i = KINDS[n], talk(n)
    return {"claude": f"{home}/.claude/projects/-work-app/{i}.jsonl",
            "codex": f"{home}/.codex/sessions/2026/12/22/rollout-2026-12-22T10-00-00-{i}.jsonl",
            "antigravity": f"{home}/.gemini/antigravity-cli/brain/{i}/.system_generated/logs/transcript_full.jsonl"}[kind]

def dump(row): return json.dumps(row, separators=(",", ":"), ensure_ascii=False).encode() + b"\n"
