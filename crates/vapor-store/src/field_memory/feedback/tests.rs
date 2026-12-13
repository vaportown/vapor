// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;

use serde_json::json;

fn before_enrollment() -> (VaporStore, String, EvidenceSearch) {
    let db = VaporStore::open_in_memory("desk").unwrap();
    let command=serde_json::from_value(json!({"host":"desk","mission_id":"one","request_id":"create","expected_revision":0,
            "action":{"kind":"create","brief":{"title":"Read fixture","project":"books","cwd":"/tmp","instructions":"Read one",
            "work_class":"routine","daily_microfuel":0,"capacity_microfuel":100,"estimate_microfuel":10,"wake":{"kind":"at","at_secs":10}}}})).unwrap();
    db.mission_command("desk", &command, 10).unwrap();
    let run = db.mission_admit("desk", 10).unwrap().unwrap().id;
    assert!(db.mission_claim_launch("desk", &run).unwrap());
    let grant:MemoryGrant=serde_json::from_value(json!({"project":"books","run_id":run,"scope":"read","readable":[],"quotes":[],"allow_firsthand":false,"allow_claims":false,"max_writes":0,"expires_at":100,"retain_until":200,
            "disclosure":{"purpose":"check","records":[],"quotes":[],"expires_at":99}})).unwrap();
    assert!(
        db.grant_field_memory("desk", &grant, || 10, &|_| Ok(true))
            .unwrap()
    );
    let q=serde_json::from_value(json!({"lookup_id":"a".repeat(32),"project":"books","purpose":"check","pins":["observation/not-returned#r1"]})).unwrap();
    (db, run, q)
}

fn fixture() -> (VaporStore, String, EvidenceSearch) {
    let (db, run, q) = before_enrollment();
    assert!(
        db.enroll_field_feedback(
            "desk",
            &Enrollment {
                project: "books".into(),
                mode: Mode::Intensive,
                until: Some(90)
            },
            || 10,
            &|_| Ok(true)
        )
        .unwrap()
    );
    (db, run, q)
}

#[test]
fn a_lookup_id_cannot_enroll_a_project_or_capture_unselected_lookups() {
    let (db, run, q) = before_enrollment();
    let search = || {
        let page = db
            .search_field_memory("desk", Some(&run), &q, || 11, &|_| Ok(true))
            .unwrap()
            .unwrap();
        serde_json::to_vec(&page).unwrap()
    };
    let before = search();
    assert!(
        db.field_feedback_after_use("desk", &run, "books", None, || 12, &|_| Ok(true))
            .unwrap()
            .is_none()
    );
    assert!(!db.field_transaction("desk", false, installed).unwrap());
    let enable = |project: &str| Enrollment {
        project: project.into(),
        mode: Mode::Intensive,
        until: Some(90),
    };
    assert!(
        db.enroll_field_feedback("desk", &enable("other"), || 10, &|_| Ok(true))
            .unwrap()
    );
    assert_eq!(before, search());
    db.field_transaction("desk", (), |c| {
        assert_eq!(
            count(c, "SELECT COUNT(*) FROM _field_feedback_pass", &[])?,
            0
        );
        assert_eq!(
            count(c, "SELECT COUNT(*) FROM _field_feedback_lookup", &[])?,
            0
        );
        Ok(())
    })
    .unwrap();
    let too_long = Enrollment {
        until: Some(11 + 14 * DAY),
        ..enable("books")
    };
    assert!(
        !db.enroll_field_feedback("desk", &too_long, || 10, &|_| Ok(true))
            .unwrap()
    );
    assert_eq!(
        db.field_feedback_coverage("desk", "books", || 12, &|_| Ok(true))
            .unwrap()
            .unwrap()
            .mode,
        None
    );
}

