// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] Only open the source after the person asks. A cancelled request,
//! a lost connection or a response for a previous view must never mark anything read.

use super::*;
use crate::sessions::replies::Inbox;
use vapor_proto::home::replies::Action;

impl Screen {
    pub(super) fn inbox_frame(&mut self) -> Frame {
        let mut frame = Frame::empty(self.cols);
        let inbox = self.inbox.as_mut().expect("Replies is open");
        inbox.room = 0;
        if self.rows == 0 || self.cols < 4 {
            return frame;
        }
        let m = Margins::of(self.cols);
        let m = if self.cols > m.width + 4 {
            Margins::around((self.cols - m.width - 4) / 2, m.width)
        } else {
            m
        };
        let mut place = |y, line| frame.foot(Region::Main, m, y, (Which::Sessions, line));
        let requests = self
            .home
            .needs
            .iter()
            .filter(|n| !n.waiting_for_info() && !queue::completed(n))
            .count();
        place(0, inbox.heading(m.width, requests));
        if self.rows < 2 {
            return frame;
        }
        let mut start = 1;
        if self.rows >= 4 {
            let session = inbox
                .detail
                .as_ref()
                .is_some_and(|i| self.home.session(&i.key.session).is_some());
            place(start, inbox.controls(m.width, session));
            start += 1;
        }
        let last = self.rows - 1;
        let mut end = last;
        if let Some((tone, words)) = inbox.status()
            && last > start
            && (last - start > 1 || inbox.stopped || inbox.current().is_none())
        {
            end -= 1;
            let mut status = fit::line(vec![Token::title(tone, words, 1)], vec![], m.width);
            status.key = "inbox.status".into();
            place(end, status);
        }
        let room = usize::from(end.saturating_sub(start));
        let lines = inbox.lines(m.width, room, self.now, self.utc_offset);
        for (y, line) in (start..end).zip(lines) {
            place(y, line);
        }
        place(last, inbox.footer(m.width));
        frame
    }

    /// This runs after the terminal accepted a frame, including after a resize.
    pub(super) fn inbox_shown(&mut self, ms: u64) {
        let Some(inbox) = &mut self.inbox else { return };
        if self.elsewhere || self.stale || inbox.stopped || self.cols < 8 || inbox.room == 0 {
            inbox.shown = None;
            return;
        }
        inbox.shown.get_or_insert(ms);
        if !self
            .frame
            .rows
            .iter()
            .any(|r| r.key == "content" && !r.spots.is_empty())
        {
            return;
        }
        if inbox.pending.is_none()
            && std::mem::take(&mut inbox.mark_on_show)
            && let Some(item) = inbox.detail.as_deref().filter(|i| !i.read)
        {
            let action = Action::Mark {
                key: item.key.clone(),
                revision: item.revision,
                read: true,
            };
            self.ask_inbox(action);
        }
    }

    pub(super) fn disconnect_inbox(&mut self) {
        if let Some(inbox) = &mut self.inbox {
            let stopped = inbox.stopped || self.links.as_ref().is_some_and(|links| links.stopped);
            *inbox = Inbox::default();
            inbox.stopped = stopped;
            inbox.note = Some("Connection changed. Press R to refresh.".into());
            self.links = None;
            self.reset_link_targets();
        }
    }

    fn ask_inbox(&mut self, action: Action) {
        let Some(inbox) = &mut self.inbox else { return };
        if self.away.is_some() || self.missed || !self.known {
            inbox.note = Some("Offline. Press R after reconnecting.".into());
            return;
        }
        inbox.note = None;
        if matches!(action, Action::List { .. }) {
            inbox.changed = false;
        }
        self.ask(
            Which::Sessions,
            HomeRequest::Replies {
                action: action.clone(),
            },
        );
        if let Some(inbox) = &mut self.inbox {
            inbox.pending = Some((self.asked_so_far, action));
        }
    }

    pub(super) fn receive_inbox(&mut self, number: u64, action: Action, reply: HomeReply) {
        let Some(inbox) = self
            .inbox
            .as_mut()
            .filter(|i| i.pending.as_ref().is_some_and(|(id, _)| *id == number))
        else {
            return;
        };
        inbox.pending = None;
        inbox.shown = None;
        (self.by_daemon, self.stale) = (true, true);
        match (action, reply) {
            (Action::List { after }, HomeReply::Replies { page }) => {
                inbox.replace(after, *page);
                self.reset_link_targets();
            }
            (Action::Open { key }, HomeReply::Reply { item }) if item.key == key => {
                if inbox.current().is_none_or(|current| current.key != key) {
                    return;
                }
                inbox.mark(&key, item.revision, item.read);
                inbox.mark_on_show = !item.read;
                inbox.detail = Some(item);
                inbox.top = 0;
                self.reset_link_targets();
            }
            (Action::Mark { key, .. }, HomeReply::Marked { revision, read }) => {
                inbox.mark(&key, revision, read);
            }
            (_, HomeReply::Refused { say, .. }) => inbox.note = Some(say),
            _ => inbox.note = Some("Reply unavailable. Refresh the list.".into()),
        }
    }

    fn close_inbox(&mut self, arrived: u64) {
        self.inbox = None;
        self.reset_link_targets();
        self.pressed = Some(arrived);
        self.prompt_returned = Some(Since::Pending);
    }

