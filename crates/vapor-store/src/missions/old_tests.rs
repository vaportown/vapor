// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::TestDir;
use crate::notifications::{ListQuery, Step};
use serde_json::{Value, json};
use vapor_notify::Given;

const HOST: &str = "host";
const NOW: Secs = 1_800_000_000;
const MORNING: Secs = NOW + 9 * 3_600;

fn sql(db: &VaporStore, text: &str, values: &[SqlVal]) {
    db.write_missions(|conn| conn.execute(text, values).map(drop))
        .unwrap();
}

/// A database that has what 0.7 stored Missions in.
fn old_tables(db: VaporStore) -> VaporStore {
    db.write_missions(|conn| conn.exec_batch(include_str!("../old_tables.sql")))
        .unwrap();
    db
}

fn before() -> VaporStore {
    old_tables(VaporStore::open_in_memory(HOST).unwrap())
}

/// A Mission as 0.7 stored it.
fn mission(db: &VaporStore, id: &str, status: &str, text: &str, wake: Value) {
    let data = json!({
        "mission": {
            "id": id, "host": HOST, "revision": 4, "status": status,
            "brief": {
                "title": format!("The {id}"), "project": "books", "cwd": "/src/books",
                "instructions": text, "work_class": "routine", "daily_microfuel": 86_400,
                "capacity_microfuel": 172_800, "estimate_microfuel": 3_600, "wake": wake,
            },
            "balance_microfuel": 100,
            "goals": [
                {"title": "Find sources", "done": true},
                {"title": "Write it", "done": false, "work_class": "taste"},
            ],
            "last_result": null, "active_run_id": null, "pending_wake": false,
        },
        "accrued_at": NOW - 100, "remainder": 0, "brief_generation": 2,
    });
    sql(
        db,
        "INSERT INTO mission_records(id,host,project,data) VALUES(?1,?2,'books',?3)",
        &[id.into(), HOST.into(), data.to_string().into()],
    );
}

/// A finished pass. Its ID is also the ID of its session.
fn pass(db: &VaporStore, mission: &str, n: u64, result: Option<&str>) -> String {
    let id = format!("mission-{n:032x}");
    let checkpoint = result.map(|result| {
        let wake = json!({"kind": "manual"});
        json!({"run_id": id, "result": result, "goals": [], "next_wake": wake}).to_string()
    });
    sql(
        db,
        "INSERT INTO mission_runs(id,host,mission_id,reserve,started,brief_generation,admission,
                                  launch_claimed,checkpoint,settled)
         VALUES(?1,?2,?3,3600,?4,2,'{}',1,?5,1)",
        &[
            id.as_str().into(),
            HOST.into(),
            mission.into(),
            (NOW - 1_000 + n).into(),
            checkpoint.into(),
        ],
    );
    id
}

fn forum_question(db: &VaporStore, id: &str, to: &str, author: &str, answer: Option<&str>) {
    sql(
        db,
        "INSERT INTO plugin_forum__questions(id,project,audience,author,question,answer,hlc,
                                             created_at_secs,updated_at_secs)
         VALUES(?1,'books',?2,?3,?4,?5,'',?6,?7)",
        &[
            id.into(),
            to.into(),
            author.into(),
            format!("Is {id}\nright?").into(),
            answer.map(str::to_owned).into(),
            (NOW - 500).into(),
            (NOW - 400).into(),
        ],
    );
}

/// Another device answered the question too, and nobody has compared the answers.
fn other_answer(db: &VaporStore, question: &str) {
    sql(
        db,
        "INSERT INTO plugin_forum__answer_revisions(id,project,question_id,answer_hlc,
                                                    envelope_json)
         VALUES('other-'||?1,'books',?1,'','{\"answer\":\"Postgres.\"}')",
        &[question.into()],
    );
}

fn moved(db: &VaporStore) {
    let unread = db.move_old_missions(HOST, None, NOW).unwrap();
    assert!(unread.is_empty(), "{unread:?}");
}

fn get(db: &VaporStore, id: &str) -> Listed {
    db.list_missions(Some(id), 50).unwrap().pop().unwrap()
}

/// What the program that keeps missions going finds. A test in `vapord` reads it with that
/// program's own type.
fn manager(db: &VaporStore, id: &str) -> Value {
    let managed = db.managed_mission(id).unwrap().unwrap();
    serde_json::from_str(&managed.manager).unwrap()
}

fn open_items(db: &VaporStore) -> Vec<NotificationRow> {
    let query = ListQuery {
        limit: 50,
        ..ListQuery::default()
    };
    db.notifications(&query).unwrap()
}

fn daily() -> Value {
    json!({"kind": "interval", "every_secs": 86_400, "next_at_secs": MORNING})
}

fn manual() -> Value {
    json!({"kind": "manual"})
}

