// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use vapor_proto::work::{Outcome, UpgradeEdit as Change, UpgradePhase as Phase, UpgradePlan};

const PERSON: Actor = Actor::Person;
const JOB: &str = "0123456789abcdef0123456789abcdef";

fn proposal() -> Change {
    Change::Propose {
        plan: UpgradePlan {
            runner: "test-1".into(),
            from: "a".repeat(64),
            to: "b".repeat(64),
            image: "c".repeat(64),
            plan: "d".repeat(64),
        },
    }
}

fn authorize() -> Change {
    Change::Authorize {
        public_key: "e".repeat(64),
    }
}

fn claim() -> Change {
    Change::Claim {
        signature: "0".repeat(128),
    }
}

fn report(outcome: Outcome) -> Change {
    Change::Receipt {
        outcome,
        clone_id: if outcome == Outcome::NeverStarted {
            "none"
        } else {
            "vm-8"
        }
        .into(),
        signature: "1".repeat(128),
    }
}

fn apply(r: &mut Record, who: Actor, change: Change, now: u64) -> Result<(), String> {
    update_at(r, who, &Edit::Upgrade { change }, &[], now, JOB)
}

fn approved() -> Record {
    let mut r = request();
    apply(&mut r, OWNER, proposal(), 2).unwrap();
    apply(&mut r, PERSON, authorize(), 3).unwrap();
    assert_eq!(r.upgrade.as_ref().unwrap().expires, 1803);
    r
}

fn phase(r: &Record) -> Phase {
    r.upgrade.as_ref().unwrap().phase
}

fn handoff() -> Edit {
    Edit::Transfer {
        to: Subject::Mission("release".into()),
    }
}

// [work.request] Permission has one proposer, one window, and one use.
#[test]
fn approval_cannot_come_from_a_worker_or_extend_itself() {
    let mut r = request();
    apply(&mut r, OWNER, proposal(), 2).unwrap();
    for change in [claim(), authorize(), Change::Revoke] {
        assert!(apply(&mut r, OWNER, change, 3).is_err());
    }
    assert_eq!(phase(&r), Phase::Proposed);
    let mut r = approved();
    let initial = r.clone();
    assert!(apply(&mut r, PERSON, authorize(), 4).is_err());
    assert!(apply(&mut r, PERSON, proposal(), 4).is_err());
    assert!(apply(&mut r, PEER, claim(), 4).is_err());
    assert!(apply(&mut r, OWNER, claim(), 2).is_err());
    assert!(apply(&mut r, OWNER, claim(), 1803).is_err());
    assert_eq!(r, initial);
    let card = |now| card_at(&r, &blockers_at(&r, now), now);
    assert_ne!(card(1802).status, card(1803).status);
    apply(&mut r, OWNER, claim(), 1802).unwrap();
    assert!(apply(&mut r, PERSON, claim(), 1802).is_err());
    assert_eq!(phase(&r), Phase::Claimed);
    assert_eq!(r.pending.unwrap().0, JOB);
}

// [work.request] The daemon serializes edits. Exercise both orders at the
// claim boundary and assert an outstanding job cannot be replaced.
#[test]
fn only_a_claim_before_a_handoff_or_hold_can_survive_it() {
    for edit in [
        handoff(),
        Edit::Hold {
            reason: "Check destination".into(),
        },
        target("a"),
        Edit::Upgrade {
            change: Change::Revoke,
        },
    ] {
        let mutate = |r: &mut Record| {
            if matches!(edit, Edit::Upgrade { .. }) {
                update_at(r, PERSON, &edit, &[], 4, "")
            } else {
                update(r, PERSON, &edit, &[])
            }
        };
        let mut r = approved();
        mutate(&mut r).unwrap();
        assert_eq!(phase(&r), Phase::Revoked);
        if r.hold.is_some() {
            update(&mut r, PERSON, &Edit::Release, &[]).unwrap();
        }
        assert!(apply(&mut r, OWNER, claim(), 5).is_err());
        assert!(apply(&mut r, PERSON, authorize(), 6).is_err());

        let mut r = approved();
        apply(&mut r, OWNER, claim(), 4).unwrap();
        let signed_input = statement(&r, Some((Outcome::Passed, "vm-8"))).unwrap();
        assert_eq!(
            mutate(&mut r).is_ok(),
            matches!(edit, Edit::Hold { .. } | Edit::Transfer { .. })
        );
        assert_eq!(phase(&r), Phase::Claimed);
        assert_eq!(
            statement(&r, Some((Outcome::Passed, "vm-8"))).unwrap(),
            signed_input
        );
        assert!(apply(&mut r, PERSON, claim(), 6).is_err());
        apply(&mut r, PERSON, report(Outcome::Passed), 2000).unwrap();
        assert_eq!(phase(&r), Phase::Settled(Outcome::Passed));
        assert_eq!(r.pending, None);
    }
}

