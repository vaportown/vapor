// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Follow the keyboard owner across the grid, editor, picker and compact detail.
use super::{
    KeyCode, TuiAction, TuiState, checkpoint, compact_sessions, host_session, session_frame,
    support, ui,
};
use std::time::Instant;

// spec[verify ui.terminal.responsive] spec[verify ui.navigation.compact-detail]
// spec[verify ui.focus.navigation] spec[verify ui.focus.prompt]
#[test]
fn keyboard_focus_follows_the_editor_grid_and_picker_across_resizes() {
    use vapor_proto::panel::Panel;
    use vapor_proto::session_input::{Availability, Target};
    use vapor_tui::app::{
        panel::{Answer, Request},
        reply::{InputRequest, InputResponse},
    };
    let mut state = compact_sessions(vec![host_session("north"), host_session("south")]);
    state.enable_session_input(true);
    state.set_terminal_width(118);
    let grid = checkpoint(&state, 118, "keys-grid.svg");
    assert!(
        grid.contains("Tab reply") && grid.contains("←↑↓→ move"),
        "{grid}"
    );
    let edit = |state: &mut TuiState, key, host: &str| {
        let Some(TuiAction::SessionInput(read)) = state.handle_key(key) else {
            panic!("reply")
        };
        let InputRequest::Read(subject) = &*read else {
            panic!()
        };
        assert_eq!(subject.host_id, host);
        // One online host, one unavailable. Neither move may send a prompt.
        let answer = (host == "north").then(|| {
            InputResponse::Offer(Availability {
                prompt_revision: 1,
                target: Target {
                    subject: subject.clone(),
                    instance: "a".repeat(32),
                    generation: "b".repeat(32),
                },
                idle: true,
            })
        });
        state.finish_session_input(&read, answer);
    };
    edit(&mut state, KeyCode::Tab, "north");
    state.paste_reply("Run tests");
    state.handle_key(KeyCode::Left);
    state.handle_key(KeyCode::Right);
    state.handle_key(KeyCode::Left);
    for _ in 0..4 {
        state.handle_key(KeyCode::Left);
    }
    let draft = checkpoint(&state, 118, "keys-edit.svg");
    assert!(
        draft.contains("Run tests") && draft.contains("Tab grid") && draft.contains("Enter reply"),
        "{draft}"
    );
    assert_eq!(state.selected_task().unwrap().title, "north");
    assert!(state.handle_key(KeyCode::Esc).is_none());
    assert!(state.handle_key(KeyCode::Right).is_none());
    let other = checkpoint(&state, 118, "keys-other.svg");
    assert!(
        other.contains("i Reply to session") && !other.contains("Run tests"),
        "{other}"
    );
    edit(&mut state, KeyCode::Char('i'), "south");
    state.paste_reply("Read the guide");
    state.handle_key(KeyCode::Tab);
    state.handle_key(KeyCode::Left);
    edit(&mut state, KeyCode::Char('i'), "north");
    state.paste_reply("all ");
    let back = checkpoint(&state, 118, "keys-return.svg");
    assert!(
        back.contains("Run all tests") && !back.contains("Read the guide"),
        "{back}"
    );
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Right);
    state.set_terminal_width(30);
    assert!(!state.detail_open);
    state.handle_key(KeyCode::Home);
    assert_eq!(state.selected_task().unwrap().title, "north");
    state.handle_key(KeyCode::End);
    let list = checkpoint(&state, 30, "keys-list.svg");
    assert_eq!(state.selected_task().unwrap().title, "south");
    assert!(list.contains("Enter detail"), "{list}");
    state.handle_key(KeyCode::Enter);
    let now = Instant::now();
    let read = state.panel_request(now, true).unwrap();
    let Request::Read(subject) = &*read else {
        panic!()
    };
    assert_eq!(subject.host_id, "south");
    let panel = Panel::initial(subject.clone());
    state.finish_panel(&read, Some(Answer::Panel(panel)));
    state.handle_key(KeyCode::Char('+'));
    for key in [
        KeyCode::Down,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Char('i'),
        // An Enter queued before painting must not activate a hidden choice.
        KeyCode::Enter,
    ] {
        assert!(state.handle_key(key).is_none());
    }
    assert!(!matches!(
        state.panel_request(now, true).as_deref(),
        Some(Request::Set(_))
    ));
    let picker = support::sized_surface(30, 14, "keys-picker.svg", |f| ui::draw_frame(f, &state));
    assert!(
        picker.contains("›◇  Custom apps") && picker.contains("Enter choose"),
        "{picker}"
    );
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Esc);
    edit(&mut state, KeyCode::Char('i'), "south");
    let returned = checkpoint(&state, 30, "keys-compact.svg");
    assert!(
        returned.contains("Forum")
            && returned.contains("Read the guide")
            && !returned.contains("Run all tests"),
        "{returned}"
    );
}

#[test]
fn a_parked_reply_is_withdrawn_when_the_origin_is_replaced_or_ambiguous() {
    let original = host_session("north");
    let mut changed = original.clone();
    changed.session_id = Some(vapor_proto::SessionId("replacement".into()));
    for mut rows in [
        vec![changed.clone()],
        vec![original.clone(), changed],
        vec![],
    ] {
        let normal = vec![original.clone(), host_session("south")];
        let mut state = compact_sessions(normal.clone());
        state.enable_session_input(true);
        state.handle_key(KeyCode::Enter);
        state.handle_key(KeyCode::Char('i'));
        state.paste_reply("Keep private");
        state.handle_key(KeyCode::Esc);
        state.handle_key(KeyCode::Esc);
        state.handle_key(KeyCode::End);
        assert_eq!(state.selected_task().unwrap().title, "south");
        rows.push(host_session("south"));
        state.update_tasks(rows);
        state.update_tasks(normal);
        state.handle_key(KeyCode::Home);
        state.handle_key(KeyCode::Enter);
        assert_eq!(state.selected_task().unwrap().title, "north");
        assert!(session_frame(&state).contains("i Reply to session"));
        state.handle_key(KeyCode::Char('i'));
        assert!(!session_frame(&state).contains("Keep private"));
    }
}

#[test]
fn keyboard_preserves_the_typed_prompt_and_undo_across_search() {
    let mut state = compact_sessions(vec![host_session("north")]);
    state.handle_key(KeyCode::Char('n'));
    state.paste_draft("Review the guide");
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Char('/'));
    state.handle_key(KeyCode::Char('z'));
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Char('n'));
    assert_eq!(state.draft, "Review the guide");
    let draft = checkpoint(&state, 54, "keys-new.svg");
    assert!(draft.contains("Review the guide"), "{draft}");
    state.handle_modified_key(KeyCode::Char('z'), crossterm::event::KeyModifiers::CONTROL);
    assert!(state.draft.is_empty());
}
