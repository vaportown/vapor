// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    GraphicsMode, Instant, KeyCode as Key, TuiState, checkpoint, click_label, reading_panel,
    reading_reply, support, ui,
};
use vapor_proto::{ThreadPostNode, ViewNode, panel::App};
use vapor_tui::app::panel::Answer;

pub(super) const SKETCH: &str = r#"```vapor-sketch
{"layout":"sketch","id":"meeting","width":740,"height":218,"ariaLabel":"Review the draft before saving it to a session.",
"items":[{"kind":"box","x":44,"y":54,"width":214,"height":90,"copies":2,"text":"Draft"},
{"kind":"arrow","points":[[284,99],[430,99]]},
{"kind":"label","x":356,"y":58,"size":26,"text":"Review"},
{"kind":"pill","x":462,"y":54,"width":245,"height":90,"color":"purple","text":"Notes"}]}
```"#;

fn illustrated() -> (TuiState, Instant) {
    let (mut state, now) = reading_panel(App::Forum);
    load(&mut state, now, SKETCH);
    (state, now)
}

fn load(state: &mut TuiState, now: Instant, body: &str) {
    let index = state.panel_request(now, true).unwrap();
    state.finish_panel(
        &index,
        Some(Answer::Forum(ViewNode::SectionList {
            sections: vec![serde_json::from_value(serde_json::json!({
            "id":"threads","title":"Threads","items":[{"id":"meeting","title":"Meeting review"}]
        })).unwrap()],
        })),
    );
    state.handle_key(Key::Enter);
    let page = state.panel_request(now, true).unwrap();
    state.finish_panel(
        &page,
        Some(Answer::Forum(ViewNode::ThreadView {
            thread_id: "meeting".into(),
            title: "Meeting review".into(),
            status: "open".into(),
            next: None,
            start: None,
            posts: vec![ThreadPostNode {
                id: "illustration".into(),
                author: "Guide".into(),
                body: body.into(),
                created_at_secs: 1,
                badge: None,
            }],
        })),
    );
}

// spec[verify forum.page.diagrams] spec[verify ui.terminal.reflow]
#[test]
fn inspect_a_sketch_without_leaving_or_editing_the_session() {
    let (mut state, now) = illustrated();
    state.set_terminal_width(30);
    state.draft = "Saved draft".into();
    let original = checkpoint(&state, 30, "forum-full-start.svg");
    assert!(
        original.contains("f Full") && original.contains("Meeting review"),
        "{original}"
    );
    state.handle_key(Key::Char('f'));
    let compact = checkpoint(&state, 30, "forum-full-description.svg");
    assert!(
        compact.contains("Review the draft")
            && compact.contains("Tab Source")
            && compact.contains("Esc Back")
            && compact.contains("q Quit")
            && !compact.contains("items"),
        "{compact}"
    );
    for key in [
        Key::Char('i'),
        Key::Char('x'),
        Key::F(2),
        Key::Char('/'),
        Key::Char('v'),
        Key::Enter,
    ] {
        assert!(state.handle_key(key).is_none());
    }
    state.paste_reading("Never insert this");
    state.set_terminal_width(128);
    state.graphics_mode = GraphicsMode::KittyGraphics;
    let picture = support::sized_surface(128, 38, "forum-full-picture.svg", |f| {
        ui::draw_frame(f, &state)
    });
    assert!(
        picture.contains("Draft")
            && picture.contains("Notes")
            && picture.contains('→')
            && !picture.contains("Reply to session"),
        "{picture}"
    );
    assert!(ui::render_kitty_overlay(&state, ratatui::layout::Rect::new(0, 0, 128, 38)).is_none());
    state.handle_key(Key::Tab);
    let code = checkpoint(&state, 128, "forum-full-source.svg");
    assert!(
        code.contains("vapor-sketch") && code.contains("items") && code.contains("Tab View"),
        "{code}"
    );
    state.set_terminal_width(30);
    state.graphics_mode = GraphicsMode::UnicodeTruecolor;
    let top = support::sized_surface(30, 13, "forum-full-source-top.svg", |f| {
        ui::draw_frame(f, &state)
    });
    assert!(
        top.contains("Meeting review") && top.contains("↑↓") && !top.contains("Notes"),
        "{top}"
    );
    state.handle_key(Key::End);
    let end = support::sized_surface(30, 13, "forum-full-end.svg", |f| ui::draw_frame(f, &state));
    assert!(
        end.contains("Notes") && !end.contains("Meeting review"),
        "{end}"
    );
    click_label(&mut state, &end, "Tab View");
    assert_eq!(checkpoint(&state, 30, "forum-full-reading.svg"), compact);
    state.handle_key(Key::Esc);
    assert_eq!(checkpoint(&state, 30, "forum-full-back.svg"), original);
    assert_eq!(state.draft, "Saved draft");
    assert!(state.panel_request(now, true).is_none());
}

#[test]
fn a_button_belongs_to_one_visible_page_and_withdrawal_closes_the_reader() {
    let (mut state, now) = illustrated();
    state.set_terminal_width(128);
    let original = checkpoint(&state, 128, "forum-full-pinned.svg");
    assert!(
        original.contains("f Full")
            && original.contains("Meeting review")
            && !original.contains("Notes"),
        "{original}"
    );
    state.handle_key(Key::Esc);
    load(&mut state, now, SKETCH);
    click_label(&mut state, &original, "f Full");
    assert_eq!(checkpoint(&state, 128, "forum-full-replaced.svg"), original);
    click_label(&mut state, &original, "f Full");
    let opened = checkpoint(&state, 128, "forum-full-reopened.svg");
    assert!(
        opened.contains("Tab Source") && !opened.contains("Reply to session"),
        "{opened}"
    );
    assert!(state.panel_request(now, false).is_none());
    click_label(&mut state, &opened, "Tab Source");
    let closed = checkpoint(&state, 128, "forum-full-withdrawn.svg");
    assert!(
        closed.contains("Reply to session")
            && !closed.contains("Tab Source")
            && !closed.contains("Meeting review")
            && !closed.contains("vapor-sketch"),
        "{closed}"
    );
}

// spec[verify library.reader.open] spec[verify library.reader.chip]
#[test]
fn full_page_citations_follow_only_the_current_reading_and_survive_a_lost_read() {
    let (mut state, now) = reading_panel(App::Forum);
    state.set_terminal_width(30);
    let body = format!(
        "{SKETCH}\n\n[Trip](vapor://library/11111111111111111111111111111111) [Guide](vapor://library/22222222222222222222222222222222)"
    );
    load(&mut state, now, &body);
    let pinned = checkpoint(&state, 30, "forum-links-pinned.svg");
    click_label(&mut state, &pinned, "f Full");
    let first = checkpoint(&state, 30, "forum-links-first.svg");
    assert!(
        first.contains("l Links · Trip")
            && first.contains("F7 next")
            && first.contains("Review the draft"),
        "{first}"
    );
    state.handle_key(Key::F(7));
    click_label(&mut state, &first, "l Links");
    assert!(state.panel_request(now, true).is_none());
    let next = checkpoint(&state, 30, "forum-links-next.svg");
    assert!(next.contains("l Links · Guide"), "{next}");
    state.handle_key(Key::Tab);
    click_label(&mut state, &next, "l Links");
    let code = checkpoint(&state, 30, "forum-links-code.svg");
    assert!(
        code.contains("Tab View") && !code.contains("l Links") && !code.contains("F7 next"),
        "{code}"
    );
    state.handle_key(Key::F(7));
    state.handle_key(Key::Char('l'));
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(Key::Tab);
    state.set_terminal_width(128);
    let wide = checkpoint(&state, 128, "forum-links-wide.svg");
    assert!(
        wide.contains("l Links · Guide") && wide.contains("Draft") && wide.contains("Notes"),
        "{wide}"
    );
    click_label(&mut state, &wide, "l Links");
    reading_reply(&mut state, now, "/v1/links/read", |q| {
        assert_eq!(q["id"], "22222222222222222222222222222222");
        Some(serde_json::json!({
            "id":"11111111111111111111111111111111","url":"https://example.org/trip",
            "title":"Unrelated article","format":"article","markdown":"Private contents",
            "summary":"","kept":true,"revision":1
        }))
    });
    assert!(super::chapter_frame_at(&state, 128).contains("b Back"));
    for c in ['i', 'x'] {
        assert_eq!(state.handle_key(Key::Char(c)), None);
    }
    let missing = checkpoint(&state, 128, "forum-links-missing.svg");
    assert!(
        missing.contains("Unavailable")
            && missing.contains("b Back")
            && !missing.contains("i Reply")
            && !missing.contains("Private contents"),
        "{missing}"
    );
    click_label(&mut state, &missing, "b Back");
    assert_eq!(checkpoint(&state, 128, "forum-links-return.svg"), wide);
    state.handle_key(Key::Char('l'));
    let pending = state.panel_request(now, true).unwrap();
    let vapor_tui::app::panel::Request::Reader(q) = &*pending else {
        panic!()
    };
    let old = q
        .answer(
            &serde_json::to_vec(&serde_json::json!({
                "id":"22222222222222222222222222222222", "url":"https://example.org/guide",
                "title":"Guide","format":"article","markdown":"Private contents",
                "summary":"","kept":true,"revision":1
            }))
            .unwrap(),
        )
        .unwrap();
    assert!(state.panel_request(now, false).is_none());
    state.finish_panel(&pending, Some(Answer::Reader(old)));
    let withdrawn = checkpoint(&state, 128, "forum-links-withdrawn.svg");
    assert!(
        withdrawn.contains("Reply to session")
            && !withdrawn.contains("Private contents")
            && !withdrawn.contains("Meeting review")
            && !withdrawn.contains("b Back"),
        "{withdrawn}"
    );
}
