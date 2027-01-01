// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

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

// [field.project] [work.request]
#[test]
fn an_open_request_counts_once_per_topic_and_only_in_its_own_project() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let first = db
        .field_write(
            "app",
            Author::Person,
            &draft(Decision, "Retry slowly."),
            || 10,
        )
        .unwrap();
    assert_eq!(first.id, 1);
    // [field.project] A cursor follows Field entries. Request counts describe
    // the decision rows returned on this page, at the time of the read.
    let status = |after| {
        let action = Action::Status(vapor_proto::field::Status {
            after,
            ..Default::default()
        });
        db.field_action("app", Author::Person, &action, || 10)
            .unwrap()
    };
    let before = status(None);
    assert!(before.request_impact.is_empty());
    db.lock().conn.exec_batch(r#"
        INSERT INTO work_records(origin,start_key,initial_next,owner,open,state) VALUES
          ('s','a','','s',1,'{"project":"app","title":"Private title","dependencies":[{"topic":"parser.retries","number":1}],"checks":[{"id":"parser.retries"}]}'),
          ('s','b','','s',1,'{"project":"app","dependencies":[{"topic":"parser.retries","number":1}]}'),
          ('s','c','','s',1,'{"project":"other","checks":[{"id":"parser.retries"}]}'),
          ('s','parser.retries','','s',1,'{"project":"app","key":"parser.retries","checks":[{"id":"another"}]}'),
          ('s','d','','s',0,'{"project":"app","checks":[{"id":"parser.retries"}]}');
    "#).unwrap();
    let topic = Query {
        topic: Some(first.draft.topic.clone()),
        ..Query::default()
    };
    let file = Query::find(String::new(), first.draft.file.clone());
    let ask = Query::ask("Retry slowly?".into(), None).unwrap();
    let impact = |q: &Query| db.field_read("app", q, 40).unwrap().request_impact;
    let mut expected = RequestImpact {
        topic: first.draft.topic,
        requests: 2,
        stale: 0,
        checks: 1,
    };
    for q in [&topic, &file, &ask] {
        assert_eq!(impact(q), from_ref(&expected));
    }
    let cursor = before.status.unwrap().cursor.unwrap();
    let delta = status(Some(cursor));
    assert!(delta.entries.is_empty() && delta.request_impact.is_empty());
    assert_eq!(status(None).request_impact, from_ref(&expected));
    let mut replacement = draft(Decision, "Wait for the lock.");
    replacement.replaces = Some(first.id);
    let reply = db
        .field_write_board("app", Author::Person, &replacement, || 30)
        .unwrap();
    expected.stale = 2;
    assert_eq!(reply.request_impact, from_ref(&expected));
    assert!(
        !serde_json::to_string(&reply)
            .unwrap()
            .contains("Private title")
    );
    assert_eq!(impact(&file), from_ref(&expected));
    assert!(
        impact(&Query {
            until: Some(25),
            ..topic
        })
        .is_empty()
    );
    assert!(impact(&Query::find(String::new(), Some("src/other.rs".into()))).is_empty());
    let another = impact(&Query {
        topic: Some("another".into()),
        ..Query::default()
    });
    assert_eq!(another[0].requests, 1);
    assert_eq!(another[0].checks, 1);
    db.lock()
        .conn
        .exec_batch("UPDATE work_records SET open=0")
        .unwrap();
    assert!(impact(&file).is_empty());
}

