// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A mission with a limit, played forward by hand.

use super::*;
use crate::missions::limit::{LIMIT, more, raise, reply};
use proptest::prelude::*;

const W2: &str = "m-1-w2";

/// What was used, in whole fuel, today first. The person's clock shows UTC.
fn week(now: Secs, days: [u32; 7]) -> Week {
    let midnight = (now / DAY + 1) * DAY;
    let ago = [0, 1, 2, 3, 4, 5, 6];
    Week {
        days: ago.map(|ago| {
            let ends = midnight + (6 - ago as u64) * DAY;
            (u128::from(days[ago]) * FUEL, ends)
        }),
        at_least: false,
        utc_offset: 0,
    }
}

impl Bed {
    fn uses(&mut self, days: [u32; 7]) {
        self.seen.week = Some(week(self.now, days));
        self.look();
    }

    /// One worker is at work, and another one is done. The limit is 500.
    fn limited() -> Self {
        let mut bed = Self::checked();
        bed.mission.limit = Some(500);
        bed.uses([99, 0, 0, 0, 0, 0, 400]);
        bed.hire();
        bed.hire();
        bed.finishes(W2, "t1", "Done.");
        bed.wait(REST);
        bed.answer(T0 + 2 * DAY, false, Vec::new());
        assert_eq!((bed.asks.len(), bed.manager.limit.full), (0, None));
        bed
    }

    /// Then it uses 512. The manager has heard of that.
    fn full() -> Self {
        let mut bed = Self::limited();
        bed.uses([112, 0, 0, 0, 0, 0, 400]);
        bed.answer(T0 + 2 * DAY, false, Vec::new());
        bed
    }

    fn chooses(&mut self, choice: &str) {
        self.choose(LIMIT, choice);
        self.look();
    }

    fn typed(&mut self, words: &str) {
        let text = format!("Go on?\n\nAnswer: {words}");
        self.write(Author::Person, EntryKind::Answer, &text);
        let key = serde_json::json!([LIMIT, null, words]);
        self.log.last_mut().unwrap().key = Some(key.to_string());
    }

    fn types(&mut self, words: &str) {
        self.typed(words);
        self.look();
    }

    /// The person or the chat sets another limit, as the store does.
    fn sets(&mut self, limit: Option<u32>) {
        self.mission.limit = limit;
        self.write(Author::Person, EntryKind::Decision, "Changed the limit.");
        self.look();
    }

    fn wishes(&mut self, limit: Limit) {
        let step = self.view().wish(limit).expect("a question");
        self.store(step);
        self.look();
    }

    /// Whether the rules hold work back.
    fn holds(&self) -> bool {
        self.manager.limit.full.is_some()
    }

    fn starts(&self, name: &str) -> bool {
        let opens = |what: &Do| matches!(what, Do::Open { worker, .. } if worker == name);
        self.todo().iter().any(opens)
    }

    fn types_into(&self, id: &str) -> bool {
        let types = |what: &Do| matches!(what, Do::Type { session, .. } if session == id);
        self.todo().iter().any(types)
    }
}

