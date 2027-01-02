// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use vapor_proto::ExclusiveSlotState;
use vapor_proto::home::{AntigravityLogin, Client, HomeReply, LoginAct, LoginState, Refusal, Rex};

fn usage() -> (Screen, State) {
    let (mut screen, mut state) = open();
    screen.effects();
    replace(&mut screen, &mut state, 0, 0, "Keep the draft");
    screen.home.rex = Rex::Connected;
    screen.home.usage.logins.truncate(1);
    let login = &mut screen.home.usage.logins[0];
    login.name = "Local test login".into();
    login.id = "private-test-target".into();
    login.client = Client::Codex;
    login.state = LoginState::SignedOut;
    login.antigravity = None;
    state.update(&mut screen);
    state
        .handle(
            &mut screen,
            Intent::Browse {
                frame: state.frame,
                page: 5,
            },
        )
        .unwrap();
    state.update(&mut screen);
    (screen, state)
}

fn follow(screen: &mut Screen, state: &mut State, confirm: &str) -> String {
    state.update(screen);
    let view = state.view.as_ref().unwrap();
    assert_eq!(view.controls.page, 5);
    assert!(!view.actions.is_empty());
    assert!(
        !serde_json::to_string(&view.actions)
            .unwrap()
            .contains("private-test-target")
    );
    state
        .handle(
            screen,
            Intent::Follow {
                frame: state.frame,
                index: 0,
            },
        )
        .unwrap();
    state.update(screen);
    let view = state.view.as_ref().unwrap();
    assert_eq!(view.draft.text, "Keep the draft");
    assert!(view.actions.is_empty());
    let review = view.review.as_ref().unwrap();
    assert_eq!(review.confirm, confirm);
    let key = review.key.clone();
    assert!(state.confirm(screen, state.frame, &key).is_err());
    no_writes(screen);
    read_all(screen, state, &key);
    key
}

// [usage.actions] [screen.guard] The pane opening is not a completed sign-in.
#[test]
fn a_recovery_never_edits_or_replays_the_prompt() {
    for action in [
        LoginAct::SignIn,
        LoginAct::SignInPrivately,
        LoginAct::ReadAgain,
    ] {
        let (mut screen, mut state) = usage();
        let login = &mut screen.home.usage.logins[0];
        let (confirm, title) = match action {
            LoginAct::SignIn => ("Open sign-in", "Sign-in opened"),
            LoginAct::SignInPrivately => {
                login.client = Client::Antigravity;
                login.antigravity = Some(AntigravityLogin {
                    slot: Some(ExclusiveSlotState::Parked),
                    default: false,
                });
                ("Open private sign-in", "Sign-in opened")
            }
            LoginAct::ReadAgain => {
                login.state = LoginState::Unknown;
                ("Read again", "Usage check finished")
            }
            _ => unreachable!(),
        };
        let key = follow(&mut screen, &mut state, confirm);
        let frame = state.frame;
        state.confirm(&mut screen, frame, &key).unwrap();
        assert!(state.confirm(&mut screen, frame, &key).is_err());
        let number = screen.asked_so_far;
        assert_eq!(
            screen.asked[&number].request,
            HomeRequest::Login {
                id: "private-test-target".into(),
                act: action,
            }
        );
        screen.effects();
        screen.reply(number + 1, HomeReply::Done);
        state.update(&mut screen);
        assert!(
            state
                .view
                .as_ref()
                .unwrap()
                .delivery
                .as_ref()
                .unwrap()
                .waiting
        );
        assert!(state.view.as_ref().unwrap().actions.is_empty());
        screen.lost_feed();
        screen.reply(number, HomeReply::Done);
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert_eq!(view.delivery.as_ref().unwrap().title, title);
        assert_eq!(view.draft.text, "Keep the draft");
        no_writes(&mut screen);
    }
}

// [usage.actions] The exact login, policy, and Rex pane must still be available.
#[test]
fn a_new_target_or_a_changed_requirement_needs_another_review() {
    assert!(
        serde_json::from_str::<Intent>(
            r#"{"op":"review","frame":1,"revision":0,"kind":{"recovery":0}}"#
        )
        .is_err()
    );
    for change in 0..7 {
        let (mut screen, mut state) = usage();
        let key = follow(&mut screen, &mut state, "Open sign-in");
        let frame = state.frame;
        let logins = &mut screen.home.usage.logins;
        match change {
            0 => logins[0].id = "another".into(),
            1 => logins[0].state = LoginState::Ready,
            2 => screen.home.rex = Rex::NotRunning,
            3 => screen.home.choices.connection_policy.connections_only = true,
            4 => screen.home.choices.connections_invalid = true,
            5 => logins.push(logins[0].clone()),
            _ => logins.clear(),
        }
        assert!(state.confirm(&mut screen, frame, &key).is_err());
        no_writes(&mut screen);
    }
}

// [usage.actions] Opening a pane for a new login requires its own review.
#[test]
fn an_empty_list_supports_cancel_and_an_unknown_result_without_retry() {
    let (mut screen, mut state) = usage();
    screen.home.usage.logins.clear();
    let key = follow(&mut screen, &mut state, "Open sign-in");
    state.handle(&mut screen, Intent::Cancel { key }).unwrap();
    no_writes(&mut screen);
    let key = follow(&mut screen, &mut state, "Open sign-in");
    state.confirm(&mut screen, state.frame, &key).unwrap();
    let number = screen.asked_so_far;
    assert_eq!(
        screen.asked[&number].request,
        HomeRequest::AddLogin {
            client: Client::subscriptions().next().unwrap().0,
        }
    );
    screen.effects();
    screen.reply(
        number,
        HomeReply::Refused {
            why: Refusal::Failed,
            say: "Reply lost".into(),
        },
    );
    state.update(&mut screen);
    let view = state.view.as_ref().unwrap();
    assert_eq!(view.delivery.as_ref().unwrap().title, "Sign-in unconfirmed");
    assert_eq!(view.draft.text, "Keep the draft");
    no_writes(&mut screen);
}

// [usage.actions] Check the entire menu before offering the first login.
// Later duplicates must suppress earlier links as well.
#[test]
fn a_recovery_link_must_name_an_unambiguous_login_on_one_line() {
    use crate::usage::RecoveryKey::Login;
    let (mut screen, mut state) = usage();
    let sample = screen.home.usage.logins[0].clone();
    for index in 1..256 {
        let mut extra = sample.clone();
        extra.name = format!("Login {index}");
        extra.id = format!("id-{index}");
        screen.home.usage.logins.push(extra);
    }
    let logins = &mut screen.home.usage.logins;
    logins[255].name = format!("  {} ", sample.name);
    logins[254].id = logins[1].id.clone();
    logins[2].name = "Two\nlines".into();
    logins[3].name = "Name\u{202e}display".into();
    let menu = screen.recovery_menu(&screen.desktop_draft()).unwrap();
    for index in 0..=256 {
        assert_eq!(
            menu.offer(Login(index)).is_some(),
            (4..254).contains(&index),
            "login {index}"
        );
    }
    state.update(&mut screen);
    no_writes(&mut screen);
}
