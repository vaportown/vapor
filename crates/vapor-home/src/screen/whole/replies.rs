// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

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

pub(super) fn pinned(idle: bool, cols: u16) -> Screen {
    let mut home = sample::busy();
    home.needs.clear();
    let session = home.sessions.iter_mut().find(|s| s.id == "s0").unwrap();
    session.client = Client::Codex;
    session.state = if idle {
        SessionState::Done
    } else {
        SessionState::Working
    };
    session.archive_revision = idle.then_some(7);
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

// [sessions.live] [sessions.open] A finished card no longer shows who ran it.
#[test]
fn a_finished_answer_names_the_login_model_and_effort() {
    for cols in [40, 60, 80, 120, 240] {
        let mut screen = finished_with(cols, "The upload passed.");
        let shown = text(&mut screen);
        for word in [
            "clb",
            "Opus high",
            "FINAL ANSWER",
            "The upload passed.",
            "Archive",
            "Rex",
        ] {
            assert!(shown.contains(word), "{cols}: {word}\n{shown}");
        }
    }
}

// [sessions.live] [screen.widths] New readings must reach both cached
// readers without a new answer. The same id on a mission is unrelated.
#[test]
fn session_fuel_follows_the_open_answer_and_activity() {
    use vapor_proto::home::{FuelEvent, FuelHistory};
    use vapor_proto::work::Subject;
    let publish = |s: &mut Screen, fuel| {
        s.daemon(
            FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
                version: s.home.version + 1,
                fuel: Some(fuel),
                ..HomeChange::default()
            }))),
            s.ms + 10,
        );
    };
    for cols in [40, 60, 80, 120, 240] {
        let mut live = pinned(true, cols);
        live.resize(cols, 48);
        let mut done = finished_with(cols, "All checks passed.");
        for s in [&mut live, &mut done] {
            let start = sample::NOW - 600;
            let mut chart = FuelHistory {
                subject: Subject::Mission("s0".into()),
                start,
                step: 60,
                microfuel: vec![1_000_000, 0, 3_000_000, 2_000_000],
                partial: false,
                events: vec![
                    (start + 60, FuelEvent::Switched),
                    (start + 121, FuelEvent::NeedsYou),
                ],
            };
            publish(s, vec![chart.clone()]);
            assert!(!text(s).contains("6 fuel"));
            chart.subject = Subject::Session("s0".into());
            publish(s, vec![chart.clone()]);
            let shown = text(s);
            for word in ["6 fuel", "Switched", "Needs you", "█"] {
                assert!(shown.contains(word), "{cols}: {word}\n{shown}");
            }
            assert!(s.save(None).home.unwrap().fuel.is_empty());
            assert_eq!(s.home.fuel.as_slice(), std::slice::from_ref(&chart));
            chart.partial = true;
            publish(s, vec![chart]);
            assert!(text(s).to_lowercase().contains("at least 6 fuel"));
        }
        assert!(text(&mut done).contains("All checks passed."));
        press(&mut live, Code::Tab, 1300);
        assert!(!text(&mut live).contains("6 fuel"));
        press(&mut live, Code::Tab, 2300);
        assert!(text(&mut live).contains("6 fuel"));
        publish(&mut live, Vec::new());
        assert!(!text(&mut live).contains("6 fuel"));
    }
}

// [sessions.chapters] [screen.widths] The reader and Done use different caches.
#[test]
fn markdown_answers_keep_the_same_words_and_weight_in_both_readers() {
    let answer = "## Checks\n\n**Passed** on `main`.\n\n- [Review](https://github.com/demo/app/pull/42)\n- https://example.org/news\n\n```sh\necho '**raw**'\n```";
    for cols in [40, 60, 80, 120, 240] {
        let mut live = pinned(true, cols);
        let mut done = finished_with(cols, answer);
        live.home.recent.clone_from(&done.home.recent);
        live.input(Input::Paste("Keep `my` draft".into()), 1_100);
        for screen in [&mut live, &mut done] {
            let rows = screen.rows;
            let grid = Canvas::new(screen.frame(), rows, &Theme::default()).grid;
            let shown = grid.text();
            for words in [
                "Checks",
                "Passed",
                "Review",
                "#42",
                "example.org/news",
                "echo '**raw**'",
            ] {
                assert!(shown.contains(words), "{cols}: {words}\n{shown}");
            }
            for syntax in [
                "## Checks",
                "**Passed**",
                "`main`",
                "[Review]",
                "https://github.com",
                "https://example.org",
                "```",
            ] {
                assert!(!shown.contains(syntax), "{cols}: {syntax}\n{shown}");
            }
            for bold in ["Checks", "Passed"] {
                assert!(
                    grid.runs()
                        .iter()
                        .any(|run| run.look.bold && run.text.contains(bold)),
                    "{cols}: {bold}\n{shown}"
                );
            }
        }
        assert!(text(&mut live).contains("Keep `my` draft"));
    }
}

// [sessions.chapters] [screen.widths]
#[test]
fn markdown_in_history_activity_and_the_summary_leaves_prompts_and_commands_alone() {
    use vapor_proto::home::Chapter;
    for cols in [40, 60, 80] {
        let mut s = pinned(true, cols);
        s.home.recent.clear();
        s.home
            .sessions
            .iter_mut()
            .find(|s| s.id == "s0")
            .unwrap()
            .summary = "**Shipped** `v2`".into();
        s.home.chapters = vec![Chapter {
            session: "s0".into(),
            number: 1,
            title: "Release".into(),
            summary: "All **tests** passed".into(),
            at: sample::NOW,
        }];
        s.home.version += 1;
        s.resize(cols, 42);
        let latest = text(&mut s);
        assert!(latest.contains("Shipped v2"), "{cols}\n{latest}");
        let literal = "echo '**literal**' `pwd`";
        let mut notes = vec![];
        for (kind, words) in [
            (MomentKind::Asked, "Keep `my question`"),
            (MomentKind::Ran, literal),
            (MomentKind::ReasoningSummary, "**Weighing** `a`"),
            (MomentKind::Update, "Read [the guide](https://example.org)"),
            (MomentKind::Said, "**Solved** in `test.rs`"),
        ] {
            notes.push(
                serde_json::from_value(serde_json::json!({
                    "kind":kind,"text":words, "at":sample::NOW
                }))
                .unwrap(),
            );
        }
        s.home.recent.push(Recent {
            session: "s0".into(),
            seq: 214,
            more: false,
            superseded: false,
            moments: notes,
        });
        for (page, words) in [
            (
                "History",
                &[
                    "Shipped v2",
                    "All tests passed",
                    "Solved in test.rs",
                    "Keep `my question`",
                ][..],
            ),
            ("Activity", &["Weighing a", "Read the guide", literal][..]),
            ("Latest", &["Solved in test.rs", "Keep `my question`"][..]),
        ] {
            let ms = s.ms + 1000;
            press(&mut s, Code::Tab, ms);
            let shown = text(&mut s);
            for word in words {
                assert!(shown.contains(word), "{cols} {page} {word}\n{shown}");
            }
            assert!(!shown.contains("https://"), "{cols} {page}\n{shown}");
        }
    }
}

