// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use vapor_proto::home::{HomeReply, Refusal};
use vapor_proto::settings::{Row as SettingRow, Setting};

// [settings.first-run] Start Home with exactly the same setup screen a
// terminal would receive after adding its first subscription login.
fn welcome(native: bool) -> (Screen, State) {
    let mut screen = Screen::new(screen::parts(), None, None);
    screen.clock(sample::NOW, 0);
    screen.resize(144, 42);
    let mut home = sample::busy();
    home.settings.quality = None;
    home.settings.confirmed = false;
    home.settings.rows = vec![
        SettingRow {
            setting: Setting::ApprovePermissions,
            on: false,
            fixed: Some("Managed here".into()),
            note: None,
        },
        SettingRow {
            setting: Setting::ContinueTurns,
            on: true,
            fixed: None,
            note: None,
        },
        SettingRow {
            setting: Setting::SummarizeSessions,
            on: false,
            fixed: None,
            note: None,
        },
    ];
    let mut state = State {
        visible: true,
        setup: native,
        receipts: true,
        epoch: "first".into(),
        ..State::default()
    };
    state
        .handle(
            &mut screen,
            Intent::Overview {
                width: 480,
                zoom: 100,
                compact: true,
            },
        )
        .unwrap();
    screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 0);
    screen.learned(0);
    screen.settle(1000);
    screen.effects();
    assert!(screen.starting());
    // The terminal may be drawn first, including at narrow widths.
    screen.resize(60, 30);
    screen.prepare();
    assert_eq!(screen.open, Some(Which::Setup));
    state.update(&mut screen).unwrap();
    (screen, state)
}

fn panel(state: &State) -> &review::Panel {
    let view = state.view.as_ref().unwrap();
    let panel = view.review.as_ref().unwrap();
    assert!(panel.defaults && !panel.permission && !panel.ready);
    panel
}

#[test]
fn only_a_capable_host_can_present_defaults_and_later_never_saves() {
    for native in [false, true] {
        let (mut screen, mut state) = welcome(native);
        if native {
            let key = panel(&state).key.clone();
            let intent = |active| Intent::Visible { active };
            read_all(&mut screen, &mut state, &key);
            state.handle(&mut screen, intent(false)).unwrap();
            state.update(&mut screen);
            assert!(!panel(&state).complete);
            assert!(state.confirm(&mut screen, state.frame, &key).is_err());
            state.handle(&mut screen, intent(true)).unwrap();
            state.update(&mut screen);
            assert!(!panel(&state).complete);
            state.handle(&mut screen, Intent::Cancel { key }).unwrap();
            state.update(&mut screen);
            assert!(state.view.as_ref().unwrap().review.is_none());
            assert_eq!(screen.focus, Which::Prompt);
            assert!(state.view.as_ref().unwrap().draft.editable);
            assert_eq!(screen.open, None);
        } else {
            assert!(state.view.is_none());
            assert_eq!(screen.focus, Which::Setup);
        }
        no_writes(&mut screen);
    }
}

// [screen.guard] Both the visible decision and its disclosure belong to
// one snapshot. Only the current disclosure can authorize a single save.
#[test]
fn changes_to_a_default_bind_the_request_to_the_new_full_notice() {
    let (mut screen, mut state) = welcome(true);
    let view = state.view.as_ref().unwrap();
    let notice = Setting::SummarizeIncludingGrok.says();
    for expected in [notice, "Managed here"] {
        assert!(view.reader.iter().any(|p| p.text == expected));
    }
    let initial = panel(&state);
    assert_eq!(initial.options.len(), 2);
    assert_eq!(initial.choices.len(), 2);
    let key = initial.key.clone();
    read_all(&mut screen, &mut state, &key);
    let old = state.frame;
    assert!(state.choose(&mut screen, old, &key, 2).is_err());
    state.choose(&mut screen, old, &key, 1).unwrap();
    assert!(state.confirm(&mut screen, old, &key).is_err());
    state.update(&mut screen);
    let revised = panel(&state).key.clone();
    assert_ne!(revised, key);
    assert!(state.confirm(&mut screen, state.frame, &revised).is_err());
    assert!(state.handle(&mut screen, Intent::Cancel { key }).is_err());
    no_writes(&mut screen);
    read_all(&mut screen, &mut state, &revised);
    let frame = state.frame;
    state.confirm(&mut screen, frame, &revised).unwrap();
    state.update(&mut screen);
    let request = screen.asked_so_far;
    let HomeRequest::Set {
        to,
        quality: None,
        local_model: None,
        confirm: true,
    } = &screen.asked[&request].request
    else {
        panic!()
    };
    assert_eq!(
        to,
        &[
            (Setting::ContinueTurns, true),
            (Setting::SummarizeIncludingGrok, true)
        ]
        .into()
    );
    assert!(panel(&state).saving);
    let saving = panel(&state).key.clone();
    assert!(panel(&state).options.is_empty());
    assert!(state.confirm(&mut screen, frame, &revised).is_err());
    assert!(state.confirm(&mut screen, state.frame, &saving).is_err());
    assert!(
        state
            .handle(&mut screen, Intent::Cancel { key: saving })
            .is_err()
    );
    screen.effects();
    screen.reply(request + 1, HomeReply::Done);
    state.update(&mut screen);
    assert!(panel(&state).saving);
    screen.reply(request, HomeReply::Done);
    state.update(&mut screen);
    let view = state.view.as_ref().unwrap();
    assert!(view.review.is_none());
    assert_eq!(view.delivery.as_ref().unwrap().title, "Defaults saved");
    assert!(view.draft.editable);
    assert_eq!(screen.open, None);
    no_writes(&mut screen);
}

