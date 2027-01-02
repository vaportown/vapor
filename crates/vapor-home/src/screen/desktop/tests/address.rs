// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;

const DESTINATION: &str = "https://example.invalid/review?tab=1#approval";

fn article() -> (Screen, State, usize) {
    let (mut screen, mut state) = open();
    replace(&mut screen, &mut state, 0, 0, "Stay here");
    let session = &mut screen.home.sessions[0];
    session.state = SessionState::Working;
    let id = session.id.clone();
    let sources = format!(
        "[Report]({DESTINATION}) [Another copy]({DESTINATION})\n\n`https://example.invalid/snippet`"
    );
    screen.home.recent = vec![serde_json::from_value(serde_json::json!({
        "session": id, "seq":1, "more":false,
        "moments":[
            {"at": sample::NOW, "kind":"said", "text": sources},
            {"at": sample::NOW, "kind":"ran", "text":"echo https://example.invalid/command"},
            {"at": sample::NOW, "kind":"asked", "text":"[My prompt](https://example.invalid/input)"}
        ]
    })).unwrap()];
    state.update(&mut screen);
    state
        .handle(
            &mut screen,
            Intent::Read {
                frame: state.frame,
                session: Some(id),
            },
        )
        .unwrap();
    state.update(&mut screen);
    state
        .handle(
            &mut screen,
            Intent::Browse {
                frame: state.frame,
                page: 2,
            },
        )
        .unwrap();
    state.update(&mut screen);
    let view = state.view.as_ref().unwrap();
    let actions = view
        .reader_actions()
        .iter()
        .enumerate()
        .filter(|(_, link)| matches!(link.to, reader::Target::Address(_)))
        .collect::<Vec<_>>();
    assert_eq!(actions.len(), 1);
    let index = actions[0].0;
    screen.effects();
    (screen, state, index)
}

fn inspect(screen: &mut Screen, state: &mut State, index: usize) -> String {
    state
        .handle(
            screen,
            Intent::Follow {
                frame: state.frame,
                index,
            },
        )
        .unwrap();
    state.update(screen);
    let view = state.view.as_ref().unwrap();
    let panel = view.review.as_ref().unwrap();
    assert_eq!(view.draft.text, "Stay here");
    assert_eq!(panel.confirm, "Open in browser");
    assert_eq!(view.reader[panel.address.unwrap()].text, DESTINATION);
    assert!(view.links.is_empty() && !panel.ready);
    let key = panel.key.clone();
    assert!(state.confirm(screen, state.frame, &key).is_err());
    no_writes(screen);
    key
}

// [screen.guard] Inspecting, reading, and copying have no browser effect.
// A real launch is represented by an effect here. No browser is invoked.
#[test]
fn the_browser_sees_one_exact_address_after_review() {
    let (mut screen, mut state, index) = article();
    let original = state.revision;
    let key = inspect(&mut screen, &mut state, index);
    read_all(&mut screen, &mut state, &key);
    no_writes(&mut screen);
    let frame = state.frame;
    state.confirm(&mut screen, frame, &key).unwrap();
    assert!(state.confirm(&mut screen, frame, &key).is_err());
    let effects = screen.effects();
    let [Effect::OpenLink(number, link)] = effects.as_slice() else {
        panic!("unexpected effects")
    };
    assert_eq!(link.as_str(), DESTINATION);
    state.update(&mut screen);
    screen.link_opened(number + 1, true);
    state.update(&mut screen);
    assert_eq!(
        state
            .view
            .as_ref()
            .unwrap()
            .review
            .as_ref()
            .unwrap()
            .confirm,
        "Opening…"
    );
    screen.link_opened(*number, false);
    state.update(&mut screen);
    assert_eq!(
        state
            .view
            .as_ref()
            .unwrap()
            .review
            .as_ref()
            .unwrap()
            .confirm,
        "Couldn’t open"
    );
    assert!(state.confirm(&mut screen, state.frame, &key).is_err());
    state.handle(&mut screen, Intent::Cancel { key }).unwrap();
    state.update(&mut screen);
    assert_eq!(state.revision, original);
    assert_eq!(state.view.as_ref().unwrap().controls.page, 2);
    no_writes(&mut screen);
}

