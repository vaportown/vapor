# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Replay a Mission through the shipped daemon, Rex command, provider wrapper, and Trail."""
import argparse
from contextlib import closing
import datetime
import hashlib
import json
import os
from pathlib import Path
import runpy
import shutil
import signal
import sqlite3
import subprocess
import sys
import tempfile
import time
import uuid

http = runpy.run_path(str(Path(__file__).with_name("test-trail.py")))
request = http["request"]


def missing(sock, method, path, body=None):
    connection = http["UnixHTTP"](sock)
    try:
        connection.request(method, path, body=json.dumps(body) if body else None, headers={"Content-Type":"application/json"})
        response = connection.getresponse()
        assert response.status == 404, (path, response.status)
        response.read()
    finally:
        connection.close()


def eventually(fn, description, duration=30):
    end = time.monotonic() + duration
    while time.monotonic() < end:
        value = fn()
        if value:
            return value
        time.sleep(0.1)
    raise AssertionError(description)


def executable(path, contents):
    path.write_text("#!" + sys.executable + "\n" + contents)
    path.chmod(0o700)


def delayed_verifier(directory, home):
    """Observe the packaged reader and coordinate the synthetic writes in a private copy."""
    stage = home / "digest-release"
    stage.mkdir(mode=0o700)
    for name in ("vapor", "vapord", "vapor-plugin-host"):
        shutil.copy2(directory / name, stage / name)
    trail, = directory.glob("vapor-trail-*")
    shutil.copy2(trail, stage / "verify-trail")
    # Most reads must go straight to the packaged binary. Starting a second
    # Python interpreter for each ordinary read can use the refresh window
    # while another reader is deliberately held at verification.
    launcher = stage / trail.name
    launcher.write_text("""#!/bin/sh
case "$1" in
    summary-verify|summary-input)
        if [ -f "$HOME/block-$1" ]; then exec "${0%/*}/observe-trail" "$@"; fi ;;
    mission-receipt) exec "${0%/*}/observe-trail" "$@" ;;
esac
exec "${0%/*}/verify-trail" "$@"
""")
    launcher.chmod(0o700)
    executable(stage / "observe-trail", """import json, os, subprocess, sys, time
from pathlib import Path
program = Path(__file__).with_name("verify-trail")
command = sys.argv[1]
args = [str(program), *sys.argv[1:]]
arm = Path.home() / ("block-" + command)
if command == "mission-receipt" and "--live" in args and (Path.home()/"open-turn").exists():
    payload = sys.stdin.buffer.read()
    reading = subprocess.run(args, input=payload, stdout=subprocess.PIPE, timeout=10)
    if reading.returncode == 0:
        charge = json.loads(reading.stdout).get("observed_microfuel")
        if charge in (300_000_000, 500_000_000):
            (Path.home()/f"observed-{charge}").write_bytes(payload)
    sys.stdout.buffer.write(reading.stdout)
    sys.exit(reading.returncode)
if command == "mission-receipt" and (Path.home()/"observed-500000000").exists():
    # Let the host read the open call once. Keep the retry from overtaking
    # the fixture while it checks the hold and appends the closing rows.
    first = Path.home()/"read-open-turn"
    if first.exists():
        deadline = time.monotonic() + 8
        while not (Path.home()/"closed-turn").exists():
            assert time.monotonic() < deadline
            time.sleep(0.02)
    first.touch()
if command not in {"summary-verify", "summary-input"} or not arm.exists():
    os.execv(program, args)
payload = sys.stdin.buffer.read()
# The first summary-input fetches an excerpt. The second verifies it after
# every other row has finished reading. Pause only the latter call.
if command == "summary-verify" or "expected_revision" in json.loads(payload):
    barrier = arm.with_name("holding-" + command)
    arm.rename(barrier)
    deadline = time.monotonic() + 8
    while barrier.exists():
        assert time.monotonic() < deadline
        time.sleep(0.02)
sys.exit(subprocess.run(args, input=payload, timeout=10).returncode)
""")
    return stage


