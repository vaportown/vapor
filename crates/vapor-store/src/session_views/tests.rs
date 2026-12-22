// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use vapor_proto::{HostId, SyncChange};

const HOST: &str = "host-for-test";
const PROJECT: &str = "vapor";
fn task(id: &str, n: u64) -> TaskRecord {
    let mut t = crate::tests::sample_task(id, "private source title", n);
    t.host_id = Some(HostId(HOST.into()));
    t.state = TaskState::Launching;
    t
}
#[test]
fn a_replica_cannot_supply_or_replace_a_local_launch_attachment() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "prompt":"review", "host_id":HOST, "route":{"choice":"auto", "ultra":false},
        "receipt":{"id":"0123456789abcdef0123456789abcdef", "action":"start"}
    }))
    .unwrap();
    let key = DispatchKey::for_request(&request).unwrap().unwrap();
    let mut local = task("task-123-1", 2);
    local.prompt = "review".into();
    local.rex_block = None;
    db.create_local_dispatch(HOST, &local, Some(&key)).unwrap();
    let sync = |seq: u64| {
        let change: SyncChange = serde_json::from_value(serde_json::json!({
            "serverSeq":seq, "namespace":"core", "table":"core_tasks", "pk":local.id,
            "op":"upsert", "hlc":vapor_proto::HlcStamp::format(4000 * seq, 0, "abcdef0000000001"),
            "fence":seq+1, "envelope":{
                "id":local.id, "session_id":"replica-session", "rex_block":"replica-pane",
                "title_pinned":true, "title":format!("Reviewed {seq}")
            },
            "changedCols":["session_id","rex_block","title_pinned","title"]
        }))
        .unwrap();
        db.apply_remote_changes(&[change], seq).unwrap();
    };
    sync(1);
    assert!(matches!(
        db.local_dispatch(HOST, &key).unwrap(),
        DispatchLookup::Unconfirmed
    ));
    local.session_id = Some(vapor_proto::SessionId("local-wrapper".into()));
    local.updated_at_secs = 3;
    db.upsert_task_fenced(&local, 2, 6_000).unwrap();
    sync(2);
    let DispatchLookup::Confirmed(record) = db.local_dispatch(HOST, &key).unwrap() else {
        panic!("the local wrapper is attached")
    };
    assert_eq!(record.session_id, local.session_id);
    assert_eq!(record.rex_block, None);
    assert_eq!(record.title, local.title);
}

#[test]
fn a_provider_receipt_identifies_the_requested_provider_after_rotation() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let key = |provider: Option<&str>, action: &str| {
        let mut body = serde_json::json!({
            "prompt":"review", "host_id":HOST,
            "route":{"choice":"auto","ultra":false},
            "receipt":{"id":"0123456789abcdef0123456789abcdef","action":action}
        });
        if let Some(provider) = provider {
            body["provider"] = serde_json::json!(provider);
        }
        let request = serde_json::from_value(body).unwrap();
        DispatchKey::for_request(&request).unwrap().unwrap()
    };
    let mut local = task("task-123-1", 2);
    local.prompt = "review".into();
    local.provider = vapor_proto::ProviderKind::Codex;
    local.rex_block = None;
    // A host upgrade must recognize a request recorded before provider receipts.
    assert_eq!(
        key(None, "check").fingerprint,
        "af39b9819832df22db3811f1bcbe88e2fe06404a992d26a320727c48df6a45a4"
    );
    let original = key(Some("codex"), "start");
    db.create_local_dispatch(HOST, &local, Some(&original))
        .unwrap();
    local.rex_block = Some("block-1".into());
    local.updated_at_secs += 1;
    db.upsert_task_fenced(&local, 2, 6_000).unwrap();
    assert!(matches!(db.local_dispatch(HOST, &original).unwrap(),
        DispatchLookup::Confirmed(task) if task.provider == local.provider));
    local.provider = vapor_proto::ProviderKind::Claude;
    local.updated_at_secs += 1;
    db.upsert_task_fenced(&local, 3, 7_000).unwrap();
    for action in ["check", "start"] {
        assert!(
            matches!(db.local_dispatch(HOST, &key(Some("codex"), action)).unwrap(),
            DispatchLookup::Confirmed(task) if task.provider == local.provider)
        );
        for provider in [None, Some("claude"), Some("antigravity")] {
            assert!(matches!(
                db.local_dispatch(HOST, &key(provider, action)).unwrap(),
                DispatchLookup::Different
            ));
        }
    }
}

