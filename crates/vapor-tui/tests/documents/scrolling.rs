// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Drive the painted pane, including nested readers and terminal resizes.
#[path = "reader_pages.rs"]
mod reader_pages;

use super::{GraphicsMode, TuiAction, TuiState, checkpoint, task, ui};
use crossterm::event::{
    KeyCode as Key, KeyModifiers, MouseButton, MouseEvent, MouseEventKind as Mouse,
};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use vapor_proto::ViewNode;

fn mouse(kind: Mouse, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn state(tab: char) -> TuiState {
    let mut s = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "Desk",
        "Local",
    );
    s.set_terminal_width(30);
    s.handle_key(Key::Char(tab));
    s
}

pub(super) fn screen(state: &TuiState, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| ui::draw_frame(f, state)).unwrap();
    term.backend()
        .buffer()
        .content
        .chunks(usize::from(width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn thread(next_page: bool) -> ViewNode {
    let cursor = json!({"post":"next","offset":0});
    let prefix = if next_page { "Reply" } else { "Line" };
    let rows = (1..=60)
        .map(|n| format!("{prefix} {n:02}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    serde_json::from_value(json!({
        "kind":"thread_view","title":"Trip notes","thread_id":"thread","status":"open",
        "posts":[{"id": if next_page {"next"} else {"first"}, "author":"Studio","created_at_secs":1,"body":rows}],
        "start":next_page.then_some(&cursor),"next":(!next_page).then_some(&cursor)
    })).unwrap()
}

#[test]
fn forum_tab_moves_between_thread_pages_and_returns_to_the_same_row() {
    use vapor_proto::panel::App;
    use vapor_tui::app::panel::{Answer, Request};
    let (mut s, now) = super::reading_panel(App::Forum);
    let index = |s: &mut TuiState, leave: bool| {
        let req = s.panel_request(now, true).unwrap();
        assert!(matches!(
            &*req,
            Request::Forum {
                thread: None,
                start: None,
                ..
            }
        ));
        if leave {
            // Esc during the return read leaves the panel. It must not
            // cancel the index and request the very same list again.
            s.handle_key(Key::Esc);
            assert!(s.panel_request(now, true).is_none());
        }
        let items = (0..18)
            .map(|n| {
                json!({
                    "id":if n==15{"thread".to_string()}else{format!("item-{n}")},
                    "title":format!("Trip {n:02}")
                })
            })
            .collect::<Vec<_>>();
        let page = serde_json::from_value(json!({"kind":"section_list","sections":[
            {"id":"threads","title":"Threads","items":items}
        ]}))
        .unwrap();
        s.finish_panel(&req, Some(Answer::Forum(page)));
    };
    index(&mut s, false);
    for _ in 0..15 {
        s.handle_key(Key::Down);
    }
    let before = screen(&s, 54, 22);
    assert!(
        before.contains("Trip 15") && !before.contains("Trip 00"),
        "{before}"
    );
    s.handle_key(Key::Enter);
    let first = s.panel_request(now, true).unwrap();
    assert!(matches!(&*first,Request::Forum{thread:Some(id),start:None,..} if id=="thread"));
    s.finish_panel(&first, Some(Answer::Forum(thread(false))));
    assert!(screen(&s, 54, 22).contains("Line 01"));
    s.handle_key(Key::PageDown);
    assert!(s.panel_request(now, true).is_none());
    s.handle_key(Key::End);
    let end = screen(&s, 54, 22);
    assert!(
        end.contains("Line 60") && end.contains("PgDn more"),
        "{end}"
    );
    let mut lost = s.clone();
    let refresh_at = now + std::time::Duration::from_secs(6);
    let refresh = lost.panel_request(refresh_at, true).unwrap();
    assert!(matches!(&*refresh, Request::Read(_)));
    lost.handle_key(Key::PageDown);
    lost.finish_panel(&refresh, None);
    assert!(lost.panel_request(refresh_at, true).is_none());
    assert!(!screen(&lost, 54, 22).contains("Line 60"));
    s.handle_mouse(mouse(Mouse::ScrollDown, 4, 5));
    let next = s.panel_request(now, true).unwrap();
    assert!(
        matches!(&*next, Request::Forum{thread:Some(id),start:Some(c),..}
        if id=="thread" && c.post=="next" && c.offset==0)
    );
    s.handle_key(Key::PageDown);
    assert!(s.panel_request(now, true).is_none());
    s.finish_panel(&next, Some(Answer::Forum(thread(true))));
    let later = checkpoint(&s, 54, "scroll-tab-replies.svg");
    assert!(
        later.contains("Reply 01") && later.contains("PgUp earlier"),
        "{later}"
    );
    s.handle_mouse(mouse(Mouse::ScrollUp, 4, 5));
    let back = s.panel_request(now, true).unwrap();
    assert_eq!(back, first);
    s.finish_panel(&back, Some(Answer::Forum(thread(false))));
    let again = checkpoint(&s, 36, "scroll-tab-return.svg");
    assert!(
        again.contains("Line 60") && !again.contains("Reply 01"),
        "{again}"
    );
    s.handle_key(Key::PageDown);
    let abandoned = s.panel_request(now, true).unwrap();
    s.handle_key(Key::Esc);
    index(&mut s, true);
    s.handle_key(Key::Char('v'));
    s.finish_panel(&abandoned, Some(Answer::Forum(thread(true))));
    assert_eq!(screen(&s, 54, 22), before);
    s.handle_key(Key::Enter);
    let selected = s.panel_request(now, true).unwrap();
    assert_eq!(selected, first);
    s.finish_panel(&selected, Some(Answer::Forum(thread(true))));
    let denied = screen(&s, 54, 22);
    assert!(
        denied.contains("Forum unavailable") && !denied.contains("Reply 01"),
        "{denied}"
    );
}

// spec[verify ui.terminal.reflow] spec[verify ui.action.gesture]
#[test]
fn forum_wheel_reads_each_page_once_and_returns_to_the_same_edge() {
    let mut s = state('3');
    s.set_forum_page(Some(thread(false)));
    let first = checkpoint(&s, 30, "scroll-thread.svg");
    assert!(first.contains("Trip notes") && first.contains("Line 01"));
    let wheel = mouse(Mouse::ScrollDown, 3, 7);
    assert_eq!(
        s.handle_mouse(MouseEvent {
            modifiers: KeyModifiers::SHIFT,
            ..wheel
        }),
        None
    );
    assert_eq!(screen(&s, 30, 22), first.trim_end_matches('\n'));
    for _ in 0..3 {
        assert_eq!(s.handle_mouse(wheel), None);
    }
    let scrolled = screen(&s, 30, 22);
    assert!(
        !scrolled.contains("Line 01") && scrolled.contains("Line 02"),
        "{scrolled}"
    );
    s.handle_key(Key::PageDown);
    assert!(!screen(&s, 30, 22).contains("Line 02"));
    s.handle_key(Key::End);
    let bottom = checkpoint(&s, 30, "scroll-thread-end.svg");
    assert!(
        bottom.contains("Line 60") && bottom.contains("] next"),
        "{bottom}"
    );
    assert_eq!(s.handle_mouse(wheel), Some(TuiAction::LoadForum));
    assert_eq!(
        s.handle_mouse(wheel),
        None,
        "the cursor is already outstanding"
    );
    assert_eq!(s.forum_cursor().unwrap().post, "next");
    s.set_forum_page(Some(thread(true)));
    let next = checkpoint(&s, 96, "scroll-next.svg");
    assert!(
        next.contains("Reply 01") && !next.contains("Line 60"),
        "{next}"
    );
    assert_eq!(
        s.handle_mouse(mouse(Mouse::ScrollUp, 3, 7)),
        Some(TuiAction::LoadForum)
    );
    s.set_forum_page(Some(thread(false)));
    let restored = checkpoint(&s, 54, "scroll-previous.svg");
    assert!(
        restored.contains("Line 60") && s.forum_cursor().is_none(),
        "{restored}"
    );
    s.handle_key(Key::Home);
    assert!(screen(&s, 54, 22).contains("Line 01"));
    // A rail drag can leave the pane. Release must never open the row underneath it.
    s.handle_mouse(mouse(Mouse::Down(MouseButton::Left), 53, 4));
    s.handle_mouse(mouse(Mouse::Drag(MouseButton::Left), 21, 21));
    s.handle_mouse(mouse(Mouse::Up(MouseButton::Left), 21, 21));
    assert!(screen(&s, 54, 22).contains("Line 60"));
    assert_eq!(
        s.handle_mouse(mouse(Mouse::Drag(MouseButton::Left), 53, 4)),
        None
    );
    assert!(screen(&s, 54, 22).contains("Line 60"));
}

// spec[verify ui.action.gesture]
#[test]
fn forum_index_wheel_is_read_only_and_only_a_painted_thread_can_open() {
    let mut s = state('3');
    let list = |prefix: &str| {
        serde_json::from_value(json!({
        "kind":"section_list","sections":[{"id":"threads","title":"Threads",
        "items":(1..=30).map(|n| json!({"id":format!("{prefix}{n}"), "title":format!("Thread {n:02}"), "subtitle":"One reply"})).collect::<Vec<_>>()}]
    })).unwrap()
    };
    s.set_forum_page(Some(list("old")));
    let before = screen(&s, 30, 15);
    for _ in 0..3 {
        s.handle_mouse(mouse(Mouse::ScrollDown, 6, 6));
    }
    let after = screen(&s, 30, 15);
    assert!(
        before.contains("Thread 01") && !after.contains("Thread 01"),
        "{after}"
    );
    assert_eq!(s.handle_key(Key::Enter), None);
    let row = after
        .lines()
        .position(|line| line.contains("Thread 03"))
        .unwrap() as u16;
    let click = mouse(Mouse::Down(MouseButton::Left), 4, row);
    let mut replaced = s.clone();
    replaced.set_forum_page(Some(list("new")));
    assert_eq!(replaced.handle_mouse(click), None);
    assert_eq!(s.handle_mouse(click), Some(TuiAction::LoadForum));
    assert_eq!(s.forum_thread.as_deref(), Some("old3"));
}

// spec[verify ui.terminal.reflow]
#[test]
fn search_query_follows_the_last_edit_with_a_visible_caret() {
    let mut s = state('1');
    s.handle_key(Key::Char('/'));
    let check = |s: &TuiState, width, height, last: &str, cells| {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|f| ui::draw_frame(f, s)).unwrap();
        let at = term.get_cursor_position().unwrap();
        assert!(at.x >= cells && at.x + 1 < width && at.y < height, "{at:?}");
        let buf = term.backend().buffer();
        assert_eq!(buf[(at.x - cells, at.y)].symbol(), last);
        assert_eq!(buf[at].symbol(), " ");
    };
    for c in "x".repeat(240).chars().chain("界!".chars()) {
        s.handle_key(Key::Char(c));
    }
    check(&s, 30, 12, "!", 1);
    s.handle_key(Key::Backspace);
    check(&s, 30, 12, "界", 2);
    s.draft = format!("{}e\u{301}", "first row\n".repeat(20));
    for (width, height) in [(18, 9), (30, 12), (110, 22)] {
        s.set_terminal_width(width);
        check(&s, width, height, "e\u{301}", 1);
    }
}

