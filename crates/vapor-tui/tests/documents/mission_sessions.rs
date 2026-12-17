// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Follow a Mission's newest run and its separate discussion through the
//! shipping renderer and the same keys and pointer targets as a live session.

use super::{
    KeyCode as Key, TaskRecord, TuiAction, TuiState, activate_label, checkpoint, host_session,
    returned_mission_chat,
};
use serde_json::json;
use vapor_app_core::WorkspaceTab;
use vapor_tui::app::{passes::Page, reply::InputRequest};

fn child(host: &str, id: &str, title: &str) -> TaskRecord {
    let mut row = host_session(host);
    row.id = id.into();
    row.title = title.into();
    row.session_id = Some(vapor_proto::SessionId(format!("{id}-wrapper")));
    row.facets.insert(
        "vapor.mission".into(),
        json!({"mission_id":"guides","run_id":id,"work_class":"taste"}),
    );
    row
}

fn passes(state: &mut TuiState, run: &str, next: Option<&str>) {
    if state.pass_request().is_none() {
        assert!(matches!(
            state.refresh_passes(),
            Some(TuiAction::MissionHistory { .. })
        ));
    }
    let request = state.pass_request().unwrap().clone();
    assert_eq!((&*request.host, &*request.id), ("studio", "guides"));
    state.receive_passes(
        &request,
        Ok(Page {
            rows: (1..=28).map(|n| format!("Pass {n} · reviewed")).collect(),
            next: next.map(str::to_owned),
            latest_run_id: Some(run.into()),
        }),
    );
}

fn loaded() -> (TuiState, TaskRecord, TaskRecord) {
    let (mut state, discussion) = returned_mission_chat();
    let newest = child("studio", "run-a", "Phone review");
    let mut older = child("studio", "run-z", "Older pass");
    // Same launch second. The row updated last can still be older.
    older.updated_at_secs += 40;
    let elsewhere = child("lab", "run-a", "Another host");
    state.update_tasks(vec![discussion.clone(), older, elsewhere, newest.clone()]);
    passes(&mut state, "run-a", None);
    (state, discussion, newest)
}

fn check_recipient(action: Option<TuiAction>, expected: &TaskRecord) {
    let Some(TuiAction::SessionInput(read)) = action else {
        panic!("opening a draft should check the input channel")
    };
    let InputRequest::Read(subject) = &*read else {
        panic!("navigation must not send")
    };
    assert_eq!(subject.host_id, "studio");
    assert_eq!(subject.task_id, expected.id);
    assert_eq!(subject.session_id, expected.session_id.as_ref().unwrap().0);
}

// spec[verify mission.reader.target] spec[verify ui.focus.navigation]
#[test]
fn focusing_a_panel_retires_the_mission_link_before_the_next_frame() {
    let (mut state, discussion, newest) = loaded();
    super::pin_reading_tab(&mut state, vapor_proto::panel::App::Links, "Links");
    state.set_terminal_width(30);
    let ready = checkpoint(&state, 30, "mission-session-before-focus.svg");
    assert!(ready.contains("s Latest session"), "{ready}");
    state.handle_key(Key::Char('v'));
    assert_eq!(activate_label(&mut state, &ready, "s Latest session"), None);
    assert_eq!(state.workspace, WorkspaceTab::Missions);
    let focused = checkpoint(&state, 30, "mission-session-panel-focus.svg");
    assert!(
        !focused.contains("s Latest session")
            && !focused.contains("c Continue chat")
            && focused.contains("Continue chat")
            && focused.contains("i New chat"),
        "{focused}"
    );
    check_recipient(
        activate_label(&mut state.clone(), &focused, "Continue chat"),
        &discussion,
    );
    state.handle_key(Key::Char('v'));
    assert!(super::session_frame(&state).contains("s Latest session"));
    state.handle_key(Key::Char('s'));
    assert_eq!(state.selected_task(), Some(&newest));
}

// spec[verify mission.reader.target] spec[verify ui.focus.navigation]
#[test]
fn the_guide_keeps_the_latest_session_distinct_from_an_older_page_and_chat() {
    let (mut state, discussion) = returned_mission_chat();
    let newest = child("studio", "run-a", "Phone review");
    let older = child("studio", "run-z", "Older pass");
    state.update_tasks(vec![discussion, older, newest.clone()]);
    passes(&mut state, "run-a", Some("p28"));
    assert!(matches!(
        state.handle_key(Key::Char(']')),
        Some(TuiAction::MissionHistory { .. })
    ));
    let request = state.pass_request().unwrap().clone();
    assert_eq!(request.after.as_deref(), Some("p28"));
    state.receive_passes(
        &request,
        Ok(Page {
            rows: vec!["Pass 29 · reviewed".into()],
            next: None,
            latest_run_id: None,
        }),
    );
    let page = checkpoint(&state, 54, "mission-session-older.svg");
    assert!(
        page.contains("Pass 29") && page.contains("s Latest session  Phone review"),
        "{page}"
    );
    state.handle_key(Key::F(1));
    let keys = checkpoint(&state, 54, "mission-session-keys.svg");
    assert!(
        keys.contains("s latest session") && keys.contains("c continue chat"),
        "{keys}"
    );
    assert!(!keys.contains("Phone review"));
    state.handle_key(Key::Esc);
    state.handle_key(Key::Char('s'));
    assert_eq!(state.workspace, WorkspaceTab::Missions);
    super::session_frame(&state);
    state.handle_key(Key::Char('s'));
    assert_eq!(state.selected_task(), Some(&newest));
    super::session_frame(&state);
    state.handle_key(Key::F(1));
    let keys = checkpoint(&state, 54, "mission-session-back-keys.svg");
    assert!(keys.contains("b return to Mission"), "{keys}");
}