// [missions.limit]
#[test]
fn a_mission_at_its_limit_starts_nothing_and_asks_the_person_once() {
    let mut bed = Bed::limited();
    let before = bed.log.len();
    bed.uses([112, 0, 0, 0, 0, 0, 400]);
    let used = "This mission used 512 of its 500 fuel in the last seven days. No worker starts or \
                gets more work before Saturday.";
    let [question] = &bed.asks[..] else {
        panic!("{:?}", bed.asks);
    };
    assert_eq!(question.key, LIMIT);
    assert_eq!(
        question.question,
        format!("{used} Raise the limit, wait, or pause? You can also answer with another number.")
    );
    assert_eq!(
        question.choices,
        ["Raise it to 1,000", "Wait", "Pause the mission"]
    );
    // The manager goes on, so that it can say what is left to do.
    let [line] = &bed.log[before..] else {
        panic!("{:?}", &bed.log[before..]);
    };
    assert_eq!((&line.author, line.text.as_str()), (&Author::Vapor, used));
    assert_eq!(
        bed.turn().why,
        "The mission reached its limit, or is below it again."
    );
    assert!(!bed.turn().repair, "nothing went wrong");
    // What it starts and tells waits, whoever asks for it.
    bed.answer(
        T0 + 2 * DAY,
        false,
        vec![start("Do more."), tell("w2", "Go on.")],
    );
    bed.act(Author::Person, start("And this.")).unwrap();
    // The worker that runs comes to the end of its turn, and no further.
    bed.finishes(W1, "t1", "Done.");
    bed.wait(WRITING);
    assert_eq!(bed.last().text, "Done.");
    bed.answer(T0 + 2 * DAY, false, vec![tell("w1", "Go on.")]);
    for _ in 0..5 {
        bed.wait(3 * MINUTE);
        assert_eq!(bed.todo(), []);
    }
    assert_eq!(bed.asks.len(), 1);
    assert!(bed.withdrawn.is_empty());
    let idle = SessionState::Done;
    assert_eq!(bed.shown(true, idle), MissionState::NeedsYou);
    let midnight = (T0 / DAY + 1) * DAY;
    let until = Some(midnight);
    let waits = MissionState::WaitingForUsage { until };
    assert_eq!(bed.shown(false, idle), waits);

    // On Saturday, the oldest of the seven days no longer counts.
    bed.now = midnight;
    bed.uses([0, 112, 0, 0, 0, 0, 0]);
    assert_eq!(bed.withdrawn, [LIMIT]);
    assert!(bed.starts("w3") && bed.starts("w4"));
    assert!(bed.types_into(W1) && bed.types_into(W2));
    assert!(bed.log.iter().any(|e| e.text.contains("What waited goes")));
    assert_eq!(bed.asks.len(), 1);
}

#[test]
fn the_person_raises_the_limit_and_the_work_goes_on() {
    for words in ["Raise it to 1,000", "800", " 1,200 fuel"] {
        let mut bed = Bed::full();
        bed.act(Author::Chat, start("Do more.")).unwrap();
        assert_eq!(bed.todo(), []);
        if words.starts_with("Raise") {
            bed.chooses(words);
        } else {
            bed.types(words);
        }
        let digits = words.replace(|c: char| !c.is_ascii_digit(), "");
        assert_eq!(bed.mission.limit, digits.parse().ok());
        assert!(bed.starts("w3"), "{words}");
        assert_eq!(bed.asks.len(), 1);
    }
}

#[test]
fn a_limit_that_is_still_too_low_asks_again() {
    let mut bed = Bed::full();
    bed.types("510");
    let question = &bed.asks.last().unwrap();
    assert!(question.question.contains("used 512 of its 510 fuel"));
    assert_eq!(question.choices[0], "Raise it to 1,020");
    assert_eq!(bed.asks.len(), 2);
    assert!(bed.holds());
    // For the manager, that is no news.
    bed.wait(WRITING);
    assert_eq!(bed.manager.turn, None);
}

#[test]
fn a_person_who_chose_to_wait_isnt_asked_about_that_limit_again() {
    let mut bed = Bed::full();
    bed.chooses("Wait");
    bed.wait(WRITING);
    assert!(bed.holds());
    assert_eq!(bed.manager.turn, None, "there is nothing to think about");
    // The mission goes on, and is at its limit again a day later.
    for _ in 0..2 {
        bed.now += DAY;
        bed.uses([0, 112, 0, 0, 0, 0, 0]);
        assert!(!bed.holds());
        bed.uses([388, 112, 0, 0, 0, 0, 0]);
        assert!(bed.holds());
    }
    assert_eq!(bed.asks.len(), 1);
    // Another limit is another question.
    bed.sets(Some(400));
    assert_eq!(bed.asks.len(), 2);
    bed.sets(Some(500));
    assert_eq!(bed.asks.len(), 3);
}

#[test]
fn a_question_that_nobody_answered_comes_back_with_the_limit() {
    let mut bed = Bed::full();
    // Dismissed. Only the log says so.
    let closed = format!("Go on?\n\n{NO_ANSWER}");
    bed.write(Author::Person, EntryKind::Answer, &closed);
    bed.wait(HOUR);
    assert_eq!(bed.asks.len(), 1);
    bed.now += DAY;
    bed.uses([0, 112, 0, 0, 0, 0, 0]);
    bed.uses([388, 112, 0, 0, 0, 0, 0]);
    assert_eq!(bed.asks.len(), 2);
}

