// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{GraphicsMode, KeyCode, TuiAction, TuiState, checkpoint};
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use vapor_proto::{
    ProjectInfo,
    missions::{Mission, MissionAction, MissionWake, WorkClass},
};

fn composer(prompt: &str) -> TuiState {
    let mut state = TuiState::new(Default::default(), GraphicsMode::UnicodeTruecolor, "", "");
    state.enable_manual_missions();
    state.handle_key(KeyCode::Char('n'));
    state.paste_draft(prompt);
    state
}

// spec[verify ui.action.gesture]
#[test]
fn a_new_mission_copies_a_prompt_instead_of_sending_it() {
    let prompt = "Cover the rainy route.";
    let mut state = composer(prompt);
    let view = rendered(&state, 30);
    assert!(
        view.contains("Enter send") && view.contains("Ctrl+N Mission"),
        "{view}"
    );
    assert_eq!(
        state.handle_mouse(click(&view, "Ctrl+N Mission")),
        Some(TuiAction::PrepareMission)
    );
    assert_eq!(state.handle_key(KeyCode::Enter), None);
    state.handle_key(KeyCode::Esc);
    assert_eq!(state.draft, prompt);
    assert_eq!(
        state.handle_key(KeyCode::Enter),
        None,
        "queued before the prompt redraw"
    );
    assert!(rendered(&state, 30).contains("Enter send"));
    assert_eq!(
        state.handle_key(KeyCode::Enter),
        Some(TuiAction::Dispatch(prompt.into()))
    );
}

// spec[verify ui.action.gesture]
#[test]
fn rejected_send_keeps_mission_and_close_visible_at_the_wrap_boundary() {
    let mut state = composer("Check the release");
    state.start_dispatch();
    state.finish_dispatch("Check the release", Err("Send rejected (HTTP 400)".into()));
    state.set_terminal_width(30);
    let short = rendered_at(&state, 30, 11);
    assert!(
        short.contains("Enter send") && short.contains("Esc close"),
        "{short}"
    );
    assert!(rendered_at(&state, 30, 12).contains("Ctrl+N Mission"));
    for width in [54, 39, 38, 37, 36, 30, 110] {
        state.set_terminal_width(width);
        let view = rendered(&state, width);
        for label in ["HTTP 400", "Enter send", "Ctrl+N Mission", "Esc close"] {
            assert!(view.contains(label), "{width} missing {label}: {view}");
        }
        assert_eq!(
            state.clone().handle_mouse(click(&view, "Ctrl+N Mission")),
            Some(TuiAction::PrepareMission)
        );
    }
}

fn control(state: &mut TuiState, key: char) -> Option<TuiAction> {
    state.handle_modified_key(KeyCode::Char(key), KeyModifiers::CONTROL)
}

fn project(host: &str, name: &str) -> ProjectInfo {
    serde_json::from_value(serde_json::json!({
        "name":name,"path":format!("/work/{name}"),"active_rex_session":false,"host_id":host
    }))
    .unwrap()
}

fn review(mut state: TuiState) -> TuiState {
    assert_eq!(control(&mut state, 'n'), Some(TuiAction::PrepareMission));
    state.mission_projects(
        "123".into(),
        "local".into(),
        vec![project("local", "ridge"), project("local", "port")],
    );
    for c in "Snow day".chars() {
        assert_eq!(state.handle_key(KeyCode::Char(c)), None);
    }
    state.handle_key(KeyCode::Tab);
    state
}

fn rendered(state: &TuiState, cols: u16) -> String {
    rendered_at(state, cols, 22)
}

fn rendered_at(state: &TuiState, cols: u16, rows: u16) -> String {
    let mut terminal = super::Terminal::new(super::TestBackend::new(cols, rows)).unwrap();
    terminal
        .draw(|frame| vapor_tui::ui::draw_frame(frame, state))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .chunks(usize::from(cols))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn click(view: &str, label: &str) -> MouseEvent {
    let (row, line) = view
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(label))
        .unwrap();
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        row: row as u16,
        column: line[..line.find(label).unwrap()].chars().count() as u16,
        modifiers: KeyModifiers::empty(),
    }
}

