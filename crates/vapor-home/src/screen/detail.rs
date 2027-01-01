// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] A pinned session has its own text cursor. Nothing typed
//! here reaches the launcher, even if the row disappears while editing.

use super::*;
use crate::cursor::{Field, Typed};
use crate::dictation::{self, Dictation, End};
use crate::tiles;
use crate::voice::{State, Voice};
use vapor_proto::home::{Client, Place, Refusal, Session, SessionInput, SessionSection};
use vapor_proto::session_input::{self, Availability, InputKey, Phase, SendInput, Timing};

#[cfg(feature = "desktop")]
mod desktop;
#[cfg(feature = "desktop")]
pub(super) use desktop::{Conversation, Message};

mod draw;
mod finished;

#[derive(Default)]
pub(super) struct Replies {
    reader: Option<Reader>,
    drafts: HashMap<String, Draft>,
    pub(super) voice: Dictation,
}

#[derive(Default)]
struct Draft {
    field: Field,
    note: String,
    pending: Option<Pending>,
}

const SUBMITTED: &str = "✓ Submitted";

struct Pending {
    key: InputKey,
    timing: Timing,
    progress: Progress,
    last_reply: u64,
}

// A claim removes the queued text before the terminal sees it. During that
// interval the same request reads as outcome_unknown, even on a healthy link.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Progress {
    Sending,
    Queued,
    CheckingQueue { since: u64 },
    Confirming { since: u64 },
    Unconfirmed,
}

impl Pending {
    fn status(&self) -> &'static str {
        match self.progress {
            Progress::Sending => "Sending",
            Progress::Queued if self.timing == Timing::Queue => "Queued for the next turn",
            Progress::Queued => "Waiting for the session",
            Progress::CheckingQueue { .. } => "Checking queue",
            Progress::Confirming { .. } => "Confirming submission",
            Progress::Unconfirmed => "Unconfirmed. Check Rex.",
        }
    }

    fn can_cancel(&self) -> bool {
        matches!(
            self.progress,
            Progress::Queued | Progress::CheckingQueue { .. }
        )
    }

    fn checking(&self, ms: u64, missing: bool) -> Progress {
        // Keep Cancel through a lost read. A fresh queue receipt ends that
        // wait. A claim starts a separate window for echo, Enter, and reporting.
        let queue = missing && self.can_cancel();
        let since = match self.progress {
            Progress::Unconfirmed => return Progress::Unconfirmed,
            Progress::CheckingQueue { since } if queue => since,
            Progress::Confirming { since } => since,
            _ => ms,
        };
        if ms.saturating_sub(since) >= 75_000 {
            Progress::Unconfirmed
        } else if queue {
            Progress::CheckingQueue { since }
        } else {
            Progress::Confirming { since }
        }
    }

    fn next_check(&self, ms: u64) -> Option<u64> {
        match self.progress {
            Progress::Unconfirmed => None,
            Progress::Queued if self.timing == Timing::Queue => Some(ms + 2_000),
            Progress::CheckingQueue { .. } => Some(ms + 2_000),
            Progress::Confirming { since } if ms.saturating_sub(since) >= 3_000 => Some(ms + 2_000),
            _ => Some(ms + 500),
        }
    }
}

#[derive(Default)]
struct Reader {
    id: String,
    from_feed: bool,
    from_request: Option<(String, String)>,
    /// Sequence of the preview that preceded this selection.
    preview: Option<u64>,
    finished: Option<finished::Finished>,
    page: Page,
    offset: usize,
    height: usize,
    lines: usize,
    offer: Option<Box<Availability>>,
    changed: Option<Since>,
    query: Option<u64>,
    checked: bool,
    next: Option<u64>,
    cache: draw::Cache,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Latest,
    History,
    Activity,
}

impl Reader {
    fn read_only(&self) -> bool {
        self.from_request.is_some() || self.finished.is_some()
    }