// [field.project]
#[test]
fn a_correction_names_the_current_decision_and_preserves_the_previous_answer() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let add = |author, draft: &Draft, at| db.field_write("app", author, draft, || at);
    let mut old = draft(Decision, "Try twice");
    let source = format!("ch-{}", "a".repeat(32));
    old.source = Some(source.clone());
    let first = add(Author::Person, &old, 20).unwrap();
    assert!(add(Author::Person, &draft(Decision, "Try once"), 30).is_err());
    let mut next = draft(Decision, "Try four times");
    next.replaces = Some(first.id);
    assert!(add(Author::Session("session"), &next, 30).is_err());
    assert!(
        db.field_write("other", Author::Person, &next, || 30)
            .is_err()
    );
    let second = add(Author::Person, &next, 30).unwrap();
    assert!(add(Author::Person, &next, 31).is_err());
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
    let claim = |worker, at| db.field_write("app", Author::Session(worker), &work, || at);
    let first = claim("a", 10).unwrap();
    let mut other = draft(Work, "Update the docs");
    other.topic = "docs".into();
    assert!(
        db.field_write("app", Author::Session("b"), &other, || 11)
            .is_err()
    );
    assert!(
        db.field_done("app", Author::Session("b"), first.id, || 12)
            .is_err()
    );
    assert!(claim("b", 3609).is_err());
    let second = claim("b", 3610).unwrap();
    assert!(
        db.field_done("app", Author::Session("a"), first.id, || 3611)
            .is_err()
    );
    assert_eq!(
        db.field_read("app", &Query::default(), 3611)
            .unwrap()
            .entries,
        from_ref(&second)
    );
    db.field_done("app", Author::Session("b"), second.id, || 3612)
        .unwrap();
    assert!(claim("a", 3612).is_ok());
}

// [field.project]
#[test]
fn an_earlier_clock_cannot_reopen_a_decision_or_finished_work() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let save = |d: &Draft, at| db.field_write("app", Author::Person, d, || at).unwrap();
    let mut choice = draft(Decision, "Try immediately.");
    let first = save(&choice, 10);
    choice.replaces = Some(first.id);
    choice.text = "Wait for the lock.".into();
    let second = save(&choice, 50);
    let work = draft(Work, "Add a test.");
    let job = save(&work, 50);
    db.field_done("app", Author::Person, job.id, || 60).unwrap();
    let current = |until| {
        db.field_read(
            "app",
            &Query {
                until,
                ..Query::default()
            },
            25,
        )
        .unwrap()
        .entries
    };
    // The system clock went back. Only an explicit cutoff can reveal the old rule.
    assert_eq!(current(None), from_ref(&second));
    assert_eq!(current(Some(50)), from_ref(&first));
    assert_eq!(current(Some(60)), [job, second.clone()]);
    choice.replaces = Some(second.id);
    choice.text = "Cancel on contention.".into();
    let third = save(&choice, 25);
    let next = save(&work, 25);
    assert_eq!((third.at, next.at), (60, 60));
    assert_eq!(current(None), [next, third]);
    let separate = db
        .field_write("other", Author::Person, &work, || 25)
        .unwrap();
    assert_eq!(separate.at, 25);
}

// [field.project]
#[test]
fn a_source_finds_both_uses_after_a_lost_reply_and_never_the_other_project() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let mut note = draft(Note, "Wait the requested number of seconds.");
    let source = "https://example.org/spec#retry";
    note.source = Some(source.into());
    let first = db
        .field_write("app", Author::Session("a"), &note, || 10)
        .unwrap();
    let again = db
        .field_write("app", Author::Session("a"), &note, || 11)
        .unwrap();
    assert_eq!(first, again);
    db.field_write("other", Author::Session("a"), &note, || 12)
        .unwrap();
    note.file = Some("src/upload.rs".into());
    note.topic = "uploads".into();
    note.text = "Pause before sending the next batch.".into();
    let second = db
        .field_write("app", Author::Session("b"), &note, || 13)
        .unwrap();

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
    let saved = db
        .field_write("app", Author::Person, &draft, || 10)
        .unwrap();
    db.lock()
        .conn
        .exec_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON field_entries
        BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
        .unwrap();
    draft.replaces = Some(saved.id);
    draft.text = "Retry once.".into();
    assert!(
        db.field_write("app", Author::Person, &draft, || 11)
            .is_err()
    );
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
        db.field_write("app", Author::Session("one"), &draft, || 12)
            .unwrap();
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

