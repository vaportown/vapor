// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use vapor_proto::{AccountId, HostId, ProviderKind, SessionId, TaskState};
const HOST: &str = "desk";
const WRAPPER: &str = "wrap-1";
fn presence() -> SelectionPresence {
    SelectionPresence {
        session_id: "session-one".into(),
        binding: SelectionBinding {
            pid: 123,
            child_pid: 124,
            provider: ProviderKind::Codex,
            payer: "codex:example".into(),
        },
    }
}
fn enrolled(wrapper: &str) -> Option<(String, SelectionPresence)> {
    (wrapper == WRAPPER).then(|| ("first enrollment".into(), presence()))
}
fn safe(_: &str) -> std::result::Result<bool, String> {
    Ok(true)
}
fn seed(db: &VaporStore) -> PrepareSelection {
    let q = crate::forum_quotes::tests::fixture(db);
    assert_eq!(
        db.save_forum_quote_checked(&q, &safe).unwrap(),
        crate::forum_quotes::QuoteWrite::Saved
    );
    let mut t = crate::tests::sample_task("session-one", "private unrelated title", 2);
    t.host_id = Some(HostId(HOST.into()));
    t.state = TaskState::Launching;
    t.provider = ProviderKind::Codex;
    t.project = "books".into();
    db.create_local_session_task(HOST, &t).unwrap();
    t.pid = Some(123);
    t.session_id = Some(SessionId(WRAPPER.into()));
    t.account_id = Some(AccountId("codex:example".into()));
    t.state = TaskState::Idle;
    t.updated_at_secs = 3;
    db.upsert_task(&t).unwrap();
    PrepareSelection {
        host_id: HOST.into(),
        request_id: "c".repeat(32),
        project: q.project,
        source: SelectionSource::FieldForumQuote {
            quote_id: q.request_id,
            revision: q.source_revision,
        },
        recipient: SelectionRecipient { task_id: t.id },
    }
}
fn confirm(r: &PrepareSelection, p: &SelectionPreview) -> ConfirmSelection {
    ConfirmSelection {
        host_id: r.host_id.clone(),
        request_id: r.request_id.clone(),
        receipt: p.receipt.clone(),
        operation: SelectionOperation::DiscloseToExistingModel,
    }
}
fn key(r: &PrepareSelection) -> SelectionKey {
    SelectionKey {
        host_id: r.host_id.clone(),
        request_id: r.request_id.clone(),
    }
}

#[test]
fn an_unused_journal_installs_its_guards_with_the_first_admitted_selection() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let r = seed(&db);
    let installed = || {
        let inner = db.inner.lock().unwrap();
        !inner
            .conn
            .query(
                "SELECT 1 FROM sqlite_schema WHERE name='selection_created'",
                &[],
            )
            .unwrap()
            .is_empty()
    };
    assert!(!installed());
    assert!(db.prepare_selection(&r, 4, &safe, &|_| None).is_err());
    assert!(!installed());
    let _ = db.prepare_selection(&r, 4, &safe, &enrolled).unwrap();
    assert!(installed());
}