#[test]
fn each_old_mission_comes_over_in_its_state() {
    let db = before();
    let later = json!({"kind": "at", "at_secs": MORNING});
    let far = json!({"kind": "at", "at_secs": NOW + 30 * DAY});
    let event = json!({"kind": "event", "key": "released"});
    mission(&db, "daily", "active", "Write the news.", daily());
    mission(&db, "once", "active", "Look once.", later);
    mission(&db, "far", "active", "Look in February.", far);
    mission(&db, "parked", "active", "Tidy up.", manual());
    mission(&db, "event", "active", "Wait for it.", event);
    mission(&db, "forum", "active", "Post it to Forum.", daily());
    mission(&db, "paused", "paused", "Improve the docs.", daily());
    mission(&db, "ended", "ended", "Post it to Forum.", daily());
    moved(&db);

    let state = |id| {
        let m = get(&db, id).mission;
        (m.status, m.check_at, m.run_at, m.status_line)
    };
    let (active, paused, archived) = (Status::Active, Status::Paused, Status::Archived);
    let morning = Some(MORNING);
    assert_eq!(state("daily"), (active, morning, morning, "".into()));
    assert_eq!(state("once"), (active, morning, None, "".into()));
    let week = Some(NOW + 7 * DAY);
    assert_eq!(state("far"), (active, week, None, "".into()));
    assert_eq!(state("parked"), (paused, None, None, NO_DATE.into()));
    assert_eq!(state("event"), (paused, None, None, NO_DATE.into()));
    assert_eq!(state("forum"), (paused, None, morning, FORUM.into()));
    assert_eq!(state("paused"), (paused, None, morning, "".into()));
    assert_eq!(state("ended"), (archived, None, morning, "".into()));

    let daily = get(&db, "daily").mission;
    assert_eq!(daily.title, "The daily");
    assert_eq!(daily.brief, "Write the news.");
    assert_eq!(daily.folder, "/src/books");
    assert_eq!(daily.every_secs, Some(86_400));
    // Without this, the program takes the moment of the update for the first check.
    let checks = |at: u64| json!({"look_at": at, "check_at": at});
    assert_eq!(manager(&db, "daily"), checks(MORNING));
    assert_eq!(manager(&db, "far"), checks(NOW + 7 * DAY));
    let date = "It was to go on at 2027-02-14T08:00:00.000Z, and not before.";
    assert_eq!(get(&db, "far").log.last().unwrap().text, date);

    let items = open_items(&db);
    let [item] = items.as_slice() else {
        panic!("{items:?}")
    };
    assert_eq!(item.content.title, "3 missions wait for you to resume them");
    let body = item.content.body.as_deref().unwrap();
    assert!(
        body.contains(
            "\n- The event\n- The forum: its brief names Vapor Forum\n- The parked\n\nResume"
        ),
        "{body}"
    );

    // Resuming one takes its line away, and keeps the rhythm of a schedule.
    let on = db
        .set_mission(HOST, "forum", MissionAct::Resume, NOW)
        .unwrap();
    assert_eq!((on.check_at, on.run_at), (Some(NOW), morning));
    assert_eq!(on.status_line, "");
}

#[test]
fn the_mission_list_explains_a_pause_without_a_shell_command() {
    let db = before();
    mission(&db, "archive", "ended", "Keep the notes.", manual());
    mission(&db, "parked", "active", "Tidy up.", manual());
    mission(&db, "forum", "active", "Post it to Forum.", daily());
    let wake = json!({"kind": "question", "question_id": "q-1"});
    mission(&db, "db", "active", "Choose a database.", wake);
    let asker = pass(&db, "db", 1, Some("Asked."));
    forum_question(&db, "q-1", "owner", &asker, Some("SQLite."));
    other_answer(&db, "q-1");
    moved(&db);
    db.set_mission(HOST, "archive", MissionAct::Pause, NOW)
        .unwrap();

    let listed = db.list_missions(None, 0).unwrap();
    assert_eq!(listed.len(), 4);
    for row in listed {
        let mission = row.mission;
        assert_eq!((mission.status, mission.check_at), (Status::Paused, None));
        let line = mission.status_line;
        assert!(!line.contains("vapor "), "{line}");
        assert!(line.ends_with("paused until you resume it."), "{line}");
        let resumed = db
            .set_mission(HOST, &mission.id, MissionAct::Resume, NOW)
            .unwrap();
        assert_eq!(resumed.status_line, "");
    }
}

#[test]
fn past_results_come_over_as_read() {
    let db = before();
    mission(&db, "news", "active", "Write the news.", daily());
    let first = pass(&db, "news", 1, Some("The first page is up."));
    pass(&db, "news", 2, None);
    let lost = "The session exited before recording its checkpoint. Review the session before \
                waking this Mission.";
    pass(&db, "news", 3, Some(lost));
    moved(&db);

    let news = get(&db, "news");
    let log: Vec<_> = news
        .log
        .iter()
        .map(|e| (&e.author, e.kind, e.text.as_str()))
        .collect();
    let goals = "Its goals:\n- done: Find sources\n- open: Write it";
    let (vapor, person) = (&Author::Vapor, &Author::Person);
    assert_eq!(
        log,
        [
            (person, EntryKind::Brief, "Write the news."),
            (&Author::Worker, EntryKind::Result, "The first page is up."),
            (vapor, EntryKind::Problem, lost),
            (vapor, EntryKind::Note, goals),
            (
                vapor,
                EntryKind::Note,
                "Vapor imported the entries above."
            ),
        ]
    );
    assert_eq!(news.log[1].session.as_deref(), Some(first.as_str()));
    assert_eq!(news.log[1].at, NOW - 999);
    assert_eq!(news.mission.read_to, news.mission.last_line);
    assert_eq!(news.mission.created, NOW - 999);
    assert_eq!(news.mission.updated, NOW - 997);
    let managed = db.managed_missions().unwrap();
    assert!(managed[0].unread.is_empty());
}

#[test]
fn an_open_question_is_asked_again_and_its_mission_goes_on() {
    let db = before();
    let wake = json!({"kind": "question", "question_id": "q-1"});
    mission(&db, "db", "active", "Choose a database.", wake);
    let asker = pass(&db, "db", 1, Some("Asked."));
    mission(&db, "over", "ended", "Build the site.", manual());
    let over = pass(&db, "over", 2, Some("Built."));
    forum_question(&db, "q-1", "owner", &asker, None);
    forum_question(&db, "q-2", "owner", "somebody", None);
    forum_question(&db, "q-3", "agent", &asker, None);
    forum_question(&db, "q-4", "owner", &over, None);
    moved(&db);

    let waits = get(&db, "db").mission;
    assert_eq!(waits.status, Status::Active);
    assert_eq!(waits.check_at, Some(NOW + DAY));
    let mut items = open_items(&db);
    items.sort_by(|a, b| a.content.title.cmp(&b.content.title));
    let shown: Vec<_> = items
        .iter()
        .map(|i| (i.content.title.as_str(), i.content.refs.mission.as_deref()))
        .collect();
    assert_eq!(
        shown,
        [("Is q-1 right?", Some("db")), ("Is q-2 right?", None)]
    );
    assert_eq!(items[0].content.body.as_deref(), Some("Is q-1\nright?"));
    assert_eq!(items[0].life.opened.millis(), (NOW - 500) * 1000);
    let keys = db.mission_questions("db").unwrap();
    assert_eq!(keys[0].key, "forum-q-1", "the manager can take it back");

    let given = Given {
        action: "reply".into(),
        value: None,
        text: Some("Yes.".into()),
    };
    let step = Step::Answer { given, seen: None };
    for item in &items {
        db.notification_step(by_vapor(HOST, NOW + 9), &item.id, &step)
            .unwrap()
            .unwrap();
    }
    let unread = db.managed_mission("db").unwrap().unwrap().unread;
    assert_eq!(unread.len(), 1);
    assert_eq!(unread[0].text, "Is q-1\nright?\n\nAnswer: Yes.");
    // The old rows still say that nobody answered. Only the item knows.
    moved(&db);
    assert!(open_items(&db).is_empty());
}

