// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::layout::is_blank;
use crate::sample;
use proptest::prelude::*;
use std::collections::BTreeSet;

const FIXED: &str = "VAPOR_AUTO_SWITCH_SLOT turns this off in the Vapor service.";
/// More rows than any list needs.
const TALL: usize = 200;

/// The settings with a change.
fn with(change: impl FnOnce(&mut Settings)) -> Settings {
    let mut settings = sample::quiet().settings;
    change(&mut settings);
    settings
}

fn set(settings: &mut Settings, setting: Setting, on: bool, fixed: Option<&str>) {
    let row = settings.rows.iter_mut().find(|row| row.setting == setting);
    let row = row.unwrap();
    (row.on, row.fixed) = (on, fixed.map(str::to_owned));
}

/// The settings with a change to the row of the quality.
fn quality(change: impl FnOnce(&mut QualityRow)) -> Settings {
    with(|settings| change(settings.quality.as_mut().unwrap()))
}

fn choose(quality: Quality) -> Chosen {
    Chosen {
        quality: Some(quality),
        ..Chosen::default()
    }
}

fn all(settings: &Settings) -> List {
    List::of(&ALL, settings, &Chosen::default())
}

fn rows(list: &List, width: u16, room: usize) -> Rows {
    let cx = Cx {
        width,
        rows: 60,
        room: None,
        tall: false,
        tiles: false,
        beside: None,
        focused: true,
        now: 0,
        utc_offset: 0,
    };
    list.rows(&cx, room)
}

/// The rows of this item.
fn lines(list: &List, width: u16, what: What) -> Vec<Line> {
    let rows = rows(list, width, TALL).lines.into_iter();
    rows.filter(|line| line.key == what.name()).collect()
}

fn text(lines: &[Line]) -> String {
    let rows = lines.iter().map(|line| {
        let indent = usize::from(line.indent);
        format!("{:indent$}{}", "", line.text())
    });
    rows.collect::<Vec<_>>().join("\n")
}

/// The mark and the name of each item in these rows. `>` has the highlight.
pub(crate) fn listed(rows: &[Line]) -> Vec<String> {
    let named = rows.iter().filter_map(|line| {
        let Some(Piece::Text { text, .. }) = line.left.first() else {
            return None;
        };
        let marks = ["(•) ", "( ) ", "[✓] ", "[ ] "];
        let named = marks.iter().any(|mark| text.starts_with(mark));
        let mark = if line.marked { "> " } else { "" };
        named.then(|| format!("{mark}{text}"))
    });
    named.collect()
}

/// The words of these pieces with their tone.
fn words(pieces: &[Piece]) -> Vec<(Tone, &str)> {
    let pieces = pieces.iter().map(|piece| match piece {
        Piece::Text { tone, text, .. } => (*tone, text.as_str()),
        other => panic!("{other:?}"),
    });
    pieces.collect()
}

fn item(list: &List, what: What) -> &Item {
    list.items.iter().find(|item| item.what == what).unwrap()
}

#[test]
fn settings_has_each_of_them_once() {
    assert_eq!(ALL.len(), Setting::ALL.len());
    assert_eq!(BTreeSet::from(ALL), BTreeSet::from(Setting::ALL));
}