#[test]
fn concurrent_confirm_and_claim_release_one_exact_line_and_dropped_ack_is_unknown_after_restart() {
    let path = std::env::temp_dir().join(format!(
        "selection-effect-{}-{}",
        std::process::id(),
        line!()
    ));
    std::fs::create_dir(&path).unwrap();
    let file = path.join("state.db");
    let db = VaporStore::open(&file, HOST).unwrap();
    let r = seed(&db);
    let view = db.prepare_selection(&r, 4, &safe, &enrolled).unwrap();
    assert_eq!(view.line, "Vapor: café");
    assert_eq!(
        db.prepare_selection(&r, 5, &safe, &enrolled)
            .unwrap()
            .receipt,
        view.receipt
    );
    let mut changed = r.clone();
    changed.project = "other".into();
    assert_eq!(
        db.prepare_selection(&changed, 4, &safe, &enrolled).err(),
        Some(Refusal::Conflict)
    );
    let confirm = confirm(&r, &view);
    let mut guessed = confirm.clone();
    guessed.receipt = "other".into();
    assert_eq!(
        db.confirm_selection(&guessed, 4, &safe, &enrolled).err(),
        Some(Refusal::Unavailable)
    );
    assert!(
        db.receive_selection(HOST, WRAPPER, &presence(), 4, &safe, &enrolled)
            .unwrap()
            .is_none()
    );
    let db2 = VaporStore::open(&file, HOST).unwrap();
    std::thread::scope(|s| {
        let a = s.spawn(|| db.confirm_selection(&confirm, 5, &safe, &enrolled).unwrap());
        let b = s.spawn(|| {
            db2.confirm_selection(&confirm, 5, &safe, &enrolled)
                .unwrap()
        });
        assert_eq!(a.join().unwrap().phase, SelectionPhase::Queued);
        assert_eq!(b.join().unwrap().phase, SelectionPhase::Queued);
    });
    assert!(db.inbox_claim(WRAPPER, 6).unwrap().is_none());
    let list = db.inbox(&r.recipient.task_id).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].text, "");
    assert_eq!(list[0].id, format!("selection/{}", r.request_id));
    assert!(
        db.receive_selection(HOST, "other", &presence(), 6, &safe, &enrolled)
            .unwrap()
            .is_none()
    );
    std::thread::scope(|s| {
        let a = s.spawn(|| db.receive_selection(HOST, WRAPPER, &presence(), 6, &safe, &enrolled));
        let b = s.spawn(|| db2.receive_selection(HOST, WRAPPER, &presence(), 6, &safe, &enrolled));
        let accepted = [a.join().unwrap(), b.join().unwrap()]
            .into_iter()
            .filter_map(|v| v.ok().flatten())
            .collect::<Vec<_>>();
        assert_eq!(accepted.len(), 1);
        assert_eq!(accepted[0].passage, "café");
    });
    drop(db2);
    drop(db);
    let db = VaporStore::open(&file, HOST).unwrap();
    assert_eq!(
        db.selection_status(&key(&r), 5000, false, &safe, &enrolled)
            .unwrap()
            .phase,
        SelectionPhase::OutcomeUnknown
    );
    assert!(
        db.receive_selection(HOST, WRAPPER, &presence(), 5000, &safe, &enrolled)
            .unwrap()
            .is_none()
    );
    assert!(
        db.receive_selection(HOST, WRAPPER, &presence(), 5000, &safe, &enrolled)
            .ok()
            .flatten()
            .is_none()
    );
    // The same still-authenticated wrapper may report its observation once, including a repeat of that report.
    let settled = SettleSelection {
        request_id: r.request_id.clone(),
        observation: WrapperObservation::Submitted,
    };
    for _ in 0..2 {
        assert_eq!(
            db.settle_selection(HOST, WRAPPER, &settled, 8, &enrolled)
                .unwrap()
                .phase,
            SelectionPhase::Delivered
        )
    }
    assert!(
        db.settle_selection(
            HOST,
            WRAPPER,
            &SettleSelection {
                observation: WrapperObservation::Untyped,
                ..settled
            },
            9,
            &enrolled
        )
        .is_err()
    );
    drop(db);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn review_source_receiver_policy_and_consent_are_independent_at_every_boundary() {
    for change in [
        "forget",
        "swap-payer-back",
        "exit",
        "retire",
        "cancel",
        "expire",
        "redaction",
        "new-enrollment",
        "wrong-host",
    ] {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        let r = seed(&db);
        assert!(db.prepare_selection(&r, 4, &safe, &|_| None).is_err());
        let mut foreign = r.clone();
        foreign.project = "other".into();
        assert!(db.prepare_selection(&foreign, 4, &safe, &enrolled).is_err());
        let preview = db.prepare_selection(&r, 4, &safe, &enrolled).unwrap();
        db.confirm_selection(&confirm(&r, &preview), 5, &safe, &enrolled)
            .unwrap();
        let now = if change == "expire" {
            preview.expires_at
        } else {
            6
        };
        match change {
            "forget" => {
                let SelectionSource::FieldForumQuote { quote_id, .. } = &r.source else {
                    panic!("expected Forum fixture")
                };
                db.forget_forum_quote(HOST, quote_id).unwrap();
            }
            "swap-payer-back" | "exit" => {
                let mut t = db.get_task(&r.recipient.task_id).unwrap().unwrap();
                if change == "exit" {
                    t.state = TaskState::Exited
                } else {
                    t.account_id = Some(AccountId("other-payer".into()))
                }
                t.updated_at_secs += 1;
                db.upsert_task(&t).unwrap();
                t.state = TaskState::Idle;
                t.account_id = Some(AccountId("codex:example".into()));
                t.updated_at_secs += 1;
                db.upsert_task(&t).unwrap();
            }
            "retire" => {
                db.remove_task(&r.recipient.task_id, 6).unwrap();
            }
            "cancel" => {
                assert_eq!(
                    db.selection_status(&key(&r), 6, true, &safe, &enrolled)
                        .unwrap()
                        .phase,
                    SelectionPhase::Refused
                );
            }
            _ => {}
        }
        let host = if change == "wrong-host" {
            "other-host"
        } else {
            HOST
        };
        let allowed = |s: &str| Ok(change != "redaction" || !s.contains("café"));
        let generation = |w: &str| {
            enrolled(w).map(|(g, p)| {
                (
                    (if change == "new-enrollment" {
                        "replacement".into()
                    } else {
                        g
                    }),
                    p,
                )
            })
        };
        assert!(
            db.receive_selection(host, WRAPPER, &presence(), now, &allowed, &generation)
                .ok()
                .flatten()
                .is_none(),
            "{change}"
        );
    }
}