// [sessions.open] [screen.widths] [screen.tap]
#[test]
fn archive_from_detail_closes_only_the_selected_session_without_opening_rex() {
    for cols in [30, 40, 60, 80, 92, 120, 219, 240] {
        let mut screen = opened(sample::busy(), true, cols, 26);
        screen.frame();
        screen.read_session("s5".into());
        assert!(tap_words(screen.frame(), "Archive").is_none());
        offer(&mut screen, offered("s5", true), 100);
        let shown = text(&mut screen);
        let tap = tap_words(screen.frame(), "Archive").unwrap_or_else(|| panic!("{cols}\n{shown}"));
        assert!(
            shown.contains("Back") && shown.contains("Rex"),
            "{cols}\n{shown}"
        );
        screen.effects();
        screen.input(tap, 1000);
        let effects = screen.effects();
        let [Effect::Ask(number, HomeRequest::ArchivePane { session, seen })] = &effects[..] else {
            panic!("{cols}: {effects:?}\n{shown}");
        };
        assert_eq!((session.as_str(), *seen), ("s5", 5));
        screen.daemon(FromDaemon::Reply(*number, HomeReply::Done), 1200);
        assert_eq!(screen.reading_session(), None);
    }
}

fn archive_key(screen: &mut Screen, ms: u64) -> Option<(u64, u64)> {
    control(screen, 'a', ms).into_iter().find_map(|e| match e {
        Effect::Ask(n, HomeRequest::ArchivePane { seen, .. }) => Some((n, seen)),
        _ => None,
    })
}

// [sessions.open] [screen.guard]
#[test]
fn archive_from_detail_waits_for_a_visible_pane_and_for_confirmation() {
    let mut home = sample::busy();
    let mut screen = opened(home.clone(), true, 60, 26);
    screen.frame();
    screen.read_session("s5".into());
    screen.frame();
    offer(&mut screen, offered("s5", true), 100);
    assert!(text(&mut screen).contains("Ctrl+A Archive"));
    let old_tap = tap_words(screen.frame(), "Archive").unwrap();
    let changed = home.sessions.iter_mut().find(|s| s.id == "s5").unwrap();
    changed.archive_revision = Some(123);
    screen.daemon(
        FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
            version: screen.home.version + 1,
            sessions: vec![changed.clone()],
            ..HomeChange::default()
        }))),
        1000,
    );
    screen.frame();
    screen.effects();
    screen.input(old_tap, 1001);
    assert!(
        !screen
            .effects()
            .iter()
            .any(|e| matches!(e, Effect::Ask(_, HomeRequest::ArchivePane { .. })))
    );
    assert_eq!(archive_key(&mut screen, 1100), None);
    let (number, seen) = archive_key(&mut screen, 1500).unwrap();
    assert_eq!(seen, 123);
    assert!(text(&mut screen).contains("Archiving"));
    assert_eq!(archive_key(&mut screen, 2100), None);
    screen.daemon(
        FromDaemon::Offline {
            words: "Reconnecting".into(),
            stuck: true,
        },
        2150,
    );
    screen.frame();
    screen.daemon(
        FromDaemon::Reply(
            number,
            HomeReply::Refused {
                why: Refusal::Rex,
                say: "Rex couldn’t verify the pane belongs to this session. Check Rex.".into(),
            },
        ),
        2200,
    );
    screen.daemon(all(home.clone()), 2300);
    assert_eq!(screen.reading_session(), Some("s5"));
    assert!(text(&mut screen).contains("Check Rex"));
    assert!(tap_words(screen.frame(), "Archive").is_none());
    screen.settle(2301);
    assert!(
        !screen
            .effects
            .iter()
            .any(|e| matches!(e, Effect::Ask(_, HomeRequest::ArchivePane { .. })))
    );
    offer(&mut screen, offered("s5", true), 2350);
    let (retry, _) = archive_key(&mut screen, 2800).unwrap();
    home.sessions.retain(|s| s.id != "s5");
    screen.daemon(all(home), 3000);
    screen.daemon(FromDaemon::Reply(retry, HomeReply::Done), 3100);
    assert_eq!(screen.reading_session(), None);
}

// [sessions.open] [screen.guard]
#[test]
fn archive_from_detail_protects_drafts_and_leaves_another_reader_alone() {
    let mut screen = pinned(true, 40);
    assert!(tap_words(screen.frame(), "Archive").is_some());
    press(&mut screen, Code::Char('d'), 1000);
    assert_eq!(archive_key(&mut screen, 1600), None);
    assert!(tap_words(screen.frame(), "Archive").is_none());
    // With text, Ctrl+A moved the cursor before the first character.
    press(&mut screen, Code::Backspace, 1620);
    assert!(screen.replies.editing());
    press(&mut screen, Code::End, 1650);
    press(&mut screen, Code::Backspace, 1700);
    let (number, _) = archive_key(&mut screen, 2200).unwrap();
    press(&mut screen, Code::Esc, 2300);
    screen.read_session("s5".into());
    screen.input(Input::Paste("Draft for the next session".into()), 2400);
    screen.daemon(FromDaemon::Reply(number, HomeReply::Done), 2500);
    assert_eq!(screen.reading_session(), Some("s5"));
    assert!(text(&mut screen).contains("Draft for the next session"));
}

// [sessions.open] [screen.guard]
#[test]
fn archive_from_detail_preserves_text_typed_before_the_close_receipt() {
    let mut screen = pinned(true, 120);
    let (number, _) = archive_key(&mut screen, 1000).unwrap();
    screen.input(Input::Paste("Keep these words".into()), 1200);
    assert!(actions(press(&mut screen, Code::Enter, 1800)).is_empty());
    screen.daemon(all(Home::empty()), 2200);
    screen.daemon(FromDaemon::Reply(number, HomeReply::Done), 2300);
    assert!(text(&mut screen).contains("Keep these words"));
}