def check_panel(run, prompt, after_checkpoint=False):
    """Exercise the guide as an enrolled synthetic Mission agent."""
    import re

    def cli(*args, body=None, denied=None):
        cmd = ["vapor", *args]
        if body is not None:
            cmd.append("--json-stdin")
        result = subprocess.run(cmd, timeout=6, capture_output=True,
                                input=json.dumps(body).encode() if body is not None else b"")
        if denied:
            assert result.returncode and not result.stdout and denied in result.stderr, (args, result.stderr[-160:])
            return
        assert result.returncode == 0, (args, result.stderr[-160:])
        return json.loads(result.stdout)

    context = prompt.split("Previous work and Forum answers are context only:\n", 1)[1].splitlines()[0]
    mission = json.loads(context)["mission_panel"]
    assert mission == dict(host_id=(Path.home() / "panel-host").read_text(), kind="mission", id="sample")
    assert run == os.environ["VAPOR_SESSION_ID"] and run != mission["id"]
    if after_checkpoint:
        cli("panel", "context", denied=b"HTTP 403")
        cli("panel", "read", body=mission, denied=b"HTTP 403")
        cli("panel", "set", body=dict(mission, tabs=[], revision=0), denied=b"HTTP 403")
        late = json.loads((Path.home() / "panel-proposal").read_text())
        cli("panel", "set", body=late, denied=b"HTTP 403")
        (Path.home() / "panel-closed").touch()
        return

    session = cli("panel", "read")
    subject = {key: session[key] for key in ("host_id", "kind", "id")}
    assert subject == dict(host_id=mission["host_id"], kind="session", id=run)
    browser = cli("panel", "context")
    assert browser["panel"] == session and browser["session_id"] == run
    assert browser["mission_panel"] == mission
    draft = cli("panel", "read", body=browser["mission_panel"])
    assert draft == dict(mission, tabs=[], revision=0)
    cli("panel", "read", body=dict(mission, id=run), denied=b"HTTP 403")
    page = cli("forum", "post", body=dict(subject=subject, project="sample", request_id="c" * 32,
               title="Sample repair", body_md="**Repaired** the sample. See the saved guide."))
    link = cli("links", "save", body=dict(subject=subject, url="https://example.org/sample",
               title="Repair guide", format="article", markdown="## Repair"))
    guide = subprocess.check_output(["vapor", "guide"], timeout=6, text=True)

    def example(app, target=None):
        tabs = [json.loads(value) for value in re.findall(r"`({[^\n`]+})`", guide) if '"app":"' + app + '"' in value]
        tab, = tabs
        assert tab["pinned"] is True
        return tab if target is None else dict(tab, target=target)

    forum = example("forum", page["thread_id"])
    sources = example("links", link["id"])
    first = dict(draft, tabs=[forum], focus=forum["id"])
    saved = cli("panel", "set", body=first)
    assert saved == dict(first, revision=1)
    cli("panel", "set", body=dict(first, id=run), denied=b"HTTP 403")
    cli("panel", "set", body=dict(draft, tabs=[sources]), denied=b"HTTP 409")
    fresh = cli("panel", "read", body=mission)
    assert fresh == saved
    updated = dict(fresh, tabs=[*fresh["tabs"], sources], focus=sources["id"])
    assert cli("panel", "set", body=updated) == dict(updated, revision=2)
    current = cli("panel", "read", body=mission)
    assert current == dict(updated, revision=2)
    proposal = example("custom")
    offer = dict(current, tabs=[*current["tabs"], proposal])
    cli("panel", "set", body=dict(offer, id=run), denied=b"HTTP 403")
    saved = cli("panel", "set", body=offer)
    assert saved == dict(offer, revision=3) and cli("panel", "set", body=offer) == saved
    forged = dict(proposal, title="Custom app", target="0"*32)
    cli("panel", "set", body=dict(saved, tabs=[forum, sources, forged]), denied=b"HTTP 403")
    assert cli("panel", "read", body=mission) == saved and cli("panel", "read") == session
    (Path.home() / "panel-proposal").write_text(json.dumps(dict(saved, focus=proposal["id"])))