#[test]
fn a_mission_can_be_paused_at_its_limit() {
    let mut bed = Bed::full();
    bed.chooses("Pause the mission");
    assert_eq!(bed.mission.status, Status::Paused);
    assert!(!bed.holds());
    // It is still at its limit when it goes on, so the question comes back.
    bed.set(Status::Active);
    assert!(bed.holds());
    assert_eq!(bed.asks.len(), 2);
}

#[test]
fn words_that_are_no_number_are_for_the_manager() {
    for words in ["Wait", "Raise it to 900", "0", "-5", "Why so much?"] {
        let mut bed = Bed::full();
        bed.types(words);
        bed.wait(WRITING);
        assert_eq!(bed.mission.limit, Some(500), "{words}");
        assert_eq!(bed.manager.limit.waits_at, None, "{words}");
        assert_eq!(bed.turn().why, "The person answered.", "{words}");
    }
}

#[test]
fn an_answer_never_undoes_what_the_person_decided_after_it() {
    let mut bed = Bed::full();
    // Both are new at the next look.
    bed.choose(LIMIT, "Raise it to 1,000");
    bed.sets(Some(2_000));
    assert_eq!(bed.mission.limit, Some(2_000));
    // The answer counted once, also while the manager hasn't read it.
    bed.sets(Some(600));
    assert_eq!(bed.mission.limit, Some(600));

    let answers: [fn(&mut Bed); 2] = [
        |bed| bed.choose(LIMIT, "Raise it to 1,000"),
        |bed| bed.typed("1,000"),
    ];
    for answer in answers {
        let mut bed = Bed::full();
        answer(&mut bed);
        bed.sets(None);
        assert_eq!((bed.mission.limit, bed.holds()), (None, false));
    }
}

// [missions.limit]
#[test]
fn a_chat_that_wants_more_asks_the_person() {
    let mut bed = Bed::limited();
    bed.wishes(Limit::Fuel(800));
    let question = bed.asks.last().unwrap();
    assert_eq!(
        question.question,
        "The chat of this mission asks for a limit of 800 fuel in seven days. The limit is 500 \
         fuel, and it used 499 in the last seven days. You can also answer with another number."
    );
    assert_eq!(question.choices, ["Raise it to 800", "Keep 500"]);
    assert_eq!(bed.mission.limit, Some(500));
    bed.chooses("Keep 500");
    assert_eq!((bed.mission.limit, &bed.manager.turn), (Some(500), &None));
    // That says nothing about the day on which the mission is at its limit.
    bed.uses([112, 0, 0, 0, 0, 0, 400]);
    assert_eq!(bed.asks.len(), 2);
    bed.wait(WRITING);
    bed.answer(T0 + 2 * DAY, false, Vec::new());

    // Under the same key, this one takes the place of the question about the limit.
    bed.wishes(Limit::Off);
    let question = bed.asks.last().unwrap();
    assert!(question.question.contains("asks to work without a limit."));
    assert_eq!(question.choices, ["Take the limit away", "Keep 500"]);
    bed.wait(HOUR);
    assert_eq!(bed.asks.len(), 3);
    bed.chooses("Take the limit away");
    assert_eq!((bed.mission.limit, bed.holds()), (None, false));

    // Nobody has to ask for less, or for a first limit.
    for limit in [None, Some(500)] {
        bed.mission.limit = limit;
        for fuel in [400, 500] {
            assert!(bed.view().wish(Limit::Fuel(fuel)).is_err());
        }
    }
    bed.mission.status = Status::Archived;
    let no = bed.view().wish(Limit::Fuel(800)).unwrap_err();
    assert!(no.contains("archived"), "{no}");
}

#[test]
fn a_wish_is_over_when_the_person_sets_a_limit() {
    let mut bed = Bed::limited();
    bed.wishes(Limit::Fuel(800));
    bed.sets(Some(900));
    assert_eq!(bed.withdrawn, [LIMIT]);
    assert_eq!(bed.asks.len(), 1);
    assert!(!bed.holds());
}