// [sessions.open] [screen.guard]
#[test]
fn archive_from_detail_rejects_busy_or_disconnected_sessions() {
    use vapor_proto::home::TurnEnd;
    let mut screen = pinned(true, 80);
    screen.settle(2200);
    offer(&mut screen, offered("s0", false), 2250);
    assert!(tap_words(screen.frame(), "Archive").is_none());
    assert_eq!(archive_key(&mut screen, 2800), None);
    let mut screen = pinned(true, 80);
    screen.daemon(
        FromDaemon::Offline {
            words: "Reconnecting".into(),
            stuck: true,
        },
        1000,
    );
    assert!(tap_words(screen.frame(), "Archive").is_none());
    assert_eq!(archive_key(&mut screen, 1600), None);
    let mut home = sample::busy();
    home.needs.clear();
    for (step, (state, end, revision)) in [
        (SessionState::Done, None, None),
        (SessionState::Done, Some(TurnEnd::Input), Some(7)),
        (SessionState::Done, Some(TurnEnd::Landing), Some(7)),
        (SessionState::Working, None, Some(7)),
        (SessionState::NeedsYou, None, Some(7)),
    ]
    .into_iter()
    .enumerate()
    {
        let row = home.sessions.iter_mut().find(|s| s.id == "s0").unwrap();
        row.state = state;
        row.turn_end = end;
        row.archive_revision = revision;
        let ms = 2000 + step as u64 * 1000;
        screen.daemon(all(home.clone()), ms);
        assert!(tap_words(screen.frame(), "Archive").is_none());
        assert_eq!(archive_key(&mut screen, ms + 500), None);
    }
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

// [sessions.open] [screen.select]
#[test]
fn a_selection_in_a_reply_hides_no_warning() {
    for idle in [true, false] {
        for cols in [40, 80, 120] {
            for copies in [false, true] {
                let mut screen = pinned(idle, cols);
                let screen = &mut screen;
                screen.input(Input::Paste("Check the fixture".into()), 1_100);
                press(screen, Code::All, 1_500);
                if copies {
                    control(screen, 'c', 1_600);
                }
                let warns = |screen: &mut Screen, words: &str| {
                    let shown = text(screen);
                    assert!(shown.contains(words), "{cols}, {copies}\n{shown}");
                };
                warns(screen, if copies { "Copied" } else { "17 letters" });
                // The next look at the session finds another turn.
                screen.shown(1_600);
                screen.effects();
                screen.settle(2_200);
                let mut next = offered("s0", idle);
                next.prompt_revision += 1;
                offer(screen, next, 2_300);
                warns(screen, "Turn changed");
                let offline = FromDaemon::Offline {
                    words: "Reconnecting".into(),
                    stuck: true,
                };
                screen.daemon(offline, 3_100);
                screen.settle(3_800);
                warns(screen, "Offline.");
            }
        }
    }
}

// [sessions.open]
#[test]
fn session_detail_changes_and_invalid_text_cannot_send_or_start_work() {
    for bad in ["@team", "/exit", "one\ntwo", &"界".repeat(170)] {
        let mut screen = pinned(true, 80);
        screen.input(Input::Paste(bad.into()), 1100);
        // A draft reports only its session ID. Enter must produce no request.
        screen.frame();
        screen.settle(1300);
        assert!(screen.effects().iter().all(|e| matches!(e,
            Effect::Ask(_, HomeRequest::Look { drafts, detail: true, .. }) if drafts == &["s0"]
        )));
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
        superseded: false,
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
    screen.input(
        Input::Wheel {
            by: 1000,
            col: 4,
            row: 0,
        },
        1300,
    );
    for (cols, rows) in [(30, 20), (40, 23), (60, 24), (80, 24), (120, 40), (240, 48)] {
        screen.resize(cols, rows);
        let col = Columns::of(cols).conversation().left + 4;
        screen.input(
            Input::Wheel {
                by: 1000,
                col,
                row: 0,
            },
            1600,
        );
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
    assert!(tap_words(screen.frame(), "Archive").is_none());
    assert_eq!(archive_key(&mut screen, 1600), None);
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

// [sessions.live] [sessions.open] A digest often arrives after the answer.
#[test]
fn latest_starts_with_the_summary_even_when_the_answer_arrived_first() {
    for cols in [40, 60, 80, 120, 219] {
        let mut home = sample::busy();
        home.sessions.truncate(1);
        home.needs.clear();
        home.live.clear();
        let s = &mut home.sessions[0];
        s.state = SessionState::Done;
        s.summary.clear();
        home.chapters = vec![vapor_proto::home::Chapter {
            session: s.id.clone(),
            number: 1,
            title: "Check retries".into(),
            summary: "Retries pass on Linux.".into(),
            at: sample::NOW,
        }];
        home.recent = vec![serde_json::from_value(serde_json::json!({
            "session":"s0", "seq":10,
            "moments":[
                {"kind":"asked","at":sample::NOW,"text":"Check retries."},
                {"kind":"said","at":sample::NOW,"text":"Full answer.\n\nDetailed evidence follows."}
            ]
        })).unwrap()];
        let mut screen = opened(home, true, cols, 24);
        screen.frame();
        screen.read_session("s0".into());
        assert!(text(&mut screen).contains("Full answer."));
        let mut session = screen.home.sessions[0].clone();
        session.summary = "**Retries pass** on Linux.".into();
        screen.daemon(
            FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
                version: screen.home.version + 1,
                sessions: vec![session],
                ..HomeChange::default()
            }))),
            1400,
        );
        let shown = text(&mut screen);
        let result = shown
            .find("Retries pass on Linux.")
            .expect("the late summary");
        assert!(
            result < shown.find("Full answer.").unwrap(),
            "{cols}\n{shown}"
        );
        assert!(
            shown.contains("Detailed evidence follows."),
            "{cols}\n{shown}"
        );
        press(&mut screen, Code::Tab, 1800);
        // The grid can remain visible next to the reader at wide sizes.
        let history: String = screen
            .frame()
            .rows
            .iter()
            .filter(|r| r.which == Which::Sessions && r.key == "content")
            .flat_map(|r| &r.spots)
            .filter_map(|spot| match &spot.what {
                What::Words(words, _) => Some(words.as_str()),
                _ => None,
            })
            .collect();
        assert!(history.contains("Check retries"), "{history}");
        assert_eq!(
            history.matches("Retries pass on Linux.").count(),
            1,
            "{history}"
        );
    }
}