#[test]
fn an_answer_that_devices_disagree_on_does_not_count() {
    let db = before();
    let wake = |id: &str| json!({"kind": "question", "question_id": id});
    mission(&db, "db", "active", "Choose a database.", wake("q-1"));
    mission(&db, "over", "ended", "Build the site.", wake("q-2"));
    for (id, mission, n) in [("q-1", "db", 1), ("q-2", "over", 2)] {
        let asker = pass(&db, mission, n, Some("Asked."));
        forum_question(&db, id, "owner", &asker, Some("SQLite."));
        other_answer(&db, id);
    }
    // An answer in another project never reached a Mission either.
    mission(&db, "elsewhere", "active", "Ask them.", wake("q-3"));
    forum_question(&db, "q-3", "owner", "somebody", Some("SQLite."));
    let other = "UPDATE plugin_forum__questions SET project='songs' WHERE id='q-3'";
    sql(&db, other, &[]);
    moved(&db);

    let state = |id| {
        let m = get(&db, id).mission;
        (m.status, m.check_at, m.status_line)
    };
    assert_eq!(state("db"), (Status::Paused, None, DISPUTED.into()));
    assert_eq!(state("elsewhere"), (Status::Paused, None, NO_DATE.into()));
    for id in ["db", "over", "elsewhere"] {
        let log = get(&db, id).log;
        assert!(log.iter().all(|e| !e.text.contains("SQLite.")), "{log:?}");
    }
    let items = open_items(&db);
    let shown: Vec<_> = items
        .iter()
        .filter(|i| i.content.need == Need::Question)
        .map(|i| (i.content.refs.mission.as_deref(), i.content.body.as_deref()))
        .collect();
    let again = "Is q-1\nright?\n\nYour devices have different answers to this, so none of them \
                 counts.";
    assert_eq!(shown, [(Some("db"), Some(again))]);
    let list = items.iter().find(|i| i.key == "missions/moved").unwrap();
    let list = list.content.body.as_deref().unwrap();
    let why = "\n- The db: your devices have different answers to its question\n";
    assert!(list.contains(why), "{list}");
}

// In the old version one question could hold up several Missions.
#[test]
fn every_mission_that_waits_for_a_question_gets_an_answer() {
    let db = before();
    let wake = json!({"kind": "question", "question_id": "q-1"});
    mission(&db, "one", "active", "Choose a database.", wake.clone());
    mission(&db, "two", "active", "Write the schema.", wake);
    let asker = pass(&db, "one", 1, Some("Asked."));
    forum_question(&db, "q-1", "owner", &asker, None);
    moved(&db);
    moved(&db);

    let items = open_items(&db);
    assert_eq!(items.len(), 2);
    for item in items {
        let given = Given {
            action: "reply".into(),
            value: None,
            text: Some(format!("For {}.", item.content.refs.mission.unwrap())),
        };
        let step = Step::Answer { given, seen: None };
        db.notification_step(by_vapor(HOST, NOW), &item.id, &step)
            .unwrap()
            .unwrap();
    }
    for id in ["one", "two"] {
        let unread = db.managed_mission(id).unwrap().unwrap().unread;
        let texts: Vec<_> = unread.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, [format!("Is q-1\nright?\n\nAnswer: For {id}.")]);
    }
}

#[test]
fn a_pass_that_is_at_work_goes_on_as_the_first_worker() {
    let db = before();
    let at_work = |id: &str, status: &str, wake: Value, n: u64, result: Option<&str>| {
        mission(&db, id, status, "Write the news.", wake);
        let run = pass(&db, id, n, result);
        sql(
            &db,
            "UPDATE mission_records SET data=json_set(data,'$.mission.active_run_id',?2)
             WHERE id=?1",
            &[id.into(), run.as_str().into()],
        );
        run
    };
    let daily = at_work("news", "active", daily(), 1, None);
    let parked = at_work("parked", "active", manual(), 2, None);
    at_work("ended", "ended", manual(), 3, None);
    // This one has its result. Only its usage wasn't counted so far.
    at_work("counted", "active", manual(), 4, Some("Done."));
    let codex = "INSERT INTO core_tasks(id,record_json,hlc,updated_at_secs)
                 VALUES(?1,'{\"provider\":\"codex\"}','',1)";
    sql(&db, codex, &[parked.as_str().into()]);
    moved(&db);

    let check = |id| {
        let m = get(&db, id).mission;
        (m.status, m.check_at)
    };
    assert_eq!(check("news"), (Status::Active, Some(MORNING)));
    assert_eq!(check("parked"), (Status::Active, Some(NOW + DAY)));
    assert_eq!(check("counted"), (Status::Paused, None));
    let worker = |id| manager(&db, id)["workers"][0].clone();
    for (id, run, model, scheduled) in [
        ("news", &daily, "opus", true),
        ("parked", &parked, "sol", false),
    ] {
        let worker = worker(id);
        assert_eq!(worker["session"], json!(run));
        assert_eq!(worker["model"], model);
        assert_eq!(worker["scheduled"], scheduled);
    }
    assert!(worker("ended").is_null() && worker("counted").is_null());
    let unread = db.managed_mission("news").unwrap().unwrap().unread;
    let [line] = unread.as_slice() else {
        panic!("{unread:?}")
    };
    assert!(line.text.ends_with("It goes on as w1."));
    assert_eq!(line.session.as_ref(), Some(&daily));
}

