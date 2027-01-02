// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.first] Replay arrivals at the point the terminal publishes a status.
//! The labels are expectations about a visit to the queue, not inferred from the
//! candidate window. A missed independent alert disqualifies a candidate.

use super::*;
use vapor_proto::home::Decision;
use vapor_vt::{StatusFrame, parse_osc_7501_payload};

fn decoded(bytes: String) -> StatusFrame {
    let payload = bytes
        .strip_prefix("\x1b]7501;")
        .unwrap()
        .strip_suffix("\x1b\\")
        .unwrap();
    parse_osc_7501_payload(payload.as_bytes()).unwrap()
}

fn question(id: &str) -> Need {
    Need {
        decision: None,
        id: id.into(),
        kind: NeedKind::Question,
        from: "Project".into(),
        client: None,
        session: Some("worker".into()),
        mission: None,
        text: format!("Question {id}"),
        detail: None,
        held: None,
        care: false,
        unchecked: false,
        failed: false,
        reply: Reply::Text,
        since: 100,
        until: None,
        seen: "100000".into(),
    }
}

#[derive(Default, Debug)]
struct Score {
    before: u64,
    sent: u64,
    grouped: u64,
    extra: u64,
    required: u64,
    missed: u64,
}

struct Trial<'a> {
    window: u64,
    score: &'a mut Score,
    rex: RexNeeds,
    queue: Vec<Need>,
}

impl<'a> Trial<'a> {
    fn new(window: u64, score: &'a mut Score) -> Self {
        Self {
            window,
            score,
            rex: RexNeeds::default(),
            queue: Vec::new(),
        }
    }

    fn push(&mut self, ms: u64, next: Need, alert: bool) {
        self.queue.push(next);
        self.show(ms, alert);
    }

    fn show(&mut self, ms: u64, alert: bool) {
        let before = self.rex.counts;
        let frame = self
            .rex
            .with_window(&self.queue, ms, self.window)
            .map(decoded);
        let actual = self.rex.counts;
        let sent = matches!(frame, Some(StatusFrame::Report(report))
            if report.state == ProgramStatus::Blocked && report.id.as_deref() == Some(ID)
            && report.message.as_deref() == Some("Needs you"));
        assert_eq!(actual.sent - before.sent, u64::from(sent));
        self.score.sent += u64::from(sent);
        self.score.grouped += actual.grouped - before.grouped;
        self.score.before += actual.baseline - before.baseline;
        self.score.required += u64::from(alert);
        self.score.extra += u64::from(sent && !alert);
        self.score.missed += u64::from(!sent && alert);
    }
}

fn posted(id: &str, ms: u64) -> Need {
    Need {
        since: ms / 1_000,
        seen: ms.to_string(),
        ..question(id)
    }
}

// [queue.first] A second boundary can split two parts of a burst. A slow
// feed can also deliver two independent questions a moment apart.
#[test]
fn grouping_obeys_the_interval_at_both_the_mailbox_and_the_terminal() {
    let alerts = |first, next, elapsed: u64| {
        let mut rex = RexNeeds::default();
        let mut items = vec![posted("first", first)];
        assert!(rex.update(&items, 700).is_some());
        items.push(posted("next", next));
        rex.update(&items, 700 + elapsed).is_some()
    };
    assert!(!alerts(100_945, 101_101, 156), "one burst across a second");
    for start in (100_000..101_000).step_by(25) {
        assert!(!alerts(start, start + 150, 150), "burst at {start}");
        assert!(!alerts(start, start + 399, 399));
        assert!(alerts(start, start + 400, 100), "delayed at {start}");
        assert!(alerts(start, start + 100, 400));
        assert!(alerts(start, start - 1, 100));
    }
}

// [queue.first] Home can receive multiple changes in one frame. Their
// display order does not decide when a burst started.
#[test]
fn the_first_question_in_a_batch_sets_the_interval_in_either_order() {
    for reversed in [false, true] {
        let mut rex = RexNeeds::default();
        let mut items = vec![posted("first", 100_000), posted("second", 100_250)];
        if reversed {
            items.reverse();
        }
        assert!(rex.update(&items, 700).is_some());
        items.push(posted("last part", 100_399));
        assert!(rex.update(&items, 849).is_none());
        items.push(posted("independent", 100_500));
        assert!(rex.update(&items, 950).is_some());
        items.push(posted("next part", 100_650));
        assert!(rex.update(&items, 1_100).is_none());
    }
}

