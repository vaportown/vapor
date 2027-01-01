// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] The answer stays read-only even if another screen
//! reopens the session. Both actions belong to the displayed revision.

use super::*;

#[derive(Default)]
pub(super) struct Finished {
    updated: Secs,
    request: Option<u64>,
    note: String,
    stamp: Option<(u64, u16)>,
    summary: String,
    fuel: Option<vapor_proto::home::FuelHistory>,
    rows: Vec<Line>,
}

impl Finished {
    fn current(&self, session: &Session) -> bool {
        session.finished() && session.updated == self.updated
    }
}

impl Replies {
    pub(in crate::screen) fn finished(&self) -> bool {
        self.reader.as_ref().is_some_and(|r| r.finished.is_some())
    }
}

impl Screen {
    pub(in crate::screen) fn pin_finished(&mut self) {
        let Some(session) = self.reading_session().and_then(|id| self.home.session(id)) else {
            return;
        };
        if !session.finished() || self.replies.read_only() {
            return;
        }
        let updated = session.updated;
        self.let_go();
        self.replies.hush();
        let reader = self.replies.reader.as_mut().unwrap();
        reader.offer = None;
        reader.query = None;
        reader.next = None;
        reader.offset = 0;
        reader.cache = draw::Cache::default();
        reader.changed = Some(Since::Pending);
        reader.finished = Some(Finished {
            updated,
            ..Finished::default()
        });
    }

    pub(super) fn finished_key(&mut self, key: Key, arrived: u64) {
        let again = self.pressed_again(arrived);
        let reader = self.replies.reader.as_mut().unwrap();
        let page = reader.height.saturating_sub(1).max(1) as isize;
        match key.code {
            Code::Esc => self.leave_detail(),
            Code::Up => reader.scroll(-1),
            Code::Down => reader.scroll(1),
            Code::PageUp => reader.scroll(-page),
            Code::PageDown => reader.scroll(page),
            Code::Home => reader.scroll(isize::MIN),
            Code::End => reader.scroll(isize::MAX),
            Code::Char('a' | 'r') if key.ctrl && !key.alt && !key.shift => {
                let done = reader.finished.as_mut().unwrap();
                if again
                    || done.request.is_some()
                    || self.away.is_some()
                    || self.missed
                    || !self.held.is_empty()
                    || reader.changed.is_some_and(|since| !since.held(arrived))
                    || !self
                        .home
                        .session(&reader.id)
                        .is_some_and(|s| done.current(s))
                {
                    return;
                }
                let session = reader.id.clone();
                let request = if key.code == Code::Char('a') {
                    HomeRequest::ArchiveSession {
                        session,
                        updated: done.updated,
                    }
                } else {
                    HomeRequest::Open {
                        session,
                        from: None,
                        need: None,
                    }
                };
                done.note.clear();
                done.request = Some(self.asked_so_far + 1);
                self.pressed = Some(arrived);
                self.ask(Which::Sessions, request);
            }
            _ => {}
        }
    }

    pub(in crate::screen) fn finished_reply(&mut self, number: u64, reply: &HomeReply) -> bool {
        let Some(reader) = &mut self.replies.reader else {
            return false;
        };
        let Some(done) = reader
            .finished
            .as_mut()
            .filter(|d| d.request == Some(number))
        else {
            return false;
        };
        done.request = None;
        reader.changed = Some(Since::Pending);
        (self.by_daemon, self.stale) = (true, true);
        match reply {
            HomeReply::Done => self.leave_detail(),
            HomeReply::Refused { say, .. } => done.note.clone_from(say),
            _ => done.note = "Could not confirm the change. Check Sessions.".into(),
        }
        true
    }

