// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] Every exchange can be read even while an answer is due.

use super::*;
use vapor_proto::home::replies::{Action, Item, Key as Reference, Page};

fn action(effects: Vec<Effect>) -> (u64, Action) {
    let actions: Vec<_> = effects
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::Ask(n, HomeRequest::Replies { action }) => Some((n, action)),
            Effect::Ask(_, HomeRequest::Look { .. }) => None,
            Effect::Ask(_, other) => panic!("unexpected write {other:?}"),
            _ => None,
        })
        .collect();
    assert_eq!(actions.len(), 1, "{actions:?}");
    actions.into_iter().next().unwrap()
}

fn answer(id: &str, summary: &str) -> Item {
    Item {
        key: Reference {
            session: "s0".into(),
            id: id.into(),
        },
        at: sample::NOW,
        project: "api".into(),
        title: "Health checks".into(),
        prompt: "Inspect the result".into(),
        answer: summary.into(),
        read: false,
        revision: 0,
    }
}

fn page() -> Page {
    Page {
        rows: vec![answer("b", "Quota passed"), answer("a", "Retries failed")],
        ..Page::default()
    }
}

fn load(screen: &mut Screen, n: u64, page: Page, ms: u64) {
    screen.daemon(
        FromDaemon::Reply(
            n,
            HomeReply::Replies {
                page: Box::new(page),
            },
        ),
        ms,
    );
    screen.frame();
}

#[test]
fn both_replies_survive_a_question_in_one_session() {
    for cols in [40, 60, 80, 120, 218, 219, 240] {
        let mut s = opened(sample::busy(), true, cols, 30);
        let home = text(&mut s);
        assert!(home.contains("Replies"), "{cols} {home}");
        let (n, list) = action(press(&mut s, Code::F6, 1_000));
        assert_eq!(list, Action::List { after: None });
        load(&mut s, n, page(), 1_100);
        let shown = text(&mut s);
        for expected in ["Quota passed", "Retries failed", "Needs you"] {
            assert!(shown.contains(expected), "{cols} {shown}");
        }
        assert!(s.effects().is_empty());
        press(&mut s, Code::Down, 2_000);
        let (n, open) = action(press(&mut s, Code::Enter, 3_000));
        let mut item = page().rows.remove(1);
        assert_eq!(
            open,
            Action::Open {
                key: item.key.clone()
            }
        );
        item.answer.push_str(". Restart the worker.");
        let key = item.key.clone();
        s.daemon(
            FromDaemon::Reply(
                n,
                HomeReply::Reply {
                    item: Box::new(item),
                },
            ),
            3_100,
        );
        let shown = text(&mut s);
        assert!(
            shown.contains("Restart the worker") && shown.contains("Inspect the result"),
            "{shown}"
        );
        let (n, mark) = action(s.effects());
        assert_eq!(
            mark,
            Action::Mark {
                key,
                revision: 0,
                read: true
            }
        );
        s.daemon(
            FromDaemon::Reply(
                n,
                HomeReply::Marked {
                    revision: 1,
                    read: true,
                },
            ),
            3_200,
        );
        assert!(press(&mut s, Code::Esc, 4_000).is_empty());
        assert!(text(&mut s).contains("1 unread"));
        press(&mut s, Code::Esc, 5_000);
        assert_eq!(text(&mut s), home);
    }
}

fn no_write(effects: Vec<Effect>) {
    for effect in effects {
        match effect {
            Effect::Ask(_, HomeRequest::Look { .. }) => (),
            Effect::Ask(_, request) => panic!("unexpected request {request:?}"),
            Effect::End(_) => panic!("unexpected close"),
            _ => (),
        }
    }
}

fn listed(cols: u16, rows: u16) -> Screen {
    let mut screen = opened(sample::busy(), true, cols, rows);
    screen.frame();
    let (n, _) = action(press(&mut screen, Code::F6, 1_000));
    load(&mut screen, n, page(), 1_100);
    screen
}

