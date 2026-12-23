// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::sample;
use proptest::prelude::*;
use std::collections::BTreeSet;

const FIXED: &str = "VAPOR_AUTO_SWITCH_SLOT turns this off in the Vapor service.";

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

fn all(settings: &Settings) -> Vec<Item> {
    items(&ALL, settings, &Chosen::default())
}

fn text(items: &[Item], width: u16) -> String {
    let rows = lines(items, width).into_iter().flatten();
    let rows = rows.map(|line| {
        let indent = usize::from(line.indent);
        format!("{:indent$}{}", "", line.text())
    });
    rows.collect::<Vec<_>>().join("\n")
}

/// The name of each item in these rows, with its mark, or with the filled one of its words. `>`
/// has the highlight.
pub(crate) fn listed(rows: &[Line]) -> Vec<String> {
    let named = rows.iter().filter_map(|line| {
        let text = line.text();
        let name = text.trim();
        let on = line.left.iter().find_map(|piece| match piece {
            Piece::Text { tone, text, .. } if *tone == Tone::On => Some(text.trim()),
            _ => None,
        });
        let name = match on {
            Some(word) if line.key == Quality::NAME => format!("Model quality: {word}"),
            _ if name.starts_with("[✓]") || name.starts_with("[ ]") => name.into(),
            _ => return None,
        };
        let mark = if line.marked { "> " } else { "" };
        Some(format!("{mark}{name}"))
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

#[test]
fn settings_has_each_of_them_once() {
    assert_eq!(ALL.len(), Setting::ALL.len());
    assert_eq!(BTreeSet::from(ALL), BTreeSet::from(Setting::ALL));
}

#[test]
fn a_sentence_stands_beside_its_name_or_under_it() {
    let items = items(
        &Setting::FIRST_RUN,
        &with(|settings| set(settings, Setting::ContinueTurns, false, None)),
        &Chosen::default(),
    );
    assert_eq!(
        text(&items, 75),
        "\
Model quality  Best  Balanced      New sessions start with Opus and Astra
                                   max, Neon xhigh. They use up your
                                   limits sooner.
[✓] Claim usage resets             Free ones only, never paid ones.
[✓] Approve routine permissions    Including pushes and deploys. Money,
                                   secrets, and large deletions need you.
[ ] Continue incomplete turns      After an error, a limit, or an answer
                                   that leaves requested work undone.
[✓] Switch logins at usage limits  The conversation goes along, also to
                                   another client.
[✓] Summarize sessions             Session text goes to Claude, Codex, or
                                   Antigravity, at most 20 cents a day."
    );
    let under = "\
Model quality  Best  Balanced \n\
New sessions start with Opus and
Astra max, Neon xhigh. They use up
your limits sooner.
[✓] Claim usage resets
    Free ones only, never paid ones.
[✓] Approve routine permissions
    Including pushes and deploys.
    Money, secrets, and large
    deletions need you.
";
    assert!(text(&items, 37).starts_with(under));
    // The narrowest phone has no room for the longest names in one row.
    let narrow = text(&items, 27);
    let values = "Model quality \n Best  Balanced \nNew sessions start with";
    assert!(narrow.starts_with(values), "{narrow}");
    let wrapped = "
[✓] Switch logins at usage
    limits
    The conversation goes
    along, also to
    another client.
";
    assert!(narrow.contains(wrapped), "{narrow}");
}

#[test]
fn each_sentence_is_short_from_eighty_columns_on_and_never_ends_with_a_word_alone() {
    let mut settings = sample::quiet().settings;
    for others in [true, false] {
        set(&mut settings, Setting::OtherClients, others, None);
        for quality in Quality::ALL {
            settings.quality.as_mut().unwrap().value = quality;
            let items = all(&settings);
            for width in 27..=140 {
                for (n, rows) in lines(&items, width).into_iter().enumerate() {
                    let last = rows.last().unwrap().text();
                    assert!(last.trim().contains(' '), "{last} at {width}");
                    let most = if n == 0 { 3 } else { 2 };
                    assert!(width < 75 || rows.len() <= most, "{last} at {width}");
                }
            }
        }
    }
}

#[test]
fn nothing_below_the_quality_moves_when_somebody_changes_it() {
    let mut settings = sample::quiet().settings;
    for (best, balanced) in [
        (
            "Opus and Astra max, Neon xhigh",
            "Opus, Astra, and Neon at medium",
        ),
        ("Opus and Astra max", "Opus and Astra medium"),
        ("Neon xhigh", "Neon medium"),
        ("", ""),
    ] {
        let row = settings.quality.as_mut().unwrap();
        (row.best, row.balanced) = (best.into(), balanced.into());
        for width in 27..=140 {
            let rows = Quality::ALL.map(|quality| {
                let chosen = Chosen {
                    quality: Some(quality),
                    ..Chosen::default()
                };
                lines(&items(&[], &settings, &chosen), width)[0].len()
            });
            assert_eq!(rows[0], rows[1], "{best} at {width}");
        }
    }
}

#[test]
fn a_tap_on_an_item_gives_its_other_value_and_one_on_a_word_that_word() {
    let items = all(&sample::quiet().settings);
    for width in [27, 37, 75] {
        for (item, rows) in items.iter().zip(lines(&items, width)) {
            for line in &rows {
                assert_eq!(line.key, item.value.name());
                let tap = line.tap.as_ref().unwrap();
                assert_eq!(item.tapped(tap), Some(item.value.other()));
            }
            let pieces = rows.iter().flat_map(|line| &line.left);
            let words: Vec<_> = pieces
                .filter_map(|piece| match piece {
                    Piece::Text { text, tone, tap } => {
                        Some((text.as_str(), *tone, item.tapped(tap.as_ref()?)))
                    }
                    _ => None,
                })
                .collect();
            let word = |quality| Some(Value::Quality(quality));
            match item.value {
                Value::Quality(_) => assert_eq!(
                    words,
                    [
                        (" Best ", Tone::On, word(Quality::Best)),
                        (" Balanced ", Tone::Text, word(Quality::Balanced)),
                    ]
                ),
                Value::Switch(..) => assert!(words.is_empty()),
            }
        }
    }
    // Every other item leaves these taps alone.
    let tapped = |tap: &str| {
        let tap = Tap(tap.into());
        items
            .iter()
            .filter(|item| item.tapped(&tap).is_some())
            .count()
    };
    assert_eq!(["best", "claim-resets", "close"].map(tapped), [1, 1, 0]);
}

#[test]
fn the_quality_names_the_models_that_each_value_means() {
    let says = |settings: &Settings, chosen: &Chosen| items(&[], settings, chosen)[0].says.clone();
    let mut chosen = Chosen::default();
    let mut settings = sample::quiet().settings;
    let (sooner, longer) = (
        "They use up your limits sooner.",
        "Your limits last longer.",
    );
    let best = "New sessions start with Opus and Astra max, Neon xhigh.";
    assert_eq!(says(&settings, &chosen), format!("{best} {sooner}"));
    chosen.quality = Some(Quality::Balanced);
    let balanced = "New sessions start with Opus, Astra, and Neon at medium.";
    assert_eq!(says(&settings, &chosen), format!("{balanced} {longer}"));

    // No client is set up, so there are no models to name.
    let row = settings.quality.as_mut().unwrap();
    (row.best, row.balanced) = (String::new(), String::new());
    for (quality, limits) in Quality::ALL.into_iter().zip([sooner, longer]) {
        chosen.quality = Some(quality);
        let both = format!("{} {limits}", quality.says());
        assert_eq!(says(&settings, &chosen), both);
    }
    // An earlier daemon knows nothing about it.
    settings.quality = None;
    assert!(items(&[], &settings, &chosen).is_empty());
}

#[test]
fn switching_says_whether_it_can_go_to_another_client() {
    let says = |settings: &Settings, chosen: &Chosen| {
        items(&[Setting::SwitchLogins], settings, chosen)
            .pop()
            .unwrap()
            .says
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
fn a_note_stands_in_for_a_sentence_except_where_that_asks_for_a_yes() {
    let note = "The next summary would exceed the daily limit.";
    let mut settings = with(|settings| {
        let mut rows = settings.rows.iter_mut();
        let row = rows.find(|row| row.setting == Setting::SummarizeSessions);
        row.unwrap().note = Some(note.into());
    });
    let which = [Setting::SummarizeSessions];
    let item = |settings: &Settings| items(&which, settings, &Chosen::default()).pop().unwrap();
    assert_eq!(
        (item(&settings).says.as_str(), item(&settings).fixed),
        (note, false)
    );
    // The list of the first run has to name the price.
    settings.confirmed = false;
    assert_eq!(
        item(&settings).says,
        Setting::SummarizeWithClaudeCodexAntigravity.says()
    );
}

#[test]
fn another_client_stands_under_the_switch_it_needs_and_is_dim_without_it() {
    let row = |settings: &Settings| {
        let items = all(settings);
        let at = items
            .iter()
            .position(|item| matches!(item.value, Value::Switch(Setting::OtherClients, _)));
        assert_eq!(items[at.unwrap() - 1].value.name(), "switch-logins");
        lines(&items, 48).swap_remove(at.unwrap()).swap_remove(0)
    };
    let name = "[✓] Also switch to another client";
    let on = row(&sample::quiet().settings);
    assert_eq!((on.indent, words(&on.left)), (2, vec![(Tone::Text, name)]));
    // It keeps its own value.
    let off = row(&with(|settings| {
        set(settings, Setting::SwitchLogins, false, None);
    }));
    assert_eq!((off.indent, words(&off.left)), (2, vec![(Tone::Dim, name)]));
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
    let items = items(&which, &settings, &chosen);
    assert_eq!(
        text(&items, 48),
        "\
Model quality  Best
Set in the service.
[ ] Switch logins at usage limits
    VAPOR_AUTO_SWITCH_SLOT turns this off in the
    Vapor service.
[✓] Claim usage resets
    Free ones only, never paid ones."
    );
    let before = chosen.clone();
    for item in &items[..2] {
        chosen.turn(item, item.value.other());
    }
    assert_eq!(chosen, before);
    // The daemon could refuse everything because of one of them.
    let to = [(Setting::ClaimResets, true)].into();
    let (quality, confirm) = (None, true);
    assert_eq!(
        chosen.ask(&items, true),
        HomeRequest::Set {
            to,
            quality,
            confirm
        }
    );
}

#[test]
fn a_key_gives_an_item_its_other_value_or_the_word_on_that_side() {
    let settings = sample::quiet().settings;
    let mut chosen = Chosen::default();
    for name in [Quality::NAME, "claim-resets"] {
        let value = |chosen: &Chosen| {
            let items = items(&ALL, &settings, chosen);
            items.into_iter().find(|i| i.value.name() == name).unwrap()
        };
        let first = value(&chosen);
        for code in [Code::Enter, Code::Char(' ')] {
            let to = first.pressed(code).unwrap();
            assert_eq!(to, first.value.other());
            chosen.turn(&first, to);
            let second = value(&chosen);
            assert_eq!(second.value, to);
            chosen.turn(&second, second.pressed(code).unwrap());
            assert_eq!(value(&chosen).value, first.value);
        }
        assert_eq!(first.pressed(Code::Down), None);
    }
    let items = all(&settings);
    let sides = |item: &Item| [Code::Left, Code::Right].map(|code| item.pressed(code));
    assert_eq!(
        sides(&items[0]),
        Quality::ALL.map(|quality| Some(Value::Quality(quality)))
    );
    assert_eq!(sides(&items[1]), [None, None]);
    // What was chosen last counts.
    let mut later = Chosen::default();
    later.to.insert(Setting::ClaimResets, false);
    chosen.join(later);
    assert!(!chosen.to[&Setting::ClaimResets]);
    assert_eq!(chosen.quality, Some(Quality::Best));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn every_row_fits_and_no_word_gets_lost(
        width in 27_u16..=140,
        rows in proptest::collection::vec((any::<bool>(), any::<bool>()), 7),
        (balanced, fixed) in any::<(bool, bool)>(),
        first in any::<bool>(),
    ) {
        let settings = with(|settings| {
            for (row, (on, fixed)) in settings.rows.iter_mut().zip(&rows) {
                row.on = *on;
                row.fixed = fixed.then(|| FIXED.to_owned());
            }
            let quality = settings.quality.as_mut().unwrap();
            quality.value = if balanced { Quality::Balanced } else { Quality::Best };
            quality.fixed = fixed.then(|| FIXED.to_owned());
        });
        let which: &[Setting] = if first { &Setting::FIRST_RUN } else { &ALL };
        let items = items(which, &settings, &Chosen::default());
        prop_assert_eq!(items.len(), which.len() + 1);
        for (item, lines) in items.iter().zip(lines(&items, width)) {
            for line in &lines {
                let cells = usize::from(line.indent) + line.left.iter().map(Piece::width).sum::<usize>();
                prop_assert!(cells <= usize::from(width), "{} at {width}", line.text());
            }
            // The mark or the value, the name, and the sentence. A long word can go on in the
            // next row.
            let head = item.head(usize::MAX);
            let whole = head.iter().flat_map(|row| words(row)).map(|(_, words)| words);
            let mut whole: Vec<_> = whole.collect();
            whole.push(&item.says);
            let without_spaces = |text: &str| text.split_whitespace().collect::<String>();
            let shown = lines.iter().map(Line::text).collect::<String>();
            prop_assert_eq!(without_spaces(&shown), without_spaces(&whole.concat()));
        }
    }
}