    pub(super) fn draw_finished(&mut self) {
        let cx = self.reply_cx();
        let margin = self.columns.conversation();
        let region = if self.columns.side.is_some() {
            Region::Side
        } else {
            Region::Main
        };
        let width = margin.width;
        let reader = self.replies.reader.as_mut().unwrap();
        let done = reader.finished.as_mut().unwrap();
        let session = self.home.session(&reader.id).filter(|s| done.current(s));
        let recent = session.and_then(|s| self.home.recent(&s.id));
        let stamp = recent.map(|r| (r.seq, width));
        let fuel = session.and_then(|s| crate::fuel::session(&self.home.fuel, &s.id));
        let summary = session.map_or("", |s| tiles::report(s, recent));
        if stamp != done.stamp || fuel != done.fuel.as_ref() || summary != done.summary {
            done.stamp = stamp;
            summary.clone_into(&mut done.summary);
            done.fuel = fuel.cloned();
            done.rows.clear();
            if let Some(answer) = recent.and_then(tiles::finished_answer) {
                // [sessions.open] Only a verified answer can have a lead-in.
                let room = usize::from(width.saturating_sub(1));
                if !tiles::opens_with(&answer.text, summary) {
                    done.rows.extend(crate::markdown::lines(summary, room));
                    done.rows.push(Line::blank());
                }
                done.rows.extend(crate::markdown::lines(&answer.text, room));
                if let Some(h) = fuel {
                    done.rows.push(Line::blank());
                    done.rows.extend(crate::fuel::lines(
                        h,
                        usize::from(width.saturating_sub(1)),
                        &cx,
                    ));
                }
            }
        }
        let mut head = vec![Piece::tap(Tone::Changed, " ‹ Back ", "back")];
        if let Some(s) = session {
            head.push(Piece::new(Tone::Title, format!("  {}", s.title)));
        }
        let note = if session.is_none() {
            "Session changed. Return to the list."
        } else if self.away.is_some() || self.missed {
            "Offline. Reconnecting…"
        } else if done.request.is_some() {
            "Waiting for Vapor…"
        } else {
            &done.note
        };
        let actions =
            session.is_some() && self.away.is_none() && !self.missed && done.request.is_none();
        let mut bottom = Vec::new();
        if !note.is_empty() {
            bottom = Line::flow("notice", Tone::Caution, note, width.into());
            bottom.truncate(2);
        }
        if actions {
            let archive = if width < 30 {
                " Archive "
            } else {
                " Ctrl+A Archive "
            };
            let rex = if width < 30 {
                " Rex "
            } else if width < 40 {
                " Ctrl+R Rex "
            } else {
                " Ctrl+R Reopen in Rex "
            };
            bottom.push(
                Line::new("actions", vec![Piece::tap(Tone::Text, archive, "archive")])
                    .right(vec![Piece::tap(Tone::Changed, rex, "rex")]),
            );
        }
        let end = self.rows.saturating_sub(bottom.len() as u16);
        let mut headings =
            vec![Line::new("session", head).right(vec![Piece::new(Tone::Good, "Done")])];
        // [sessions.live] Keep one row for the answer even on a very short screen.
        if end > 3
            && let Some(s) = session
        {
            let model = fit::line(tiles::identity(s, &self.home, &cx), Vec::new(), width);
            headings.push(Line {
                key: "model".into(),
                ..model
            });
        }
        let start = headings.len() as u16 + 1;
        reader.height = usize::from(end.saturating_sub(start));
        reader.lines = done.rows.len();
        reader.scroll(0);
        let mut nav = Vec::new();
        if reader.lines > reader.height {
            nav.push(Piece::tap(Tone::Text, " ↑ ", "previous"));
            if width >= 35 {
                nav.push(Piece::new(
                    Tone::Dim,
                    format!("{} / {}", reader.offset + 1, reader.lines),
                ));
            }
            nav.push(Piece::tap(Tone::Text, " ↓ ", "next"));
        }
        let copied = self.selection.note();
        let label = copied.map_or(Piece::new(Tone::Name, "Final answer"), |note| {
            Piece::new(Tone::Text, note)
        });
        let rows = &reader.finished.as_ref().unwrap().rows;
        let rows = draw::content(rows, reader.offset, reader.height);
        draw::link_hint(&rows, width, std::slice::from_ref(&label), &mut nav);
        headings.push(Line::new("pages", vec![label]).right(nav));
        let mut add = |y, line| self.frame.foot(region, margin, y, (Which::Sessions, line));
        for (y, line) in (0..end).zip(headings) {
            add(y, line);
        }
        if rows.is_empty() && session.is_some() && end > start {
            let label = if recent.is_some() {
                "Final answer unavailable. Try reopening this session in Rex with Ctrl+R."
            } else {
                "Looking for the final answer. If it doesn't appear, try Ctrl+R to reopen in Rex."
            };
            let rows = Line::flow("content", Tone::Dim, label, width.into());
            for (y, line) in (start..end).zip(rows) {
                add(y, line);
            }
        }
        for (y, line) in (start..end).zip(rows) {
            add(y, line);
        }
        for (y, line) in (end..self.rows).zip(bottom) {
            add(y, line);
        }
        self.detail_visible(region, session.map(|s| s.id.clone()));
    }
}