// [screen.rows] [sessions.open] Only the active list owns the mark. Even a
// single row keeps Back reachable without a reply to select.
pub(super) fn check_focus(
    inbox: &sessions::replies::Inbox,
    frame: &Frame,
    rows: u16,
) -> proptest::test_runner::TestCaseResult {
    prop_assert!(
        frame
            .rows
            .iter()
            .all(|r| r.which == Which::Sessions && r.cursor.is_none())
    );
    let target = |row: &Row| targets::hit(frame, row.start, row.y).map(|hit| hit.tap);
    if rows > 0 && frame.cols >= 4 {
        let back = Some(Tap("inbox.back".into()));
        prop_assert_eq!(frame.rows.first().and_then(target), back.clone());
        if rows >= 2 && frame.cols >= 8 {
            let last = frame.rows.last().unwrap();
            prop_assert_eq!(target(last), back);
            prop_assert!(
                last.spots
                    .iter()
                    .any(|s| matches!(&s.what, What::Words(w, _) if w.as_str().starts_with("Esc")))
            );
        }
    }
    let selected = inbox.room > 0 && inbox.detail.is_none() && inbox.current().is_some();
    prop_assert_eq!(frame.main().is_some(), selected);
    if let Some(at) = frame.main() {
        prop_assert_eq!(
            target(&frame.rows[at]),
            Some(Tap(format!("inbox.row/{}", inbox.selected)))
        );
    }
    Ok(())
}

#[test]
fn a_selected_reply_and_back_stay_reachable_across_resizes() {
    for (cols, rows) in [(80, 24), (20, 8), (8, 3), (4, 1), (1, 1), (0, 0)] {
        let mut s = listed(80, 24);
        no_write(press(&mut s, Code::Down, 2_000));
        s.resize(cols, rows);
        let frame = s.frame().clone();
        check_focus(s.inbox.as_ref().unwrap(), &frame, rows).unwrap();
        no_write(press(&mut s, Code::Esc, 3_000));
        assert!(s.inbox.is_none());
        s.resize(80, 24);
        let home = s.frame();
        assert_eq!(
            home.main().map(|at| home.rows[at].which),
            Some(Which::Prompt)
        );
    }
}

#[test]
#[cfg(feature = "desktop")]
fn opening_a_reply_keeps_terminal_keys_until_the_reader_closes() {
    for cols in [40, 140] {
        let mut s = listed(cols, 30);
        assert!(!s.can_switch());
        let (n, _) = action(press(&mut s, Code::Enter, 2_000));
        assert!(!s.can_switch());
        no_write(press(&mut s, Code::Esc, 3_000));
        assert!(s.can_switch());
        let item = answer("b", "Retired open");
        s.daemon(
            FromDaemon::Reply(
                n,
                HomeReply::Reply {
                    item: Box::new(item),
                },
            ),
            3_300,
        );
        assert!(!text(&mut s).contains("Retired open"));
        no_write(s.effects());
    }
}

#[test]
fn a_reply_needs_a_visible_answer_before_it_counts_as_read() {
    let mut s = listed(60, 20);
    no_write(press(&mut s, Code::Enter, 1_101));
    let (n, _) = action(press(&mut s, Code::Enter, 1_700));
    s.resize(40, 3);
    let mut item = page().rows.remove(0);
    item.prompt = "name ".repeat(120);
    s.daemon(
        FromDaemon::Reply(
            n,
            HomeReply::Reply {
                item: Box::new(item),
            },
        ),
        2_000,
    );
    s.prepare();
    no_write(s.effects());
    s.frame();
    no_write(s.effects());
    s.resize(40, 10);
    let shown = text(&mut s);
    assert!(!shown.contains("Quota passed"), "{shown}");
    no_write(s.effects());
    let (_n, mark) = action(press(&mut s, Code::End, 3_000));
    assert!(matches!(mark, Action::Mark { read: true, .. }));
    assert!(text(&mut s).contains("Quota passed"));
    s.frame();
    no_write(s.effects());
}

#[test]
fn closing_changing_selection_or_losing_the_feed_retires_a_pending_open() {
    for stop in [Code::Down, Code::Esc, Code::F6] {
        let mut s = listed(60, 20);
        let (n, _) = action(press(&mut s, Code::Enter, 2_000));
        if stop == Code::F6 {
            s.daemon(
                FromDaemon::Offline {
                    words: "Away".into(),
                    stuck: true,
                },
                3_000,
            );
            assert!(!text(&mut s).contains("Quota passed"));
            s.daemon(all(sample::busy()), 4_000);
        } else {
            no_write(press(&mut s, stop, 3_000));
            if stop == Code::Down {
                // Returning to the same row is not another request to read it.
                no_write(press(&mut s, Code::Up, 4_000));
            }
        }
        let item = answer("b", "Obsolete full text");
        s.daemon(
            FromDaemon::Reply(
                n,
                HomeReply::Reply {
                    item: Box::new(item),
                },
            ),
            5_000,
        );
        assert!(!text(&mut s).contains("Obsolete full text"));
        no_write(s.effects());
    }
}

