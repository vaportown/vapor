// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use serde_json::json;
use vapor_proto::panel::Panel;
use vapor_tui::app::panel::{Answer, Request};

const ITEM: &str = "0123456789abcdef0123456789abcdef";
const URL: &str = "https://example.org/guide";
const READ: &str = "/v1/links/read";
const SEARCH: &str = "/v1/links/search";

fn open_turn() -> (TuiState, Instant) {
    let mut task = host_session("studio");
    bind_summary(&mut task);
    let mut state = compact_sessions(vec![task]);
    state.enable_session_input(true);
    let read = state.summary_query("studio", &["shared".into()]).unwrap();
    let rows = serde_json::from_value(json!({
        "host_id":"studio","sessions":[{
            "task_id":"shared","session_id":"wrapper","source":"supplied_digests",
            "trail_session_id":"codex:22635b11502532f4bbc60355",
            "chapter":{"first_turn":1,"last_turn":2,"summary":"Verified the sources."},
            "latest_turn":{"turn":2,"exchange_id":"e_22635b11502532f4bbc60355","summary":"The guide is ready."}
        }]
    })).unwrap();
    assert!(state.apply_session_summaries(&read, Some(rows)));
    state.handle_key(KeyCode::Enter);
    state.handle_key(KeyCode::Char('i'));
    state.paste_reply("Check the index later");
    state.handle_key(KeyCode::Esc);
    let Some(TuiAction::ReadOriginal(query)) = state.handle_key(KeyCode::Char('x')) else {
        panic!()
    };
    let text = format!(
        "[Guide]({URL}) and [Map](vapor://library/{ITEM}#page-2).\n\n{}\n\nReturn here.",
        "Evidence. ".repeat(650)
    );
    let original = serde_json::from_value(json!({
        "state":"ready","host_id":"studio","task_id":"shared","session_id":"wrapper",
        "trail_session_id":"codex:22635b11502532f4bbc60355","turn":2,
        "exchange_id":"e_22635b11502532f4bbc60355","source_revision":"a".repeat(64),
        "response":text,"attachments":[]
    }))
    .unwrap();
    state.finish_original(&query, Some(original));
    let now = Instant::now();
    let panel = state.panel_request(now, true).unwrap();
    let Request::Read(subject) = &*panel else {
        panic!()
    };
    state.finish_panel(
        &panel,
        Some(Answer::Panel(Panel {
            subject: subject.clone(),
            revision: 5,
            focus: None,
            tabs: vec![],
        })),
    );
    (state, now)
}

fn article() -> serde_json::Value {
    json!({"id":ITEM,"url":URL,"title":"Shelf guide","format":"article","summary":"",
        "markdown":"Saved article text","kept":true,"revision":1})
}