// When the move fails, the daemon goes on without it, and then closes what ended sessions left.
#[test]
fn a_question_waits_for_its_mission_to_move() {
    let db = before();
    let key = format!("{NEEDS_YOU}ntf_1.1800000000000");
    let wake = json!({"kind": "event", "key": key});
    mission(&db, "db", "active", "Choose a database.", wake);
    let asker = pass(&db, "db", 1, Some("Asked."));
    let new = NewQuestion {
        key: "a".into(),
        question: "Which one?".into(),
        choices: Vec::new(),
        expires: None,
    };
    let mut content = new.content("db");
    content.refs.session = Some(asker.clone());
    let key = format!("session/{asker}/ask/a");
    db.open_notification(by_vapor(HOST, NOW), "ntf_1", &key, content)
        .unwrap()
        .unwrap();
    let left = || {
        db.sync_session_needs(by_vapor(HOST, NOW), &asker, None, true)
            .unwrap();
        open_items(&db).len()
    };
    assert_eq!(left(), 1);
    moved(&db);
    assert_eq!(left(), 1);
    assert_eq!(get(&db, "db").mission.check_at, Some(NOW + DAY));
    db.set_mission(HOST, "db", MissionAct::Archive, NOW)
        .unwrap();
    assert_eq!(left(), 0);
}

#[test]
fn an_answer_that_no_pass_has_seen_comes_over_unread() {
    let db = before();
    let wake = json!({"kind": "question", "question_id": "q-1"});
    mission(&db, "db", "active", "Choose a database.", wake);
    let asker = pass(&db, "db", 1, Some("Asked."));
    mission(&db, "news", "active", "Write the news.", daily());
    let news = pass(&db, "news", 2, Some("Asked too."));
    forum_question(&db, "q-1", "owner", &asker, Some("SQLite."));
    forum_question(&db, "q-2", "owner", &news, Some("Use the big title."));
    forum_question(&db, "q-3", "owner", &news, Some("Seen before."));
    sql(
        &db,
        "INSERT INTO mission_question_receipts(mission_id,question) VALUES('news','q-3')",
        &[],
    );
    moved(&db);

    let unread = |id: &str| -> Vec<String> {
        let managed = db.managed_mission(id).unwrap().unwrap();
        managed.unread.into_iter().map(|e| e.text).collect()
    };
    assert_eq!(unread("db"), ["Is q-1\nright?\n\nAnswer: SQLite."]);
    assert_eq!(
        unread("news"),
        ["Is q-2\nright?\n\nAnswer: Use the big title."]
    );
    assert_eq!(get(&db, "db").mission.check_at, Some(NOW));
    assert_eq!(get(&db, "news").mission.check_at, Some(MORNING));
    assert!(open_items(&db).is_empty());
}

// 0.7 kept the mission with every question of a pass, and the answer's text for thirty
// days. The pass got this answer two weeks ago, acted on it, and ended, and another one ran since.
// [queue.answer-once]
#[test]
fn second_look_an_answer_that_a_pass_used_weeks_ago_is_no_news() {
    let db = before();
    mission(&db, "site", "active", "Keep the site up to date.", daily());
    let asker = pass(
        &db,
        "site",
        1,
        Some("Deployed, because the person said yes."),
    );
    let later = pass(&db, "site", 2, Some("Nothing to do."));
    let asked = NOW - 14 * DAY;
    for (id, started) in [(&asker, asked), (&later, asked + DAY)] {
        sql(
            &db,
            "UPDATE mission_runs SET started=?2 WHERE id=?1",
            &[id.as_str().into(), started.into()],
        );
    }
    let question = NewQuestion {
        key: "a".into(),
        question: "Deploy version 3 to production?".into(),
        choices: Vec::new(),
        expires: None,
    };
    let mut content = question.content("site");
    content.refs.session = Some(asker.clone());
    let key = format!("session/{asker}/ask/a");
    db.open_notification(by_vapor(HOST, asked + 60), "ntf_1", &key, content)
        .unwrap()
        .unwrap();
    let given = Given {
        action: "reply".into(),
        value: None,
        text: Some("Yes, deploy it.".into()),
    };
    let answer = Step::Answer { given, seen: None };
    db.notification_step(by_vapor(HOST, asked + 120), "ntf_1", &answer)
        .unwrap()
        .unwrap();
    moved(&db);
    // A row changed exactly at the first import is still history on restart.
    sql(
        &db,
        "UPDATE notifications SET changed=?1 WHERE id='ntf_1'",
        &[(NOW * 1000).into()],
    );
    db.move_old_missions(HOST, None, NOW + DAY).unwrap();

    let unread: Vec<String> = db
        .managed_mission("site")
        .unwrap()
        .unwrap()
        .unread
        .into_iter()
        .map(|entry| entry.text)
        .collect();
    assert!(
        unread.is_empty(),
        "the manager reads this as a new answer: {unread:?}"
    );
}

// The item stays as it is, so a `vapor ask` that waits for it gets its answer.
#[test]
fn a_mission_that_waits_for_an_item_goes_on_with_it() {
    let db = before();
    for (n, id) in ["ntf_1", "ntf_2", "ntf_3"].iter().enumerate() {
        let name = format!("wait{}", n + 1);
        let key = format!("{NEEDS_YOU}{id}.1800000000000");
        let wake = json!({"kind": "event", "key": key});
        mission(&db, &name, "active", "Ask first.", wake);
        let new = NewQuestion {
            key: "a".into(),
            question: "Which one?".into(),
            choices: Vec::new(),
            expires: None,
        };
        let key = format!("session/s{n}/ask/a");
        db.open_notification(by_vapor(HOST, NOW), id, &key, new.content(&name))
            .unwrap()
            .unwrap();
    }
    let step = |id, step| {
        db.notification_step(by_vapor(HOST, NOW), id, &step)
            .unwrap()
            .unwrap()
    };
    let given = Given {
        action: "reply".into(),
        value: None,
        text: Some("The second.".into()),
    };
    step("ntf_2", Step::Answer { given, seen: None });
    step("ntf_3", Step::Resolve(Reason::Withdrawn));
    moved(&db);

    assert_eq!(get(&db, "wait1").mission.check_at, Some(NOW + DAY));
    let two = db.managed_mission("wait2").unwrap().unwrap();
    assert_eq!(two.mission.check_at, Some(NOW));
    assert_eq!(two.unread[0].text, "Which one?\n\nAnswer: The second.");
    let three = get(&db, "wait3").mission;
    assert_eq!((three.status, three.check_at), (Status::Paused, None));
    let ids: Vec<_> = open_items(&db).into_iter().map(|i| i.id).collect();
    assert!(ids.contains(&"ntf_1".into()), "{ids:?}");
}

