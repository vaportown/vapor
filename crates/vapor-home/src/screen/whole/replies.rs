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
        assert!(text(&mut screen).contains("Confirming"));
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
            shown.contains("✓ Submitted") && !shown.contains("Check the fixture"),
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
        first.contains("Which command?")
            && first.contains("Start here")
            && !first.contains("Final command"),
        "{first}"
    );
    screen.input(Input::Wheel { by: 1000, col: 4 }, 1300);
    for (cols, rows) in [(30, 20), (40, 23), (60, 24), (80, 24), (120, 40), (240, 48)] {
        screen.resize(cols, rows);
        let col = Columns::of(cols).conversation().left + 4;
        screen.input(Input::Wheel { by: 1000, col }, 1600);
        let shown = text(&mut screen);
        assert!(
            shown.contains("Final command")
                && !shown.contains("Which command?")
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

// [sessions.open]
#[test]
fn a_slow_reply_stays_visible_and_checks_only_its_own_submission() {
    for cols in [30, 40, 60, 80, 120] {
        let mut screen = pinned(true, cols);
        screen.input(Input::Paste("Keep the first example".into()), 1100);
        let sent = actions(press(&mut screen, Code::Enter, 2000));
        let [(n, SessionInput::Send { input })] = &sent[..] else {
            panic!("{sent:?}")
        };
        let shown = text(&mut screen);
        assert!(
            shown.contains("● Sending") && shown.contains("Keep the first example"),
            "{shown}"
        );
        let rows = screen.rows;
        let mut canvas = Canvas::new(screen.frame(), rows, &Theme::default());
        assert!(canvas.cursor.is_none());
        assert!(shown.contains("↑ Keep the first example"), "{shown}");
        canvas.turn(1);
        assert!(!canvas.grid.text().contains("● Sending"));
        receipt(&mut screen, *n, &input.request_id, Phase::Queued, 2100);
        let shown = text(&mut screen);
        assert!(
            shown.contains("Cancel") && !shown.contains("next turn"),
            "{shown}"
        );
        for i in 0..10 {
            let ms = 3000 + i * 5000;
            screen.settle(ms);
            let checks = actions(screen.effects());
            let [(n, SessionInput::Check { key, cancel: false })] = &checks[..] else {
                panic!("{checks:?}")
            };
            assert_eq!(key.request_id, input.request_id);
            let phase = if i == 9 {
                Phase::Submitted
            } else {
                Phase::OutcomeUnknown
            };
            receipt(&mut screen, *n, &input.request_id, phase, ms + 10);
            let shown = text(&mut screen);
            if phase == Phase::Submitted {
                assert!(
                    shown.contains("✓ Submitted") && !shown.contains("Keep the first example"),
                    "{shown}"
                );
            } else {
                assert!(
                    shown.contains("● Confirming") && !shown.contains("New reply"),
                    "{shown}"
                );
                assert!(actions(press(&mut screen, Code::Enter, ms + 100)).is_empty());
            }
        }
    }
}

// [sessions.open]
#[test]
fn unconfirmed_delivery_stops_polling_but_a_manual_check_can_finish_it() {
    let mut screen = pinned(false, 40);
    screen.input(Input::Paste("Wait for this".into()), 1100);
    let sent = actions(press(&mut screen, Code::Enter, 2000));
    let [(n, SessionInput::Send { input })] = &sent[..] else {
        panic!("{sent:?}")
    };
    receipt(&mut screen, *n, &input.request_id, Phase::Queued, 2100);
    assert!(text(&mut screen).contains("Queued for the next turn"));
    let snapshot = actions(control(&mut screen, 'l', 3200));
    let [(number, SessionInput::Check { cancel: false, .. })] = &snapshot[..] else {
        panic!("{snapshot:?}")
    };
    receipt(&mut screen, *number, "unrelated", Phase::Submitted, 3300);
    assert!(text(&mut screen).contains("Cancel"));
    // After a long queue, a claim starts its own confirmation window.
    for (ms, id, phase) in [
        (100_000, input.request_id.as_str(), Phase::OutcomeUnknown),
        (180_000, "wrong-request", Phase::Submitted),
    ] {
        screen.settle(ms);
        let checked = actions(screen.effects());
        let [(request, SessionInput::Check { key, cancel: false })] = &checked[..] else {
            panic!("{checked:?}")
        };
        assert_eq!(key.request_id, input.request_id);
        receipt(&mut screen, *request, id, phase, ms + 10);
        let shown = text(&mut screen);
        assert!(
            shown.contains("Wait for this") && !shown.contains("Cancel"),
            "{shown}"
        );
        assert_eq!(shown.contains("Unconfirmed"), ms == 180_000, "{shown}");
    }
    screen.settle(200_000);
    assert!(actions(screen.effects()).is_empty());
    assert!(actions(press(&mut screen, Code::Enter, 201_000)).is_empty());
    let manual = actions(control(&mut screen, 'l', 202_000));
    let [(request, SessionInput::Check { key, cancel: false })] = &manual[..] else {
        panic!("{manual:?}")
    };
    assert_eq!(key.request_id, input.request_id);
    receipt(
        &mut screen,
        *request,
        &input.request_id,
        Phase::Submitted,
        203_000,
    );
    assert!(text(&mut screen).contains("✓ Submitted"));
}

// [sessions.open]
#[test]
fn a_late_confirmation_belongs_to_the_session_that_sent_the_reply() {
    let mut screen = pinned(true, 60);
    screen.input(Input::Paste("First message".into()), 1100);
    let sent = actions(press(&mut screen, Code::Enter, 2000));
    let [(n, SessionInput::Send { input })] = &sent[..] else {
        panic!("{sent:?}")
    };
    press(&mut screen, Code::Esc, 2600);
    screen.read_session("s1".into());
    screen.input(Input::Paste("Other draft".into()), 3200);
    receipt(&mut screen, *n, &input.request_id, Phase::Submitted, 5000);
    let shown = text(&mut screen);
    assert!(
        shown.contains("Other draft") && !shown.contains("Submitted"),
        "{shown}"
    );
    press(&mut screen, Code::Esc, 5500);
    screen.read_session("s0".into());
    let returned = text(&mut screen);
    assert!(
        !returned.contains("First message") && returned.contains("✓ Submitted"),
        "{returned}"
    );
    press(&mut screen, Code::Esc, 6000);
    screen.read_session("s0".into());
    assert!(!text(&mut screen).contains("✓ Submitted"));
}

// [sessions.open]
#[test]
fn a_lost_queue_receipt_has_a_bounded_wait_and_can_recover() {
    let mut screen = pinned(true, 60);
    screen.input(Input::Paste("Hold this".into()), 1100);
    let sent = actions(press(&mut screen, Code::Enter, 2000));
    let [(n, SessionInput::Send { input })] = &sent[..] else {
        panic!("{sent:?}")
    };
    let id = input.request_id.as_str();
    receipt(&mut screen, *n, id, Phase::Queued, 2100);
    for (ms, reply) in [
        (3000, "missing"),
        (70_000, id),
        (90_000, "missing"),
        (166_000, "missing"),
    ] {
        screen.settle(ms);
        let effects = actions(screen.effects());
        let [(n, SessionInput::Check { key, cancel: false })] = &effects[..] else {
            panic!("{effects:?}")
        };
        assert_eq!(key.request_id, id);
        receipt(&mut screen, *n, reply, Phase::Queued, ms + 1);
        let shown = text(&mut screen);
        assert_eq!(shown.contains("Cancel"), ms != 166_000, "{shown}");
    }
    assert!(text(&mut screen).contains("New reply"));
    screen.settle(200_000);
    assert!(actions(screen.effects()).is_empty());
    let manual = actions(control(&mut screen, 'l', 201_000));
    let [(n, SessionInput::Check { key, cancel: false })] = &manual[..] else {
        panic!("{manual:?}")
    };
    assert_eq!(key.request_id, id);
    receipt(&mut screen, *n, id, Phase::Submitted, 202_000);
    assert!(text(&mut screen).contains("✓ Submitted"));
}

// [sessions.open] [screen.tap] [sessions.chapters]
#[test]
fn pointing_reads_the_session_and_pinning_only_adds_the_reply_controls() {
    for cols in [92, 120, 220] {
        let mut home = sample::busy();
        home.needs.clear();
        home.chapters.reverse();
        let moment = |kind: MomentKind, text: &str| {
            serde_json::from_value(serde_json::json!({
                "kind":kind,"text":text,"at":sample::NOW
            }))
            .unwrap()
        };
        home.recent = vec![Recent {
            session: "s0".into(),
            seq: 25,
            more: false,
            moments: vec![
                moment(MomentKind::Asked, "What failed?"),
                moment(
                    MomentKind::Said,
                    "## Result\n- **Two workers** held `lock`.",
                ),
            ],
        }];
        let mut screen = opened(home, true, cols, 42);
        screen.input(Input::Paste("Launch something else".into()), 200);
        screen.frame();
        screen.settle(300);
        screen.effects();
        point_at_session(&mut screen, "s0", 1000);
        let preview = text(&mut screen);
        screen.settle(1500);
        let effects = screen.effects();
        assert!(effects.iter().any(|effect| matches!(effect,
            Effect::Ask(_, HomeRequest::Look { sessions, detail: true, .. }) if sessions[0]=="s0"
        )), "{effects:?}");
        assert!(actions(effects).is_empty());
        assert_eq!(screen.reading_session(), None);
        assert!(!preview.contains("Reply to this session"));
        let content = |screen: &mut Screen| {
            screen
                .frame()
                .rows
                .iter()
                .filter(|r| r.region == Region::Side && r.key == "content")
                .map(|r| (r.y, r.spots.clone()))
                .collect::<Vec<_>>()
        };
        let before = content(&mut screen);
        assert!(!before.is_empty());
        assert!(!preview.contains("**Two workers**"), "{preview}");
        let tap = session_tap(&mut screen, "s0");
        screen.input(tap, 2000);
        let pinned = text(&mut screen);
        assert_eq!(screen.reading_session(), Some("s0"));
        assert!(pinned.contains("Reply to this session"), "{pinned}");
        assert_eq!(before, content(&mut screen));
        for shown in [&preview, &pinned] {
            let mut rest = shown.as_str();
            for phrase in [
                "Set up the branch",
                "Tests pass on a fresh",
                "Fix the race",
                "What failed?",
                "Result",
                "Two workers",
            ] {
                rest = rest
                    .split_once(phrase)
                    .unwrap_or_else(|| {
                        panic!("{phrase} missing or out of order at {cols}\n{shown}")
                    })
                    .1;
            }
        }
        let Input::Tap { col, row } = session_tap(&mut screen, "s1") else {
            unreachable!()
        };
        screen.input(Input::Point { col, row }, 3000);
        assert_eq!(content(&mut screen), before);
        assert_eq!(screen.reading_session(), Some("s0"));
        assert_eq!(draft(&screen), "Launch something else");
    }
}

// [sessions.open] [sessions.chapters] [screen.fast]
#[test]
fn a_full_answer_arrives_on_hover_and_keeps_its_place_on_pin() {
    let mut home = sample::busy();
    home.needs.clear();
    let mut chapter = home.chapters[0].clone();
    let mut recent = home.recent("s0").unwrap().clone();
    recent.moments.retain(|m| m.kind == MomentKind::Said);
    recent.moments.truncate(1);
    recent.moments[0].text = format!("## Result\n{}All retries passed", "界 detail\n".repeat(600));
    home.recent = vec![recent.clone()];
    let mut screen = opened(home, true, 120, 32);
    screen.frame();
    screen.settle(0);
    screen.effects();
    point_at_session(&mut screen, "s0", 500);
    assert!(text(&mut screen).to_lowercase().contains("excerpt"));
    screen.settle(700);
    let full_read = screen.effects();
    assert!(full_read.iter().any(|e| matches!(e,
        Effect::Ask(_, HomeRequest::Look { detail: true, sessions, .. })
            if sessions.first().is_some_and(|id| id == "s0")
    )));
    assert!(actions(full_read).is_empty());
    recent.seq += 1;
    screen.daemon(
        FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
            version: screen.home.version + 1,
            recent: vec![recent],
            ..Default::default()
        }))),
        701,
    );
    assert!(!text(&mut screen).to_lowercase().contains("excerpt"));
    let col = Columns::of(120).conversation().left;
    screen.input(Input::Wheel { by: 1000, col }, 1000);
    let shown = text(&mut screen);
    assert!(shown.contains("All retries passed"), "{shown}");
    let tap = session_tap(&mut screen, "s0");
    screen.input(tap, 2000);
    let pinned = text(&mut screen);
    assert!(
        pinned.contains("All retries passed") && pinned.contains("Reply to this session"),
        "{pinned}"
    );
    let chapter_link = screen
        .frame()
        .rows
        .iter()
        .find_map(|r| {
            let button = r
                .spots
                .iter()
                .find(|s| s.tap.as_ref().is_some_and(|tap| tap.0 == "first-chapter"))?;
            Some(Input::Tap {
                col: button.x,
                row: r.y,
            })
        })
        .expect("the latest answer links to earlier chapters");
    screen.input(chapter_link, 2700);
    assert!(text(&mut screen).contains(&chapter.title));
    chapter.summary = "One worker retried twice.".into();
    screen.daemon(
        FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
            version: screen.home.version + 1,
            chapters: vec![chapter],
            ..Default::default()
        }))),
        3000,
    );
    screen.settle(3600);
    let shown = text(&mut screen);
    assert!(shown.contains("One worker retried twice."), "{shown}");
}

