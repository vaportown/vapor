// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use vapor_proto::{
    home::HomeReply,
    settings::{Row, Setting},
};

fn row(setting: Setting, on: bool) -> Row {
    Row {
        setting,
        on,
        note: None,
        fixed: None,
    }
}

fn settings(rows: Vec<Row>) -> (Screen, State) {
    let (mut screen, mut state) = open();
    screen.effects();
    replace(&mut screen, &mut state, 0, 0, "Stay in my draft");
    screen.home.settings.rows = rows;
    screen.home.settings.confirmed = true;
    state.update(&mut screen);
    state
        .handle(
            &mut screen,
            Intent::Browse {
                frame: state.frame,
                page: 6,
            },
        )
        .unwrap();
    state.update(&mut screen);
    (screen, state)
}

fn follow(screen: &mut Screen, state: &mut State) -> String {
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
    assert!(view.actions.is_empty());
    assert_eq!(view.draft.text, "Stay in my draft");
    let key = view.review.as_ref().unwrap().key.clone();
    assert!(state.confirm(screen, state.frame, &key).is_err());
    no_writes(screen);
    key
}

// [settings.now] [screen.guard] One acknowledged edit, even if the
// acknowledgment arrives before the updated snapshot.
#[test]
fn only_the_reviewed_switch_is_saved_once() {
    let key = Setting::ApprovePermissions;
    let (mut screen, mut state) = settings(vec![row(key, false), row(Setting::ClaimResets, true)]);
    let review = follow(&mut screen, &mut state);
    let view = state.view.as_ref().unwrap();
    assert_eq!(view.review.as_ref().unwrap().confirm, "Turn on");
    assert!(view.reader.iter().any(|line| line.text == key.says()));
    assert!(view.reader.iter().any(|line| line.text == "Current · Off"));
    assert!(
        view.reader
            .iter()
            .any(|line| line.text == "After saving · On")
    );
    read_all(&mut screen, &mut state, &review);
    let frame = state.frame;
    state.confirm(&mut screen, frame, &review).unwrap();
    assert!(state.confirm(&mut screen, frame, &review).is_err());
    let number = screen.asked_so_far;
    let HomeRequest::Set {
        to,
        confirm: false,
        quality: None,
        local_model: None,
    } = &screen.asked[&number].request
    else {
        panic!()
    };
    assert_eq!(to, &[(key, true)].into());
    screen.effects();
    screen.reply(number + 1, HomeReply::Done);
    state.update(&mut screen);
    let view = state.view.as_ref().unwrap();
    assert!(view.delivery.as_ref().unwrap().waiting);
    assert!(view.actions.is_empty());
    screen.reply(number, HomeReply::Done);
    state.update(&mut screen);
    let view = state.view.as_ref().unwrap();
    assert_eq!(view.delivery.as_ref().unwrap().title, "Setting saved");
    assert!(view.actions.is_empty());
    assert_eq!(view.draft.text, "Stay in my draft");
    screen.home.settings.rows[0].on = true;
    state.update(&mut screen);
    let cancel = follow(&mut screen, &mut state);
    assert_eq!(
        state
            .view
            .as_ref()
            .unwrap()
            .review
            .as_ref()
            .unwrap()
            .confirm,
        "Turn off"
    );
    state
        .handle(&mut screen, Intent::Cancel { key: cancel })
        .unwrap();
    no_writes(&mut screen);
}

// [settings.first-run] A raw preference, unconfirmed setup, a fixed
// value, a dependent switch and an ambiguous row all fail closed.
#[test]
fn only_the_current_settings_list_can_offer_a_change() {
    assert!(
        serde_json::from_str::<Intent>(
            r#"{"op":"review","frame":1,"revision":0,"kind":{"preference":"claim-resets"}}"#
        )
        .is_err()
    );
    let key = Setting::SwitchLogins;
    let (mut screen, mut state) = settings(vec![row(key, false), row(Setting::OtherClients, true)]);
    assert_eq!(state.view.as_ref().unwrap().actions.len(), 1);
    let before = state.frame;
    screen.home.settings.confirmed = false;
    assert!(
        state
            .handle(
                &mut screen,
                Intent::Follow {
                    frame: before,
                    index: 0
                }
            )
            .is_err()
    );
    state.update(&mut screen);
    assert!(state.view.as_ref().unwrap().actions.is_empty());
    screen.home.settings.confirmed = true;
    screen.home.settings.rows[0].fixed = Some("Managed".into());
    state.update(&mut screen);
    assert!(state.view.as_ref().unwrap().actions.is_empty());
    screen.home.settings.rows[0].fixed = None;
    screen.home.settings.rows.push(row(key, true));
    state.update(&mut screen);
    assert!(state.view.as_ref().unwrap().actions.is_empty());
    no_writes(&mut screen);
}