// spec[verify ui.terminal.reflow] spec[verify ui.action.gesture]
#[test]
fn search_query_leaves_wheel_and_page_keys_with_the_results() {
    let mut s = state('1');
    s.update_tasks(
        (0..32)
            .map(|i| task(&format!("{i:02}"), &format!("Route {i:02}"), "working"))
            .collect(),
    );
    s.handle_key(Key::Char('/'));
    for c in "Route".chars() {
        s.handle_key(Key::Char(c));
    }
    screen(&s, 30, 12);
    s.handle_mouse(mouse(Mouse::ScrollDown, 12, 6));
    assert_eq!(s.selected_task().unwrap().id, "01");
    s.handle_key(Key::PageDown);
    assert_ne!(s.selected_task().unwrap().id, "01");
    s.handle_key(Key::End);
    assert_eq!(s.selected_task().unwrap().id, "31");
    assert_eq!(s.draft, "Route");
    s.handle_key(Key::Esc);
    assert!(s.sessions.query.is_empty());
}

// spec[verify ui.terminal.reflow]
#[test]
fn short_detail_never_retargets_the_hidden_session_list() {
    let mut s = state('1');
    s.update_tasks(
        (0..3)
            .map(|i| task(&format!("{i}"), &format!("Route {i}"), "working"))
            .collect(),
    );
    s.handle_key(Key::Down);
    let selected = s.selected_task().unwrap().id.clone();
    s.handle_key(Key::Enter);
    let before = screen(&s, 56, 40);
    assert!(s.detail_open);
    for key in [
        Key::End,
        Key::Home,
        Key::PageDown,
        Key::PageUp,
        Key::Down,
        Key::Up,
    ] {
        assert_eq!(s.handle_key(key), None);
        assert_eq!(s.selected_task().unwrap().id, selected, "{key:?}");
        assert_eq!(screen(&s, 56, 40), before, "{key:?}");
    }
    s.handle_key(Key::Esc);
    assert!(!s.detail_open);
    s.handle_key(Key::End);
    assert_ne!(s.selected_task().unwrap().id, selected);
}

// spec[verify ui.action.gesture]
#[test]
fn session_wheel_moves_the_first_band_immediately_and_page_down_overlaps() {
    for width in [30, 118] {
        let mut s = state('1');
        s.set_terminal_width(width);
        s.update_tasks(
            (0..48)
                .map(|i| task(&format!("{i:02}"), &format!("Route {i:02}"), "working"))
                .collect(),
        );
        let first = screen(&s, width, 22);
        let y = first
            .lines()
            .position(|row| row.contains("Route 00"))
            .unwrap() as u16;
        let visible = first.matches("Route ").count();
        assert!(visible > 2);
        let wheel = mouse(Mouse::ScrollDown, 5, y);
        s.handle_mouse(wheel);
        let second = checkpoint(
            &s,
            width,
            if width == 30 {
                "scroll-first-wheel.svg"
            } else {
                "scroll-grid-wheel.svg"
            },
        );
        assert!(!second.contains("Route 00"), "{second}");
        assert!(
            second.contains(if width == 30 { "Route 01" } else { "Route 02" }),
            "{second}"
        );
        s.handle_mouse(mouse(Mouse::ScrollUp, 5, y));
        assert!(screen(&s, width, 22).contains("Route 00"));
        if width == 30 {
            s.handle_key(Key::PageDown);
            let page = checkpoint(&s, width, "scroll-first-page.svg");
            assert!(!page.contains("Route 00"), "{page}");
            assert!(
                page.contains(&format!("Route {:02}", visible - 1)),
                "{page}"
            );
            s.handle_key(Key::PageUp);
            assert!(screen(&s, width, 22).contains("Route 00"));
        }
    }
}