// [settings.first-run] [screen.guard] A failed save leaves the list open.
// See the receipt before retrying, even if all rows have the same values.
#[test]
fn the_result_of_a_defaults_save_is_in_the_next_disclosure() {
    for (why, expected) in [
        (Refusal::Failed, "Defaults unconfirmed"),
        (Refusal::Changed, "Defaults unchanged"),
        (Refusal::Gone, "Defaults unchanged"),
        (Refusal::Unsaved, "Defaults unchanged"),
    ] {
        let (mut screen, mut state) = welcome(true);
        let key = panel(&state).key.clone();
        read_all(&mut screen, &mut state, &key);
        state.confirm(&mut screen, state.frame, &key).unwrap();
        let request = screen.asked_so_far;
        screen.effects();
        state.update(&mut screen);
        let saving = panel(&state).key.clone();
        screen.reply(
            request,
            HomeReply::Refused {
                why,
                say: "Private message from service".into(),
            },
        );
        state.update(&mut screen);
        let next = panel(&state);
        let current = next.key.clone();
        assert_ne!(current, saving);
        assert_ne!(current, key);
        assert!(!next.saving && !next.complete);
        let view = state.view.as_ref().unwrap();
        assert_eq!(view.reader[1].text, expected);
        assert!(view.reader[2].text.starts_with("Check "));
        assert!(
            view.reader
                .iter()
                .all(|p| !p.text.contains("Private message"))
        );
        assert!(state.confirm(&mut screen, state.frame, &key).is_err());
        assert!(state.confirm(&mut screen, state.frame, &current).is_err());
        no_writes(&mut screen);
        // A deliberate retry replaces the result with a new saving state.
        read_all(&mut screen, &mut state, &current);
        state.confirm(&mut screen, state.frame, &current).unwrap();
        state.update(&mut screen);
        assert!(panel(&state).saving);
        assert!(
            state
                .view
                .as_ref()
                .unwrap()
                .reader
                .iter()
                .all(|row| row.text != expected)
        );
        assert_ne!(screen.asked_so_far, request);
    }
}

#[test]
fn another_screen_or_an_interrupted_save_cannot_reuse_a_confirmation() {
    for interrupted in [false, true] {
        let (mut screen, mut state) = welcome(true);
        let key = panel(&state).key.clone();
        read_all(&mut screen, &mut state, &key);
        let frame = state.frame;
        if interrupted {
            state.confirm(&mut screen, frame, &key).unwrap();
            let request = screen.asked_so_far;
            screen.effects();
            state.update(&mut screen);
            screen.reply(
                request,
                HomeReply::Refused {
                    why: Refusal::Failed,
                    say: "No response".into(),
                },
            );
        } else {
            screen.home.settings.rows[0].fixed = Some("Managed elsewhere".into());
            assert!(state.confirm(&mut screen, frame, &key).is_err());
        }
        state.update(&mut screen);
        assert!(state.confirm(&mut screen, state.frame, &key).is_err());
        if let Some(current) = state.view.as_ref().and_then(|v| v.review.as_ref()) {
            assert!(!current.ready && !current.saving);
            assert_ne!(current.key, key);
        }
        no_writes(&mut screen);
    }
}
