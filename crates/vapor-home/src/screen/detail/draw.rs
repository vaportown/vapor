// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::dictation::Taps;
use crate::markdown::{self, WebLink};
use crate::screen::panels::OPEN;
use crate::view::Tap;
use vapor_proto::home::{Live, Moment, MomentKind, PullState, TurnEnd};
use vapor_proto::work::{Card, Subject};

/// Wrap once per width and update. Each keystroke visits only the visible rows.
#[derive(Default)]
pub(super) struct Cache {
    stamp: Option<(u64, u64, Page, u16)>,
    prompt: Option<(String, Option<String>)>,
    work: Vec<Card>,
    work_status: vapor_proto::home::WorkStatus,
    outcomes: Vec<Live>,
    fuel: Option<vapor_proto::home::FuelHistory>,
    rows: Vec<Line>,
}

impl Cache {
    fn section(&mut self, title: &str, rows: Vec<Line>) {
        if rows.is_empty() {
            return;
        }
        if !title.is_empty() {
            if !self.rows.is_empty() {
                self.rows.push(Line::blank());
            }
            self.rows.push(words(Tone::Name, title));
        }
        self.rows.extend(rows);
    }

    fn words(&mut self, title: &str, text: &str, width: usize) {
        if !text.is_empty() {
            self.section(title, Line::flow("", Tone::Text, text, width));
        }
    }

    fn prose(&mut self, title: &str, text: &str, width: usize) {
        if !text.is_empty() {
            self.section(title, markdown::lines(text, width));
        }
    }

    /// The same request can gain a hint or an answer receipt. An update
    /// in a different session mustn't rewrap this whole message.
    fn read_message(
        &mut self,
        session: &Session,
        home: &Home,
        need: Option<&Need>,
        preview: Option<u64>,
        width: u16,
    ) {
        let recent = home.recent(&session.id);
        let seq = recent.map_or(0, |r| r.seq);
        let stamp = (0, seq, Page::Latest, width);
        let prompt = need.map(|n| (&n.text, &n.detail));
        if self.stamp == Some(stamp)
            && self.prompt.as_ref().map(|(text, detail)| (text, detail)) == prompt
        {
            return;
        }
        self.prompt = prompt.map(|(text, detail)| (text.clone(), detail.clone()));
        self.stamp = Some(stamp);
        self.rows.clear();
        let width = usize::from(width).saturating_sub(1);
        let Some(need) = need else {
            self.words("Needs you", "This request changed or ended.", width);
            return;
        };
        self.words("Needs you", &need.text, width);
        if let Some(detail) = &need.detail {
            self.words("", detail, width);
        }
        let turn = tiles::turn(session, recent);
        let Some(last) = tiles::last_words(turn) else {
            self.words("", "No message in this turn yet.", width);
            return;
        };
        // A selected session receives the full record on the next feed change.
        if preview == Some(seq) && queue::beyond_preview(&last.text) {
            self.words("", "Waiting for the full message.", width);
            return;
        }
        for (label, text) in queue::message(need, last) {
            self.prose(label, text, width);
        }
    }

