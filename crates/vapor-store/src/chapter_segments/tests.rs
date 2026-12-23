// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use vapor_proto::{AccountId, HostId, ProviderKind, SessionId};

const HOST: &str = "local";
const WRAPPER: &str = "wrapper";
const FIRST: &str = "claude:c1f47e6a1f5228eb80393333";
const SECOND: &str = "codex:d77272415d61aab0cb4b3ca4";
const BIRTH: &str = "same-process";

fn select(db: &VaporStore, account: &str, provider: ProviderKind, number: &str) -> TaskRecord {
    let mut t = crate::tests::sample_task("task", "Same title", 12);
    t.host_id = Some(HostId(HOST.into()));
    t.session_id = Some(SessionId(WRAPPER.into()));
    t.pid = Some(41);
    t.provider = provider;
    t.account_id = Some(AccountId(account.into()));
    let id = native(number);
    t.facets.insert(
        vapor_proto::NATIVE_SESSION_FACET.into(),
        serde_json::json!({
            "id":id,"provider":provider.as_str(),"account_id":account,
        }),
    );
    db.upsert_task(&t).unwrap();
    t
}

fn native(number: &str) -> String {
    format!("{number:0>8}-0000-0000-0000-000000000000")
}

fn seed(db: &VaporStore) -> TaskRecord {
    let a = select(db, "a", ProviderKind::Claude, "1");
    db.remember_chapter_source(HOST, &a, BIRTH, FIRST).unwrap();
    let b = select(db, "b", ProviderKind::Codex, "2");
    db.remember_chapter_source(HOST, &b, BIRTH, SECOND).unwrap();
    b
}

fn earlier(db: &VaporStore, sid: &str) -> Vec<String> {
    db.earlier_chapter_sources(HOST, "task", WRAPPER, sid)
        .unwrap()
}

