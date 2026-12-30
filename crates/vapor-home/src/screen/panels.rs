// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Host navigation stays here. Documents can supply values, never tap targets.
//! The reader takes over the frame without changing the prompt, lists, or focus.

use super::*;
use crate::view::{Tap, age, flow};
use crate::views::{compact, measurement};
use vapor_proto::views::{Card, Edit, Layout, MAX_VALUE, Order, Preferences, Subject, View};

mod links;

const LIST: &str = "views.list";
pub(super) const OPEN: &str = "views.open/";

#[derive(Debug, Default, PartialEq, Eq)]
enum Page {
    #[default]
    List,
    Read,
    Row(String),
    Customize(Preferences),
    Remove,
}

#[derive(Default)]
pub(super) struct Panel {
    links: Option<links::Links>,
    page: Page,
    subject: Option<Subject>,
    item: Option<Box<View>>,
    offered: bool,
    pending: Option<u64>,
    error: Option<String>,
    selected: String,
    top: usize,
    replace_digits: bool,
    return_key: Option<String>,
    stops: Vec<String>,
}

fn line(key: &str, tone: Tone, text: impl Into<String>) -> Line {
    Line::new(key, vec![Piece::new(tone, text)])
}

fn button(key: &str, text: impl Into<String>) -> Line {
    Line {
        tap: Some(Tap(key.into())),
        ..line(key, Tone::Title, text)
    }
}

fn paragraph(lines: &mut Vec<Line>, name: &str, tone: Tone, text: &str, width: usize) {
    for (i, (words, join)) in flow(text, width.max(2), 0).into_iter().enumerate() {
        lines.push(line(&format!("{name}/{i}"), tone, words).joined(join));
    }
}

fn list(home: &Home, width: usize, now: Secs) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut all = home.views.iter().collect::<Vec<_>>();
    all.sort_by_key(|c| (!c.pinned, !c.offer, std::cmp::Reverse(c.at)));
    for card in all {
        let kind = if card.pinned {
            "Pinned"
        } else if card.offer {
            "Proposal"
        } else {
            "View"
        };
        let key = card.subject.key();
        let tap = format!("open/{key}");
        lines.push(button(&tap, format!("{kind} · {}", card.title)));
        let source = format!("{} · {key}", age(now, card.at));
        for (label, words) in [("finding", &card.finding), ("source", &source)] {
            let mut entry = line(&format!("{label}/{key}"), Tone::Dim, cut(words, width));
            entry.tap = Some(Tap(tap.clone()));
            lines.push(entry);
        }
    }
    if lines.is_empty() {
        paragraph(
            &mut lines,
            "empty",
            Tone::Dim,
            "No views yet. Ask a session to propose one with vapor view propose.",
            width,
        );
    }
    lines
}

impl Panel {
    pub(super) fn shows_links(&self) -> bool {
        self.links.is_some()
    }

    fn go(&mut self, page: Page) {
        self.page = page;
        self.selected.clear();
        self.top = 0;
        self.replace_digits = true;
    }

