// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What holds in the prompt however much there is, and however wide the pane is: a key is quick,
//! no word gets lost, and none is cut.

use super::*;
use crate::keys::Input;
use crate::layout::Spot;
use crate::link::FromDaemon;
use crate::paint::Painter;
use crate::saved::Saved;
use crate::screen::{Effect, Screen, with_prompt};
use crate::theme::Theme;
use std::collections::BTreeSet;
use std::ops::Bound::{Excluded, Unbounded};
use std::time::{Duration, Instant};

fn screen(prompt: Prompt, saved: Saved) -> Screen {
    let mut screen = Screen::new(with_prompt(prompt), Some(saved), None);
    screen.clock(NOW, 0);
    screen.resize(80, 40);
    screen
}

fn first(home: Home) -> Saved {
    Saved::new(Some(home), serde_json::Map::new(), None)
}

fn prompt_medians<const N: usize>(mut pairs: [impl FnMut() -> [Duration; 2]; N]) -> [Duration; N] {
    // Visit every prompt in each round so a brief slowdown affects only part of
    // its sample. Keep the upper median of all 30 keys, including the first round.
    let mut samples = [[Duration::ZERO; 30]; N];
    for start in [0, 10, 20] {
        for (pair, times) in pairs.iter_mut().zip(&mut samples) {
            for keys in times[start..start + 10].chunks_exact_mut(2) {
                keys.copy_from_slice(&pair());
            }
        }
    }
    samples.map(|mut times| {
        times.sort_unstable();
        times[times.len() / 2]
    })
}

#[test]
fn prompt_samples_keep_all_thirty_keys_and_the_upper_median_across_rounds() {
    let order = std::cell::RefCell::new(Vec::new());
    let cases = [0, 1, 2].map(|case| {
        // One slow round, two slow round medians, and exactly half the keys slow.
        let slow = [[10, 0, 0], [6, 6, 2], [10, 4, 1]][case];
        let order = &order;
        let mut key = 0;
        move || {
            order.borrow_mut().push(case);
            std::array::from_fn(|_| {
                let ms = if key % 10 < slow[key / 10] { 12 } else { 4 };
                key += 1;
                Duration::from_millis(ms)
            })
        }
    });
    assert_eq!(prompt_medians(cases), [4, 4, 12].map(Duration::from_millis));
    let expected: Vec<_> = [0, 1, 2]
        .repeat(3)
        .into_iter()
        .flat_map(|i| [i; 5])
        .collect();
    assert_eq!(order.into_inner(), expected);
}

/// A key, up to the bytes for the terminal, with 500 sessions, a full field, and 50,000 files.
/// The loop also compares what is saved before a key and after it. `[speed]` in a commit's
/// message runs it in a release build.
///
/// Provisional CI budget recalibration (2026-12-25): raised from 8 ms to 12 ms after commit
/// `67ae4913b` added `saved_parts` comparison to the timed loop. Six hosted
/// `x86_64-unknown-linux-musl` runs on unchanged `vapor-home` measured `home_prompt_moves_ms`
/// at 6.756, 6.889, 7.946, 8.121, 8.132, and 8.534 ms across GitHub runner CPU SKUs (3/6 failed
/// at 8 ms; runs 51484535305, 51487653222, 51584901680, 51596733588, and 51694727464 x2).
#[test]
#[ignore = "measures time"]
fn a_key_takes_under_twelve_milliseconds() {
    const LIMIT_MS: u64 = 12;
    const ROW: &str = "Move the retry behind the upload lock, and add a case for it. ";
    let home = crate::sample::many(500);
    let paths: Vec<_> = (0..50_000)
        .map(|n| format!("crates/module_{}/src/swap_{n}.rs", n / 100))
        .collect();
    let paths: Vec<_> = paths.iter().map(String::as_str).collect();
    // Up to a thousand letters aren't folded, so all of them are drawn and searched.
    let open: Vec<_> = (0..1_000).map(|_| ROW.repeat(16)).collect();
    let folded = vec![format!("{ROW}\n").repeat(16_000)];
    let days: [(&str, Vec<String>, &str, [&str; 2]); 7] = [
        ("empty", vec![], "", ["x", "back"]),
        ("folded", folded, "", ["x", "back"]),
        ("full", open.clone(), "", ["x", "back"]),
        ("moves", open, "", ["up", "down"]),
        ("models", vec![], "tab", ["down", "up"]),
        ("files", vec![], "see space @", ["s", "back"]),
        ("commands", vec![], "/", ["down", "up"]),
    ];
    let names = days.each_ref().map(|day| day.0);
    let cases = days.map(|(_, texts, before, pressed)| {
        let prompt = Prompt {
            files: Some(Indexed {
                folder: Pick::default().choice(&home).folder.unwrap(),
                files: Files::named(&paths),
                since: NOW,
                fresh: false,
            }),
            ..Prompt::default()
        };
        let mut screen = screen(prompt, first(home.clone()));
        screen.resize(315, 87);
        let mut painter = Painter::new(Theme::default());
        let mut ms = 10_000;
        for text in texts {
            screen.input(Input::Paste(text), ms);
        }
        let mut press = move |key| {
            ms += 1_000;
            let start = Instant::now();
            let before = screen.saved_parts();
            screen.input(Input::Key(key), ms);
            let changed = screen.saved_parts() != before;
            let bytes = painter.draw(screen.frame(), 87, ms);
            std::hint::black_box((bytes, changed));
            start.elapsed()
        };
        for key in keys(before) {
            press(key);
        }
        for name in pressed {
            press(keys(name)[0]);
        }
        move || pressed.map(|n| press(keys(n)[0]))
    });
    for (what, took) in names.into_iter().zip(prompt_medians(cases)) {
        let in_ms = took.as_secs_f64() * 1_000.0;
        println!("PERF_METRIC home_prompt_{what}_ms={in_ms:.3}");
        assert!(
            took < Duration::from_millis(LIMIT_MS),
            "{what} took {took:?}"
        );
    }
}

