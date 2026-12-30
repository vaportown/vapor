// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Choosing the next model never sends, clears, or hides the draft.

use super::openrouter::Offers;
use super::*;
use crate::keys::Input;
use crate::link::FromDaemon;
use crate::paint::Canvas;
use crate::screen::{Effect, Screen, with_prompt};
use crate::theme::Theme;
use std::sync::{Arc, OnceLock};
use vapor_proto::home::HomeEvent;

/// A list of models or folders, or the OpenRouter search, stands under the prompt.
fn listing(t: &Try) -> bool {
    !matches!(t.prompt.under, Under::Nothing | Under::Names { .. })
}

/// The draft is in the prompt and nothing was sent.
fn waits(t: &Try, draft: &str, after: &str) {
    assert!(t.sent.is_empty(), "{after} sent {:?}", t.sent);
    assert_eq!(t.text(), draft, "{after}");
}

/// The next Enter starts the draft once, on this choice.
fn starts_on(t: &mut Try, wanted: &str, after: &str) {
    t.press("enter");
    let starts = t.starts();
    let [(_, prompt, choice)] = &starts[..] else {
        panic!("{after} started {starts:?}");
    };
    assert_eq!((&**prompt, &**choice), (TEXT.trim(), wanted), "{after}");
    assert!(t.text().is_empty(), "{after}");
}

// [prompt.models]
#[test]
fn enter_in_the_list_chooses_and_the_next_one_sends() {
    for (keys, wanted) in [
        ("tab enter", "Opus max"),
        ("tab down enter", "Astra persistent"),
        ("tab down tab", "Astra persistent"),
        ("tab left enter", "Fable max"),
        ("tab right right right left enter", "Fable xhigh"),
        ("tab u enter", "Opus max Ultra"),
        ("tab 2 enter", "Fable max"),
        ("tab up enter", "Mission"),
        ("tab down esc", "Opus max"),
    ] {
        let mut t = Try::new();
        t.press(keys);
        waits(&t, TEXT, keys);
        assert!(!listing(&t), "{keys} left the list open");
        starts_on(&mut t, wanted, keys);
    }
}

// [prompt.models] [screen.widths] [screen.tap]
#[test]
fn the_list_says_that_enter_chooses_and_a_tap_there_does_the_same() {
    for cols in [36, 40, 54, 60, 80, 120] {
        for tall in [false, true] {
            let mut t = Try::new();
            t.cx.width = Margins::of(cols).width;
            t.cx.tall = tall;
            t.press("tab down");
            let drawn = t.drawn(cols);
            assert!(!drawn.contains("start"), "{cols}\n{drawn}");
            assert_eq!(drawn.matches("choose").count(), 2, "{cols}\n{drawn}");
            assert!(drawn.contains("Fix the flaky upload test"), "{drawn}");
            let word = ["Enter choose", "↵ choose"];
            let word = word.into_iter().find(|word| drawn.contains(word)).unwrap();
            t.tap(word);
            waits(&t, TEXT, word);
            assert!(!listing(&t), "{cols}");
            let drawn = t.drawn(cols);
            assert!(!drawn.contains("choose"), "{cols}\n{drawn}");
            starts_on(&mut t, "Astra persistent", word);
        }
    }
}

// [prompt.models]
#[test]
fn a_backslash_at_the_end_of_the_draft_stays_when_enter_chooses() {
    let mut t = Try::empty();
    t.paste("Fix it \\");
    t.press("tab down enter");
    waits(&t, "Fix it \\", "tab down enter");
    assert!(!listing(&t));
}

// [prompt.names]
#[test]
fn enter_on_an_unfinished_name_only_takes_it() {
    for (keys, wanted) in [
        ("@as enter", "Astra persistent"),
        ("@s enter", "Sol max"),
        ("@s down enter", "Sonnet max"),
        // An arrow is a choice in a list, too, even when it comes back to the name.
        ("@sol down up enter", "Sol max"),
        ("@hi enter", "Opus high"),
        ("@u enter", "Opus max Ultra"),
        ("@code enter", "Astra persistent"),
        ("@m enter", "Mission"),
        ("@ enter", "Sol xhigh"),
    ] {
        let mut t = Try::new();
        t.press(keys);
        waits(&t, TEXT, keys);
        assert!(matches!(t.prompt.under, Under::Nothing), "{keys}");
        starts_on(&mut t, wanted, keys);
    }
    // Nothing is left to choose in a name that is written out.
    for (keys, wanted) in [
        ("@astra enter", "Astra persistent"),
        ("@low enter", "Opus low"),
        ("@codex enter", "Astra persistent"),
        ("@mission enter", "Mission"),
    ] {
        let mut t = Try::new();
        t.press(keys);
        let starts = t.starts();
        assert!(
            matches!(&starts[..], [(_, prompt, choice)] if prompt == TEXT.trim() && choice == wanted),
            "{keys} started {starts:?}"
        );
    }
}