    fn content(&self, home: &Home, width: usize, now: Secs) -> Vec<Line> {
        if let Some(links) = &self.links {
            return links.content(width);
        }
        if self.pending.is_some() {
            return vec![line("pending", Tone::Dim, "Waiting for Vapor…")];
        }
        if let Some(error) = &self.error {
            let mut lines = vec![button("reload", "Read latest view")];
            paragraph(&mut lines, "error", Tone::Caution, error, width);
            return lines;
        }
        let (Some(view), Some(subject)) = (&self.item, &self.subject) else {
            return list(home, width, now);
        };
        let prefs;
        let (Some(publication), p) = (if self.offered {
            prefs = view
                .offered
                .as_ref()
                .map(|o| o.document.preferences())
                .unwrap_or_default();
            (&view.offered, &prefs)
        } else if let Page::Customize(draft) = &self.page {
            (&view.active, draft)
        } else {
            (&view.active, &view.prefs)
        }) else {
            return vec![button("reload", "Read latest view")];
        };
        let doc = &publication.document;
        let projected = doc.project(p);
        let mut lines = Vec::new();
        let show_finding = |lines: &mut Vec<Line>| {
            let finding = projected.finding(doc, p);
            paragraph(lines, "summary", Tone::Changed, &finding, width);
        };
        match &self.page {
            Page::List => return list(home, width, now),
            Page::Remove => {
                lines.push(button("back", "Keep view"));
                paragraph(
                    &mut lines,
                    "delete",
                    Tone::Caution,
                    "Remove the view, its edits, and any proposal from this session or mission?",
                    width,
                );
                lines.push(button("confirm", "Remove view"));
                return lines;
            }
            Page::Row(id) => {
                let Some(row) = doc.rows.iter().find(|r| r.id == *id) else {
                    return vec![button("back", "Row removed · Back")];
                };
                paragraph(&mut lines, "label", Tone::Title, &row.label, width);
                if let Layout::Compare { unit, .. } = &doc.layout {
                    for (label, value) in [("Current", row.current), ("Previous", row.previous)] {
                        let value =
                            value.map_or_else(|| "missing".into(), |n| format!("{n} {unit}"));
                        paragraph(
                            &mut lines,
                            label,
                            Tone::Text,
                            &format!("{label}  {value}"),
                            width,
                        );
                    }
                } else if !self.offered {
                    lines.push(button(
                        "keep",
                        if p.kept.contains(id) {
                            "Unmark choice"
                        } else {
                            "Keep choice"
                        },
                    ));
                }
                paragraph(&mut lines, "note", Tone::Text, &row.note, width);
                paragraph(&mut lines, "id", Tone::Dim, &format!("ID  {id}"), width);
                return lines;
            }
            Page::Customize(_) => {
                lines.push(button("save", "Save edits"));
                lines.push(line(
                    "editing",
                    Tone::Dim,
                    format!("{} · r{}", doc.result, view.revision),
                ));
                lines.push(button(
                    "sort",
                    match p.order {
                        Order::Priority => "Sort · Priority",
                        Order::Source => "Sort · Source",
                        Order::Label => "Sort · Label",
                    },
                ));
                lines.push(button(
                    "filter",
                    match (p.above, p.filtered) {
                        (_, false) => "Show · All",
                        (Some(_), true) => "Show · Over or missing",
                        (None, true) => "Show · Kept",
                    },
                ));
                if let Some(value) = p.above {
                    lines.push(button(
                        "bars",
                        if p.hide_bars {
                            "Bars · Hidden"
                        } else {
                            "Bars · Visible"
                        },
                    ));
                    lines.push(button("limit", format!("Limit  {value}  ‹ ›")));
                    lines.push(button("less", "Subtract 1"));
                    lines.push(button("more", "Add 1"));
                    lines.push(button("erase", "Delete digit"));
                    for start in [0, 5] {
                        let keys = (start..start + 5)
                            .map(|d| {
                                Piece::tap(Tone::Title, format!(" {d}  "), format!("digit/{d}"))
                            })
                            .collect();
                        lines.push(Line::new(format!("digits/{start}"), keys));
                    }
                }
                for source in home
                    .views
                    .iter()
                    .filter(|c| &c.subject != subject && c.pinned && c.fits(&doc.layout))
                {
                    let key = format!("copy/{}/{}", source.revision, source.subject.key());
                    lines.push(button(&key, format!("Use layout · {}", source.title)));
                }
                lines.push(button("reset", "Reset layout"));
                lines.push(button("back", "Cancel edits"));
                show_finding(&mut lines);
            }
            Page::Read => {
                let name = if self.offered { "Proposal" } else { "View" };
                paragraph(
                    &mut lines,
                    "title",
                    Tone::Title,
                    &format!("{name} · {}", doc.title),
                    width,
                );
                paragraph(
                    &mut lines,
                    "run",
                    Tone::Dim,
                    &format!(
                        "{} · r{} · {}",
                        doc.result,
                        view.revision,
                        age(now, publication.at)
                    ),
                    width,
                );
                show_finding(&mut lines);
                if self.offered {
                    paragraph(
                        &mut lines,
                        "author",
                        Tone::Dim,
                        &format!("From  {}", publication.author),
                        width,
                    );
                    paragraph(&mut lines, "scope", Tone::Dim, &subject.key(), width);
                    if view.active.is_some() {
                        lines.push(button("switch", "See saved view"));
                        paragraph(
                            &mut lines,
                            "reset",
                            Tone::Caution,
                            "Replacing resets your edits.",
                            width,
                        );
                    }
                    lines.push(button(
                        "accept",
                        if view.active.is_some() {
                            "Replace view"
                        } else {
                            "Add view"
                        },
                    ));
                    lines.push(button("decline", "Decline proposal"));
                } else {
                    if view.offered.is_some() {
                        lines.push(button("switch", "Review proposal"));
                    }
                    lines.push(button("edit", "Edit layout"));
                    lines.push(button(
                        "pin",
                        if view.pinned {
                            "Unpin view"
                        } else {
                            "Pin as widget"
                        },
                    ));
                    if view.undo.is_some() {
                        lines.push(button("undo", "Undo last edit"));
                    }
                }
            }
        }
        if projected.rows.is_empty() {
            lines.push(line(
                "empty",
                Tone::Dim,
                if p.filtered {
                    "No matching rows"
                } else {
                    "No rows"
                },
            ));
        }
        for row in projected.rows {
            let mut entry = measurement(
                row,
                width,
                p.above,
                projected.max,
                !p.hide_bars,
                p.kept.contains(&row.id),
            );
            if self.page == Page::Read {
                entry.tap = Some(Tap(entry.key.clone()));
            }
            lines.push(entry);
        }
        if !self.offered && self.page == Page::Read {
            paragraph(
                &mut lines,
                "source",
                Tone::Dim,
                &format!("{} · {}", subject.key(), publication.author),
                width,
            );
            lines.push(button("remove", "Remove view…"));
        }
        lines
    }
}

