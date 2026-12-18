// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    TuiAction, activate_label, checkpoint, compact_sessions, host_session, scrolling::screen, task,
};
use crossterm::event::KeyCode as Key;
use vapor_app_core::WorkspaceTab;
use vapor_proto::{
    missions::{
        Mission,
        local::{KeptMission, KeptPage},
    },
    session_approval::Subject,
};

fn scheduled(host: &str, title: &str, rev: u64) -> Mission {
    serde_json::from_value(serde_json::json!({
        "id":"shared","host":host,"revision":rev,"status":"paused",
        "brief":{"title":title, "instructions":"Try the installer.", "project":"Guides",
            "cwd":"/demo","work_class":"taste","daily_microfuel":20000000,
            "capacity_microfuel":60000000,"estimate_microfuel":10000000,"wake":{"kind":"manual"}},
        "balance_microfuel":20000000,"goals":[],"pending_wake":false
    }))
    .unwrap()
}

// spec[verify list.one]
#[test]
fn sessions_and_missions_share_one_list_without_sharing_a_target() {
    let mut s = compact_sessions(vec![host_session("studio")]);
    let guides = scheduled("studio", "Installer review", 7);
    s.replace_mission_page(vec![guides.clone()], vec![], false);
    s.set_terminal_width(30);
    let list = checkpoint(&s, 30, "one-list.svg");
    for text in ["Installer review", "paused", "studio", "Working"] {
        assert!(list.contains(text), "missing {text} in {list}");
    }
    assert_eq!(s.selected_task().unwrap().id, "shared");
    s.handle_key(Key::Up);
    assert!(s.selected_task().is_none());
    s.set_terminal_width(120);
    let wide = checkpoint(&s, 120, "one-list-wide.svg");
    assert!(
        wide.contains("Enter detail") && !wide.contains(". actions"),
        "{wide}"
    );
    for key in ['o', 'i', '.', 'p', 'w'] {
        assert_eq!(s.handle_key(Key::Char(key)), None);
    }
    assert_eq!(s.workspace, WorkspaceTab::Sessions);
    assert_eq!(
        s.handle_key(Key::Enter),
        Some(TuiAction::MissionHistory {
            id: "shared".into(),
            host: "studio".into()
        })
    );
    assert_eq!(s.workspace, WorkspaceTab::Missions);
    assert!(s.mission_detail);
    s.handle_key(Key::Esc);
    assert_eq!(s.workspace, WorkspaceTab::Sessions);
    s.set_terminal_width(30);
    let seen = screen(&s, 30, 22);
    let other = scheduled("desk", "Kitchen refresh", 7);
    s.replace_mission_page(vec![other], vec![], false);
    assert_eq!(activate_label(&mut s, &seen, "Installer review"), None);
    assert_eq!(s.handle_key(Key::Enter), None);
    assert_eq!(s.workspace, WorkspaceTab::Sessions);
    assert!(!s.detail_open && !s.mission_detail);
    let changed = checkpoint(&s, 30, "one-list-changed.svg");
    assert!(
        !changed.contains("Installer review") && changed.contains("Kitchen refresh"),
        "{changed}"
    );
    assert_eq!(
        activate_label(&mut s, &changed, "Kitchen refresh"),
        Some(TuiAction::MissionHistory {
            id: "shared".into(),
            host: "desk".into()
        })
    );
    s.handle_key(Key::Esc);
    s.handle_key(Key::Down);
    assert_eq!(s.selected_task().unwrap().id, "shared");
    assert_eq!(s.handle_key(Key::Enter), None);
    assert!(s.detail_open && !s.mission_detail);
}

fn kept() -> KeptPage {
    KeptPage {
        host_id: "studio".into(),
        next: None,
        missions: vec![KeptMission {
            id: "m_00000000000000000000000001".into(),
            title: "Summer report".into(),
            project: Some("Finance".into()),
            status: "active".into(),
            revision: 2,
            can_prompt: true,
            subject: Some(Subject {
                host_id: "studio".into(),
                task_id: "shared".into(),
                session_id: "wrapper".into(),
                created_at_secs: 12,
            }),
        }],
    }
}

