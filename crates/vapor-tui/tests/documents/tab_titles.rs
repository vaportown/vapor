// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A title belongs to the selected tab, even if the host reorders the strip.
use super::*;
use crossterm::event::KeyModifiers;
use serde_json::json;
use vapor_proto::panel::{App, Kind, Panel, Tab};
use vapor_tui::app::panel::{Answer, Request};

#[path = "browser_visit.rs"]
mod browser_visit;

fn panel_with_review(mission: bool) -> (TuiState, Instant, Panel) {
    let mut state = compact_sessions(vec![host_session("studio")]);
    state.enable_session_input(true);
    if mission {
        state.handle_key(KeyCode::Char('5'));
        state.missions.push(serde_json::from_value(json!({
            "id":"guides", "host":"studio", "revision":7, "status":"paused",
            "brief":{"title":"Care for the guides","instructions":"Check onboarding.","project":"Guides",
                "cwd":"/demo/guides","work_class":"taste","daily_microfuel":20000000,
                "capacity_microfuel":60000000,"estimate_microfuel":10000000,"wake":{"kind":"manual"}},
            "balance_microfuel":0, "goals":[], "pending_wake":false
        })).unwrap());
    }
    state.handle_key(KeyCode::Enter);
    let now = Instant::now();
    let request = state.panel_request(now, true).unwrap();
    let Request::Read(subject) = &*request else {
        panic!()
    };
    let mut panel = Panel::initial(subject.clone());
    assert_eq!(
        subject.kind,
        if mission {
            Kind::Mission
        } else {
            Kind::Session
        }
    );
    if mission {
        assert!(panel.tabs.is_empty());
        panel.revision = 4;
        panel.tabs.push(Tab {
            id: "forum".into(),
            title: "Forum".into(),
            app: App::Forum,
            pinned: true,
            target: None,
        });
    } else {
        assert!(panel.tabs[0].pinned && panel.tabs[0].app == App::Forum);
    }
    state.finish_panel(&request, Some(Answer::Panel(panel.clone())));
    let forum = state.panel_request(now, true).unwrap();
    assert!(
        matches!(&*forum, Request::Forum { project, thread: None, .. }
        if project == if mission { "Guides" } else { "Terminal" })
    );
    state.finish_panel(
        &forum,
        Some(Answer::Forum(vapor_proto::ViewNode::SectionList {
            sections: vec![],
        })),
    );
    state.handle_key(KeyCode::Char('v'));
    (state, now, panel)
}

#[test]
fn a_short_panel_keeps_a_direct_return_and_its_guide() {
    use super::scrolling::screen;
    use KeyCode::{Char, Esc, F};
    for (mission, label, image) in [
        (false, "v Session", "keys-session-short.svg"),
        (true, "v Mission", "keys-mission-short.svg"),
    ] {
        let (mut state, now, _) = panel_with_review(mission);
        state.set_terminal_width(30);
        let before = support::sized_surface(30, 8, image, |f| ui::draw_frame(f, &state));
        assert!(
            before.contains(label) && before.contains("? Keys"),
            "{before}"
        );
        click_label(&mut state, &before, "? Keys");
        assert!(screen(&state, 30, 8).contains("Esc back"));
        state.handle_key(Esc);
        assert_eq!(screen(&state, 30, 8), before.trim_end_matches('\n'));
        let mut by_key = state.clone();
        by_key.handle_key(Char('v'));
        click_label(&mut by_key, &before, label);
        let returned = screen(&by_key, 30, 8);
        assert!(!returned.contains(label), "{returned}");
        let mut by_click = state.clone();
        click_label(&mut by_click, &before, label);
        click_label(&mut by_click, &before, label);
        assert_eq!(screen(&by_click, 30, 8), returned);
        state.handle_key(F(2));
        click_label(&mut state, &before, label);
        state.handle_key(Char('v'));
        state.handle_key(Char('?'));
        state.set_terminal_width(128);
        let typed = screen(&state, 128, 22);
        assert!(typed.contains("v?") && !typed.contains(label), "{typed}");
        state.handle_key(Esc);
        assert!(screen(&state, 128, 22).contains(label));
        assert!(state.panel_request(now, true).is_none());
    }
}