#[test]
fn losing_the_witness_seals_a_journal_even_after_its_last_session_was_removed() {
    let dir = std::env::temp_dir().join(format!("selection-orphan-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("main.db");
    let db = VaporStore::open(&path, HOST).unwrap();
    let request = seed(&db);
    let preview = db.prepare_selection(&request, 4, &safe, &enrolled).unwrap();
    db.confirm_selection(&confirm(&request, &preview), 4, &safe, &enrolled)
        .unwrap();
    assert!(
        db.receive_selection(HOST, WRAPPER, &presence(), 5, &safe, &enrolled)
            .unwrap()
            .is_some()
    );
    assert!(db.remove_task(&request.recipient.task_id, 5).unwrap());
    {
        let db = db.inner.lock().unwrap();
        let rows = db.conn.query(
            "SELECT 1 WHERE NOT EXISTS(SELECT 1 FROM _vapor_view_sources)
                AND NOT EXISTS(SELECT 1 FROM _vapor_view_grants)
                AND EXISTS(SELECT 1 FROM _vapor_selection_effects WHERE phase='outcome_unknown' AND settled IS NULL)",
            &[],
        ).unwrap();
        assert_eq!(rows.len(), 1);
    }
    drop(db);
    std::fs::remove_file(dir.join("main.db.session-views")).unwrap();
    let db = VaporStore::open(&path, HOST).unwrap();
    let observation = SettleSelection {
        request_id: request.request_id,
        observation: WrapperObservation::Submitted,
    };
    let settlement = db.settle_selection(HOST, WRAPPER, &observation, 6, &enrolled);
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(settlement.err(), Some(Refusal::Unavailable));
}

#[test]
fn database_only_restore_preserves_uncertainty_and_cannot_reopen_a_closed_observation() {
    let dir = std::env::temp_dir().join(format!("selection-restore-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("main.db");
    let db = VaporStore::open(&path, HOST).unwrap();
    let r = seed(&db);
    let preview = db.prepare_selection(&r, 4, &safe, &enrolled).unwrap();
    db.confirm_selection(&confirm(&r, &preview), 5, &safe, &enrolled)
        .unwrap();
    drop(db);
    let queued = std::fs::read(&path).unwrap();
    let db = VaporStore::open(&path, HOST).unwrap();
    db.receive_selection(HOST, WRAPPER, &presence(), 6, &safe, &enrolled)
        .unwrap();
    drop(db);
    let started = std::fs::read(&path).unwrap();
    let db = VaporStore::open(&path, HOST).unwrap();
    let observe = |o| SettleSelection {
        request_id: r.request_id.clone(),
        observation: o,
    };
    db.settle_selection(
        HOST,
        WRAPPER,
        &observe(WrapperObservation::Uncertain),
        7,
        &enrolled,
    )
    .unwrap();
    drop(db);
    for before in [started, queued] {
        std::fs::write(&path, before).unwrap();
        let db = VaporStore::open(&path, HOST).unwrap();
        assert_eq!(
            db.selection_status(&key(&r), 8, false, &safe, &enrolled)
                .unwrap()
                .phase,
            SelectionPhase::OutcomeUnknown
        );
        assert!(
            db.settle_selection(
                HOST,
                WRAPPER,
                &observe(WrapperObservation::Submitted),
                9,
                &enrolled
            )
            .is_err()
        );
        assert!(
            db.receive_selection(HOST, WRAPPER, &presence(), 9, &safe, &enrolled)
                .ok()
                .flatten()
                .is_none()
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn killed_writer_before_and_after_external_input_cannot_release_the_passage_twice() {
    use std::{
        io::{BufRead, BufReader, Write},
        path::PathBuf,
        process::{Command, Stdio},
    };
    const CHILD: &str = "VAPOR_TEST_SELECTION_CRASH_DIR";
    if let Some(dir) = std::env::var_os(CHILD) {
        let dir = PathBuf::from(dir);
        let db = VaporStore::open(&dir.join("store.db"), HOST).unwrap();
        let claimed = db
            .receive_selection(HOST, WRAPPER, &presence(), 6, &safe, &enrolled)
            .unwrap()
            .unwrap();
        if dir.ends_with("after") {
            std::fs::write(dir.join("input"), claimed.passage.as_bytes()).unwrap()
        }
        println!("selection-crash-boundary");
        std::io::stdout().flush().unwrap();
        // Parent takes an immediately fatal process boundary after the committed claim.
        loop {
            std::thread::park()
        }
    }
    let dir = std::env::temp_dir().join(format!("selection-crash-{}", std::process::id()));
    for phase in ["before", "after"] {
        let dir = dir.join(phase);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("store.db");
        let db = VaporStore::open(&path, HOST).unwrap();
        let r = seed(&db);
        let p = db.prepare_selection(&r, 4, &safe, &enrolled).unwrap();
        db.confirm_selection(&confirm(&r, &p), 5, &safe, &enrolled)
            .unwrap();
        drop(db);
        let mut worker=Command::new(std::env::current_exe().unwrap())
            .args(["--exact","selection_effects::tests::killed_writer_before_and_after_external_input_cannot_release_the_passage_twice","--nocapture"])
            .env(CHILD,&dir).stdout(Stdio::piped()).spawn().unwrap();
        let reached = BufReader::new(worker.stdout.take().unwrap())
            .lines()
            .map_while(std::result::Result::ok)
            .any(|line| line.contains("selection-crash-boundary"));
        assert!(reached);
        worker.kill().unwrap();
        worker.wait().unwrap();
        let db = VaporStore::open(&path, HOST).unwrap();
        assert_eq!(
            db.selection_status(&key(&r), 8, false, &safe, &enrolled)
                .unwrap()
                .phase,
            SelectionPhase::OutcomeUnknown
        );
        assert!(
            db.receive_selection(HOST, WRAPPER, &presence(), 9, &safe, &enrolled)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("input")).ok().as_deref(),
            (phase == "after").then_some("café")
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ordinary_session_numbers_remain_readable_and_registered_values_still_win() {
    let id = "task-1797000000-1";
    assert!(checked_session_id(id, &safe).unwrap());
    assert!(checked_session_id("task-0-0", &safe).unwrap());
    assert!(!checked_session_id("task-00000000000000000001-0007", &safe).unwrap());
    assert!(!checked_session_id("task-1797000000-01", &safe).unwrap());
    assert!(!checked_session_id(id, &|_| Ok(false)).unwrap());
    assert!(!checked_session_id("task-1797000000-secret", &safe).unwrap());
    assert!(!checked_session_id("task-1797000000-1:ghs_syntheticexample", &safe).unwrap());
}

#[test]
fn adding_financial_references_preserves_the_original_forum_receipt() {
    let dir = std::env::temp_dir().join(format!("selection-upgrade-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("state.db");
    let db = VaporStore::open(&path, HOST).unwrap();
    let person = seed(&db);
    let review = db.prepare_selection(&person, 2, &safe, &enrolled).unwrap();
    // The Forum-only host wrote this same journal and had no financial-reference table.
    db.inner
        .lock()
        .unwrap()
        .conn
        .exec_batch("DROP TABLE _vapor_selection_marks")
        .unwrap();
    drop(db);
    let upgraded = VaporStore::open(&path, HOST).unwrap();
    let restored = upgraded
        .prepare_selection(&person, 3, &safe, &enrolled)
        .unwrap();
    assert_eq!(restored.receipt, review.receipt);
    assert_eq!(restored.line, review.line);
    drop(upgraded);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn compare_the_complete_typed_line_to_the_current_registered_values() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let r = seed(&db);
    let deny_line = |text: &str| Ok(text != "Vapor: café");
    assert_eq!(
        db.prepare_selection(&r, 1, &deny_line, &enrolled).err(),
        Some(Refusal::Unavailable)
    );
    let preview = db.prepare_selection(&r, 1, &safe, &enrolled).unwrap();
    db.confirm_selection(&confirm(&r, &preview), 2, &safe, &enrolled)
        .unwrap();
    assert!(
        db.receive_selection(HOST, WRAPPER, &presence(), 3, &deny_line, &enrolled)
            .unwrap()
            .is_none()
    );
}