    /// [queue.changed] A session can have several prompts at once.
    fn request<'a>(&self, home: &'a Home) -> Option<&'a Need> {
        let session = home.session(&self.id)?;
        match &self.from_request {
            Some(version) => home
                .needs
                .iter()
                .find(|n| n.session.as_ref() == Some(&session.id) && queue::is(n, version)),
            None => tiles::need(session, home),
        }
    }

    fn select(&mut self, page: Page) {
        self.page = page;
        self.offset = 0;
    }

    fn scroll(&mut self, by: isize) {
        self.offset = self
            .offset
            .saturating_add_signed(by)
            .min(self.lines.saturating_sub(self.height));
    }

    fn timing(&self, session: &Session) -> Option<Timing> {
        if self.read_only() || session.finished() {
            return None;
        }
        let offer = self.offer.as_ref()?;
        match session.state {
            SessionState::Working if !offer.idle => Some(Timing::Queue),
            SessionState::Done if offer.idle => Some(Timing::Reply),
            _ => None,
        }
    }

    fn steer(&self, session: &Session) -> bool {
        self.timing(session) == Some(Timing::Queue)
            && self
                .offer
                .as_ref()
                .is_some_and(|offer| offer.steer_turn.is_some())
    }
}

impl Replies {
    pub(super) fn read_only(&self) -> bool {
        self.reader.as_ref().is_some_and(Reader::read_only)
    }

    pub(super) fn open(&self) -> bool {
        self.reader.is_some()
    }

    pub(super) fn protected_sessions(&self) -> Vec<String> {
        let mut ids: Vec<_> = self
            .drafts
            .iter()
            .filter(|(_, draft)| !draft.field.is_empty() || draft.pending.is_some())
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort_unstable();
        ids
    }

    pub(super) fn editing(&self) -> bool {
        self.reader
            .as_ref()
            .is_some_and(|r| !r.read_only() && !self.drafts[&r.id].field.is_empty())
    }

    pub(super) fn wake_at(&self) -> Option<u64> {
        self.reader.as_ref().filter(|r| r.finished.is_none())?.next
    }

    /// The open reply. On its way to the session, it can only be read, and a session that ended
    /// or a request takes none.
    pub(super) fn field(&mut self) -> Option<&mut Field> {
        let reader = self.reader.as_ref().filter(|r| !r.read_only())?;
        let draft = self.drafts.get_mut(&reader.id)?;
        draft.pending.is_none().then_some(&mut draft.field)
    }

    pub(super) fn shown(&mut self, ms: u64) {
        if let Some(since) = self.reader.as_mut().and_then(|r| r.changed.as_mut()) {
            since.show(ms);
        }
    }

    pub(super) fn restored(&mut self) {
        if let Some(reader) = &mut self.reader {
            reader.changed = Some(Since::Pending);
        }
    }

    pub(super) fn disconnected(&mut self) {
        if let Some(reader) = &mut self.reader {
            reader.offer = None;
            reader.cache = draw::Cache::default();
            reader.query = None;
            reader.checked = false;
            reader.next = Some(0);
        }
    }

    pub(super) fn note(&mut self, id: &str, words: String) {
        if let Some(draft) = self.drafts.get_mut(id) {
            draft.note = words;
        }
    }

    pub(super) fn paste(&mut self, text: &str, whole: bool) -> bool {
        let Some(reader) = &self.reader else {
            return false;
        };
        if reader.read_only() {
            return true;
        }
        let draft = self.drafts.get_mut(&reader.id).unwrap();
        if draft.pending.is_some() {
            return true;
        }
        draft.note.clear();
        if !self.voice.paste(text, whole) {
            self.voice.stop(&mut draft.field);
            if !draft.field.paste(text) {
                draft.note = "Paste too long. Shorten it and try again.".into();
            }
        }
        true
    }

    pub(super) fn hush(&mut self) -> bool {
        let Some(reader) = &self.reader else {
            return false;
        };
        self.voice
            .hush(&mut self.drafts.get_mut(&reader.id).unwrap().field)
    }

    pub(super) fn hear(&mut self) {
        let Some(reader) = &mut self.reader else {
            return;
        };
        let draft = self.drafts.get_mut(&reader.id).unwrap();
        let Some(end) = self.voice.hear(&mut draft.field) else {
            return;
        };
        reader.changed = Some(Since::Pending);
        match end {
            End::Failed(words) => draft.note = words,
            End::Over => draft.note = "Review your reply before sending.".into(),
            End::Full(later) | End::Send(later) => {
                dictation::write(&mut draft.field, later);
                draft.note = "Review your reply before sending.".into();
            }
        }
    }

