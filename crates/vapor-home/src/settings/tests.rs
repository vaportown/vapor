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
Model quality  ‹ Best ›            New sessions start with Opus and Astra
                                   max, Neon xhigh.
[✓] Claim usage resets             Only free ones, right before a limit
                                   stops you or the offer ends.
[✓] Approve routine permissions    Including pushes and deploys. Money,
                                   secrets, and large deletions need you.
[ ] Continue incomplete turns      After an error, a limit, or an answer
                                   that leaves requested work undone.
[✓] Switch logins at usage limits  The session goes on in the same pane
                                   with another of your logins.
[✓] Summarize sessions             Claude reads them to write titles and
                                   chapters, for at most 20 cents a day."
    );
    let under = "\
Model quality  ‹ Best ›
New sessions start with Opus and
Astra max, Neon xhigh.
[✓] Claim usage resets
    Only free ones, right before
    a limit stops you or the
    offer ends.
";
    assert!(text(&items, 37).starts_with(under));
    // The narrowest phone has no room for the longest name in one row.
    let wrapped = "
[✓] Switch logins at usage
    limits
    The session goes on in
    the same pane with
    another of your logins.
";
    assert!(text(&items, 27).contains(wrapped));
}

#[test]
fn each_sentence_has_two_rows_from_eighty_columns_on_and_never_a_word_alone() {
    let mut settings = sample::quiet().settings;
    for quality in Quality::ALL {
        settings.quality.as_mut().unwrap().value = quality;
        let items = all(&settings);
        for width in 27..=140 {
            for rows in lines(&items, width) {
                let last = rows.last().unwrap().text();
                assert!(last.trim().contains(' '), "{last} at {width}");
                assert!(width < 75 || rows.len() == 2, "{last} at {width}");
            }
        }
    }
}

#[test]
fn a_tap_anywhere_on_an_item_is_a_tap_on_it() {
    let items = all(&sample::quiet().settings);
    for width in [27, 37, 75] {
        for (item, rows) in items.iter().zip(lines(&items, width)) {
            for line in rows {
                assert_eq!(line.tap, Some(Tap(item.value.name().into())));
                assert_eq!(line.key, item.value.name());
            }
        }
    }
}

#[test]
fn the_quality_names_the_models_that_each_value_means() {
    let says = |settings: &Settings, chosen: &Chosen| items(&[], settings, chosen)[0].says.clone();
    let mut chosen = Chosen::default();
    let mut settings = sample::quiet().settings;
    let best = "New sessions start with Opus and Astra max, Neon xhigh.";
    assert_eq!(says(&settings, &chosen), best);
    chosen.quality = Some(Quality::Balanced);
    let balanced = "New sessions start with Opus and Astra medium, Neon high.";
    assert_eq!(says(&settings, &chosen), balanced);

    // No client is set up, so there are no models to name.
    let row = settings.quality.as_mut().unwrap();
    (row.best, row.balanced) = (String::new(), String::new());
    for quality in Quality::ALL {
        chosen.quality = Some(quality);
        assert_eq!(says(&settings, &chosen), quality.says());
    }
    // An earlier daemon knows nothing about it.
    settings.quality = None;
    assert!(items(&[], &settings, &chosen).is_empty());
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
    Only free ones, right before a limit stops
    you or the offer ends."
    );
    let before = chosen.clone();
    chosen.turn(&items[0]);
    chosen.turn(&items[1]);
    assert_eq!(chosen, before);
    // The daemon could refuse everything because of one of them.
    let all: Chosen = items.iter().collect();
    let to = [(Setting::ClaimResets, true)].into();
    let (quality, confirm) = (None, true);
    assert_eq!(
        all.ask(true),
        HomeRequest::Set {
            to,
            quality,
            confirm
        }
    );
}

#[test]
fn each_turn_gives_an_item_its_other_value() {
    let settings = sample::quiet().settings;
    let mut chosen = Chosen::default();
    for name in [Quality::NAME, "claim-resets"] {
        let value = |chosen: &Chosen| {
            let items = items(&ALL, &settings, chosen);
            items.into_iter().find(|i| i.value.name() == name).unwrap()
        };
        let first = value(&chosen);
        chosen.turn(&first);
        assert_ne!(value(&chosen).value, first.value);
        chosen.turn(&value(&chosen));
        assert_eq!(value(&chosen).value, first.value);
    }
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
