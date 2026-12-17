// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    GraphicsMode, Instant, KeyCode as Key, TuiState, checkpoint, click_label, reading_panel,
    support, ui,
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
    load(&mut state, now);
    (state, now)
}

fn load(state: &mut TuiState, now: Instant) {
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
                body: SKETCH.into(),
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
    load(&mut state, now);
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