// [sessions.open] [screen.fast]
#[test]
fn expanding_a_request_above_the_answer_keeps_the_line_being_read() {
    for (answer, by, visible) in [
        ("All retries passed".to_owned(), 3, "All retries passed"),
        (
            (1..=80).map(|n| format!("Step {n}\n")).collect(),
            12,
            "Step 12",
        ),
    ] {
        let mut home = sample::busy();
        home.needs.clear();
        let mut recent = home.recent("s0").unwrap().clone();
        recent
            .moments
            .retain(|m| matches!(m.kind, MomentKind::Asked | MomentKind::Said));
        recent.moments.truncate(2);
        recent.moments[0].text = "An earlier request\n".repeat(500);
        recent.moments[1].text = answer;
        home.recent = vec![recent.clone()];
        let mut screen = opened(home, true, 120, 32);
        screen.frame();
        point_at_session(&mut screen, "s0", 500);
        screen.settle(700);
        let col = Columns::of(120).conversation().left;
        screen.input(Input::Wheel { by, col }, 1000);
        let before = text(&mut screen);
        assert!(before.contains(visible), "{before}");
        recent.seq += 1;
        screen.daemon(
            FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
                version: screen.home.version + 1,
                recent: vec![recent],
                ..Default::default()
            }))),
            1800,
        );
        screen.settle(2000);
        let after = text(&mut screen);
        assert!(after.contains(visible), "{after}");
    }
}