#[test]
fn observer_failure_during_first_lookup_keeps_search_available_and_never_resamples() {
    let (db, run, mut q) = fixture();
    let epoch = || {
        db.field_transaction("desk", String::new(), |c| {
            Ok(
                c.query_cached("SELECT stamp FROM _vapor_view_epoch WHERE slot=1", &[])?[0]
                    .get_string(0),
            )
        })
        .unwrap()
    };
    let before = epoch();
    db.field_transaction("desk",(),|c|c.exec_batch("CREATE TRIGGER fixture_failure BEFORE INSERT ON _field_feedback_lookup BEGIN SELECT RAISE(ABORT,'synthetic'); END")).unwrap();
    assert!(
        db.search_field_memory("desk", Some(&run), &q, || 12, &|_| Ok(true))
            .unwrap()
            .unwrap()
            .rows
            .is_empty()
    );
    db.field_transaction("desk", (), |c| c.exec_batch("DROP TRIGGER fixture_failure"))
        .unwrap();
    assert_ne!(before, epoch());
    q.lookup_id = Some("b".repeat(32));
    assert!(
        db.search_field_memory("desk", Some(&run), &q, || 13, &|_| Ok(true))
            .unwrap()
            .is_some()
    );
    assert!(
        db.field_feedback_after_use("desk", &run, "books", None, || 14, &|_| Ok(true))
            .unwrap()
            .is_none()
    );
    let coverage = db
        .field_feedback_coverage("desk", "books", || 15, &|_| Ok(true))
        .unwrap()
        .unwrap();
    assert!(coverage.observer_failed);
    assert_eq!(
        (coverage.eligible_passes, coverage.eligible_lookups),
        (0, 0)
    );
}

// spec[verify field.agents.visibility+2]
#[test]
fn withdrawing_a_pass_grant_closes_its_outstanding_feedback_invitation() {
    let (db, run, q) = fixture();
    db.search_field_memory("desk", Some(&run), &q, || 11, &|_| Ok(true))
        .unwrap()
        .unwrap();
    let invitation = db
        .field_feedback_after_use("desk", &run, "books", None, || 12, &|_| Ok(true))
        .unwrap()
        .unwrap()
        .invitation
        .unwrap();
    let answer = Answer {
        project: "books".into(),
        receipt_id: invitation.receipt_id,
        response: Judgment::Skip,
    };
    assert!(db.revoke_field_memory("desk", "books", &run).unwrap());
    for response in [None, Some(&answer)] {
        assert!(
            db.field_feedback_after_use("desk", &run, "books", response, || 13, &|_| Ok(true))
                .unwrap()
                .is_none()
        );
    }
    let coverage = db
        .field_feedback_coverage("desk", "books", || 14, &|_| Ok(true))
        .unwrap()
        .unwrap();
    assert_eq!((coverage.answered, coverage.declined), (0, 0));
}