// spec[verify ui.action.gesture] spec[verify session.grid.activity]
#[test]
fn dragging_a_grid_with_short_final_sections_keeps_a_visible_target() {
    let mut s = state('1');
    s.set_terminal_width(118);
    s.update_tasks(
        (0..16)
            .map(|i| {
                let category = match i {
                    14 => "idle",
                    15 => "exited",
                    _ => "working",
                };
                task(&format!("{i:02}"), &format!("Route {i:02}"), category)
            })
            .collect(),
    );
    let start = screen(&s, 118, 22);
    assert!(start.contains("Route 00") && !start.contains("Route 15"));
    let event = |kind, row| mouse(kind, 69, row);
    s.handle_mouse(event(Mouse::Down(MouseButton::Left), 4));
    s.handle_mouse(event(Mouse::Drag(MouseButton::Left), 5));
    let middle = screen(&s, 118, 22);
    assert!(!middle.contains("Route 00"), "{middle}");
    assert!(middle.contains(&s.selected_task().unwrap().title));
    assert_eq!(screen(&s, 118, 22), middle);
    s.handle_mouse(event(Mouse::Drag(MouseButton::Left), 20));
    s.handle_mouse(event(Mouse::Up(MouseButton::Left), 20));
    let end = screen(&s, 118, 22);
    assert!(end.contains("Route 15"));
    assert_eq!(s.selected_task().unwrap().title, "Route 15");
    assert_eq!(screen(&s, 118, 22), end);
}

// spec[verify ui.action.gesture] spec[verify session.grid.activity]
#[test]
fn wheel_reveals_the_last_activity_even_when_its_title_already_fits() {
    for (width, count) in [(30, 7), (118, 16)] {
        for height in [21, 22] {
            let mut s = state('1');
            s.set_terminal_width(width);
            s.update_tasks(
                (0..count)
                    .map(|i| task(&format!("{i:02}"), &format!("Route {i:02}"), "working"))
                    .collect(),
            );
            let first = screen(&s, width, height);
            let y = first
                .lines()
                .position(|row| row.contains("Route 00"))
                .unwrap() as u16;
            s.handle_mouse(mouse(Mouse::ScrollDown, 5, y));
            let end = screen(&s, width, height);
            assert!(!end.contains("Route 00"), "{end}");
            let last = format!("Route {:02}", count - 1);
            let bottom = end
                .lines()
                .skip_while(|line| !line.contains(&last))
                .nth(1)
                .unwrap();
            assert!(bottom.contains("Working"), "{end}");
            assert_eq!(
                screen(&s, width, height),
                end,
                "another paint moved the list"
            );
            s.handle_mouse(mouse(Mouse::ScrollUp, 5, y));
            assert_eq!(screen(&s, width, height), first);
        }
    }
}

// spec[verify ui.action.gesture] spec[verify session.grid.activity]
#[test]
fn grid_wheel_crosses_short_sections_in_both_directions() {
    let mut s = state('1');
    s.set_terminal_width(118);
    s.update_tasks(
        (0..42)
            .map(|i| {
                let category = match i {
                    0..=2 => "working",
                    3 => "idle",
                    _ => "exited",
                };
                task(&format!("{i:02}"), &format!("Route {i:02}"), category)
            })
            .collect(),
    );
    let first = screen(&s, 118, 22);
    let y = first.lines().position(|r| r.contains("Route 00")).unwrap() as u16;
    let wheel = |direction| mouse(direction, 5, y);
    for route in ["02", "03", "04", "06"] {
        s.handle_mouse(wheel(Mouse::ScrollDown));
        let page = screen(&s, 118, 22);
        let first = page.lines().find(|r| r.contains("Route ")).unwrap();
        assert!(first.contains(&format!("Route {route}")), "{page}");
    }
    for _ in 0..3 {
        s.handle_mouse(wheel(Mouse::ScrollUp));
    }
    let page = screen(&s, 118, 22);
    assert!(
        page.contains("Route 02") && !page.contains("Route 00"),
        "{page}"
    );
    s.handle_mouse(wheel(Mouse::ScrollUp));
    assert_eq!(screen(&s, 118, 22), first);
}

// spec[verify ui.terminal.reflow]
#[test]
fn session_pages_follow_the_grid_and_detail_arrows_do_not_switch_conversations() {
    let mut s = state('1');
    s.update_tasks(
        (0..32)
            .map(|i| {
                let mut row = task(&format!("{i:02}"), &format!("Route {i:02}"), "working");
                row.prompt = format!("{}Finish {i:02}", "Review the forecast. ".repeat(80));
                row
            })
            .collect(),
    );
    let first = screen(&s, 30, 22);
    s.handle_key(Key::PageDown);
    assert_ne!(s.selected_task().unwrap().id, "00");
    s.handle_key(Key::End);
    let tail = checkpoint(&s, 30, "scroll-sessions.svg");
    assert!(
        tail.contains("Route 31") && !first.contains("Route 31"),
        "{tail}"
    );
    s.handle_key(Key::Enter);
    let begin = screen(&s, 30, 22);
    s.handle_key(Key::Down);
    assert_ne!(screen(&s, 30, 22), begin);
    assert_eq!(s.selected_task().unwrap().id, "31");
    s.handle_key(Key::End);
    assert!(screen(&s, 30, 22).contains("Finish 31"));
    s.set_terminal_width(118);
    let wide = checkpoint(&s, 118, "scroll-detail-wide.svg");
    assert!(
        wide.contains("Route 31") && wide.contains("Finish 31"),
        "{wide}"
    );
    s.set_terminal_width(30);
    assert!(screen(&s, 30, 22).contains("Finish 31"));
}

// spec[verify compose.terminal.edit]
#[test]
fn a_wheel_reads_the_prompt_without_retargeting_the_next_edit_or_sending_it() {
    let mut s = state('1');
    s.handle_key(Key::Char('n'));
    for i in 1..=30 {
        s.paste_draft(&format!("Stop {i:02}\n"));
    }
    let draft = s.draft.clone();
    assert!(screen(&s, 54, 22).contains("Stop 30"));
    for _ in 0..40 {
        assert_eq!(s.handle_mouse(mouse(Mouse::ScrollUp, 16, 9)), None);
    }
    let start = checkpoint(&s, 54, "scroll-draft.svg");
    assert!(
        start.contains("Stop 01") && !start.contains("Stop 30"),
        "{start}"
    );
    assert_eq!(s.draft, draft);
    assert_eq!(s.handle_key(Key::Char('A')), None);
    assert_eq!(s.draft, format!("{draft}A"));
    assert!(screen(&s, 54, 22).contains("Stop 30"));
    s.handle_key(Key::PageUp);
    s.handle_key(Key::PageUp);
    assert!(!screen(&s, 54, 22).contains("Stop 30"));
    s.handle_key(Key::PageDown);
    s.handle_key(Key::PageDown);
    assert!(screen(&s, 54, 22).contains("Stop 30"));
}

