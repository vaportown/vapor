// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Session and mission reading tabs. Save a transcript only on an explicit
//! confirmation. No note contents or private URLs belong in shared tab titles.

mod article;
mod chip;
mod microphone;
mod notes;
mod review;
mod view;
pub(super) use view::tail;

use super::{App, Control, Kind, Shared, Subject, TuiState};
use crate::{app::original::Reading, document::Document, forum_panel::clean};
use crossterm::event::{KeyCode as Key, KeyModifiers as Mods};
use ratatui::style::Style;
use serde_json::{Value, json};
use std::{cell::RefCell, sync::Arc};

const MAX_TEXT: usize = 1024 * 1024;
const NOTE_LIMIT: usize = 100;
const LINK_LIMIT: usize = 25;

#[derive(Clone, PartialEq, Eq)]
pub struct Query {
    subject: Subject,
    action: Action,
}

// Requests and editors contain private text. Never include it in debug output.
impl std::fmt::Debug for Query {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Query").finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq)]
enum Action {
    List(App, Filter),
    RefreshLinks(Filter),
    Library(usize),
    Open(App, String, usize),
    FindAddress(String),
    ReadAddress { id: String, url: String },
    Choices,
    // spec[ref library.capture.prompt-links+2]
    // None reads the host's current setting. A write carries exactly the
    // setting shown before the person chose its opposite.
    Saving(Option<Saving>),
    SaveLink(String, bool),
    Review(review::Command),
    EditArticle(Arc<article::Change>),
    CheckArticle(Arc<article::Change>),
    SaveNote(Arc<Note>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Saving {
    replies_only: bool,
    enabled: bool,
    revision: u64,
}

#[derive(Clone, PartialEq, Eq, Default)]
struct Filter {
    q: String,
    meaning: bool,
    format: Option<&'static str>,
    kept: Option<bool>,
    offset: usize,
}

#[derive(Clone, PartialEq, Eq, Default)]
struct Note {
    personal: bool,
    id: String,
    title: String,
    transcript: String,
    started_at: Option<u64>,
    duration_secs: Option<u64>,
}

impl Query {
    // spec[impl library.reader.search]
    pub fn post(&self) -> Option<(&'static str, Vec<u8>)> {
        let s = &self.subject;
        let (path, body) = match &self.action {
            Action::Library(offset) => (
                "/v1/notes/library",
                json!({"host_id":s.host_id,"offset":offset}),
            ),
            Action::List(App::Notes, f) => {
                ("/v1/notes/list", json!({"subject":s,"offset":f.offset}))
            }
            Action::List(App::Links, f) | Action::RefreshLinks(f) => (
                if f.q.is_empty() {
                    "/v1/links/list"
                } else {
                    "/v1/links/search"
                },
                json!({"subject":s,"semantic":f.meaning && !f.q.is_empty(),"filter":{"q":f.q,"format":f.format,"kept":f.kept,"offset":f.offset,"limit":LINK_LIMIT}}),
            ),
            Action::FindAddress(url) => (
                "/v1/links/search",
                json!({"subject":s,"semantic":false,"filter":{"limit":100,"q":url.chars().take(512).collect::<String>()}}),
            ),
            Action::ReadAddress { id, .. } => ("/v1/links/read", json!({"subject":s,"id":id})),
            Action::Open(App::Notes, id, _) => ("/v1/notes/read", json!({"subject":s,"id":id})),
            Action::Open(App::Links, id, _) => ("/v1/links/read", json!({"subject":s,"id":id})),
            Action::Choices => ("/v1/links/choices", json!({"subject":s})),
            Action::Saving(None) => (
                "/v1/links/status",
                json!({"host_id":s.host_id,"scope":"writing"}),
            ),
            Action::Saving(Some(before)) => (
                if before.enabled {
                    "/v1/links/off"
                } else {
                    "/v1/links/on"
                },
                json!({"host_id":s.host_id,"revision":before.revision,"scope":"writing"}),
            ),
            Action::SaveLink(url, true) => (
                "/v1/links/save",
                json!({"subject":s,"url":url,"private":true}),
            ),
            Action::SaveLink(url, false) => ("/v1/links/save", json!({"subject":s,"url":url})),
            Action::Review(change) => change.post(s)?,
            Action::EditArticle(change) => change.post(s, false),
            Action::CheckArticle(change) => change.post(s, true),
            Action::SaveNote(note) if note.personal => (
                "/v1/notes/save",
                json!({"subject":s,"id":note.id,"title":note.title,"source":"terminal","body":note.transcript}),
            ),
            Action::SaveNote(note) => (
                "/v1/notes/save",
                json!({"subject":s,"id":note.id,"title":note.title,"source":"terminal","started_at":note.started_at,"duration_secs":note.duration_secs,"transcript":note.transcript}),
            ),
            _ => return None,
        };
        let bytes = serde_json::to_vec(&body).ok()?;
        let limit = if matches!(self.action, Action::SaveNote(_)) {
            vapor_proto::panel::NOTE_SAVE_BYTES
        } else {
            2 * MAX_TEXT
        };
        (bytes.len() <= limit).then_some((path, bytes))
    }

    pub fn answer(&self, bytes: &[u8]) -> Option<Answer> {
        if bytes.len() > 3 * MAX_TEXT {
            return None;
        }
        let value: Value = serde_json::from_slice(bytes).ok()?;
        self.decode(&value)
            .map(|data| Answer(data, value["mode"] == "semantic"))
    }

    fn note(&self, row: &Value) -> Option<(Row, notes::Info)> {
        let origin = if matches!(self.action, Action::Library(_)) {
            let source: Subject = serde_json::from_value(row["subject"].clone()).ok()?;
            if !source.valid()
                || source.kind != Kind::Session
                || source.host_id != self.subject.host_id
                || row.get("transcript").is_some()
            {
                return None;
            }
            Some(source)
        } else {
            if row["subject"] != json!(self.subject) {
                return None;
            }
            None
        };
        let title = row["title"].as_str()?;
        if title.is_empty() || title.trim() != title || title.chars().take(129).count() > 128 {
            return None;
        }
        let info = notes::Info::read(row)?;
        Some((
            Row {
                private: false,
                origin,
                id: id(row)?,
                title: clean(title, false),
                info: info.summary(),
                page: 0,
            },
            info,
        ))
    }

    fn decode(&self, v: &Value) -> Option<Data> {
        let (app, asked, page) = match &self.action {
            Action::Saving(previous) => {
                let enabled = v["enabled"].as_bool()?;
                let replies_only = match (enabled, v["scope"].as_str()?) {
                    (true, "replies") if previous.is_none() => true,
                    (true, "writing") | (false, "off") => false,
                    _ => return None,
                };
                let revision = v["revision"].as_u64()?;
                if v["host_id"] != self.subject.host_id
                    || enabled && revision == 0
                    || previous.is_some_and(|p| {
                        p.enabled == enabled || p.revision.checked_add(1) != Some(revision)
                    })
                {
                    return None;
                }
                return Some(Data::Saving(Saving {
                    enabled,
                    revision,
                    replies_only,
                }));
            }
            Action::Choices => {
                let private_urls = v
                    .get("private_urls")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten();
                let rows = v["urls"]
                    .as_array()?
                    .iter()
                    .map(|s| (s, false))
                    .chain(private_urls.map(|s| (s, true)))
                    .map(|(s, private)| {
                        let url = s.as_str()?;
                        if !(url.starts_with("https://") || url.starts_with("http://"))
                            || url.len() > 8192
                            || clean(url, false) != url
                        {
                            return None;
                        }
                        Some(Row {
                            origin: None,
                            id: url.into(),
                            private,
                            title: url.into(),
                            info: if private {
                                "Only you".into()
                            } else {
                                String::new()
                            },
                            page: 0,
                        })
                    })
                    .collect::<Option<_>>()?;
                return Some(Data::Rows(rows));
            }
            Action::List(App::Notes, _) | Action::Library(_) => {
                let notes = v["notes"].as_array()?;
                if notes.len() > NOTE_LIMIT {
                    return None;
                }
                return Some(Data::Rows(
                    notes
                        .iter()
                        .map(|n| self.note(n).map(|(row, _)| row))
                        .collect::<Option<_>>()?,
                ));
            }
            Action::List(App::Links, _) | Action::RefreshLinks(_) => {
                let rows = v["hits"]
                    .as_array()?
                    .iter()
                    .take(LINK_LIMIT)
                    .map(|hit| {
                        let item = &hit["item"];
                        let page = hit["page"]
                            .as_u64()
                            .unwrap_or(1)
                            .saturating_sub(1)
                            .min(1023) as usize;
                        let fmt = if item["format"] == "pdf" {
                            format!("PDF p{}", page + 1)
                        } else {
                            "Article".into()
                        };
                        let title = marked_title(item)?;
                        let excerpt = hit["excerpt"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .or_else(|| item["url"].as_str())?;
                        Some(Row {
                            origin: None,
                            private: false,
                            id: id(item)?,
                            title: format!("{fmt} · {title}"),
                            info: clean(excerpt, false),
                            page,
                        })
                    })
                    .collect::<Option<_>>()?;
                return Some(Data::Rows(rows));
            }
            Action::FindAddress(url) => return chip::match_address(v, url),
            Action::ReadAddress { id, url } if v["url"] == *url => (App::Links, Some(id), 0),
            Action::Open(app, asked, page) => (*app, Some(asked), *page),
            Action::EditArticle(change) | Action::CheckArticle(change) => {
                match change.answer(v, matches!(self.action, Action::CheckArticle(_)))? {
                    Ok(page) => (App::Links, None, page),
                    Err(retry) => return Some(Data::Retry(retry)),
                }
            }
            Action::Review(change) => match change.answer(v)? {
                review::Reply::Original(page) => return Some(Data::Page(page)),
                review::Reply::Removed => return Some(Data::Removed),
                review::Reply::Kept => (App::Links, None, 0),
            },
            Action::SaveNote(note) => {
                if v["title"] != note.title
                    || v["transcript"] != note.transcript
                    || v["source"] != "terminal"
                    || (v["personal"] == true) != note.personal
                    || v["started_at"] != json!(note.started_at)
                    || v["duration_secs"] != json!(note.duration_secs)
                    || v["created_at"]
                        .as_u64()
                        .is_none_or(|at| at >= 253_402_300_800)
                {
                    return None;
                }
                (App::Notes, Some(&note.id), 0)
            }
            Action::SaveLink(..) => {
                if v["kept"] != true {
                    return None;
                }
                (App::Links, None, 0)
            }
            _ => return None,
        };
        let id = id(v)?;
        if asked.is_some_and(|a| a != &id) {
            return None;
        }
        if app == App::Links && v["kept"] == false {
            return review::Review::start(v, page).map(Data::Page);
        }
        let mut title = marked_title(v)?;
        let (doc, pages, note) = if app == App::Notes {
            let (row, info) = self.note(v)?;
            title = row.title;
            let text = v["transcript"].as_str()?;
            if text.len() > MAX_TEXT || text.trim().is_empty() {
                return None;
            }
            let mut doc = Document::default();
            doc.push(&clean(text, true), Style::default());
            (doc, 1, Some(info.details(&title, &self.subject, row.info)))
        } else {
            let text = v["markdown"].as_str()?;
            if text.len() > MAX_TEXT {
                return None;
            }
            let pages = if v["format"] == "pdf" {
                text.split('\u{c}').collect::<Vec<_>>()
            } else {
                vec![text]
            };
            if pages.len() > 1024 {
                return None;
            }
            let body = pages.get(page)?;
            let url = clean(v["url"].as_str()?, false);
            let summary = clean(v["summary"].as_str()?, true);
            let intro = if !summary.is_empty() && page == 0 {
                format!("{}\n\n", labeled_summary(&summary))
            } else {
                String::new()
            };
            let body = if body.trim().is_empty() {
                "Text unavailable for this page."
            } else {
                body
            };
            (
                Document::read(&format!("{intro}{}\n\n{url}", clean(body, true))),
                pages.len(),
                None,
            )
        };
        Some(Data::Page(Page {
            id,
            title,
            doc: Arc::new(doc),
            page,
            pages,
            note,
            review: None,
            source: if app == App::Links {
                article::Source::read(v, page, pages)
            } else {
                None
            },
        }))
    }
}

fn labeled_summary(text: &str) -> String {
    if crate::session_detail::generated(text) {
        format!("✦ {text}")
    } else {
        text.to_owned()
    }
}

fn marked_title(row: &Value) -> Option<String> {
    let label = if row["proposal_for"].is_string() {
        "Suggested edit · "
    } else if row["kept"] == false {
        "Unsaved · "
    } else {
        ""
    };
    Some(format!("{label}{}", clean(row["title"].as_str()?, false)))
}
fn id(row: &Value) -> Option<String> {
    let id = row["id"].as_str()?;
    (!id.is_empty()
        && id.len() <= 256
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b)))
    .then(|| id.into())
}

pub struct Answer(Data, bool);
enum Data {
    Address(String, String),
    Rows(Vec<Row>),
    Page(Page),
    Retry(article::Retry),
    Removed,
    Saving(Saving),
}

#[derive(Clone)]
struct Row {
    private: bool,
    origin: Option<Subject>,
    id: String,
    title: String,
    info: String,
    page: usize,
}

#[derive(Clone)]
struct Page {
    id: String,
    title: String,
    doc: Arc<Document>,
    page: usize,
    pages: usize,
    note: Option<Box<notes::Details>>,
    review: Option<Box<review::Review>>,
    source: Option<article::Source>,
}

// The panel belongs to the current session even while the person is reading
// another session's saved note. Only a note read may use that source.
#[derive(Clone, Default)]
enum NotesScope {
    #[default]
    Session,
    Library,
    Recovered(Subject),
}

// A full batch may be the last one. Hold just that batch, without active
// row controls, until the matching continuation returns. Never carry it
// across a retry, a change of ordering, or a new request.
#[derive(Clone, Default)]
enum Tail {
    #[default]
    Unknown,
    Checking(Vec<Row>),
    End,
}

#[derive(Clone, Default)]
pub(super) struct Reader {
    scope: NotesScope,
    mic: microphone::Microphone,
    // Order actually used by the last Links page, even if a request for
    // meaning fell back to text. Opening a detail must not change it.
    semantic: bool,
    refresh_links: bool,
    filter: Filter,
    rows: Vec<Row>,
    tail: Tail,
    selected: usize,
    list: super::PanelList,
    choices: bool,
    page: Option<Page>,
    return_end: bool,
    scroll: RefCell<Reading>,
    preview: view::DraftView,
    editing: Option<Edit>,
    busy: bool,
    retry: Option<Action>,
    notice: Option<&'static str>,
}
impl std::fmt::Debug for Reader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reader").finish_non_exhaustive()
    }
}