// [prompt.names]
#[test]
fn enter_on_a_command_in_front_of_the_draft_never_sends_it() {
    for (command, wanted) in [
        ("/model space sonnet", "Sonnet max"),
        ("/model space sonn", "Sonnet max"),
        ("/model space astra down up", "Astra persistent"),
        ("/effort space high", "Opus high"),
        ("/effort space ultra", "Opus max Ultra"),
        ("/mission", "Mission"),
    ] {
        let mut t = Try::new();
        t.press("home space left");
        t.press(command);
        let foot = t.foot();
        assert!(!foot.ends_with("start"), "{command}: {foot}");
        t.press("enter");
        waits(&t, TEXT, command);
        assert!(matches!(t.prompt.under, Under::Nothing), "{command}");
        starts_on(&mut t, wanted, command);
    }
}

// [prompt.names]
#[test]
fn a_file_picked_with_an_arrow_only_goes_into_the_draft() {
    for (keys, wanted) in [
        ("see space @READ enter", "see @README.md "),
        ("see space @README.md down enter", "see @README.md "),
        ("see space @README.md up enter", "see @README.md "),
    ] {
        let mut t = in_folder(&PATHS);
        t.press(keys);
        waits(&t, wanted, keys);
        t.press("enter");
        assert_eq!(t.starts()[0].1, "see @README.md", "{keys}");
    }
    // Nothing is left to choose in a path that is written out.
    let mut t = in_folder(&PATHS);
    t.press("see space @README.md enter");
    assert_eq!(t.starts()[0].1, "see @README.md");
}

// [prompt.names]
#[test]
fn the_last_row_says_what_enter_does_with_a_name() {
    for (keys, does) in [
        ("@as", "choose"),
        ("@s down", "choose"),
        ("@sol down up", "choose"),
        ("@astra", "start"),
        ("@low", "start"),
        ("@nobody", "start"),
        ("@openr", "search"),
    ] {
        let mut t = Try::new();
        crate::sample::name_models(&mut t.home);
        t.press(keys);
        assert!(
            t.foot().ends_with(&format!("Enter {does}")),
            "{keys}: {}",
            t.foot()
        );
    }
}

/// Search OpenRouter is the choice, and its list is closed.
fn search_is_chosen(t: &mut Try) {
    crate::sample::name_models(&mut t.home);
    t.press("tab down down down right right right ctrl+c");
    assert!(t.prompt.pick.choice(&t.home).searches_openrouter());
    assert!(matches!(t.prompt.under, Under::Nothing));
}

// [prompt.default] The search entry has no model to save.
#[test]
fn search_is_not_a_saved_model() {
    let mut t = Try::new();
    search_is_chosen(&mut t);
    t.press("ctrl+s");
    assert!(t.sent.is_empty());
    assert!(
        t.line().contains("Enter") && t.line().contains("search"),
        "{}",
        t.line()
    );
    assert_eq!(t.text(), TEXT);
}