#[test]
fn a_mission_wheel_stays_on_the_painted_list_and_opens_only_the_clicked_revision() {
    let mut s = state('5');
    s.missions = (1..=40).map(|n| serde_json::from_value(json!({
        "id":format!("m{n}"),"host":"studio","revision":7,"status":"active",
        "brief":{"title":format!("Mission {n:02}"),"instructions":"Review the trail.".repeat(30),"project":"Guide",
            "cwd":"/demo","work_class":"taste","daily_microfuel":20000000,"capacity_microfuel":60000000,
            "estimate_microfuel":10000000,"wake":{"kind":"manual"}},
        "balance_microfuel":30000000,"goals":[], "pending_wake":false
    })).unwrap()).collect();
    s.mission_has_next = true;
    let top = screen(&s, 30, 22);
    assert!(top.contains("Mission 01"));
    let wheel = mouse(Mouse::ScrollDown, 6, 9);
    s.handle_mouse(wheel);
    assert_eq!(s.mission_selection, 1);
    let second = screen(&s, 30, 22);
    assert!(
        !second.contains("Mission 01") && second.contains("Mission 02"),
        "{second}"
    );
    s.handle_key(Key::PageDown);
    assert!(s.mission_selection > 2 && s.mission_selection < 20);
    s.handle_key(Key::End);
    let last = checkpoint(&s, 30, "scroll-missions.svg");
    assert!(last.contains("Mission 40"), "{last}");
    let row = last
        .lines()
        .position(|line| line.contains("Mission 39"))
        .unwrap() as u16;
    let click = mouse(Mouse::Down(MouseButton::Left), 4, row);
    let mut moved = s.clone();
    moved.missions[38].revision += 1;
    assert_eq!(moved.handle_mouse(click), None);
    assert_eq!(s.handle_mouse(wheel), Some(TuiAction::NextMissions));
    let first = s.missions.clone();
    let mut page = s.clone();
    let mut next = first[0].clone();
    next.id = "m41".into();
    next.brief.title = "Last mission".into();
    page.replace_mission_page(vec![next.clone()], vec!["m40".into()], false);
    assert_eq!(page.handle_mouse(click), None, "the old page has expired");
    assert!(screen(&page, 30, 22).contains("Last mission"));
    assert_eq!(
        page.handle_mouse(mouse(Mouse::ScrollUp, 4, 6)),
        Some(TuiAction::PreviousMissions)
    );
    page.replace_mission_page(first, vec![], true);
    assert_eq!(page.mission_selection, 39);
    assert!(screen(&page, 30, 22).contains("Mission 40"));
    assert_eq!(
        s.handle_mouse(click),
        Some(TuiAction::MissionHistory {
            id: "m39".into(),
            host: "studio".into()
        })
    );
    assert_eq!(s.mission_selection, 38);
    s.replace_mission_page(vec![next], vec!["m40".into()], false);
    assert_eq!(
        s.missions[s.mission_selection].id, "m39",
        "a late page cannot replace open detail"
    );
}

fn plugins(count: usize) -> TuiState {
    let mut s = state('4');
    for i in 1..=count {
        s.workspace_pages.push(vapor_proto::WorkspacePage {
            id: format!("page-{i}"),
            title: format!("Page {i:02}"),
            plugin_id: "guide".into(),
        });
        s.plugins.push(serde_json::from_value(json!({"name":format!("Tool {i:02}"),"mode":"native","events":[],"capabilities":[],"command":[],"manifest_path":"","enabled":true})).unwrap());
    }
    s
}

// spec[verify ui.focus.navigation]
#[test]
fn plugin_refresh_focuses_the_available_list_before_the_first_key() {
    let mut s = plugins(100);
    s.workspace_pages.clear();
    let first = screen(&s, 54, 22);
    assert!(
        first.contains("› Tool 01") && first.contains("Tool 08"),
        "{first}"
    );
    let y = first
        .lines()
        .position(|line| line.contains("Tool 01"))
        .unwrap() as u16;
    s.handle_mouse(mouse(Mouse::ScrollDown, 5, y));
    let next = screen(&s, 54, 22);
    assert!(
        !next.contains("Tool 01") && next.contains("› Tool 02"),
        "{next}"
    );
    s.handle_key(Key::End);
    let end = screen(&s, 54, 22);
    assert!(end.contains("› Tool 100"), "{end}");
    s.plugins.truncate(3);
    assert_eq!(s.handle_key(Key::Char('4')), Some(TuiAction::LoadPlugins));
    let refreshed = screen(&s, 54, 22);
    s.handle_key(Key::Up);
    let hooks = checkpoint(&s, 54, "scroll-plugins-only.svg");
    assert!(hooks.contains("› Tool 02"), "{hooks}");
    assert!(refreshed.contains("› Tool 03"), "{refreshed}");
    assert!(
        hooks.contains("j/k scroll") && hooks.contains("4 refresh"),
        "{hooks}"
    );
    assert!(!hooks.contains("Tab pages"));
    s.handle_key(Key::Tab);
    assert_eq!(s.handle_key(Key::Enter), None);
    let compact = screen(&s, 30, 13);
    assert!(
        compact.contains("› Tool 02") && compact.contains("4 refresh"),
        "{compact}"
    );
    s.handle_key(Key::PageDown);
    assert!(screen(&s, 30, 13).contains("› Tool 03"));

    let mut s = plugins(100);
    screen(&s, 54, 22);
    s.handle_key(Key::End);
    s.handle_key(Key::Tab);
    s.plugins.clear();
    s.workspace_pages.truncate(3);
    let pages = screen(&s, 54, 22);
    assert!(
        pages.contains("› Page 03") && pages.contains("Enter open"),
        "{pages}"
    );
    assert!(!pages.contains("Tab plugins"));
    s.handle_key(Key::Up);
    assert_eq!(
        s.handle_key(Key::Enter),
        Some(TuiAction::OpenWorkspacePage(s.workspace_pages[1].clone()))
    );
}

#[test]
fn plugin_readers_and_lifecycle_rows_scroll_independently() {
    let mut s = plugins(32);
    let screen1 = screen(&s, 54, 22);
    assert!(screen1.contains("Page 01") && screen1.contains("Tool 01"));
    s.handle_key(Key::End);
    s.handle_key(Key::Tab);
    s.handle_key(Key::End);
    let hooks = checkpoint(&s, 54, "scroll-plugins.svg");
    assert!(
        hooks.contains("Tool 32") && hooks.contains("Page 32"),
        "{hooks}"
    );
    assert_eq!(s.handle_key(Key::Enter), None);
    s.handle_key(Key::Tab);
    let Some(TuiAction::OpenWorkspacePage(page)) = s.handle_key(Key::Enter) else {
        panic!()
    };
    s.workspace_page = Some((
        page,
        ViewNode::StatusBanner {
            message: format!("{}End of route", "A turn\n".repeat(500)),
            tone: "info".into(),
        },
    ));
    screen(&s, 54, 22);
    s.handle_key(Key::End);
    assert!(screen(&s, 54, 22).contains("End of route"));
    s.handle_key(Key::Home);
    assert_eq!(s.page_scroll.get(), 0);
    s.handle_key(Key::PageDown);
    assert!(s.page_scroll.get() > 1 && s.page_scroll.get() < 20);
}

// spec[verify summary.media.render]
#[test]
fn compact_icons_keep_the_provider_or_art_label_and_never_cover_a_menu() {
    use ratatui::layout::Rect;
    use sha2::{Digest, Sha256};
    let mut s = state('1');
    s.graphics_mode = GraphicsMode::KittyGraphics;
    let mut rows = (1..=5)
        .map(|n| task(&format!("0{n}"), &format!("Route {n}"), "working"))
        .collect::<Vec<_>>();
    let png = tiny_skia::Pixmap::new(128, 128)
        .unwrap()
        .encode_png()
        .unwrap();
    let hash = format!("{:x}", Sha256::digest(&png));
    for row in rows.iter_mut().skip(3) {
        row.facets.insert(
            "session-art".into(),
            json!({"icon_sha256":hash,"fallback_glyph":"R"}),
        );
    }
    s.update_tasks(rows);
    let area = Rect::new(0, 0, 30, 22);
    assert_eq!(s.missing_icons(area), std::slice::from_ref(&hash));
    s.cache_icon(hash, &png);
    let plain = screen(&s, 30, 22);
    assert!(
        plain.contains(">_ Route") && plain.contains("R Route"),
        "{plain}"
    );
    let overlay = ui::render_kitty_overlay(&s, area).unwrap();
    assert_eq!(
        overlay.matches("a=T,").count(),
        3,
        "two provider states and one shared icon"
    );
    assert_eq!(overlay.matches("a=p,").count(), 2);
    assert_eq!(
        overlay.matches("C=1,").count(),
        5,
        "placements must preserve the editing cursor"
    );
    s.handle_key(Key::Char('.'));
    screen(&s, 30, 22);
    assert!(ui::render_kitty_overlay(&s, area).is_none());
    s.handle_key(Key::Esc);
    s.graphics_mode = GraphicsMode::UnicodeTruecolor;
    assert_eq!(screen(&s, 30, 22), plain);
    assert!(ui::render_kitty_overlay(&s, area).is_none());
    assert!(s.missing_icons(area).is_empty());
}

