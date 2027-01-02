// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.first] Observe the terminal bytes, including changes that paint no cells.

use super::*;
use vapor_proto::home::{Need, NeedKind, Reply};
use vapor_vt::{ProgramStatus, StatusFrame, StatusReport};

fn rex() -> Options {
    Options {
        block: Some("screen".into()),
        ..Options::default()
    }
}

fn all(feed: u64, home: Home) -> Event {
    Event::Daemon(feed, FromDaemon::Event(HomeEvent::All(Box::new(home))))
}

fn needs(version: u64, items: &[Need]) -> Event {
    let delta = HomeChange {
        version,
        needs: Some(items.to_vec()),
        ..HomeChange::default()
    };
    Event::Daemon(1, FromDaemon::Event(HomeEvent::Change(Box::new(delta))))
}

fn blocked() -> StatusFrame {
    let mut report = StatusReport::from_vapor(ProgramStatus::Blocked, "Needs you");
    report.id = Some("vapor-needs".into());
    StatusFrame::Report(report)
}

fn clear() -> StatusFrame {
    StatusFrame::Clear {
        id: Some("vapor-needs".into()),
    }
}

// [queue.first] One burst in one session. Each question stays in the list.
#[test]
fn rex_groups_only_ordinary_questions_while_the_first_still_waits() {
    let mut q = a_question().needs.remove(0);
    q.until = None;
    q.seen = (q.since * 1_000 + 100).to_string();
    let second = Need {
        id: "second".into(),
        text: "Which file?".into(),
        seen: (q.since * 1_000 + 200).to_string(),
        ..q.clone()
    };
    let other = Need {
        id: "other".into(),
        session: Some("other".into()),
        ..second.clone()
    };
    let mut items = vec![q, second, other];
    let first = needs(2, &items[..1]);
    let same = needs(3, &items[..2]);
    let another = needs(4, &items);
    items[0].seen = "revised".into();
    let events = vec![
        (0, all(1, sample::quiet())),
        (100, first),
        (200, same),
        (250, another),
        (300, needs(5, &items)),
        (800, needs(6, &[])),
    ];
    assert_eq!(
        play_with(&rex(), events, 1_000).statuses,
        [blocked(), blocked(), blocked(), clear()]
    );
}

// [queue.first] [missions.stop] A report survives a question arriving and leaving.
#[test]
fn rex_distinguishes_a_completed_report_from_a_request_for_an_answer() {
    let question = a_question().needs.remove(0);
    let mut report = sample::mission_result().needs.remove(0);
    let mut done = StatusReport::from_vapor(ProgramStatus::Done, "Mission results");
    done.id = Some("vapor-needs".into());
    let done = StatusFrame::Report(done);
    let first = needs(2, std::slice::from_ref(&report));
    report.detail = Some("Owner changed".into());
    let refreshed = needs(3, std::slice::from_ref(&report));
    let mixed = needs(4, &[question.clone(), report.clone()]);
    let another = Need {
        id: "second".into(),
        ..report.clone()
    };
    let more = needs(5, &[question, report.clone(), another]);
    let remaining = needs(6, std::slice::from_ref(&report));
    // Even a change of severity without a new version must surface.
    report.failed = true;
    let events = vec![
        (0, all(1, sample::quiet())),
        (100, first),
        (200, refreshed),
        (300, mixed),
        (350, more),
        (400, remaining),
        (500, needs(7, &[report])),
        (600, needs(8, &[])),
    ];
    assert_eq!(
        play_with(&rex(), events, 600).statuses,
        [done.clone(), blocked(), done, blocked(), clear()]
    );
}

#[test]
fn rex_needs_you_follows_the_queue_in_the_screen_pane() {
    let events = || {
        vec![
            (0, all(1, sample::quiet())),
            (100, needs(2, &a_question().needs)),
            (200, Event::Resized),
            (300, needs(3, &[])),
            (400, needs(4, &a_question().needs)),
            (500, needs(5, &[])),
        ]
    };
    let played = play_with(&rex(), events(), 500);
    assert_eq!(played.statuses, [blocked(), clear(), blocked(), clear()]);
    let other = play(events(), 500);
    assert!(other.statuses.is_empty());
    assert_eq!(played.shown, other.shown);
    assert_eq!(played.requests, other.requests);
}

#[test]
fn rex_needs_you_reports_each_new_batch_even_behind_an_older_request() {
    let mut items = sample::busy().needs;
    let first = needs(2, &items[..1]);
    let more = needs(3, &items);
    items.reverse();
    items[0].from = "Renamed session".into();
    let reordered = needs(4, &items);
    let fewer = needs(5, &items[..2]);
    items[1].seen = "new version".into();
    let replaced = needs(6, &items[..2]);
    items[1].id = "another request".into();
    let swapped = needs(7, &items[..2]);
    let events = vec![
        (0, all(1, sample::quiet())),
        (100, first),
        (200, more),
        (300, reordered),
        (400, fewer),
        (500, replaced),
        (600, swapped),
        (700, Event::Daemon(1, change(8))),
        (800, needs(9, &[])),
    ];
    let played = play_with(&rex(), events, 1_000);
    assert_eq!(
        played.statuses,
        [blocked(), blocked(), blocked(), blocked(), clear()]
    );
}