fn forum_reports(id: &str, result: &str) -> VaporStore {
    let db = before();
    mission(&db, id, "active", "Write the news.", daily());
    pass(&db, id, 1, Some(result));
    for (id, title) in [("thr-1-a", "News of\nthe day"), ("thr-2-b", "Other")] {
        sql(
            &db,
            "INSERT INTO plugin_forum__threads(id,project,title,status,created_by,hlc,
                                               created_at_secs,updated_at_secs)
             VALUES(?1,'books',?2,'open','a','',1,1)",
            &[id.into(), title.into()],
        );
        for n in [1_u64, 2] {
            sql(
                &db,
                "INSERT INTO plugin_forum__posts(id,thread_id,project,author,body,hlc,
                                                 created_at_secs)
                 VALUES(?1,?2,'books','Claude',?3,'',?4)",
                &[
                    format!("p-{id}-{n}").into(),
                    id.into(),
                    format!("Page {n}").into(),
                    n.into(),
                ],
            );
        }
    }
    db
}

#[test]
fn what_a_mission_wrote_in_forum_becomes_a_file_that_its_log_begins_with() {
    let dir = TestDir::new("vapor-old-missions");
    // An ID never leads out of the folder.
    let id = "../news";
    let db = forum_reports(id, "Posted to thr-1-a.");
    db.move_old_missions(HOST, Some(&dir), NOW).unwrap();

    let file = dir.join("news/thr-1-a.md");
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(
        text,
        "# News of the day\n\
         \n---\n\n**Claude**, 1970-01-01T00:00:01.000Z\n\nPage 1\n\
         \n---\n\n**Claude**, 1970-01-01T00:00:02.000Z\n\nPage 2\n"
    );
    let first = &get(&db, id).log[0];
    assert_eq!(
        first.text,
        format!(
            "What it wrote in Vapor Forum: [News of the day]({})",
            file.display()
        )
    );
    assert!(!dir.join("news/thr-2-b.md").exists());
}

#[test]
fn recovered_reports_follow_the_failure_log_even_when_thread_ids_sort_differently() {
    let dir = TestDir::new("forum-order");
    let db = forum_reports("news", "Posted to thr-2-b, thr-1-a and thr-2-b.");
    let folder = dir.join("news");
    let import = || db.move_old_missions(HOST, Some(&dir), NOW).unwrap();
    std::fs::write(&folder, "Occupied").unwrap();
    import();
    let blocked = get(&db, "news");
    let failures: Vec<_> = blocked
        .log
        .iter()
        .filter(|entry| entry.text.contains("couldn't be saved"))
        .map(|entry| entry.seq)
        .collect();
    assert_eq!(failures.len(), 2);
    std::fs::remove_file(&folder).unwrap();
    import();
    let restored = get(&db, "news");
    let recovered = &restored.log[blocked.log.len()..];
    assert_eq!(recovered.len(), 2);
    for ((entry, seq), file) in recovered
        .iter()
        .zip(failures)
        .zip(["thr-2-b.md", "thr-1-a.md"])
    {
        assert!(entry.text.contains(file));
        assert_eq!(entry.key, Some(format!("forum-recovered/{seq}")));
    }
    import();
    assert_eq!(get(&db, "news"), restored);
}

#[test]
fn a_failed_forum_export_recovers_once_even_if_its_log_write_is_interrupted() {
    let dir = TestDir::new("forum-retry");
    let db = forum_reports("news", "Posted to thr-1-a. See thr-1-a.");
    let folder = dir.join("news");
    let file = folder.join("thr-1-a.md");
    let import = || db.move_old_missions(HOST, Some(&dir), NOW);
    std::fs::write(&folder, "Occupied").unwrap();
    import().unwrap();
    let once = get(&db, "news");
    assert!(once.log[0].text.contains("couldn't be saved"));
    import().unwrap();
    assert_eq!(get(&db, "news"), once);
    std::fs::remove_file(&folder).unwrap();
    moved(&db); // No export folder on this start.
    assert_eq!(get(&db, "news"), once);

    // Neither a different host nor a different mission can supply the pass.
    sql(&db, "UPDATE mission_runs SET host='other'", &[]);
    import().unwrap();
    assert!(!folder.exists());
    sql(&db, "UPDATE mission_runs SET host=?1", &[HOST.into()]);
    mission(&db, "other", "paused", "Other work.", manual());
    sql(&db, "UPDATE mission_runs SET mission_id='other'", &[]);
    import().unwrap();
    assert!(!folder.exists());
    sql(&db, "UPDATE mission_runs SET mission_id='news'", &[]);

    sql(
        &db,
        "CREATE TRIGGER interrupt BEFORE INSERT ON mission_log
              BEGIN SELECT raise(ABORT,'interrupted'); END",
        &[],
    );
    assert!(import().is_err());
    sql(&db, "DROP TRIGGER interrupt", &[]);
    assert_eq!(get(&db, "news"), once);
    let exported = std::fs::read_to_string(&file).unwrap();
    assert!(exported.ends_with("Page 2\n"));
    import().unwrap();
    let restored = get(&db, "news");
    assert_eq!(restored.log.len(), once.log.len() + 1);
    assert!(restored.log.starts_with(&once.log));
    assert!(restored.log.last().unwrap().text.contains("thr-1-a.md"));
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), exported);

    std::fs::write(&file, "My edits").unwrap();
    import().unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "My edits");
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
    std::fs::remove_file(&file).unwrap();
    import().unwrap();
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    assert_eq!(get(&db, "news"), restored);
}