    // A late answer belongs to the original request, never the current row.
    pub(super) fn receive(&mut self, number: u64, action: SessionInput, reply: HomeReply, ms: u64) {
        let active = self.reader.as_mut().filter(|r| r.query == Some(number));
        if let Some(reader) = active {
            reader.query = None;
            reader.next = Some(ms + 2_000);
            if let SessionInput::Read { session } = &action {
                reader.checked = true;
                let next = match reply {
                    HomeReply::Input { offer }
                        if offer.target.subject.task_id == *session && *session == reader.id =>
                    {
                        Some(offer)
                    }
                    _ => None,
                };
                if reader.offer != next {
                    if reader.offer.is_some()
                        && next.is_some()
                        && let Some(draft) = self.drafts.get_mut(session)
                        && !draft.field.is_empty()
                    {
                        draft.note = "Turn changed. Review your reply.".into();
                    }
                    reader.changed = Some(Since::Pending);
                    reader.offer = next;
                }
                return;
            }
        }
        let (session, request_id) = match &action {
            SessionInput::Read { .. } => return,
            SessionInput::Send { input } => (&input.target.subject.task_id, &input.request_id),
            SessionInput::Check { key, .. } => (&key.subject.task_id, &key.request_id),
        };
        let Some(draft) = self.drafts.get_mut(session) else {
            return;
        };
        let Some(pending) = draft
            .pending
            .as_mut()
            .filter(|p| p.key.request_id == *request_id)
        else {
            return;
        };
        // Reopening the reader can start a status read before the original
        // response arrives. An older observation must not restore Cancel.
        let (phase, missing) = match reply {
            HomeReply::Delivery { receipt } if receipt.request_id == *request_id => {
                (receipt.phase, false)
            }
            HomeReply::Refused {
                why: Refusal::Changed,
                ..
            } if matches!(action, SessionInput::Send { .. }) => (Phase::Refused, false),
            _ => (Phase::OutcomeUnknown, true),
        };
        if number < pending.last_reply && matches!(phase, Phase::Queued | Phase::OutcomeUnknown) {
            return;
        }
        pending.last_reply = number;
        match phase {
            Phase::Queued if pending.timing != Timing::Steer => pending.progress = Progress::Queued,
            Phase::Queued | Phase::OutcomeUnknown => {
                pending.progress = pending.checking(ms, missing)
            }
            Phase::Submitted => {
                draft.field.take();
                draft.pending = None;
                draft.note = SUBMITTED.into();
            }
            Phase::Refused | Phase::Expired | Phase::Cancelled => {
                draft.pending = None;
                draft.note = match phase {
                    Phase::Cancelled => "Cancelled. Draft kept.",
                    Phase::Expired => "Expired. Draft kept.",
                    _ => "Not sent. Check the session.",
                }
                .into();
            }
        }
        if let Some(reader) = self
            .reader
            .as_mut()
            .filter(|r| r.id == *session && r.query.is_none())
        {
            reader.offer = None;
            reader.next = draft
                .pending
                .as_ref()
                .map_or(Some(ms + 500), |p| p.next_check(ms));
        }
    }
}

impl Screen {
    pub(crate) fn reading_session(&self) -> Option<&str> {
        self.replies.reader.as_ref().map(|r| r.id.as_str())
    }

    pub(crate) fn reply_voice(&mut self, voice: Voice, motion: bool) {
        self.replies.voice = Dictation::new(voice, motion);
    }

    pub(crate) fn read_session(&mut self, id: String) {
        self.read_from(id, None);
    }

    pub(super) fn read_from(&mut self, id: String, from_request: Option<(String, String)>) {
        if self.is_busy() || self.paste_notice.is_some() || self.home.session(&id).is_none() {
            return;
        }
        self.idle.cancel();
        // The tap has already been resolved against the painted row. Its
        // transcript can arrive while the guards on new controls stay active.
        self.still_until = self.ms;
        self.move_to(Which::Sessions);
        // A previous preview can share the full answer's sequence number.
        // A fresh Look will return the complete message for this selection.
        if self.home.session(&id).is_some_and(Session::finished)
            && self.look.sent.as_ref().and_then(InView::selected) != Some(id.as_str())
        {
            self.home.recent.retain(|r| r.session != id);
        }
        self.replies.drafts.entry(id.clone()).or_default();
        let selected = self.look.sent.as_ref().and_then(InView::selected);
        let preview = self
            .home
            .recent(&id)
            .filter(|_| selected != Some(id.as_str()))
            .map(|r| r.seq);
        self.replies.reader = Some(Reader {
            id,
            from_feed: self.side.feed.showing(),
            from_request,
            preview,
            next: Some(0),
            ..Reader::default()
        });
        self.pin_finished();
        self.pointer = None;
        self.stale = true;
        self.poll_detail();
    }

