// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! [sessions.open] Exercise the screen, including the rendered buttons and
//! asynchronous daemon replies. Only the daemon and microphone are synthetic.

use super::*;
use vapor_proto::home::{MomentKind, Recent, SessionInput};
use vapor_proto::session_approval::Subject;
use vapor_proto::session_input::{self, Availability, Phase, Receipt, Timing};

fn offered(id: &str, idle: bool) -> Availability {
    Availability {
        target: session_input::Target {
            subject: Subject {
                host_id: "home".into(),
                task_id: id.into(),
                created_at_secs: 1,
                session_id: format!("wrapper-{id}"),
            },
            instance: "1".repeat(32),
            generation: "2".repeat(32),
        },
        prompt_revision: 42,
        idle,
        steer_turn: (!idle).then(|| "3".repeat(32)),
    }
}

fn actions(effects: Vec<Effect>) -> Vec<(u64, SessionInput)> {
    effects
        .into_iter()
        .filter_map(|e| match e {
            Effect::Ask(n, HomeRequest::Input { action }) => Some((n, action)),
            _ => None,
        })
        .collect()
}

fn offer(screen: &mut Screen, offer: Availability, ms: u64) {
    let requests = actions(screen.effects());
    let [(n, SessionInput::Read { session })] = &requests[..] else {
        panic!("{requests:?}")
    };
    assert_eq!(session, &offer.target.subject.task_id);
    screen.daemon(
        FromDaemon::Reply(
            *n,
            HomeReply::Input {
                offer: Box::new(offer),
            },
        ),
        ms,
    );
    screen.frame();
}

fn pinned(idle: bool, cols: u16) -> Screen {
    let mut home = sample::busy();
    home.needs.clear();
    let session = home.sessions.iter_mut().find(|s| s.id == "s0").unwrap();
    session.client = Client::Codex;
    session.state = if idle {
        SessionState::Done
    } else {
        SessionState::Working
    };
    let mut screen = opened(home, true, cols, 23);
    screen.frame();
    screen.read_session("s0".into());
    screen.frame();
    offer(&mut screen, offered("s0", idle), 100);
    screen
}

fn control(screen: &mut Screen, letter: char, ms: u64) -> Vec<Effect> {
    screen.effects();
    screen.input(
        Input::Key(Key {
            ctrl: true,
            ..Key::plain(Code::Char(letter))
        }),
        ms,
    );
    screen.frame();
    screen.effects()
}

fn receipt(screen: &mut Screen, number: u64, request_id: &str, phase: Phase, ms: u64) {
    screen.daemon(
        FromDaemon::Reply(
            number,
            HomeReply::Delivery {
                receipt: Receipt {
                    request_id: request_id.to_owned(),
                    phase,
                },
            },
        ),
        ms,
    );
    screen.frame();
}

// [sessions.open]
#[test]
fn session_detail_targets_one_prompt_and_never_resends_on_a_missing_receipt() {
    for (timing, cols) in [
        (Timing::Reply, 40),
        (Timing::Queue, 60),
        (Timing::Steer, 120),
    ] {
        let idle = timing == Timing::Reply;
        let mut screen = pinned(idle, cols);
        screen.input(Input::Paste("Check the fixture".into()), 1100);
        let shown = text(&mut screen);
        assert_eq!(shown.contains("Steer"), !idle, "{shown}");
        let effects = if timing == Timing::Steer {
            control(&mut screen, 's', 2000)
        } else {
            press(&mut screen, Code::Enter, 2000)
        };
        let sent = actions(effects);
        let [(n, SessionInput::Send { input })] = &sent[..] else {
            panic!("{sent:?}\n{shown}")
        };
        assert_eq!(input.text, "Check the fixture");
        assert_eq!(input.timing, timing);
        assert_eq!(input.target, offered("s0", idle).target);
        assert_eq!(input.prompt_revision, 42);
        assert_eq!(input.steer_turn.is_some(), timing == Timing::Steer);
        assert!(actions(press(&mut screen, Code::Enter, 2600)).is_empty());
        screen.daemon(
            FromDaemon::Reply(
                *n,
                HomeReply::Refused {
                    why: Refusal::Failed,
                    say: "Lost connection".into(),
                },
            ),
            2700,
        );
        assert!(text(&mut screen).contains("Unconfirmed"));
        screen.settle(3300);
        let checked = actions(screen.effects());
        let [(n, SessionInput::Check { key, cancel: false })] = &checked[..] else {
            panic!("{checked:?}")
        };
        assert_eq!(key.subject, input.target.subject);
        assert_eq!(key.request_id, input.request_id);
        receipt(&mut screen, *n, &key.request_id, Phase::Submitted, 3600);
        let shown = text(&mut screen);
        assert!(
            shown.contains("Sent") && !shown.contains("Check the fixture"),
            "{shown}"
        );
    }
}