// [sessions.open] [screen.fast] An explicit open skips the pause for hovering
// and the pause for moving rows. Simulate a feed that answers in one millisecond.
#[test]
fn session_column_shows_the_first_answer_on_arrival() {
    let mut home = sample::busy();
    home.needs.clear();
    home.recent.clear();
    home.sessions[0].summary.clear();
    let mut screen = opened(home, true, 120, 40);
    screen.frame();
    screen.settle(0);
    screen.effects();
    let tap = session_tap(&mut screen, "s0");
    screen.input(tap, 1000);
    let first = text(&mut screen);
    let mut asked = None;
    let mut shown = None;
    for elapsed in 0..=500 {
        let ms = 1000 + elapsed;
        screen.settle(ms);
        if screen.effects().iter().any(|effect| matches!(effect,
            Effect::Ask(_, HomeRequest::Look { sessions, detail: true, .. }) if sessions == &["s0"]
        )) {
            asked = Some(elapsed);
        }
        if asked == elapsed.checked_sub(1) && elapsed > 0 {
            let answer = Recent {
                session: "s0".into(),
                seq: 23,
                more: false,
                moments: vec![
                    serde_json::from_value(serde_json::json!({
                        "kind":MomentKind::Said,"text":"The fixture passed","at":sample::NOW
                    }))
                    .unwrap(),
                ],
            };
            screen.daemon(
                FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
                    version: screen.home.version + 1,
                    recent: vec![answer],
                    ..HomeChange::default()
                }))),
                ms,
            );
        }
        if screen.stale && text(&mut screen).contains("The fixture passed") {
            shown = Some(elapsed);
            break;
        }
    }
    assert_eq!((asked, shown), (Some(0), Some(1)));
    assert!(first.contains("Waiting for an answer."), "{first}");
    press(&mut screen, Code::Esc, 2100);
    screen.read_session("s0".into());
    assert!(text(&mut screen).contains("The fixture passed"));
}

