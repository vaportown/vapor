# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Qualify local history with the exact packaged native reader and a synthetic conversation."""
import hashlib
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import time

def installed_import(extracted, root, env, parent_namespace, prompt):
    if sys.platform != "linux" or parent_namespace <= 0 or os.stat("/proc/self/ns/net").st_ino == parent_namespace:
        raise RuntimeError("the local-person import test requires a separate network namespace")
    interfaces = {line.split(":")[0].strip() for line in Path("/proc/net/dev").read_text().splitlines()[2:]}
    if interfaces != {"lo"}:
        raise RuntimeError("the local-person import test requires only loopback")
    # The host and CLI perform normal local credential issuance/resolution in this empty home.
    proc = subprocess.Popen([extracted / "vapord", "--probe-interval-secs", "0"],
                            cwd=root, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        deadline = time.monotonic() + 10
        cli = [extracted / "vapor", "history"]
        def current():
            return subprocess.run([*cli, "prompts", "--query-stdin"], input='{"q":"","limit":10}', text=True,
                                  cwd=root, env=env, capture_output=True, timeout=3)
        while current().returncode:
            if proc.poll() is not None or time.monotonic() >= deadline:
                raise RuntimeError("the isolated local history endpoint did not become ready")
            time.sleep(0.05)
        assert not json.loads(current().stdout)["items"]
        def imported(*options):
            return json.loads(subprocess.check_output([*cli, "import", "--after", "1", "--before", "1900000000", *options],
                                                      cwd=root, env=env, timeout=20))
        assert imported()["admissible"] == 1
        assert not json.loads(current().stdout)["items"]
        assert imported("--apply")["changed"] == 1
        assert imported("--apply")["changed"] == 0
        saved = json.loads(current().stdout)["items"]
        assert len(saved) == 1 and prompt in saved[0]["excerpt"] and "Synthetic reply" not in json.dumps(saved)

        # spec[verify summary.turn.automatic] spec[verify routing.config.conditional-write+2]
        # These commands only use the default endpoint inside this private network.
        def settings(*args, body=None, reject=False):
            result = subprocess.run([extracted / "vapor", *args], cwd=root, env=env, capture_output=True,
                                    input=body if isinstance(body, str) else json.dumps(body) if body else "", text=True, timeout=12)
            if reject:
                assert result.returncode and not result.stdout
                return
            result.check_returncode()
            return json.loads(result.stdout)
        summaries = ("history", "auto-summaries")
        status = settings(*summaries, "status")
        assert not status["enabled"] and status["revision"] == 0
        host = status["host_id"]
        assert settings(*summaries, "models") == {"host_id":host, "availability":"sign_in", "models":[]}
        review = settings("routing", "review")
        assert review["host"] == host and not review["managed"] and prompt not in json.dumps(review)
        prefs = review["preferences"]
        updated = prefs | {"routine":list(reversed(prefs["routine"]))}
        edit = {"host":host, "expected":prefs, "preferences":updated}
        duplicate = '{"host":"earlier",' + json.dumps(edit)[1:]
        settings("routing", "set", "--if-unchanged-stdin", body=duplicate, reject=True)
        assert settings("routing", "review")["preferences"] == prefs
        assert settings("routing", "set", "--if-unchanged-stdin", body=edit) == {"saved":True}
        settings("routing", "set", "--if-unchanged-stdin", body=edit, reject=True)
        assert settings("routing", "review")["preferences"] == updated
        assert settings(*summaries, "status") == status
        guard = ("--if-host", host, "--if-revision", "0")
        settings(*summaries, "on", *guard, "--source", "all", "--daily-fuel", "2", "--turn-fuel", "1",
                 "--model", "sonnet", "--effort", "low", reject=True)
        declined = settings(*summaries, "off", *guard)
        assert not declined["enabled"] and declined["revision"] == 1
        assert settings(*summaries, "status") == declined
        assert status["fallbacks"] == [] and status["supported_fallbacks"] == ["codex", "agy", "opencode"]
        # This clean host has no helper credentials or eligible conversation.
        # A person can authorize future work without sending a turn.
        def configure(revision, *extra, reject=False):
            return settings(*summaries, "on", "--source", "all", "--daily-fuel", "20", "--turn-fuel", "2",
                            "--model", "sonnet", "--effort", "low", "--if-host", host, "--if-revision", str(revision),
                            *extra, reject=reject)
        configure(0, "--fallbacks", "codex", reject=True)
        configure(1, "--fallbacks", "opencode,codex", reject=True)
        assert settings(*summaries, "status") == declined
        saved = configure(1, "--fallbacks", "codex,agy,opencode")
        assert saved["enabled"] and saved["revision"] == 2 and saved["fallbacks"] == status["supported_fallbacks"]
        assert saved["subscription_estimates"] and not saved["over_turn_limit"]
        configure(2, reject=True)
        configure(1, "--fallbacks", "none", reject=True)
        assert settings(*summaries, "status") == saved
        cleared = configure(2, "--fallbacks", "none")
        assert cleared["enabled"] and cleared["revision"] == 3 and not cleared["fallbacks"]
        assert not cleared["subscription_estimates"]
        assert not settings(*summaries, "off", "--if-host", host, "--if-revision", "3")["enabled"]
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
    print("Verified isolated installed History dry-run, apply, idempotent retry and human-prompt readback.")


extracted = Path(sys.argv[1]).resolve()
with tempfile.TemporaryDirectory(prefix="vapor-history-package-") as scratch:
    root = Path(scratch)
    env = {"HOME": str(root), "PATH": str(Path(sys.executable).resolve().parent) + os.pathsep + os.defpath,
           "TMPDIR": str(root)}
    ledger = root / ".local/share/vapor-trail/trail.sqlite3"
    ledger.parent.mkdir(parents=True)
    transcript = root / ".codex/sessions/rollout-synthetic.jsonl"
    transcript.parent.mkdir(parents=True)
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
            input=json.dumps(body) if body is not None else "",env=env, cwd=root, text=True,timeout=10))
    history_trail("sync","--codex",str(transcript),"--project","sample")
    exchange = history_trail("list")["exchanges"][0]
    page = history_trail("history-documents", body={"session_id":exchange["session_id"],
                         "exchange_ids":[exchange["id"]],"source":str(transcript)})
    assert page["version"] == 1 and page["source_kind"] == "human_prompt"
    assert len(page["documents"]) == 1 and page["documents"][0]["human_prompt"] == fixture_prompt
    assert "Synthetic reply" not in json.dumps(page)
    import_help = subprocess.check_output([str(extracted / "vapor"), "history", "import", "--help"], env=env, cwd=root, text=True, timeout=10)
    assert "--after SECONDS" in import_help and "--apply" in import_help
    denied = subprocess.run([str(extracted / "vapor"), "history", "import", "--after", "1", "--apply"],
                            cwd=root, env={**env, "VAPOR_SESSION_ID":"synthetic-history-session"},
                            capture_output=True, text=True, timeout=10)
    assert denied.returncode != 0 and "person's local client" in denied.stderr
    print("Verified the packaged history command, session refusal and human-only native reader.")
    if len(sys.argv) == 3:
        if not __debug__:
            raise RuntimeError("Run package qualification with assertions enabled.")
        digest = hashlib.sha256(ledger.read_bytes()).digest()
        installed_import(extracted, root, env, int(sys.argv[2]), fixture_prompt)
        assert hashlib.sha256(ledger.read_bytes()).digest() == digest
        reply = Path(__file__).resolve().parents[1] / "crates/vapord/tests/fixtures/mixed_reply.py"
        subprocess.run([sys.executable, "-IB", reply, extracted, sys.argv[2]], timeout=75, check=True)
        # The same loopback-only namespace now has no listener. Keep a
        # session caller alive across the restart in a separate empty home.
        profile = root / "terminal-profile"
        profile.mkdir(mode=0o700)
        renewal = runpy.run_path(str(Path(__file__).with_name("test-terminal-profile.py")))
        renewal["exercise"](extracted / "vapor", profile, qualifier=None)