#[test]
fn rex_needs_you_covers_every_kind_without_sending_the_request_or_its_source() {
    use NeedKind::*;
    for kind in [Question, Permission, SignIn, Usage, Review] {
        let mut home = a_question();
        let n = &mut home.needs[0];
        n.kind = kind;
        n.session = None;
        n.mission = Some("private".into());
        n.failed = kind == Review;
        n.reply = Reply::Pane;
        n.text = "private\x1b]7501;state=error\x07".into();
        let events = || vec![(0, all(1, home.clone())), (100, Event::End(Some(15)))];
        let (end, played) = play_until(&rex(), events(), 500, &[]);
        assert_eq!(end, Ended::Signal(15));
        assert_eq!(played.statuses, [blocked(), clear()], "{kind:?}");
        let (_, other) = play_until(&Options::default(), events(), 500, &[]);
        assert_eq!(played.requests, other.requests, "{kind:?}");
    }
}

#[test]
fn rex_needs_you_marks_a_suspended_question_once_across_poll_renewal() {
    let mut home = a_question();
    let question = &mut home.needs[0];
    question.kind = NeedKind::Question;
    question.reply = Reply::Text;
    question.seen = "question-1".into();
    let away = Need {
        kind: NeedKind::CheckSession,
        text: "Open session".into(),
        reply: Reply::Pane,
        ..question.clone()
    };
    let events = vec![
        (0, all(1, home.clone())),
        (100, needs(2, &[away])),
        (200, needs(3, &home.needs)),
        (300, needs(4, &[])),
    ];
    assert_eq!(
        play_with(&rex(), events, 300).statuses,
        [blocked(), clear()]
    );
}

// [queue.changed] The command leaves the screen while its poll renews.
#[test]
fn rex_needs_you_alerts_once_per_permission_menu() {
    let mut home = sample::busy();
    home.needs.retain(|n| n.kind == NeedKind::Permission);
    home.needs.truncate(1);
    let command = &mut home.needs[0];
    command.seen = "permission-instance-1".into();
    let away = Need {
        kind: NeedKind::CheckSession,
        text: vapor_proto::CLIENT_DIALOG.into(),
        reply: Reply::Pane,
        ..command.clone()
    };
    let next = Need {
        seen: "permission-instance-2".into(),
        text: "Run cargo build".into(),
        ..command.clone()
    };
    let events = vec![
        (0, all(1, home.clone())),
        (100, needs(2, &[away])),
        (200, needs(3, &home.needs)),
        (300, needs(4, &[next])),
        (400, needs(5, &[])),
    ];
    assert_eq!(
        play_with(&rex(), events, 400).statuses,
        [blocked(), blocked(), clear()]
    );
}

#[test]
fn rex_needs_you_waits_for_live_data_and_recovers_a_missed_change() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("screen.json");
    Saved::new(Some(sample::busy()), Default::default(), None)
        .write(&path)
        .unwrap();
    let options = Options {
        saved: Some(path),
        ..rex()
    };
    let offline = || {
        Event::Daemon(
            1,
            FromDaemon::Offline {
                words: "Away".into(),
                stuck: false,
            },
        )
    };
    let events = vec![
        (0, offline()),
        (100, all(1, sample::quiet())),
        (200, needs(2, &a_question().needs)),
        (300, offline()),
        (400, all(1, a_question())),
        (500, needs(9, &[])), // Missing changes. Only a fresh snapshot can remove it.
        (600, all(1, sample::busy())), // Stale feed.
        (700, all(2, a_question())),
        (800, all(2, sample::busy())), // Requests that arrived during the gap.
        (900, all(2, sample::quiet())),
    ];
    let played = play_with(&options, events, 900);
    assert_eq!(played.statuses, [blocked(), blocked(), clear()]);
}

#[test]
fn rex_needs_you_skips_a_request_withdrawn_while_typing() {
    let events = vec![
        (0, all(1, sample::quiet())),
        (100, Event::bytes("draft")),
        (200, needs(2, &a_question().needs)),
        (300, needs(3, &[])),
        (600, Event::bytes("\x1b[O")),
        (700, needs(4, &a_question().needs)),
        (800, Event::bytes("\x1b[I")),
    ];
    let played = play_with(&rex(), events, 1_000);
    assert_eq!(played.statuses, [blocked(), clear()]);
    assert!(played.shown.contains("draft"));
}