// spec[verify ui.focus.navigation] spec[verify field.tab.several]
#[test]
fn panel_keys_return_to_the_same_tab_and_leave_the_title_to_the_editor() {
    use super::scrolling::screen;
    use KeyCode::{Char, Delete, Esc, F};
    for mission in [false, true] {
        let (mut state, now, _) = panel_with_review(mission);
        let width = if mission { 128 } else { 30 };
        state.set_terminal_width(width);
        let before = screen(&state, width, 22);
        assert!(
            before.contains("? Keys") && before.contains("Esc back"),
            "{before}"
        );
        if mission {
            state.handle_key(F(1));
        } else {
            assert!(before.contains("v Session"), "{before}");
            click_label(&mut state, &before, "? Keys");
        }
        let guide = checkpoint(
            &state,
            width,
            if mission {
                "keys-panel-wide.svg"
            } else {
                "keys-panel.svg"
            },
        );
        for hint in [
            "Space collapse",
            "-/= resize",
            "F2 rename",
            "p pin or unpin",
            "[/] move",
            "Del close",
            "+ then d",
            "Esc back",
        ] {
            assert!(guide.contains(hint), "{hint} missing in {guide}");
        }
        assert!(guide.contains(if mission {
            "v return to Mission"
        } else {
            "v return to session"
        }));
        assert!(!guide.contains("New prompt") && !guide.contains("Care for the guides"));
        for key in [Delete, Char('p'), F(2), Char('+'), Char('d')] {
            assert_eq!(state.handle_key(key), None);
        }
        click_label(&mut state, &guide, "Esc back");
        state.handle_key(Delete);
        state.handle_key(Char('p'));
        assert!(state.panel_request(now, true).is_none());
        assert_eq!(screen(&state, width, 22), before);
        state.handle_key(F(2));
        state.paste_reading("Review");
        click_label(&mut state, &before, "? Keys");
        state.handle_modified_key(Char('?'), KeyModifiers::SHIFT);
        state.handle_key(F(1));
        let draft = if mission {
            chapter_frame_at(&state, width)
        } else {
            checkpoint(&state, width, "keys-panel-title.svg")
        };
        assert!(
            draft.contains("Review?") && !draft.contains("? Keys"),
            "{draft}"
        );
        state.handle_key(Esc);
        let back = screen(&state, width, 22);
        assert_eq!(back, before);
        state.handle_modified_key(Char('?'), KeyModifiers::SHIFT);
        assert_eq!(screen(&state, width, 22), guide.trim_end_matches('\n'));
        assert!(!screen(&state, 30, 8).contains("+ then d"));
        state.handle_key(KeyCode::End);
        assert!(screen(&state, 30, 8).contains("+ then d"));
        state.handle_key(Esc);
        assert_eq!(screen(&state, width, 22), before);
        state.handle_key(Char('+'));
        state.handle_key(Char('?'));
        assert_eq!(state.handle_key(Char('d')), Some(TuiAction::OpenPanelDocs));
        assert!(state.panel_request(now, true).is_none());
    }
}

