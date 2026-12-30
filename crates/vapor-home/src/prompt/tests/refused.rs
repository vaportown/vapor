// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A prompt that Vapor couldn't start comes back into the empty box, whatever list is open there.
//! It never runs into what somebody types, and a stray Enter doesn't send it.

use super::connections::set_connection_default;
use super::draft::{all_words, listing};
use super::openrouter::Offers;
use super::*;
use crate::keys::Input;
use crate::link::FromDaemon;
use crate::paint::Canvas;
use crate::saved::Saved;
use crate::screen::{Effect, Screen, with_prompt};
use crate::theme::Theme;
use std::sync::{Arc, OnceLock};
use vapor_proto::home::HomeEvent;

const WHY: &str = "Rex isn't running.";

impl Try {
    /// The model, the level, and Ultra of the next start.
    fn chosen(&self) -> String {
        names::words(&self.prompt.pick.choice(&self.home))
    }
}

// [prompt.start] [prompt.models] [screen.widths]
#[test]
fn a_prompt_refused_behind_the_open_list_is_back_with_its_own_choice() {
    for cols in [36, 40, 54, 60, 80, 120] {
        for tall in [false, true] {
            for closes in ["tab", "esc", "enter"] {
                let what = format!("{cols}, tall: {tall}, {closes}");
                let mut t = Try::new();
                t.cx.width = Margins::of(cols).width;
                t.cx.tall = tall;
                t.press("@sol space @high space enter tab");
                assert!(listing(&t) && t.text().is_empty(), "{what}");
                t.refuse(WHY);
                assert!(matches!(t.prompt.under, Under::Models(_)), "{what}");
                assert_eq!((t.text(), &*t.chosen()), (TEXT, "Sol high"), "{what}");
                let shown = all_words(&t);
                for words in ["Fix the flaky upload test", WHY, "Sol"] {
                    assert!(shown.contains(words), "{what}: no {words} in {shown}");
                }
                assert!(!shown.contains("comes back"), "{what}: {shown}");
                t.press(closes);
                assert!(!listing(&t), "{what}");
                assert_eq!((t.text(), &*t.chosen()), (TEXT, "Sol high"), "{what}");
                assert!(all_words(&t).contains(WHY), "{what}: {}", all_words(&t));
                assert_eq!(t.starts().len(), 1, "{what}");
                // Sent again as it was, it is the same start.
                t.press("enter");
                let starts = t.starts();
                assert_eq!(starts[1..], starts[..1], "{what}");
            }
        }
    }
}

// [prompt.start] [prompt.models]
#[test]
fn a_model_picked_meanwhile_stays_and_esc_leads_to_the_prompts_own() {
    for (picks, picked) in [
        ("down", "Astra persistent"),
        ("left", "Fable max"),
        ("shift+tab", "Opus max Ultra"),
        ("down enter /effort enter left", "Astra max"),
        ("u", "Opus max Ultra"),
        ("2", "Fable max"),
    ] {
        for (closes, wanted) in [("tab", picked), ("enter", picked), ("esc", "Sol high")] {
            let what = format!("{picks}, {closes}");
            let mut t = Try::new();
            t.press("@sol space @high space enter tab");
            t.press(picks);
            assert_eq!(t.chosen(), picked, "{what}");
            t.refuse(WHY);
            assert!(matches!(t.prompt.under, Under::Models(_)), "{what}");
            assert_eq!((t.text(), &*t.chosen()), (TEXT, picked), "{what}");
            t.press(closes);
            assert_eq!((t.text(), &*t.chosen()), (TEXT, wanted), "{what}");
            t.press("enter");
            let starts = t.starts();
            let (first, again) = (&starts[0], &starts[1]);
            assert_eq!((&again.1, &*again.2), (&first.1, wanted), "{what}");
            assert_eq!(again.0 == first.0, closes == "esc", "{what}");
        }
    }
}

/// A pick in a list that is closed again was for the next prompt.
// [prompt.start] [prompt.models]
#[test]
fn a_prompt_has_its_own_model_if_the_list_was_closed_before_it_returns() {
    for (picks, picked) in [("down", "Astra persistent"), ("left", "Fable max")] {
        for closes in ["tab", "enter"] {
            let what = format!("{picks}, {closes}");
            let mut t = Try::new();
            t.press("@sol space @high space enter tab");
            t.press(picks);
            t.press(closes);
            assert!(!listing(&t), "{what}");
            assert_eq!((t.text(), &*t.chosen()), ("", picked), "{what}");
            t.refuse(WHY);
            assert_eq!((t.text(), &*t.chosen()), (TEXT, "Sol high"), "{what}");
            t.press("enter");
            let starts = t.starts();
            assert_eq!(starts[1..], starts[..1], "{what}");
        }
    }
}

/// The highlight can pass other models and end where it was.
// [prompt.start] [prompt.models]
#[test]
fn a_highlight_that_moved_away_and_back_picks_nothing() {
    for moves in ["down up", "up down", "right left", "u u"] {
        let mut t = Try::new();
        t.press("@sol space @high space enter tab");
        let opened = t.chosen();
        t.press(moves);
        assert!(listing(&t), "{moves}");
        assert_eq!(t.chosen(), opened, "{moves}");
        t.refuse(WHY);
        assert_eq!((t.text(), &*t.chosen()), (TEXT, "Sol high"), "{moves}");
        t.press("tab enter");
        let starts = t.starts();
        assert_eq!(starts[1..], starts[..1], "{moves}");
    }
}

/// The list opens without the model that somebody found in OpenRouter before.
// [prompt.start] [prompt.models]
#[test]
fn another_model_from_openrouter_is_a_pick_but_the_open_list_alone_is_none() {
    for (picks, stays) in [("", false), ("2", true)] {
        let mut t = Try::new();
        crate::sample::name_models(&mut t.home);
        let found = |id: &str| Choice {
            openrouter_model: Some(id.to_owned().try_into().unwrap()),
            target: Target::Model(Family::OpenRouter),
            effort: None,
            ultra: false,
            folder: None,
            login: None,
        };
        t.home.choices.recent = ["lab/first", "lab/coder"].map(found).into();
        t.press("@sol space @high space enter tab 1 enter");
        assert_eq!(t.chosen(), "lab/first");
        t.press("tab");
        t.press(picks);
        let picked = t.chosen();
        assert_eq!(picked == "lab/coder", stays, "{picked}");
        t.refuse(WHY);
        let wanted = if stays { &*picked } else { "Sol high" };
        assert_eq!((t.text(), &*t.chosen()), (TEXT, wanted));
        t.press("esc");
        assert_eq!((t.text(), &*t.chosen()), (TEXT, "Sol high"));
    }
}