    fn leave_detail(&mut self) {
        self.let_go();
        let Some(reader) = self.replies.reader.take() else {
            return;
        };
        // A reply can finish while another session is open. Retire its
        // confirmation only when leaving the session that owns it.
        let draft = &self.replies.drafts[&reader.id];
        if draft.field.is_empty()
            && draft.pending.is_none()
            && (reader.from_request.is_none() || draft.note.is_empty())
        {
            self.replies.drafts.remove(&reader.id);
        }
        if reader.from_request.is_some() {
            if let Some(id) = reader.request(&self.home).map(|need| need.id.clone()) {
                self.focus_request(&id);
            } else {
                // The replacement can occupy the old button's cells in
                // the main column while the reader covers the preview.
                self.move_to(Which::Prompt);
                self.unread = Some(Since::Pending);
            }
        } else if reader.from_feed {
            self.move_to(Which::Prompt);
        }
        self.keep_focus();
        self.prompt_returned = Some(Since::Pending);
        self.by_daemon = true;
        self.stale = true;
    }

    fn input_request(&mut self, action: SessionInput) {
        self.ask(Which::Sessions, HomeRequest::Input { action });
        let reader = self.replies.reader.as_mut().unwrap();
        reader.query = Some(self.asked_so_far);
        reader.next = None;
    }

    pub(crate) fn reply_due(&self) -> Option<u64> {
        self.replies.wake_at()
    }

    pub(super) fn poll_detail(&mut self) {
        if self.replies.wake_at().is_none_or(|due| due > self.ms) {
            return;
        }
        let reader = self.replies.reader.as_mut().unwrap();
        reader.next = Some(self.ms + GLANCE);
        if self.away.is_some() || self.missed || self.elsewhere {
            return;
        }
        let draft = self.replies.drafts.get_mut(&reader.id).unwrap();
        if let Some(pending) = &draft.pending {
            let key = pending.key.clone();
            self.input_request(SessionInput::Check { key, cancel: false });
        } else if reader.from_request.is_some() {
            // [queue.changed] Keep checking a prior delivery, but never
            // ask for a new reply target while reading a request.
            reader.next = None;
        } else if self.home.session(&reader.id).is_some_and(can_receive) {
            let session = reader.id.clone();
            self.input_request(SessionInput::Read { session });
        } else {
            reader.offer = None;
        }
    }

    fn archiving(&self) -> bool {
        self.asked.values().any(|a| {
            matches!(&a.request, HomeRequest::ArchivePane { session, .. }
                if Some(session.as_str()) == self.reading_session())
        })
    }

    // [sessions.open] A draft stays with its live session, even when its reply box is offline.
    fn archive_revision(&self) -> Option<u64> {
        let reader = self.replies.reader.as_ref()?;
        let session = self.home.session(&reader.id)?;
        let seen = session.archive_revision?;
        let draft = &self.replies.drafts[&reader.id];
        (!reader.read_only()
            && session.section() == SessionSection::Idle
            && session.turn_end.is_none()
            && matches!(session.place, Place::Rex { .. })
            && session.mission.is_none()
            && tiles::need(session, &self.home).is_none()
            && reader.offer.as_ref().is_some_and(|offer| offer.idle)
            && draft.field.is_empty()
            && draft.pending.is_none()
            && !self.replies.voice.is_open()
            && self.paste_notice.is_none()
            && self.away.is_none()
            && !self.missed
            && !self.archiving())
        .then_some(seen)
    }

