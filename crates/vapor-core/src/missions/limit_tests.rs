// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A mission with a limit, played forward by hand.

use super::*;
use crate::missions::limit::{COUNT, LIMIT, more, raise, reply};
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
        unsure: false,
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
        let words = limit.map_or(Limit::Off, Limit::Fuel).logged();
        self.write(Author::Person, EntryKind::Decision, &words);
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

// [missions.limit] [queue.changed] Quoting a setting does not supersede an answer.
#[test]
fn a_worker_instruction_cannot_replace_a_limit_answer() {
    for (decision, expected) in [
        ("Told w1: Took the limit away.", 1_000),
        (
            "Wrote to the mission m-docs: Explain this. Set the limit to 500 fuel in seven days.",
            1_000,
        ),
        (
            "Changed the title. Set the limit to 500 fuel in seven days. Set auto-stop when done.",
            500,
        ),
    ] {
        let mut bed = Bed::full();
        bed.choose(LIMIT, "Raise it to 1,000");
        bed.write(Author::Person, EntryKind::Decision, decision);
        bed.look();
        assert_eq!(bed.mission.limit, Some(expected), "{decision}");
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

    // An answer that would raise the newer limit is older all the same.
    for answer in ["Raise it to 1,000", "Take the limit away", "Wait"] {
        let mut bed = Bed::full();
        bed.choose(LIMIT, answer);
        bed.sets(Some(600));
        let limit = &bed.manager.limit;
        assert_eq!((bed.mission.limit, limit.waits_at), (Some(600), None));
        bed.choose(LIMIT, "Raise it to 1,000");
        bed.look();
        assert_eq!(bed.mission.limit, Some(1_000));
    }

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
    // Less than a whole fuel is still missing.
    week.days[0].0 += FUEL - 1;
    bed.seen.week = Some(week);
    bed.wait(HOUR);
    assert!(!bed.holds() && bed.asks.is_empty());
    week.days[0].0 += 1;
    bed.seen.week = Some(week);
    bed.wait(HOUR);
    assert_eq!(bed.asks.len(), 1);
    let question = &bed.asks[0].question;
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

    // It may have reached its limit right before, also when a start was planned already.
    let mut bed = Bed::limited();
    bed.act(Author::Chat, start("Do more.")).unwrap();
    assert!(bed.starts("w3"));
    let week = bed.seen.week.take();
    bed.look();
    assert_eq!(bed.todo(), []);
    bed.act(Author::Chat, start("Do that, too.")).unwrap();
    bed.act(Author::Chat, tell("w2", "Go on.")).unwrap();
    bed.look();
    assert_eq!((bed.todo(), bed.asks.len()), (Vec::new(), 0));
    bed.seen.week = week;
    bed.look();
    assert!(bed.starts("w3") && bed.starts("w4") && bed.types_into(W2));

    // Without a limit there is nothing to wait for.
    let mut bed = Bed::limited();
    (bed.mission.limit, bed.seen.week) = (None, None);
    bed.act(Author::Chat, start("Do more.")).unwrap();
    assert!(bed.starts("w3"));
}

const GO_ON: &str = "Go on without the count";

impl Bed {
    /// Vapor has started again and can't count.
    fn uncounted(mut self) -> Self {
        (self.seen.week, self.seen.count_fails) = (None, true);
        self.look();
        self
    }

    /// Vapor can count again.
    fn counts(&mut self, days: [u32; 7]) {
        self.seen.count_fails = false;
        self.uses(days);
    }

    fn answers(&mut self, choice: &str) {
        self.choose(COUNT, choice);
        self.look();
    }
}

// [missions.limit]
#[test]
fn a_mission_that_nobody_can_count_says_so_once_and_the_person_lets_it_go_on() {
    let mut bed = Bed::limited();
    bed.act(Author::Chat, start("Do more.")).unwrap();
    let mut bed = bed.uncounted();
    let [question] = &bed.asks[..] else {
        panic!("{:?}", bed.asks);
    };
    assert_eq!(question.key, COUNT);
    assert_eq!(
        question.question,
        "Vapor can't count what this mission used, so it may be at its limit. No worker starts or \
         gets more work until Vapor can count again. Go on without the count, wait, or pause?"
    );
    assert_eq!(question.choices, [GO_ON, "Wait", "Pause the mission"]);
    bed.act(Author::Chat, tell("w2", "Go on.")).unwrap();
    bed.wait(HOUR);
    assert_eq!((bed.asks.len(), bed.starts("w3")), (1, false));
    assert!(!bed.types_into(W2));

    bed.answers(GO_ON);
    assert!(bed.starts("w3") && bed.types_into(W2));
    assert_eq!(
        bed.manager.turn, None,
        "the manager has nothing to do for that"
    );
    // The answer holds until Vapor counts again, also after another start of the daemon.
    bed.seen.count_fails = false;
    bed.wait(HOUR);
    bed.act(Author::Chat, start("And this.")).unwrap();
    assert!(bed.starts("w3"));
    assert_eq!(bed.asks.len(), 1);
    // Then the limit counts, and the next failure is another question.
    bed.counts([500, 0, 0, 0, 0, 0, 0]);
    assert!(bed.holds());
    assert_eq!(bed.asks.last().unwrap().key, LIMIT);
    bed.counts([499, 0, 0, 0, 0, 0, 0]);
    assert!(!bed.holds());
    let bed = bed.uncounted();
    assert_eq!(bed.asks.last().unwrap().key, COUNT);
    assert_eq!(bed.asks.len(), 3);
}

#[test]
fn a_person_can_wait_for_the_count_or_pause() {
    let mut bed = Bed::limited().uncounted();
    bed.act(Author::Chat, start("Do more.")).unwrap();
    bed.answers("Wait");
    bed.wait(HOUR);
    assert_eq!((bed.asks.len(), bed.starts("w3")), (1, false));
    bed.counts([1, 0, 0, 0, 0, 0, 0]);
    assert!(bed.starts("w3"));

    // The question is over with the count, a pause, and the limit.
    let over = |bed: &Bed| bed.withdrawn.iter().any(|key| key == COUNT);
    let mut bed = Bed::limited().uncounted();
    bed.counts([1, 0, 0, 0, 0, 0, 0]);
    assert!(over(&bed));
    let mut bed = Bed::limited().uncounted();
    bed.act(Author::Chat, start("Do more.")).unwrap();
    bed.sets(None);
    assert!(over(&bed) && bed.starts("w3"));
    let mut bed = Bed::limited().uncounted();
    bed.answers("Pause the mission");
    assert_eq!(bed.mission.status, Status::Paused);
    assert!(over(&bed));
}

#[test]
fn a_mission_at_its_limit_stays_there_until_its_day_also_without_a_count() {
    let mut bed = Bed::full().uncounted();
    let until = bed.manager.limit.full.unwrap().until;
    bed.wait(until - bed.now - 1);
    assert!(bed.holds());
    assert_eq!(bed.asks.len(), 1, "the question about the limit");
    bed.wait(1);
    assert!(!bed.holds());
    assert_eq!(bed.asks.last().unwrap().key, COUNT);
    assert!(bed.withdrawn.iter().any(|key| key == LIMIT));

    // One that is done has nothing to ask for.
    let mut bed = Bed::limited();
    bed.mission.done = true;
    let bed = bed.uncounted();
    assert_eq!((bed.asks.len(), bed.todo()), (0, Vec::new()));
}

#[test]
fn only_a_choice_answers_the_question_about_the_count() {
    let asked = "mission/m-1/ask/fuel-count";
    assert!(unclear(asked, "go on").is_some());
    assert!(unclear("mission/m-1/ask/fuel-limit", "go on").is_none());
}

// Trail can be silent for long, and a price that nobody knows stops no mission by itself.
#[test]
fn without_prices_only_what_held_a_mission_before_holds_it() {
    let unsure = |now| Week {
        at_least: true,
        unsure: true,
        ..week(now, [0; 7])
    };
    let mut bed = Bed::limited();
    bed.seen.week = Some(unsure(bed.now));
    bed.act(Author::Chat, start("Do more.")).unwrap();
    assert!(bed.starts("w3"));

    let mut bed = Bed::full();
    bed.seen.week = Some(unsure(bed.now));
    bed.wait(HOUR);
    assert!(bed.holds());
    // The person's word counts all the same.
    bed.sets(Some(400));
    assert!(bed.holds());
    bed.chooses("Raise it to 1,000");
    assert_eq!((bed.mission.limit, bed.holds()), (Some(1_000), false));

    // So does the day that the question named.
    let mut bed = Bed::full();
    let until = bed.manager.limit.full.unwrap().until;
    bed.seen.week = Some(unsure(until - 1));
    bed.wait(until - bed.now - 1);
    assert!(bed.holds());
    bed.wait(1);
    assert!(!bed.holds());
}

#[test]
fn a_limit_is_a_clear_number() {
    for (words, fuel) in [
        ("500", 500),
        (" 1500 ", 1_500),
        ("1,500", 1_500),
        ("12,500", 12_500),
        ("1,234,567", 1_234_567),
    ] {
        assert_eq!(Limit::read(words), Some(fuel), "{words}");
        assert_eq!(unclear("mission/m-1/ask/fuel-limit", words), None);
    }
    for words in [
        "10,5",
        "1,50",
        "1500,000",
        "0,500",
        ",500",
        "500,",
        "1,,500",
        "10.5",
        "1.000",
        "0",
        "+5",
        "-5",
        "$5",
        "4294967296",
        "1 000",
    ] {
        assert_eq!(Limit::read(words), None, "{words}");
        let say = unclear("mission/m-1/ask/fuel-limit", words);
        assert!(
            say.is_some_and(|say| say.contains("whole number")),
            "{words}"
        );
    }
    assert_eq!(Limit::read(""), None);
    // The manager reads an answer in words, and other questions take any answer.
    assert_eq!(
        unclear("mission/m-1/ask/fuel-limit", "Go on until 5 pm."),
        None
    );
    assert_eq!(unclear("mission/m-1/ask/size", "10,5"), None);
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
    for key in [LIMIT, COUNT] {
        let ask = Act::Ask {
            key: key.into(),
            question: "More?".into(),
            choices: Vec::new(),
        };
        for act in [Act::Withdraw { key: key.into() }, ask] {
            assert!(bed.act(Author::Manager, act).is_err());
        }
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
    // [missions.limit] [missions.stop] Policy edits can share a log entry.
    #[test]
    fn a_setting_can_share_a_decision_but_a_quotation_cannot_change_it(
        fuel in proptest::option::of(1..=u32::MAX),
        max_checks in proptest::option::of(1..=u32::MAX),
        until in proptest::option::of(1..=u64::MAX),
        off in any::<bool>(),
    ) {
        use vapor_proto::missions::{AutoStop, StopPolicy};
        let limit = fuel.map_or(Limit::Off, Limit::Fuel).logged();
        let stop = AutoStop::logged_policy((!off).then_some(StopPolicy { max_checks, until }));
        let both = format!("Changed the title. {limit} {stop}");
        let quote = format!("Told w1: Explain this change. {both}");
        for (line, limits, stops) in [
            (limit, true, false),
            (stop, false, true),
            (both, true, true),
            (quote, false, false),
        ] {
            prop_assert_eq!(Limit::is_logged(&line), limits);
            prop_assert_eq!(AutoStop::is_logged(&line), stops);
        }
    }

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
        part in 0..FUEL,
    ) {
        let mut week = week(T0, days);
        week.days[0].0 += part;
        let after = |at: Secs| {
            let left = week.days.iter().filter(|(_, ends)| *ends > at);
            left.map(|(used, _)| used).sum::<u128>()
        };
        let limit_parts = u128::from(limit) * FUEL;
        match week.until(limit) {
            None => prop_assert!(after(T0) < limit_parts),
            Some(until) => {
                prop_assert!(after(until) < limit_parts);
                prop_assert!(after(until - DAY) >= limit_parts);
            }
        }
    }
}

#[path = "pacing_tests.rs"]
mod pacing;