/// A paid default names a model too, but nobody has chosen that one yet.
// [prompt.start] [prompt.models]
#[test]
fn the_model_of_a_default_that_waits_for_a_choice_is_a_pick_too() {
    let mut t = Try::new();
    t.home.choices.connections = crate::sample::connections().choices.connections;
    set_connection_default(&mut t, 0, false);
    t.home.choices.personal.home = Some(Client::Codex);
    t.home.choices.default.target = Target::Model(Family::Astra);
    t.press("@sol space @high space enter tab");
    assert!(t.prompt.pick.unselected(&t.home));
    let opened = t.chosen();
    let astra = Tap(Hit::Pick(Word::Target(Target::Model(Family::Astra))).tap());
    t.prompt.tap(&astra, &t.home, &t.cx);
    assert!(!t.prompt.pick.unselected(&t.home));
    assert_eq!(t.chosen(), opened);
    t.refuse(WHY);
    assert_eq!((t.text(), &*t.chosen()), (TEXT, &*opened));
    t.press("esc");
    assert_eq!((t.text(), &*t.chosen()), (TEXT, "Sol high"));
}

/// Another login for the same model is a choice too.
// [prompt.start] [prompt.models]
#[test]
fn a_login_picked_meanwhile_stays_and_esc_leads_to_the_prompts_own() {
    let mut t = Try::new();
    t.press("enter tab");
    let login = Tap(Hit::Login("claude-a".into()).tap());
    t.prompt.tap(&login, &t.home, &t.cx);
    t.refuse(WHY);
    assert_eq!((t.text(), &*t.chosen()), (TEXT, "Opus max"));
    assert_eq!(t.prompt.pick.login.as_deref(), Some("claude-a"));
    t.press("esc");
    assert_eq!(t.prompt.pick.login, None);
}

// [prompt.choice] [prompt.start]
#[test]
fn a_returned_prompt_waits_if_the_login_picked_in_the_list_disappears() {
    let mut t = Try::new();
    t.home.choices.recent = vec![Choice {
        login: Some("claude-a".into()),
        ..Pick::default().choice(&t.home)
    }];
    t.press("@sol space @high space enter tab 1");
    assert_eq!(t.prompt.pick.login.as_deref(), Some("claude-a"));
    t.home.usage.logins.retain(|l| l.id != "claude-a");
    t.prompt.changed(&t.home, &t.cx);
    t.refuse(WHY);
    t.press("enter enter");
    assert_eq!(t.starts().len(), 1);
    assert_eq!(t.text(), TEXT);
    assert!(t.head().contains("unavailable"), "{}", t.head());
}

/// The highlight can stand on Ultra while a prompt comes back whose model has none.
// [prompt.start] [prompt.models]
#[test]
fn the_highlight_stays_on_something_that_the_prompts_own_model_has() {
    let on_ultra = |t: &Try| match &t.prompt.under {
        Under::Models(models) => models.on_ultra(),
        _ => panic!("no list"),
    };
    let mut t = Try::new();
    t.press("@carbon space @low space enter");
    t.press("/effort enter right");
    assert!(on_ultra(&t));
    t.refuse(WHY);
    assert_eq!((t.text(), &*t.chosen()), (TEXT, "Carbon low"));
    assert!(!on_ultra(&t));
}

// [prompt.start] [prompt.choice]
#[test]
fn a_prompt_that_comes_back_never_follows_its_words_into_another_folder() {
    let mut t = Try::empty();
    projects::enable(&mut t);
    t.paste("fix orchard.test");
    assert_eq!(folder(&t), projects::ORCHARD);
    // Somebody undoes the folder that the words brought.
    t.press("esc enter");
    t.refuse(WHY);
    assert_eq!((t.text(), &*folder(&t)), ("fix orchard.test", API));
    // Nor does it leave the one that they did bring, although it means nothing by now.
    let mut t = Try::empty();
    projects::enable(&mut t);
    t.paste("fix orchard.test");
    t.press("enter");
    t.home.choices.projects.clear();
    t.refuse(WHY);
    assert_eq!(folder(&t), projects::ORCHARD);
}

// [prompt.start] [prompt.choice]
#[test]
fn a_prompt_comes_back_in_its_own_folder() {
    for (picks, picked) in [("", "Sol max"), ("down", "Astra persistent")] {
        let mut t = Try::new();
        t.cx.tall = true;
        t.press("@sol space @site space enter tab");
        t.tap("~/src/site");
        t.tap("~/src/api");
        t.press(picks);
        assert_eq!(folder(&t), API);
        t.refuse(WHY);
        assert!(matches!(t.prompt.under, Under::Models(_)));
        assert_eq!((&*folder(&t), &*t.chosen()), (SITE, picked), "{picks}");
        t.press("esc");
        assert_eq!((&*folder(&t), &*t.chosen()), (SITE, "Sol max"), "{picks}");
        assert_eq!(t.text(), TEXT);
    }
}

/// The folders and the search are lists too, opened from the models or from an empty box.
// [prompt.start] [prompt.choice] [prompt.models] [screen.widths]
#[test]
fn a_prompt_comes_back_above_the_folders_and_the_search() {
    for cols in [40, 60, 80, 120] {
        for (opens, tap, escapes) in [
            ("@folder enter", None, 1),
            ("tab", Some("~/src/site"), 2),
            ("@openrouter enter", None, 1),
            ("tab", Some("Search OpenRouter"), 2),
        ] {
            let what = format!("{cols}: {opens}, {tap:?}");
            let answer = Arc::new(OnceLock::new());
            let mut t = Try::new();
            t.cx.width = Margins::of(cols).width;
            t.cx.tall = true;
            crate::sample::name_models(&mut t.home);
            t.prompt.openrouter.pending = Arc::downgrade(&answer);
            t.press("@sol space @site space enter");
            t.press(opens);
            if let Some(tap) = tap {
                t.tap(tap);
            }
            let open = mem::discriminant(&t.prompt.under);
            assert!(listing(&t) && t.text().is_empty(), "{what}");
            t.refuse(WHY);
            assert_eq!(mem::discriminant(&t.prompt.under), open, "{what}");
            assert_eq!(t.text(), TEXT, "{what}");
            let drawn = t.drawn(cols);
            assert!(
                drawn.contains("Fix the flaky upload test"),
                "{what}\n{drawn}"
            );
            // Letters still go to the search, and the time to read the reason runs out there.
            answer.set(Ok(Box::new(Offers))).unwrap();
            t.prompt.changed(&t.home, &t.cx);
            t.press("si");
            t.cx.now += 60;
            t.press("back");
            assert_eq!(t.text(), TEXT, "{what}");
            let searches = matches!(t.prompt.under, Under::OpenRouter(..));
            for n in 0..escapes {
                assert!(listing(&t), "{what}");
                t.press("esc");
                // Nobody could read the reason behind the search.
                let shown = all_words(&t);
                assert_eq!(shown.contains(WHY), searches && n == 0, "{what}: {shown}");
            }
            assert!(!listing(&t), "{what}");
            let own = (TEXT, "Sol max", SITE);
            assert_eq!((t.text(), &*t.chosen(), &*folder(&t)), own, "{what}");
            assert_eq!(t.starts().len(), 1, "{what}");
        }
    }
}

