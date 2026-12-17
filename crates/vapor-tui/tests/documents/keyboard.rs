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
fn keyboard_focus_keeps_session_buttons_out_of_the_note_draft() {
    use super::{activate_label, chapter_frame_at, click_label, pin_reading_tab, reading_reply};
    use KeyCode::{Char, Enter};
    use vapor_app_core::InputMode;
    use vapor_proto::panel::App;

    let mut task = host_session("studio");
    task.rex_block = Some("block-1".into());
    let mut state = compact_sessions(vec![task.clone()]);
    state.enable_session_input(true);
    state.set_terminal_width(30);
    state.handle_key(Enter);
    let now = pin_reading_tab(&mut state, App::Notes, "Notes");
    reading_reply(&mut state, now, "/v1/notes/list", |_| {
        Some(serde_json::json!({"notes":[]}))
    });
    let session = checkpoint(&state, 30, "keys-session.svg");
    assert!(
        session.contains("n New prompt") && !session.contains("n Meeting"),
        "{session}"
    );
    state.handle_key(Char('v'));
    click_label(&mut state, &session, "n New prompt");
    assert_eq!(state.editor, InputMode::Normal);
    let panel = checkpoint(&state, 30, "keys-notes.svg");
    assert!(
        panel.contains("v Session")
            && panel.contains("n Meeting")
            && panel.contains("More")
            && !panel.contains("PgDn more")
            && panel.contains("New prompt")
            && !panel.contains("n New prompt"),
        "{panel}"
    );
    let mut wide = state.clone();
    wide.set_terminal_width(128);
    let buttons = checkpoint(&wide, 128, "keys-note-buttons.svg");
    assert!(
        buttons.contains("Open in Rex")
            && !buttons.contains("o Open in Rex")
            && buttons.contains("Find sessions")
            && !buttons.contains("/ search"),
        "{buttons}"
    );
    let mut prompt = wide.clone();
    click_label(&mut prompt, &buttons, "New prompt");
    assert_eq!(prompt.editor, InputMode::Composer);
    let mut search = wide.clone();
    click_label(&mut search, &buttons, "Find sessions");
    assert_eq!(search.editor, InputMode::Search);
    assert_eq!(
        activate_label(&mut wide.clone(), &buttons, "Open in Rex"),
        Some(TuiAction::OpenInRex(Box::new(task)))
    );
    click_label(&mut wide, &buttons, "v Session");
    click_label(&mut wide, &buttons, "v Session");
    let session = checkpoint(&wide, 128, "keys-session-back.svg");
    assert!(
        session.contains("n New prompt")
            && session.contains("o Open in Rex")
            && session.contains("/ search")
            && !session.contains("n Add transcript"),
        "{session}"
    );
    state.handle_key(Char('n'));
    // A second tap on the former button must not type its shortcut into the title.
    click_label(&mut state, &panel, "n Meeting");
    click_label(&mut state, &panel, "v Session");
    for c in "n/vip".chars() {
        assert_eq!(state.handle_key(Char(c)), None);
    }
    let draft = checkpoint(&state, 30, "keys-note-title.svg");
    assert!(
        draft.contains("Title  n/vip")
            && !draft.contains("New prompt")
            && !draft.contains("i Reply")
            && !draft.contains("Enter open")
            && !draft.contains("Apps")
            && !draft.contains("Collapse")
            && draft.contains("Esc cancel")
            && draft.contains("Tab field")
            && draft.contains("2 min per segment"),
        "{draft}"
    );
    assert!(state.panel_request(now, true).is_none());

    state.set_terminal_width(128);
    let draft = chapter_frame_at(&state, 128);
    assert!(
        draft.contains("Title  n/vip")
            && !draft.contains("Open in Rex")
            && !draft.contains("Del close"),
        "{draft}"
    );
    assert!(state.draft.is_empty());
}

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
                steer_turn: None,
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
    // The header was painted before the reply took the keyboard.
    super::click_label(&mut state, &grid, "n New prompt");
    state.paste_reply("Run tests");
    state.handle_key(KeyCode::Left);
    state.handle_key(KeyCode::Right);
    state.handle_key(KeyCode::Left);
    for _ in 0..4 {
        state.handle_key(KeyCode::Left);
    }
    let draft = checkpoint(&state, 118, "keys-edit.svg");
    assert!(
        draft.contains("Run tests")
            && draft.contains("Tab grid")
            && draft.contains("Enter reply")
            && !draft.contains("New prompt")
            && !draft.contains("/ search"),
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

// spec[verify ui.focus.navigation] spec[verify ui.action.gesture]
#[test]
fn guide_scrolls_without_borrowing_the_selection_or_typing_in_the_draft() {
    use KeyCode as Key;
    use crossterm::event::{
        KeyModifiers as Mods, MouseButton::Left, MouseEvent, MouseEventKind::*,
    };
    use ratatui::{Terminal, backend::TestBackend};
    let mut state = compact_sessions(vec![host_session("north"), host_session("south")]);
    let frame = |state: &TuiState, w, h| {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| ui::draw_frame(f, state)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(w as usize)
            .map(|r| r.iter().map(|c| c.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mouse = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: Mods::NONE,
    };
    state.set_terminal_width(30);
    state.handle_key(Key::Char('n'));
    state.paste_draft("Run tests");
    state.handle_modified_key(Key::Char('?'), Mods::SHIFT);
    assert_eq!(state.draft, "Run tests?");
    state.handle_key(Key::Esc);
    state.handle_key(Key::Char('/'));
    state.handle_key(Key::Char('?'));
    assert_eq!(state.draft, "?");
    state.handle_key(Key::Esc);
    state.handle_key(Key::End);
    let before = frame(&state, 30, 13);
    let start = before.find("? Keys").expect("header shortcut") as u16;
    let click = mouse(Down(Left), start, 0);
    state.handle_mouse(MouseEvent {
        modifiers: Mods::SHIFT,
        ..click
    });
    assert_eq!(frame(&state, 30, 13), before);
    state.handle_mouse(click);
    // No stale click or command is allowed through, including before the first paint.
    state.handle_mouse(mouse(Down(Left), 0, 12));
    for key in [
        Key::Enter,
        Key::Char('2'),
        Key::Char('n'),
        Key::Char('g'),
        Key::Char('i'),
    ] {
        assert_eq!(state.handle_key(key), None);
    }
    let guide = support::sized_surface(30, 13, "keys-guide.svg", |f| ui::draw_frame(f, &state));
    assert!(
        guide.contains("j/k select")
            && guide.contains("n Open draft")
            && guide.contains("Esc back"),
        "{guide}"
    );
    let top = frame(&state, 30, 13);
    let down = mouse(ScrollDown, 5, 7);
    state.handle_mouse(MouseEvent {
        modifiers: Mods::SHIFT,
        ..down
    });
    assert_eq!(frame(&state, 30, 13), top);
    state.handle_mouse(down);
    let step = frame(&state, 30, 13);
    assert_ne!(step, top);
    let content = |screen: &str, row| {
        screen
            .lines()
            .nth(row)
            .unwrap()
            .chars()
            .take(29)
            .collect::<String>()
    };
    assert_eq!(content(&top, 2), content(&step, 1));
    state.handle_key(Key::Char('k'));
    assert_eq!(frame(&state, 30, 13), top);
    state.handle_key(Key::Char('j'));
    assert_eq!(frame(&state, 30, 13), step);
    state.handle_key(Key::PageDown);
    let page = frame(&state, 30, 13);
    assert_ne!(page, step);
    let row = page.lines().position(|line| line.ends_with('┃')).unwrap() as u16;
    state.handle_mouse(mouse(Down(Left), 29, row));
    state.handle_mouse(mouse(Drag(Left), 29, 11));
    state.handle_mouse(mouse(Up(Left), 29, 11));
    let end = support::sized_surface(30, 13, "keys-graphics.svg", |f| ui::draw_frame(f, &state));
    assert!(
        end.contains("--no-graphics")
            && end.contains("Graphics · Unicode")
            && end.contains("g use Kitty"),
        "{end}"
    );
    let bottom = frame(&state, 30, 13);
    assert!(frame(&state, 16, 6).contains("-graphics"));
    assert_eq!(frame(&state, 30, 13), bottom);
    state.handle_key(Key::PageUp);
    assert_ne!(frame(&state, 30, 13), bottom);
    state.handle_key(Key::End);
    assert_eq!(frame(&state, 30, 13), bottom);
    state.handle_key(Key::Home);
    assert_eq!(frame(&state, 30, 13), top);
    state.set_terminal_width(54);
    let wider = frame(&state, 54, 22);
    let close = wider.find("Esc back").unwrap() as u16;
    state.handle_mouse(mouse(Down(Left), close, 0));
    state.set_terminal_width(30);
    assert_eq!(frame(&state, 30, 13), before);
    state.handle_modified_key(Key::Char('?'), Mods::SHIFT);
    assert_eq!(frame(&state, 30, 13), top);
    state.handle_key(Key::F(1));
    assert_eq!(frame(&state, 30, 13), before);
    state.set_terminal_width(54);
    state.handle_key(Key::Char('n'));
    let resume = checkpoint(&state, 54, "keys-resume.svg");
    assert!(resume.contains("Run tests?"), "{resume}");
}

// spec[verify session.live.steer]
#[test]
fn steer_only_the_advertised_turn_and_keep_the_correction_on_refusal() {
    use vapor_proto::session_input::{Availability, Phase, Receipt, Target, Timing};
    use vapor_tui::app::reply::{InputRequest, InputResponse};
    let mut state = compact_sessions(vec![host_session("north")]);
    state.enable_session_input(true);
    state.handle_key(KeyCode::Enter);
    state.set_terminal_width(32);
    let Some(TuiAction::SessionInput(read)) = state.handle_key(KeyCode::Char('i')) else {
        panic!("read")
    };
    let InputRequest::Read(subject) = &*read else {
        panic!("read")
    };
    let token = "c".repeat(32);
    let mut offer = Availability {
        target: Target {
            subject: subject.clone(),
            instance: "a".repeat(32),
            generation: "b".repeat(32),
        },
        prompt_revision: 8,
        idle: false,
        steer_turn: Some(token.clone()),
    };
    state.finish_session_input(&read, Some(InputResponse::Offer(offer.clone())));
    state.paste_reply("Use the second mirror");
    let ready = checkpoint(&state, 32, "reply-steer.svg");
    assert!(
        ready.contains("F7 steer") && ready.contains("Enter queue"),
        "{ready}"
    );
    let Some(TuiAction::SessionInput(send)) = state.handle_key(KeyCode::F(7)) else {
        panic!("steer")
    };
    let InputRequest::Send(sent) = &*send else {
        panic!("send")
    };
    assert_eq!(sent.steer_turn.as_ref(), Some(&token));
    assert_eq!(sent.timing, Timing::Steer);
    assert_eq!(sent.text, "Use the second mirror");
    state.finish_session_input(&send, None);
    assert_eq!(state.handle_key(KeyCode::F(7)), None);
    let Some(TuiAction::SessionInput(status)) = state.handle_key(KeyCode::Enter) else {
        panic!("status")
    };
    assert!(matches!(&*status, InputRequest::Status(key) if key.request_id == sent.request_id));
    state.finish_session_input(
        &status,
        Some(InputResponse::Receipt(Receipt {
            request_id: sent.request_id.clone(),
            phase: Phase::Refused,
        })),
    );
    let refused = checkpoint(&state, 32, "reply-steer-refused.svg");
    assert!(
        refused.contains("Use the second mirror") && refused.contains("Not sent"),
        "{refused}"
    );
    let Some(TuiAction::SessionInput(read)) = state.handle_key(KeyCode::Enter) else {
        panic!("read")
    };
    offer.steer_turn = None;
    state.finish_session_input(&read, Some(InputResponse::Offer(offer.clone())));
    let Some(TuiAction::SessionInput(check)) = state.handle_key(KeyCode::F(7)) else {
        panic!("check")
    };
    assert!(matches!(&*check, InputRequest::Read(_)));
    state.finish_session_input(&check, Some(InputResponse::Offer(offer.clone())));
    let unavailable = checkpoint(&state, 32, "reply-steer-unavailable.svg");
    assert!(
        unavailable.contains("Can't steer")
            && unavailable.contains("F7 recheck")
            && unavailable.contains("Use the second mirror"),
        "{unavailable}"
    );
    let Some(TuiAction::SessionInput(check)) = state.handle_key(KeyCode::F(7)) else {
        panic!("check")
    };
    assert!(matches!(&*check, InputRequest::Read(_)));
    offer.steer_turn = Some("d".repeat(32));
    offer.prompt_revision += 1;
    state.finish_session_input(&check, Some(InputResponse::Offer(offer.clone())));
    assert_eq!(state.handle_key(KeyCode::F(7)), None);
    let restored = session_frame(&state);
    assert!(
        restored.contains("F7 steer") && restored.contains("Use the second mirror"),
        "{restored}"
    );
    let Some(TuiAction::SessionInput(send)) = state.handle_key(KeyCode::Enter) else {
        panic!("queue")
    };
    assert!(
        matches!(&*send,InputRequest::Send(msg) if msg.timing==Timing::Queue && msg.steer_turn.is_none())
    );
}

// spec[verify session.live.queue]
#[test]
fn follow_ups_keep_their_own_receipts_and_one_editable_draft() {
    use crossterm::event::KeyModifiers;
    use std::sync::Arc;
    use vapor_proto::session_input::{Availability, Phase, Receipt, Target, Timing};
    use vapor_tui::app::reply::{InputRequest, InputResponse};
    let input = |action| {
        let Some(TuiAction::SessionInput(op)) = action else {
            panic!("session input")
        };
        op
    };
    let mut state = compact_sessions(vec![host_session("north")]);
    state.enable_session_input(true);
    state.handle_key(KeyCode::Enter);
    state.set_terminal_width(32);
    let read = input(state.handle_key(KeyCode::Char('i')));
    let InputRequest::Read(subject) = &*read else {
        panic!("read")
    };
    let offer = || {
        Some(InputResponse::Offer(Availability {
            target: Target {
                subject: subject.clone(),
                instance: "1".repeat(32),
                generation: "2".repeat(32),
            },
            prompt_revision: 8,
            idle: false,
            steer_turn: None,
        }))
    };
    let receipt = |id: &str, phase| {
        Some(InputResponse::Receipt(Receipt {
            request_id: id.to_owned(),
            phase,
        }))
    };
    let queue = |state: &mut TuiState, read: &Arc<InputRequest>, text: &str| {
        assert!(matches!(&**read,InputRequest::Read(s) if s==subject));
        state.finish_session_input(read, offer());
        state.paste_reply(text);
        let send = input(state.handle_key(KeyCode::Enter));
        let InputRequest::Send(sent) = &*send else {
            panic!("send")
        };
        assert_eq!(sent.timing, Timing::Queue);
        assert_eq!(sent.text, text);
        assert_eq!(state.handle_key(KeyCode::Down), None);
        state.finish_session_input(&send, receipt(&sent.request_id, Phase::Queued));
        sent.request_id.clone()
    };
    let first = queue(&mut state, &read, "Check the first source.");
    let waiting = checkpoint(&state, 32, "follow-up-first.svg");
    assert!(
        waiting.contains("↓ add") && waiting.contains("cancel"),
        "{waiting}"
    );
    let next = input(state.handle_key(KeyCode::Down));
    let second = queue(&mut state, &next, "Then check the second.");
    assert_ne!(first, second);

    // A middle refusal becomes its own draft. F6 wraps through all
    // three, including a draft that still needs another availability read.
    let mut three = state.clone();
    let next = input(three.handle_key(KeyCode::Down));
    let third = queue(&mut three, &next, "Compare both sources.");
    assert_ne!(third, first);
    assert_ne!(third, second);
    three.handle_key(KeyCode::Up);
    let middle = session_frame(&three);
    assert!(middle.contains("2/3") && middle.contains("Then check the second."));
    let status = input(three.handle_key(KeyCode::Enter));
    assert!(matches!(&*status,InputRequest::Status(k) if k.request_id==second));
    three.finish_session_input(&status, receipt(&second, Phase::Refused));
    three.handle_key(KeyCode::F(6));
    assert!(session_frame(&three).contains("Check the first source."));
    three.handle_key(KeyCode::F(6));
    assert!(session_frame(&three).contains("Compare both sources."));
    let status = input(three.handle_key(KeyCode::Enter));
    assert!(matches!(&*status,InputRequest::Status(k) if k.request_id==third));
    three.finish_session_input(&status, receipt(&third, Phase::Queued));
    let read_middle = input(three.handle_key(KeyCode::F(6)));
    assert!(matches!(&*read_middle, InputRequest::Read(_)));
    three.finish_session_input(&read_middle, offer());
    let revived = session_frame(&three);
    assert!(revived.contains("Then check the second.") && !revived.contains("Compare both"));
    three.handle_key(KeyCode::F(6));
    let status = input(three.handle_key(KeyCode::Enter));
    assert!(matches!(&*status,InputRequest::Status(k) if k.request_id==first));

    assert_eq!(state.handle_key(KeyCode::Up), None);
    let back = checkpoint(&state, 32, "follow-up-check.svg");
    assert!(
        back.contains("1/2")
            && back.contains("Check the first source.")
            && !back.contains("Then check"),
        "{back}"
    );
    let status = input(state.handle_key(KeyCode::Enter));
    assert!(matches!(&*status,InputRequest::Status(k) if k.request_id==first));
    assert_eq!(state.handle_key(KeyCode::Down), None);
    state.finish_session_input(&status, receipt(&first, Phase::Submitted));
    let remaining = checkpoint(&state, 32, "follow-up-second.svg");
    assert!(
        remaining.contains("Queued")
            && remaining.contains("Then check")
            && !remaining.contains("first source"),
        "{remaining}"
    );
    let next = input(state.handle_key(KeyCode::Down));
    state.finish_session_input(&next, offer());
    state.paste_reply("Keep this draf.");
    state.handle_key(KeyCode::Left);
    state.handle_key(KeyCode::F(6));
    assert_eq!(
        state.handle_modified_key(KeyCode::Char('x'), KeyModifiers::CONTROL),
        None
    );
    assert!(session_frame(&state).contains("Then check"));
    let cancel = input(state.handle_modified_key(KeyCode::Char('x'), KeyModifiers::CONTROL));
    assert!(matches!(&*cancel,InputRequest::Cancel(k) if k.request_id==second));
    state.finish_session_input(&cancel, None);
    assert!(session_frame(&state).contains("Unknown"));
    assert_eq!(
        state.handle_modified_key(KeyCode::Char('x'), KeyModifiers::CONTROL),
        None
    );
    let check = input(state.handle_key(KeyCode::Enter));
    assert!(matches!(&*check,InputRequest::Status(k) if k.request_id==second));
    state.finish_session_input(&check, receipt(&second, Phase::Cancelled));
    let stopped = checkpoint(&state, 32, "follow-up-cancel.svg");
    assert!(
        stopped.contains("Then check")
            && stopped.contains("Cancelled")
            && stopped.contains("F6")
            && !stopped.contains("Keep this"),
        "{stopped}"
    );
    let read = input(state.handle_key(KeyCode::F(6)));
    assert!(matches!(&*read, InputRequest::Read(_)));
    state.finish_session_input(&read, offer());
    state.handle_key(KeyCode::Char('t'));
    let restored = session_frame(&state);
    assert!(
        restored.contains("Keep this draft.") && !restored.contains("Then check"),
        "{restored}"
    );
    state.enable_session_input(false);
    state.enable_session_input(true);
    state.handle_key(KeyCode::Char('i'));
    let private = session_frame(&state);
    assert!(!private.contains("Keep this") && !private.contains("Then check"));
}
