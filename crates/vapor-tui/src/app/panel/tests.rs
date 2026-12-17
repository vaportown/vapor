// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use vapor_proto::{
    ViewSection,
    search::{ForumMatch, ForumMatches, ForumMode},
};

fn session(app: App) -> (TuiState, Instant) {
    let mut s = TuiState::new(
        Default::default(),
        crate::GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    s.set_terminal_width(54);
    s.handle_key(Key::Char('1'));
    let session = json!({
        "id": "shared", "host_id": "studio", "session_id": "wrapper", "title": "Panel",
        "state": "working", "provider": "codex", "project": "Terminal", "prompt": "",
        "cwd": "/example", "rex_session": "demo", "headline": "",
        "created_at_secs": 1, "updated_at_secs": 2
    });
    s.update_tasks(vec![serde_json::from_value(session).unwrap()]);
    s.enable_session_input(true);
    s.handle_key(Key::Enter);
    let now = Instant::now();
    let request = s.panel_request(now, true).unwrap();
    let Request::Read(subject) = &*request else {
        panic!()
    };
    let mut panel = Panel::initial(subject.clone());
    panel.tabs[0].app = app;
    panel.tabs[0].title = "Panel".into();
    s.finish_panel(&request, Some(Answer::Panel(panel)));
    s.handle_key(Key::Char('v'));
    s.panel.height = Some(10);
    (s, now)
}

fn paint(s: &TuiState, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(54, height)).unwrap();
    s.frame.borrow_mut().clear();
    terminal
        .draw(|frame| {
            s.panel_area(frame, frame.area());
        })
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .chunks(54)
        .map(|line| line.iter().map(|c| c.symbol()).collect::<String>() + "\n")
        .collect()
}

fn mouse(s: &mut TuiState, kind: MouseEventKind, row: u16) {
    assert!(
        s.handle_mouse(MouseEvent {
            kind,
            row,
            column: 2,
            modifiers: KeyModifiers::empty(),
        })
        .is_none()
    );
}

fn rows(s: &TuiState) -> Vec<usize> {
    paint(s, 14)
        .lines()
        .filter_map(|line| {
            let (_, number) = line.split_once("Entry ")?;
            Some(number.trim().parse().unwrap())
        })
        .collect()
}

fn check_window(s: &mut TuiState, count: usize) {
    let first = (0..count).collect::<Vec<_>>();
    assert_eq!(rows(s), first);
    s.handle_key(Key::Down);
    assert_eq!(rows(s), first);
    s.handle_key(Key::Home);
    mouse(s, MouseEventKind::ScrollDown, 3);
    assert_eq!(rows(s), (1..=count).collect::<Vec<_>>());
    mouse(s, MouseEventKind::ScrollUp, 3);
    assert_eq!(rows(s), first);
    s.handle_key(Key::PageDown);
    assert_eq!(rows(s), (count - 1..2 * count - 1).collect::<Vec<_>>());
}

#[test]
fn short_picker_scrolls_immediately_and_only_confirms_a_painted_choice() {
    let (mut s, now) = session(App::Browser);
    s.handle_key(Key::Char('+'));
    assert!(paint(&s, 10).lines().nth(1).unwrap().contains("Forum"));
    mouse(&mut s, MouseEventKind::ScrollDown, 2);
    assert!(paint(&s, 10).lines().nth(1).unwrap().contains("Browser"));
    s.handle_key(Key::PageDown);
    s.handle_key(Key::Enter);
    assert!(s.panel_request(now, true).is_none());
    assert!(paint(&s, 10).lines().nth(1).unwrap().contains("Links"));
    s.handle_key(Key::Enter);
    let request = s.panel_request(now, true).unwrap();
    assert!(matches!(&*request, Request::Set(p) if p.tabs.last().unwrap().app == App::Links));
}

#[test]
fn forum_and_two_line_results_scroll_independently_and_keep_their_targets() {
    let (mut s, now) = session(App::Forum);
    let request = s.panel_request(now, true).unwrap();
    let items = (0..20)
        .map(|n| ViewListItem {
            id: n.to_string(),
            title: format!("Entry {n}"),
            badge: None,
            subtitle: None,
            accent_hex: None,
        })
        .collect();
    s.finish_panel(
        &request,
        Some(Answer::Forum(ViewNode::SectionList {
            sections: vec![ViewSection {
                id: "threads".into(),
                title: "Threads".into(),
                badge: None,
                items,
            }],
        })),
    );
    check_window(&mut s, 7);
    let previous = rows(&s);
    s.handle_key(Key::Char('/'));
    s.paste_reading("word");
    assert!(paint(&s, 14).contains("/ word"));
    mouse(&mut s, MouseEventKind::ScrollDown, 2);
    s.handle_key(Key::Enter);
    let query = s.panel_request(now, true).unwrap();
    s.handle_key(Key::PageDown);
    s.finish_panel(
        &query,
        Some(Answer::Matches(ForumMatches {
            host_id: "studio".into(),
            project: "Terminal".into(),
            mode: ForumMode::Lexical,
            partial: false,
            hits: (0..20)
                .map(|n| ForumMatch {
                    id: n.to_string(),
                    thread_id: "test".into(),
                    title: format!("Entry {n}"),
                    snippet: "word".into(),
                })
                .collect(),
        })),
    );
    check_window(&mut s, 3);
    mouse(&mut s, MouseEventKind::Down(MouseButton::Left), 4);
    let post = s.panel_request(now, true).unwrap();
    assert!(
        matches!(&*post, Request::Post { start, .. } if start.post == "2" && start.offset == 0)
    );
    s.handle_key(Key::Esc);
    s.handle_key(Key::Esc);
    assert_eq!(rows(&s), previous);
}

#[test]
fn files_and_reading_lists_page_by_painted_rows_without_opening_anything() {
    for app in [App::Files, App::Notes, App::Links] {
        let (mut s, now) = session(app);
        let request = s.panel_request(now, true).unwrap();
        let reply = match &*request {
            Request::Files(files::Request::List { .. }) => Answer::Files(files::Answer::List {
                rows: (0..20)
                    .map(|n| (n.to_string(), format!("Entry {n}")))
                    .collect(),
                next: None,
            }),
            Request::Reader(query) => {
                let subject = &s.panel.owner.as_ref().unwrap().subject;
                let entries = (0..20)
                    .map(|n| {
                        let title = format!("Entry {n}");
                        let id = n.to_string();
                        if app == App::Links {
                            json!({"item":{"id":id, "title":title}, "excerpt":"Details"})
                        } else {
                            json!({"id":id, "title":title, "source":"terminal",
                                   "created_at":10, "subject":subject})
                        }
                    })
                    .collect::<Vec<_>>();
                let data = if app == App::Notes {
                    json!({"notes":entries})
                } else {
                    json!({"hits":entries})
                };
                Answer::Reader(query.answer(&serde_json::to_vec(&data).unwrap()).unwrap())
            }
            _ => panic!(),
        };
        s.finish_panel(&request, Some(reply));
        check_window(&mut s, if app == App::Files { 8 } else { 6 });
        assert!(s.panel_request(now, true).is_none());
    }
}