// [prompt.start] [prompt.models]
#[test]
fn the_reason_beside_an_open_list_never_names_the_key_that_closes_it() {
    let why = "The connection changed. Press Tab to review the connections.";
    for opens in ["", "tab", "@folder enter"] {
        let mut t = Try::new();
        t.cx.width = 160;
        t.press("enter");
        t.press(opens);
        t.refuse(why);
        let shown = all_words(&t);
        assert!(
            shown.contains("The connection changed."),
            "{opens}: {shown}"
        );
        assert_eq!(shown.contains("Press Tab"), opens.is_empty(), "{shown}");
        assert_eq!(t.text(), TEXT, "{opens}");
    }
    // A reason can be about nothing else. Then the usual words stay.
    let mut t = Try::new();
    t.press("enter tab");
    t.refuse("Press Tab to choose a connection.");
    let shown = all_words(&t);
    t.prompt.said = None;
    assert_eq!(all_words(&t), shown);
}

/// The one before it started, and Enter would have opened that.
// [prompt.start]
#[test]
fn the_last_row_is_about_the_prompt_that_came_back() {
    let mut t = Try::new();
    t.press("enter");
    t.paste("Then write the notes.");
    t.refuse(WHY);
    t.press("enter");
    t.reply(HomeReply::Started { id: "s2".into() });
    assert_eq!(t.text(), TEXT);
    // The reason has been there long enough.
    t.cx.now += 60;
    t.prompt.unsay(&t.cx);
    assert!(t.foot().ends_with("Enter start"), "{}", t.foot());
    t.press("enter");
    let starts = t.starts();
    assert_eq!(starts[2..], starts[..1]);
}

/// Vapor takes nobody who has a draft to a new question.
// [prompt.start] [queue.first]
#[test]
fn a_prompt_that_waits_is_a_draft_although_the_box_is_empty() {
    let mut t = Try::new();
    t.press("enter");
    assert!(!t.prompt.has_draft());
    let (why, say) = (Refusal::Rex, WHY.into());
    t.prompt
        .reply(HomeReply::Refused { why, say }, &t.home, &t.cx);
    assert_eq!((t.text(), t.prompt.has_draft()), ("", true));
    t.still();
    assert_eq!((t.text(), t.prompt.has_draft()), (TEXT, true));
}

/// Other words in the same place promise nothing.
// [prompt.start]
#[test]
fn only_its_reason_says_that_a_prompt_comes_back() {
    let mut t = Try::new();
    t.press("enter next ctrl+s");
    t.refuse(WHY);
    let promise = format!("{WHY} Your prompt comes back after this one.");
    assert_eq!(t.line(), promise);
    t.refuse("The settings are locked.");
    assert_eq!(t.line(), "The settings are locked.");
}

/// A screen with a prompt, its clock, and every start that it asked for.
struct Shown {
    screen: Screen,
    home: Home,
    rows: u16,
    ms: u64,
    starts: Vec<Asked>,
}

#[derive(Debug, Clone, PartialEq)]
struct Asked {
    number: u64,
    key: String,
    prompt: String,
    choice: String,
}

/// What the prompt keeps for the next screen.
#[derive(Debug, Clone, PartialEq)]
struct Kept {
    text: String,
    /// The prompts that didn't start and aren't back yet.
    unsent: Vec<String>,
    /// The starts without an answer.
    pending: usize,
}

impl Shown {
    fn new() -> Self {
        Self::with(None)
    }

    fn with(saved: Option<Saved>) -> Self {
        let mut screen = Screen::new(with_prompt(Prompt::default()), saved, None);
        screen.clock(NOW, 0);
        screen.resize(80, 24);
        let mut shown = Self {
            screen,
            home: sample(),
            rows: 24,
            ms: 0,
            starts: Vec::new(),
        };
        shown.hears();
        shown.wait(1_000);
        shown
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        self.rows = rows;
        self.screen.resize(cols, rows);
        self.turn();
    }

    /// The first frame of a new screen and the first turn of its loop.
    fn restart(&mut self) {
        let saved = self.screen.save(None);
        self.screen = Screen::new(with_prompt(Prompt::default()), Some(saved), None);
        self.screen.clock(NOW, 0);
        self.screen.resize(80, self.rows);
        self.screen.frame();
        self.starts.clear();
        self.ms = 1;
        self.turn();
    }

    /// The service says what it knows.
    fn hears(&mut self) {
        let home = HomeEvent::All(Box::new(self.home.clone()));
        self.screen.daemon(FromDaemon::Event(home), self.ms);
        self.turn();
    }

    /// Sessions and missions stand under the prompt.
    fn has_work(&mut self) {
        self.home = crate::sample::busy();
        self.home.needs.clear();
        self.wait(400);
        self.hears();
        self.wait(5_000);
    }

    /// What the loop does after everything that happens, until nothing more is due.
    fn turn(&mut self) {
        for _ in 0..5 {
            self.screen.settle(self.ms);
            self.screen.frame();
            for effect in self.screen.effects() {
                if let Effect::Ask(
                    number,
                    HomeRequest::Start {
                        key,
                        prompt,
                        choice,
                        ..
                    },
                ) = effect
                {
                    self.starts.push(Asked {
                        number,
                        key,
                        prompt,
                        choice: names::words(&choice),
                    });
                }
            }
            if self.screen.wake_at().is_none_or(|due| due > self.ms) {
                return;
            }
        }
        panic!("the loop never sleeps");
    }

    /// Presses these keys, each so many milliseconds after the one before.
    fn press(&mut self, words: &str, pause: u64) {
        for key in keys(words) {
            self.ms += pause;
            self.screen.input(Input::Key(key), self.ms);
            self.turn();
        }
    }

    fn paste(&mut self, text: &str) {
        self.screen.input(Input::Paste(text.into()), self.ms);
        self.turn();
    }

    fn wait(&mut self, ms: u64) {
        self.ms += ms;
        self.turn();
    }

    fn reply(&mut self, number: u64, reply: HomeReply) {
        self.screen
            .daemon(FromDaemon::Reply(number, reply), self.ms);
        self.turn();
    }

    fn refuse(&mut self, nth: usize) {
        let say = WHY.into();
        let why = Refusal::Rex;
        self.reply(self.starts[nth].number, HomeReply::Refused { why, say });
    }

    fn kept(&self) -> Kept {
        let saved = self.screen.saved_parts();
        let prompt = &saved["prompt"];
        let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
        let unsent = list(&prompt["unsent"]);
        let unsent = unsent.iter().map(|one| one[0]["prompt"].as_str().unwrap());
        let pending = [&prompt["pending"], &prompt["project_queue"]];
        Kept {
            text: prompt["field"]["text"].as_str().unwrap_or_default().into(),
            unsent: unsent.map(str::to_owned).collect(),
            pending: pending.into_iter().map(|starts| list(starts).len()).sum(),
        }
    }

    fn text(&self) -> String {
        self.kept().text
    }

    /// The model, the level, and Ultra in the heading.
    fn chosen(&self) -> String {
        let pick = &self.screen.saved_parts()["prompt"]["pick"];
        let pick: Pick = serde_json::from_value(pick.clone()).unwrap();
        names::words(&pick.choice(&self.home))
    }

