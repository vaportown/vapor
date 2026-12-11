// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use serde_json::json;
use vapor_kernel::shapes::CommandRequest;

fn args() -> serde_json::Value {
    json!({"function":"table.sum@1","profile":"billing","origin":"https://billing.example",
        "pages":[{"session":"00000000-0000-4000-8000-000000000001","path":"/october"}],
        "columns":{"id":"Invoice","filter":"Month","amount":"Cents"},"equals":"2026-10"})
}

// spec[verify journal.key-stable]
#[test]
fn browser_receipt_is_observed_after_restart_and_a_changed_request_cannot_replace_it() {
    let fixture = crate::mission_shadow::tests::Fixture::new();
    let path = fixture.path();
    let open = || {
        let store = VaporStore::open(&path, "fixture").unwrap();
        store.enable_mission_shadow("fixture").unwrap();
        store.enable_mission_effects().unwrap();
        store
    };
    let store = open();
    let person = CommandWriter::Person;
    let create = serde_json::from_value(json!({"request_id":"billing","kept":true})).unwrap();
    let mission = store.create_actor_mission(person, &create, 1).unwrap().body["mission"]
        .as_str()
        .unwrap()
        .to_owned();
    let req = CommandRequest {
        command: "browser.read@1".into(),
        request_id: "october".into(),
        args: args(),
    };
    assert_eq!(
        store
            .admit_mission_command(&mission, CommandWriter::Session("other"), &req, 2)
            .unwrap()
            .status,
        403
    );
    let mut bad = req.clone();
    bad.args["script"] = json!("unexpected");
    assert_eq!(
        store
            .admit_mission_command(&mission, person, &bad, 2)
            .unwrap()
            .status,
        422
    );
    let first = store
        .admit_mission_command(&mission, person, &req, 2)
        .unwrap();
    assert_eq!(first.status, 202);
    let mut second = req.clone();
    second.request_id = "next".into();
    assert_eq!(
        store
            .admit_mission_command(&mission, person, &second, 2)
            .unwrap()
            .status,
        202
    );
    let mut worker = crate::mission_shadow::ShadowWorker::open(&path, "fixture").unwrap();
    worker.enable_command_steps();
    while worker.step_one().unwrap() {}
    drop(worker);
    let mut planned = store.ready_browser_reads(2, 3).unwrap().into_iter();
    let effect = planned.next().unwrap();
    let queued = planned.next().unwrap();
    let original = store.claim_browser_read(&effect, 3).unwrap().unwrap();
    assert!(!original.recover);
    assert!(store.claim_browser_read(&effect, 3).unwrap().is_none());
    drop(store);
    let db = open();
    let call = db.claim_browser_read(&effect, 30).unwrap().unwrap();
    assert_eq!(call.key, original.key);
    assert!(call.recover);
    let evidence = json!({"function":"table.sum@1","pages":1,"rows":3,"matches":[{"id":"INV-7","amount":81}],"total":81});
    let mut reply = json!({"key":call.key,"state":"ok","result":evidence});
    reply["result"]["total"] = json!(100);
    db.finish_browser_read(&call, Some(&reply), 31).unwrap();
    assert_eq!(
        db.mission_request(&mission, person, "october")
            .unwrap()
            .body["effect"]["state"],
        "unknown"
    );
    assert!(db.claim_browser_read(&queued, 32).unwrap().is_none());
    assert_eq!(
        db.mission_request(&mission, person, "next").unwrap().body["effect"]["reason"],
        "unknown_pending"
    );
    let recovered = db.claim_browser_read(&effect, 400).unwrap().unwrap();
    assert!(recovered.recover);
    reply["result"] = evidence.clone();
    assert!(
        db.finish_browser_read(&recovered, Some(&reply), 400)
            .unwrap()
    );
    assert!(!db.finish_browser_read(&original, None, 420).unwrap());
    assert!(db.ready_browser_reads(1, 500).unwrap().is_empty());
    assert_eq!(
        db.admit_mission_command(&mission, person, &req, 502)
            .unwrap(),
        first
    );
    let mut changed = req;
    changed.args["equals"] = json!("2026-11");
    assert_eq!(
        db.admit_mission_command(&mission, person, &changed, 502)
            .unwrap()
            .status,
        409
    );
    let result = db
        .mission_request(&mission, person, "october")
        .unwrap()
        .body["effect"]
        .clone();
    assert_eq!(result["result"], evidence);
    assert_eq!(result["state"], "ok");
}

#[test]
fn browser_scope_and_result_refuse_ambiguous_inputs() {
    for (key, value) in [
        ("function", "table.sum@2"),
        ("profile", "ephemeral:tab_1"),
        ("origin", "https://client@billing.example"),
        ("origin", "https://billing.example/a"),
        ("origin", "https://billing.example:443"),
        ("equals", ""),
    ] {
        let mut request = args();
        request[key] = json!(value);
        assert!(!browser::valid_request(&request));
    }
    for path in [
        "//other.example",
        "/a?token=x",
        "/a/../b",
        "/%2e%2e/",
        "/a#fragment",
    ] {
        let mut request = args();
        request["pages"][0]["path"] = json!(path);
        assert!(!browser::valid_request(&request));
    }
}