// [settings.now] Replacing the permission, the text or the related
// switch during review invalidates the original confirmation.
#[test]
fn a_new_notice_or_dependency_requires_another_review() {
    let key = Setting::SummarizeSessions;
    for change in 0..5 {
        let (mut screen, mut state) =
            settings(vec![row(key, false), row(Setting::LocalSummaries, true)]);
        let review = follow(&mut screen, &mut state);
        let view = state.view.as_ref().unwrap();
        let readers = Setting::SummarizeWithClaudeCodexAntigravity;
        assert!(view.reader.iter().any(|line| line.text == readers.says()));
        read_all(&mut screen, &mut state, &review);
        let frame = state.frame;
        let settings = &mut screen.home.settings;
        match change {
            0 => settings.confirmed = false,
            1 => settings.rows[0].fixed = Some("Managed".into()),
            2 => settings.rows[0].on = true,
            3 => settings.rows[1].on = false,
            _ => {
                state.confirm(&mut screen, frame, &review).unwrap();
                let HomeRequest::Set {
                    to, confirm: false, ..
                } = &screen.asked[&screen.asked_so_far].request
                else {
                    panic!()
                };
                assert_eq!(to, &[(readers, true)].into());
                continue;
            }
        }
        assert!(state.confirm(&mut screen, frame, &review).is_err());
        state.update(&mut screen);
        assert!(state.review.is_none());
        no_writes(&mut screen);
    }
}

// [settings.now] Local processing can change who sees text. Never
// retain permission to change it after any part of the related row changes.
#[test]
fn a_child_follows_the_exact_enabled_parent_disclosure() {
    for (parent, child) in [
        (Setting::SummarizeSessions, Setting::LocalSummaries),
        (Setting::SwitchLogins, Setting::OtherClients),
    ] {
        for change in 0..6 {
            let mut source = row(parent, true);
            let notice = if parent == Setting::SummarizeSessions {
                "Session text tries local Ollama first, then Claude, at most 50 cents a day."
            } else {
                parent.says()
            };
            source.note = Some(notice.into());
            let (mut screen, mut state) = settings(vec![source.clone(), row(child, true)]);
            let index = state
                .view
                .as_ref()
                .unwrap()
                .actions
                .iter()
                .position(
                    |link| matches!(&link.to, reader::Target::Preference(p) if p.key == child),
                )
                .unwrap();
            state
                .handle(
                    &mut screen,
                    Intent::Follow {
                        frame: state.frame,
                        index,
                    },
                )
                .unwrap();
            state.update(&mut screen);
            let view = state.view.as_ref().unwrap();
            assert!(view.reader.iter().any(|line| line.text == notice));
            let review = view.review.as_ref().unwrap().key.clone();
            read_all(&mut screen, &mut state, &review);
            let frame = state.frame;
            let rows = &mut screen.home.settings.rows;
            match change {
                0 => {
                    rows.remove(0);
                }
                1 => rows[0].on = false,
                2 => rows.push(source),
                3 => {
                    rows[0].note = Some(Setting::SummarizeWithClaudeCodexAntigravity.says().into())
                }
                4 => rows[0].fixed = Some("Managed".into()),
                _ => {
                    state.confirm(&mut screen, frame, &review).unwrap();
                    let HomeRequest::Set {
                        to, confirm: false, ..
                    } = &screen.asked[&screen.asked_so_far].request
                    else {
                        panic!()
                    };
                    assert_eq!(to, &[(child, false)].into());
                    continue;
                }
            }
            assert!(state.confirm(&mut screen, frame, &review).is_err());
            state.update(&mut screen);
            assert!(state.review.is_none());
            if change < 3 {
                assert!(!state.view.as_ref().unwrap().actions.iter().any(
                    |link| matches!(&link.to, reader::Target::Preference(p) if p.key == child)
                ));
            }
            no_writes(&mut screen);
        }
    }
}

// [settings.now] The current note can be a delay with no recipient list.
#[test]
fn an_interruption_is_not_a_list_of_readers() {
    let mut summary = row(Setting::SummarizeSessions, true);
    summary.note = Some("Waiting for a new price.".into());
    let (screen, _) = settings(vec![summary, row(Setting::LocalSummaries, true)]);
    let offer = screen.parts[Which::Usage as usize]
        .desktop_preference(&screen.home, Setting::LocalSummaries)
        .unwrap();
    assert!(
        offer
            .explanation
            .iter()
            .any(|s| s == "Waiting for a new price.")
    );
    assert!(
        offer
            .explanation
            .iter()
            .any(|s| s.contains("remote providers"))
    );
    assert!(
        !offer
            .explanation
            .iter()
            .any(|s| s.contains("readers above"))
    );
}
