// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Exercise the terminal and its private SQLite app library from a shared tab.
use super::*;
use vapor_app_core::local_apps::{AppsCommand, AppsRequest, execute};
use vapor_proto::panel::{App, Panel, Tab};
use vapor_tui::app::panel::{Answer, Request};

// spec[verify app.panel.custom]
#[test]
fn review_a_session_app_proposal_and_retry_a_lost_pin() {
    use KeyCode::{Char, End, Enter, Esc};
    let folder = tempfile::tempdir_in(vapor_os::private_file::app_test_parent().unwrap()).unwrap();
    let dir = folder.path().join("apps");
    let list = || {
        execute(
            &dir,
            AppsRequest {
                revision: None,
                command: AppsCommand::List,
            },
        )
        .unwrap()
    };
    let mut state = compact_sessions(vec![host_session("studio")]).with_local_apps(dir.clone());
    state.set_terminal_width(30);
    state.handle_key(Enter);
    let now = Instant::now();
    let query = state.panel_request(now, true).unwrap();
    let Request::Read(subject) = &*query else {
        panic!()
    };
    let mut panel = Panel::initial(subject.clone());
    let tab: Tab = serde_json::from_str(include_str!("app-proposal.json")).unwrap();
    assert_eq!(tab.app, App::Custom);
    panel.focus = Some(tab.id.clone());
    panel.tabs.push(tab.clone());
    panel.revision = 7;
    state.finish_panel(&query, Some(Answer::Panel(panel.clone())));
    let background = checkpoint(&state, 30, "proposal-background.svg");
    assert!(
        background.contains("v focus tabs") && !background.contains("Enter Review app"),
        "{background}"
    );
    assert!(!dir.exists());
    state.handle_key(Char('v'));
    assert!(state.panel_request(now, true).is_none());
    let offered = checkpoint(&state, 30, "proposal-offered.svg");
    assert!(
        offered.contains("Enter Review app")
            && offered.contains("Tag")
            && !offered.contains("draft-v1."),
        "{offered}"
    );
    assert!(!dir.exists());
    state.handle_key(Enter);
    state.wait_for_apps();
    let top = checkpoint(&state, 30, "proposal-start.svg");
    assert!(top.contains("New app") && top.contains("Reading"), "{top}");
    state.handle_key(Char('a'));
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(End);
    let bottom = checkpoint(&state, 30, "proposal-end.svg");
    assert!(
        bottom.contains("Save and pin") && bottom.contains("same copy"),
        "{bottom}"
    );
    state.handle_key(Esc);
    assert!(list().apps.is_empty());
    let mut saved = None;
    for attempt in 0..2 {
        state.set_terminal_width(80);
        checkpoint(
            &state,
            80,
            if attempt == 0 {
                "proposal-canceled.svg"
            } else {
                "proposal-reloaded.svg"
            },
        );
        state.handle_key(Enter);
        state.wait_for_apps();
        state.handle_key(End);
        let view = checkpoint(
            &state,
            80,
            if attempt == 0 {
                "proposal-review.svg"
            } else {
                "proposal-retry.svg"
            },
        );
        assert!(
            view.contains("Save and pin") && view.contains("Title") && view.contains("Cards"),
            "{view}"
        );
        state.handle_key(Char('a'));
        let check = state.panel_request(now, true).unwrap();
        assert!(matches!(&*check,Request::Read(next) if next == subject));
        state.finish_panel(&check, Some(Answer::Panel(panel.clone())));
        state.wait_for_apps();
        let request = state.panel_request(now, true).unwrap();
        let Request::Set(edit) = &*request else {
            panic!("{request:?}")
        };
        let local = list();
        assert_eq!(local.apps.len(), 1);
        assert_eq!(local.apps[0].view.name, tab.title);
        assert!(local.apps[0].items.is_empty());
        let mut expected = panel.clone();
        expected.tabs[1].title = "Custom app".into();
        expected.tabs[1].target = Some(local.apps[0].id.clone());
        assert_eq!(*edit, expected);
        if attempt == 0 {
            saved = Some(local);
            state.finish_panel(&request, None);
            let lost = checkpoint(&state, 80, "proposal-unconfirmed.svg");
            assert!(
                lost.contains("Saved here")
                    && lost.contains("refresh")
                    && !lost.contains("Enter open"),
                "{lost}"
            );
            state.handle_key(Char('r'));
            let refresh = state.panel_request(now, true).unwrap();
            assert!(matches!(&*refresh, Request::Read(_)));
            state.finish_panel(&refresh, Some(Answer::Panel(panel.clone())));
        } else {
            assert_eq!(saved.as_ref(), Some(&local));
            expected.revision += 1;
            panel = expected.clone();
            state.finish_panel(&request, Some(Answer::Panel(expected)));
        }
    }
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(Enter);
    state.wait_for_apps();
    let result = checkpoint(&state, 80, "proposal-installed.svg");
    assert!(
        result.contains("Reading") && result.contains("Add item"),
        "{result}"
    );
    // A second library window can remove an installation without changing
    // the panel on the host. Reopen the tab before changing the library.
    state.handle_key(Char('n'));
    for key in "Night train".chars().map(Char).chain([Enter]) {
        state.handle_key(key);
    }
    state.wait_for_apps();
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(Esc);
    state.handle_key(Esc);
    let reopened = state.panel_request(now, true).unwrap();
    assert!(matches!(&*reopened, Request::Read(_)));
    state.finish_panel(&reopened, Some(Answer::Panel(panel.clone())));
    assert!(state.panel_request(now, true).is_none());
    state.wait_for_apps();
    let record = checkpoint(&state, 80, "proposal-record.svg");
    assert!(
        record.contains("Night train") && record.contains("Reading"),
        "{record}"
    );

    let apps = list();
    execute(
        &dir,
        AppsRequest {
            revision: Some(apps.revision),
            command: AppsCommand::DeleteApp {
                app: apps.apps[0].id.clone(),
            },
        },
    )
    .unwrap();
    let later = now + std::time::Duration::from_secs(6);
    let refresh = state.panel_request(later, true).unwrap();
    assert!(matches!(&*refresh, Request::Read(_)));
    state.finish_panel(&refresh, Some(Answer::Panel(panel)));
    assert!(state.panel_request(later, true).is_none());
    state.wait_for_apps();
    let removed = checkpoint(&state, 80, "proposal-removed.svg");
    assert!(
        removed.contains("App unavailable") && !removed.contains("Night train"),
        "{removed}"
    );
    drop(state);
    folder.close().unwrap();
}