// [prompt.names] [prompt.models]
#[test]
fn enter_does_what_the_last_row_says_for_every_name_and_choice() {
    let names = "@ @as @astra @sol @code @codex @hi @high @low @u @ultra @m @mission @openr @kim \
                 @kimi @fold @folder @READ @README.md @src/ @solver @nobody";
    let commands = "/, /mod, /model, /model space sonnet, /model space son, /effort space high, \
                    /effort space hi, /mis, /mission, /nothing";
    let commands = commands.split(", ");
    let commands = commands.map(|command| format!("home space left {command}"));
    let alone = ["@as", "@astra", "@README.md", "@solver"].map(|name| format!("ctrl+u {name}"));
    let written = names.split(' ').map(String::from).chain(commands);
    let written: Vec<_> = written.chain(alone).collect();
    let mut seen = std::collections::BTreeSet::new();
    for before in ["default", "search", "paid"] {
        for name in &written {
            for arrows in ["", " down", " up", " down up"] {
                let mut t = in_folder(&PATHS);
                crate::sample::name_models(&mut t.home);
                t.paste("Fix the build ");
                match before {
                    "search" => search_is_chosen(&mut t),
                    "paid" => {
                        let (updates, _) = std::sync::mpsc::channel();
                        t.prompt.paid.source = Some((|_, _| Err("No price.".into()), updates));
                        let models = t.home.models.iter_mut().flat_map(|row| &mut row.models);
                        for model in models.filter(|model| model.family == Family::Kimi) {
                            model.release = Some("lab/coder".into());
                        }
                        t.press("@kimi space");
                    }
                    _ => {}
                }
                let keys = format!("{name}{arrows}");
                t.press(&keys);
                if !matches!(t.prompt.under, Under::Names { .. }) {
                    continue;
                }
                let foot = t.foot();
                let said = foot.rsplit(' ').next().unwrap().to_owned();
                t.press("enter");
                let does = if !t.starts().is_empty() {
                    "start"
                } else if matches!(t.prompt.under, Under::OpenRouter(..)) {
                    "search"
                } else if name.contains('/') && said == "run" {
                    "run"
                } else {
                    "choose"
                };
                assert_eq!(said, does, "{before}, {keys}: {foot}");
                seen.insert((before, said));
            }
        }
    }
    let all = |before| ["choose", "run", "search"].map(|does| (before, does.to_owned()));
    let mut wanted: std::collections::BTreeSet<_> = ["default", "search", "paid"]
        .into_iter()
        .flat_map(all)
        .collect();
    wanted.insert(("default", "start".into()));
    assert!(wanted.is_subset(&seen), "{seen:?}");
}