// [sessions.open] [screen.tap] [queue.answer-once]
#[test]
fn a_pending_session_has_a_review_action_beside_the_question() {
    for cols in [40, 60, 80, 120, 219] {
        let mut home = sample::busy();
        home.needs[0].text = "Promote this build?".into();
        let id = home.needs[0].session.clone().unwrap();
        let need = queue::key(&home.needs[0]);
        let mut screen = opened(home, true, cols, 24);
        screen.frame();
        screen.read_session(id);
        let shown = text(&mut screen);
        let (col, row) = screen.frame().rows.iter()
            .filter(|row| row.y < 8 && row.which == Which::Sessions)
            .find_map(|row| {
                row.spots.iter().find_map(|spot| {
                    matches!(&spot.what, What::Words(words, _) if words.as_str().contains("Review request"))
                        .then_some((spot.x, row.y))
                })
            })
            .unwrap_or_else(|| panic!("{cols}\n{shown}"));
        assert!(
            shown
                .lines()
                .nth(usize::from(row))
                .unwrap()
                .contains("PERMISSION"),
            "{shown}"
        );
        screen.effects();
        screen.input(Input::Tap { col, row }, 2000);
        assert!(answered(&screen.effects()).is_empty());
        assert_eq!(screen.focus, Which::Queue);
        let frame = screen.frame();
        assert!(frame.rows[frame.target().unwrap()].key.starts_with(&need));
    }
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

// [queue.changed] [sessions.open] Reading a notification must never turn
// into composing a reply, even when the session starts taking input again.
#[test]
fn notification_context_keeps_the_session_draft_out_of_the_request_reader() {
    for (idle, finished) in [(true, false), (false, false), (true, true)] {
        let mut home = sample::busy();
        let id = "s2";
        let session = home.sessions.iter_mut().find(|s| s.id == id).unwrap();
        session.client = Client::Codex;
        session.state = SessionState::NeedsYou;
        let need = home
            .needs
            .iter()
            .find(|n| n.session.as_deref() == Some(id))
            .unwrap();
        let version = queue::version(need);
        let mut screen = opened(home.clone(), true, 60, 22);
        screen.frame();
        screen.read_session(id.into());
        screen.input(Input::Paste("Keep this draft".into()), 1_000);
        press(&mut screen, Code::Esc, 2_000);
        screen.read_from(id.into(), Some(version));
        let reading = text(&mut screen);
        screen.input(Input::Paste("unrelated paste".into()), 3_000);
        press(&mut screen, Code::Char('x'), 3_100);

        home.needs.clear();
        home.version += 1;
        let session = home.sessions.iter_mut().find(|s| s.id == id).unwrap();
        session.state = if idle {
            SessionState::Done
        } else {
            SessionState::Working
        };
        let pane = session.place.clone();
        if finished {
            session.place = Place::Nowhere;
        }
        screen.daemon(all(home.clone()), 5_000);
        screen.settle(6_000);
        for (n, action) in actions(screen.effects()) {
            assert!(matches!(action, SessionInput::Read { .. }));
            screen.daemon(
                FromDaemon::Reply(
                    n,
                    HomeReply::Input {
                        offer: Box::new(offered(id, idle)),
                    },
                ),
                6_500,
            );
        }
        let ended = text(&mut screen);
        assert!(ended.contains("This request changed or ended."), "{ended}");
        assert!(!ended.contains("Archive"), "{ended}");
        assert!(actions(press(&mut screen, Code::Enter, 8_000)).is_empty());
        assert!(actions(control(&mut screen, 's', 9_000)).is_empty());
        assert!(
            reading.contains("Review request") && !reading.contains("Keep this draft"),
            "{reading}"
        );
        assert!(
            !ended.contains("↵ Send") && !ended.contains("↵ Queue"),
            "{ended}"
        );
        press(&mut screen, Code::Esc, 10_000);
        if finished {
            home.version += 1;
            home.sessions.iter_mut().find(|s| s.id == id).unwrap().place = pane;
            screen.daemon(all(home), 11_000);
        }
        screen.read_session(id.into());
        let draft = text(&mut screen);
        assert!(
            draft.contains("Keep this draft") && !draft.contains("unrelated paste"),
            "{draft}"
        );
    }
}

// [sessions.open] [queue.changed] An idle session can be archived from its
// own detail. Its ended request cannot inherit that control or shortcut.
#[test]
fn notification_context_cannot_archive_the_idle_session() {
    for cols in [40, 80, 120, 219] {
        let mut screen = pinned(true, cols);
        let tap = tap_words(screen.frame(), "Archive").unwrap();
        press(&mut screen, Code::Esc, 1_000);
        screen.read_from("s0".into(), Some(("expired".into(), "1".into())));
        screen.settle(2_000);
        assert!(tap_words(screen.frame(), "Archive").is_none());
        screen.input(tap, 3_000);
        let effects = screen.effects();
        assert!(!effects.iter().any(|e| matches!(
            e,
            Effect::Ask(
                _,
                HomeRequest::ArchivePane { .. } | HomeRequest::Input { .. }
            )
        )));
        assert_eq!(archive_key(&mut screen, 4_000), None);
        assert_eq!(screen.reading_session(), Some("s0"));
    }
}

// [sessions.open] Reading a new request doesn't cancel or repeat a delivery
// that the person already submitted from the session.
#[test]
fn notification_context_keeps_checking_a_pending_reply() {
    let mut screen = pinned(true, 60);
    screen.input(Input::Paste("First draft".into()), 1_000);
    let sent = actions(press(&mut screen, Code::Enter, 2_000));
    let [(_, SessionInput::Send { input })] = &sent[..] else {
        panic!("{sent:?}")
    };
    press(&mut screen, Code::Esc, 3_000);
    screen.read_from("s0".into(), Some(("old request".into(), "1".into())));
    screen.frame();
    let checks = actions(screen.effects());
    let [(n, SessionInput::Check { key, cancel: false })] = &checks[..] else {
        panic!("{checks:?}")
    };
    assert_eq!(key.request_id, input.request_id);
    receipt(&mut screen, *n, &key.request_id, Phase::Submitted, 4_000);
    screen.settle(5_000);
    assert!(actions(screen.effects()).is_empty());
    press(&mut screen, Code::Esc, 6_000);
    screen.read_session("s0".into());
    let shown = text(&mut screen);
    assert!(
        shown.contains("Submitted") && !shown.contains("First draft"),
        "{shown}"
    );
}

// [screen.guard] A close and Enter can arrive together before the reply is visible.
#[test]
fn leaving_a_link_needs_a_fresh_enter_after_the_restored_reply_is_visible() {
    let mut screen = pinned(true, 40);
    screen.home.recent.clone_from(
        &finished_with(40, "[Report](https://example.org)")
            .home
            .recent,
    );
    screen.input(Input::Paste("keep this".into()), 1_000);
    control(&mut screen, 'p', 2_000);
    assert!(screen.links.is_some());
    screen.frame();
    screen.input(Input::Key(Key::plain(Code::Esc)), 3_000);
    assert!(screen.links.is_none());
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
    screen.input(Input::Key(Key::plain(Code::Enter)), 3_000);
    assert_eq!(sends(screen.effects()), 0);
    assert!(text(&mut screen).contains("keep this"));
    assert_eq!(sends(press(&mut screen, Code::Enter, 3_000 + HOLD - 1)), 0);
    assert_eq!(sends(press(&mut screen, Code::Enter, 4_000)), 1);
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

// [sessions.open] [screen.fast] An explicit open skips the pause for hovering
// and the pause for moving rows. Simulate a feed that answers in one millisecond.
#[test]
fn session_column_shows_the_first_answer_on_arrival() {
    let mut home = sample::busy();
    home.needs.clear();
    home.sessions.truncate(2);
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
                superseded: false,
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
        superseded: false,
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

pub(super) fn finished_screen(cols: u16) -> Screen {
    let more = "More detail\n".repeat(600);
    finished_with(cols, &format!("First sentence\n{more}Last sentence"))
}

/// A finished session, open at its answer.
pub(super) fn finished_with(cols: u16, answer: &str) -> Screen {
    let mut home = sample::busy();
    home.needs.clear();
    home.sessions.truncate(1);
    home.sessions[0].state = SessionState::Done;
    home.sessions[0].place = Place::Nowhere;
    home.sessions[0].summary = "Short preview".into();
    home.recent.clear();
    home.recently_closed = 0;
    let mut screen = opened(home, true, cols, 39);
    screen.input(Input::Paste("Keep this draft".into()), 500);
    let tap = session_tap(&mut screen, "s0");
    screen.input(tap, 1000);
    let first = text(&mut screen);
    assert!(
        first.contains("FINAL ANSWER") && !first.contains("Reply to this session"),
        "{cols}\n{first}"
    );
    let effects = screen.effects();
    assert!(effects.iter().any(|e| matches!(e, Effect::Ask(_, HomeRequest::Look { sessions, detail: true, .. }) if sessions.first().is_some_and(|s| s == "s0"))));
    assert!(actions(effects).is_empty());
    let answer = Recent {
        session: "s0".into(),
        seq: 91,
        more: false,
        superseded: false,
        moments: vec![
            serde_json::from_value(serde_json::json!({
                "kind":MomentKind::Said,"text":answer, "at":sample::NOW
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
        1500,
    );
    screen.frame();
    screen
}

// [sessions.open] [screen.widths]
#[test]
fn finished_readers_show_the_distinct_summary_only_with_the_verified_answer() {
    for cols in [40, 60, 80, 120] {
        let mut s = finished_with(cols, "All checks passed.\n\nBuild 17 ran on Linux.");
        let initial = text(&mut s);
        assert!(
            initial
                .find("Short preview")
                .is_some_and(|at| at < initial.find("All checks passed.").unwrap()),
            "{cols}\n{initial}"
        );
        let mut session = s.home.sessions[0].clone();
        session.summary = "**All checks passed.**".into();
        s.daemon(
            FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
                version: s.home.version + 1,
                sessions: vec![session],
                ..HomeChange::default()
            }))),
            2200,
        );
        let shown = text(&mut s);
        assert_eq!(shown.matches("All checks passed.").count(), 1, "{shown}");
        assert!(!shown.contains("Short preview"), "{shown}");
    }
}

// [sessions.open] [screen.widths]
#[test]
fn done_scrolls_through_the_whole_answer_without_a_composer() {
    for cols in [40, 60, 80, 120, 240] {
        let mut screen = finished_screen(cols);
        let first = text(&mut screen);
        assert!(
            first.contains("First sentence") && !first.contains("Last sentence"),
            "{cols}\n{first}"
        );
        assert!(
            first.contains("Archive") && first.contains("Ctrl+R"),
            "{cols}\n{first}"
        );
        for input in [
            Input::Paste("No reply".into()),
            Input::PasteStopped("Not sent".into()),
            Input::PasteEnd,
            Input::Key(Key::plain(Code::F2)),
            Input::Key(Key::plain(Code::Char('a'))),
            Input::Key(Key::plain(Code::Enter)),
        ] {
            screen.input(input, 2200);
        }
        assert!(!screen.is_busy());
        assert!(!screen.effects().iter().any(|e| matches!(
            e,
            Effect::Ask(
                _,
                HomeRequest::Open { .. }
                    | HomeRequest::ArchiveSession { .. }
                    | HomeRequest::Input { .. }
                    | HomeRequest::Start { .. }
            )
        )));
        let col = Columns::of(cols).conversation().left + 3;
        screen.input(
            Input::Wheel {
                by: 900,
                col,
                row: 0,
            },
            2300,
        );
        assert!(text(&mut screen).contains("Last sentence"));
        press(&mut screen, Code::Home, 2500);
        assert!(text(&mut screen).contains("First sentence"));
        screen.resize(60, 15);
        press(&mut screen, Code::End, 3000);
        assert!(text(&mut screen).contains("Last sentence"));
        assert!(
            matches!(&control(&mut screen, 'r', 3500)[..], [Effect::Ask(_, HomeRequest::Open { session, .. })] if session == "s0")
        );
        assert!(control(&mut screen, 'r', 4500).is_empty());
        press(&mut screen, Code::Esc, 5000);
        assert_eq!(draft(&screen), "Keep this draft");
    }
}

// [sessions.open] [screen.tap]
#[test]
fn archive_by_key_or_tap_names_the_displayed_revision_once() {
    for cols in [40, 60, 80, 120] {
        let mut screen = finished_screen(cols);
        let updated = screen.home.sessions[0].updated;
        let effects = if cols == 60 {
            control(&mut screen, 'a', 2500)
        } else {
            let frame = screen.frame();
            let at = frame
                .rows
                .iter()
                .find_map(|r| {
                    (r.margins.left..r.margins.left + r.margins.width)
                        .find(|&col| {
                            targets::hit(frame, col, r.y).is_some_and(|hit| hit.tap.0 == "archive")
                        })
                        .map(|col| Input::Tap { col, row: r.y })
                })
                .unwrap();
            screen.effects();
            screen.input(at, 2500);
            screen.frame();
            screen.effects()
        };
        let [
            Effect::Ask(
                number,
                HomeRequest::ArchiveSession {
                    session,
                    updated: seen,
                },
            ),
        ] = &effects[..]
        else {
            panic!("{cols}: {effects:?}");
        };
        assert_eq!((session.as_str(), *seen), ("s0", updated));
        assert!(control(&mut screen, 'a', 3000).is_empty());
        screen.daemon(FromDaemon::Reply(*number, HomeReply::Done), 3200);
        assert_eq!(screen.reading_session(), None);
        assert_eq!(draft(&screen), "Keep this draft");
    }
}

// [sessions.open] [screen.guard]
#[test]
fn changes_cannot_turn_the_answer_into_an_editor_or_act_on_a_new_revision() {
    let mut screen = finished_screen(60);
    let mut s = screen.home.sessions[0].clone();
    s.updated += 1;
    for state in [SessionState::Done, SessionState::Working] {
        s.state = state;
        if state == SessionState::Working {
            s.place = Place::Elsewhere;
        }
        let ms = screen.ms + 1000;
        screen.daemon(
            FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
                version: screen.home.version + 1,
                sessions: vec![s.clone()],
                ..HomeChange::default()
            }))),
            ms,
        );
        let shown = text(&mut screen);
        assert!(
            !shown.contains("First sentence")
                && !shown.contains("Reply")
                && !shown.contains("Archive"),
            "{shown}"
        );
        assert!(actions(screen.effects()).is_empty());
        for key in ['a', 'r', 's'] {
            assert!(control(&mut screen, key, ms + 500).is_empty());
        }
        assert!(press(&mut screen, Code::Enter, ms + 600).is_empty());
    }
}

