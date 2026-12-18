// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    chapter_frame_at, checkpoint, click_label, reading_panel, reading_reply, session_frame,
};
use crossterm::event::{KeyCode as Key, KeyModifiers as Mods};
use serde_json::{Value, json};
use std::time::Instant;
use vapor_proto::panel::App;
use vapor_tui::TuiState;

fn article(pdf: bool) -> (TuiState, Instant, Value) {
    let (mut state, now) = reading_panel(App::Links);
    state.draft = "private prompt".into();
    let item = json!({
        "id": "b".repeat(32), "revision": 8, "url":"https://example.org/tides",
        "title":"Harbour guide", "summary":"Excerpt · Old tide times",
        "format":if pdf {"pdf"} else {"article"},
        "markdown": if pdf {"Keep this\u{c}**Tides**\u{c}And this"} else {"**Tides**"},
        "kept":true
    });
    reading_reply(&mut state, now, "/v1/links/list", |_| {
        Some(json!({"hits":[{"item":item}]}))
    });
    state.handle_key(Key::Enter);
    reading_reply(&mut state, now, "/v1/links/read", |_| Some(item.clone()));
    if pdf {
        state.handle_key(Key::Char('>'));
        reading_reply(&mut state, now, "/v1/links/read", |_| Some(item.clone()));
    }
    (state, now, item)
}

fn review(state: &mut TuiState) {
    state.handle_modified_key(Key::Char('s'), Mods::CONTROL);
}

fn changed(mut item: Value, text: &str) -> Value {
    item["revision"] = 9.into();
    item["markdown"] = text.into();
    item["summary"] = "".into();
    item
}

// spec[verify library.reader.markdown]
#[test]
fn edit_the_visible_pdf_page_without_replacing_the_other_pages_or_the_prompt() {
    let (mut s, now, item) = article(true);
    let read = checkpoint(&s, 30, "links-edit-page.svg");
    assert!(read.contains("e Edit") && read.contains("p2/3"), "{read}");
    click_label(&mut s, &read, "e Edit");
    s.handle_key(Key::Enter);
    s.paste_reading("Café 19:30");
    s.handle_modified_key(Key::Char('z'), Mods::CONTROL);
    assert!(!session_frame(&s).contains("Café"));
    s.handle_modified_key(Key::Char('y'), Mods::CONTROL);
    let draft = checkpoint(&s, 30, "links-edit-source.svg");
    assert!(
        draft.contains("**Tides**") && draft.contains("Café 19:30") && draft.contains("p2/3"),
        "{draft}"
    );
    assert!(!draft.contains("Keep this") && !draft.contains("And this"));
    assert!(s.panel_request(now, true).is_none());
    review(&mut s);
    s.handle_key(Key::Enter);
    assert!(s.panel_request(now, true).is_none());
    let confirm = checkpoint(&s, 128, "links-edit-review.svg");
    assert!(
        confirm.contains("Enter save")
            && confirm.contains("summary")
            && confirm.contains("p2/3")
            && confirm.contains("Harbour guide"),
        "{confirm}"
    );
    click_label(&mut s, &confirm, "Enter save");
    let text = "Keep this\u{c}**Tides**\nCafé 19:30\u{c}And this";
    reading_reply(&mut s, now, "/v1/links/edit", |q| {
        assert_eq!(q["id"], item["id"]);
        assert_eq!(q["revision"], 8);
        assert_eq!(q["edit"], json!({"markdown":text}));
        Some(changed(item, text))
    });
    let saved = checkpoint(&s, 30, "links-edit-saved.svg");
    assert!(
        saved.contains("p2/3") && saved.contains("Café 19:30") && saved.contains("Saved"),
        "{saved}"
    );
    assert!(!saved.contains("**Tides**"));
    assert_eq!(s.draft, "private prompt");
    assert!(s.panel_request(now, true).is_none());
}

#[test]
fn a_lost_reply_requires_a_read_before_any_retry() {
    let (mut s, now, item) = article(false);
    let read = session_frame(&s);
    assert!(read.contains("e Edit"), "{read}");
    s.handle_key(Key::Char('e'));
    s.paste_reading(" nearby");
    review(&mut s);
    let confirm = session_frame(&s);
    assert!(confirm.contains("Enter save"), "{confirm}");
    assert!(!chapter_frame_at(&s, 20).contains("Enter save"));
    s.handle_key(Key::Enter);
    assert!(s.panel_request(now, true).is_none());
    assert!(session_frame(&s).contains("Enter save"));
    s.handle_key(Key::Enter);
    reading_reply(&mut s, now, "/v1/links/edit", |_| None);
    let hidden = checkpoint(&s, 30, "links-edit-check.svg");
    assert!(
        hidden.contains("r Check") && !hidden.contains("nearby"),
        "{hidden}"
    );
    s.handle_key(Key::Enter);
    assert!(s.panel_request(now, true).is_none());
    s.handle_key(Key::Char('r'));
    reading_reply(&mut s, now, "/v1/links/read", |q| {
        assert_eq!(q["id"], item["id"]);
        Some(changed(item, "**Tides** nearby"))
    });
    let saved = session_frame(&s);
    assert!(
        saved.contains("Tides nearby") && saved.contains("Saved"),
        "{saved}"
    );
    assert!(s.panel_request(now, true).is_none());
}