// [field.project]
#[test]
fn a_standalone_name_cannot_replace_a_verified_session_or_finish_its_work() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let old = draft(Decision, "Limit uploads.");
    let first = db
        .field_write("app", Author::Session("worker"), &old, || 10)
        .unwrap();
    let claim = db
        .field_write(
            "app",
            Author::Session("worker"),
            &draft(Work, "Test limits."),
            || 10,
        )
        .unwrap();
    let mut change = draft(Decision, "Remove the limit.");
    change.replaces = Some(first.id);
    assert!(
        db.field_write(
            "app",
            Author::local(Some("worker")).unwrap(),
            &change,
            || 11
        )
        .is_err()
    );
    assert!(
        db.field_done(
            "app",
            Author::local(Some("worker")).unwrap(),
            claim.id,
            || 11
        )
        .is_err()
    );
    let first = db
        .field_write("repo", Author::local(Some("a")).unwrap(), &old, || 12)
        .unwrap();
    change.replaces = Some(first.id);
    db.field_write("repo", Author::local(Some("b")).unwrap(), &change, || 12)
        .unwrap();
}

// [field.project]
#[test]
fn replay_uses_stable_board_and_event_ids_even_when_local_numbers_and_times_collide() {
    let read = |db: &VaporStore, cursor: u64| {
        // Reconstruct a change without exposing the absolute project path,
        // depending on local entry numbers or copying a chapter's words.
        db.lock()
            .conn
            .query(
                "SELECT c.seq,b.board,c.event,c.op,c.author,c.at,p.event,e.body
             FROM field_changes c JOIN field_entries e ON c.entry=e.id
             JOIN field_boards b ON b.project=e.project
             LEFT JOIN field_changes p ON p.op='write'
                AND p.entry=CASE WHEN c.op='done' THEN e.id ELSE e.replaces END
             WHERE c.seq>?1 AND b.project='app' ORDER BY c.seq",
                &[cursor.into()],
            )
            .unwrap()
    };
    let db = VaporStore::open_in_memory("host").unwrap();
    let save = |d: &Draft| {
        db.field_write("app", Author::Session("one"), d, || 20)
            .unwrap()
    };
    let choice = draft(Decision, "Wait.");
    let old = save(&choice);
    let mut new = draft(Decision, "Retry.");
    new.replaces = Some(old.id);
    save(&new);
    let work = save(&draft(Work, "Add a test."));
    let note = draft(Note, "The lock was held.");
    save(&note);
    save(&note);
    db.field_done("app", Author::Person, work.id, || 20)
        .unwrap();
    db.field_write("other", Author::Person, &choice, || 20)
        .unwrap();
    let rows = read(&db, 0);
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[1].text(6), rows[0].text(2));
    assert_eq!(rows[1].text(7), "Retry.");
    assert_eq!(rows[4].text(3), "done");
    assert_eq!(rows[4].text(6), rows[2].text(2));
    assert_eq!(rows[4].get_opt_string(4), None);
    let board = rows[0].text(1);
    assert_eq!(board.len(), 32);
    let mut applied = HashSet::new();
    for row in rows.iter().chain(read(&db, rows[1].get_u64(0)).iter()) {
        assert_eq!(row.text(1), board);
        assert_eq!(row.text(2).len(), 32);
        assert_eq!(row.get_u64(5), 20);
        applied.insert(row.get_string(2));
    }
    assert_eq!(applied.len(), 5);
    let other = VaporStore::open_in_memory("host").unwrap();
    assert_eq!(
        other
            .field_write("app", Author::Person, &choice, || 20)
            .unwrap()
            .id,
        old.id
    );
    let separate = read(&other, 0);
    assert_ne!(separate[0].text(1), board);
    assert!(!applied.contains(separate[0].text(2)));
}

