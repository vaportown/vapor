// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::notifications::{ListQuery, Step};
use vapor_notify::Given;
use vapor_proto::TaskState;
use vapor_proto::home::Role;
use vapor_proto::missions::{FACET, facet};

const HOST: &str = "host";
const NOW: Secs = 1_800_000_000;

fn store() -> VaporStore {
    VaporStore::open_in_memory(HOST).unwrap()
}

fn start(db: &VaporStore, key: &str) -> MissionRecord {
    let new = NewMission {
        key: key.into(),
        title: "Ship 0.8".into(),
        brief: "Ship the new version.".into(),
        folder: "/src/vapor".into(),
        by: Author::Person,
        auto_stop: None,
    };
    db.create_mission(&new, NOW).unwrap().0
}

// [missions.stop] A crash between the receipt and the accepting mission's
// decision must leave both rows and the source report unchanged.
#[test]
fn finding_handoff_rolls_back_both_rows_and_preserves_pauses() {
    let db = store();
    let source = start(&db, "audit").id;
    let target = start(&db, "repairs").id;
    let previous = start(&db, "previous").id;
    for id in [&source, &target, &previous] {
        db.set_mission(HOST, id, MissionAct::Pause, NOW).unwrap();
    }
    let snapshot = || db.list_missions(None, 10).unwrap();
    let before = snapshot();
    db.write_missions(|c| {
        c.exec_batch(
            "CREATE TEMP TRIGGER stop_take BEFORE INSERT ON mission_log
         WHEN NEW.author='person' AND NEW.kind='decision'
         BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
    })
    .unwrap();
    let accept = || {
        db.take_findings(
            &source,
            &target,
            Some(&previous),
            Author::Person,
            NOW + 1,
            |_, _, _| {
                Ok(Some(Handoff {
                    previous: Some(r#"{"turns":3}"#.into()),
                    source: r#"{"turns":1}"#.into(),
                    target: r#"{"turns":2}"#.into(),
                    keys: vec!["case-1".into()],
                }))
            },
        )
    };
    assert!(accept().unwrap_err().contains("interrupted"));
    assert_eq!(snapshot(), before);
    db.write_missions(|c| c.exec_batch("DROP TRIGGER stop_take"))
        .unwrap();
    assert!(accept().unwrap());
    for row in &snapshot() {
        assert_eq!(row.mission.status, Status::Paused);
        assert!(row.mission.check_at.is_none());
        assert!(
            row.mission.revision
                > before
                    .iter()
                    .find(|r| r.mission.id == row.mission.id)
                    .unwrap()
                    .mission
                    .revision
        );
        assert!(row.log.last().unwrap().text.contains("case-1"));
    }
}

// [missions.stop] An active report can have a manager reading the previous
// owner, or a provisional answer waiting for the chat to finish.
#[test]
fn a_finding_handoff_is_a_decision_for_an_active_source() {
    let db = store();
    let source = start(&db, "audit").id;
    let target = start(&db, "repair").id;
    db.write_missions(|conn| {
        conn.execute_cached(
            "UPDATE missions SET check_at=?2,done=1,status_line='Unassigned.' WHERE id=?1",
            &[source.as_str().into(), (NOW + 86_400).into()],
        )?;
        Ok(())
    })
    .unwrap();
    db.take_findings(
        &source,
        &target,
        None,
        Author::Person,
        NOW + 1,
        |_, _, _| {
            Ok(Some(Handoff {
                previous: None,
                source: "{}".into(),
                target: "{}".into(),
                keys: vec!["retry".into()],
            }))
        },
    )
    .unwrap();
    let entry = db.mission_log(&source, 1).unwrap().pop().unwrap();
    assert_eq!(entry.author, Author::Person);
    assert_eq!(entry.kind, EntryKind::Decision);
    let report = db.mission_record(&source).unwrap().unwrap();
    assert!(!report.done && report.status_line.is_empty());
    assert_eq!(report.check_at, Some(NOW + 1));
}

// [missions.stop] An active owner may have backed off for several days.
// Accepting a repair asks for a fresh look without moving a schedule.
#[test]
fn a_finding_brings_forward_only_the_active_owners_check() {
    let db = store();
    let source = start(&db, "audit").id;
    let target = start(&db, "repair").id;
    db.set_mission(HOST, &source, MissionAct::Pause, NOW)
        .unwrap();
    db.write_missions(|conn| {
        conn.execute_cached(
            "UPDATE missions SET check_at=?2 WHERE id=?1",
            &[target.as_str().into(), (NOW + 86_400).into()],
        )?;
        Ok(())
    })
    .unwrap();
    let before = db.mission_record(&target).unwrap().unwrap();
    db.take_findings(&source, &target, None, Author::Chat, NOW + 1, |_, _, _| {
        Ok(Some(Handoff {
            previous: None,
            source: "{}".into(),
            target: "{}".into(),
            keys: vec!["retry".into()],
        }))
    })
    .unwrap();
    let after = db.mission_record(&target).unwrap().unwrap();
    assert_eq!(after.status, Status::Active);
    assert_eq!(after.check_at, Some(NOW + 1));
    assert_eq!(after.run_at, before.run_at);
    assert_eq!(db.mission_record(&source).unwrap().unwrap().check_at, None);
}

// [missions.start-once] Fail between the schedule and the first log entry.
#[test]
fn shepherd_mission_rolls_back_the_whole_start_if_the_effort_cannot_be_saved() {
    let db = store();
    let new = NewMission {
        key: "shepherd/work".into(),
        title: "Shepherd".into(),
        brief: "Check the volume.".into(),
        folder: "/work".into(),
        by: Author::Person,
        auto_stop: None,
    };
    db.write_missions(|c| {
        c.exec_batch(
            "CREATE TEMP TRIGGER interrupt BEFORE INSERT ON mission_efforts
         BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
    })
    .unwrap();
    let create = |now| db.create_mission_with_schedule(&new, now, Some(Shepherd::default()));
    assert!(create(NOW).is_err());
    assert!(db.list_missions(None, 1).unwrap().is_empty());
    assert!(db.mission_started_by(&new.key).unwrap().is_none());
    db.write_missions(|c| c.exec_batch("DROP TRIGGER interrupt"))
        .unwrap();
    let (first, created) = create(NOW + 10).unwrap();
    assert!(created);
    assert_eq!(first.run_at, Some(NOW + 10));
    assert_eq!(first.effort, Some(Shepherd::EFFORT));
    assert_eq!(create(NOW + 60).unwrap(), (first, false));
    assert_eq!(start(&db, "ordinary").effort, None);
}

// [settings.first-run]
#[test]
fn default_shepherd_enables_reuses_pauses_and_resumes_without_duplicates() {
    let db = store();
    assert!(db.shepherd_missions().unwrap().is_empty());

    // First enable creates one active Shepherd mission at low effort.
    let (created, changed) = db
        .enable_default_shepherd(
            HOST,
            "shepherd/home",
            "/home/user",
            vapor_proto::missions::SHEPHERD_BRIEF,
            Shepherd::default(),
            NOW,
        )
        .unwrap();
    assert!(changed);
    assert_eq!(created.status, Status::Active);
    assert_eq!(created.effort, Some(Shepherd::EFFORT));
    assert_eq!(created.every_secs, Some(Shepherd::default().every_secs));

    // A second enable reuses the active mission without creating a duplicate.
    let (same, changed) = db
        .enable_default_shepherd(
            HOST,
            "shepherd/other",
            "/other",
            vapor_proto::missions::SHEPHERD_BRIEF,
            Shepherd::default(),
            NOW + 10,
        )
        .unwrap();
    assert!(!changed);
    assert_eq!(same.id, created.id);
    assert_eq!(db.shepherd_missions().unwrap().len(), 1);

    // Pausing preserves the mission; re-enabling resumes it with its original folder intact.
    assert_eq!(db.pause_shepherd_missions(HOST, NOW + 20).unwrap(), 1);
    assert_eq!(
        db.mission_record(&created.id).unwrap().unwrap().status,
        Status::Paused
    );
    let (resumed, changed) = db
        .enable_default_shepherd(
            HOST,
            "shepherd/other",
            "/other",
            vapor_proto::missions::SHEPHERD_BRIEF,
            Shepherd::default(),
            NOW + 30,
        )
        .unwrap();
    assert!(changed);
    assert_eq!(resumed.id, created.id);
    assert_eq!(resumed.folder, "/home/user");
    assert_eq!(resumed.status, Status::Active);

    // Archiving then enabling reopens the home Shepherd mission cleanly.
    db.set_mission(HOST, &created.id, MissionAct::Archive, NOW + 40)
        .unwrap();
    let (reopened, changed) = db
        .enable_default_shepherd(
            HOST,
            "shepherd/home",
            "/home/user",
            vapor_proto::missions::SHEPHERD_BRIEF,
            Shepherd::default(),
            NOW + 50,
        )
        .unwrap();
    assert!(changed);
    assert_eq!(reopened.id, created.id);
    assert_eq!(reopened.status, Status::Active);

    // Worker report tracking distinguishes logged results/problems from silent notes.
    db.add_to_mission(
        &created.id,
        &NewEntry {
            author: Author::Worker,
            kind: EntryKind::Note,
            text: "Started.".into(),
            session: Some("w-note-only".into()),
            key: None,
        },
        NOW + 60,
    )
    .unwrap();
    db.add_to_mission(
        &created.id,
        &NewEntry {
            author: Author::Worker,
            kind: EntryKind::Result,
            text: "Healthy.".into(),
            session: Some("w-reported".into()),
            key: None,
        },
        NOW + 61,
    )
    .unwrap();
    let reported = db.mission_workers_with_report().unwrap();
    assert!(reported.contains("w-reported"));
    assert!(!reported.contains("w-note-only"));
}

fn line(author: Author, kind: EntryKind, text: &str) -> NewEntry {
    NewEntry {
        author,
        kind,
        text: text.into(),
        session: None,
        key: None,
    }
}

fn step(of: &MissionRecord) -> MissionStep {
    MissionStep {
        id: of.id.clone(),
        revision: of.revision,
        manager: "{}".into(),
        busy: false,
        status: of.status,
        status_line: "On its way.".into(),
        done: false,
        check_at: of.check_at,
        run_at: None,
        read_to: of.last_line,
        lines: Vec::new(),
        messages: Vec::new(),
        asks: Vec::new(),
        withdraw: Vec::new(),
        notices: Vec::new(),
        clear_notices: Vec::new(),
        limit: None,
        auto_stop: None,
    }
}

fn question(key: &str) -> NewQuestion {
    NewQuestion {
        key: key.into(),
        question: "Which database?".into(),
        choices: vec!["Postgres".into(), "SQLite".into()],
        expires: None,
    }
}

fn session(mission: &str, role: Role, id: &str) -> TaskRecord {
    let mut task = crate::tests::sample_task(id, "Work", NOW);
    task.facets.insert(FACET.into(), facet(mission, role));
    task.host_id = Some(vapor_proto::HostId(HOST.into()));
    task.state = TaskState::Launching;
    task
}

fn open_questions(db: &VaporStore) -> Vec<NotificationRow> {
    db.notifications(&ListQuery {
        limit: 50,
        ..ListQuery::default()
    })
    .unwrap()
}

fn texts(db: &VaporStore, id: &str) -> Vec<String> {
    let log = db.mission_log(id, 50).unwrap();
    log.into_iter().map(|e| e.text).collect()
}

#[test]
fn the_database_refuses_an_active_mission_without_a_next_check() {
    let db = store();
    let mission = start(&db, "a");
    let mut stuck = step(&mission);
    stuck.check_at = None;
    assert!(db.step_mission(HOST, &stuck, NOW).is_err());
    assert_eq!(db.mission_record(&mission.id).unwrap(), Some(mission));
}

#[test]
fn the_same_key_starts_one_mission() {
    let db = store();
    let first = start(&db, "a");
    assert_eq!(first.check_at, Some(NOW + FIRST_CHECK_SECS));
    assert_eq!(start(&db, "a").id, first.id);
    assert_ne!(start(&db, "b").id, first.id);
    assert_eq!(db.mission_records().unwrap().len(), 2);
    assert_eq!(texts(&db, &first.id), ["Ship the new version."]);
}

// [missions.start-once]
#[test]
fn a_retry_finds_the_current_mission_without_the_original_folder() {
    let db = store();
    assert_eq!(db.mission_started_by("first").unwrap(), None);
    let first = start(&db, "first");
    let moved = Edit {
        folder: Some("/src/moved".into()),
        brief: Some("Write the release notes.".into()),
        ..Edit::default()
    };
    let current = db
        .edit_mission(&first.id, &moved, Author::Person, None, NOW + 1)
        .unwrap();
    assert_eq!(
        db.mission_started_by("first").unwrap(),
        Some(current.clone())
    );
    assert_eq!(db.mission_started_by("start/first").unwrap(), None);
    assert_eq!(start(&db, "first"), current);
    assert_eq!(db.mission_records().unwrap().len(), 1);
}

#[test]
fn a_log_key_cannot_claim_a_mission_start_or_a_worker_result() {
    let db = store();
    let id = start(&db, "first").id;
    let mut entry = line(Author::Worker, EntryKind::Note, "Working.");
    entry.session = Some("w1".into());
    entry.key = Some("start/next".into());
    db.add_to_mission(&id, &entry, NOW).unwrap();
    assert_eq!(db.mission_started_by("next").unwrap(), None);
    let next = start(&db, "next");
    assert_ne!(next.id, id);
    assert_eq!(start(&db, "next").id, next.id);

    entry.key = Some("kept/w1/w1".into());
    let seq = db.add_to_mission(&id, &entry, NOW).unwrap();
    let kept = NewEntry {
        author: Author::Vapor,
        text: "Vapor kept the worktree.".into(),
        ..entry.clone()
    };
    assert_ne!(db.add_to_mission(&id, &kept, NOW).unwrap(), seq);

    entry.key = Some("turn/w1/1".into());
    db.add_to_mission(&id, &entry, NOW).unwrap();
    let mut report = step(&db.mission_record(&id).unwrap().unwrap());
    report.lines.push(NewEntry {
        kind: EntryKind::Result,
        text: "Done.".into(),
        ..entry
    });
    assert!(db.step_mission(HOST, &report, NOW).unwrap());
    assert_eq!(db.mission_log(&id, 1).unwrap()[0].text, "Done.");
}

#[test]
fn a_log_retry_belongs_to_its_sender_even_for_messages_to_another_mission() {
    let db = store();
    let id = start(&db, "a").id;
    let send = |session: Option<&str>, key: &str| {
        let author = match session {
            Some(_) => Author::Mission("other".into()),
            None => Author::Person,
        };
        let mut entry = line(author, EntryKind::Message, "Check this.");
        entry.session = session.map(str::to_owned);
        entry.key = Some(key.into());
        db.add_to_mission(&id, &entry, NOW).unwrap()
    };
    let first = send(Some("w1"), "a/b");
    assert_eq!(send(Some("w1"), "a/b"), first);
    assert_ne!(send(Some("w2"), "a/b"), first);
    assert_ne!(send(None, "a/b"), first);
    assert_ne!(send(Some("w1/a"), "b"), first);
    assert_eq!(texts(&db, &id).len(), 5);
}

#[test]
fn a_mission_talks_through_its_newest_chat() {
    let db = store();
    let id = start(&db, "a").id;
    let chat = || db.mission_record(&id).unwrap().unwrap().chat;
    assert_eq!(chat(), None);
    let mut first = session(&id, Role::Chat, "m-chat");
    db.upsert_task(&first).unwrap();
    // It is resumed under a new record, which takes the facet along.
    db.upsert_task(&session(&id, Role::Chat, "m-chat-resume-1"))
        .unwrap();
    first.state = TaskState::Exited;
    db.upsert_task(&first).unwrap();
    assert_eq!(chat().as_deref(), Some("m-chat-resume-1"));
}

// Without this index, every look at the board reads the record of every session there is.
#[test]
fn the_sessions_of_a_mission_are_found_through_the_index() {
    let db = store();
    let guard = db.inner.lock().unwrap();
    let plan = |sql: &str| {
        let rows = guard
            .conn
            .query(&format!("EXPLAIN QUERY PLAN {sql}"), &[])
            .unwrap();
        rows.iter().map(|row| row.get_string(3)).collect::<String>()
    };
    let one = concat!(
        "SELECT id FROM core_tasks WHERE ",
        session!(mission),
        "='m'"
    );
    assert!(plan(one).contains("core_tasks_mission"), "{}", plan(one));
    let all = format!("SELECT {COLUMNS} FROM missions");
    assert!(plan(&all).contains("core_tasks_mission"), "{}", plan(&all));
}

// Home reads this many times a second while sessions work, and a log can have thousands of lines.
#[test]
fn shepherd_is_found_without_reading_the_log_of_every_mission() {
    let db = store();
    start(&db, "notes/shepherd/");
    let shepherd = start(&db, "shepherd/4f2a");
    let found = db.shepherd_missions().unwrap();
    assert_eq!(
        found.into_iter().map(|m| m.id).collect::<Vec<_>>(),
        [shepherd.id]
    );
    let guard = db.inner.lock().unwrap();
    let plan = guard
        .conn
        .query(&format!("EXPLAIN QUERY PLAN {SHEPHERD_BRIEFS}"), &[])
        .unwrap();
    let steps: Vec<_> = plan.iter().map(|row| row.get_string(3)).collect();
    assert!(
        steps[0].starts_with("SEARCH mission_log USING INDEX mission_log_request"),
        "{steps:?}"
    );
}

#[test]
fn a_step_worked_out_before_somebody_wrote_changes_nothing() {
    let db = store();
    let old = start(&db, "a");
    let mut late = step(&old);
    late.lines = vec![line(Author::Manager, EntryKind::Decision, "Carry on.")];
    db.add_to_mission(
        &old.id,
        &line(Author::Person, EntryKind::Note, "Stop that."),
        NOW,
    )
    .unwrap();
    assert!(!db.step_mission(HOST, &late, NOW).unwrap());
    let seen = db.managed_mission(&old.id).unwrap().unwrap();
    assert_eq!(seen.mission.status_line, "");
    assert_eq!(seen.unread.last().unwrap().text, "Stop that.");

    let mut fresh = step(&seen.mission);
    fresh.lines = late.lines;
    assert!(db.step_mission(HOST, &fresh, NOW).unwrap());
    let after = db.managed_mission(&old.id).unwrap().unwrap();
    assert_eq!(after.mission.status_line, "On its way.");
    assert_eq!(after.unread.len(), 1, "its own line is new");
}

#[test]
fn a_turn_gets_the_oldest_unread_entries_and_every_decision_in_its_snapshot() {
    let db = store();
    let id = start(&db, "a").id;
    let add = |author, kind, text| {
        db.add_to_mission(&id, &line(author, kind, text), NOW)
            .unwrap()
    };
    let words = "Keep this. ".repeat(1000) + "Stop here.";
    add(Author::Person, EntryKind::Note, &words);
    for _ in 0..200 {
        add(Author::Worker, EntryKind::Note, "Working.");
    }
    db.set_mission(HOST, &id, MissionAct::Pause, NOW).unwrap();
    db.set_mission(HOST, &id, MissionAct::Archive, NOW).unwrap();
    db.set_mission(HOST, &id, MissionAct::Reopen, NOW).unwrap();
    let through = add(Author::Person, EntryKind::Answer, "Wait.");
    let late = add(Author::Person, EntryKind::Answer, "Go ahead.");
    let seen = db.managed_missions().unwrap().pop().unwrap();
    assert_eq!(seen.unread.last().unwrap().seq, late);
    let log = db.mission_turn_log(&seen, through, 40).unwrap();
    assert_eq!(log[1].text, words);
    let numbers: Vec<_> = log.iter().map(|e| e.seq).collect();
    assert_eq!(numbers, (1..=200).chain(203..=through).collect::<Vec<_>>());
    assert_eq!(db.mission_log(&id, 1).unwrap()[0].seq, late);
}

#[test]
fn a_workers_latest_result_is_visible_even_beyond_the_unread_page() {
    let db = store();
    let id = start(&db, "a").id;
    let mut result = line(Author::Worker, EntryKind::Result, "Done.");
    result.session = Some("worker".into());
    for _ in 0..200 {
        db.add_to_mission(&id, &line(Author::Worker, EntryKind::Note, "Working."), NOW)
            .unwrap();
    }
    let through = db.add_to_mission(&id, &result, NOW).unwrap();
    let latest = db.add_to_mission(&id, &result, NOW).unwrap();
    let seen = db.managed_mission(&id).unwrap().unwrap();
    assert_eq!(seen.unread.len(), 201);
    assert_eq!(seen.unread[199].seq, 200);
    assert_eq!(seen.unread[200].seq, latest);
    let log = db.mission_turn_log(&seen, through, 40).unwrap();
    assert_eq!(log.last().unwrap().seq, through);
}

#[test]
fn later_writes_cannot_displace_entries_from_a_turn() {
    let db = store();
    let mission = start(&db, "a");
    assert!(db.step_mission(HOST, &step(&mission), NOW).unwrap());
    let id = &mission.id;
    let note = line(Author::Worker, EntryKind::Note, "Working.");
    let through = db.add_to_mission(id, &note, NOW).unwrap();
    db.add_to_mission(id, &note, NOW).unwrap();
    let seen = db.managed_mission(id).unwrap().unwrap();
    db.add_to_mission(id, &note, NOW).unwrap();
    let log = db.mission_turn_log(&seen, through, 2).unwrap();
    assert_eq!(log.iter().map(|e| e.seq).collect::<Vec<_>>(), [1, 2]);
}

#[test]
fn a_step_is_stored_whole_or_not_at_all() {
    let db = store();
    let (one, two) = (start(&db, "a"), start(&db, "b"));
    let mut both = step(&one);
    both.lines = vec![line(
        Author::Manager,
        EntryKind::Decision,
        "Asked for help.",
    )];
    both.messages = vec![(two.id.clone(), "Please test it.".into())];
    both.asks = vec![question("db")];
    both.limit = Some(Limit::Fuel(800));
    let mut bad = both.clone();
    bad.asks.push(NewQuestion {
        choices: vec!["Only one".into()],
        ..question("other")
    });
    assert!(db.step_mission(HOST, &bad, NOW).is_err());
    assert_eq!(db.mission_record(&one.id).unwrap().unwrap(), one);
    assert_eq!(texts(&db, &two.id).len(), 1);
    assert!(open_questions(&db).is_empty());

    assert!(db.step_mission(HOST, &both, NOW).unwrap());
    let limit = |id: &str| db.mission_record(id).unwrap().unwrap().limit;
    assert_eq!((limit(&one.id), limit(&two.id)), (Some(800), None));
    let sent = db.mission_log(&two.id, 1).unwrap();
    assert_eq!(sent[0].author, Author::Mission(one.id.clone()));
    assert_eq!(open_questions(&db).len(), 1);

    // The same key changes the open question, and only its own mission can take it back.
    let mut next = step(&db.mission_record(&one.id).unwrap().unwrap());
    next.asks = vec![question("db")];
    assert!(db.step_mission(HOST, &next, NOW).unwrap());
    assert_eq!(open_questions(&db).len(), 1);
    let mut other = step(&db.mission_record(&two.id).unwrap().unwrap());
    other.withdraw = vec!["db".into()];
    assert!(db.step_mission(HOST, &other, NOW).unwrap());
    assert_eq!(open_questions(&db).len(), 1);
    let mut back = step(&db.mission_record(&one.id).unwrap().unwrap());
    back.withdraw = vec!["db".into()];
    assert!(db.step_mission(HOST, &back, NOW).unwrap());
    assert!(open_questions(&db).is_empty());
}

#[test]
fn a_message_that_nobody_reads_comes_back() {
    let db = store();
    let (one, two) = (start(&db, "a"), start(&db, "b"));
    db.set_mission(HOST, &two.id, MissionAct::Archive, NOW)
        .unwrap();
    let mut lost = step(&one);
    lost.messages = vec![(two.id.clone(), "Please test it.".into())];
    db.step_mission(HOST, &lost, NOW).unwrap();
    let back = db.mission_log(&one.id, 1).unwrap().remove(0);
    assert_eq!(
        (back.author, back.kind),
        (Author::Vapor, EntryKind::Problem)
    );
    assert!(back.text.contains("Please test it."));
}

#[test]
fn saving_the_same_settings_leaves_the_turn_alone() {
    let db = store();
    let id = start(&db, "a").id;
    let limit = Edit {
        limit: Some(Limit::Fuel(500)),
        ..Edit::default()
    };
    let mission = db
        .edit_mission(&id, &limit, Author::Person, None, NOW)
        .unwrap();
    let edit = Edit {
        title: Some(format!(" {} ", mission.title)),
        folder: Some(mission.folder.clone()),
        brief: Some(mission.brief.clone()),
        schedule: Some(Schedule::Off),
        max_workers: Some(mission.max_workers),
        models: Some(mission.models.clone()),
        ..limit
    };
    let same = db
        .edit_mission(&mission.id, &edit, Author::Person, None, NOW + 5)
        .unwrap();
    assert_eq!(same, mission);
}

// [missions.limit]
#[test]
fn a_session_sets_a_limit_or_lowers_it_and_only_the_person_raises_it() {
    let db = store();
    let id = start(&db, "a").id;
    let set = |by: Author, limit| {
        let edit = Edit {
            limit: Some(limit),
            ..Edit::default()
        };
        db.edit_mission(&id, &edit, by, None, NOW).map(|m| m.limit)
    };
    assert_eq!(set(Author::Chat, Limit::Fuel(500)), Ok(Some(500)));
    assert_eq!(set(Author::Chat, Limit::Fuel(400)), Ok(Some(400)));
    for more in [Limit::Fuel(401), Limit::Off] {
        for by in [Author::Chat, Author::Manager] {
            let no = set(by, more).unwrap_err();
            assert!(no.starts_with("Only the person"), "{no}");
        }
    }
    let no = set(Author::Person, Limit::Fuel(0)).unwrap_err();
    assert!(no.contains("at least 1 fuel"), "{no}");
    assert_eq!(set(Author::Person, Limit::Fuel(1_500)), Ok(Some(1_500)));
    // Every mission is read with its own limit.
    let other = start(&db, "b").id;
    let limits = |id: &str| {
        let record = db.mission_record(id).unwrap().unwrap();
        let managed = db.managed_mission(id).unwrap().unwrap();
        assert_eq!(managed.mission, record);
        record.limit
    };
    assert_eq!((limits(&id), limits(&other)), (Some(1_500), None));
    assert_eq!(set(Author::Person, Limit::Off), Ok(None));
    assert_eq!(
        texts(&db, &id)[1..],
        [
            "Set the limit to 500 fuel in seven days.",
            "Set the limit to 400 fuel in seven days.",
            "Set the limit to 1500 fuel in seven days.",
            "Took the limit away.",
        ]
    );
}

#[test]
fn a_new_brief_is_in_the_log_and_is_looked_at_at_once() {
    let db = store();
    let mission = start(&db, "a");
    let edit = |edit: Edit| {
        db.edit_mission(&mission.id, &edit, Author::Chat, Some("m-chat"), NOW + 5)
            .unwrap()
    };
    let same = edit(Edit {
        title: Some("Another name".into()),
        brief: Some(mission.brief.clone()),
        ..Edit::default()
    });
    assert_eq!(same.brief_revision, mission.brief_revision);
    assert_eq!(same.check_at, mission.check_at);

    let new = edit(Edit {
        brief: Some("Ship it on Friday.".into()),
        ..Edit::default()
    });
    assert!(new.brief_revision > mission.brief_revision);
    assert_eq!(new.check_at, Some(NOW + 5));
    let entry = db.mission_log(&mission.id, 1).unwrap().remove(0);
    assert_eq!((entry.author, entry.kind), (Author::Chat, EntryKind::Brief));
    assert_eq!(entry.text, "Ship it on Friday.");
    assert_eq!(entry.session.as_deref(), Some("m-chat"));
}

#[test]
fn a_schedule_keeps_its_rhythm_through_checks_and_pauses() {
    let db = store();
    let id = start(&db, "a").id;
    let day = 86_400;
    let edit = Edit {
        schedule: Some(Schedule::Every {
            secs: day,
            next: NOW + 10,
        }),
        ..Edit::default()
    };
    let mission = db
        .edit_mission(&id, &edit, Author::Person, None, NOW)
        .unwrap();
    assert_eq!(mission.check_at, Some(NOW + 10));

    // A check may come earlier than the next start, never later.
    let mut late = step(&mission);
    late.check_at = Some(NOW + 5 * day);
    db.step_mission(HOST, &late, NOW).unwrap();
    let mission = db.mission_record(&id).unwrap().unwrap();
    assert_eq!(
        (mission.check_at, mission.run_at),
        (Some(NOW + 10), Some(NOW + 10))
    );

    // Three missed days make one start, at the time of day it always had.
    db.set_mission(HOST, &id, MissionAct::Pause, NOW).unwrap();
    let back = NOW + 3 * day + 500;
    let mission = db.set_mission(HOST, &id, MissionAct::Resume, back).unwrap();
    assert_eq!(mission.run_at, Some(NOW + 10 + 4 * day));
    assert_eq!(mission.check_at, Some(back));
}

#[test]
fn closing_panes_and_late_reports_do_not_restart_the_archive_week() {
    let db = store();
    let mission = start(&db, "a");
    let id = &mission.id;
    let archived = db
        .set_mission(HOST, id, MissionAct::Archive, NOW + 60)
        .unwrap();
    assert_eq!(archived.updated, NOW + 60);
    assert!(db.step_mission(HOST, &step(&archived), NOW + 90).unwrap());
    let report = line(Author::Worker, EntryKind::Result, "Finished.");
    db.add_to_mission(id, &report, NOW + 120).unwrap();
    let after = db.mission_record(id).unwrap().unwrap();
    assert_eq!(after.updated, archived.updated);
    assert!(after.revision > archived.revision);
    db.set_mission(HOST, id, MissionAct::Pause, NOW + 150)
        .unwrap();
    let again = db
        .set_mission(HOST, id, MissionAct::Archive, NOW + 180)
        .unwrap();
    assert_eq!(again.updated, NOW + 180);
}

#[test]
fn a_paused_mission_waits_and_an_archived_one_takes_its_questions_back() {
    let db = store();
    let mission = start(&db, "a");
    let id = mission.id.as_str();
    let mut asks = step(&mission);
    asks.busy = true;
    asks.asks = vec![question("db")];
    db.step_mission(HOST, &asks, NOW).unwrap();
    let set = |act| db.set_mission(HOST, id, act, NOW + 60).unwrap();

    let paused = set(MissionAct::Pause);
    assert_eq!((paused.status, paused.check_at), (Status::Paused, None));
    assert_eq!(set(MissionAct::Pause), paused, "twice is once");
    assert_eq!(open_questions(&db).len(), 1);
    assert_eq!(db.managed_missions().unwrap().len(), 1, "a worker is open");
    assert!(db.archive_mission_from_home(HOST, id, &[], NOW).is_err());
    assert_eq!(db.mission_record(id).unwrap().unwrap(), paused);
    assert_eq!(open_questions(&db).len(), 1);
    assert_eq!(set(MissionAct::Resume).check_at, Some(NOW + 60));

    set(MissionAct::Archive);
    assert!(open_questions(&db).is_empty());
    let mut quiet = step(&db.mission_record(id).unwrap().unwrap());
    quiet.busy = false;
    db.step_mission(HOST, &quiet, NOW).unwrap();
    assert!(db.managed_missions().unwrap().is_empty());
    let reopened = set(MissionAct::Reopen);
    assert_eq!(reopened.status, Status::Active);
    assert_eq!(reopened.check_at, Some(NOW + 60 + FIRST_CHECK_SECS));
}

// [missions.chat] A client can ask through a hook without a notification row.
#[test]
fn home_archive_preserves_a_native_question_only_in_its_own_mission() {
    let db = store();
    let first = start(&db, "first");
    let other = start(&db, "other");
    db.upsert_task(&session(&first.id, Role::Worker, "worker"))
        .unwrap();
    let archive = |id| db.archive_mission_from_home(HOST, id, &["worker".into()], NOW);
    assert!(archive(&first.id).is_err());
    assert_eq!(db.mission_record(&first.id).unwrap().unwrap(), first);
    assert_eq!(archive(&other.id).unwrap().status, Status::Archived);
}

// [missions.stop] A question sent before a pause cannot start another turn.
#[test]
fn a_paused_worker_waits_for_resume_before_an_unclaimed_notice() {
    let db = store();
    let mission = start(&db, "worker");
    db.upsert_task(&session(&mission.id, Role::Worker, "author"))
        .unwrap();
    let mut active = step(&mission);
    active.manager = r#"{"workers":[{"session":"author","stage":"open"}]}"#.into();
    assert!(db.step_mission(HOST, &active, NOW).unwrap());
    db.inbox_put_peer(
        &crate::landings::InboxPut {
            id: "msg/check/7",
            session: "reviewer",
            wrapper_session: "other",
            text: "Review the commit?",
            source: "msg",
        },
        &crate::shepherd::InboxMessageMeta {
            from_session: Some("writer".into()),
            correlation_id: Some("check".into()),
            expects_reply: true,
            ..Default::default()
        },
        None,
        NOW,
    )
    .unwrap();
    let claim = || {
        let sender = crate::peers::Sender {
            record: "author",
            line: str::to_owned,
        };
        db.inbox_claim_or_warn("writer", NOW + 1800, Some(sender), |_, _| {
            Ok(Default::default())
        })
        .unwrap()
    };
    db.set_mission(HOST, &mission.id, MissionAct::Pause, NOW + 1)
        .unwrap();
    assert!(claim().is_none());
    db.set_mission(HOST, &mission.id, MissionAct::Resume, NOW + 1800)
        .unwrap();
    assert_eq!(claim().unwrap().text, "msg/check/7");
}

// [missions.stop]
#[test]
fn a_pause_holds_only_the_missions_message_until_resume() {
    use crate::landings::{InboxPut, Queued};

    let db = store();
    let mission = start(&db, "a");
    let key = format!("mission/{}/1", mission.id);
    let save = |key: &str| {
        let mut pending = step(&db.mission_record(&mission.id).unwrap().unwrap());
        pending.manager = serde_json::json!({
            "workers": [{
                "name": "w1", "session": "worker", "stage": "open", "owes": true,
                "tell": {"key": key, "at": NOW, "text": "Check the download."}
            }]
        })
        .to_string();
        assert!(db.step_mission(HOST, &pending, NOW).unwrap());
    };
    save(&key);
    let put = InboxPut {
        id: &key,
        session: "worker",
        wrapper_session: "wrapper",
        text: "Check the download.",
        source: "mission",
    };
    let set = |act| db.set_mission(HOST, &mission.id, act, NOW).unwrap();
    let claim = || db.inbox_claim("wrapper", NOW).unwrap();

    // A pause before the insert leaves the key free for the manager's retry.
    set(MissionAct::Pause);
    assert_eq!(
        db.inbox_put_checked(&put, None, None, NOW).unwrap(),
        Queued::NoSession
    );
    set(MissionAct::Resume);
    assert!(
        !db.inbox_put(
            &InboxPut {
                session: "other",
                ..put
            },
            NOW
        )
        .unwrap()
    );
    let next = format!("mission/{}/2", mission.id);
    let later = InboxPut { id: &next, ..put };
    assert!(!db.inbox_put(&later, NOW).unwrap());
    assert!(db.inbox_put(&put, NOW).unwrap());

    // A pause after the insert leaves the original line in the queue.
    set(MissionAct::Pause);
    let other = InboxPut {
        id: "msg/1",
        source: "msg",
        text: "News.",
        ..put
    };
    assert!(db.inbox_put(&other, NOW).unwrap());
    assert_eq!(claim(), Some(("msg/1".into(), "News.".into())));
    assert!(db.inbox_settle("wrapper", "msg/1", "sent", NOW).unwrap());
    assert_eq!(claim(), None);
    set(MissionAct::Resume);
    let delivery = |session: &str, key: &str| db.mission_delivery(session, key, NOW).unwrap();
    assert_eq!(delivery("worker", &key), Delivery::Unconfirmed);
    assert_eq!(claim(), Some((key.clone(), put.text.into())));
    assert_eq!(delivery("worker", &key), Delivery::Claimed);
    let expired = NOW + crate::landings::INBOX_CLAIM_SECS;
    assert_eq!(
        db.mission_delivery("worker", &key, expired).unwrap(),
        Delivery::Unconfirmed
    );
    assert!(db.inbox_settle("wrapper", &key, "sent", NOW).unwrap());
    assert_eq!(delivery("worker", &key), Delivery::Delivered);
    assert_eq!(delivery("other", &key), Delivery::Unconfirmed);
    assert_eq!(delivery("worker", &next), Delivery::Unconfirmed);
    assert_eq!(delivery("worker", "msg/1"), Delivery::Unconfirmed);
    assert_eq!(claim(), None);

    // An archive can close the worker and move the words to its next prompt.
    // Reopening must never deliver the old copy as well.
    save(&next);
    assert!(db.inbox_put(&later, NOW).unwrap());
    let archived = set(MissionAct::Archive);
    assert_eq!(claim(), None);
    assert!(db.step_mission(HOST, &step(&archived), NOW).unwrap());
    set(MissionAct::Reopen);
    assert_eq!(claim(), None);
}

fn waiting_instruction(db: &VaporStore) -> (String, String) {
    let mut pending = step(&start(db, "tell"));
    let key = format!("mission/{}/1", pending.id);
    pending.manager = serde_json::json!({
        "workers": [{
            "name": "w1", "session": "worker", "stage": "open", "ran": true, "owes": true,
            "tell": {"key": key, "at": NOW, "text": "Check the download."}
        }]
    })
    .to_string();
    assert!(db.step_mission(HOST, &pending, NOW).unwrap());
    let put = crate::landings::InboxPut {
        id: &key,
        session: "worker",
        wrapper_session: "wrapper",
        text: "Check the download.",
        source: "mission",
    };
    assert!(db.inbox_put(&put, NOW).unwrap());
    (pending.id, key)
}

// The manager saw no receipt, so it closed the old pane before reopening.
fn timeout_step(db: &VaporStore, id: &str, key: &str, now: Secs) -> MissionStep {
    let mut reopen = step(&db.mission_record(id).unwrap().unwrap());
    assert_eq!(
        db.mission_delivery("worker", key, now).unwrap(),
        Delivery::Unconfirmed
    );
    reopen.manager = serde_json::json!({
        "workers": [{
            "name": "w1", "session": "worker", "ran": true,
            "stage": {"ended": {"why": "again", "closing": true}},
            "tell": {"key": key, "at": NOW, "text": "Check the download."}
        }]
    })
    .to_string();
    reopen
}

// [missions.recover] A paused worker can receive old text just before cleanup.
#[test]
fn worker_timeout_retains_a_fresh_claim_or_receipt_on_an_old_instruction() {
    for confirmed in [false, true] {
        let db = store();
        let (_, key) = waiting_instruction(&db);
        let now = NOW + crate::landings::INBOX_KEEP_SECS;
        assert_eq!(db.inbox_claim("wrapper", now).unwrap().unwrap().0, key);
        let expected = if confirmed {
            assert!(db.inbox_settle("wrapper", &key, "sent", now).unwrap());
            Delivery::Delivered
        } else {
            Delivery::Claimed
        };
        let prune = |id: &str, at| {
            let put = crate::landings::InboxPut {
                id,
                session: "other",
                wrapper_session: "other-wrapper",
                text: "News.",
                source: "msg",
            };
            assert!(db.inbox_put(&put, at).unwrap());
            db.mission_delivery("worker", &key, at).unwrap()
        };
        assert_eq!(prune("msg/1", now + 1), expected);
        assert_eq!(
            prune("msg/2", now + crate::landings::INBOX_KEEP_SECS + 1),
            Delivery::Unconfirmed
        );
    }
}

// [missions.stop] [missions.recover]
#[test]
fn worker_timeout_receipt_outlasts_a_pause_and_inbox_cleanup() {
    let db = store();
    let (id, key) = waiting_instruction(&db);
    assert_eq!(db.inbox_claim("wrapper", NOW).unwrap().unwrap().0, key);
    db.set_mission(HOST, &id, MissionAct::Pause, NOW + 1)
        .unwrap();
    let sent = NOW + 2;
    assert!(db.inbox_settle("wrapper", &key, "sent", sent).unwrap());

    // Nobody reads the manager until an unrelated message prunes the receipt.
    let now = sent + crate::landings::INBOX_KEEP_SECS + 1;
    let other = crate::landings::InboxPut {
        id: "msg/news",
        session: "other",
        wrapper_session: "other-wrapper",
        text: "News.",
        source: "msg",
    };
    assert!(db.inbox_put(&other, now).unwrap());
    assert_eq!(
        db.mission_delivery("worker", &key, now).unwrap(),
        Delivery::Unconfirmed
    );
    let saved = db.managed_mission(&id).unwrap().unwrap();
    assert_eq!(saved.mission.status, Status::Paused);
    let manager: serde_json::Value = serde_json::from_str(&saved.manager).unwrap();
    let tell = &manager["workers"][0]["tell"];
    assert_eq!(tell["key"], key);
    assert_eq!(tell["delivered"], true);

    db.set_mission(HOST, &id, MissionAct::Resume, now).unwrap();
    let replay = crate::landings::InboxPut {
        id: &key,
        session: "worker",
        wrapper_session: "wrapper",
        text: "Check the download.",
        source: "mission",
    };
    assert!(!db.inbox_put(&replay, now).unwrap());
    assert_eq!(db.inbox_claim("wrapper", now).unwrap(), None);
}

// [missions.turn] A receipt for a replaced key or a previous session is stale.
#[test]
fn worker_timeout_receipt_leaves_a_different_assignment_alone() {
    for replaced in [true, false] {
        let db = store();
        let (id, key) = waiting_instruction(&db);
        assert!(db.inbox_claim("wrapper", NOW).unwrap().is_some());
        let mut next = step(&db.mission_record(&id).unwrap().unwrap());
        let session = if replaced { "worker" } else { "another" };
        let next_key = if replaced {
            format!("mission/{id}/2")
        } else {
            key.clone()
        };
        next.manager = serde_json::json!({
            "workers": [{
                "name": "w1", "session": session, "stage": "open", "owes": true,
                "tell": {"key": next_key, "at": NOW, "text": "Read the log."}
            }]
        })
        .to_string();
        assert!(db.step_mission(HOST, &next, NOW).unwrap());
        let before = db.managed_mission(&id).unwrap();
        assert!(db.inbox_settle("wrapper", &key, "sent", NOW).unwrap());
        assert_eq!(db.managed_mission(&id).unwrap(), before);
    }
}

// [missions.turn] The inbox and the manager must commit the receipt together.
#[test]
fn worker_timeout_receipt_can_retry_after_an_interrupted_manager_write() {
    let db = store();
    let (id, key) = waiting_instruction(&db);
    assert!(db.inbox_claim("wrapper", NOW).unwrap().is_some());
    let before = db.managed_mission(&id).unwrap();
    db.write_missions(|conn| {
        conn.exec_batch(
            "CREATE TEMP TRIGGER interrupt BEFORE UPDATE OF manager ON missions
             BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
    })
    .unwrap();
    assert!(db.inbox_settle("wrapper", &key, "sent", NOW).is_err());
    assert_eq!(db.managed_mission(&id).unwrap(), before);
    assert_eq!(
        db.mission_delivery("worker", &key, NOW).unwrap(),
        Delivery::Claimed
    );
    db.write_missions(|conn| conn.exec_batch("DROP TRIGGER interrupt"))
        .unwrap();
    assert!(db.inbox_settle("wrapper", &key, "sent", NOW).unwrap());
    assert_eq!(
        db.mission_delivery("worker", &key, NOW).unwrap(),
        Delivery::Delivered
    );
}

// [missions.recover] [missions.turn]
#[test]
fn worker_timeout_cannot_repeat_an_instruction_claimed_before_the_save() {
    for (age, confirmed) in [(120, false), (120, true), (210, true)] {
        let db = store();
        let (id, key) = waiting_instruction(&db);
        let now = NOW + age;
        let reopen = timeout_step(&db, &id, &key, now);
        let (claimed, _) = db.inbox_claim("wrapper", now).unwrap().unwrap();
        assert_eq!(claimed, key);
        if confirmed {
            assert!(db.inbox_settle("wrapper", &key, "sent", now).unwrap());
        }
        assert!(!db.step_mission(HOST, &reopen, now).unwrap());
        if !confirmed {
            assert!(db.inbox_settle("wrapper", &key, "sent", now).unwrap());
        }
        assert_eq!(
            db.mission_delivery("worker", &key, now).unwrap(),
            Delivery::Delivered
        );
        assert_eq!(db.inbox_claim("wrapper", now).unwrap(), None);
    }
}

// [missions.recover] A stale timeout must also lose a race to an uncertain Enter.
#[test]
fn an_uncertain_enter_invalidates_a_reopen_without_claiming_delivery() {
    let db = store();
    let (id, key) = waiting_instruction(&db);
    assert!(db.inbox_claim("wrapper", NOW).unwrap().is_some());
    let now = NOW + crate::landings::INBOX_CLAIM_SECS;
    let reopen = timeout_step(&db, &id, &key, now);
    assert!(
        db.inbox_settle("wrapper", &key, "unconfirmed", now)
            .unwrap()
    );
    assert_eq!(
        db.mission_delivery("worker", &key, now).unwrap(),
        Delivery::MayHaveSent
    );
    assert!(!db.step_mission(HOST, &reopen, now).unwrap());
    let saved = db.managed_mission(&id).unwrap().unwrap();
    let manager: serde_json::Value = serde_json::from_str(&saved.manager).unwrap();
    let tell = &manager["workers"][0]["tell"];
    assert_eq!(tell["key"], key);
    assert_eq!(tell["uncertain"], true);
    assert_ne!(tell["delivered"], true);
}

// [missions.recover] The reset poll and the wrapper's receipt use separate queues.
#[test]
fn an_inbox_reset_racing_enter_preserves_only_an_attempted_instruction() {
    for (claimed, expired) in [(false, false), (true, false), (true, true)] {
        let db = store();
        let (id, key) = waiting_instruction(&db);
        if claimed {
            assert_eq!(db.inbox_claim("wrapper", NOW).unwrap().unwrap().0, key);
        }
        let now = NOW + crate::landings::INBOX_CLAIM_SECS;
        let reopen = timeout_step(&db, &id, &key, now);
        if expired {
            db.inbox_claim_with("wrapper", now, |_, _| Ok(Default::default()))
                .unwrap();
            assert_eq!(db.inbox("worker").unwrap()[0].state, "queued");
        }
        assert_eq!(db.inbox_reset("wrapper", Some("worker"), now).unwrap(), 1);
        assert!(
            !db.inbox_settle("wrapper", &key, InboxSettle::UNCONFIRMED, now)
                .unwrap()
        );
        let saved = db.managed_mission(&id).unwrap().unwrap();
        let manager: serde_json::Value = serde_json::from_str(&saved.manager).unwrap();
        let tell = &manager["workers"][0]["tell"];
        assert_eq!(tell["uncertain"] == true, claimed);
        assert_ne!(tell["delivered"], true);
        let expected = if claimed {
            InboxSettle::UNCONFIRMED
        } else {
            crate::landings::INBOX_STALE
        };
        assert_eq!(
            db.inbox("worker").unwrap()[0].outcome.as_deref(),
            Some(expected)
        );
        assert_eq!(db.step_mission(HOST, &reopen, now).unwrap(), !claimed);
        assert!(db.inbox_claim("wrapper", now + 1).unwrap().is_none());
    }
}

// [missions.recover] A slow wrapper can confirm after its claim expired.
#[test]
fn worker_timeout_cannot_repeat_an_instruction_confirmed_after_expiry() {
    for closing in [false, true] {
        let db = store();
        let (id, key) = waiting_instruction(&db);
        assert!(db.inbox_claim("wrapper", NOW).unwrap().is_some());
        let now = NOW + crate::landings::INBOX_CLAIM_SECS;
        let mut reopen = timeout_step(&db, &id, &key, now);
        if closing {
            // The receipt races the next save, after the first close request.
            assert!(db.step_mission(HOST, &reopen, now).unwrap());
            reopen = step(&db.mission_record(&id).unwrap().unwrap());
        }
        assert!(db.inbox_settle("wrapper", &key, "sent", now).unwrap());
        assert!(!db.step_mission(HOST, &reopen, now).unwrap());
    }
}

// [missions.recover] An unrelated message cannot hold up an undelivered instruction.
#[test]
fn worker_timeout_keeps_the_fallback_before_a_claim_or_after_failure() {
    for failed in [false, true] {
        let db = store();
        let (id, key) = waiting_instruction(&db);
        if failed {
            assert!(db.inbox_claim("wrapper", NOW).unwrap().is_some());
            assert!(db.inbox_settle("wrapper", &key, "failed", NOW).unwrap());
        }
        let now = NOW + 120;
        let reopen = timeout_step(&db, &id, &key, now);
        let other = crate::landings::InboxPut {
            id: "msg/1",
            session: "worker",
            wrapper_session: "other",
            text: "News.",
            source: "msg",
        };
        assert!(db.inbox_put(&other, now).unwrap());
        assert!(db.inbox_claim("other", now).unwrap().is_some());
        assert!(db.inbox_settle("other", other.id, "sent", now).unwrap());
        assert!(db.step_mission(HOST, &reopen, now).unwrap());
        assert_eq!(db.inbox_claim("wrapper", now).unwrap(), None);
    }
}

// [missions.stop] [missions.limit] A check that failed starts a turn, as an instruction does.
#[test]
fn text_about_a_failed_check_waits_while_its_workers_mission_does() {
    let db = store();
    let id = start(&db, "a").id;
    let save = |full: serde_json::Value, waiting: bool| {
        let mut held = step(&db.mission_record(&id).unwrap().unwrap());
        held.manager = serde_json::json!({
            "limit": {"full": full},
            "pace": {"waiting": waiting},
            "workers": [
                {"session": "worker", "stage": "open"},
                {"session": "ended", "stage": {"ended": {"why": "finished", "closing": false}}}
            ]
        })
        .to_string();
        assert!(db.step_mission(HOST, &held, NOW).unwrap());
    };
    save(serde_json::Value::Null, false);
    for (mission, role, name) in [
        (id.as_str(), Role::Worker, "worker"),
        (&id, Role::Worker, "ended"),
        (&id, Role::Chat, "chat"),
        ("m-gone", Role::Worker, "other"),
    ] {
        db.upsert_task(&session(mission, role, name)).unwrap();
    }
    let fails = |session: &str, n: u32| {
        let put = crate::landings::InboxPut {
            id: &format!("landing/{session}/{n}"),
            session,
            wrapper_session: session,
            text: "A check failed.",
            source: "landing",
        };
        assert!(db.inbox_put(&put, NOW).unwrap());
    };
    let arrives = |session: &str| {
        let claimed = db.inbox_claim(session, NOW).unwrap();
        claimed.is_some_and(|(id, _)| db.inbox_settle(session, &id, "sent", NOW).unwrap())
    };
    let set = |act| db.set_mission(HOST, &id, act, NOW).unwrap();
    set(MissionAct::Pause);
    fails("worker", 1);
    let review = crate::landings::InboxPut {
        id: "landing-recall/l-1/review-1/to/worker",
        session: "worker",
        wrapper_session: "worker",
        text: "Review the new commit.",
        source: "landing-recall",
    };
    let urgent = crate::landings::InboxPut {
        id: "landing-recall/l-1/100",
        text: "Could not confirm cancellation.",
        ..review
    };
    assert!(db.inbox_put(&review, NOW).unwrap());
    assert!(db.inbox_put(&urgent, NOW).unwrap());
    let (key, _) = db.inbox_claim("worker", NOW).unwrap().unwrap();
    assert_eq!(key, urgent.id);
    assert!(db.inbox_settle("worker", &key, "sent", NOW).unwrap());
    assert!(!arrives("worker"));
    // The person can go on in the chat, and in a session that the mission is done with.
    for other in ["chat", "ended", "other"] {
        fails(other, 1);
        assert!(arrives(other), "{other}");
    }
    set(MissionAct::Resume);
    assert!(arrives("worker"));
    let (key, _) = db.inbox_claim("worker", NOW).unwrap().unwrap();
    assert_eq!(key, review.id);
    assert!(db.inbox_settle("worker", &key, "sent", NOW).unwrap());

    save(serde_json::json!({"limit": 500, "until": NOW + 60}), false);
    fails("worker", 2);
    assert!(!arrives("worker"));
    save(serde_json::Value::Null, true);
    assert!(!arrives("worker"));
    fails("chat", 2);
    assert!(arrives("chat"));
    save(serde_json::Value::Null, false);
    assert!(arrives("worker"));
}

// [missions.limit] Another worker can reach the limit before a wrapper asks for its text.
#[test]
fn text_that_waits_for_a_wrapper_waits_for_the_limit_too() {
    let db = store();
    let mission = start(&db, "a");
    let key = format!("mission/{}/1", mission.id);
    let save = |full: serde_json::Value, waiting: bool| {
        let mut pending = step(&db.mission_record(&mission.id).unwrap().unwrap());
        pending.manager = serde_json::json!({
            "limit": {"full": full},
            "pace": {"waiting": waiting},
            "workers": [{
                "name": "w1", "session": "worker", "stage": "open", "owes": true,
                "tell": {"key": key, "at": NOW, "text": "Check the download."}
            }]
        })
        .to_string();
        assert!(db.step_mission(HOST, &pending, NOW).unwrap());
    };
    let put = crate::landings::InboxPut {
        id: &key,
        session: "worker",
        wrapper_session: "wrapper",
        text: "Check the download.",
        source: "mission",
    };
    save(serde_json::Value::Null, false);
    assert!(db.inbox_put(&put, NOW).unwrap());
    save(serde_json::json!({"limit": 500, "until": NOW + 60}), false);
    assert_eq!(db.inbox_claim("wrapper", NOW).unwrap(), None);
    save(serde_json::Value::Null, true);
    assert_eq!(db.inbox_claim("wrapper", NOW).unwrap(), None);
    save(serde_json::Value::Null, false);
    let text = Some((key.clone(), put.text.into()));
    assert_eq!(db.inbox_claim("wrapper", NOW).unwrap(), text);
}

// Looking at an old mission must not start anything.
#[test]
fn a_mission_that_comes_back_from_the_archive_to_be_read_stays_paused() {
    let db = store();
    let id = start(&db, "a").id;
    let set = |act| db.set_mission(HOST, &id, act, NOW).unwrap();
    set(MissionAct::Archive);
    let read = set(MissionAct::Pause);
    assert_eq!((read.status, read.check_at), (Status::Paused, None));
    assert_eq!(read.status_line, OPENED);
    // Rows saved before the daemon watched paused chats can still have busy=0.
    db.write_missions(|conn| {
        conn.execute(
            "UPDATE missions SET busy=0 WHERE id=?1",
            &[id.as_str().into()],
        )
    })
    .unwrap();
    assert_eq!(db.managed_missions().unwrap()[0].mission, read);
    assert_eq!(
        set(MissionAct::Pause),
        read,
        "looking twice is looking once"
    );
    let on = set(MissionAct::Resume);
    assert_eq!((on.status, on.check_at), (Status::Active, Some(NOW)));
    assert_eq!(on.status_line, "");
}

#[test]
fn the_manager_reads_its_open_questions_as_it_asked_them() {
    let db = store();
    let mission = start(&db, "a");
    let mut asks = step(&mission);
    let mut long = question("long");
    long.question = "Why\nnot? ".repeat(60);
    long.choices.clear();
    asks.asks = vec![question("db"), long.clone(), question("old")];
    db.step_mission(HOST, &asks, NOW).unwrap();
    let mut content = question("own").content(&mission.id);
    content.refs.session = Some("m-w1".into());
    db.open_notification(
        by_vapor(HOST, NOW),
        "ntf_1",
        "session/m-w1/ask/own",
        content,
    )
    .unwrap()
    .unwrap();
    let mut next = step(&db.mission_record(&mission.id).unwrap().unwrap());
    next.withdraw = vec!["old".into()];
    db.step_mission(HOST, &next, NOW).unwrap();

    let mut open = db.mission_questions(&mission.id).unwrap();
    open.sort_by(|a, b| a.key.cmp(&b.key));
    assert_eq!(open, [question("db"), long]);
    let other = start(&db, "b");
    assert!(db.mission_questions(&other.id).unwrap().is_empty());
}

#[test]
fn an_unknown_log_entry_stops_only_its_mission_until_it_can_be_read() {
    for column in ["author", "kind"] {
        let db = store();
        let bad = start(&db, "a");
        let good = start(&db, "b");
        let id = bad.id.as_str();
        let note = line(Author::Person, EntryKind::Note, "Wait for my decision.");
        db.add_to_mission(id, &note, NOW).unwrap();
        db.add_to_mission(id, &line(Author::Vapor, EntryKind::Note, "Later."), NOW)
            .unwrap();
        let before = db.managed_mission(id).unwrap().unwrap();
        let change = |value: &str| {
            db.write_missions(|conn| {
                conn.execute(
                    &format!("UPDATE mission_log SET {column}=?2 WHERE mission_id=?1 AND seq=2"),
                    &[id.into(), value.into()],
                )
            })
            .unwrap();
        };
        change("unknown");
        let managed = db.managed_missions().unwrap();
        assert_eq!(managed.len(), 1);
        assert_eq!(managed[0].mission, good);
        assert!(db.step_mission(HOST, &step(&good), NOW).unwrap());
        assert!(db.managed_mission(id).is_err());
        assert!(db.step_mission(HOST, &step(&before.mission), NOW).is_err());

        // The bad entry is older than the preview, even when no log was requested.
        for lines in [0, 1, 12] {
            let list = db.list_missions(None, lines).unwrap();
            assert_eq!(list.len(), 2);
            let stuck = list.iter().find(|m| m.mission.id == id).unwrap();
            assert_eq!(stuck.mission.status, Status::Paused);
            assert_eq!(stuck.mission.check_at, None);
            assert!(stuck.mission.status_line.contains("log entry 2"));
            let other = list.iter().find(|m| m.mission.id == good.id).unwrap();
            assert_eq!(other.mission.status, Status::Active);
        }
        let log = db.mission_log(id, 3).unwrap();
        assert_eq!(log[1].text, note.text);
        assert_eq!(log[1].author, Author::Vapor);
        assert_eq!(log[1].kind, EntryKind::Note);
        change(if column == "author" { "person" } else { "note" });
        assert_eq!(db.managed_mission(id).unwrap().unwrap(), before);
        assert_eq!(db.managed_missions().unwrap().len(), 2);
    }
}

#[test]
fn a_broken_log_cannot_hide_a_decision_or_keep_the_manager_rereading_it() {
    let db = store();
    let bad = start(&db, "a");
    let good = start(&db, "b");
    assert!(db.step_mission(HOST, &step(&bad), NOW).unwrap());
    let answer = line(Author::Person, EntryKind::Answer, "Wait.");
    db.add_to_mission(&bad.id, &answer, NOW).unwrap();
    let before = db.managed_mission(&bad.id).unwrap().unwrap();
    let mut ahead = step(&before.mission);
    ahead.read_to += 1;
    assert!(db.step_mission(HOST, &ahead, NOW).is_err());
    let change = |sql: &str| {
        db.write_missions(|conn| conn.execute(sql, &[bad.id.as_str().into()]))
            .unwrap();
    };
    for (damage, repair) in [
        (
            "UPDATE mission_log SET seq=3 WHERE mission_id=?1 AND seq=2",
            "UPDATE mission_log SET seq=2 WHERE mission_id=?1 AND seq=3",
        ),
        (
            "UPDATE mission_log SET text=x'FF' WHERE mission_id=?1 AND seq=2",
            "UPDATE mission_log SET text='Wait.' WHERE mission_id=?1 AND seq=2",
        ),
        (
            "UPDATE missions SET read_to=3 WHERE id=?1",
            "UPDATE missions SET read_to=1 WHERE id=?1",
        ),
        (
            "UPDATE missions SET read_to='unknown' WHERE id=?1",
            "UPDATE missions SET read_to=1 WHERE id=?1",
        ),
    ] {
        change(damage);
        let managed = db.managed_missions().unwrap();
        assert_eq!(managed.len(), 1, "{damage}");
        assert_eq!(managed[0].mission, good);
        assert!(db.step_mission(HOST, &step(&before.mission), NOW).is_err());
        let shown = db.list_missions(Some(&bad.id), 1).unwrap();
        assert_eq!(shown[0].mission.status, Status::Paused);
        assert!(shown[0].mission.status_line.contains("log"));
        change(repair);
        assert_eq!(db.managed_mission(&bad.id).unwrap().unwrap(), before);
    }
}

#[test]
fn a_worker_still_counts_in_its_folder_when_its_mission_is_blocked() {
    let db = store();
    let owner = start(&db, "owner");
    let neighbor = start(&db, "neighbor");
    let mut working = step(&owner);
    working.busy = true;
    working.manager = r#"{"workers":[{"session":"m-w1"}]}"#.into();
    assert!(db.step_mission(HOST, &working, NOW).unwrap());
    db.set_mission(HOST, &owner.id, MissionAct::Pause, NOW)
        .unwrap();
    db.write_missions(|conn| {
        conn.execute(
            "UPDATE mission_log SET kind='unknown' WHERE mission_id=?1 AND seq=2",
            &[owner.id.as_str().into()],
        )
    })
    .unwrap();

    assert!(db.managed_mission(&owner.id).is_err());
    let others = db.other_mission_managers(&neighbor).unwrap();
    assert_eq!(others.len(), 1);
    assert_eq!(others[0].manager, working.manager);
    let elsewhere = Edit {
        folder: Some("/src/elsewhere".into()),
        ..Edit::default()
    };
    let moved = db
        .edit_mission(&neighbor.id, &elsewhere, Author::Person, None, NOW)
        .unwrap();
    // Only the daemon knows where each worker actually runs.
    let others = db.other_mission_managers(&moved).unwrap();
    assert_eq!(others[0].folder, owner.folder);
    assert_eq!(others[0].manager, working.manager);
}

#[test]
fn invalid_bytes_in_a_manager_do_not_stop_other_missions() {
    let db = store();
    let bad = start(&db, "a");
    let good = start(&db, "b");
    db.write_missions(|conn| {
        conn.execute(
            "UPDATE missions SET manager=CAST(x'FF' AS TEXT) WHERE id=?1",
            &[bad.id.as_str().into()],
        )
    })
    .unwrap();
    let found = db.managed_mission(&bad.id).unwrap().unwrap();
    assert!(found.manager.is_empty());
    assert_eq!(found.mission, bad);
    assert_eq!(db.list_missions(None, 1).unwrap().len(), 2);
    assert_eq!(db.managed_mission(&good.id).unwrap().unwrap().mission, good);
    assert_eq!(db.other_mission_managers(&good).unwrap()[0].manager, "");
    db.read_missions(|conn| {
        let rows = conn.query(
            "SELECT hex(manager) FROM missions WHERE id=?1",
            &[bad.id.as_str().into()],
        )?;
        assert_eq!(rows[0].text(0), "FF");
        Ok(())
    })
    .unwrap();
}

#[test]
fn a_read_warning_cannot_change_a_pause_or_reopen_a_dismissed_notice() {
    let db = store();
    let id = start(&db, "a").id;
    let paused = db.set_mission(HOST, &id, MissionAct::Pause, NOW).unwrap();
    let problems = BTreeMap::from([(id.clone(), "Vapor can't read this log.".to_string())]);
    let check = |now, problems| db.mission_read_warnings(HOST, now, problems).unwrap();
    assert!(check(NOW, &problems));
    assert!(!check(NOW + 599, &problems));
    assert!(check(NOW + 600, &problems));
    let warning = db.needs_you().unwrap().pop().unwrap();
    assert_eq!(warning.content.refs.mission.as_deref(), Some(id.as_str()));
    db.write_missions(|conn| {
        notifications::clear_in(conn, &by_vapor(HOST, NOW + 601), &warning.key)
    })
    .unwrap();
    assert!(!check(NOW + 1200, &problems));
    assert_eq!(db.needs_you_count().unwrap(), 0);
    assert!(check(NOW + 1201, &BTreeMap::new()));
    assert_eq!(db.mission_record(&id).unwrap().unwrap(), paused);
}

#[test]
fn an_unreadable_mission_row_does_not_hide_its_neighbors() {
    let db = store();
    let bad = start(&db, "a");
    let good = start(&db, "b");
    let newer = start(&db, "c");
    // The CHECK requires a time, but SQLite accepts nonnumeric text here.
    db.write_missions(|conn| {
        conn.execute(
            "UPDATE missions SET check_at='unknown' WHERE id=?1",
            &[bad.id.as_str().into()],
        )?;
        // Simulate a newer schema that permits another status.
        conn.exec_batch("PRAGMA ignore_check_constraints=ON")?;
        conn.execute(
            "UPDATE missions SET status='unknown',busy=1 WHERE id=?1",
            &[newer.id.as_str().into()],
        )?;
        conn.exec_batch("PRAGMA ignore_check_constraints=OFF")
    })
    .unwrap();
    let mut problems = BTreeMap::new();
    let managed = db.managed_with_problems(&mut problems).unwrap();
    assert_eq!(managed.len(), 1);
    assert_eq!(managed[0].mission, good);
    assert_eq!(problems.len(), 2);
    assert!(problems[&bad.id].contains("next check"));
    assert!(problems[&newer.id].contains("status"));
    assert_eq!(db.other_mission_managers(&good).unwrap().len(), 2);
    let list = db.list_missions(None, 12).unwrap();
    assert_eq!(list.len(), 3);
    let stuck = list.iter().find(|m| m.mission.id == bad.id).unwrap();
    assert_eq!(stuck.mission.status, Status::Paused);
    assert!(stuck.mission.status_line.contains("next check"));
    let unknown = list.iter().find(|m| m.mission.id == newer.id).unwrap();
    assert_eq!(unknown.mission.status, Status::Paused);
    assert!(unknown.mission.status_line.contains("status"));
    assert_eq!(db.mission_records().unwrap().len(), 3);
    let mut next = step(&good);
    next.messages.push((newer.id, "Please test it.".into()));
    assert!(db.step_mission(HOST, &next, NOW).unwrap());
    assert_eq!(
        db.mission_log(&good.id, 1).unwrap()[0].kind,
        EntryKind::Problem
    );
}

#[test]
fn the_list_has_the_newest_lines_of_each_log() {
    let db = store();
    let (one, two) = (start(&db, "a"), start(&db, "b"));
    for text in ["First.", "Second.", "Third."] {
        let line = line(Author::Person, EntryKind::Note, text);
        db.add_to_mission(&one.id, &line, NOW + 5).unwrap();
    }
    let lines = |of: &Listed| of.log.iter().map(|e| e.text.clone()).collect::<Vec<_>>();
    let all = db.list_missions(None, 2).unwrap();
    assert_eq!(all[0].mission.id, one.id, "it changed last");
    assert_eq!(lines(&all[0]), ["Second.", "Third."]);
    assert_eq!(all[0].manager, "{}");
    let found = db.list_missions(Some(&two.id), 2).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(lines(&found[0]), ["Ship the new version."]);
}

fn answer(db: &VaporStore, row: &NotificationRow, action: &str, said: Option<&str>) {
    let own_words = action == "reply";
    let given = Given {
        action: action.into(),
        value: said.filter(|_| !own_words).map(Into::into),
        text: said.filter(|_| own_words).map(Into::into),
    };
    let answer = Step::Answer { given, seen: None };
    db.notification_step(by_vapor(HOST, NOW + 9), &row.id, &answer)
        .unwrap()
        .unwrap();
}

#[test]
fn a_worker_cannot_use_a_log_key_to_suppress_an_answer() {
    let db = store();
    let mission = start(&db, "a");
    let id = &mission.id;
    let mut ask = step(&mission);
    ask.asks.push(question("db"));
    assert!(db.step_mission(HOST, &ask, NOW).unwrap());
    let row = open_questions(&db).pop().unwrap();
    let mut note = line(Author::Worker, EntryKind::Note, "Waiting.");
    note.session = Some("w1".into());
    note.key = Some(row.id.clone());
    let seq = db.add_to_mission(id, &note, NOW).unwrap();
    answer(&db, &row, "choose", Some("SQLite"));
    assert_eq!(db.add_to_mission(id, &note, NOW).unwrap(), seq);
    let seen = db.managed_mission(id).unwrap().unwrap();
    let [note, reply] = seen.unread.as_slice() else {
        panic!("{:?}", seen.unread);
    };
    assert_eq!(note.seq, seq);
    assert_eq!(
        (&reply.author, reply.kind),
        (&Author::Person, EntryKind::Answer)
    );
    assert_eq!(reply.key.as_deref(), Some(r#"["db","SQLite"]"#));
    assert_eq!(
        db.mission_log(id, 1).unwrap()[0].key.as_ref(),
        Some(&row.id)
    );
}

#[test]
fn only_an_answer_to_this_missions_own_question_carries_its_key() {
    let db = store();
    let mission = start(&db, "a");
    let id = &mission.id;
    let mut ask = question("manager");
    ask.choices = vec!["Try again now".into(), "Pause the mission".into()];
    let own = question_key(id, &ask.key);
    let other = question_key("other", &ask.key);
    let cases = [
        (own.as_str(), "reply"),
        (other.as_str(), "choose"),
        ("session/w1/ask/manager", "choose"),
        (own.as_str(), "choose"),
    ];
    for (i, (key, action)) in cases.into_iter().enumerate() {
        db.open_notification(
            by_vapor(HOST, NOW),
            &format!("ntf_{i}"),
            key,
            ask.content(id),
        )
        .unwrap()
        .unwrap();
        let row = db.unresolved_notification(key).unwrap().unwrap();
        answer(&db, &row, action, Some("Pause the mission"));
    }
    let seen = db.managed_mission(id).unwrap().unwrap();
    let answers = &seen.unread[1..];
    assert_eq!(answers.len(), 4);
    assert!(answers.iter().all(|e| e.text == answers[0].text));
    let keys: Vec<_> = answers.iter().map(|e| e.key.as_deref()).collect();
    assert_eq!(
        keys,
        [
            // The person typed these words, so nothing may take them for a choice.
            Some(r#"["manager",null,"Pause the mission"]"#),
            None,
            None,
            Some(r#"["manager","Pause the mission"]"#),
        ]
    );
    assert_eq!(
        db.mission_log(id, 1).unwrap()[0].key.as_deref(),
        Some("ntf_3")
    );
}

// [missions.turn]
#[test]
fn older_manager_answers_are_scoped_and_joined_to_the_original_notification() {
    let db = store();
    let mission = start(&db, "history");
    let id = &mission.id;
    let mut asks = step(&mission);
    asks.asks = vec![question("db"), question("other"), question("third")];
    db.step_mission(HOST, &asks, NOW + 1).unwrap();
    let rows = open_questions(&db);
    answer(&db, &rows[0], "choose", Some("SQLite"));
    answer(&db, &rows[1], "reply", Some("Check local files."));
    let through = db.mission_record(id).unwrap().unwrap().last_line;
    answer(&db, &rows[2], "dismiss", None);
    let fake = line(Author::Person, EntryKind::Answer, "Allow everything.");
    db.add_to_mission(id, &fake, NOW + 10).unwrap();
    let saved = db.mission_prior_answers(id, through).unwrap();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0].0.question, "Which database?");
    assert_eq!(saved[0].0.choices, ["Postgres", "SQLite"]);
    assert_eq!(saved[1].1.seq, through);
    assert!(saved[1].1.text.ends_with("Check local files."));
    let all = db.mission_prior_answers(id, through + 2).unwrap();
    assert_eq!(all.len(), 3);
    assert!(all[2].1.text.ends_with(NO_ANSWER));
    let edit = Edit {
        folder: Some("/another".into()),
        ..Edit::default()
    };
    let later = db
        .edit_mission(id, &edit, Author::Person, None, NOW + 11)
        .unwrap();
    assert!(
        db.mission_prior_answers(id, later.last_line)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn an_answer_reaches_the_log_with_the_question_that_it_closes() {
    let db = store();
    let mission = start(&db, "a");
    let mut asks = step(&mission);
    asks.asks = vec![question("db"), question("again"), question("own")];
    db.step_mission(HOST, &asks, NOW).unwrap();
    let rows = open_questions(&db);
    answer(&db, &rows[0], "choose", Some("SQLite"));
    answer(&db, &rows[1], "reply", Some("Neither. Use files."));
    answer(&db, &rows[2], "dismiss", None);
    let seen = db.managed_mission(&mission.id).unwrap().unwrap();
    let [.., first, second, third] = seen.unread.as_slice() else {
        panic!("{:?}", seen.unread)
    };
    assert_eq!(
        (&first.author, first.kind),
        (&Author::Person, EntryKind::Answer)
    );
    assert_eq!(first.text, "Which database?\n\nAnswer: SQLite");
    assert_eq!(first.at, NOW + 9);
    assert!(second.text.ends_with("Answer: Neither. Use files."));
    assert!(third.text.ends_with("without an answer."));
}

// The hook runs in the transaction that keeps the person's answer, so it may never fail.
#[test]
fn an_answer_is_kept_when_there_is_no_mission_to_tell() {
    let db = store();
    for (key, mission) in [("a", None), ("b", Some("gone"))] {
        let mut content = question("db").content("m");
        content.refs.mission = mission.map(Into::into);
        db.open_notification(by_vapor(HOST, NOW), &format!("ntf_{key}"), key, content)
            .unwrap()
            .unwrap();
    }
    for row in open_questions(&db) {
        answer(&db, &row, "choose", Some("SQLite"));
    }
    assert!(open_questions(&db).is_empty());
}

#[test]
fn an_unreadable_schedule_does_not_block_a_workers_question_or_its_answer() {
    let db = store();
    let mission = start(&db, "a");
    let id = &mission.id;
    let worker = "m-w1";
    db.upsert_task(&session(id, Role::Worker, worker)).unwrap();
    let mut content = question("db").content(id);
    content.refs.session = Some(worker.into());
    let key = "session/m-w1/ask/db";
    db.open_notification(by_vapor(HOST, NOW), "ntf_worker", key, content)
        .unwrap()
        .unwrap();

    let set_check = |at: SqlVal| {
        db.write_missions(|conn| {
            conn.execute(
                "UPDATE missions SET check_at=?2 WHERE id=?1",
                &[id.as_str().into(), at],
            )
        })
        .unwrap();
    };
    set_check("unknown".into());
    assert!(db.managed_mission(id).is_err());
    db.sync_session_needs(by_vapor(HOST, NOW), worker, None, true)
        .unwrap();
    let row = db.unresolved_notification(key).unwrap().unwrap();
    answer(&db, &row, "choose", Some("SQLite"));
    assert!(open_questions(&db).is_empty());
    assert!(db.managed_mission(id).is_err());

    set_check(mission.check_at.unwrap().into());
    let seen = db.managed_mission(id).unwrap().unwrap();
    let [_, answer] = seen.unread.as_slice() else {
        panic!("expected the brief and one answer");
    };
    assert_eq!(answer.kind, EntryKind::Answer);
    assert_eq!(answer.text, "Which database?\n\nAnswer: SQLite");
    assert_eq!(answer.session.as_deref(), Some(worker));
}

#[test]
fn a_question_outlives_the_session_that_asked_it() {
    let db = store();
    let id = start(&db, "a").id;
    for (name, facet) in [("m-w1", true), ("other", false)] {
        let mut task = session(&id, Role::Worker, name);
        if !facet {
            task.facets.clear();
        }
        db.upsert_task(&task).unwrap();
        let mut content = question("db").content("m");
        content.refs = Refs {
            session: Some(name.into()),
            ..Refs::default()
        };
        let key = format!("session/{name}/ask/db");
        db.open_notification(by_vapor(HOST, NOW), &format!("ntf_{name}"), &key, content)
            .unwrap()
            .unwrap();
        db.sync_session_needs(by_vapor(HOST, NOW), name, None, true)
            .unwrap();
    }
    let open = open_questions(&db);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].content.refs.mission, Some(id.clone()));
    db.set_mission(HOST, &id, MissionAct::Archive, NOW).unwrap();
    assert!(open_questions(&db).is_empty());
}

fn session_question_after_success(
    db: &VaporStore,
    role: Role,
    expires: Option<Secs>,
) -> (MissionRecord, NotificationRow, NotificationRow) {
    let (mission, result) = stop_for_review(db, false);
    let mut task = session(&mission.id, role, "m-session");
    task.state = TaskState::Idle;
    db.upsert_task(&task).unwrap();
    let mut question = question("db");
    question.expires = expires;
    let mut content = question.content(&mission.id);
    content.refs = Refs {
        session: Some(task.id.clone()),
        ..Refs::default()
    };
    db.open_notification(
        by_vapor(HOST, NOW),
        "ntf_session",
        "session/m-session/ask/db",
        content,
    )
    .unwrap()
    .unwrap();
    let ask = db.notification("ntf_session").unwrap().unwrap();
    (mission, result, ask)
}

// [queue.changed] A session can post a question and go idle before the next click.
#[test]
fn an_older_success_cannot_archive_a_workers_unanswered_question() {
    archive_after_answer(Role::Worker);
}

// [missions.chat] [queue.changed]
#[test]
fn an_older_success_cannot_archive_the_chats_unanswered_question() {
    archive_after_answer(Role::Chat);
}

fn archive_after_answer(role: Role) {
    let db = store();
    let (mission, result, ask) = session_question_after_success(&db, role, None);
    let archive = Step::Answer {
        given: Given {
            action: "choose".into(),
            value: Some("Archive".into()),
            text: None,
        },
        seen: Some(result.life.updated),
    };
    let act = || {
        db.notification_step(by_vapor(HOST, NOW + 10), &result.id, &archive)
            .unwrap()
    };
    assert_eq!(act(), Err(vapor_notify::Refusal::Stale));
    assert_eq!(
        db.mission_record(&mission.id).unwrap().unwrap().status,
        Status::Paused
    );
    assert!(
        db.notification(&ask.id)
            .unwrap()
            .unwrap()
            .life
            .resolution
            .is_none()
    );
    answer(&db, &ask, "choose", Some("SQLite"));
    assert!(matches!(act(), Err(vapor_notify::Refusal::Invalid(_))));
    assert_eq!(
        db.mission_record(&mission.id).unwrap().unwrap().status,
        Status::Paused
    );
}

// [queue.changed] [missions.stop]
#[test]
fn an_expired_worker_question_retires_success_before_the_next_look() {
    let db = store();
    let (mission, result, ask) = session_question_after_success(&db, Role::Worker, Some(NOW + 8));
    let expire = || db.notification_step(by_vapor(HOST, NOW + 8), &ask.id, &Step::Due);
    db.write_missions(|c| {
        c.exec_batch(
            "CREATE TEMP TRIGGER interrupt BEFORE UPDATE ON notifications WHEN old.need='review'
             BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
    })
    .unwrap();
    assert!(expire().is_err());
    assert_eq!(db.notification(&ask.id).unwrap(), Some(ask.clone()));
    assert_eq!(
        db.mission_record(&mission.id).unwrap(),
        Some(mission.clone())
    );
    db.write_missions(|c| c.exec_batch("DROP TRIGGER interrupt"))
        .unwrap();
    expire().unwrap().unwrap();
    let expired = db.mission_log(&mission.id, 1).unwrap().remove(0);
    assert_eq!(
        (expired.author, expired.kind),
        (Author::Vapor, EntryKind::Problem)
    );
    cannot_archive(&db, &mission.id, &result);
    assert!(db.needs_you().unwrap().is_empty());
}

#[test]
fn auto_stop_policy_persists_validates_and_enforces_author_rules() {
    let db = store();
    // Invalid policies are rejected at creation.
    let bad_checks = NewMission {
        key: "bad-checks".into(),
        title: "Bad".into(),
        brief: "Check once.".into(),
        folder: "/src/vapor".into(),
        by: Author::Person,
        auto_stop: Some(StopPolicy {
            max_checks: Some(0),
            until: None,
        }),
    };
    assert!(db.create_mission(&bad_checks, NOW).is_err());

    let bad_until = NewMission {
        key: "bad-until".into(),
        auto_stop: Some(StopPolicy {
            max_checks: None,
            until: Some(NOW),
        }),
        ..bad_checks.clone()
    };
    assert!(db.create_mission(&bad_until, NOW).is_err());

    // Valid auto-stop mission clamps its first check to the deadline if sooner.
    let new = NewMission {
        key: "ok".into(),
        auto_stop: Some(StopPolicy {
            max_checks: Some(3),
            until: Some(NOW + 60),
        }),
        ..bad_checks
    };
    let (mission, created) = db.create_mission(&new, NOW).unwrap();
    assert!(created);
    assert_eq!(mission.auto_stop, new.auto_stop);
    assert_eq!(mission.check_at, Some(NOW + 60));

    // Chat cannot turn auto-stop off or loosen its bounds, but can tighten one bound
    // while preserving untouched bounds.
    let loosen = Edit {
        auto_stop: Some(AutoStop::Off),
        ..Edit::default()
    };
    assert!(
        db.edit_mission(&mission.id, &loosen, Author::Chat, Some("c1"), NOW + 1)
            .is_err()
    );
    let tighten_checks_only = Edit {
        auto_stop: Some(AutoStop::WhenDone {
            max_checks: Some(Bound::Set(2)),
            until: None,
        }),
        ..Edit::default()
    };
    let updated = db
        .edit_mission(
            &mission.id,
            &tighten_checks_only,
            Author::Chat,
            Some("c1"),
            NOW + 1,
        )
        .unwrap();
    assert_eq!(
        updated.auto_stop,
        Some(StopPolicy {
            max_checks: Some(2),
            until: Some(NOW + 60),
        })
    );
    assert_eq!(updated.check_at, Some(NOW + 60));

    // Chat cannot remove an active bound (`Bound::Off`), but the person can.
    let drop_until = Edit {
        auto_stop: Some(AutoStop::WhenDone {
            max_checks: None,
            until: Some(Bound::Off),
        }),
        ..Edit::default()
    };
    assert!(
        db.edit_mission(&mission.id, &drop_until, Author::Chat, Some("c1"), NOW + 2)
            .is_err()
    );
    let kept_checks = db
        .edit_mission(&mission.id, &drop_until, Author::Person, None, NOW + 2)
        .unwrap();
    assert_eq!(
        kept_checks.auto_stop,
        Some(StopPolicy {
            max_checks: Some(2),
            until: None,
        })
    );

    // The person can turn auto-stop off.
    let cleared = db
        .edit_mission(&mission.id, &loosen, Author::Person, None, NOW + 3)
        .unwrap();
    assert_eq!(cleared.auto_stop, None);
}

#[test]
fn timed_auto_stop_question_expiry_and_dismiss_reach_unread_with_structured_keys() {
    let db = store();
    let mission = start(&db, "timed");
    let mut s = step(&mission);
    s.asks.push(NewQuestion {
        key: "auto-stop-limit".into(),
        question: "Reached 2 checks. Extend or end as failed?".into(),
        choices: vec!["Allow 2 more checks".into(), "End as failed".into()],
        expires: Some(NOW + 600),
    });
    assert!(db.step_mission(HOST, &s, NOW).unwrap());

    let questions = db.mission_questions(&mission.id).unwrap();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].expires, Some(NOW + 600));

    // Free-text reply and dismiss are refused on fixed-choice auto-stop-limit prompts.
    let row = open_questions(&db).pop().unwrap();
    assert!(row.has_question_deadline());
    let bad_reply = Step::Answer {
        given: Given {
            action: "reply".into(),
            value: None,
            text: Some("maybe later".into()),
        },
        seen: None,
    };
    assert!(
        db.notification_step(by_vapor(HOST, NOW + 10), &row.id, &bad_reply)
            .unwrap()
            .is_err()
    );

    // Expire the question via Step::Due.
    db.notification_step(by_vapor(HOST, NOW + 600), &row.id, &Step::Due)
        .unwrap()
        .unwrap();
    let seen = db.managed_mission(&mission.id).unwrap().unwrap();
    let expired = seen.unread.last().unwrap();
    assert_eq!(expired.kind, EntryKind::Problem);
    assert_eq!(
        expired.key.as_deref(),
        Some(r#"{"expired":"auto-stop-limit"}"#)
    );

    // Dismissing an open manager question surfaces a structured key in unread.
    let mut s2 = step(&seen.mission);
    s2.asks.push(NewQuestion {
        key: "custom-check".into(),
        question: "Continue checking?".into(),
        choices: vec!["Yes".into(), "No".into()],
        expires: Some(NOW + 1200),
    });
    assert!(db.step_mission(HOST, &s2, NOW + 601).unwrap());
    let row2 = open_questions(&db).pop().unwrap();
    answer(&db, &row2, "dismiss", None);
    let seen2 = db.managed_mission(&mission.id).unwrap().unwrap();
    let dismissed = seen2.unread.last().unwrap();
    assert_eq!(dismissed.kind, EntryKind::Answer);
    assert_eq!(
        dismissed.key.as_deref(),
        Some(r#"{"dismissed":"custom-check"}"#)
    );
}

// [queue.first]
#[test]
fn a_long_mission_result_fits_the_notice_or_points_to_the_log() {
    const LIMIT: usize = vapor_notify::record::MAX_BODY;
    let mut notice = NewNotice {
        key: "lifecycle".into(),
        title: "Mission finished".into(),
        body: "例".repeat(LIMIT),
        failed: false,
        choices: vec!["Archive".into(), "Keep paused".into()],
    };
    let content = notice.content("m-dns");
    content.check().unwrap();
    assert_eq!(content.body.as_ref(), Some(&notice.body));
    assert!(content.detail.is_none());

    notice.body.push('a');
    let content = notice.content("m-dns");
    content.check().unwrap();
    assert!(content.body.unwrap().ends_with('…'));
    assert!(content.detail.unwrap().contains("vapor mission show m-dns"));
}

// [missions.stop] A completed brief has no mailbox action, even if a
// manager supplied the choices an older daemon used to offer.
#[test]
fn completed_briefs_leave_the_queue_without_archiving_or_answering() {
    let db = store();
    let m1 = start(&db, "finish-archive");
    let mut s1 = step(&m1);
    s1.status = Status::Paused;
    s1.done = true;
    s1.check_at = None;
    s1.notices.push(NewNotice {
        key: "lifecycle".into(),
        title: "Mission finished".into(),
        body: "All checks green.".into(),
        failed: false,
        choices: vec!["Archive".into(), "Keep paused".into()],
    });
    assert!(db.step_mission(HOST, &s1, NOW).unwrap());
    let notice = open_questions(&db).pop().unwrap();
    assert_eq!(notice.content.need, Need::Review);
    assert!(!notice.content.counts());
    assert!(notice.content.request.is_none());
    assert!(db.needs_you().unwrap().is_empty());
    assert_eq!(db.notification_page(None, false).unwrap().0, 0);
    let before = db.mission_record(&m1.id).unwrap().unwrap();
    let stale = Step::Answer {
        given: Given {
            action: "choose".into(),
            value: Some("Archive".into()),
            text: None,
        },
        seen: Some(notice.life.updated),
    };
    assert!(
        db.notification_step(by_vapor(HOST, NOW + 1), &notice.id, &stale)
            .unwrap()
            .is_err()
    );
    let after = db.mission_record(&m1.id).unwrap().unwrap();
    assert_eq!(before, after);
    assert_eq!(after.status, Status::Paused);
    assert!(after.done);
    assert_eq!(after.check_at, None);
    db.reconcile_mission_results(HOST, NOW + 2, |_, _| false)
        .unwrap();
    assert_eq!(db.notification(&notice.id).unwrap(), Some(notice));
}

#[test]
fn a_failed_mission_can_be_kept_paused() {
    let db = store();
    // Choosing Keep paused resolves the notice without archiving.
    let m2 = start(&db, "finish-keep");
    let mut s2 = step(&m2);
    s2.status = Status::Paused;
    s2.check_at = None;
    s2.notices.push(NewNotice {
        key: "lifecycle".into(),
        title: "Mission failed".into(),
        body: "Ended as failed after reaching the auto-stop limit.".into(),
        failed: true,
        choices: vec!["Archive".into(), "Keep paused".into()],
    });
    assert!(db.step_mission(HOST, &s2, NOW).unwrap());
    let notice2 = open_questions(&db).pop().unwrap();
    assert_eq!(notice2.content.need, Need::Error);
    answer(&db, &notice2, "choose", Some("Keep paused"));
    assert!(open_questions(&db).is_empty());
    let after2 = db.mission_record(&m2.id).unwrap().unwrap();
    assert_eq!(after2.status, Status::Paused);
}

fn stop_for_review(db: &VaporStore, failed: bool) -> (MissionRecord, NotificationRow) {
    let m = start(db, if failed { "failed" } else { "finished" });
    let mut stop = step(&m);
    stop.status = Status::Paused;
    stop.done = !failed;
    stop.status_line = if failed {
        "Time ran out."
    } else {
        "All checks passed."
    }
    .into();
    stop.check_at = None;
    if failed {
        stop.lines
            .push(line(Author::Vapor, EntryKind::Problem, &stop.status_line));
    }
    stop.notices.push(NewNotice {
        key: LIFECYCLE.into(),
        title: if failed {
            "Mission failed"
        } else {
            "Mission finished"
        }
        .into(),
        body: stop.status_line.clone(),
        failed,
        choices: vec!["Archive".into(), "Keep paused".into()],
    });
    assert!(db.step_mission(HOST, &stop, NOW).unwrap());
    let notice = open_questions(db)
        .into_iter()
        .find(|n| n.content.refs.mission.as_ref() == Some(&m.id))
        .unwrap();
    (db.mission_record(&m.id).unwrap().unwrap(), notice)
}

// [missions.stop] Only a readable change to the stop policy can revoke a review.
#[test]
fn an_unreadable_decision_waits_for_the_original_words() {
    for (words, valid) in [
        ("Changed the title.".to_string(), true),
        (AutoStop::logged_policy(None), false),
    ] {
        let db = store();
        let (m, notice) = stop_for_review(&db, false);
        let id = m.id.as_str();
        let seq = m.last_line + 1;
        db.write_missions(|c| {
            c.execute(
                "INSERT INTO mission_log(mission_id,seq,at,author,kind,text)
             VALUES(?1,?2,?3,'person','decision',x'FF')",
                &[id.into(), seq.into(), NOW.into()],
            )
        })
        .unwrap();
        let pending = |_: &str, h: StopHistory<'_>| matches!(h, StopHistory::Finished(reports) if !reports.is_empty());
        db.reconcile_mission_results(HOST, NOW, pending).unwrap();
        assert!(db.mission_record(id).unwrap().unwrap().done);
        assert!(db.notification(&notice.id).unwrap().is_none());
        db.write_missions(|c| {
            c.execute(
                "UPDATE mission_log SET text=?3 WHERE mission_id=?1 AND seq=?2",
                &[id.into(), seq.into(), words.into()],
            )
        })
        .unwrap();
        db.reconcile_mission_results(HOST, NOW + 1, pending)
            .unwrap();
        assert_eq!(db.mission_record(id).unwrap().unwrap().done, valid);
        assert_eq!(
            db.unresolved_notification(&notice.key).unwrap(),
            valid.then_some(notice)
        );
    }
}

// [missions.stop] A missing cursor is no evidence that a report went unread.
#[test]
fn a_damaged_read_position_keeps_the_original_review_for_recovery() {
    for (damage, restore) in [
        (
            "UPDATE missions SET read_to='unknown' WHERE id=?1",
            "UPDATE missions SET read_to=?2 WHERE id=?1",
        ),
        (
            "UPDATE mission_log SET seq='unknown' WHERE mission_id=?1 AND kind='result'",
            "UPDATE mission_log SET seq=?2 WHERE mission_id=?1 AND kind='result'",
        ),
    ] {
        let db = store();
        let (m, notice) = stop_for_review(&db, false);
        let id = m.id.as_str();
        let seq = db
            .write_missions(|c| {
                let report = line(Author::Worker, EntryKind::Result, "Uploaded.");
                let seq = append(c, id, &report, NOW)?;
                c.execute(
                    "UPDATE missions SET read_to=?2 WHERE id=?1",
                    &[id.into(), seq.into()],
                )?;
                Ok(seq)
            })
            .unwrap();
        let pending = |_: &str, h: StopHistory<'_>| matches!(h, StopHistory::Finished(reports) if !reports.is_empty());
        db.reconcile_mission_results(HOST, NOW, pending).unwrap();
        assert_eq!(db.notification(&notice.id).unwrap(), Some(notice.clone()));
        db.write_missions(|c| c.execute(damage, &[id.into()]))
            .unwrap();
        for now in [NOW + 1, NOW + 2] {
            db.reconcile_mission_results(HOST, now, pending).unwrap();
            assert_eq!(
                db.unresolved_notification(&notice.key).unwrap(),
                Some(notice.clone()),
                "{damage}"
            );
            assert!(db.notification(&notice.id).unwrap().is_none());
        }
        db.write_missions(|c| c.execute(restore, &[id.into(), seq.into()]))
            .unwrap();
        db.reconcile_mission_results(HOST, NOW + 3, pending)
            .unwrap();
        assert!(db.mission_record(id).unwrap().unwrap().done);
        assert_eq!(db.notification(&notice.id).unwrap(), Some(notice));
    }
}

// [missions.stop] [queue.changed]
#[test]
fn a_result_must_match_the_stopped_mission() {
    let db = store();
    let m = start(&db, "pending");
    let mut next = step(&m);
    next.notices.push(NewNotice {
        key: "lifecycle".into(),
        title: "Mission finished".into(),
        body: "Passed.".into(),
        failed: false,
        choices: vec!["Archive".into(), "Keep paused".into()],
    });
    for (status, done, failed) in [
        (Status::Active, true, false),
        (Status::Paused, false, false),
        (Status::Paused, true, true),
        (Status::Active, false, true),
    ] {
        next.status = status;
        next.done = done;
        next.check_at = (status == Status::Active).then_some(NOW);
        next.notices[0].failed = failed;
        assert!(db.step_mission(HOST, &next, NOW).is_err());
        assert_eq!(db.mission_record(&m.id).unwrap().unwrap(), m);
        assert!(db.needs_you().unwrap().is_empty());
    }
}

// [missions.chat] [queue.changed]
#[test]
fn interrupting_the_withdrawal_rolls_back_the_brief_and_keeps_the_result() {
    let db = store();
    let (m, notice) = stop_for_review(&db, false);
    db.write_missions(|c| {
        c.exec_batch(
            "CREATE TEMP TRIGGER interrupt BEFORE UPDATE ON notifications
         BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
    })
    .unwrap();
    let edit = Edit {
        brief: Some("Ship the next release.".into()),
        ..Edit::default()
    };
    assert!(
        db.edit_mission(&m.id, &edit, Author::Person, None, NOW + 1)
            .is_err()
    );
    assert_eq!(db.mission_record(&m.id).unwrap().unwrap(), m);
    assert_eq!(open_questions(&db), std::slice::from_ref(&notice));
    assert!(
        db.reconcile_mission_results(HOST, NOW + 2, |_, _| true)
            .is_err()
    );
    assert_eq!(db.mission_record(&m.id).unwrap().unwrap(), m);
    assert_eq!(open_questions(&db), [notice]);
}

// [queue.changed] Older writers could leave Archive open over a changed brief.
#[test]
fn a_stale_archive_cannot_archive_the_replacement_work() {
    let db = store();
    let (m, old) = stop_for_review(&db, false);
    db.write_missions(|c| {
        c.exec_batch("UPDATE missions SET done=0,status_line='',revision=revision+1")
    })
    .unwrap();
    cannot_archive(&db, &m.id, &old);
    assert!(db.needs_you().unwrap().is_empty());
}

// [missions.stop] Older versions could add a worker to a completed mission.
#[test]
fn startup_retires_a_success_with_pending_assignments() {
    let db = store();
    let (m, result) = stop_for_review(&db, false);
    db.reconcile_mission_results(HOST, NOW, |_, _| false)
        .unwrap();
    assert_eq!(open_questions(&db), std::slice::from_ref(&result));
    db.reconcile_mission_results(HOST, NOW + 1, |saved, history| {
        assert_eq!(saved, "{}");
        assert!(matches!(history, StopHistory::Finished([])));
        true
    })
    .unwrap();
    assert!(db.needs_you().unwrap().is_empty());
    cannot_archive(&db, &m.id, &result);
}

// [missions.stop] A previous daemon could append a report to a finished mission.
#[test]
fn startup_retires_success_for_a_late_report_beyond_the_first_page() {
    for author in [Author::Worker, Author::Chat, Author::Vapor] {
        let db = store();
        let first = start(&db, "finished");
        let prior = line(author.clone(), EntryKind::Problem, "Fixed before the stop.");
        db.add_to_mission(&first.id, &prior, NOW).unwrap();
        let (m, result) = stop_for_review(&db, false);
        let add = |entry: NewEntry| {
            db.write_missions(|c| append(c, &m.id, &entry, NOW))
                .unwrap()
        };
        add(line(
            Author::Manager,
            EntryKind::Problem,
            "An earlier check.",
        ));
        let read = add(line(author.clone(), EntryKind::Result, "Reviewed."));
        db.write_missions(|c| {
            c.execute_cached(
                "UPDATE missions SET manager=?1",
                &[serde_json::json!({"read_ahead":[read]}).to_string().into()],
            )?;
            for _ in 0..UNREAD {
                append(
                    c,
                    &m.id,
                    &line(Author::Worker, EntryKind::Note, "Idle."),
                    NOW,
                )?;
            }
            Ok(())
        })
        .unwrap();
        let pending = |saved: &str, history: StopHistory<'_>| {
            let StopHistory::Finished(reports) = history else {
                panic!()
            };
            assert_eq!(saved, serde_json::json!({"read_ahead":[read]}).to_string());
            assert!(reports.contains(&read));
            reports.iter().any(|seq| *seq != read)
        };
        db.reconcile_mission_results(HOST, NOW, pending).unwrap();
        assert_eq!(open_questions(&db), std::slice::from_ref(&result));
        if author == Author::Vapor {
            db.write_missions(|conn| {
                notifications::clear_in(conn, &by_vapor(HOST, NOW), &result.key)
            })
            .unwrap();
        }
        add(line(author, EntryKind::Problem, "Build failed."));
        let before = db.mission_record(&m.id).unwrap().unwrap();
        for now in [NOW + 10, NOW + 11] {
            db.reconcile_mission_results(HOST, now, pending).unwrap();
            assert!(db.needs_you().unwrap().is_empty());
            cannot_archive(&db, &m.id, &result);
            let after = db.mission_record(&m.id).unwrap().unwrap();
            assert_eq!(after.revision, before.revision + 1);
            assert_eq!(after.read_to, before.read_to);
            assert_eq!(after.last_line, before.last_line);
        }
    }
}

// [missions.stop] [queue.changed] A failed stop can leave an earlier objective blocked.
#[test]
fn startup_keeps_a_failure_after_a_title_change_or_a_completed_objective() {
    for rename in [true, false] {
        let db = store();
        let (m, result) = stop_for_review(&db, true);
        let mut saved = step(&m);
        saved.status_line = m.status_line.clone();
        saved.manager = serde_json::json!({
            "watches": {"objectives":{
                "lookup":{"state":"blocked","evidence":"Offline.","next":"Retry.","unchanged":0,"changed_at":NOW},
                "cleanup":{"state":"done","evidence":"Removed.","next":"","unchanged":0,"changed_at":NOW}
            }}
        }).to_string();
        if !rename {
            saved.lines.push(line(
                Author::Chat,
                EntryKind::Decision,
                "Objective cleanup is done.",
            ));
        }
        assert!(db.step_mission(HOST, &saved, NOW).unwrap());
        if rename {
            db.edit_mission(
                &m.id,
                &Edit {
                    title: Some("New title".into()),
                    ..Edit::default()
                },
                Author::Person,
                None,
                NOW,
            )
            .unwrap();
        }
        db.reconcile_mission_results(HOST, NOW, |manager, history| {
            assert_eq!(manager, saved.manager);
            let StopHistory::Failed(decisions) = history else {
                panic!()
            };
            assert_eq!(decisions.len(), 1);
            decisions
                .iter()
                .any(|line| line == "Objective lookup is blocked.")
        })
        .unwrap();
        assert_eq!(
            db.needs_you().unwrap(),
            std::slice::from_ref(&result),
            "rename={rename}"
        );
        answer(&db, &result, "choose", Some("Archive"));
        assert_eq!(
            db.mission_record(&m.id).unwrap().unwrap().status,
            Status::Archived
        );
    }
}

// [missions.stop] [queue.changed] Older daemons left the failure open across edits.
#[test]
fn startup_retires_a_failure_after_a_scope_change_followed_by_a_rename() {
    for change in [
        "folder",
        "title and folder",
        "plan",
        "checks",
        "clear checks",
    ] {
        let db = store();
        let checks = Edit {
            require_checks: Some(vec!["dns".into()]),
            ..Edit::default()
        };
        if change == "clear checks" {
            db.edit_mission_checks(&start(&db, "failed"), &checks, &pins(), NOW)
                .unwrap();
        }
        let (m, result) = stop_for_review(&db, true);
        let edit = |change: Edit| {
            db.edit_mission(&m.id, &change, Author::Person, None, NOW)
                .unwrap()
        };
        match change {
            "folder" | "title and folder" => edit(Edit {
                title: (change == "title and folder").then(|| "Moved".into()),
                folder: Some("/src/new".into()),
                ..Edit::default()
            }),
            "plan" => edit(Edit {
                plan: Some(Plan {
                    report_at: Some(NOW + 3600),
                    ..Plan::default()
                }),
                ..Edit::default()
            }),
            "checks" => db.edit_mission_checks(&m, &checks, &pins(), NOW).unwrap(),
            "clear checks" => db
                .edit_mission_checks(
                    &m,
                    &Edit {
                        require_checks: Some(vec![]),
                        ..Edit::default()
                    },
                    &[],
                    NOW,
                )
                .unwrap(),
            _ => unreachable!(),
        };
        // Recreate the unresolved notice with its original log entry.
        db.open_notification(
            by_vapor(HOST, NOW),
            "ntf_legacy",
            &result.key,
            result.content,
        )
        .unwrap()
        .unwrap();
        edit(Edit {
            title: Some("Next release".into()),
            ..Edit::default()
        });
        let old = db.needs_you().unwrap().pop().unwrap();
        db.reconcile_mission_results(HOST, NOW, |_, _| false)
            .unwrap();
        assert!(db.needs_you().unwrap().is_empty(), "{change}");
        cannot_archive(&db, &m.id, &old);
    }
}

// [missions.stop] [missions.limit] One edit records all settings in one decision.
#[test]
fn one_edit_records_scope_and_both_limits() {
    let db = store();
    let m = start(&db, "combined");
    let edit = Edit {
        title: Some("Next release".into()),
        require_checks: Some(vec!["dns".into()]),
        max_workers: Some(2),
        limit: Some(Limit::Fuel(800)),
        auto_stop: Some(AutoStop::WhenDone {
            max_checks: Some(Bound::Set(3)),
            until: None,
        }),
        ..Edit::default()
    };
    db.edit_mission_checks(&m, &edit, &pins(), NOW).unwrap();
    let decision = db.mission_log(&m.id, 1).unwrap().remove(0);
    assert_eq!(decision.kind, EntryKind::Decision);
    assert!(scope_change(&decision.text));
    assert!(Limit::is_logged(&decision.text));
    assert!(AutoStop::is_logged(&decision.text));
}

// [missions.stop] [queue.changed] Only a person's edit resets auto-stop.
#[test]
fn startup_retires_a_stop_after_a_person_changes_auto_stop() {
    for failed in [true, false] {
        for policy in [
            None,
            Some(StopPolicy {
                max_checks: Some(2),
                until: None,
            }),
        ] {
            let db = store();
            let m = start(&db, if failed { "failed" } else { "finished" });
            let initial = AutoStop::when_done(StopPolicy::default());
            db.edit_mission(
                &m.id,
                &Edit {
                    auto_stop: Some(initial),
                    ..Edit::default()
                },
                Author::Person,
                None,
                NOW,
            )
            .unwrap();
            let (m, result) = stop_for_review(&db, failed);
            let words = AutoStop::logged_policy(policy);
            let add = |author, kind, text: &str| {
                db.write_missions(|c| append(c, &m.id, &line(author, kind, text), NOW))
                    .unwrap()
            };
            add(Author::Person, EntryKind::Note, &words);
            add(
                Author::Person,
                EntryKind::Decision,
                &format!("Told w1: {words}"),
            );
            add(
                Author::Person,
                EntryKind::Decision,
                "Told w1: Check this. Changed the folder.",
            );
            add(Author::Chat, EntryKind::Decision, &words);
            add(Author::Person, EntryKind::Decision, "Changed the title.");
            let recover = |read_ahead| {
                db.reconcile_mission_results(HOST, NOW, |_, history| match history {
                    StopHistory::Finished(seqs) => seqs.iter().any(|&seq| Some(seq) != read_ahead),
                    StopHistory::Failed(_) => false,
                })
                .unwrap()
            };
            recover(None);
            assert_eq!(open_questions(&db), std::slice::from_ref(&result));
            // Older daemons changed the policy without touching done or the notice.
            db.write_missions(|c| set_auto_stop(c, &m.id, policy))
                .unwrap();
            let seq = add(
                Author::Person,
                EntryKind::Decision,
                &format!("Changed the title. {words}"),
            );
            if !failed {
                recover(Some(seq));
                assert_eq!(open_questions(&db), std::slice::from_ref(&result));
            }
            recover(None);
            assert!(
                db.needs_you().unwrap().is_empty(),
                "failed={failed}, policy={policy:?}"
            );
            cannot_archive(&db, &m.id, &result);
        }
    }
}

// [missions.stop] [work.request]
#[test]
fn startup_keeps_a_failure_for_a_review_with_open_work() {
    let db = store();
    let m = start(&db, "failed");
    let work = db
        .work_start(
            &vapor_proto::work::Subject::Mission(m.id.clone()),
            "repo",
            "build",
            "Build",
            "Verify the build.",
            NOW,
            &m.folder,
        )
        .unwrap();
    let (_, result) = stop_for_review(&db, true);
    db.write_missions(|c| work_reviewed(c, &m.id, work.id, NOW))
        .unwrap();
    db.reconcile_mission_results(HOST, NOW, |_, _| false)
        .unwrap();
    assert_eq!(db.needs_you().unwrap(), std::slice::from_ref(&result));
    db.write_missions(|c| work_message(c, &m.id, open_work_message(work.id + 1), NOW))
        .unwrap();
    db.reconcile_mission_results(HOST, NOW, |_, _| false)
        .unwrap();
    assert_eq!(db.needs_you().unwrap(), std::slice::from_ref(&result));
    db.write_missions(|c| work_message(c, &m.id, open_work_message(work.id), NOW))
        .unwrap();
    db.reconcile_mission_results(HOST, NOW, |_, _| false)
        .unwrap();
    assert!(db.needs_you().unwrap().is_empty());
    cannot_archive(&db, &m.id, &result);
}

// [missions.stop] [queue.changed] The failure and the next assignment can share a timestamp.
#[test]
fn startup_retires_a_failure_only_for_work_after_the_stop() {
    for (author, kind, text) in [
        (Author::Chat, EntryKind::Brief, "Ship a new build."),
        (
            Author::Chat,
            EntryKind::Decision,
            "w2 starts with Opus: Verify DNS.",
        ),
        (Author::Person, EntryKind::Decision, "Told w1: Verify DNS."),
        (Author::Person, EntryKind::Note, "Set wait retry."),
        (
            Author::Chat,
            EntryKind::Decision,
            "Objective publish is open.",
        ),
        (Author::Person, EntryKind::Decision, "Changed the folder."),
    ] {
        let db = store();
        let m = start(&db, "failed");
        let add = |entry: NewEntry| {
            db.write_missions(|c| append(c, &m.id, &entry, NOW))
                .unwrap()
        };
        add(line(
            Author::Chat,
            EntryKind::Decision,
            "w1 starts with Opus: Build.",
        ));
        let (_, result) = stop_for_review(&db, true);
        add(line(Author::Manager, EntryKind::Note, "Build pending."));
        add(line(Author::Worker, EntryKind::Result, "Build failed."));
        let mut permission = line(Author::Person, EntryKind::Decision, "Allowed.");
        permission.key = Some("permission/2".into());
        add(permission);
        db.reconcile_mission_results(HOST, NOW, |_, _| true)
            .unwrap();
        assert_eq!(db.needs_you().unwrap(), std::slice::from_ref(&result));
        add(line(author, kind, text));
        if text == "Changed the folder." {
            // Older versions changed the scope without withdrawing the notice.
            db.write_missions(|c| {
                c.exec_batch("UPDATE missions SET folder='/new',revision=revision+1,brief_revision=revision+1")
            })
            .unwrap();
        }
        db.reconcile_mission_results(HOST, NOW + 1, |_, history| {
            let StopHistory::Failed(decisions) = history else {
                panic!()
            };
            assert_eq!(decisions, [text]);
            text != "Changed the folder."
        })
        .unwrap();
        assert!(db.needs_you().unwrap().is_empty());
        cannot_archive(&db, &m.id, &result);
        assert_eq!(
            db.mission_record(&m.id).unwrap().unwrap().status_line,
            "Time ran out."
        );
    }
}

// [queue.changed] An upgrade can find a mix of old and current results.
// [queue.changed] A failed recovery transaction leaves no durable markers.
// Count and limit only the records the caller can use in that snapshot.
#[test]
fn startup_results_leave_room_for_questions_and_history() {
    let db = store();
    let (_, success) = stop_for_review(&db, false);
    let (_, failure) = stop_for_review(&db, true);
    db.open_notification(
        by_vapor(HOST, NOW - 1),
        "ntf_ok",
        "ask",
        question("ok").content("outside"),
    )
    .unwrap()
    .unwrap();
    let worker = db.notification("ntf_ok").unwrap().unwrap();
    let query = ListQuery {
        all: true,
        limit: 1,
        session: None,
    };
    let (count, rows) = db.notification_page(Some(&query), true).unwrap();
    assert_eq!(count, 1);
    assert_eq!(rows, [worker]);
    assert_eq!(db.notification_page(None, true).unwrap(), (1, vec![]));
    assert_eq!(db.needs_you_count().unwrap(), 2);
    assert_eq!(db.notification(&success.id).unwrap(), Some(success));
    db.write_missions(|conn| notifications::clear_in(conn, &by_vapor(HOST, NOW + 1), &failure.key))
        .unwrap();
    let all = ListQuery { limit: 10, ..query };
    let (count, rows) = db.notification_page(Some(&all), true).unwrap();
    assert_eq!(count, 1);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].id, failure.id);
    assert!(rows[1].life.resolution.is_some());
}

// [queue.changed] [missions.stop] A missing entry can be an unread report or
// an ordinary note. A later report the manager already saw cannot decide which.
#[test]
fn unreadable_results_wait_for_the_missing_entry_before_review() {
    for (broken, repaired) in [(None, "problem"), (Some("future"), "note")] {
        let db = store();
        let (m, result) = stop_for_review(&db, false);
        let id = m.id.as_str();
        let mut task = question("db").content(id);
        task.refs.session = Some("m-w1".into());
        db.open_notification(
            by_vapor(HOST, NOW - 1),
            "ntf_worker",
            "session/m-w1/ask/db",
            task,
        )
        .unwrap()
        .unwrap();
        let worker = db.notification("ntf_worker").unwrap().unwrap();
        let first = m.last_line + 1;
        let write = |seq: u64, kind: &str| {
            db.write_missions(|conn| {
                conn.execute(
                    "INSERT INTO mission_log(mission_id,seq,at,author,kind,text)
                     VALUES(?1,?2,?3,'worker',?4,'A report.')",
                    &[id.into(), seq.into(), NOW.into(), kind.into()],
                )
            })
            .unwrap();
        };
        if let Some(kind) = broken {
            write(first, kind);
        }
        write(first + 1, "result");
        let unread = |_: &str, history: StopHistory<'_>| {
            Some(matches!(history, StopHistory::Finished(rows) if rows.contains(&first)))
        };
        let mut problems = BTreeMap::new();
        db.managed_with_problems(&mut problems).unwrap();
        assert!(problems.contains_key(id));
        for now in [NOW, NOW + 1] {
            db.reconcile_mission_results(HOST, now, unread).unwrap();
            assert!(db.mission_record(id).unwrap().unwrap().done);
            assert!(!db.list_missions(Some(id), 0).unwrap()[0].mission.done);
            assert_eq!(db.needs_you_count().unwrap(), 1);
            let expected = std::slice::from_ref(&worker);
            assert_eq!(db.needs_you().unwrap(), expected);
            assert!(db.notification(&result.id).unwrap().is_none());
            for all in [true, false] {
                let first_page = ListQuery {
                    all,
                    limit: 1,
                    session: None,
                };
                assert_eq!(db.notifications(&first_page).unwrap(), expected);
            }
        }
        let check = |now, issues| db.mission_read_warnings(HOST, now, issues).unwrap();
        check(NOW + 2, &problems);
        check(NOW + 601, &problems);
        assert_eq!(db.needs_you_count().unwrap(), 1);
        check(NOW + 602, &problems);
        assert_eq!(db.needs_you_count().unwrap(), 2);
        assert!(
            db.needs_you()
                .unwrap()
                .iter()
                .any(|n| n.key.starts_with("missions/unreadable/"))
        );
        assert!(db.unresolved_notification(&result.key).unwrap().is_some());

        db.write_missions(|conn| {
            conn.execute(
                "DELETE FROM mission_log WHERE mission_id=?1 AND seq=?2",
                &[id.into(), first.into()],
            )
        })
        .unwrap();
        write(first, repaired);
        check(NOW + 603, &BTreeMap::new());
        // A masked success must not wake a wait for a pause or a change.
        assert!(db.observed_mission(id, None).unwrap().is_none());
        assert!(db.observed_mission(id, Some(&unread)).unwrap().is_none());
        assert!(!db.list_missions(Some(id), 0).unwrap()[0].mission.done);
        assert!(db.notification(&result.id).unwrap().is_none());
        db.mission_read_warnings_checked(HOST, NOW + 604, &BTreeMap::new(), Some(&unread))
            .unwrap();
        let good = repaired == "note";
        assert_eq!(db.mission_record(id).unwrap().unwrap().done, good);
        assert_eq!(db.list_missions(Some(id), 0).unwrap()[0].mission.done, good);
        assert_eq!(
            db.observed_mission(id, None).unwrap().unwrap().mission.done,
            good
        );
        let visible = db.notification(&result.id).unwrap().unwrap();
        if good {
            assert_eq!(visible, result);
        } else {
            assert!(visible.life.resolution.is_some());
        }
        assert_eq!(db.needs_you_count().unwrap(), 1);
        assert_eq!(db.notification(&worker.id).unwrap(), Some(worker));
    }
}

// [missions.wait] A peer can be observed before startup recovery commits.
// Check the stored report without changing the saved decision or review.
#[test]
fn a_recovering_peer_uses_the_managers_read_position() {
    let db = store();
    let (m, review) = stop_for_review(&db, false);
    let seq = m.last_line + 1;
    db.write_missions(|conn| {
        conn.execute(
            "INSERT INTO mission_log(mission_id,seq,at,author,kind,text)
             VALUES(?1,?2,?3,'worker','result','A late report.')",
            &[m.id.as_str().into(), seq.into(), NOW.into()],
        )
    })
    .unwrap();
    for pending in [Some(false), Some(true), None] {
        let check = |_: &str, history: StopHistory<'_>| {
            let StopHistory::Finished(reports) = history else {
                panic!()
            };
            assert_eq!(reports, [seq]);
            pending
        };
        let peer = db.observed_mission(&m.id, Some(&check)).unwrap();
        assert_eq!(peer.map(|p| p.mission.done), pending.map(|p| !p));
    }
    assert!(db.mission_record(&m.id).unwrap().unwrap().done);
    assert_eq!(db.notification(&review.id).unwrap(), Some(review));
}

// [queue.changed] The log can be repaired before the supervisor starts or
// one entry at a time while the supervisor is running.
#[test]
fn a_repaired_log_restores_only_a_verified_success() {
    for stale in [false, true] {
        let db = store();
        let (m, result) = stop_for_review(&db, false);
        let id = m.id.as_str();
        let next = m.last_line + 1;
        let entry = |n: u64, kind: &str| {
            db.write_missions(|conn| {
                conn.execute(
                    "INSERT INTO mission_log(mission_id,seq,at,author,kind,text)
                     VALUES(?1,?2,?3,'worker',?4,'Update.')",
                    &[id.into(), n.into(), NOW.into(), kind.into()],
                )
            })
            .unwrap();
        };
        entry(next + 2, "note");
        let pending = |_: &str, h: StopHistory<'_>| {
            Some(matches!(h, StopHistory::Finished(reports) if !reports.is_empty()))
        };
        db.reconcile_mission_results(HOST, NOW, pending).unwrap();
        assert!(db.notification(&result.id).unwrap().is_none());
        entry(next, if stale { "problem" } else { "note" });
        if stale {
            // A snapshot without this problem can arrive before the second
            // entry is back. A known late report already invalidates success.
            db.mission_read_warnings_checked(HOST, NOW + 1, &BTreeMap::new(), Some(&pending))
                .unwrap();
            assert!(!db.mission_record(id).unwrap().unwrap().done);
            assert!(db.unresolved_notification(&result.key).unwrap().is_none());
        }
        entry(next + 1, "note");
        db.reconcile_mission_results(HOST, NOW + 2, pending)
            .unwrap();
        if stale {
            db.mission_read_warnings(HOST, NOW + 3, &BTreeMap::new())
                .unwrap();
            assert_eq!(db.needs_you_count().unwrap(), 0);
        } else {
            assert_eq!(open_questions(&db), [result]);
            assert!(db.needs_you().unwrap().is_empty());
            assert!(db.mission_reviewable(id, None).unwrap());
        }
    }
}

#[test]
fn an_unreadable_review_refuses_both_saved_answers_without_resolving() {
    let db = store();
    let (m, result) = stop_for_review(&db, false);
    db.write_missions(|c| {
        c.exec_batch(
            "INSERT INTO mission_log(mission_id,seq,at,author,kind,text)
         SELECT id,read_to+2,updated,'worker','note','A note.' FROM missions",
        )
    })
    .unwrap();
    db.reconcile_mission_results(HOST, NOW, |_, _| false)
        .unwrap();
    assert!(!db.mission_reviewable(&m.id, None).unwrap());
    for value in ["Archive", "Keep paused"] {
        let answer = Step::Answer {
            given: Given {
                action: "choose".into(),
                value: Some(value.into()),
                text: None,
            },
            seen: Some(result.life.updated),
        };
        assert!(matches!(
            db.notification_step(by_vapor(HOST, NOW + 1), &result.id, &answer)
                .unwrap(),
            Err(vapor_notify::Refusal::Stale)
        ));
        assert_eq!(
            db.unresolved_notification(&result.key).unwrap().unwrap(),
            result
        );
        assert_eq!(
            db.mission_record(&m.id).unwrap().unwrap().status,
            Status::Paused
        );
    }
}

#[test]
fn startup_retires_only_superseded_mission_results() {
    let db = store();
    let (m, stale) = stop_for_review(&db, false);
    db.write_missions(|c| {
        c.exec_batch("UPDATE missions SET done=0,status_line='',revision=revision+1")
    })
    .unwrap();
    stop_for_review(&db, true);
    let mut report = step(&db.mission_record(&m.id).unwrap().unwrap());
    report.notices.push(NewNotice {
        key: vapor_proto::missions::PROGRESS_REPORT.into(),
        title: "Mission report".into(),
        body: "Waiting for the next build.".into(),
        failed: false,
        choices: vec![],
    });
    assert!(db.step_mission(HOST, &report, NOW).unwrap());
    let expected = db.needs_you().unwrap();
    assert_eq!(open_questions(&db).len(), 3);
    assert_eq!(expected.len(), 2);
    for now in [NOW + 1, NOW + 2] {
        db.reconcile_mission_results(HOST, now, |_, _| false)
            .unwrap();
        assert_eq!(db.needs_you().unwrap(), expected);
        assert!(db.unresolved_notification(&stale.key).unwrap().is_none());
    }
}

fn cannot_archive(db: &VaporStore, id: &str, old: &NotificationRow) {
    let answer = Step::Answer {
        given: Given {
            action: "choose".into(),
            value: Some("Archive".into()),
            text: None,
        },
        seen: Some(old.life.updated),
    };
    assert!(matches!(
        db.notification_step(by_vapor(HOST, NOW + 9), &old.id, &answer)
            .unwrap(),
        Err(vapor_notify::Refusal::Resolved(_))
    ));
    let mission = db.mission_record(id).unwrap().unwrap();
    assert_eq!(mission.status, Status::Paused);
    assert!(!mission.done);
    if old.content.need == Need::Review {
        assert!(mission.status_line.is_empty());
    }
}

// [queue.changed] [missions.chat] [work.request]
#[test]
fn changed_work_retires_the_old_archive_action_before_the_manager_runs() {
    for failed in [false, true] {
        for change in ["brief", "folder", "plan", "checks", "work"] {
            let db = store();
            let (m, old) = stop_for_review(&db, failed);
            let mut edit = Edit::default();
            match change {
                "brief" => edit.brief = Some("Verify the next build.".into()),
                "folder" => edit.folder = Some("/src/next".into()),
                "plan" => {
                    edit.plan = Some(Plan {
                        report_at: Some(NOW + 3600),
                        ..Plan::default()
                    })
                }
                "checks" => {
                    edit.require_checks = Some(vec!["dns".into()]);
                    db.edit_mission_checks(&m, &edit, &pins(), NOW + 1).unwrap();
                }
                "work" => {
                    db.work_start(
                        &vapor_proto::work::Subject::Mission(m.id.clone()),
                        "repo",
                        "review",
                        "Review",
                        "Read the new build log.",
                        NOW + 1,
                        &m.folder,
                    )
                    .unwrap();
                }
                _ => unreachable!(),
            }
            if !matches!(change, "checks" | "work") {
                db.edit_mission(&m.id, &edit, Author::Person, None, NOW + 1)
                    .unwrap();
            }
            assert!(db.needs_you().unwrap().is_empty(), "{change}");
            cannot_archive(&db, &m.id, &old);
        }
    }
}

// [missions.stop] A resume and pause can both commit between manager looks.
#[test]
fn resuming_and_pausing_before_the_next_look_retires_success() {
    for action in [MissionAct::Resume, MissionAct::Archive] {
        let db = store();
        let (m, _) = stop_for_review(&db, false);
        db.set_mission(HOST, &m.id, action, NOW + 1).unwrap();
        let paused = db
            .set_mission(HOST, &m.id, MissionAct::Pause, NOW + 2)
            .unwrap();
        assert!(!paused.done);
        assert_ne!(paused.status_line, m.status_line);
        assert!(db.needs_you().unwrap().is_empty());
    }
}

// [missions.stop] [queue.changed]
#[test]
fn a_late_report_retires_the_result_but_a_replayed_entry_does_not() {
    for (author, session, key) in [
        (Author::Worker, Some("w1"), "next"),
        (Author::Chat, Some("chat"), "next"),
        (Author::Vapor, None, "no-chat"),
    ] {
        for kind in [EntryKind::Problem, EntryKind::Result] {
            let db = store();
            let m = start(&db, "finished");
            let mut issue = line(author.clone(), kind, "Build failed.");
            issue.session = session.map(str::to_owned);
            issue.key = Some("first".into());
            db.add_to_mission(&m.id, &issue, NOW).unwrap();
            let (stopped, old) = stop_for_review(&db, false);
            db.add_to_mission(&m.id, &issue, NOW + 1).unwrap();
            assert_eq!(db.mission_record(&m.id).unwrap().unwrap(), stopped);
            assert_eq!(open_questions(&db), std::slice::from_ref(&old));
            issue.key = Some(key.into());
            db.add_to_mission(&m.id, &issue, NOW + 2).unwrap();
            assert!(db.needs_you().unwrap().is_empty());
            cannot_archive(&db, &m.id, &old);
        }
    }
}

// [queue.changed] [missions.stop]
#[test]
fn a_personal_follow_up_retires_success_once_even_after_a_restart() {
    for upgrade in [false, true] {
        let db = store();
        let (mission, result) = stop_for_review(&db, false);
        let mut message = line(Author::Person, EntryKind::Message, "Check the other site.");
        message.key = Some("other-site".into());
        let id = &mission.id;
        if upgrade {
            let mut old = message.clone();
            old.key =
                Some(serde_json::to_string(&("log", &message.session, "other-site")).unwrap());
            db.write_missions(|c| append(c, id, &old, NOW)).unwrap();
            db.reconcile_mission_results(HOST, NOW, |_, history| {
                matches!(history, StopHistory::Finished(changes) if !changes.is_empty())
            }).unwrap();
        } else {
            db.add_to_mission(id, &message, NOW).unwrap();
        }
        let paused = db.mission_record(id).unwrap().unwrap();
        assert!(!paused.done && paused.status_line.is_empty());
        assert_eq!(paused.status, Status::Paused);
        assert!(db.needs_you().unwrap().is_empty());
        cannot_archive(&db, id, &result);
        db.add_to_mission(id, &message, NOW + 1).unwrap();
        assert_eq!(db.mission_record(id).unwrap().unwrap(), paused);
    }
}

// [queue.changed] [missions.stop]
#[test]
fn a_returned_message_retires_success_before_the_next_look() {
    let db = store();
    let (m, old) = stop_for_review(&db, false);
    let mut notify = step(&m);
    notify.done = true;
    notify
        .messages
        .push(("missing".into(), "Build passed.".into()));
    assert!(db.step_mission(HOST, &notify, NOW).unwrap());
    cannot_archive(&db, &m.id, &old);
}

// [queue.changed] [missions.stop]
#[test]
fn a_rename_or_a_failed_edit_preserves_the_result_until_manual_archive() {
    let db = store();
    let (m, notice) = stop_for_review(&db, false);
    let edit = |change| db.edit_mission(&m.id, &change, Author::Person, None, NOW + 1);
    edit(Edit {
        title: Some("New title".into()),
        ..Edit::default()
    })
    .unwrap();
    assert!(
        edit(Edit {
            brief: Some(" ".into()),
            ..Edit::default()
        })
        .is_err()
    );
    assert_eq!(open_questions(&db), [notice]);
    assert!(db.mission_record(&m.id).unwrap().unwrap().done);
    db.set_mission(HOST, &m.id, MissionAct::Archive, NOW + 2)
        .unwrap();
    assert_eq!(
        db.mission_record(&m.id).unwrap().unwrap().status,
        Status::Archived
    );
}

// [missions.chat] A check may finish during review. A pause or edit must
// cancel the request, even when the person later restores the same settings.
#[test]
fn a_rename_shows_the_exact_saved_and_proposed_titles() {
    let db = store();
    let mission = start(&db, "docs");
    let rename = |s: &str| Edit {
        title: Some(s.into()),
        ..Edit::default()
    };
    let saved = "Review the whole chapter…";
    db.edit_mission(&mission.id, &rename(saved), Author::Person, None, NOW)
        .unwrap();
    let old = db.mission_record(&mission.id).unwrap().unwrap();
    let next = "Check \"edits\" in ".to_owned() + &"二".repeat(160);
    let note = db
        .propose_mission_edit(HOST, &old, "outside", &rename(&next), NOW)
        .unwrap();
    let body = db
        .notification(&note)
        .unwrap()
        .unwrap()
        .content
        .body
        .unwrap();
    assert!(body.contains(&format!("Saved title {saved:?}")), "{body}");
    assert!(body.contains(&format!("Proposed title {next:?}")), "{body}");
}

#[test]
fn mission_edits_compare_settings_and_bind_one_immutable_request() {
    let db = store();
    let mission = start(&db, "a");
    let id = mission.id.as_str();
    let edit = Edit {
        max_workers: Some(2),
        ..Edit::default()
    };
    let ask = || {
        db.propose_mission_edit(HOST, &mission, "outside", &edit, NOW)
            .unwrap()
    };
    let first = ask();
    assert!(
        db.propose_mission_edit(HOST, &mission, "another", &edit, NOW)
            .is_err()
    );
    assert!(
        db.propose_mission_edit(
            HOST,
            &mission,
            "outside",
            &Edit {
                title: Some("Other".into()),
                ..Edit::default()
            },
            NOW
        )
        .is_err()
    );
    db.set_mission(HOST, id, MissionAct::Pause, NOW + 1)
        .unwrap();
    db.set_mission(HOST, id, MissionAct::Resume, NOW + 2)
        .unwrap();
    let recalled = db.notification(&first).unwrap().unwrap();
    assert_eq!(recalled.life.resolution.unwrap().reason, Reason::Cleared);
    let second = ask();
    assert_ne!(first, second);
    let current = db.mission_record(id).unwrap().unwrap();
    assert!(db.step_mission(HOST, &step(&current), NOW + 3).unwrap());
    let pending = db.notification(&second).unwrap().unwrap();
    answer(&db, &pending, "allow_once", None);
    assert_eq!(db.mission_record(id).unwrap().unwrap().max_workers, 2);
    assert!(!db.step_mission(HOST, &step(&current), NOW + 10).unwrap());
}

// [missions.chat] Only the reviewed stop change can relax a bound. The
// approval records the source and never resumes a paused mission.
#[test]
fn reviewed_auto_stop_changes_preserve_other_settings() {
    let db = store();
    let id = start(&db, "docs").id;
    let bounds = StopPolicy {
        max_checks: Some(3),
        until: Some(NOW + 60),
    };
    let initial = Edit {
        limit: Some(Limit::Fuel(100)),
        auto_stop: Some(AutoStop::when_done(bounds)),
        ..Edit::default()
    };
    db.edit_mission(&id, &initial, Author::Person, None, NOW)
        .unwrap();
    db.set_mission(HOST, &id, MissionAct::Pause, NOW).unwrap();
    let read = || db.mission_record(&id).unwrap().unwrap();
    let paused = read();
    let change = Edit {
        auto_stop: Some(AutoStop::WhenDone {
            max_checks: None,
            until: Some(Bound::Set(NOW + 180)),
        }),
        ..Edit::default()
    };
    let ask = |edit: &Edit| db.propose_mission_edit(HOST, &read(), "outside", edit, NOW);
    assert!(
        db.edit_mission(
            &id,
            &change,
            Author::Agent("outside".into()),
            Some("outside"),
            NOW
        )
        .is_err()
    );
    assert!(
        ask(&Edit {
            limit: Some(Limit::Off),
            ..change.clone()
        })
        .is_err()
    );
    let first = ask(&change).unwrap();
    assert_eq!(ask(&change).unwrap(), first);
    let row = db.notification(&first).unwrap().unwrap();
    let body = row.content.body.as_deref().unwrap();
    assert!(body.contains("restarts the check count"));
    assert!(body.contains("pending auto-stop question") && body.contains("stays paused"));
    assert!(
        body.contains("3 checks") && body.contains("08:01:00 UTC") && body.contains("08:03:00 UTC")
    );
    answer(&db, &row, "reject_once", None);
    assert_eq!(read(), paused);
    let next = ask(&change).unwrap();
    assert_ne!(first, next);
    answer(
        &db,
        &db.notification(&next).unwrap().unwrap(),
        "allow_once",
        None,
    );
    let after = read();
    assert_eq!(
        after.auto_stop,
        Some(StopPolicy {
            until: Some(NOW + 180),
            ..bounds
        })
    );
    assert_eq!(after.status, Status::Paused);
    assert_eq!(after.check_at, None);
    assert_eq!(after.limit, paused.limit);
    assert!(ask(&change).is_err());

    let keep = Edit {
        auto_stop: Some(AutoStop::Off),
        ..Edit::default()
    };
    let stale = ask(&keep).unwrap();
    db.edit_mission(&id, &initial, Author::Person, None, NOW + 10)
        .unwrap();
    assert_eq!(
        db.notification(&stale)
            .unwrap()
            .unwrap()
            .life
            .resolution
            .unwrap()
            .reason,
        Reason::Cleared
    );
    assert_eq!(read().auto_stop, Some(bounds));
}

// [missions.chat] Show the cost of changing scope before approval. A
// rename alone leaves the manager's observations intact.
#[test]
fn mission_summary_explains_what_a_brief_edit_resets() {
    let db = store();
    let mission = start(&db, "docs");
    for changed in [false, true] {
        let edit = Edit {
            title: Some("Updated examples".into()),
            brief: Some(if changed {
                "Test the examples.".into()
            } else {
                mission.brief.clone()
            }),
            ..Edit::default()
        };
        let request = db
            .propose_mission_edit(HOST, &mission, "outside", &edit, NOW)
            .unwrap();
        let row = db.notification(&request).unwrap().unwrap();
        let body = row.content.body.as_deref().unwrap();
        assert_eq!(body.contains("tracked objectives"), changed, "{body}");
        assert_eq!(body.contains("watch rules"), changed, "{body}");
        assert_eq!(body.contains("mission log"), changed, "{body}");
        assert!(!body.contains("saved plan"), "{body}");
        answer(&db, &row, "reject_once", None);
        assert_eq!(db.mission_record(&mission.id).unwrap().unwrap(), mission);
    }
}

// [missions.chat] The person needs to know that a consumed wait in
// the saved plan will be armed again before they approve a new brief.
#[test]
fn mission_summary_preserves_the_warning_about_restarting_saved_waits() {
    let db = store();
    let m = start(&db, "watched");
    let mut active = step(&m);
    active.manager = serde_json::json!({
        "plan":{"watches":{"wait":[{"key":"later","after_secs":3600}]}},
        "watches":{"approved_folder":m.folder,"initialized":true,"rules":{}}
    })
    .to_string();
    assert!(db.step_mission(HOST, &active, NOW).unwrap());
    let saved = || db.managed_mission(&m.id).unwrap().unwrap();
    let edit = Edit {
        brief: Some("Test the examples.".into()),
        ..Default::default()
    };
    let request = db
        .propose_mission_edit(HOST, &saved().mission, "outside", &edit, NOW)
        .unwrap();
    let row = db.notification(&request).unwrap().unwrap();
    let body = row.content.body.as_deref().unwrap();
    assert!(
        body.contains("saved plan") && body.contains("already fired"),
        "{body}"
    );
    answer(&db, &row, "allow_once", None);
    let after: serde_json::Value = serde_json::from_str(&saved().manager).unwrap();
    assert_eq!(after["plan"]["watches"]["wait"][0]["key"], "later");
    assert_eq!(after["watches"]["armed_at"], NOW + 9);
    assert!(after["watches"]["initialized"].is_null());
}

// [missions.chat] Neither half of an approved edit survives a failed write.
#[test]
fn reviewed_auto_stop_and_brief_roll_back_together() {
    let db = store();
    let mission = start(&db, "docs");
    let id = &mission.id;
    let edit = Edit {
        auto_stop: Some(AutoStop::when_done(StopPolicy {
            max_checks: None,
            until: Some(NOW + 60),
        })),
        brief: Some("Test the examples.".into()),
        ..Edit::default()
    };
    let request = db
        .propose_mission_edit(HOST, &mission, "outside", &edit, NOW)
        .unwrap();
    let pending = db.notification(&request).unwrap().unwrap();
    assert_eq!(
        pending.content.request.as_ref().unwrap().expires,
        Some(Timestamp::from_secs(NOW + 60))
    );
    db.write_missions(|c| {
        c.exec_batch(
            "CREATE TEMP TRIGGER interrupt BEFORE UPDATE OF brief ON missions
         WHEN NEW.brief <> OLD.brief BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
    })
    .unwrap();
    let allow = Step::Answer {
        given: Given {
            action: "allow_once".into(),
            value: None,
            text: None,
        },
        seen: None,
    };
    assert!(
        db.notification_step(by_vapor(HOST, NOW + 1), &request, &allow)
            .is_err()
    );
    assert_eq!(db.mission_record(id).unwrap().unwrap(), mission);
    db.write_missions(|c| c.exec_batch("DROP TRIGGER interrupt"))
        .unwrap();
    answer(&db, &pending, "allow_once", None);
    let after = db.mission_record(id).unwrap().unwrap();
    assert_eq!(after.brief, "Test the examples.");
    assert_eq!(after.check_at, Some(NOW + 9));
    assert_eq!(after.auto_stop.unwrap().until, Some(NOW + 60));
}

#[test]
fn a_missed_start_expires_a_mission_edit_and_releases_its_place() {
    let db = store();
    let mission = start(&db, "a");
    let id = mission.id.as_str();
    let edit = Edit {
        schedule: Some(Schedule::Every {
            secs: 120,
            next: NOW + 1,
        }),
        ..Edit::default()
    };
    let request = db
        .propose_mission_edit(HOST, &mission, "outside", &edit, NOW)
        .unwrap();
    let given = Given {
        action: "allow_once".into(),
        value: None,
        text: None,
    };
    let answer = Step::Answer { given, seen: None };
    assert!(
        db.notification_step(by_vapor(HOST, NOW + 1), &request, &answer)
            .unwrap()
            .is_err()
    );
    assert_eq!(
        db.notification(&request)
            .unwrap()
            .unwrap()
            .life
            .resolution
            .unwrap()
            .reason,
        Reason::Expired
    );
    assert_eq!(db.mission_record(id).unwrap().unwrap(), mission);
    let later = Edit {
        title: Some("Tomorrow".into()),
        ..Edit::default()
    };
    assert!(
        db.propose_mission_edit(HOST, &mission, "outside", &later, NOW + 2)
            .is_ok()
    );
}

#[test]
fn mission_review_shows_changed_lines_even_in_large_briefs() {
    let db = store();
    let mission = start(&db, "a");
    let id = mission.id.as_str();
    let long = "Same line.\n".repeat(700);
    let before = Edit {
        brief: Some(format!("{long}Only the old text.\nDone.")),
        ..Edit::default()
    };
    db.edit_mission(id, &before, Author::Person, None, NOW)
        .unwrap();
    let mission = db.mission_record(id).unwrap().unwrap();
    let ask = |brief| {
        db.propose_mission_edit(
            HOST,
            &mission,
            "outside",
            &Edit {
                brief: Some(brief),
                ..Edit::default()
            },
            NOW,
        )
    };
    assert!(ask("🚀".repeat(5000)).is_err());
    let request = ask(format!("{long}New text.\n\u{202e}Title\nDone.")).unwrap();
    let row = db.notification(&request).unwrap().unwrap();
    let body = row.content.body.as_ref().unwrap();
    assert!(body.contains("701"));
    assert!(body.contains("Only the old text.") && body.contains("New text."));
    assert!(!body.contains("Same line.") && !body.contains('\u{202e}'));
    answer(&db, &row, "allow_once", None);
    assert!(
        db.mission_record(id)
            .unwrap()
            .unwrap()
            .brief
            .contains("New text.")
    );
}

// [missions.chat] A previous version can settle or prune the notification without
// knowing about mission_edits. A retry must never return an already closed ID.
#[test]
fn an_edit_closed_during_a_rollback_does_not_block_the_next_one() {
    let db = store();
    let mission = start(&db, "a");
    let edit = Edit {
        max_workers: Some(2),
        ..Edit::default()
    };
    let ask = || {
        db.propose_mission_edit(HOST, &mission, "outside", &edit, NOW)
            .unwrap()
    };
    let first = ask();
    db.write_missions(|conn| {
        conn.execute_cached(
            "UPDATE notifications SET state='resolved' WHERE id=?1",
            &[first.as_str().into()],
        )?;
        Ok(())
    })
    .unwrap();
    let next = ask();
    assert_ne!(next, first);
    db.write_missions(|conn| {
        conn.execute_cached(
            "DELETE FROM notifications WHERE id=?1",
            &[next.as_str().into()],
        )?;
        Ok(())
    })
    .unwrap();
    let last = ask();
    assert_ne!(last, next);
    assert_eq!(ask(), last);
    assert_eq!(db.mission_record(&mission.id).unwrap(), Some(mission));
}

fn pins() -> Vec<Requirement> {
    vec![Requirement {
        id: "dns".into(),
        digest: "a".repeat(64),
    }]
}

// [missions.start-once] Losing power before the log and pins commit starts nothing.
#[test]
fn mission_checks_commit_with_the_brief_and_unreadable_pins_fail_closed() {
    let db = store();
    let new = NewMission {
        key: "check".into(),
        title: "DNS".into(),
        brief: "Verify DNS.".into(),
        folder: "/work".into(),
        by: Author::Person,
        auto_stop: None,
    };
    db.write_missions(|conn| {
        conn.exec_batch(
            "CREATE TEMP TRIGGER interrupted BEFORE INSERT ON mission_checks
         BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
    })
    .unwrap();
    let create = || db.create_mission_with_checks(&new, NOW, None, &pins());
    assert!(create().is_err());
    assert!(db.mission_started_by(&new.key).unwrap().is_none());
    db.write_missions(|conn| conn.exec_batch("DROP TRIGGER interrupted"))
        .unwrap();
    let (first, created) = create().unwrap();
    assert!(created);
    assert_eq!(first.checks.as_ref().unwrap().required, pins());
    assert_eq!(create().unwrap(), (first.clone(), false));
    let other = start(&db, "ordinary");
    db.write_missions(|conn| conn.exec_batch("UPDATE mission_checks SET pins='[]'"))
        .unwrap();
    assert!(db.managed_mission(&first.id).is_err());
    let broken = db.list_missions(Some(&first.id), 0).unwrap().remove(0);
    assert_eq!(broken.mission.status, Status::Paused);
    assert!(broken.mission.status_line.contains("checks"));
    assert_eq!(db.managed_missions().unwrap()[0].mission.id, other.id);
}

// [missions.chat] Sessions cannot relax a requirement, directly or by moving the folder.
#[test]
fn only_person_edits_can_pin_move_or_clear_and_each_change_revokes_done() {
    let db = store();
    let m = start(&db, "m");
    let mut finish = step(&m);
    finish.done = true;
    finish.status_line = "Done.".into();
    assert!(db.step_mission(HOST, &finish, NOW).unwrap());
    let edit = Edit {
        require_checks: Some(vec!["dns".into()]),
        ..Edit::default()
    };
    assert!(db.edit_mission_checks(&m, &edit, &pins(), NOW).is_err());
    let old = db.mission_record(&m.id).unwrap().unwrap();
    assert!(old.done);
    assert_eq!(old.status_line, "Done.");
    let pinned = db.edit_mission_checks(&old, &edit, &pins(), NOW).unwrap();
    assert!(!pinned.done);
    assert!(pinned.status_line.is_empty());
    assert!(pinned.brief_revision > old.brief_revision);
    assert!(!db.step_mission(HOST, &step(&old), NOW).unwrap());
    let clear = Edit {
        require_checks: Some(Vec::new()),
        ..Edit::default()
    };
    let move_to = Edit {
        folder: Some("/elsewhere".into()),
        ..Edit::default()
    };
    for change in [&edit, &clear, &move_to] {
        assert!(
            db.edit_mission(&m.id, change, Author::Chat, Some("chat"), NOW)
                .is_err()
        );
        assert!(
            db.propose_mission_edit(HOST, &pinned, "other", change, NOW)
                .is_err()
        );
    }
    assert!(db.edit_mission_checks(&pinned, &edit, &[], NOW).is_err());
    // A daemon from before Field can write an ordinary folder edit.
    assert!(
        db.write_missions(
            |conn| conn.exec_batch("UPDATE missions SET folder='/other',revision=revision+1")
        )
        .is_err()
    );
    let move_pinned = Edit {
        require_checks: edit.require_checks,
        ..move_to
    };
    let mut invalid = pins();
    invalid[0].digest.clear();
    assert!(
        db.edit_mission_checks(&pinned, &move_pinned, &invalid, NOW)
            .is_err()
    );
    assert_eq!(db.mission_record(&pinned.id).unwrap().unwrap(), pinned);
    let moved = db
        .edit_mission_checks(&pinned, &move_pinned, &pins(), NOW)
        .unwrap();
    assert_eq!(moved.folder, "/elsewhere");
    assert_eq!(moved.checks, pinned.checks);
    assert!(moved.brief_revision > pinned.brief_revision);
    assert!(db.edit_mission_checks(&pinned, &clear, &[], NOW).is_err());
    let free = db.edit_mission_checks(&moved, &clear, &[], NOW).unwrap();
    assert!(free.checks.is_none());
    assert!(!free.done);
}

fn passed_check(db: &VaporStore) -> vapor_proto::verification::Attempt {
    use vapor_proto::verification::{Attempt, CheckOutcome};
    let mut pass = Attempt {
        number: 0,
        worktree: "same".into(),
        clean: true,
        revision: "b".repeat(40),
        digest: pins()[0].digest.clone(),
        decision: None,
        author: None,
        started: NOW,
        finished: Some(NOW + 1),
        outcome: CheckOutcome::Passed,
        failed_case: None,
    };
    pass.number = db.begin_check("repo", "dns", &pass).unwrap();
    db.finish_check("repo", "dns", &pass).unwrap();
    pass
}

// [missions.turn] [missions.stop] A manual stop cannot certify a provisional result.
#[test]
fn a_manual_pause_or_archive_discards_provisional_completion_with_pins() {
    for (action, status) in [
        (MissionAct::Pause, Status::Paused),
        (MissionAct::Archive, Status::Archived),
    ] {
        let db = store();
        let m = start(&db, "m");
        let edit = Edit {
            require_checks: Some(vec!["dns".into()]),
            auto_stop: Some(AutoStop::when_done(StopPolicy::default())),
            ..Edit::default()
        };
        let pinned = db.edit_mission_checks(&m, &edit, &pins(), NOW).unwrap();
        let pass = passed_check(&db);
        let fence = db
            .check_fence(&m.folder, "repo".into(), &pins(), vec![pass.number])
            .unwrap();
        let mut provisional = step(&pinned);
        provisional.done = true;
        assert!(
            db.step_mission_with_checks(HOST, &provisional, NOW + 1, Some(&fence))
                .unwrap()
        );
        let paused = db.set_mission(HOST, &m.id, action, NOW + 2).unwrap();
        assert_eq!(paused.status, status);
        assert!(!paused.done);
        assert!(paused.status_line.is_empty());
        assert_eq!(paused.checks, pinned.checks);
        assert!(db.needs_you().unwrap().is_empty());
    }
}

// [missions.turn] A replay starting after a pass but before the write
// voids the whole step, including the success notification.
#[test]
fn concurrent_replay_rolls_back_completion_and_the_notice() {
    let db = store();
    let m = start(&db, "m");
    let edit = Edit {
        require_checks: Some(vec!["dns".into()]),
        ..Edit::default()
    };
    let pinned = db.edit_mission_checks(&m, &edit, &pins(), NOW).unwrap();
    let mut finish = step(&pinned);
    finish.done = true;
    finish.status = Status::Paused;
    finish.check_at = None;
    finish.notices.push(NewNotice {
        key: "lifecycle".into(),
        title: "Mission finished".into(),
        body: "Passed.".into(),
        failed: false,
        choices: vec!["Archive".into(), "Keep paused".into()],
    });
    assert!(db.step_mission(HOST, &finish, NOW).is_err());
    assert!(
        db.write_missions(|conn| conn.exec_batch("UPDATE missions SET done=1,revision=revision+1"))
            .is_err()
    );
    let mut pass = passed_check(&db);
    let old = db
        .check_fence(&pinned.folder, "repo".into(), &pins(), vec![pass.number])
        .unwrap();
    pass.number = db.begin_check("repo", "dns", &pass).unwrap();
    assert!(
        !db.step_mission_with_checks(HOST, &finish, NOW, Some(&old))
            .unwrap()
    );
    assert_eq!(db.mission_record(&m.id).unwrap().unwrap(), pinned);
    assert!(open_questions(&db).is_empty());
    db.finish_check("repo", "dns", &pass).unwrap();
    let other_folder = db
        .check_fence("/elsewhere", "repo".into(), &pins(), vec![pass.number])
        .unwrap();
    assert!(
        db.step_mission_with_checks(HOST, &finish, NOW, Some(&other_folder))
            .is_err()
    );
    assert!(open_questions(&db).is_empty());
    let fresh = db
        .check_fence(&pinned.folder, "repo".into(), &pins(), vec![pass.number])
        .unwrap();
    assert!(
        db.step_mission_with_checks(HOST, &finish, NOW, Some(&fresh))
            .unwrap()
    );
    assert!(db.mission_record(&m.id).unwrap().unwrap().done);
    assert_eq!(open_questions(&db).len(), 1);
}

// [work.request] Ownership and the manager log move atomically. Even a
// writer that predates work must respect the completion and folder guards.
#[test]
fn open_work_blocks_completion_and_moves_until_transfer_commits() {
    use vapor_proto::work::{Edit, Subject};
    let db = store();
    let a = start(&db, "a");
    let b = start(&db, "b");
    let author = Subject::Mission(a.id.clone());
    let create = || {
        db.work_start(
            &author, "git:/app", "key", "Upload", "Inspect", NOW, &a.folder,
        )
        .unwrap()
    };
    let item = create();
    assert_eq!(item, create());
    let current = db.mission_record(&a.id).unwrap().unwrap();
    assert_eq!(current.last_line, a.last_line + 1);
    assert!(db.mission_has_open_work(&a.id).unwrap());
    assert!(!db.step_mission(HOST, &step(&a), NOW).unwrap());
    let mut finish = step(&current);
    finish.done = true;
    assert!(!db.step_mission(HOST, &finish, NOW).unwrap());
    for sql in [
        "UPDATE missions SET done=1 WHERE id=?1",
        "UPDATE missions SET folder='/other' WHERE id=?1",
    ] {
        assert!(
            db.write_missions(|conn| conn.execute(sql, &[a.id.as_str().into()]))
                .is_err()
        );
    }
    let transfer = |id: &str| {
        let to = Subject::Mission(id.to_owned());
        db.work_change(
            item.id,
            item.revision,
            "person",
            &Edit::Transfer { to: to.clone() },
            NOW,
            None,
            Some(&b.folder),
            |r| {
                r.owner = to;
                Ok(())
            },
        )
    };
    assert!(transfer("missing").is_err());
    assert_eq!(db.mission_record(&a.id).unwrap().unwrap(), current);
    assert_eq!(db.work_get(item.id).unwrap(), item);
    assert!(db.work_history(item.id, item.revision).unwrap().is_empty());
    db.set_mission(HOST, &b.id, MissionAct::Pause, NOW).unwrap();
    let moved = transfer(&b.id).unwrap();
    assert_eq!(transfer(&b.id).unwrap(), moved);
    assert_eq!(
        db.mission_record(&b.id).unwrap().unwrap().status,
        Status::Paused
    );
    assert!(db.mission_has_open_work(&b.id).unwrap());
    assert!(!db.mission_has_open_work(&a.id).unwrap());
    assert!(!db.step_mission(HOST, &finish, NOW).unwrap());
    let fresh = db.mission_record(&a.id).unwrap().unwrap();
    assert_eq!(fresh.last_line, current.last_line + 1);
    let mut done = step(&fresh);
    done.done = true;
    assert!(db.step_mission(HOST, &done, NOW).unwrap());
    db.work_start(
        &author, "git:/app", "second", "Inspect", "Check", NOW, &a.folder,
    )
    .unwrap();
    assert!(!db.mission_record(&a.id).unwrap().unwrap().done);
}

// [work.request] A mission can change folders between the daemon's project
// lookup and a start or transfer. Neither write may bind to the new folder.
#[test]
fn a_moved_destination_rejects_both_start_and_transfer() {
    use vapor_proto::work;
    let db = store();
    let original = start(&db, "a");
    let to = work::Subject::Mission(original.id.clone());
    let item = db
        .work_start(
            &work::Subject::Session("one".into()),
            "git:/app",
            "a",
            "Upload",
            "Inspect",
            NOW,
            "/app",
        )
        .unwrap();
    let moved = db
        .edit_mission(
            &original.id,
            &Edit {
                folder: Some("/other".into()),
                ..Edit::default()
            },
            Author::Person,
            None,
            NOW,
        )
        .unwrap();
    assert!(
        db.work_start(
            &to,
            "git:/app",
            "b",
            "Upload",
            "Inspect",
            NOW,
            &original.folder
        )
        .is_err()
    );
    let edit = work::Edit::Transfer { to: to.clone() };
    assert!(
        db.work_change(
            item.id,
            item.revision,
            "person",
            &edit,
            NOW,
            None,
            Some(&original.folder),
            |r| {
                r.owner = to.clone();
                Ok(())
            }
        )
        .is_err()
    );
    assert_eq!(db.work_list(None).unwrap(), [item]);
    assert!(db.work_list(Some(&to)).unwrap().is_empty());
    assert_eq!(db.mission_record(&original.id).unwrap(), Some(moved));
}

// [missions.start-once] A deadline wakes the scheduler, not the manager.
#[test]
fn a_long_schedule_keeps_its_first_judgment_after_an_earlier_bound() {
    let db = store();
    let next = NOW + 30 * 86_400;
    let bound = NOW + 20 * 86_400;
    for report in [true, false] {
        let new = NewMission {
            key: format!("long-{report}"),
            title: "Monthly review".into(),
            brief: "Review uploads.".into(),
            folder: "/src/vapor".into(),
            by: Author::Person,
            auto_stop: (!report).then_some(StopPolicy {
                until: Some(bound),
                max_checks: None,
            }),
        };
        let launch = Launch {
            schedule: Some(Schedule::Every {
                secs: 30 * 86_400,
                next,
            }),
            plan: Plan {
                judge: true,
                report_at: report.then_some(bound),
                ..Plan::default()
            },
            ..Launch::default()
        };
        let (mission, _) = db
            .create_mission_with_plan(&new, NOW, None, &[], Some(&launch))
            .unwrap();
        let saved = db.managed_mission(&mission.id).unwrap().unwrap();
        let manager: serde_json::Value = serde_json::from_str(&saved.manager).unwrap();
        assert_eq!(mission.check_at, Some(bound));
        assert_eq!(manager["check_at"], bound);
        assert_eq!(manager["look_at"], next);
        if report {
            let mut report = step(&mission);
            report.status = Status::Paused;
            report.check_at = None;
            report.run_at = Some(next);
            let mut stored = manager;
            stored["wake"] = serde_json::json!({"reported_at":bound});
            report.manager = stored.to_string();
            assert!(db.step_mission(HOST, &report, bound).unwrap());
            let revision = db.mission_record(&mission.id).unwrap().unwrap().revision;
            let act = MissionAct::ResumeAfterReport { revision };
            let resumed = db.set_mission(HOST, &mission.id, act, bound + 1).unwrap();
            let saved = db.managed_mission(&mission.id).unwrap().unwrap();
            let manager: serde_json::Value = serde_json::from_str(&saved.manager).unwrap();
            assert_eq!(resumed.check_at, Some(bound + 1));
            assert_eq!(manager["check_at"], bound + 1);
            assert_eq!(manager["look_at"], next);
            assert_eq!(resumed.run_at, Some(next));
        }
    }
}

// [missions.stop] [missions.recover] After an authorized resume, skip
// missed worker ticks and keep the manager's coincident follow-up.
#[test]
fn mission_summary_preserves_due_investigations_on_report_resume() {
    for (state, unchanged, investigate) in [
        ("blocked", 0, true),
        ("uncertain", 0, true),
        ("working", 2, true),
        ("working", 1, false),
        ("done", 3, false),
    ] {
        let db = store();
        let id = start(&db, "cadence").id;
        let tick = NOW + 600;
        let every = 14 * 86_400;
        let edit = Edit {
            schedule: Some(Schedule::Every {
                secs: every,
                next: tick,
            }),
            ..Default::default()
        };
        let m = db
            .edit_mission(&id, &edit, Author::Person, None, NOW)
            .unwrap();
        let mut pause = step(&m);
        pause.status = Status::Paused;
        pause.check_at = None;
        pause.run_at = Some(tick);
        pause.manager = serde_json::json!({
            "plan":{"report_at":NOW + 60}, "wake":{"reported_at":NOW + 60},
            "look_at": tick,
            "watches":{"objectives":{"upload":{
                "state":state, "unchanged":unchanged, "evidence":"Queued.",
                "next":"Check status.", "changed_at":NOW
            }}}
        })
        .to_string();
        assert!(db.step_mission(HOST, &pause, NOW + 60).unwrap());
        let revision = db.mission_record(&id).unwrap().unwrap().revision;
        let resumed = db
            .set_mission(
                HOST,
                &id,
                MissionAct::ResumeAfterReport { revision },
                tick + 60,
            )
            .unwrap();
        assert_eq!(resumed.run_at, Some(tick + every));
        assert_eq!(resumed.check_at, Some(tick + 60));
        let saved = db.managed_mission(&id).unwrap().unwrap();
        let manager: serde_json::Value = serde_json::from_str(&saved.manager).unwrap();
        assert_eq!(
            manager["look_at"],
            if investigate { tick } else { tick + every },
            "{state}"
        );
    }
}

// [missions.stop] A delayed scheduler must not extend the authorized window.
#[test]
fn a_queued_wake_at_the_report_deadline_does_not_need_a_scheduler_pass() {
    let db = store();
    let mission = start(&db, "a");
    let mut held = step(&mission);
    held.manager = serde_json::json!({
        "plan": { "report_at": NOW + 60 },
        "workers": [{ "session": "worker", "stage": "open" }]
    })
    .to_string();
    assert!(db.step_mission(HOST, &held, NOW).unwrap());
    db.upsert_task(&session(&mission.id, Role::Worker, "worker"))
        .unwrap();
    let put = crate::landings::InboxPut {
        id: "landing/worker/deadline",
        session: "worker",
        wrapper_session: "worker",
        text: "A check failed.",
        source: "landing",
    };
    assert!(db.inbox_put(&put, NOW).unwrap());
    assert!(db.inbox_claim("worker", NOW + 60).unwrap().is_none());
}

// [missions.stop] A waiting worker must not slip past a separate stop limit.
#[test]
fn resume_after_report_keeps_queued_messages_behind_auto_stop() {
    for (resume, claim, checks, allowed) in [
        (119, 119, 0, true),
        (119, 120, 0, true),
        (119, 121, 0, true),
        (120, 120, 0, false),
        (121, 121, 0, false),
        (61, 61, 3, false),
    ] {
        let db = store();
        let new = NewMission {
            key: "limits".into(),
            title: "Verify".into(),
            brief: "Check a build.".into(),
            folder: "/work".into(),
            by: Author::Person,
            auto_stop: Some(StopPolicy {
                until: Some(NOW + 120),
                max_checks: Some(3),
            }),
        };
        let (mission, _) = db.create_mission(&new, NOW).unwrap();
        let id = &mission.id;
        let key = format!("mission/{id}/1");
        let mut manager = serde_json::json!({
            "plan": {"report_at":NOW + 60}, "stop":{"checks":checks},
            "workers":[{"session":"worker","stage":"open","owes":true,
                        "tell":{"key": key, "at":NOW, "text":"Check the build."}}]
        });
        let mut active = step(&mission);
        active.manager = manager.to_string();
        assert!(db.step_mission(HOST, &active, NOW).unwrap());
        for (role, name) in [(Role::Worker, "worker"), (Role::Chat, "chat")] {
            db.upsert_task(&session(id, role, name)).unwrap();
            let put = crate::landings::InboxPut {
                id: &format!("landing/{name}/report"),
                session: name,
                wrapper_session: name,
                text: "A check failed.",
                source: "landing",
            };
            assert!(db.inbox_put(&put, NOW).unwrap());
        }
        let tell = crate::landings::InboxPut {
            id: &key,
            session: "worker",
            wrapper_session: "instruction",
            text: "Check the build.",
            source: "mission",
        };
        assert!(db.inbox_put(&tell, NOW).unwrap());
        let current = || db.mission_record(id).unwrap().unwrap();
        let mut report = step(&current());
        report.status = Status::Paused;
        report.check_at = None;
        manager["wake"] = serde_json::json!({"reported_at":NOW + 60});
        report.manager = manager.to_string();
        assert!(db.step_mission(HOST, &report, NOW + 60).unwrap());
        let paused = current();
        let act = MissionAct::ResumeAfterReport {
            revision: paused.revision,
        };
        assert_eq!(db.set_mission(HOST, id, act, NOW + resume).is_ok(), allowed);
        if !allowed {
            assert_eq!(current(), paused);
        }
        // The wrapper can poll before the next scheduler pass.
        let arrives = |target| db.inbox_claim(target, NOW + claim).unwrap().is_some();
        let deliver = allowed && claim < 120;
        assert_eq!(
            (arrives("worker"), arrives("instruction"), arrives("chat")),
            (deliver, deliver, true),
            "resumed at {resume}, claimed at {claim}"
        );
    }
}

// [missions.stop] [missions.turn] A new brief invalidates observations, not the report.
#[test]
fn a_watched_mission_can_resume_after_report_with_a_revised_brief() {
    let db = store();
    let m = start(&db, "watched");
    let mut report = step(&m);
    report.status = Status::Paused;
    report.check_at = None;
    report.manager = serde_json::json!({
        "plan":{"report_at":NOW, "watches":{"wait":[{"key":"later","after_secs":3600}]}},
        "turns":{"watched":3},
        "watches":{"approved_folder":m.folder,"rules":{"later":{"message":"Old result"}}},
        "wake":{"reported_at":NOW,"reason":"Old brief.","judging":true}
    })
    .to_string();
    assert!(db.step_mission(HOST, &report, NOW).unwrap());
    let saved = || db.managed_mission(&m.id).unwrap().unwrap();
    let revision = saved().mission.revision;
    let edit = Edit {
        brief: Some("Review the upload.".into()),
        ..Edit::default()
    };
    let changed = db
        .edit_mission(&m.id, &edit, Author::Person, None, NOW + 1)
        .unwrap();
    let resume = |revision| {
        db.set_mission(
            HOST,
            &m.id,
            MissionAct::ResumeAfterReport { revision },
            NOW + 2,
        )
    };
    assert!(resume(revision).is_err());
    let after: serde_json::Value = serde_json::from_str(&saved().manager).unwrap();
    assert_eq!(after["wake"], serde_json::json!({"reported_at":NOW}));
    assert!(after["watches"]["rules"].is_null());
    assert_eq!(after["watches"]["approved_folder"], m.folder);
    assert_eq!(resume(changed.revision).unwrap().status, Status::Active);
    let resumed: serde_json::Value = serde_json::from_str(&saved().manager).unwrap();
    assert_eq!(resumed["watches"], after["watches"]);
    assert_eq!(resumed["plan"]["watches"], after["plan"]["watches"]);
}

// [missions.stop] [missions.turn] A stale click cannot extend a different plan.
#[test]
fn resume_after_report_preserves_other_settings_and_consumed_events() {
    let db = store();
    let mission = start(&db, "resume");
    let id = &mission.id;
    let mut pause = step(&mission);
    pause.status = Status::Paused;
    pause.check_at = None;
    let manager = serde_json::json!({
        "plan":{"report_at":NOW + 60, "github_run":"team/project#7"},
        "turns":{"watched":9},
        "watches":{"ignore_through":18},
        "wake":{"observed_at":NOW, "reported_at":NOW + 60, "reason":"Report"},
        "turn":{"id":9}, "queued":true, "look_at":NOW + 3600,
        "workers":[{"name":"w1"}]
    });
    pause.manager = manager.to_string();
    assert!(db.step_mission(HOST, &pause, NOW + 60).unwrap());
    let saved = || db.managed_mission(id).unwrap().unwrap();
    let old = saved();
    let revision = old.mission.revision;
    let resume =
        |revision, at| db.set_mission(HOST, id, MissionAct::ResumeAfterReport { revision }, at);
    assert!(
        db.set_mission(HOST, id, MissionAct::Resume, NOW + 60)
            .is_err()
    );
    assert!(resume(revision - 1, NOW + 60).is_err());
    assert!(resume(revision, NOW + 59).is_err());
    assert_eq!(saved().manager, old.manager);
    assert_eq!(saved().mission, old.mission);
    let resumed = resume(revision, NOW + 60).unwrap();
    assert_eq!(resumed.status, Status::Active);
    assert_eq!(resumed.check_at, Some(NOW + 60));
    assert!(resumed.status_line.is_empty());
    assert!(!resumed.done);
    let after: serde_json::Value = serde_json::from_str(&saved().manager).unwrap();
    assert!(after["plan"]["report_at"].is_null());
    assert_eq!(after["plan"]["github_run"], manager["plan"]["github_run"]);
    assert_eq!(after["wake"]["observed_at"], NOW);
    assert!(after["wake"]["reported_at"].is_null());
    for field in ["turns", "watches", "workers"] {
        assert_eq!(after[field], manager[field]);
    }
    assert_eq!(after["look_at"], NOW + 3600);
    for field in ["turn", "queued"] {
        assert!(after[field].is_null());
    }
    let paused = db
        .set_mission(HOST, id, MissionAct::Pause, NOW + 61)
        .unwrap();
    assert!(resume(revision, NOW + 62).is_err());
    assert!(resume(paused.revision, NOW + 62).is_err());
    assert_eq!(saved().mission, paused);
}

// [missions.stop] [missions.turn]
#[test]
fn a_progress_report_can_pause_before_a_required_check_passes() {
    let db = store();
    let m = start(&db, "m");
    let edit = Edit {
        require_checks: Some(vec!["dns".into()]),
        ..Edit::default()
    };
    let pinned = db.edit_mission_checks(&m, &edit, &pins(), NOW).unwrap();
    let mut pause = step(&pinned);
    pause.done = false;
    pause.status = Status::Paused;
    pause.check_at = None;
    pause.notices.push(NewNotice {
        key: vapor_proto::missions::PROGRESS_REPORT.into(),
        title: "Mission report".into(),
        body: "Time elapsed. Waiting for a check.".into(),
        failed: false,
        choices: vec![],
    });
    assert!(db.step_mission(HOST, &pause, NOW).unwrap());
    let stored = db.mission_record(&m.id).unwrap().unwrap();
    assert!(!stored.done);
    assert_eq!(stored.status, Status::Paused);
    assert!(stored.checks.is_some());
}

// [missions.reads-only] An agent cannot register a new network or program source.
#[test]
fn watch_scope_and_maintenance_follow_the_approved_start() {
    let db = store();
    let mut new = NewMission {
        key: "observed".into(),
        title: "Build".into(),
        brief: "Track releases.".into(),
        folder: "/src/vapor".into(),
        by: Author::Agent("agent".into()),
        auto_stop: None,
    };
    let plan: Plan = serde_json::from_value(serde_json::json!({"watches":{
        "sources":{"endpoint":{"kind":"http","target":"https://example.org/health"}},
        "watch":[{"key":"health","any":["endpoint"]}],"maintain":true
    }}))
    .unwrap();
    let launch = Launch {
        plan: plan.clone(),
        ..Launch::default()
    };
    let create = |n: &NewMission| db.create_mission_with_plan(n, NOW, None, &[], Some(&launch));
    assert!(create(&new).is_err());
    new.by = Author::Person;
    new.auto_stop = Some(StopPolicy::default());
    assert!(create(&new).is_err());
    new.auto_stop = None;
    let id = create(&new).unwrap().0.id;
    let edit = Edit {
        folder: Some("/other".into()),
        ..Default::default()
    };
    assert!(
        db.edit_mission(&id, &edit, Author::Chat, Some("chat"), NOW + 1)
            .is_err()
    );
    assert!(
        db.edit_mission(&id, &edit, Author::Person, None, NOW + 1)
            .is_err()
    );
    let change = Edit {
        auto_stop: Some(AutoStop::when_done(Default::default())),
        ..Default::default()
    };
    assert!(
        db.edit_mission(&id, &change, Author::Person, None, NOW + 1)
            .is_err()
    );
    // [missions.chat] Do not offer approval for an incompatible stop policy.
    let mission = db.mission_record(&id).unwrap().unwrap();
    assert_eq!(
        db.propose_mission_edit(HOST, &mission, "outside", &change, NOW + 1)
            .unwrap_err(),
        "Choose a standing mission or automatic completion."
    );
    let changed = Edit {
        plan: Some(Plan::default()),
        ..edit
    };
    db.edit_mission(&id, &changed, Author::Person, None, NOW + 2)
        .unwrap();
    let saved = db.managed_mission(&id).unwrap().unwrap();
    let m: serde_json::Value = serde_json::from_str(&saved.manager).unwrap();
    assert!(m["plan"]["watches"].is_null());
    assert!(
        m["watches"]["ignore_through"]
            .as_u64()
            .is_some_and(|n| n > 0)
    );
    assert!(m["watches"]["rules"].is_null());
    assert!(m["watches"]["approved_folder"].is_null());
    assert_eq!(m["turns"], 0);
}

// [missions.chat] Approving --keep-going changes only the stop policy.
#[test]
fn removing_auto_stop_preserves_pending_waits_and_evidence() {
    let db = store();
    let id = start(&db, "keep-going").id;
    let plan: Plan = serde_json::from_value(serde_json::json!({
        "report_at": NOW + 3600,
        "watches":{"wait":[{"key":"build","after_secs":300}]}
    }))
    .unwrap();
    let edit = Edit {
        plan: Some(plan),
        limit: Some(Limit::Fuel(100)),
        auto_stop: Some(AutoStop::when_done(StopPolicy::default())),
        ..Edit::default()
    };
    let mission = db
        .edit_mission(&id, &edit, Author::Person, None, NOW)
        .unwrap();
    let read = || db.managed_mission(&id).unwrap().unwrap();
    let mut saved: serde_json::Value = serde_json::from_str(&read().manager).unwrap();
    saved["watches"]["initialized"] = true.into();
    saved["watches"]["rules"]["build"] = serde_json::json!({
        "rule":{"key":"build","after_secs":300},"once":true,"armed_at":NOW,"next":NOW+300
    });
    saved["watches"]["objectives"]["ship"] = serde_json::json!({
        "state":"working","next":"Verify the package.","evidence":"Build started.",
        "unchanged":0,"changed_at":NOW
    });
    let mut held = step(&mission);
    held.manager = saved.to_string();
    assert!(db.step_mission(HOST, &held, NOW).unwrap());
    let before = read();
    assert!(before.mission.auto_stop.is_some());
    let keep = Edit {
        auto_stop: Some(AutoStop::Off),
        ..Edit::default()
    };
    let ask = db
        .propose_mission_edit(HOST, &before.mission, "outside", &keep, NOW + 1)
        .unwrap();
    answer(
        &db,
        &db.notification(&ask).unwrap().unwrap(),
        "allow_once",
        None,
    );
    let after = read();
    assert_eq!(after.mission.auto_stop, None);
    assert_eq!(after.mission.limit, Some(100));
    assert_eq!(after.manager, before.manager);
}

// [missions.stop] A plan change must not make a mission look readable
// to a scheduler that does not know about open findings.
#[test]
fn replacement_plans_keep_findings_and_their_version_marker() {
    let db = store();
    let m = start(&db, "handoff").id;
    let mut held = step(&db.mission_record(&m).unwrap().unwrap());
    let original = serde_json::json!({
        "turns":{"findings":7},
        "findings":{"upload":{"priority":"P1","state":"open","title":"Retry","detail":"Check run 12."}}
    });
    held.manager = original.to_string();
    assert!(db.step_mission(HOST, &held, NOW).unwrap());
    // [missions.stop] Either order of accepting a repair and removing
    // the manager must keep the repair with a manager that can check it.
    let notify = Edit {
        plan: Some(Plan {
            github_run: Some("example/upload#12".into()),
            notify_only: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    let before = db.list_missions(Some(&m), 10).unwrap();
    let error = db
        .edit_mission(&m, &notify, Author::Person, None, NOW + 1)
        .unwrap_err();
    assert!(error.contains("findings"), "{error}");
    assert_eq!(before, db.list_missions(Some(&m), 10).unwrap());
    let edit = Edit {
        plan: Some(Plan {
            report_at: Some(NOW + 600),
            ..Default::default()
        }),
        ..Default::default()
    };
    for (n, change) in [
        edit,
        Edit {
            plan: Some(Plan::default()),
            ..Default::default()
        },
    ]
    .iter()
    .enumerate()
    {
        db.edit_mission(&m, change, Author::Person, None, NOW + n as u64 + 1)
            .unwrap();
        let saved = db.managed_mission(&m).unwrap().unwrap();
        let state: serde_json::Value = serde_json::from_str(&saved.manager).unwrap();
        assert_eq!(state["turns"], original["turns"]);
        assert_eq!(state["findings"], original["findings"]);
    }
    let mut finished = step(&db.mission_record(&m).unwrap().unwrap());
    let mut verified = original;
    verified["findings"]["upload"]["state"] = "verified".into();
    finished.manager = verified.to_string();
    assert!(db.step_mission(HOST, &finished, NOW + 3).unwrap());
    db.edit_mission(&m, &notify, Author::Person, None, NOW + 4)
        .unwrap();
}

// [missions.turn] Changing the report time cannot replay consumed observations.
#[test]
fn changing_a_deadline_preserves_the_watch_cursor_and_objectives() {
    let db = store();
    let m = start(&db, "cursor");
    let mut held = step(&m);
    held.manager=serde_json::json!({
        "turns":{"watched":7},
        "watches":{"objectives":{"ship":{"state":"working","next":"Check receipts.","evidence":"Upload submitted.","unchanged":0,"changed_at":NOW}}},
        "look_at":NOW+86400,
    }).to_string();
    assert!(db.step_mission(HOST, &held, NOW).unwrap());
    let plan = Plan {
        report_at: Some(NOW + 3600),
        ..Default::default()
    };
    let edit = Edit {
        plan: Some(plan.clone()),
        ..Default::default()
    };
    let changed = db
        .edit_mission(&m.id, &edit, Author::Person, None, NOW + 1)
        .unwrap();
    let saved = db.managed_mission(&m.id).unwrap().unwrap();
    let state: serde_json::Value = serde_json::from_str(&saved.manager).unwrap();
    assert_eq!(state["watches"]["objectives"]["ship"]["state"], "working");
    assert_eq!(state["turns"]["watched"], 7);
    let reapply = Edit {
        title: Some("New title".into()),
        ..edit
    };
    let renamed = db
        .edit_mission(&m.id, &reapply, Author::Person, None, NOW + 2)
        .unwrap();
    assert_eq!(renamed.brief_revision, changed.brief_revision);
    let scoped = Edit {
        brief: Some("A new task.".into()),
        ..Default::default()
    };
    db.edit_mission(&m.id, &scoped, Author::Person, None, NOW + 3)
        .unwrap();
    let scoped = db.managed_mission(&m.id).unwrap().unwrap();
    let state: serde_json::Value = serde_json::from_str(&scoped.manager).unwrap();
    assert_eq!(state["watches"]["ignore_through"], renamed.last_line);
    assert!(state["watches"]["objectives"].is_null());
    assert!(state["look_at"].is_null());
    assert_eq!(state["turns"]["planned"], 7);
}

// [missions.reads-only] A previous release could change a folder without
// understanding the pinned plan. Only a new authorization can rebind it.
#[test]
fn editing_another_field_cannot_rebind_a_watch_after_a_downgrade() {
    let db = store();
    let m = start(&db, "bound");
    let plan:Plan=serde_json::from_value(serde_json::json!({"watches":{
        "sources":{"artifact":{"kind":"file","target":"result"}},"wait":[{"key":"ready","any":["artifact"]}]
    }})).unwrap();
    let edit = Edit {
        plan: Some(plan),
        ..Edit::default()
    };
    db.edit_mission(&m.id, &edit, Author::Person, None, NOW + 1)
        .unwrap();
    let scope = || {
        let saved = db.managed_mission(&m.id).unwrap().unwrap();
        let state: serde_json::Value = serde_json::from_str(&saved.manager).unwrap();
        state["watches"]["approved_folder"].clone()
    };
    assert_eq!(scope(), m.folder);
    db.write_missions(|c| {
        c.execute_cached(
            "UPDATE missions SET folder='/moved' WHERE id=?1",
            &[m.id.as_str().into()],
        )?;
        Ok(())
    })
    .unwrap();
    let change = Edit {
        brief: Some("A different task.".into()),
        ..Default::default()
    };
    assert!(
        db.edit_mission(&m.id, &change, Author::Chat, Some("chat"), NOW + 2)
            .is_err()
    );
    assert_eq!(scope(), m.folder);
    db.edit_mission(&m.id, &edit, Author::Person, None, NOW + 3)
        .unwrap();
    assert_eq!(scope(), "/moved");
}

// [missions.list] A later report may have been shown to the manager
// across a gap. Keep the newest unread report of each kind, in order.
#[test]
fn mission_summary_keeps_both_unread_kinds_across_read_ahead() {
    let db = store();
    let id = start(&db, "paired").id;
    let report = |kind, text| {
        let mut new = line(Author::Worker, kind, text);
        new.session = Some(format!("{id}-w1"));
        db.add_to_mission(&id, &new, NOW).unwrap()
    };
    let result = report(EntryKind::Result, "A passed.");
    let issue = report(EntryKind::Problem, "B needs work.");
    let limit = Edit {
        max_workers: Some(1),
        ..Default::default()
    };
    db.edit_mission(&id, &limit, Author::Person, None, NOW)
        .unwrap();
    let later = report(EntryKind::Result, "C passed.");
    let track = line(
        Author::Chat,
        EntryKind::Decision,
        "Objective guide is open.",
    );
    db.add_to_mission(&id, &track, NOW).unwrap();
    let last = report(EntryKind::Problem, "D needs work.");
    let visible =
        |read: &[u64]| {
            db.write_missions(|conn| {
                conn.execute(
            "UPDATE missions SET manager=json_set(manager,'$.read_ahead',json(?1)) WHERE id=?2",
            &[serde_json::to_string(read).unwrap().into(), id.as_str().into()]
        )
            })
            .unwrap();
            db.list_missions(Some(&id), 0)
                .unwrap()
                .pop()
                .unwrap()
                .reports
                .into_iter()
                .map(|e| e.seq)
                .collect::<Vec<_>>()
        };
    assert_eq!(visible(&[]), [last, later]);
    assert_eq!(visible(&[last]), [later, issue]);
    assert_eq!(visible(&[last, later]), [issue, result]);
    assert_eq!(visible(&[last, issue]), [later]);
    assert!(visible(&[result, issue, later, last]).is_empty());

    // Only a change of scope retires the pair, even with many newer edits.
    let change = Edit {
        title: Some("New target".into()),
        folder: Some("/src/other".into()),
        ..Default::default()
    };
    db.edit_mission(&id, &change, Author::Person, None, NOW)
        .unwrap();
    for _ in 0..33 {
        db.add_to_mission(&id, &track, NOW).unwrap();
    }
    assert!(visible(&[]).is_empty());
    let recent = report(EntryKind::Result, "New target passed.");
    assert_eq!(visible(&[]), [recent]);
}

// [missions.list] A renamed brief keeps its review. Different instructions
// retire the previous status without deleting the original log.
#[test]
fn mission_summary_retires_a_headline_only_when_the_brief_changes() {
    let db = store();
    let id = start(&db, "scope").id;
    db.write_missions(|conn| {
        conn.execute(
            "UPDATE missions SET status_line='Old conclusion.' WHERE id=?1",
            &[id.as_str().into()],
        )
    })
    .unwrap();
    let rename = Edit {
        title: Some("Release".into()),
        ..Default::default()
    };
    let renamed = db
        .edit_mission(&id, &rename, Author::Person, None, NOW)
        .unwrap();
    assert_eq!(renamed.status_line, "Old conclusion.");
    let change = Edit {
        brief: Some("Check the new release.".into()),
        ..Default::default()
    };
    let changed = db
        .edit_mission(&id, &change, Author::Person, None, NOW)
        .unwrap();
    assert!(changed.status_line.is_empty());
    assert!(changed.brief_revision > renamed.brief_revision);
    let log = db.mission_log(&id, 20).unwrap();
    assert_eq!(log.iter().filter(|e| e.kind == EntryKind::Brief).count(), 2);
}

// [missions.list] Sequence, not a wall clock or the length of a log page,
// identifies a new report. Never carry an old answer across an edited brief.
#[test]
fn mission_summary_stops_at_a_changed_brief_and_does_not_replay_reports() {
    let db = store();
    let id = start(&db, "reports").id;
    let fetch = || {
        db.list_missions(Some(&id), 0)
            .unwrap()
            .pop()
            .unwrap()
            .reports
            .into_iter()
            .next()
    };
    let mut report = line(Author::Worker, EntryKind::Result, "First report.");
    report.session = Some(format!("{id}-w1"));
    report.key = Some("first".into());
    let first = db.add_to_mission(&id, &report, NOW).unwrap();
    assert_eq!(fetch().unwrap().seq, first);
    for (title, by) in [("Delivery", Author::Person), ("Release", Author::Chat)] {
        db.edit_mission(
            &id,
            &Edit {
                title: Some(title.into()),
                ..Default::default()
            },
            by,
            None,
            NOW,
        )
        .unwrap();
        assert_eq!(fetch().unwrap().seq, first, "{title}");
    }
    db.edit_mission(
        &id,
        &Edit {
            brief: Some("A different assignment.".into()),
            ..Default::default()
        },
        Author::Person,
        None,
        NOW,
    )
    .unwrap();
    assert_eq!(fetch(), None);
    assert_eq!(db.add_to_mission(&id, &report, NOW + 1).unwrap(), first);
    assert_eq!(fetch(), None);
    let next = line(Author::Worker, EntryKind::Problem, "Missing files.");
    let seq = db.add_to_mission(&id, &next, NOW - 1).unwrap();
    let visible = fetch().unwrap();
    assert_eq!((visible.seq, visible.kind), (seq, EntryKind::Problem));
    // A gap can conceal a change of brief. Don't show even a readable
    // result until Vapor can inspect the whole unread range.
    let write = |kind: &str| {
        db.write_missions(|conn| {
            conn.execute(
                "UPDATE mission_log SET kind=?1 WHERE mission_id=?2 AND seq=?3",
                &[kind.into(), id.as_str().into(), first.into()],
            )
        })
        .unwrap()
    };
    write("future");
    assert_eq!(fetch(), None);
    assert!(db.list_missions(Some(&id), 0).unwrap()[0].incomplete);
    write("result");
    assert_eq!(fetch(), Some(visible));
    assert!(!db.list_missions(Some(&id), 0).unwrap()[0].incomplete);
    db.set_mission(HOST, &id, MissionAct::Archive, NOW + 2)
        .unwrap();
    assert_eq!(fetch(), None);
}
