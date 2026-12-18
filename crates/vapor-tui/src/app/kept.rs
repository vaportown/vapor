// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keep a live session in place or submit a new prompt to one kept Mission.
//! Neither path writes to a wrapper or uses a scheduled Mission's ledger.

mod view;
use super::{SessionSource, TuiAction, TuiState};
use crate::{
    document::{Document, source_text},
    forum_panel::safe,
    pointer::WidgetId,
    scroll::{self, ListOffset},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use crossterm::event::{KeyCode as Key, KeyModifiers as Mods};
use std::{
    cell::{Cell, RefCell},
    sync::Arc,
};
use vapor_app_core::InputMode;
use vapor_proto::{TaskState, missions::local::*, session_approval::Subject};

#[derive(Clone, Eq, PartialEq)]
pub enum Request {
    List { host: String, after: Option<String> },
    Keep(Keep),
    Prompt(String, Prompt),
}
impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Kept Mission request")
    }
}
pub enum Response {
    Page(KeptPage),
    Kept(Kept),
    Queued(Queued),
    Changed,
    Denied,
    Busy,
    Unavailable,
    Unknown,
}

// Only minted actor IDs may form a URL segment. Neither root nor a v1
// Mission ID can be addressed by the person's prompt.
fn actor(id: &str) -> bool {
    id.strip_prefix("m_").is_some_and(|s| {
        s.len() == 26
            && s.bytes()
                .all(|b| b"0123456789abcdefghjkmnpqrstvwxyz".contains(&b))
    })
}
fn label(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.len() <= max && s.chars().all(safe)
}
fn prompt_error(s: &str) -> Option<&'static str> {
    if s.trim().is_empty() || s.len() > MAX_PROMPT_BYTES {
        Some("Enter up to 8,192 bytes for a kept Mission.")
    } else if crate::compose::has_attachments(s) {
        Some("Remove attachments before sending to a Mission.")
    } else if crate::voice::parse_command(s).is_some()
        || s.chars().any(|c| !safe(c) && !matches!(c, '\n' | '\t'))
    {
        Some("Use plain text for the Mission prompt.")
    } else {
        None
    }
}
fn nonce() -> Option<String> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0; 16];
    SystemRandom::new().fill(&mut bytes).ok()?;
    // Keep all 128 random bits on one line at 30 columns. A pasted receipt
    // lookup must not start with a dash or contain a path separator.
    Some(format!("tui_{}", URL_SAFE_NO_PAD.encode(bytes)))
}
fn request_id(value: &str) -> bool {
    value
        .strip_prefix("tui_")
        .is_some_and(|s| s.len() == 22 && URL_SAFE_NO_PAD.decode(s).is_ok())
}

impl Request {
    pub fn valid_for(&self, host: &str) -> bool {
        label(host, 256)
            && match self {
                Self::List { host: owner, after } => {
                    owner == host && after.as_deref().is_none_or(actor)
                }
                Self::Keep(k) => {
                    request_id(&k.request_id) && k.subject.valid() && k.subject.host_id == host
                }
                Self::Prompt(id, p) => {
                    actor(id)
                        && request_id(&p.request_id)
                        && p.host_id == host
                        && p.expected_revision > 0
                        && prompt_error(&p.prompt).is_none()
                }
            }
    }
}

pub fn valid_page(p: &KeptPage, host: &str, after: Option<&str>) -> bool {
    if p.host_id != host
        || p.missions.len() > PAGE_SIZE
        || p.next
            .as_ref()
            .is_some_and(|id| p.missions.last().is_none_or(|m| m.id != *id))
    {
        return false;
    }
    let mut previous = after.unwrap_or_default();
    for m in &p.missions {
        if !actor(&m.id)
            || m.id.as_str() <= previous
            || m.revision == 0
            || m.title.len() > 480
            || m.project.as_ref().is_some_and(|s| s.len() > 1024)
            || !label(&m.status, 64)
            || m.can_prompt && m.status != "active"
            || m.subject
                .as_ref()
                .is_some_and(|s| !s.valid() || s.host_id != host)
        {
            return false;
        }
        previous = &m.id;
    }
    true
}

#[derive(Clone, Eq, PartialEq)]
enum Origin {
    Session(Box<Selection>),
    Draft(u64),
}

#[derive(Clone, Eq, PartialEq)]
struct Selection {
    source: SessionSource,
    pid: u32,
    subject: Subject,
}

