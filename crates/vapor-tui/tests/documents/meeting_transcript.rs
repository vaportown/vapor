// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{chapter_frame, checkpoint, click_label, reading_panel, reading_reply};
use crossterm::event::{KeyCode as Key, KeyModifiers as Mods};
use serde_json::json;
use std::time::{Duration, Instant};
use vapor_proto::panel::App;
use vapor_tui::{SpeechEvent as Speech, TuiState};

fn editor() -> (TuiState, Instant) {
    let (mut state, now) = reading_panel(App::Notes);
    state.draft = "Unsent reply".into();
    reading_reply(&mut state, now, "/v1/notes/list", |_| {
        Some(json!({"notes":[]}))
    });
    state.handle_key(Key::Char('n'));
    state.paste_reading("Weekly design review");
    (state, now)
}

fn start(state: &mut TuiState, now: Instant) -> String {
    state.handle_key(Key::F(3));
    let frame = chapter_frame(state);
    assert!(frame.contains("Enter start"), "{frame}");
    state.handle_key(Key::Enter);
    let (id, stop) = state.note_capture(now).unwrap();
    assert!(!stop);
    state.note_speech(&id, Speech::Recording(String::new()), now);
    id
}

fn confirmed(sequence: u32, words: &str) -> Speech {
    Speech::Confirmed {
        sequence,
        words: words.into(),
    }
}

// spec[verify app.notes.transcribe] spec[verify compose.meeting.separate]
#[test]
fn a_long_meeting_requires_the_visible_confirmation_and_keeps_only_confirmed_speech() {
    let (mut state, now) = editor();
    let initial = checkpoint(&state, 30, "meeting-long-choice.svg");
    assert!(initial.contains("F3 meeting"), "{initial}");
    click_label(&mut state, &initial, "F3 meeting");
    state.handle_key(Key::Enter);
    assert!(state.note_capture(now).is_none());
    let confirm = checkpoint(&state, 30, "meeting-long-confirm.svg");
    assert!(
        confirm.contains("Start meeting")
            && confirm.contains("this Mac")
            && confirm.contains("4 hours")
            && confirm.contains("Enter start"),
        "{confirm}"
    );
    state.handle_key(Key::Esc);
    state.handle_key(Key::F(3));
    click_label(&mut state, &confirm, "Enter start");
    assert!(state.note_capture(now).is_none());
    let second = checkpoint(&state, 30, "meeting-long-confirm.svg");
    assert_eq!(second, confirm);
    click_label(&mut state, &second, "Enter start");
    let (id, stop) = state.note_capture(now).unwrap();
    assert!(!stop);
    state.note_speech(&id, Speech::Recording(String::new()), now);
    state.note_speech(&id, confirmed(1, "First point."), now);
    state.note_speech(&id, Speech::Preview("Maybe later".into()), now);
    let later = now + Duration::from_secs(3665);
    assert_eq!(state.note_capture(later), Some((id.clone(), false)));
    state.handle_modified_key(Key::Char('s'), Mods::CONTROL);
    assert!(state.panel_request(later, true).is_none());
    let recording = checkpoint(&state, 30, "meeting-long-live.svg");
    assert!(
        recording.contains("Recording")
            && recording.contains("1:01:05")
            && recording.contains("Maybe later")
            && recording.contains("F3 finish"),
        "{recording}"
    );
    state.handle_key(Key::F(3));
    assert_eq!(state.note_capture(later), Some((id.clone(), true)));
    state.note_speech(&id, confirmed(2, " Last point."), later);
    state.note_speech(&id, Speech::Finished(2), later);
    state.note_speech(&id, confirmed(3, " Late."), later);
    assert!(state.note_capture(later).is_none());
    let stopped = checkpoint(&state, 96, "meeting-long-kept.svg");
    assert!(
        stopped.contains("First point. Last point.")
            && !stopped.contains("Maybe later")
            && !stopped.contains("Late.")
            && stopped.contains("Ctrl-S save"),
        "{stopped}"
    );
    assert!(state.panel_request(later, true).is_none());
    state.handle_modified_key(Key::Char('s'), Mods::CONTROL);
    let saved = reading_reply(&mut state, later, "/v1/notes/save", |_| None);
    assert_eq!(saved["transcript"], "First point. Last point.");
    assert_eq!(saved["duration_secs"], 3665);
    assert!(saved["started_at"].is_u64());
    assert_eq!(saved["title"], "Weekly design review");
    assert_eq!(state.draft, "Unsent reply");
}