#[derive(Clone)]
enum Edit {
    Article(Box<article::Draft>),
    Search(String),
    Meeting {
        note: Arc<Note>,
        body: bool,
        frozen: bool,
    },
    Discard {
        draft: Box<Edit>,
        token: Arc<()>,
    },
    Confirm {
        url: String,
        private: bool,
        token: Arc<()>,
    },
    Saving {
        before: Saving,
        token: Arc<()>,
    },
}

fn fresh_id() -> Option<String> {
    let mut bytes = [0; 16];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes).ok()?;
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    let hex = format!("{:032x}", u128::from_be_bytes(bytes));
    Some(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

impl Reader {
    fn ordered_links(&self) -> Filter {
        // A search by meaning can fall back to text. Preserve the order
        // that produced this page, even if the model is available again.
        Filter {
            meaning: self.semantic,
            ..self.filter.clone()
        }
    }

    fn more(&self, app: App) -> bool {
        !self.choices
            && matches!(self.tail, Tail::Unknown)
            && self.rows.len()
                == if app == App::Notes {
                    NOTE_LIMIT
                } else {
                    LINK_LIMIT
                }
    }

    fn all_notes(&self) -> bool {
        !matches!(self.scope, NotesScope::Session)
    }

    // spec[impl writing.meeting.recovery]
    fn query(&self, owner: &Subject, action: Action) -> super::Request {
        let subject = match (&self.scope, &action) {
            (NotesScope::Recovered(source), Action::Open(App::Notes, ..)) => source,
            _ => owner,
        };
        super::Request::Reader(Query {
            subject: subject.clone(),
            action,
        })
    }
}

impl Shared {
    fn fetch(&mut self, action: Action) {
        let Some(owner) = self.owner.as_ref() else {
            return;
        };
        if self.changing_tabs() {
            return;
        }
        if matches!(
            action,
            Action::SaveNote(_)
                | Action::SaveLink(..)
                | Action::Review(_)
                | Action::Saving(_)
                | Action::EditArticle(_)
                | Action::CheckArticle(_)
        ) && self.reader.busy
        {
            return;
        }
        self.pending = None;
        self.error = None;
        self.reader.refresh_links = false;
        self.reader.busy = true;
        self.reader.retry = None;
        self.reader.notice = None;
        self.reader.tail = Tail::Unknown;
        self.reader.rows.clear();
        self.reader.page = None;
        self.reader.choices = matches!(action, Action::Choices);
        match action {
            Action::Library(_) => self.reader.scope = NotesScope::Library,
            Action::List(App::Notes, _) => self.reader.scope = NotesScope::Session,
            _ => {}
        }
        self.next = Some(self.reader.query(&owner.subject, action));
    }

    fn list(&mut self, app: App) {
        if app == App::Notes && self.reader.all_notes() {
            self.fetch(Action::Library(self.reader.filter.offset));
        } else {
            let filter = if app == App::Links && self.reader.filter.offset > 0 {
                self.reader.ordered_links()
            } else {
                self.reader.filter.clone()
            };
            self.fetch(Action::List(app, filter))
        }
    }

    // spec[impl app.notes.open]
    pub(super) fn read_tab(&mut self, app: App, target: Option<String>) {
        if app == App::Notes
            && self
                .owner
                .as_ref()
                .is_none_or(|o| o.subject.kind != Kind::Session)
        {
            self.reader.notice = Some("Open a session for meeting notes");
            return;
        }
        if let Some(id) = target {
            self.fetch(Action::Open(app, id, 0))
        } else {
            self.list(app)
        }
    }

    pub(super) fn refresh_reading(&mut self) {
        if self.reader.busy || self.reader.editing() || self.next.is_some() || self.picker.is_some()
        {
            return;
        }
        let Some(app @ (App::Notes | App::Links)) = self.active().map(|tab| tab.app) else {
            return;
        };
        let Some(owner) = &self.owner else { return };
        let Some(open) = self.reader.page.as_ref() else {
            return;
        };
        self.next = Some(self.reader.query(
            &owner.subject,
            Action::Open(app, open.id.clone(), open.page),
        ));
    }

    fn links_visible(&self) -> bool {
        !self.collapsed
            && self.picker.is_none()
            && !self.changing_tabs()
            && self.active().is_some_and(|tab| tab.app == App::Links)
            && !self.reader.choices
            && self.reader.page.is_none()
            && self.reader.notice.is_none()
            && !self.reader.editing()
    }

    // Coalesce behind any list or tab read already in flight. A new user
    // action or tab switch supersedes this refresh without cancelling a write.
    pub(super) fn take_link_refresh(&mut self) -> Option<super::Request> {
        if !std::mem::take(&mut self.reader.refresh_links)
            || self.reader.busy
            || !self.links_visible()
        {
            return None;
        }
        Some(self.reader.query(
            &self.owner.as_ref()?.subject,
            Action::RefreshLinks(self.reader.ordered_links()),
        ))
    }

    pub(super) fn receive_reading(&mut self, q: &Query, answer: Option<Answer>) {
        if let Action::RefreshLinks(filter) = &q.action {
            // Keep the list interactive. Resolve the current selection by
            // identity at completion, even if the person moved in the meantime.
            let Some(Answer(Data::Rows(rows), semantic)) = answer else {
                return;
            };
            if !self.links_visible() || self.reader.busy || self.reader.ordered_links() != *filter {
                return;
            }
            let r = &mut self.reader;
            r.list.visible.set(0);
            r.tail = Tail::Unknown;
            let current = r.rows.get(r.selected);
            let index = current.and_then(|item| rows.iter().position(|row| row.id == item.id));
            if semantic != r.semantic || (current.is_some() && index.is_none()) {
                // A deleted item or a page boundary can leave a different
                // article under Enter. Require an explicit reload instead.
                r.rows.clear();
                r.selected = 0;
                r.retry = Some(Action::List(App::Links, filter.clone()));
                r.notice = Some("Links changed · r refresh");
                return;
            }
            r.selected = index.unwrap_or_default();
            r.rows = rows;
            return;
        }
        let r = &mut self.reader;
        r.busy = false;
        let tail = std::mem::take(&mut r.tail);
        if let (Action::List(App::Links, filter), Some(Answer(Data::Rows(_), semantic))) =
            (&q.action, &answer)
        {
            if filter.offset > 0 && *semantic != filter.meaning {
                // An offset in one ordering could skip matching links in
                // the other. Retry the same query or restart at zero.
                r.retry = Some(q.action.clone());
                r.notice = Some("Order changed · r retry · / search");
                return;
            }
            r.semantic = *semantic;
        }
        match answer.map(|a| a.0) {
            Some(Data::Address(id, url)) => {
                self.fetch(Action::ReadAddress { id, url });
            }
            Some(Data::Saving(before)) => {
                if matches!(q.action, Action::Saving(None)) {
                    r.editing = Some(Edit::Saving {
                        before,
                        token: Arc::new(()),
                    });
                } else {
                    // A repeated Enter cannot reverse a just-confirmed change.
                    r.editing = None;
                    r.retry = Some(Action::Saving(None));
                    r.notice = Some(if before.enabled {
                        "Auto-save on"
                    } else {
                        "Auto-save off"
                    });
                }
            }
            Some(Data::Removed) => {
                self.complete_review(q, None);
            }
            Some(Data::Rows(rows)) => {
                if rows.is_empty()
                    && let Tail::Checking(previous) = tail
                {
                    r.filter.offset -= previous.len();
                    r.selected = previous.len() - 1;
                    r.rows = previous;
                    r.tail = Tail::End;
                    return;
                }
                // A second key or click may arrive before the new batch paints.
                r.list.visible.set(0);
                r.selected = r.selected.min(rows.len().saturating_sub(1));
                if r.selected == 0 {
                    r.list.first.set(0);
                }
                r.rows = rows;
            }
            Some(Data::Retry(retry)) => {
                if let Some(Edit::Article(draft)) = &mut r.editing {
                    r.notice = draft.recover(retry);
                }
            }
            Some(Data::Page(mut page)) => {
                let id = page.id.clone();
                if matches!(&q.action, Action::Review(change) if change.keeping())
                    || matches!(q.action, Action::EditArticle(_) | Action::CheckArticle(_))
                {
                    page.title = format!("Saved · {}", page.title);
                }
                if self.refresh_review(q, &page) {
                    return;
                }
                let r = &mut self.reader;
                if !r.page.as_ref().is_some_and(|prior| {
                    prior.review.is_none()
                        && page.review.is_none()
                        && prior.id == id
                        && prior.page == page.page
                        && prior.doc.text() == page.doc.text()
                        && prior.source.as_ref().map(|s| &s.item)
                            == page.source.as_ref().map(|s| &s.item)
                        && prior.note.as_ref().map(|note| note.doc.text())
                            == page.note.as_ref().map(|note| note.doc.text())
                }) {
                    r.page = Some(page);
                    r.scroll = RefCell::default();
                    if std::mem::take(&mut r.return_end) {
                        r.scroll.get_mut().start_at_end();
                    }
                } else if let Some(old) = r.page.as_mut() {
                    old.pages = page.pages;
                    old.title = page.title;
                }
                r.editing = None;
                r.preview = Default::default();
                if let Action::Review(change) = &q.action
                    && change.keeping()
                {
                    self.complete_review(q, Some(id));
                    return;
                }
                if matches!(q.action, Action::SaveNote(_) | Action::SaveLink(..)) {
                    self.edit(|panel, i| {
                        if let Some(tab) = panel.tabs.get_mut(i) {
                            tab.target = Some(id);
                            tab.pinned = true;
                            panel.focus = Some(tab.id.clone());
                        }
                    });
                }
            }
            None => {
                r.return_end = false;
                r.page = None;
                r.notice = Some(match &q.action {
                    Action::Saving(previous) => {
                        r.editing = None;
                        r.retry = Some(Action::Saving(None));
                        if previous.is_some() {
                            "Unconfirmed"
                        } else {
                            "Unavailable"
                        }
                    }
                    Action::Review(change) => {
                        r.retry = Some(change.refresh());
                        "Unconfirmed · r refresh · Esc list"
                    }
                    Action::EditArticle(_) | Action::CheckArticle(_) => {
                        if let Some(Edit::Article(draft)) = &mut r.editing {
                            draft.await_check();
                        }
                        "Save unconfirmed"
                    }
                    Action::SaveNote(_) => "Save unconfirmed",
                    Action::Library(_) => {
                        r.retry = Some(q.action.clone());
                        "Unavailable · Esc session · r retry"
                    }
                    Action::SaveLink(..) => "Save unconfirmed · Enter retries",
                    _ => {
                        r.retry = Some(q.action.clone());
                        "Unavailable · Esc list · r retry"
                    }
                });
            }
        }
    }

    pub(super) fn open_row(&mut self, app: App, index: usize) {
        if self.reader.list.visible.get() > 0 && !self.changing_tabs() {
            self.activate_row(app, index);
        }
    }

    fn activate_row(&mut self, app: App, index: usize) {
        let Some(row) = self.reader.rows.get(index) else {
            return;
        };
        self.reader.selected = index;
        if self.reader.choices {
            self.reader.editing = Some(Edit::Confirm {
                url: row.id.clone(),
                private: row.private,
                token: Arc::new(()),
            })
        } else {
            if let Some(source) = &row.origin {
                self.reader.scope = NotesScope::Recovered(source.clone());
            }
            self.fetch(Action::Open(app, row.id.clone(), row.page))
        }
    }

    pub(super) fn reader_key(&mut self, key: Key, wheel: bool) -> bool {
        let Some(app) = self.active().map(|tab| tab.app) else {
            return false;
        };
        if self.changing_tabs() {
            return false;
        }
        let notes = app == App::Notes;
        if app == App::Links && self.review_key(key) {
            return true;
        }
        if notes
            && self
                .owner
                .as_ref()
                .is_none_or(|o| o.subject.kind != Kind::Session)
        {
            return false;
        }
        let r = &mut self.reader;
        if let Some(details) = r.page.as_mut().and_then(|page| page.note.as_mut())
            && details.key(key)
        {
            return true;
        }
        if r.all_notes() && matches!(key, Key::Char('n' | 'w' | 'p')) {
            return true;
        }
        if notes
            && ((key == Key::Char('a') && !r.busy && r.page.is_none() && !r.all_notes())
                || (key == Key::Esc && matches!(r.scope, NotesScope::Library)))
        {
            r.filter.offset = 0;
            r.selected = 0;
            if r.all_notes() {
                self.fetch(Action::List(App::Notes, Filter::default()));
            } else {
                self.fetch(Action::Library(0));
            }
            return true;
        }
        if key == Key::Char('r')
            && let Some(action) = r.retry.take()
        {
            self.fetch(action);
            return true;
        }
        if key == Key::Esc && (r.page.is_some() || r.choices || r.notice.is_some() || r.all_notes())
        {
            self.list(app);
            return true;
        }
        if let Some(p) = &r.page {
            let edge = r.scroll.borrow().at_edge(key);
            let page = match key {
                Key::Char('>') if p.page + 1 < p.pages => p.page + 1,
                Key::Char('<') if p.page > 0 => p.page - 1,
                Key::Down | Key::PageDown if edge && p.page + 1 < p.pages => p.page + 1,
                Key::Up | Key::PageUp if edge && p.page > 0 => {
                    r.return_end = true;
                    p.page - 1
                }
                Key::Char('r') => p.page,
                _ => return r.scroll.borrow_mut().key(key),
            };
            let id = p.id.clone();
            self.fetch(Action::Open(app, id, page));
            return true;
        }
        if r.busy {
            return matches!(
                key,
                Key::Enter | Key::Char('n' | 'w' | '/' | 'f' | 'k' | 'c' | 'a')
            );
        }
        let at_edge = r.list.at_edge(key, wheel, r.selected, r.rows.len());
        match key {
            Key::Enter => {
                let index = r.selected;
                self.activate_row(app, index)
            }
            Key::Char('n' | 'w') if notes => {
                let Some(id) = fresh_id() else {
                    r.notice = Some("Cannot create a note ID");
                    return true;
                };
                r.notice = None;
                r.mic = microphone::Microphone::default();
                r.editing = Some(Edit::Meeting {
                    note: Arc::new(Note {
                        id,
                        personal: key == Key::Char('w'),
                        ..Note::default()
                    }),
                    body: false,
                    frozen: false,
                });
                self.collapsed = false;
                self.adjust(0);
                self.height = Some(self.height.unwrap_or(7).max(7));
            }
            Key::Char('/') if !notes && !r.choices => {
                r.editing = Some(Edit::Search(r.filter.q.clone()))
            }
            Key::Char('c') if !notes && !r.choices => {
                r.selected = 0;
                self.fetch(Action::Choices)
            }
            Key::Char('a') if !notes && !r.choices => self.fetch(Action::Saving(None)),
            Key::Char('f' | 'k' | 'm') if !notes && !r.choices => {
                if key == Key::Char('m') {
                    r.filter.meaning = !r.filter.meaning;
                    if r.filter.q.is_empty() {
                        r.editing = Some(Edit::Search(String::new()));
                        return true;
                    }
                } else if key == Key::Char('f') {
                    r.filter.format = match r.filter.format {
                        None => Some("pdf"),
                        Some("pdf") => Some("article"),
                        _ => None,
                    };
                } else {
                    r.filter.kept = match r.filter.kept {
                        None => Some(true),
                        Some(true) => Some(false),
                        _ => None,
                    };
                }
                r.filter.offset = 0;
                r.selected = 0;
                self.list(app);
            }
            Key::PageDown | Key::Down if at_edge && r.more(app) => {
                let previous = std::mem::take(&mut r.rows);
                r.filter.offset += previous.len();
                r.selected = 0;
                self.list(app);
                self.reader.tail = Tail::Checking(previous);
            }
            Key::PageUp | Key::Up if at_edge && !r.choices && r.filter.offset > 0 => {
                let step = if notes { NOTE_LIMIT } else { LINK_LIMIT };
                r.filter.offset = r.filter.offset.saturating_sub(step);
                r.selected = step - 1;
                self.list(app);
            }
            Key::Up | Key::Down | Key::Home | Key::End | Key::PageDown | Key::PageUp => {
                if let Some(to) = r.list.navigate(key, wheel, r.selected, r.rows.len()) {
                    r.selected = to;
                }
            }
            Key::Char('r') if r.choices => self.fetch(Action::Choices),
            Key::Char('r') if r.notice.is_none() => self.list(app),
            _ => return false,
        }
        true
    }

    pub(super) fn reading_control(&mut self, key: Key) {
        if self.reader.editing.is_some() {
            self.edit_key(
                key,
                if matches!(key, Key::Char('s' | 'd')) {
                    Mods::CONTROL
                } else {
                    Mods::empty()
                },
            );
        } else {
            self.reader_key(key, false);
        }
    }

    // spec[impl app.notes.save]
    fn edit_key(&mut self, key: Key, mods: Mods) {
        if matches!(self.reader.editing, Some(Edit::Article(_))) {
            self.link_edit_key(key, mods);
            return;
        }
        let r = &mut self.reader;
        if r.busy {
            return;
        }
        if let Some(Edit::Saving { before, .. }) = &r.editing {
            if key == Key::Esc {
                r.editing = None;
                self.list(App::Links);
            } else if key == Key::Enter && mods.is_empty() {
                let action = Action::Saving(Some(*before));
                self.fetch(action);
            }
            return;
        }
        if matches!(r.editing, Some(Edit::Discard { .. })) {
            if key == Key::Esc {
                if let Some(Edit::Discard { draft, .. }) = r.editing.take() {
                    r.editing = Some(*draft);
                }
            } else if key == Key::Char('d') && mods == Mods::CONTROL {
                r.editing = None;
                r.preview = Default::default();
                r.notice = None;
                self.list(App::Notes);
            }
            return;
        }
        if r.meeting_key(key, mods) {
            return;
        }
        if key == Key::F(2) || (key == Key::Esc && r.mic.active()) {
            r.record(std::time::Instant::now());
            return;
        }
        if r.mic.active() {
            return;
        }
        if mods.is_empty() && r.scroll_preview(key) {
            return;
        }
        if key == Key::Esc {
            if matches!(r.editing.as_ref(), Some(Edit::Meeting { note, .. })
                if !note.transcript.is_empty() || !note.title.is_empty())
                && let Some(draft) = r.editing.take()
            {
                r.editing = Some(Edit::Discard {
                    draft: Box::new(draft),
                    token: Arc::new(()),
                });
                return;
            }
            r.editing = None;
            r.preview = Default::default();
            r.notice = None;
            if r.choices && r.rows.is_empty() {
                self.fetch(Action::Choices)
            }
            return;
        }
        match r.editing.as_mut() {
            Some(Edit::Search(s)) if key == Key::Enter => {
                r.filter.q = s.trim().to_owned();
                r.filter.offset = 0;
                r.selected = 0;
                r.editing = None;
                self.list(App::Links)
            }
            Some(Edit::Confirm { url, private, .. }) if key == Key::Enter && mods.is_empty() => {
                let action = Action::SaveLink(url.clone(), *private);
                self.fetch(action)
            }
            Some(Edit::Meeting { note, frozen, .. })
                if key == Key::Char('s') && mods == Mods::CONTROL =>
            {
                if note.title.trim().is_empty() || note.transcript.trim().is_empty() {
                    r.notice = Some(if note.personal {
                        "Enter a title and note"
                    } else {
                        "Enter a title and transcript"
                    });
                    return;
                }
                if !*frozen {
                    Arc::make_mut(note).title = note.title.trim().into();
                    *frozen = true;
                }
                let action = Action::SaveNote(note.clone());
                self.fetch(action)
            }
            Some(Edit::Meeting {
                body,
                frozen: false,
                ..
            }) if key == Key::Tab || (key == Key::Enter && !*body) => {
                *body = !*body;
                r.notice = None;
            }
            Some(Edit::Meeting { body: true, .. }) if key == Key::Enter => r.append("\n"),
            _ if key == Key::Backspace || (mods == Mods::CONTROL && key == Key::Char('u')) => {
                if let Some(field) = r.field() {
                    if key == Key::Backspace {
                        field.pop();
                    } else {
                        field.clear()
                    }
                    r.notice = None;
                }
            }
            _ if mods.is_empty() || mods == Mods::SHIFT => {
                if let Key::Char(c) = key {
                    r.append(&c.to_string())
                }
            }
            _ => {}
        }
    }
}

impl TuiState {
    // spec[ref library.capture.prompt-links+2]
    pub(in crate::app) fn refresh_links_after_reply(&mut self, source: &super::SessionSource) {
        if self.owns_panel()
            && self
                .panel
                .owner
                .as_ref()
                .and_then(|owner| owner.session.as_ref())
                == Some(source)
            && self.panel.links_visible()
        {
            self.panel.reader.refresh_links = true;
        }
    }

    pub(crate) fn viewing_note_library(&self) -> bool {
        self.panel.reader.all_notes() && !self.panel.collapsed && self.panel.picker.is_none()
    }

    pub(crate) fn editing_reader(&self) -> bool {
        self.panel_focused()
            && (self.panel.title.is_some()
                || self.panel.reader.editing()
                || self.panel.forum.find.editing())
    }

    pub(crate) fn reader_edit_shortcuts(&self) -> Option<&'static [&'static str]> {
        if self.panel.forum.find.editing() {
            return Some(&["Esc cancel", "Ctrl+U clear", "Backspace delete"]);
        }
        let reader = &self.panel.reader;
        if !reader.editing() {
            return None;
        }
        if reader.busy || reader.mic.active() || reader.mic.confirmation.is_some() {
            return Some(&[]);
        }
        Some(match &reader.editing {
            Some(Edit::Article(draft)) => draft.shortcuts(),
            Some(Edit::Meeting { frozen: false, .. }) => {
                &["Tab field", "Ctrl+U clear", "Backspace delete"]
            }
            Some(Edit::Search(_)) => &["Ctrl+U clear", "Backspace delete"],
            // Save and discard confirmations carry their own controls.
            _ => &[],
        })
    }

    pub(crate) fn reader_control_allowed(&self, control: &Control) -> bool {
        if self.panel.title.is_some() {
            return matches!(control, Control::TitleKey(_));
        }
        let required = match (&self.panel.reader.editing, control) {
            (Some(Edit::Article(draft)), Control::ReadKey(key)) => draft.bound(*key),
            (Some(Edit::Discard { token, .. }), Control::ReadKey(Key::Char('d'))) => Some(token),
            (
                Some(Edit::Confirm { token, .. } | Edit::Saving { token, .. }),
                Control::ReadKey(Key::Enter),
            ) => Some(token),
            (Some(Edit::Meeting { .. }), Control::ReadKey(Key::Enter)) => {
                self.panel.reader.mic.confirmation.as_ref()
            }
            (_, Control::ReadKey(Key::Enter)) => self.panel.reader.confirmation(),
            _ => None,
        };
        if let Some(current) = required {
            return self
                .frame
                .borrow()
                .reader_confirmation
                .upgrade()
                .is_some_and(|seen| Arc::ptr_eq(&seen, current));
        }
        matches!(control, Control::ReadKey(_) | Control::FindKey(_))
            || (matches!(control, Control::ReturnToTurn)
                && self.panel.return_to_turn.is_some()
                && matches!(self.panel.reader.editing, Some(Edit::Search(_))))
            || (self.panel.reader.confirming() && matches!(control, Control::Add | Control::Toggle))
    }

    pub fn paste_reading(&mut self, text: &str) {
        if self.panel_focused()
            && let Some(title) = &mut self.panel.title
        {
            title.append(text);
        } else if self.panel_focused() && self.panel.forum.find.editing() {
            self.panel.forum.find.append(text);
        } else if self.editing_reader()
            && !self.panel.reader.busy
            && !self.recording_note()
            && self.panel.reader.mic.confirmation.is_none()
        {
            self.panel.reader.append(text);
        }
    }
    pub(crate) fn edit_reading_key(&mut self, key: Key, mods: Mods) {
        if self.panel.title.is_some() {
            self.title_key(key, mods);
        } else if self.panel.forum.find.editing() {
            self.panel.find_edit(key, mods)
        } else if self.panel.reader.confirming() {
            if mods.is_empty() && self.reader_control_allowed(&Control::ReadKey(key)) {
                self.panel.review_key(key);
            }
        } else if self.reader_control_allowed(&Control::ReadKey(key)) {
            self.panel.edit_key(key, mods)
        }
    }
}

