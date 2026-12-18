// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{TuiAction, TuiState, checkpoint, compact_sessions, scrolling::screen};
use crossterm::event::{KeyCode as Key, KeyModifiers as Mods};
use serde_json::{Value, json};
use std::sync::Arc;
use vapor_proto::missions::{
    Mission, MissionStatus, MissionWake,
    edit::{Action, Outcome, Reply, Request},
};

fn fixture(key: &str) -> Value {
    let v: Value = serde_json::from_str(include_str!(
        "../../../vapor-proto/fixtures/mission-edit-v1.json"
    ))
    .unwrap();
    v[key].clone()
}

fn draft() -> TuiState {
    let mut s = compact_sessions(vec![]);
    s.enable_session_input(true);
    s.set_terminal_width(62);
    s.snapshot.generated_at_secs = 1_800_000_000;
    assert_eq!(s.handle_key(Key::Char('5')), Some(TuiAction::LoadMissions));
    let m:Mission=serde_json::from_value(json!({"id":"guides","host":"studio","revision":7,"status":"paused",
        "brief":{"title":"Guides","instructions":"Check the links.","project":"guides","cwd":"/demo/guides","work_class":"routine",
            "daily_microfuel":12000000,"capacity_microfuel":12000000,"estimate_microfuel":1000000,
            "wake":{"kind":"interval","every_secs":3600,"next_at_secs":1893456000}},
        "balance_microfuel":0,"goals":[],"pending_wake":false})).unwrap();
    s.replace_mission_page(vec![m], vec![], false);
    s.handle_key(Key::Enter);
    s.handle_key(Key::Char('i'));
    s.paste_reply(fixture("preview")["prompt"].as_str().unwrap());
    s
}
fn ctrl(s: &mut TuiState, c: char) -> Option<TuiAction> {
    s.handle_modified_key(Key::Char(c), Mods::CONTROL)
}
fn start(s: &mut TuiState) -> Arc<Request> {
    assert_eq!(ctrl(s, 'e'), None);
    assert_eq!(ctrl(s, 'p'), None, "no consent before showing limits");
    let offer = screen(s, 62, 22);
    assert!(
        offer.contains("Ctrl+P") && offer.contains("3 fuel"),
        "{offer}"
    );
    let Some(TuiAction::MissionEdit(r)) = ctrl(s, 'p') else {
        panic!()
    };
    assert!(r.valid() && matches!(r.action, Action::Preview { .. }));
    r
}

fn answer(r: &Request, key: &str) -> Reply {
    let mut x = fixture(key);
    x["request_id"] = json!(r.request_id);
    serde_json::from_value(x).unwrap()
}

// spec[verify mission.edit.chat]
#[test]
fn read_the_metered_edit_before_confirming_the_same_paused_schedule() {
    let mut s = draft();
    let original = s.missions[0].clone();
    let compact = screen(&s, 30, 22);
    for hint in ["Ctrl+E edit", "Enter chat", "Esc keep"] {
        assert!(compact.contains(hint), "{compact}");
    }
    assert_eq!(ctrl(&mut s, 'e'), None);
    let offer = checkpoint(&s, 62, "mission-edit-offer.svg");
    assert!(
        offer.contains("Opus") && offer.contains("3 fuel") && offer.contains("Ctrl+P"),
        "{offer}"
    );
    assert_eq!(s.handle_key(Key::Enter), None);
    let Some(TuiAction::MissionEdit(r)) = ctrl(&mut s, 'p') else {
        panic!()
    };
    s.paste_reply(" never forwarded");
    assert_eq!(s.handle_key(Key::Enter), None);
    assert_eq!(ctrl(&mut s, 'p'), None);
    assert!(
        matches!(&r.action,Action::Preview{prompt} if prompt==fixture("preview")["prompt"].as_str().unwrap())
    );
    s.finish_mission_edit(&r, Some(answer(&r, "proposal")));
    assert_eq!(ctrl(&mut s, 's'), None);
    let review = checkpoint(&s, 62, "mission-edit-review.svg");
    assert!(
        !review.contains("Ctrl+Y") && !review.contains("undo"),
        "{review}"
    );
    assert_eq!(ctrl(&mut s, 'y'), None);
    for field in [
        "Paused",
        "no run",
        "2030-01-01 00:00:00 UTC",
        "0.375 fuel",
        "Check the links.",
        "Check the guide.",
        "12000000",
        "8000000",
        "3600 seconds",
        "7200 seconds",
        "Ctrl+S",
    ] {
        assert!(review.contains(field), "missing {field} in {review}");
    }
    assert_eq!(s.handle_key(Key::Enter), None);
    assert_eq!(s.missions[0], original);
    let Some(TuiAction::MissionEdit(confirm)) = ctrl(&mut s, 's') else {
        panic!()
    };
    assert_eq!(confirm.request_id, r.request_id);
    assert!(confirm.action == answer_apply().action);
    assert_eq!(ctrl(&mut s, 's'), None);
    assert_eq!(s.missions[0], original);
    s.finish_mission_edit(&confirm, Some(answer(&confirm, "applied")));
    let saved = checkpoint(&s, 62, "mission-edit-saved.svg");
    assert!(saved.contains("Saved revision 8"), "{saved}");
    let mut expected = original;
    expected.revision += 1;
    expected.brief.wake = MissionWake::Interval {
        every_secs: 7200,
        next_at_secs: 1893456000,
    };
    expected.brief.instructions = "Check the guide.".into();
    expected.brief.daily_microfuel = 8000000;
    assert_eq!(s.missions[0], expected);
    assert_eq!(s.handle_key(Key::Esc), None);
    assert!(screen(&s, 62, 22).contains("8 fuel per day."));
}
fn answer_apply() -> Request {
    serde_json::from_value(fixture("apply")).unwrap()
}