impl Screen {
    fn attached(&self, which: Which, key: &str) -> Option<&Card> {
        self.home.views.iter().find(|card| {
            matches!(
                (&card.subject, which),
                (Subject::Session(_), Which::Sessions) | (Subject::Mission(_), Which::Missions)
            ) && card.subject.id() == key
        })
    }

    pub(super) fn view_hint(&self) -> Option<Token> {
        if self.help.is_some() || self.reviewing() || self.home.views.is_empty() {
            return None;
        }
        let card = self
            .highlighted()
            .and_then(|(w, key)| self.attached(w, &key));
        let (name, action) = match card {
            Some(c) => (
                if c.offer { "Proposal" } else { "View" },
                format!("{OPEN}{}", c.subject.key()),
            ),
            None => ("Views", LIST.to_owned()),
        };
        Some(
            Token::new(Tone::Changed, format!("{name} ^T"))
                .or(1, name)
                .or(2, "")
                .tap(action),
        )
    }

    /// Never move the prompt, requests, ordinary targets, or the narrow tab strip.
    pub(super) fn add_views(&mut self) {
        if self.home.views.is_empty() || self.reviewing() || self.rows < 12 {
            return;
        }
        let (reg, m, item) = match self.columns.side {
            Some(side) => (Region::Side, side, self.side.shown.clone()),
            None => (Region::Main, self.columns.main, self.highlighted()),
        };
        let Some((which, key)) = item else { return };
        let Some(card) = self.attached(which, &key) else {
            return;
        };
        let Some(y) = self
            .frame
            .rows
            .iter()
            // In the side column each chapter and action has its own key.
            // The whole preview belongs to the one item selected by beside().
            .filter(|r| {
                r.region == reg && r.which == which && (reg == Region::Side || r.key == key)
            })
            .map(|r| r.y)
            .max()
        else {
            return;
        };
        let at = y.saturating_add(1);
        let end = self
            .frame
            .rows
            .iter()
            .filter(|r| r.y >= at && r.margins.from < m.end() && m.from < r.margins.end())
            .map(|r| r.y)
            .fold(self.rows.saturating_sub(1), u16::min);
        let room = match (reg, end.saturating_sub(at)) {
            (_, 0..=1) => return,
            (Region::Side, 6..) if self.rows >= 18 => 6,
            _ => 2,
        };
        let tap = format!("{OPEN}{}", card.subject.key());
        let lines = compact(card, m.width.into(), room);
        let top = end - lines.len() as u16;
        for (i, mut l) in lines.into_iter().enumerate() {
            l.tap = Some(Tap(tap.clone()));
            l.key = format!("{tap}/{}", l.key);
            self.frame.foot(reg, m, top + i as u16, (which, l));
        }
    }