impl Reader {
    pub(super) fn editing(&self) -> bool {
        self.editing.is_some() || self.confirming()
    }

    fn field(&mut self) -> Option<&mut String> {
        self.preview = Default::default();
        match self.editing.as_mut()? {
            Edit::Search(s) => Some(s),
            Edit::Meeting {
                note,
                body,
                frozen: false,
            } => {
                let note = Arc::make_mut(note);
                if *body {
                    Some(&mut note.transcript)
                } else {
                    Some(&mut note.title)
                }
            }
            _ => None,
        }
    }

    fn append(&mut self, text: &str) {
        if let Some(Edit::Article(draft)) = &mut self.editing {
            self.notice = draft.insert(text);
            return;
        }
        let search = matches!(self.editing, Some(Edit::Search(_)));
        let body = matches!(self.editing, Some(Edit::Meeting { body: true, .. }));
        let Some(field) = self.field() else { return };
        let max = if body { MAX_TEXT } else { 512 };
        if field.len().saturating_add(text.len()) > max {
            self.notice = Some(if body {
                "Over 1 MiB · paste skipped"
            } else {
                "Too long · paste skipped"
            });
            return;
        }
        if text
            .chars()
            .any(|c| c.is_control() && !(body && matches!(c, '\n' | '\r' | '\t')))
            || (!body && clean(text, false) != text)
        {
            self.notice = Some("Control characters · paste skipped");
            return;
        }
        if !search && !body && field.chars().count() + text.chars().count() > 128 {
            self.notice = Some("Title limit · 128 characters");
            return;
        }
        if search && format!("{field}{text}").split_whitespace().count() > 16 {
            self.notice = Some("Search limit · 16 words");
            return;
        }
        field.push_str(text);
        self.notice = None
    }
}