// spec[verify mission.reader.target] spec[verify ui.focus.navigation] spec[verify ui.terminal.reflow]
#[test]
fn latest_session_and_mission_chat_keep_distinct_recipients_and_restore_the_passage() {
    let (mut state, discussion, newest) = loaded();
    let mission = state.missions[0].clone();
    state.set_terminal_width(30);
    state.handle_key(Key::End);
    let history = checkpoint(&state, 30, "mission-session-latest.svg");
    assert!(
        history.contains("s Latest session")
            && history.contains("Phone")
            && history.contains("Continue chat")
            && history.contains("Pass 28"),
        "{history}"
    );
    assert_eq!(
        activate_label(&mut state, &history, "s Latest session"),
        None
    );
    assert_eq!(state.workspace, WorkspaceTab::Sessions);
    assert_eq!(state.selected_task(), Some(&newest));
    let selected = checkpoint(&state, 30, "mission-session-selected.svg");
    assert!(
        selected.contains("Phone review")
            && selected.contains("b Mission")
            && selected.contains("i Reply"),
        "{selected}"
    );
    check_recipient(state.handle_key(Key::Char('i')), &newest);
    state.paste_reply("Keep the chart.");
    for c in "bs5".chars() {
        assert_eq!(state.handle_key(Key::Char(c)), None);
    }
    state.set_terminal_width(128);
    let draft = checkpoint(&state, 128, "mission-session-draft.svg");
    assert!(
        draft.contains("Keep the chart.bs5") && !draft.contains("b Mission"),
        "{draft}"
    );
    state.handle_key(Key::Esc);
    let mut other = mission.clone();
    other.host = "lab".into();
    other.brief.title = "Another host".into();
    state.replace_mission_page(vec![other, mission.clone()], vec![], false);
    let back = checkpoint(&state, 128, "mission-session-back.svg");
    assert!(
        back.contains("b Mission") && back.contains("Care for the guides"),
        "{back}"
    );
    assert_eq!(
        activate_label(&mut state, &back, "b Mission"),
        Some(TuiAction::LoadMissions)
    );
    assert_eq!(state.workspace, WorkspaceTab::Missions);
    assert_eq!(state.mission_selection, 1);
    let returned = checkpoint(&state, 128, "mission-session-returned.svg");
    assert!(
        returned.contains("Pass 28")
            && returned.contains("s Latest session")
            && returned.contains("Continue chat")
            && !returned.contains("Keep the chart"),
        "{returned}"
    );
    check_recipient(state.handle_key(Key::Char('c')), &discussion);
    state.paste_reply("Cost on Friday?");
    state.handle_key(Key::Esc);
    state.set_terminal_width(30);
    let chat = checkpoint(&state, 30, "mission-session-chat.svg");
    assert!(
        chat.contains("Friday fuel")
            && chat.contains("b Mission")
            && !chat.contains("Keep the chart"),
        "{chat}"
    );
    assert_eq!(
        state.handle_key(Key::Char('b')),
        Some(TuiAction::LoadMissions)
    );
    let ready = checkpoint(&state, 30, "mission-session-again.svg");
    assert!(
        ready.contains("s Latest session") && ready.contains("Pass 28"),
        "{ready}"
    );
    assert_eq!(state.handle_key(Key::Char('s')), None);
    check_recipient(state.handle_key(Key::Char('i')), &newest);
    let resumed = checkpoint(&state, 30, "mission-session-resumed.svg");
    assert!(
        resumed.contains("Keep the chart.bs5") && !resumed.contains("Cost on Friday?"),
        "{resumed}"
    );
    assert_eq!(state.missions[1], mission);
}