// [sessions.open] [screen.fast]
#[test]
fn session_column_a_quick_return_retains_the_end_until_the_preview_request() {
    let mut screen = pinned(true, 120);
    let words = "界".repeat(Recent::PREVIEW + 100);
    screen.home.recent = vec![Recent {
        session: "s0".into(),
        seq: 27,
        more: false,
        moments: vec![
            serde_json::from_value(serde_json::json!({
                "kind":MomentKind::Said,"text":words,"at":sample::NOW
            }))
            .unwrap(),
        ],
    }];
    let answer = |screen: &Screen| screen.home.recent("s0").unwrap().moments[0].text.clone();
    press(&mut screen, Code::Esc, 1000);
    screen.frame();
    screen.read_session("s0".into());
    screen.frame();
    assert_eq!(answer(&screen), words);
    press(&mut screen, Code::Esc, 2000);
    screen.frame();
    screen.settle(2200);
    assert!(answer(&screen).ends_with('…'));
    assert!(answer(&screen).chars().count() <= Recent::PREVIEW + 1);
}

fn session_tap(screen: &mut Screen, id: &str) -> Input {
    let row = screen
        .frame()
        .rows
        .iter()
        .find(|r| {
            r.region != Region::Side
                && r.tap
                    .as_ref()
                    .is_some_and(|tap| tap.0 == format!("open {id}"))
        })
        .unwrap();
    Input::Tap {
        col: row.margins.left + 4,
        row: row.y,
    }
}

