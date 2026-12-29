// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::sample::NOW;
use crate::theme::{Rgb, Theme};
use proptest::prelude::*;
use unicode_width::UnicodeWidthStr;

const HOUR: Secs = 3_600;
const INK: Colors = Colors {
    ink: Rgb([230; 3]),
    paper: Rgb([20; 3]),
};

/// The letters that a terminal without pictures makes a curve of.
const DOTS: std::ops::RangeInclusive<char> = '\u{2801}'..='\u{28ff}';

fn curve(past: Vec<u16>, ahead: Vec<u16>) -> Curve {
    Curve {
        refills: Vec::new(),
        read: NOW,
        step: HOUR,
        past,
        ahead,
    }
}

/// All forms, each as far as it reaches on the screen.
const FORMS: [Form; 3] = [Form::Large, Form::All, Form::Row];

/// Five days and what follows them, with the same percentage left all the time.
fn level(percent: u16) -> Curve {
    curve(vec![percent * 10; 121], vec![percent * 10; 104])
}

fn rows(curve: &Curve, form: Form, size: (u16, u16)) -> Vec<Slice> {
    let reach = match form {
        Form::Large => WEEK,
        Form::All | Form::Row => ahead(curve),
    };
    let pieces = slices(curve, form, reach, size).into_iter();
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
        let [past, ahead] = rows(&curve, Form::Large, (28, 1))[0].paths();
        let (x, left) = *past.last().unwrap();
        assert!((x - now).abs() < 1e-4 && (left - 0.5).abs() < 1e-4);
        assert_eq!(
            past.last(),
            ahead.first(),
            "the forecast goes on from there"
        );
        let mut all = past.iter().chain(&ahead);
        assert!(all.all(|(x, _)| (0.0..=1.0).contains(x)));

        // The one of all logins begins there.
        let [line, rest] = rows(&curve, Form::All, (28, 1))[0].paths();
        assert_eq!((line[0], line.len(), rest), ((0.0, 0.5), 31, Vec::new()));
    }
}

#[test]
fn a_reset_goes_straight_up() {
    let curve = curve(vec![100, 50, 1_000, 900], Vec::new());
    let [past, ahead] = rows(&curve, Form::Large, (28, 1))[0].paths();
    let left: Vec<_> = past.iter().map(|(_, left)| *left).collect();
    assert_eq!(left, [0.1, 0.05, 0.05, 1.0, 0.9]);
    assert_eq!(past[2].0, past[3].0, "it takes no time");
    assert_eq!(ahead, []);
}

// [usage.line] An opening between samples survives in pictures and in Braille.
#[test]
fn a_refill_spent_before_the_next_hour_has_a_stroke() {
    let mut usage = curve(vec![0], vec![0; 168]);
    let at = NOW + 146 * HOUR + HOUR / 4;
    usage.refills.push(Refill {
        at,
        before: 0,
        after: 900,
    });
    for form in [Form::All, Form::Row] {
        let slices = rows(&usage, form, (28, 3));
        let slice = &slices[1];
        let [path, _] = slice.paths();
        let x = 146.25 / 168.0;
        assert!(path.windows(2).any(|p| p == [(x, 0.0), (x, 0.9)]));
        let image = slice.draw((10, 20), INK);
        assert!((242..247).any(|x| image.solid(x, 10) > 0.5));
        assert!(DOTS.contains(&dots(slice).0.chars().nth(24).unwrap()));
    }
}

// [usage.line] A credit can be claimed when the forecast begins.
#[test]
fn a_refill_at_the_reading_does_not_move_to_the_next_hour() {
    let mut usage = curve(vec![0], vec![900]);
    let refill = Refill {
        at: NOW,
        before: 0,
        after: 1_000,
    };
    usage.refills = vec![
        Refill {
            at: NOW - 1,
            ..refill
        },
        refill,
    ];
    let [path, _] = rows(&usage, Form::All, (28, 3))[0].paths();
    assert!(path.windows(2).any(|p| p == [(0.0, 0.0), (0.0, 1.0)]));
    assert_eq!(path.last().unwrap().1, 0.9);
}