#[derive(Clone, Default)]
pub(crate) struct State {
    host: Option<String>,
    shown: RefCell<Option<Origin>>,
    pub(crate) review: Option<Box<Review>>,
    // Keep the exact request when the connection drops, including after Esc.
    unresolved_keep: Option<Box<Review>>,
    unresolved_send: Option<Box<Review>>,
    // If authority disappears, drop the host's details but keep the draft
    // from being dispatched as an ordinary session until the person edits it.
    withdrawn_revision: Option<u64>,
    saved: Option<Subject>,
}
impl State {
    pub(super) fn owner(&self) -> Option<&str> {
        self.host.as_deref()
    }
}
impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Kept Missions")
    }
}

#[derive(Clone)]
enum Step {
    Loading(Arc<Request>),
    Choose,
    Review(Request),
    Sending(Arc<Request>, bool),
    Unknown(Request),
    Blocked(&'static str),
    Refused(&'static str),
    Saved(String),
    Queued(Queued),
}

#[derive(Clone)]
pub(crate) struct Review {
    origin: Origin,
    host: String,
    step: Step,
    title: String,
    prompt: String,
    source: Document,
    rows: RefCell<(u16, Vec<usize>)>,
    pages: Vec<String>,
    options: KeptPage,
    selection: usize,
    visible: Cell<usize>,
    scroll: ListOffset,
}

impl TuiState {
    /// The local adapter only publishes this after checking the person's
    /// endpoint, the on-disk host identity and the advertised feature.
    pub fn kept_host(&mut self, host: Option<&str>) {
        let host = host.filter(|h| self.allow_session_input && label(h, 256));
        if self.kept.host.as_deref() != host {
            self.replace_kept_page(None);
            if self.kept.review.is_some() {
                self.returning_to_prompt.set(true);
            }
            let revision = self.composer.revision;
            let uncertain = self
                .kept
                .review
                .iter()
                .chain(&self.kept.unresolved_send)
                .any(|r| {
                    matches!(r.origin, Origin::Draft(_))
                        && matches!(r.step, Step::Sending(..) | Step::Unknown(_))
                        && self.submitted_prompt(revision, &r.prompt)
                });
            self.kept = State {
                host: host.map(str::to_owned),
                withdrawn_revision: (uncertain || self.kept.withdrawn_revision == Some(revision))
                    .then_some(revision),
                ..State::default()
            };
            self.frame.borrow_mut().clear();
        }
    }
    fn kept_origin(&self) -> Option<Origin> {
        let host = self.kept.host.as_deref()?;
        if !self.manual_missions
            || !self.allow_session_input
            || self.replying()
            || self.panel_focused()
            || self.workflows.is_some()
            || self.apps.is_some()
            || self.chapters.is_some()
            || self.guide.is_some()
        {
            return None;
        }
        if self.editor == InputMode::Composer
            && !self.draft.trim().is_empty()
            && !self.voice.recording()
            && !self.sending()
            && !self.needs_dispatch_review()
            && !self.withdrawn_prompt()
        {
            return Some(Origin::Draft(self.composer.revision));
        }
        if self.kept.review.is_none()
            && !self.detail_open
            && self.sessions.viewport != vapor_proto::ViewportClass::Regular
        {
            return None;
        }
        let subject = self.selected_subject()?;
        let row = self.selected_task()?;
        let pid = row.pid.filter(|pid| *pid != 0)?;
        if subject.host_id != host
            || self.kept.saved.as_ref() == Some(&subject)
            || row.facets.contains_key("vapor.mission")
            || !matches!(
                row.state,
                TaskState::Working | TaskState::Waiting | TaskState::Idle
            )
        {
            return None;
        }
        Some(Origin::Session(Box::new(Selection {
            source: SessionSource::capture(row),
            pid,
            subject,
        })))
    }
    pub(crate) fn reset_kept_key(&self) {
        self.kept.shown.take();
    }

    pub(crate) fn show_kept_key(&self) -> bool {
        let origin = self.kept_origin();
        let show = origin.is_some();
        self.kept.shown.replace(origin);
        show
    }
    pub(crate) fn withdrawn_prompt(&self) -> bool {
        self.editor == InputMode::Composer
            && self.kept.withdrawn_revision == Some(self.composer.revision)
    }
    pub(crate) fn unresolved_prompt(&self) -> bool {
        self.withdrawn_prompt()
            || self
                .kept
                .unresolved_send
                .as_ref()
                .is_some_and(|r| r.prompt == self.draft)
    }
    // spec[impl mission.keep.no-copy] spec[impl list.create-target]
    pub(super) fn open_kept(&mut self) -> Option<TuiAction> {
        let origin = self.kept_origin()?;
        if self.kept.shown.take().as_ref() != Some(&origin)
            || self.frame.borrow().keyboard.is_none()
        {
            return None;
        }
        self.frame.borrow_mut().clear();
        let resume = match &origin {
            Origin::Draft(_) if self.unresolved_prompt() => self.kept.unresolved_send.take(),
            Origin::Session(_)
                if self
                    .kept
                    .unresolved_keep
                    .as_ref()
                    .is_some_and(|r| r.origin == origin) =>
            {
                self.kept.unresolved_keep.take()
            }
            _ => None,
        };
        if let Some(mut review) = resume {
            review.origin = origin;
            self.kept.review = Some(review);
            return None;
        }
        let host = self.kept.host.clone()?;
        let mut title = String::new();
        let mut prompt = String::new();
        let mut source = Document::default();
        let step = match &origin {
            Origin::Session(binding) => {
                title = crate::forum_panel::clean(&self.selected_task()?.title, false);
                if let Some(request_id) = nonce() {
                    Step::Review(Request::Keep(Keep {
                        request_id,
                        subject: binding.subject.clone(),
                    }))
                } else {
                    Step::Blocked("Could not prepare a request. Try again.")
                }
            }
            Origin::Draft(_) => {
                if let Some(reason) = prompt_error(&self.draft) {
                    Step::Blocked(reason)
                } else {
                    prompt.clone_from(&self.draft);
                    source.push(&source_text(&prompt), Default::default());
                    Step::Loading(Arc::new(Request::List {
                        host: host.clone(),
                        after: None,
                    }))
                }
            }
        };
        let action = if let Step::Loading(req) = &step {
            Some(TuiAction::Kept(req.clone()))
        } else {
            None
        };
        self.kept.review = Some(Box::new(Review {
            origin,
            options: KeptPage {
                host_id: host.clone(),
                missions: vec![],
                next: None,
            },
            host,
            step,
            title,
            prompt,
            source,
            rows: RefCell::default(),
            pages: vec![],
            selection: 0,
            visible: Cell::default(),
            scroll: ListOffset::default(),
        }));
        action
    }
    pub(super) fn kept_key(&mut self, key: Key, mods: Mods) -> Option<TuiAction> {
        let r = self.kept.review.as_ref()?;
        if key == Key::Esc && mods.is_empty() && !matches!(r.step, Step::Sending(..)) {
            let old = self.kept.review.take()?;
            if matches!(old.step, Step::Unknown(_)) {
                match old.origin {
                    Origin::Session(_) => self.kept.unresolved_keep = Some(old),
                    Origin::Draft(_) => self.kept.unresolved_send = Some(old),
                }
            }
            self.returning_to_prompt.set(true);
            self.frame.borrow_mut().clear();
            return None;
        }
        // A successful write retires the original selection or draft. Its
        // receipt still needs to scroll on short terminals.
        if mods.is_empty()
            && !matches!(r.step, Step::Choose)
            && let Some(next) = scroll::position(key, r.scroll.get(), usize::MAX, r.visible.get())
        {
            r.scroll.set(next);
            return None;
        }
        if !r.current(self) {
            return None;
        }
        let painted = self.frame.borrow().contains(&WidgetId::MissionKey(key));
        let r = self.kept.review.as_mut()?;
        if key == Key::Char('s') && mods == Mods::CONTROL && painted {
            let (req, retry) = match &r.step {
                Step::Unknown(req) => (req, true),
                Step::Review(req) => (req, false),
                _ => return None,
            };
            if !req.valid_for(&r.host) {
                return None;
            }
            let req = Arc::new(req.clone());
            r.step = Step::Sending(req.clone(), retry);
            self.frame.borrow_mut().clear();
            return Some(TuiAction::Kept(req));
        }
        if !mods.is_empty() {
            return None;
        }
        if matches!(r.step, Step::Choose) {
            if let Some(next) = scroll::position(
                key,
                r.selection,
                r.options.missions.len().saturating_sub(1),
                r.visible.get(),
            ) {
                r.selection = next;
                self.frame.borrow_mut().clear();
                return None;
            }
            if key == Key::Enter && painted {
                let selected = r.selection;
                self.choose_kept(selected);
                return None;
            }
        }
        if painted
            && matches!(key, Key::Char('r' | '[' | ']'))
            && matches!(r.step, Step::Choose | Step::Refused(_))
            && matches!(r.origin, Origin::Draft(_))
        {
            match key {
                Key::Char('[') => {
                    r.pages.pop()?;
                }
                Key::Char(']') => r.pages.push(r.options.next.clone()?),
                _ => r.pages.clear(),
            }
            r.selection = 0;
            r.scroll.set(0);
            let request = Arc::new(Request::List {
                host: r.host.clone(),
                after: r.pages.last().cloned(),
            });
            r.step = Step::Loading(request.clone());
            self.frame.borrow_mut().clear();
            return Some(TuiAction::Kept(request));
        }
        None
    }
    // spec[impl mission.domain.prompt-into]
    pub(crate) fn choose_kept(&mut self, index: usize) {
        let Some(r) = self
            .kept
            .review
            .as_ref()
            .filter(|r| matches!(r.step, Step::Choose) && r.current(self))
        else {
            return;
        };
        let Some(m) = r.options.missions.get(index).filter(|m| m.can_prompt) else {
            return;
        };
        let step = if let Some(request_id) = nonce() {
            Step::Review(Request::Prompt(
                m.id.clone(),
                Prompt {
                    request_id,
                    host_id: r.host.clone(),
                    expected_revision: m.revision,
                    prompt: r.prompt.clone(),
                },
            ))
        } else {
            Step::Blocked("Could not prepare a request. Try again.")
        };
        if let Some(r) = self.kept.review.as_mut() {
            r.selection = index;
            r.step = step;
            r.scroll.set(0);
        }
        self.frame.borrow_mut().clear();
    }

    pub fn finish_kept(&mut self, sent: &Arc<Request>, answer: Response) {
        let Some(r) = self.kept.review.as_deref_mut() else {
            return;
        };
        let retry = match &r.step {
            Step::Sending(p, retry) if Arc::ptr_eq(p, sent) => *retry,
            Step::Loading(p) if Arc::ptr_eq(p, sent) => false,
            _ => return,
        };
        self.frame.borrow_mut().clear();
        r.scroll.set(0);
        let mut clear = false;
        r.step = match (&**sent, answer) {
            (Request::Keep(req), Response::Kept(k))
                if k.kept
                    && actor(&k.mission)
                    && k.request_id == req.request_id
                    && k.subject == req.subject =>
            {
                self.kept.saved = Some(k.subject);
                Step::Saved(k.mission)
            }
            (Request::Prompt(id, req), Response::Queued(q))
                if q.mission == *id
                    && q.request_id == req.request_id
                    && q.entry == format!("req/{}", req.request_id)
                    && q.state == "queued" =>
            {
                clear = matches!(r.origin,Origin::Draft(revision) if revision==self.composer.revision)
                    && self.editor == InputMode::Composer
                    && self.draft == req.prompt;
                Step::Queued(q)
            }
            (Request::List { host, after }, Response::Page(mut p))
                if valid_page(&p, host, after.as_deref()) =>
            {
                for m in &mut p.missions {
                    m.title = crate::forum_panel::clean(&m.title, false);
                    if m.title.trim().is_empty() {
                        m.title = "Untitled Mission".into();
                    }
                    m.project = m
                        .project
                        .take()
                        .map(|s| crate::forum_panel::clean(&s, false))
                        .filter(|s| !s.trim().is_empty());
                }
                r.options = p;
                Step::Choose
            }
            (_, Response::Denied) if !retry => {
                Step::Refused("Use the local person's client to continue.")
            }
            (Request::List { .. }, _) => Step::Refused("Could not read kept Missions."),
            (_, Response::Changed) if !retry => Step::Refused("Mission or session changed."),
            (_, Response::Busy) if !retry => Step::Refused("The Mission is busy. Try again later."),
            (_, Response::Unavailable) if !retry => {
                Step::Refused("Mission unavailable on this host.")
            }
            _ => Step::Unknown((**sent).clone()),
        };
        if clear {
            self.voice_sent();
            self.discard_prompt();
        }
    }
}

impl Review {
    fn current(&self, state: &TuiState) -> bool {
        state.kept_origin().as_ref() == Some(&self.origin)
            && (matches!(self.origin, Origin::Session(_)) || state.draft == self.prompt)
    }
}