// [work.request]
#[test]
fn pending_job_rejects_free_text_and_unconfirmed_completion() {
    let mut r = approved();
    let pending = Edit::Pending {
        key: JOB.into(),
        effect: "Check".into(),
    };
    assert!(update(&mut r, PERSON, &pending, &[]).is_err());
    let mut other = request();
    update(&mut other, OWNER, &pending, &[]).unwrap();
    assert!(apply(&mut other, OWNER, proposal(), 2).is_err());
    apply(&mut r, OWNER, claim(), 4).unwrap();
    let claimed = r.clone();
    for edit in [
        pending,
        Edit::Resolve {
            key: JOB.into(),
            receipt: "Passed".into(),
        },
        finish(),
        Edit::Cancel,
    ] {
        for actor in [OWNER, PERSON] {
            assert!(update(&mut r, actor, &edit, &[]).is_err());
        }
    }
    let inconclusive = Change::Inconclusive {
        reason: "Missing log".into(),
    };
    for change in [
        proposal(),
        authorize(),
        Change::Revoke,
        claim(),
        inconclusive.clone(),
    ] {
        assert!(apply(&mut r, OWNER, change, 5).is_err());
    }
    assert_eq!(r, claimed);
    apply(&mut r, PERSON, inconclusive, 6).unwrap();
    assert!(r.pending.is_none());
    assert!(apply(&mut r, OWNER, report(Outcome::Passed), 7).is_err());
    assert!(update(&mut r, OWNER, &finish(), &[]).is_err());
    assert!(update(&mut r, OWNER, &Edit::Cancel, &[]).is_err());
    apply(&mut r, OWNER, proposal(), 8).unwrap();
    apply(&mut r, PERSON, Change::Revoke, 9).unwrap();
    assert!(update(&mut r, OWNER, &finish(), &[]).is_err());
    update(&mut r, PERSON, &Edit::Cancel, &[]).unwrap();
}

// [work.request]
#[test]
fn declining_an_unsolicited_upgrade_preserves_the_original_request() {
    let mut r = request();
    let original = card(&r, &blockers(&r));
    apply(&mut r, OWNER, proposal(), 2).unwrap();
    assert!(update(&mut r, OWNER, &finish(), &[]).is_err());
    assert!(apply(&mut r, OWNER, Change::Revoke, 3).is_err());
    apply(&mut r, PERSON, Change::Revoke, 3).unwrap();
    assert_eq!(phase(&r), Phase::Revoked);
    assert_eq!(card(&r, &blockers(&r)), original);
    assert!(apply(&mut r, OWNER, claim(), 4).is_err());
    update(&mut r, OWNER, &finish(), &[]).unwrap();
}

// [work.request] A replacement proposal cannot erase a required upgrade.
#[test]
fn revoking_a_retry_keeps_the_approved_requirement() {
    for outcome in [
        None,
        Some(Outcome::Failed),
        Some(Outcome::NeverStarted),
        Some(Outcome::Passed),
    ] {
        let mut r = approved();
        if let Some(outcome) = outcome {
            apply(&mut r, OWNER, claim(), 4).unwrap();
            apply(&mut r, OWNER, report(outcome), 5).unwrap();
            if outcome == Outcome::Passed {
                update(&mut r, OWNER, &target("a"), &[]).unwrap();
                update(&mut r, PEER, &verdict("a", true), &[]).unwrap();
            }
        } else {
            apply(&mut r, PERSON, Change::Revoke, 4).unwrap();
        }
        assert!(update(&mut r, OWNER, &finish(), &[]).is_err());
        for now in [6, 8] {
            apply(&mut r, OWNER, proposal(), now).unwrap();
            apply(&mut r, PERSON, Change::Revoke, now + 1).unwrap();
            assert_eq!(phase(&r), Phase::Revoked);
            assert!(update(&mut r, OWNER, &finish(), &[]).is_err());
        }
    }
}

// [work.request]
#[test]
fn only_a_passing_report_lifts_the_upgrade_blocker() {
    for outcome in [Outcome::Failed, Outcome::NeverStarted, Outcome::Passed] {
        let mut r = approved();
        assert!(apply(&mut r, OWNER, report(outcome), 4).is_err());
        apply(&mut r, PERSON, claim(), 5).unwrap();
        apply(&mut r, OWNER, report(outcome), 6).unwrap();
        assert_eq!(phase(&r), Phase::Settled(outcome));
        assert!(r.pending.is_none());
        assert!(apply(&mut r, PERSON, report(Outcome::Passed), 7).is_err());
        let passed = outcome == Outcome::Passed;
        assert_eq!(blockers(&r).is_empty(), passed);
        assert_eq!(update(&mut r, OWNER, &finish(), &[]).is_ok(), passed);
        if !passed {
            apply(&mut r, OWNER, proposal(), 7).unwrap();
            assert!(apply(&mut r, OWNER, claim(), 8).is_err());
        }
    }
}