#[test]
fn a_replaced_link_cannot_inherit_permission_from_a_label() {
    for change in 0..4 {
        let (mut screen, mut state, index) = article();
        let key = inspect(&mut screen, &mut state, index);
        read_all(&mut screen, &mut state, &key);
        match change {
            0 => {
                screen.home.recent[0].moments[0].text =
                    "[Report](https://example.invalid/changed)".into()
            }
            1 => screen.home.sessions[0].started += 1,
            2 => screen.home.recent.clear(),
            _ => screen.missed_feed(),
        }
        assert!(state.confirm(&mut screen, state.frame, &key).is_err());
        state.update(&mut screen);
        assert!(state.review.is_none());
        no_writes(&mut screen);
    }
}

#[test]
fn no_hidden_links_and_no_new_protocols() {
    let plain = "![image](https://example.invalid/secret) [disk](file:///tmp/sample) [mail](mailto:user@example.invalid)\n\n```\nhttps://example.invalid/code\n```";
    assert!(crate::markdown::addresses(plain, 8).is_empty());
    let many = (0..40)
        .map(|i| format!("https://example.invalid/{i} "))
        .collect::<String>();
    let links = crate::markdown::addresses(&many, 8);
    assert_eq!(links.len(), 8);
    assert_eq!(links[0].as_str(), "https://example.invalid/0");
    let (screen, _) = open();
    let mut page = super::super::address::Addresses::default();
    let s = &screen.home.sessions[0];
    let one = page.add(s, 1, "https://example.invalid/path?first");
    let two = page.add(
        s,
        2,
        "https://example.invalid/path?first https://example.invalid/path?second",
    );
    assert_eq!((one.len(), two.len()), (1, 1));
    assert_ne!(one[0].label, two[0].label);
    assert_eq!(one[0].url.short(), two[0].url.short());
    assert_eq!(page.add(s, 3, &many).len(), 6);
    assert!(page.add(s, 4, DESTINATION).is_empty());
}
// [screen.guard] A retained moment is not enough. The original reader
// has to offer this address in the current filter or mission.
#[test]
fn a_link_loses_its_review_when_the_reader_no_longer_lists_its_source() {
    for worker in [false, true] {
        let (mut screen, mut state, _) = article();
        if worker {
            screen.home.recent[0].session = "m0-w0".into();
            state.update(&mut screen);
            state
                .handle(
                    &mut screen,
                    Intent::Browse {
                        frame: state.frame,
                        page: 4,
                    },
                )
                .unwrap();
            state.update(&mut screen);
            let index = state
                .view
                .as_ref()
                .unwrap()
                .workers
                .iter()
                .position(|w| w.worker.session == "m0-w0")
                .unwrap();
            state
                .handle(
                    &mut screen,
                    Intent::Worker {
                        frame: state.frame,
                        index,
                    },
                )
                .unwrap();
        } else {
            state.filter = 2;
        }
        state.update(&mut screen);
        let index = state
            .view
            .as_ref()
            .unwrap()
            .reader_actions()
            .iter()
            .position(|a| matches!(a.to, reader::Target::Address(_)))
            .unwrap();
        screen.effects();
        let key = inspect(&mut screen, &mut state, index);
        read_all(&mut screen, &mut state, &key);
        if worker {
            screen
                .home
                .missions
                .iter_mut()
                .find(|m| m.id == "m0")
                .unwrap()
                .workers
                .retain(|id| id != "m0-w0");
        } else {
            screen.home.sessions[0].state = SessionState::Closed;
        }
        assert!(state.confirm(&mut screen, state.frame, &key).is_err());
        state.update(&mut screen);
        assert!(state.review.is_none());
        assert!(state.confirm(&mut screen, state.frame, &key).is_err());
        assert_eq!(screen.desktop_draft().text, "Stay here");
        no_writes(&mut screen);
    }
}

// [screen.guard] Loss and a fresh snapshot can both arrive before the
// next display. Neither a held confirmation nor a consumed one survives.
#[test]
fn restoring_the_same_message_never_rearms_a_browser_action() {
    for opened in [false, true] {
        let (mut screen, mut state, index) = article();
        let key = inspect(&mut screen, &mut state, index);
        read_all(&mut screen, &mut state, &key);
        if opened {
            state.confirm(&mut screen, state.frame, &key).unwrap();
            assert!(matches!(
                screen.effects().as_slice(),
                [Effect::OpenLink(..)]
            ));
            state.update(&mut screen);
        }
        let saved = screen.home.clone();
        screen.missed_feed();
        screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(saved))), 5000);
        state.update(&mut screen);
        assert!(state.review.is_none());
        assert!(state.confirm(&mut screen, state.frame, &key).is_err());
        assert_eq!(screen.desktop_draft().text, "Stay here");
        no_writes(&mut screen);
    }
}
