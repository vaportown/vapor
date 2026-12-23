// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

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

fn moved(db: &VaporStore) {
    let unread = db.move_old_missions(HOST, None, NOW).unwrap();
    assert!(unread.is_empty(), "{unread:?}");
}

fn get(db: &VaporStore, id: &str) -> Listed {
    db.list_missions(Some(id), 50).unwrap().pop().unwrap()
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
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let later = json!({"kind": "at", "at_secs": MORNING});
    let event = json!({"kind": "event", "key": "released"});
    mission(&db, "daily", "active", "Write the news.", daily());
    mission(&db, "once", "active", "Look once.", later);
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
fn past_results_come_over_as_read() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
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
                "Entries above were written for the old version."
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
    let db = VaporStore::open_in_memory(HOST).unwrap();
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
fn an_answer_that_no_pass_has_seen_comes_over_unread() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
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

// The item stays as it is, so a `vapor ask` that waits for it gets its answer.
#[test]
fn a_mission_that_waits_for_an_item_goes_on_with_it() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    for (n, id) in ["ntf_1", "ntf_2", "ntf_3"].iter().enumerate() {
        let name = format!("wait{}", n + 1);
        let key = format!("{NEEDS_YOU}{id}.1800000000000");
        let wake = json!({"kind": "event", "key": key});
        mission(&db, &name, "active", "Ask first.", wake);
        let new = NewQuestion {
            key: "a".into(),
            question: "Which one?".into(),
            choices: Vec::new(),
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

#[test]
fn what_a_mission_wrote_in_forum_becomes_a_file_that_its_log_begins_with() {
    let dir = TestDir::new("vapor-old-missions");
    let db = VaporStore::open_in_memory(HOST).unwrap();
    mission(&db, "news", "active", "Write the news.", daily());
    pass(&db, "news", 1, Some("Posted to t-1-a."));
    for (id, title) in [("t-1-a", "News of\nthe day"), ("t-2-b", "Other")] {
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
    db.move_old_missions(HOST, Some(&dir), NOW).unwrap();

    let file = dir.join("news/t-1-a.md");
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(
        text,
        "# News of the day\n\
         \n---\n\n**Claude**, 1970-01-01T00:00:01.000Z\n\nPage 1\n\
         \n---\n\n**Claude**, 1970-01-01T00:00:02.000Z\n\nPage 2\n"
    );
    let first = &get(&db, "news").log[0];
    assert_eq!(
        first.text,
        format!(
            "What it wrote in Vapor Forum: [News of the day]({})",
            file.display()
        )
    );
    assert!(!dir.join("news/t-2-b.md").exists());
}

#[test]
fn doing_it_again_changes_nothing() {
    let dir = TestDir::new("vapor-old-database");
    let path = dir.join("vapor.db");
    let db = VaporStore::open(&path, HOST).unwrap();
    let wake = json!({"kind": "question", "question_id": "q-1"});
    mission(&db, "db", "active", "Choose a database.", wake);
    mission(&db, "parked", "active", "Tidy up.", manual());
    mission(&db, "paused", "paused", "Improve the docs.", daily());
    mission(&db, "ended", "ended", "Build the site.", manual());
    let asker = pass(&db, "db", 1, Some("Asked."));
    forum_question(&db, "q-1", "owner", &asker, None);
    // A database from before 0.8 doesn't have the new tables.
    sql(&db, "DROP TABLE mission_log", &[]);
    sql(&db, "DROP TABLE missions", &[]);
    sql(&db, "DROP INDEX core_tasks_mission", &[]);
    drop(db);

    let old_rows = |db: &VaporStore| {
        db.read_missions(|conn| {
            conn.query(
                "SELECT data FROM mission_records UNION ALL SELECT id||checkpoint FROM mission_runs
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
    let before = old_rows(&db);
    assert_eq!(before.len(), 6);
    moved(&db);
    let once = (db.list_missions(None, 50).unwrap(), open_items(&db));
    assert_eq!((once.0.len(), once.1.len()), (4, 2));
    drop(db);

    let db = VaporStore::open(&path, HOST).unwrap();
    db.move_old_missions(HOST, None, NOW + DAY).unwrap();
    assert_eq!((db.list_missions(None, 50).unwrap(), open_items(&db)), once);
    assert_eq!(old_rows(&db), before, "the old rows stay as they were");
}

#[test]
fn one_that_cannot_be_read_stays_behind_alone() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    mission(&db, "good", "active", "Write the news.", daily());
    let sent = "INSERT INTO mission_records(id,host,project,data) VALUES(?1,?2,'books',?3)";
    sql(&db, sent, &["bad".into(), HOST.into(), "{}".into()]);
    mission(&db, "elsewhere", "active", "Not here.", daily());
    sql(
        &db,
        "UPDATE mission_records SET host='other' WHERE id='elsewhere'",
        &[],
    );
    let unread = db.move_old_missions(HOST, None, NOW).unwrap();
    assert_eq!(unread.len(), 1);
    assert!(unread[0].starts_with("The Mission bad can't be read: "));
    let ids: Vec<_> = db.mission_records().unwrap();
    assert_eq!(
        ids.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["good"]
    );
}

/// The rows above are made by hand. This proves that 0.7 reads and writes the same ones.
#[test]
fn the_made_up_rows_are_what_the_old_version_wrote() {
    use vapor_proto::missions::{Mission, MissionCheckpoint};
    let db = VaporStore::open_in_memory(HOST).unwrap();
    for (n, wake) in [
        daily(),
        manual(),
        json!({"kind": "at", "at_secs": MORNING}),
        json!({"kind": "question", "question_id": "q-1"}),
        json!({"kind": "event", "key": format!("{NEEDS_YOU}ntf_1.18")}),
    ]
    .into_iter()
    .enumerate()
    {
        for status in ["active", "paused", "ended"] {
            mission(&db, &format!("{status}{n}"), status, "Write.", wake.clone());
        }
    }
    pass(&db, "active0", 1, Some("Done."));
    let rows = |text| db.read_missions(|conn| conn.query(text, &[])).unwrap();
    for row in rows("SELECT data FROM mission_records") {
        let made: Value = row.json(0).unwrap();
        let old: crate::missions::Ledger = row.json(0).unwrap();
        assert_eq!(serde_json::to_value(&old).unwrap(), made);
        let _: Mission = serde_json::from_value(made["mission"].clone()).unwrap();
    }
    for row in rows("SELECT checkpoint FROM mission_runs") {
        let made: Value = row.json(0).unwrap();
        let old: MissionCheckpoint = row.json(0).unwrap();
        assert_eq!(serde_json::to_value(&old).unwrap(), made);
    }
}