type State = (&'static str, fn(&mut Try));

/// What can stand around the text while no list is open.
const STATES: [State; 15] = [
    ("as it opens", |_| ()),
    ("medium", |t| _ = t.press("shift+tab shift+tab shift+tab")),
    ("with Ultra", |t| _ = t.press("shift+tab")),
    ("a mission", |t| _ = t.press("@mission space")),
    ("a login", |t| t.prompt.pick.login = Some("claude-a".into())),
    ("used up", |t| {
        let until = Some(NOW + 9_600);
        t.home.models[0].models[1].room = Room::UsedUp { until };
        t.press("enter");
    }),
    ("used up for days", |t| {
        let until = Some(NOW + 3 * 86_400);
        t.home.models[0].models[1].room = Room::UsedUp { until };
    }),
    ("on hold", |t| {
        picker::tests::hold_claude(&mut t.home, None);
        t.press("enter");
    }),
    ("another model", |t| {
        t.press("ctrl+c");
        let until = Some(NOW + 9_600);
        t.home.models[0].models[1].room = Room::UsedUp { until };
        t.home.choices.instead = instead::astra();
        t.paste(TEXT);
    }),
    ("starting", |t| _ = t.press("enter")),
    ("started", |t| {
        t.press("enter");
        t.reply(HomeReply::Started { id: "one".into() });
    }),
    ("refused", |t| {
        t.press("enter");
        t.refuse("Rex isn't running. Open Rex, and press Enter again.");
    }),
    ("saved", |t| {
        t.press("shift+tab ctrl+s");
        t.reply(HomeReply::Done);
    }),
    ("cleared", |t| _ = t.press("ctrl+c")),
    ("earlier", |t| _ = t.press("ctrl+c up")),
];

fn rows(t: &Try) -> Vec<Line> {
    let (home, cx) = (&t.home, &t.cx);
    let head = t.prompt.head(home, cx).unwrap();
    let mut rows = head.rows(cx.width, cx.tall, true);
    rows.extend(t.prompt.lines(home, cx));
    let foot = t.prompt.foot(home, cx);
    rows.push(fit::line(foot.left, foot.right, cx.width));
    rows
}

#[test]
fn no_width_cuts_a_word_around_the_text() {
    // A short form isn't a cut, and `max·u` is one.
    const SHORT: [&str; 3] = ["cla", "max", "med"];
    let mut cut = BTreeSet::new();
    for (state, make) in STATES {
        let mut t = Try::new();
        make(&mut t);
        let mut drawn = Vec::new();
        for tall in [false, true] {
            for width in 27..=200 {
                (t.cx.width, t.cx.tall) = (width, tall);
                cut.extend(too_long(&t).map(|row| format!("{state} at {width}: {row}")));
                drawn.extend(rows(&t).iter().map(Line::text));
            }
        }
        let words: BTreeSet<&str> = (drawn.iter().flat_map(|row| row.split_whitespace()))
            .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric()))
            .filter(|word| word.len() > 1 && word.starts_with(char::is_alphabetic))
            .collect();
        for word in &words {
            // In this order, a word that goes on where this one ends comes next.
            let next = words.range::<str, _>((Excluded(*word), Unbounded)).next();
            // The save message says "Home starts with" above "Enter start".
            if next
                .is_some_and(|next| next.starts_with(word) && (*word, *next) != ("start", "starts"))
                && !SHORT.contains(word)
            {
                cut.insert(format!("{state}: {word}"));
            }
        }
    }
    // The longest names stand on the narrowest panes.
    let models = Try::new()
        .home
        .models
        .into_iter()
        .flat_map(|row| row.models);
    for family in models.map(|model| model.family) {
        let until = Some(NOW + 3 * 86_400);
        for room in [Room::Ready, Room::UsedUp { until }, Room::NoLogin] {
            for ultra in [false, true] {
                let mut t = Try::new();
                crate::sample::name_models(&mut t.home);
                t.prompt.pick = Pick::default().with(Target::Model(family));
                if ultra {
                    t.prompt.pick.switch_ultra(&t.home);
                }
                for model in t.home.models.iter_mut().flat_map(|row| &mut row.models) {
                    model.room = room;
                }
                for (width, tall) in (27..=60).flat_map(|n| [(n, false), (n, true)]) {
                    (t.cx.width, t.cx.tall) = (width, tall);
                    cut.extend(too_long(&t).map(|row| format!("{room:?} at {width}: {row}")));
                }
            }
        }
    }
    assert!(cut.is_empty(), "{cut:#?}");
}