// The Swift Browser client drives a real host in scripts/test-browser-panel.py.
// Read its exact post-conflict revision here on every terminal platform.
// spec[verify view.browser.pin]
#[test]
fn browser_tab_survives_a_racing_edit_and_preserves_the_session_strip() {
    use super::scrolling::screen;
    use KeyCode::Char;

    let (mut state, now, base) = panel_with_review(false);
    state.handle_key(Char('v'));
    let mut fields = serde_json::to_value(&base).unwrap();
    let receipt: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(include_str!("browser-panel.json")).unwrap();
    fields.as_object_mut().unwrap().extend(receipt);
    let mut pinned: Panel = serde_json::from_value(fields).unwrap();
    assert!(pinned.valid() && pinned.subject == base.subject);
    assert_eq!(pinned.tabs[0], base.tabs[0]);
    assert_eq!(pinned.tabs[1].app, App::Links);
    assert_eq!(pinned.tabs[2].app, App::Browser);
    assert!(pinned.tabs[2].pinned);
    assert_eq!(pinned.focus.as_deref(), Some(pinned.tabs[2].id.as_str()));

    let later = now + Duration::from_secs(6);
    let read = state.panel_request(later, true).unwrap();
    assert_eq!(&*read, &Request::Read(base.subject));
    state.finish_panel(&read, Some(Answer::Panel(pinned.clone())));
    state.set_terminal_width(42);
    state.handle_key(Char('v'));
    let compact =
        support::sized_surface(42, 16, "browser-pinned.svg", |f| ui::draw_frame(f, &state));
    assert!(
        compact.contains("Browser") && compact.contains("tab_17"),
        "{compact}"
    );
    state.set_terminal_width(136);
    let wide = checkpoint(&state, 136, "browser-wide.svg");
    assert!(
        wide.contains("p unpin") && !wide.contains("Enter open"),
        "{wide}"
    );
    assert_eq!(state.handle_key(KeyCode::Enter), None);
    assert!(state.panel_request(later, true).is_none());
    for label in ["Forum", "Sources", "Browser", "tab_17"] {
        assert!(wide.contains(label), "{wide}");
    }

    state.handle_key(Char('p'));
    let write = state.panel_request(later, true).unwrap();
    pinned.tabs[2].pinned = false;
    assert_eq!(&*write, &Request::Set(pinned.clone()));
    pinned.revision += 1;
    state.finish_panel(&write, Some(Answer::Panel(pinned)));
    let unpinned = checkpoint(&state, 136, "browser-unpinned.svg");
    assert!(
        unpinned.contains("p pin") && !unpinned.contains("p unpin"),
        "{unpinned}"
    );
    assert!(state.panel_request(later, false).is_none());
    assert!(!screen(&state, 136, 24).contains("tab_17"));
}

// spec[verify field.tab.several] spec[verify field.agent.tabs+2]
#[test]
fn panel_keys_never_apply_a_buffered_edit_to_a_replacement_tab() {
    use super::scrolling::screen;
    let (mut state, now, mut panel) = panel_with_review(false);
    state.set_terminal_width(30);
    let ready = screen(&state, 30, 22);
    state.handle_key(KeyCode::Char('?'));
    let guide = screen(&state, 30, 22);
    let later = now + Duration::from_secs(6);
    let refresh = state.panel_request(later, true).unwrap();
    assert!(matches!(&*refresh, Request::Read(_)));
    panel.revision += 1;
    panel.tabs[0].id = "new".into();
    panel.tabs[0].title = "Reference".into();
    panel.tabs[0].app = App::Browser;
    panel.focus = Some("new".into());
    state.finish_panel(&refresh, Some(Answer::Panel(panel.clone())));
    assert_eq!(screen(&state, 30, 22), guide);
    state.handle_key(KeyCode::Esc);
    state.handle_key(KeyCode::Delete);
    click_label(&mut state, &ready, "F2 Rename");
    assert!(state.panel_request(later, true).is_none());
    let current = screen(&state, 30, 22);
    assert!(
        current.contains("Reference") && current.contains("? Keys"),
        "{current}"
    );
    state.handle_key(KeyCode::Char('p'));
    let edit = state.panel_request(later, true).unwrap();
    panel.tabs[0].pinned = false;
    assert_eq!(&*edit, &Request::Set(panel));
}