// [sessions.open] [screen.fast] A second reader can archive as soon as this one edits.
#[test]
fn archive_from_detail_reports_draft_boundaries_without_waiting_for_a_hover() {
    let mut screen = pinned(true, 60);
    let drafts = |effects: Vec<Effect>| {
        effects.into_iter().find_map(|e| match e {
            Effect::Ask(
                _,
                HomeRequest::Look {
                    drafts,
                    detail: true,
                    ..
                },
            ) => Some(drafts),
            _ => None,
        })
    };
    let mut type_key = |key, ms| drafts(press(&mut screen, key, ms));
    assert_eq!(type_key(Code::Char('a'), 1000), Some(vec!["s0".into()]));
    assert_eq!(type_key(Code::Char('b'), 1200), None);
    assert_eq!(type_key(Code::Backspace, 1400), None);
    assert_eq!(type_key(Code::Backspace, 1600), Some(Vec::new()));
}

// [sessions.open] A draft still protects its session after leaving detail.
#[test]
fn an_unsent_reply_reports_only_the_id_across_navigation() {
    // Another reader may see Idle before this one has heard the turn ended.
    let mut screen = pinned(false, 60);
    screen.input(Input::Paste("Private draft".into()), 1000);
    screen.frame();
    screen.settle(1200);
    assert!(screen.effects().iter().any(|effect| matches!(effect,
        Effect::Ask(_, HomeRequest::Look { drafts, detail: true, .. })
            if drafts == &["s0"]
    )));
    screen.input(Input::Key(Key::plain(Code::Esc)), 1300);
    screen.frame();
    screen.settle(2000);
    assert!(screen.effects().iter().any(|effect| matches!(effect,
        Effect::Ask(_, HomeRequest::Look { drafts, detail: false, .. })
            if drafts == &["s0"]
    )));
}