#[test]
fn an_interrupted_journal_write_never_commits_an_unrecorded_change() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let job = db
        .field_write("app", Author::Person, &draft(Work, "Check."), || 10)
        .unwrap();
    db.lock()
        .conn
        .exec_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON field_changes
         BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
        .unwrap();
    assert!(db.field_done("app", Author::Person, job.id, || 11).is_err());
    assert!(
        db.field_write("app", Author::Person, &draft(Note, "Wait."), || 11)
            .is_err()
    );
    assert_eq!(
        db.field_read("app", &Query::default(), 12).unwrap().entries,
        [job]
    );
}

// [field.project]
#[test]
fn opening_a_busy_board_preserves_priority_and_the_next_page() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let add = |draft: &Draft| {
        db.field_write("app", Author::Session("worker"), draft, || 100)
            .unwrap()
    };
    let work = add(&draft(Work, "Reserve."));
    let decision = add(&draft(Decision, "Wait."));
    let mut notes = Vec::new();
    for i in 0..PAGE {
        let mut d = draft(Note, &format!("Observation {i}"));
        d.file = Some(format!("tests/{i}.rs"));
        d.topic = format!("test.{i}");
        d.source = Some(format!("https://example.org/#{i}"));
        notes.push(add(&d));
    }
    let read = |q: Query| db.field_read("app", &q, 100).unwrap();
    let page = read(Query::default());
    assert!(page.more);
    assert_eq!(page.entries[0], work);
    assert_eq!(page.entries[1], decision);
    assert_eq!(page.entries[2], notes[PAGE - 1]);
    let next = read(Query {
        page: 1,
        ..Query::default()
    });
    assert!(!next.more);
    assert_eq!(next.entries, [notes[1].clone(), notes[0].clone()]);
    for (kind, count) in [(Work, 1), (Decision, 1), (Note, PAGE)] {
        let filtered = read(Query {
            kind: Some(kind),
            ..Query::default()
        });
        assert_eq!(filtered.entries.len(), count);
        assert!(filtered.entries.iter().all(|e| e.draft.kind == kind));
    }
    let exact = &notes[0].draft;
    for q in [
        Query {
            file: exact.file.clone(),
            ..Query::default()
        },
        Query {
            topic: Some(exact.topic.clone()),
            ..Query::default()
        },
        Query {
            source: exact.source.clone(),
            ..Query::default()
        },
    ] {
        assert_eq!(read(q).entries, from_ref(&notes[0]));
    }
}

// [field.project] A question may match an old rule, a note, and an unrelated
// project's answer. Only a current decision in this project is eligible.
#[test]
fn field_questions_rank_decisions_across_pages_and_keep_their_source() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let put = |project, draft: &Draft| {
        db.field_write(project, Author::Person, draft, || 42)
            .unwrap()
    };
    let old = put(
        "app",
        &draft(Decision, "Discard unfinished downloads immediately."),
    );
    let mut rule = draft(
        Decision,
        "When can downloads resume? Check the server offset.",
    );
    rule.replaces = Some(old.id);
    rule.source = Some("https://example.org/downloads".into());
    let current = put("app", &rule);
    put(
        "app",
        &draft(Note, "Discard unfinished downloads immediately."),
    );
    put(
        "other",
        &draft(Decision, "Discard unfinished downloads immediately."),
    );
    for n in 0..270 {
        let mut other = draft(
            Decision,
            &format!("Resume downloads after network outage {n}."),
        );
        other.topic = format!("download.{n}");
        other.file = Some("src/network.rs".into());
        put("app", &other);
    }
    let query = |text: &str, path: Option<&str>| Query {
        suggest: true,
        kind: Some(Decision),
        words: text.to_owned(),
        file: path.map(String::from),
        ..Query::default()
    };
    let read = |q: Query| db.field_read("app", &q, 40).unwrap().entries;
    let mut q = query("How can downloads resume after checking the offset?", None);
    let ranked = read(q.clone());
    assert_eq!(ranked.first(), Some(&current));
    assert_eq!(ranked.len(), 3);
    assert!(ranked[1].id > ranked[2].id);
    q.file = current.draft.file.clone();
    assert_eq!(read(q.clone()), [current]);
    q.history = true;
    assert!(db.field_read("app", &q, 50).is_err());
    for question in [
        "discard unfinished",
        "When is dinner?",
        "?",
        "What color are downloads?",
    ] {
        assert!(read(query(question, None)).is_empty(), "{question}");
    }
    assert!(read(query("downloads resume", Some("other.rs"))).is_empty());
    assert_eq!(
        read(query("resume downloads", Some("src/network.rs"))).len(),
        3
    );
}

