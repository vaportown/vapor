// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A prompt that Vapor couldn't start comes back into the empty box, whatever list is open there.
//! It never runs into what somebody types, and a stray Enter doesn't send it.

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

/// A screen with a prompt, its clock, and every start that it asked for.
struct Shown {
    screen: Screen,
    ms: u64,
    starts: Vec<Asked>,
}

#[derive(Debug, Clone, PartialEq)]
struct Asked {
    number: u64,
    key: String,
    prompt: String,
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
        let home = HomeEvent::All(Box::new(sample()));
        screen.daemon(FromDaemon::Event(home), 0);
        let mut shown = Self {
            screen,
            ms: 1_000,
            starts: Vec::new(),
        };
        shown.turn();
        shown
    }

    /// What the loop does after everything that happens.
    fn turn(&mut self) {
        self.screen.settle(self.ms);
        self.screen.frame();
        for effect in self.screen.effects() {
            if let Effect::Ask(number, HomeRequest::Start { key, prompt, .. }) = effect {
                self.starts.push(Asked {
                    number,
                    key,
                    prompt,
                });
            }
        }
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

    /// Every word on the screen.
    fn words(&mut self) -> String {
        let text = Canvas::new(self.screen.frame(), 24, &Theme::default());
        let text = text.grid.text();
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The page with every key covers the prompt. Arrows scroll it.
    fn helps(&mut self) -> bool {
        self.words().contains(" ? KEYS ")
    }

    /// Taps what starts the prompt, if that is in view.
    fn tap_start(&mut self) -> bool {
        let start = Some(Tap(Hit::Start.tap()));
        let rows = &self.screen.frame().rows;
        let cell = rows.iter().find_map(|row| {
            let spot = row.spots.iter().find(|spot| spot.tap == start)?;
            Some((spot.x, row.y))
        });
        if let Some((col, row)) = cell {
            self.screen.input(Input::Tap { col, row }, self.ms);
            self.turn();
        }
        cell.is_some()
    }

    /// Opens the page of a session, which covers the prompt here.
    fn read_a_session(&mut self) {
        let mut home = crate::sample::busy();
        home.needs.clear();
        let home = HomeEvent::All(Box::new(home));
        self.screen.daemon(FromDaemon::Event(home), self.ms);
        self.wait(5_000);
        self.press("down enter", 500);
        assert!(self.screen.reading_session().is_some());
        let rows = &self.screen.frame().rows;
        assert!(rows.iter().all(|row| row.which != Which::Prompt));
    }

    /// Whether the list of models is open.
    fn listing(&mut self) -> bool {
        self.screen.frame().rows.iter().any(|row| row.key == LIST)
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
        let home = HomeEvent::All(Box::new(crate::sample::connections()));
        s.screen.daemon(FromDaemon::Event(home), s.ms);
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

/// It can come back while the highlight or a whole page is somewhere else.
// [prompt.start] [screen.guard]
#[test]
fn an_enter_sends_the_prompt_that_came_back_only_once_it_was_in_view() {
    for (away, back) in [("down", "esc"), ("?", "esc")] {
        for (stays, sends) in [(0, false), (399, away == "down"), (400, away == "down")] {
            let mut s = Shown::new();
            s.paste(TEXT);
            s.press("enter", 500);
            s.press(away, 500);
            assert_eq!(s.helps(), away == "?", "{}", s.words());
            s.wait(700);
            s.refuse(0);
            assert_eq!(s.text(), TEXT, "{away}");
            // Nobody sees it behind the page.
            s.wait(stays);
            s.press(back, 0);
            s.press("enter", 1);
            assert_eq!(s.starts.len(), 1 + usize::from(sends), "{away}, {stays}");
            s.press("enter", 400);
            assert_eq!(s.starts.len(), 2, "{away}, {stays}");
        }
    }
}

// [prompt.start] [screen.guard]
#[test]
fn an_enter_right_after_the_page_of_a_session_never_sends_the_prompt_that_came_back() {
    let mut s = Shown::new();
    s.paste(TEXT);
    s.press("enter", 500);
    s.read_a_session();
    s.refuse(0);
    s.wait(5_000);
    assert_eq!(s.text(), TEXT);
    // From the page to the sessions, and on to the prompt.
    s.press("esc esc enter", 10);
    assert!(s.words().contains(TEXT.trim()), "{}", s.words());
    assert_eq!(s.starts.len(), 1);
    s.press("enter", 400);
    assert_eq!(s.starts.len(), 2);
}

/// Only the prompt that came back waits. Somebody else's Enter goes on.
// [screen.guard]
#[test]
fn a_prompt_that_comes_back_behind_a_page_never_holds_up_that_page() {
    let mut s = Shown::new();
    s.paste(TEXT);
    s.press("enter", 500);
    s.wait(5_000);
    s.press("?", 0);
    s.wait(700);
    s.refuse(0);
    assert_eq!(s.text(), TEXT);
    // Enter closes the help.
    s.press("enter", 1);
    assert!(s.words().contains("Fix the flaky upload test"));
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
// [prompt.start] [screen.restart]
#[test]
fn quitting_keeps_the_prompt_that_did_not_start() {
    let mut s = Shown::refused_behind("next");
    s.press("ctrl+c ctrl+c", 100);
    let parts = s.screen.saved_parts();
    let saved = Saved::new(Some(sample()), parts, None);
    let s = Shown::with(Some(saved));
    assert_eq!(s.text(), TEXT);
}

/// What can happen while prompts go out and come back.
#[derive(Debug, Clone)]
enum Act {
    Keys(&'static str),
    /// Another prompt is written, or pasted into what is there.
    Paste,
    /// What starts the prompt gets a tap.
    Tap,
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
    ]);
    prop_oneof![
        8 => keys.prop_map(Act::Keys),
        3 => Just(Act::Paste),
        2 => Just(Act::Tap),
        4 => proptest::sample::select(vec![true, false, false, false]).prop_map(Act::Answer),
        1 => Just(Act::Event),
        1 => Just(Act::Learned),
        4 => (0_u64..900).prop_map(Act::Wait),
    ]
}

fn any_acts() -> impl Strategy<Value = Vec<Act>> {
    proptest::collection::vec(any_act(), 1..40)
}

fn no_prompt_is_lost(acts: Vec<Act>) -> Result<(), TestCaseError> {
    let mut s = Shown::new();
    let (mut written, mut answered) = (0, 0);
    let (mut keyed, mut returned) = (0, None);
    for act in acts {
        let before = s.kept();
        let what = format!("{act:?} at {}", s.ms);
        let mut refused = None;
        match act {
            Act::Keys(words) => {
                let scrolls = s.helps();
                s.press(words, 30);
                if !(scrolls && s.helps()) {
                    keyed = s.ms;
                }
            }
            Act::Paste => {
                s.ms += 30;
                keyed = s.ms;
                written += 1;
                s.paste(&format!("Prompt {written}."));
            }
            Act::Tap => {
                if s.tap_start() {
                    keyed = s.ms;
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
                    HomeReply::Refused {
                        why: Refusal::Rex,
                        say: WHY.into(),
                    }
                };
                s.reply(start.number, reply);
            }
            Act::Event => {
                let home = HomeEvent::All(Box::new(sample()));
                s.screen.daemon(FromDaemon::Event(home), s.ms);
                s.turn();
            }
            Act::Learned => {
                s.screen.learned(s.ms);
                s.turn();
            }
            Act::Wait(ms) => s.wait(ms),
        }
        let after = s.kept();
        // Every one that waited still waits, or it is the whole text of a box that was empty.
        let mut waited = before.unsent.clone();
        waited.extend(refused);
        if after.unsent != waited {
            prop_assert_eq!(&after.unsent[..], &waited[1..], "{}", what);
            prop_assert_eq!(after.text.trim_end(), &waited[0], "{}", what);
            prop_assert_eq!(&before.text, "", "{}", what);
            prop_assert!(s.ms >= keyed + 400, "{what}: between two keys");
            returned = Some(s.ms);
        }
        if s.ms >= keyed + 600 && after.text.is_empty() {
            prop_assert!(after.unsent.is_empty(), "{what}: {after:?}");
        }
        if after.pending > before.pending {
            prop_assert!(
                returned.is_none_or(|at| s.ms >= at + 400),
                "{what} sent it unread"
            );
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]
    // [prompt.start]
    #[test]
    fn no_refused_prompt_is_lost_mixed_or_sent_unread(acts in any_acts()) {
        no_prompt_is_lost(acts)?;
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(10_000))]
    #[test]
    #[ignore = "It takes too long in a debug build. The speed test's build runs it."]
    fn no_refused_prompt_is_lost_on_thousands_of_walks(acts in any_acts()) {
        no_prompt_is_lost(acts)?;
    }
}
