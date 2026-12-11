// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::notifications::{Step, Write};
use vapor_events::{Timestamp, Trust};
use vapor_notify::{Content, Given};

const NOTE: &str = "ntf_a13c469167b3c2de";

fn write(ms: u64) -> Write<'static> {
    Write {
        host: HOST,
        request_id: None,
        writer: "user",
        trust: Trust::Internal,
        now: Timestamp::from_millis(ms),
    }
}

fn open(db: &VaporStore, run: &str, ms: u64) -> MissionWake {
    open_until(db, run, ms, None)
}

fn open_until(db: &VaporStore, run: &str, ms: u64, expires: Option<u64>) -> MissionWake {
    let mut content: Content = serde_json::from_value(serde_json::json!({
        "kind":"needs_you","need":"question","origin":{"how":"declared","signal":"agent"},
        "urgency":"active","title":"Select the review target","refs":{"session":run},
        "request":{"actions":[{"id":"reply","label":"Reply"}],"answer_path":"mailbox"}
    }))
    .unwrap();
    content.request.as_mut().unwrap().expires = expires.map(Timestamp::from_millis);
    db.open_notification(write(ms), NOTE, &format!("session/{run}/ask/one"), content)
        .unwrap()
        .unwrap();
    MissionWake::Event {
        key: format!("vapor.request.v1/{NOTE}.{ms}"),
    }
}

fn answer(db: &VaporStore, ms: u64) {
    db.notification_step(
        write(ms + 1),
        NOTE,
        &Step::Answer {
            given: Given {
                action: "reply".into(),
                text: Some("synthetic answer".into()),
                value: None,
            },
            seen: Some(Timestamp::from_millis(ms)),
        },
    )
    .unwrap()
    .unwrap();
}

