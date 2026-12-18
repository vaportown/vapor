// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Paste is a terminal event, not an implicit Send. The private PTY replay
//! in scripts/test-session-approval.py checks the matching host behavior.
use super::*;
use crate::{GraphicsMode, dictation::VoiceDriver, handle_event};
use crossterm::event::{Event, KeyEvent};

fn event(state: &mut TuiState, input: Event) -> Option<Arc<InputRequest>> {
    let mut recorder = VoiceDriver::new(Box::new(|_| panic!("unexpected recorder")));
    let actions = handle_event(state, &mut recorder, input, false);
    match actions.as_slice() {
        [] => None,
        [TuiAction::SessionInput(request)] => Some(request.clone()),
        _ => panic!("expected at most one session operation"),
    }
}

// spec[verify library.capture.prompt-links+2]
#[test]
fn a_terminal_paste_is_local_until_the_person_sends_it_to_the_same_prompt() {
    let mut state = TuiState::new(Default::default(), GraphicsMode::UnicodeTruecolor, "", "");
    state.set_terminal_width(54);
    state.handle_key(Key::Char('1'));
    state.update_tasks(vec![serde_json::from_value(serde_json::json!({
        "id":"task","provider":"claude","state":"idle","project":"Links","title":"Reader","headline":"Read",
        "session_id":"wrapper","host_id":"fixture-host","created_at_secs":12,"updated_at_secs":20,
        "prompt":"Check sources","cwd":"/demo","rex_session":"fixture"
    })).unwrap()]);
    state.enable_session_input(true);
    state.handle_key(Key::Enter);
    let press = |key| Event::Key(KeyEvent::new(key, Mods::NONE));
    let read = event(&mut state, press(Key::Char('i'))).unwrap();
    let InputRequest::Read(subject) = &*read else {
        panic!()
    };
    let draft = "Keep  both résumé files. https://example.org/direct";
    assert!(event(&mut state, Event::Paste(draft.to_owned())).is_none());
    assert!(event(&mut state, press(Key::Esc)).is_none());
    assert!(
        event(
            &mut state,
            Event::Paste("https://example.org/unsent".into())
        )
        .is_none()
    );
    state.finish_session_input(&read, None);
    let fresh = event(&mut state, press(Key::Char('i'))).unwrap();
    assert_eq!(fresh, read);
    let target = Target {
        subject: subject.clone(),
        instance: "a".repeat(32),
        generation: "b".repeat(32),
    };
    state.finish_session_input(
        &fresh,
        Some(InputResponse::Offer(Availability {
            target: target.clone(),
            idle: true,
            prompt_revision: 42,
            steer_turn: None,
        })),
    );
    let send = event(&mut state, press(Key::Enter)).unwrap();
    let InputRequest::Send(request) = &*send else {
        panic!()
    };
    assert_eq!(request.text, draft);
    assert!(request.target == target && request.timing == Timing::Reply);
    assert_eq!(request.prompt_revision, 42);
    assert!(event(&mut state, press(Key::Enter)).is_none());
}