// [sessions.open]
#[test]
fn an_idle_prompt_that_finishes_drops_the_offer_and_keeps_its_draft_local() {
    let mut screen = pinned(true, 60);
    screen.input(Input::Paste("My draft".into()), 1000);
    let mut s = screen.home.sessions[0].clone();
    s.place = Place::Nowhere;
    screen.daemon(
        FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
            version: screen.home.version + 1,
            sessions: vec![s],
            ..HomeChange::default()
        }))),
        2000,
    );
    let shown = text(&mut screen);
    assert!(
        shown.contains("FINAL ANSWER") && !shown.contains("My draft"),
        "{shown}"
    );
    screen.settle(4000);
    assert!(actions(screen.effects()).is_empty());
    assert!(actions(press(&mut screen, Code::Enter, 5000)).is_empty());
}

// [sessions.open]
#[test]
fn returning_to_a_missing_answer_offers_reopening_without_reusing_a_preview() {
    let mut screen = finished_screen(40);
    press(&mut screen, Code::Esc, 2200);
    screen.settle(3000);
    screen.read_session("s0".into());
    let shown = text(&mut screen);
    assert!(
        !shown.contains("First sentence") && !shown.contains("Short preview"),
        "{shown}"
    );
    screen.effects();
    let empty = Recent {
        session: "s0".into(),
        seq: 92,
        more: false,
        superseded: false,
        moments: Vec::new(),
    };
    screen.daemon(
        FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
            version: screen.home.version + 1,
            recent: vec![empty],
            ..HomeChange::default()
        }))),
        4000,
    );
    let shown = text(&mut screen);
    assert!(
        shown.contains("Final answer unavailable") && shown.contains("Ctrl+R"),
        "{shown}"
    );
    let effects = control(&mut screen, 'r', 5000);
    let [Effect::Ask(number, HomeRequest::Open { .. })] = &effects[..] else {
        panic!("{effects:?}");
    };
    screen.daemon(
        FromDaemon::Reply(
            *number,
            HomeReply::Refused {
                why: Refusal::Gone,
                say: "No saved conversation.".into(),
            },
        ),
        5300,
    );
    let shown = text(&mut screen);
    assert!(
        shown.contains("No saved conversation.") && shown.contains("Archive"),
        "{shown}"
    );
    assert_eq!(draft(&screen), "Keep this draft");
}

// [sessions.live] [screen.widths] The answer can be older than the outcome.
#[test]
fn a_result_arrives_above_the_same_answer_and_leaves_on_reset() {
    use vapor_proto::home::{Live, Now, PullState};
    for cols in [40, 60, 80, 120] {
        let mut home = sample::busy();
        home.sessions.truncate(1);
        home.sessions[0].state = SessionState::Done;
        home.sessions[0].turn_end = None;
        home.needs.clear();
        home.live.clear();
        home.recent = vec![Recent {
            session: "s0".into(),
            seq: 999,
            more: false,
            superseded: false,
            moments: vec![
                serde_json::from_value(serde_json::json!({
                    "kind": MomentKind::Said, "text": "Waiting for checks.", "at": sample::NOW
                }))
                .unwrap(),
            ],
        }];
        let mut screen = opened(home, true, cols, 39);
        let tap = session_tap(&mut screen, "s0");
        screen.input(tap, 1000);
        let initial = text(&mut screen);
        assert!(initial.contains("Waiting for checks."), "{cols}\n{initial}");
        for (ms, state, expected) in [
            (2_000, Some(PullState::Merged), "PR #7 merged"),
            (
                2_500,
                Some(PullState::ClosedUnmerged),
                "a/b#7 closed without merging",
            ),
            (3_000, None, ""),
        ] {
            let mut live: Vec<_> = state
                .into_iter()
                .map(|state| Live::Pull {
                    repo: (state == PullState::ClosedUnmerged).then(|| "a/b".into()),
                    number: 7,
                    state,
                    passed: 1,
                    checks: 1,
                })
                .collect();
            if state == Some(PullState::ClosedUnmerged) {
                live.push(Live::Pull {
                    repo: Some("c/d".into()),
                    number: 7,
                    state: PullState::Merged,
                    passed: 1,
                    checks: 2,
                });
            }
            screen.daemon(
                FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
                    version: screen.home.version + 1,
                    live: vec![Now {
                        id: "s0".into(),
                        live,
                    }],
                    ..HomeChange::default()
                }))),
                ms,
            );
            let shown = text(&mut screen);
            let answer = shown
                .find("Waiting for checks.")
                .unwrap_or_else(|| panic!("{cols}\n{shown}"));
            assert!(
                shown[..answer].contains(expected),
                "{cols} {state:?}\n{shown}"
            );
            assert_eq!(
                shown[..answer].contains("LANDING RESULT"),
                state.is_some(),
                "{cols}\n{shown}"
            );
            assert_eq!(
                shown[..answer].contains("c/d#7 merged. 1/2 checks passed."),
                state == Some(PullState::ClosedUnmerged),
                "{cols}\n{shown}"
            );
            if expected.is_empty() {
                assert!(!shown.contains("#7"), "{cols}\n{shown}");
            }
        }
    }
}