#[test]
fn a_failed_forum_export_logged_by_an_earlier_release_retries_only_the_failed_thread() {
    let dir = TestDir::new("forum-earlier");
    let db = forum_reports("news", "IDs use thr-*. Posted to thr-1-a and thr-2-b.");
    moved(&db);
    // Earlier versions recorded the title and error, without the thread ID.
    sql(&db, "UPDATE mission_log SET seq=seq+100", &[]);
    sql(&db, "UPDATE mission_log SET seq=seq-98", &[]);
    sql(&db, "UPDATE missions SET read_to=read_to+2", &[]);
    sql(&db, "INSERT INTO mission_log(mission_id,seq,at,author,kind,text) VALUES
        ('news',1,1,'vapor','note','What it wrote in Vapor Forum, News of the day, couldn''t be saved: Permission denied'),
        ('news',2,1,'vapor','note','What it wrote in Vapor Forum: [News of the day](reports/news/thr-2-b.md)')", &[]);
    // The threads had the same title. The one that failed was renamed,
    // and the person removed the other report.
    sql(
        &db,
        "UPDATE plugin_forum__threads SET title=CASE id WHEN 'thr-1-a' THEN 'Revised'
            ELSE 'News of the day' END",
        &[],
    );
    let restore = || db.move_old_missions(HOST, Some(&dir), NOW).unwrap();
    restore();
    let file = dir.join("news/thr-1-a.md");
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .ends_with("Page 2\n")
    );
    assert!(!dir.join("news/thr-2-b.md").exists());
    let once = get(&db, "news");
    assert_eq!(
        once.log
            .iter()
            .filter(|e| e.text.contains("thr-1-a.md"))
            .count(),
        1
    );
    std::fs::remove_file(file).unwrap();
    restore();
    assert_eq!(std::fs::read_dir(dir.join("news")).unwrap().count(), 0);
    assert_eq!(get(&db, "news"), once);
}

#[test]
fn a_failed_forum_export_after_rollback_keeps_the_edited_report() {
    let dir = TestDir::new("forum-retry-rollback");
    let db = forum_reports("news", "Posted to thr-1-a.");
    let import = || db.move_old_missions(HOST, Some(&dir), NOW).unwrap();
    import();
    let original = dir.join("news/thr-1-a.md");
    std::fs::write(&original, "Edited").unwrap();

    pass(&db, "news", 2, Some("Updated thr-1-a."));
    sql(
        &db,
        "UPDATE mission_records SET data=json_set(data,'$.mission.revision',7)",
        &[],
    );
    sql(&db, "UPDATE plugin_forum__posts SET body='Revised'", &[]);
    let blocked = dir.join("occupied");
    std::fs::write(&blocked, "Busy").unwrap();
    db.move_old_missions(HOST, Some(&blocked), NOW).unwrap();
    let failed = get(&db, "news");
    assert!(failed.log.iter().any(|e| e.text.contains("couldn't be saved")));
    import();
    import();
    assert_eq!(std::fs::read_to_string(original).unwrap(), "Edited");
    let retry = dir.join("news/thr-1-a.2.md");
    assert!(std::fs::read_to_string(retry).unwrap().ends_with("Revised\n"));
    assert_eq!(std::fs::read_dir(dir.join("news")).unwrap().count(), 2);
    let restored = get(&db, "news");
    assert!(restored.log.starts_with(&failed.log));
    assert_eq!(restored.log.len(), failed.log.len() + 1);
}

#[test]
fn a_keyed_export_failure_does_not_hide_an_older_failure_after_rollback() {
    let dir = TestDir::new("forum-mixed");
    let db = forum_reports("news", "Posted to thr-1-a.");
    let folder = dir.join("news");
    let import = || db.move_old_missions(HOST, Some(&dir), NOW).unwrap();
    std::fs::write(&folder, "Occupied").unwrap();
    import();
    // An earlier importer recorded the failure without a request ID.
    sql(&db, "UPDATE mission_log SET request_id=NULL", &[]);
    pass(&db, "news", 2, Some("Posted to thr-2-b."));
    sql(
        &db,
        "UPDATE mission_records SET data=json_set(data,'$.mission.revision',7)",
        &[],
    );
    import();
    let blocked = get(&db, "news");
    assert_eq!(
        blocked
            .log
            .iter()
            .filter(|e| e.text.contains("couldn't be saved"))
            .count(),
        2
    );
    std::fs::remove_file(&folder).unwrap();
    import();
    let restored = get(&db, "news");
    for thread in ["thr-1-a", "thr-2-b"] {
        let file = folder.join(format!("{thread}.md"));
        assert!(std::fs::read_to_string(file).unwrap().ends_with("Page 2\n"));
    }
    assert!(restored.log.starts_with(&blocked.log));
    assert_eq!(restored.log.len(), blocked.log.len() + 2);
    import();
    assert_eq!(get(&db, "news"), restored);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2);
}

#[test]
fn an_import_without_report_notes_cannot_hide_a_pending_export() {
    let dir = TestDir::new("forum-repeat");
    let db = forum_reports("news", "Posted to thr-1-a.");
    let folder = dir.join("news");
    let import = || db.move_old_missions(HOST, Some(&dir), NOW).unwrap();
    std::fs::write(&folder, "Occupied").unwrap();
    import();

    // A rollback adds a title-only failure for a different thread.
    pass(&db, "news", 2, Some("Posted to thr-2-b."));
    let failed = report_note(
        "What it wrote in Vapor Forum, News, couldn't be saved: Busy".into(),
        None,
    );
    db.write_missions(|conn| move_later_results(conn, "news", &[failed], NOW))
        .unwrap();
    let blocked = get(&db, "news");

    // Both exports are pending, so a later pass naming A adds only its result.
    pass(&db, "news", 3, Some("Updated thr-1-a."));
    sql(
        &db,
        "UPDATE mission_records SET data=json_set(data,'$.mission.revision',9)",
        &[],
    );
    import();
    let again = get(&db, "news");
    assert!(again.log.starts_with(&blocked.log));
    let added = &again.log[blocked.log.len()..];
    assert!(added.iter().any(|e| e.text == "Updated thr-1-a."));
    assert!(!added.iter().any(|e| e.text.contains("Vapor Forum")));
    std::fs::remove_file(&folder).unwrap();
    import();
    for thread in ["thr-1-a", "thr-2-b"] {
        let file = folder.join(format!("{thread}.md"));
        assert!(file.exists(), "missing {thread}");
        assert!(std::fs::read_to_string(file).unwrap().ends_with("Page 2\n"));
    }
    let restored = get(&db, "news");
    assert!(restored.log.starts_with(&again.log));
    assert_eq!(restored.log.len(), again.log.len() + 2);
    import();
    assert_eq!(get(&db, "news"), restored);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2);
}