// spec[verify list.one]
#[test]
fn kept_session_requires_the_visible_wrapper_even_when_its_title_matches() {
    let original = host_session("studio");
    let mut s = compact_sessions(vec![original.clone()]);
    s.enable_session_input(true);
    s.enable_manual_missions();
    s.kept_host(Some("studio"));
    s.replace_kept_page(Some(kept()));
    let frame = screen(&s, 54, 22);
    assert!(
        frame.contains("Summer report") && frame.contains("kept · active"),
        "{frame}"
    );
    assert_eq!(activate_label(&mut s, &frame, "Summer report"), None);
    s.set_terminal_width(30);
    let detail = checkpoint(&s, 30, "one-list-kept.svg");
    assert!(
        detail.contains("s Open session") && detail.contains("Esc back"),
        "{detail}"
    );
    let mut replacement = original.clone();
    replacement.session_id = Some(vapor_proto::SessionId("different".into()));
    s.update_tasks(vec![replacement]);
    assert_eq!(activate_label(&mut s, &detail, "s Open session"), None);
    assert_eq!(s.handle_key(Key::Char('s')), None);
    assert!(s.selected_task().is_none());
    assert!(!screen(&s, 30, 22).contains("s Open session"));
    s.update_tasks(vec![original]);
    let fresh = screen(&s, 30, 22);
    assert_eq!(activate_label(&mut s, &fresh, "s Open session"), None);
    assert_eq!(s.selected_task().unwrap().id, "shared");
    assert!(s.detail_open);
    s.handle_key(Key::Esc);
    s.handle_key(Key::Home);
    s.enable_session_input(false);
    let denied = checkpoint(&s, 30, "one-list-withdrawn.svg");
    assert!(
        !denied.contains("Summer report") && denied.contains("studio"),
        "{denied}"
    );
    assert_eq!(s.handle_key(Key::Enter), None);
    assert!(!s.detail_open);
    s.handle_key(Key::Down);
    assert_eq!(s.selected_task().unwrap().id, "shared");
}

// spec[verify list.one] spec[verify mission.reader.latest]
#[test]
fn only_ended_missions_with_a_closed_pass_move_to_the_archive() {
    for width in [30, 128] {
        let mut s = compact_sessions(vec![]);
        s.set_terminal_width(width);
        let mut old = scheduled("studio", "Old guide", 4);
        old.status = vapor_proto::missions::MissionStatus::Ended;
        old.id = "archived-guide".into();
        let mut open = old.clone();
        open.id = "draft".into();
        open.brief.title = "Finishing up".into();
        open.active_run_id = Some("last".into());
        let current = scheduled("studio", "Current guide", 5);
        let page = vec![old.clone(), open.clone(), current.clone()];
        s.replace_mission_page(page.clone(), vec![], true);
        let list = screen(&s, width, 22);
        let (active, archive) = list
            .split_once("Archived Missions")
            .unwrap_or_else(|| panic!("{list}"));
        assert!(
            active.contains("Finishing up") && active.contains("Current guide"),
            "{list}"
        );
        assert!(
            archive.contains("Old guide") && !active.contains("Old guide"),
            "{list}"
        );
        assert_eq!(s.missions, page);
        s.handle_key(Key::Char('/'));
        for c in "archived".chars() {
            s.handle_key(Key::Char(c));
        }
        s.handle_key(Key::Enter);
        let filtered = screen(&s, width, 22);
        assert!(
            filtered.contains("Old guide") && !filtered.contains("Finishing up"),
            "{filtered}"
        );
        assert_eq!(
            s.handle_key(Key::Enter),
            Some(TuiAction::MissionHistory {
                id: old.id,
                host: old.host
            })
        );
        assert_eq!(s.handle_key(Key::Char('w')), None);
    }
}

#[test]
fn mission_search_handles_duplicate_titles_refresh_and_a_sessionless_list() {
    let mut s = compact_sessions(vec![]);
    let first = scheduled("studio", "Installer review", 1);
    let second = scheduled("desk", "Installer review", 2);
    s.replace_mission_page(vec![first.clone(), second.clone()], vec![], false);
    assert!(screen(&s, 54, 22).contains("Installer review"));
    s.handle_key(Key::Char('/'));
    for c in "desk review".chars() {
        s.handle_key(Key::Char(c));
    }
    s.handle_key(Key::Enter);
    let filtered = screen(&s, 54, 22);
    assert_eq!(
        filtered.matches("Installer review").count(),
        1,
        "{filtered}"
    );
    assert_eq!(
        s.handle_key(Key::Enter),
        Some(TuiAction::MissionHistory {
            id: "shared".into(),
            host: "desk".into()
        })
    );
    s.handle_key(Key::Esc);
    s.handle_key(Key::Esc);
    s.replace_mission_page(vec![second.clone(), first.clone()], vec![], false);
    s.set_terminal_width(120);
    assert!(screen(&s, 120, 22).contains("Host  desk"));
    s.replace_mission_page(
        vec![first.clone(), scheduled("desk", "New plan", 3)],
        vec![],
        false,
    );
    assert_eq!(s.handle_key(Key::Enter), None);
    assert_eq!(s.workspace, WorkspaceTab::Sessions);
    s.replace_mission_page(vec![first.clone(), first], vec![], false);
    s.handle_key(Key::Home);
    assert_eq!(s.handle_key(Key::Enter), None);
    assert_eq!(s.workspace, WorkspaceTab::Sessions);
}