// [sessions.live] [screen.widths]
#[test]
fn landing_shows_holds_and_merges_until_a_request_needs_input() {
    use vapor_proto::home::{Live, Now, PullState, TurnEnd};
    for cols in [40, 60, 80, 120] {
        let mut home = sample::busy();
        home.sessions.truncate(1);
        home.needs.clear();
        home.live.clear();
        home.recently_closed = 0;
        let s = &mut home.sessions[0];
        s.title = "Publish".into();
        s.state = SessionState::Done;
        s.turn_end = Some(TurnEnd::Landing);
        s.summary = "demo/app#7 held · demo/app#8 merging".into();
        home.live.push(Now {
            id: s.id.clone(),
            live: vec![
                Live::Pull {
                    repo: None,
                    number: 8,
                    state: PullState::Ready,
                    passed: 1,
                    checks: 1,
                },
                Live::Pull {
                    repo: Some("demo/lib".into()),
                    number: 7,
                    state: PullState::ClosedUnmerged,
                    passed: 1,
                    checks: 1,
                },
            ],
        });
        let mut screen = opened(home, true, cols, 39);
        let shown = text(&mut screen);
        assert!(
            shown.contains("Landing") && shown.contains("1 landing"),
            "{cols}\n{shown}"
        );
        let tap = session_tap(&mut screen, "s0");
        screen.input(tap, 1000);
        let shown = text(&mut screen);
        assert!(
            shown.contains("#7 held")
                && shown.contains("#8 merging")
                && shown.contains("demo/lib#7 closed without merging"),
            "{cols}\n{shown}"
        );
        let mut session = screen.home.sessions[0].clone();
        session.turn_end = Some(TurnEnd::Input);
        screen.daemon(
            FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
                version: screen.home.version + 1,
                sessions: vec![session],
                ..HomeChange::default()
            }))),
            2000,
        );
        let shown = text(&mut screen);
        assert!(
            shown.contains("Waiting for your input")
                && !shown.contains("#7 held")
                && !shown.contains("closed without merging")
                && !shown.contains("Landing"),
            "{cols}\n{shown}"
        );
    }
}

// [sessions.open] [screen.widths] [screen.tap]
#[test]
fn session_column_keeps_the_list_and_switches_drafts_by_id() {
    for width in [40, 60, 80, 91, 92, 120, 176, 240] {
        let mut home = sample::busy();
        home.needs.clear();
        home.sessions.truncate(2);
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
            if width < 219 {
                assert!(
                    !screen
                        .frame()
                        .rows
                        .iter()
                        .any(|row| row.region == Region::Tiles)
                );
                press(&mut screen, Code::Esc, 1500);
            }
            let tap = session_tap(&mut screen, "s1");
            screen.input(tap, 2000);
            assert_eq!(screen.reading_session(), Some("s1"));
            assert!(!text(&mut screen).contains("First draft"));
            if width < 219 {
                press(&mut screen, Code::Esc, 2500);
            }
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

// [work.request] An outage never presents previous instructions as current.
#[test]
fn work_outage_preserves_the_draft_and_expires_on_recovery() {
    use vapor_proto::{home::WorkStatus, work::Subject};
    for width in [27, 80, 219] {
        let mut screen = pinned(true, width);
        screen.input(Input::Paste("Draft".into()), 10);
        for (i, ids) in [
            vec![],
            vec![
                (Subject::Session("s0".into()), 7),
                (Subject::Mission("s0".into()), 8),
            ],
        ]
        .into_iter()
        .enumerate()
        {
            let next = HomeChange {
                version: screen.home.version + 1,
                work_status: Some(WorkStatus::Unavailable(ids)),
                ..Default::default()
            };
            screen.daemon(
                FromDaemon::Event(HomeEvent::Change(Box::new(next))),
                100 + i as u64,
            );
            let shown = text(&mut screen);
            assert!(
                shown.contains("Work unavailable") && shown.contains("Draft"),
                "{width}: {shown}"
            );
            assert_eq!(shown.contains("Last seen · #7"), i == 1, "{shown}");
            assert!(!shown.contains("#8"));
            assert_eq!(
                screen.save(None).home.unwrap().work_status,
                WorkStatus::Current
            );
        }
        let next = HomeChange {
            version: screen.home.version + 1,
            work_status: Some(WorkStatus::Current),
            ..Default::default()
        };
        screen.daemon(FromDaemon::Event(HomeEvent::Change(Box::new(next))), 200);
        let shown = text(&mut screen);
        assert!(
            !shown.contains("Work unavailable") && !shown.contains("#7") && shown.contains("Draft")
        );
    }
}

// [work.request] A disconnected screen cannot link a draft to last-seen work.
#[test]
fn losing_the_feed_forgets_last_seen_work() {
    use vapor_proto::{home::WorkStatus, work::Subject};
    let with_work = || {
        let mut screen = pinned(true, 80);
        screen.input(Input::Paste("Draft".into()), 200);
        let next = HomeChange {
            version: screen.home.version + 1,
            work_status: Some(WorkStatus::Unavailable(vec![(
                Subject::Session("s0".into()),
                7,
            )])),
            ..Default::default()
        };
        screen.daemon(FromDaemon::Event(HomeEvent::Change(Box::new(next))), 1000);
        assert!(text(&mut screen).contains("Last seen · #7"));
        screen.effects();
        screen
    };
    let check = |screen: &mut Screen| {
        assert_eq!(screen.home.work_status, WorkStatus::Current);
        let shown = text(screen);
        assert!(shown.contains("Draft") && !shown.contains("#7"), "{shown}");
    };

    let mut screen = with_work();
    screen.daemon(
        FromDaemon::Offline {
            words: "Offline".into(),
            stuck: true,
        },
        2000,
    );
    check(&mut screen);

    let mut screen = with_work();
    let gap = HomeChange {
        version: screen.home.version + 2,
        ..Default::default()
    };
    screen.daemon(FromDaemon::Event(HomeEvent::Change(Box::new(gap))), 2000);
    check(&mut screen);

    // A full backlog interrupts the feed after the terminal drew its last frame.
    let mut screen = with_work();
    screen.missed_feed();
    assert_eq!(screen.wake_at(), Some(0));
    check(&mut screen);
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
        superseded: false,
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

// [sessions.open] No summary grant is needed to read the selected reply.
#[test]
fn opencode_latest_follows_a_finished_session_and_an_interrupted_turn() {
    for cols in [40, 60, 80, 120, 240] {
        let mut home = sample::busy();
        home.needs.clear();
        home.chapters.clear();
        home.recent.clear();
        let session = home.sessions.iter_mut().find(|s| s.id == "s0").unwrap();
        session.client = Client::OpenCode;
        session.state = SessionState::Done;
        session.summary.clear();
        let mut screen = opened(home, true, cols, 32);
        screen.frame();
        screen.read_session("s0".into());
        screen.frame();
        assert!(actions(screen.effects()).is_empty());
        let mut recent = Recent {
            session: "s0".into(),
            seq: 1,
            more: false,
            superseded: false,
            moments: Vec::new(),
        };
        for (ask, kind, reply) in [
            ("Test the fix", MomentKind::Said, "Two tests passed."),
            ("Repeat the run", MomentKind::Update, "Turn interrupted."),
        ] {
            for (kind, msg) in [(MomentKind::Asked, ask), (kind, reply)] {
                recent.moments.push(
                    serde_json::from_value(serde_json::json!({
                        "kind":kind,"text":msg,"at":sample::NOW
                    }))
                    .unwrap(),
                );
            }
            recent.seq += 1;
            screen.daemon(
                FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
                    version: screen.home.version + 1,
                    recent: vec![recent.clone()],
                    ..HomeChange::default()
                }))),
                1000 * recent.seq,
            );
            let shown = text(&mut screen);
            assert!(
                shown.contains(ask)
                    && shown.contains(reply)
                    && !shown.contains("No answer to show yet"),
                "{cols}\n{shown}"
            );
            if kind == MomentKind::Update {
                assert!(
                    shown.contains("PREVIOUS ANSWER") && shown.contains("Two tests passed."),
                    "{cols}\n{shown}"
                );
            }
            let ms = 1000 * recent.seq;
            press(&mut screen, Code::Tab, ms + 100);
            let history = text(&mut screen);
            assert!(
                history.contains("SUMMARY")
                    && history.contains(reply)
                    && history.contains("Test the fix"),
                "{cols}\n{history}"
            );
            press(&mut screen, Code::Tab, ms + 200);
            if kind == MomentKind::Update {
                assert!(text(&mut screen).contains(reply));
            }
            press(&mut screen, Code::Tab, ms + 300);
            let saved = screen.save(None).home.unwrap();
            assert!(saved.recent.is_empty());
            assert!(saved.session("s0").unwrap().summary.is_empty());
        }
    }
}

