// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::sqlite_ffi::QUERY_STEPS;

// [field.project] Current reads keep the historical ordering, including a
// page spanning all three kinds. The explicit cutoff uses the general path.
#[test]
fn current_results_match_the_same_instant_in_history() {
    let db = VaporStore::open_in_memory("host").unwrap();
    db.lock()
        .conn
        .exec_batch(
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<200)
         INSERT INTO field_entries(project,at,kind,topic,body,file,expires,ended)
         SELECT CASE WHEN i%7=0 THEN 'elsewhere' ELSE 'app' END, i,
             CASE i%4 WHEN 0 THEN 'work' WHEN 1 THEN 'decision' ELSE 'note' END,
             CASE i%4 WHEN 1 THEN 'd.'||i ELSE 'topic.'||(i%3) END,
             'Check.',CASE i%4 WHEN 0 THEN 'worker.'||i ELSE 'file.'||(i%5) END,
             CASE WHEN i%4=0 THEN i+100 END,
             CASE WHEN i%4<2 AND i%3=0 THEN i+1 END FROM n;",
        )
        .unwrap();
    for (file, topic) in [
        (None, None),
        (Some("file.1"), None),
        (Some("worker.172"), None),
        (None, Some("topic.1")),
        (None, Some("d.5")),
        (Some("file.1"), Some("topic.2")),
    ] {
        for kind in [
            None,
            Some(Kind::Work),
            Some(Kind::Decision),
            Some(Kind::Note),
        ] {
            for page in 0..5 {
                let mut q = Query {
                    file: file.map(str::to_owned),
                    topic: topic.map(str::to_owned),
                    kind,
                    page,
                    since: 3,
                    ..Default::default()
                };
                let first = db.field_read("app", &q, 220).unwrap();
                q.until = Some(221);
                let historical = db.field_read("app", &q, 220).unwrap();
                assert_eq!(
                    (first.entries, first.more),
                    (historical.entries, historical.more),
                    "{q:?}"
                );
            }
        }
    }
}

// [field.project] Count query work instead of timing an idle machine.
#[test]
fn a_current_page_skips_finished_work_and_stops_at_a_page_of_notes() {
    let db = VaporStore::open_in_memory("host").unwrap();
    db.lock()
        .conn
        .exec_batch(
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<1000)
         INSERT INTO field_entries(project,at,kind,topic,body,file,expires,ended)
         SELECT 'app',1,'work','task','Done.','src/a',3601,2 FROM n;
         WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<1000)
         INSERT INTO field_entries(project,at,kind,topic,body,file)
         SELECT 'app',2,'note','task','Check.','src/a' FROM n;",
        )
        .unwrap();
    for q in [
        Query::default(),
        Query::find(String::new(), Some("src/a".into())),
        Query {
            topic: Some("task".into()),
            ..Default::default()
        },
    ] {
        QUERY_STEPS.set(0);
        let page = db.field_read("app", &q, 3).unwrap();
        let steps = QUERY_STEPS.get();
        assert_eq!(page.entries.len(), PAGE);
        assert!(page.more && steps < 4_000, "{q:?} took {steps} VM steps");
    }
}

// [field.project] A literal scan must not monopolize the connection used
// by a polling lead. Both readers see committed changes between snapshots.
#[test]
fn large_scans_use_a_separate_lazy_read_only_connection() {
    let dir = crate::TestDir::new("field-scan");
    let db = VaporStore::open(&dir.join("board.db"), "host").unwrap();
    assert!(db.field_scans.lock().unwrap().is_none());
    let file = Query::find(String::new(), Some("a".into()));
    db.field_read("app", &file, 1).unwrap();
    assert!(db.field_scans.lock().unwrap().is_none());
    let scan = Query::find("needle".into(), None);
    assert!(db.field_read("app", &scan, 1).unwrap().entries.is_empty());
    {
        let scan = db.field_scans.lock().unwrap();
        let conn = scan.as_ref().unwrap();
        assert!(conn.exec_batch("CREATE TABLE unintended(a)").is_err());
        assert!(db.reader.as_ref().unwrap().try_lock().is_ok());
        let entry = vapor_proto::field::Draft {
            topic: "test".into(),
            text: "Needle".into(),
            file: file.file.clone(),
            kind: Kind::Note,
            source: None,
            replaces: None,
        };
        db.field_write("app", Author::Person, &entry, || 2).unwrap();
        assert_eq!(db.field_read("app", &file, 2).unwrap().entries.len(), 1);
    }
    assert_eq!(db.field_read("app", &scan, 2).unwrap().entries.len(), 1);
}

