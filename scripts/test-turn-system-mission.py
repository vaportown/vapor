# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Synthetic turn-summary Mission journey, invoked by test-mission-lifecycle.py."""
import hashlib
import json
import subprocess
import time


def replay(binaries, home, env, socket, host, profile, seed, eventually, connection):
    token=(home/"local-token").read_text().strip()

    def api(method,path,payload=None,expected_status=None):
        client=connection(socket)
        try:
            client.request(method,path,body=json.dumps(payload) if payload is not None else None,
                           headers={"Content-Type":"application/json","Authorization":"Bearer "+token})
            reply=client.getresponse()
            if expected_status is not None:
                assert reply.status==expected_status,(method,path,reply.status)
                reply.read()
                return None
            assert 200<=reply.status<300,(method,path,reply.status)
            return json.loads(reply.read())
        finally:
            client.close()

    trail_bin,=binaries.glob("vapor-trail-*")
    def trail(args,data=None):
        raw=subprocess.check_output([trail_bin,*args],env=env,input=json.dumps(data).encode() if data is not None else None)
        return json.loads(raw) if raw.strip().startswith(b"{") else None

    (home/"fixture-model").write_text("claude-sonnet-4-6")
    now=int(time.time())
    reset=(now+1200)//60*60
    (home/"fixture-reset").write_text(str(reset))
    api("POST","/v1/accounts",{"id":"claude:fixture","label":"Sample","provider":"claude","host_id":None,
        "pinned_host":None,"config_dir":str(profile),"readiness":"ready","usage":None,
        "active_sessions":0,"active_frontier_sessions":0,"supports_images":True})
    alias=hashlib.sha256(b'anthropic:["fixture-org","fixture-seat"]').hexdigest()
    seed(home,trail,alias,now,reset,"fresh")
    api("POST","/v1/probe")
    report=trail(["forecast","--account",alias,"--model","claude-sonnet-4-6","--fuel","2"])
    assert report["has_reference_price"] and report["fit"]=="yes",report

    native="00000000-0000-4000-8000-000000000011"
    source=home/".claude"/"projects"/"sample"/(native+".jsonl")
    source.parent.mkdir(parents=True)
    events=[
        {"type":"user","timestamp":"2026-10-01T12:00:01Z","uuid":"u1","sessionId":native,
         "message":{"role":"user","content":"Review the sample."}},
        {"type":"assistant","timestamp":"2026-10-01T12:00:02Z","uuid":"a1","sessionId":native,
         "message":{"id":"m1","role":"assistant","model":"claude-sonnet-4-6","stop_reason":"end_turn",
                    "content":[{"type":"text","text":"Checked the sample."}]}}]
    source.write_text("".join(json.dumps(row)+"\n" for row in events))
    trail(["sync","--claude",source])
    sid="claude:"+hashlib.sha256(("claude:"+native).encode()).hexdigest()[:24]
    indexed=trail(["chapters","--from-session",sid,"--expand","1"])
    eid=indexed["chapters"][0]["turns"][0]["exchange_id"]
    meta=trail(["summary-input"],{"session_id":sid,"exchange_id":eid,"metadata_only":True})
    assert meta["action"]=="ready",meta
    mission=api("POST","/v2/missions",{"request_id":"chapter-journey","start":{"prompt":{"text":"Summarize the sample."}}})["mission"]
    commands=f"/v2/missions/{mission}/commands"
    grant={"request_id":"digest","command":"turn.summarize","args":{"session_id":sid,"exchange_id":eid,
          "source_revision":meta["source_revision"],"context":"session_chapter_summaries","vendors":["claude"],
          "retain":"local_summaries","max_microfuel":1_000_000}}
    features={entry["name"] for entry in api("GET","/v2/meta")["features"]}
    with_grid="history-session-summaries-v1" in features
    bound_grid="history-session-summaries-v2" in features
    excerpts="history-reply-excerpt-v1" in features
    if with_grid:
        from urllib.parse import urlencode
        task=api("POST","/v1/sessions/adopt",{"pid":0,"host_id":host,"session_id":"digest-pane",
            "account_id":"claude:fixture","provider":"claude","native_session_id":native,"cwd":str(home)})
        route="/v1/history/chapters?"+urlencode({"task_id":task["id"],"host_id":host,"session_id":"digest-pane"})
        batch_path="/v1/history/session-summaries"
        selection={"task_id":task["id"],"session_id":"digest-pane"}
        def visible(row=selection):
            batch=api("POST",batch_path,{"host_id":host,"tasks":[row]})
            assert batch["host_id"]==host
            return batch["sessions"]
        def verify_binding(rows):
            assert all("trail_session_id" not in row for row in rows)
            if not bound_grid:
                return
            # A matching wrapper alone must not return another conversation's originals.
            wrong="claude:"+("0" * 24)
            assert visible(selection|{"trail_session_id":wrong})==[]
            assert visible(selection|{"trail_session_id":sid})==[row|{"trail_session_id":sid} for row in rows]
            if excerpts:
                assert visible(selection|{"trail_session_id":sid,"reply_excerpt":True})==[row|{"trail_session_id":sid} for row in rows]
        if excerpts:
            # spec[verify summary.final.fallback]
            assert bound_grid
            local=selection|{"trail_session_id":sid,"reply_excerpt":True}
            assert visible(selection|{"trail_session_id":sid})==[]
            assert visible(local|{"trail_session_id":"claude:"+"0"*24})==[]
            assert visible(local|{"session_id":"rebound"})==[]
            replies=visible(local)
            assert len(replies)==1 and replies[0]["source"]=="indexed_activity"
            assert replies[0]["reply_excerpt"]=={"turn":1,"exchange_id":eid,"summary":"Checked the sample."}
            assert replies[0]["latest_turn"]["exchange_id"]==eid
            assert "Review the sample." not in json.dumps(replies)
            assert not (home/"digest-operating-calls").exists()
        pause=home/"observe-first-preview"
        pause.touch()
        assert visible()==[]
    answer=api("POST",commands,grant)
    assert answer==api("POST",commands,grant)
    if with_grid:
        try:
            eventually((home/"digest-operating-calls").exists,"The fixture helper did not start",25)
            preview={"turn":1,"exchange_id":eid,"request":"Review the sample.","response":"Checked the sample."}
            pending=visible()
            verify_binding(pending)
            assert len(pending)==1 and pending[0]["source"]=="indexed_activity",pending
            assert pending[0]["pending_from"]==1 and pending[0]["pending_turn"]==preview,pending
            assert api("GET",route)["pending_turn"]==preview
            assert visible(selection|{"session_id":"rebound"})==[]
        finally:
            pause.unlink()
    def settled():
        effect=api("GET",f"/v2/missions/{mission}/requests/digest").get("effect") or {}
        return effect if effect.get("state") in ("ok","failed","unknown") else None
    effect=eventually(settled,"System Mission did not settle",55)
    assert effect["state"]=="ok",effect
    assert effect["result"]["microfuel"]==450_000 and effect["result"]["revision"]>0,effect
    assert effect["result"]["observation"]=={"policy":"turn.summarize@1","outcome":"done",
        "starts_chapter":True,"outstanding_questions":0},effect
    assert (home/"digest-operating-calls").read_text().splitlines()==["1"]
    assert "Checked the sample." not in json.dumps(effect)
    retained=[row for row in api("GET","/v1/history/prompts?q=sample")["items"] if row["session_id"]==sid]
    assert {row["kind"] for row in retained}=={"turn_summary","chapter_summary"},retained
    if with_grid:
        read=api("GET",route)
        assert read["state"]=="ready" and read["source"]=="supplied_digests",read
        assert read["latest_turn"]=={"turn":1,"exchange_id":eid,"summary":"Checked the sample."},read
        assert read["chapters"][0]["summary"]=="The sample passed verification."
        assert read["chapters"][0]["title"]=="Sample verification"
        summaries=visible()
        verify_binding(summaries)
        assert len(summaries)==1 and summaries[0]["chapter"]==read["chapters"][0]
        assert summaries[0]["latest_turn"]==read["latest_turn"]
        assert "pending_turn" not in summaries[0] and "Review the sample." not in json.dumps(summaries)
        assert visible(selection|{"session_id":"rebound"})==[]
        # A standing local grant covers only later turns. Registering it and replaying
        # an event must never start a subscription while unattended use is unqualified.
        policy_path="/v1/history/summary-grants"
        policy={"grant_id":"observe-sample","host_id":host,"record_id":task["id"],"wrapper_id":"digest-pane",
                "vendor":"claude","retention":"local_summaries","per_turn_microfuel":1_000_000,
                "total_microfuel":2_000_000,"turn_limit":1,"expires_at":now+900}
        assert api("POST",policy_path,policy)=={"state":"awaiting_qualification"}
        assert api("POST",policy_path,policy)=={"state":"awaiting_qualification"}
        selected=policy_path+"/observe-sample"
        assert api("GET",selected)["planned_turns"]==0
        # Append B, then rewrite A without changing either canonical ID. B's
        # own revision remains valid, while its cached predecessor is stale.
        second_rows=json.loads(json.dumps(events))
        second_rows[0].update(uuid="u2",timestamp="2026-10-01T12:01:01Z")
        second_rows[1].update(uuid="a2",timestamp="2026-10-01T12:01:02Z")
        second_rows[1]["message"]["id"]="m2"
        second_rows[1]["message"]["content"][0]["text"]="Reviewed the second sample."
        original=source.read_text()+"".join(json.dumps(row)+"\n" for row in second_rows)
        source.write_text(original)
        trail(["sync","--claude",source])
        second=trail(["chapters","--from-session",sid])["latest_turn"]["exchange_id"]
        if excerpts:
            # spec[verify summary.final.fallback]
            # A completed second turn can wait indefinitely for a new digest.
            # The earlier chapter stays intact while the grid shows this reply.
            earlier=visible(selection|{"trail_session_id":sid})
            assert earlier[0]["latest_turn"]["exchange_id"]==eid and earlier[0]["pending_from"]==2
            assert "reply_excerpt" not in earlier[0]
            newer=visible(local)
            assert newer==[earlier[0]|{"reply_excerpt":{"turn":2,"exchange_id":second,
                "summary":"Reviewed the second sample."}}]
            assert "Review the sample." not in json.dumps(newer)
        def report(identifier):
            event={"id":identifier,"type":"session.activity.changed","event":{"type":"session_status",
                "session_id":"digest-pane","activity":"idle","attention":None,"detail":None}}
            before=api("GET","/v2/events?limit=1")["head"]
            api("POST","/v2/events/reports",event)
            api("POST","/v2/events/reports",event)
            appended=api("GET",f"/v2/events?after={before}&limit=64")["events"]
            sequence,=[row["seq"] for row in appended if row["id"]==f"report/digest-pane/{identifier}"]
            return sequence
        def observed(sequence):
            result=api("GET",selected)
            return result if result["last_processed_event"]>=sequence else None
        first=report("late-index-old-turn")
        old=eventually(lambda: observed(first),"Delayed-index event was never observed",35)
        assert old["planned_turns"]==0,"Preconsent turn indexed after the grant became eligible"
        # Another acknowledged report advances the cursor without making a new turn eligible.
        intervening=report("same-old-turn")
        assert eventually(lambda: observed(intervening),"Intervening event was never observed",35)["planned_turns"]==0
        # B remains historical. New work C must fit the single allowed turn.
        from datetime import datetime, timedelta, timezone
        stamp=(datetime.now(timezone.utc)+timedelta(seconds=1)).isoformat()
        third=json.loads(json.dumps(second_rows))
        third[0].update(uuid="u3",timestamp=stamp)
        third[1].update(uuid="a3",timestamp=stamp)
        third[1]["message"]["id"]="m3"
        # More old rows than one worker pass force the persisted cursor to advance.
        delayed=[]
        for i in range(8):
            pair=json.loads(json.dumps(second_rows))
            pair[0].update(uuid=f"lag-u{i}",timestamp=f"2026-10-01T12:02:{i*2:02d}Z")
            pair[1].update(uuid=f"lag-a{i}",timestamp=f"2026-10-01T12:02:{i*2+1:02d}Z")
            pair[1]["message"]["id"]=f"lag-m{i}"
            delayed.extend(pair)
        source.write_text(original+"".join(json.dumps(row)+"\n" for row in delayed+third))
        trail(["sync","--claude",source])
        final=report("observe-2")
        plan=eventually(lambda: observed(final),"Trusted event did not produce a source-verified intent",35)
        assert plan["state"]=="awaiting_qualification" and plan["planned_turns"]==1 and plan["reserved_microfuel"]==0,plan
        assert (home/"digest-operating-calls").read_text().splitlines()==["1"]
        withdrawn=api("DELETE",selected)
        assert withdrawn["state"]=="revoked" and withdrawn["planned_turns"]==withdrawn["reserved_microfuel"]==0,withdrawn
        before=trail(["summary-input"],{"session_id":sid,"exchange_id":second,"metadata_only":True})
        source.write_text(original.replace("Checked the sample.","Revised the sample.",1))
        trail(["sync","--claude",source])
        assert trail(["summary-input"],{"session_id":sid,"exchange_id":second,
            "expected_revision":before["source_revision"]})["action"]=="verified"
        assert api("GET",route)=={"state":"unavailable","reason":"source_unavailable"}
        assert visible()==[]
        if excerpts:
            assert visible(local)==[]
        follow=api("POST","/v2/missions",{"request_id":"next-chapter-journey",
            "start":{"prompt":{"text":"Verify the next description."}}})["mission"]
        second_commands=f"/v2/missions/{follow}/commands"
        def issue(key,exchange=second,metadata=before,allowance=1_000_000):
            req={"request_id":key,"command":"turn.summarize","args":grant["args"]|{
                        "exchange_id":exchange,"source_revision":metadata["source_revision"],"max_microfuel":allowance}}
            api("POST",second_commands,req)
            def result():
                row=api("GET",f"/v2/missions/{follow}/requests/{key}").get("effect") or {}
                return row if row.get("state") in ("ok","failed","unknown") else None
            return eventually(result,"Second digest did not settle",55)
        assert issue("stale-context")["state"]=="failed"
        assert (home/"digest-operating-calls").read_text().splitlines()==["1"]
        if trail_bin.name!="vapor-trail-0.6.0":
            source.write_text(original)
            trail(["sync","--claude",source])
            second_effect=issue("eligible-context")
            assert second_effect["state"]=="ok" and second_effect["result"]["microfuel"]==450_000,second_effect
            assert (home/"digest-operating-calls").read_text().splitlines()==["1","2"]
            read=api("GET",route+"&expand=1")
            assert read["state"]=="ready" and read["latest_turn"] is None,read
            assert [r["exchange_id"] for r in read["chapters"][0]["turns"]]==[eid,second],read
            assert visible()[0]["latest_turn"]["exchange_id"]==second
            assert visible()[0]["chapter"]["title"]=="Sample rerun"
            if excerpts:
                published=visible(local)
                assert published[0]["latest_turn"]["summary"]=="The second sample passed."
                assert "reply_excerpt" not in published[0]
            # The next turn changes objective. Its single response closes the preceding
            # chapter and opens a new one, without retaining the intermediate title.
            third_rows=json.loads(json.dumps(events))
            third_rows[0].update(uuid="u3",timestamp="2026-10-01T12:02:01Z")
            third_rows[0]["message"]["content"]="Draft the announcement."
            third_rows[1].update(uuid="a3",timestamp="2026-10-01T12:02:02Z")
            third_rows[1]["message"].update(id="m3",content=[{"type":"text","text":"Drafted the news."}])
            source.write_text(original+"".join(json.dumps(row)+"\n" for row in third_rows))
            trail(["sync","--claude",source])
            third=trail(["chapters","--from-session",sid])["latest_turn"]["exchange_id"]
            meta=trail(["summary-input"],{"session_id":sid,"exchange_id":third,"metadata_only":True})
            # The preceding call used 0.45 of this Mission's 1 Fuel allowance.
            boundary=issue("new-objective",third,meta,500_000)
            assert boundary["state"]=="ok" and boundary["result"]["observation"]["starts_chapter"],boundary
            assert (home/"digest-operating-calls").read_text().splitlines()==["1","2","3"]
            chapters=api("GET",route)["chapters"]
            assert chapters==[
                {"first_turn":1,"last_turn":2,"title":"Sample verified","summary":"The sample passed twice."},
                {"first_turn":3,"last_turn":3,"title":"Release announcement","summary":"The announcement is ready for editing."}]
            current,=visible()
            assert current["chapter"]==chapters[-1] and current["latest_turn"]["exchange_id"]==third
            assert not api("GET","/v1/history/prompts?q=rerun")["items"]
            policy["grant_id"]="withdrawn-by-source"
            api("POST",policy_path,policy)
            active=policy_path+"/withdrawn-by-source"
            changed={"action":"suppress","exchange_id":second}
            api("POST","/v1/history/apply",{"session_id":sid,"changes":[changed,changed]},expected_status=400)
            assert api("GET",active)["state"]=="awaiting_qualification"
            api("POST","/v1/history/apply",{"session_id":sid,"changes":[changed]})
            assert all(r["latest_turn"]["exchange_id"]==eid for r in visible())
            assert api("GET",active)["state"]=="revoked"
            policy["grant_id"]="after-withdrawal"
            api("POST",policy_path,policy,expected_status=409)
            print("Verified future-only local consent, duplicate session reports, zero automatic Fuel, and withdrawal by the person or the source.")
            print("Verified the first preview, two expanded turns, a stale predecessor, and one call that closed a chapter and opened the next.")
    print("Verified idempotent Mission execution, a 0.45 Fuel measured receipt and locally retained source-bound summaries.")