#[test]
fn a_sentence_stands_beside_its_name_or_under_it() {
    let settings = with(|settings| set(settings, Setting::ContinueTurns, false, None));
    let list = List::of(&Setting::FIRST_RUN, &settings, &Chosen::default());
    assert_eq!(
        text(&rows(&list, 75, 18).lines),
        "\
Model quality for new sessions     Best uses up your limits sooner.
(•) Best                           Opus and Astra max, Neon xhigh.
( ) Balanced                       Opus, Astra, and Neon at medium.

Vapor does these without asking.
[✓] Claim usage resets             Free ones only, never paid ones.

[✓] Approve routine permissions    Pushes and deploys go through. Money,
                                   secrets, and big deletions need you.

[ ] Continue incomplete turns      After an error, a limit, or an answer
                                   that leaves requested work undone.

[✓] Switch logins at usage limits  The conversation goes along, also to
                                   another client.

[✓] Summarize sessions             Session text goes to Claude, Codex, or
                                   Antigravity, at most 20 cents a day."
    );
    // The models are short, so they still stand beside their words here.
    let under = "\
Model quality for new sessions
Best uses up your limits sooner.
(•) Best      Opus and Astra max, Neon xhigh.
( ) Balanced  Opus, Astra, and Neon at medium.

Vapor does these without asking.

[✓] Claim usage resets
    Free ones only, never paid ones.

[✓] Approve routine permissions
    Pushes and deploys go through. Money,
    secrets, and big deletions need you.
";
    let shown = text(&rows(&list, 57, TALL).lines);
    assert!(shown.starts_with(under), "{shown}");
    // On a phone, everything to press has space under it.
    let phone = "\
Model quality for new sessions
Best uses up your limits sooner.

(•) Best
    Opus and Astra max, Neon xhigh.

( ) Balanced
    Opus, Astra, and Neon at medium.

Vapor does these without asking.

[✓] Claim usage resets
    Free ones only, never paid ones.

[✓] Approve routine permissions
    Pushes and deploys go through.
    Money, secrets, and big deletions
    need you.
";
    let shown = text(&rows(&list, 37, 0).lines);
    assert!(shown.starts_with(phone), "{shown}");
    // The narrowest one has no room for the longest names in one row.
    let shown = text(&rows(&list, 27, 0).lines);
    let start = "\
Model quality for new
sessions
Best uses up your
limits sooner.

(•) Best
    Opus and Astra max,
    Neon xhigh.
";
    assert!(shown.starts_with(start), "{shown}");
    let wrapped = "
[✓] Switch logins at usage
    limits
    The conversation goes
    along, also to
    another client.
";
    assert!(shown.contains(wrapped), "{shown}");
}

#[test]
fn each_sentence_is_short_from_eighty_columns_on_and_never_ends_with_a_word_alone() {
    let mut settings = sample::quiet().settings;
    for others in [true, false] {
        set(&mut settings, Setting::OtherClients, others, None);
        for saved in [None, Some("Opus high")] {
            settings.quality.as_mut().unwrap().saved = saved.map(str::to_owned);
            let list = all(&settings);
            for width in 27..=140 {
                let Rows { lines, at, .. } = rows(&list, width, TALL);
                for (n, first) in at.iter().enumerate() {
                    let own = lines[*first..].iter();
                    let own = own.take_while(|line| line.key == list.items[n].what.name());
                    let own: Vec<_> = own.collect();
                    let last = own.last().unwrap().text();
                    assert!(last.trim().contains(' '), "{last} at {width}");
                    assert!(width < 75 || own.len() <= 2, "{last} at {width}");
                }
                let heading = lines.iter().take_while(|line| line.key == "list");
                let heading: Vec<_> = heading.map(Line::text).collect();
                let last = heading.last().unwrap();
                assert!(last.trim().contains(' '), "{last} at {width}");
                assert!(width < 75 || heading.len() <= 2, "{last} at {width}");
            }
        }
    }
}

#[test]
fn space_goes_first_where_it_tells_the_most() {
    let settings = sample::quiet().settings;
    let list = List::of(&Setting::FIRST_RUN, &settings, &Chosen::default());
    let blanks = |rows: &Rows| {
        let lines = rows.lines.iter().enumerate();
        let blank = lines.filter(|(_, line)| is_blank(line));
        blank.map(|(n, _)| n).collect::<Vec<_>>()
    };
    let used = rows(&list, 75, 13);
    assert_eq!((used.lines.len(), used.spare), (13, 0));
    for (room, space, spare) in [
        (13, vec![], 0),
        // Between the quality and the switches.
        (14, vec![3], 0),
        // Between the switches, and only between all of them.
        (17, vec![3], 0),
        (18, vec![3, 6, 9, 12, 15], 0),
        // Under the words above them.
        (19, vec![3, 5, 7, 10, 13, 16], 0),
        (22, vec![3, 5, 7, 10, 13, 16], 3),
    ] {
        let rows = rows(&list, 75, room);
        assert_eq!((blanks(&rows), rows.spare), (space, spare), "{room}");
        assert!(rows.lines.len() <= room);
    }
    // One that scrolls anyway has all of it.
    for (width, room) in [(75, 12), (37, 12), (37, TALL)] {
        let rows = rows(&list, width, room);
        assert!(rows.spare > TALL, "{room} at {width}");
        assert!(is_blank(&rows.lines[rows.at[3] - 1]));
    }
    // Without the quality there is nothing to keep apart.
    let alone = with(|settings| settings.quality = None);
    let list = List::of(&[Setting::ClaimResets], &alone, &Chosen::default());
    let rows = rows(&list, 75, 2);
    assert_eq!((rows.at, rows.lines.len(), rows.spare), (vec![1], 2, 0));
}

