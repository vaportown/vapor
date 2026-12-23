// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::sample::NOW;
use crate::theme::Theme;
use proptest::prelude::*;
use unicode_width::UnicodeWidthStr;

const HOUR: Secs = 3_600;
const INK: Rgb = Rgb([20; 3]);

fn curve(past: Vec<u16>, ahead: Vec<u16>) -> Curve {
    Curve {
        read: NOW,
        step: HOUR,
        past,
        ahead,
    }
}

/// Five days and what follows them, with the same percentage left all the time.
fn level(percent: u16) -> Curve {
    curve(vec![percent * 10; 121], vec![percent * 10; 104])
}

fn rows(curve: &Curve, form: Form, size: (u16, u16)) -> Vec<Slice> {
    let pieces = slices(curve, form, WEEK, size).into_iter();
    let slice = |piece| match piece {
        Piece::Curve(slice) => slice,
        other => panic!("{other:?}"),
    };
    pieces.map(slice).collect()
}

/// The cells of a row in a terminal without pictures, and how many have the text's own color.
fn dots(slice: &Slice) -> (String, usize) {
    let paper = Theme::default().paper();
    let (mut row, mut strong) = (String::new(), 0);
    for (at, text, look) in slice.cells(&paper) {
        assert_eq!(usize::from(at), row.width(), "the runs follow each other");
        if look == paper.look(Tone::Text) {
            strong += text.width();
        }
        row += text.as_str();
    }
    (row, strong)
}

#[test]
fn every_curve_of_a_kind_has_its_last_reading_at_the_same_place() {
    let now = WEEK_BACK as f32 / (WEEK_BACK + WEEK_AHEAD) as f32;
    // Two readings, five days, and more than there is room for.
    for past in [2, 121, 400] {
        let curve = curve(vec![500; past], vec![490; 30]);
        let [past, ahead] = rows(&curve, Form::Small, (28, 1))[0].paths();
        let (x, left) = *past.last().unwrap();
        assert!((x - now).abs() < 1e-4 && (left - 0.5).abs() < 1e-4);
        assert_eq!(
            past.last(),
            ahead.first(),
            "the forecast goes on from there"
        );
        let mut all = past.iter().chain(&ahead);
        assert!(all.all(|(x, _)| (0.0..=1.0).contains(x)));
    }
}

#[test]
fn a_reset_goes_straight_up() {
    let curve = curve(vec![100, 50, 1_000, 900], Vec::new());
    let [past, ahead] = rows(&curve, Form::Small, (28, 1))[0].paths();
    let left: Vec<_> = past.iter().map(|(_, left)| *left).collect();
    assert_eq!(left, [0.1, 0.05, 0.05, 1.0, 0.9]);
    assert_eq!(past[2].0, past[3].0, "it takes no time");
    assert_eq!(ahead, []);
}

#[test]
fn what_was_is_a_line_and_what_may_come_is_dashed() {
    let row = &rows(&level(50), Form::Small, (14, 1))[0];
    let image = row.draw((10, 20), INK);
    assert_eq!(image.size, (140, 20));
    // The last reading is at 75, in the middle of its dot and a clear ring.
    let line: Vec<_> = (0..140).map(|x| image.solid(x, 10)).collect();
    assert!(line[..70].iter().all(|ink| *ink > 0.5), "{line:?}");
    assert!(line[74] > 0.7 && line[78] < 0.1, "{line:?}");
    assert!(line[82..].iter().all(|ink| *ink < 0.5), "{line:?}");
    assert!(line[82..].iter().filter(|ink| **ink < 0.01).count() > 12);
    assert!(line[82..].iter().filter(|ink| **ink > 0.3).count() > 12);
    // Below the line, what was left has a shade.
    assert!(image.solid(30, 14) > 0.05 && image.solid(30, 5) < 0.01);
    assert!(image.solid(120, 14) < 0.01);
}

#[test]
fn a_full_login_is_at_the_top_and_an_empty_one_at_the_bottom() {
    let middle = |percent, row: usize| {
        let slice = &rows(&level(percent), Form::Large, (30, 4))[row];
        let image = slice.draw((8, 16), INK);
        (0..16)
            .filter(|y| image.solid(40, *y) > 0.5)
            .collect::<Vec<_>>()
    };
    assert_eq!(middle(100, 0), [4]);
    assert_eq!(middle(0, 3), [11]);
    for row in 1..3 {
        assert_eq!((middle(100, row), middle(0, row)), (vec![], vec![]));
    }
}