// [prompt.voice] [prompt.models]
#[test]
fn the_keys_of_the_voice_say_that_enter_opens_the_search() {
    let voice = crate::voice::Voice::pretend();
    let mut t = Try::new();
    search_is_chosen(&mut t);
    t.prompt.voice = Dictation::new(voice.clone(), true);
    t.press("f2");
    voice.say(r#"{"is":"listening"}"#);
    assert!(t.foot().ends_with("Enter search"), "{}", t.foot());
    t.press("enter");
    voice.say(r#"{"is":"over"}"#);
    t.prompt.changed(&t.home, &t.cx);
    let wish = t.prompt.wants(&t.home, &t.cx);
    t.sent.extend(wish);
    assert!(matches!(t.prompt.under, Under::OpenRouter(..)));
    waits(&t, TEXT, "enter");
}

// [prompt.models]
#[test]
fn a_model_without_room_says_when_it_returns_and_keeps_the_draft() {
    for keys in ["tab down down enter", "@neon enter", "@ne enter"] {
        let mut t = drawing();
        t.press("esc");
        t.press(keys);
        waits(&t, TEXT, keys);
        assert!(t.line().contains("back at 6pm"), "{keys}: {}", t.line());
        t.press("enter enter");
        waits(&t, TEXT, keys);
        // The list stays open for another choice.
        assert_eq!(listing(&t), keys.starts_with("tab"), "{keys}");
    }
}

// [prompt.models]
#[test]
fn without_a_draft_enter_takes_a_model_without_room_for_the_next_prompt() {
    for keys in ["tab down down enter", "@neon enter", "@ne enter"] {
        let mut t = drawing();
        t.press("esc ctrl+u");
        assert!(t.text().is_empty());
        t.press(keys);
        waits(&t, "", keys);
        assert!(!listing(&t), "{keys} left the list open");
        let choice = t.prompt.pick.choice(&t.home);
        assert_eq!(choice.target, Target::Model(Family::Neon), "{keys}");
        assert!(t.prompt.said.is_none(), "{keys}: {}", t.line());
    }
}

// [prompt.models]
#[test]
fn ctrl_c_closes_each_list_before_it_clears_the_draft() {
    let mut t = Try::new();
    t.cx.tall = true;
    t.press("tab down");
    t.tap("~/src/api");
    assert!(matches!(t.prompt.under, Under::Folders(..)));
    t.press("ctrl+c");
    assert!(matches!(t.prompt.under, Under::Models(_)));
    waits(&t, TEXT, "ctrl+c in the folders");
    t.press("ctrl+c");
    assert!(!listing(&t));
    waits(&t, TEXT, "ctrl+c in the models");
    assert_eq!(
        names::words(&t.prompt.pick.choice(&t.home)),
        "Astra persistent"
    );
    t.press("ctrl+c");
    assert!(t.text().is_empty());
    assert_eq!(t.press("ctrl+c"), Did::Pass);
    t.press("ctrl+z");
    waits(&t, TEXT, "ctrl+z");
    for (keys, name) in [("@", "@"), ("@as", "@as"), ("@s down", "@s")] {
        let mut t = Try::new();
        t.press(keys);
        assert!(matches!(t.prompt.under, Under::Names { .. }), "{keys}");
        let head = t.prompt.pick.choice(&t.home);
        t.press("ctrl+c");
        assert!(matches!(t.prompt.under, Under::Nothing), "{keys}");
        waits(&t, &format!("{TEXT}{name}"), keys);
        assert_eq!(t.prompt.pick.choice(&t.home), head, "{keys}");
        // The word stays text, as after Esc.
        t.press("o");
        assert!(matches!(t.prompt.under, Under::Nothing), "{keys} o");
        waits(&t, &format!("{TEXT}{name}o"), keys);
        t.press("ctrl+c");
        assert!(t.text().is_empty(), "{keys}");
    }
}

/// The draft stands in the prompt, and the text cursor is somewhere else.
fn draft_above(t: &Try, cols: u16) -> bool {
    let lines = t.lines();
    let draft: Vec<_> = lines.iter().filter(|line| line.key == "prompt").collect();
    assert!(
        draft.iter().all(|line| line.cursor.is_none()),
        "{cols}\n{}",
        t.drawn(cols)
    );
    !draft.is_empty()
}

// [prompt.default] [screen.widths]
#[test]
fn the_draft_stays_in_view_above_the_question_about_a_default() {
    for cols in [40, 60, 80, 120] {
        for (draft, keys) in [
            (TEXT, "tab down ctrl+s"),
            (TEXT, "tab down enter ctrl+s"),
            ("", "tab down ctrl+s"),
        ] {
            let mut t = Try::empty();
            t.cx.width = Margins::of(cols).width;
            t.home = crate::sample::connections();
            if !draft.is_empty() {
                t.paste(draft);
            }
            t.press(keys);
            assert!(t.prompt.review.is_some(), "{keys}");
            let drawn = t.drawn(cols);
            assert!(drawn.contains("Use connection"), "{cols}\n{drawn}");
            assert_eq!(draft_above(&t, cols), !draft.is_empty(), "{cols}\n{drawn}");
            assert!(drawn.contains(draft.trim()), "{cols}\n{drawn}");
            assert!(!drawn.contains(HINT), "{cols}\n{drawn}");
            t.press("esc");
            waits(&t, draft, "esc");
        }
    }
}

// [prompt.default] [screen.guard] [screen.widths]
#[test]
fn the_draft_never_takes_the_row_of_a_button_from_the_question() {
    for cols in [40, 60, 80, 120] {
        let open = |draft: &str| {
            let mut screen = Screen::new(with_prompt(Prompt::default()), None, None);
            screen.clock(NOW, 0);
            screen.resize(cols, 40);
            let home = crate::sample::connections();
            screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 0);
            if !draft.is_empty() {
                screen.input(Input::Paste(draft.into()), 500);
            }
            screen.input(Input::Key(Key::plain(Code::Tab)), 1_000);
            screen.input(Input::Key(Key::plain(Code::Down)), 1_500);
            screen.input(Input::Key(keys("ctrl+s")[0]), 2_500);
            screen
        };
        let mut with = open("Alpha\nBravo\nCharlie\nDelta");
        let mut without = open("");
        let mut both = 0;
        for rows in 1..=40 {
            let [shown, alone] = [&mut with, &mut without].map(|screen| {
                screen.resize(cols, rows);
                let canvas = Canvas::new(screen.frame(), rows, &Theme::default());
                canvas.grid.text()
            });
            for words in ["Use connection", "Payer", "Enlarge", "save"] {
                let [shows, needs] = [&shown, &alone].map(|text| text.contains(words));
                assert_eq!(shows, needs, "{cols}x{rows} {words}\n{shown}\n{alone}");
            }
            // The question has five rows. A pane as low as that shows nothing else.
            let whole = shown.contains("Use connection") && shown.contains("Use payments");
            assert_eq!(whole, rows >= 5, "{cols}x{rows}\n{shown}");
            both += usize::from(shown.contains("Use connection") && shown.contains("Delta"));
        }
        assert!(both > 20, "{cols}: {both}");
    }
}

// [prompt.models] [screen.widths]
#[test]
fn the_draft_stays_in_view_while_somebody_searches_openrouter() {
    for cols in [40, 54, 60, 80, 120] {
        let mut t = Try::new();
        t.cx.width = Margins::of(cols).width;
        crate::sample::name_models(&mut t.home);
        let answer = Arc::new(OnceLock::new());
        t.prompt.openrouter.pending = Arc::downgrade(&answer);
        let seen = |t: &Try, when: &str| {
            let drawn = t.drawn(cols);
            assert!(
                drawn.contains("Fix the flaky upload test"),
                "{when}\n{drawn}"
            );
            waits(t, TEXT, when);
            // The letters go to the search, and only its row has the cursor.
            let lines = t.lines();
            let typed: Vec<_> = lines.iter().filter(|l| l.cursor.is_some()).collect();
            assert!(
                matches!(&typed[..], [line] if line.key == "search"),
                "{when}\n{drawn}"
            );
        };
        t.press("tab");
        t.tap("Search OpenRouter");
        seen(&t, "loading");
        answer.set(Ok(Box::new(Offers))).unwrap();
        t.prompt.changed(&t.home, &t.cx);
        seen(&t, "loaded");
        t.press("nothing");
        assert!(t.drawn(cols).contains("No matches"));
        seen(&t, "no matches");
        t.press("esc");
        assert!(matches!(t.prompt.under, Under::Models(_)));
        assert!(t.drawn(cols).contains("Fix the flaky upload test"));
        waits(&t, TEXT, "back in the list");
        // An empty prompt has nothing to show there, and its hint is about another row.
        t.press("esc ctrl+u tab");
        t.tap("Search OpenRouter");
        let drawn = t.drawn(cols);
        assert!(!drawn.contains(HINT) && !draft_above(&t, cols), "{drawn}");
    }
}

// [prompt.models] [prompt.choice] [screen.widths]
#[test]
fn the_list_of_connections_says_that_enter_chooses() {
    for cols in [36, 40, 60, 80, 120] {
        let mut t = Try::empty();
        t.cx.width = Margins::of(cols).width;
        t.home = crate::sample::connections();
        t.paste(TEXT);
        t.press("tab down");
        let drawn = t.drawn(cols);
        let list = t.lines().into_iter().find(|line| line.key == LIST).unwrap();
        let heading = Line::new("", list.right).text();
        assert!(heading.contains("choose"), "{cols}: {heading}\n{drawn}");
        assert!(!drawn.contains("start"), "{cols}\n{drawn}");
        t.press("enter");
        waits(&t, TEXT, "enter");
        assert!(!listing(&t));
        assert!(t.foot().ends_with("start"), "{cols}: {}", t.foot());
    }
}

// [prompt.models] [screen.widths]
#[test]
fn what_somebody_types_in_the_search_stays_in_view_in_the_lowest_panes() {
    for cols in [40, 60, 80] {
        let answer = Arc::new(OnceLock::new());
        let mut prompt = Prompt::default();
        prompt.openrouter.pending = Arc::downgrade(&answer);
        let mut screen = Screen::new(with_prompt(prompt), None, None);
        screen.clock(NOW, 0);
        screen.resize(cols, 24);
        let mut home = sample();
        crate::sample::name_models(&mut home);
        screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 0);
        let draft = "First row\nSecond row\nThird row\nLast row";
        screen.input(Input::Paste(draft.into()), 500);
        screen.input(Input::Key(Key::plain(Code::Tab)), 1_000);
        let rows = screen.frame().rows.iter();
        let mut spots = rows.flat_map(|row| row.spots.iter().map(|spot| (row.y, spot)));
        let search = spots.find_map(|(row, spot)| match &spot.what {
            What::Words(words, _) if words.as_str().trim() == "Search OpenRouter" => {
                Some(Input::Tap {
                    col: spot.x + 1,
                    row,
                })
            }
            _ => None,
        });
        screen.input(search.unwrap(), 2_000);
        screen.input(Input::Paste("coder".into()), 3_000);
        for loaded in [false, true] {
            if loaded {
                let offers: Box<dyn crate::openrouter::Catalog> = Box::new(Offers);
                answer.set(Ok(offers)).unwrap();
                screen.learned(4_000);
            }
            for rows in (1..=24).rev() {
                screen.resize(cols, rows);
                let frame = screen.frame();
                let found = frame.rows.iter().any(|row| row.key == "model lab/coder");
                let canvas = Canvas::new(frame, rows, &Theme::default());
                let shown = canvas.grid.text();
                let (_, row) = canvas
                    .cursor
                    .unwrap_or_else(|| panic!("{cols}x{rows}\n{shown}"));
                let typed = shown.lines().nth(usize::from(row)).unwrap();
                assert!(typed.contains("coder"), "{cols}x{rows}\n{shown}");
                // The highlighted result needs a row under the heading and the search.
                assert_eq!(found, loaded && rows > 2, "{cols}x{rows}\n{shown}");
            }
        }
    }
}