// [sessions.live] [screen.fast] A short card can borrow the final reply
// without opening the reader, requesting a draft, or writing it to disk.
#[test]
fn idle_sessions_borrow_missing_summaries_only_while_visible() {
    let mut home = sample::packed();
    home.missions.clear();
    home.sessions.truncate(4);
    for (i, session) in home.sessions.iter_mut().enumerate() {
        session.client = Client::Codex;
        session.summary.clear();
        session.state = if i == 2 {
            SessionState::Working
        } else {
            SessionState::Done
        };
    }
    home.sessions[1].summary = "Saved result.".into();
    home.sessions[3].cut_off = true;
    let mut screen = opened(home, true, 158, 40);
    screen.frame();
    screen.settle(1_000);
    let looks = screen
        .effects()
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Ask(
                _,
                HomeRequest::Look {
                    sessions,
                    detail: false,
                    ..
                },
            ) => Some(sessions),
            _ => None,
        });
    assert_eq!(looks.unwrap(), ["s0"]);
    let preview = serde_json::from_value(serde_json::json!({
        "session":"s0", "seq":1,
        "moments":[{"kind":"said","at":sample::NOW,"text":"**Build passed.**\n\nMore detail."}]
    }))
    .unwrap();
    screen.daemon(
        FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
            version: screen.home.version + 1,
            recent: vec![preview],
            ..HomeChange::default()
        }))),
        2_000,
    );
    let shown = text(&mut screen);
    assert!(
        shown.contains("Build passed.") && !shown.contains("More detail."),
        "{shown}"
    );
    // A filtered next request changes no visible words. Move the old answer
    // to history without offering it as a summary of that next turn.
    let mut stale = serde_json::to_value(screen.home.recent("s0").unwrap()).unwrap();
    stale["superseded"] = true.into();
    stale["seq"] = 2.into();
    screen.daemon(
        FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
            version: screen.home.version + 1,
            recent: vec![serde_json::from_value(stale).unwrap()],
            ..HomeChange::default()
        }))),
        3_000,
    );
    assert!(!text(&mut screen).contains("Build passed."));
    let latest = crate::tiles::Latest::new(&screen.home.sessions[0], &screen.home);
    assert!(latest.previous && latest.answer.is_some());
    let saved = screen.save(None).home.unwrap();
    assert!(saved.recent.is_empty());
    assert!(saved.sessions[0].summary.is_empty());
}

// [sessions.live] A visible row needs the latest turn even before it is opened.
#[test]
fn opencode_done_rows_request_a_preview_for_the_local_summary() {
    for cols in [40, 60, 80] {
        let mut home = sample::busy();
        home.needs.clear();
        home.chapters.clear();
        home.recent.clear();
        home.sessions.truncate(1);
        let session = &mut home.sessions[0];
        session.client = Client::OpenCode;
        session.state = SessionState::Done;
        session.summary.clear();
        let mut screen = opened(home, true, cols, 40);
        screen.frame();
        screen.settle(1_000);
        assert!(
            screen.effects().iter().any(|effect| matches!(
                effect, Effect::Ask(_, HomeRequest::Look { sessions, detail: false, .. })
                    if sessions == &["s0"]
            )),
            "{cols}\n{}",
            text(&mut screen)
        );
        let preview = serde_json::from_value(serde_json::json!({
            "session":"s0", "seq":1,
            "moments":[{"kind":"said","at":sample::NOW,"text":"**Build passed.**\n\nDetails below."}]
        })).unwrap();
        screen.daemon(
            FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
                version: screen.home.version + 1,
                recent: vec![preview],
                ..HomeChange::default()
            }))),
            2_000,
        );
        let shown = text(&mut screen);
        assert!(
            shown.contains("Build passed.") && !shown.contains("Details below."),
            "{cols}\n{shown}"
        );
    }
}

// [sessions.live] Closed results arrive separately from the live sessions.
#[test]
fn opencode_closed_rows_request_a_preview_without_reopening() {
    let mut home = sample::quiet();
    home.recently_closed = 1;
    let mut session = sample::busy().sessions.remove(0);
    session.client = Client::OpenCode;
    session.state = SessionState::Closed;
    session.summary.clear();
    let mut screen = opened(home, true, 60, 32);
    screen.frame();
    screen.move_to(Which::Sessions);
    screen.stale = true;
    screen.frame();
    let request = press(&mut screen, Code::Enter, 1000)
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Ask(n, HomeRequest::FindClosed { .. }) => Some(n),
            _ => None,
        })
        .unwrap();
    let found = HomeReply::Found {
        sessions: vec![session],
        chapters: Vec::new(),
    };
    screen.daemon(FromDaemon::Reply(request, found), 1500);
    screen.frame();
    screen.settle(2000);
    let effects = screen.effects();
    assert!(
        effects.iter().any(|effect| matches!(
            effect, Effect::Ask(_, HomeRequest::Look { sessions, detail: false, .. })
                if sessions == &["s0"]
        )),
        "{}",
        text(&mut screen)
    );
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Ask(_, HomeRequest::Open { .. })))
    );
}