#[test]
fn a_narrow_workflow_reads_the_current_step_before_returning_to_its_thread() {
    let mut s = state('3');
    let mut view = thread(false);
    let link = vapor_app_core::workflow_preview::catalog()[1]
        .link(3)
        .unwrap();
    if let ViewNode::ThreadView { posts, .. } = &mut view {
        posts[0].body = link;
    }
    s.set_forum_page(Some(view));
    let source = screen(&s, 30, 12);
    s.handle_key(Key::Char('W'));
    let top = screen(&s, 30, 12);
    assert_ne!(top, source);
    s.handle_mouse(mouse(Mouse::ScrollDown, 3, 5));
    assert_ne!(screen(&s, 30, 12), top);
    s.handle_key(Key::End);
    let last = screen(&s, 30, 12);
    assert_ne!(last, top);
    s.handle_key(Key::Home);
    assert_eq!(screen(&s, 30, 12), top);
    s.handle_key(Key::Esc);
    assert_eq!(screen(&s, 30, 12), source);
}

#[test]
fn link_offsets_never_mix_text_and_meaning_order_after_a_model_change() {
    use vapor_proto::panel::App;
    for semantic in [false, true] {
        let (mut s, now) = super::reading_panel(App::Links);
        let result = |first: usize, meaning: bool| {
            let hits = (first..first + 25)
                .map(|n| {
                    json!({"item":{"id":n.to_string(),"title":format!("Guide {n:02}"),
                    "url":"https://example.org/guide","format":"article","kept":true,
                    "summary":"Guide","revision":1},"excerpt":"Travel"})
                })
                .collect::<Vec<_>>();
            json!({"hits":hits,"mode": if meaning { "semantic" } else { "lexical" }})
        };
        super::reading_reply(&mut s, now, "/v1/links/list", |_| Some(result(1, false)));
        s.handle_key(Key::Char('m'));
        for c in "route".chars() {
            s.handle_key(Key::Char(c));
        }
        s.handle_key(Key::Enter);
        super::reading_reply(&mut s, now, "/v1/links/search", |q| {
            assert_eq!(q["semantic"], true);
            Some(result(1, semantic))
        });
        s.handle_key(Key::End);
        s.handle_key(Key::PageDown);
        super::reading_reply(&mut s, now, "/v1/links/search", |q| {
            assert_eq!(q["semantic"], semantic);
            assert_eq!(q["filter"]["offset"], 25);
            Some(result(26, false))
        });
        if semantic {
            let message = screen(&s, 62, 22);
            assert!(
                message.contains("r retry") && !message.contains("Guide 26"),
                "{message}"
            );
            s.handle_key(Key::Char('r'));
            super::reading_reply(&mut s, now, "/v1/links/search", |q| {
                assert_eq!(q["semantic"], true);
                assert_eq!(q["filter"]["offset"], 25);
                Some(result(26, true))
            });
        }
        assert!(screen(&s, 62, 22).contains("Guide 26"));
        let status = super::queued_link(&mut s);
        super::confirm_link(&mut s, &status);
        super::reading_reply(&mut s, now, "/v1/links/search", |q| {
            assert_eq!(q["semantic"], semantic);
            assert_eq!(q["filter"]["offset"], 25);
            Some(result(26, semantic))
        });
        s.handle_key(Key::Char('v'));
        s.handle_key(Key::Enter);
        super::reading_reply(&mut s, now, "/v1/links/read", |_| {
            Some(
                json!({"id":"26","title":"Guide 26","url":"https://example.org/guide",
                "format":"article","kept":true,"summary":"Guide","markdown":"Read on.","revision":1}),
            )
        });
        s.handle_key(Key::Esc);
        super::reading_reply(&mut s, now, "/v1/links/search", |q| {
            assert_eq!(q["semantic"], semantic);
            assert_eq!(q["filter"]["offset"], 25);
            Some(result(26, semantic))
        });
    }
}

#[test]
fn links_scroll_the_pinned_list_and_read_an_adjacent_pdf_page_in_place() {
    use vapor_proto::panel::App;
    let (mut s, now) = super::reading_panel(App::Links);
    let item = |n: usize| {
        json!({"id":n.to_string(),"title":format!("Guide {n:02}"),"url":"https://example.org/guide.pdf",
        "format":"pdf","kept":true,"summary":"Read the guide.","markdown":"First page.\u{c}Second page.\u{c}Last page.","revision":1})
    };
    let hits = (1..=12)
        .map(|n| json!({"item":item(n),"page":1,"headings":["Map"],"excerpt":"Path"}))
        .collect::<Vec<_>>();
    super::reading_reply(&mut s, now, "/v1/links/list", |_| {
        Some(json!({"hits":hits,"mode":"lexical"}))
    });
    let first = screen(&s, 54, 22);
    assert!(first.contains("Guide 01"), "{first}");
    let down = mouse(Mouse::ScrollDown, 6, 6);
    for _ in 0..10 {
        assert_eq!(s.handle_mouse(down), None);
    }
    assert!(screen(&s, 54, 22).contains("Guide 11"));
    s.handle_key(Key::End);
    assert!(screen(&s, 54, 22).contains("Guide 12"));
    s.handle_key(Key::Enter);
    super::reading_reply(&mut s, now, "/v1/links/read", |q| {
        assert_eq!(q["id"], "12");
        Some(item(12))
    });
    assert!(screen(&s, 54, 22).contains("First page."));
    for _ in 0..4 {
        assert_eq!(s.handle_mouse(down), None);
    }
    super::reading_reply(&mut s, now, "/v1/links/read", |q| {
        assert_eq!(q["id"], "12");
        Some(item(12))
    });
    assert!(screen(&s, 54, 22).contains("Second page."));
    assert_eq!(s.selected_task().unwrap().id, "shared");
}

#[test]
fn scroll_review_preserves_the_unsaved_pdf_and_its_confirmation() {
    let (mut s, now) = super::reading_panel(vapor_proto::panel::App::Links);
    let offer = json!({"id":"d".repeat(32),"revision":4,"url":"https://example.org/guide.pdf",
        "title":"Coast guide","summary":"Review the map.","format":"pdf","kept":false,
        "markdown":format!("{}End of first.\u{c}{}End of second.", "First.\n".repeat(20), "Second.\n".repeat(20))});
    super::reading_reply(&mut s, now, "/v1/links/list", |_| {
        Some(json!({"hits":[{"item":offer}]}))
    });
    s.handle_key(Key::Enter);
    super::reading_reply(&mut s, now, "/v1/links/read", |_| Some(offer));
    assert!(screen(&s, 54, 22).contains("Unsaved · p1/2"));
    s.handle_key(Key::End);
    assert!(screen(&s, 54, 22).contains("End of first."));
    s.handle_mouse(mouse(Mouse::ScrollDown, 6, 6));
    let second = screen(&s, 54, 22);
    assert!(second.contains("Unsaved · p2/2"), "{second}");
    assert!(s.panel_request(now, true).is_none());
    s.handle_mouse(mouse(Mouse::ScrollUp, 6, 6));
    assert!(screen(&s, 54, 22).contains("End of first."));
    s.handle_key(Key::Char('k'));
    let confirming = screen(&s, 54, 22);
    assert!(confirming.contains("Enter Save link"));
    s.handle_mouse(mouse(Mouse::ScrollUp, 6, 6));
    let moved = screen(&s, 54, 22);
    assert!(
        moved.contains("Enter Save link") && !moved.contains("End of first."),
        "{moved}"
    );
    assert!(s.panel_request(now, true).is_none());
}

