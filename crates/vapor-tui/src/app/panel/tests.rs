// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use vapor_app_core::local_apps::{AppsCommand, AppsReply, AppsRequest, execute};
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

#[test]
fn focus_loss_closes_the_browser_and_cancels_the_pending_preview() {
    let (mut s, now) = session(App::Browser);
    let mut live = s.tasks[0].clone();
    live.pid = Some(99);
    s.update_tasks(vec![live]);
    let tab = &mut s.panel.panel.as_mut().unwrap().tabs[0];
    tab.target = Some("tab_17".into());
    s.graphics_mode = crate::GraphicsMode::KittyGraphics;
    assert!(s.can_expand_browser());
    s.handle_key(Key::Char('e'));
    let read = s.panel_request(now, true).unwrap();
    assert!(s.pending_browser(&read));
    s.activity_focus(false);
    assert!(!s.pending_browser(&read) && !s.can_expand_browser());
    s.handle_key(Key::Char('e'));
    assert!(!s.browser_expanded());
    s.activity_focus(true);
    assert!(s.can_expand_browser() && !s.browser_expanded());
    s.handle_key(Key::Char('e'));
    let current = s.panel_request(now, true).unwrap();
    s.finish_panel(&read, None);
    assert!(s.pending_browser(&current));
    use base64::Engine;
    let Request::Browser(query) = &*current else {
        panic!()
    };
    let tab = json!({"tabId":"tab_17","link":{"sessionId":"wrapper","taskId":"shared"},
        "origin":"https://example.invalid","profile":"default",
        "documentId":"C844F457-27A9-4858-B6D7-8A39E4DD1C6E","canPick":true,"canPreview":true});
    let tabs = serde_json::to_vec(&json!({"ok":true,"data":[tab]})).unwrap();
    let page = query.resolve(&s.tasks, &tabs).unwrap();
    let image = include_bytes!("../../../tests/documents/browser-report.jpg");
    let data = serde_json::to_vec(&json!({"ok":true,"data":{"tab":tab,"preview":
        base64::engine::general_purpose::STANDARD.encode(image)}}))
    .unwrap();
    let answer = query.finish(page, Some(&data)).unwrap();
    s.finish_panel(&current, Some(Answer::Browser(Box::new(answer))));
    let mut terminal = Terminal::new(TestBackend::new(54, 22)).unwrap();
    terminal.draw(|f| crate::ui::draw_frame(f, &s)).unwrap();
    let area = Rect::new(0, 0, 54, 22);
    let previous = crate::ui::kitty_overlay(&s, area);
    assert!(previous.changes(&Default::default()).contains("a=T,"));
    s.activity_focus(false);
    terminal.draw(|f| crate::ui::draw_frame(f, &s)).unwrap();
    let change = crate::ui::kitty_overlay(&s, area).changes(&previous);
    assert!(change.contains("a=d,d=I,") && !change.contains("a=T,"));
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

fn library(s: &TuiState, command: AppsCommand) -> AppsReply {
    let dir = s.apps_directory.as_ref().unwrap();
    let revision = execute(
        dir,
        AppsRequest {
            revision: None,
            command: AppsCommand::List,
        },
    )
    .unwrap()
    .revision;
    execute(
        dir,
        AppsRequest {
            revision: Some(revision),
            command,
        },
    )
    .unwrap()
}

fn choose_installed(s: &mut TuiState) {
    s.handle_key(Key::Char('+'));
    s.handle_key(Key::End);
    assert!(paint(s, 10).contains("Custom apps"));
    s.handle_key(Key::Enter);
    s.wait_for_apps();
}

fn close_library(mut s: TuiState, dir: tempfile::TempDir) {
    s.apps_worker
        .finish_library(s.apps_directory.take().unwrap());
    drop(s);
    dir.close().expect("remove the complete app fixture");
}

// spec[verify app.panel.custom]
#[test]
fn an_open_tab_rechecks_the_installation_when_another_window_removes_it() {
    let dir = tempfile::tempdir_in(vapor_os::private_file::app_test_parent().unwrap()).unwrap();
    let (mut s, now) = session(App::Custom);
    s.apps_directory = Some(dir.path().join("apps"));
    let name = "Listening log".to_owned();
    let create = AppsCommand::Create { name };
    let id = library(&s, create.clone()).focus.unwrap();
    library(
        &s,
        AppsCommand::SaveItem {
            app: id.clone(),
            id: None,
            values: vapor_proto::local_apps::AppValues {
                title: "Night train".into(),
                ..Default::default()
            },
        },
    );
    let page = s.panel.panel.as_mut().unwrap();
    page.tabs[0].target = Some(id.clone());
    let same = page.clone();
    assert!(s.panel_request(now, true).is_none());
    s.wait_for_apps();
    assert!(paint(&s, 10).contains("Night train"));
    let mut before_refresh = s.clone();
    let later = now + Duration::from_secs(6);
    let mut picker = s.clone();
    picker.handle_key(Key::Char('+'));
    assert!(picker.choosing_app());
    let mut reading = s.clone();
    reading.handle_key(Key::Esc);
    assert!(reading.panel_request(later, true).is_some());
    assert!(reading.panel.custom_refresh.is_some());
    reading.open_reading_chip(vapor_library::references::Target::Public(
        "https://example.invalid/reading".into(),
    ));
    assert!(reading.temporary_reader());

    library(&s, AppsCommand::DeleteApp { app: id.clone() });
    let replacement = library(&s, create).focus.unwrap();
    assert_ne!(id, replacement);

    // Enter must not reuse the previous copy even before the next host read.
    before_refresh.handle_key(Key::Enter);
    before_refresh.wait_for_apps();
    let opened = before_refresh.apps.as_ref().unwrap();
    let lines = opened.tab_lines(10, &Cell::default(), true).join("\n");
    assert!(
        lines.contains("App unavailable") && !lines.contains("Night train"),
        "{lines}"
    );
    drop(before_refresh);

    // Neither returning from a citation nor closing the picker can repaint
    // cached titles or collect the old window's pending library read.
    reading.panel_control(Control::ReturnToTurn);
    picker.handle_key(Key::Esc);
    for mut returned in [reading, picker] {
        assert!(returned.panel.custom.is_none() && returned.panel.custom_refresh.is_none());
        assert!(!paint(&returned, 10).contains("Night train"));
        returned.panel_request(later, true);
        returned.wait_for_apps();
        assert!(paint(&returned, 10).contains("App unavailable"));
    }

    let request = s.panel_request(later, true).unwrap();
    assert!(matches!(&*request, Request::Read(_)));
    s.finish_panel(&request, Some(Answer::Panel(same)));
    assert!(s.panel_request(later, true).is_none());
    s.wait_for_apps();
    let rows = paint(&s, 10);
    assert!(
        rows.contains("App unavailable")
            && !rows.contains("Night train")
            && !rows.contains("Listening log"),
        "{rows}"
    );
    close_library(s, dir);
}

// spec[verify app.panel.custom]
#[test]
fn an_expired_choice_never_selects_its_replacement_even_with_the_same_name() {
    let dir = tempfile::tempdir_in(vapor_os::private_file::app_test_parent().unwrap()).unwrap();
    let (mut s, now) = session(App::Browser);
    s.apps_directory = Some(dir.path().join("apps"));
    let create = AppsCommand::Create {
        name: "Reading".into(),
    };
    let previous = library(&s, create.clone()).focus.unwrap();
    choose_installed(&mut s);
    assert!(paint(&s, 10).contains("Reading"));
    library(
        &s,
        AppsCommand::DeleteApp {
            app: previous.clone(),
        },
    );
    let current = library(&s, create).focus.unwrap();
    assert_ne!(current, previous);
    mouse(&mut s, MouseEventKind::Down(MouseButton::Left), 1);
    s.wait_for_apps();
    assert!(paint(&s, 10).contains("Apps changed"));
    s.handle_key(Key::Enter);
    assert!(s.panel_request(now, true).is_none());
    s.handle_key(Key::Char('r'));
    s.wait_for_apps();
    mouse(&mut s, MouseEventKind::Down(MouseButton::Left), 1);
    assert!(
        s.panel_request(now, true).is_none(),
        "stale pointer after reload"
    );
    assert!(paint(&s, 10).contains("Reading"));
    mouse(&mut s, MouseEventKind::Down(MouseButton::Left), 1);
    s.wait_for_apps();
    let save = s.panel_request(now, true).unwrap();
    let Request::Set(mut panel) = (*save).clone() else {
        panic!()
    };
    assert_eq!(panel.tabs[1].target, Some(current));
    assert!(!format!("{panel:?}").contains("Reading"));
    panel.revision += 1;
    panel.tabs[1].title = "Shelf".into();
    panel.tabs[1].pinned = false;
    s.finish_panel(&save, Some(Answer::Panel(panel.clone())));
    choose_installed(&mut s);
    assert!(paint(&s, 10).contains("Reading"));
    s.handle_key(Key::Enter);
    s.wait_for_apps();
    panel.tabs[1].pinned = true;
    assert_eq!(
        s.panel_request(now, true).as_deref(),
        Some(&Request::Set(panel))
    );
    close_library(s, dir);
}

// spec[verify app.panel.custom]
#[test]
fn a_scrolled_pin_cannot_follow_a_replacement_wrapper_or_old_pointer() {
    let dir = tempfile::tempdir_in(vapor_os::private_file::app_test_parent().unwrap()).unwrap();
    let (mut s, now) = session(App::Browser);
    s.apps_directory = Some(dir.path().join("apps"));
    for i in 0..8 {
        library(
            &s,
            AppsCommand::Create {
                name: format!("Entry {i}"),
            },
        );
    }
    choose_installed(&mut s);
    assert!(paint(&s, 10).contains("Entry 7"));
    mouse(&mut s, MouseEventKind::ScrollDown, 2);
    assert!(!paint(&s, 10).contains("Entry 7"));
    s.handle_key(Key::PageDown);
    s.handle_key(Key::End);
    s.handle_key(Key::Enter);
    s.wait_for_apps();
    assert!(s.panel_request(now, true).is_none());
    let rows = paint(&s, 10);
    assert!(rows.lines().nth(3).unwrap().contains("Entry 0"), "{rows}");
    mouse(&mut s, MouseEventKind::Down(MouseButton::Left), 3);
    let mut next = s.selected_task().unwrap().clone();
    next.session_id = Some(vapor_proto::SessionId("another-wrapper".into()));
    s.update_tasks(vec![next]);
    s.wait_for_apps();
    let read = s.panel_request(now, true).unwrap();
    let Request::Read(subject) = &*read else {
        panic!("{read:?}")
    };
    s.finish_panel(&read, Some(Answer::Panel(Panel::initial(subject.clone()))));
    mouse(&mut s, MouseEventKind::Down(MouseButton::Left), 3);
    s.wait_for_apps();
    assert!(!s.choosing_app() && !s.panel.changing_tabs());
    assert!(!paint(&s, 10).contains("Entry 0"));
    close_library(s, dir);
}

// spec[verify app.panel.custom]
#[test]
fn pin_confirmation_stays_with_its_current_visit_and_panel_revision() {
    let dir = tempfile::tempdir_in(vapor_os::private_file::app_test_parent().unwrap()).unwrap();
    let (mut s, now) = session(App::Browser);
    choose_installed(&mut s);
    assert!(paint(&s, 10).contains("local host"));
    for key in [Key::Enter, Key::Char('6'), Key::Esc, Key::Esc] {
        s.handle_key(key);
    }
    assert!(s.apps.is_none() && s.panel_request(now, true).is_none());
    s.apps_directory = Some(dir.path().join("apps"));
    choose_installed(&mut s);
    assert!(paint(&s, 10).contains("No apps installed"));
    s.handle_key(Key::Esc);
    s.handle_key(Key::Esc);
    library(
        &s,
        AppsCommand::Create {
            name: "Reading".into(),
        },
    );
    choose_installed(&mut s);
    assert!(paint(&s, 10).contains("Reading"));
    s.handle_key(Key::Enter);
    s.handle_key(Key::Esc);
    s.wait_for_apps();
    s.handle_key(Key::Enter);
    assert!(paint(&s, 10).contains("Custom apps"));
    assert!(s.panel_request(now, true).is_none());
    s.handle_key(Key::Enter);
    s.wait_for_apps();
    assert!(paint(&s, 10).contains("Reading"));
    let later = now + Duration::from_secs(6);
    let refresh = s.panel_request(later, true).unwrap();
    let mut panel = s.panel.panel.clone().unwrap();
    panel.revision += 1;
    s.finish_panel(&refresh, Some(Answer::Panel(panel)));
    s.handle_key(Key::Enter);
    s.wait_for_apps();
    assert!(paint(&s, 10).contains("Apps changed"));
    assert!(s.panel_request(later, true).is_none());
    s.handle_key(Key::Char('r'));
    s.wait_for_apps();
    assert!(paint(&s, 10).contains("Reading"));
    s.handle_key(Key::Enter);
    assert!(s.panel_request(later, false).is_none());
    s.wait_for_apps();
    let next = s.panel_request(later, true).unwrap();
    assert!(matches!(&*next, Request::Read(_)));
    assert!(!paint(&s, 10).contains("Reading"));
    close_library(s, dir);
}

fn suggested_app() -> (TuiState, Instant, tempfile::TempDir) {
    let dir = tempfile::tempdir_in(vapor_os::private_file::app_test_parent().unwrap()).unwrap();
    let (mut s, now) = session(App::Custom);
    s.apps_directory = Some(dir.path().join("apps"));
    let tab = &mut s.panel.panel.as_mut().unwrap().tabs[0];
    tab.title = "Reading".into();
    tab.target = Some("draft-v1.0123456789abcdef0123456789abcdef.cards.note-url".into());
    assert!(s.panel_request(now, true).is_none());
    assert!(!s.apps_directory.as_ref().unwrap().exists());
    assert!(paint(&s, 16).contains("Review app"));
    s.handle_key(Key::Enter);
    s.wait_for_apps();
    (s, now, dir)
}

fn approve(s: &mut TuiState, now: Instant) -> Arc<Request> {
    s.handle_key(Key::End);
    let screen = paint(s, 16);
    assert!(screen.contains("Save and pin"), "{screen}");
    s.handle_key(Key::Char('a'));
    let request = s.panel_request(now, true).unwrap();
    assert!(matches!(&*request, Request::Read(_)));
    request
}

#[test]
fn a_proposal_requires_visible_approval_and_fresh_library_and_session() {
    let (mut s, now, dir) = suggested_app();
    s.handle_key(Key::Char('a'));
    assert!(s.panel_request(now, true).is_none());
    assert!(library(&s, AppsCommand::List).apps.is_empty());
    let request = approve(&mut s, now);
    let mut changed = s.panel.panel.clone().unwrap();
    changed.tabs[0].title = "Replacement".into();
    changed.revision += 1;
    s.finish_panel(&request, Some(Answer::Panel(changed.clone())));
    s.wait_for_apps();
    assert!(library(&s, AppsCommand::List).apps.is_empty());
    assert!(s.panel_request(now, true).is_none());
    assert!(paint(&s, 16).contains("Review app"));
    s.handle_key(Key::Enter);
    s.wait_for_apps();
    let request = approve(&mut s, now);
    library(
        &s,
        AppsCommand::Create {
            name: "Another window".into(),
        },
    );
    s.finish_panel(&request, Some(Answer::Panel(changed)));
    s.wait_for_apps();
    assert!(paint(&s, 16).contains("unavailable"));
    assert!(s.panel_request(now, true).is_none());
    assert_eq!(library(&s, AppsCommand::List).apps.len(), 1);
    close_library(s, dir);
}

#[test]
fn a_removed_installation_between_save_and_receipt_cannot_be_pinned() {
    let (mut s, now, dir) = suggested_app();
    let check = approve(&mut s, now);
    let panel = s.panel.panel.clone().unwrap();
    s.finish_panel(&check, Some(Answer::Panel(panel)));
    // The write has committed, but this visit has not processed its reply.
    s.apps_worker
        .finish_library(s.apps_directory.clone().unwrap());
    let id = library(&s, AppsCommand::List).apps[0].id.clone();
    library(&s, AppsCommand::DeleteApp { app: id });
    library(
        &s,
        AppsCommand::Create {
            name: "Reading".into(),
        },
    );
    s.wait_for_apps();
    assert!(s.panel_request(now, true).is_none());
    assert!(paint(&s, 16).contains("unavailable"));
    close_library(s, dir);
}

#[test]
fn a_replaced_wrapper_or_denied_read_cannot_approve_a_proposal() {
    for replaced in [true, false] {
        let (mut s, now, dir) = suggested_app();
        let request = approve(&mut s, now);
        let page = s.panel.panel.clone().unwrap();
        if replaced {
            let mut task = s.selected_task().unwrap().clone();
            task.session_id = Some(vapor_proto::SessionId("other".into()));
            s.update_tasks(vec![task]);
        } else {
            s.finish_panel(&request, None);
        }
        s.finish_panel(&request, Some(Answer::Panel(page)));
        s.wait_for_apps();
        assert!(library(&s, AppsCommand::List).apps.is_empty());
        assert!(!s.panel.changing_tabs());
        close_library(s, dir);
    }
}

#[test]
fn a_short_review_cannot_skip_fields_or_repin_a_deliberately_unpinned_tab() {
    let (mut s, now, dir) = suggested_app();
    s.handle_key(Key::Esc);
    let initial = s.panel.panel.as_mut().unwrap();
    initial.tabs[0].pinned = false;
    initial.revision += 1;
    let original = initial.clone();
    assert!(paint(&s, 16).contains("Review app"));
    s.handle_key(Key::Enter);
    s.wait_for_apps();
    s.panel.height = Some(4);
    s.handle_key(Key::End);
    let first = paint(&s, 16);
    assert!(
        first.contains("New app") && !first.contains("Save and link"),
        "{first}"
    );
    s.handle_key(Key::Char('a'));
    assert!(s.panel_request(now, true).is_none());
    let mut seen = false;
    for _ in 0..12 {
        s.handle_key(Key::End);
        let screen = paint(&s, 16);
        if screen.contains("Save and link") {
            seen = true;
            break;
        }
        assert!(!screen.contains("Save and pin"));
    }
    assert!(seen);
    s.handle_key(Key::Char('a'));
    let check = s.panel_request(now, true).unwrap();
    s.finish_panel(&check, Some(Answer::Panel(original.clone())));
    s.wait_for_apps();
    let save = s.panel_request(now, true).unwrap();
    let Request::Set(edit) = &*save else { panic!() };
    assert!(!edit.tabs[0].pinned && edit.focus == original.focus);
    close_library(s, dir);
}

#[test]
fn a_canceled_proposal_disarms_a_buffered_save_and_late_reply() {
    let (mut s, now, dir) = suggested_app();
    let check = approve(&mut s, now);
    let original = s.panel.panel.clone().unwrap();
    s.handle_key(Key::Esc);
    s.handle_key(Key::Char('a'));
    s.finish_panel(&check, Some(Answer::Panel(original)));
    s.wait_for_apps();
    assert!(library(&s, AppsCommand::List).apps.is_empty());
    assert!(s.panel_request(now, true).is_none());
    close_library(s, dir);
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

#[test]
fn a_title_requires_the_visible_revision_and_never_exposes_an_editor_to_a_new_owner() {
    let (mut s, now) = session(App::Browser);
    s.handle_key(Key::F(2));
    assert!(!s.editing_tabs());
    assert!(paint(&s, 16).contains("F2 Rename"));
    let mut page = s.panel.panel.clone().unwrap();
    let later = now + Duration::from_secs(6);
    let old = s.panel_request(later, true).unwrap();
    page.revision += 1;
    page.tabs[0].title = "New title".into();
    s.finish_panel(&old, Some(Answer::Panel(page.clone())));
    s.handle_key(Key::F(2));
    assert!(
        !s.editing_tabs(),
        "a stale hit area cannot edit a new revision"
    );
    assert!(paint(&s, 16).contains("F2 Rename"));
    let pending = s
        .panel_request(later + Duration::from_secs(6), true)
        .unwrap();
    s.handle_key(Key::F(2));
    s.paste_reading("Private decision");
    s.finish_panel(&pending, None);
    assert!(paint(&s, 16).contains("Private decision"));
    assert!(!format!("{:?}", s.panel).contains("Private decision"));
    s.handle_key(Key::Enter);
    let save = s.panel_request(later, true).unwrap();
    assert!(matches!(&*save, Request::Set(p) if p.revision == page.revision));
    assert!(s.panel_request(later, false).is_none());
    page.revision += 1;
    page.tabs[0].title = "Private decision".into();
    s.finish_panel(&save, Some(Answer::Panel(page)));
    assert!(!paint(&s, 16).contains("Private decision"));
    assert!(matches!(
        s.panel_request(later, true).as_deref(),
        Some(Request::Read(_))
    ));
}

#[test]
fn a_title_checks_the_whole_paste_and_keeps_workspace_keys_local() {
    let (mut s, now) = session(App::Browser);
    paint(&s, 16);
    s.handle_key(Key::F(2));
    for bad in [
        "first\nsecond",
        "text\u{1b}[31m",
        "bad\u{202e}override",
        &"猫".repeat(65),
    ] {
        s.paste_reading(bad);
        let frame = paint(&s, 16);
        assert!(
            !frame.contains("first") && !frame.contains("override") && !frame.contains("猫"),
            "{frame}"
        );
        s.handle_key(Key::Enter);
        assert!(s.panel_request(now, true).is_none());
    }
    for key in "qivx".chars() {
        s.handle_key(Key::Char(key));
    }
    assert!(!s.should_quit);
    s.paste_reading("e\u{301}");
    s.handle_key(Key::Backspace);
    let choice = format!("qivx{}", "猫".repeat(60));
    s.paste_reading(&"猫".repeat(60));
    let frame = paint(&s, 16);
    assert!(
        frame.contains("Enter save") && frame.contains("qivx"),
        "{frame}"
    );
    s.handle_key(Key::Enter);
    let save = s.panel_request(now, true).unwrap();
    let Request::Set(changed) = &*save else {
        panic!()
    };
    assert_eq!(changed.tabs[0].title, choice);
    let mut saved = changed.clone();
    saved.revision += 1;
    s.finish_panel(&save, Some(Answer::Panel(saved)));
    assert!(!s.editing_tabs());
    assert!(paint(&s, 16).contains("qivx"));
}

#[test]
fn shrinking_the_window_disarms_save_until_the_whole_title_fits_again() {
    let (mut s, now) = session(App::Browser);
    s.panel.panel.as_mut().unwrap().tabs[0].title = "猫".repeat(64);
    assert!(paint(&s, 16).contains("F2 Rename"));
    s.handle_key(Key::F(2));
    s.paste_reading("Replacement");
    assert!(paint(&s, 16).contains("Enter save"));
    let small = paint(&s, 5);
    assert!(
        small.contains("Enlarge to save")
            && small.contains("Esc cancel")
            && !small.contains("Enter save"),
        "{small}"
    );
    s.handle_key(Key::Enter);
    assert!(s.panel_request(now, true).is_none());
    assert!(paint(&s, 16).contains("Enter save"));
    s.handle_key(Key::Enter);
    assert!(
        matches!(s.panel_request(now,true).as_deref(),Some(Request::Set(p)) if p.tabs[0].title == "Replacement")
    );
}

#[test]
fn a_lost_rename_cannot_follow_a_replaced_target_or_a_failed_read() {
    for replaced in [false, true] {
        let (mut s, now) = session(App::Browser);
        paint(&s, 16);
        s.handle_key(Key::F(2));
        s.paste_reading("Sensitive draft");
        assert!(paint(&s, 16).contains("Enter save"));
        s.handle_key(Key::Enter);
        let set = s.panel_request(now, true).unwrap();
        s.finish_panel(&set, None);
        let check = s.panel_request(now, true).unwrap();
        assert!(matches!(&*check, Request::Read(_)));
        assert!(paint(&s, 16).contains("Checking title"));
        let response = replaced.then(|| {
            let mut replacement = s.panel.panel.clone().unwrap();
            replacement.revision += 1;
            replacement.tabs[0].target = Some("other-page".into());
            Answer::Panel(replacement)
        });
        s.finish_panel(&check, response);
        let frame = paint(&s, 16);
        assert!(
            !s.editing_tabs() && !frame.contains("Sensitive draft"),
            "{frame}"
        );
        assert!(
            frame.contains(if replaced {
                "Tab changed"
            } else {
                "Tabs unavailable"
            }),
            "{frame}"
        );
        s.handle_key(Key::Enter);
        assert!(s.panel_request(now, true).is_none());
    }
}

// spec[verify ui.focus.navigation]
#[test]
fn forum_focus_routes_paste_repeated_keys_and_wheel_to_the_displayed_page() {
    use crossterm::event::{Event, KeyEvent, KeyEventKind as Kind};
    let (mut state, now) = session(App::Forum);
    state.panel.load_forum(Some("notes".into()));
    let request = state.panel_request(now, true).unwrap();
    state.finish_panel(
        &request,
        Some(Answer::Forum(ViewNode::ThreadView {
            thread_id: "notes".into(),
            title: "Trip notes".into(),
            status: "open".into(),
            next: None,
            start: None,
            posts: vec![vapor_proto::ThreadPostNode {
                id: "one".into(),
                author: "Guide".into(),
                badge: None,
                created_at_secs: 1,
                body: "**Route**\n\n".repeat(25),
            }],
        })),
    );
    let screen = |state: &TuiState| {
        let mut terminal = Terminal::new(TestBackend::new(54, 14)).unwrap();
        terminal.draw(|f| crate::ui::draw_frame(f, state)).unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
    };
    let mut recorder =
        crate::dictation::VoiceDriver::new(Box::new(|_| panic!("unexpected recorder")));
    let mut send = |state: &mut TuiState, event| {
        assert!(crate::handle_event(state, &mut recorder, event, true).is_empty());
    };
    let key = |code, kind| Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind));
    state.draft = "Unsent".into();
    state.handle_key(Key::Char('/'));
    send(&mut state, Event::Paste("clif".into()));
    send(&mut state, key(Key::Char('f'), Kind::Press));
    assert!(paint(&state, 14).contains("cliff"));
    state.handle_key(Key::Esc);
    assert!(paint(&state, 14).contains("f Full"));
    send(&mut state, key(Key::Char('f'), Kind::Repeat));
    assert!(!state.reading_full_forum());
    send(&mut state, key(Key::Char('f'), Kind::Press));
    let first = screen(&state);
    assert!(first.contains("Trip notes") && first.contains("Tab Source"));
    send(&mut state, Event::Paste("f\nq".into()));
    send(&mut state, key(Key::Tab, Kind::Release));
    send(&mut state, key(Key::Tab, Kind::Repeat));
    assert_eq!(screen(&state), first);
    mouse(&mut state, MouseEventKind::ScrollDown, 5);
    assert!(!screen(&state).contains("Trip notes"));
    send(&mut state, key(Key::Up, Kind::Repeat));
    assert_eq!(screen(&state), first);
    assert!(!state.should_quit);
    assert_eq!(state.draft, "Unsent");
    assert!(state.panel_request(now, true).is_none());
    let mut replacement = state.selected_task().unwrap().clone();
    replacement.session_id = Some(vapor_proto::SessionId("replacement".into()));
    state.update_tasks(vec![replacement]);
    assert!(!state.reading_full_forum());
    assert!(!screen(&state).contains("Trip notes"));
}