#[test]
fn a_worker_whose_pane_hasnt_opened_waits_and_leaves_the_folder() {
    let mut bed = Bed::checked();
    bed.mission.limit = Some(500);
    bed.seen.folder = Folder::Shared { taken: false };
    bed.uses([499, 0, 0, 0, 0, 0, 0]);
    bed.act(Author::Chat, start("Do more.")).unwrap();
    assert_eq!(bed.todo(), [open(W1, "w1", None)]);
    assert!(bed.in_folder());
    bed.uses([500, 0, 0, 0, 0, 0, 0]);
    assert_eq!(bed.todo(), []);
    assert!(!bed.in_folder(), "another mission may use the folder");
    // Rex may have the request, so the key stays the same.
    bed.sets(Some(900));
    assert_eq!(bed.todo(), [open(W1, "w1", None)]);

    // Now Rex had it, and Vapor stopped before it could note that.
    bed.does(W1, Doing::Working);
    bed.sets(Some(500));
    assert!(bed.holds());
    assert_eq!(bed.todo(), [open(W1, "w1", None)]);
    bed.opened(W1, Pane::Asked(W1.into()));
    assert_eq!(bed.worker("w1").stage, Stage::Open);
    assert_eq!(bed.todo(), []);
}

#[test]
fn a_pane_that_was_on_its_way_belongs_to_its_worker() {
    let mut bed = Bed::checked();
    bed.mission.limit = Some(500);
    bed.seen.folder = Folder::Shared { taken: false };
    bed.uses([499, 0, 0, 0, 0, 0, 0]);
    bed.act(Author::Chat, start("Do more.")).unwrap();
    assert_eq!(bed.todo(), [open(W1, "w1", None)]);
    // Rex is asked, and before it answers, the mission is at its limit.
    bed.uses([500, 0, 0, 0, 0, 0, 0]);
    assert_eq!(bed.worker("w1").stage, Stage::Queued);
    bed.does(W1, Doing::Opening);
    bed.opened(W1, Pane::Asked(W1.into()));
    assert!(bed.in_folder());
    bed.does(W1, Doing::Working);
    bed.look();
    let worker = bed.worker("w1");
    assert_eq!((&worker.stage, worker.panes), (&Stage::Open, 1));
    bed.finishes(W1, "t1", "Done.");
    bed.wait(REST);
    assert_eq!(bed.last().text, "Done.");
}

#[test]
fn text_that_isnt_typed_yet_waits_too() {
    let mut bed = Bed::limited();
    bed.act(Author::Chat, tell("w2", "Go on.")).unwrap();
    assert!(bed.types_into(W2));
    bed.uses([112, 0, 0, 0, 0, 0, 400]);
    assert_eq!(bed.todo(), []);
}

// A price that Vapor doesn't know never stops a mission by itself.
#[test]
fn only_what_is_known_counts_towards_the_limit() {
    let mut bed = Bed::limited();
    let mut week = week(bed.now, [499, 0, 0, 0, 0, 0, 0]);
    week.at_least = true;
    bed.seen.week = Some(week);
    bed.wait(HOUR);
    assert!(!bed.holds() && bed.asks.is_empty());
    week.days[0].0 += 1;
    bed.seen.week = Some(week);
    bed.wait(HOUR);
    let question = &bed.asks.last().unwrap().question;
    assert!(question.contains("used at least 500 of its 500 fuel"));
}

#[test]
fn a_mission_waits_for_the_first_count_after_a_restart() {
    // Until then nothing changes.
    let mut bed = Bed::full();
    bed.seen.week = None;
    bed.act(Author::Chat, start("Do more.")).unwrap();
    bed.wait(HOUR);
    assert!(bed.holds());
    assert_eq!((bed.todo(), bed.asks.len()), (Vec::new(), 1));

    let mut bed = Bed::limited();
    bed.seen.week = None;
    bed.act(Author::Chat, start("Do more.")).unwrap();
    assert!(bed.starts("w3"));
}

#[test]
fn a_mission_that_is_done_asks_only_when_there_is_more_to_do() {
    let mut bed = Bed::limited();
    bed.mission.done = true;
    bed.uses([112, 0, 0, 0, 0, 0, 400]);
    assert!(bed.holds() && bed.asks.is_empty());
    assert_eq!(
        (&bed.manager.turn, bed.last().kind),
        (&None, EntryKind::Note)
    );
    let idle = SessionState::Done;
    assert_eq!(bed.shown(false, idle), MissionState::Done);
    bed.edit("Do more.");
    bed.look();
    assert_eq!(bed.asks.len(), 1);
}

