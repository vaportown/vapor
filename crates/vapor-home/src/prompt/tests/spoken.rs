// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Somebody speaks a prompt. The voice is a pretend one, which says what a test tells it, so no
//! microphone opens and no program runs.

use super::*;
use crate::keys::Input;
use crate::screen::{Effect, Screen, with_prompt};
use crate::voice::{State, Voice};

const LISTENS: &str = r#"{"is":"listening"}"#;
const OVER: &str = r#"{"is":"over"}"#;
const ASKS: &str = r#"{"is":"missing","language":"German","megabytes":600}"#;

/// A prompt with this text, and the voice that it hears.
fn heard(text: &str) -> (Try, Voice) {
    let voice = Voice::pretend();
    let mut t = Try::empty();
    t.prompt.voice = Dictation::new(voice.clone(), true);
    if !text.is_empty() {
        t.paste(text);
    }
    (t, voice)
}

/// The same after F2, with an open microphone.
fn listening(text: &str) -> (Try, Voice) {
    let (mut t, voice) = heard(text);
    t.press("f2");
    voice.say(LISTENS);
    (t, voice)
}

impl Try {
    /// The voice has something new, and the loop looks at it.
    fn hear(&mut self, voice: &Voice, line: &str) {
        voice.say(line);
        self.prompt.changed(&self.home, &self.cx);
        let wish = self.prompt.wants(&self.home, &self.cx);
        self.sent.extend(wish);
    }

    fn draft(&mut self, voice: &Voice, words: &str) {
        self.hear(voice, &json!({"is": "draft", "text": words}).to_string());
    }

    fn words(&mut self, voice: &Voice, words: &str) {
        self.hear(voice, &json!({"is": "words", "text": words}).to_string());
    }

    /// The text as it is drawn, with `( )` around what may still change.
    fn shown(&self) -> String {
        let rows = self.prompt.lines(&self.home, &self.cx);
        let words = rows[0].left.iter().map(|piece| match piece {
            Piece::Text { text, tone, .. } if *tone == Tone::Dim => format!("({text})"),
            Piece::Text { text, .. } => text.clone(),
            _ => String::new(),
        });
        words.collect()
    }

    fn prompts(&self) -> Vec<String> {
        self.starts().into_iter().map(|start| start.1).collect()
    }
}

#[test]
fn the_words_appear_where_the_cursor_is() {
    let (mut t, voice) = heard("Fix the upload in shop");
    t.press("ctrl+left ctrl+left f2");
    assert!(t.head().starts_with("● Voice  "), "{}", t.head());
    voice.say(LISTENS);
    assert!(t.head().starts_with("● Voice · 0:0"), "{}", t.head());
    assert!(t.head().ends_with("cla 62% lasts"), "{}", t.head());
    assert!(t.foot().ends_with("Space pause · Esc cancel · Enter start"));

    // What may still change is dim, and it isn't in the text yet.
    t.draft(&voice, "and at");
    assert_eq!(t.shown(), "Fix the upload (and at )in shop");
    assert_eq!(t.text(), "Fix the upload in shop");
    t.words(&voice, "and add a test,");
    assert_eq!(t.shown(), "Fix the upload and add a test, in shop");

    t.press("space");
    assert_eq!(voice.now().state, State::Paused);
    assert!(t.head().contains(" · paused"), "{}", t.head());
    assert!(t.foot().contains("Space resume"), "{}", t.foot());
    t.press("space");
    voice.say(LISTENS);
    t.words(&voice, "and then");
    assert_eq!(t.text(), "Fix the upload and add a test, and then in shop");

    // Esc takes all of it back, and the cursor stands where it stood.
    t.press("esc");
    assert_eq!(voice.now().state, State::Off);
    assert_eq!(t.text(), "Fix the upload in shop");
    assert_eq!(t.line(), "Ctrl+Z brings your words back.");
    t.press("x");
    assert_eq!(t.text(), "Fix the upload xin shop");
    t.press("back ctrl+z ctrl+z ctrl+z");
    assert_eq!(t.text(), "Fix the upload and add a test, and then in shop");
}