    fn archive_detail(&mut self, seen: u64, arrived: u64) {
        // The shortcut has the same wait as a tap, including after a change of pane.
        let key = format!("archive/{seen}");
        if !self.held.is_empty()
            || self.pressed_again(arrived)
            || !self
                .frame
                .rows
                .iter()
                .enumerate()
                .any(|(i, row)| row.key == key && self.targets.settled(i, arrived))
        {
            return;
        }
        self.pressed = Some(arrived);
        let session = self.reading_session().unwrap().to_owned();
        self.ask(Which::Sessions, HomeRequest::ArchivePane { session, seen });
    }

    pub(super) fn archive_reply(&mut self, id: &str, seen: u64, reply: HomeReply) {
        (self.by_daemon, self.stale) = (true, true);
        if self.reading_session() != Some(id) {
            if let HomeReply::Refused { say, .. } = reply {
                self.say(say, Some(Since::Pending));
            }
            return;
        }
        match reply {
            HomeReply::Done => {
                // The feed can remove the session before the reply arrives.
                if !self.replies.editing()
                    && !self.replies.voice.is_open()
                    && self
                        .home
                        .session(id)
                        .is_none_or(|s| s.archive_revision == Some(seen))
                {
                    self.leave_detail();
                }
            }
            HomeReply::Refused { say, .. } => self.replies.note(id, say),
            _ => self
                .replies
                .note(id, "Check Rex to see if the pane closed.".into()),
        }
    }

    fn submit_reply(&mut self, steer: bool, arrived: u64) {
        let reader = self.replies.reader.as_ref().unwrap();
        if self.away.is_some()
            || self.missed
            || !self.held.is_empty()
            || self.paste_notice.is_some()
            || self.replies.voice.is_open()
            || self.archiving()
            || reader.changed.is_some_and(|since| !since.held(arrived))
            || self.pressed_again(arrived)
        {
            return;
        }
        let Some(session) = self.home.session(&reader.id).filter(|s| can_receive(s)) else {
            return;
        };
        let Some(offer) = &reader.offer else { return };
        let timing = if steer {
            if !reader.steer(session) {
                return;
            }
            Timing::Steer
        } else if let Some(timing) = reader.timing(session) {
            timing
        } else {
            return;
        };
        let draft = self.replies.drafts.get_mut(&reader.id).unwrap();
        if draft.pending.is_some() {
            return;
        }
        let text = draft.field.text().trim();
        if text.is_empty() {
            return;
        }
        if !session_input::valid_text(text) {
            draft.note = correction(text).into();
            return;
        }
        let input = Box::new(SendInput {
            target: offer.target.clone(),
            request_id: prompt::new_key(),
            prompt_revision: offer.prompt_revision,
            timing,
            steer_turn: if steer {
                offer.steer_turn.clone()
            } else {
                None
            },
            text: text.to_owned(),
        });
        draft.pending = Some(Pending {
            key: InputKey {
                subject: input.target.subject.clone(),
                request_id: input.request_id.clone(),
            },
            timing,
            progress: Progress::Sending,
            last_reply: 0,
        });
        draft.note.clear();
        self.pressed = Some(arrived);
        self.input_request(SessionInput::Send { input });
    }

    fn check_reply(&mut self, cancel: bool) {
        let reader = self.replies.reader.as_ref().unwrap();
        if reader.query.is_some() || self.away.is_some() || self.missed {
            return;
        }
        let Some(pending) = &self.replies.drafts[&reader.id].pending else {
            return;
        };
        if cancel && !pending.can_cancel() {
            return;
        }
        self.input_request(SessionInput::Check {
            key: pending.key.clone(),
            cancel,
        });
    }