def replay(directory, spare=False, digest=False, automatic=False, grouped_prompts=None, keep=False,
           limits=False, edit=False, edit_namespace=None, fuel=False):
    if edit_namespace is not None:
        if not edit:
            raise RuntimeError("Only the edit replay uses a personal CLI")
        guard = Path(__file__).with_name("test-selection-disclosure.py")
        runpy.run_path(str(guard))["check_namespace"](edit_namespace)
    directory = directory.resolve()
    with tempfile.TemporaryDirectory(prefix="vm-") as temporary:
        home = Path(temporary).resolve()
        if fuel:
            (home/"open-turn").write_text(str(Path(__file__).with_name("test-mission-fuel.py").resolve()))
        if digest or fuel:
            directory = delayed_verifier(directory, home)
        sock = home / "v.sock"
        project = home / "src" / "sample"
        (project / ".git").mkdir(parents=True)
        profile = home / "claude-profile"
        profile.mkdir()
        tools = home / "bin"
        tools.mkdir()
        executable(tools / "rex", """import json, os, subprocess, sys, time
from pathlib import Path
args=sys.argv[1:]
if args[:2]==["session","ls"]:
    print("[]")
elif args[:2] == ["do", "-e"] and "session.set_block_label" in args[2]:
    assert args[args.index("--args") + 1] == "-"
    panes = json.load(sys.stdin)["panes"]
    for row in panes:
        if row["block"] == "block:automatic":
            out = Path.home() / "presented.json"
            history = json.loads(out.read_text()) if out.exists() else []
            tmp = out.with_suffix(".tmp")
            tmp.write_text(json.dumps(history + [row]))
            tmp.replace(out)
    written = [i for i, row in enumerate(panes) if "title" in row]
    print(json.dumps({"labels":len(written), "written":written}))
elif args[:2]==["session","new"]:
    cwd=args[args.index("--cwd")+1]
    command=args[args.index("--")+1:]
    assert command[0]=="/usr/bin/env" and command[-2]=="--task"
    with (Path.home()/"wrapper.log").open("ab") as log:
        child=subprocess.Popen(command,cwd=cwd,stdin=subprocess.DEVNULL,stdout=log,stderr=log,start_new_session=True)
    with (Path.home()/"wrappers").open("a") as f: print(child.pid,command[-1],file=f)
    deadline = time.monotonic()+15
    while (Path.home()/"hold-launch").exists():
        assert time.monotonic()<deadline, "launch acknowledgment was never released"
        time.sleep(0.025)
    print(json.dumps({"session_id":"fixture-rex","window_id":"win","block_id":"block"}))
elif args[:2]==["block","inspect"]:
    print(json.dumps({"child":{"pid":1}}))
else:
    print("{}")
""")
        executable(tools / "claude", """import datetime, json, os, re, subprocess, sys, time
from pathlib import Path
args=sys.argv[1:]
home=Path.home()
weekly=(home/"fixture-weekly").exists()
if args[:1]==["auth"]:
    plan={"subscriptionType":"max","planTier":"max_20x"} if weekly else {"subscriptionType":"pro"}
    status={"loggedIn":True,"apiProvider":"firstParty","authMethod":"claude.ai",
            "configDirectory":os.environ["CLAUDE_CONFIG_DIR"],"orgId":"fixture-org","accountId":"fixture-seat",**plan}
    switched=home/"fixture-switch"
    if switched.exists():
        change=json.loads(switched.read_text())
        if change.get("after",0):
            change["after"]-=1
            switched.write_text(json.dumps(change))
        else:
            status.update(change)
    print(json.dumps(status))
elif "/usage" in args and weekly:
    reset=datetime.datetime.fromtimestamp(int((home/"fixture-reset").read_text())+86400,datetime.timezone.utc)
    when=reset.strftime("%a at %I:%M%p (UTC)")
    body=("You are currently using your subscription to power your Claude Code usage\\n\\n"
          f"Current week (all models): 54% used · day 5 of 7 · resets {when}\\n\\n"
          f"Current week (Fable): 100% used · resets {when}")
    print(json.dumps({"type":"result","subtype":"success","is_error":False,"num_turns":0,"total_cost_usd":0,
                      "duration_api_ms":0,"modelUsage":{},"result":body}))
elif "/usage" in args and (home/"fixture-reset").is_file():
    reset=datetime.datetime.fromtimestamp(int((home/"fixture-reset").read_text()),datetime.timezone.utc)
    print(json.dumps({"type":"result","num_turns":0,"total_cost_usd":0,"duration_api_ms":0,"modelUsage":{},
        "usage":{"input_tokens":0,"output_tokens":0},"result":"Current session: 32% used · resets "+reset.strftime("%I:%M%p").lower()+" (UTC)"}))
elif "--max-budget-usd" in args:
    if (home/"edit-case").is_file():
        import runpy
        runpy.run_path((home/"edit-case").read_text())["harness"](args, home)
        sys.exit(0)
    assert args[args.index("--model")+1] == "claude-sonnet-4-6"
    assert args[args.index("--effort")+1] == ("max" if (home/"summary-max").exists() else "low")
    assert "--no-session-persistence" in args and args[args.index("--max-turns")+1] == "1"
    material=json.loads(sys.stdin.read().splitlines()[-1])
    if material["turn"]==3:
        assert material["request"]=="Draft the announcement." and material["response"]=="Drafted the news."
        assert material["current_chapter"]=="The sample passed both checks."
    elif material["request"]=="Review the diagrams.":
        response=material["response"]
        assert material["turn"]==2 and response.startswith("Reviewed the second sample.")
        assert len(material["request"].encode())+len(response.encode()) <= 2048
        assert re.findall(r"diagram: S([0-9]{2})",response)==[f"{n:02}" for n in range(1,33)]
        assert "graph LR" not in response
    else:
        expected="Reviewed the second sample." if material["turn"]==2 else "Checked the sample."
        assert material["request"] == "Review the sample." and material["response"] == expected
    assert "SENSITIVE TOOL TEXT" not in str(material) and "Private" not in str(material)
    with (home/"digest-operating-calls").open("a") as count: print(material["turn"],file=count)
    until=time.monotonic()+20
    while (home/"observe-first-preview").exists():
        assert time.monotonic()<until
        time.sleep(0.05)
    result={"turn_summary":"Checked the sample.","chapter_summary":"The sample passed verification.",
        "chapter_title":"Sample verification","finalized_chapter":None,
        "starts_chapter":material["turn"]==1,"outcome":"done","asks":[]}
    if material["turn"]==1 and (home/"missing-title").exists():
        result["chapter_title"]=""
    if material["turn"]==2:
        result.update(turn_summary="The second sample passed.",chapter_title="Sample rerun",chapter_summary="The sample passed both checks.")
        if (home/"missing-title").exists():
            result.update(finalized_chapter={"title":"Unexpected close","summary":"This chapter must not replace history."})
    if material["turn"]==3:
        result.update(starts_chapter=True,turn_summary="Drafted the news.",chapter_title="Release announcement",
            chapter_summary="The announcement is ready for editing.",
            finalized_chapter={"title":"Sample verified","summary":"The sample passed twice."})
    print(json.dumps({"type":"result","num_turns":1,"is_error":False,"subtype":"success","result":json.dumps(result),
        "modelUsage":{"claude-sonnet-4-6":{}},"usage":{"input_tokens":1000,"output_tokens":100,
        "cache_read_input_tokens":0,"cache_creation_input_tokens":0}}))
elif "stream-json" in args:
    model=(home/"fixture-model").read_text() if (home/"fixture-model").exists() else "claude-fable-5"
    message=json.loads(sys.stdin.readline())
    print(json.dumps({"type":"control_response","response":{"request_id":message["request_id"],"response":{
          "models":[{"value":model.split("-")[1],"resolvedModel":model,"supportedEffortLevels":["low","max"]}]}}}))
else:
    if (home/"keep-case").is_file():
        import runpy
        runpy.run_path((home/"keep-case").read_text())["harness"](args, home)
        sys.exit(0)
    assert args[args.index("--model")+1]=="claude-fable-5"
    assert args[args.index("--effort")+1]=="max"
    assert "Repair the sample project" in args[args.index("--")+1]
    ident=args[args.index("--session-id")+1]
    project=Path(os.environ["CLAUDE_CONFIG_DIR"])/"projects"/re.sub(r"[^A-Za-z0-9-]","-",os.getcwd())
    project.mkdir(parents=True,exist_ok=True)
    first = not (home/"native-run").exists()
    second = not first and not (home/"second-native").exists()
    third = not first and not second and not (home/"third-native").exists()
    if third:
        (home/"third-started").write_text(os.environ["VAPOR_TASK_ID"])
        deadline = time.monotonic()+30
        while not (home/"release-third").exists():
            assert time.monotonic()<deadline, "event pass did not resume"
            time.sleep(0.025)
    timestamp=datetime.datetime.now(datetime.timezone.utc).isoformat()
    # The release-event pass uses 500 fuel at the fixture model's reference price.
    usage = {"input_tokens": 400000, "output_tokens": 20000} if third else {"input_tokens": 105, "output_tokens": 11}
    rows=[{"type":"user","uuid":"prompt-"+ident,"timestamp":timestamp,"sessionId":ident,"message":{"content":"Repair the sample project"}},
          {"type":"assistant","uuid":"answer-"+ident,"timestamp":timestamp,"sessionId":ident,"message":{
            "id":"r-"+ident,"model":"claude-fable-5","usage":usage,
            "stop_reason":"end_turn","content":[{"type":"text","text":"Repaired fixture."}]}}]
    if third and (home/"open-turn").exists():
        import runpy
        runpy.run_path((home/"open-turn").read_text())["correct"](home,project/(ident+".jsonl"),rows)
    else:
        (project/(ident+".jsonl")).write_text("".join(json.dumps(row)+chr(10) for row in rows))
    run=os.environ["VAPOR_TASK_ID"]
    if first:
        if (home/"panel-script").is_file():
            import runpy
            check_panel = runpy.run_path((home/"panel-script").read_text())["check_panel"]
            check_panel(run, args[args.index("--")+1])
        (home/"native-run").write_text(run)
    elif second:
        assert "Favor paper white" in args[args.index("--")+1], "owner answer missing from next prompt"
        (home/"second-native").write_text(run)
    elif third:
        assert "review-published-17" in args[args.index("--")+1], "exact event missing in next prompt"
        (home/"third-native").write_text(run)
        # Keep this child alive after a complete turn crosses the budget.
        # A wrapper that only settles on natural exit will let it continue.
        time.sleep(20)
        (home/"continued-after-crossing").touch()
    else:
        assert not (home/"funded-native").exists(), "duplicate funded pass"
        (home/"funded-native").write_text(run)
    deadline=time.monotonic()+30
    while not (home/"allow-checkpoint").is_file() and time.monotonic()<deadline: time.sleep(0.1)
    assert (home/"allow-checkpoint").is_file()
    wake={"kind":"event","key":"review.published"} if second else {"kind":"manual"}
    if first:
        cmd=["vapor","mission","ask-question","--text","Which color should lead?"]
        question=json.loads(subprocess.check_output(cmd,text=True))["id"]
        assert json.loads(subprocess.check_output(cmd,text=True))["id"]==question
        wake={"kind":"question","question_id":question}
    subprocess.run(["vapor","mission","checkpoint","--json-stdin"],text=True,input=json.dumps({
      "run_id":run,"result":"Repaired fixture with one priced response.","goals":[{"title":"Repair sample","done":True}],
      "next_wake":wake,"next_work_class":"complex" if first else None}),check=True,timeout=12)
    if first and (home/"panel-script").is_file():
        check_panel(run, args[args.index("--")+1], after_checkpoint=True)
""")
        env = {
            "HOME": str(home),
            "PATH": os.pathsep.join([str(tools), str(directory), str(Path(sys.executable).parent), os.defpath]),
            "TRAIL_DB": str(home / "trail.db"),
            "VAPOR_DAEMON_URL": "unix://" + str(sock),
            "TERM": "xterm",
        }
        if digest or keep:
            env["VAPOR_KERNEL"] = "on"
        if limits:
            env["VAPOR_MISSION_LIMIT_PREVIEW"] = "1"
        # A Mission agent needs a real session credential to edit its own tabs.
        # Enroll the wrapper against the disposable home's usual private store.
        lifecycle = not (spare or digest or automatic or keep or edit)
        state = home / ".local/share/vapor" if keep or edit or lifecycle else home
        state.mkdir(parents=True, exist_ok=True)
        daemon_args = [directory / "vapord", "--socket", sock, "--state", state / "pool.json", "--probe-interval-secs", "0"]
        if edit_namespace is not None:
            daemon_args.extend(["--listen", "127.0.0.1:7845"])
        with (home / "daemon.log").open("w+") as log:
            daemon = subprocess.Popen(daemon_args, env=env, stdout=log, stderr=log)
            try:
                eventually(sock.exists, "daemon did not listen")
                host = request(sock, "GET", "/v1/missions")["host"]
                brief = {"title":"Sample","project":"sample","cwd":str(project),"instructions":"Repair the sample project",
                         "work_class":"taste","daily_microfuel":500000000,"estimate_microfuel":1000000,
                         "capacity_microfuel":500000000,"wake":{"kind":"manual"}}
                def command(action, revision, request_id):
                    return request(sock, "POST", "/v1/missions/commands", {
                        "host":host,"mission_id":"sample","action":action,
                        "request_id":request_id,"expected_revision":revision})
                def view():
                    return request(sock, "GET", "/v1/missions/sample")
                def history():
                    return request(sock, "GET", "/v1/missions/sample/passes")["passes"]
                if edit:
                    recover = runpy.run_path(str(Path(__file__).with_name("test-mission-edit.py")))["replay"](
                        directory, home, env, sock, host, profile, seed_calibration, http["UnixHTTP"],
                        brief, command, view, history, person_cli=edit_namespace is not None)
                    daemon.terminate()
                    assert daemon.wait(timeout=10) == 0
                    daemon = subprocess.Popen(daemon_args, env=env, stdout=log, stderr=log)
                    eventually(sock.exists, "Mission host did not restart")
                    recover()
                    return
                if keep:
                    check = Path(__file__).with_name("test-mission-keep.py").resolve()
                    (home/"keep-case").write_text(str(check))
                    recover = runpy.run_path(str(check))["replay"](
                        directory, home, env, sock, host, profile, eventually, request, limits=limits)
                    daemon.terminate()
                    assert daemon.wait(timeout=10) == 0
                    daemon = subprocess.Popen(daemon_args, env=env, stdout=log, stderr=log)
                    eventually(sock.exists, "Mission host did not restart")
                    recover()
                    if limits:
                        daemon.terminate()
                        assert daemon.wait(timeout=10) == 0
                        env.pop("VAPOR_MISSION_LIMIT_PREVIEW")
                        daemon = subprocess.Popen(daemon_args, env=env, stdout=log, stderr=log)
                        eventually(sock.exists, "Mission host did not restart without limit edits")
                        recover(disabled=True)
                    return
                if digest or automatic:
                    runpy.run_path(str(Path(__file__).with_name("test-turn-system-mission.py")))["replay"](
                        directory, home, env, sock, host, profile, seed_calibration, eventually, http["UnixHTTP"],
                        automatic=automatic, grouped_prompts=grouped_prompts)
                    return
                if spare:
                    replay_spare(directory, home, env, sock, host, brief, profile)
                    return
                brief.update(daily_microfuel=0, capacity_microfuel=450_000_000, estimate_microfuel=200_000_000)
                (home / "panel-script").write_text(str(Path(__file__).resolve()))
                (home / "panel-host").write_text(host)
                created = command({"kind":"create","brief":brief}, 0, "create")
                command({"kind":"wake"}, created["revision"], "wake")
                command({"kind":"wake"}, created["revision"], "wake")
                run = eventually(lambda:view()["active_run_id"], "did not reserve fuel")
                assert len(history()) == 1 and history()[0]["state"] == "waiting_for_route_or_capacity"
                assert not (home / "wrappers").exists()
                # A stopped daemon reopens the reserved pass and reuses its original ID.
                daemon.terminate()
                assert daemon.wait(timeout=10) == 0
                daemon = subprocess.Popen(daemon_args, env=env, stdout=log, stderr=log)
                eventually(sock.exists, "daemon did not restart")
                assert view()["active_run_id"] == run
                request(sock, "POST", "/v1/accounts", {
                    "id":"claude:fixture","label":"Fixture","provider":"claude","host_id":None,"pinned_host":None,
                    "config_dir":str(profile),"readiness":"ready","usage":None,"active_sessions":0,
                    "active_frontier_sessions":0,"supports_images":True})
                eventually((home/"native-run").exists, "supervised provider did not start")
                assert (home/"native-run").read_text() == run
                assert history()[0]["launch_claimed"]
                command({"kind":"pause"}, view()["revision"], "pause")
                assert view()["active_run_id"] == run
                (home/"allow-checkpoint").touch()
                def settled():
                    passes=history()
                    return passes[0] if passes and passes[0]["actual_microfuel"] is not None else None
                completed=eventually(settled, "terminal wrapper and complete receipts did not settle", 75)
                assert completed["state"] == "measured" and completed["actual_microfuel"] > 0
                assert (home / "panel-closed").is_file(), "paused pass retained access to Mission tabs"
                assert completed["price_basis"] == "models.dev/2026-12-13/standard-text-v1", completed
                assert completed["checkpoint"]["goals"][0]["done"]
                assert completed["routes"][0]["requested_model"] == "claude-fable-5"
                assert completed["routes"][0]["observed_model"] == "claude-fable-5"
                assert view()["status"] == "paused" and view()["active_run_id"] is None
                assert len(history()) == len((home/"wrappers").read_text().splitlines()) == 1
                question=completed["checkpoint"]["next_wake"]["question_id"]
                path="/v1/forum/questions/"+question
                assert request(sock,"GET",path+"?project=sample")["question"].get("answer") is None
                missing(sock,"GET",path+"?project=unrelated")
                missing(sock,"POST",path+"/answer?project=unrelated",{"answer":"wrong project"})
                request(sock,"POST",path+"/answer?project=sample",{"answer":"Favor paper white"})
                assert view()["active_run_id"] is None
                command({"kind":"resume"},view()["revision"],"resume")
                eventually((home/"second-native").exists,"answered question did not wake the resumed Mission")
                def both_settled():
                    passes=history()
                    return len(passes)==2 and all(p["actual_microfuel"] for p in passes)
                eventually(both_settled,"second pass did not settle",75)
                assert view()["brief"]["wake"]=={"kind":"event","key":"review.published"}
                assert view()["brief"]["work_class"]=="taste"
                assert history()[0]["state"]=="measured"
                assert history()[0]["work_class"]=="complex"
                # spec[verify trigger.overlap.no-second-session+2]
                # Race the supported event wake with a delayed Rex acknowledgment.
                # The remaining balance could fund another reservation.
                (home/"hold-launch").touch()
                event={"kind":"signal","key":"review.published","event_id":"review-published-17"}
                revision=view()["revision"]
                command(event,revision,"publish")
                command(event,revision,"publish")
                eventually((home/"third-started").exists, "event pass did not start")
                live = view()
                current = live["active_run_id"]
                assert current and current == (home/"third-started").read_text()
                assert live["balance_microfuel"] >= brief["estimate_microfuel"]
                again = dict(event, event_id="review-published-18")
                pending = command(again, live["revision"], "while-launching")
                assert pending["pending_wake"] and pending["active_run_id"] == current
                (home/"hold-launch").unlink()
                overrun = home / ".local/state/vapor/mission-runs" / current
                eventually((overrun/"rex").exists, "the host did not acknowledge this pass")
                daemon.terminate()
                assert daemon.wait(timeout=10) == 0
                daemon = subprocess.Popen(daemon_args, env=env, stdout=log, stderr=log)
                eventually(sock.exists, "daemon did not restart with a live pass")
                repeated = command(again, view()["revision"], "replay-while-running")
                assert repeated["active_run_id"] == current
                assert len(history()) == len((home/"wrappers").read_text().splitlines()) == 3
                (home/"release-third").touch()
                eventually((home/"third-native").exists,"named event did not reach the native provider")
                if fuel:
                    runpy.run_path((home/"open-turn").read_text())["settle"](
                        home, overrun, view, history, eventually)
                    return
                def all_settled(count):
                    passes=history()
                    return len(passes)==count and all(p["actual_microfuel"] for p in passes)
                eventually(lambda: all_settled(3),"event-driven pass did not settle",75)
                # spec[verify mission.fuel.stop]
                assert not (home/"continued-after-crossing").exists(), "the over-budget child kept running"
                assert (home/"third-native").read_text() == current
                owner = (overrun/"wrapper").read_text()
                assert (overrun/"fuel-stop").read_text() == f"{overrun.name}/{owner}"
                assert (overrun/"finished").read_bytes() == b"failed", "a live stop must report interruption"
                assert history()[0]["actual_microfuel"] == 500_000_000
                stopped, second, first = history()
                assert stopped["fuel_stop_requested"] is True
                assert second["fuel_stop_requested"] is first["fuel_stop_requested"] is False
                result = stopped["checkpoint"]["result"]
                assert result.startswith("Vapor requested a stop") and "fuel budget" in result
                assert "before recording its checkpoint" in result and result == view()["last_result"]
                assert view()["brief"]["wake"]=={"kind":"manual"}
                assert len((home/"wrappers").read_text().splitlines())==3
                spent = sum(p["actual_microfuel"] for p in history())
                balance = brief["capacity_microfuel"] - spent
                assert balance < 0 and view()["balance_microfuel"] == balance

                waiting = command({"kind": "wake"}, view()["revision"], "after-overrun")
                assert waiting["pending_wake"] and waiting["active_run_id"] is None
                # A zero refill leaves no affordable start time. Check the saved
                # schedule after the wake instead of racing the scheduler thread.
                with closing(sqlite3.connect((state / "vapor.db").as_uri() + "?mode=ro", uri=True)) as db:
                    eligibility = db.execute(
                        "SELECT due, affordable_at FROM mission_records WHERE host=? AND id=?",
                        (host, waiting["id"]),
                    ).fetchone()
                    assert eligibility == (None, None), eligibility

                estimate = brief["estimate_microfuel"]
                grant = {"kind": "grant", "microfuel": estimate - balance}
                funded = command(grant, waiting["revision"], "fund-next-pass")
                assert funded["balance_microfuel"] == estimate
                assert command(grant, waiting["revision"], "fund-next-pass") == funded
                eventually(lambda: all_settled(4), "the funded wake did not settle exactly once", 75)
                final = history()[0]
                assert (home/"funded-native").read_text() == final["id"]
                assert final["reserved_microfuel"] == estimate
                assert final["fuel_stop_requested"] is False
                assert history()[1]["fuel_stop_requested"] is True
                assert view()["balance_microfuel"] == estimate - final["actual_microfuel"]
                assert len((home/"wrappers").read_text().splitlines()) == 4
            except BaseException:
                log.flush()
                print((home / "daemon.log").read_text()[-3000:], file=sys.stderr)
                if (home/"wrapper.log").exists():
                    print((home/"wrapper.log").read_text(errors="replace")[-3000:],file=sys.stderr)
                raise
            finally:
                (home/"allow-checkpoint").touch()
                if daemon.poll() is None:
                    daemon.terminate()
                    daemon.wait(timeout=10)
                # Each fixture wrapper owns a process group. Signal only children of this isolated home.
                if (home/"wrappers").is_file():
                    for saved in (home/"wrappers").read_text().splitlines():
                        pid, run = saved.split()
                        command = subprocess.run(["ps","-p",pid,"-o","command="],capture_output=True,text=True).stdout.split()
                        if command[-2:] != ["--task",run] or not any(Path(v).name == "vapor" for v in command):
                            continue
                        try:
                            os.killpg(int(pid),signal.SIGTERM)
                        except ProcessLookupError:
                            pass
    print("Verified Mission restart, account recovery, priced checkpoints, pause, Forum answer, per-goal route, event wake, and an overrun recovered by one grant.")