#[test]
fn enter_starts_after_the_last_words() {
    let (mut t, voice) = listening("");
    t.draft(&voice, "at a");
    t.press("enter");
    // The person reads it, so it stays in its place, and nothing starts without the end of it.
    assert_eq!((t.text(), t.sent.len()), ("at a", 0));
    assert!(t.head().starts_with("● Voice"), "{}", t.head());
    // Typed ahead, it belongs to the next prompt.
    t.press("Next");
    t.words(&voice, "Add a test.");
    t.words(&voice, "Then run it.");
    t.hear(&voice, OVER);
    assert_eq!(t.prompts(), ["Add a test. Then run it."]);
    assert_eq!(t.text(), "Next");
    assert!(t.head().starts_with("Claude"), "{}", t.head());
}

#[test]
fn a_word_that_nobody_said_starts_nothing() {
    let (mut t, voice) = listening("");
    t.draft(&voice, "no");
    t.press("enter");
    t.words(&voice, "");
    t.hear(&voice, OVER);
    assert_eq!((t.text(), t.sent.len()), ("", 0));

    // The words before it stay, and they are what Enter meant.
    let (mut t, voice) = listening("Fix it.");
    t.draft(&voice, "no");
    t.press("enter");
    t.words(&voice, "");
    t.hear(&voice, OVER);
    assert_eq!(t.prompts(), ["Fix it."]);

    // Nobody confirms it either way, so the person looks at the prompt first.
    let (mut t, voice) = listening("Fix it.");
    t.draft(&voice, "no");
    t.press("enter");
    t.hear(&voice, OVER);
    assert_eq!((t.text(), t.sent.len()), ("Fix it.", 0));
    assert!(!t.head().starts_with("● Voice"), "{}", t.head());
}

