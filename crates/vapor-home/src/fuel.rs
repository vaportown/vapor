// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.fuel] [sessions.live] Each bar is what the work used in that
//! interval. Leave a cell on either side for events, even on the tallest bar.

use crate::view::{Cx, Line, Piece, Tone};
use vapor_core::missions::{grouped, weekday};
use vapor_core::usage_outlook::clock;
use vapor_proto::home::{FuelEvent, FuelHistory, Secs};
use vapor_proto::work::Subject;

pub(crate) const PRICE: &str = "One fuel is one US cent at API prices.";
const SCALE: u128 = 1_000_000;
const HEIGHT: usize = 3;

pub(crate) fn session<'a>(histories: &'a [FuelHistory], id: &str) -> Option<&'a FuelHistory> {
    histories
        .iter()
        .find(|h| matches!(&h.subject, Subject::Session(s) if s == id))
}

fn whole(value: u128) -> String {
    grouped(u32::try_from(value.div_ceil(SCALE)).unwrap_or(u32::MAX))
}

/// A copyable, interval summary for the native session reader.
#[cfg(feature = "desktop")]
pub(crate) fn summary(history: &FuelHistory) -> Option<String> {
    if history.step == 0 || history.microfuel.is_empty() {
        return None;
    }
    let total: u128 = history.microfuel.iter().copied().map(u128::from).sum();
    if total == 0 {
        return history.partial.then(|| "Fuel unavailable.".into());
    }
    let least = if history.partial { "At least " } else { "" };
    let (points, step) = bars(history, 12);
    let values = points
        .iter()
        .map(|bar| {
            let mut value = peak_label(bar.amount);
            if bar.amount == 0 {
                value = "0".into();
            }
            if bar.switched {
                value.push_str(" (switched login)");
            }
            if bar.asked {
                value.push_str(" (needs you)");
            }
            value
        })
        .collect::<Vec<_>>()
        .join("   ");
    Some(format!(
        "{least}{} fuel  ·  {}\n{values}\n{PRICE}",
        whole(total),
        interval(step).replace("per bar", "per reading")
    ))
}

fn peak_label(value: u128) -> String {
    if value < SCALE {
        "<1".into()
    } else {
        whole(value)
    }
}

fn interval(step: Secs) -> String {
    let (size, unit) = if step.is_multiple_of(3600) {
        (3600, "h")
    } else if step.is_multiple_of(60) {
        (60, "min")
    } else {
        (1, "s")
    };
    format!("{} {unit}", step / size)
}

#[derive(Default)]
struct Bar {
    amount: u128,
    switched: bool,
    asked: bool,
}

/// Add adjacent readings on small screens. Keep the last incomplete
/// interval and use the same mapping for the markers and the time labels.
fn bars(h: &FuelHistory, count: usize) -> (Vec<Bar>, Secs) {
    let group = h.microfuel.len().div_ceil(count);
    let step = h.step.saturating_mul(group as u64);
    let mut bars: Vec<_> = h
        .microfuel
        .chunks(group)
        .map(|readings| Bar {
            amount: readings.iter().copied().map(u128::from).sum(),
            ..Bar::default()
        })
        .collect();
    for &(at, event) in &h.events {
        if let Some(age) = at.checked_sub(h.start)
            && age / h.step < h.microfuel.len() as u64
            && let Some(bar) = bars.get_mut((age / step) as usize)
        {
            match event {
                FuelEvent::Switched => bar.switched = true,
                FuelEvent::NeedsYou => bar.asked = true,
            }
        }
    }
    (bars, step)
}

fn times(start: Secs, step: Secs, count: usize, pitch: usize, cx: &Cx) -> String {
    let at = |i: usize| start.saturating_add(step.saturating_mul(i as u64));
    if step == 86_400 {
        return (0..count)
            .map(|i| {
                let day = weekday(at(i), cx.now, cx.utc_offset);
                let letters = if pitch >= 4 { 3 } else { 2 };
                format!("{:^pitch$}", &day[..letters])
            })
            .collect();
    }
    let left = clock(start, cx.now, cx.utc_offset);
    let right = clock(at(count - 1), cx.now, cx.utc_offset);
    let width = count * pitch;
    if count > 1 && width > left.len() + right.len() {
        let rest = width - left.len();
        format!("{left}{right:>rest$}")
    } else if left.len() <= width {
        left
    } else {
        String::new()
    }
}

