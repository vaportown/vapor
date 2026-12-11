# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Qualify local history with the exact packaged native reader and a synthetic conversation."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

extracted = Path(sys.argv[1]).resolve()
with tempfile.TemporaryDirectory(prefix="vapor-history-package-") as scratch:
    root = Path(scratch)
    ledger = root / "history.sqlite3"
    transcript = root / "rollout-synthetic.jsonl"
    fixture_prompt = "Compare the nightly forecasts."
    events = [
        ("session_meta", {"id":"sample-history"}),
        ("turn_context", {"turn_id":"turn","model":"sample-model"}),
        ("event_msg", {"type":"user_message","message":fixture_prompt}),
        ("response_item", {"type":"message","role":"assistant","phase":"final_answer","content":"Synthetic reply"}),
    ]
    transcript.write_text("".join(json.dumps({"timestamp":f"2026-10-01T12:00:0{i}.000Z","type":kind,"payload":payload}) + "\n"
                                  for i,(kind,payload) in enumerate(events)))
    def history_trail(*args, body=None):
        return json.loads(subprocess.check_output(
            [str(extracted / "vapor"),"trail","--db",str(ledger),*args],
            input=json.dumps(body) if body is not None else "",text=True,timeout=10))
    history_trail("sync","--codex",str(transcript),"--project","sample")
    exchange = history_trail("list")["exchanges"][0]
    page = history_trail("history-documents", body={"session_id":exchange["session_id"],
                         "exchange_ids":[exchange["id"]],"source":str(transcript)})
    assert page["version"] == 1 and page["source_kind"] == "human_prompt"
    assert len(page["documents"]) == 1 and page["documents"][0]["human_prompt"] == fixture_prompt
    assert "Synthetic reply" not in json.dumps(page)
    import_help = subprocess.check_output([str(extracted / "vapor"), "history", "import", "--help"], text=True, timeout=10)
    assert "--after SECONDS" in import_help and "--apply" in import_help
    denied = subprocess.run([str(extracted / "vapor"), "history", "import", "--after", "1", "--apply"],
                            env={**os.environ, "VAPOR_SESSION_ID":"synthetic-history-session"},
                            capture_output=True, text=True, timeout=10)
    assert denied.returncode != 0 and "person's local client" in denied.stderr
    print("Verified the packaged history command, session refusal and human-only native reader.")