#[test]
fn a_schedule_keeps_one_run_for_the_day_after_the_limit() {
    let mut bed = Bed::full();
    bed.mission.every_secs = Some(HOUR);
    bed.mission.run_at = Some(bed.now + HOUR);
    for _ in 0..3 {
        bed.wait(HOUR);
    }
    assert_eq!((bed.manager.hired, bed.todo()), (3, Vec::new()));
    bed.sets(None);
    assert!(bed.starts("w3"));
}

#[test]
fn the_manager_cant_ask_or_withdraw_the_question_about_the_limit() {
    let mut bed = Bed::full();
    let acts = [
        Act::Withdraw { key: LIMIT.into() },
        Act::Ask {
            key: LIMIT.into(),
            question: "More?".into(),
            choices: Vec::new(),
        },
    ];
    for act in acts {
        assert!(bed.act(Author::Manager, act).is_err());
    }
}

#[test]
fn a_day_has_a_name_that_isnt_todays() {
    // It is Friday, 15 January, 8 am.
    let midnight = (T0 / DAY + 1) * DAY;
    assert_eq!(weekday(midnight, T0, 0), "Saturday");
    assert_eq!(weekday(midnight + 5 * DAY, T0, 0), "Thursday");
    assert_eq!(weekday(midnight + 6 * DAY, T0, 0), "22 Jan");
    // The clocks change on the way there.
    assert_eq!(weekday(midnight - HOUR, T0, 0), "Saturday");
    assert_eq!(weekday(midnight + HOUR, T0, 0), "Saturday");
    // In Halifax it is Friday, 4 am.
    let there = midnight + 4 * HOUR;
    assert_eq!(weekday(there, T0, -4 * 3_600), "Saturday");
    let full = Full {
        limit: 1_500,
        until: there,
    };
    let words = "At its limit of 1,500 fuel until Saturday.";
    assert_eq!(full.words(T0, -4 * 3_600), words);
}

proptest! {
    #[test]
    fn the_limit_comes_back_from_the_words_of_its_choice(fuel in 1..=u32::MAX) {
        let mut entry = Entry {
            seq: 1,
            at: T0,
            author: Author::Person,
            kind: EntryKind::Answer,
            text: "Go on?".into(),
            session: None,
            key: Some(serde_json::json!([LIMIT, raise(Limit::Fuel(fuel))]).to_string()),
        };
        let chosen = reply(&entry);
        prop_assert!(format!("{chosen:?}").ends_with(&format!("Fuel({fuel})))")), "{chosen:?}");
        entry.key = Some(serde_json::json!([LIMIT, null, grouped(fuel)]).to_string());
        let typed = reply(&entry);
        prop_assert_eq!(format!("{typed:?}"), format!("Some(Set({fuel}))"));
    }

    #[test]
    fn the_next_limit_leaves_room_for_half_of_this_one(
        limit in 1..=1_000_000_u32,
        over in 0..=3_000_000_u32,
    ) {
        let used = limit + over;
        let more = more(limit, used);
        prop_assert!(more.is_multiple_of(limit));
        prop_assert!((used + limit / 2..=used + 2 * limit).contains(&more));
    }

    #[test]
    fn a_mission_goes_on_at_the_first_midnight_that_leaves_room(
        limit in 1..2_000_u32,
        days in prop::array::uniform7(0..700_u32),
    ) {
        let week = week(T0, days);
        let after = |at: Secs| {
            let left = week.days.iter().filter(|(_, ends)| *ends > at);
            left.map(|(used, _)| used).sum::<u128>().div_ceil(FUEL)
        };
        let limit_parts = u128::from(limit);
        match week.until(limit) {
            None => prop_assert!(after(T0) < limit_parts),
            Some(until) => {
                prop_assert!(after(until) < limit_parts);
                prop_assert!(after(until - DAY) >= limit_parts);
            }
        }
    }
}

