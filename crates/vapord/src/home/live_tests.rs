// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Every name here is made up.

use super::*;
use crate::home::recent::tests::view;
use proptest::prelude::*;

const CLOCK: Secs = 1_800_000_000;

/// A screen that shows the row "a", whose session is at work.
struct Bench {
    lines: Lines,
    start: Instant,
}

impl Bench {
    fn new() -> Self {
        let mut lines = Lines::default();
        lines.working.insert("a".into(), true);
        let start = Instant::now();
        let mut bench = Self { lines, start };
        bench.look(1, &["a"]);
        bench
    }

    fn look(&mut self, count: u64, rows: &[&str]) {
        let view = view(&[], rows);
        self.lines.look(&View { count, ..view });
    }

    /// What the screen hears after so many milliseconds.
    fn news(&mut self, ms: u64) -> Vec<Now> {
        let now = self.start + Duration::from_millis(ms);
        self.lines.news(now, CLOCK + ms / 1000)
    }

    /// The same for "a", when its record says that this goes on.
    fn at(&mut self, ms: u64, doing: &Doing) -> Option<Vec<Live>> {
        let doing = Some(doing.clone());
        let facts = Facts {
            doing,
            ..Facts::default()
        };
        self.lines.read("a", facts);
        self.news(ms).pop().map(|now| now.live)
    }
}

/// What began so many seconds after the start, and when it ended.
fn does(what: &str, since: Secs, ended: Option<Secs>) -> Doing {
    Doing {
        what: what.into(),
        since: CLOCK + since,
        ended: ended.map(|ended| CLOCK + ended),
    }
}

fn says(what: &str) -> Option<Vec<Live>> {
    Some(vec![Live::Doing(what.into())])
}

fn nothing() -> Option<Vec<Live>> {
    Some(Vec::new())
}

#[test]
fn a_workflow_stands_first_while_its_session_works() {
    let mut a = Bench::new();
    let sorts = Live::Steps {
        name: "sort-menu".into(),
        done: 4,
        of: 8,
    };
    let facts = Facts {
        steps: vec![sorts.clone()],
        doing: Some(does("cargo test", 0, None)),
        beside: 12,
        ..Facts::default()
    };
    a.lines.read("a", facts);
    let mut line = |ms| a.news(ms).pop().map(|now| now.live);
    let beside = Live::Beside(12);
    assert_eq!(line(0), Some(vec![sorts.clone(), beside.clone()]));
    let tests = Live::Doing("cargo test".into());
    assert_eq!(line(1_000), Some(vec![sorts, tests, beside]));
    a.lines.working.insert("a".into(), false);
    assert_eq!(a.news(2_000).pop().map(|now| now.live), nothing());
}

#[test]
fn what_passes_within_a_second_never_shows() {
    let mut a = Bench::new();
    // The first answer for a row travels even when there is nothing to say.
    assert_eq!(a.at(0, &does("Reading a.rs", 0, None)), nothing());
    assert_eq!(a.at(900, &does("Reading b.rs", 0, None)), None);
    assert_eq!(a.at(1_800, &does("cargo test", 1, None)), None);
    assert_eq!(a.at(2_700, &does("cargo test", 1, None)), None);
    assert_eq!(
        a.at(2_800, &does("cargo test", 1, None)),
        says("cargo test")
    );
    assert_eq!(a.at(9_000, &does("cargo test", 1, None)), None);
}

#[test]
fn what_began_long_before_the_look_shows_at_once() {
    let mut a = Bench::new();
    let old = Doing {
        since: CLOCK - 2,
        ..does("cargo test", 0, None)
    };
    assert_eq!(a.at(0, &old), says("cargo test"));
}

#[test]
fn words_change_every_two_seconds_at_most() {
    let mut a = Bench::new();
    a.at(0, &does("Reading a.rs", 0, None));
    assert_eq!(
        a.at(1_000, &does("Reading a.rs", 0, None)),
        says("Reading a.rs")
    );
    assert_eq!(a.at(1_100, &does("git status", 1, None)), None);
    assert_eq!(a.at(2_900, &does("git status", 1, None)), None);
    assert_eq!(
        a.at(3_000, &does("git status", 1, None)),
        says("git status")
    );
}