#[test]
fn a_newer_forum_export_during_rollback_closes_all_failures_for_its_thread() {
    for keyed in [true, false] {
        let dir = TestDir::new("forum-downgrade");
        let db = forum_reports("news", "Posted to thr-1-a and thr-2-b.");
        let folder = dir.join("news");
        let import = || db.move_old_missions(HOST, Some(&dir), NOW).unwrap();
        std::fs::write(&folder, "Occupied").unwrap();
        import();
        std::fs::remove_file(&folder).unwrap();
        if !keyed {
            sql(&db, "UPDATE mission_log SET request_id=NULL", &[]);
        }

        // An older importer failed again on both, then saved only the first.
        let older = |n, result, notes: &[NewEntry]| {
            pass(&db, "news", n, Some(result));
            db.write_missions(|conn| move_later_results(conn, "news", notes, NOW))
                .unwrap();
        };
        let failed = report_note(
            "What it wrote in Vapor Forum, News, couldn't be saved: Busy".into(),
            None,
        );
        older(2, "Both thr-1-a and thr-2-b.", &[failed.clone(), failed]);
        let saved = report_note(
            "What it wrote in Vapor Forum: [News](reports/news/thr-1-a.2.md)".into(),
            None,
        );
        older(3, "Updated thr-1-a.", &[saved]);
        let before = get(&db, "news");

        // The first report was edited and its newer copy was removed.
        std::fs::create_dir(&folder).unwrap();
        let edited = folder.join("thr-1-a.md");
        std::fs::write(&edited, "Edited").unwrap();
        import();
        assert_eq!(std::fs::read_to_string(edited).unwrap(), "Edited");
        assert!(!folder.join("thr-1-a.2.md").exists());
        let after = get(&db, "news");
        assert_eq!(after.log.len(), before.log.len() + 1);
        assert!(after.log.last().unwrap().text.contains("thr-2-b.md"));
        let last_failure = before
            .log
            .iter()
            .rev()
            .find(|e| e.text.contains("couldn't be saved"))
            .unwrap();
        assert_eq!(
            after.log.last().unwrap().key,
            Some(format!("forum-recovered/{}", last_failure.seq))
        );
        std::fs::remove_file(folder.join("thr-2-b.md")).unwrap();
        import();
        assert_eq!(get(&db, "news"), after);
        assert_eq!(std::fs::read_dir(folder).unwrap().count(), 1);
    }
}

#[test]
fn doing_it_again_changes_nothing() {
    let dir = TestDir::new("vapor-old-database");
    let path = dir.join("vapor.db");
    let db = old_tables(VaporStore::open(&path, HOST).unwrap());
    let wake = json!({"kind": "question", "question_id": "q-1"});
    mission(&db, "db", "active", "Choose a database.", wake);
    mission(&db, "parked", "active", "Tidy up.", manual());
    mission(&db, "paused", "paused", "Improve the docs.", daily());
    mission(&db, "ended", "ended", "Build the site.", manual());
    let asker = pass(&db, "db", 1, Some("Asked."));
    forum_question(&db, "q-1", "owner", &asker, None);
    sql(
        &db,
        "UPDATE mission_records SET waiting_question='q-1',affordable_at=0 WHERE id='db'",
        &[],
    );
    // A database from before 0.8 doesn't have the new tables.
    sql(&db, "DROP TABLE mission_log", &[]);
    sql(&db, "DROP TABLE missions", &[]);
    sql(&db, "DROP INDEX core_tasks_mission", &[]);
    drop(db);

    let old_rows = |db: &VaporStore| {
        db.read_missions(|conn| {
            conn.query(
                "SELECT CASE WHEN json_extract(data,'$.mission.status')='active'
                    THEN json_set(data,'$.mission.status','paused') ELSE data END FROM mission_records
                 UNION ALL SELECT id||checkpoint FROM mission_runs
                 UNION ALL SELECT id||question FROM plugin_forum__questions ORDER BY 1",
                &[],
            )
        })
        .unwrap()
        .iter()
        .map(|row| row.get_string(0))
        .collect::<Vec<_>>()
    };
    let db = VaporStore::open(&path, HOST).unwrap();
    let expected = old_rows(&db);
    moved(&db);
    assert_eq!(old_rows(&db), expected);
    assert!(db.read_missions(|conn| conn.query(
        "SELECT id FROM mission_records WHERE waiting_question IS NOT NULL OR affordable_at IS NOT NULL", &[]
    )).unwrap().is_empty());
    let once = (db.list_missions(None, 50).unwrap(), open_items(&db));
    assert_eq!((once.0.len(), once.1.len()), (4, 2));
    drop(db);

    let db = VaporStore::open(&path, HOST).unwrap();
    db.move_old_missions(HOST, None, NOW + DAY).unwrap();
    assert_eq!((db.list_missions(None, 50).unwrap(), open_items(&db)), once);
    assert_eq!(old_rows(&db), expected);
}

#[test]
fn rollback_cannot_restart_a_mission_after_pause_or_archive() {
    let db = before();
    mission(&db, "news", "active", "Write the news.", daily());
    let schedule = || {
        sql(
            &db,
            "UPDATE mission_records SET data=json_set(data,'$.mission.status','active',
            '$.mission.balance_microfuel',7200), due=?1, affordable_at=0 WHERE id='news'",
            &[MORNING.into()],
        )
    };
    let legacy = || {
        db.read_missions(|conn| {
            conn.query(
        "SELECT data,due,affordable_at,waiting_question FROM mission_records WHERE id='news'", &[]
    )
        })
        .unwrap()
        .remove(0)
    };
    schedule();
    let mut paused: Value = legacy().json(0).unwrap();
    paused["mission"]["status"] = json!("paused");
    moved(&db);
    assert_eq!(get(&db, "news").mission.check_at, Some(MORNING));
    for act in [MissionAct::Pause, MissionAct::Archive] {
        db.set_mission(HOST, "news", act, NOW).unwrap();
        let row = legacy();
        assert_eq!(row.json::<Value>(0).unwrap(), paused);
        assert_eq!(&row.0[1..], &[SqlVal::Null, SqlVal::Null, SqlVal::Null]);

        // The person resumes it on 0.7, then updates again. Nothing is copied twice.
        let current = get(&db, "news");
        schedule();
        moved(&db);
        assert_eq!(get(&db, "news"), current);
        assert_eq!(legacy(), row);
    }
}