pub(crate) fn lines(h: &FuelHistory, width: usize, cx: &Cx) -> Vec<Line> {
    if h.step == 0 || h.microfuel.is_empty() || width == 0 {
        return Vec::new();
    }
    let total = h.microfuel.iter().copied().map(u128::from).sum::<u128>();
    if total == 0 {
        return if h.partial {
            Line::flow("", Tone::Dim, "Fuel unavailable.", width)
        } else {
            Vec::new()
        };
    }
    let daily = h.step == 86_400;
    let mut lines = Vec::new();
    let gutter = whole(total).len().max(2) + 1;
    let room = width.saturating_sub(gutter).min(72);
    let narrow = room < 21;
    let (bars, step) = bars(h, if narrow { 7 } else { room / 3 });
    if !daily {
        let least = if h.partial { "At least " } else { "" };
        let unit = if narrow { "row" } else { "bar" };
        let caption = format!(
            "{least}{} fuel · {} per {unit}",
            whole(total),
            interval(step)
        );
        lines.extend(Line::flow("", Tone::Text, &caption, width));
    }
    if narrow {
        // Seven bars and their event markers need at least 21 cells.
        // Stack the intervals instead. Keep fractional readings so
        // rounding each one up cannot overstate the total.
        for (i, bar) in bars.iter().enumerate() {
            let at = h.start.saturating_add(step.saturating_mul(i as u64));
            let label = if daily {
                weekday(at, cx.now, cx.utc_offset)
            } else {
                clock(at, cx.now, cx.utc_offset)
            };
            let value = format!("{}.{:06}", bar.amount / SCALE, bar.amount % SCALE);
            let value = if bar.amount == 0 && h.partial {
                "—"
            } else {
                value.trim_end_matches('0').trim_end_matches('.')
            };
            lines.extend(Line::flow(
                "",
                Tone::Text,
                &format!("{label}  {value}"),
                width,
            ));
            if bar.switched {
                lines.extend(Line::flow("", Tone::Live, "│ Switched login", width));
            }
            if bar.asked {
                lines.extend(Line::flow("", Tone::Caution, "┊ Needs you", width));
            }
        }
        if !daily {
            lines.extend(Line::flow("", Tone::Dim, PRICE, width));
        }
        return lines;
    }
    let peak = bars.iter().map(|b| b.amount).max().unwrap_or(1);
    let high = peak_label(peak);
    let pitch = (room / bars.len()).min(8);
    for row in (0..HEIGHT).rev() {
        let label = match row {
            0 => "0",
            _ if row == HEIGHT - 1 => &high,
            _ => "",
        };
        let mut pieces = vec![Piece::new(
            Tone::Dim,
            format!("{label:>w$} ", w = gutter - 1),
        )];
        for bar in &bars {
            let units = (bar.amount * (HEIGHT * 8) as u128).div_ceil(peak) as usize;
            let level = units.saturating_sub(row * 8).min(8);
            let block = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'][level];
            let fill = block.to_string().repeat(pitch - 2);
            if bar.switched {
                pieces.push(Piece::new(Tone::Live, "│"));
            }
            let left = if bar.switched { "" } else { " " };
            let right = if bar.asked { "" } else { " " };
            pieces.push(Piece::new(Tone::Text, format!("{left}{fill}{right}")));
            if bar.asked {
                pieces.push(Piece::new(Tone::Caution, "┊"));
            }
        }
        lines.push(Line::new("", pieces));
    }
    let times = times(h.start, step, bars.len(), pitch, cx);
    if !times.is_empty() {
        lines.push(Line::new(
            "",
            vec![Piece::new(Tone::Dim, format!("{:gutter$}{times}", ""))],
        ));
    }
    let mut legend = Vec::new();
    if bars.iter().any(|b| b.switched) {
        let label = if width >= 29 {
            "│ Switched login"
        } else {
            "│ Switched"
        };
        legend.push(Piece::new(Tone::Live, label));
    }
    if bars.iter().any(|b| b.asked) {
        if !legend.is_empty() {
            legend.push(Piece::new(Tone::Dim, "  "));
        }
        legend.push(Piece::new(Tone::Caution, "┊ Needs you"));
    }
    if !legend.is_empty() {
        lines.push(Line::new("", legend));
    }
    if !daily {
        lines.extend(Line::flow("", Tone::Dim, PRICE, width));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::NOW;

    fn history() -> FuelHistory {
        FuelHistory {
            subject: Subject::Session("one".into()),
            start: NOW - 3600,
            step: 60,
            microfuel: (0..61).map(|i| (i % 7) * 125_000).collect(),
            partial: false,
            events: Vec::new(),
        }
    }

    // [sessions.live] [missions.fuel] The last bar can be shorter than the
    // others. Never put an event after the end of the readings in that bar.
    #[test]
    fn small_screens_preserve_the_total_and_both_kinds_of_event() {
        let mut h = history();
        h.events = vec![
            (h.start - 1, FuelEvent::Switched),
            (NOW - 60, FuelEvent::Switched),
            (NOW - 60, FuelEvent::NeedsYou),
            (NOW + 60, FuelEvent::NeedsYou),
        ];
        let amount = h.microfuel.iter().copied().sum::<u64>();
        for n in 1..70 {
            let (bars, step) = bars(&h, n);
            assert!(bars.len() <= n);
            assert_eq!(
                bars.iter().map(|b| b.amount).sum::<u128>(),
                u128::from(amount)
            );
            for (i, bar) in bars.iter().enumerate() {
                let contains = (NOW - 60 - h.start) / step == i as u64;
                assert_eq!((bar.switched, bar.asked), (contains, contains));
            }
        }
    }

    // [sessions.live] [screen.widths]
    #[test]
    fn the_legend_only_names_visible_events_and_a_missing_price_is_not_zero() {
        let mut h = history();
        for width in 16..=120 {
            let cx = Cx {
                width,
                rows: 12,
                room: None,
                tall: false,
                foot: true,
                pictures: false,
                tiles: false,
                beside: None,
                focused: true,
                now: NOW,
                utc_offset: -18_000,
            };
            h.events.clear();
            let draw = |h: &FuelHistory| {
                let rows = lines(h, width.into(), &cx);
                assert!(rows.iter().all(|row| row.left.iter().map(Piece::width).sum::<usize>() <= width.into()), "{width}: {rows:?}");
                rows.iter().map(Line::text).collect::<Vec<_>>().join("\n")
            };
            assert!(!draw(&h).contains("Switched"));
            if width >= 33 {
                let mut small = history();
                small.microfuel = vec![100_000; 10];
                let text = draw(&small);
                assert!(text.starts_with("1 fuel") && text.contains("<1"), "{text}");
            }
            h.events.push((NOW, FuelEvent::Switched));
            assert!(!draw(&h).contains("Needs you"));
            h.events.push((NOW, FuelEvent::NeedsYou));
            let text = draw(&h);
            if width < 24 {
                let mut small = history();
                small.microfuel = vec![125_000, 2_120_000, 0];
                small.partial = true;
                let small = draw(&small);
                assert!(
                    small.contains("0.125") && small.contains("2.12") && small.contains("—"),
                    "{small}"
                );
                assert!(!text.contains("per bar"));
                assert!(
                    text.contains("Switched") && text.contains("Needs you"),
                    "{text}"
                );
            }
            if width >= 29 {
                assert!(
                    text.contains("│ Switched login") && text.contains("┊ Needs you"),
                    "{width}: {text}"
                );
            }
            let mut unknown = h.clone();
            unknown.microfuel.fill(0);
            assert!(draw(&unknown).is_empty());
            unknown.partial = true;
            assert!(draw(&unknown).starts_with("Fuel"));
            unknown.step = 0;
            assert!(draw(&unknown).is_empty());
        }
    }
}