#[test]
fn without_pictures_the_line_is_made_of_dots() {
    let level = rows(&level(50), Form::Small, (20, 2));
    assert_eq!(dots(&level[0]), (" ".repeat(20), 0));
    // The forecast has every other dot, and it is dim.
    assert_eq!(dots(&level[1]), ("⠉".repeat(11) + &"⠁".repeat(9), 11));

    // It falls from full to empty, and a reset fills it again.
    let left = (0..=120_u32).map(|hour| (1_000 - hour * 1_000 / 120) as u16);
    let falls = curve(left.collect(), vec![1_000; 104]);
    let falls = rows(&falls, Form::Small, (20, 2));
    assert_eq!(dots(&falls[0]).0, "⠉⠓⠲⠤⣀⡀    ⢐⠁⠁⠁⠁⠁⠁⠁⠁⠁");
    assert_eq!(dots(&falls[1]).0, "     ⠉⠙⠒⠤⣄⣐         ");
}

#[test]
fn days_and_hours_stand_under_the_curve() {
    let words = |piece| match piece {
        Piece::Text { text, .. } => text,
        other => panic!("{other:?}"),
    };
    let of = |cells| words(days(NOW, cells, 0));
    assert_eq!(
        of(56),
        "    Sun   Mon   Tue   Wed   Thu   Fri   Sat   Sun   Mon"
    );
    assert_eq!(of(28), " Sun   Tue   Thu   Sat   Mon");
    let of = |offset| words(hours(NOW, 48, offset));
    assert_eq!(of(0), "        9pm      3am       9am      3pm");
    assert_eq!(
        of(-4 * 3_600),
        "    3pm       9pm       3am      9am       3pm"
    );
}

#[test]
fn only_the_curve_of_all_logins_says_how_much_is_left() {
    for percent in 0..=100 {
        for tall in 4..=8 {
            let rows = rows(&level(percent), Form::All, (56, tall));
            let labels: Vec<_> = rows.iter().filter_map(Slice::label).collect();
            // The dot is at cell 30.
            assert_eq!(labels, [(31, format!("{percent}%"))], "{tall} rows");
        }
    }
    let none = |form| {
        rows(&level(40), form, (56, 4))
            .iter()
            .all(|r| r.label().is_none())
    };
    assert!(none(Form::Small) && none(Form::Large));
    let little = rows(&curve(vec![3], Vec::new()), Form::All, (56, 4));
    assert_eq!(little[0].text(), "[~1%]", "a little is not nothing");
}

/// Points in tenths of a percent.
fn points(most: usize) -> impl Strategy<Value = Vec<u16>> {
    proptest::collection::vec(0_u16..=1_000, 0..most)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn the_line_goes_on_from_row_to_row_without_a_gap(
        past in points(150),
        form in proptest::sample::select(vec![Form::Small, Form::Large, Form::All]),
        (cells, tall) in (14_u16..40, 1_u16..6),
        cell in (6_u16..14, 12_u16..28),
    ) {
        let curve = curve(past, Vec::new());
        let rows = rows(&curve, form, (cells, tall));
        let [line, _] = rows[0].paths();
        let (Some(first), Some(last)) = (line.first(), line.last()) else {
            return Ok(());
        };
        let images: Vec<_> = rows.iter().map(|row| row.draw(cell, INK)).collect();
        let wide = f32::from(cells * cell.0);
        let ring = form.pen()[2] * f32::from(cell.1);
        let within = (first.0 * wide) as i64 + 2..(last.0 * wide - ring) as i64 - 1;
        for x in within {
            let pixels = images.iter().flat_map(|image| {
                (0..i64::from(cell.1)).map(move |y| image.solid(x, y))
            });
            let most = pixels.fold(0.0, f32::max);
            prop_assert!(most > 0.35, "column {x} has {most}");
        }
    }

    #[test]
    fn any_curve_can_be_drawn_at_any_size(
        (past, ahead) in (points(130), points(130)),
        step in 0_u64..100_000,
        form in proptest::sample::select(vec![Form::Small, Form::Large, Form::All]),
        size in (1_u16..60, 1_u16..6),
        cell in (1_u16..16, 1_u16..32),
    ) {
        let curve = Curve { step, ..curve(past, ahead) };
        for slice in rows(&curve, form, size) {
            let image = slice.draw(cell, INK);
            prop_assert_eq!(image.size.1, u32::from(cell.1));
            prop_assert!(image.png().starts_with(b"\x89PNG"));
            let (row, _) = dots(&slice);
            prop_assert!(row.width() <= usize::from(size.0));
            if let Some((at, words)) = slice.label() {
                prop_assert!(usize::from(at) + words.width() <= usize::from(size.0));
            }
        }
    }

    #[test]
    fn names_under_a_curve_fit_and_keep_apart(
        read in NOW..NOW + 40 * 24 * HOUR,
        cells in 0_u16..120,
        utc_offset in -12 * 3_600..14 * 3_600_i32,
    ) {
        for piece in [days(read, cells, utc_offset), hours(read, cells, utc_offset)] {
            prop_assert!(piece.width() <= usize::from(cells));
            let Piece::Text { text, .. } = &piece else {
                panic!("{piece:?}");
            };
            prop_assert!(text.split_whitespace().all(|name| name.len() == 3), "{}", text);
        }
    }
}