#[test]
fn hidden_or_just_replaced_rows_cannot_be_marked() {
    let mut s = listed(60, 20);
    s.resize(60, 1);
    s.frame();
    no_write(press(&mut s, Code::Char('m'), 2_000));
    let mut s = listed(60, 6);
    s.input_at(Input::Key(Key::plain(Code::Down)), 2_000, 2_000);
    s.frame();
    no_write(press(&mut s, Code::Char('m'), 2_001));
    let (_, mark) = action(press(&mut s, Code::Char('m'), 2_500));
    assert!(matches!(mark, Action::Mark{key, read:true, ..} if key.id == "a"));
}

#[test]
fn even_a_partial_history_shows_a_reply_when_only_one_line_fits() {
    for height in [3, 4] {
        let mut s = listed(60, height);
        s.inbox.as_mut().unwrap().page.partial = true;
        s.stale = true;
        let content = text(&mut s);
        assert!(content.contains("Quota passed"), "{content}");
    }
}

// [screen.guard]
#[test]
fn the_tail_of_a_paste_cannot_open_or_mark_a_reply() {
    let mut s = listed(60, 20);
    s.input(Input::PasteStopped("unfinished".into()), 2_000);
    assert!(!text(&mut s).contains("unfinished"));
    assert!(s.paste_stopped());
    no_write(press(&mut s, Code::Char('m'), 3_000));
    assert!(press(&mut s, Code::Enter, 4_000).is_empty());
    s.input(Input::PasteEnd, 5_000);
    s.frame();
    assert!(!s.paste_stopped());
    let (_, open) = action(press(&mut s, Code::Enter, 6_000));
    assert!(matches!(open, Action::Open { .. }));
}

#[test]
fn another_reply_can_open_while_the_old_one_is_in_flight() {
    let mut s = listed(60, 20);
    let (old, _) = action(press(&mut s, Code::Enter, 2_000));
    no_write(press(&mut s, Code::Down, 3_000));
    let (new, open) = action(press(&mut s, Code::Enter, 4_000));
    assert!(matches!(open, Action::Open { .. }));
    let mut show = |n, item| {
        s.daemon(
            FromDaemon::Reply(
                n,
                HomeReply::Reply {
                    item: Box::new(item),
                },
            ),
            5_000,
        );
        text(&mut s)
    };
    assert!(!show(old, answer("b", "Gone")).contains("Gone"));
    assert!(show(new, answer("a", "Chosen")).contains("Chosen"));
}

#[test]
fn paging_marking_unread_and_a_stale_receipt_keep_the_prompt_private() {
    let mut s = opened(sample::busy(), true, 80, 32);
    s.input(Input::Paste("protect this draft".into()), 200);
    s.frame();
    let (n, _) = action(press(&mut s, Code::F6, 1_000));
    let mut p = page();
    p.next = Some("a".into());
    p.rows[0].read = true;
    p.rows[0].revision = 7;
    p.partial = true;
    load(&mut s, n, p, 1_100);
    let shown = text(&mut s);
    assert!(
        shown.contains("unavailable") && shown.contains("Older"),
        "{shown}"
    );
    no_write(press(&mut s, Code::Char('u'), 2_000));
    assert!(!text(&mut s).contains("Quota passed"));
    let (n, list) = action(press(&mut s, Code::Right, 3_000));
    assert_eq!(
        list,
        Action::List {
            after: Some("a".into())
        }
    );
    load(&mut s, n, Page::default(), 4_000);
    assert!(text(&mut s).contains("No unread"));
    let (n, list) = action(press(&mut s, Code::Left, 5_000));
    assert_eq!(list, Action::List { after: None });
    let mut p = page();
    p.rows[1].read = true;
    p.rows[1].revision = 7;
    load(&mut s, n, p, 5_100);
    no_write(press(&mut s, Code::Char('u'), 6_000));
    no_write(press(&mut s, Code::Down, 7_000));
    let (n, mark) = action(press(&mut s, Code::Char('m'), 8_000));
    assert_eq!(
        mark,
        Action::Mark {
            key: page().rows.remove(1).key,
            revision: 7,
            read: false
        }
    );
    s.daemon(
        FromDaemon::Reply(
            n,
            HomeReply::Refused {
                why: Refusal::Changed,
                say: "Another window updated the mark.".into(),
            },
        ),
        8_100,
    );
    let shown = text(&mut s);
    assert!(
        shown.contains("Another window") && shown.contains("1 unread"),
        "{shown}"
    );
    let (n, _) = action(press(&mut s, Code::Char('r'), 9_000));
    load(&mut s, n, page(), 9_100);
    assert!(text(&mut s).contains("2 unread"));
    s.input(Input::Paste("never send".into()), 9_200);
    no_write(press(&mut s, Code::Esc, 10_000));
    no_write(press(&mut s, Code::Enter, 10_001));
    assert_eq!(draft(&s), "protect this draft");
    assert!(
        !s.saved_parts()
            .values()
            .any(|v| v.to_string().contains("Quota passed"))
    );
}