#[test]
fn a_dispatch_receipt_and_its_task_commit_together_and_outlive_removal() {
    use vapor_proto::dispatch::RoutedDispatchRequest;
    let request = |prompt: &str| {
        let req: RoutedDispatchRequest = serde_json::from_value(serde_json::json!({
            "prompt":prompt, "host_id":HOST, "route":{"choice":"auto", "ultra":false},
            "receipt":{"id":"0123456789abcdef0123456789abcdef", "action":"start"}
        }))
        .unwrap();
        DispatchKey::for_request(&req).unwrap().unwrap()
    };
    let key = request("first");
    let dir = std::env::temp_dir().join(format!(
        "vapor-launch-{}",
        crate::mission_shadow::mint_id(1).unwrap()
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("store.db");
    drop(VaporStore::open(&path, HOST).unwrap());
    let before = std::fs::read(&path).unwrap();
    let db = VaporStore::open(&path, HOST).unwrap();
    let mut initial = task("task-123-1", 2);
    initial.prompt = "first".to_string();
    initial.rex_block = None;
    assert!(matches!(
        db.local_dispatch(HOST, &key).unwrap(),
        DispatchLookup::Missing
    ));
    db.create_local_dispatch(HOST, &initial, Some(&key))
        .unwrap();
    let mut other = initial.clone();
    other.id = "task-123-2".into();
    assert!(db.create_local_dispatch(HOST, &other, Some(&key)).is_err());
    assert!(
        db.get_task(&other.id).unwrap().is_none(),
        "a losing insert must roll back"
    );
    drop(db);
    let db = VaporStore::open(&path, HOST).unwrap();
    assert!(matches!(
        db.local_dispatch(HOST, &key).unwrap(),
        DispatchLookup::Unconfirmed
    ));
    assert!(matches!(
        db.local_dispatch(HOST, &request("second")).unwrap(),
        DispatchLookup::Different
    ));
    assert!(db.local_dispatch("another", &key).is_err());
    // An interrupted writer may have stored an optional identifier without
    // a usable target. Never promote that partial attachment to a receipt.
    for (n, (pane, session)) in [
        (Some("   "), None),
        (None, Some("")),
        (None, Some(" \n")),
        (Some("block:1\r"), Some("id\0")),
    ]
    .into_iter()
    .enumerate()
    {
        let mut incomplete = initial.clone();
        incomplete.updated_at_secs = 3 + n as u64;
        incomplete.rex_block = pane.map(str::to_owned);
        incomplete.session_id = session.map(|s| vapor_proto::SessionId(s.into()));
        db.upsert_task(&incomplete).unwrap();
        assert!(
            matches!(
                db.local_dispatch(HOST, &key).unwrap(),
                DispatchLookup::Unconfirmed
            ),
            "case {n} returned an unusable launch"
        );
    }
    initial.rex_block = Some("block:1".to_string());
    initial.updated_at_secs = 10;
    db.upsert_task(&initial).unwrap();
    drop(db);
    let db = VaporStore::open(&path, HOST).unwrap();
    let DispatchLookup::Confirmed(confirmed) = db.local_dispatch(HOST, &key).unwrap() else {
        panic!("the receipt must survive restart");
    };
    assert_eq!(confirmed.id, initial.id);
    assert_eq!(confirmed.rex_block, initial.rex_block);
    db.remove_task(&initial.id, 50).unwrap();
    assert!(matches!(
        db.local_dispatch(HOST, &key).unwrap(),
        DispatchLookup::Unconfirmed
    ));
    initial.updated_at_secs = 60;
    db.upsert_task(&initial).unwrap();
    assert!(matches!(
        db.local_dispatch(HOST, &key).unwrap(),
        DispatchLookup::Unconfirmed
    ));
    assert!(db.create_local_dispatch(HOST, &other, Some(&key)).is_err());
    assert!(db.get_task(&other.id).unwrap().is_none());
    drop(db);

    // Restoring the primary database cannot authorize a second pane.
    std::fs::write(&path, before).unwrap();
    let restored = VaporStore::open(&path, HOST).unwrap();
    assert!(matches!(
        restored.local_dispatch(HOST, &key).unwrap(),
        DispatchLookup::Unconfirmed
    ));
    assert!(
        restored
            .create_local_dispatch(HOST, &other, Some(&key))
            .is_err()
    );
    assert!(restored.get_task(&other.id).unwrap().is_none());
    drop(restored);
    std::fs::remove_dir_all(dir).unwrap();
}