#[test]
fn revisiting_an_expired_rank_map_withholds_the_whole_pass() {
    for offered in [true, false] {
        let (db, run, mut q) = fixture();
        let search = |q: &EvidenceSearch, now| {
            db.search_field_memory("desk", Some(&run), q, || now, &|_| Ok(true))
                .unwrap()
                .unwrap()
        };
        let after_use = |answer: Option<&Answer>, now| {
            db.field_feedback_after_use("desk", &run, "books", answer, || now, &|_| Ok(true))
                .unwrap()
        };
        let offer = |now| after_use(None, now).unwrap().invitation;
        let export = |now| {
            db.field_feedback_cohort("desk", "books", || now, &|_| Ok(true))
                .unwrap()
        };
        let operations = ["a".repeat(32), "b".repeat(32)];
        for op in &operations {
            q.lookup_id = Some(op.clone());
            search(&q, 11);
        }
        let invitation = offered.then(|| offer(12).unwrap());
        // Give the other lookup an earlier data deadline, whichever lookup was drawn.
        let other = operations
            .iter()
            .find(|id| invitation.as_ref().is_none_or(|i| i.lookup_id != **id))
            .unwrap();
        db.field_transaction("desk", (), |c| {
            c.execute_cached(
                "UPDATE _field_feedback_lookup SET until_sec=13 WHERE operation=?1",
                &[other.as_str().into()],
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(export(13).unwrap().receipts.len(), 2);
        if offered {
            assert_eq!(offer(13), invitation);
        }

        q.lookup_id = Some(other.clone());
        assert!(search(&q, 14).rows.is_empty());
        assert!(offer(15).is_none());
        if let Some(i) = invitation {
            let answer = Answer {
                project: "books".into(),
                receipt_id: i.receipt_id,
                response: Judgment::Skip,
            };
            assert!(after_use(Some(&answer), 15).is_none());
        }
        let c = db
            .field_feedback_coverage("desk", "books", || 16, &|_| Ok(true))
            .unwrap()
            .unwrap();
        assert_eq!(
            (c.incomplete_passes, c.invalidated_invitations),
            (1, u32::from(offered))
        );
        assert_eq!((c.answered, c.declined), (0, 0));
        assert!(export(16).is_none());
    }
}

#[test]
fn caller_key_is_checked_at_capture_and_again_after_registered_policy_changes() {
    for initially_blocked in [false, true] {
        let (db, run, q) = fixture();
        let key = q.lookup_id.as_deref().unwrap();
        let restrict = |text: &str| Ok(!text.contains(key));
        let result = db
            .search_field_memory("desk", Some(&run), &q, || 12, &|s| {
                if initially_blocked {
                    restrict(s)
                } else {
                    Ok(true)
                }
            })
            .unwrap();
        assert!(result.unwrap().rows.is_empty());
        let offer = db
            .field_feedback_after_use("desk", &run, "books", None, || 13, &restrict)
            .unwrap();
        assert!(offer.is_none_or(|o| o.invitation.is_none()));
        if initially_blocked {
            db.field_transaction("desk", (), |c| {
                assert_eq!(
                    count(c, "SELECT COUNT(*) FROM _field_feedback_lookup", &[])?,
                    0
                );
                Ok(())
            })
            .unwrap();
        }
    }
}

#[test]
fn day_of_expiry_preserves_bounded_statistics_but_retires_source_and_pass_ids() {
    let (db, run, q) = fixture();
    db.search_field_memory("desk", Some(&run), &q, || 11, &|_| Ok(true))
        .unwrap()
        .unwrap();
    let offered = db
        .field_feedback_after_use("desk", &run, "books", None, || 12, &|_| Ok(true))
        .unwrap()
        .unwrap()
        .invitation
        .unwrap();
    let answer = Answer {
        project: "books".into(),
        receipt_id: offered.receipt_id,
        response: Judgment::Grade {
            usefulness: Usefulness::Helpful,
            rank: None,
            evidence: Evidence::Unchecked,
        },
    };
    assert!(
        db.field_feedback_after_use("desk", &run, "books", Some(&answer), || 13, &|_| Ok(true))
            .unwrap()
            .is_some()
    );
    assert!(
        db.enroll_field_feedback(
            "desk",
            &Enrollment {
                project: "other".into(),
                mode: Mode::Standard,
                until: Some(110)
            },
            || 90,
            &|_| Ok(true)
        )
        .unwrap()
    );
    for at in [90, 91, 90 + 29 * DAY] {
        let c = db
            .field_feedback_coverage("desk", "books", || at, &|_| Ok(true))
            .unwrap()
            .unwrap();
        assert_eq!((c.sampled, c.helpful, c.empty), (1, 1, 1));
    }
    db.field_transaction("desk", (), |c| {
        assert_eq!(
            count(c, "SELECT COUNT(*) FROM _field_feedback_lookup", &[])?,
            0
        );
        assert_eq!(
            count(c, "SELECT COUNT(*) FROM _field_feedback_pass", &[])?,
            0
        );
        Ok(())
    })
    .unwrap();
    assert!(
        db.field_feedback_after_use("desk", &run, "books", Some(&answer), || 91, &|_| Ok(true))
            .unwrap()
            .is_none()
    );
    assert!(
        db.enroll_field_feedback(
            "desk",
            &Enrollment {
                project: "books".into(),
                mode: Mode::Off,
                until: None
            },
            || 91,
            &|_| Ok(false)
        )
        .unwrap()
    );
    assert_eq!(
        db.field_feedback_coverage("desk", "books", || 92, &|_| Ok(true))
            .unwrap()
            .unwrap()
            .sampled,
        0
    );
}

#[test]
fn standard_sample_matches_binary_v2_seed_and_honors_the_daily_cap_across_projects() {
    let db = VaporStore::open_in_memory("desk").unwrap();
    let until = 86_400 + 1000;
    for project in ["one", "two"] {
        let policy = Enrollment {
            project: project.into(),
            mode: Mode::Standard,
            until: Some(until),
        };
        assert!(
            db.enroll_field_feedback("desk", &policy, || 1, &|_| Ok(true))
                .unwrap()
        );
    }
    let seed = [0; 16];
    db.field_transaction("desk", (), |conn| {
        // Values independently derived by the v2 Python sampler from the zero fixture seed.
        let selected = "00000000000000000000000000000003";
        assert_eq!(standard_invitation(conn, &seed, selected, 1)?, "offered");
        assert_eq!(
            standard_invitation(conn, &seed, "00000000000000000000000000000000", 1)?,
            "unsampled"
        );
        conn.execute("INSERT INTO _field_feedback_day VALUES(1,1)", &[])?;
        assert_eq!(
            standard_invitation(conn, &seed, selected, 1)?,
            "cap_excluded"
        );
        assert_eq!(
            standard_invitation(conn, &seed, selected, 0)?,
            "cap_excluded"
        );
        assert_eq!(standard_invitation(conn, &seed, selected, 2)?, "offered");
        Ok(())
    })
    .unwrap();
}