#[test]
fn a_checkpoint_releases_its_asker_and_one_committed_mailbox_answer_wakes_its_mission() {
    let dir = std::env::temp_dir().join(format!("vapor-mission-mailbox-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("mission.db");
    let db = VaporStore::open(&path, HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    let run = db.mission_admit(HOST, 100).unwrap().unwrap();
    assert!(db.mission_claim_launch(HOST, &run.id).unwrap());
    let wake = open(&db, &run.id, 100_000);
    db.mission_checkpoint(HOST, &checkpoint(&run.id, wake.clone()), 100)
        .unwrap();
    db.mission_settle(HOST, &run.id, Some(1), 100).unwrap();
    // Forum's synchronization trigger only owns Forum question IDs.
    {
        let guard = db.inner.lock().unwrap();
        let rows = guard
            .conn
            .query(
                "SELECT waiting_question FROM mission_records WHERE id='m'",
                &[],
            )
            .unwrap();
        assert!(rows[0].get_opt_string(0).is_none());
    }
    db.sync_session_needs(write(100_001), &run.id, None, true)
        .unwrap();
    assert!(
        db.notification(NOTE)
            .unwrap()
            .unwrap()
            .life
            .resolution
            .is_none()
    );
    assert!(db.mission_admit(HOST, 101).unwrap().is_none());
    answer(&db, 100_000);
    drop(db);
    let db = VaporStore::open(&path, HOST).unwrap();
    // No transient notification or wrapper remains after the restart.
    assert!(read_mission(&db, 102).pending_wake);
    assert_eq!(db.needs_you_count().unwrap(), 0);
    let next = db.mission_admit(HOST, 102).unwrap().unwrap();
    assert!(db.mission_admit(HOST, 102).unwrap().is_none());
    assert_eq!(
        db.mission_run(HOST, &next.id)
            .unwrap()
            .unwrap()
            .admission
            .brief
            .wake,
        wake
    );
    let reserved = db.mission_run(HOST, &next.id).unwrap().unwrap();
    assert!(db.with_mission_mailbox_reply(HOST, &reserved, Ok).is_err());
    assert!(db.mission_claim_launch(HOST, &next.id).unwrap());
    let reply = db.with_mission_mailbox_reply(HOST, &reserved, Ok).unwrap();
    assert_eq!(reply.text.as_deref(), Some("synthetic answer"));
    assert!(
        db.with_mission_mailbox_reply("other-host", &reserved, Ok)
            .is_err()
    );
    assert!(
        !serde_json::to_string(&reserved)
            .unwrap()
            .contains("synthetic answer")
    );
    db.mission_checkpoint(HOST, &checkpoint(&next.id, MissionWake::Manual), 103)
        .unwrap();
    assert!(db.with_mission_mailbox_reply(HOST, &reserved, Ok).is_err());
    db.mission_settle(HOST, &next.id, Some(1), 103).unwrap();
    assert!(db.mission_admit(HOST, 104).unwrap().is_none());
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_unrelated_session_or_generic_signal_cannot_supply_a_mailbox_wake() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    let run = db.mission_admit(HOST, 100).unwrap().unwrap();
    assert!(db.mission_claim_launch(HOST, &run.id).unwrap());
    let wake = open(&db, "unrelated-session", 100_000);
    assert!(
        db.mission_checkpoint(HOST, &checkpoint(&run.id, wake.clone()), 101)
            .is_err()
    );
    let MissionWake::Event { key } = wake else {
        unreachable!()
    };
    let m = read_mission(&db, 101);
    assert!(
        db.mission_command(
            HOST,
            &command(
                "m",
                "signal",
                m.revision,
                MissionAction::Signal {
                    key,
                    event_id: "external".into()
                }
            ),
            101
        )
        .is_err()
    );
}

#[test]
fn editing_or_ending_withdraws_the_exact_parked_control_and_cancels_a_reserved_continuation() {
    for before_answer in [true, false] {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        create(&db, MissionWake::At { at_secs: 100 });
        let first = db.mission_admit(HOST, 100).unwrap().unwrap();
        assert!(db.mission_claim_launch(HOST, &first.id).unwrap());
        let wake = open(&db, &first.id, 100_000);
        db.mission_checkpoint(HOST, &checkpoint(&first.id, wake), 100)
            .unwrap();
        db.mission_settle(HOST, &first.id, Some(1), 100).unwrap();
        let mut reserved = None;
        if !before_answer {
            answer(&db, 100_000);
            reserved = db.mission_admit(HOST, 101).unwrap();
            assert!(reserved.is_some());
        }
        let current = read_mission(&db, 102);
        let action = if before_answer {
            MissionAction::End
        } else {
            MissionAction::Edit {
                brief: brief(MissionWake::Manual),
            }
        };
        db.mission_command(
            HOST,
            &command("m", "owner-change", current.revision, action),
            102,
        )
        .unwrap();
        if let Some(pass) = reserved {
            assert!(!db.mission_claim_launch(HOST, &pass.id).unwrap());
            assert!(
                db.mission_run(HOST, &pass.id)
                    .unwrap()
                    .unwrap()
                    .actual_microfuel
                    == Some(0)
            );
        } else {
            let r = db.notification(NOTE).unwrap().unwrap();
            assert_eq!(
                r.life.resolution.unwrap().reason,
                vapor_notify::Reason::Withdrawn
            );
        }
        assert!(db.mission_admit(HOST, 103).unwrap().is_none());
    }
}

#[test]
fn a_deadline_before_or_after_checkpoint_is_observed_once_after_resume() {
    for expire_first in [true, false] {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        create(&db, MissionWake::At { at_secs: 100 });
        let first = db.mission_admit(HOST, 100).unwrap().unwrap();
        assert!(db.mission_claim_launch(HOST, &first.id).unwrap());
        let wake = open_until(&db, &first.id, 100_000, Some(101_000));
        let expire = || {
            db.notification_step(write(101_000), NOTE, &Step::Due)
                .unwrap()
                .unwrap()
                .unwrap();
        };
        if expire_first {
            expire();
        }
        db.mission_checkpoint(HOST, &checkpoint(&first.id, wake), 101)
            .unwrap();
        db.mission_settle(HOST, &first.id, Some(1), 101).unwrap();
        let change = |key, action| {
            let m = read_mission(&db, 101);
            db.mission_command(HOST, &command("m", key, m.revision, action), 101)
                .unwrap()
        };
        change("pause", MissionAction::Pause);
        if !expire_first {
            expire();
        }
        assert!(db.mission_admit(HOST, 101).unwrap().is_none());
        assert!(db.mission_next_due(HOST).unwrap().is_none());
        change("resume", MissionAction::Resume);
        let pass = db.mission_admit(HOST, 102).unwrap().unwrap();
        assert!(db.mission_claim_launch(HOST, &pass.id).unwrap());
        let run = db.mission_run(HOST, &pass.id).unwrap().unwrap();
        let reply = db.with_mission_mailbox_reply(HOST, &run, Ok).unwrap();
        assert_eq!(reply.reason, vapor_notify::Reason::Expired);
        assert!(reply.text.is_none() && reply.value.is_none());
        // A late answer cannot replace the committed deadline.
        let late = Step::Answer {
            given: Given {
                action: "reply".into(),
                text: Some("late".into()),
                value: None,
            },
            seen: Some(Timestamp::from_millis(100_000)),
        };
        assert!(
            db.notification_step(write(103_000), NOTE, &late)
                .unwrap()
                .is_err()
        );
        assert!(db.mission_admit(HOST, 104).unwrap().is_none());
    }
}

#[test]
fn a_forgotten_free_text_answer_cannot_start_or_supply_a_successor() {
    for reserve_first in [true, false] {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        create(&db, MissionWake::At { at_secs: 100 });
        let first = db.mission_admit(HOST, 100).unwrap().unwrap();
        assert!(db.mission_claim_launch(HOST, &first.id).unwrap());
        let wake = open(&db, &first.id, 100_000);
        db.mission_checkpoint(HOST, &checkpoint(&first.id, wake), 100)
            .unwrap();
        db.mission_settle(HOST, &first.id, Some(1), 100).unwrap();
        answer(&db, 100_000);
        let reserved = reserve_first.then(|| db.mission_admit(HOST, 101).unwrap().unwrap());
        db.prune_notification_text(200_000, 20).unwrap();
        if let Some(pass) = reserved {
            assert!(!db.mission_claim_launch(HOST, &pass.id).unwrap());
            assert_eq!(
                db.mission_run(HOST, &pass.id)
                    .unwrap()
                    .unwrap()
                    .actual_microfuel,
                Some(0)
            );
            let run = db.mission_run(HOST, &pass.id).unwrap().unwrap();
            assert!(db.with_mission_mailbox_reply(HOST, &run, Ok).is_err());
        } else {
            assert!(db.mission_next_due(HOST).unwrap().is_none());
            assert!(db.mission_admit(HOST, 102).unwrap().is_none());
            assert!(!read_mission(&db, 102).pending_wake);
        }
    }
}

#[test]
fn persisted_ordinary_event_keys_with_the_old_dotted_prefix_still_wake_once() {
    for (i, key) in [
        "vapor.request.v1.build-ready",
        "vapor.request.v1.ntf_0123456789abcdef.100000",
    ]
    .into_iter()
    .enumerate()
    {
        let dir = std::env::temp_dir().join(format!(
            "vapor-legacy-dotted-wake-{}-{i}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mission.db");
        let db = VaporStore::open(&path, HOST).unwrap();
        let original = create(
            &db,
            MissionWake::Event {
                key: "custom.build".into(),
            },
        );
        // Persist exactly what older hosts stored, without using the new command validator.
        db.inner.lock().unwrap().conn.execute("UPDATE mission_records SET data=json_set(data,'$.mission.brief.wake.key',?1) WHERE id='m'", &[key.into()]).unwrap();
        drop(db);
        let db = VaporStore::open(&path, HOST).unwrap();
        let signal = command(
            "m",
            "event",
            original.revision,
            MissionAction::Signal {
                key: key.into(),
                event_id: "r-1".into(),
            },
        );
        let ready = db.mission_command(HOST, &signal, 101).unwrap();
        assert_eq!(db.mission_command(HOST, &signal, 101).unwrap(), ready);
        let run = db.mission_admit(HOST, 101).unwrap().unwrap();
        assert!(db.mission_claim_launch(HOST, &run.id).unwrap());
        assert!(
            !db.mission_run(HOST, &run.id)
                .unwrap()
                .unwrap()
                .waits_for_mailbox()
        );
        db.mission_checkpoint(HOST, &checkpoint(&run.id, MissionWake::Manual), 102)
            .unwrap();
        db.mission_settle(HOST, &run.id, Some(1), 102).unwrap();
        assert!(db.mission_admit(HOST, 103).unwrap().is_none());
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
