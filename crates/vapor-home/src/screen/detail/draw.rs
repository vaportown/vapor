// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::dictation::Taps;
use crate::screen::panels::OPEN;
use crate::view::Tap;

pub(super) fn status(session: &Session) -> &'static str {
    match session.state {
        SessionState::Working => "Working",
        SessionState::NeedsYou => "Needs you",
        SessionState::WaitingForUsage { .. } => "Waiting for usage",
        SessionState::Done => "Done",
        SessionState::Closed => "Closed",
    }
}

impl Screen {
    pub(super) fn reply_cx(&self) -> Cx {
        Cx {
            focused: true,
            rows: (self.rows / 5).clamp(1, 5),
            width: self.columns.conversation().width,
            ..self.cx(Which::Sessions)
        }
    }

    fn reply_rows(&self) -> Vec<Line> {
        let mut cx = self.reply_cx();
        let reader = self.replies.reader.as_ref().unwrap();
        let session = self.home.session(&reader.id);
        let draft = &self.replies.drafts[&reader.id];
        cx.focused = draft.pending.is_none();
        let voice = &self.replies.voice;
        let narrow = cx.width < 46;
        let field = voice.shown(&draft.field);
        let mut input =
            field
                .as_ref()
                .unwrap_or(&draft.field)
                .lines("reply", "Reply to this session…", &cx);
        if draft.pending.is_some() {
            // This is the outgoing message. It has no editable prompt.
            for row in &mut input {
                row.tap = None;
                row.edge = row.edge.map(|_| '↑');
            }
        }
        let timing = session.and_then(|s| reader.timing(s));
        let question = session.and_then(|s| tiles::need(s, &self.home));
        let available = self.away.is_none() && !self.missed;
        let notice = if self.paste_notice.is_some() {
            "Paste interrupted"
        } else if !available {
            "Offline. Draft kept."
        } else if let Some(p) = &draft.pending {
            p.status()
        } else if !draft.note.is_empty() {
            &draft.note
        } else if !draft.field.text().trim().is_empty()
            && !session_input::valid_text(draft.field.text().trim())
        {
            correction(draft.field.text().trim())
        } else if session.is_none() || session.is_some_and(|s| s.state == SessionState::Closed) {
            "Session closed. Draft kept."
        } else if session.is_some_and(|s| s.state == SessionState::NeedsYou) {
            "Reply after the request."
        } else if timing.is_none() {
            if !reader.checked && reader.query.is_some() {
                "Checking session…"
            } else {
                "Reply unavailable. Open the pane."
            }
        } else if timing == Some(Timing::Queue) {
            "Queue for the next turn"
        } else {
            "Reply"
        };
        let mut buttons = vec![];
        if let Some(now) = voice.now() {
            let taps = Taps {
                speak: "speak".into(),
                cancel: "back".into(),
                enter: "send".into(),
            };
            let keys = voice.keys(&now, "↵", "finish", taps);
            let line = fit::line(voice.head(&now), keys, cx.width);
            input.push(line);
            if let Some(note) = now.note {
                input.splice(
                    0..0,
                    few(&note, usize::from(cx.width), 3)
                        .into_iter()
                        .map(|s| Line::new("notice", vec![Piece::new(Tone::Caution, s)])),
                );
            }
        } else {
            if self.paste_notice.is_some() {
                buttons.push(Piece::tap(Tone::Text, " Esc Review ", "review-paste"));
            } else if let Some(p) = &draft.pending {
                buttons.push(Piece::tap(
                    Tone::Text,
                    if narrow { " Check " } else { " Ctrl+L Check " },
                    "check",
                ));
                if p.can_cancel() {
                    buttons.push(Piece::tap(
                        Tone::Text,
                        if narrow {
                            " Cancel "
                        } else {
                            " Ctrl+X Cancel "
                        },
                        "cancel",
                    ));
                } else if p.progress == Progress::Unconfirmed {
                    buttons.push(Piece::tap(
                        Tone::Text,
                        if narrow {
                            " New reply "
                        } else {
                            " Ctrl+N New reply "
                        },
                        "new",
                    ));
                }
            } else {
                if voice.hears() {
                    buttons.push(Piece::tap(
                        Tone::Text,
                        if narrow { " Voice " } else { " F2 Voice " },
                        "speak",
                    ));
                }
                if available && question.is_some() {
                    buttons.push(Piece::tap(
                        Tone::On,
                        if narrow {
                            " Review request "
                        } else {
                            " Ctrl+G Review request "
                        },
                        "question",
                    ));
                } else if available && let Some(timing) = timing {
                    if session.is_some_and(|s| reader.steer(s)) {
                        buttons.push(Piece::tap(
                            Tone::Text,
                            if narrow { " Steer " } else { " Ctrl+S Steer " },
                            "steer",
                        ));
                    }
                    let label = if timing == Timing::Queue {
                        " ↵ Queue "
                    } else {
                        " ↵ Send "
                    };
                    buttons.push(Piece::tap(
                        if draft.field.is_empty() {
                            Tone::Dim
                        } else {
                            Tone::On
                        },
                        label,
                        "send",
                    ));
                }
            }
            let mut label = Vec::new();
            let mut tone = Tone::Dim;
            if let Some(p) = &draft.pending {
                if !available || p.progress == Progress::Unconfirmed {
                    tone = Tone::Caution;
                } else if self.paste_notice.is_none() {
                    label.push(Piece::new(Tone::Working, "● "));
                    tone = Tone::Text;
                }
            } else if notice == SUBMITTED {
                tone = Tone::Good;
            }
            label.push(Piece::new(tone, notice));
            let wide_note = buttons
                .iter()
                .chain(&label)
                .map(Piece::width)
                .sum::<usize>()
                + 2
                > usize::from(cx.width);
            if wide_note && !buttons.is_empty() && self.rows >= 10 {
                input.insert(0, Line::new("delivery", label));
                input.push(Line::new("buttons", Vec::new()).right(buttons));
            } else {
                input.push(Line::new("buttons", label).right(buttons));
            }
        }
        input
    }

