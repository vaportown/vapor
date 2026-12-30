// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Somebody speaks a prompt. The voice is a pretend one, which says what a test tells it, so no
//! microphone opens and no program runs.

use super::*;
use crate::keys::Input;
use crate::paint::Canvas;
use crate::screen::{Effect, Screen, with_prompt};
use crate::theme::Theme;
use crate::voice::{State, Voice};

const LISTENS: &str = r#"{"is":"listening"}"#;
const OVER: &str = r#"{"is":"over"}"#;
const ASKS: &str = r#"{"is":"missing","language":"German","megabytes":600}"#;
const LOST: &str = r#"{"is":"failed","why":"lost"}"#;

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

/// The ways to select "fix" in "fix foo bar", with the cursor at either end of it.
const FIX: [&str; 2] = [
    "ctrl+a shift+right shift+right shift+right",
    "ctrl+a right right right shift+left shift+left shift+left",
];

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

/// Space takes only a whole name, so "@me" in a sentence stays text there.
// [prompt.voice]
#[test]
fn letters_that_are_no_whole_name_change_no_choice_when_somebody_speaks() {
    let spoken_after = |typed| {
        let (mut t, voice) = heard("");
        t.press(typed);
        t.press("f2");
        voice.say(LISTENS);
        t.words(&voice, "Fix it.");
        t.press("enter");
        t.hear(&voice, OVER);
        let (_, text, choice) = t.starts().remove(0);
        (text, choice)
    };
    let (_, usual) = spoken_after("");
    let seen = ["ask space @me", "ask space @"].map(spoken_after);
    let text = ["ask @me Fix it.", "ask @Fix it."];
    assert_eq!(seen, text.map(|text| (text.to_owned(), usual.clone())));
}