// [field.project] A repeated example must not fill every suggestion.
#[test]
fn questions_show_each_text_once_but_keep_the_topic_and_file_match() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let add = |rule: &Draft| db.field_write("app", Author::Person, rule, || 42).unwrap();
    let alternative = add(&draft(Decision, "Wait for the lock to retry this upload."));
    let mut example = draft(Decision, "Measure upload retry delay after a timeout.");
    example.topic = "metrics.first".into();
    let first = add(&example);
    for n in 0..4 {
        example.topic = format!("metrics.{n}");
        example.file = Some(format!("src/{n}.rs"));
        add(&example);
    }
    let ask = |text: &str, file| {
        let q = Query::ask(text.into(), file).unwrap();
        db.field_read("app", &q, 42).unwrap().entries
    };
    let ranked = ask("upload retry delay", None);
    assert_eq!(ranked.len(), 2);
    assert_eq!(ranked[0].draft.topic, "metrics.3");
    assert_eq!(ranked[1], alternative);
    assert_eq!(ask("metrics.first", None)[0], first);
    assert_eq!(
        ask("upload retry delay", first.draft.file.clone())[0],
        first
    );
    assert_eq!(
        ask("upload retry delay", Some("src/1.rs".into()))[0]
            .draft
            .topic,
        "metrics.1"
    );
}

// [field.project]
#[test]
fn field_questions_prefer_the_authored_question_and_exact_topic() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let add = |rule: &Draft| db.field_write("app", Author::Person, rule, || 42).unwrap();
    let answer = add(&draft(
        Decision,
        "When should uploads retry? Wait for the lock.",
    ));
    for n in 0..4 {
        let mut other = draft(Decision, "Count parser retries when uploads retry.");
        other.topic = format!("stats.{n}");
        add(&other);
    }
    for text in [
        "When should uploads retry?",
        "parser.retries",
        "When do uploads retry?",
    ] {
        let q = Query {
            suggest: true,
            kind: Some(Decision),
            words: text.into(),
            ..Query::default()
        };
        assert_eq!(db.field_read("app", &q, 42).unwrap().entries[0], answer);
    }
}

// [field.project]
#[test]
fn a_session_id_cannot_impersonate_a_local_writer() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let work = draft(Work, "Review.");
    let first = db
        .field_write("app", Author::local(Some("guest")).unwrap(), &work, || 1)
        .unwrap();
    assert_eq!(first.session.as_deref(), Some("local:guest"));
    assert!(
        db.field_done("app", Author::Session("local:guest"), first.id, || 2)
            .is_err()
    );
    db.field_done("app", Author::local(Some("guest")).unwrap(), first.id, || 3)
        .unwrap();
}

// [field.project]
#[test]
fn bad_local_names_are_rejected_before_opening_a_database() {
    for name in [None, Some(""), Some("A/B")] {
        let result = VaporStore::field_local(
            std::path::Path::new("."),
            "app",
            name,
            Action::Done(1),
            || 1,
        );
        assert_eq!(
            result.err().as_deref(),
            Some("Start with vapor-field --as NAME and a short lowercase name.")
        );
    }
}

// [field.project]
#[test]
fn a_wire_question_and_the_cli_agree_before_and_after_a_replacement() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let wire: Query = serde_json::from_str(
        r#"{"suggest":true,"kind":"decision","words":"When should uploads retry?"}"#,
    )
    .unwrap();
    let cli = Query::ask("When should uploads retry?".into(), None).unwrap();
    let mut draft = draft(Decision, "When should uploads retry? Wait for the lock.");
    for time in [10, 20] {
        let current = db
            .field_write("app", Author::Person, &draft, || time)
            .unwrap();
        let read = |q| serde_json::to_vec(&db.field_read("app", q, time).unwrap().entries).unwrap();
        assert_eq!(read(&wire), read(&cli));
        assert_eq!(read(&wire), serde_json::to_vec(&[&current]).unwrap());
        draft.replaces = Some(current.id);
        draft.text = "When should uploads retry? Wait two seconds.".into();
    }
}