#[test]
fn stale_review_and_lost_receipt_never_send_a_second_request_or_replace_the_draft() {
    let mut s = draft();
    let first = start(&mut s);
    s.finish_mission_edit(&first, Some(answer(&first, "proposal")));
    let _ = screen(&s, 62, 22);
    s.missions[0].revision += 1;
    assert_eq!(ctrl(&mut s, 's'), None);
    let stale = checkpoint(&s, 62, "mission-edit-stale.svg");
    assert!(
        stale.contains("Mission changed")
            && stale.contains("0.375 fuel")
            && !stale.contains("Ctrl+S"),
        "{stale}"
    );
    s.handle_key(Key::Esc);
    let preserved = checkpoint(&s, 62, "mission-edit-draft.svg");
    assert!(preserved.contains("8 fuel per day."), "{preserved}");
    for kind in ["unavailable", "unsure", "stale"] {
        let mut s = draft();
        let request = start(&mut s);
        s.finish_mission_edit(&request, Some(answer(&request, kind)));
        let result = screen(&s, 62, 22);
        assert!(!result.contains("Ctrl+S"));
        if kind != "unavailable" {
            assert!(result.contains("0.375 fuel"), "{result}");
        }
        assert_eq!(ctrl(&mut s, 's'), None);
        assert_eq!(s.handle_key(Key::Enter), None);
        s.handle_key(Key::Esc);
        assert!(screen(&s, 62, 22).contains("8 fuel per day."));
    }
    let mut s = draft();
    let p = start(&mut s);
    s.finish_mission_edit(&p, Some(answer(&p, "proposal")));
    let _ = screen(&s, 62, 22);
    let Some(TuiAction::MissionEdit(c)) = ctrl(&mut s, 's') else {
        panic!()
    };
    s.finish_mission_edit(&c, None);
    let unknown = screen(&s, 62, 22);
    assert!(
        unknown.contains("unknown") && unknown.contains("0.375 fuel"),
        "{unknown}"
    );
    assert_eq!(ctrl(&mut s, 's'), None);
    assert_eq!(s.missions[0].revision, 7);
}

#[test]
fn formatting_controls_are_explained_before_a_helper_call() {
    let mut s = draft();
    s.paste_reply("\u{202e}hidden");
    assert_eq!(ctrl(&mut s, 'e'), None);
    let message = screen(&s, 62, 22);
    assert!(
        message.contains("Remove hidden") && !message.contains("Ctrl+P"),
        "{message}"
    );
    assert_eq!(ctrl(&mut s, 'p'), None);
    assert!(screen(&s, 62, 22).contains("hidden"));
}

#[test]
fn end_access_loss_and_delayed_or_substituted_replies_close_the_review() {
    let mut s = draft();
    s.missions[0].status = MissionStatus::Ended;
    ctrl(&mut s, 'e');
    assert!(!screen(&s, 62, 22).contains("Ctrl+P"));
    assert_eq!(ctrl(&mut s, 'p'), None);
    for lost in [false, true] {
        let mut s = draft();
        let p = start(&mut s);
        if lost {
            s.enable_session_input(false);
            s.enable_session_input(true);
        } else {
            s.handle_key(Key::Esc);
        }
        s.finish_mission_edit(&p, Some(answer(&p, "proposal")));
        let text = screen(&s, 62, 22);
        assert!(
            text.contains("8 fuel per day.") && !text.contains("Ctrl+S"),
            "{text}"
        );
        let p2 = start(&mut s);
        s.finish_mission_edit(&p, Some(answer(&p, "proposal")));
        let mut wrong = answer(&p2, "proposal");
        if let Outcome::Proposal { changes, .. } = &mut wrong.outcome {
            changes[0].before = "Spoofed".into();
        }
        s.finish_mission_edit(&p2, Some(wrong));
        let text = screen(&s, 62, 22);
        assert!(
            !text.contains("Ctrl+S") && !text.contains("Spoofed"),
            "{text}"
        );
    }
}

#[test]
fn long_replacements_require_contiguous_visible_pages_after_resize() {
    let mut s = draft();
    let r = start(&mut s);
    let mut result = answer(&r, "proposal");
    if let Outcome::Proposal { changes, .. } = &mut result.outcome {
        changes[0].after = "check the manual ".repeat(90) + "end of guide";
    }
    s.finish_mission_edit(&r, Some(result));
    let text = screen(&s, 30, 15);
    assert!(text.contains("more") && !text.contains("Ctrl+S"), "{text}");
    for _ in 0..20 {
        s.handle_key(Key::PageDown);
    }
    assert_eq!(ctrl(&mut s, 's'), None);
    let mut end = false;
    for _ in 0..30 {
        let page = screen(&s, 30, 15);
        end |= page.contains("Ctrl+S");
        if end {
            break;
        }
        assert_eq!(ctrl(&mut s, 's'), None);
        s.handle_key(Key::PageDown);
    }
    assert!(end);
    assert!(!screen(&s, 62, 22).contains("Ctrl+S"));
    assert_eq!(ctrl(&mut s, 's'), None);
}