    pub(in crate::screen) fn draw_detail(&mut self) {
        let id = self.reading_session().unwrap().to_owned();
        self.draw_session(&id, self.rows);
    }

    pub(in crate::screen) fn draw_session(&mut self, id: &str, end: u16) {
        let cx = self.reply_cx();
        let margin = self.columns.conversation();
        let region = if self.columns.side.is_some() {
            Region::Side
        } else {
            Region::Main
        };
        let pinned = self.replies.open();
        let input = if pinned {
            self.reply_rows()
        } else {
            Vec::new()
        };
        let bottom = end.saturating_sub(input.len() as u16);
        let narrow = margin.width < 46;
        let session = self.home.session(id);
        let attachment = session.and_then(|s| crate::sessions::attachment(&self.home, &s.id));
        let doc = &mut self.replies.document;
        let mut head = Vec::new();
        let pin = format!("open {id}");
        let action = if pinned {
            Piece::tap(Tone::Changed, " ‹ Back ", "back")
        } else {
            Piece::tap(Tone::Changed, " Pin ", &pin)
        };
        if let Some(s) = session {
            let mut actions = Vec::new();
            if let Some(card) = attachment {
                let label = if narrow || !pinned {
                    " View "
                } else if card.offer {
                    " Ctrl+T Proposal "
                } else {
                    " Ctrl+T View "
                };
                actions.push(Piece::tap(
                    Tone::Changed,
                    label,
                    format!("{OPEN}{}", card.subject.key()),
                ));
            }
            if pinned && matches!(s.place, Place::Rex { .. }) && s.state != SessionState::Closed {
                actions.push(Piece::tap(
                    Tone::Text,
                    if narrow {
                        " Rex "
                    } else {
                        " Ctrl+R Open in Rex "
                    },
                    "rex",
                ));
            }
            let mut title = vec![Piece::new(Tone::Match, &s.title)];
            // Below 30 cells, put Back before the title so View and Rex both fit.
            if attachment.is_some() && cx.width < 30 {
                title.insert(0, action);
            } else {
                actions.push(action);
            }
            head.push(Line::new(id, title).right(actions));
            let label = if self.away.is_some() || self.missed {
                Token::new(Tone::Caution, "Offline")
            } else if matches!(s.state, SessionState::WaitingForUsage { .. }) {
                Token::new(Tone::Text, status(s)).or(2, "Waiting")
            } else if s.state == SessionState::Done
                && let Some(end) = s.turn_end
            {
                Token::new(Tone::Text, end.label()).or(2, status(s))
            } else {
                Token::new(Tone::Text, status(s))
            }
            .gap(" ");
            let (tone, age) = tiles::updated(s, self.home.live(id), &cx);
            let state = vec![
                Token::of(tiles::sign(s, &self.home)),
                label,
                Token::new(tone, age).or(1, ""),
            ];
            let model = fit::line(tiles::identity(s, &self.home, &cx), state, cx.width);
            head.push(Line {
                key: "model".into(),
                ..model
            });
            let (left, right) = crate::doing::each(s, &self.home);
            if (!left.is_empty() || !right.is_empty()) && bottom >= 12 {
                head.push(Line {
                    key: "live".into(),
                    ..fit::line(left, right, cx.width)
                });
            }
            doc.read(s, &self.home, &cx);
        } else {
            head.push(Line::new(
                "session",
                vec![action, Piece::new(Tone::Caution, " Session closed")],
            ));
            *doc = Document::default();
        }
        let top = bottom.min(head.len() as u16 + 1);
        doc.fit(usize::from(bottom - top));
        let pages = [
            (Page::Latest, "Latest", "latest"),
            (Page::History, "History", "history"),
            (Page::Activity, "Activity", "activity"),
        ];
        let compact = cx.width < 35 || (cx.width < 50 && doc.chapters_above());
        let tabs = pages.map(|(page, label, tap)| {
            let label = if compact && page == Page::Activity {
                "Log"
            } else {
                label
            };
            let tone = if doc.page == page {
                Tone::On
            } else {
                Tone::Dim
            };
            Piece::tap(
                tone,
                if compact {
                    format!("{label} ")
                } else {
                    format!(" {label} ")
                },
                tap,
            )
        });
        let mut navigation = Vec::new();
        if doc.rows.len() > doc.height {
            if doc.chapters_above() && cx.width >= 36 {
                navigation.push(Piece::tap(Tone::Changed, " Chapters ", "first-chapter"));
            }
            navigation.push(Piece::tap(
                Tone::Text,
                if compact { "↑ " } else { " ↑ " },
                "previous",
            ));
            if !narrow && (!doc.chapters_above() || cx.width >= 66) {
                navigation.push(Piece::new(
                    Tone::Dim,
                    format!(
                        "{}–{} / {}",
                        doc.offset + 1,
                        (doc.offset + doc.height).min(doc.rows.len()),
                        doc.rows.len()
                    ),
                ));
            }
            navigation.push(Piece::tap(
                Tone::Text,
                if compact { "↓ " } else { " ↓ " },
                "next",
            ));
        }
        head.push(Line::new("pages", tabs.into()).right(navigation));
        let mut add = |y, mut line: Line| {
            if !pinned && line.tap.is_none() {
                line.tap = Some(Tap(pin.clone()));
            }
            self.frame.foot(region, margin, y, (Which::Sessions, line));
        };
        for (y, line) in (0..top).zip(head) {
            add(y, line);
        }
        for (y, index) in (top..bottom).zip(doc.offset..doc.rows.len()) {
            add(y, doc.rows.line(index));
        }
        // The reply field stays mounted. Only use rows left after the conversation.
        if let Some(card) = attachment {
            let visible = doc.rows.len().saturating_sub(doc.offset).min(doc.height);
            let free = doc.height - visible;
            let room = crate::views::conversation_room(free);
            let rows = crate::views::compact(card, margin.width.into(), room);
            let start = bottom.saturating_sub(rows.len() as u16);
            for (y, mut line) in (start..bottom).zip(rows) {
                line.tap = Some(Tap(format!("{OPEN}{}", card.subject.key())));
                line.key = format!("{OPEN}{}/{}", card.subject.key(), line.key);
                add(y, line);
            }
        }
        for (y, line) in (bottom..self.rows).zip(input) {
            add(y, line);
        }
        if !pinned {
            return;
        }
        if region == Region::Main {
            self.watch(InView {
                sessions: session.into_iter().map(|s| s.id.clone()).collect(),
                rows: Vec::new(),
                detail: session.is_some(),
            });
        } else {
            self.side.shown = session.map(|s| (Which::Sessions, s.id.clone()));
            self.shade();
        }
    }
}