    pub(super) fn view_tap(&mut self, tap: &str) -> bool {
        if tap == LIST {
            self.open_views(None);
        } else if let Some(key) = tap.strip_prefix(OPEN) {
            if let Some(c) = self.home.views.iter().find(|c| c.subject.key() == key) {
                self.open_views(Some(c.subject.clone()));
            }
        } else {
            return false;
        }
        true
    }

    pub(super) fn open_views(&mut self, subject: Option<Subject>) {
        if self.is_busy() || self.paste_notice.is_some() || self.help.is_some() || self.reviewing()
        {
            return;
        }
        self.idle.cancel();
        self.panel = Some(Panel::default());
        self.reset_layout_targets();
        if let Some(subject) = subject {
            self.read_view(subject, None);
        }
    }

    fn read_view(&mut self, subject: Subject, return_key: Option<String>) {
        self.panel = Some(Panel {
            subject: Some(subject),
            return_key,
            page: Page::Read,
            ..Panel::default()
        });
        self.ask_view(None);
    }

    fn ask_view(&mut self, edit: Option<Edit>) {
        let Some(panel) = self.panel.as_mut() else {
            return;
        };
        let Some(subject) = panel.subject.clone() else {
            return;
        };
        if panel.pending.is_some() {
            return;
        }
        if self.away.is_some() || self.missed || !self.held.is_empty() {
            panel.error =
                Some("Waiting for a connection. Read the latest view before editing.".into());
            return;
        }
        let base = panel.item.as_ref().map_or(0, |v| v.revision);
        panel.pending = Some(self.asked_so_far + 1);
        panel.error = None;
        self.ask(
            Which::Usage,
            HomeRequest::View {
                subject,
                edit: edit.map(|e| (base, e)),
            },
        );
    }

    pub(super) fn view_reply(&mut self, number: u64, reply: HomeReply, edited: bool) {
        let Some(p) = self.panel.as_mut().filter(|p| p.pending == Some(number)) else {
            return;
        };
        p.pending = None;
        (self.by_daemon, self.stale) = (true, true);
        match reply {
            HomeReply::View { item } if item.active.is_some() || item.offered.is_some() => {
                // A fresh result may share a layout with the interrupted edit. Carry only
                // the draft display settings across it, never stale selections or consent.
                if !edited && let Page::Customize(draft) = &mut p.page {
                    let original = p.item.as_ref().and_then(|i| i.active.as_ref());
                    let compatible = original.zip(item.active.as_ref()).is_some_and(|(a, b)| {
                        a.author == b.author
                            && a.document.title == b.document.title
                            && a.document.layout == b.document.layout
                    });
                    if compatible {
                        draft.kept = item.prefs.kept.clone();
                        p.selected.clear();
                        p.top = 0;
                    } else {
                        p.go(Page::Read);
                    }
                }
                if p.item.is_none() || edited {
                    p.offered = item.active.is_none();
                    if !matches!(p.page, Page::Row(_)) {
                        p.go(Page::Read);
                    }
                }
                p.offered = (p.offered && item.offered.is_some()) || item.active.is_none();
                p.item = Some(item);
                self.refresh_view();
            }
            HomeReply::View { .. } => self.open_views(None),
            HomeReply::Refused { say, .. } => p.error = Some(say),
            _ => p.error = Some("Vapor could not load this view.".into()),
        }
    }

    pub(super) fn refresh_view(&mut self) {
        let Some(p) = &mut self.panel else { return };
        let (Some(subject), Some(view)) = (&p.subject, &p.item) else {
            return;
        };
        if p.pending.is_some() || p.error.is_some() {
            return;
        }
        let card = self.home.views.iter().find(|c| &c.subject == subject);
        if card.is_none() {
            p.error = Some("The view is unavailable.".into());
        } else if card.is_some_and(|c| c.revision > view.revision) {
            if matches!(p.page, Page::Customize(_) | Page::Remove) || p.offered {
                p.error = Some("This view changed. Review it again before saving.".into());
            } else {
                self.ask_view(None);
            }
        }
    }

