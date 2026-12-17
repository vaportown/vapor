// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::mission;
use crate::checkpoint;
use crossterm::event::{
    KeyCode as Key, KeyModifiers, MouseButton, MouseEvent, MouseEventKind as Mouse,
};
use vapor_tui::{
    TuiAction, TuiState,
    app::passes::{Failure, Page, Request},
};

fn mouse(kind: Mouse, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column: 4,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn pending(state: &TuiState) -> Request {
    state.pass_request().expect("one pass read").clone()
}

fn page(first: usize, next: Option<&str>) -> Page {
    Page {
        rows: (first..first + 32)
            .map(|n| format!("Pass {n} · 0.25 used"))
            .collect(),
        next: next.map(str::to_owned),
        latest_run_id: None,
    }
}

// spec[verify mission.reference.host-qualified+2]
// spec[verify ui.terminal.reflow]
#[test]
fn pass_history_scrolls_both_ways_and_retries_only_on_request() {
    let mut state = mission(&"Review the guide. ".repeat(80));
    let first = pending(&state);
    assert_eq!(first.after, None);
    state.receive_passes(&first, Ok(page(1, Some("p32"))));
    state.handle_key(Key::End);
    let edge = checkpoint(&state, 30, "scroll-pass-edge.svg");
    assert!(
        edge.contains("Pass 32") && edge.contains("] Older passes"),
        "{edge}"
    );
    let mut chat = state.clone();
    chat.enable_session_input(true);
    chat.handle_key(Key::Char('i'));
    assert_eq!(chat.handle_key(Key::Char(']')), None);
    let typing = super::screen(&chat, 30).0;
    assert!(
        !typing.contains("] Older passes") && typing.lines().any(|l| l.trim() == "]"),
        "{typing}"
    );
    assert!(chat.pass_request().is_none());
    chat.handle_key(Key::Esc);
    assert!(super::screen(&chat, 30).0.contains("] Older passes"));
    let down = mouse(Mouse::ScrollDown, 7);
    let up = mouse(Mouse::ScrollUp, 7);
    let action = state.handle_mouse(down);
    assert!(matches!(action, Some(TuiAction::MissionHistory { .. })));
    let older = pending(&state);
    assert_eq!(older.after.as_deref(), Some("p32"));
    assert_eq!(state.handle_key(Key::PageDown), None);
    assert_eq!(state.handle_mouse(down), None);
    let mut reversed = state.clone();
    reversed.handle_mouse(up);
    reversed.receive_passes(&older, Ok(page(33, None)));
    assert!(reversed.pass_request().is_none());
    assert!(super::screen(&reversed, 30).0.contains("Pass 32"));
    state.receive_passes(&older, Err(Failure::Interrupted));
    let retry = checkpoint(&state, 30, "scroll-pass-retry.svg");
    assert!(retry.contains("Pass 32"), "{retry}");
    let y = retry
        .lines()
        .position(|line| line.contains("Enter retry"))
        .expect("retry at the edge") as u16;
    assert_eq!(
        state.handle_mouse(down),
        None,
        "the wheel cannot repeat a failed read"
    );
    assert_eq!(
        state.handle_mouse(mouse(Mouse::Down(MouseButton::Left), y)),
        action
    );
    let retried = pending(&state);
    assert_eq!(retried.after, older.after);
    assert_ne!(retried, older);
    state.receive_passes(&older, Err(Failure::Unavailable));
    assert_eq!(
        pending(&state),
        retried,
        "a late denial cannot retire another attempt"
    );
    state.receive_passes(&retried, Ok(page(33, None)));
    let next = checkpoint(&state, 68, "scroll-pass-older.svg");
    assert!(
        next.contains("[ Newer passes") && next.contains("Pass 33") && !next.contains("Pass 32"),
        "{next}"
    );
    let mut previous = state.clone();
    assert_eq!(previous.handle_mouse(up), action);
    let newer = pending(&previous);
    assert_eq!(newer.after, None);
    previous.receive_passes(&newer, Err(Failure::Interrupted));
    let retry = super::screen(&previous, 68).0;
    assert!(
        retry.contains("Enter retry") && retry.contains("Pass 33"),
        "{retry}"
    );
    assert_eq!(previous.handle_mouse(up), None);
    assert_eq!(previous.handle_key(Key::Enter), action);
    let newer = pending(&previous);
    previous.receive_passes(&newer, Ok(page(1, Some("p32"))));
    let last = checkpoint(&previous, 30, "scroll-pass-return.svg");
    assert!(
        last.contains("Pass 32") && !last.contains("Pass 33"),
        "{last}"
    );
    state.handle_key(Key::End);
    let end = checkpoint(&state, 30, "scroll-pass-end.svg");
    assert!(
        end.contains("Pass 64") && end.contains("End of passes"),
        "{end}"
    );
    assert_eq!(state.handle_mouse(down), None);
    assert_eq!(state.handle_key(Key::Char(']')), None);
    assert_eq!(state.handle_key(Key::Char('[')), action);
}

// spec[verify mission.reference.host-qualified+2]
#[test]
fn mission_list_ticks_never_retry_a_failed_pass_read() {
    for failure in [Failure::Interrupted, Failure::Unavailable] {
        let mut state = mission("Read the guide.");
        let first = pending(&state);
        state.receive_passes(&first, Err(failure));
        for _ in 0..3 {
            state.replace_mission_page(state.missions.clone(), vec![], false);
            assert_eq!(state.refresh_passes(), None, "{failure:?}");
            assert!(state.pass_request().is_none());
        }
        assert!(matches!(
            state.handle_key(Key::Enter),
            Some(TuiAction::MissionHistory { .. })
        ));
        let retry = pending(&state);
        assert_ne!(retry, first);
        assert_eq!(state.handle_key(Key::Enter), None);
        assert_eq!(state.refresh_passes(), None);
        assert_eq!(pending(&state), retry);
        state.receive_passes(&retry, Err(failure));

        let mut updated = state.missions.clone();
        updated[0].revision += 1;
        state.replace_mission_page(updated, vec![], false);
        assert!(matches!(
            state.refresh_passes(),
            Some(TuiAction::MissionHistory { .. })
        ));
        let new_revision = pending(&state);
        state.receive_passes(&new_revision, Ok(page(1, None)));
        assert_eq!(state.refresh_passes(), None);
        assert_eq!(state.mission_history.len(), 32);
    }
}

// spec[verify mission.reference.host-qualified+2]
#[test]
fn pass_history_drops_denied_pages_and_ignores_closed_or_revised_visits() {
    let mut state = mission("Read the guide.");
    let expired = pending(&state);
    state.handle_key(Key::Esc);
    state.handle_key(Key::Enter);
    state.receive_passes(&expired, Ok(page(1, None)));
    assert!(state.mission_history.is_empty());
    let newer = pending(&state);
    for change in ["revision", "host", "id"] {
        let mut changed = state.clone();
        match change {
            "revision" => changed.missions[0].revision += 1,
            "host" => changed.missions[0].host = "another".into(),
            _ => changed.missions[0].id = "another".into(),
        }
        changed.receive_passes(&newer, Ok(page(1, Some("p32"))));
        assert!(changed.mission_history.is_empty(), "{change}");
    }
    state.receive_passes(&newer, Ok(page(1, Some("p32"))));
    let action = state.handle_key(Key::Char(']'));
    let second = pending(&state);
    state.receive_passes(&second, Ok(page(33, Some("p64"))));
    assert_eq!(state.handle_key(Key::Char(']')), action);
    let third = pending(&state);
    assert_eq!(third.after.as_deref(), Some("p64"));
    let mut denied = state.clone();
    denied.receive_passes(&third, Err(Failure::Unavailable));
    assert!(denied.mission_history.is_empty());
    assert_eq!(denied.handle_key(Key::Enter), action);
    assert_eq!(pending(&denied).after, None);
    let mut cycle = state.clone();
    cycle.receive_passes(&third, Ok(page(65, Some("p32"))));
    assert!(cycle.mission_history.is_empty());
    let mut missions = state.missions.clone();
    missions[0].revision += 1;
    state.replace_mission_page(missions, vec![], false);
    assert!(state.mission_detail && state.mission_history.is_empty());
    state.receive_passes(&third, Ok(page(65, None)));
    assert!(state.mission_history.is_empty());
}