/// The rows that don't fit, or that end in the middle of a word. A path may begin at one of its
/// folders.
fn too_long(t: &Try) -> impl Iterator<Item = String> {
    let width = usize::from(t.cx.width);
    rows(t).into_iter().filter_map(move |row| {
        let text = row.text();
        let cells = picker::width(&row.left) + picker::width(&row.right);
        (cells > width || text.replace("…/", "").contains('…')).then_some(text)
    })
}

#[test]
fn no_row_moves_while_the_choice_changes() {
    for cols in [30, 36, 54, 84, 99, 104, 156, 315, 360] {
        for tall in [false, true] {
            let mut t = Try::new();
            (t.cx.width, t.cx.tall) = (Margins::of(cols).width, tall);
            let keys = |t: &Try| rows(t).into_iter().map(|row| row.key).collect::<Vec<_>>();
            let first = keys(&t);
            // All the levels, and then a model of each kind.
            let levels = ["shift+tab"; 7].into_iter();
            for pressed in levels.chain(["@sol space", "@kimi space", "@mission space"]) {
                t.press(pressed);
                assert_eq!(keys(&t), first, "{pressed} at {cols}");
            }
        }
    }
}

#[test]
fn an_empty_prompt_leads_to_the_page_of_keys() {
    let mut screen = screen(Prompt::default(), first(crate::sample::busy()));
    screen.resize(104, 40);
    let hint = |screen: &mut Screen| {
        let tap = Some(Tap(Hit::Keys.tap()));
        screen.frame().rows.iter().find_map(|row| {
            let spot = row.spots.iter().find(|spot| spot.tap == tap)?;
            Some((spot.x, row.y))
        })
    };
    let at = hint(&mut screen);
    screen.input(Input::Key(keys("x")[0]), 2_000);
    assert_eq!(hint(&mut screen), None, "a `?` is a letter there");
    screen.input(Input::Key(keys("back")[0]), 4_000);
    assert_eq!(hint(&mut screen), at);
    let (col, row) = at.unwrap();
    screen.input(Input::Tap { col, row }, 6_000);
    let mut spots = screen.frame().rows.iter().flat_map(|row| &row.spots);
    let page = |spot: &Spot| match &spot.what {
        What::Words(words, _) => words.as_str().starts_with("start a session"),
        _ => false,
    };
    assert!(spots.any(page));
}