#[test]
fn the_words_appear_where_the_cursor_is() {
    let (mut t, voice) = heard("Fix the upload in shop");
    t.press("ctrl+left ctrl+left f2");
    assert!(t.head().starts_with("● Voice  "), "{}", t.head());
    voice.say(LISTENS);
    assert!(t.head().starts_with("● Voice · 0:0"), "{}", t.head());
    assert!(t.head().ends_with("cla 62% to reset"), "{}", t.head());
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

// [prompt.voice] [screen.tap]
#[test]
fn tapping_a_row_that_disappeared_keeps_the_shorter_dictation() {
    let (mut t, voice) = listening("");
    t.draft(&voice, &"sentence ".repeat(30));
    let rows = t.prompt.lines(&t.home, &t.cx);
    let tap = rows
        .into_iter()
        .filter_map(|row| row.tap)
        .find(|tap| Field::row_of(tap).is_some_and(|at| at > 2))
        .expect("a second row of dictated words");
    voice.say(r#"{"is":"draft","text":"ok"}"#);
    assert_eq!(t.prompt.tap_at(&tap, 0, &t.home, &t.cx), Did::Done);
    assert_eq!(t.text(), "ok");
    assert!(t.starts().is_empty());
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

// [prompt.voice]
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

    // Nobody confirms it either way, so it stays, and the person looks at the prompt first.
    let (mut t, voice) = listening("Fix it.");
    t.draft(&voice, "no");
    t.press("enter");
    t.hear(&voice, OVER);
    assert_eq!((t.text(), t.sent.len()), ("Fix it. no", 0));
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
    t.hear(&voice, LOST);
    assert_eq!((t.text(), t.sent.len()), ("Add a test. Run it.", 0));
}

/// A screen with a prompt that somebody speaks into, 40 rows high.
fn screen(voice: &Voice) -> Screen {
    let parts = with_prompt(Prompt::default().with_voice(voice.clone(), true));
    let saved = crate::saved::Saved::new(Some(crate::sample::busy()), serde_json::Map::new(), None);
    let mut screen = Screen::new(parts, Some(saved), None);
    screen.clock(NOW, 0);
    screen.resize(80, 40);
    screen
}

fn started(screen: &mut Screen) -> Vec<String> {
    screen.prepare();
    let prompt = |effect| match effect {
        Effect::Ask(_, HomeRequest::Start { prompt, .. }) => Some(prompt),
        _ => None,
    };
    screen.effects().into_iter().filter_map(prompt).collect()
}

fn written(screen: &Screen) -> String {
    let saved = screen.saved_parts();
    let text = saved["prompt"]["field"]["text"].as_str();
    text.unwrap_or_default().to_owned()
}

// [prompt.voice]
#[test]
fn what_comes_after_enter_belongs_to_the_next_prompt() {
    let words = |t: &mut Try, voice: &Voice| {
        t.words(voice, "Fix it.");
        t.hear(voice, OVER);
    };
    // Up brings back an older prompt, and that one doesn't start a second time.
    let (mut t, voice) = heard("Delete the old logs");
    t.press("enter");
    t.reply(HomeReply::Started { id: "s1".into() });
    t.press("f2");
    voice.say(LISTENS);
    t.press("enter up up");
    assert_eq!(t.text(), "", "the text stays as it was at Enter");
    words(&mut t, &voice);
    assert_eq!(t.prompts(), ["Delete the old logs", "Fix it."]);
    assert_eq!(t.text(), "Delete the old logs");

    // A paste keeps its names for the next prompt, too.
    let (mut t, voice) = listening("");
    let choice = t.prompt.pick.choice(&t.home);
    t.draft(&voice, "fix");
    t.press("enter");
    t.paste("@sol and");
    t.paste(" @max");
    t.press("space shift+enter X back tab");
    assert_eq!(t.text(), "fix");
    assert_eq!(t.prompt.pick.choice(&t.home), choice);
    words(&mut t, &voice);
    assert_eq!(t.prompts(), ["Fix it."]);
    assert_eq!(t.starts()[0].2, names::words(&choice));
    assert_ne!(t.prompt.pick.choice(&t.home), choice);
    assert!(t.text().starts_with("and"), "{}", t.text());

    // Nor does a tap change what goes out.
    let (mut t, voice) = listening("Fix");
    t.draft(&voice, "it");
    t.press("enter");
    for tap in [Hit::Models.tap(), Hit::Raise.tap(), "row:0".into()] {
        assert_eq!(t.prompt.tap_at(&Tap(tap), 0, &t.home, &t.cx), Did::Done);
    }
    t.words(&voice, "it now.");
    t.hear(&voice, OVER);
    assert_eq!(t.prompts(), ["Fix it now."]);
}

// [prompt.voice]
#[test]
fn a_failure_that_comes_with_enter_starts_nothing() {
    let (mut t, voice) = listening("Fix it.");
    t.draft(&voice, "no");
    // The key is faster than the loop, so nobody has read these words.
    voice.say(LOST);
    t.press("enter");
    assert_eq!((t.text(), t.sent.len()), ("Fix it. no", 0));
    assert!(
        t.line().starts_with("The microphone is gone."),
        "{}",
        t.line()
    );
    t.press("enter");
    assert_eq!(t.prompts(), ["Fix it. no"]);

    // A tap on the key says the same.
    let (mut t, voice) = listening("Fix it.");
    t.draft(&voice, "no");
    voice.say(LOST);
    let enter = Tap(Hit::Start.tap());
    assert_eq!(t.prompt.tap(&enter, &t.home, &t.cx), Did::Done);
    assert_eq!(t.text(), "Fix it. no");

    // When the loop was faster, the words have to be on screen for a moment first.
    let voice = Voice::pretend();
    let mut screen = screen(&voice);
    let press = |screen: &mut Screen, code, ms| {
        screen.input(Input::Key(Key::plain(code)), ms);
        started(screen)
    };
    press(&mut screen, Code::F2, 1_000);
    voice.say(LISTENS);
    screen.learned(1_100);
    screen.frame();
    voice.say(r#"{"is":"draft","text":"no"}"#);
    voice.say(LOST);
    screen.learned(3_000);
    assert!(press(&mut screen, Code::Enter, 3_350).is_empty());
    assert_eq!(written(&screen), "no");
    assert_eq!(press(&mut screen, Code::Enter, 5_000), ["no"]);
}

// [prompt.voice]
#[test]
fn an_open_microphone_closes_with_the_pane() {
    let voice = Voice::pretend();
    let mut screen = screen(&voice);
    let leave = |screen: &mut Screen, ms| {
        screen.input(Input::Focus(false), ms);
        let canvas = Canvas::new(screen.frame(), 40, &Theme::default());
        canvas.grid.text()
    };
    screen.input(Input::Key(Key::plain(Code::F2)), 1_000);
    voice.say(LISTENS);
    voice.say(r#"{"is":"draft","text":"add a test"}"#);
    screen.learned(1_500);
    let shown = leave(&mut screen, 2_000);
    assert_eq!(voice.now().state, State::Finishing);
    assert_eq!(written(&screen), "add a test");
    assert!(
        shown.contains("Voice stopped when you left this pane."),
        "{shown}"
    );
    voice.say(r#"{"is":"words","text":"Add a test."}"#);
    voice.say(OVER);
    screen.learned(2_200);
    assert!(started(&mut screen).is_empty());
    assert_eq!(written(&screen), "Add a test.");

    // Nor does one open that hadn't yet.
    screen.input(Input::Focus(true), 3_000);
    screen.input(Input::Key(Key::plain(Code::F2)), 3_100);
    leave(&mut screen, 3_200);
    assert_eq!(voice.now().state, State::Off);

    // The question of macOS takes the focus by itself, and somebody answers it to speak.
    screen.input(Input::Focus(true), 4_000);
    screen.input(Input::Key(Key::plain(Code::F2)), 4_100);
    voice.say(r#"{"is":"asking"}"#);
    let shown = leave(&mut screen, 4_200);
    assert_eq!(voice.now().state, State::Starting);
    assert!(!shown.contains("Voice stopped"), "{shown}");
    // They may do so from another window, so nothing listens before they press F2 again.
    voice.say(r#"{"is":"allowed"}"#);
    voice.say(LISTENS);
    screen.learned(9_000);
    assert_eq!(voice.now().state, State::Off);
    let canvas = Canvas::new(screen.frame(), 40, &Theme::default());
    let shown = canvas.grid.text();
    assert!(shown.contains("Press F2 to speak."), "{shown}");
}

/// In a low pane with a long text, too, and however far somebody has scrolled.
#[test]
fn an_open_microphone_always_shows() {
    for (cols, rows) in [(30, 24), (34, 9), (54, 12), (80, 10), (80, 40), (156, 24)] {
        for text in [
            "Fix it.".to_owned(),
            "Move the retry. ".repeat(60),
            "a\n".repeat(30),
        ] {
            let voice = Voice::pretend();
            let mut screen = screen(&voice);
            screen.resize(cols, rows);
            screen.input(Input::Paste(text), 500);
            screen.input(Input::Key(Key::plain(Code::F2)), 1_000);
            voice.say(LISTENS);
            screen.learned(1_100);
            for by in [0, 3, 30, -99] {
                screen.input(Input::Wheel { by, col: 5, row: 0 }, 1_200);
                let canvas = Canvas::new(screen.frame(), rows, &Theme::default());
                let shown = canvas.grid.text();
                let signs = shown.contains("● Voice") || shown.contains("Space");
                let open = voice.now().state == State::Listening;
                assert!(signs || !open, "{cols}x{rows} after {by}:\n{shown}");
            }
        }
    }
}

#[test]
fn a_full_prompt_keeps_what_was_typed_after_enter() {
    let most = "x".repeat(1 << 20);
    let (mut t, voice) = heard(&most);
    t.press("f2");
    voice.say(LISTENS);
    t.press("enter Next");
    t.words(&voice, "and test it.");
    assert_eq!((t.text(), t.sent.len()), ("Next", 0));
    assert_eq!(t.line(), STEPPED_BACK);
    let mut undo = || {
        t.press("ctrl+z");
        t.text().len() == most.len()
    };
    assert!((0..9).any(|_| undo()));
}

/// Somebody said this in a folder with files and has the prompt back, but the last words are still
/// on their way.
fn finishing(draft: &str) -> (Try, Voice) {
    let (mut t, voice) = listening("");
    t.prompt.files = in_folder(&PATHS).prompt.files;
    if !draft.is_empty() {
        t.draft(&voice, draft);
    }
    t.prompt.hush();
    assert_eq!(voice.now().state, State::Finishing);
    (t, voice)
}

// [prompt.voice]
#[test]
fn a_list_keeps_enter_while_the_last_words_come() {
    let after = |draft: &str, keys: &str| {
        let (mut t, voice) = finishing(draft);
        t.press(keys);
        t.words(&voice, "Fix it.");
        t.hear(&voice, OVER);
        t
    };
    // Enter chooses here, so nothing starts.
    for (draft, keys, text) in [
        ("fix it", "space @prom enter", "Fix it. @src/prompt.rs "),
        ("fix it", "space @fold enter", "Fix it. "),
        ("fix it", "space @fold enter si enter", "Fix it. "),
        ("fix it", "\\ enter", "Fix it.\n"),
        ("fix it", "tab down enter", "Fix it."),
        ("fix it", "space @so enter", "Fix it. "),
        ("", "tab down enter", "Fix it."),
        ("", "@so enter", "Fix it."),
        ("", "/mod enter", "Fix it."),
    ] {
        let t = after(draft, keys);
        assert_eq!((t.text(), t.sent.len()), (text, 0), "{keys}");
    }
    // Here it starts what the heading said, with the last words in it.
    let usual = after("fix it", "enter").starts()[0].2.clone();
    for keys in [
        "tab down enter enter",
        "space @so enter enter",
        "shift+tab enter",
    ] {
        let mut typed = Try::empty();
        typed.paste("Fix it.");
        typed.press(keys);
        let spoken = after("fix it", keys);
        assert_eq!(spoken.prompts(), ["Fix it."], "{keys}");
        assert_eq!(spoken.starts()[0].2, typed.starts()[0].2, "{keys}");
        assert_ne!(spoken.starts()[0].2, usual, "{keys}");
    }
    // A tap on the key does the same.
    let (mut t, voice) = finishing("");
    t.press("/mod");
    t.tap("Enter run");
    t.words(&voice, "Fix it.");
    t.hear(&voice, OVER);
    assert!(matches!(t.prompt.under, Under::Models(_)));
    assert_eq!((t.text(), t.sent.len()), ("Fix it.", 0));
}

const SONET: &str = "/model doesn't know sonet. Press Enter again to send it anyway.";

// [prompt.voice] [prompt.names]
#[test]
fn a_mistyped_name_holds_the_spoken_words_too() {
    let (mut t, voice) = listening("/model sonet ");
    t.draft(&voice, "fix it");
    assert!(t.foot().ends_with("Enter finish"), "{}", t.foot());
    t.press("enter");
    t.words(&voice, "Fix it.");
    t.hear(&voice, OVER);
    assert_eq!((t.text(), t.sent.len()), ("/model sonet Fix it.", 0));
    assert_eq!(t.line(), SONET);
    t.press("enter");
    assert_eq!(t.prompts(), ["/model sonet Fix it."]);
}

// [prompt.voice] [prompt.names]
#[test]
fn an_enter_that_comes_with_the_last_words_answers_no_question() {
    let spoken = || {
        let (mut t, voice) = listening("/model sonet ");
        t.draft(&voice, "fix it");
        t.press("enter");
        // The voice is faster than the loop, so nobody has read the question.
        voice.say(r#"{"is":"words","text":"Fix it."}"#);
        voice.say(OVER);
        (t, voice)
    };
    let press = |t: &mut Try, taps| {
        if taps {
            let did = t.prompt.tap(&Tap(Hit::Start.tap()), &t.home, &t.cx);
            t.note(did);
        } else {
            t.press("enter");
        }
    };
    for (what, taps) in [("Enter", false), ("a tap", true)] {
        let (mut t, _voice) = spoken();
        press(&mut t, taps);
        assert_eq!(
            (t.text(), t.sent.len()),
            ("/model sonet Fix it.", 0),
            "{what}"
        );
        assert_eq!(t.line(), SONET, "{what}");
        press(&mut t, taps);
        assert_eq!(t.prompts(), ["/model sonet Fix it."], "{what}");
    }
    // Any other key does its own work.
    let (mut t, _voice) = spoken();
    t.press("X");
    assert_eq!(t.text(), "/model sonet Fix it.X");
    // So it does behind words that nobody saw before that Enter.
    let (mut t, voice) = listening("/model sonet ");
    t.press("enter");
    t.words(&voice, "Fix it.");
    t.hear(&voice, OVER);
    t.press("X");
    assert_eq!(t.text(), "/model sonet Fix it.X");

    // When the loop was faster, the question has to be on screen for a moment first.
    for (after, counts) in [(10, false), (150, false), (350, false), (450, true)] {
        let voice = Voice::pretend();
        let mut screen = screen(&voice);
        for (at, letter) in "/model sonet ".chars().enumerate() {
            let key = Key::plain(Code::Char(letter));
            screen.input(Input::Key(key), 1_000 + 10 * at as u64);
        }
        screen.input(Input::Key(Key::plain(Code::F2)), 2_000);
        voice.say(LISTENS);
        screen.learned(2_100);
        screen.frame();
        screen.input(Input::Key(Key::plain(Code::Enter)), 3_000);
        voice.say(r#"{"is":"words","text":"Fix it."}"#);
        voice.say(OVER);
        screen.learned(5_000);
        screen.frame();
        screen.input(Input::Key(Key::plain(Code::Enter)), 5_000 + after);
        let expected: &[&str] = if counts {
            &["/model sonet Fix it."]
        } else {
            &[]
        };
        assert_eq!(started(&mut screen), expected, "{after} ms");
    }
}

// [prompt.voice] [prompt.names]
#[test]
fn letters_typed_ahead_change_no_command_under_its_question() {
    for (draft, keys, left, name) in [
        ("/model sonet fix it", "home", "x/model sonet fix it", ""),
        ("/effort hihg", "left", "/effort hih\nxg", "hih"),
        (
            "/model sonet fix it",
            "home right right right right right right right",
            "/model \nxsonet fix it",
            "xsonet",
        ),
    ] {
        let (mut t, voice) = heard(draft);
        t.press(keys);
        t.press("f2");
        voice.say(LISTENS);
        t.press("enter x");
        t.hear(&voice, OVER);
        assert_eq!((t.text(), t.sent.len()), (left, 0), "{draft}, {keys}");
        assert!(!t.line().contains("doesn't know"), "{}", t.line());
        t.press("enter");
        // Without a command at its start it is a prompt like any other.
        if name.is_empty() {
            assert_eq!(t.prompts(), [left]);
            continue;
        }
        assert_eq!((t.text(), t.sent.len()), (left, 0), "{draft}, {keys}");
        let asks = format!("doesn't know {name}. Press Enter again to send it anyway.");
        assert!(t.line().ends_with(&asks), "{}", t.line());
    }
}

// [prompt.voice] [prompt.names]
#[test]
fn a_list_that_opens_for_what_was_typed_ahead_hides_the_question() {
    for ahead in ["@so", "@sonnet", "@hig"] {
        let (mut t, voice) = listening("/model sonet fix it");
        t.press(&format!("enter space {ahead}"));
        t.hear(&voice, OVER);
        assert_eq!(t.sent.len(), 0, "{ahead}");
        assert!(!t.line().contains("doesn't know"), "{ahead}: {}", t.line());
        t.press("enter");
        assert_eq!(t.sent.len(), 0, "{ahead}: {}", t.line());
    }
}

// [prompt.voice]
#[test]
fn whoever_types_after_the_last_words_goes_on_behind_all_of_them() {
    // The recognizer gives them in two pieces, and the Enter only asks about the name.
    for ahead in [false, true] {
        let (mut t, voice) = listening("/model sonet ");
        t.press("enter");
        if ahead {
            t.press("x");
        }
        voice.say(r#"{"is":"words","text":"Fix it."}"#);
        voice.say(r#"{"is":"words","text":"Then run it."}"#);
        t.hear(&voice, OVER);
        if !ahead {
            t.press("x");
        }
        let line = if ahead { "\n" } else { "" };
        let all = format!("/model sonet Fix it. Then run it.{line}x");
        assert_eq!(t.text(), all, "typed ahead: {ahead}");
    }
}

// [prompt.voice] [screen.select]
#[test]
fn the_last_words_go_where_somebody_spoke_and_the_cursor_stays_where_it_went() {
    let word = "home shift+right shift+right shift+right";
    for (select, draft, keys, text) in [
        ("ctrl+e", "", "home", "fix foo bar mend"),
        (word, "", "left", "mend foo bar"),
        ("home", "men", "home", "mend fix foo bar"),
    ] {
        let (mut t, voice) = heard("fix foo bar");
        t.press(select);
        t.press("f2");
        t.hear(&voice, LISTENS);
        if !draft.is_empty() {
            t.draft(&voice, draft);
        }
        // An arrow closes the microphone and moves the cursor.
        t.press(keys);
        t.words(&voice, "mend");
        t.hear(&voice, OVER);
        assert_eq!((t.text(), t.prompt.field.at()), (text, 0), "{select}");
    }
}

// [prompt.voice] [prompt.names]
#[test]
fn words_typed_ahead_stand_in_the_question_that_the_spoken_ones_left() {
    for seen in ["fix it", ""] {
        let (mut t, voice) = listening("/model sonet ");
        if !seen.is_empty() {
            t.draft(&voice, seen);
        }
        t.press("enter and space test space it");
        t.words(&voice, "Fix it.");
        t.hear(&voice, OVER);
        let whole = "/model sonet Fix it.\nand test it";
        assert_eq!((t.text(), t.sent.len()), (whole, 0), "“{seen}”");
        // The question was only about the spoken words, so Enter asks about all of them.
        assert!(t.foot().ends_with("Enter check name"), "{}", t.foot());
        t.press("enter");
        assert_eq!((t.line().as_str(), t.sent.len()), (SONET, 0), "“{seen}”");
        t.press("enter");
        assert_eq!(t.prompts(), [whole]);
    }

    // Without that question, nobody has answered it. It was about Opus, and Neon has no room.
    for (words, whole) in [
        ("Fix it.", "/model sonet Fix it.\nx"),
        ("", "/model sonet \nx"),
    ] {
        let (mut t, voice) = (drawing(), Voice::pretend());
        t.prompt.voice = Dictation::new(voice.clone(), true);
        t.press("esc ctrl+a ctrl+a");
        t.paste("/model sonet ");
        t.press("enter");
        assert_eq!(t.line(), SONET);
        t.press("@neon space f2");
        voice.say(LISTENS);
        t.press("enter x");
        if !words.is_empty() {
            t.words(&voice, words);
        }
        t.hear(&voice, OVER);
        assert_eq!(t.text(), whole);
        assert!(t.line().contains("back at 6pm"), "{}", t.line());
        assert!(t.prompt.asks(&t.prompt.field, &t.prompt.pick, &t.home));
    }

    // A name in those words isn't answered, and neither is one that came after a start.
    let (mut t, voice) = listening("Fix it.");
    t.press("enter");
    t.paste("/model sonet and test it");
    t.words(&voice, "");
    t.hear(&voice, OVER);
    assert_eq!(t.prompts(), ["Fix it."]);
    assert!(!t.prompt.unread);
    t.reply(HomeReply::Started { id: "s1".into() });
    t.press("enter");
    assert_eq!(t.prompts().len(), 1);
    assert_eq!(t.line(), SONET);
}

// [prompt.voice] [prompt.names]
#[test]
fn the_row_of_the_voice_says_what_enter_does_with_a_name() {
    for (typed, spoken, does, left) in [
        ("/model ", "sonnet fix it", "choose", "fix it"),
        ("/effort ", "high fix it", "choose", "fix it"),
        ("/model ", "openrouter fix it", "search", "fix it"),
        ("/model ", "sonet fix it", "finish", "/model sonet fix it"),
        ("/effort ", "fix it", "finish", "/effort fix it"),
    ] {
        let (mut t, voice) = listening(typed);
        t.draft(&voice, spoken);
        let foot = t.foot();
        assert!(foot.ends_with(&format!("Enter {does}")), "{spoken}: {foot}");
        t.press("enter");
        t.words(&voice, spoken);
        t.hear(&voice, OVER);
        assert_eq!((t.text(), t.sent.len()), (left, 0), "{typed}{spoken}");
        let search = matches!(t.prompt.under, Under::OpenRouter(..));
        assert_eq!(search, does == "search", "{typed}{spoken}");
    }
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

    // A letter right behind the draft belongs to its last word.
    for (draft, typed, words, text) in [
        ("add too test", "s", "Add two test", "Add two tests"),
        ("add too test", "s", "Add two test.", "Add two tests"),
        (
            "add too test",
            "s space now",
            "Add two test.",
            "Add two tests now",
        ),
        ("Add two test.", "x", "Add two tests.", "Add two tests.x"),
        (
            "add too test",
            ", space now",
            "Add two tests",
            "Add two tests, now",
        ),
    ] {
        let (mut t, voice) = listening("");
        t.draft(&voice, draft);
        t.press(typed);
        t.words(&voice, words);
        t.hear(&voice, OVER);
        assert_eq!(t.text(), text, "{draft} {typed}");
    }
}

// [prompt.voice]
#[test]
fn f2_takes_the_names_that_space_takes() {
    for (typed, model, text) in [
        ("@sol", "Sol", "Fix it."),
        ("see space @sol", "Sol", "see Fix it."),
        ("@s down", "Sonnet", "Fix it."),
        ("see space @prom down", "Opus", "see @src/prompt.rs Fix it."),
        ("/mission", "Mission", "Fix it."),
        ("/ down down", "Mission", "Fix it."),
        // The list names F2 beside `/voice`.
        ("/", "Opus", "Fix it."),
        ("/voice", "Opus", "Fix it."),
        // Nobody finished these, or they open another list.
        ("see space @so", "Opus", "see @so Fix it."),
        ("see space @prom", "Opus", "see @prom Fix it."),
        ("@fold", "Opus", "@fold Fix it."),
        ("@folder", "Opus", "@folder Fix it."),
        ("/mod", "Opus", "/mod Fix it."),
    ] {
        let (mut t, voice) = heard("");
        t.prompt.files = in_folder(&PATHS).prompt.files;
        t.press(typed);
        t.press("f2");
        assert_eq!(voice.now().state, State::Starting, "{typed}");
        voice.say(LISTENS);
        t.words(&voice, "Fix it.");
        t.press("enter");
        t.hear(&voice, OVER);
        assert_eq!(t.prompts(), [text], "{typed}");
        let started = &t.starts()[0].2;
        assert!(started.starts_with(model), "{typed}: {started}");
    }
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
    // Space closes a microphone before it opens.
    t.press("space");
    assert_eq!((voice.now().state, t.text()), (State::Off, ""));
    t.press("/voice");
    t.tap("Enter run");
    assert_eq!((voice.now().state, t.text()), (State::Starting, ""));
    assert!(t.sent.is_empty());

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
    t.still();
    assert_eq!(t.text(), "Fix it.");
}

/// The level moves, but no word does, and none of them is cut.
#[test]
fn no_width_cuts_a_word_of_the_voice() {
    let words = "● Voice ♨︎ · Space pause resume Esc cancel ↵ Enter start download paused listening \
                 claude-opus-5-6 Opus 5.6 max with Ultra Claude A cla 62% to reset";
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

/// In the last row of a low pane, the sign of the microphone stands beside them.
#[test]
fn the_keys_of_the_voice_make_room_one_after_another() {
    let (t, voice) = listening("");
    for (width, keys) in [
        (34, "Space pause · Esc cancel · ↵ start"),
        (28, "Space pause · Esc cancel · ↵"),
        (22, "Space · Esc cancel · ↵"),
        (15, "Space · Esc · ↵"),
        (7, "Esc · ↵"),
    ] {
        let taps = Taps {
            speak: String::new(),
            cancel: String::new(),
            enter: String::new(),
        };
        let tokens = t.prompt.voice.keys(&voice.now(), "↵", "start", taps);
        let row = crate::fit::line(tokens, Vec::new(), width);
        assert_eq!(row.text(), keys);
    }
}

#[test]
fn f2_speaks_from_anywhere_and_a_new_vapor_waits_for_the_end() {
    let voice = Voice::pretend();
    let mut screen = screen(&voice);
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
    assert_eq!(started(&mut screen), ["Fix it."]);
}

#[derive(Debug, Clone)]
enum Act {
    Type,
    Paste,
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
        1 => Just(Act::Paste),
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
                Act::Paste => {
                    t.paste("X");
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
            let all: String = queued.chain([t.text().to_owned(), next]).collect();
            prop_assert_eq!(all.matches('X').count(), typed, "{}", all);
        }
    }

    /// While the last words come, the prompt looks as it does without a voice, and every key does
    /// the same. Only a start waits for them.
    #[test]
    fn the_last_words_change_no_key(
        keys in proptest::collection::vec(proptest::sample::select(vec![
            "x", "space", "space @so", "space @site", "space @fold", "space @prom", "\\", "tab", "shift+tab",
            "up", "down", "left", "right", "enter", "shift+enter", "esc", "u", "2",
        ]), 0..10),
    ) {
        let (mut typed, _) = heard("fix it");
        typed.prompt.files = in_folder(&PATHS).prompt.files;
        let (mut t, voice) = finishing("fix it");
        let drawn = |t: &Try| -> Vec<String> { t.lines().iter().map(Line::text).collect() };
        let sent = |t: &Try| -> Vec<_> {
            let start = |request: &HomeRequest| match request {
                HomeRequest::Start { prompt, choice, .. } => Some((prompt.clone(), choice.clone())),
                _ => None,
            };
            t.sent.iter().filter_map(start).collect()
        };
        for key in &keys {
            typed.press(key);
            t.press(key);
            if t.prompt.voice.sends() {
                break;
            }
            prop_assert_eq!((t.head(), drawn(&t)), (typed.head(), drawn(&typed)), "{:?}", keys);
        }
        t.words(&voice, "fix it");
        t.hear(&voice, OVER);
        prop_assert_eq!(sent(&t), sent(&typed), "{:?}", keys);
        prop_assert_eq!(t.text(), typed.text(), "{:?}", keys);
    }

    /// Whatever somebody does after Enter, the prompt goes out that was there at Enter, with the
    /// last words in it. After a failure, nothing does.
    #[test]
    fn nothing_after_enter_changes_what_goes_out(
        acts in proptest::collection::vec(proptest::sample::select(vec![
            "X", "@sol", "/", "up", "down", "left", "right", "home", "back", "tab", "shift+tab", "enter",
            "shift+enter", "ctrl+z", "ctrl+a", "ctrl+k", "ctrl+u", "ctrl+w", "ctrl+s", "f2", "paste", "tap",
        ]), 0..12),
        fails in any::<bool>(),
    ) {
        let (mut t, voice) = listening("Fix it.");
        t.draft(&voice, "and test");
        let choice = names::words(&t.prompt.pick.choice(&t.home));
        t.press("enter");
        for act in acts {
            match act {
                "paste" => t.paste("@max now"),
                "tap" => drop(t.prompt.tap(&Tap(Hit::Raise.tap()), &t.home, &t.cx)),
                keys => drop(t.press(keys)),
            }
            prop_assert_eq!(t.text(), "Fix it. and test");
        }
        t.words(&voice, "And test it.");
        t.hear(&voice, if fails { LOST } else { OVER });
        let starts: Vec<_> = t.starts().into_iter().map(|start| (start.1, start.2)).collect();
        if fails {
            prop_assert!(starts.is_empty(), "{starts:?}");
            prop_assert!(t.text().starts_with("Fix it. And test it."), "{}", t.text());
        } else {
            prop_assert_eq!(starts, [("Fix it. And test it.".to_owned(), choice)]);
        }
    }
}

// [prompt.start] [prompt.voice]
#[test]
fn the_last_words_cannot_change_the_folder_after_enter() {
    let (mut t, voice) = listening("fix");
    projects::enable(&mut t);
    t.press("enter");
    t.words(&voice, "orchard.test");
    t.hear(&voice, OVER);
    assert!(matches!(t.sent.as_slice(), [HomeRequest::Start {
        prompt, choice, ..
    }] if prompt.contains("orchard.test") && choice.folder.as_deref() == Some(API)));
}

// [prompt.start] [prompt.voice]
#[test]
fn the_folder_chosen_before_enter_survives_a_correction() {
    let (mut t, voice) = listening("");
    projects::enable(&mut t);
    t.words(&voice, "fix orchard.test");
    assert_eq!(folder(&t), projects::ORCHARD);
    t.press("enter");
    t.words(&voice, "here");
    t.hear(&voice, OVER);
    assert!(matches!(t.sent.as_slice(),
        [HomeRequest::StartInProject { prompt, project, .. }]
            if prompt.contains("here") && project.folder == projects::ORCHARD));
}

// [prompt.voice] [prompt.choice] [screen.widths]
#[test]
fn dictation_waits_for_a_destination_when_the_team_requires_a_connection() {
    for cols in [40, 80, 120] {
        let (mut t, voice) = heard("Check the build");
        t.cx.width = Margins::of(cols).width;
        t.home.choices.connection_policy.connections_only = true;
        t.home.choices.connections = crate::sample::connections().choices.connections;
        t.prompt.changed(&t.home, &t.cx);
        t.press("f2");
        t.hear(&voice, LISTENS);
        let shown = t.drawn(cols);
        for word in ["Opus", "opus", "clb", "start"] {
            assert!(!shown.contains(word), "{cols} leaked {word}\n{shown}");
        }
        if cols >= 80 {
            assert!(shown.contains("review"), "{shown}");
        }
        t.press("enter");
        t.words(&voice, "today.");
        t.hear(&voice, OVER);
        assert!(t.sent.is_empty());
        assert!(t.text().contains("today."));
        assert!(t.drawn(cols).contains("payments"));
        t.press("down tab f2");
        t.hear(&voice, LISTENS);
        assert!(t.foot().contains("Payments"), "{}", t.foot());
        t.press("esc");
        assert!(t.sent.is_empty());
    }
}

// [prompt.voice] [screen.select]
#[test]
fn a_selection_stays_when_nobody_says_a_word() {
    for select in ["ctrl+a ctrl+a", FIX[0], FIX[1]] {
        for (listens, end) in [
            (true, "enter"),
            (true, "right"),
            (true, ""),
            (false, "space"),
            (false, "enter"),
        ] {
            for over in [OVER, LOST] {
                let (mut t, voice) = heard("fix foo bar");
                t.press(select);
                t.press("f2");
                if listens {
                    voice.say(LISTENS);
                }
                if end.is_empty() {
                    // The pane lost the focus.
                    t.prompt.hush();
                } else {
                    t.press(end);
                }
                t.hear(&voice, over);
                let left = t.prompts().pop().unwrap_or_else(|| t.text().to_owned());
                assert_eq!(left, "fix foo bar", "{select}, {end:?}, {listens}, {over}");
            }
        }
    }
}

// [prompt.voice] [screen.select]
#[test]
fn spoken_words_take_the_place_of_a_selection() {
    for select in FIX {
        for end in ["enter", "right", "hush"] {
            // They can all come after the microphone has closed.
            for early in [true, false] {
                let (mut t, voice) = heard("fix foo bar");
                t.press(select);
                t.press("f2");
                voice.say(LISTENS);
                if early {
                    t.draft(&voice, "mend");
                }
                if end == "hush" {
                    t.prompt.hush();
                } else {
                    t.press(end);
                }
                t.words(&voice, "mend");
                t.hear(&voice, OVER);
                let left = t.prompts().pop().unwrap_or_else(|| t.text().to_owned());
                assert_eq!(left, "mend foo bar", "{select}, {end}, {early}");
            }
        }
    }
}

/// What a recording took away comes back as it was, when the recognizer takes back all that it
/// guessed and after Esc.
// [prompt.voice] [screen.select] [sessions.options]
#[test]
fn a_recording_that_ends_in_nothing_keeps_the_limits_of_a_closed_session() {
    for end in ["hush", "right", "enter", "esc"] {
        // The recognizer can also guess the same words.
        for (beside, guess) in [
            (false, "mend"),
            (false, "Fix"),
            (true, "mend"),
            (true, "LookFix"),
        ] {
            let (mut t, voice) = heard("");
            t.give_back("Fix", "old");
            if beside {
                t.press("ctrl+a ctrl+k Look ctrl+y");
            }
            let text = t.text().to_owned();
            t.press("ctrl+a ctrl+a f2");
            voice.say(LISTENS);
            match end {
                "esc" => t.words(&voice, guess),
                _ => t.draft(&voice, guess),
            }
            if end == "hush" {
                t.prompt.hush();
            } else {
                t.press(end);
            }
            t.draft(&voice, "");
            t.hear(&voice, OVER);
            if end == "enter" {
                assert!(
                    matches!(t.sent.as_slice(), [HomeRequest::Start { prompt, from, .. }]
                        if *prompt == text && from.as_deref() == Some("old")),
                    "{:?}",
                    t.sent
                );
                continue;
            }
            assert_eq!(t.text(), text, "{end}");
            if beside {
                // Only the words that came from it bring the limits.
                t.press("ctrl+e back back back");
                t.owns("Look", None, end);
            } else {
                t.owns("Fix", Some("old"), end);
            }
        }
    }
}

/// The guess names a project, and Enter waits for the last words. Nobody has said one, so the
/// closed request comes back and starts.
// [prompt.choice] [prompt.voice] [screen.select]
#[test]
fn a_silent_recording_starts_a_closed_request_with_its_limits() {
    let (mut t, voice) = heard("");
    projects::enable(&mut t);
    t.give_back("Fix", "old");
    t.press("ctrl+a ctrl+a ctrl+x Look enter");
    t.reply(HomeReply::Started { id: "new".into() });
    t.sent.clear();
    t.press("ctrl+y ctrl+a ctrl+a f2");
    voice.say(LISTENS);
    t.draft(&voice, "fix orchard.test");
    t.press("right enter");
    t.words(&voice, "");
    t.hear(&voice, OVER);
    assert!(
        matches!(t.sent.as_slice(), [HomeRequest::Start { prompt, from, .. }]
            if prompt == "Fix" && from.as_deref() == Some("old")),
        "{:?}",
        t.sent
    );
}

/// Each paste after an Enter that waits is one of its own, so a closed request among them is
/// still known. Only the pieces of a paste that stopped belong together.
// [prompt.voice] [screen.select] [sessions.options]
#[test]
fn a_closed_request_among_the_pastes_after_enter_keeps_its_limits() {
    for (pastes, whole) in [
        (["Look: ", "Fix"], true),
        (["Fix", " now"], true),
        (["F", "ix"], false),
    ] {
        let (mut t, voice) = heard("");
        t.give_back("Fix", "old");
        t.press("ctrl+a ctrl+a ctrl+x f2");
        voice.say(LISTENS);
        t.draft(&voice, "mend it");
        t.press("enter");
        for text in pastes {
            if whole {
                t.paste(text);
            } else {
                t.prompt.paste_fragment(text, &t.home, &t.cx);
            }
        }
        t.words(&voice, "mend it");
        t.hear(&voice, OVER);
        t.reply(HomeReply::Started { id: "new".into() });
        t.sent.clear();
        t.owns(&pastes.concat(), Some("old"), &format!("{pastes:?}"));
    }
}

/// The selection takes letters from the closed request and from the words beside it.
// [prompt.voice] [screen.select] [sessions.options]
#[test]
fn a_recording_that_ends_in_nothing_leaves_the_words_beside_a_closed_request_alone() {
    for end in ["hush", "right", "esc"] {
        for (keys, text, of) in [
            ("ctrl+a right right right back back back", "Look", None),
            ("ctrl+e back back back back", "Fix", Some("old")),
        ] {
            let (mut t, voice) = heard("");
            t.give_back("Fix", "old");
            t.press("Look left left left shift+left shift+left f2");
            voice.say(LISTENS);
            t.draft(&voice, "so");
            if end == "hush" {
                t.prompt.hush();
            } else {
                t.press(end);
            }
            t.draft(&voice, "");
            t.hear(&voice, OVER);
            assert_eq!(t.text(), "FixLook", "{end}");
            t.press(keys);
            t.owns(text, of, end);
        }
    }
}

/// The pane lost the focus, something else took the place of what was selected, and then the last
/// words come. Both stay.
// [prompt.voice] [screen.select]
#[test]
fn words_that_come_behind_a_paste_stay_beside_it() {
    for select in FIX {
        let (mut t, voice) = heard("fix foo bar");
        t.press(select);
        t.press("f2");
        voice.say(LISTENS);
        t.prompt.hush();
        t.paste("mend");
        t.words(&voice, "now");
        t.hear(&voice, OVER);
        let text = t.text();
        assert!(text.contains("mend") && text.contains("now"), "{text}");
        assert!(text.ends_with(" foo bar"), "{text}");
    }
}

/// Whoever goes on after the last words stands behind them, whichever end of the selection the
/// cursor was at.
// [prompt.voice] [screen.select]
#[test]
fn the_cursor_goes_behind_words_that_took_the_place_of_a_selection() {
    for select in FIX {
        let (mut t, voice) = heard("fix foo bar");
        t.press(select);
        t.press("f2");
        voice.say(LISTENS);
        t.prompt.hush();
        t.words(&voice, "mend");
        t.hear(&voice, OVER);
        t.press("X");
        assert_eq!(t.text(), "mendX foo bar", "{select}");
    }
}

// [prompt.voice] [screen.select]
#[test]
fn what_somebody_types_after_enter_takes_no_selected_word_away() {
    for select in FIX {
        let (mut t, voice) = heard("fix foo bar");
        t.press(select);
        t.press("f2");
        voice.say(LISTENS);
        t.press("enter Next");
        let kept = t.prompt.save()["field"]["text"].clone();
        t.hear(&voice, LOST);
        for text in [kept.as_str().unwrap(), t.text()] {
            assert!(text.contains("fix foo bar"), "{select}: {text}");
            assert!(text.contains("Next"), "{select}: {text}");
        }
    }
}