#[test]
fn scroll_meeting_draft_keeps_the_insert_point_and_saves_the_original_text() {
    let (mut s, now) = super::reading_panel(vapor_proto::panel::App::Notes);
    super::reading_reply(&mut s, now, "/v1/notes/list", |_| Some(json!({"notes":[]})));
    s.handle_key(Key::Char('n'));
    s.paste_reading("Design review");
    s.handle_key(Key::Enter);
    let text = format!("Opening.\n{}Closing.", "Progress.\n".repeat(150));
    s.paste_reading(&text);
    assert!(screen(&s, 54, 22).contains("Closing."));
    s.handle_mouse(mouse(Mouse::ScrollUp, 6, 6));
    let earlier = screen(&s, 54, 22);
    assert!(
        !earlier.contains("Closing.") && earlier.contains("Progress."),
        "{earlier}"
    );
    s.handle_key(Key::Home);
    assert!(screen(&s, 39, 22).contains("Opening."));
    s.handle_key(Key::PageDown);
    assert!(!screen(&s, 54, 22).contains("Opening."));
    s.paste_reading(" Last.");
    assert!(screen(&s, 54, 22).contains("Closing. Last."));
    s.handle_modified_key(Key::Char('s'), KeyModifiers::CONTROL);
    let sent = super::reading_reply(&mut s, now, "/v1/notes/save", |_| None);
    assert_eq!(sent["transcript"], format!("{text} Last."));
}

fn open_attachment_turn() -> (
    TuiState,
    std::sync::Arc<vapor_proto::chapters::TurnQuery>,
    serde_json::Value,
) {
    use vapor_tui::app::panel::{Answer, Request};
    let mut row = super::host_session("studio");
    super::bind_summary(&mut row);
    let mut s = super::compact_sessions(vec![row]);
    s.set_terminal_width(30);
    s.enable_session_input(true);
    let query = s.summary_query("studio", &["shared".into()]).unwrap();
    let summary = serde_json::from_value(json!({
        "host_id":"studio","sessions":[{
            "task_id":"shared","session_id":"wrapper","source":"supplied_digests",
            "trail_session_id":"codex:22635b11502532f4bbc60355",
            "chapter":{"first_turn":1,"last_turn":2,"summary":"Map review."},
            "latest_turn":{"turn":2,"exchange_id":"e_22635b11502532f4bbc60355","summary":"Two maps."}
        }]
    })).unwrap();
    assert!(s.apply_session_summaries(&query, Some(summary)));
    s.handle_key(Key::Enter);
    let panel = s.panel_request(std::time::Instant::now(), true).unwrap();
    let Request::Read(subject) = &*panel else {
        panic!()
    };
    s.finish_panel(
        &panel,
        Some(Answer::Panel(vapor_proto::panel::Panel::initial(
            subject.clone(),
        ))),
    );
    let Some(TuiAction::ReadOriginal(turn)) = s.handle_key(Key::Char('x')) else {
        panic!()
    };
    let mut report = serde_json::to_value(&*turn).unwrap();
    report["state"] = json!("ready");
    report["source_revision"] = json!("d".repeat(64));
    report["response"] = json!(format!(
        "Start here.\n\n{}Finish here.",
        "Line.\n".repeat(64)
    ));
    (s, turn, report)
}

// spec[verify summary.media.context] spec[verify summary.media.render]
#[test]
fn full_replies_keep_captions_with_their_attachment_and_restore_the_passage() {
    let (mut state, query, mut report) = open_attachment_turn();
    let cue = format!(
        "Take two. {}[Cue](https://example.org) Final bar.",
        "Count four beats. ".repeat(14)
    );
    report["attachments"] = json!([
        {"id":"a".repeat(64), "kind":"audio", "label":cue},
        {"id":"b".repeat(64), "kind":"document", "label":"Page 4"},
        {"id":"c".repeat(64), "kind":"video", "label":"Rehearsal"},
        {"id":"d".repeat(64), "kind":"diagram", "label":"Positions"},
        {"id":"e".repeat(64), "kind":"image", "label":"Poster"}
    ]);
    state.finish_original(&query, Some(serde_json::from_value(report).unwrap()));
    let shot =
        |s: &TuiState, name| super::support::sized_surface(30, 14, name, |f| ui::draw_frame(f, s));
    let _ = screen(&state, 30, 14);
    state.handle_key(Key::End);
    let first = shot(&state, "reply-audio.svg");
    assert!(
        first.contains("c More") && first.contains("s Save") && first.contains("audio"),
        "{first}"
    );
    assert!(
        !first.contains("m View") && first.contains("Finish here."),
        "{first}"
    );
    assert!(state.handle_key(Key::Char('c')).is_none());
    let caption = screen(&state, 30, 14);
    assert!(
        caption.contains("Take two.") && caption.contains("c Back"),
        "{caption}"
    );
    assert!(state.handle_key(Key::Char('s')).is_none());
    state.handle_key(Key::End);
    let bottom = shot(&state, "reply-caption.svg");
    assert!(
        bottom.contains("Final bar.") && !bottom.contains("l ↗") && !bottom.contains("s Save"),
        "{bottom}"
    );
    state.handle_key(Key::Esc);
    assert_eq!(screen(&state, 30, 14), first.trim_end_matches('\n'));
    for (index, label) in ["Page 4", "Rehearsal", "Positions", "Poster", "Take"]
        .iter()
        .enumerate()
    {
        state.handle_key(Key::Char(']'));
        let next = if index == 0 {
            shot(&state, "reply-pdf.svg")
        } else {
            screen(&state, 30, 14)
        };
        assert!(
            next.contains(label) && next.contains("Finish here."),
            "{next}"
        );
        if index == 0 {
            assert!(next.contains("PDF"), "{next}");
        }
        let mut saving = state.clone();
        let Some(TuiAction::ReadAttachment {
            request,
            save: true,
        }) = saving.handle_key(Key::Char('s'))
        else {
            panic!("{next}")
        };
        assert_eq!(
            request.attachment_id,
            ["b", "c", "d", "e", "a"][index].repeat(64)
        );
        assert_eq!(request.expected_revision, "d".repeat(64));
        assert_eq!(request.exchange_id, query.exchange_id);
    }
    state.handle_key(Key::Char('c'));
    state.clear_session_summaries();
    assert!(!screen(&state, 30, 14).contains("Take two."));
}

// spec[verify files.preview.panel] spec[verify ui.terminal.reflow]
#[test]
fn pin_file_uses_only_the_visible_reference_after_a_change_or_resize() {
    use std::time::Instant;
    use vapor_tui::app::panel::Request;
    let (mut state, turn, mut report) = open_attachment_turn();
    let first = "f_0123456789abcdefghjkmnpqrs";
    let second = "f_0123456789abcdefghjkmnpqrt";
    report["response"] = json!(format!("Two drafts\n\n{first}\n\n{second}"));
    report["attachments"] = json!([]);
    state.finish_original(&turn, Some(serde_json::from_value(report).unwrap()));
    let now = Instant::now();
    let first_frame = screen(&state, 30, 16);
    assert!(
        first_frame.contains("Pin file") && first_frame.contains("F6"),
        "{first_frame}"
    );
    state.handle_key(Key::F(6));
    state.handle_key(Key::Char('f'));
    // A Forum read is independent of the file action.
    let pin_requested = |s: &TuiState| {
        matches!(
            s.clone().panel_request(now, true).as_deref(),
            Some(Request::Set(_))
        )
    };
    assert!(!pin_requested(&state), "pin raced the new caption");
    let hidden = screen(&state, 8, 16);
    assert!(!hidden.contains("Pin file"), "{hidden}");
    state.handle_key(Key::F(6));
    state.handle_key(Key::Char('f'));
    assert!(!pin_requested(&state), "pin while hidden");
    let last = screen(&state, 30, 16);
    assert!(last.contains("jkmnpqrt") && last.contains("2/2"), "{last}");
    state.handle_key(Key::Char('f'));
    let edit = state.panel_request(now, true).expect("painted file");
    let Request::Set(panel) = &*edit else {
        panic!()
    };
    assert_eq!(panel.tabs.last().unwrap().target.as_deref(), Some(second));
}