/// What somebody does between two words.
#[derive(Debug, Clone)]
enum Does {
    Press(&'static str),
    PasteLines,
    Resize(u16, u16),
    /// Vapor ends, and a new one goes on from its file.
    Restart,
    /// The daemon answers the start that waits longest.
    Answer(bool),
}

fn does() -> impl Strategy<Value = Does> {
    let keys = [
        "tab",
        "shift+tab",
        "enter",
        "esc",
        "up",
        "down",
        "left",
        "right",
        "ctrl+c",
        "ctrl+s",
        "space",
        "home",
    ];
    prop_oneof![
        8 => proptest::sample::select(keys.to_vec()).prop_map(Does::Press),
        1 => Just(Does::PasteLines),
        2 => proptest::sample::select(vec![(30, 24), (54, 40), (104, 39), (156, 82)])
            .prop_map(|(cols, rows)| Does::Resize(cols, rows)),
        1 => Just(Does::Restart),
        3 => any::<bool>().prop_map(Does::Answer),
    ]
}

fn walk() -> impl Strategy<Value = Vec<(Does, &'static str)>> {
    let letters = proptest::sample::select(vec!["w", "u", "1", "y", "x", "l"]);
    proptest::collection::vec((does(), letters), 0..24)
}

/// Each word is typed at once, wherever the highlight stands and whatever is open. In the end
/// it is in the prompt, in one that started or waits, or one undo away.
fn every_word_stays(acts: Vec<(Does, &str)>) -> Result<(), TestCaseError> {
    let mut screen = screen(Prompt::default(), first(crate::sample::busy()));
    let (mut ms, mut words) = (10_000, Vec::new());
    let (mut asked, mut started): (Vec<(u64, String)>, _) = (Vec::new(), String::new());
    let read = |screen: &Screen| {
        let mut saved = screen.saved_parts()["prompt"].clone();
        // It only tells a second try from another start, and nobody sees it.
        saved["again"].take();
        saved.to_string()
    };
    for (n, (does, letter)) in acts.into_iter().enumerate() {
        // Its first letter does something of its own in some lists.
        let word = format!("{letter}{n}q");
        for key in keys(&word) {
            ms += 50;
            screen.input(Input::Key(key), ms);
            screen.prepare();
        }
        words.push(word);
        ms += 1_000;
        match does {
            Does::Press(name) => screen.input(Input::Key(keys(name)[0]), ms),
            Does::PasteLines => {
                let word = format!("line{n}q");
                screen.input(Input::Paste(format!("{word}\n").repeat(3_000)), ms);
                words.push(word);
            }
            Does::Resize(cols, rows) => screen.resize(cols, rows),
            Does::Restart => {
                // Undo ends here, so only what it would bring back may go.
                let kept = read(&screen);
                words.retain(|word| kept.contains(&**word) || started.contains(&**word));
                let saved = screen.save(None);
                screen = self::screen(Prompt::default(), saved);
                asked.clear();
            }
            Does::Answer(starts) => {
                if let Some((number, prompt)) = (!asked.is_empty()).then(|| asked.remove(0)) {
                    let reply = if starts {
                        started += &prompt;
                        HomeReply::Started {
                            id: format!("s{n}"),
                        }
                    } else {
                        HomeReply::Refused {
                            why: Refusal::Rex,
                            say: "Rex is busy.".into(),
                        }
                    };
                    screen.daemon(FromDaemon::Reply(number, reply), ms);
                    screen.settle(ms + 500);
                }
            }
        }
        screen.prepare();
        for effect in screen.effects() {
            if let Effect::Ask(number, HomeRequest::Start { prompt, .. }) = effect {
                asked.push((number, prompt));
            }
        }
    }
    let mut seen = started + &read(&screen);
    for _ in 0..60 {
        words.retain(|word| !seen.contains(&**word));
        if words.is_empty() {
            break;
        }
        ms += 1_000;
        screen.input(Input::Key(keys("ctrl+z")[0]), ms);
        seen = read(&screen);
    }
    words.retain(|word| !seen.contains(&**word));
    prop_assert!(words.is_empty(), "{words:?} are gone");
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]
    #[test]
    fn no_word_gets_lost(acts in walk()) {
        every_word_stays(acts)?;
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2_100))]
    /// Now and then the few walks above miss something, and somebody else finds it.
    #[test]
    #[ignore = "It takes too long in a debug build. The speed test's build runs it."]
    fn no_word_gets_lost_on_thousands_of_walks(acts in walk()) {
        every_word_stays(acts)?;
    }
}