// [prompt.models] [screen.tap]
#[test]
fn a_tap_on_the_draft_leaves_the_search_and_a_tap_on_the_search_moves_its_cursor() {
    let mut t = Try::new();
    crate::sample::name_models(&mut t.home);
    let answer = Arc::new(OnceLock::new());
    answer
        .set(Ok(Box::new(Offers) as Box<dyn crate::openrouter::Catalog>))
        .unwrap();
    t.prompt.openrouter.pending = Arc::downgrade(&answer);
    let before = t.head();
    t.press("tab");
    t.tap("Search OpenRouter");
    t.press("coder");
    let row = |t: &Try, key: &str| {
        let lines = t.lines();
        let line = lines.into_iter().find(|line| line.key == key);
        line.and_then(|line| line.tap).unwrap()
    };
    let tap = row(&t, "search");
    t.prompt.tap_at(&tap, 0, &t.home, &t.cx);
    t.press("x");
    assert!(t.drawn(80).contains("xcoder"), "{}", t.drawn(80));
    waits(&t, TEXT, "a tap on the search");
    let tap = row(&t, "prompt");
    t.prompt.tap_at(&tap, 4, &t.home, &t.cx);
    assert!(!listing(&t));
    assert_eq!(t.head(), before);
    t.press("it space");
    waits(&t, "Fix it the flaky upload test ", "a tap on the draft");
}