// spec[verify ui.action.check-before-repeat]
#[test]
fn manual_creation_reviews_the_full_draft_and_retries_only_the_same_request() {
    let prompt = format!(
        "Inspect the north route.\n{}\nLast instruction.",
        "Review snow depth.\n".repeat(16)
    );
    let state = composer(&prompt);
    let editor = checkpoint(&state, 30, "mission-prompt.svg");
    assert!(editor.contains("Ctrl+N Mission") && editor.contains("Enter send"));
    let mut state = review(state);
    assert_eq!(
        control(&mut state, 's'),
        None,
        "the person has not seen the review"
    );
    let screen = checkpoint(&state, 54, "mission-review.svg");
    for label in [
        "Snow day",
        "ridge",
        "/work/ridge",
        "local",
        "Manual",
        "120",
        "25",
        "permissions",
        "Inspect the north route.",
    ] {
        assert!(screen.contains(label), "{screen}");
    }
    assert_eq!(control(&mut state, 'g'), None);
    state.paste_draft("stray paste");
    assert_eq!(state.handle_key(KeyCode::Enter), None);
    state.handle_key(KeyCode::End);
    let end = checkpoint(&state, 30, "mission-review-end.svg");
    assert!(
        end.contains("Last instruction.") && end.contains("Esc") && end.contains("Ctrl+S Create"),
        "{end}"
    );
    let click = click(&end, "Ctrl+S Create");
    assert_eq!(state.handle_mouse(click), Some(TuiAction::CreateMission));
    let first = state.reviewed_mission().unwrap();
    assert_eq!(first.host, "local");
    assert_eq!(first.expected_revision, 0);
    let MissionAction::Create { brief } = &first.action else {
        panic!()
    };
    assert_eq!(brief.instructions, prompt);
    assert_eq!(brief.title, "Snow day");
    assert_eq!(brief.project, "ridge");
    assert_eq!(brief.cwd, "/work/ridge");
    assert_eq!(brief.work_class, WorkClass::Complex);
    assert_eq!(brief.wake, MissionWake::Manual);
    assert_eq!(
        (
            brief.daily_microfuel,
            brief.capacity_microfuel,
            brief.estimate_microfuel
        ),
        (120_000_000, 120_000_000, 25_000_000)
    );
    assert!(brief.spare_capacity.is_none() && brief.source_task_id.is_none());
    assert_eq!(state.handle_mouse(click), None);
    assert_eq!(control(&mut state, 's'), None);
    assert_eq!(state.handle_key(KeyCode::Esc), None);
    assert_eq!(state.handle_key(KeyCode::Enter), None);
    state.mission_request_failed();
    let uncertain = checkpoint(&state, 30, "mission-unconfirmed.svg");
    assert!(
        uncertain.contains("Ctrl+S Retry") && uncertain.contains("unconfirmed"),
        "{uncertain}"
    );
    state.handle_key(KeyCode::Esc);
    assert_eq!(state.draft, prompt);
    assert_eq!(
        control(&mut state, 'n'),
        None,
        "reopen the original request"
    );
    state.handle_key(KeyCode::Tab);
    state.handle_key(KeyCode::Char('x'));
    state.handle_key(KeyCode::Enter);
    let _ = rendered(&state, 30);
    assert_eq!(control(&mut state, 's'), Some(TuiAction::CreateMission));
    assert_eq!(state.reviewed_mission().as_ref(), Some(&first));
    let receipt: Mission = serde_json::from_value(serde_json::json!({
        "id":first.mission_id,"host":"local","revision":1,"status":"active",
        "brief":brief,"balance_microfuel":brief.capacity_microfuel,"goals":[], "pending_wake":false
    }))
    .unwrap();
    for bad in ["host", "id", "brief", "revision", "pending_wake"] {
        let mut attempt = state.clone();
        let mut reply = receipt.clone();
        match bad {
            "host" => reply.host.push('x'),
            "id" => reply.id.push('x'),
            "brief" => reply.brief.instructions.push('x'),
            "revision" => reply.revision = 2,
            _ => reply.pending_wake = true,
        }
        attempt.mission_created(&reply);
        let view = rendered(&attempt, 30);
        assert!(view.contains("unconfirmed"), "{bad} {view}");
    }
    state.mission_created(&receipt);
    let saved = checkpoint(&state, 30, "mission-saved.svg");
    assert!(
        saved.contains("Mission created") && saved.contains("No session started"),
        "{saved}"
    );
    assert_eq!(control(&mut state, 's'), None);
    assert_eq!(state.handle_key(KeyCode::Enter), None);
    state.handle_key(KeyCode::Esc);
    assert_eq!(state.draft, prompt);
    assert_eq!(control(&mut state, 'n'), None);
    assert_eq!(control(&mut state, 's'), None);
}

