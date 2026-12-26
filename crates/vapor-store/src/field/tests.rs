// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use std::slice::from_ref;
use vapor_proto::field::Kind::*;

fn draft(kind: Kind, text: &str) -> Draft {
    Draft {
        kind,
        topic: "parser.retries".into(),
        text: text.into(),
        file: Some("src/parser.rs".into()),
        source: None,
        replaces: None,
    }
}

// [field.project]
#[test]
fn a_correction_names_the_current_decision_and_preserves_the_previous_answer() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let add = |author, draft: &Draft, at| db.field_write("app", author, draft, || at);
    let mut old = draft(Decision, "Try twice");
    let source = format!("ch-{}", "a".repeat(32));
    old.source = Some(source.clone());
    let first = add(None, &old, 20).unwrap();
    assert!(add(None, &draft(Decision, "Try once"), 30).is_err());
    let mut next = draft(Decision, "Try four times");
    next.replaces = Some(first.id);
    assert!(add(Some("session"), &next, 30).is_err());
    assert!(db.field_write("other", None, &next, || 30).is_err());
    let second = add(None, &next, 30).unwrap();
    assert!(add(None, &next, 31).is_err());
    let query = |q| db.field_read("app", &q, 40).unwrap().entries;
    let pins = |until, history| {
        db.field_read(
            "app",
            &Query {
                topic: Some(old.topic.clone()),
                chapters: true,
                until,
                history,
                ..Query::default()
            },
            40,
        )
        .unwrap()
        .sources
    };
    assert!(pins(None, false).is_empty());
    assert!(pins(Some(30), false).contains(&source));
    assert!(pins(None, true).contains(&source));
    assert_eq!(query(Query::default()), from_ref(&second));
    let mut q = Query {
        words: "twice".into(),
        ..Query::default()
    };
    assert!(query(q.clone()).is_empty());
    q.until = Some(30);
    assert_eq!(query(q), from_ref(&first));
    let all = query(Query {
        history: true,
        ..Query::default()
    });
    assert_eq!(all[0], second);
    assert_eq!(all[1].id, first.id);
    assert_eq!(all[1].ended, Some(30));
}

// [field.project]
#[test]
fn two_sessions_cannot_take_the_same_file_or_close_a_later_claim() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let work = draft(Work, "Change retry limit");
    let claim = |worker, at| db.field_write("app", Some(worker), &work, || at);
    let first = claim("a", 10).unwrap();
    let mut other = draft(Work, "Update the docs");
    other.topic = "docs".into();
    assert!(db.field_write("app", Some("b"), &other, || 11).is_err());
    assert!(db.field_done("app", Some("b"), first.id, || 12).is_err());
    assert!(claim("b", 3609).is_err());
    let second = claim("b", 3610).unwrap();
    assert!(db.field_done("app", Some("a"), first.id, || 3611).is_err());
    assert_eq!(
        db.field_read("app", &Query::default(), 3611)
            .unwrap()
            .entries,
        from_ref(&second)
    );
    db.field_done("app", Some("b"), second.id, || 3612).unwrap();
    assert!(claim("a", 3612).is_ok());
}

// [field.project]
#[test]
fn a_source_finds_both_uses_after_a_lost_reply_and_never_the_other_project() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let mut note = draft(Note, "Wait the requested number of seconds.");
    let source = "https://example.org/spec#retry";
    note.source = Some(source.into());
    let first = db.field_write("app", Some("a"), &note, || 10).unwrap();
    let again = db.field_write("app", Some("a"), &note, || 11).unwrap();
    assert_eq!(first, again);
    db.field_write("other", Some("a"), &note, || 12).unwrap();
    note.file = Some("src/upload.rs".into());
    note.topic = "uploads".into();
    note.text = "Pause before sending the next batch.".into();
    let second = db.field_write("app", Some("b"), &note, || 13).unwrap();

    let mut q = Query {
        source: Some(source.into()),
        ..Query::default()
    };
    let read = |q: &Query| db.field_read("app", q, 40).unwrap().entries;
    assert_eq!(read(&q), [second.clone(), first.clone()]);
    q.session = Some("a".into());
    assert_eq!(read(&q), from_ref(&first));
    q.since = 11;
    assert!(read(&q).is_empty());
    q.session = None;
    assert_eq!(read(&q), [second]);
    q.source = Some("https://example.org/spec#other".into());
    assert!(read(&q).is_empty());
}

#[test]
fn a_failure_after_retiring_a_decision_rolls_the_change_back() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let mut draft = draft(Decision, "Stop after three attempts.");
    let saved = db.field_write("app", None, &draft, || 10).unwrap();
    db.lock()
        .conn
        .exec_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON field_entries
        BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
        .unwrap();
    draft.replaces = Some(saved.id);
    draft.text = "Retry once.".into();
    assert!(db.field_write("app", None, &draft, || 11).is_err());
    assert_eq!(
        db.field_read("app", &Query::default(), 12).unwrap().entries,
        [saved]
    );
}

#[test]
fn a_filter_applies_before_the_page_break_even_for_same_second_writes() {
    let db = VaporStore::open_in_memory("host").unwrap();
    for i in 0..=PAGE {
        let draft = draft(Note, &format!("Pass {i}."));
        db.field_write("app", Some("one"), &draft, || 12).unwrap();
    }
    let mut q = Query {
        words: "pass".into(),
        ..Query::default()
    };
    let first = db.field_read("app", &q, 12).unwrap();
    assert!(first.more);
    assert_eq!(first.entries.len(), PAGE);
    q.page = 1;
    let last = db.field_read("app", &q, 12).unwrap();
    assert!(!last.more);
    assert_eq!(last.entries[0].draft.text, "Pass 0.");
    q.page = 0;
    q.words = "pass 0".into();
    assert_eq!(db.field_read("app", &q, 12).unwrap().entries, last.entries);
}

proptest::proptest! {
    #[test]
    fn a_path_never_changes_its_meaning_by_cleaning_components(path in ".{0,600}") {
        let mut note = draft(Note, "Tested");
        note.file = Some(path.clone());
        if note.check().is_ok() {
            let file = std::path::Path::new(&path);
            proptest::prop_assert!(file.is_relative());
            proptest::prop_assert!(file.components().all(|c| matches!(c, std::path::Component::Normal(_))));
            let normalized = file.components().collect::<std::path::PathBuf>();
            proptest::prop_assert_eq!(normalized.to_str(), Some(path.as_str()));
        }
    }
}