#[test]
fn a_problem_or_esc_after_enter_starts_nothing() {
    let (mut t, voice) = listening("");
    t.draft(&voice, "add a test");
    t.press("enter esc");
    t.words(&voice, "Add a test.");
    t.hear(&voice, OVER);
    assert_eq!((t.text(), t.sent.len()), ("Add a test.", 0));

    t.press("f2");
    voice.say(LISTENS);
    t.press("enter");
    t.words(&voice, "Run it.");
    t.hear(&voice, r#"{"is":"failed","why":"lost"}"#);
    if voice.now().state != State::Off {
        // This build doesn't know the line yet.
        voice.cancel();
    }
    assert_eq!((t.text(), t.sent.len()), ("Add a test. Run it.", 0));
}

#[test]
fn whoever_types_has_the_prompt_back_at_once() {
    let (mut t, voice) = listening("");
    t.draft(&voice, "at a test");
    t.press("; space so");
    assert_eq!(t.text(), "at a test; so");
    assert_eq!(voice.now().state, State::Finishing);
    assert!(t.head().starts_with("Claude"), "{}", t.head());
    assert!(t.foot().ends_with("Enter start"), "{}", t.foot());
    assert!(!t.foot().contains("Space"), "{}", t.foot());
    // The last words take the place of what stood there, and the cursor stays at the end.
    t.words(&voice, "Add a test");
    t.words(&voice, "today");
    t.press("on");
    assert_eq!(t.text(), "Add a test today; soon");
    t.hear(&voice, OVER);
    assert_eq!(t.text(), "Add a test today; soon");

    // Whoever corrects the draft knows better than the voice.
    let (mut t, voice) = listening("");
    t.draft(&voice, "at a test");
    t.press("back back back back tent");
    t.words(&voice, "Add a test.");
    t.hear(&voice, OVER);
    assert_eq!(t.text(), "at a tent");
}

#[test]
fn whatever_ends_the_voice_keeps_the_words() {
    type Does = fn(&mut Try);
    let ends: [(&str, Does); 6] = [
        ("Tab", |t| drop(t.press("tab"))),
        ("the editor", |t| {
            let text = "Fix it. Add a test".into();
            assert_eq!(t.press("ctrl+g"), Did::And(Then::Edit(text)));
        }),
        ("a paste", |t| t.paste("")),
        ("another part", |t| t.prompt.leave()),
        ("a tap in the text", |t| {
            let tap = Tap("row:0".into());
            assert_eq!(t.prompt.tap_at(&tap, 3, &t.home, &t.cx), Did::Done);
        }),
        ("an arrow", |t| drop(t.press("left"))),
    ];
    for (what, end) in ends {
        let (mut t, voice) = listening("Fix it.");
        t.draft(&voice, "Add a test");
        end(&mut t);
        assert_eq!(voice.now().state, State::Finishing, "{what}");
        assert_eq!(t.text(), "Fix it. Add a test", "{what}");
        t.words(&voice, "Add a test.");
        t.hear(&voice, OVER);
        assert_eq!(t.text(), "Fix it. Add a test.", "{what}");
        assert!(t.sent.is_empty(), "{what}");
    }
}

#[test]
fn a_question_before_a_download_takes_enter_and_esc() {
    let (mut t, voice) = heard("Fix it.");
    t.press("f2");
    t.hear(&voice, ASKS);
    let asks = "Download German for speech from Apple? It takes about 600 MB.";
    assert_eq!(t.line(), asks);
    assert!(
        t.foot().ends_with("Esc cancel · Enter download"),
        "{}",
        t.foot()
    );
    assert!(!t.foot().contains("Space"), "{}", t.foot());
    t.press("enter");
    assert_eq!(voice.now().state, State::Starting);
    assert!(t.sent.is_empty());
    t.hear(&voice, r#"{"is":"fetched","language":"German"}"#);
    assert_eq!(t.line(), "German for speech is here. Press F2 to speak.");
    assert_eq!(t.text(), "Fix it.");

    t.press("f2");
    t.hear(&voice, ASKS);
    t.press("esc");
    assert_eq!((voice.now().state, t.text()), (State::Off, "Fix it."));
    assert!(t.line().starts_with("Claude"), "{}", t.line());
}

#[test]
fn every_key_of_the_voice_takes_a_tap() {
    let (mut t, voice) = heard("Fix it.");
    t.tap("F2 voice");
    voice.say(LISTENS);
    t.tap("Space pause");
    assert_eq!(voice.now().state, State::Paused);
    t.tap("Space resume");
    voice.say(LISTENS);
    t.words(&voice, "Then test it.");
    t.tap("Esc cancel");
    assert_eq!((voice.now().state, t.text()), (State::Off, "Fix it."));
    t.press("f2");
    voice.say(LISTENS);
    t.words(&voice, "Then test it.");
    t.tap("Enter start");
    assert!(t.sent.is_empty());
    t.hear(&voice, OVER);
    assert_eq!(t.prompts(), ["Fix it. Then test it."]);
}

#[test]
fn the_command_speaks_and_nothing_shows_where_nobody_is_heard() {
    let (mut t, voice) = heard("");
    assert!(t.foot().contains("F2 voice"), "{}", t.foot());
    t.press("/");
    let drawn = t.drawn(80);
    assert!(drawn.contains("/voice    speak the prompt"), "{drawn}");
    t.press("vo enter");
    assert_eq!((voice.now().state, t.text()), (State::Starting, ""));

    let mut t = Try::empty();
    assert!(!t.foot().contains("F2"), "{}", t.foot());
    t.press("/vo");
    assert!(!t.drawn(80).contains("/voice "), "{}", t.drawn(80));
    assert_eq!(t.text(), "/vo");
    assert_eq!(t.press("f2"), Did::Pass);
}

#[test]
fn a_prompt_that_did_not_start_waits_until_nobody_speaks() {
    let (mut t, voice) = heard("Fix it.");
    t.press("enter f2");
    voice.say(LISTENS);
    t.refuse("Rex isn't running.");
    assert_eq!(t.text(), "");
    t.press("esc");
    t.prompt.changed(&t.home, &t.cx);
    assert_eq!(t.text(), "Fix it.");
}

/// The level moves, but no word does, and none of them is cut.
#[test]
fn no_width_cuts_a_word_of_the_voice() {
    let words = "● Voice ≋ · Space pause resume Esc cancel ↵ Enter start download paused listening \
                 claude-opus-5-6 Opus 5.6 max with Ultra Claude A cla 62% lasts";
    let whole: HashSet<&str> = words.split_whitespace().collect();
    for motion in [true, false] {
        for line in [None, Some(LISTENS), Some(ASKS)] {
            for paused in [false, true] {
                let (mut t, voice) = heard("");
                t.prompt.voice = Dictation::new(voice.clone(), motion);
                t.press("f2");
                if let Some(line) = line {
                    voice.say(line);
                }
                if paused {
                    voice.pause();
                }
                for width in 27..=120 {
                    t.cx.width = width;
                    let lines = t.lines();
                    for row in [&lines[0], lines.last().unwrap()] {
                        let text = row.text();
                        let cells = picker::width(&row.left) + picker::width(&row.right);
                        assert!(cells <= width.into(), "{width}: {text}");
                        for word in text.split_whitespace() {
                            let known = whole.contains(word)
                                || word.starts_with("0:0")
                                || word.chars().all(|c| ('▁'..='█').contains(&c));
                            assert!(known, "{width}: {word} in {text}");
                        }
                    }
                    assert!(t.foot().contains("Esc cancel"), "{width}: {}", t.foot());
                }
            }
        }
    }
}

#[test]
fn f2_speaks_from_anywhere_and_a_new_vapor_waits_for_the_end() {
    let voice = Voice::pretend();
    let parts = with_prompt(Prompt::default().with_voice(voice.clone(), true));
    let saved = crate::saved::Saved::new(Some(crate::sample::busy()), serde_json::Map::new(), None);
    let mut screen = Screen::new(parts, Some(saved), None);
    screen.clock(NOW, 0);
    screen.resize(80, 40);
    let press = |screen: &mut Screen, code, ms| {
        screen.input(Input::Key(Key::plain(code)), ms);
    };
    press(&mut screen, Code::Down, 1_000);
    press(&mut screen, Code::F2, 3_000);
    assert_eq!(voice.now().state, State::Starting);
    voice.say(LISTENS);
    screen.learned(3_500);
    assert!(screen.restart_at() > 3_500, "a restart would cut them off");
    press(&mut screen, Code::Enter, 5_000);
    voice.say(r#"{"is":"words","text":"Fix it."}"#);
    voice.say(OVER);
    screen.learned(5_300);
    assert_eq!(screen.restart_at(), 0);
    screen.prepare();
    let starts = screen
        .effects()
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::Ask(_, HomeRequest::Start { prompt, .. }) => Some(prompt),
            _ => None,
        });
    assert_eq!(starts.collect::<Vec<_>>(), ["Fix it."]);
}

#[derive(Debug, Clone)]
enum Act {
    Type,
    Press(&'static str),
    Draft(String),
    Words(String),
    Say(&'static str),
}

fn act() -> impl Strategy<Value = Act> {
    let words = || proptest::string::string_regex("[a-z ,.]{0,12}").unwrap();
    let keys = ["f2", "space", "enter", "left", "home", "shift+tab", "tab"];
    prop_oneof![
        4 => Just(Act::Type),
        5 => proptest::sample::select(keys.to_vec()).prop_map(Act::Press),
        3 => words().prop_map(Act::Draft),
        3 => words().prop_map(Act::Words),
        3 => proptest::sample::select(vec![LISTENS, OVER, ASKS]).prop_map(Act::Say),
    ]
}

proptest! {
    /// Somebody types an `X` now and then while the voice hears words, corrects them, and ends.
    #[test]
    fn no_typed_letter_gets_lost_while_somebody_speaks(acts in proptest::collection::vec(act(), 0..40)) {
        let (mut t, voice) = heard("");
        let mut typed = 0;
        for act in acts {
            match act {
                Act::Type => {
                    t.press("X");
                    typed += 1;
                }
                Act::Press(key) => drop(t.press(key)),
                Act::Draft(words) => t.draft(&voice, &words),
                Act::Words(words) => t.words(&voice, &words),
                Act::Say(line) => t.hear(&voice, line),
            }
            for width in [30, 75] {
                t.cx.width = width;
                t.lines();
            }
            let next = t.prompt.voice.typed_ahead();
            let queued = t.prompt.asks.iter().filter_map(|ask| match ask {
                Ask::Start(start) => Some(start.prompt.clone()),
                _ => None,
            });
            let all: String = queued.chain([t.text().to_owned(), next.to_owned()]).collect();
            prop_assert_eq!(all.matches('X').count(), typed, "{}", all);
        }
    }
}