// [sessions.open]
#[test]
fn session_detail_cancels_only_the_queued_request_and_keeps_its_words() {
    let mut screen = pinned(false, 80);
    screen.input(Input::Paste("Run this later".into()), 1000);
    let sent = actions(press(&mut screen, Code::Enter, 1300));
    let [(n, SessionInput::Send { input })] = &sent[..] else {
        panic!("{sent:?}")
    };
    receipt(&mut screen, *n, &input.request_id, Phase::Queued, 1400);
    assert!(text(&mut screen).contains("Cancel"));
    let stop = actions(control(&mut screen, 'x', 1700));
    let [(n, SessionInput::Check { key, cancel: true })] = &stop[..] else {
        panic!("{stop:?}")
    };
    assert_eq!(key.request_id, input.request_id);
    receipt(&mut screen, *n, &key.request_id, Phase::Cancelled, 1800);
    assert!(text(&mut screen).contains("Run this later"));
    press(&mut screen, Code::Esc, 2400);
    screen.read_session("s1".into());
    assert!(!text(&mut screen).contains("Run this later"));
    press(&mut screen, Code::Esc, 3200);
    screen.read_session("s0".into());
    assert!(text(&mut screen).contains("Run this later"));
}

// [sessions.open]
#[test]
fn session_detail_changes_and_invalid_text_cannot_send_or_start_work() {
    for bad in ["@team", "/exit", "one\ntwo", &"界".repeat(170)] {
        let mut screen = pinned(true, 80);
        screen.input(Input::Paste(bad.into()), 1100);
        assert!(
            !press(&mut screen, Code::Enter, 2000)
                .iter()
                .any(|e| matches!(e, Effect::Ask(..)))
        );
    }
    let mut screen = pinned(true, 80);
    screen.input(Input::PasteStopped("Review me".into()), 1100);
    screen.input(Input::PasteEnd, 1200);
    assert!(actions(press(&mut screen, Code::Enter, 1500)).is_empty());
    press(&mut screen, Code::Esc, 1600);
    screen.settle(2200);
    let mut new = offered("s0", true);
    new.prompt_revision += 1;
    offer(&mut screen, new, 2400);
    assert!(actions(press(&mut screen, Code::Enter, 2401)).is_empty());
    let shown = text(&mut screen);
    assert!(
        shown.contains("Turn changed") && shown.contains("Review me"),
        "{shown}"
    );
    screen.daemon(
        FromDaemon::Offline {
            words: "Reconnecting".into(),
            stuck: true,
        },
        3100,
    );
    assert!(actions(press(&mut screen, Code::Enter, 3800)).is_empty());
    screen.daemon(all(Home::empty()), 4500);
    assert!(actions(press(&mut screen, Code::Enter, 5200)).is_empty());
    let shown = text(&mut screen);
    assert!(
        shown.contains("Session closed") && shown.contains("Review me"),
        "{shown}"
    );
}

// [sessions.open]
#[test]
fn session_detail_scrolls_through_the_answer_and_keeps_the_composer_on_resize() {
    let mut screen = pinned(true, 40);
    let moment = |kind: MomentKind, text: String| {
        serde_json::from_value(serde_json::json!({
            "kind":kind,"text":text,"at":sample::NOW
        }))
        .unwrap()
    };
    screen.home.recent = vec![Recent {
        session: "s0".into(),
        seq: 999,
        more: false,
        moments: vec![
            moment(MomentKind::Asked, "Which command?".into()),
            moment(
                MomentKind::Said,
                format!("Start here\n{}Final command", "details\n".repeat(600)),
            ),
        ],
    }];
    screen.input(Input::Paste("Try it".into()), 1100);
    let first = text(&mut screen);
    assert!(
        first.contains("Start here") && !first.contains("Final command"),
        "{first}"
    );
    screen.input(Input::Wheel { by: 1000, col: 4 }, 1300);
    for (cols, rows) in [(30, 20), (40, 23), (60, 24), (80, 24), (120, 40), (240, 48)] {
        screen.resize(cols, rows);
        screen.input(Input::Wheel { by: 1000, col: 4 }, 1600);
        let shown = text(&mut screen);
        assert!(
            shown.contains("Final command")
                && shown.contains("Which command?")
                && shown.contains("Try it")
                && shown.contains("Send"),
            "{cols}\n{shown}"
        );
    }
    press(&mut screen, Code::Tab, 2100);
    assert!(text(&mut screen).contains("/src/vapor"));
    assert!(
        matches!(&control(&mut screen,'r',3000)[..], [Effect::Ask(_,HomeRequest::Open{session,..})] if session=="s0")
    );
}