#[test]
fn a_permission_in_the_same_update_does_not_restart_a_burst() {
    for (mailbox, arrival) in [(100_500, 320), (100_320, 500)] {
        let mut rex = RexNeeds::default();
        let mut items = vec![posted("first", 100_000)];
        assert!(rex.update(&items, 0).is_some());
        items.push(posted("second", 100_250));
        items.push(Need {
            kind: NeedKind::Permission,
            ..posted("permission", 100_251)
        });
        assert!(rex.update(&items, 250).is_some());
        items.push(posted("independent", mailbox));
        assert!(rex.update(&items, arrival).is_some());
    }
}

fn selection(window: u64) -> Score {
    let mut score = Score::default();
    // One form arriving piece by piece while the first row cannot yet take
    // an answer. A new task arriving after that guard needs its own signal.
    for delay in [80, 175, 380] {
        let mut trial = Trial::new(window, &mut score);
        trial.push(0, posted("name", 100_000), true);
        trial.push(delay, posted("location", 100_000 + delay), false);
        trial.push(480, posted("release", 100_480), true);
    }
    score
}

fn held_out(window: u64) -> Score {
    let mut score = Score::default();
    {
        let mut t = Trial::new(window, &mut score);
        t.push(10, question("name"), true);
        t.push(90, question("location"), false);
        t.push(180, question("format"), false);
        t.queue.reverse();
        t.show(250, false);
        t.push(330, question("country"), false);
        // A sliding debounce here would miss "publish".
        t.push(410, question("publish"), true);
        t.queue.pop();
        t.show(490, false);
        t.push(570, question("next"), true);
        t.queue.clear();
        t.show(650, false);
        t.push(730, question("next"), true);
        t.rex.interrupted(790);
        t.push(810, question("after outage"), true);
        t.queue[0].seen = "2".into();
        t.show(890, true);
        t.queue[0].from = "new title".into();
        t.show(970, false);
    }
    {
        let mut t = Trial::new(window, &mut score);
        let mut decision = question("compare");
        decision.decision = Some(Decision {
            comparison: true,
            original: None,
            requested: false,
        });
        t.push(0, decision, true);
        t.queue[0].decision.as_mut().unwrap().requested = true;
        t.queue[0].seen = "request".into();
        t.queue[0].reply = Reply::Pane;
        t.show(900, false);
        t.queue[0].decision.as_mut().unwrap().requested = false;
        t.queue[0].seen = "evidence".into();
        t.queue[0].reply = Reply::Text;
        t.show(1_800, true);
    }
    // A changed keyed question gets a fresh ID. The old row can disappear
    // in the same frame as its replacement, or in the frame before it.
    for split in [false, true] {
        let mut t = Trial::new(window, &mut score);
        t.push(0, question("unchanged"), true);
        t.push(90, question("original"), false);
        t.queue.pop();
        if split {
            t.show(200, false);
        }
        t.push(320, question("revised"), true);
    }
    // A batch containing both an ordinary follow-up and a permission
    // always sends the permission alert in the frame where it arrived.
    {
        let mut t = Trial::new(window, &mut score);
        t.push(0, question("branch"), true);
        t.queue.push(question("title"));
        t.push(
            130,
            Need {
                kind: NeedKind::Permission,
                ..question("permission")
            },
            true,
        );
    }
    // The daemon paces readings and coalesces simultaneous changes. A
    // separate session's first question must reach Rex even when other
    // sessions are active and several questions arrive in one snapshot.
    for sessions in [2, 12] {
        let mut t = Trial::new(window, &mut score);
        for i in 0..sessions {
            let mut first = question(&format!("{i}/title"));
            first.session = Some(format!("s{i}"));
            first.since += i / 4;
            first.seen = (100_000 + i * 250).to_string();
            let second = Need {
                id: format!("{i}/description"),
                seen: (100_135 + i * 250).to_string(),
                ..first.clone()
            };
            t.push(i * 250, first, true);
            t.push(i * 250 + 135, second, false);
        }
        for i in 0..sessions {
            t.queue.push(Need {
                session: Some(format!("new{i}")),
                ..question(&format!("new{i}/name"))
            });
        }
        t.show(sessions * 250, true);
    }
    // In the same session, each of these overrides grouping by itself.
    for control in 0..14 {
        let mut t = Trial::new(window, &mut score);
        t.push(0, question("first"), true);
        let mut n = question("other");
        match control {
            0 => n.kind = NeedKind::Permission,
            1 => n.kind = NeedKind::SignIn,
            2 => n.failed = true,
            3 => n.care = true,
            4 => n.unchecked = true,
            5 => n.until = Some(300),
            6 => n.since += 1,
            7 => {
                n.decision = Some(Decision {
                    comparison: false,
                    original: None,
                    requested: false,
                })
            }
            8 => n.session = None,
            9 => n.mission = Some("m".into()),
            10 => n.reply = Reply::Pane,
            11 => n.held = Some("Review".into()),
            12 => n.seen = "question-live-form".into(),
            13 => n.seen = "permission-live-form".into(),
            _ => unreachable!(),
        }
        t.push(100, n, true);
    }
    score
}