    pub(super) fn detail_key(&mut self, key: Key, arrived: u64) {
        if self.replies.finished() {
            return self.finished_key(key, arrived);
        }
        let plain = key == Key::plain(key.code);
        let speaking = self.replies.voice.is_open();
        self.replies.hear();
        // The last words arrived with this key. Show them before accepting a send.
        if speaking && !self.replies.voice.is_open() && (key.code == Code::Enter || key.ctrl) {
            return;
        }
        // Ctrl+A keeps its editing meaning when the reply box contains text.
        if key.code == Code::Char('a')
            && key.ctrl
            && !key.alt
            && !key.shift
            && let Some(seen) = self.archive_revision()
        {
            self.archive_detail(seen, arrived);
            return;
        }
        let archiving = self.archiving();
        let cx = self.reply_cx();
        let reader = self.replies.reader.as_mut().unwrap();
        let draft = self.replies.drafts.get_mut(&reader.id).unwrap();
        let voice = &mut self.replies.voice;
        if key == Key::plain(Code::Enter)
            && voice.is_open()
            && voice.now().is_none_or(|n| n.state != State::Asking)
        {
            // A spoken reply always gets an editable review before delivery.
            voice.stop(&mut draft.field);
            return;
        }
        let reading = reader.from_request.is_some();
        if !reading && !archiving && draft.pending.is_none() && voice.key(key, &mut draft.field) {
            return;
        }
        let page = reader.height.saturating_sub(1).max(1) as isize;
        match key.code {
            Code::Esc if !voice.is_open() => self.leave_detail(),
            Code::Char('r') if key.ctrl && !voice.is_open() && !archiving => {
                let session = reader.id.clone();
                if self.home.session(&session).is_some_and(|s| {
                    matches!(s.place, Place::Rex { .. }) && s.state != SessionState::Closed
                }) {
                    self.ask(
                        Which::Sessions,
                        HomeRequest::Open {
                            session,
                            from: None,
                            need: None,
                        },
                    );
                }
            }
            Code::Char('g') if key.ctrl && !voice.is_open() => {
                if let Some(tap) = reader.request(&self.home).map(queue::item) {
                    self.leave_detail();
                    self.pressed = Some(arrived);
                    if !reading {
                        self.done(Which::Sessions, Did::And(Then::Tap(Which::Queue, tap)));
                    }
                }
            }
            Code::Tab => reader.select(match (reader.page, key.shift) {
                (Page::Latest, false) | (Page::Activity, true) => Page::History,
                (Page::History, false) | (Page::Latest, true) => Page::Activity,
                _ => Page::Latest,
            }),
            Code::PageUp => reader.scroll(-page),
            Code::PageDown => reader.scroll(page),
            Code::Up | Code::Down
                if reading || draft.field.is_empty() || draft.pending.is_some() =>
            {
                reader.scroll(if key.code == Code::Up { -1 } else { 1 })
            }
            Code::Home if reading => reader.scroll(isize::MIN),
            Code::End if reading => reader.scroll(isize::MAX),
            _ if reading => {}
            Code::Char('s') if key.ctrl => self.submit_reply(true, arrived),
            // Before that, the field cuts what is selected.
            Code::Char('x') if key.ctrl && draft.pending.is_some() => self.check_reply(true),
            // A missing receipt must never turn a repeated Enter into a retry.
            Code::Char('n')
                if key.ctrl
                    && reader.query.is_none()
                    && draft
                        .pending
                        .as_ref()
                        .is_some_and(|p| p.progress == Progress::Unconfirmed) =>
            {
                draft.pending = None;
                draft.field = Field::default();
                draft.note.clear();
                reader.next = Some(0);
            }
            Code::Char('l') if key.ctrl => self.check_reply(false),
            Code::Enter if plain => self.submit_reply(false, arrived),
            _ => {
                if draft.pending.is_none() && draft.field.key(key, &cx) == Typed::Changed {
                    draft.note.clear();
                }
            }
        }
    }

