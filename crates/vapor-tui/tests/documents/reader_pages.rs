// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{Key, Mouse, TuiState, mouse, screen};
use crate::{checkpoint, click_label, reading_panel, reading_reply, scoped_reply};
use serde_json::{Value, json};
use std::time::Instant;
use vapor_proto::panel::App;

fn notes(first: usize, count: usize, session: &str) -> Value {
    let rows = (first..first + count)
        .map(|n| {
            json!({
                "id":format!("ce430a09-7ca8-44cf-ab14-{n:012x}"),
                "title":format!("Entry {n:03}"),"source":"terminal","created_at":1790000000,
                "subject":{"host_id":"studio","kind":"session","id":session}
            })
        })
        .collect::<Vec<_>>();
    json!({"notes":rows})
}

fn reply(s: &mut TuiState, now: Instant, app: App, offset: usize, count: usize) {
    if app == App::Notes {
        reading_reply(s, now, "/v1/notes/list", |q| {
            assert_eq!(q["offset"], offset);
            Some(notes(offset + 1, count, "shared"))
        });
    } else {
        reading_reply(s, now, "/v1/links/list", |q| {
            assert_eq!(q["filter"]["offset"], offset);
            let rows = (offset + 1..=offset + count)
                .map(|n| {
                    json!({"item":{"id":n.to_string(),"title":format!("Entry {n:03}"),
                    "url":"https://example.org/guide","format":"article","kept":true,
                    "summary":"Guide","revision":1},"excerpt":"Travel"})
                })
                .collect::<Vec<_>>();
            Some(json!({"hits":rows,"mode":"lexical"}))
        });
    }
}

fn assert_selected(s: &TuiState, now: Instant, app: App, n: usize) {
    let mut open = s.clone();
    open.handle_key(Key::Enter);
    let (path, id) = if app == App::Notes {
        (
            "/v1/notes/read",
            format!("ce430a09-7ca8-44cf-ab14-{n:012x}"),
        )
    } else {
        ("/v1/links/read", n.to_string())
    };
    reading_reply(&mut open, now, path, |q| {
        assert_eq!(q["id"], id);
        None
    });
}

#[test]
fn page_keys_move_by_viewport_and_wheel_crosses_both_edges() {
    for (app, count) in [(App::Links, 25), (App::Notes, 100)] {
        let (mut s, now) = reading_panel(app);
        reply(&mut s, now, app, 0, count);
        let first = screen(&s, 54, 22);
        assert!(first.contains("Entry 001"), "{first}");
        s.handle_key(Key::PageDown);
        let second = screen(&s, 54, 22);
        assert!(
            second.contains("Entry ") && !second.contains("Entry 001"),
            "{second}"
        );
        assert!(s.panel_request(now, true).is_none());
        s.handle_key(Key::End);
        let bottom = screen(&s, 54, 22);
        let title = format!("Entry {count:03}");
        assert!(bottom.contains(&title));
        s.handle_mouse(mouse(Mouse::ScrollDown, 6, 6));
        reply(&mut s, now, app, count, count);
        click_label(&mut s, &bottom, &title);
        assert!(s.panel_request(now, true).is_none());
        let mut burst = s.clone();
        burst.handle_key(Key::PageDown);
        assert!(burst.panel_request(now, true).is_none());
        assert!(screen(&s, 54, 22).contains(&format!("Entry {:03}", count + 1)));
        assert_selected(&s, now, app, count + 1);

        s.handle_key(Key::End);
        let last = format!("Entry {:03}", count * 2);
        assert!(screen(&s, 54, 22).contains(&last));
        s.handle_key(Key::PageUp);
        let previous = screen(&s, 54, 22);
        assert!(
            previous.contains("Entry ") && !previous.contains(&last),
            "{previous}"
        );
        assert!(s.panel_request(now, true).is_none());
        s.handle_key(Key::Home);
        let _ = screen(&s, 54, 22);
        s.handle_mouse(mouse(Mouse::ScrollUp, 6, 6));
        reply(&mut s, now, app, 0, count);
        assert!(screen(&s, 54, 22).contains(&format!("Entry {count:03}")));
        assert_selected(&s, now, app, count);
    }
}

#[test]
fn empty_continuation_keeps_the_last_row_and_refresh_can_discover_more() {
    for (app, count) in [(App::Links, 25), (App::Notes, 100)] {
        let (mut s, now) = reading_panel(app);
        reply(&mut s, now, app, 0, count);
        s.handle_key(Key::End);
        let _ = screen(&s, 54, 22);
        s.handle_key(Key::PageDown);
        let loading = screen(&s, 54, 22);
        assert!(
            loading.contains(&format!("Entry {count:03}")) && loading.contains("Loading more"),
            "{loading}"
        );
        reply(&mut s, now, app, count, 0);
        let image = if app == App::Links {
            "scroll-links-end.svg"
        } else {
            "scroll-notes-end.svg"
        };
        let end = checkpoint(&s, 54, image);
        assert!(
            end.contains(&format!("Entry {count:03}")) && end.contains("End of list"),
            "{end}"
        );
        for key in [Key::PageDown, Key::Down] {
            s.handle_key(key);
        }
        s.handle_mouse(mouse(Mouse::ScrollDown, 6, 6));
        assert!(s.panel_request(now, true).is_none());
        assert_selected(&s, now, app, count);
        s.handle_key(Key::Char('r'));
        reply(&mut s, now, app, 0, count);
        s.handle_key(Key::Down);
        reply(&mut s, now, app, count, 1);
        assert_selected(&s, now, app, count + 1);
    }
}

#[test]
fn empty_or_failed_library_reply_cannot_restore_another_scopes_notes() {
    use vapor_tui::app::panel::{Answer, Request};
    let (mut s, now) = reading_panel(App::Notes);
    reply(&mut s, now, App::Notes, 0, 0);
    s.handle_key(Key::Char('a'));
    scoped_reply(&mut s, now, "/v1/notes/library", None, |_| {
        Some(notes(1, 100, "former"))
    });
    s.handle_key(Key::End);
    assert!(screen(&s, 54, 22).contains("Entry 100"));
    s.handle_key(Key::PageDown);
    let pending = s.panel_request(now, true).unwrap();
    let Request::Reader(query) = &*pending else {
        panic!()
    };
    let mut failed = s.clone();
    failed.finish_panel(&pending, None);
    let denied = screen(&failed, 54, 22);
    assert!(
        denied.contains("Unavailable") && !denied.contains("Entry "),
        "{denied}"
    );
    failed.handle_key(Key::Enter);
    assert!(failed.panel_request(now, true).is_none());

    s.handle_key(Key::Esc);
    reply(&mut s, now, App::Notes, 0, 0);
    s.finish_panel(
        &pending,
        query.answer(br#"{"notes":[]}"#).map(Answer::Reader),
    );
    let back = screen(&s, 54, 22);
    assert!(
        back.contains("No notes in this session") && !back.contains("Entry "),
        "{back}"
    );
}