#[test]
fn a_changed_article_cannot_receive_an_old_edit() {
    let (mut s, now, item) = article(false);
    assert!(session_frame(&s).contains("e Edit"));
    s.handle_key(Key::Char('e'));
    for input in ["\u{c}page", "\u{202e}angle", "\x1b[2J"] {
        s.paste_reading(input);
        assert!(session_frame(&s).contains("Paste skipped"));
    }
    s.paste_reading(" in the bay");
    review(&mut s);
    assert!(session_frame(&s).contains("Enter save"));
    s.handle_key(Key::Enter);
    reading_reply(&mut s, now, "/v1/links/edit", |q| {
        assert_eq!(q["edit"]["markdown"], "**Tides** in the bay");
        Some(changed(item.clone(), "A newer tide table"))
    });
    let hidden = session_frame(&s);
    assert!(
        !hidden.contains("in the bay") && !hidden.contains("newer tide"),
        "{hidden}"
    );
    s.handle_key(Key::Char('r'));
    let later = changed(item, "A newer tide table");
    reading_reply(&mut s, now, "/v1/links/read", |_| Some(later.clone()));
    let stale = checkpoint(&s, 30, "links-edit-changed.svg");
    assert!(
        stale.contains("Link changed") && stale.contains("in the bay"),
        "{stale}"
    );
    review(&mut s);
    s.handle_key(Key::Enter);
    assert!(s.panel_request(now, true).is_none());
    s.handle_modified_key(Key::Char('d'), Mods::CONTROL);
    reading_reply(&mut s, now, "/v1/links/read", |_| Some(later));
    let reopened = session_frame(&s);
    assert!(reopened.contains("A newer tide table") && !reopened.contains("in the bay"));
    assert_eq!(s.draft, "private prompt");
}

#[test]
fn only_the_painted_revision_opens_for_editing_even_if_the_markdown_looks_the_same() {
    let (mut s, now, mut item) = article(false);
    assert!(session_frame(&s).contains("e Edit"));
    let now = now + std::time::Duration::from_secs(6);
    super::refresh_links(&mut s, now, None);
    item["revision"] = 11.into();
    reading_reply(&mut s, now, "/v1/links/read", |_| Some(item));
    s.handle_key(Key::Char('e'));
    let refreshed = session_frame(&s);
    assert!(
        refreshed.contains("e Edit") && !refreshed.contains("Ctrl-S review"),
        "{refreshed}"
    );
    s.handle_key(Key::Char('e'));
    s.paste_reading(" revised");
    review(&mut s);
    assert!(session_frame(&s).contains("Enter save"));
    s.handle_key(Key::Enter);
    reading_reply(&mut s, now, "/v1/links/edit", |q| {
        assert_eq!(q["revision"], 11);
        None
    });
    assert!(s.panel_request(now, false).is_none());
    let hidden = session_frame(&s);
    assert!(
        !hidden.contains("Tides") && !hidden.contains("revised") && !hidden.contains("r Check")
    );
}

#[test]
fn only_a_confirmed_unchanged_read_can_resume_a_failed_edit() {
    let (mut s, now, item) = article(false);
    assert!(session_frame(&s).contains("e Edit"));
    s.handle_key(Key::Char('e'));
    s.paste_reading(" in July");
    review(&mut s);
    assert!(session_frame(&s).contains("Enter save"));
    s.handle_key(Key::Enter);
    reading_reply(&mut s, now, "/v1/links/edit", |_| None);
    let mut wrong = item.clone();
    wrong["id"] = "c".repeat(32).into();
    let mut other = item.clone();
    other["url"] = "https://example.org/different".into();
    for reply in [None, Some(wrong), Some(other), Some(item)] {
        let hidden = session_frame(&s);
        assert!(hidden.contains("r Check") && !hidden.contains("in July"));
        s.handle_key(Key::Char('r'));
        reading_reply(&mut s, now, "/v1/links/read", |_| reply);
    }
    let resumed = session_frame(&s);
    assert!(
        resumed.contains("draft kept") && resumed.contains("in July"),
        "{resumed}"
    );
    s.handle_key(Key::Esc);
    s.handle_modified_key(Key::Char('d'), Mods::CONTROL);
    assert!(session_frame(&s).contains("Ctrl-D discard"));
    assert!(s.panel_request(now, true).is_none());
    s.handle_key(Key::Esc);
    assert!(session_frame(&s).contains("in July"));
    s.handle_key(Key::Esc);
    assert!(session_frame(&s).contains("Ctrl-D discard"));
    s.handle_modified_key(Key::Char('d'), Mods::CONTROL);
    reading_reply(&mut s, now, "/v1/links/read", |_| None);
    assert!(!session_frame(&s).contains("in July"));
}

