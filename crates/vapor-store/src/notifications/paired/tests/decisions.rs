// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use vapor_notify::{AnswerPath, Content, Request};

fn permission() -> Content {
    let mut source = asked("synthetic");
    source.need = Some(Need::Permission);
    source.title = "Allow this one fixture operation?".into();
    source.body = None;
    source.request = Some(serde_json::from_value(json!({
        "answer":{"kind":"approval"}, "answer_path":"mailbox",
        "actions":[{"id":"allow_once","label":"Allow once"},{"id":"reject_once","label":"Reject once"}]
    })).unwrap());
    source
}

fn host(source: Content) -> VaporStore {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    db.open_notification(write(), SOURCE, "session/synthetic/ask/test", source)
        .unwrap()
        .unwrap();
    db
}

fn review(db: &VaporStore, phone: &Audience, actions: &[&str]) -> Option<Review> {
    let actions = actions.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    db.prepare_notification_pair(phone, SOURCE, now(), &actions, now(), &|_| Ok(true))
        .unwrap()
}

fn request(source: &mut Content) -> &mut Request {
    source.request.as_mut().unwrap()
}

const PAIR: &[&str] = &["allow_once", "reject_once"];

#[test]
fn only_the_exact_declared_session_permission_can_reach_the_phone() {
    let cases: &[fn(&mut Content)] = &[
        |s| s.need = Some(Need::Question),
        |s| s.origin.how = How::Detected,
        |s| s.origin.signal = "terminal".into(),
        |s| s.refs.session = None,
        |s| s.refs.session = Some("elsewhere".into()),
        |s| s.refs.mission = Some("mission".into()),
        |s| {
            s.refs.browser_tab = Some(vapor_notify::BrowserTab {
                host: HOST.into(),
                tab: "tab".into(),
            })
        },
        |s| request(s).purpose = Some(vapor_notify::Purpose::Review),
        |s| request(s).answer_path = AnswerPath::Keys,
        |s| request(s).answer = None,
        |s| request(s).answer.as_mut().unwrap().kind = vapor_notify::AnswerKind::Text,
        |s| request(s).actions[0].label = "Reject once".into(),
        |s| request(s).actions[1].surfaces = vec!["mac".into()],
        |s| {
            request(s).actions.push(vapor_notify::RequestAction {
                id: "allow_always".into(),
                label: "Allow always".into(),
                surfaces: vec![],
            })
        },
    ];
    for (i, change) in cases.iter().enumerate() {
        let mut source = permission();
        change(&mut source);
        assert!(review(&host(source), &who(), PAIR).is_none(), "case {i}");
    }
    let db = host(permission());
    for ids in [
        &["allow_once"][..],
        &["reject_once"],
        &["allow_once", "allow_once"],
        &["allow_always", "reject_once"],
    ] {
        assert!(review(&db, &who(), ids).is_none());
    }
    let r = review(&db, &who(), PAIR).unwrap();
    let admitted = |form: Value| {
        serde_json::from_value::<wire::PhoneForm>(form).is_ok_and(|p| p.matches(&r.locator))
    };
    assert!(admitted(r.form.clone()));
    for (path, value) in [
        ("/request/actions/0/label", json!("Approve permanently")),
        ("/request/actions/1/id", json!("reject_always")),
        ("/request/answer/kind", json!("text")),
        (
            "/request/answer",
            json!({"kind":"approval","options":["yes","no"]}),
        ),
        ("/session_id", Value::Null),
        ("/mission_id", json!("anything")),
    ] {
        let mut form = r.form.clone();
        *form.pointer_mut(path).unwrap() = value;
        assert!(!admitted(form));
    }
}

#[test]
fn the_inspected_decision_has_one_phone_one_transition_and_one_recoverable_receipt() {
    for &action in PAIR {
        let db = host(permission());
        let other = Audience {
            device_id: "another".into(),
            ..who()
        };
        let first = review(&db, &other, PAIR).unwrap().locator;
        assert_eq!(review(&db, &other, PAIR).unwrap().locator, first);
        assert!(review(&db, &who(), PAIR).is_none());
        assert!(db.revoke_notification_pair(HOST, &first.grant_id).unwrap());
        let loc = review(&db, &who(), PAIR).unwrap().locator;
        assert!(
            db.approve_notification_pair(&who(), &loc, now(), &|_| Ok(true), &|| Some(now()))
                .unwrap()
        );
        assert!(review(&db, &other, PAIR).is_none());
        let mut submission = Submission {
            action: action.into(),
            text: None,
            ..sub(&loc)
        };
        let answer = |phone: &Audience, s: &Submission| {
            db.answer_notification_pair(phone, &loc, s, now(), &|_| Ok(true), &|| Some(now()))
                .unwrap()
        };
        assert_eq!(
            answer(&other, &submission).disposition,
            Disposition::Unavailable
        );
        submission.text = Some("extra".into());
        assert_eq!(
            answer(&who(), &submission).disposition,
            Disposition::Unavailable
        );
        submission.text = None;
        submission.value = Some(json!(true));
        assert_eq!(
            answer(&who(), &submission).disposition,
            Disposition::Unavailable
        );
        submission.value = None;
        assert_eq!(status(&db, &who(), &loc), Disposition::NotApplied);
        let applied = answer(&who(), &submission);
        assert_eq!(applied.disposition, Disposition::Applied);
        assert!(applied.into_newly_applied().is_some());
        assert_eq!(status(&db, &who(), &loc), Disposition::Applied);
        assert!(answer(&who(), &submission).into_newly_applied().is_none());
        submission.action = if action == "allow_once" {
            "reject_once"
        } else {
            "allow_once"
        }
        .into();
        assert_eq!(
            answer(&who(), &submission).disposition,
            Disposition::Unavailable
        );
    }
}

#[test]
fn a_legacy_decision_requires_new_consent_even_with_identical_visible_text() {
    let db = host(permission());
    let r = review(&db, &who(), PAIR).unwrap();
    let loc = &r.locator;
    assert!(
        db.approve_notification_pair(&who(), loc, now(), &|_| Ok(true), &|| Some(now()))
            .unwrap()
    );
    // Recreate the pre-decision storage format on this exact active grant.
    db.inner
        .lock()
        .unwrap()
        .conn
        .with_tx(|tx| {
            tx.execute(
                "UPDATE _vapor_paired_answers SET form_digest=?1 WHERE id=?2",
                &[digest(&r.form)?.into(), loc.grant_id.as_str().into()],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(
        db.show_paired_notification(&who(), loc, now(), &|_| Ok(true))
            .unwrap()
            .is_none()
    );
    let answer = Submission {
        action: "allow_once".into(),
        text: None,
        ..sub(loc)
    };
    assert_eq!(
        db.answer_notification_pair(&who(), loc, &answer, now(), &|_| Ok(true), &|| Some(now()))
            .unwrap()
            .disposition,
        Disposition::Unavailable
    );
    assert_eq!(status(&db, &who(), loc), Disposition::Unavailable);
}