    pub(super) fn detail_input(&mut self, input: &Input, arrived: u64) -> bool {
        match *input {
            Input::Paste(_) | Input::PasteEnd | Input::PasteStopped(_)
                if self.replies.read_only() =>
            {
                return true;
            }
            Input::Key(key) => {
                if self.paste_notice.is_some() && (key.code == Code::Enter || key.ctrl) {
                    return true;
                }
                self.detail_key(key, arrived);
            }
            Input::Point { .. } => {}
            Input::Wheel { by, col, .. } => {
                if self.columns.side.is_some() && self.columns.region(col) != Region::Side {
                    return false;
                }
                self.replies.reader.as_mut().unwrap().scroll(by.into());
            }
            Input::Tap { col, row } => {
                if self.shown_at.is_none_or(|ms| ms > arrived)
                    && !self.is_as_seen((col, row), arrived)
                {
                    return true;
                }
                if self.columns.side.is_some() && self.columns.region(col) != Region::Side {
                    if self.paste_notice.is_some() || self.replies.voice.is_open() {
                        return true;
                    }
                    if let Some(hit) = targets::hit(&self.frame, col, row) {
                        if !self.targets.settled(hit.row, arrived)
                            || hit.tap.0.strip_prefix("open ") == self.reading_session()
                        {
                            return true;
                        }
                    } else if self.columns.region(col) != Region::Main {
                        return true;
                    }
                    self.leave_detail();
                    return false;
                }
                let Some(hit) = targets::hit(&self.frame, col, row) else {
                    if self.replies.read_only() {
                        return true;
                    }
                    let margin = self.columns.conversation();
                    let in_main = col >= margin.from && col < margin.end() && row < self.rows;
                    if in_main && self.paste_notice.is_none() && !self.replies.voice.is_open() {
                        let cx = self.reply_cx();
                        let reader = self.replies.reader.as_ref().unwrap();
                        let draft = self.replies.drafts.get_mut(&reader.id).unwrap();
                        if draft.pending.is_none() {
                            let non_empty = |r: &Row| !r.spots.is_empty() || r.tap.is_some();
                            let on_composer = self
                                .frame
                                .at(col, row)
                                .map(|i| &self.frame.rows[i])
                                .is_none_or(|r| {
                                    !non_empty(r) || matches!(r.key.as_str(), "reply" | "buttons")
                                });
                            if on_composer {
                                draft.field.tap_beside(&cx);
                                self.selection.beside();
                            }
                        }
                    }
                    return true;
                };
                if !self.targets.settled(hit.row, arrived) {
                    return true;
                }
                if self.paste_notice.is_some() {
                    if hit.tap.0 == "back" || hit.tap.0 == "review-paste" {
                        self.paste_notice = None;
                    }
                    return true;
                }
                if !self.replies.finished() && self.selection_tap(&hit.tap.0, arrived) {
                    return true;
                }
                let cx = self.reply_cx();
                let reader = self.replies.reader.as_mut().unwrap();
                let ctrl = |letter| Key {
                    ctrl: true,
                    ..Key::plain(Code::Char(letter))
                };
                let key = match hit.tap.0.as_str() {
                    "back" => Key::plain(Code::Esc),
                    "rex" => ctrl('r'),
                    "archive" => ctrl('a'),
                    "previous" => Key::plain(Code::PageUp),
                    "next" => Key::plain(Code::PageDown),
                    _ if reader.finished.is_some() => return true,
                    "speak" => Key::plain(Code::F2),
                    "send" => Key::plain(Code::Enter),
                    "steer" => ctrl('s'),
                    tap if tap.starts_with("review ") => {
                        let Some(need) = reader.request(&self.home) else {
                            return true;
                        };
                        if tap != format!("review {}", queue::key(need))
                            || self.away.is_some()
                            || self.missed
                        {
                            return true;
                        }
                        ctrl('g')
                    }
                    "check" => ctrl('l'),
                    "cancel" => ctrl('x'),
                    "new" => ctrl('n'),
                    tab @ ("latest" | "history" | "activity") => {
                        reader.select(match tab {
                            "history" => Page::History,
                            "activity" => Page::Activity,
                            _ => Page::Latest,
                        });
                        return true;
                    }
                    _ => {
                        if !reader.read_only()
                            && !self.replies.voice.is_open()
                            && self.replies.drafts[&reader.id].pending.is_none()
                        {
                            self.replies
                                .drafts
                                .get_mut(&reader.id)
                                .unwrap()
                                .field
                                .tap(&hit.tap, hit.cell, &cx);
                        }
                        return true;
                    }
                };
                self.detail_key(key, arrived);
            }
            _ => return false,
        }
        true
    }
}

fn can_receive(session: &Session) -> bool {
    matches!(session.state, SessionState::Working | SessionState::Done)
        && !session.finished()
        && session.client != Client::OpenCode
        && !session.cut_off
}

fn correction(text: &str) -> &'static str {
    if text.len() > vapor_proto::selection_effects::MAX_TYPED {
        "Use at most 500 bytes or open Rex."
    } else if text.contains('@') || text.starts_with(['/', '!', '#']) || text.starts_with("Vapor:")
    {
        "Use Rex for commands or @ names."
    } else {
        "Use one line of text or open Rex."
    }
}