#[test]
fn what_was_is_a_line_and_what_may_come_is_dashed() {
    let row = &rows(&level(50), Form::Large, (14, 3))[1];
    let image = row.draw((10, 20), INK);
    assert_eq!(image.size, (140, 20));
    // The last reading is at 75, in the middle of its dot and a clear ring.
    let line: Vec<_> = (0..140).map(|x| image.solid(x, 10)).collect();
    assert!(line[..70].iter().all(|ink| *ink > 0.5), "{line:?}");
    assert!(line[74] > 0.7 && line[79] < 0.1, "{line:?}");
    assert!(line[82..].iter().all(|ink| *ink < 0.5), "{line:?}");
    assert!(line[82..].iter().filter(|ink| **ink < 0.01).count() > 12);
    assert!(line[82..].iter().filter(|ink| **ink > 0.3).count() > 12);
    // Below the line, what was left has a shade.
    assert!(image.solid(30, 14) > 0.05 && image.solid(30, 5) < 0.01);
    assert!(image.solid(120, 14) < 0.01);

    // The curve of all logins is only a forecast, so its line has no gaps.
    let row = &rows(&level(50), Form::All, (14, 3))[1];
    let image = row.draw((10, 20), INK);
    let line: Vec<_> = (0..140).map(|x| image.solid(x, 10)).collect();
    assert!(line[2] > 0.7 && line[8] < 0.2, "{line:?}");
    assert!(line[12..].iter().all(|ink| *ink > 0.5), "{line:?}");
    assert!(image.solid(120, 14) > 0.05);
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
    let level = rows(&level(50), Form::Large, (20, 2));
    assert_eq!(dots(&level[0]), (" ".repeat(20), 0));
    // The forecast has every other dot, and it is dim.
    assert_eq!(dots(&level[1]), ("⠉".repeat(11) + &"⠁".repeat(9), 11));

    // It falls from full to empty, and a reset fills it again.
    let left = (0..=120_u32).map(|hour| (1_000 - hour * 1_000 / 120) as u16);
    let falls = curve(left.collect(), vec![1_000; 104]);
    let falls = rows(&falls, Form::Large, (20, 2));
    assert_eq!(dots(&falls[0]).0, "⠉⠓⠲⠤⣀⡀    ⢐⠁⠁⠁⠁⠁⠁⠁⠁⠁");
    assert_eq!(dots(&falls[1]).0, "     ⠉⠙⠒⠤⣄⣐         ");
}

// [usage.line]
#[test]
fn a_single_row_has_the_words_and_all_four_dots_of_the_curve() {
    // It falls from full to empty in half of the days, and a reset fills it again.
    let left = (0..=104_u32).map(|hour| match hour {
        0..=52 => (1_000 - hour * 1_000 / 52) as u16,
        _ => 1_000,
    });
    let falls = curve(vec![1_000], left.skip(1).collect());
    let of = |curve: &Curve, cells| {
        let pieces = row(curve, cells);
        let wide: usize = pieces.iter().map(Piece::width).sum();
        assert!(wide <= usize::from(cells));
        let shown = pieces.iter().map(|piece| match piece {
            Piece::Text { text, tone, .. } => {
                let left = text.trim().trim_end_matches('%').parse().unwrap();
                assert_eq!(*tone, Tone::Remaining(left));
                text.clone()
            }
            Piece::Curve(slice) => {
                assert_eq!((slice.label(), slice.text()), (None, String::new()));
                dots(slice).0
            }
            other => panic!("{other:?}"),
        });
        shown.collect::<String>()
    };
    assert_eq!(of(&falls, 25), "100% ⠉⠉⠑⠒⠒⠤⠤⢄⣀⣀⡏⠉⠉⠉⠉⠉⠉⠉⠉⠉");
    // The curve starts in the same cell whatever is left.
    let starts = [level(4), level(43), level(100)]
        .map(|curve| of(&curve, 25).find(|letter| DOTS.contains(&letter)));
    assert_eq!(starts, [Some(5); 3]);
    // A narrow place has room for the words only, or for nothing.
    assert_eq!(
        [10, 4, 3, 2].map(|cells| of(&level(43), cells)),
        ["43%", "43%", "43%", ""]
    );
    assert_eq!(row(&curve(Vec::new(), vec![500; 9]), 25), []);

    // The picture uses more than half of its row.
    let line = |percent| {
        let slice = &rows(&level(percent), Form::Row, (20, 1))[0];
        let image = slice.draw((10, 20), INK);
        let solid = (0..20).filter(|y| image.solid(100, *y) > 0.5);
        solid.collect::<Vec<_>>()
    };
    let (full, empty) = (line(100), line(0));
    assert!(
        full[0] >= 2 && empty[empty.len() - 1] <= 17,
        "{full:?} {empty:?}"
    );
    assert!(empty[0] - full[0] > 10, "{full:?} {empty:?}");
}