#[test]
fn alert_tradeoff() {
    let selected = [0, 100, 250, 400, 750, 1_000]
        .into_iter()
        .filter_map(|window| {
            let score = selection(window);
            println!("selection {window} ms {score:?}");
            (score.missed == 0).then_some((score.extra, window))
        })
        .min();
    assert_eq!(selected, Some((0, BURST_MS)));
    let test = held_out(BURST_MS);
    println!("held out {BURST_MS} ms {test:?}");
    assert_eq!((test.missed, test.extra, test.sent), (0, 0, test.required));
    assert!(test.grouped > 0);
    // The only other saving in this fixture is the request for information.
    assert_eq!(test.before, test.sent + test.grouped + 1);
    // The replay detects an unbounded window and noisy baseline independently.
    assert!(held_out(1_000).missed > 0);
    assert!(held_out(0).extra > 0);
}

// [queue.first] A lower signal count can hide a longer time in the queue.
// Separate the unanswered questions from observations too short to tell.
#[test]
fn compare_the_time_on_screen_for_grouped_and_separate_questions() {
    let mut r = RexNeeds::default();
    let mut items = vec![question("one")];
    r.publish(&items, 100, true);
    items.push(question("two"));
    r.publish(&items, 200, true);
    items.push(question("three"));
    r.publish(&items, 300, false);
    assert_eq!((r.away.sent, r.away.baseline), (1, 2));
    assert_eq!((r.counts.sent, r.counts.baseline), (1, 3));
    assert_eq!(r.waits.summary(400), None);
    // The first left in five seconds. A title refresh cannot reset the clock.
    items.remove(0);
    items[0].from = "Another title".into();
    r.publish(&items, 5_100, false);
    assert_eq!(r.waits.summary(60_199), None);
    assert_eq!(r.waits.summary(60_200), Some([(1, 1), (0, 1)]));
    items.clear();
    r.publish(&items, 60_250, false);
    assert_eq!(r.waits.summary(61_000), Some([(1, 2), (0, 1)]));
    // Permissions, waits broken by a disconnect, and terminal input cannot
    // silently change the two cohorts.
    items.push(Need {
        kind: NeedKind::Permission,
        ..question("permission")
    });
    r.publish(&items, 62_000, false);
    items.push(question("interrupted"));
    r.publish(&items, 135_000, false);
    r.interrupted(135_100);
    r.publish(&items, 300_000, false);
    assert_eq!(r.waits.summary(370_000), Some([(1, 2), (0, 1)]));
    assert_eq!(r.waits.lost, [0, 1]);
}

#[test]
fn pending_evidence_replaces_blocked_with_results_or_clear_even_behind_a_question() {
    let mut rex = RexNeeds::default();
    let mut wait = question("decision");
    let next = question("other");
    let result = Need {
        kind: NeedKind::MissionResult,
        ..question("result")
    };
    let update = |r: &mut RexNeeds, items: &[Need]| r.update(items, 0).map(decoded);
    let report = |state, text| {
        let mut report = StatusReport::from_vapor(state, text);
        report.id = Some(ID.into());
        Some(StatusFrame::Report(report))
    };
    let blocked = report(ProgramStatus::Blocked, "Needs you");
    let done = report(ProgramStatus::Done, "Mission results");
    let clear = Some(StatusFrame::Clear {
        id: Some(ID.into()),
    });
    assert_eq!(update(&mut rex, &[wait.clone(), result.clone()]), blocked);
    wait.decision = Some(Decision {
        comparison: true,
        original: None,
        requested: true,
    });
    wait.seen = "new".into();
    wait.reply = Reply::Pane;
    assert_eq!(update(&mut rex, &[wait.clone(), result]), done);
    assert_eq!(update(&mut rex, std::slice::from_ref(&wait)), clear);
    assert_eq!(update(&mut rex, &[wait.clone(), next.clone()]), blocked);
    wait.seen = "follow-up".into();
    assert_eq!(update(&mut rex, &[wait.clone(), next]), None);
    assert_eq!(update(&mut rex, &[wait]), clear);
    assert_eq!(
        rex.counts,
        Counts {
            baseline: 4,
            sent: 2,
            grouped: 0
        }
    );
}