#[test]
fn unread_filters_and_taps_do_not_follow_a_moving_reply() {
    for cols in [40, 60, 80, 240] {
        let mut s = opened(sample::busy(), true, cols, 32);
        let tap =
            tap_words(s.frame(), "Replies").unwrap_or_else(|| panic!("{cols} {}", text(&mut s)));
        s.effects();
        s.input(tap, 1_000);
        s.frame();
        let (n, list) = action(s.effects());
        assert_eq!(list, Action::List { after: None });
        load(&mut s, n, page(), 1_100);
        let old = tap_words(s.frame(), "Retries failed").unwrap();
        let (n, _) = action(press(&mut s, Code::Char('r'), 2_000));
        let mut changed = page();
        changed.rows.reverse();
        load(&mut s, n, changed, 2_200);
        s.input(old, 2_201);
        s.frame();
        no_write(s.effects());
        let tap = tap_words(s.frame(), "Retries failed").unwrap();
        s.input(tap, 3_000);
        s.frame();
        let (_, open) = action(s.effects());
        assert_eq!(
            open,
            Action::Open {
                key: page().rows.remove(1).key
            }
        );
    }
}

// [sessions.open] A session can finish while a click is in flight.
// Only the refresh hint changes. The same reply stays under the pointer.
#[test]
fn an_unrelated_refresh_does_not_eat_a_settled_reply_tap() {
    for painted in [false, true] {
        let mut s = listed(140, 28);
        let tap = tap_words(s.frame(), "Quota passed").unwrap();
        let mut session = s.home.session("s0").unwrap().clone();
        session.state = SessionState::Done;
        session.updated += 1;
        let delta = HomeChange {
            version: s.home.version + 1,
            sessions: vec![session],
            ..Default::default()
        };
        s.daemon(FromDaemon::Event(HomeEvent::Change(Box::new(delta))), 2_001);
        assert!(s.inbox.as_ref().unwrap().changed);
        if painted {
            s.frame();
        }
        s.input_at(tap, 2_002, 2_000);
        s.frame();
        let (_, open) = action(s.effects());
        assert_eq!(
            open,
            Action::Open {
                key: page().rows.remove(0).key
            }
        );
    }
}

#[test]
fn corrections_do_not_erase_earlier_outcomes_or_move_the_selection() {
    for sessions in [2, 12] {
        for cols in [40, 80, 220] {
            let mut s = opened(sample::busy(), true, cols, 24);
            let mut data = page();
            for i in 1..sessions {
                let mut result = answer("first", "Checked the staging quota.");
                result.key.session = format!("s{i}");
                data.rows.insert(1, result);
            }
            let (n, _) = action(press(&mut s, Code::F6, 1_000));
            load(&mut s, n, data.clone(), 1_200);
            no_write(press(&mut s, Code::End, 2_000));
            let old = text(&mut s);
            assert!(old.contains("Retries failed"), "{old}");
            let mut session = s.home.session("s0").unwrap().clone();
            session.place = vapor_proto::home::Place::Rex {
                group: "test".into(),
                tab: "session".into(),
                order: 1,
            };
            session.state = SessionState::Done;
            session.updated += 1;
            let delta = HomeChange {
                version: s.home.version + 1,
                sessions: vec![session],
                ..Default::default()
            };
            s.daemon(FromDaemon::Event(HomeEvent::Change(Box::new(delta))), 3_000);
            let shown = text(&mut s);
            assert!(s.inbox.as_ref().unwrap().changed, "{shown}");
            if cols >= 80 {
                assert!(shown.contains("Sessions changed"), "{shown}");
            }
            assert!(
                shown.contains("Retries failed") && shown.contains("Refresh"),
                "{shown}"
            );
            no_write(s.effects());
            let (n, _) = action(press(&mut s, Code::Char('r'), 4_000));
            data.rows.insert(
                0,
                answer("c", "Correction. Retry worked on the third attempt."),
            );
            load(&mut s, n, data, 4_100);
            let (n, open) = action(press(&mut s, Code::Enter, 5_000));
            let failure = page().rows.remove(1);
            assert_eq!(
                open,
                Action::Open {
                    key: failure.key.clone()
                }
            );
            s.daemon(
                FromDaemon::Reply(
                    n,
                    HomeReply::Reply {
                        item: Box::new(failure.clone()),
                    },
                ),
                5_100,
            );
            s.frame();
            let (_, mark) = action(s.effects());
            assert_eq!(
                mark,
                Action::Mark {
                    key: failure.key,
                    revision: 0,
                    read: true
                }
            );
        }
    }
}