    fn panel_size(&self) -> (usize, u16) {
        let links = self.panel.as_ref().is_some_and(Panel::shows_links);
        let step = if self.cols <= 50 && self.rows >= 12 && !links {
            2
        } else {
            1
        };
        (
            usize::from(self.rows.saturating_sub(2 * step) / step).max(1),
            step,
        )
    }

    pub(super) fn panel_frame(&mut self) -> Frame {
        let (room, step) = self.panel_size();
        let p = self.panel.as_mut().expect("reader open");
        let mut frame = Frame::empty(self.cols);
        if self.rows == 0 || self.cols < 4 {
            return frame;
        }
        let m = Margins::of(self.cols);
        let mut place = |y, line| frame.foot(Region::Main, m, y, (Which::Usage, line));
        let back = if !p.shows_links() && matches!(p.page, Page::List) {
            "‹ Close"
        } else {
            "‹ Back"
        };
        let mut head = button("back", back);
        if let Some(links) = &p.links {
            head.right.push(links.heading());
        } else {
            let label = if p.subject.is_none() {
                "Views"
            } else {
                "All views"
            };
            head.right.push(Piece::tap(Tone::Changed, label, "all"));
        }
        place(0, head);
        if self.rows < 3 {
            return frame;
        }
        let mut lines = p.content(&self.home, usize::from(m.width), self.now);
        let total = lines.len();
        // Give each action its own space without separating parts of an address.
        let spaced = p.shows_links()
            && total + lines.iter().filter(|l| l.join == Join::Line).count() <= room;
        let mut gap = 0;
        p.stops = lines.iter().map(|l| l.key.clone()).collect();
        let cursor = lines.iter().position(|l| l.key == p.selected).unwrap_or(0);
        if p.pending.is_none() {
            p.selected = lines
                .get(cursor)
                .map_or_else(String::new, |l| l.key.clone());
            p.top = p
                .top
                .clamp((cursor + 1).saturating_sub(room), cursor)
                .min(total.saturating_sub(room));
        }
        let top = if p.pending.is_some() { 0 } else { p.top };
        let rev = p.item.as_ref().map_or(0, |item| item.revision);
        let shown = top..total.min(top + room);
        let ends = layout::beyond(&shown, total, |nth| Line {
            nth: Some(nth),
            ..lines[nth].clone()
        });
        layout::complete(lines.get_mut(shown).into_iter().flatten(), ends);
        for (i, l) in lines.iter_mut().enumerate().skip(top).take(room) {
            l.marked = !p.shows_links() && i == cursor;
            l.nth = Some(i);
            l.key = format!("panel/{rev}/{}", l.key);
            if spaced && l.join == Join::Line {
                gap += 1;
            }
            place((i - top + 1) as u16 * step + gap, std::mem::take(l));
        }
        let count = self.home.needs.len();
        let copied = self.selection.note();
        if p.shows_links() && total <= room {
            if let Some(copied) = copied {
                place(self.rows - step, line("copied", Tone::Dim, copied));
            }
            return frame;
        }
        let tone = copied.as_ref().map_or(Tone::Dim, |_| Tone::Text);
        let note = if let Some(copied) = copied {
            copied
        } else if self.away.is_some() || self.missed {
            "Offline".into()
        } else if count > 0 {
            format!("{count} need you")
        } else if total == 0 {
            String::new()
        } else {
            format!("{}/{}", cursor + 1, total)
        };
        let mut foot = Line::new(
            "pages",
            vec![
                Piece::tap(
                    Tone::Title,
                    if m.width < 28 { "↑ Up" } else { "↑ Prev" },
                    "prev",
                ),
                Piece::new(tone, format!("  {note}")),
            ],
        );
        foot.right.push(Piece::tap(Tone::Title, "Next ↓", "next"));
        place(self.rows - step, foot);
        frame
    }

