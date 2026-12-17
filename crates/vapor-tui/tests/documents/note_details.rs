// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Identify a meeting in the local library without changing the open session.
use super::{
    KeyCode as Key, checkpoint, click_label, reading_panel, reading_reply, scoped_reply,
    session_frame,
};
use serde_json::{Value, json};
use vapor_proto::panel::App;

fn meeting(n: u64) -> Value {
    let at = 1_767_225_600 + (9 + n * 6) * 3600;
    json!({
        "id":format!("ce430a09-7ca8-44cf-ab14-{n:012x}"),
        "title":"Design review", "source":"menu", "started_at":at,
        "duration_secs":3723,"created_at":at+3740,
        "subject":{"host_id":"studio","kind":"session","id":if n == 0 {"shared"} else {"removed"}}
    })
}

fn saved(n: u64) -> Value {
    let mut note = meeting(n);
    note["transcript"] = json!(
        (1..=16)
            .map(|i| format!("Decision {i:02}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    note
}

// spec[verify app.notes.open] spec[verify writing.meeting.recovery] spec[verify ui.terminal.reflow]
#[test]
fn same_name_notes_reveal_their_source_without_moving_the_transcript_or_reply() {
    let (mut s, now) = reading_panel(App::Notes);
    s.set_terminal_width(30);
    s.draft = "An unrelated prompt".into();
    reading_reply(&mut s, now, "/v1/notes/list", |_| Some(json!({"notes":[]})));
    s.handle_key(Key::Char('a'));
    scoped_reply(&mut s, now, "/v1/notes/library", None, |_| {
        Some(json!({"notes":[meeting(0),meeting(1)]}))
    });
    let morning = checkpoint(&s, 30, "notes-time-morning.svg");
    assert!(
        morning.matches("Design review").count() == 2 && morning.contains("09:00:00 UTC"),
        "{morning}"
    );
    s.handle_key(Key::Down);
    let afternoon = checkpoint(&s, 30, "notes-time-afternoon.svg");
    assert!(
        afternoon.contains("15:00:00 UTC") && !afternoon.contains("09:00:00 UTC"),
        "{afternoon}"
    );
    let read = |s: &mut super::TuiState, note: Value| {
        scoped_reply(s, now, "/v1/notes/read", Some("removed"), |q| {
            assert_eq!(q["id"], meeting(1)["id"]);
            Some(note)
        });
    };
    s.handle_key(Key::Enter);
    read(&mut s, saved(1));
    assert!(session_frame(&s).contains("Decision 01"));
    for _ in 0..6 {
        s.handle_key(Key::Down);
    }
    let middle = checkpoint(&s, 30, "notes-time-middle.svg");
    assert!(
        middle.contains("Decision 07")
            && middle.contains("d Details")
            && !middle.contains("review · 20"),
        "{middle}"
    );
    s.handle_key(Key::Char('d'));
    let details = checkpoint(&s, 30, "notes-time-details.svg");
    assert!(
        details.contains("Mac menu bar")
            && details.contains("2026-01-01 15:00:00")
            && details.contains("1h 02m 03s")
            && !details.contains("Decision"),
        "{details}"
    );
    assert!(s.panel_request(now, true).is_none());
    s.handle_key(Key::End);
    s.set_terminal_width(128);
    let owner = checkpoint(&s, 128, "notes-time-owner.svg");
    assert!(
        owner.contains("studio") && owner.contains("removed") && owner.contains("16:02:20"),
        "{owner}"
    );
    assert_eq!(s.selected_task().unwrap().id, "shared");
    click_label(&mut s, &owner, "Back");
    let returned = checkpoint(&s, 128, "notes-time-return.svg");
    assert!(
        returned.contains("Decision 07") && !returned.contains("Decision 01"),
        "{returned}"
    );
    click_label(&mut s, &returned, "Details");
    assert!(session_frame(&s).contains("Mac menu bar"));
    s.handle_key(Key::Char('r'));
    let mut wrong = saved(1);
    wrong["subject"]["id"] = json!("shared");
    read(&mut s, wrong);
    let withdrawn = checkpoint(&s, 128, "notes-time-withdrawn.svg");
    assert!(
        withdrawn.contains("r retry")
            && !withdrawn.contains("removed")
            && !withdrawn.contains("Decision")
            && !withdrawn.contains("Design review"),
        "{withdrawn}"
    );
    s.set_terminal_width(30);
    let unavailable = checkpoint(&s, 30, "notes-time-retry.svg");
    assert!(
        unavailable.contains("r retry") && unavailable.contains("Esc list"),
        "{unavailable}"
    );
    s.handle_key(Key::Char('r'));
    read(&mut s, saved(1));
    assert!(session_frame(&s).contains("d Details"));
    s.handle_key(Key::Char('d'));
    s.set_terminal_width(128);
    let recovered = checkpoint(&s, 128, "notes-time-recovered.svg");
    assert!(
        recovered.contains("removed") && recovered.contains("15:00:00"),
        "{recovered}"
    );
    s.handle_key(Key::Esc);
    let page = session_frame(&s);
    assert!(page.contains("Decision 01"), "{page}");
    s.handle_key(Key::End);
    assert!(session_frame(&s).contains("Decision 16"));
    assert_eq!(s.draft, "An unrelated prompt");
    assert!(s.panel_request(now, true).is_none());
}

// spec[verify app.notes.open]
#[test]
fn an_old_details_click_cannot_open_a_replacement_with_the_same_title() {
    let (mut s, now) = reading_panel(App::Notes);
    let list = |s: &mut super::TuiState| {
        reading_reply(s, now, "/v1/notes/list", |_| {
            Some(json!({"notes":[meeting(0)]}))
        });
    };
    list(&mut s);
    s.handle_key(Key::Enter);
    reading_reply(&mut s, now, "/v1/notes/read", |_| Some(saved(0)));
    let old = checkpoint(&s, 54, "notes-time-previous.svg");
    assert!(old.contains("d Details"), "{old}");
    s.handle_key(Key::Esc);
    list(&mut s);
    s.handle_key(Key::Enter);
    let mut changed = saved(0);
    changed["source"] = json!("ios");
    reading_reply(&mut s, now, "/v1/notes/read", |_| Some(changed));
    click_label(&mut s, &old, "Details");
    let page = session_frame(&s);
    assert!(
        page.contains("Decision 01") && page.contains("d Details"),
        "{page}"
    );
    s.handle_key(Key::Char('d'));
    let details = session_frame(&s);
    assert!(
        details.contains("iOS") && !details.contains("Mac menu bar"),
        "{details}"
    );
}

#[test]
fn private_note_details_and_a_session_reply_have_separate_keys() {
    let (mut s, now) = reading_panel(App::Notes);
    s.set_terminal_width(30);
    let mut personal = meeting(0);
    personal["personal"] = json!(true);
    personal["source"] = json!("terminal");
    personal["started_at"] = Value::Null;
    personal["duration_secs"] = Value::Null;
    reading_reply(&mut s, now, "/v1/notes/list", |_| {
        Some(json!({"notes":[personal]}))
    });
    s.handle_key(Key::Enter);
    personal["transcript"] = json!("Book a studio.");
    reading_reply(&mut s, now, "/v1/notes/read", |_| Some(personal));
    assert!(session_frame(&s).contains("d Details"));
    s.handle_key(Key::Char('d'));
    let details = checkpoint(&s, 30, "notes-time-personal.svg");
    assert!(
        details.contains("Personal note")
            && details.contains("Terminal")
            && !details.contains("Started")
            && !details.contains("Duration"),
        "{details}"
    );
    s.handle_key(Key::Esc);
    assert!(matches!(
        s.handle_key(Key::Char('i')),
        Some(super::TuiAction::SessionInput(_))
    ));
    s.paste_reply("Press ");
    s.handle_key(Key::Char('d'));
    let draft = checkpoint(&s, 30, "notes-time-reply.svg");
    assert!(
        draft.contains("Press d")
            && !draft.contains("d Details")
            && !draft.contains("Session  shared"),
        "{draft}"
    );
    assert!(s.panel_request(now, true).is_none());
}

#[test]
fn note_times_and_sources_must_be_valid_before_showing_details() {
    for (field, invalid) in [
        ("created_at", json!(253_402_300_800_u64)),
        ("started_at", json!("yesterday")),
        ("duration_secs", json!(604_801_u64)),
        ("title", json!("x".repeat(129))),
        ("source", json!("forged")),
        ("personal", json!("false")),
    ] {
        let (mut s, now) = reading_panel(App::Notes);
        reading_reply(&mut s, now, "/v1/notes/list", |_| {
            Some(json!({"notes":[meeting(0)]}))
        });
        s.handle_key(Key::Enter);
        let mut invalid_note = saved(0);
        invalid_note[field] = invalid;
        reading_reply(&mut s, now, "/v1/notes/read", |_| Some(invalid_note));
        let denied = session_frame(&s);
        assert!(
            denied.contains("Unavailable")
                && !denied.contains("Decision")
                && !denied.contains("Details"),
            "{field} {denied}"
        );
    }
}