#[test]
fn days_and_hours_stand_under_the_curve() {
    let words = |piece| match piece {
        Piece::Text { text, .. } => text,
        other => panic!("{other:?}"),
    };
    let of = |reach, cells| words(days(NOW, reach, cells, 0, None));
    assert_eq!(
        of(WEEK, 56),
        "    Sun   Mon   Tue   Wed   Thu   Fri   Sat   Sun   Mon"
    );
    assert_eq!(of(WEEK, 28), " Sun   Tue   Thu   Sat   Mon");
    assert_eq!(of(AHEAD, 28), "now Fri    Sat   Sun   Mon");
    assert_eq!(of(AHEAD, 12), "now Sat  Mon");
    let midnight = NOW - NOW % (24 * HOUR);
    let week = |hour: u64| words(days(midnight + hour * HOUR, (0, ALL_AHEAD), 28, 0, None));
    assert_eq!(week(10), "now Fri Sat Sun Mon Tue Wed");
    // Late in the evening the first noon collides with "now". Moving the
    // name past it would put Friday's label on Saturday.
    assert_eq!(week(23), "now  Sat Sun Mon Tue Wed Thu");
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
        for tall in 2..=8 {
            let rows = rows(&level(percent), Form::All, (56, tall));
            let labels: Vec<_> = rows.iter().filter_map(Slice::label).collect();
            // The dot is in the first cell.
            assert_eq!(labels, [(1, format!("{percent}%"))], "{tall} rows");
        }
    }
    let large = rows(&level(40), Form::Large, (56, 4));
    assert!(large.iter().all(|row| row.label().is_none()));
    let little = rows(&curve(vec![3], Vec::new()), Form::All, (56, 4));
    assert_eq!(little[0].text(), "[~1%]", "a little is not nothing");
}

#[test]
fn no_line_runs_through_the_words() {
    // It falls until a reset, which comes soon or not in these days.
    let falls = |from: u16, reset: u16| {
        let left = |hour| match hour < reset {
            true => from.saturating_sub(hour * 20),
            false => 600,
        };
        curve(vec![from], (1..=104).map(left).collect())
    };
    for (left, reset) in [30, 230, 500, 810, 970]
        .into_iter()
        .flat_map(|left| [3, 8, 14, 105].map(|reset| (left, reset)))
    {
        for tall in 3..=6 {
            let rows = rows(&falls(left, reset), Form::All, (28, tall));
            let words = |row: &Slice| Some((row.label()?, row.draw((10, 20), INK)));
            let ((at, words), image) = rows.iter().find_map(words).unwrap();
            let end = usize::from(at) + words.len();
            // Only the color under the line goes on behind them.
            for x in i64::from(at) * 10..end as i64 * 10 {
                let most = (4..16).map(|y| image.solid(x, y)).fold(0.0, f32::max);
                assert!(most < 0.1, "{words} {reset} {tall}: {most} in column {x}");
            }
        }
    }
    // The thin line at one half passes under this one.
    let row = &rows(&falls(430, 105), Form::All, (28, 4))[1];
    assert_eq!(row.label(), Some((1, "43%".into())));
    let image = row.draw((10, 28), INK);
    assert!((14..280).all(|x| image.solid(x, 27) > 0.1));
}

