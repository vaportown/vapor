// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Follow the keyboard owner across the grid, editor, picker and compact detail.
use super::{
    KeyCode, TuiAction, TuiState, checkpoint, compact_sessions, host_session, session_frame,
    support, ui,
};
use std::time::Instant;

// spec[verify ui.focus.navigation] spec[verify ui.action.gesture]
#[test]
fn tab_focuses_a_visible_forum_thread_without_opening_it() {
    use KeyCode as Key;
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use serde_json::json;
    let mut state = compact_sessions(vec![]);
    state.handle_key(Key::Char('3'));
    let list = |prefix: &str| {
        let items: Vec<_> = (1..=40)
            .map(|i| json!({"id":format!("{prefix}-{i}"),"title":format!("Thread {i:02}"),"subtitle":"One reply"}))
            .collect();
        serde_json::from_value(json!({
            "kind":"section_list","sections":[{"id":"threads","title":"Threads","items":items}]
        }))
        .unwrap()
    };
    state.set_forum_page(Some(list("trip")));
    assert!(session_frame(&state).contains("Thread 01"));
    state.handle_key(Key::PageDown);
    let reading = checkpoint(&state, 54, "scroll-index-read.svg");
    assert!(
        reading.contains("Tab focus") && !reading.contains("Thread 01"),
        "{reading}"
    );
    let (row, line) = reading
        .lines()
        .enumerate()
        .find(|(_, s)| s.contains("Tab focus"))
        .unwrap();
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: line.split_once("Tab focus").unwrap().0.chars().count() as u16,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    };
    let first = reading
        .lines()
        .find_map(|s| s.split_once("Thread "))
        .unwrap()
        .1;
    let number = first[..2].parse::<usize>().unwrap();
    assert!(number > 1);
    assert_eq!(state.handle_key(Key::Enter), None);
    assert_eq!(state.forum_selection, 0);
    let mut refreshed = state.clone();
    refreshed.set_forum_page(Some(list("replacement")));
    refreshed.handle_key(Key::Tab);
    assert_eq!(refreshed.handle_mouse(click), None);
    assert_eq!(refreshed.forum_selection, 0);
    assert_eq!(refreshed.handle_key(Key::Enter), None);
    let mut moved = state.clone();
    moved.handle_key(Key::PageDown);
    moved.handle_key(Key::Tab);
    assert_eq!(moved.forum_selection, 0);
    assert_eq!(moved.handle_key(Key::Enter), None);
    let mut pointer = state.clone();
    assert_eq!(pointer.handle_mouse(click), None);
    assert_eq!(pointer.forum_selection, number - 1);
    assert_eq!(state.handle_key(Key::Tab), None);
    assert_eq!(state.forum_selection, number - 1);
    // Buffered Enter must wait until the new highlight has actually appeared.
    assert_eq!(state.handle_key(Key::Enter), None);
    let focused = checkpoint(&state, 54, "scroll-index-focus.svg");
    assert!(
        focused.contains("Enter open") && !focused.contains("Tab focus"),
        "{focused}"
    );
    assert_eq!(state.handle_key(Key::Enter), Some(TuiAction::LoadForum));
    assert_eq!(state.forum_thread, Some(format!("trip-{number}")));
    use vapor_tui::app::workspace_read::Destination;
    let detail = Destination::forum(&mut state);
    detail.clear_loading(&mut state);
    state.set_forum_page(Some(serde_json::from_value(json!({
        "kind":"thread_view","title":"Trip notes","thread_id":format!("trip-{number}"),
        "status":"open","posts":[{"id":"post","author":"Studio","created_at_secs":1,"body":"Ready."}]
    })).unwrap()));
    assert!(session_frame(&state).contains("Ready."));
    assert_eq!(state.handle_key(Key::Esc), Some(TuiAction::LoadForum));
    let back = Destination::forum(&mut state);
    back.clear_loading(&mut state);
    let mut reordered = state.clone();
    state.set_forum_page(Some(list("trip")));
    assert_eq!(state.handle_key(Key::Enter), None);
    let restored = checkpoint(&state, 54, "scroll-index-return.svg");
    assert_eq!(restored, focused);

    let mut updated = list("trip");
    let vapor_proto::ViewNode::SectionList { sections } = &mut updated else {
        unreachable!()
    };
    let items = &mut sections[0].items;
    let last = items.pop().unwrap();
    items.insert(0, last);
    reordered.set_forum_page(Some(updated.clone()));
    assert_eq!(reordered.forum_selection, number);
    // A second update before paint must keep the pending row.
    reordered.set_forum_page(Some(updated));
    // The numeric range in the header advances, the visible rows stay put.
    let returned = session_frame(&reordered);
    let original = session_frame(&state);
    let body = |text: &str| text.chars().skip(54 * 4).collect::<String>();
    assert_ne!(returned, original);
    assert_eq!(body(&returned), body(&original));
    reordered.set_forum_page(Some(list("other")));
    assert_eq!(reordered.handle_key(Key::Enter), None);
    assert!(reordered.forum_thread.is_none());
}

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
