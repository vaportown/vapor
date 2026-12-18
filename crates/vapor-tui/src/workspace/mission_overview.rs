// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The first screen identifies the Mission, fuel and trigger. Long identifiers
//! and the rest of the configuration follow the latest outcome.

use super::{ACCENT, ALERT, INK, MUTED, card_preview, mission_status};
use crate::{forum_panel::clean, ui::utc};
use ratatui::{
    style::Style,
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr;
use vapor_proto::missions::{Mission, MissionStatus, MissionWake};

// Keep two decimals for whole amounts and preserve smaller units. Rounding a debt to zero
// would make a blocked pass look funded.
fn fuel(value: i64) -> String {
    let amount = value.unsigned_abs();
    let mut text = format!("{}.{:06}", amount / 1_000_000, amount % 1_000_000);
    for _ in 0..4 {
        if !text.ends_with('0') {
            break;
        }
        text.pop();
    }
    text
}

fn gauge(m: &Mission) -> Line<'static> {
    let mut line = Line::raw("Fuel  ");
    let cap = i128::from(m.brief.capacity_microfuel);
    if cap > 0 {
        let cells = (i128::from(m.balance_microfuel).clamp(0, cap) * 6 / cap) as usize;
        line.push_span(Span::styled("▰".repeat(cells), Style::new().fg(ACCENT)));
        line.push_span(Span::styled("▱".repeat(6 - cells), Style::new().fg(MUTED)));
        line.push_span(Span::raw(" "));
    }
    let amount = m.balance_microfuel;
    let label = if amount < 0 { "owed" } else { "left" };
    let color = if amount < m.brief.estimate_microfuel {
        ALERT
    } else {
        INK
    };
    line.push_span(Span::styled(
        format!("{} {label}", fuel(amount)),
        Style::new().fg(color),
    ));
    line
}

fn interval(seconds: u64) -> String {
    match seconds {
        0 => "Interval unavailable".into(),
        86_400 => "Daily".into(),
        3600 => "Hourly".into(),
        n if n.is_multiple_of(86_400) => format!("Every {} days", n / 86_400),
        n if n.is_multiple_of(3600) => format!("Every {} h", n / 3600),
        n if n.is_multiple_of(60) => format!("Every {} min", n / 60),
        n => format!("Every {n} s"),
    }
}

fn schedule(m: &Mission, now: u64) -> Vec<String> {
    let time = |at| {
        let Some(date) = utc(at) else {
            return "Time unavailable".to_owned();
        };
        // A saved trigger may precede a pause or the end of the Mission.
        let label = if m.status != MissionStatus::Active || now == 0 {
            "At"
        } else if at <= now {
            "Due"
        } else {
            "Next"
        };
        format!("{label} {date} UTC")
    };
    match &m.brief.wake {
        MissionWake::Manual => vec!["On request".into()],
        wake if wake.is_mailbox() => vec!["By private reply".into()],
        MissionWake::Event { key } => vec![format!("Event {}", clean(key, false))],
        MissionWake::Question { question_id } => {
            vec![format!("Forum question {}", clean(question_id, false))]
        }
        MissionWake::At { at_secs } => vec![time(*at_secs)],
        MissionWake::Interval {
            every_secs,
            next_at_secs,
        } => vec![interval(*every_secs), time(*next_at_secs)],
    }
}

// spec[impl mission.reader.latest]
pub(super) fn lines(
    m: &Mission,
    width: usize,
    now: u64,
) -> (Vec<Line<'static>>, Vec<Line<'static>>) {
    let mut details = Vec::new();
    let mut fit = |label: &str, text: &str| {
        let preview = card_preview(text, width);
        if preview != text {
            details.push(Line::from(format!("{label}  {}", clean(text, false))));
        }
        preview
    };
    let mut meter = gauge(m);
    let daily = fuel(m.brief.daily_microfuel);
    let estimate = fuel(m.brief.estimate_microfuel);
    let rates = format!(" · {daily} per day · {estimate} estimated per pass");
    let compact = format!("{daily}/day · ~{estimate}/pass");
    let muted = Style::new().fg(MUTED);
    let continuation = if meter.width() + rates.width() <= width {
        meter.push_span(Span::styled(rates, muted));
        None
    } else if meter.width() + compact.width() + 3 <= width {
        meter.push_span(Span::styled(format!(" · {compact}"), muted));
        None
    } else {
        Some(Line::styled(compact, muted))
    };
    let mut lines = vec![
        Line::styled(fit("Title", &m.brief.title), Style::new().fg(ACCENT)),
        Line::from(format!("Status    {}", mission_status(m))),
        meter,
    ];
    lines.extend(continuation);
    let trigger = schedule(m, now);
    if m.status == MissionStatus::Ended {
        details.push(Line::from(format!(
            "Last schedule    {}",
            trigger.join(" · ")
        )));
    } else {
        let whole = format!("Schedule  {}", trigger.join(" · "));
        if whole.width() <= width {
            lines.push(Line::from(whole));
        } else {
            lines.extend(
                trigger
                    .iter()
                    .map(|value| Line::from(fit("Schedule", value))),
            );
        }
    }
    (lines, details)
}