def seed_calibration(home, trail, alias, epoch, reset, label):
    """Write native Claude turns and matching quota readings through Trail's supported commands."""
    root = home / ("calibration-" + label)
    root.mkdir()
    sid = str(uuid.uuid4())
    rows = []
    meters = []
    def stamp(seconds):
        return datetime.datetime.fromtimestamp(seconds, datetime.timezone.utc).isoformat()

    for i in range(9):
        at = epoch - (8 - i) * 300
        # The daemon supplies the final current reading after verifying the login.
        if i < 8 or label == "stale":
            meters.append(dict(account=alias, provider="anthropic", bucket="primary", plan="pro",
                               at=at, reset=reset, used=4*i))
        if i:
            rows.extend([
                {"type":"user", "uuid":f"input-{i}", "sessionId":sid, "timestamp":stamp(at-2),
                 "message":{"content":"Play the example."}},
                {"type":"assistant", "uuid":f"output-{i}", "sessionId":sid, "timestamp":stamp(at-1),
                 "message":{"id":f"receipt-{label}-{i}", "model":"claude-fable-5",
                            "usage":{"input_tokens":4000,"output_tokens":0}, "stop_reason":"end_turn",
                            "content":[{"type":"text","text":"Played."}]}},
            ])
    (root / (sid + ".jsonl")).write_text("".join(json.dumps(row)+"\n" for row in rows))
    trail(["sync","--claude",str(root),"--account",alias])
    trail(["meter-batch"], meters)


