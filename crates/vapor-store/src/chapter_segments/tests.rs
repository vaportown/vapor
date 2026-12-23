// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use vapor_events::{Append, Origin, Timestamp, Trust};
use vapor_proto::{
    AccountId, HandoffReceipt, HostId, NativeSessionCopy, NativeSessionCopyOutcome, PoolEvent,
    ProviderKind, SessionId, SwapEpoch,
};

const HOST: &str = "local";
const WRAPPER: &str = "wrapper";
const FIRST: &str = "claude:82ad9c90e8efc1122ff0194a";
const SECOND: &str = "codex:be091036101ef54cb90cfb22";
const BIRTH: &str = "same-process";

fn select(db: &VaporStore, account: &str, provider: ProviderKind, digit: &str) -> TaskRecord {
    let mut t = crate::tests::sample_task("task", "Same title", 12);
    t.host_id = Some(HostId(HOST.into()));
    t.session_id = Some(SessionId(WRAPPER.into()));
    t.pid = Some(41);
    t.provider = provider;
    t.account_id = Some(AccountId(account.into()));
    let id = native(digit);
    t.facets.insert(
        vapor_proto::NATIVE_SESSION_FACET.into(),
        serde_json::json!({
            "id":id,"provider":provider.as_str(),"account_id":account,
        }),
    );
    db.upsert_task(&t).unwrap();
    t
}

fn switch(db: &VaporStore, from: &str, to: &str, provider: ProviderKind, trust: Trust) {
    let event = PoolEvent::HandoffCommitted(HandoffReceipt {
        session_id: SessionId(WRAPPER.into()),
        swap_epoch: SwapEpoch(1),
        from_account: AccountId(from.into()),
        to_account: AccountId(to.into()),
        to_provider: provider,
        committed_at_secs: 30,
        reason: None,
    });
    report(db, &event, trust);
}

fn native(digit: &str) -> String {
    "00000000-0000-0000-0000-000000000000".replace('0', digit)
}

/// The client on `account` copied one conversation to another.
fn copied(db: &VaporStore, wrapper: &str, account: &str, from: &str, to: &str, went_on: bool) {
    let event = PoolEvent::NativeSessionCopied(NativeSessionCopy {
        session_id: SessionId(wrapper.into()),
        account_id: AccountId(account.into()),
        provider: ProviderKind::Claude,
        from_id: native(from),
        to_id: Some(native(to)),
        copied_at_secs: 30,
        outcome: if went_on {
            NativeSessionCopyOutcome::Continued
        } else {
            NativeSessionCopyOutcome::Kept
        },
    });
    report(db, &event, Trust::Internal);
}

fn report(db: &VaporStore, event: &PoolEvent, trust: Trust) {
    let wrapper = vapor_events::map::wrapper_session(event).unwrap();
    let draft = vapor_events::map::from_pool_event(event, Some("task"))
        .pop()
        .unwrap();
    let mut record = Append::built_in(
        draft,
        HOST,
        Origin {
            trust,
            ..Origin::INTERNAL
        },
        Timestamp::from_secs(30),
    )
    .unwrap();
    record.id = Some(format!("report/{wrapper}/{}", db.event_head().unwrap() + 1));
    db.append_event(&record).unwrap().unwrap();
}

