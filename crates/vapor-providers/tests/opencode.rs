// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use proptest::prelude::*;
use serde_json::{Value, json};
use vapor_providers::opencode::{PendingShell, pending_shell};

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/opencode.json")).unwrap()
}

fn observe(pages: &Value) -> Option<PendingShell> {
    pending_shell(
        "ses_fixture",
        "openrouter",
        "fixture/one",
        &serde_json::to_vec(&pages["pending"]).unwrap(),
        &serde_json::to_vec(&pages["before"]).unwrap(),
    )
}

// spec[test approval-request.detected]
#[test]
fn join_the_permission_to_its_running_tool() {
    let mut pages = fixture();
    let request = observe(&pages).unwrap();
    assert_eq!(request.request_id, "per_fixture");
    assert_eq!(request.message_id, "msg_fixture");
    assert_eq!(request.tool_id, "call_1");
    assert_eq!(request.command, "pwd");
    assert_eq!(request.description, "Show folder");
    pages["pending"]["data"] = json!([]);
    assert!(observe(&pages).is_none());
}

#[test]
fn ambiguous_or_finished_requests_need_manual_review() {
    for path in ["/pending/data", "/before/data", "/before/data/0/content"] {
        let mut pages = fixture();
        let items = pages.pointer_mut(path).unwrap().as_array_mut().unwrap();
        items.push(items[0].clone());
        assert!(observe(&pages).is_none(), "{path}");
    }
    for (path, value) in [
        ("/before/data/0/content/0/executed", json!(true)),
        ("/before/data/0/content/0/state/status", json!("completed")),
        (
            "/before/data/0/content/0/state/input/description",
            json!(" "),
        ),
        ("/pending/data/0/id", json!("per_../invalid")),
        ("/pending/data/0/source/type", json!("other")),
        ("/pending/data/0/action", json!("edit")),
    ] {
        let mut pages = fixture();
        *pages.pointer_mut(path).unwrap() = value;
        assert!(observe(&pages).is_none(), "{path}");
    }
    let mut pages = fixture();
    pages["before"]["data"][0]["finish"] = json!("error");
    assert!(observe(&pages).is_none());
}

#[test]
fn only_known_non_tool_parts_may_accompany_the_shell() {
    let mut pages = fixture();
    let parts = &mut pages["before"]["data"][0]["content"];
    parts
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"text","text":"Inspect"}));
    assert!(observe(&pages).is_some());
    pages["before"]["data"][0]["content"][1]["type"] = json!("unknown");
    assert!(observe(&pages).is_none());
}

#[test]
fn reject_extra_shell_arguments_and_oversize_inputs() {
    let mut pages = fixture();
    pages["before"]["data"][0]["content"][0]["state"]["input"]["cwd"] = json!("/elsewhere");
    assert!(observe(&pages).is_none());
    let mut pending = serde_json::to_vec(&fixture()["pending"]).unwrap();
    let mut messages = serde_json::to_vec(&fixture()["before"]).unwrap();
    let read = |a: &[u8], b: &[u8]| pending_shell("ses_fixture", "openrouter", "fixture/one", a, b);
    let len = pending.len();
    pending.resize(65537, b' ');
    assert!(read(&pending, &messages).is_none());
    messages.resize(1024 * 1024 + 1, b' ');
    assert!(read(&pending[..len], &messages).is_none());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    #[test]
    fn changed_identity_or_command_cannot_match(suffix in ".{1,32}") {
        for path in [
            "/pending/data/0/sessionID", "/pending/data/0/source/messageID",
            "/pending/data/0/source/id", "/pending/data/0/resources/0",
            "/before/data/0/model/id", "/before/data/0/model/providerID",
        ] {
            let mut pages = fixture();
            let field = pages.pointer_mut(path).unwrap();
            *field = json!(format!("{}{suffix}",field.as_str().unwrap()));
            prop_assert!(observe(&pages).is_none());
        }
    }

    #[test]
    fn malformed_pages_never_panic(bytes in proptest::collection::vec(any::<u8>(),0..512)) {
        let pages = fixture();
        let valid = |field: &str| serde_json::to_vec(&pages[field]).unwrap();
        let read = |a: &[u8], b: &[u8]| pending_shell("ses_fixture","openrouter","fixture/one",a,b);
        let _ = read(&bytes,&valid("before"));
        let _ = read(&valid("pending"),&bytes);
    }
}