// [work.request]
#[test]
fn invalid_inputs_do_not_partially_apply() {
    let mut r = request();
    let Change::Propose { mut plan } = proposal() else {
        unreachable!()
    };
    plan.from.clone_from(&plan.to);
    assert!(apply(&mut r, OWNER, Change::Propose { plan }, 2).is_err());
    assert!(r.upgrade.is_none());
    apply(&mut r, OWNER, proposal(), 3).unwrap();
    for (now, job) in [(4, "invalid"), (u64::MAX, JOB)] {
        let before = r.clone();
        assert!(
            update_at(
                &mut r,
                PERSON,
                &Edit::Upgrade {
                    change: authorize()
                },
                &[],
                now,
                job
            )
            .is_err()
        );
        assert_eq!(r, before);
    }
    assert!(validate_clone(Outcome::Passed, "none").is_err());
    assert!(validate_clone(Outcome::NeverStarted, "vm-8").is_err());
    assert!(validate_clone(Outcome::Failed, "vm/8").is_err());
}

// [work.request] A worker cannot discard proof by requesting another run.
#[test]
fn a_new_proposal_cannot_erase_a_passing_receipt() {
    let mut r = approved();
    apply(&mut r, OWNER, claim(), 4).unwrap();
    apply(&mut r, OWNER, report(Outcome::Passed), 5).unwrap();
    let passed = r.clone();
    assert!(apply(&mut r, OWNER, proposal(), 6).is_err());
    assert_eq!(r, passed);
    update(&mut r, OWNER, &finish(), &[]).unwrap();
}

// [work.request] Ordinary edits must never turn a failed result into a pass.
#[test]
fn a_pass_does_not_follow_a_new_review_target() {
    let mut r = approved();
    apply(&mut r, OWNER, claim(), 4).unwrap();
    apply(&mut r, OWNER, report(Outcome::Passed), 5).unwrap();
    update(&mut r, OWNER, &target("a"), &[]).unwrap();
    update(&mut r, PEER, &verdict("a", true), &[]).unwrap();
    assert_eq!(phase(&r), Phase::Revoked);
    assert!(update(&mut r, OWNER, &finish(), &[]).is_err());
}

// [work.request] Interleave ordinary work and runner operations from
// different workers. Track spent job IDs independently of the current job.
proptest! {
    #[test]
    fn claims_are_single_use(ops in prop::collection::vec(0u8..14, 1..40)) {
        let mut r = approved();
        let mut spent = std::collections::BTreeSet::new();
        for (index, op) in ops.into_iter().enumerate() {
            let now = 4 + index as u64;
            let before = r.clone();
            let change = |change| Edit::Upgrade { change };
            let (actor, edit) = match op {
                0 => (OWNER, change(proposal())),
                1 => (PERSON, change(authorize())),
                2 => (PERSON, change(Change::Revoke)),
                3 => (PERSON, change(claim())),
                4 => (OWNER, change(claim())),
                5 => (PEER, change(claim())),
                6 => (PERSON, handoff()),
                7 => (OWNER, change(report(Outcome::Passed))),
                8 => (OWNER, change(report(Outcome::Failed))),
                9 => (PERSON, Edit::Hold { reason: "Pause".into() }),
                10 => (PERSON, Edit::Release),
                11 => (PERSON, finish()),
                12 => (PERSON, Edit::Cancel),
                _ => (OWNER, Edit::Resolve { key: JOB.into(), receipt: "OK".into() }),
            };
            let job = format!("{now:032x}");
            if update_at(&mut r, actor, &edit, &[], now, &job).is_err() {
                prop_assert_eq!(&r, &before);
                continue;
            }
            r.updated = now;
            let u = r.upgrade.as_ref().unwrap();
            prop_assert!(u.required);
            if matches!(op, 3..=5) {
                prop_assert_ne!(op, 5);
                prop_assert_eq!(phase(&before), Phase::Authorized);
                prop_assert!(r.hold.is_none());
                prop_assert!(spent.insert(u.job.clone()));
            }
            if u.phase == Phase::Claimed {
                prop_assert_eq!(r.pending.as_ref().map(|(k, _)| k), Some(&u.job));
                prop_assert!(spent.contains(&u.job));
                prop_assert!(r.open());
            } else {
                prop_assert!(r.pending.is_none());
            }
            if r.result.is_some() {
                prop_assert_eq!(u.phase, Phase::Settled(Outcome::Passed));
            }
        }
    }
}
