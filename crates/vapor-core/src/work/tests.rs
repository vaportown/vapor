// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

mod upgrades;

use super::*;
use proptest::prelude::*;

fn request() -> Record {
    let owner = Subject::Session("writer".into());
    Record {
        upgrade: None,
        until: None,
        merge_commit: None,
        id: 1,
        key: "retry".into(),
        revision: 1,
        created: 1,
        updated: 1,
        project: "app".into(),
        origin: owner.clone(),
        owner,
        title: "Retry once".into(),
        next: "Try a dropped reply".into(),
        wait: None,
        hold: None,
        target: None,
        dependencies: vec![],
        checks: vec![],
        pending: None,
        result: None,
        cancelled: false,
    }
}

const OWNER: Actor = Actor::Session("writer");
const PEER: Actor = Actor::Session("peer");
fn target(head: &str) -> Edit {
    Edit::Target {
        head: head.repeat(40),
        reviewer: "peer".into(),
        url: None,
    }
}
fn verdict(head: &str, pass: bool) -> Edit {
    Edit::Review {
        head: head.repeat(40),
        pass,
        finding: "Replay with a lost reply".into(),
    }
}
fn finish() -> Edit {
    Edit::Finish {
        result: "One send".into(),
    }
}

// [work.request]
#[test]
fn each_commit_needs_its_own_independent_verdict() {
    let mut r = request();
    assert!(update(&mut r, PEER, &target("a"), &[]).is_err());
    update(&mut r, OWNER, &target("a"), &[]).unwrap();
    for actor in [OWNER, Actor::Person, Actor::Session("other")] {
        assert!(update(&mut r, actor, &verdict("a", true), &[]).is_err());
    }
    update(&mut r, PEER, &verdict("a", false), &[]).unwrap();
    assert!(card(&r, &blockers(&r)).status.contains("Changes requested"));
    assert!(update(&mut r, OWNER, &Edit::Cancel, &[]).is_err());
    assert!(update(&mut r, OWNER, &finish(), &[]).is_err());
    update(&mut r, PEER, &verdict("a", true), &[]).unwrap();
    update(&mut r, OWNER, &target("b"), &[]).unwrap();
    assert!(update(&mut r, PEER, &verdict("a", true), &[]).is_err());
    assert!(update(&mut r, OWNER, &finish(), &[]).is_err());
    update(&mut r, PEER, &verdict("b", true), &[]).unwrap();
    update(&mut r, OWNER, &finish(), &[]).unwrap();
    assert!(!r.open());
    assert!(update(&mut r, OWNER, &target("c"), &[]).is_err());
}

// [work.request]
#[test]
fn a_handoff_keeps_the_pause_and_the_unknown_result() {
    let mut r = request();
    let pending = Edit::Pending {
        key: "send".into(),
        effect: "Post a draft".into(),
    };
    let hold = Edit::Hold {
        reason: "Confirm audience".into(),
    };
    let transfer = Edit::Transfer {
        to: Subject::Mission("follow".into()),
    };
    update(&mut r, OWNER, &pending, &[]).unwrap();
    for edit in [&hold, &transfer, &Edit::Release] {
        assert!(update(&mut r, OWNER, edit, &[]).is_err());
    }
    update(&mut r, Actor::Person, &hold, &[]).unwrap();
    update(&mut r, Actor::Person, &transfer, &[]).unwrap();
    update(
        &mut r,
        OWNER,
        &Edit::Wait {
            reason: "Build".into(),
            next: "Read logs".into(),
        },
        &[],
    )
    .unwrap();
    assert_eq!(blockers(&r).len(), 3);
    update(
        &mut r,
        OWNER,
        &Edit::Progress {
            next: "Compare".into(),
        },
        &[],
    )
    .unwrap();
    assert_eq!(blockers(&r).len(), 2);
    for edit in [
        Edit::Cancel,
        finish(),
        pending,
        Edit::Resolve {
            key: "other".into(),
            receipt: "ok".into(),
        },
    ] {
        assert!(update(&mut r, Actor::Person, &edit, &[]).is_err());
    }
    update(
        &mut r,
        OWNER,
        &Edit::Resolve {
            key: "send".into(),
            receipt: "Found draft 8".into(),
        },
        &[],
    )
    .unwrap();
    assert!(update(&mut r, OWNER, &finish(), &[]).is_err());
    update(&mut r, Actor::Person, &Edit::Release, &[]).unwrap();
    update(&mut r, OWNER, &finish(), &[]).unwrap();
}

proptest! {
    #[test]
    fn work_progress_rejects_unsafe_lines(s in ".{0,40}", bad in prop_oneof![Just('\u{1b}'), Just('\u{202e}'), Just('\r')]) {
        let line = format!("a{bad}{s}");
        prop_assert!(start("retry", &line, "Read").is_err());
        prop_assert!(validate(&Edit::Progress { next: line }).is_err(), "unsafe progress");
    }
}
// [work.request]
#[test]
fn reassigning_a_review_cannot_make_the_author_independent() {
    let mut r = request();
    update(&mut r, OWNER, &target("a"), &[]).unwrap();
    update(
        &mut r,
        Actor::Person,
        &Edit::Transfer {
            to: Subject::Mission("release".into()),
        },
        &[],
    )
    .unwrap();
    let assign = |id: &str| Edit::Target {
        head: "a".repeat(40),
        reviewer: id.into(),
        url: None,
    };
    assert!(update(&mut r, Actor::Person, &assign("writer"), &[]).is_err());
    update(&mut r, Actor::Person, &assign("backup"), &[]).unwrap();
    assert_eq!(r.target.unwrap().author, OWNER.name());
}

// [work.request]
#[test]
fn project_search_accepts_exact_references_without_widening_start_keys() {
    let change = "https://github.com/example/app/pull/7";
    assert!(lookup(change).is_ok());
    assert!(lookup(&"a".repeat(40)).is_ok());
    assert!(lookup("upload.retry").is_ok());
    assert!(lookup("http://github.com/example/app/pull/7").is_err());
    assert!(lookup("https://github.com/example/app/pull/7?extra").is_err());
    assert!(start(change, "Title", "Try it").is_err());
}

// [work.request] The goal is a condition, never a grant or a substitute for review.
#[test]
fn a_stopping_point_travels_with_the_request() {
    for goal in [Goal::Reviewed, Goal::Checks, Goal::Merged] {
        let mut work = request();
        work.until = Some(goal.clone());
        assert!(update(&mut work, OWNER, &finish(), &[]).is_err());
        assert!(update(&mut work, OWNER, &Edit::Cancel, &[]).is_err());
        if goal != Goal::Reviewed {
            assert!(update(&mut work, OWNER, &target("a"), &[]).is_err());
        }
        let mut assign = target("a");
        if let Edit::Target { url, .. } = &mut assign
            && goal != Goal::Reviewed
        {
            *url = Some("https://github.com/example/app/pull/1".into());
        }
        update(&mut work, OWNER, &assign, &[]).unwrap();
        update(
            &mut work,
            Actor::Person,
            &Edit::Transfer {
                to: Subject::Mission("team".into()),
            },
            &[],
        )
        .unwrap();
        let status = card(&work, &blockers(&work)).status;
        assert!(status.starts_with(&blockers(&work)[0]));
        assert!(status.ends_with(goal.label()));
        assert_eq!(work.until, Some(goal));
        assert!(update(&mut work, OWNER, &finish(), &[]).is_err());
        update(&mut work, PEER, &verdict("a", true), &[]).unwrap();
        assert!(blockers(&work).is_empty());
    }
}