#[test]
fn one_wrapper_keeps_prior_sources_across_restart_without_repeating_a_returned_conversation() {
    let dir = std::env::temp_dir().join(format!("vapor-segments-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("vapor.db");
    {
        let db = VaporStore::open(&path, HOST).unwrap();
        let b = seed(&db);
        assert_eq!(earlier(&db, SECOND), [FIRST]);
        db.remember_chapter_source(HOST, &b, BIRTH, SECOND).unwrap();
    }
    {
        let db = VaporStore::open(&path, HOST).unwrap();
        assert_eq!(earlier(&db, SECOND), [FIRST]);
        assert!(earlier(&db, FIRST).is_empty());
        assert!(
            db.earlier_chapter_sources("away", "task", WRAPPER, SECOND)
                .unwrap()
                .is_empty()
        );
        assert!(
            db.earlier_chapter_sources(HOST, "task", "other", SECOND)
                .unwrap()
                .is_empty()
        );
        let a = select(&db, "a", ProviderKind::Claude, "1");
        db.remember_chapter_source(HOST, &a, BIRTH, FIRST).unwrap();
        assert_eq!(earlier(&db, FIRST), [SECOND]);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_matching_title_cannot_carry_history_to_another_wrapper_or_changed_prompt() {
    for change in 0..7 {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        let mut row = seed(&db);
        assert_eq!(earlier(&db, SECOND), [FIRST]);
        match change {
            0 => row.session_id = Some(SessionId("another".into())),
            1 => row.prompt = "different".into(),
            2 => {
                row.facets
                    .insert("vapor.mission".into(), serde_json::json!({"id":"other"}));
            }
            3 => row.account_id = Some(AccountId("other".into())),
            4 => {
                row.facets.insert(
                    "vapor.workflow".into(),
                    serde_json::json!({"id":"workflow"}),
                );
            }
            5 => {
                row.facets.insert(
                    vapor_proto::RESUME_FACET.into(),
                    serde_json::json!({"from":"another"}),
                );
            }
            _ => row.created_at_secs += 1,
        }
        db.upsert_task(&row).unwrap();
        assert!(earlier(&db, SECOND).is_empty());
        assert!(
            db.earlier_chapter_sources(HOST, "task", "another", SECOND)
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn a_registered_copy_may_change_its_resume_target_and_headline_without_changing_the_visit() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let mut row = select(&db, "a", ProviderKind::Claude, "1");
    let resume = |r: &mut TaskRecord, from: &str| {
        r.facets.insert(vapor_proto::RESUME_FACET.into(),serde_json::json!({
            "from":from,"id":r.facets[vapor_proto::NATIVE_SESSION_FACET]["id"],"account_id":r.account_id
        }));
        db.upsert_task(r).unwrap();
    };
    resume(&mut row, "original");
    db.remember_chapter_source(HOST, &row, BIRTH, FIRST)
        .unwrap();
    let mut copy = select(&db, "b", ProviderKind::Claude, "2");
    resume(&mut copy, "original");
    let captured = copy.clone();
    copy.headline = "Continued work".into();
    copy.title = "A changed display title".into();
    db.upsert_task(&copy).unwrap();
    let trail = format!("claude:{}", &identity(HOST, &copy).unwrap().1[..24]);
    db.remember_chapter_source(HOST, &captured, BIRTH, &trail)
        .unwrap();
    assert_eq!(earlier(&db, &trail), [FIRST]);
    resume(&mut copy, "different");
    assert!(earlier(&db, &trail).is_empty());
}

fn trail(task: &TaskRecord) -> String {
    let (_, native) = identity(HOST, task).unwrap();
    format!("{}:{}", task.provider.as_str(), &native[..24])
}

/// The person answers Claude Code's question, or the daemon is away and misses the report. The
/// registration that follows is all it gets.
#[test]
fn a_copy_that_nobody_reported_keeps_the_original() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    assert!(
        db.sessions_past_chapter_source(HOST, FIRST)
            .unwrap()
            .is_empty()
    );
    let a = select(&db, "a", ProviderKind::Claude, "1");
    db.remember_chapter_source(HOST, &a, BIRTH, FIRST).unwrap();
    // It goes on with the original on the other login, until the client has made the copy.
    let b = select(&db, "b", ProviderKind::Claude, "1");
    db.remember_chapter_source(HOST, &b, BIRTH, FIRST).unwrap();
    assert!(earlier(&db, FIRST).is_empty());
    let copy = select(&db, "b", ProviderKind::Claude, "2");
    let sid = trail(&copy);
    db.remember_chapter_source(HOST, &copy, BIRTH, &sid)
        .unwrap();
    assert_eq!(earlier(&db, &sid), [FIRST]);

    let past = |host: &str, sid: &str| db.sessions_past_chapter_source(host, sid).unwrap();
    assert_eq!(past(HOST, FIRST), ["task"]);
    assert!(past(HOST, &sid).is_empty(), "it has this one now");
    assert!(past("away", FIRST).is_empty());
}

#[test]
fn a_session_that_opens_again_keeps_its_earlier_conversations() {
    const LATER: &str = "later";
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let a = select(&db, "a", ProviderKind::Codex, "2");
    db.remember_chapter_source(HOST, &a, BIRTH, SECOND).unwrap();
    let b = select(&db, "b", ProviderKind::Claude, "1");
    db.remember_chapter_source(HOST, &b, BIRTH, FIRST).unwrap();
    assert_eq!(earlier(&db, FIRST), [SECOND]);

    // Somebody closed it. Now a new wrapper goes on with it, on a third login.
    let go_on = |number: &str| {
        let mut row = select(&db, "c", ProviderKind::Claude, number);
        (row.session_id, row.pid) = (Some(SessionId(LATER.into())), Some(42));
        db.upsert_task(&row).unwrap();
        let sid = trail(&row);
        db.remember_chapter_source(HOST, &row, "a new process", &sid)
            .unwrap();
        db.earlier_chapter_sources(HOST, "task", LATER, &sid)
            .unwrap()
    };
    assert_eq!(go_on("1"), [SECOND]);
    assert_eq!(go_on("3"), [SECOND, FIRST]);
}

#[test]
fn only_the_most_recent_distinct_sources_survive() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let mut all = Vec::new();
    for n in 1..=LIMIT + 3 {
        let row = select(&db, &n.to_string(), ProviderKind::Claude, &n.to_string());
        let trail = format!("claude:{}", &identity(HOST, &row).unwrap().1[..24]);
        db.remember_chapter_source(HOST, &row, BIRTH, &trail)
            .unwrap();
        assert_eq!(earlier(&db, &trail), all[all.len().saturating_sub(LIMIT)..]);
        all.push(trail);
    }
}

#[test]
fn another_process_cannot_go_on_with_the_conversations_of_a_session() {
    for (pid, birth) in [(41, "recycled"), (42, BIRTH)] {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        let a = select(&db, "a", ProviderKind::Claude, "1");
        db.remember_chapter_source(HOST, &a, BIRTH, FIRST).unwrap();
        let mut b = select(&db, "b", ProviderKind::Codex, "2");
        b.pid = Some(pid);
        db.upsert_task(&b).unwrap();
        db.remember_chapter_source(HOST, &b, birth, SECOND).unwrap();
        assert!(earlier(&db, SECOND).is_empty(), "{pid} {birth}");
    }
}