    fn panel_move(&mut self, delta: isize) {
        let room = self.panel_size().0;
        let Some(p) = &mut self.panel else { return };
        if p.pending.is_some() {
            return;
        }
        if p.shows_links() {
            // A long address scrolls as text, without a row-by-row highlight.
            p.top = p
                .top
                .saturating_add_signed(delta)
                .min(p.stops.len().saturating_sub(room));
            if let Some(key) = p.stops.get(p.top) {
                p.selected.clone_from(key);
            }
            return;
        }
        let at = p.stops.iter().position(|k| k == &p.selected).unwrap_or(0);
        let next = at
            .saturating_add_signed(delta)
            .min(p.stops.len().saturating_sub(1));
        if let Some(key) = p.stops.get(next) {
            p.selected.clone_from(key);
            if delta.unsigned_abs() >= room {
                p.top = p
                    .top
                    .saturating_add_signed(delta)
                    .min(p.stops.len().saturating_sub(room));
            }
        }
    }

    fn leave_views(&mut self, arrived: u64) {
        self.panel = None;
        self.reset_layout_targets();
        // A close and Enter may arrive together, before the draft is visible.
        self.pressed = Some(arrived);
        self.prompt_returned = Some(Since::Pending);
        self.replies.restored();
    }

    fn panel_back(&mut self, arrived: u64) {
        let Some(p) = &mut self.panel else { return };
        match &p.page {
            Page::List => return self.leave_views(arrived),
            Page::Read => {
                let Some(selected) = p.return_key.take() else {
                    return self.leave_views(arrived);
                };
                self.panel = Some(Panel {
                    selected,
                    ..Panel::default()
                });
            }
            _ if p.pending.is_some() || p.error.is_some() => self.panel = Some(Panel::default()),
            Page::Row(id) => {
                let key = format!("row/{id}");
                p.go(Page::Read);
                p.selected = key;
            }
            _ => p.go(Page::Read),
        }
        self.reset_layout_targets();
    }

    pub(super) fn panel_input(&mut self, input: &Input, arrived: u64) -> bool {
        let shortcut = matches!(input,Input::Key(k) if k.ctrl && !k.alt && k.code==Code::Char('t'));
        if self.panel.is_none() {
            if self.preview_link(input, arrived) {
                return true;
            }
            if self.replies.finished() || !shortcut || self.help.is_some() || self.reviewing() {
                return false;
            }
            let subject = if let Some(id) = self.reading_session() {
                self.attached(Which::Sessions, id)
            } else {
                self.highlighted()
                    .and_then(|(w, key)| self.attached(w, &key))
            }
            .map(|c| c.subject.clone());
            self.open_views(subject);
            return true;
        }
        if shortcut {
            self.leave_views(arrived);
            return true;
        }
        if self.panel.as_ref().is_some_and(Panel::shows_links) && self.link_input(input, arrived) {
            return true;
        }
        let room = self.panel_size().0 as isize;
        let Some(p) = self.panel.as_ref() else {
            return true;
        };
        let customizing = matches!(p.page, Page::Customize(_));
        let command = match input {
            Input::Key(k) => match k.code {
                Code::Esc => Some("back".into()),
                Code::Up
                | Code::Down
                | Code::PageUp
                | Code::PageDown
                | Code::Home
                | Code::End
                | Code::Tab => {
                    self.panel_move(match k.code {
                        Code::Up => -1,
                        Code::Tab if k.shift => -1,
                        Code::PageUp => -room,
                        Code::PageDown => room,
                        Code::Home => isize::MIN,
                        Code::End => isize::MAX,
                        _ => 1,
                    });
                    None
                }
                Code::Enter => self
                    .frame
                    .rows
                    .iter()
                    .enumerate()
                    .find(|(_, row)| row.marked)
                    .filter(|(i, _)| self.targets.settled(*i, arrived))
                    .and_then(|(_, row)| row.tap.as_ref().map(|tap| tap.0.clone())),
                Code::Left if customizing => Some("less".into()),
                Code::Right if customizing => Some("more".into()),
                Code::Backspace if customizing => Some("erase".into()),
                Code::Char(c @ '0'..='9') if customizing => Some(format!("digit/{c}")),
                _ => None,
            },
            Input::Tap { col, row } => targets::hit(&self.frame, *col, *row)
                .filter(|h| {
                    self.shown_at.is_some_and(|at| at <= arrived)
                        && self.targets.settled(h.row, arrived)
                })
                .map(|hit| hit.tap.0),
            Input::Wheel { by, .. } => {
                self.panel_move(isize::from(*by));
                None
            }
            _ => None,
        };
        if let Some(command) = command {
            self.panel_command(&command, arrived)
        }
        true
    }