#[test]
fn mission_review_rejects_attachment_chips_and_ambiguous_or_unrelated_projects() {
    for text in [
        "/voice off",
        "Read [doc](att:a1)",
        "![Image](att:2)",
        &"a".repeat(65_537),
    ] {
        let mut state = composer(text);
        assert_eq!(control(&mut state, 'n'), None);
        assert!(rendered(&state, 30).contains("Esc back"));
    }
    for projects in [
        vec![project("remote", "ridge")],
        vec![],
        vec![project("local", "ridge"), project("local", "Ridge")],
        vec![project("local", "port")],
    ] {
        let mut state = composer("@ridge Keep the fields dry.");
        assert_eq!(control(&mut state, 'n'), Some(TuiAction::PrepareMission));
        state.mission_projects("1".into(), "local".into(), projects);
        state.handle_key(KeyCode::Tab);
        state.handle_key(KeyCode::Char('x'));
        let _ = rendered(&state, 30);
        assert_eq!(control(&mut state, 's'), None);
        assert!(state.reviewed_mission().is_none());
    }
}

#[test]
fn no_creation_before_authorization_or_after_denial() {
    use vapor_tui::surface_feed::SurfaceProjection;
    let mut state = TuiState::new(Default::default(), GraphicsMode::UnicodeTruecolor, "", "");
    state.handle_key(KeyCode::Char('n'));
    state.paste_draft("Inspect the north route.");
    assert!(!rendered(&state, 30).contains("Ctrl+N"));
    assert_eq!(control(&mut state, 'n'), None);
    let mut state = review(composer("Inspect the north route."));
    let painted = rendered(&state, 30);
    let stale = click(&painted, "Ctrl+S Create");
    state.handle_key(KeyCode::Tab);
    assert_eq!(state.handle_mouse(stale), None);
    let new_view = rendered(&state, 30);
    assert!(new_view.contains("/work/port"));
    let mut feed = SurfaceProjection::default();
    feed.receive(&mut state, br#"{"kind":"http","status":403}"#)
        .unwrap();
    assert_eq!(state.handle_mouse(stale), None);
    assert_eq!(control(&mut state, 's'), None);
    assert!(state.reviewed_mission().is_none());
    assert!(!rendered(&state, 30).contains("Inspect the north route."));
}

#[test]
fn the_missions_tab_names_the_separate_interview() {
    let mut state = TuiState::new(Default::default(), GraphicsMode::UnicodeTruecolor, "", "");
    assert_eq!(
        state.handle_key(KeyCode::Char('5')),
        Some(TuiAction::LoadMissions)
    );
    let screen = rendered(&state, 30);
    assert!(screen.contains("interview"), "{screen}");
}

// spec[verify ui.action.check-before-repeat]
#[test]
fn a_rejected_project_needs_a_fresh_choice_and_a_new_confirmation() {
    for width in [30, 54, 110] {
        let mut state = review(composer("Test the crossing."));
        assert!(rendered(&state, width).contains("Ctrl+S Create"));
        assert_eq!(control(&mut state, 's'), Some(TuiAction::CreateMission));
        let before = state.reviewed_mission().unwrap();

        assert_eq!(
            state.mission_project_changed(),
            Some(TuiAction::PrepareMission)
        );
        assert!(rendered(&state, width).contains("Loading local projects"));
        assert_eq!(control(&mut state, 's'), None);
        state.mission_projects("456".into(), "local".into(), vec![project("local", "port")]);
        let changed = if width == 30 {
            checkpoint(&state, width, "mission-project-changed.svg")
        } else {
            rendered(&state, width)
        };
        assert!(
            !changed.contains("Retry") && changed.contains("Tab project"),
            "{changed}"
        );
        assert!(
            changed.contains("Snow day") && changed.contains("changed"),
            "{changed}"
        );
        assert_eq!(control(&mut state, 's'), None);
        assert_eq!(state.handle_key(KeyCode::Tab), None);
        assert_eq!(control(&mut state, 's'), None);
        let view = if width == 54 {
            checkpoint(&state, width, "mission-project-reselected.svg")
        } else {
            rendered(&state, width)
        };
        assert!(
            view.contains("/work/port") && !view.contains("/work/ridge"),
            "{view}"
        );
        assert_eq!(control(&mut state, 's'), Some(TuiAction::CreateMission));
        let after = state.reviewed_mission().unwrap();
        assert_ne!(after.request_id, before.request_id);
        let MissionAction::Create { brief } = after.action else {
            panic!()
        };
        assert_eq!(brief.project, "port");
        assert_eq!(brief.instructions, "Test the crossing.");
        assert_eq!(brief.title, "Snow day");
        state.mission_request_failed();
        let uncertain = rendered(&state, width);
        assert!(
            uncertain.contains("Retry") && !uncertain.contains("Project changed"),
            "{uncertain}"
        );
    }
}

// spec[verify ui.action.check-before-repeat]
#[test]
fn changed_folder_after_a_lost_reply_keeps_the_original_request() {
    let mut state = review(composer("Test the crossing."));
    assert!(rendered(&state, 30).contains("Ctrl+S Create"));
    assert_eq!(control(&mut state, 's'), Some(TuiAction::CreateMission));
    let first = state.reviewed_mission().unwrap();
    state.mission_request_failed();
    assert!(rendered(&state, 54).contains("Ctrl+S Retry"));
    assert_eq!(control(&mut state, 's'), Some(TuiAction::CreateMission));
    assert_eq!(state.mission_project_changed(), None);
    state.mission_projects("456".into(), "local".into(), vec![project("local", "port")]);
    for width in [30, 54, 110] {
        let view = rendered(&state, width);
        assert!(
            view.contains("m-123") && view.contains("changed") && view.contains("Ctrl+S Retry"),
            "{view}"
        );
        assert!(!view.contains("Tab project") && !view.contains("port"));
    }
    state.handle_key(KeyCode::Esc);
    rendered(&state, 30);
    assert_eq!(control(&mut state, 'n'), None);
    assert!(rendered(&state, 30).contains("m-123"));
    assert_eq!(control(&mut state, 's'), Some(TuiAction::CreateMission));
    assert_eq!(state.reviewed_mission().unwrap(), first);
}

// spec[verify mission.reference.host-qualified+2]
#[test]
fn project_reload_cannot_switch_hosts_or_reuse_a_confirmation_after_cancel() {
    let mut state = review(composer("Keep this prompt."));
    rendered(&state, 54);
    assert_eq!(control(&mut state, 's'), Some(TuiAction::CreateMission));
    assert_eq!(
        state.mission_project_changed(),
        Some(TuiAction::PrepareMission)
    );
    let mut cancelled = state.clone();
    cancelled.handle_key(KeyCode::Esc);
    cancelled.mission_projects("456".into(), "local".into(), vec![project("local", "port")]);
    assert!(rendered(&cancelled, 30).contains("Keep this prompt."));
    assert!(cancelled.reviewed_mission().is_none());
    state.mission_projects("456".into(), "other".into(), vec![project("other", "port")]);
    assert!(rendered(&state, 30).contains("Check the local host"));
    assert_eq!(state.handle_key(KeyCode::Tab), None);
    assert_eq!(control(&mut state, 's'), None);
    assert!(state.reviewed_mission().is_none());
}

// spec[verify ui.action.check-before-repeat]
#[test]
fn an_empty_or_interrupted_reload_keeps_the_mission_draft() {
    for width in [30, 54, 110] {
        let mut state = review(composer("Test the crossing."));
        rendered(&state, width);
        assert_eq!(control(&mut state, 's'), Some(TuiAction::CreateMission));
        assert_eq!(
            state.mission_project_changed(),
            Some(TuiAction::PrepareMission)
        );

        state.mission_projects("456".into(), "local".into(), vec![]);
        for expected in ["No projects", "Could not load"] {
            let missing = rendered(&state, width);
            assert!(
                missing.contains(expected) && missing.contains("Tab"),
                "{missing}"
            );
            assert!(!missing.contains("Ctrl+S"), "{missing}");
            assert_eq!(control(&mut state, 's'), None);
            assert_eq!(
                state.handle_key(KeyCode::Tab),
                Some(TuiAction::PrepareMission)
            );
            assert_eq!(state.handle_key(KeyCode::Tab), None);
            assert!(state.reviewed_mission().is_none());
            if expected == "No projects" {
                state.mission_request_failed();
            }
        }

        state.mission_projects("789".into(), "local".into(), vec![project("local", "port")]);
        let loaded = rendered(&state, width);
        assert!(
            loaded.contains("Snow day") && loaded.contains("Test the crossing."),
            "{loaded}"
        );
        assert_eq!(control(&mut state, 's'), None);
        assert_eq!(state.handle_key(KeyCode::Tab), None);
        assert_eq!(control(&mut state, 's'), None);
        assert!(rendered(&state, width).contains("/work/port"));
        assert_eq!(control(&mut state, 's'), Some(TuiAction::CreateMission));
        assert_eq!(state.reviewed_mission().unwrap().request_id, "789");
    }
}
