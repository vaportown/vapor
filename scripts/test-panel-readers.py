# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

"""Offline private readers, run by the synthetic Mission lifecycle fixture."""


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
    assert not links("list")["hits"]
    view = request("panel/read",subject)
    tab = {"id":"minutes","target":note_id,"app":"notes","title":"Meeting"}
    view = request("panel/set",dict(view,tabs=[tab],focus="minutes"))
    assert view["tabs"][0]["target"] == note_id
    assert "transcript" not in str(view)
    assert notes("forget", id=note_id)["removed"]
    request("notes/read", {"subject":subject,"id":note_id},404)
    assert not notes("list")["notes"]
    request("panel/set",dict(view,tabs=[],focus=None))

    item = links("save", url="https://example.org/paper.pdf",title="Observations",
                 format="pdf",markdown="First page\f# Stars\n\nLight from a distant galaxy.")
    assert item["kept"]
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