// [prompt.models] [screen.guard]
#[test]
fn a_double_enter_or_tap_in_the_list_does_not_send_the_draft() {
    for (cols, taps) in [40, 60, 80, 210]
        .into_iter()
        .flat_map(|c| [(c, false), (c, true)])
    {
        let mut screen = Screen::new(with_prompt(Prompt::default()), None, None);
        screen.clock(NOW, 0);
        screen.resize(cols, 24);
        let all = HomeEvent::All(Box::new(sample()));
        screen.daemon(FromDaemon::Event(all), 0);
        let draw = |screen: &mut Screen| {
            let canvas = Canvas::new(screen.frame(), 24, &Theme::default());
            canvas.grid.text()
        };
        let press = |code| Input::Key(Key::plain(code));
        let starts = |screen: &mut Screen| {
            let start = |e: &Effect| matches!(e, Effect::Ask(_, HomeRequest::Start { .. }));
            screen.effects().iter().filter(|e| start(e)).count()
        };
        screen.input(Input::Paste(TEXT.into()), 500);
        screen.input(press(Code::Tab), 1_000);
        screen.input(press(Code::Down), 1_500);
        let shown = draw(&mut screen);
        assert!(
            shown.contains("choose") && !shown.contains("start"),
            "{shown}"
        );
        let choose = if taps {
            let rows = screen.frame().rows.iter();
            let mut spots = rows.flat_map(|row| row.spots.iter().map(|spot| (row.y, spot)));
            let spot = spots.find_map(|(row, spot)| match &spot.what {
                What::Words(words, _) if words.as_str().contains("choose") => Some(Input::Tap {
                    col: spot.x + 1,
                    row,
                }),
                _ => None,
            });
            spot.unwrap_or_else(|| panic!("{shown}"))
        } else {
            press(Code::Enter)
        };
        for ms in [2_000, 2_200, 2_500] {
            screen.input(choose.clone(), ms);
            let shown = draw(&mut screen);
            assert_eq!(starts(&mut screen), 0, "{cols} at {ms}\n{shown}");
            assert!(shown.contains(TEXT.trim()), "{cols} at {ms}\n{shown}");
            assert!(!shown.contains("choose"), "{cols} at {ms}\n{shown}");
        }
        screen.input(press(Code::Enter), 3_000);
        assert_eq!(starts(&mut screen), 1, "{cols}\n{}", draw(&mut screen));
    }
}