// spec[verify mission.reference.host-qualified+2] spec[verify mission.reader.target]
#[test]
fn a_late_or_ambiguous_click_cannot_choose_a_different_child() {
    let (mut state, discussion, newest) = loaded();
    state.set_terminal_width(128);
    let ready = checkpoint(&state, 128, "mission-session-active.svg");
    assert!(
        ready.contains("s Latest session") && ready.contains("Phone review"),
        "{ready}"
    );
    let mut changed = newest.clone();
    changed.session_id = Some(vapor_proto::SessionId("different-wrapper".into()));
    state.update_tasks(vec![discussion.clone(), changed.clone()]);
    assert_eq!(activate_label(&mut state, &ready, "s Latest session"), None);
    assert_eq!(state.workspace, WorkspaceTab::Missions);
    state.update_tasks(vec![discussion.clone(), newest.clone(), changed]);
    state.set_terminal_width(30);
    let missing = checkpoint(&state, 30, "mission-session-ambiguous.svg");
    assert!(
        missing.contains("r Retry")
            && !missing.contains("s Latest")
            && !missing.contains("Phone review"),
        "{missing}"
    );
    assert_eq!(state.handle_key(Key::Char('s')), None);
    assert_eq!(state.workspace, WorkspaceTab::Missions);
    let mut late = state.clone();
    late.update_tasks(vec![discussion.clone(), newest.clone()]);
    assert_eq!(activate_label(&mut late, &missing, "r Retry"), None);
    assert!(super::session_frame(&late).contains("s Latest session"));
    assert_eq!(
        activate_label(&mut state, &missing, "r Retry"),
        Some(TuiAction::LoadMissions)
    );
    let fresh = child("studio", "run-next", "Map review");
    state.update_tasks(vec![discussion, newest, fresh.clone()]);
    passes(&mut state, "run-next", None);
    assert_eq!(state.handle_key(Key::Char('s')), None);
    assert_eq!(state.workspace, WorkspaceTab::Missions);
    let reviewed = checkpoint(&state, 30, "mission-session-recovered.svg");
    assert!(
        reviewed.contains("s Latest session") && reviewed.contains("Map review"),
        "{reviewed}"
    );
    assert_eq!(state.handle_key(Key::Char('s')), None);
    assert_eq!(state.selected_task(), Some(&fresh));
    let parent = checkpoint(&state, 30, "mission-session-parent.svg");
    assert!(
        parent.contains("Map review") && parent.contains("b Mission"),
        "{parent}"
    );
    let mut wrong = state.missions[0].clone();
    wrong.host = "lab".into();
    state.replace_mission_page(vec![wrong], vec![], false);
    assert_eq!(activate_label(&mut state, &parent, "b Mission"), None);
    assert_eq!(state.workspace, WorkspaceTab::Sessions);
    let missing_parent = checkpoint(&state, 30, "mission-session-orphaned.svg");
    assert!(
        missing_parent.contains("b Missions") && !missing_parent.contains("Care for the guides"),
        "{missing_parent}"
    );
    assert_eq!(
        state.handle_key(Key::Char('b')),
        Some(TuiAction::LoadMissions)
    );
    assert_eq!(state.workspace, WorkspaceTab::Missions);
    assert!(!state.mission_detail);
}

// spec[verify mission.reader.target]
#[test]
fn stale_runs_never_redirect_an_active_mission_or_offer_input_to_an_ended_session() {
    use vapor_proto::{TaskState, missions::MissionStatus};
    let (mut state, discussion, mut latest) = loaded();
    state.set_terminal_width(30);
    state.missions[0].status = MissionStatus::Active;
    state.missions[0].active_run_id = Some("waiting-for-refresh".into());
    let pending = checkpoint(&state, 30, "mission-session-updating.svg");
    assert!(
        pending.contains("r Retry") && !pending.contains("s Latest"),
        "{pending}"
    );
    assert_eq!(state.handle_key(Key::Char('s')), None);
    assert_eq!(state.workspace, WorkspaceTab::Missions);
    // Even an exact record ID cannot stand in for a mismatched Mission facet.
    state.missions[0].active_run_id = Some(latest.id.clone());
    let mut unrelated = latest.clone();
    unrelated.facets.get_mut("vapor.mission").unwrap()["mission_id"] = json!("second");
    state.update_tasks(vec![discussion.clone(), unrelated]);
    assert!(!super::session_frame(&state).contains("s Latest session"));
    state.missions[0].status = MissionStatus::Ended;
    state.missions[0].active_run_id = Some("old-pass".into());
    latest.state = TaskState::Exited;
    state.update_tasks(vec![discussion, latest.clone()]);
    let ended = checkpoint(&state, 30, "mission-session-ended.svg");
    assert!(
        ended.contains("ended")
            && ended.contains("s Latest session")
            && !ended.contains("p resume")
            && !ended.contains("w wake"),
        "{ended}"
    );
    assert_eq!(state.handle_key(Key::Char('s')), None);
    assert_eq!(state.selected_task(), Some(&latest));
    assert_eq!(state.handle_key(Key::Char('i')), None);
    let history = checkpoint(&state, 30, "mission-session-read-only.svg");
    assert!(
        history.contains("b Mission")
            && !history.contains("i Reply")
            && !history.contains("Enter queue"),
        "{history}"
    );
}