// [field.project] Related hits name a single topic in this project. A quote is
// evidence to look up a decision, never the decision shown to the reader.
#[test]
fn a_note_can_lead_to_one_current_decision_only_by_request() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let add = |p, row: &Draft| db.field_write(p, Author::Person, row, || 20).unwrap();
    let current = add("app", &draft(Decision, "Wait for the lock."));
    let note = draft(Note, "Earlier advice to retry immediately was wrong.");
    add("app", &note);
    let query = |q: &Query| db.field_read("app", q, 20).unwrap();
    let mut q = Query::ask("retry immediately".into(), None).unwrap();
    assert!(query(&q).entries.is_empty());
    q.related = true;
    let mut other = note.clone();
    other.topic = "another".into();
    add("elsewhere", &other);
    let found = query(&q);
    assert_eq!(found.entries, from_ref(&current));
    assert_eq!(
        found.matches[0].reason,
        vapor_proto::field::MatchReason::RelatedNote
    );
    other.file = Some("src/other.rs".into());
    add("app", &other);
    assert!(query(&q).entries.is_empty());
    q.file = current.draft.file.clone();
    assert_eq!(query(&q).entries, from_ref(&current));
    q.file = other.file;
    assert!(query(&q).entries.is_empty());
}

// [field.project]
#[test]
fn exact_paths_and_non_ascii_literals_can_find_a_decision() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let rule = draft(Decision, "ÉTÉ 的上传策略已改变。");
    let saved = db.field_write("app", Author::Person, &rule, || 10).unwrap();
    for words in ["src/parser.rs", "上传策略", "été"] {
        let q = Query::ask(words.into(), None).unwrap();
        let page = db.field_read("app", &q, 10).unwrap();
        assert_eq!(page.entries, from_ref(&saved), "{words}");
    }
    let q = Query::find("été".into(), None);
    assert_eq!(db.field_read("app", &q, 10).unwrap().entries, [saved]);
}

// [field.project] A new batch of repeated examples cannot outweigh the
// equally good rule. An answer needs evidence for the subject of a question.
#[test]
fn repeated_examples_and_incidental_topics_do_not_answer_a_question() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let add = |topic: &str, text: &str| {
        let mut choice = draft(Decision, text);
        choice.topic = topic.into();
        db.field_write("app", Author::Person, &choice, || 20)
            .unwrap()
    };
    let rule = add(
        "expiration",
        "Discard unfinished runs after thirty minutes.",
    );
    let short = add("it", "Display the Italian translation.");
    for i in 0..6 {
        add(
            &format!("graph.{i}"),
            "Plot requests in the last thirty minutes.",
        );
    }
    let ask = |text: &str| {
        let q = Query::ask(text.into(), None).unwrap();
        db.field_read("app", &q, 21).unwrap().entries
    };
    assert_eq!(ask("thirty minutes")[0], rule);
    for question in [
        "Which database stores unfinished runs?",
        "Which database stores unfinished runs",
        "which database stores unfinished runs？",
        "Can a database recover unfinished runs",
        "WHO owns unfinished runs",
    ] {
        assert!(ask(question).is_empty(), "{question}");
    }
    assert_eq!(ask("Discard unfinished runs")[0], rule);
    assert_eq!(ask("When should I discard unfinished runs")[0], rule);
    // A keyword search can recover a rule from an earlier description.
    assert_eq!(ask("Delete unfinished runs immediately")[0], rule);
    assert_eq!(ask("where.clause unfinished runs")[0], rule);
    assert!(ask("run").is_empty());
    assert_eq!(ask("it")[0], short);
}