// spec[verify field.tab.several] spec[verify field.agent.tabs+2]
#[test]
fn rename_the_same_tab_after_a_conflict_and_reconcile_a_lost_reply_once() {
    let (mut s, now, mut panel) = panel_with_review(false);
    s.set_terminal_width(30);
    let first = checkpoint(&s, 30, "tab-title-before.svg");
    assert!(first.contains("F2 Rename"), "{first}");
    click_label(&mut s, &first, "F2 Rename");
    s.paste_reading("Weekly reviw");
    s.handle_key(KeyCode::Left);
    s.handle_key(KeyCode::Char('e'));
    let draft = checkpoint(&s, 30, "tab-title-draft.svg");
    assert!(
        draft.contains("Weekly review")
            && draft.contains("Enter save")
            && draft.contains("Esc cancel")
            && !draft.contains("i Reply")
            && !draft.contains("n New prompt")
            && !draft.contains("/ search"),
        "{draft}"
    );
    assert!(
        s.panel_request(now + Duration::from_secs(6), true)
            .is_none()
    );
    // Delete edits the text at the caret.
    s.handle_key(KeyCode::Delete);
    s.handle_modified_key(KeyCode::Char('z'), KeyModifiers::CONTROL);
    s.handle_key(KeyCode::Enter);
    let save = s.panel_request(now, true).unwrap();
    let Request::Set(change) = &*save else {
        panic!()
    };
    let mut expected = panel.clone();
    expected.tabs[0].title = "Weekly review".into();
    assert_eq!(change, &expected);
    s.handle_key(KeyCode::Enter);
    s.finish_panel(&save, None);
    let read = s.panel_request(now, true).unwrap();
    assert!(matches!(&*read, Request::Read(scope) if scope==&panel.subject));
    panel.revision += 1;
    panel.tabs[0].title = "Team notes".into();
    panel.tabs.insert(
        0,
        Tab {
            id: "other".into(),
            title: "Overview".into(),
            app: App::Notes,
            target: None,
            pinned: true,
        },
    );
    panel.focus = Some("other".into());
    s.finish_panel(&read, Some(Answer::Panel(panel.clone())));
    s.handle_key(KeyCode::Enter);
    assert!(
        s.panel_request(now, true).is_none(),
        "a new title needs a visible review"
    );
    s.set_terminal_width(128);
    let conflict = checkpoint(&s, 128, "tab-title-conflict.svg");
    assert!(
        conflict.contains("Team notes")
            && conflict.contains("Weekly review")
            && conflict.contains("Enter replace")
            && !conflict.contains("i Reply")
            && !conflict.contains("n New prompt")
            && !conflict.contains("/ search"),
        "{conflict}"
    );
    for key in "qivx+".chars() {
        s.handle_key(KeyCode::Char(key));
        s.handle_modified_key(KeyCode::Char('z'), KeyModifiers::CONTROL);
    }
    assert!(!s.should_quit && s.panel_request(now, true).is_none());
    click_label(&mut s, &conflict, "Enter replace");
    let second = s.panel_request(now, true).unwrap();
    let Request::Set(retry) = &*second else {
        panic!()
    };
    panel.tabs[1].title = "Weekly review".into();
    assert_eq!(retry, &panel);
    s.finish_panel(&second, None);
    let check = s.panel_request(now, true).unwrap();
    assert!(matches!(&*check, Request::Read(scope) if scope == &panel.subject));
    panel.revision += 1;
    s.finish_panel(&check, Some(Answer::Panel(panel)));
    let done = checkpoint(&s, 128, "tab-title-recovered.svg");
    assert!(
        done.contains("Weekly review")
            && done.contains("Overview")
            && !done.contains("Enter replace"),
        "{done}"
    );
    assert!(
        s.panel_request(now, true).is_none(),
        "reconciliation must not replay a write"
    );
}