fn seed(db: &VaporStore) -> TaskRecord {
    let a = select(db, "a", ProviderKind::Claude, "1");
    db.remember_chapter_source(HOST, &a, BIRTH, FIRST).unwrap();
    switch(db, "a", "b", ProviderKind::Codex, Trust::Internal);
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
        let outbox = db.outbox_len().unwrap();
        db.remember_chapter_source(HOST, &b, BIRTH, SECOND).unwrap();
        assert_eq!(db.outbox_len().unwrap(), outbox);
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
        switch(&db, "b", "a", ProviderKind::Claude, Trust::Internal);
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
    switch(&db, "a", "b", ProviderKind::Claude, Trust::Internal);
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

#[test]
fn a_copy_for_another_login_keeps_the_original() {
    for (from, to, went_on, kept) in [
        ("1", "2", true, true),
        // The wrapper passed over this login, or reported another copy.
        ("1", "2", false, false),
        ("3", "2", true, false),
        ("1", "3", true, false),
    ] {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        let a = select(&db, "a", ProviderKind::Claude, "1");
        db.remember_chapter_source(HOST, &a, BIRTH, FIRST).unwrap();
        switch(&db, "a", "b", ProviderKind::Claude, Trust::Internal);
        // It goes on with the original on the other login, until it finds the copy.
        let b = select(&db, "b", ProviderKind::Claude, "1");
        db.remember_chapter_source(HOST, &b, BIRTH, FIRST).unwrap();
        assert!(earlier(&db, FIRST).is_empty());
        copied(&db, WRAPPER, "b", from, to, went_on);
        let copy = select(&db, "b", ProviderKind::Claude, "2");
        let sid = trail(&copy);
        db.remember_chapter_source(HOST, &copy, BIRTH, &sid)
            .unwrap();
        let expected: &[&str] = if kept { &[FIRST] } else { &[] };
        assert_eq!(earlier(&db, &sid), expected, "{from} to {to}, {went_on}");
    }
}

#[test]
fn a_session_that_opens_again_keeps_its_earlier_conversations() {
    const LATER: &str = "later";
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let a = select(&db, "a", ProviderKind::Codex, "2");
    db.remember_chapter_source(HOST, &a, BIRTH, SECOND).unwrap();
    switch(&db, "a", "b", ProviderKind::Claude, Trust::Internal);
    let b = select(&db, "b", ProviderKind::Claude, "1");
    db.remember_chapter_source(HOST, &b, BIRTH, FIRST).unwrap();
    assert_eq!(earlier(&db, FIRST), [SECOND]);

    // Somebody closed it. Now a new wrapper goes on with it, on a third login.
    let go_on = |digit: &str| {
        let mut row = select(&db, "c", ProviderKind::Claude, digit);
        (row.session_id, row.pid) = (Some(SessionId(LATER.into())), Some(42));
        db.upsert_task(&row).unwrap();
        let sid = trail(&row);
        db.remember_chapter_source(HOST, &row, "a new process", &sid)
            .unwrap();
        db.earlier_chapter_sources(HOST, "task", LATER, &sid)
            .unwrap()
    };
    assert_eq!(go_on("1"), [SECOND]);
    copied(&db, LATER, "c", "1", "3", true);
    assert_eq!(go_on("3"), [SECOND, FIRST]);
}

#[test]
fn only_the_most_recent_distinct_sources_survive() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let mut all = Vec::new();
    for n in 1..=15 {
        if n > 1 {
            switch(
                &db,
                &(n - 1).to_string(),
                &n.to_string(),
                ProviderKind::Claude,
                Trust::Internal,
            );
        }
        let digit = format!("{n:x}");
        let row = select(&db, &n.to_string(), ProviderKind::Claude, &digit);
        let trail = format!("claude:{}", &identity(HOST, &row).unwrap().1[..24]);
        db.remember_chapter_source(HOST, &row, BIRTH, &trail)
            .unwrap();
        assert_eq!(earlier(&db, &trail), all[all.len().saturating_sub(LIMIT)..]);
        all.push(trail);
    }
}

#[test]
fn unverified_missing_ambiguous_and_recycled_wrapper_switches_are_not_a_chain() {
    for change in 0..5 {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        let a = select(&db, "a", ProviderKind::Claude, "1");
        db.remember_chapter_source(HOST, &a, BIRTH, FIRST).unwrap();
        if change != 0 {
            switch(
                &db,
                if change == 4 { "wrong" } else { "a" },
                "b",
                ProviderKind::Codex,
                if change == 1 {
                    Trust::Legacy
                } else {
                    Trust::Internal
                },
            );
        }
        if change == 2 {
            switch(&db, "a", "b", ProviderKind::Codex, Trust::Internal);
        }
        let b = select(&db, "b", ProviderKind::Codex, "2");
        db.remember_chapter_source(
            HOST,
            &b,
            if change == 3 { "recycled" } else { BIRTH },
            SECOND,
        )
        .unwrap();
        assert!(earlier(&db, SECOND).is_empty(), "{change}");
    }
}