#[test]
fn short_pages_and_grid_movement_cross_the_mission_boundary() {
    let tasks = (0..8)
        .map(|n| task(&format!("s{n}"), &format!("Account {n}"), "working"))
        .collect();
    let mut s = compact_sessions(tasks);
    let missions = (0..6)
        .map(|n| scheduled(&format!("host-{n}"), &format!("Guide {n}"), 1))
        .collect();
    s.replace_mission_page(missions, vec![], false);
    s.set_terminal_width(30);
    s.handle_key(Key::Home);
    let first = screen(&s, 30, 13);
    assert!(
        first.contains("Guide 0") && !first.contains("Guide 5"),
        "{first}"
    );
    s.handle_key(Key::PageDown);
    assert!(!screen(&s, 30, 13).contains("Guide 0"));
    s.handle_key(Key::End);
    let last = screen(&s, 30, 13);
    assert!(
        !last.contains("Guide 0") && s.selected_task().is_some(),
        "{last}"
    );
    s.set_terminal_width(120);
    s.handle_key(Key::Home);
    for _ in 0..6 {
        s.handle_key(Key::Char('j'));
    }
    let _ = screen(&s, 120, 24);
    s.handle_key(Key::Right);
    let id = s.selected_task().unwrap().id.clone();
    s.handle_key(Key::Up);
    assert!(s.selected_task().is_none());
    assert!(screen(&s, 120, 24).contains("Guide 5"));
    s.handle_key(Key::Down);
    assert_eq!(s.selected_task().unwrap().id, id);
}

#[test]
fn a_page_belongs_only_to_the_selected_mission_kind() {
    let mut s = compact_sessions(vec![host_session("studio")]);
    s.enable_session_input(true);
    s.enable_manual_missions();
    s.kept_host(Some("studio"));
    let mut first = kept();
    first.next = Some(first.missions[0].id.clone());
    s.replace_kept_page(Some(first));
    s.replace_mission_page(vec![scheduled("studio", "Check release", 1)], vec![], false);
    s.handle_key(Key::Home);
    let before = screen(&s, 54, 22);
    assert!(before.contains("] next"), "{before}");
    assert_eq!(s.handle_key(Key::Char(']')), Some(TuiAction::NextMissions));
    let next = s.work_read(Some(true)).unwrap();
    assert_eq!(next.scheduled(), (Some("studio"), None));
    assert_eq!(
        next.kept(),
        (Some("studio"), Some("m_00000000000000000000000001"))
    );
    let mut later = kept();
    later.missions[0].id = "m_00000000000000000000000002".into();
    later.missions[0].title = "Winter report".into();
    let scheduled_page = vapor_proto::missions::MissionList {
        host: "studio".into(),
        missions: s.missions.clone(),
        next_cursor: None,
    };
    s.handle_key(Key::Down);
    assert!(s.handle_key(Key::Char(']')).is_none());
    s.receive_work(
        next.clone(),
        Some(scheduled_page.clone()),
        Some(later.clone()),
    );
    assert_eq!(before.matches("Summer report").count(), 1);
    assert!(screen(&s, 54, 22).contains("Summer report"));
    s.handle_key(Key::Home);
    s.receive_work(next, Some(scheduled_page.clone()), Some(later));
    let moved = screen(&s, 54, 22);
    assert!(
        moved.contains("Winter report")
            && moved.contains("[ previous")
            && moved.contains("Check release"),
        "{moved}"
    );
    assert_eq!(
        s.handle_key(Key::Char('[')),
        Some(TuiAction::PreviousMissions)
    );
    let back = s.work_read(Some(false)).unwrap();
    assert_eq!(back.kept(), (Some("studio"), None));
    let mut foreign = kept();
    foreign.host_id = "guest".into();
    s.receive_work(back, Some(scheduled_page), Some(foreign));
    let cleared = screen(&s, 54, 22);
    assert!(!cleared.contains("Winter report") && !cleared.contains("Summer report"));
    assert!(cleared.contains("Check release"));
}