#[test]
fn opening_a_link_stops_at_preview_and_returning_does_not_mark_again() {
    let mut s = listed(80, 24);
    let (n, _) = action(press(&mut s, Code::Enter, 2_000));
    let mut item = answer("b", "See [the report](https://example.org/result).");
    item.read = true;
    item.revision = 1;
    s.daemon(
        FromDaemon::Reply(
            n,
            HomeReply::Reply {
                item: Box::new(item),
            },
        ),
        2_100,
    );
    let tap = tap_words(s.frame(), "the report").unwrap();
    s.input(tap, 3_000);
    let shown = text(&mut s);
    assert!(shown.contains("https://example.org/result"), "{shown}");
    assert!(!s.effects().iter().any(|e| matches!(
        e,
        Effect::OpenLink(..) | Effect::Ask(_, HomeRequest::Replies { .. })
    )));
    no_write(press(&mut s, Code::Esc, 4_000));
    assert!(text(&mut s).contains("the report"));
}

#[test]
fn the_help_page_counts_rex_alerts_without_storing_them_in_the_prompt() {
    let mut home = sample::busy();
    home.needs.retain(|n| n.reply == Reply::Text);
    home.needs[0].seen = (home.needs[0].since * 1_000).to_string();
    let mut s = opened(home, true, 120, 82);
    s.block = Some("sample".into());
    s.input(Input::Focus(false), 50);
    assert!(s.rex_report(100).is_some());
    s.home.needs.push(Need {
        id: "another".into(),
        ..s.home.needs[0].clone()
    });
    s.live_needs = LiveNeeds::Changed;
    assert!(s.rex_report(200).is_none());
    s.input(Input::Focus(true), 800);
    press(&mut s, Code::Char('?'), 61_000);
    let keys = text(&mut s);
    assert!(
        keys.contains("1 sent")
            && keys.contains("2 without filtering")
            && keys.contains("1 grouped")
            && keys.contains("While away")
            && keys.contains("Open at 1 min")
            && keys.contains("1/1 grouped questions"),
        "{keys}"
    );
    assert!(
        !s.saved_parts()
            .values()
            .any(|v| v.to_string().contains("1 grouped"))
    );
    // [queue.first] A partial sample shouldn't look like every question
    // was accounted for. A repeated disconnect counts the same gap once.
    press(&mut s, Code::Esc, 62_000);
    for (ms, id) in [(63_000, "third"), (63_100, "fourth")] {
        s.home.needs.push(Need {
            id: id.into(),
            ..s.home.needs[0].clone()
        });
        s.live_needs = LiveNeeds::Changed;
        assert_eq!(s.rex_report(ms).is_some(), id == "third");
    }
    s.rex_needs.interrupted(64_000);
    s.rex_needs.interrupted(64_100);
    press(&mut s, Code::Char('?'), 132_000);
    let keys = text(&mut s);
    assert!(
        keys.contains("1/1 grouped questions")
            && keys.contains("1/1 other routine questions")
            && keys.contains("Timing lost")
            && keys.contains("1 grouped · 1 other"),
        "{keys}"
    );
}

// [queue.first] An automatic reveal belongs to the visible queue.
#[test]
fn a_queued_question_waits_until_the_person_leaves_replies() {
    let mut home = sample::busy();
    home.needs = vec![questions::queued()];
    let mut s = on_a_day(home, 80, 30);
    s.frame();
    assert_eq!(s.reveal.wake_at(), Some(HOLD));
    let (n, _) = action(press(&mut s, Code::F6, 100));
    load(&mut s, n, page(), 120);
    s.settle(1_000);
    assert!(text(&mut s).contains("Quota passed"));
    assert_eq!(s.reveal.wake_at(), None);
    no_write(s.effects());
    no_write(press(&mut s, Code::Esc, 2_000));
    let restored = text(&mut s);
    assert_eq!(s.reveal.wake_at(), Some(2_000 + HOLD), "{restored}");
    s.settle(2_000 + HOLD - 1);
    s.frame();
    no_write(s.effects());
    s.settle(2_000 + HOLD);
    s.frame();
    let effects = s.effects();
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::Ask(_, HomeRequest::Answer { given: Given::One(id), .. }) if id == "reveal"
        )),
        "{effects:?} {}",
        text(&mut s)
    );
}