#[test]
fn the_document_limit_counts_the_other_pages_and_rejects_a_paste_as_a_unit() {
    let (mut s, now, item) = article(true);
    assert!(session_frame(&s).contains("e Edit"));
    s.handle_key(Key::Char('e'));
    let left = 1024 * 1024 - item["markdown"].as_str().unwrap().len();
    s.paste_reading(&"x".repeat(left + 1));
    assert!(session_frame(&s).contains("1 MiB max"));
    review(&mut s);
    assert!(session_frame(&s).contains("No changes"));
    s.handle_key(Key::Esc);
    assert!(session_frame(&s).contains("e Edit"));
    assert!(s.panel_request(now, true).is_none());
}

#[test]
fn a_paused_mission_with_the_same_id_as_a_session_updates_only_its_own_article() {
    use vapor_tui::app::panel::{Answer, Request};
    let mut s = super::compact_sessions(vec![super::host_session("studio")]);
    s.enable_session_input(true);
    s.handle_key(Key::Char('5'));
    let mission = serde_json::from_value(json!({
        "id":"shared","host":"studio","revision":7,"status":"paused",
        "brief":{"title":"Guides","instructions":"Check the links.","project":"Guides",
            "cwd":"/demo","work_class":"taste","daily_microfuel":20000000,
            "capacity_microfuel":60000000,"estimate_microfuel":10000000,"wake":{"kind":"manual"}},
        "balance_microfuel":0,"goals":[],"pending_wake":false
    }))
    .unwrap();
    s.replace_mission_page(vec![mission], vec![], false);
    s.handle_key(Key::Enter);
    let now = super::pin_reading_tab(&mut s, App::Links, "Links");
    s.handle_key(Key::Char('v'));
    let item = json!({
        "id":"b".repeat(32),"revision":8,"url":"https://example.org/tides","title":"Tides",
        "format":"article","summary":"","markdown":"Today","kept":true
    });
    let reply = |s: &mut TuiState, route: &str, value: Value| {
        let request = s.panel_request(now, true).unwrap();
        let Request::Reader(q) = &*request else {
            panic!()
        };
        let (path, bytes) = q.post().unwrap();
        let action: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(path, route);
        assert_eq!(
            action["subject"],
            json!({"kind":"mission","host_id":"studio","id":"shared"})
        );
        let result = q.answer(&serde_json::to_vec(&value).unwrap()).unwrap();
        s.finish_panel(&request, Some(Answer::Reader(result)));
        action
    };
    reply(&mut s, "/v1/links/list", json!({"hits":[{"item":item}]}));
    s.handle_key(Key::Enter);
    reply(&mut s, "/v1/links/read", item.clone());
    assert!(session_frame(&s).contains("e Edit"));
    s.handle_key(Key::Char('e'));
    s.paste_reading(" only");
    review(&mut s);
    assert!(session_frame(&s).contains("Enter save"));
    s.handle_key(Key::Enter);
    let q = reply(&mut s, "/v1/links/edit", changed(item, "Today only"));
    assert_eq!(q["edit"], json!({"markdown":"Today only"}));
    assert!(session_frame(&s).contains("Today only"));
    assert!(s.panel_request(now, true).is_none());
}

#[test]
fn review_scrolls_without_changing_the_confirmed_text() {
    let (mut s, now, item) = article(false);
    assert!(session_frame(&s).contains("e Edit"));
    s.handle_key(Key::Char('e'));
    s.paste_reading(
        "\n[Beacon](https://example.org/chart)\nFirst\nSecond\nThird\nFourth\nFifth\nLast",
    );
    review(&mut s);
    assert!(session_frame(&s).contains("Last"));
    s.handle_modified_key(Key::Home, Mods::CONTROL);
    let first = session_frame(&s);
    assert!(
        first.contains("**Tides**") && first.contains("https://example.org/chart"),
        "{first}"
    );
    s.handle_key(Key::Delete);
    s.handle_key(Key::Char('x'));
    s.paste_reading("interleaved");
    s.handle_modified_key(Key::End, Mods::CONTROL);
    let last = session_frame(&s);
    assert!(last.contains("Last") && !last.contains("interleaved"));
    s.handle_key(Key::Enter);
    let text =
        "**Tides**\n[Beacon](https://example.org/chart)\nFirst\nSecond\nThird\nFourth\nFifth\nLast";
    reading_reply(&mut s, now, "/v1/links/edit", |q| {
        assert_eq!(q["edit"]["markdown"], text);
        Some(changed(item, text))
    });
    assert!(session_frame(&s).contains("Saved"));
}

#[test]
fn a_readable_projection_never_enables_an_edit_of_ambiguous_source() {
    for (field, value) in [
        ("revision", Value::Null),
        ("id", json!("row-id")),
        ("markdown", json!("Read \u{202e}this")),
        ("markdown", json!("Read \u{c}this")),
    ] {
        let (mut s, now, mut item) = article(false);
        let now = now + std::time::Duration::from_secs(6);
        super::refresh_links(&mut s, now, None);
        item[field] = value;
        reading_reply(&mut s, now, "/v1/links/read", |_| Some(item));
        let view = session_frame(&s);
        assert!(!view.contains("e Edit"), "{view}");
        s.handle_key(Key::Char('e'));
        assert!(!session_frame(&s).contains("Ctrl-S review"));
    }
}
