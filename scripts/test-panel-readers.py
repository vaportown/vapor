# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Offline private readers, run by the synthetic Mission lifecycle fixture."""

import tempfile
import uuid


# spec[verify app.notes.save]
# spec[verify library.reader.markdown]
# spec[verify library.reader.summary]
def verify(api, host, session):
    subject = {"host_id":host, "kind":"session", "id":session}

    def request(name, data, expected=None):
        return api("POST", "/v1/" + name, data, expected_status=expected)

    def notes(op, **data):
        return request("notes/" + op, {"subject":subject, **data})

    def links(op, **data):
        return request("links/" + op, {"subject":subject, **data})

    # spec[verify writing.meeting.recovery]
    capabilities = {f["name"] for f in api("GET", "/v2/meta")["features"]}
    assert {"notes-v1", "notes-library-v1"} <= capabilities
    assert request("notes/library", {"host_id":host}) == {"notes":[]}
    request("notes/library", {"host_id":"not-this-host"}, 400)
    request("notes/library", {"host_id":host, "subject":subject}, 400)
    assert request("links/status", {}) == {"enabled":False}
    assert request("links/on", {}) == {"enabled":True}
    assert not notes("list")["notes"]
    assert not links("list")["hits"]
    note_id = "ce430a09-7ca8-44cf-ab14-576afed7ca8f"
    # Save a multi-segment transcript. Spoken URLs are quotations.
    words = "We discussed https://example.org/quoted in the opening.\n" + (
        "One speaker continued.\n" * 12288 + "The midpoint.\n" +
        "Another speaker continued.\n" * 12288 + "We adjourned.")
    data = dict(id=note_id, title="Long review", source="menu", started_at=1710000000,
                duration_secs=7300, transcript=words)
    saved = notes("save", **data)
    assert saved["transcript"] == words and saved["subject"] == subject
    assert notes("save", **data) == notes("read", id=note_id) == saved
    request("notes/save", dict(data, subject=subject, title="Replacement"), 409)
    request("notes/read", {"subject":dict(subject, host_id="another"),"id":note_id}, 400)
    assert notes("list")["notes"] == [{k:v for k,v in saved.items() if k!="transcript"}]
    assert request("notes/library", {"host_id":host}) == notes("list")
    assert request("notes/library", {"host_id":host,"offset":1}) == {"notes":[]}
    assert not links("list")["hits"]
    view = request("panel/read",subject)
    tab = {"id":"minutes","target":note_id,"app":"notes","title":"Meeting"}
    view = request("panel/set",dict(view,tabs=[tab],focus="minutes"))
    assert view["tabs"][0]["target"] == note_id
    assert "transcript" not in str(view)
    assert notes("forget", id=note_id)["removed"]
    request("notes/read", {"subject":subject,"id":note_id},404)
    assert request("notes/library", {"host_id":host}) == {"notes":[]}
    assert not notes("list")["notes"]
    request("panel/set",dict(view,tabs=[],focus=None))

    # An allowed UTF-8 byte may become two JSON bytes. Keep the decoded
    # transcript limit independent of this small metadata envelope.
    edge = dict(data, id="ce430a09-7ca8-44cf-ab14-576afed7ca80",
                transcript='"\n' * (512 * 1024))
    edge_saved = notes("save", **edge)
    assert edge_saved["transcript"] == edge["transcript"]
    assert notes("read", id=edge["id"]) == edge_saved
    assert notes("forget", id=edge["id"])["removed"]
    request("notes/save", dict(edge, subject=subject, transcript="x" * (1024 * 1024 + 1)), 400)
    assert not notes("list")["notes"]

    # Remove only a new synthetic destination. Recovery must not reopen it,
    # allow new saves or restore its panel.
    with tempfile.TemporaryDirectory(prefix="notes-") as cwd:
        wrapper = "notes-" + str(uuid.uuid4())
        task = request("sessions/adopt", dict(pid=0, host_id=host, session_id=wrapper,
                       account_id="claude:fixture", provider="claude", native_session_id=str(uuid.uuid4()), cwd=cwd))
        assert task["session_id"] == wrapper and task["id"] != session
        original = dict(subject, id=task["id"])
        short = dict(data, subject=original, transcript="Archived meeting words.")
        note = request("notes/save", short)
        assert api("DELETE", "/v1/tasks/" + task["id"]) == {"dismissed":True}
        assert request("notes/library", {"host_id":host})["notes"] == [
            {k:v for k,v in note.items() if k!="transcript"}]
        exact = {"subject":original,"id":note_id}
        assert request("notes/read", exact) == note
        request("notes/read", dict(exact, subject=subject), 404)
        request("notes/list", {"subject":original}, 403)
        request("notes/save", dict(short, id=str(uuid.uuid4())), 403)
        request("panel/read", original, 403)
        assert request("notes/forget", exact) == {"removed":True}
        request("notes/read", exact, 404)
        assert request("notes/library", {"host_id":host}) == {"notes":[]}
        assert not notes("list")["notes"]
    print("Recovered and forgot a private note after removing only its synthetic session.")

    item = links("save", url="https://example.org/paper.pdf",title="Observations",
                 format="pdf",markdown="First page\f# Stars\n\nLight from a distant galaxy.")
    assert item["kept"]
    assert item["summary"] == "Excerpt · Light from a distant galaxy."
    silent = links("save", url=item["url"] + "-other", summary="", markdown=item["summary"])
    assert silent["summary"] == ""

    # spec[verify library.reader.chip]
    # A terminal chip searches the local index, then opens by exact URL and ID.
    # A similarly named article also matches the search. Never take the first hit.
    found = links("search", semantic=False, filter={"q":item["url"], "limit":100})
    assert found["mode"] == "lexical"
    candidates = [row["item"] for row in found["hits"]]
    assert {row["id"] for row in candidates} == {item["id"], silent["id"]}
    exact, = [row for row in candidates if row["url"] == item["url"] and row["kept"]]
    assert links("read", id=exact["id"]) == item
    assert links("forget", id=silent["id"], revision=silent["revision"])["removed"]
    assert links("read", id=item["id"])==item
    hit, = links("search", filter={"format":"pdf","q":"galaxy"})["hits"]
    assert hit["page"]==2 and hit["headings"]==["Stars"]
    assert hit["item"]["id"]==item["id"] and not hit["item"]["markdown"]
    target = {"id":item["id"],"revision":item["revision"]}
    edited = links("edit", **target, edit={"summary":"An astronomy paper."})
    assert edited["markdown"]==item["markdown"] and edited["revision"]>item["revision"]
    request("links/forget",dict(target,subject=subject),409)
    assert links("forget",id=edited["id"],revision=edited["revision"])["removed"]
    request("links/read",{"subject":subject,"id":item["id"]},404)
    assert request("links/off", {}) == {"enabled":False}
    print("Verified long private transcript, exact retry, pinned ID, removal, PDF page and link revisions.")