// [sessions.open] [prompt.voice]
#[test]
fn session_detail_voice_finishes_in_the_editor() {
    let mut screen = pinned(true, 60);
    let voice = Voice::pretend();
    screen.reply_voice(voice.clone(), true);
    press(&mut screen, Code::F2, 1000);
    voice.say(r#"{"is":"listening"}"#);
    voice.say(r#"{"is":"draft","text":"Try"}"#);
    screen.learned(1100);
    assert!(actions(press(&mut screen, Code::Enter, 1800)).is_empty());
    voice.say(r#"{"is":"words","text":"Try this."}"#);
    voice.say(r#"{"is":"over"}"#);
    screen.learned(2100);
    // A second Enter arrives in the same batch as the final words.
    screen.input_at(Input::Key(Key::plain(Code::Enter)), 2101, 2101);
    assert!(actions(screen.effects()).is_empty());
    screen.frame();
    assert!(actions(press(&mut screen, Code::Enter, 2200)).is_empty());
    let shown = text(&mut screen);
    assert!(shown.contains("Try this."), "{shown}");
    assert!(actions(screen.effects()).is_empty());
    let sent = actions(press(&mut screen, Code::Enter, 2800));
    assert!(
        matches!(&sent[..], [(_,SessionInput::Send{input})] if input.text=="Try this."),
        "{sent:?}"
    );
}

// [sessions.open] [queue.answer-once]
#[test]
fn session_detail_takes_a_question_to_its_own_editor_without_answering() {
    let home = sample::busy();
    let id = home
        .needs
        .iter()
        .filter(|n| queue::stops(n))
        .filter_map(|n| n.session.clone())
        .next_back()
        .unwrap();
    let mut screen = opened(home, true, 80, 30);
    screen.frame();
    screen.read_session(id.clone());
    screen.input(Input::Paste("Follow up later".into()), 1000);
    let shown = text(&mut screen);
    assert!(
        shown.contains("Review request") && !shown.contains("↵ Send"),
        "{shown}"
    );
    let effects = control(&mut screen, 'g', 2000);
    assert!(answered(&effects).is_empty());
    assert_eq!(screen.reading_session(), None);
    assert_eq!(screen.focus, Which::Queue);
    let frame = screen.frame();
    let need = frame.rows[frame.target().unwrap()].key.clone();
    assert!(
        screen
            .home
            .needs
            .iter()
            .any(|n| need.starts_with(&queue::key(n)) && n.session.as_ref() == Some(&id))
    );
    screen.read_session(id);
    assert!(text(&mut screen).contains("Follow up later"));
}

// [screen.guard] Closing a result does not approve the draft behind it.
#[test]
fn leaving_views_needs_a_fresh_enter_after_the_restored_draft_is_visible() {
    for reply in [false, true] {
        for escape in [true, false] {
            let mut screen = if reply {
                pinned(true, 40)
            } else {
                opened(sample::quiet(), true, 40, 23)
            };
            screen.frame();
            screen.input(Input::Paste("keep this".into()), 1_000);
            screen.frame();
            control(&mut screen, 't', 2_000);
            assert!(screen.panel.is_some());
            let close = if escape {
                Key::plain(Code::Esc)
            } else {
                Key {
                    ctrl: true,
                    ..Key::plain(Code::Char('t'))
                }
            };
            screen.input(Input::Key(close), 3_000);
            assert!(screen.panel.is_none());
            let sends = |events: Vec<Effect>| {
                events
                    .iter()
                    .filter(|e| {
                        matches!(
                            e,
                            Effect::Ask(
                                _,
                                HomeRequest::Start { .. }
                                    | HomeRequest::Input {
                                        action: SessionInput::Send { .. }
                                    }
                            )
                        )
                    })
                    .count()
            };
            // Both keys can arrive before the next paint.
            screen.input(Input::Key(Key::plain(Code::Enter)), 3_000);
            assert_eq!(sends(screen.effects()), 0, "reply={reply} escape={escape}");
            screen.frame();
            assert!(text(&mut screen).contains("keep this"));
            assert_eq!(sends(press(&mut screen, Code::Enter, 3_000 + HOLD - 1)), 0);
            assert_eq!(sends(press(&mut screen, Code::Enter, 4_000)), 1);
        }
    }
}

// [sessions.open] [screen.tap]
#[test]
fn clicking_non_button_reply_area_moves_cursor_to_end_in_detail() {
    let mut screen = pinned(true, 80);
    screen.input(Input::Paste("hello world".into()), 1_000);
    press(&mut screen, Code::Home, 1_100);
    // Click on the non-button space of the bottom reply status row ("Reply").
    let buttons = screen
        .frame()
        .rows
        .iter()
        .find(|r| r.key == "buttons")
        .unwrap()
        .clone();
    let empty_col = (buttons.margins.left..buttons.margins.left + buttons.margins.width)
        .find(|&c| targets::hit(screen.frame(), c, buttons.y).is_none())
        .expect("non-button area on reply status row");
    screen.effects();
    screen.input(
        Input::Tap {
            col: empty_col,
            row: buttons.y,
        },
        1_600,
    );
    assert!(actions(screen.effects()).is_empty(), "must not send reply");
    screen.input(Input::Key(Key::plain(Code::Char('!'))), 1_700);
    assert!(
        text(&mut screen).contains("hello world!"),
        "{}",
        text(&mut screen)
    );
}