#[test]
fn rollback_refunds_only_passes_that_never_claimed_a_launch() {
    let db = before();
    db.write_missions(|conn| conn.exec_batch(
        "CREATE TABLE mission_fuel_anchors(mission TEXT);
         CREATE TABLE mission_fuel_entries(mission TEXT,at_secs INTEGER,event TEXT,run_id TEXT UNIQUE);
         CREATE TABLE mission_capacity_holds(run_id TEXT);
         INSERT INTO mission_fuel_anchors VALUES('waiting');
         INSERT INTO mission_capacity_holds VALUES('waiting-pass'),('running-pass');"
    )).unwrap();
    for id in ["waiting", "running"] {
        mission(&db, id, "active", "Write the news.", daily());
        sql(&db,
            "INSERT INTO mission_runs(id,host,mission_id,reserve,started,brief_generation,admission,launch_claimed)
             SELECT id||'-pass',host,id,3600,?1,2,json_extract(data,'$.mission'),id='running'
             FROM mission_records WHERE id=?2",
            &[NOW.into(), id.into()]);
        sql(
            &db,
            "UPDATE mission_records SET data=json_set(data,'$.mission.active_run_id',id||'-pass',
             '$.refundable_balance',json_array(3700,12)) WHERE id=?1",
            &[id.into()],
        );
    }
    moved(&db);
    let pass = |id: &str| {
        db.read_missions(|conn| {
            conn.query(
                "SELECT data,launch_claimed,settled,actual FROM mission_records m
         JOIN mission_runs r ON m.id=r.mission_id WHERE m.id=?1",
                &[id.into()],
            )
        })
        .unwrap()
        .remove(0)
    };
    let waiting = pass("waiting");
    let ledger = waiting.json::<Value>(0).unwrap();
    assert_eq!(ledger["mission"]["status"], "paused");
    assert!(ledger["mission"]["active_run_id"].is_null());
    assert_eq!(ledger["mission"]["pending_wake"], true);
    assert_eq!(ledger["mission"]["brief"]["wake"], daily());
    assert_eq!(ledger["mission"]["balance_microfuel"], 3700);
    assert_eq!(ledger["remainder"], 12);
    assert_eq!(
        &waiting.0[1..],
        &[SqlVal::Int(0), SqlVal::Int(1), SqlVal::Int(0)]
    );
    let running = pass("running");
    let ledger = running.json::<Value>(0).unwrap();
    assert_eq!(ledger["mission"]["status"], "paused");
    assert_eq!(ledger["mission"]["active_run_id"], "running-pass");
    assert_eq!(
        &running.0[1..],
        &[SqlVal::Int(1), SqlVal::Int(0), SqlVal::Null]
    );
    moved(&db);
    assert_eq!(pass("waiting"), waiting);
    assert_eq!(pass("running"), running);
    let holds = db
        .read_missions(|conn| conn.query("SELECT run_id FROM mission_capacity_holds", &[]))
        .unwrap();
    assert_eq!(holds.len(), 1);
    assert_eq!(holds[0].text(0), "running-pass");
    let entries = db
        .read_missions(|conn| conn.query("SELECT run_id,event FROM mission_fuel_entries", &[]))
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].text(0), "waiting-pass");
    assert_eq!(
        entries[0].json::<Value>(1).unwrap(),
        json!({"Finish": 3600})
    );
}

#[test]
fn a_failed_pause_rolls_back_the_whole_move() {
    let db = before();
    mission(&db, "news", "active", "Write the news.", daily());
    db.mission_import_warning(HOST, NOW).unwrap();
    let warning = db.needs_you().unwrap().pop().unwrap();
    sql(
        &db,
        "CREATE TRIGGER refuse_pause BEFORE UPDATE OF data ON mission_records
              BEGIN SELECT raise(ABORT,'interrupted'); END",
        &[],
    );
    assert!(db.move_old_missions(HOST, None, NOW).is_err());
    assert!(db.mission_records().unwrap().is_empty());
    assert_eq!(db.needs_you().unwrap()[0].id, warning.id);
    sql(&db, "DROP TRIGGER refuse_pause", &[]);
    moved(&db);
    assert_eq!(get(&db, "news").mission.status, Status::Active);
    assert!(!db.needs_you().unwrap().iter().any(|n| n.id == warning.id));
}

#[test]
fn one_that_cannot_be_read_stays_behind_alone() {
    let db = before();
    mission(&db, "good", "active", "Write the news.", daily());
    forum_question(&db, "q-1", "owner", "somebody", None);
    let sent = "INSERT INTO mission_records(id,host,project,data) VALUES(?1,?2,'books',?3)";
    for (id, data) in [("bad", "{}"), ("worse", "oops")] {
        sql(&db, sent, &[id.into(), HOST.into(), data.into()]);
    }
    mission(&db, "elsewhere", "active", "Not here.", daily());
    sql(
        &db,
        "UPDATE mission_records SET host='other' WHERE id='elsewhere'",
        &[],
    );
    let unread = db.move_old_missions(HOST, None, NOW).unwrap();
    assert_eq!(unread.len(), 2);
    assert!(unread[0].starts_with("The Mission bad can't be read: "));
    let ids: Vec<_> = db.mission_records().unwrap();
    assert_eq!(
        ids.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["good"]
    );
    // Only the other host takes over its own mission.
    db.move_old_missions("other", None, NOW).unwrap();
    assert_eq!(get(&db, "elsewhere").mission.status, Status::Active);
}

#[test]
fn a_new_database_has_nothing_to_bring_over() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    moved(&db);
    assert!(db.list_missions(None, 50).unwrap().is_empty());
    assert!(
        !db.read_missions(|conn| keeps_questions(conn, "news"))
            .unwrap()
    );
}