// spec[verify field.tab.forum-pinned+2] spec[verify app.panel.built-ins+2]
// spec[verify app.panel.discovery] spec[verify app.panel.vocabulary]
#[test]
fn closing_the_last_forum_tab_leaves_apps_available_on_sessions_and_missions() {
    for mission in [false, true] {
        let (mut s, now, mut panel) = panel_with_review(mission);
        let width = if mission { 128 } else { 30 };
        s.set_terminal_width(width);
        let ready = checkpoint(
            &s,
            width,
            if mission {
                "mission-title-before.svg"
            } else {
                "panel-forum-default.svg"
            },
        );
        assert!(
            ready.contains("Forum") && ready.contains("F2 Rename"),
            "{ready}"
        );
        if mission {
            s.handle_key(KeyCode::F(2));
            s.paste_reading("Guide review");
            let draft = checkpoint(&s, width, "mission-title-edit.svg");
            assert!(
                draft.contains("Guide review")
                    && draft.contains("Enter save")
                    && !draft.contains("i Ask")
                    && !draft.contains("Continue chat"),
                "{draft}"
            );
            click_label(&mut s, &draft, "Enter save");
            let save = s.panel_request(now, true).unwrap();
            let Request::Set(change) = &*save else {
                panic!()
            };
            panel.tabs[0].title = "Guide review".into();
            assert_eq!(change, &panel);
            panel.revision += 1;
            s.finish_panel(&save, Some(Answer::Panel(panel.clone())));
            let saved = checkpoint(&s, width, "mission-title-saved.svg");
            assert!(
                saved.contains("Guide review") && saved.contains("F2 Rename"),
                "{saved}"
            );
        }
        s.handle_key(KeyCode::F(2));
        s.paste_reading("Do not save");
        s.handle_key(KeyCode::Esc);
        assert!(s.panel_request(now, true).is_none());
        if mission {
            // spec[verify field.agent.visibility+2]
            s.handle_key(KeyCode::Char(' '));
            let collapsed = checkpoint(&s, width, "mission-title-collapsed.svg");
            assert!(
                collapsed.contains("Guide review")
                    && collapsed.contains("Expand")
                    && !collapsed.contains("F2 Rename"),
                "{collapsed}"
            );
            click_label(&mut s, &collapsed, "Expand");
        }
        s.handle_key(KeyCode::Delete);
        let close = s.panel_request(now, true).unwrap();
        let Request::Set(page) = &*close else {
            panic!()
        };
        panel.tabs.clear();
        assert_eq!(page, &panel);
        panel.revision += 1;
        s.finish_panel(&close, Some(Answer::Panel(panel.clone())));
        let empty = checkpoint(
            &s,
            width,
            if mission {
                "mission-title-empty.svg"
            } else {
                "panel-forum-empty.svg"
            },
        );
        assert!(
            !empty.contains("Do not save")
                && !empty.contains("F2 Rename")
                && empty.contains("+ Apps")
                && empty.contains("No tabs")
                && !empty.contains("p pin")
                && !empty.contains("Enter open")
                && !empty.contains("Del close"),
            "{empty}"
        );
        if mission {
            s.handle_key(KeyCode::Char('+'));
        } else {
            click_label(&mut s, &empty, "+ Apps");
        }
        let apps = checkpoint(
            &s,
            width,
            if mission {
                "mission-title-apps.svg"
            } else {
                "panel-forum-apps.svg"
            },
        );
        for label in [
            "Forum",
            "Browser",
            "Music",
            "Links",
            "Notes",
            "Files",
            "Custom apps",
            "Docs",
        ] {
            assert!(apps.contains(label), "{label}: {apps}");
        }
        assert!(
            !apps.contains("Field")
                && !apps.contains("Do not save")
                && !apps.contains("i Reply")
                && !apps.contains("i Ask")
                && !apps.contains("n New prompt")
                && !apps.contains("/ search"),
            "{apps}"
        );
        if mission {
            assert_eq!(
                s.handle_key(KeyCode::Char('d')),
                Some(TuiAction::OpenPanelDocs)
            );
            s.handle_key(KeyCode::Enter);
        } else {
            assert_eq!(
                activate_label(&mut s, &apps, "d Docs"),
                Some(TuiAction::OpenPanelDocs)
            );
            click_label(&mut s, &apps, "Forum");
        }
        let pin = s.panel_request(now, true).unwrap();
        let Request::Set(added) = &*pin else { panic!() };
        assert_eq!(added.subject, panel.subject);
        assert_eq!(added.revision, panel.revision);
        let [tab] = added.tabs.as_slice() else {
            panic!()
        };
        assert!(tab.pinned && tab.app == App::Forum && tab.id != "forum");
        assert_eq!(added.focus.as_ref(), Some(&tab.id));
        let mut restored = added.clone();
        restored.revision += 1;
        s.finish_panel(&pin, Some(Answer::Panel(restored)));
        let request = s.panel_request(now, true).unwrap();
        assert!(
            matches!(&*request, Request::Forum { project, thread:None, .. } if project == if mission { "Guides" } else { "Terminal" })
        );
        s.finish_panel(
            &request,
            Some(Answer::Forum(vapor_proto::ViewNode::SectionList {
                sections: vec![],
            })),
        );
        let again = checkpoint(
            &s,
            width,
            if mission {
                "mission-title-restored.svg"
            } else {
                "panel-forum-restored.svg"
            },
        );
        assert!(
            again.contains("Forum")
                && again.contains("No threads here yet")
                && !again.contains("No tabs"),
            "{again}"
        );
    }
}