// Temporary: it fails on purpose and prints which tests notice when a rule is off.
#[test]
fn every_rule_off() {
    const RULES: &[&str] = &[
        "",
        "settles",
        "says it once",
        "set needs a limit",
        "wish more",
        "archived",
    ];
    let tests: &[(&str, fn())] = &[
        (
            "a_mission_at_its_limit_starts_nothing_and_asks_the_person_once",
            a_mission_at_its_limit_starts_nothing_and_asks_the_person_once,
        ),
        (
            "the_person_raises_the_limit_and_the_work_goes_on",
            the_person_raises_the_limit_and_the_work_goes_on,
        ),
        (
            "a_limit_that_is_still_too_low_asks_again",
            a_limit_that_is_still_too_low_asks_again,
        ),
        (
            "a_person_who_chose_to_wait_isnt_asked_about_that_limit_again",
            a_person_who_chose_to_wait_isnt_asked_about_that_limit_again,
        ),
        (
            "a_question_that_nobody_answered_comes_back_with_the_limit",
            a_question_that_nobody_answered_comes_back_with_the_limit,
        ),
        (
            "a_mission_can_be_paused_at_its_limit",
            a_mission_can_be_paused_at_its_limit,
        ),
        (
            "words_that_are_no_number_are_for_the_manager",
            words_that_are_no_number_are_for_the_manager,
        ),
        (
            "an_answer_never_undoes_what_the_person_decided_after_it",
            an_answer_never_undoes_what_the_person_decided_after_it,
        ),
        (
            "a_chat_that_wants_more_asks_the_person",
            a_chat_that_wants_more_asks_the_person,
        ),
        (
            "a_wish_is_over_when_the_person_sets_a_limit",
            a_wish_is_over_when_the_person_sets_a_limit,
        ),
        (
            "a_worker_whose_pane_hasnt_opened_waits_and_leaves_the_folder",
            a_worker_whose_pane_hasnt_opened_waits_and_leaves_the_folder,
        ),
        (
            "a_pane_that_was_on_its_way_belongs_to_its_worker",
            a_pane_that_was_on_its_way_belongs_to_its_worker,
        ),
        (
            "text_that_isnt_typed_yet_waits_too",
            text_that_isnt_typed_yet_waits_too,
        ),
        (
            "only_what_is_known_counts_towards_the_limit",
            only_what_is_known_counts_towards_the_limit,
        ),
        (
            "a_mission_waits_for_the_first_count_after_a_restart",
            a_mission_waits_for_the_first_count_after_a_restart,
        ),
        (
            "a_mission_that_is_done_asks_only_when_there_is_more_to_do",
            a_mission_that_is_done_asks_only_when_there_is_more_to_do,
        ),
        (
            "a_schedule_keeps_one_run_for_the_day_after_the_limit",
            a_schedule_keeps_one_run_for_the_day_after_the_limit,
        ),
        (
            "the_manager_cant_ask_or_withdraw_the_question_about_the_limit",
            the_manager_cant_ask_or_withdraw_the_question_about_the_limit,
        ),
        (
            "a_day_has_a_name_that_isnt_todays",
            a_day_has_a_name_that_isnt_todays,
        ),
        (
            "the_limit_comes_back_from_the_words_of_its_choice",
            the_limit_comes_back_from_the_words_of_its_choice,
        ),
        (
            "the_next_limit_leaves_room_for_half_of_this_one",
            the_next_limit_leaves_room_for_half_of_this_one,
        ),
        (
            "a_mission_goes_on_at_the_first_midnight_that_leaves_room",
            a_mission_goes_on_at_the_first_midnight_that_leaves_room,
        ),
    ];
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let mut said = String::new();
    for rule in RULES {
        vapor_proto::home::OFF.with(|off| off.set(rule));
        let failed = tests
            .iter()
            .filter(|(_, test)| std::panic::catch_unwind(test).is_err());
        let failed: Vec<_> = failed
            .map(|(name, _)| &name[..name.len().min(48)])
            .collect();
        said += &format!("rule {rule:?}: {} {}\n", failed.len(), failed.join(", "));
    }
    vapor_proto::home::OFF.with(|off| off.set(""));
    std::panic::set_hook(hook);
    panic!("no failure, only the table:\n{said}");
}