// spec[verify library.reader.open] spec[verify library.reader.chip]
#[test]
fn a_session_chip_returns_to_the_same_turn_and_rechecks_the_destination() {
    let (mut state, now) = open_turn();
    state.set_terminal_width(39);
    let _ = checkpoint(&state, 39, "chip-open.svg");
    state.handle_key(KeyCode::End);
    let before = checkpoint(&state, 39, "chip-turn.svg");
    assert!(
        before.contains("Guide")
            && before.contains("example.org")
            && before.contains("Return here."),
        "{before}"
    );
    assert!(state.panel_request(now, true).is_none());
    click_label(&mut state, &before, "Guide");
    reading_reply(&mut state, now, SEARCH, |q| {
        assert_eq!(q["filter"]["q"], URL);
        assert_eq!(q["semantic"], false);
        Some(
            json!({"hits":[{"item":{"url":"https://example.org/guide-other","id":"other"}},{"item":article()}]}),
        )
    });
    reading_reply(&mut state, now, READ, |q| {
        assert_eq!(q["id"], ITEM);
        Some(article())
    });
    let page = checkpoint(&state, 39, "chip-reader.svg");
    assert!(
        page.contains("Saved article text")
            && page.contains("Esc list")
            && page.matches("b Back").count() == 1
            && page.contains("Space collapse")
            && !page.contains("p pin"),
        "{page}"
    );
    click_label(&mut state, &page, "Back");
    assert_eq!(checkpoint(&state, 39, "chip-return.svg"), before);
    state.handle_key(KeyCode::F(7));
    // Ignore a press from the previous frame after selecting Map.
    click_label(&mut state, &before, "Guide");
    assert!(state.panel_request(now, true).is_none());
    state.set_terminal_width(132);
    let wide = checkpoint(&state, 132, "chip-wide.svg");
    assert!(wide.contains("Map"), "{wide}");
    state.handle_key(KeyCode::Char('l'));
    reading_reply(&mut state, now, READ, |_| None);
    let absent = checkpoint(&state, 132, "chip-offline.svg");
    assert!(
        absent.contains("Unavailable")
            && absent.contains("retry")
            && !absent.contains("Saved article text"),
        "{absent}"
    );
    state.handle_key(KeyCode::Char('r'));
    reading_reply(&mut state, now, READ, |q| {
        assert_eq!(q["id"], ITEM);
        let mut value = article();
        value["format"] = json!("pdf");
        value["markdown"] = json!("First page\u{c}Second page");
        Some(value)
    });
    let pdf = checkpoint(&state, 132, "chip-pdf.svg");
    assert!(
        pdf.contains("Second page") && !pdf.contains("First page"),
        "{pdf}"
    );
    state.handle_key(KeyCode::Esc);
    reading_reply(&mut state, now, "/v1/links/list", |_| {
        Some(json!({"hits":[]}))
    });
    state.handle_key(KeyCode::Char('/'));
    for key in [
        KeyCode::Char('b'),
        KeyCode::Char('v'),
        KeyCode::Char('+'),
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Left,
        KeyCode::Right,
    ] {
        state.handle_key(key);
    }
    let search = checkpoint(&state, 132, "chip-search.svg");
    assert!(
        search.contains("bv+")
            && search.contains("‹ Back")
            && search.contains("Ctrl+U clear")
            && !search.contains("b Back")
            && !search.contains("p pin")
            && !search.contains("Del close"),
        "{search}"
    );
    state.handle_key(KeyCode::Esc);
    let list = checkpoint(&state, 132, "chip-search-cancelled.svg");
    assert!(!list.contains("bv+") && list.contains("b Back"), "{list}");
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(KeyCode::Char('/'));
    state.handle_key(KeyCode::Char('b'));
    let second = checkpoint(&state, 132, "chip-search-back.svg");
    click_label(&mut state, &second, "Back");
    assert_eq!(checkpoint(&state, 132, "chip-pdf-return.svg"), wide);
    state.handle_key(KeyCode::Char('i'));
    let reopened = checkpoint(&state, 132, "chip-draft.svg");
    assert!(reopened.contains("Check the index later"), "{reopened}");
}

// spec[verify library.reader.open]
#[test]
fn a_chip_never_guesses_or_displays_another_article_on_mismatch() {
    let (mut state, now) = open_turn();
    let _ = checkpoint(&state, 54, "chip-start.svg");
    state.handle_key(KeyCode::Char('l'));
    reading_reply(&mut state, now, SEARCH, |_| {
        Some(json!({"hits":[{"item":article()}]}))
    });
    reading_reply(&mut state, now, READ, |_| {
        let mut wrong = article();
        wrong["url"] = json!("https://example.org/guide-other");
        Some(wrong)
    });
    let rejected = checkpoint(&state, 54, "chip-refused.svg");
    assert!(
        !rejected.contains("Saved article text") && rejected.contains("Unavailable"),
        "{rejected}"
    );
    state.handle_key(KeyCode::Char('b'));
    state.handle_key(KeyCode::Char('l'));
    let late = state.panel_request(now, true).unwrap();
    state.update_tasks(vec![host_session("studio-b")]);
    state.finish_panel(&late, None);
    let changed = checkpoint(&state, 54, "chip-changed.svg");
    assert!(
        !changed.contains("Guide")
            && !changed.contains("example.org")
            && !changed.contains("Saved article text"),
        "{changed}"
    );
}

// spec[verify library.reader.open]
#[test]
fn a_withdrawn_turn_closes_its_reader_before_a_late_article_arrives() {
    let (mut state, now) = open_turn();
    let summary = state.summary_query("studio", &["shared".into()]).unwrap();
    let _ = checkpoint(&state, 54, "chip-withdraw-start.svg");
    state.handle_key(KeyCode::Char('l'));
    reading_reply(&mut state, now, SEARCH, |_| {
        Some(json!({"hits":[{"item":article()}]}))
    });
    let pending = state.panel_request(now, true).unwrap();
    let Request::Reader(query) = &*pending else {
        panic!()
    };
    assert_eq!(query.post().unwrap().0, READ);
    let bytes = serde_json::to_vec(&article()).unwrap();
    let late = Answer::Reader(query.answer(&bytes).unwrap());
    assert!(!state.apply_session_summaries(&summary, None));
    state.finish_panel(&pending, Some(late));
    let closed = checkpoint(&state, 54, "chip-withdrawn.svg");
    assert!(
        !closed.contains("Saved article text")
            && !closed.contains("b Back")
            && !closed.contains("Guide"),
        "{closed}"
    );
    state.handle_key(KeyCode::Char('i'));
    let reply = checkpoint(&state, 54, "chip-withdraw-draft.svg");
    assert!(reply.contains("Check the index later"), "{reply}");
}