#[test]
fn nothing_moves_when_somebody_chooses() {
    let models = [
        (
            "Opus and Astra max, Neon xhigh",
            "Opus, Astra, and Neon at medium",
        ),
        ("Opus max", "Opus at medium"),
        ("", ""),
    ];
    let unknown = "This Vapor doesn't know the saved word, so it uses Best.";
    for (best, balanced) in models {
        for (saved, note) in [
            (None, None),
            (Some("Opus high"), None),
            (None, Some(unknown)),
        ] {
            let settings = quality(|row| {
                (row.best, row.balanced) = (best.into(), balanced.into());
                (row.saved, row.note) = (saved.map(str::to_owned), note.map(str::to_owned));
            });
            for width in 27..=140 {
                let at = |chosen: &Chosen| rows(&List::of(&ALL, &settings, chosen), width, TALL).at;
                let before = at(&Chosen::default());
                for quality in Quality::ALL {
                    assert_eq!(
                        at(&choose(quality)),
                        before,
                        "{saved:?} {note:?} at {width}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_tap_on_any_row_of_an_item_is_for_that_item() {
    let list = all(&sample::quiet().settings);
    for width in [27, 37, 57, 75] {
        let Rows { lines, at, .. } = rows(&list, width, TALL);
        let first: Vec<_> = at.iter().map(|at| lines[*at].key.as_str()).collect();
        let names: Vec<_> = list.items.iter().map(|item| item.what.name()).collect();
        assert_eq!(first, names);
        for line in &lines {
            let tap = line.tap.as_ref().map(|tap| tap.0.as_str());
            let own = names
                .contains(&line.key.as_str())
                .then_some(line.key.as_str());
            assert_eq!(tap, own, "{}", line.text());
        }
    }
}

// [settings.first-run]
#[test]
fn the_quality_shows_what_new_sessions_start_with() {
    let shown = |settings: &Settings, chosen: &Chosen| {
        let list = List::of(&[], settings, chosen);
        text(&rows(&list, 75, TALL).lines)
    };
    let none = Chosen::default();
    let best = "\
Model quality for new sessions  Best uses up your limits sooner.
(•) Best                        Opus and Astra max, Neon xhigh.
( ) Balanced                    Opus, Astra, and Neon at medium.";
    let balanced = best.replace("(•) Best", "( ) Best");
    let balanced = balanced.replace("( ) Balanced", "(•) Balanced");
    let mut settings = sample::quiet().settings;
    assert_eq!(shown(&settings, &none), best);
    assert_eq!(shown(&settings, &choose(Quality::Balanced)), balanced);

    // A model that the person saved goes before both, until they choose one of them.
    settings.quality.as_mut().unwrap().saved = Some("Opus high".into());
    let saved = "\
Model quality for new sessions  You saved Opus high. Choose Best or Balanced
                                to use that instead.
( ) Best                        Opus and Astra max, Neon xhigh.
( ) Balanced                    Opus, Astra, and Neon at medium.";
    // It would be a sentence of three rows for no reason in a wider column.
    assert_eq!(shown(&settings, &none).replace("  \n", "\n"), saved);
    for (quality, then) in [(Quality::Best, best), (Quality::Balanced, &balanced)] {
        let then = then.replacen('\n', "\n\n", 1);
        assert_eq!(shown(&settings, &choose(quality)), then);
    }

    // A word that only a later Vapor knows is explained, and Best counts.
    let unknown = "This Vapor doesn't know the saved word, so it uses Best.";
    let settings = quality(|row| row.note = Some(unknown.into()));
    let list = List::of(&[], &settings, &none);
    assert_eq!(list.about[0], unknown);
    assert!(item(&list, What::Quality(Quality::Best)).on);

    // Without a client there are no models to name.
    let settings = quality(|row| (row.best, row.balanced) = (String::new(), String::new()));
    let words = "\
Model quality for new sessions  Best uses up your limits sooner.
(•) Best
( ) Balanced";
    assert_eq!(shown(&settings, &none), words);
    // An earlier daemon knows nothing about it.
    let settings = with(|settings| settings.quality = None);
    assert_eq!(shown(&settings, &none), "");
}

#[test]
fn switching_says_whether_it_can_go_to_another_client() {
    let which = What::Switch(Setting::SwitchLogins);
    let says = |settings: &Settings, chosen: &Chosen| {
        let list = List::of(&[Setting::SwitchLogins], settings, chosen);
        item(&list, which).says.clone()
    };
    let settings = sample::quiet().settings;
    let mut chosen = Chosen::default();
    assert_eq!(says(&settings, &chosen), TO_CLIENTS);
    let off = with(|settings| set(settings, Setting::OtherClients, false, None));
    assert_eq!(says(&off, &chosen), Setting::SwitchLogins.says());
    // Also when the person chose that a moment ago.
    chosen.to.insert(Setting::OtherClients, false);
    assert_eq!(says(&settings, &chosen), Setting::SwitchLogins.says());
}

#[test]
fn what_nobody_expects_stands_out_while_it_is_so() {
    let which = What::Switch(Setting::ApprovePermissions);
    let bright = |settings: &Settings, width| {
        let lines = lines(&all(settings), width, which);
        let pieces = lines.iter().flat_map(|line| words(&line.left));
        let bright = pieces.filter(|(tone, _)| *tone == Tone::Text).skip(1);
        bright.map(|(_, words)| words).collect::<Vec<_>>().join(" ")
    };
    let settings = sample::quiet().settings;
    for width in [27, 37, 57, 75, 140] {
        assert_eq!(bright(&settings, width), "Pushes and deploys go through.");
        let off = with(|settings| set(settings, which_setting(which), false, None));
        assert_eq!(bright(&off, width), "");
        let fixed = with(|settings| set(settings, which_setting(which), true, Some(FIXED)));
        let name = lines(&all(&fixed), width, which);
        let name = name.iter().flat_map(|line| words(&line.left));
        assert!(name.into_iter().all(|(tone, _)| tone == Tone::Dim));
    }
}

fn which_setting(what: What) -> Setting {
    match what {
        What::Switch(setting) => setting,
        What::Quality(_) => panic!("{what:?}"),
    }
}

#[test]
fn a_note_stands_in_for_a_sentence_except_where_that_asks_for_a_yes() {
    let note = "The next summary would exceed the daily limit.";
    let mut settings = with(|settings| {
        let mut rows = settings.rows.iter_mut();
        let row = rows.find(|row| row.setting == Setting::SummarizeSessions);
        row.unwrap().note = Some(note.into());
    });
    let which = What::Switch(Setting::SummarizeSessions);
    let list = all(&settings);
    let shown = item(&list, which);
    assert_eq!((shown.says.as_str(), shown.fixed), (note, false));
    // The list of the first run has to name the price.
    settings.confirmed = false;
    assert_eq!(
        item(&all(&settings), which).says,
        Setting::SummarizeWithClaudeCodexAntigravity.says()
    );
}

#[test]
fn another_client_stands_under_the_switch_it_needs_and_is_dim_without_it() {
    let which = What::Switch(Setting::OtherClients);
    let shown = |settings: &Settings| {
        let list = all(settings);
        let at = list.items.iter().position(|item| item.what == which);
        assert_eq!(list.items[at.unwrap() - 1].what.name(), "switch-logins");
        lines(&list, 48, which)
    };
    let name = "[✓] Also switch to another client";
    let on = shown(&sample::quiet().settings);
    assert_eq!(on[0].indent, 2);
    assert_eq!(words(&on[0].left), [(Tone::Text, name)]);
    assert_eq!(on[1].text(), "When one client's logins are used up.");
    // It keeps its own value, and says what it waits for.
    let off = shown(&with(|settings| {
        set(settings, Setting::SwitchLogins, false, None);
    }));
    assert_eq!(off[0].indent, 2);
    assert_eq!(words(&off[0].left), [(Tone::Dim, name)]);
    assert_eq!(off[1].text(), "Only while the switch above is on.");
}

#[test]
fn one_that_is_fixed_says_why_and_keeps_its_value() {
    let settings = with(|settings| {
        set(settings, Setting::SwitchLogins, false, Some(FIXED));
        settings.quality.as_mut().unwrap().fixed = Some("Set in the service.".into());
    });
    let mut chosen = Chosen {
        quality: Some(Quality::Balanced),
        to: [(Setting::SwitchLogins, true)].into(),
    };
    let which = [Setting::SwitchLogins, Setting::ClaimResets];
    let list = List::of(&which, &settings, &chosen);
    assert_eq!(
        text(&rows(&list, 48, 11).lines),
        "\
Model quality for new sessions
Set in the service.
(•) Best      Opus and Astra max, Neon xhigh.
( ) Balanced  Opus, Astra, and Neon at medium.

Vapor does these without asking.
[ ] Switch logins at usage limits
    VAPOR_AUTO_SWITCH_SLOT turns this off in the
    Vapor service.
[✓] Claim usage resets
    Free ones only, never paid ones."
    );
    let before = chosen.clone();
    for item in &list.items[..3] {
        assert_eq!(item.enter(), "");
        chosen.turn(item);
    }
    assert_eq!(chosen, before);
    // The daemon could refuse everything because of one of them.
    assert_eq!(
        chosen.ask(&list.items, true),
        HomeRequest::Set {
            to: [(Setting::ClaimResets, true)].into(),
            quality: None,
            confirm: true,
        }
    );
}

#[test]
fn enter_does_to_an_item_what_the_words_say() {
    let settings = sample::quiet().settings;
    let mut chosen = Chosen::default();
    let (best, balanced) = (
        What::Quality(Quality::Best),
        What::Quality(Quality::Balanced),
    );
    let claim = What::Switch(Setting::ClaimResets);
    let mut enter = |what: What| {
        let of = |chosen: &Chosen| {
            let list = List::of(&ALL, &settings, chosen);
            let item = item(&list, what);
            (item.enter(), item.clone())
        };
        let (says, item) = of(&chosen);
        chosen.turn(&item);
        (says, of(&chosen).1.on)
    };
    // The chosen quality has nothing to do.
    assert_eq!(enter(best), ("", true));
    assert_eq!(enter(balanced), ("Enter chooses it.", true));
    assert_eq!(enter(balanced), ("", true));
    assert_eq!(enter(best), ("Enter chooses it.", true));
    assert_eq!(enter(claim), ("Enter turns it off.", false));
    assert_eq!(enter(claim), ("Enter turns it on.", true));

    // What was chosen last counts.
    let mut later = Chosen::default();
    later.to.insert(Setting::ClaimResets, false);
    chosen.join(later);
    assert!(!chosen.to[&Setting::ClaimResets]);
    assert_eq!(chosen.quality, Some(Quality::Best));
}

#[test]
fn either_quality_takes_the_place_of_a_saved_model() {
    let settings = quality(|row| row.saved = Some("Opus high".into()));
    for quality in Quality::ALL {
        let list = List::of(&[], &settings, &Chosen::default());
        assert!(list.items.iter().all(|item| !item.on));
        let mut chosen = Chosen::default();
        chosen.turn(item(&list, What::Quality(quality)));
        assert_eq!(chosen, choose(quality));
        let list = List::of(&[], &settings, &chosen);
        assert!(item(&list, What::Quality(quality)).on);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn every_row_fits_and_no_word_gets_lost(
        width in 27_u16..=140,
        room in 0_usize..60,
        switches in proptest::collection::vec((any::<bool>(), any::<bool>()), 7),
        (balanced, fixed, saved) in any::<(bool, bool, bool)>(),
        first in any::<bool>(),
    ) {
        let settings = with(|settings| {
            for (row, (on, fixed)) in settings.rows.iter_mut().zip(&switches) {
                row.on = *on;
                row.fixed = fixed.then(|| FIXED.to_owned());
            }
            let quality = settings.quality.as_mut().unwrap();
            quality.value = if balanced { Quality::Balanced } else { Quality::Best };
            quality.fixed = fixed.then(|| FIXED.to_owned());
            quality.saved = saved.then(|| "Opus high".to_owned());
        });
        let which: &[Setting] = if first { &Setting::FIRST_RUN } else { &ALL };
        let list = List::of(which, &settings, &Chosen::default());
        prop_assert_eq!(list.items.len(), which.len() + 2);
        let rows = rows(&list, width, room);
        for line in &rows.lines {
            let cells = usize::from(line.indent) + cells(&line.left);
            prop_assert!(cells <= usize::from(width), "{} at {width}", line.text());
        }
        // The mark, the name, and the sentence of each. A long word can go on in the next row.
        let mut whole = vec![quality_heading(), list.about[0].clone()];
        for (n, item) in list.items.iter().enumerate() {
            if n == 2 {
                whole.push(SWITCHES.into());
            }
            whole.push(item.name(usize::MAX).concat().iter().flat_map(|piece| words(
                std::slice::from_ref(piece),
            )).map(|(_, words)| words.to_owned()).collect());
            whole.push(item.says.clone());
        }
        let without_spaces = |text: &str| text.split_whitespace().collect::<String>();
        let shown = rows.lines.iter().map(Line::text).collect::<String>();
        prop_assert_eq!(without_spaces(&shown), without_spaces(&whole.concat()));
    }
}