    /// Every word on the screen.
    fn words(&mut self) -> String {
        let text = Canvas::new(self.screen.frame(), self.rows, &Theme::default());
        let text = text.grid.text();
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The box is empty and in view.
    fn boxed(&mut self) -> bool {
        !self.compares() && self.words().contains(HINT)
    }

    /// The comparison of layouts is open. Two of its pages show a copy of the whole screen.
    fn compares(&mut self) -> bool {
        let mut rows = self.screen.frame().rows.iter();
        rows.any(|row| row.key.starts_with("layout."))
    }

    /// The box has a row on the screen.
    fn in_view(&mut self) -> bool {
        !self.compares() && self.screen.frame().rows.iter().any(|r| r.key == "prompt")
    }

    /// Where a tap does this.
    fn cell(&mut self, does: &str) -> Option<(u16, u16)> {
        let does = |tap: &Option<Tap>| tap.as_ref().is_some_and(|tap| tap.0 == does);
        self.screen.frame().rows.iter().find_map(|row| {
            let spot = row.spots.iter().find(|spot| does(&spot.tap));
            let whole = does(&row.tap).then_some(row.margins.from);
            Some((spot.map(|spot| spot.x).or(whole)?, row.y))
        })
    }

    fn tap(&mut self, (col, row): (u16, u16)) {
        self.screen.input(Input::Tap { col, row }, self.ms);
        self.turn();
    }

    /// Taps what does this, if that is in view.
    fn tap_on(&mut self, does: &str) -> bool {
        let cell = self.cell(does);
        if let Some(cell) = cell {
            self.tap(cell);
        }
        cell.is_some()
    }

    fn tap_start(&mut self) -> bool {
        self.tap_on(&Hit::Start.tap())
    }

    fn reads(&self) -> bool {
        self.screen.reading_session().is_some()
    }

    /// A prompt went out, and one of [`PAGES`] is open now.
    fn behind(page: &str, (cols, rows): (u16, u16)) -> Self {
        let mut s = Self::new();
        s.resize(cols, rows);
        s.paste(TEXT);
        s.press("enter", 500);
        s.has_work();
        assert!(s.boxed(), "{}", s.words());
        if page == "mission" {
            for _ in 0..40 {
                if s.tap_on("mission m0") {
                    break;
                }
                s.press("down", 500);
            }
        } else {
            s.press(page, 500);
        }
        s.wait(500);
        assert!(!s.boxed(), "{page}, {cols}x{rows}: {}", s.words());
        let copies = page.starts_with("ctrl+o tab");
        assert_eq!(s.words().contains(HINT), copies, "{page}, {cols}x{rows}");
        s
    }

    /// Where this word starts on the screen.
    fn find(&mut self, word: &str) -> (u16, u16) {
        let text = Canvas::new(self.screen.frame(), self.rows, &Theme::default());
        let text = text.grid.text();
        let mut lines = text.lines().enumerate();
        let (y, line) = lines.find(|(_, line)| line.contains(word)).expect(word);
        let x = line[..line.find(word).unwrap()].chars().count();
        (x.try_into().unwrap(), y.try_into().unwrap())
    }

    /// Whether the list of models is open. A page can cover it, and a short window leaves out its
    /// heading.
    fn listing(&self) -> bool {
        let lines = self.screen.lines(Which::Prompt);
        lines.iter().any(|line| line.key == LIST)
    }

    /// One prompt was refused while somebody wrote the next one.
    fn refused_behind(next: &str) -> Self {
        let mut s = Self::new();
        s.paste(TEXT);
        s.press("enter", 500);
        s.press(next, 50);
        s.refuse(0);
        assert_eq!((&*s.text(), s.kept().unsent.len()), (next, 1));
        let promise = format!("{WHY} Your prompt comes back after this one.");
        let words = s.words();
        assert!(words.contains(&promise), "{words}");
        s
    }
}

/// The question about a default covers the reason, which shows once somebody has answered.
// [prompt.start]
#[test]
fn a_prompt_comes_back_above_the_question_about_a_default() {
    for answer in ["esc", "enter"] {
        let mut s = Shown::new();
        s.paste(TEXT);
        s.press("enter", 500);
        s.home = crate::sample::connections();
        s.hears();
        s.wait(5_000);
        s.press("tab down ctrl+s", 500);
        s.refuse(0);
        s.wait(5_000);
        let words = s.words();
        let seen = ["Save default", TEXT.trim(), WHY].map(|part| words.contains(part));
        assert_eq!(seen, [true, true, false], "{words}");
        s.press(answer, 500);
        let words = s.words();
        let seen = ["Save default", TEXT.trim(), WHY].map(|part| words.contains(part));
        assert_eq!(seen, [false, true, true], "{answer}: {words}");
        assert_eq!((s.starts.len(), &*s.text()), (1, TEXT), "{answer}");
    }
}

/// Whatever empties the box, the prompt that waits comes back without any news from the service.
// [prompt.start]
#[test]
fn a_prompt_that_waits_comes_back_once_the_box_is_empty_and_the_keys_are_still() {
    for empties in [
        "back back back back",
        "ctrl+w",
        "ctrl+u",
        "home ctrl+k",
        "shift+home back",
        "shift+home ctrl+x",
        "ctrl+c",
        "enter",
    ] {
        let mut s = Shown::refused_behind("next");
        s.press(empties, 500);
        assert_eq!(s.text(), "", "{empties}");
        let due = s.screen.wake_at();
        assert!(due.is_some_and(|at| at <= s.ms + 400), "{empties}: {due:?}");
        s.wait(399);
        assert_eq!(s.text(), "", "{empties}: somebody may still type");
        let words = s.words();
        assert!(!words.contains("after this one"), "{empties}: {words}");
        s.wait(1);
        let words = s.words();
        assert!(words.contains(TEXT.trim()), "{empties}: {words}");
        let back = Kept {
            text: TEXT.into(),
            unsent: Vec::new(),
            pending: usize::from(empties == "enter"),
        };
        assert_eq!(s.kept(), back, "{empties}");
        // Nothing more is due, so the loop can sleep.
        let due = s.screen.wake_at();
        assert!(due.is_none_or(|at| at > s.ms), "{empties}: {due:?}");
    }
}

/// The refusal can come sooner than the first letter of the next prompt.
// [prompt.start]
#[test]
fn a_refusal_right_after_enter_never_mixes_two_prompts() {
    for pause in [0, 20, 390] {
        let refused = || {
            let mut s = Shown::new();
            s.paste(TEXT);
            s.press("enter", 500);
            s.wait(pause);
            s.refuse(0);
            assert_eq!((&*s.text(), s.words().contains(WHY)), ("", true));
            s
        };
        let mut s = refused();
        s.press("next", 5);
        s.wait(5_000);
        assert_eq!((&*s.text(), s.kept().unsent.len()), ("next", 1), "{pause}");
        assert!(s.words().contains("Your prompt comes back after this one."));
        // Nothing follows it.
        let mut s = refused();
        s.wait(400 - pause);
        assert_eq!((&*s.text(), s.words().contains(WHY)), (TEXT, true));
    }
}

// [prompt.start] [screen.guard]
#[test]
fn an_enter_for_something_else_never_sends_the_prompt_that_came_back() {
    // It comes back at the refusal, behind the open list, or after the prompt before it.
    let ways: [fn() -> Shown; 3] = [
        || {
            let mut s = Shown::new();
            s.paste(TEXT);
            s.press("enter", 500);
            s.wait(5_000);
            s.refuse(0);
            s
        },
        || {
            let mut s = Shown::new();
            s.paste(TEXT);
            s.press("enter tab", 500);
            s.wait(5_000);
            s.refuse(0);
            s
        },
        || {
            let mut s = Shown::refused_behind("next");
            s.press("ctrl+u", 500);
            s.wait(400);
            s
        },
    ];
    for (n, way) in ways.iter().enumerate() {
        for pause in [0, 100, 399] {
            for taps in [false, true] {
                let what = format!("{n}, {pause}, a tap: {taps}");
                let mut s = way();
                assert_eq!(s.text(), TEXT, "{what}");
                if taps {
                    s.wait(pause);
                    assert!(s.tap_start(), "{what}");
                } else {
                    s.press("enter", pause);
                }
                assert_eq!((s.starts.len(), &*s.text()), (1, TEXT), "{what}");
                // Nor does it close the list.
                assert_eq!(s.listing(), n == 1, "{what}");
            }
        }
        let mut s = way();
        if n == 1 {
            s.press("enter", 400);
            assert_eq!((s.starts.len(), &*s.text()), (1, TEXT), "{n}: the list's");
        }
        s.press("enter", 400);
        assert_eq!(s.text(), "", "{n}");
        assert_eq!(s.starts[1].key, s.starts[0].key, "{n}: the same start");
    }
}

/// It can come back while the highlight is somewhere else.
// [prompt.start] [screen.guard]
#[test]
fn an_enter_sends_the_prompt_that_came_back_only_once_it_was_in_view() {
    for (stays, sends) in [(0, false), (398, false), (399, true)] {
        let mut s = Shown::new();
        s.paste(TEXT);
        s.press("enter down", 500);
        s.wait(700);
        s.refuse(0);
        assert_eq!(s.text(), TEXT);
        s.wait(stays);
        s.press("esc", 0);
        s.press("enter", 1);
        assert_eq!(s.starts.len(), 1 + usize::from(sends), "{stays}");
        s.press("enter", 400);
        assert_eq!(s.starts.len(), 2, "{stays}");
    }
}

// [prompt.start] [screen.guard]
#[test]
fn time_with_the_prompt_out_of_view_does_not_count_toward_enter() {
    let mut s = Shown::new();
    s.paste(TEXT);
    s.press("enter tab", 500);
    s.wait(500);
    s.refuse(0);
    assert!(s.words().contains(TEXT.trim()));
    s.wait(1);
    s.resize(80, 1);
    assert!(!s.in_view(), "{}", s.words());
    s.wait(5_000);
    s.resize(80, 24);
    s.press("tab enter", 1);
    assert_eq!((s.starts.len(), &*s.text()), (1, TEXT));
    s.press("enter", 400);
    assert_eq!(s.starts.len(), 2);
}

/// How each page opens that covers the text of the prompt, and the keys back to it. Letters on
/// the first ones begin a prompt.
const PAGES: [(&str, &str); 10] = [
    ("?", ""),
    ("mission", ""),
    ("?", "esc"),
    ("? ctrl+b", "esc esc"),
    ("mission", "esc esc"),
    ("down enter", "esc esc"),
    ("ctrl+t", "esc"),
    ("ctrl+o", "esc"),
    // The screen before and after, with a copy of the box.
    ("ctrl+o tab", "esc esc"),
    ("ctrl+o tab tab", "esc esc"),
];
const SIZES: [(u16, u16); 3] = [(40, 24), (60, 30), (80, 30)];

/// Nobody would see it there, and the next words would run into it.
// [prompt.start] [screen.guard]
#[test]
fn a_prompt_waits_behind_a_page_until_its_box_is_in_view() {
    for ((page, closes), size) in PAGES.into_iter().flat_map(|page| SIZES.map(|s| (page, s))) {
        if closes.is_empty() {
            continue;
        }
        let what = format!("{page}, {size:?}");
        let mut s = Shown::behind(page, size);
        s.refuse(0);
        s.wait(5_000);
        assert_eq!((&*s.text(), s.kept().unsent.len()), ("", 1), "{what}");
        // An Enter on the way back is about nothing here.
        s.press(closes, 10);
        s.press("enter", 10);
        s.wait(399);
        assert_eq!((&*s.text(), s.starts.len()), ("", 1), "{what}");
        assert!(s.boxed(), "{what}: {}", s.words());
        s.wait(1);
        let words = s.words();
        let seen = [TEXT.trim(), WHY].map(|part| words.contains(part));
        assert_eq!(seen, [true, true], "{what}: {words}");
        s.press("enter", 399);
        assert_eq!((&*s.text(), s.starts.len()), (TEXT, 1), "{what}");
        s.press("enter", 400);
        assert_eq!((&*s.text(), s.starts.len()), ("", 2), "{what}");
    }
}

// [prompt.start]
#[test]
fn words_typed_from_a_page_never_run_into_the_prompt_that_waits_behind_it() {
    for ((page, closes), size) in PAGES.into_iter().flat_map(|page| SIZES.map(|s| (page, s))) {
        for pastes in [false, true] {
            let what = format!("{page}, {closes}, {size:?}, pastes: {pastes}");
            let mut s = Shown::behind(page, size);
            s.refuse(0);
            s.wait(5_000);
            s.press(closes, 10);
            if pastes {
                s.ms += 10;
                s.paste("Next task");
            } else {
                s.press("Next space task", 50);
            }
            assert_eq!(
                (&*s.text(), s.kept().unsent.len()),
                ("Next task", 1),
                "{what}"
            );
            s.press("enter", 500);
            assert_eq!(s.starts[1].prompt, "Next task", "{what}");
            s.wait(400);
            assert_eq!(s.text(), TEXT, "{what}");
            assert!(s.words().contains(TEXT.trim()), "{what}: {}", s.words());
        }
    }
}

/// The key that opens a page, or a window that gets smaller, can come right when the prompt is
/// about to come back.
// [prompt.start] [screen.guard]
#[test]
fn a_prompt_never_comes_back_into_a_box_that_is_just_going_out_of_view() {
    let small = |s: &mut Shown| {
        s.ms += 400;
        s.resize(80, 1);
    };
    let page = |s: &mut Shown| {
        s.press("enter", 400);
        assert!(s.reads(), "{}", s.words());
    };
    type Step = fn(&mut Shown);
    let covers: [(&str, Step, Step); 2] = [
        ("tab", small, |s| s.resize(80, 24)),
        ("down", page, |s| s.press("esc esc", 10)),
    ];
    for (goes, covers, uncovers) in covers {
        let mut s = Shown::new();
        s.paste(TEXT);
        s.press("enter", 500);
        s.has_work();
        s.press(goes, 500);
        s.refuse(0);
        assert_eq!((&*s.text(), s.boxed()), ("", true), "{goes}");
        covers(&mut s);
        assert_eq!((&*s.text(), s.boxed()), ("", false), "{goes}");
        s.wait(5_000);
        assert_eq!(s.text(), "", "{goes}");
        uncovers(&mut s);
        s.wait(400);
        assert_eq!(s.text(), TEXT, "{goes}");
        assert!(s.words().contains(TEXT.trim()), "{goes}: {}", s.words());
    }
}

/// The loop takes several events before it draws, so a page can open before anybody saw the prompt.
// [prompt.start] [screen.guard]
#[test]
fn an_enter_never_sends_a_prompt_that_came_back_right_before_a_page_opened() {
    for (goes, opens) in [("down", "enter"), ("tab", "ctrl+t"), ("tab", "ctrl+o")] {
        let mut s = Shown::new();
        s.paste(TEXT);
        s.press("enter", 500);
        s.has_work();
        s.press(goes, 500);
        s.refuse(0);
        s.ms += 400;
        s.screen.settle(s.ms);
        assert_eq!(s.text(), TEXT, "{opens}");
        let key = keys(opens).remove(0);
        s.screen.input_at(Input::Key(key), s.ms, s.ms);
        s.turn();
        s.wait(5_000);
        let words = s.words();
        assert!(!words.contains(TEXT.trim()), "{opens}: {words}");
        s.press("esc esc enter", 10);
        let words = s.words();
        assert!(words.contains(TEXT.trim()), "{opens}: {words}");
        assert_eq!((s.starts.len(), &*s.text()), (1, TEXT), "{opens}");
        s.press("enter", 400);
        assert_eq!((s.starts.len(), &*s.text()), (2, ""), "{opens}");
    }
}

// Until Esc, every letter belongs to the paste.
// [prompt.start] [screen.letters]
#[test]
fn a_prompt_waits_until_a_paste_that_stopped_halfway_has_ended() {
    let mut s = Shown::new();
    s.paste(TEXT);
    s.press("enter", 500);
    s.wait(5_000);
    s.screen.input(Input::PasteStopped("one".into()), s.ms);
    s.press("ctrl+c", 500);
    s.refuse(0);
    s.wait(5_000);
    assert_eq!(s.text(), "", "the rest can still come");
    s.press("t w o", 1);
    s.wait(5_000);
    assert_eq!(s.text(), "two");
    s.press("esc", 500);
    s.press("ctrl+c", 500);
    s.wait(5_000);
    assert_eq!(s.text(), TEXT);
}

/// Typing never waits, so a tap puts the cursor there at once.
// [prompt.start] [screen.tap]
#[test]
fn a_tap_into_the_prompt_that_came_back_never_waits() {
    let mut s = Shown::new();
    s.paste("Fix the upload.\nRun the tests.");
    s.press("enter", 500);
    s.wait(5_000);
    s.refuse(0);
    let tests = s.find("tests");
    s.tap(tests);
    s.press("new space", 50);
    assert_eq!(s.text(), "Fix the upload.\nRun the new tests.");
}

/// The return is one step to undo.
// [prompt.start]
#[test]
fn undo_leads_to_what_was_cleared_before_the_prompt_came_back() {
    let mut s = Shown::refused_behind("next");
    s.press("ctrl+u", 500);
    s.wait(400);
    assert_eq!(s.text(), TEXT);
    s.press("ctrl+z ctrl+z", 500);
    assert_eq!(s.text(), "next");
}

/// An open list can leave no row for the text. No key may stop working because of that.
// [prompt.start] [prompt.models] [screen.guard]
#[test]
fn a_prompt_comes_back_beside_or_after_an_open_list_in_every_window() {
    let sizes = [10, 20, 40, 60, 130]
        .into_iter()
        .flat_map(|cols| (1..25).map(move |rows| (cols, rows)));
    for ((cols, rows), text) in sizes.flat_map(|size| [1, 20].map(|n| (size, TEXT.repeat(n)))) {
        let what = format!("{cols}x{rows}, {}", text.len());
        let mut s = Shown::new();
        s.resize(cols, rows);
        s.paste(&text);
        s.press("enter tab", 500);
        s.wait(5_000);
        s.refuse(0);
        s.wait(5_000);
        // The cursor is at the end, so a narrow box shows only that.
        let seen = |s: &mut Shown| s.words().contains("test");
        assert_eq!(s.text() == text, seen(&mut s), "{what}: {}", s.words());
        // The list hears the key, and the prompt is back at the latest after that.
        s.press("enter", 0);
        s.wait(400);
        assert_eq!(s.starts.len(), 1, "{what}");
        assert_eq!((&s.text(), seen(&mut s)), (&text, true), "{what}");
        s.press("enter", 400);
        assert_eq!(s.starts.len(), 2, "{what}: {}", s.words());
    }
}

// [prompt.start] [prompt.models] [screen.widths]
#[test]
fn a_blank_line_at_the_cursor_never_hides_the_draft_above_the_list() {
    for (cols, rows) in [(36, 14), (40, 12), (60, 9), (80, 9), (120, 30)] {
        for refused in [false, true] {
            let mut s = Shown::new();
            s.resize(cols, rows);
            let text = "Fix the upload\n\n";
            s.paste(text);
            if refused {
                s.press("enter", 500);
            }
            s.press("tab", 500);
            s.wait(400);
            if refused {
                s.refuse(0);
            }
            let words = s.words();
            assert!(
                s.listing() && words.contains("upload"),
                "{cols}x{rows}: {words}"
            );
            assert_eq!(s.text(), text);
            s.press("esc x", 500);
            assert_eq!(s.text(), format!("{text}x"));
            assert_eq!(s.starts.len(), usize::from(refused));
        }
    }
}

// [prompt.start] [prompt.models] [screen.tap]
#[test]
fn tapping_the_line_above_the_list_edits_the_word_in_view() {
    let mut s = Shown::new();
    s.resize(40, 12);
    s.paste("Fix the upload\n\n\n");
    s.press("tab", 500);
    let here = s.find("upload");
    s.tap(here);
    s.press("new space", 500);
    assert_eq!(s.text(), "Fix the new upload\n\n\n");
    assert!(s.starts.is_empty());
}

/// Several of them come back in the order in which they went out.
// [prompt.start]
#[test]
fn the_oldest_prompt_comes_back_first() {
    let mut s = Shown::new();
    for words in ["one", "two", "three"] {
        s.press(words, 50);
        s.press("enter", 500);
    }
    s.press("four", 50);
    for nth in 0..3 {
        s.refuse(nth);
    }
    assert_eq!(s.kept().unsent, ["one", "two", "three"]);
    for words in ["one", "two", "three"] {
        s.press("ctrl+u", 500);
        s.wait(400);
        assert_eq!(s.text(), words);
    }
    assert_eq!((s.kept().unsent.len(), s.starts.len()), (0, 3));
}

/// Where Enter started it once, Enter starts it again.
// [prompt.start] [screen.guard]
#[test]
fn a_prompt_that_came_back_starts_in_the_smallest_window_too() {
    for (cols, rows) in [10, 20, 40, 60, 130]
        .into_iter()
        .flat_map(|cols| (1..12).map(move |rows| (cols, rows)))
    {
        let what = format!("{cols}x{rows}");
        let mut s = Shown::new();
        s.resize(cols, rows);
        s.paste(TEXT);
        s.press("enter", 500);
        assert_eq!(s.starts.len(), 1, "{what}");
        s.wait(500);
        s.refuse(0);
        assert_eq!(s.text(), TEXT, "{what}");
        s.press("enter", 399);
        assert_eq!(s.starts.len(), 1, "{what}");
        s.press("enter", 400);
        assert_eq!(s.starts.len(), 2, "{what}");
    }
}

// [prompt.models] [screen.tap]
#[test]
fn a_tap_can_pick_a_model_as_soon_as_tab_opens_the_list() {
    let mut s = Shown::new();
    s.resize(80, 30);
    s.paste(TEXT);
    s.press("tab", 500);
    let glm = Hit::Pick(Word::Target(Target::Model(Family::Glm))).tap();
    let own = s.chosen();
    assert!(s.tap_on(&glm));
    assert_ne!(s.chosen(), own);
    assert_eq!(s.text(), TEXT);
    assert!(s.starts.is_empty());
}

/// A prompt of several lines moves the open list down, maybe right under a finger.
// [prompt.start] [prompt.models] [screen.tap] [screen.guard]
#[test]
fn a_tap_right_after_the_open_list_moved_down_picks_nothing() {
    let glm = Hit::Pick(Word::Target(Target::Model(Family::Glm))).tap();
    let long = "Fix the upload.\nRun the tests.\nWrite the notes.\nThen stop.";
    for (text, moves) in [(long, true), (TEXT, false)] {
        for (pause, held) in [(0, true), (399, true), (400, false)] {
            let what = format!("moves: {moves}, {pause}");
            let mut s = Shown::new();
            s.resize(80, 30);
            s.paste(text);
            s.press("enter tab", 500);
            s.wait(5_000);
            let aimed = s.cell(&glm).expect("the list is open");
            s.refuse(0);
            assert_eq!(s.text(), text, "{what}");
            assert_eq!(s.cell(&glm) != Some(aimed), moves, "{what}");
            let own = s.chosen();
            s.wait(pause);
            s.tap(aimed);
            assert_eq!(s.chosen() == own, moves && held, "{what}");
            assert_eq!((s.starts.len(), &*s.text()), (1, text), "{what}");
        }
    }
}

/// Only the prompt that came back waits. Somebody else's Enter goes on.
// [screen.guard]
#[test]
fn a_prompt_that_comes_back_beside_a_list_never_holds_up_that_list() {
    let mut s = Shown::new();
    s.paste(TEXT);
    s.press("enter", 500);
    s.has_work();
    s.press("down", 500);
    s.wait(700);
    s.refuse(0);
    assert_eq!(s.text(), TEXT);
    assert!(s.words().contains(TEXT.trim()), "{}", s.words());
    s.press("enter", 1);
    assert!(s.reads(), "{}", s.words());
    assert_eq!(s.starts.len(), 1);
}

/// `u` switches Ultra in the list, unless more letters follow and it was the start of a prompt.
// [prompt.start] [screen.letters]
#[test]
fn letters_that_begin_the_next_prompt_never_run_into_the_one_that_comes_back() {
    let refused = || {
        let mut s = Shown::new();
        s.paste(TEXT);
        s.press("enter tab u", 500);
        s.refuse(0);
        assert_eq!(s.text(), "", "u may be the first letter of a prompt");
        s
    };
    let mut s = refused();
    s.press("se space it", 100);
    assert_eq!(s.text(), "use it");
    s.wait(5_000);
    assert_eq!((&*s.text(), s.kept().unsent.len()), ("use it", 1));
    s.press("enter", 0);
    assert_eq!(s.starts[1].prompt, "use it");
    s.wait(400);
    assert_eq!(s.text(), TEXT);
    // Nothing follows it.
    let mut s = refused();
    s.wait(599);
    assert_eq!(s.text(), "");
    s.wait(1);
    assert_eq!(s.text(), TEXT);
    let prompt = &s.screen.saved_parts()["prompt"]["pick"];
    assert_eq!(prompt["ultra"], true, "{prompt}");
}

/// The pointer can move or scroll before Vapor knows whether the first letter was a shortcut.
// [prompt.start] [screen.letters]
#[test]
fn moving_the_pointer_keeps_the_first_letter_of_the_next_prompt() {
    for scroll in [true, false] {
        let mut s = Shown::new();
        s.resize(240, 48);
        s.has_work();
        s.paste(TEXT);
        s.press("enter tab u", 500);
        s.refuse(0);
        let frame = s.screen.frame();
        let tile = frame
            .rows
            .iter()
            .find(|r| r.region == crate::layout::Region::Tiles)
            .expect("a session beside the prompt");
        let (col, row) = (tile.margins.from, tile.y);
        let action = if scroll {
            Input::Wheel { by: 1, col, row }
        } else {
            Input::Point { col, row }
        };
        s.ms += 10;
        s.screen.input(action, s.ms);
        s.wait(400);
        s.press("se space it", 10);
        assert_eq!(s.text(), "use it", "scroll: {scroll}");
        assert_eq!(s.kept().unsent, [TEXT.trim()]);
    }
}

/// Somebody sends one prompt and types the next one right away.
// [prompt.start]
#[test]
fn a_prompt_never_comes_back_between_two_keys() {
    for empties in ["enter", "ctrl+c", "ctrl+u"] {
        let mut s = Shown::refused_behind("next");
        s.press(empties, 500);
        for letter in ["t", "h", "i", "r", "d"] {
            s.press(letter, 300);
            // Something else has news meanwhile.
            s.screen.learned(s.ms);
            s.turn();
        }
        s.wait(5_000);
        assert_eq!(s.text(), "third", "{empties}");
        assert_eq!(s.kept().unsent, [TEXT.trim()], "{empties}");
    }
}

/// Two quick Ctrl+C clear the box and quit.
/// The next screen is new to whoever pressed the key.
// [prompt.start] [screen.restart] [screen.guard]
#[test]
fn quitting_keeps_the_prompt_that_did_not_start() {
    for (pause, sends) in [(0, false), (399, false), (400, true)] {
        let mut s = Shown::refused_behind("next");
        s.press("ctrl+c ctrl+c", 100);
        s.restart();
        assert_eq!((&*s.text(), s.boxed()), ("", true));
        s.wait(399);
        assert_eq!((&*s.text(), s.words().contains(WHY)), (TEXT, true));
        s.press("enter", pause);
        let left = if sends { "" } else { TEXT };
        assert_eq!((s.starts.len(), &*s.text()), (usize::from(sends), left));
    }
}

// [prompt.start] [screen.restart] [screen.guard]
#[test]
fn a_restart_before_the_first_frame_keeps_enter_from_sending_an_unread_draft() {
    let mut s = Shown::new();
    s.paste(TEXT);
    s.press("enter tab", 500);
    s.refuse(0);
    // The service asks for a restart between restoring the draft and painting it.
    s.ms += 400;
    s.screen.settle(s.ms);
    assert_eq!(s.text(), TEXT);
    s.restart();
    s.press("enter", 1);
    assert!(s.starts.is_empty());
    assert_eq!(s.text(), TEXT);
    // A second restart after reading the draft shouldn't delay Enter again.
    s.wait(400);
    s.restart();
    s.press("enter", 1);
    assert_eq!(s.starts.len(), 1);
    assert_eq!(s.starts[0].prompt, TEXT.trim());
}

/// What can happen while prompts go out and come back.
#[derive(Debug, Clone)]
enum Act {
    Keys(&'static str),
    /// Another prompt is written, or pasted into what is there.
    Paste,
    /// What does this gets a tap, if it is in view.
    Tap(String),
    /// The answer to the oldest start: whether it runs.
    Answer(bool),
    /// The service or a thread has news.
    Event,
    Learned,
    Wait(u64),
}

fn any_act() -> impl Strategy<Value = Act> {
    let keys = proptest::sample::select(vec![
        "enter",
        "enter",
        "enter",
        "tab",
        "tab",
        "esc",
        "down",
        "right",
        "shift+tab",
        "u",
        "1",
        "x",
        "space",
        "@",
        "back",
        "ctrl+u",
        "ctrl+c",
        "ctrl+z",
        "up",
        "ctrl+s",
        "?",
        // With another model than the default, or only on the way there and back.
        "tab down tab enter",
        "down up",
        "right left",
        // To a page, or from any page to the prompt.
        "down enter",
        "ctrl+t",
        "ctrl+o",
        "? ctrl+b",
        "esc esc enter",
    ]);
    let taps = [Hit::Start.tap(), "mission m0".to_owned()];
    prop_oneof![
        8 => keys.prop_map(Act::Keys),
        3 => Just(Act::Paste),
        2 => proptest::sample::select(taps.to_vec()).prop_map(Act::Tap),
        4 => proptest::sample::select(vec![true, false, false, false]).prop_map(Act::Answer),
        1 => Just(Act::Event),
        1 => Just(Act::Learned),
        4 => (0_u64..900).prop_map(Act::Wait),
    ]
}

#[derive(Debug, Clone)]
struct Walk {
    size: (u16, u16),
    /// Whether sessions and missions stand under the prompt.
    work: bool,
    acts: Vec<Act>,
}

fn any_walk() -> impl Strategy<Value = Walk> {
    let sizes = [
        (40, 12),
        (40, 24),
        (60, 30),
        (80, 9),
        (80, 24),
        (80, 50),
        (140, 40),
    ];
    let size = proptest::sample::select(sizes.to_vec());
    let acts = proptest::collection::vec(any_act(), 1..40);
    (size, any::<bool>(), acts).prop_map(|(size, work, acts)| Walk { size, work, acts })
}

fn no_prompt_is_lost(walk: Walk) -> Result<(), TestCaseError> {
    let mut s = Shown::new();
    s.resize(walk.size.0, walk.size.1);
    if walk.work {
        s.has_work();
    }
    let (mut written, mut answered) = (0, 0);
    // No prompt comes back before this.
    let mut still = 0;
    // The last prompt that came back, and when.
    let mut returned: Option<(String, u64)> = None;
    // The heading when the list opened, and the choice of each prompt that waits.
    let (mut opened, mut own) = (String::new(), Vec::new());
    // A letter counts a moment later.
    let mut letter = false;
    let acts = walk.acts.into_iter().flat_map(|act| match act {
        Act::Keys(keys) => keys.split(' ').map(Act::Keys).collect(),
        act => vec![act],
    });
    for act in acts {
        let before = s.kept();
        let what = format!("{act:?} at {}", s.ms);
        let listed = s.listing() && before.text.is_empty();
        let chosen = s.chosen();
        let mut refused = None;
        let by_hand = matches!(act, Act::Keys(_) | Act::Paste | Act::Tap(_));
        match act {
            Act::Keys(key) => {
                s.press(key, 30);
                letter = key == "u";
            }
            Act::Paste => {
                s.ms += 30;
                written += 1;
                s.paste(&format!("Prompt {written}. "));
            }
            Act::Tap(does) => {
                if !s.tap_on(&does) {
                    continue;
                }
            }
            Act::Answer(runs) => {
                let Some(start) = s.starts.get(answered).cloned() else {
                    continue;
                };
                answered += 1;
                let reply = if runs {
                    HomeReply::Started { id: "s0".into() }
                } else {
                    refused = Some(start.prompt);
                    own.push(start.choice);
                    HomeReply::Refused {
                        why: Refusal::Rex,
                        say: WHY.into(),
                    }
                };
                s.reply(start.number, reply);
            }
            Act::Event => s.hears(),
            Act::Learned => {
                s.screen.learned(s.ms);
                s.turn();
            }
            Act::Wait(ms) => s.wait(ms),
        }
        if by_hand {
            still = s.ms + 400;
        }
        let after = s.kept();
        if after.pending > before.pending {
            let read = returned.as_ref().is_none_or(|(text, since)| {
                !before.text.contains(text.trim()) || s.ms >= since + 400
            });
            prop_assert!(read, "{what} sent it unread");
        }
        // Every one that waited still waits, or it is the whole text of a box that was empty.
        let mut waited = before.unsent.clone();
        waited.extend(refused);
        if after.unsent != waited {
            prop_assert_eq!(&after.unsent[..], &waited[1..], "{}", what);
            prop_assert_eq!(after.text.trim_end(), &waited[0], "{}", what);
            prop_assert_eq!(&before.text, "", "{}", what);
            prop_assert!(s.ms >= still, "{what}: between two keys");
            prop_assert!(s.in_view(), "{what}: behind a page");
            // It has the model that it was sent with, unless the open list has another one.
            let own = own.remove(0);
            let picked = listed && chosen != opened;
            let wanted = if picked { chosen } else { own.clone() };
            prop_assert!(letter || s.chosen() == wanted, "{what}: not {wanted}");
            opened = own;
            // Up can leave the cursor on an earlier row. Compare the row at the saved cursor
            // with what the screen shows, even when the list leaves only one row for the text.
            let prompt = &s.screen.saved_parts()["prompt"];
            let saved = &prompt["again"]["field"];
            prop_assert_eq!(&prompt["field"]["at"], &saved["at"], "{}", what);
            prop_assert_eq!(&prompt["field"]["text"], &saved["text"], "{}", what);
            let mut field = Field::default();
            field.restore(saved.clone());
            let mut cx = Try::empty().cx;
            let rows = &s.screen.frame().rows;
            cx.width = rows
                .iter()
                .find(|r| r.key == "prompt")
                .unwrap()
                .margins
                .width;
            cx.rows = 1;
            let line = field.lines("prompt", HINT, &cx)[0].text();
            let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
            let words = s.words();
            prop_assert!(
                !line.is_empty() && words.contains(&line),
                "{what}: {line} is out of view in {words}"
            );
            returned = Some((waited[0].clone(), s.ms));
        } else if !listed && s.listing() && after.text.is_empty() {
            opened = s.chosen();
        }
        // An acting letter takes a little longer.
        if s.ms >= still + 200 && after.text.is_empty() && s.boxed() {
            prop_assert!(after.unsent.is_empty(), "{what}: {after:?}");
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]
    // [prompt.start]
    #[test]
    fn no_refused_prompt_is_lost_mixed_or_sent_unread(walk in any_walk()) {
        no_prompt_is_lost(walk)?;
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(3_000))]
    #[test]
    #[ignore = "It takes too long in a debug build. The speed test's build runs it."]
    fn no_refused_prompt_is_lost_on_thousands_of_walks(walk in any_walk()) {
        no_prompt_is_lost(walk)?;
    }
}