#[test]
fn what_ended_stays_for_ten_seconds() {
    let mut a = Bench::new();
    a.at(0, &does("cargo test", 0, None));
    a.at(1_000, &does("cargo test", 0, None));
    let over = does("cargo test", 0, Some(5));
    assert_eq!(a.at(5_000, &over), None);
    assert_eq!(a.at(14_900, &over), None);
    assert_eq!(a.at(15_000, &over), nothing());
}

#[test]
fn a_session_that_waits_has_nothing_to_say() {
    let mut a = Bench::new();
    let test = does("cargo test", 0, None);
    a.at(0, &test);
    assert_eq!(a.at(3_000, &test), says("cargo test"));
    a.lines.working.insert("a".into(), false);
    assert_eq!(a.at(3_100, &test), nothing());
    a.lines.working.insert("a".into(), true);
    assert_eq!(a.at(3_200, &test), says("cargo test"));
    // Without a session there is no row to put it into.
    a.lines.working.clear();
    assert_eq!(a.at(9_000, &does("git push", 5, None)), None);
}

#[test]
fn a_new_look_brings_every_line_again() {
    let mut a = Bench::new();
    a.lines.working.insert("b".into(), true);
    let test = does("cargo test", 0, None);
    a.at(0, &test);
    a.at(3_000, &test);
    // The same look again asks for nothing.
    a.look(1, &["a"]);
    assert_eq!(a.news(3_100), []);
    a.look(2, &["a", "b"]);
    let line = |id: &str, live: Option<Vec<Live>>| Now {
        id: id.into(),
        live: live.unwrap(),
    };
    assert_eq!(a.news(3_200), [line("a", says("cargo test"))]);
    // The record of "b" was read by now, and says nothing.
    a.lines.read("b", Facts::default());
    assert_eq!(a.news(3_300), [line("b", nothing())]);
    let start = a.start + Duration::from_secs(4);
    assert_eq!(
        a.lines.all(start, CLOCK + 4),
        [line("a", says("cargo test"))]
    );
    a.look(3, &["b"]);
    assert_eq!(a.news(3_400), [line("b", nothing())]);
}

#[test]
fn a_session_with_another_conversation_begins_anew() {
    let mut a = Bench::new();
    a.at(0, &does("cargo test", 0, None));
    a.at(1_000, &does("cargo test", 0, None));
    a.lines.forget(&["a".into()]);
    assert_eq!(a.news(1_100), []);
    assert_eq!(a.at(1_200, &does("git push", 1, None)), nothing());
    // The screen has nothing for it already.
    a.lines.forget(&["a".into()]);
    assert_eq!(a.at(1_300, &does("git log", 1, None)), None);
    // A session that was away for a moment took its line with it.
    a.lines.working.clear();
    assert_eq!(a.news(1_400), []);
    a.lines.working.insert("a".into(), true);
    assert_eq!(a.news(1_500).len(), 1);
}

proptest! {
    /// Whatever the record says and however often somebody looks, a person can read it.
    #[test]
    fn a_line_is_always_calm(steps in prop::collection::vec((20..1_500u64, 0..4u8), 1..60)) {
        let mut a = Bench::new();
        let (mut at, mut last, mut since, mut changed) = (0, None, 0, None);
        for (pause, call) in steps {
            at += pause;
            if last != Some(call) {
                (last, since) = (Some(call), at);
            }
            let what = format!("call {call}");
            if let Some(live) = a.at(at, &does(&what, since / 1000, None))
                && let [Live::Doing(shown)] = &live[..]
            {
                prop_assert_eq!(shown, &what);
                prop_assert!(at - since >= 1_000, "it stood for {} ms", at - since);
                prop_assert!(changed.is_none_or(|changed| at - changed >= 2_000));
                changed = Some(at);
            }
        }
    }
}