    fn panel_command(&mut self, key: &str, arrived: u64) {
        let room = self.panel_size().0 as isize;
        let Some(p) = self.panel.as_mut() else { return };
        match key {
            "back" => return self.panel_back(arrived),
            "all" => return self.open_views(None),
            "prev" => return self.panel_move(-room),
            "next" => return self.panel_move(room),
            _ if p.shows_links() => return self.link_command(key, arrived),
            _ if p.pending.is_some() => return,
            "reload" => {
                if matches!(p.page, Page::Customize(_)) {
                    self.ask_view(None);
                } else if let Some(subject) = p.subject.clone() {
                    let from = p.return_key.clone();
                    self.read_view(subject, from);
                }
                return;
            }
            _ if p.error.is_some() => return,
            _ => {}
        }
        if let Some(name) = key.strip_prefix("open/") {
            if let Some(card) = self.home.views.iter().find(|c| c.subject.key() == name) {
                self.read_view(card.subject.clone(), Some(key.into()));
            }
            return;
        }
        let Some(item) = &p.item else { return };
        if let Some(id) = key.strip_prefix("row/") {
            p.go(Page::Row(id.into()));
            return;
        }
        let edit = match key {
            "accept" => Edit::Accept,
            "decline" => Edit::Decline,
            "pin" => Edit::Pin(!item.pinned),
            "undo" => Edit::Undo,
            "remove" => return p.go(Page::Remove),
            "confirm" if p.page == Page::Remove => Edit::Remove,
            "edit" => return p.go(Page::Customize(item.prefs.clone())),
            "switch" => {
                p.offered = !p.offered;
                return p.go(Page::Read);
            }
            "keep" => {
                let Page::Row(id) = &p.page else { return };
                let mut prefs = item.prefs.clone();
                if !prefs.kept.remove(id) {
                    prefs.kept.insert(id.clone());
                }
                Edit::Set(prefs)
            }
            _ => {
                let Page::Customize(draft) = &mut p.page else {
                    return;
                };
                match key {
                    "save" if draft != &item.prefs => Edit::Set(draft.clone()),
                    "save" => return p.go(Page::Read),
                    "sort" => {
                        draft.order = match draft.order {
                            Order::Source => Order::Label,
                            Order::Priority => Order::Source,
                            Order::Label => Order::Priority,
                        };
                        return;
                    }
                    "filter" => {
                        draft.filtered = !draft.filtered;
                        return;
                    }
                    "bars" => {
                        draft.hide_bars = !draft.hide_bars;
                        return;
                    }
                    key if key.starts_with("copy/") => {
                        if let Some(active) = &item.active
                            && let Some(source) = self.home.views.iter().find(|c| {
                                c.pinned
                                    && c.fits(&active.document.layout)
                                    && key == format!("copy/{}/{}", c.revision, c.subject.key())
                            })
                        {
                            source.copy_layout(draft);
                            p.selected = "save".into();
                            p.replace_digits = true;
                        }
                        return;
                    }
                    "reset" => {
                        if let Some(active) = &item.active {
                            *draft = Preferences {
                                kept: draft.kept.clone(),
                                ..active.document.preferences()
                            };
                            p.replace_digits = true;
                        }
                        return;
                    }
                    _ => {
                        let Some(value) = &mut draft.above else {
                            return;
                        };
                        match key {
                            "limit" => p.replace_digits = true,
                            "less" => *value = value.saturating_sub(1),
                            "more" => *value = value.saturating_add(1).min(MAX_VALUE),
                            "erase" => {
                                *value /= 10;
                                p.replace_digits = false;
                            }
                            _ => {
                                let Some(digit) = key
                                    .strip_prefix("digit/")
                                    .and_then(|v| v.parse::<u32>().ok())
                                else {
                                    return;
                                };
                                if p.replace_digits {
                                    *value = 0;
                                }
                                p.replace_digits = false;
                                if *value <= MAX_VALUE / 10 {
                                    *value = *value * 10 + digit;
                                }
                            }
                        }
                        p.selected = "limit".into();
                        return;
                    }
                }
            }
        };
        self.ask_view(Some(edit));
    }
}
#[cfg(test)]
pub(super) mod tests;