// spec[verify summary.media.render] spec[verify ui.terminal.reflow]
#[test]
fn diagram_source_scrolls_separately_and_escape_restores_the_same_passage() {
    use base64::Engine;
    use vapor_tui::app::original::preview_attachment;
    let (mut s, turn, mut report) = open_attachment_turn();
    report["attachments"] = json!([{"id":"c".repeat(64), "kind":"diagram", "label":"Layout"}]);
    s.finish_original(&turn, Some(serde_json::from_value(report).unwrap()));
    assert!(screen(&s, 30, 15).contains("Start here."));
    s.handle_key(Key::End);
    let last = screen(&s, 30, 15);
    assert!(last.contains("Finish here."), "{last}");
    let Some(TuiAction::ReadAttachment {
        request,
        save: false,
    }) = s.handle_key(Key::Char('m'))
    else {
        panic!()
    };
    let mut media = serde_json::to_value(&*turn).unwrap();
    for (name, value) in [
        ("state", json!("ready")),
        ("source_revision", json!(request.expected_revision)),
        ("id", json!(request.attachment_id)),
        ("kind", json!("diagram")),
        ("media_type", json!("image/svg+xml")),
        (
            "base64",
            json!(base64::engine::general_purpose::STANDARD.encode(format!(
                "<svg>\n{}<text>End of chart</text>\n</svg>",
                "<path/>\n".repeat(42)
            ))),
        ),
    ] {
        media[name] = value;
    }
    let view = preview_attachment(&request, &serde_json::from_value(media).unwrap()).unwrap();
    s.finish_attachment(&request, view);
    let first = screen(&s, 30, 15);
    assert!(
        first.contains("SVG source")
            && !first.contains("End of chart")
            && !first.contains("Finish here."),
        "{first}"
    );
    s.handle_key(Key::End);
    s.set_terminal_width(110);
    let chart = screen(&s, 110, 22);
    assert!(chart.contains("End of chart"), "{chart}");
    s.handle_key(Key::F(1));
    let guide = screen(&s, 110, 22);
    assert!(
        guide.contains("Esc back to original") && !guide.contains("Esc collapse original"),
        "{guide}"
    );
    s.handle_key(Key::Esc);
    assert_eq!(screen(&s, 110, 22), chart);
    s.handle_key(Key::Esc);
    s.set_terminal_width(30);
    assert_eq!(screen(&s, 30, 15), last);
}

// spec[verify summary.media.render] spec[verify ui.terminal.reflow]
#[test]
fn original_attachment_requires_painted_controls_and_survives_a_short_window() {
    use vapor_tui::app::original::file_png;
    let (mut s, turn, mut report) = open_attachment_turn();
    report["attachments"] = json!([
        {"id":"a".repeat(64), "kind":"image", "label":"North"},
        {"id":"b".repeat(64), "kind":"image", "label":"South"}
    ]);
    s.finish_original(&turn, Some(serde_json::from_value(report).unwrap()));
    assert_eq!(s.handle_key(Key::Char('s')), None, "new report not painted");
    let top = screen(&s, 30, 12);
    for label in ["1/2", "North", "m ", "s Save", "Start here."] {
        assert!(top.contains(label), "{top}");
    }
    s.handle_key(Key::Char(']'));
    assert_eq!(
        s.handle_key(Key::Char('m')),
        None,
        "new selection not painted"
    );
    let next = screen(&s, 30, 12);
    assert!(next.contains("South"), "{next}");
    let Some(TuiAction::ReadAttachment {
        request,
        save: false,
    }) = s.handle_key(Key::Char('m'))
    else {
        panic!()
    };
    assert_eq!(request.attachment_id, "b".repeat(64));
    let mut missing = s.clone();
    missing.finish_attachment(&request, vapor_tui::app::original::Preview::Missing);
    let retry = screen(&missing, 20, 12);
    assert!(
        retry.contains("m Retry") && retry.contains("s Save"),
        "{retry}"
    );
    let png = tiny_skia::Pixmap::new(32, 16)
        .unwrap()
        .encode_png()
        .unwrap();
    s.finish_attachment(&request, file_png(&png).unwrap());
    let compact = screen(&s, 30, 11);
    assert!(
        compact.contains("2/2") && compact.contains("s Save") && compact.contains("Start here."),
        "{compact}"
    );
    s.handle_key(Key::End);
    let bottom = screen(&s, 30, 11);
    assert!(bottom.contains("Finish here."), "{bottom}");
    let hidden = screen(&s, 8, 11);
    assert!(!hidden.contains("s Save"), "{hidden}");
    for key in ['s', 'm', '['] {
        assert_eq!(s.handle_key(Key::Char(key)), None);
    }
    s.set_terminal_width(110);
    let wide = screen(&s, 110, 24);
    for label in ["South", "s Save copy", "Finish here.", "▀"] {
        assert!(wide.contains(label), "{wide}");
    }
    assert!(
        matches!(s.handle_key(Key::Char('s')), Some(TuiAction::ReadAttachment { request, save: true }) if request.attachment_id == "b".repeat(64))
    );
}

// spec[verify ui.terminal.reflow] spec[verify ui.action.gesture]
#[test]
fn music_scrolls_the_full_credits_and_export_path_without_playing() {
    use vapor_proto::panel::{App, Panel, Tab};
    use vapor_tui::app::panel::{Answer, Request, files, music};
    let mut s = super::compact_sessions(vec![super::host_session("studio")]);
    s.set_terminal_width(30);
    s.handle_key(Key::Enter);
    let now = std::time::Instant::now();
    let read = s.panel_request(now, true).unwrap();
    let Request::Read(subject) = &*read else {
        panic!()
    };
    let mut panel = Panel::initial(subject.clone());
    panel.tabs = vec![Tab {
        id: "take".into(),
        title: "Music".into(),
        app: App::Music,
        pinned: true,
        target: Some(format!("f_{}:f_{}", "0".repeat(26), "1".repeat(26))),
    }];
    s.finish_panel(&read, Some(Answer::Panel(panel)));
    let finish = |s: &mut TuiState, action, notice| {
        let req = s.panel_request(now, true).unwrap();
        let Request::Files(files::Request::Music(q)) = &*req else {
            panic!()
        };
        assert_eq!(q.action, action);
        let track = music::Track {
            request: q.clone(),
            title: "Night Bus".into(),
            credits: format!("{}Finale · self-reported", "Lead, keys, bass, ".repeat(16)),
            audio_bytes: Some(1048576),
            notice,
        };
        s.finish_panel(&req, Some(Answer::Files(files::Answer::Music(track))));
    };
    finish(&mut s, music::Action::Preview, None);
    assert!(screen(&s, 30, 22).contains("Night Bus"));
    s.handle_mouse(mouse(Mouse::ScrollDown, 6, 6));
    assert!(!screen(&s, 30, 22).contains("Night Bus"));
    s.handle_key(Key::End);
    let end = screen(&s, 30, 22);
    let visible = end.split_whitespace().collect::<Vec<_>>().join(" ");
    for text in [
        "self-reported",
        "local copy",
        "Enter play",
        "s Project",
        "w WAV",
    ] {
        assert!(visible.contains(text), "{end}");
    }
    s.handle_key(Key::PageUp);
    assert!(!screen(&s, 30, 22).contains("copy"));
    s.handle_key(Key::Home);
    let top = screen(&s, 30, 22);
    assert!(top.contains("Night Bus"));
    assert!(s.panel_request(now, true).is_none());
    super::click_label(&mut s, &top, "s Project");
    finish(
        &mut s,
        music::Action::ExportProject,
        Some(format!("Saved ./{}take.vmusic", "x".repeat(60))),
    );
    let saved = screen(&s, 30, 22);
    assert!(saved.contains("take.vmusic"), "{saved}");
    assert!(s.panel_request(now, true).is_none());
}