// spec[verify app.notes.transcribe]
#[test]
fn an_interruption_keeps_completed_segments_and_never_restarts_the_microphone() {
    let (mut state, now) = editor();
    let old = start(&mut state, now);
    state.note_speech(&old, confirmed(1, "Earlier."), now);
    state.note_speech(&old, Speech::Preview("Guess".into()), now);
    state.note_speech(&old, Speech::Error("capture lost".into()), now);
    assert!(state.note_capture(now).is_none());
    let screen = checkpoint(&state, 30, "meeting-long-interrupted.svg");
    assert!(
        screen.contains("Earlier.")
            && !screen.contains("Guess")
            && screen.contains("Incomplete")
            && screen.contains("F3"),
        "{screen}"
    );
    click_label(&mut state, &screen, "F3 resume");
    assert!(chapter_frame(&state).contains("Enter start"));
    state.handle_key(Key::Enter);
    let (next, stopping) = state.note_capture(now).unwrap();
    assert!(!stopping);
    state.note_speech(&next, Speech::Recording(String::new()), now);
    assert_ne!(old, next);
    state.note_speech(&old, confirmed(1, "Wrong."), now);
    state.note_speech(&next, confirmed(1, "Resumed."), now);
    state.handle_key(Key::Esc);
    state.note_speech(&next, Speech::Finished(1), now);
    let resumed = checkpoint(&state, 54, "meeting-long-resumed.svg");
    assert!(
        resumed.contains("Earlier. Resumed.") && !resumed.contains("Wrong."),
        "{resumed}"
    );
    state.handle_key(Key::Esc);
    assert!(chapter_frame(&state).contains("Discard draft?"));
    state.handle_modified_key(Key::Char('d'), Mods::CONTROL);
    assert!(state.note_capture(now).is_none());
    assert!(!chapter_frame(&state).contains("Earlier."));
    assert_eq!(state.draft, "Unsent reply");
}

// spec[verify writing.meeting.recovery]
#[test]
fn a_missing_or_duplicate_line_or_an_unexpected_finish_requires_explicit_recovery() {
    for event in [
        confirmed(3, "Skipped."),
        confirmed(1, "Repeat."),
        Speech::Finished(2),
        Speech::Finished(1),
        Speech::Final("Legacy.".into()),
        Speech::Recording(String::new()),
    ] {
        let (mut state, now) = editor();
        let id = start(&mut state, now);
        state.note_speech(&id, confirmed(1, "One."), now);
        state.note_speech(&id, event, now);
        assert!(state.note_capture(now).is_none());
        assert!(chapter_frame(&state).contains("Incomplete"));
        state.handle_modified_key(Key::Char('s'), Mods::CONTROL);
        let saved = reading_reply(&mut state, now, "/v1/notes/save", |_| None);
        assert_eq!(saved["transcript"], "One.");
    }
}

#[test]
fn meeting_cap_finishes_once_and_a_lost_finish_keeps_the_confirmed_words() {
    let (mut state, now) = editor();
    let id = start(&mut state, now);
    state.note_speech(&id, confirmed(1, "Kept."), now);
    let cap = now + Duration::from_secs(4 * 3600);
    assert_eq!(
        state.note_capture(cap - Duration::from_secs(1)),
        Some((id.clone(), false))
    );
    assert_eq!(state.note_capture(cap), Some((id.clone(), true)));
    let expired = cap + Duration::from_secs(12);
    assert!(state.note_capture(expired).is_none());
    state.note_speech(&id, confirmed(2, "Lost."), expired);
    assert!(chapter_frame(&state).contains("Incomplete"));
    state.handle_modified_key(Key::Char('s'), Mods::CONTROL);
    let saved = reading_reply(&mut state, expired, "/v1/notes/save", |_| None);
    assert_eq!(saved["transcript"], "Kept.");
    assert_eq!(saved["duration_secs"], 4 * 3600);
}

#[test]
fn a_meeting_stops_at_the_transcript_limit_and_keeps_the_previous_line_complete() {
    let (mut state, now) = editor();
    state.handle_key(Key::Tab);
    let before = "x".repeat(1024 * 1024 - 3);
    state.paste_reading(&before);
    let id = start(&mut state, now);
    state.note_speech(&id, confirmed(1, "AB"), now);
    state.note_speech(&id, confirmed(2, "C"), now);
    assert!(state.note_capture(now).is_none());
    assert!(chapter_frame(&state).contains("1 MiB limit"));
    state.handle_modified_key(Key::Char('s'), Mods::CONTROL);
    let saved = reading_reply(&mut state, now, "/v1/notes/save", |_| None);
    assert_eq!(
        saved["transcript"].as_str(),
        Some(format!("{before}\nAB").as_str())
    );
}

#[test]
fn an_unreadable_confirmation_never_starts_or_edits_a_meeting() {
    let (mut state, now) = editor();
    state.handle_key(Key::F(3));
    state.paste_reading("Accidental");
    state.handle_modified_key(Key::Char('s'), Mods::CONTROL);
    assert!(state.panel_request(now, true).is_none());
    let small = super::chapter_frame_at(&state, 24);
    assert!(!small.contains("Enter start"));
    state.handle_key(Key::Enter);
    assert!(state.note_capture(now).is_none());
    state.handle_key(Key::Esc);
    assert!(!chapter_frame(&state).contains("Accidental"));
}