    pub(super) fn inbox_input(&mut self, input: &Input, arrived: u64) -> bool {
        if let Some(inbox) = &mut self.inbox {
            match input {
                Input::PasteStopped(_) | Input::Paste(_) | Input::PasteEnd => {
                    inbox.stopped = matches!(input, Input::PasteStopped(_));
                    inbox.shown = None;
                    return true;
                }
                _ if inbox.stopped => {
                    if *input == Input::Key(Key::plain(Code::Esc)) {
                        inbox.stopped = false;
                    }
                    return true;
                }
                _ => {}
            }
        }
        let showing = self.inbox.is_some();
        let command = match input {
            Input::Tap { col, row } if showing => {
                let (frame, targets) = self.seen(arrived);
                let Some(hit) = targets::hit(frame, *col, *row) else {
                    return true;
                };
                if !targets.settled(hit.row, arrived) || !self.is_as_seen((*col, *row), arrived) {
                    return true;
                }
                hit.tap.0
            }
            Input::Key(key) if *key == Key::plain(Code::F6) => "replies".into(),
            _ if !showing => return false,
            Input::Key(key) if !key.ctrl && !key.alt => match key.code {
                Code::Esc => "inbox.back",
                Code::Up => "up",
                Code::Down => "down",
                Code::Home => "home",
                Code::End => "end",
                Code::PageUp => "inbox.prev",
                Code::PageDown => "inbox.next",
                Code::Left => "inbox.newer",
                Code::Right => "inbox.older",
                Code::Enter => "inbox.open",
                Code::Char('m' | 'M') => "inbox.mark",
                Code::Char('u' | 'U') => "inbox.unread",
                Code::Char('r' | 'R') => "inbox.refresh",
                Code::Char('s' | 'S') => "inbox.session",
                _ => return true,
            }
            .into(),
            Input::Wheel { by, .. } => {
                if let Some(inbox) = self.inbox.as_mut() {
                    inbox.select(isize::from(*by));
                }
                return true;
            }
            _ => return true,
        };
        if !showing {
            return self.open_inbox();
        }
        self.inbox_command(&command, arrived);
        true
    }

    pub(super) fn open_inbox(&mut self) -> bool {
        if self.is_busy()
            || self.replies.open()
            || self.help.is_some()
            || self.starting()
            || self.paste_notice.is_some()
            || self.quitting
            || self.focus == Which::Queue && self.parts[Which::Queue as usize].open()
        {
            return false;
        }
        self.idle.cancel();
        self.inbox = Some(Inbox::default());
        self.reset_link_targets();
        self.ask_inbox(Action::List { after: None });
        true
    }

    fn inbox_command(&mut self, command: &str, arrived: u64) {
        let Some(inbox) = &mut self.inbox else { return };
        let detail = inbox.detail.is_some();
        if command == "replies" || command == "inbox.back" && !detail {
            self.close_inbox(arrived);
            return;
        }
        if command == "inbox.back" {
            inbox.back();
            self.reset_link_targets();
            return;
        }
        if command == "inbox.needs" {
            if let Some(id) = self
                .home
                .needs
                .iter()
                .find(|n| !queue::completed(n) && !n.waiting_for_info())
                .map(|n| n.id.clone())
            {
                self.close_inbox(arrived);
                self.focus_request(&id);
            }
            return;
        }
        let page = if detail { inbox.room } else { inbox.page_size }.max(1) as isize;
        let action = match command {
            "home" => return inbox.select(isize::MIN),
            "end" => return inbox.select(isize::MAX),
            "up" => return inbox.select(-1),
            "down" => return inbox.select(1),
            "inbox.prev" => return inbox.select(-page),
            "inbox.next" => return inbox.select(page),
            "inbox.session" if detail => {
                if let Some(item) = inbox.current()
                    && self.home.session(&item.key.session).is_some()
                {
                    let id = item.key.session.clone();
                    self.close_inbox(arrived);
                    self.read_session(id);
                }
                return;
            }
            _ if inbox.pending.is_some() => return,
            "inbox.unread" if !detail => {
                inbox.unread = !inbox.unread;
                inbox.shown = None;
                inbox.select(0);
                return;
            }
            "inbox.refresh" if !detail => Action::List { after: None },
            "inbox.older" if !detail && inbox.page.next.is_some() => Action::List {
                after: inbox.page.next.clone(),
            },
            "inbox.newer" if !detail && !inbox.trail.is_empty() => Action::List {
                after: inbox.trail.iter().rev().nth(1).cloned(),
            },
            _ if !inbox.shown.is_some_and(|ms| Since::Shown(ms).held(arrived)) => return,
            // [sessions.open] A tap on a reply already passed the hold
            // and hit the same key and action in both frames. Repainting
            // the refresh hint cannot invalidate that click. Keys and
            // toolbar actions depend on which reply was selected.
            _ if !command.starts_with("inbox.row/")
                && self.shown_at.is_none_or(|ms| ms > arrived) =>
            {
                return;
            }
            // A short screen can have only one card. A key aimed at the
            // old card must never open or acknowledge its replacement.
            "inbox.mark" | "inbox.open"
                if !detail && {
                    let row = format!("inbox.row/{}", inbox.selected);
                    !self.frame.rows.iter().enumerate().any(|(i, r)| {
                        r.tap.as_ref().is_some_and(|t| t.0 == row)
                            && self.targets.settled(i, arrived)
                    })
                } =>
            {
                return;
            }
            "inbox.mark" => {
                let Some(item) = inbox.current() else { return };
                Action::Mark {
                    key: item.key.clone(),
                    revision: item.revision,
                    read: !item.read,
                }
            }
            cmd if !detail && (cmd == "inbox.open" || cmd.starts_with("inbox.row/")) => {
                if let Some(index) = cmd
                    .strip_prefix("inbox.row/")
                    .and_then(|i| i.parse::<usize>().ok())
                {
                    inbox.selected = index;
                }
                let Some(item) = inbox.current() else { return };
                Action::Open {
                    key: item.key.clone(),
                }
            }
            _ => return,
        };
        self.ask_inbox(action);
    }
}