/// Every letter of `old` stands in `new`, in the same order.
fn holds(new: &str, old: &str) -> bool {
    let mut letters = new.chars();
    old.chars().all(|old| letters.any(|new| new == old))
}

fn any_draft() -> impl Strategy<Value = &'static str> {
    proptest::sample::select(vec![
        TEXT,
        "Fix it",
        "Two\nrows ",
        "Ends with \\",
        "Mail me@opus.dev and see /model",
        "日本語 👩‍💻",
    ])
}

/// A key, or else a tap on one of the words that are there.
fn any_step() -> impl Strategy<Value = Result<&'static str, usize>> {
    let keys = vec![
        "tab",
        "shift+tab",
        "enter",
        "enter",
        "enter",
        "esc",
        "ctrl+c",
        "ctrl+c",
        "ctrl+s",
        "up",
        "down",
        "left",
        "right",
        "home",
        "space",
        "u",
        "1",
        "2",
        "3",
        "o",
    ];
    prop_oneof![
        3 => proptest::sample::select(keys).prop_map(Ok),
        1 => (0_usize..200).prop_map(Err),
    ]
}

// [screen.select]
#[test]
fn an_arrow_that_ends_a_selection_keeps_the_prompt() {
    let mut t = Try::empty();
    for sent in ["The older one", "The newer one"] {
        t.prompt.history.started(sent);
    }
    t.press("up");
    for arrow in ["up", "down"] {
        t.press("ctrl+a ctrl+a");
        assert_eq!(t.prompt.field.selected(), Some("The newer one"));
        t.press(arrow);
        assert_eq!(
            (t.prompt.field.selected(), t.text()),
            (None, "The newer one")
        );
    }
    t.press("up");
    assert_eq!(t.text(), "The older one");
}

proptest! {
    // [prompt.models]
    #[test]
    fn nothing_in_a_list_sends_or_loses_the_draft(
        draft in any_draft(),
        recalled in any::<bool>(),
        steps in proptest::collection::vec(any_step(), 1..40),
        cols in proptest::sample::select(vec![40, 60, 80]),
        home in 0..4,
    ) {
        let mut t = Try::empty();
        t.cx.width = Margins::of(cols).width;
        t.cx.tall = home > 0;
        match home {
            0 => {}
            1 => t.home = crate::sample::connections(),
            2 => crate::sample::name_models(&mut t.home),
            _ => {
                for model in t.home.models.iter_mut().flat_map(|row| &mut row.models) {
                    model.room = Room::UsedUp { until: Some(NOW + 9_600) };
                }
            }
        }
        if recalled {
            t.prompt.history.started(draft);
            t.press("up");
        } else {
            t.paste(draft);
        }
        for step in steps {
            if t.prompt.review.is_some() {
                t.press("esc");
            }
            if !listing(&t) {
                t.press("tab");
            }
            prop_assert!(listing(&t), "Tab opened no list for {:?}", t.text());
            let before = t.text().to_owned();
            let what = match step {
                Ok(key) => {
                    t.press(key);
                    key.to_owned()
                }
                Err(nth) => {
                    let lines = t.lines();
                    let taps = lines.iter().flat_map(|line| {
                        let words = line.left.iter().chain(&line.right);
                        let words = words.filter_map(|piece| match piece {
                            Piece::Text { tap, .. } => tap.as_ref(),
                            _ => None,
                        });
                        words.chain(&line.tap)
                    });
                    let taps: Vec<_> = taps.collect();
                    let tap = taps[nth % taps.len()];
                    let did = t.prompt.tap(tap, &t.home, &t.cx);
                    t.note(did);
                    tap.0.clone()
                }
            };
            prop_assert!(t.starts().is_empty(), "{what} sent {:?}", t.sent);
            // A letter that the list has no use for goes into the draft and closes the list.
            let after = t.text();
            prop_assert!(
                after == before || !listing(&t) && holds(after, &before),
                "{what} made {after:?} of {before:?}"
            );
        }
    }
}