#[test]
fn paging_scheduled_missions_does_not_send_the_kept_cursor_or_another_hosts_key() {
    use vapor_proto::missions::MissionList;
    let mut s = compact_sessions(vec![]);
    let first = scheduled("studio", "January", 2);
    s.replace_mission_page(vec![first.clone()], vec![], true);
    let next = s.work_read(Some(true)).unwrap();
    assert_eq!(next.scheduled(), (Some("studio"), Some("shared")));
    assert_eq!(next.kept(), (None, None));
    let mut last = scheduled("studio", "December", 1);
    last.id = "z".into();
    s.receive_work(
        next,
        Some(MissionList {
            host: "studio".into(),
            missions: vec![last],
            next_cursor: None,
        }),
        None,
    );
    assert!(screen(&s, 54, 22).contains("December"));
    assert_eq!(
        s.handle_key(Key::Char('[')),
        Some(TuiAction::PreviousMissions)
    );
    let back = s.work_read(Some(false)).unwrap();
    assert_eq!(back.scheduled(), (Some("studio"), None));
    s.receive_work(
        back,
        Some(MissionList {
            host: "studio".into(),
            missions: vec![first],
            next_cursor: Some("shared".into()),
        }),
        None,
    );
    assert!(s.mission_cursors.is_empty() && screen(&s, 54, 22).contains("January"));
}

#[test]
fn a_kept_reader_survives_empty_session_polls_and_stays_closed_after_access_is_restored() {
    let mut s = compact_sessions(vec![]);
    s.enable_session_input(true);
    s.enable_manual_missions();
    s.kept_host(Some("studio"));
    s.replace_kept_page(Some(kept()));
    s.handle_key(Key::Enter);
    s.update_tasks(vec![]);
    assert!(s.detail_open && screen(&s, 30, 22).contains("Summer report"));
    s.enable_session_input(false);
    assert!(!s.detail_open);
    s.enable_session_input(true);
    s.kept_host(Some("studio"));
    s.replace_kept_page(Some(kept()));
    assert!(screen(&s, 30, 22).contains("Summer report"));
    s.handle_key(Key::Enter);
    assert!(!s.detail_open);
    s.handle_key(Key::Home);
    s.handle_key(Key::Enter);
    assert!(s.detail_open);
}

#[test]
fn a_link_to_the_same_wrapper_still_requires_the_painted_mission() {
    let mut s = compact_sessions(vec![host_session("studio")]);
    s.set_terminal_width(120);
    s.enable_session_input(true);
    s.enable_manual_missions();
    s.kept_host(Some("studio"));
    let mut page = kept();
    let mut second = page.missions[0].clone();
    second.id = "m_00000000000000000000000002".into();
    second.title = "Winter report".into();
    page.missions.push(second);
    s.replace_kept_page(Some(page));
    s.handle_key(Key::Home);
    let frame = screen(&s, 120, 24);
    assert!(frame.contains("s Open session"));
    s.handle_key(Key::Char('j'));
    s.handle_key(Key::Char('s'));
    assert!(s.selected_task().is_none());
    assert_eq!(activate_label(&mut s, &frame, "s Open session"), None);
    assert!(s.selected_task().is_none());
    assert!(screen(&s, 120, 24).contains("s Open session"));
    s.handle_key(Key::Char('s'));
    assert_eq!(s.selected_task().unwrap().id, "shared");
}

#[test]
fn an_empty_page_recovers_from_the_start_without_selecting_another_row() {
    use vapor_proto::missions::MissionList;
    let mut s = compact_sessions(vec![]);
    let first = scheduled("studio", "January", 2);
    s.replace_mission_page(vec![first.clone()], vec![], true);
    let next = s.work_read(Some(true)).unwrap();
    s.receive_work(
        next,
        Some(MissionList {
            host: "studio".into(),
            missions: vec![],
            next_cursor: None,
        }),
        None,
    );
    let read = s.work_read(None).unwrap();
    assert_eq!(read.scheduled().1, None);
    s.receive_work(
        read,
        Some(MissionList {
            host: "studio".into(),
            missions: vec![first],
            next_cursor: None,
        }),
        None,
    );
    assert!(screen(&s, 54, 22).contains("January"));
    assert_eq!(s.handle_key(Key::Enter), None);
    s.handle_key(Key::Home);
    assert!(matches!(
        s.handle_key(Key::Enter),
        Some(TuiAction::MissionHistory { .. })
    ));
}