    fn read(&mut self, page: Page, session: &Session, home: &Home, cx: &Cx) {
        let recent = home.recent(&session.id);
        // Routine updates elsewhere shouldn't rewrap a long answer.
        let version = match page {
            Page::Latest
                if matches!(session.state, SessionState::Working | SessionState::Done)
                    && session.turn_end.is_none()
                    && recent
                        .is_some_and(|r| r.moments.iter().any(|m| m.kind == MomentKind::Said)) =>
            {
                0
            }
            Page::Activity if session.state != SessionState::NeedsYou => 0,
            _ => home.version,
        };
        let stamp = (version, recent.map_or(0, |r| r.seq), page, cx.width);
        let fuel = crate::fuel::session(home, &session.id).filter(|_| page != Page::History);
        // A review or handoff can arrive without a new line in the conversation.
        let work = home.work.iter().filter(|card| {
            page != Page::History
                && matches!(&card.owner, Subject::Session(id) if id == &session.id)
        });
        // [sessions.live] A result can arrive without a new answer or work edit.
        let show_results = page == Page::Latest
            && session.state == SessionState::Done
            && matches!(session.turn_end, None | Some(TurnEnd::Landing));
        let outcomes = home.live(&session.id).iter().filter(|item| {
            show_results
                && matches!(
                    item,
                    Live::Pull {
                        state: PullState::Merged | PullState::ClosedUnmerged,
                        ..
                    }
                )
        });
        if self.stamp == Some(stamp)
            && self.fuel.as_ref() == fuel
            && self.work_status == home.work_status
            && self.work.iter().eq(work.clone())
            && self.outcomes.iter().eq(outcomes.clone())
        {
            return;
        }
        self.fuel = fuel.cloned();
        self.outcomes.clear();
        self.outcomes.extend(outcomes.cloned());
        self.work_status.clone_from(&home.work_status);
        self.work.clear();
        self.work.extend(work.cloned());
        self.stamp = Some(stamp);
        self.rows.clear();
        let width = usize::from(cx.width).saturating_sub(1);
        let show_fuel = |this: &mut Self| {
            if let Some(h) = fuel {
                let chart = crate::fuel::lines(h, width, cx);
                if !chart.is_empty() && !this.rows.is_empty() {
                    this.rows.push(Line::blank());
                }
                this.rows.extend(chart);
            }
        };
        let unavailable =
            || crate::work::unavailable(&home.work_status, &Subject::Session(session.id.clone()));
        let work_line = |(tone, text, join)| words(tone, text).joined(join);
        let moments = tiles::conversation(session, recent);
        let said = moments.iter().rposition(|m| m.kind == MomentKind::Said);
        let asked = moments.iter().rposition(|m| m.kind == MomentKind::Asked);
        let moment = |this: &mut Self, title: &str, m: &Moment| {
            let when = tiles::time(m.at, cx.now, cx.utc_offset);
            let title = format!("{title} · {when}");
            if matches!(
                m.kind,
                MomentKind::Said | MomentKind::Update | MomentKind::ReasoningSummary
            ) {
                this.prose(&title, &m.text, width);
            } else {
                this.words(&title, &m.text, width);
            }
        };
        match page {
            Page::Latest => {
                let current = matches!(
                    session.state,
                    SessionState::NeedsYou | SessionState::WaitingForUsage { .. }
                ) || session.state == SessionState::Done
                    && session.turn_end.is_some();
                if session.state == SessionState::Done && session.turn_end == Some(TurnEnd::Landing)
                {
                    self.prose("Pull requests", &session.summary, width);
                }
                if !self.outcomes.is_empty() {
                    let title = if self.outcomes.len() == 1 {
                        "Landing result"
                    } else {
                        "Landing results"
                    };
                    let results = self
                        .outcomes
                        .iter()
                        .filter_map(|item| {
                            let Live::Pull {
                                repo,
                                number,
                                state,
                                passed,
                                checks,
                            } = item
                            else {
                                return None;
                            };
                            let label = crate::doing::pull_label(repo.as_deref(), *number);
                            Some(if *state == PullState::ClosedUnmerged {
                                format!("{label} closed without merging.")
                            } else if passed < checks {
                                format!("{label} merged. {passed}/{checks} checks passed.")
                            } else {
                                format!("{label} merged.")
                            })
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    self.words(title, &results, width);
                } else if current && session.state != SessionState::Done {
                    if let Some(need) = tiles::need(session, home) {
                        self.words("Needs you", &need.text, width);
                        if let Some(detail) = &need.detail {
                            self.words("", detail, width);
                        }
                    } else {
                        self.words(status(session), &tiles::doing(session, home, cx), width);
                    }
                }
                // Requests stay first. The activity tab has room for every detail.
                let tab = if cx.width < 35 { "Log" } else { "Activity" };
                let work = unavailable()
                    .map(|mut rows| {
                        rows.truncate(3);
                        rows
                    })
                    .unwrap_or_else(|| crate::work::summary(&self.work, width, tab));
                self.rows.extend(work.into_iter().map(work_line));
                let start = asked.max(said).map_or(0, |i| i + 1);
                if let Some(update) = moments[start..]
                    .iter()
                    .rfind(|m| m.kind == MomentKind::Update)
                {
                    moment(self, "Latest update", update);
                }
                if let Some(i) = asked.filter(|_| asked > said) {
                    moment(self, "You asked", &moments[i]);
                }
                if let Some(i) = said {
                    let label = if asked > said {
                        "Previous answer"
                    } else {
                        "Latest answer"
                    };
                    moment(self, label, &moments[i]);
                } else if !current && !session.summary.is_empty() {
                    self.prose("Summary", &session.summary, width);
                }
                if let Some(i) = asked.filter(|_| asked < said) {
                    moment(self, "You asked", &moments[i]);
                }
                if self.rows.is_empty() {
                    let message = match session.state {
                        _ if recent.is_some_and(|r| r.more) => "Reading earlier messages…",
                        SessionState::Working => "Waiting for an answer.",
                        _ => "No answer to show yet.",
                    };
                    self.words("", message, width);
                }
                show_fuel(self);
            }
            Page::History => {
                self.words("Session", &session.title, width);
                self.words("", &session.folder, width);
                if let Some(branch) = &session.branch {
                    self.words("", branch, width);
                }
                if session.state != SessionState::NeedsYou {
                    self.prose("Summary", &tiles::summary(session, home), width);
                }
                for chapter in home
                    .chapters
                    .iter()
                    .rev()
                    .filter(|c| c.session == session.id)
                {
                    self.words(
                        &format!("Chapter {}", chapter.number),
                        &chapter.title,
                        width,
                    );
                    self.prose("", &chapter.summary, width);
                }
                for m in moments.iter().rev() {
                    match m.kind {
                        MomentKind::Asked => moment(self, "You", m),
                        MomentKind::Said => moment(self, "Answer", m),
                        _ => {}
                    }
                }
            }
            Page::Activity => {
                self.rows.extend(
                    unavailable()
                        .unwrap_or_else(|| crate::work::details(&self.work, width))
                        .into_iter()
                        .map(work_line),
                );
                show_fuel(self);
                for m in moments.iter().rev() {
                    let label = match m.kind {
                        MomentKind::Said | MomentKind::Asked => continue,
                        MomentKind::Update => "Update",
                        MomentKind::ReasoningSummary => "Thinking summary",
                        MomentKind::Agent => "Agent",
                        MomentKind::Edited => "Edit",
                        MomentKind::Ran => "Command",
                        MomentKind::Read => "Read",
                        MomentKind::Used => "Tool",
                    };
                    moment(self, label, m);
                    for line in &m.lines {
                        self.words("", &line.text, width);
                    }
                }
                if self.rows.is_empty() {
                    self.words("", "No recorded activity yet.", width);
                }
            }
        }
    }
}

fn status(session: &Session) -> &'static str {
    match session.state {
        SessionState::Working => "Working",
        SessionState::NeedsYou => "Needs you",
        SessionState::WaitingForUsage { .. } => "Waiting for usage",
        SessionState::Done if session.finished() => "Done",
        SessionState::Done => session.turn_end.map_or("Idle", |end| end.label()),
        SessionState::Closed => "Closed",
    }
}

fn words(tone: Tone, text: impl Into<String>) -> Line {
    Line::new("content", vec![Piece::new(tone, text)])
}

pub(super) fn content(rows: &[Line], offset: usize, room: usize) -> Vec<Line> {
    layout::text(offset, room, rows.len(), |nth| {
        let mut line = rows[nth].clone();
        line.key = "content".into();
        // An empty line in the reply can still be selected. A click there
        // belongs to the reader, even when the compose field is open.
        if line.left.is_empty() {
            line.left.push(Piece::new(Tone::Text, ""));
        }
        line
    })
}

pub(super) fn link_hint(rows: &[Line], width: u16, tabs: &[Piece], nav: &mut Vec<Piece>) {
    let used = tabs
        .iter()
        .chain(nav.iter())
        .map(Piece::width)
        .sum::<usize>();
    let room = usize::from(width).saturating_sub(used + 2);
    if room >= 5
        && rows
            .iter()
            .flat_map(|row| &row.left)
            .any(|p| matches!(p, Piece::Text {tap: Some(tap), ..} if WebLink::is_tap(tap)))
    {
        let hint = if room >= 12 { "Ctrl+P Links" } else { "Links" };
        nav.insert(0, Piece::tap(Tone::Text, hint, "reader.links"));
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

    pub(in crate::screen) fn draw_detail(&mut self) {
        if self.replies.finished() {
            return self.draw_finished();
        }
        let cx = self.reply_cx();
        let archiving = self.archiving();
        let input = self.reply_rows(cx, archiving);
        let margin = self.columns.conversation();
        let region = if self.columns.side.is_some() {
            Region::Side
        } else {
            Region::Main
        };
        let archive = self.archive_revision();
        let reader = self.replies.reader.as_mut().unwrap();
        let session = self.home.session(&reader.id);
        let narrow = margin.width < 46;
        let mut header = vec![Piece::tap(Tone::Changed, " ‹ Back ", "back")];
        let attachment = session.and_then(|s| crate::sessions::attachment(&self.home, &s.id));
        let mut rex = Vec::new();
        if let Some(card) = attachment {
            let label = if narrow {
                " View "
            } else if card.offer {
                " Ctrl+T Proposal "
            } else {
                " Ctrl+T View "
            };
            rex.push(Piece::tap(
                Tone::Changed,
                label,
                format!("{OPEN}{}", card.subject.key()),
            ));
        }
        let mut head = vec![];
        if let Some(s) = session {
            header.push(Piece::new(Tone::Title, format!("  {}", s.title)));
            if !archiving && matches!(s.place, Place::Rex { .. }) && s.state != SessionState::Closed
            {
                rex.push(Piece::tap(
                    Tone::Text,
                    if narrow {
                        " Rex "
                    } else {
                        " Ctrl+R Open in Rex "
                    },
                    "rex",
                ));
            }
            head.push(Line::new("session", header).right(rex));
            let mut label = Token::new(Tone::Text, status(s)).gap(" ");
            if matches!(s.state, SessionState::WaitingForUsage { .. }) {
                label = label.or(2, "Waiting");
            }
            let mut state = vec![Token::of(tiles::sign(s, &self.home)), label];
            let key = if let Some(seen) = archive {
                state.push(
                    Token::new(Tone::Text, "Ctrl+A Archive ")
                        .or(2, "Archive ")
                        .gap("  ")
                        .tap("archive"),
                );
                format!("archive/{seen}")
            } else {
                "model".into()
            };
            let model = fit::line(tiles::identity(s, &self.home, &cx), state, cx.width);
            head.push(Line { key, ..model });
            if reader.page == Page::Latest && reader.from_request.is_some() {
                let question = reader.request(&self.home);
                reader
                    .cache
                    .read_message(s, &self.home, question, reader.preview, cx.width);
            } else {
                reader.cache.read(reader.page, s, &self.home, &cx);
            }
        } else {
            header.push(Piece::new(Tone::Caution, " Session closed"));
            head.push(Line::new("session", header));
            reader.cache = Cache::default();
        }
        let bottom = self.rows.saturating_sub(input.len() as u16);
        let top = bottom.min(head.len() as u16 + 1);
        reader.height = usize::from(bottom - top);
        reader.lines = reader.cache.rows.len();
        reader.scroll(0);
        let pages = [
            (Page::Latest, "Latest", "latest"),
            (Page::History, "History", "history"),
            (Page::Activity, "Activity", "activity"),
        ];
        let compact = cx.width < 35;
        let tabs = pages.map(|(page, label, tap)| {
            let label = if compact && page == Page::Activity {
                "Log"
            } else {
                label
            };
            let tone = if reader.page == page {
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
        if reader.lines > reader.height {
            navigation.push(Piece::tap(Tone::Text, " ↑ ", "previous"));
            if !narrow {
                navigation.push(Piece::new(
                    Tone::Dim,
                    format!(
                        "{}–{} / {}",
                        reader.offset + 1,
                        (reader.offset + reader.height).min(reader.lines),
                        reader.lines
                    ),
                ));
            }
            navigation.push(Piece::tap(Tone::Text, " ↓ ", "next"));
        }
        let room = bottom.saturating_sub(top).into();
        let rows = content(&reader.cache.rows, reader.offset, room);
        link_hint(&rows, cx.width, &tabs, &mut navigation);
        head.push(Line::new("pages", tabs.into()).right(navigation));
        let mut add = |y, line| self.frame.foot(region, margin, y, (Which::Sessions, line));
        for (y, line) in (0..top).zip(head) {
            add(y, line);
        }
        for (y, line) in (top..bottom).zip(rows) {
            add(y, line);
        }
        // The reply field stays mounted. Only use rows left after the conversation.
        if let Some(card) = attachment {
            let visible = reader
                .lines
                .saturating_sub(reader.offset)
                .min(reader.height);
            let free = reader.height - visible;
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
        self.detail_visible(region, session.map(|s| s.id.clone()));
    }

    /// [queue.changed] Reading the words behind a request never opens a reply field.
    /// A separate draft belongs to the session and can outlive this request.
    fn reply_rows(&self, mut cx: Cx, archiving: bool) -> Vec<Line> {
        let reader = self.replies.reader.as_ref().unwrap();
        let narrow = cx.width < 46;
        let available = self.away.is_none() && !self.missed;
        let question = reader.request(&self.home);
        let review = || {
            Piece::tap(
                Tone::On,
                if narrow {
                    " Review request "
                } else {
                    " Ctrl+G Review request "
                },
                "question",
            )
        };
        if reader.from_request.is_some() {
            let mut left = Vec::new();
            if !available {
                left.push(Piece::new(Tone::Caution, "Offline. Reconnecting…"));
            }
            if let Some(note) = self.selection.note() {
                let gap = if available { "" } else { " · " };
                left.push(Piece::new(Tone::Text, format!("{gap}{note}")));
            }
            let review = question.filter(|_| available).map(|_| review());
            // An empty row stays, so the text doesn't move when one of them comes or goes.
            return vec![Line::new("buttons", left).right(review.into_iter().collect())];
        }
        let session = self.home.session(&reader.id);
        let draft = &self.replies.drafts[&reader.id];
        cx.focused = draft.pending.is_none();
        let voice = &self.replies.voice;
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
        // The words about a selection stand beside a warning, and in the place of anything else.
        let mut warns = true;
        let notice = if self.paste_notice.is_some() {
            "Paste interrupted"
        } else if !available {
            "Offline. Draft kept."
        } else if archiving {
            "Archiving…"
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
        } else {
            warns = false;
            if session.is_some_and(|s| s.state == SessionState::NeedsYou) {
                "Reply after the request."
            } else if timing == Some(Timing::Queue) {
                "Queue for the next turn"
            } else if timing.is_some() {
                "Reply"
            } else if !reader.checked && reader.query.is_some() {
                "Checking session…"
            } else {
                "Reply unavailable. Open the pane."
            }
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
                        .map(|(s, join)| words(Tone::Caution, s).joined(join)),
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
            } else if !archiving {
                if voice.hears() {
                    buttons.push(Piece::tap(
                        Tone::Text,
                        if narrow { " Voice " } else { " F2 Voice " },
                        "speak",
                    ));
                }
                if available && question.is_some() {
                    buttons.push(review());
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
            let wide_note = wide_note && self.rows >= 10;
            // The words about a selection come and go. They never change how many rows there are,
            // or the conversation would move under the pointer.
            let says = self.selection.says(Some(&draft.field));
            let says = says.map(|says| Piece::new(Tone::Text, says));
            let draws = draft.pending.is_none() && self.paste_notice.is_none();
            if draws && draft.field.selected().is_some() {
                buttons = Self::selection_buttons(narrow).into();
            }
            if wide_note && notice == draft.note && notice != SUBMITTED {
                let lines = few(notice, usize::from(cx.width), 4).into_iter();
                let lines = lines.map(|(s, join)| words(Tone::Caution, s).joined(join));
                input.splice(0..0, lines);
                label = Vec::from_iter(says);
            } else if wide_note && !buttons.is_empty() {
                input.insert(0, Line::new("delivery", label));
                label = Vec::from_iter(says);
            } else if let Some(says) = says {
                if warns {
                    label.push(Piece::new(Tone::Dim, " · "));
                } else {
                    label.clear();
                }
                label.push(says);
            }
            input.push(Line::new("buttons", label).right(buttons));
        }
        input
    }

    pub(super) fn detail_visible(&mut self, region: Region, session: Option<String>) {
        if region == Region::Main {
            self.watch_reader(session);
        } else {
            self.side.shown = session.map(|id| (Which::Sessions, id));
            self.shade();
        }
    }
}