#[test]
fn files_return_to_the_clicked_id_even_when_the_page_changes() {
    use vapor_proto::panel::App;
    use vapor_tui::app::panel::{Answer, Request, files};

    for (updated, expected) in [
        (vec!["A", "B", "C"], "B"),
        (vec!["New", "A", "B", "C"], "B"),
        (vec!["A", "C"], "C"),
    ] {
        let (mut s, now) = super::reading_panel(App::Files);
        let page = |s: &mut TuiState, names: Vec<&str>| {
            let req = s.panel_request(now, true).unwrap();
            assert_eq!(*req, Request::Files(files::Request::List { after: None }));
            s.finish_panel(
                &req,
                Some(Answer::Files(files::Answer::List {
                    rows: names
                        .into_iter()
                        .map(|n| (n.to_owned(), format!("File {n}")))
                        .collect(),
                    next: None,
                })),
            );
            screen(s, 54, 22)
        };
        let preview = |id: &str| {
            Request::Files(files::Request::Read {
                id: id.into(),
                action: files::Action::Preview,
            })
        };
        let before = page(&mut s, vec!["A", "B", "C"]);
        super::click_label(&mut s, &before, "File B");
        let read = s.panel_request(now, true).unwrap();
        assert_eq!(*read, preview("B"));
        s.finish_panel(
            &read,
            Some(Answer::Files(files::Answer::File {
                id: "B".into(),
                name: "File B".into(),
                bytes: 4,
                text: Some("Test".into()),
                png: None,
                can_open: false,
            })),
        );
        s.handle_key(Key::Esc);
        let after = page(&mut s, updated);
        assert!(after.contains(&format!("File {expected}")), "{after}");
        if after.contains("File New") {
            checkpoint(&s, 54, "scroll-files-return.svg");
        }
        s.handle_key(Key::Enter);
        assert_eq!(*s.panel_request(now, true).unwrap(), preview(expected));
    }
}

#[test]
fn files_keep_their_cursor_on_reverse_scroll_and_never_implicitly_open() {
    use vapor_proto::panel::App;
    use vapor_tui::app::panel::{Answer, Request, files};
    let (mut s, now) = super::reading_panel(App::Files);
    let install = |s: &mut TuiState, start: usize, after: Option<&str>, next: Option<&str>| {
        let req = s.panel_request(now, true).unwrap();
        assert_eq!(
            *req,
            Request::Files(files::Request::List {
                after: after.map(str::to_owned)
            })
        );
        s.finish_panel(
            &req,
            Some(Answer::Files(files::Answer::List {
                rows: (start..start + 6)
                    .map(|n| (format!("file-{n}"), format!("Map {n:02}")))
                    .collect(),
                next: next.map(str::to_owned),
            })),
        );
    };
    install(&mut s, 1, None, Some("cursor-2"));
    assert!(screen(&s, 54, 22).contains("Map 01"));
    s.handle_key(Key::End);
    assert!(screen(&s, 54, 22).contains("Map 06"));
    s.handle_mouse(mouse(Mouse::ScrollDown, 6, 6));
    install(&mut s, 7, Some("cursor-2"), None);
    assert!(screen(&s, 54, 22).contains("Map 07"));
    s.handle_mouse(mouse(Mouse::ScrollUp, 6, 6));
    install(&mut s, 1, None, Some("cursor-2"));
    assert!(screen(&s, 54, 22).contains("Map 06"));
    assert!(s.panel_request(now, true).is_none());
}

#[test]
fn files_read_each_screen_and_cross_a_page_of_unavailable_entries() {
    use vapor_proto::panel::App;
    use vapor_tui::app::panel::{Answer, Request, files};
    let (mut s, now) = super::reading_panel(App::Files);
    let load = |s: &mut TuiState,
                after: Option<&str>,
                rows: std::ops::Range<usize>,
                next: Option<&str>| {
        let req = s.panel_request(now, true).expect("one file list request");
        assert_eq!(
            *req,
            Request::Files(files::Request::List {
                after: after.map(str::to_owned)
            })
        );
        s.handle_key(Key::PageDown);
        assert!(s.panel_request(now, true).is_none());
        s.finish_panel(
            &req,
            Some(Answer::Files(files::Answer::List {
                rows: rows
                    .map(|n| (format!("file-{n}"), format!("Map {n:02}")))
                    .collect(),
                next: next.map(str::to_owned),
            })),
        );
    };
    let at =
        |s: &TuiState, name| super::support::sized_surface(54, 15, name, |f| ui::draw_frame(f, s));
    load(&mut s, None, 1..17, Some("page-b"));
    let first = screen(&s, 54, 15);
    let mut burst = s.clone();
    for _ in 0..19 {
        burst.handle_mouse(mouse(Mouse::ScrollDown, 5, 6));
    }
    assert!(burst.panel_request(now, true).is_none());
    assert!(screen(&burst, 54, 15).contains("Map 16"));
    burst.handle_mouse(mouse(Mouse::ScrollDown, 5, 6));
    load(&mut burst, Some("page-b"), 17..25, None);
    assert!(
        first.contains("Map 01") && !first.contains("Map 16"),
        "{first}"
    );
    let last = first
        .lines()
        .filter_map(|row| row.split_once("Map ").map(|(_, n)| &n[..2]))
        .next_back()
        .unwrap();
    s.handle_key(Key::PageDown);
    let second = at(&s, "scroll-files-screen.svg");
    assert!(
        !second.contains("Map 01") && second.contains(&format!("Map {last}")),
        "{second}"
    );
    assert!(s.panel_request(now, true).is_none());
    s.handle_key(Key::End);
    assert!(screen(&s, 54, 15).contains("Map 16"));
    s.handle_key(Key::PageDown);
    load(&mut s, Some("page-b"), 0..0, Some("page-c"));
    let gap = screen(&s, 54, 15);
    assert!(
        gap.contains("No files on this page") && gap.contains("PgDn") && gap.contains("PgUp"),
        "{gap}"
    );
    s.handle_key(Key::PageDown);
    load(&mut s, Some("page-c"), 33..49, None);
    let new = at(&s, "scroll-files-after-gap.svg");
    assert!(new.contains("Map 33") && !new.contains("Map 48"), "{new}");
    s.handle_key(Key::End);
    assert!(screen(&s, 54, 15).contains("Map 48"));
    s.handle_key(Key::PageUp);
    let prior = screen(&s, 54, 15);
    assert!(
        !prior.contains("Map 48") && prior.contains("Map "),
        "{prior}"
    );
    assert!(s.panel_request(now, true).is_none());
    s.handle_key(Key::Home);
    load(&mut s, None, 1..17, Some("page-b"));
    assert!(screen(&s, 54, 15).contains("Map 01"));
}