/// Points in tenths of a percent.
fn points(most: usize) -> impl Strategy<Value = Vec<u16>> {
    proptest::collection::vec(0_u16..=1_000, 0..most)
}

#[test]
fn a_picture_that_is_narrower_than_the_dot_can_be_drawn() {
    let curve = curve(Vec::new(), vec![220, 993]);
    for slice in rows(&curve, Form::All, (2, 3)) {
        assert_eq!(slice.draw((2, 28), INK).size, (4, 28));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn the_line_goes_on_from_row_to_row_without_a_gap(
        points in points(150),
        form in proptest::sample::select(FORMS.to_vec()),
        (cells, tall) in (14_u16..40, 1_u16..6),
        cell in (6_u16..14, 12_u16..28),
    ) {
        // One form draws what was, and the other one what may come.
        let curve = curve(points.clone(), points);
        let rows = rows(&curve, form, (cells, tall));
        let [line, _] = rows[0].paths();
        let (Some(first), Some(last)) = (line.first(), line.last()) else {
            return Ok(());
        };
        let images: Vec<_> = rows.iter().map(|row| row.draw(cell, INK)).collect();
        let wide = f32::from(cells * cell.0);
        let ring = form.pen()[2] * f32::from(cell.1);
        let within = (first.0 * wide + 2.0 * ring) as i64 + 2..(last.0 * wide - ring) as i64 - 1;
        // Only behind the number it may have one.
        let number = rows.iter().find_map(Slice::label).map_or(0..0, |(at, words)| {
            let cells = [i64::from(at), i64::from(at) + words.len() as i64];
            let [from, to] = cells.map(|cells| cells * i64::from(cell.0));
            from..to
        });
        for x in within.filter(|x| !number.contains(x)) {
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
        rises in proptest::collection::vec((0..=ALL_AHEAD, 0_u16..=1200, 0_u16..=1200), 0..10),
        step in 0_u64..100_000,
        form in proptest::sample::select(FORMS.to_vec()),
        size in (1_u16..60, 1_u16..6),
        cell in (1_u16..16, 1_u16..32),
    ) {
        let refills = rises.into_iter().map(|(s, before, after)| Refill {
            at: NOW + s, before, after,
        }).collect();
        let curve = Curve { step, refills, ..curve(past, ahead) };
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
        let days = [WEEK, AHEAD, (0, ALL_AHEAD)].map(|reach| days(read, reach, cells, utc_offset, Some(read + 6 * 24 * HOUR)));
        for piece in days.into_iter().chain([hours(read, cells, utc_offset)]) {
            prop_assert!(piece.width() <= usize::from(cells));
            let Piece::Text { text, .. } = &piece else {
                panic!("{piece:?}");
            };
            prop_assert!(text.split_whitespace().all(|name| name.len() == 3), "{}", text);
        }
    }
}

// [usage.line] Check the PNG the terminal gets, including a vertical reset.
#[test]
fn the_stroke_changes_from_red_to_green_as_a_login_refills() {
    let slices = rows(
        &curve(vec![0, 1_000], vec![1000; 104]),
        Form::Large,
        (28, 4),
    );
    let mut hues = [false; 3];
    for slice in &slices {
        let png = slice.draw((10, 20), INK).png();
        let mut decoder = png::Decoder::new(png.as_slice());
        decoder.set_transformations(png::Transformations::EXPAND);
        let mut reader = decoder.read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!(info.color_type, png::ColorType::Rgba);
        for &[r, g, b, a] in pixels.as_chunks::<4>().0 {
            if a > 100 {
                hues[0] |= r > g && g < 130;
                hues[1] |= r > g && g >= 130 && g > b;
                hues[2] |= g > r && g > b;
            }
        }
    }
    assert_eq!(hues, [true; 3]);
}