// [sessions.open] [screen.widths] [screen.tap]
#[test]
fn session_column_keeps_the_list_and_switches_drafts_by_id() {
    for width in [40, 60, 80, 91, 92, 120, 176, 240] {
        let mut home = sample::busy();
        home.needs.clear();
        let mut screen = opened(home, true, width, 42);
        screen.input(Input::Paste("Start something else".into()), 500);
        let tap = session_tap(&mut screen, "s0");
        screen.input(tap, 1000);
        screen.input(Input::Paste("First draft".into()), 1100);
        let shown = text(&mut screen);
        assert!(
            shown.contains("Back") && shown.contains("First draft"),
            "{width}\n{shown}"
        );
        assert_eq!(
            shown.contains("Start something else"),
            width >= 92,
            "{width}\n{shown}"
        );
        if width >= 92 {
            let side = Columns::of(width).side.unwrap();
            let reply = screen
                .frame()
                .rows
                .iter()
                .find(|r| r.key == "reply")
                .unwrap();
            assert_eq!((reply.region, reply.margins), (Region::Side, side));
            let tap = session_tap(&mut screen, "s1");
            screen.input(tap, 2000);
            assert_eq!(screen.reading_session(), Some("s1"));
            assert!(!text(&mut screen).contains("First draft"));
            let tap = session_tap(&mut screen, "s0");
            screen.input(tap, 3000);
            assert!(text(&mut screen).contains("First draft"));
        }
        screen.resize(40, 26);
        let back = screen
            .frame()
            .rows
            .iter()
            .find_map(|row| {
                let spot = row
                    .spots
                    .iter()
                    .find(|s| s.tap.as_ref().is_some_and(|t| t.0 == "back"))?;
                Some(Input::Tap {
                    col: spot.x,
                    row: row.y,
                })
            })
            .unwrap();
        screen.input(back, 4000);
        assert_eq!(screen.reading_session(), None);
        assert_eq!(draft(&screen), "Start something else");
    }
}