def replay_spare(directory, home, env, sock, host, brief, profile):
    def trail(args, data=None):
        output = subprocess.check_output(
            [directory / "vapor", "trail", *args],
            env=env, timeout=20, input=json.dumps(data).encode() if data is not None else None,
        )
        return json.loads(output) if args[0] == "forecast" else None

    alias = hashlib.sha256(b'anthropic:["fixture-org","fixture-seat"]').hexdigest()
    epoch = int(time.time())
    reset = ((epoch + 1200) // 60) * 60
    (home / "fixture-reset").write_text(str(reset))

    def forecast(model, fuel):
        return trail(["forecast", "--account", alias, "--model", model, "--fuel", str(fuel)])

    def command(name, action, revision=0):
        return request(sock, "POST", "/v1/missions/commands", {
            "host": host, "mission_id": name, "action": action,
            "request_id": name + "-" + action["kind"], "expected_revision": revision,
        })

    def passes(name):
        return request(sock, "GET", "/v1/missions/" + name + "/passes")["passes"]

    def start(name, reserve, within_secs=1500):
        admission = dict(brief, spare_capacity={
            "interactive_reserve_microfuel": reserve * 1_000_000, "within_secs": within_secs,
        })
        created = command(name, {"kind": "create", "brief": admission})
        command(name, {"kind": "wake"}, created["revision"])

    def wait_for_refusal(name):
        def refused():
            rows = passes(name)
            return rows and rows[0]["state"] == "waiting_for_route_or_capacity" and rows[0]["retry_at_secs"]

        eventually(refused, "capacity check did not defer " + name)
        assert not (home / "wrappers").exists(), "Unqualified capacity launched a wrapper"
        item = request(sock, "GET", "/v1/missions/" + name)
        command(name, {"kind": "end"}, item["revision"])

    def set_model(model):
        (home / "fixture-model").write_text(model)
        # An updated provider CLI invalidates the cached capability list.
        os.utime(home / "bin" / "claude", None)

    request(sock, "POST", "/v1/accounts", {
        "id": "claude:fixture", "label": "Fixture", "provider": "claude", "host_id": None,
        "pinned_host": None, "config_dir": str(profile), "readiness": "ready", "usage": None,
        "active_sessions": 0, "active_frontier_sessions": 0, "supports_images": True,
    })
    seed_calibration(home, trail, alias, epoch - 4200, reset, "stale")
    stale = forecast("claude-fable-5", 2)
    assert stale["fit"] == "unknown" and stale["buckets"][0]["stale"] is True, stale
    start("stale", 1)
    wait_for_refusal("stale")

    seed_calibration(home, trail, alias, epoch, reset, "fresh")
    request(sock, "POST", "/v1/probe")
    known = forecast("claude-fable-5", 2)
    assert known["has_reference_price"] and known["fit"] == "yes", known
    meter, = known["buckets"]
    assert meter["stale"] is False and meter["reset_before_exhaustion_at_recent_pace"], meter
    assert meter["validation"]["held_out"] >= 3 and meter["resets_at"] == reset, meter

    start("distant-reset", 1, within_secs=60)
    wait_for_refusal("distant-reset")
    assert forecast("claude-fable-5", 10001)["fit"] == "no"
    start("reserve", 10000)
    wait_for_refusal("reserve")
    set_model("claude-fable-9999")
    assert forecast("claude-fable-9999", 2)["has_reference_price"] is False
    start("unpriced", 1)
    wait_for_refusal("unpriced")

    set_model("claude-fable-5")
    (home / "allow-checkpoint").touch()
    start("guide", 1)

    def measured():
        rows = passes("guide")
        return rows[0] if rows and rows[0]["state"] == "measured" else None

    receipt = eventually(measured, "qualified spare-capacity pass did not launch and settle", 75)
    assert receipt["actual_microfuel"] > 0, receipt
    assert receipt["price_basis"] == "models.dev/2026-12-13/standard-text-v1", receipt
    assert receipt["routes"][0]["requested_model"] == receipt["routes"][0]["observed_model"] == "claude-fable-5", receipt
    assert len((home / "wrappers").read_text().splitlines()) == 1
    print("Verified calibrated spare-capacity launch and measured settlement. Stale usage, a distant reset, "
          "insufficient reserve, and an unpriced model all deferred the pass.")


# The archive and release-budget jobs run this same list in isolated processes.
DEFAULT_CASES = ("lifecycle", "digest", "automatic", "spare", "keep", "edit", "fuel")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path, nargs="?", default=Path("target/debug"))
    parser.add_argument("--case", choices=(*DEFAULT_CASES, "limits", "all"), default="all")
    parser.add_argument("--grouped-prompts", type=int, choices=(33, 2048),
                        help="Exercise many prompts in one Codex turn with --case automatic. Requires Trail with grouped status support.")
    parser.add_argument("--edit-netns", type=int, metavar="PARENT_NETNS_INODE",
                        help="Exercise the packaged CLI inside a private Linux network namespace.")
    options = parser.parse_args()
    if options.edit_netns is not None and options.case != "edit":
        parser.error("--edit-netns requires --case edit")
    if options.grouped_prompts and options.case != "automatic":
        parser.error("--grouped-prompts requires --case automatic")
    for case in DEFAULT_CASES if options.case == "all" else (options.case,):
        if case == "lifecycle":
            replay(options.directory)
        elif case == "limits":
            replay(options.directory, keep=True, limits=True)
        elif case == "edit":
            replay(options.directory, edit=True, edit_namespace=options.edit_netns)
        elif case == "automatic":
            replay(options.directory, automatic=True, grouped_prompts=options.grouped_prompts)
        else:
            replay(options.directory, **{case: True})