// [field.project] A newly opened scan must not switch a running reader
// to a replacement database while file queries use the original one.
#[test]
fn a_scan_cannot_join_a_replacement_store_at_the_same_path() {
    let dir = crate::TestDir::new("field-replaced");
    let folder = dir.join("active");
    let open = |text: &str| {
        std::fs::create_dir(&folder).unwrap();
        let db = VaporStore::open(&folder.join("board.db"), "host").unwrap();
        let decision = Draft {
            topic: "index".into(),
            text: text.into(),
            file: Some("src/a".into()),
            kind: Kind::Decision,
            source: None,
            replaces: None,
        };
        db.field_write("app", Author::Person, &decision, || 1)
            .unwrap();
        db
    };
    let old = open("Old index.");
    let file = Query::find(String::new(), Some("src/a".into()));
    assert_eq!(old.field_read("app", &file, 2).unwrap().entries.len(), 1);
    std::fs::rename(&folder, dir.join("prior")).unwrap();
    let replacement = open("New index.");
    for scan in [
        Query::find("index".into(), None),
        Query::ask("index".into(), None).unwrap(),
    ] {
        assert!(old.field_read("app", &scan, 2).is_err());
        assert_eq!(
            replacement.field_read("app", &scan, 2).unwrap().entries[0]
                .draft
                .text,
            "New index."
        );
    }
}

// [field.project] Current text search merges by id, not by record kind.
// Thousands of past reservations must not be lowercased on each miss.
#[test]
fn current_text_pages_filter_retired_work_and_keep_the_global_order() {
    let db = VaporStore::open_in_memory("host").unwrap();
    db.lock()
        .conn
        .exec_batch(
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<2000)
         INSERT INTO field_entries(project,at,kind,topic,body,file,expires,ended)
         SELECT 'app',10,'work','old','Check delay.','src/a',3610,11 FROM n;",
        )
        .unwrap();
    QUERY_STEPS.set(0);
    let miss = Query::find("not here".into(), None);
    assert!(db.field_read("app", &miss, 20).unwrap().entries.is_empty());
    assert!(
        QUERY_STEPS.get() < 1000,
        "{} VM steps on a miss",
        QUERY_STEPS.get()
    );
    db.lock()
        .conn
        .exec_batch(
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<93)
         INSERT INTO field_entries(project,at,kind,topic,body,file,expires)
         SELECT 'app',12,CASE i%3 WHEN 0 THEN 'work' WHEN 1 THEN 'note' ELSE 'decision' END,
                'delay.'||i,'Check delay.','src/'||i,CASE WHEN i%3=0 THEN 120 END FROM n;",
        )
        .unwrap();
    for page in 0..5 {
        for kind in [
            None,
            Some(Kind::Note),
            Some(Kind::Decision),
            Some(Kind::Work),
        ] {
            for words in ["delay", "Check", "src/", "absent"] {
                let mut q = Query {
                    page,
                    kind,
                    ..Query::find(words.into(), None)
                };
                let current = db.field_read("app", &q, 20).unwrap();
                q.until = Some(21);
                let old = db.field_read("app", &q, 20).unwrap();
                assert_eq!(
                    (current.entries, current.more),
                    (old.entries, old.more),
                    "{q:?}"
                );
            }
        }
    }
}