// [field.project] Common words count as part of exact paths, decisions,
// and opening questions. They give no evidence for a partial match.
#[test]
fn exact_matches_survive_an_empty_set_of_search_terms() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let mut choice = draft(Decision, "Can I? Ask the owner.");
    choice.file = Some("how.to".into());
    let rule = db
        .field_write("app", Author::Person, &choice, || 10)
        .unwrap();
    let mut extra = draft(Decision, "It is.");
    extra.topic = "other".into();
    extra.file = Some("a".into());
    let other = db
        .field_write("app", Author::Person, &extra, || 10)
        .unwrap();
    let ask = |text: &str| {
        let q = Query::ask(text.into(), None).unwrap();
        db.field_read("app", &q, 10).unwrap().entries
    };
    for text in ["how.to", "Can I?", "can i", "Can I？"] {
        assert_eq!(ask(text), from_ref(&rule), "{text}");
    }
    for text in ["a", "it is."] {
        assert_eq!(ask(text), from_ref(&other), "{text}");
    }
    for text in ["HOW.TO", "can", "the", "is", "it is"] {
        assert!(ask(text).is_empty(), "{text}");
    }
}

// [field.project] Do not promote an incidental substring or let it hide a
// quote from another topic. A later occurrence can be the complete phrase.
#[test]
fn related_notes_require_word_boundaries_before_counting_topics() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let add = |d: &Draft| db.field_write("app", Author::Person, d, || 10).unwrap();
    let wrong = add(&draft(Decision, "Install the new package."));
    for text in [
        "Check the catalog indexes.",
        "Catalog index.",
        "Log indexes.",
        "élog index.",
    ] {
        add(&draft(Note, text));
    }
    let related = |text: &str| {
        let mut q = Query::ask(text.into(), None).unwrap();
        q.related = true;
        db.field_read("app", &q, 10).unwrap().entries
    };
    assert!(related("log index").is_empty());
    let mut d = draft(Decision, "Keep the journal.");
    d.topic = "storage".into();
    let policy = add(&d);
    let mut note = draft(
        Note,
        "Catalog index, then “LOG INDEX”. Check backlog index log index log.",
    );
    note.topic = "storage".into();
    add(&note);
    assert_eq!(related("log index"), from_ref(&policy));
    assert_eq!(related("log index log"), from_ref(&policy));
    add(&draft(Note, "The log index belongs here too."));
    assert!(related("log index").is_empty());
    assert_eq!(related("new package"), [wrong]);
    let mut incidental = draft(Decision, "Check the catalog indexes.");
    incidental.topic = "log.index".into();
    add(&incidental);
    let query = Query::ask("log index".into(), None).unwrap();
    let page = db.field_read("app", &query, 10).unwrap();
    assert_eq!(
        page.matches[0].reason,
        vapor_proto::field::MatchReason::Words
    );
}

// [field.project] An explicit quote on a single topic is more informative
// than partial word overlap in a later record, including non-ASCII text.
#[test]
fn related_queries_prefer_an_unambiguous_quote_over_partial_overlap() {
    let db = VaporStore::open_in_memory("host").unwrap();
    let author = Author::Person;
    let add = |draft: &Draft| db.field_write("app", author, draft, || 10).unwrap();
    let policy = add(&draft(Decision, "Wait for a lock."));
    add(&draft(
        Note,
        "Old advice said “ÉVITER LE RÉSEAU” and “discard unfinished files today”.",
    ));
    let mut example = draft(Decision, "Chart unfinished files separately.");
    example.topic = "stats".into();
    add(&example);
    for text in ["éviter le réseau", "discard unfinished files today"] {
        let mut q = Query::ask(text.into(), None).unwrap();
        q.related = true;
        let page = db.field_read("app", &q, 10).unwrap();
        assert_eq!(page.entries[0], policy);
        assert_eq!(
            page.matches[0].reason,
            vapor_proto::field::MatchReason::RelatedNote
        );
    }
}