fn update_work(screen: &mut Screen, work: Vec<vapor_proto::work::Card>, ms: u64) -> String {
    let next = HomeChange {
        version: screen.home.version + 1,
        work: Some(work),
        ..Default::default()
    };
    screen.daemon(FromDaemon::Event(HomeEvent::Change(Box::new(next))), ms);
    text(screen)
}

// [work.request] Keep an answer cached while a review changes, then remove the work.
#[test]
fn session_work_follows_its_owner_without_replacing_a_reply() {
    use vapor_proto::work::{Card, Subject};
    let mut screen = pinned(true, 40);
    screen.home.recent = vec![Recent {
        session: "s0".into(),
        seq: 999,
        more: false,
        moments: vec![
            serde_json::from_value(serde_json::json!({
                "kind":MomentKind::Said,"text":"Answer here","at":sample::NOW
            }))
            .unwrap(),
        ],
    }];
    screen.input(Input::Paste("Draft".into()), 1000);
    let before = text(&mut screen);
    assert!(before.contains("Answer here") && !before.contains("Request #"));
    let mut card = Card {
        id: 7,
        owner: Subject::Session("s0".into()),
        title: "Restore".into(),
        status: "Waiting for review".into(),
        next: "Test recovery".into(),
    };
    let shown = update_work(&mut screen, vec![card.clone()], 2000);
    assert!(shown.contains("Waiting for review"), "{shown}");
    assert!(screen.save(None).home.unwrap().work.is_empty());
    card.status = "Result unknown".into();
    card.next = "Check the log".into();
    update_work(&mut screen, vec![card.clone()], 3000);
    for (cols, rows) in [
        (27, 12),
        (40, 23),
        (80, 24),
        (109, 24),
        (110, 24),
        (219, 40),
    ] {
        screen.resize(cols, rows);
        let shown = text(&mut screen);
        for words in [
            "Restore",
            "Result unknown",
            "Next · Check the log",
            "Answer here",
            "Draft",
            "Send",
        ] {
            assert!(
                shown.contains(words),
                "{cols}x{rows} missing {words}\n{shown}"
            );
        }
        assert!(!shown.contains("Waiting for review"));
    }
    screen.resize(40, 23);
    let other = Card {
        id: 8,
        title: "Deploy".into(),
        ..card.clone()
    };
    let shown = update_work(&mut screen, vec![card.clone(), other], 4000);
    assert!(
        shown.contains("More in Activity") && !shown.contains("Deploy"),
        "{shown}"
    );
    press(&mut screen, Code::Tab, 5000);
    assert!(!text(&mut screen).contains("Request #"));
    press(&mut screen, Code::Tab, 6000);
    let shown = text(&mut screen);
    assert!(
        shown.contains("Restore") && shown.contains("Deploy") && shown.contains("Draft"),
        "{shown}"
    );
    card.owner = Subject::Mission("s0".into());
    let shown = update_work(&mut screen, vec![card.clone()], 7000);
    assert!(!shown.contains("Request #"), "{shown}");
    press(&mut screen, Code::Tab, 8000);
    assert!(!text(&mut screen).contains("Request #"));
    card.owner = Subject::Session("s0".into());
    assert!(update_work(&mut screen, vec![card.clone()], 9000).contains("Request #"));
    let shown = update_work(&mut screen, vec![], 10000);
    assert!(
        !shown.contains("Request #") && shown.contains("Draft"),
        "{shown}"
    );
    update_work(&mut screen, vec![card], 11000);
    screen.daemon(
        FromDaemon::Offline {
            words: "Offline".into(),
            stuck: true,
        },
        12000,
    );
    let shown = text(&mut screen);
    assert!(
        shown.contains("Offline") && !shown.contains("Check the log") && shown.contains("Draft"),
        "{shown}"
    );
}
