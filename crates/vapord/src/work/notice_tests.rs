// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    upgrade_tests::{authorize, mission, operation, proposal},
    *,
};
use vapor_proto::{
    home::{Given, MissionAct, Need, NeedKind, Reply as Choices},
    work::UpgradePhase,
};

fn reminders(f: &Fixture) -> Vec<Need> {
    crate::home::read(&f.state)
        .needs
        .into_iter()
        .filter(|n| n.text.contains("vapor work show 1"))
        .collect()
}

// [work.request]
#[tokio::test]
async fn dismissing_a_proposal_never_authorizes_or_reopens_it() {
    let f = Fixture::new();
    let (_, session) = f.session("writer", "app", None);
    f.send(&session, start(), OK).await;
    let ask = operation(1, 1, proposal());
    f.send(&session, ask.clone(), OK).await;
    let mut open = reminders(&f);
    assert_eq!(open.len(), 1);
    let notice = open.pop().unwrap();
    assert_eq!(notice.kind, NeedKind::Review);
    assert!(
        matches!(&notice.reply, Choices::One {answers} if answers.len()==1 && answers[0].id=="dismiss")
    );
    f.send(&session, ask.clone(), OK).await;
    assert_eq!(reminders(&f).as_slice(), std::slice::from_ref(&notice));

    crate::home::needs::answer(
        &f.state,
        notice.id,
        notice.seen,
        Given::One("dismiss".into()),
    )
    .await
    .unwrap();
    f.send(&session, ask, OK).await;
    assert!(reminders(&f).is_empty());
    let r = f.state.vapor_store().unwrap().work_get(1).unwrap();
    assert_eq!(r.upgrade.unwrap().phase, UpgradePhase::Proposed);
    f.send("person", operation(1, 2, authorize()), OK).await;
    assert!(reminders(&f).is_empty());
}

// [work.request]
#[tokio::test]
async fn an_upgrade_notice_tracks_the_current_proposal_only() {
    let f = Fixture::new();
    let (_, session) = f.session("writer", "app", None);
    let m = mission(&f);
    let (_, worker) = f.session("worker", "app", Some(&m));
    f.send(&session, start(), OK).await;
    f.send(&session, operation(1, 1, proposal()), OK).await;
    let old = reminders(&f).pop().unwrap();
    f.send(
        "person",
        change(2, json!({"transfer":{"to":{"mission":m}}})),
        OK,
    )
    .await;
    assert!(reminders(&f).is_empty());
    f.send(&worker, operation(1, 3, proposal()), OK).await;
    let active = reminders(&f).pop().unwrap();
    assert_eq!(active.mission.as_deref(), Some(m.as_str()));
    assert_ne!(old.id, active.id);
    assert!(
        crate::home::needs::answer(&f.state, old.id, old.seen, Given::One("dismiss".into()))
            .await
            .is_err()
    );
    assert_eq!(reminders(&f), [active]);

    let db = f.state.vapor_store().unwrap();
    let now = DaemonState::now_secs();
    db.edit_mission(
        &m,
        &missions::Edit {
            brief: Some("Check a different upgrade.".into()),
            ..Default::default()
        },
        Author::Person,
        None,
        now,
    )
    .unwrap();
    assert!(reminders(&f).is_empty());
    let propose = || operation(1, db.work_get(1).unwrap().revision, proposal());
    f.send(&worker, propose(), OK).await;
    assert_eq!(reminders(&f).len(), 1);
    db.set_mission(&f.state.host_id().0, &m, MissionAct::Pause, now)
        .unwrap();
    assert!(reminders(&f).is_empty());
    db.set_mission(&f.state.host_id().0, &m, MissionAct::Resume, now)
        .unwrap();
    assert!(reminders(&f).is_empty());
    f.send(&worker, propose(), OK).await;
    assert_eq!(reminders(&f).len(), 1);
    f.send(
        "person",
        operation(1, db.work_get(1).unwrap().revision, authorize()),
        OK,
    )
    .await;
    assert!(reminders(&f).is_empty());
}
