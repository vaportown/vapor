// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The desktop is another presentation of this Home. Only the running
//! Screen knows the current draft, ordered sessions, and live connection.
//! The host can request a route. It cannot supply a key, answer or command.
mod address;
mod context;
pub(super) mod delivery;
mod pages;
mod reader;
mod reopen;
mod review;
pub(super) mod visits;
use super::{InView, Screen, Since, Which};
use crate::find::{Excerpt, Marked};
use crate::run::{DESKTOP_PROTOCOL as VERSION, Event};
use crate::sessions::DesktopList;
use crate::{missions, queue, tiles};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::{
    Arc, Mutex,
    mpsc::{self, Sender, SyncSender},
};
use std::time::Instant;
use vapor_core::{
    find::{At, Text},
    presentation,
};
use vapor_proto::home::{Home, LineKind, MomentKind, Session, SessionSection, SessionState};

const MAX_PACKET: usize = 8 << 20;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    v: u8,
    epoch: String,
    id: u64,
    intent: Intent,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Intent {
    Overview {
        width: u32,
        zoom: u16,
        compact: bool,
    },
    Resize {
        width: u32,
        zoom: u16,
        compact: bool,
    },
    DismissDelivery {
        frame: u64,
    },
    Pin {
        frame: u64,
    },
    Unpin {
        source: u64,
    },
    Visible {
        active: bool,
    },
    Presented {
        frame: u64,
        rows: Vec<String>,
        reader: Option<String>,
        request: Option<usize>,
    },
    Request {
        frame: u64,
        index: usize,
    },
    Notice {
        frame: u64,
        need: String,
        seen: String,
    },
    Follow {
        frame: u64,
        index: usize,
    },
    Worker {
        frame: u64,
        index: usize,
    },
    Travel {
        frame: u64,
        forward: bool,
    },
    Browse {
        frame: u64,
        page: u8,
    },
    Search {
        query: String,
    },
    Filter {
        frame: u64,
        section: u8,
    },
    Read {
        frame: u64,
        session: Option<String>,
    },
    Replace {
        revision: u64,
        anchor: usize,
        caret: usize,
        insert: String,
        typing: bool,
    },
    Undo {
        revision: u64,
        redo: bool,
    },
    CheckReply {
        frame: u64,
    },
    Compose {
        frame: u64,
        revision: u64,
        replying: bool,
        anchor: usize,
        caret: usize,
    },
    Pick {
        frame: u64,
        revision: u64,
        index: usize,
    },
    Review {
        frame: u64,
        revision: u64,
        kind: review::Kind,
    },
    Exposed {
        frame: u64,
        key: String,
        area: Option<review::Viewport>,
    },
    Preview {
        frame: u64,
        key: String,
    },
    Choose {
        frame: u64,
        key: String,
        index: usize,
    },
    Cancel {
        key: String,
    },
    Confirm {
        frame: u64,
        key: String,
    },
    Terminal {
        frame: u64,
        revision: u64,
        anchor: usize,
        caret: usize,
        route: Route,
    },
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Route {
    Prompt,
    Session,
    Requests,
    Missions,
    Usage,
    Setup,
    Keys,
    Resume,
}

/// At most one parsed input waits for the loop. Never print a draft on error.
pub struct Message {
    at: Instant,
    request: Option<Request>,
    _consumed: mpsc::Sender<()>,
}

impl std::fmt::Debug for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("desktop input")
    }
}

fn receive(from: &mut impl BufRead) -> Option<Request> {
    let mut bytes = Vec::new();
    from.take(MAX_PACKET as u64 + 1)
        .read_until(b'\n', &mut bytes)
        .ok()?;
    if bytes.len() > MAX_PACKET || bytes.pop() != Some(b'\n') {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

/// A slow window can fall behind by one pending snapshot. Every snapshot is
/// complete and includes the last processed request. No lost delta needs repair.
struct Writer {
    next: Arc<Mutex<Option<Vec<u8>>>>,
    wake: SyncSender<()>,
}

impl Writer {
    fn connect(files: (File, File), events: Sender<Event>) -> Self {
        let (input, mut output) = files;
        let next = Arc::new(Mutex::new(None::<Vec<u8>>));
        let (wake, writes) = mpsc::sync_channel(1);
        let pending = next.clone();
        std::thread::spawn(move || {
            while writes.recv().is_ok() {
                let frame = pending.lock().unwrap().take();
                if let Some(bytes) = frame
                    && output.write_all(&bytes).is_err()
                {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            let mut input = BufReader::new(input);
            loop {
                let request = receive(&mut input);
                let closed = request.is_none();
                let (tx, rx) = mpsc::channel();
                let message = Message {
                    request,
                    at: Instant::now(),
                    _consumed: tx,
                };
                if events.send(Event::Desktop(Box::new(message))).is_err() || closed {
                    break;
                }
                // The loop drops the sender once it has consumed this message.
                let _ = rx.recv();
            }
        });
        Self { next, wake }
    }

    fn send(&self, mut data: Vec<u8>) -> bool {
        if data.len() >= MAX_PACKET {
            return false;
        }
        data.push(b'\n');
        *self.next.lock().unwrap() = Some(data);
        !matches!(
            self.wake.try_send(()),
            Err(mpsc::TrySendError::Disconnected(_))
        )
    }
}

#[derive(Debug, Default, Serialize, PartialEq, Eq)]
struct Draft {
    reply: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    answer: Option<String>,
    text: String,
    anchor: usize,
    caret: usize,
    model: String,
    folder: String,
    editable: bool,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct Row {
    id: String,
    title: String,
    status: &'static str,
    client: &'static str,
    cues: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<String>,
    folder: String,
    summary: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    marks: Vec<[usize; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    excerpt: Option<Excerpt>,
}

const SECTIONS: [&str; 7] = [
    "All",
    "Needs you",
    "Working",
    "Idle",
    "Done",
    "Landing",
    "Closed",
];

#[derive(Debug, Serialize, PartialEq, Eq)]
struct SectionChoice {
    index: u8,
    label: &'static str,
    count: u32,
}

fn section(session: &Session) -> u8 {
    match session.section() {
        SessionSection::NeedsYou => 1,
        SessionSection::Working => 2,
        SessionSection::Idle => 3,
        SessionSection::Done => 4,
        SessionSection::Landing => 5,
        SessionSection::Closed => 6,
    }
}

fn row(session: &Session, list: &DesktopList<'_>, home: &Home, cx: &crate::view::Cx) -> Row {
    let status = SECTIONS[usize::from(section(session))];
    let mut marks = Vec::new();
    let mut excerpt = None;
    if let Some(hit) = list.found.get(&session.id) {
        let highlight = |text, kind| Marked::default().searched(text, kind, list.query, hit.how);
        marks = highlight(&session.title, Text::Title).excerpt(false).ranges;
        let words = match hit.at {
            At::Title => None,
            At::Summary => Some(highlight(&session.summary, Text::Summary)),
            At::Chapter(number) => list.chapters.get(&session.id).get(number).map(|chapter| {
                highlight(&chapter.title, Text::Title)
                    .plain("  ·  ")
                    .searched(&chapter.summary, Text::Summary, list.query, hit.how)
            }),
        };
        excerpt = words.map(|part| part.excerpt(true));
    }
    if excerpt.is_none() && session.state != SessionState::Working {
        let message = tiles::doing(session, home, cx);
        if !message.is_empty() && message != session.title {
            excerpt = Some(Excerpt {
                text: crate::view::cut(&message, 140),
                ranges: Vec::new(),
            });
        }
    }
    Row {
        cues: 0,
        context: None,
        marks,
        excerpt,
        id: session.id.clone(),
        title: session.title.clone(),
        status,
        client: session.client.name(),
        folder: session.folder.clone(),
        summary: tiles::report(session, home.recent(&session.id)).to_owned(),
    }
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct Passage {
    #[serde(skip)]
    address_source: Option<u64>,
    label: &'static str,
    text: String,
    code: bool,
    runs: Vec<[u32; 3]>,
}

enum Transcript {
    Latest,
    Activity,
    Worker,
}

fn reading(
    home: &Home,
    session: &Session,
    page: Transcript,
    previous: &[presentation::Paragraph],
) -> Vec<Passage> {
    let Some(recent) = home.recent(&session.id) else {
        return vec![];
    };
    let passage = |m: &vapor_proto::home::Moment| {
        let (label, code) = match m.kind {
            MomentKind::Asked => ("Request", false),
            MomentKind::Said => ("Reply", false),
            MomentKind::Update => ("Progress", false),
            MomentKind::ReasoningSummary => ("Summary", false),
            MomentKind::Agent => ("Agent", false),
            MomentKind::Ran => ("Command", true),
            MomentKind::Read => ("Read", true),
            MomentKind::Edited => ("Edited", true),
            MomentKind::Used => ("Tool", true),
        };
        let mut text = m.text.clone();
        // Keep only the already displayed frame. Repaint and typing can
        // reuse a parse, but a different source always needs fresh ranges.
        let mut runs = if !code && m.lines.is_empty() {
            previous
                .iter()
                .find(|p| {
                    p.role == 1
                        && p.text == text
                        && !p.runs.is_empty()
                        && p.runs.iter().all(|run| run[2] <= 5)
                })
                .map_or_else(
                    || presentation::Paragraph::typeset(&text),
                    |p| p.runs.clone(),
                )
        } else {
            Vec::new()
        };
        for line in &m.lines {
            text.push('\n');
            let start = text.len();
            // Only the typed output of a command or edit can mark a line as
            // added, removed or failed. Never infer status from message text.
            let (prefix, style) = match line.kind {
                LineKind::Added => ("+ ", 6),
                LineKind::Removed => ("- ", 7),
                LineKind::Failed => ("Failed  ", 8),
                LineKind::Plain => ("", 0),
            };
            text.push_str(prefix);
            text.push_str(&line.text);
            if style > 0 && code && runs.len() < 256 && text.len() <= MAX_PACKET {
                runs.push([start as u32, text.len() as u32, style]);
            }
        }
        Passage {
            address_source: address::source(m).then_some(m.at),
            label,
            text,
            code,
            runs,
        }
    };
    if matches!(page, Transcript::Activity) {
        return recent.moments.iter().map(passage).collect();
    }
    let focus = tiles::Latest::new(session, home);
    let current = focus.update.or(if focus.previous {
        focus.ask
    } else {
        focus.answer
    });
    let mut rows: Vec<_> = current.into_iter().map(passage).collect();
    // [missions.list] A worker has one reader. Keep the log below the
    // current exchange, and omit only the exact moment already shown.
    if matches!(page, Transcript::Worker) && recent.moments.len() > rows.len() {
        rows.push(Passage {
            address_source: None,
            label: "Activity",
            text: String::new(),
            code: false,
            runs: Vec::new(),
        });
        rows.extend(
            recent
                .moments
                .iter()
                .filter(|m| current.is_none_or(|lead| !std::ptr::eq(*m, lead)))
                .map(passage),
        );
    }
    rows
}

/// Keep this on Screen, which sees every transition in a batch of events.
#[derive(Debug)]
pub(super) struct Pin {
    source: u64,
    id: String,
    started: u64,
}

impl Pin {
    fn ordinary(home: &Home, s: &Session) -> bool {
        crate::sessions::own(home, s) && s.state != SessionState::Closed
    }

    pub(super) fn session<'a>(&self, home: &'a Home) -> Option<&'a Session> {
        home.session(&self.id)
            .filter(|s| s.started == self.started && Self::ordinary(home, s))
    }
}

/// Only the host holds the immutable text from the acknowledged frame.
/// Home supplies identity and live status, without a second input channel.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
struct Reference {
    source: u64,
    session: String,
    title: String,
    status: &'static str,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct Overview {
    visits: visits::Buttons,
    reference: Option<Reference>,
    pinnable: bool,
    layout: presentation::Layout,
    controls: pages::Controls,
    balances: Vec<pages::Balance>,
    requests: Vec<pages::RequestChoice>,
    /// Ask for the index only after navigation. Including it in the
    /// frame also refreshes a selection that did not change the text.
    #[serde(skip_serializing_if = "Option::is_none")]
    reveal: Option<usize>,
    workers: Vec<pages::WorkerChoice>,
    worker: Option<pages::Worker>,
    mission: Option<String>,
    conversation: super::detail::Conversation,
    style: [u16; 8],
    composer: [u16; 2],
    connected: bool,
    draft: Draft,
    query: String,
    filter: u8,
    filters: Vec<SectionChoice>,
    waiting: bool,
    rows: Vec<Row>,
    selected: Option<String>,
    total: usize,
    reader: Vec<presentation::Paragraph>,
    links: Vec<reader::Link>,
    // Desktop v1 accepts links only on the overview, session and mission
    // pages. An older app can still display the whole page without these.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    actions: Vec<reader::Link>,
    destinations: Vec<crate::prompt::destinations::Destination>,
    launch: bool,
    question: bool,
    permission: bool,
    review: Option<review::Panel>,
    delivery: Option<delivery::Notice>,
}

impl Overview {
    fn reader_actions(&self) -> &[reader::Link] {
        if matches!(self.controls.page, 3 | 5 | 6) {
            &self.actions
        } else {
            &self.links
        }
    }

    fn reading(&self) -> Option<&str> {
        if self.review.is_some() {
            None
        } else if self.controls.session() {
            self.selected.as_deref()
        } else {
            self.worker.as_ref().map(|w| w.session.as_str())
        }
    }
}

#[derive(Serialize)]
struct Packet<'a> {
    v: u8,
    epoch: &'a str,
    frame: u64,
    revision: u64,
    ack: u64,
    error: Option<&'static str>,
    overview: Option<&'a Overview>,
}

// The writer can replace an unconsumed frame. While an alert is opening,
// every replacement must still show the exact occurrence or return to
// the starting page without reporting a successful navigation.
struct Opening {
    version: (String, String),
    page: u8,
    worker: Option<pages::Worker>,
    mission: Option<String>,
    log: bool,
    previous: Option<(String, String)>,
}

impl Opening {
    // [queue.changed] A closing question may still have a read-only
    // preview in the list. Only the daemon can say it is live.
    fn present(screen: &Screen, version: &(String, String)) -> bool {
        let mut found = screen.home.needs.iter().filter(|n| n.id == version.0);
        found.next().is_some_and(|n| {
            queue::is(n, version) && n.until.is_none_or(|end| end > screen.cx(Which::Queue).now)
        }) && found.next().is_none()
    }

    fn live(&self, screen: &Screen) -> bool {
        Self::present(screen, &self.version) && Self::selected(screen, &self.version)
    }

    // A preview may retain an old version when the feed is changing.
    // Buttons and clicks must agree on the exact selectable row.
    fn position(
        inbox: &crate::view::DesktopInbox<'_>,
        version: &(String, String),
        now: vapor_proto::home::Secs,
    ) -> Result<usize, &'static str> {
        let mut matches = inbox
            .items
            .iter()
            .enumerate()
            .filter(|(_, need)| need.id == version.0);
        let (at, need) = matches.next().ok_or("missing_request")?;
        if !queue::is(need, version) {
            return Err("missing_request");
        }
        if !inbox.can_select || need.until.is_some_and(|end| end <= now) || matches.next().is_some()
        {
            return Err("stale");
        }
        Ok(at)
    }

    fn selected(screen: &Screen, version: &(String, String)) -> bool {
        let cx = screen.cx(Which::Queue);
        let inbox = screen.parts[Which::Queue as usize].desktop_inbox(&screen.home, &cx);
        Self::position(&inbox, version, cx.now) == Ok(inbox.selected)
    }
}

#[derive(Default)]
struct State {
    epoch: String,
    receipts: bool,
    setup: bool,
    requested: bool,
    visible: bool,
    acknowledged: bool,
    compact: bool,
    style: [u16; 10],
    selected: Option<String>,
    filter: u8,
    page: u8,
    worker: Option<pages::Worker>,
    mission: Option<String>,
    show_log: bool,
    frame: u64,
    revision: u64,
    last_ack: u64,
    pending_navigation: Option<Intent>,
    pending_question: Option<Intent>,
    opening: Option<Opening>,
    error: Option<&'static str>,
    changed: bool,
    view: Option<Overview>,
    review: Option<review::Review>,
    /// The version chosen by a navigation gesture, until the native
    /// window confirms it presented that request.
    reveal: Option<(String, String)>,
}

impl Screen {
    pub(super) fn can_switch(&self) -> bool {
        self.ready_for_window() && !self.starting()
    }

    fn ready_for_window(&self) -> bool {
        self.known
            && self.block.is_none()
            && self.help.is_none()
            && self.links.is_none()
            && self.inbox.is_none()
            && !self.comparing()
            && self.paste_notice.is_none()
            && !self.more_comes
            && !self.is_busy()
            && self.letters.wake_at().is_none()
    }

    fn desktop_draft(&self) -> Draft {
        let home = &self.home;
        if let Some((id, field, editable)) = self.desktop_composer() {
            let session = home.session(id);
            return Draft {
                reply: Some(id.into()),
                answer: None,
                text: field.text().to_owned(),
                anchor: field.anchor(),
                caret: field.at(),
                model: session.map_or_else(
                    || "Session unavailable".into(),
                    |s| format!("Reply to {}", s.title),
                ),
                folder: session.map_or_else(String::new, |s| s.folder.clone()),
                editable,
            };
        }
        let prompt = &self.parts[Which::Prompt as usize];
        if let Some(field) = prompt.desktop_prompt() {
            let (model, folder) = prompt.desktop_choice(home);
            Draft {
                reply: None,
                answer: None,
                text: field.text().to_owned(),
                anchor: field.anchor(),
                caret: field.at(),
                model,
                folder,
                // A terminal may leave the highlight on a list or question.
                // The native field still owns this plain prompt. Keep setup,
                // session drafts and open panels on their existing routes.
                editable: self.focus != Which::Setup && !self.replies.open() && self.open.is_none(),
            }
        } else {
            Draft::default()
        }
    }

    fn desktop_select_draft(&mut self, draft: &Draft, anchor: usize, caret: usize) -> bool {
        if !draft.editable || self.desktop_draft() != *draft {
            return false;
        }
        let field = if draft.reply.is_some() {
            self.replies.field()
        } else {
            self.parts[Which::Prompt as usize].field()
        };
        field.is_some_and(|field| field.desktop_select(anchor, caret))
    }

    fn listed_missions(&self) -> Vec<&vapor_proto::home::Mission> {
        self.parts[Which::Missions as usize].desktop_missions(&self.home)
    }

    fn desktop_overview(&self, state: &State) -> Option<Overview> {
        let home = &self.home;
        let draft = state
            .review
            .as_ref()
            .and_then(|review| review.answer_draft(self))
            .unwrap_or_else(|| self.desktop_draft());
        let list = self.parts[Which::Sessions as usize].desktop_sessions(home)?;
        let total = list.total;
        let mut shown: Vec<_> = list.rows.iter().map(|s| section(s)).collect();
        // A reply stays with its reader even when its session changes status.
        let filter = if draft.reply.is_some() {
            0
        } else {
            state.filter
        };
        let counts = presentation::sections(filter, &mut shown)?;
        let filters = (0..7u8)
            .filter(|&index| index == 0 || index == filter || counts[usize::from(index)] > 0)
            .map(|index| SectionChoice {
                index,
                label: SECTIONS[usize::from(index)],
                count: counts[usize::from(index)],
            })
            .collect();
        let cx = self.cx(Which::Sessions);
        let sessions: Vec<_> = list
            .rows
            .iter()
            .zip(shown)
            .filter_map(|(&s, keep)| (keep != 0).then_some(s))
            .collect();
        let mut rows: Vec<_> = sessions.iter().map(|s| row(s, &list, home, &cx)).collect();
        context::decorate(&mut rows, &sessions, !list.query.is_empty(), state.compact);
        let selected = state
            .selected
            .clone()
            .filter(|key| rows.iter().any(|r| &r.id == key));
        let connected = self.connected() && !self.missed;
        let can_reveal = connected && state.review.is_none() && draft.text.is_empty();
        let launch = state.review.is_none() && self.eligible(review::Kind::Prompt, &draft);
        let question = state.review.is_none() && self.eligible(review::Kind::Question, &draft);
        let permission =
            !question && state.review.is_none() && self.eligible(review::Kind::Permission, &draft);
        let controls = pages::Controls::new(
            state.page,
            [
                selected.is_some(),
                connected,
                draft.editable,
                launch,
                question || permission,
                state.review.is_some(),
                draft.text.trim().is_empty(),
            ],
            state.style[6] > 0,
            draft.reply.is_some(),
        )?;
        let conversation = self.desktop_conversation(
            selected.as_deref().filter(|_| controls.session()),
            draft.editable,
            state.review.is_some(),
        )?;
        let mut balances = Vec::new();
        let mut requests = Vec::new();
        let workers = if controls.page == 4 {
            pages::workers(home, self.listed_missions())
        } else {
            Vec::new()
        };
        let worker = state
            .worker
            .as_ref()
            .filter(|w| workers.iter().any(|item| &item.worker == *w))
            .cloned();
        let mission = state
            .mission
            .as_deref()
            .filter(|_| controls.page == 4 && worker.is_none())
            .and_then(|id| {
                home.missions
                    .iter()
                    .find(|m| m.id == id && m.state != vapor_proto::home::MissionState::Archived)
            });
        let selected_session = selected
            .as_ref()
            .filter(|_| controls.session())
            .and_then(|id| list.rows.iter().copied().find(|s| s.id == *id));
        let previous = state.view.as_ref().map_or(&[][..], |v| v.reader.as_slice());
        let mut doc = if let Some(active) = &worker {
            let member = home.session(&active.session)?;
            self.session_document(member, Some(active), false, connected, previous, None)?
        } else if controls.page == 4 {
            self.mission_document(mission, connected, state.show_log)
        } else if let Some(active) = selected_session {
            let reopen = if connected && state.receipts && state.review.is_none() {
                reopen::Reopen::offer(self, active, &list)
            } else {
                None
            };
            self.session_document(
                active,
                None,
                controls.page == 2,
                connected,
                previous,
                reopen,
            )?
        } else if controls.page >= 3 {
            self.desktop_page(controls.page, connected, can_reveal, &mut requests)?
        } else {
            let needs: Vec<_> = home
                .needs
                .iter()
                .map(|n| (n.from.as_str(), n.text.as_str()))
                .collect();
            let mission_lines = missions::overview(
                self.listed_missions(),
                home,
                &self.cx(Which::Missions),
                connected,
            );
            let missions: Vec<_> = mission_lines
                .iter()
                .map(|(_, title, summary)| (title.as_str(), summary.as_str()))
                .collect();
            // On a split view the full balances have their own native row.
            // Narrow readers keep selectable, wrapping text instead.
            let usage = if controls.page != 0 || state.review.is_some() {
                String::new()
            } else if state.style[6] > 0 && home.usage.clients.len() <= 3 {
                balances = home
                    .usage
                    .clients
                    .iter()
                    .map(|c| pages::Balance::new(c, connected))
                    .collect();
                String::new()
            } else {
                home.usage
                    .clients
                    .iter()
                    .map(|client| {
                        format!(
                            "{}  {}",
                            client.client.name(),
                            pages::Balance::new(client, connected).label
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("     ")
            };
            let mut doc = reader::Document::default();
            doc.rows = presentation::Reader {
                selection: None,
                passages: &[],
                connected,
                empty: rows.is_empty(),
                filtered: filter != 0 || !list.query.is_empty(),
                usage: &usage,
                missions: &missions,
                needs: &needs,
            }
            .paragraphs_with_items(|paragraph, item| {
                use presentation::ReaderItem;
                match item {
                    ReaderItem::Passage(_) | ReaderItem::Heading(_) => {}
                    ReaderItem::Mission(at) => doc.mission_link(paragraph, mission_lines[at].0),
                    ReaderItem::Request(at) => doc.request_link(paragraph, &home.needs[at]),
                }
            })?;
            doc
        };
        let offered = state
            .review
            .as_ref()
            .filter(|review| review.has_source(&doc, selected_session));
        doc.available(
            self,
            connected && draft.reply.is_none() && state.review.is_none(),
        );
        let mut reader = doc.rows;
        let mut review = offered.map(|review| review.panel(self, &mut reader));
        if let Some(panel) = &mut review
            && panel.resolution
        {
            // A status poll may be in flight while the review is open.
            // Keep the preview visible, but wait for its receipt.
            panel.ready &= conversation.pending.as_ref().is_some_and(|r| r.check);
        }
        let destinations =
            if review.is_none() && draft.reply.is_none() && draft.editable && connected {
                self.parts[Which::Prompt as usize]
                    .desktop_destinations(home, &self.cx(Which::Prompt))
            } else {
                Vec::new()
            };
        let queued = requests.iter().position(|item| {
            item.selected
                && home.needs.iter().any(|n| {
                    queue::is(n, &item.version) && queue::reveal_button(n, self.now).is_some()
                })
        });
        let reveal =
            queued.filter(|&i| can_reveal && state.reveal.as_ref() == Some(&requests[i].version));
        let layout = presentation::layout([
            state.style[6] > 0,
            review.is_some() && draft.answer.is_none(),
            draft.reply.is_some() || draft.answer.is_some(),
            conversation.enter,
            !workers.is_empty(),
            requests.len() > 1 || queued.is_some(),
            !balances.is_empty(),
        ])?;
        let delivery = self
            .desktop_delivery
            .as_ref()
            .filter(|_| review.is_none() && draft.reply.is_none())
            .map(|ticket| ticket.notice(&rows));
        // [screen.guard] The comparison belongs to Home. Filtering the
        // sidebar never changes its target. Removing the session does.
        let prior = self
            .desktop_pin
            .as_ref()
            .and_then(|pin| pin.session(home).map(|s| (pin.source, s)));
        let current = selected_session.filter(|s| Pin::ordinary(home, s));
        let (keep, pinnable) = presentation::reference([
            connected,
            prior.is_some(),
            current.is_some(),
            review.is_some(),
            current.is_some_and(|s| {
                s.state == SessionState::NeedsYou || tiles::need(s, home).is_some()
            }),
            draft.reply.is_some(),
            !draft.editable || delivery.is_some(),
        ]);
        let reference = prior.filter(|_| keep).map(|(source, s)| Reference {
            source,
            session: s.id.clone(),
            title: s.title.clone(),
            status: pages::session_status(s),
        });
        let (links, actions) = if matches!(controls.page, 3 | 5 | 6) {
            (Vec::new(), doc.links)
        } else {
            (doc.links, Vec::new())
        };
        let mut view = Overview {
            visits: Default::default(),
            reference,
            pinnable,
            delivery,
            layout,
            requests,
            reveal,
            workers,
            worker,
            mission: mission.map(|m| m.id.clone()),
            links,
            actions,
            balances,
            destinations,
            controls,
            conversation,
            launch,
            question,
            permission,
            review,
            style: state.style[..8].try_into().ok()?,
            composer: [state.style[8], state.style[9]],
            connected,
            draft,
            query: list.words.to_owned(),
            filter,
            filters,
            waiting: list.waiting,
            rows,
            total,
            selected,
            reader,
        };
        view.visits = self.desktop_visits.offer(self, &view);
        Some(view)
    }

    fn watch_desktop(&mut self, mut rows: Vec<String>, reader: Option<String>) {
        rows.sort_unstable();
        let detail = reader.is_some();
        // Only the first session gets a full transcript. Keep the short
        // excerpts in the visible sidebar when a reader opens beside it.
        let mut sessions: Vec<_> = reader.iter().cloned().collect();
        rows.retain(|id| {
            if reader.as_ref() == Some(id) {
                return false;
            }
            let session = self
                .home
                .session(id)
                .or_else(|| self.parts[Which::Sessions as usize].closed_session(id));
            if session.is_some_and(tiles::needs_excerpt) {
                sessions.push(id.clone());
                return false;
            }
            true
        });
        self.watch(InView {
            drafts: self.replies.protected_sessions(),
            detail,
            sessions,
            rows,
        });
    }

    fn leave_surface(&mut self) {
        self.watch_desktop(Vec::new(), None);
        self.targets = Default::default();
        self.shown_at = None;
        self.before = None;
        self.by_daemon = true;
        self.stale = true;
        self.idle.cancel();
        self.reveal.cancel();
        self.prompt_returned = self.prompt_returned.map(|_| Since::Pending);
        self.came_back = self.came_back.map(|_| Since::Pending);
        self.unread = self.unread.map(|_| Since::Pending);
    }
}
impl State {
    fn can_present(&self, screen: &Screen) -> bool {
        screen.can_switch()
            || (self.review.as_ref().is_some_and(review::Review::defaults)
                && self.accepts_defaults(screen))
    }

    // Laying out a hidden terminal would change the focused field
    // and overwrite the window's last viewport receipt.
    fn prepare(&self, screen: &mut Screen) {
        if !self.requested || !self.can_present(screen) {
            screen.prepare();
        } else if self.visible && screen.connected() && !screen.missed {
            let cx = screen.cx(Which::Sessions);
            let sessions = &mut screen.parts[Which::Sessions as usize];
            if let Some(request) = sessions.wants(&screen.home, &cx) {
                screen.ask(Which::Sessions, request);
            }
        }
    }

    fn current(&self, screen: &Screen) -> bool {
        self.requested && self.visible && self.can_present(screen) && self.view.is_some()
    }

    fn available(&self, screen: &Screen) -> presentation::Availability {
        presentation::Availability {
            active: self.current(screen),
            connected: screen.connected() && !screen.missed,
            editable: self.review.as_ref().is_none_or(review::Review::writing)
                && self.view.as_ref().is_some_and(|v| v.draft.editable),
            reviewed: self.has_permission(screen.ms),
        }
    }

    fn check_frame(&self, screen: &Screen, frame: u64) -> Result<&Overview, &'static str> {
        self.check_control(screen, frame, presentation::Control::Frame)
    }

    fn check_control(
        &self,
        screen: &Screen,
        frame: u64,
        control: presentation::Control,
    ) -> Result<&Overview, &'static str> {
        let Some(view) = self.view.as_ref() else {
            return Err("closed");
        };
        if !self.available(screen).accepts(control, frame, self.frame)
            || Some(view) != screen.desktop_overview(self).as_ref()
        {
            return Err("stale");
        }
        Ok(view)
    }

    fn edit(
        &mut self,
        screen: &mut Screen,
        revision: u64,
        mut apply: impl FnMut(&mut crate::cursor::Field) -> bool,
    ) -> Result<(), &'static str> {
        if !self
            .available(screen)
            .accepts(presentation::Control::Document, revision, self.revision)
        {
            return Err("stale");
        }
        let draft = &self.view.as_ref().ok_or("closed")?.draft;
        if let Some(review) = &self.review {
            if review.answer_draft(screen).as_ref() != Some(draft)
                || !review.write(screen, &mut apply)
            {
                return Err("destination");
            }
        } else if draft != &screen.desktop_draft() {
            return Err("destination");
        } else if let Some(id) = &draft.reply {
            if !screen.replies.field().is_some_and(apply) {
                return Err("edit");
            }
            screen.replies.note(id, String::new());
        } else if !screen.parts[Which::Prompt as usize].desktop_edit(&mut apply, &screen.home) {
            return Err("edit");
        }
        screen.stale = true;
        screen.last_key = screen.ms;
        Ok(())
    }

    // [queue.changed] A notification and a reader link have the same
    // destination. Re-resolve the exact version in the current queue.
    fn show_request(
        &mut self,
        screen: &mut Screen,
        version: &(String, String),
    ) -> Result<(), &'static str> {
        if !Opening::present(screen, version) {
            return Err("missing_request");
        }
        let cx = screen.cx(Which::Queue);
        let queue = &mut screen.parts[Which::Queue as usize];
        let inbox = queue.desktop_inbox(&screen.home, &cx);
        let at = Opening::position(&inbox, version, cx.now)?;
        if !queue.desktop_request(&screen.home, &cx, at) {
            return Err("stale");
        }
        self.worker = None;
        self.mission = None;
        self.page = 3;
        screen.last_key = screen.ms;
        screen.stale = true;
        Ok(())
    }

    fn perform(&mut self, screen: &mut Screen, intent: Intent) -> Result<(), &'static str> {
        if self.review.is_some()
            && !(self.review.as_ref().is_some_and(review::Review::writing)
                && matches!(
                    intent,
                    Intent::Replace { .. } | Intent::Undo { .. } | Intent::Preview { .. }
                ))
            && !matches!(
                intent,
                Intent::Exposed { .. }
                    | Intent::Choose { .. }
                    | Intent::Cancel { .. }
                    | Intent::Confirm { .. }
                    | Intent::Resize { .. }
                    | Intent::Visible { .. }
                    | Intent::Presented { .. }
                    | Intent::Unpin { .. }
                    | Intent::Terminal { .. }
            )
        {
            return Err("review");
        }
        if screen.desktop_composer().is_some()
            && matches!(
                intent,
                Intent::Browse { .. }
                    | Intent::Travel { .. }
                    | Intent::Request { .. }
                    | Intent::Notice { .. }
                    | Intent::Follow { .. }
                    | Intent::Worker { .. }
                    | Intent::Pick { .. }
                    | Intent::Read { .. }
                    | Intent::Search { .. }
                    | Intent::Filter { .. }
            )
        {
            return Err("destination");
        }
        // [queue.first] A window update does not move the selection.
        // The current frame must still show the same request, and hiding
        // Home cancels the pending shortcut even if it returns unchanged.
        let keep_request = matches!(
            intent,
            Intent::Presented { .. }
                | Intent::Unpin { .. }
                | Intent::Resize { .. }
                | Intent::DismissDelivery { .. }
                | Intent::Visible { active: true }
        );
        let explicit = matches!(intent, Intent::Request { .. });
        let selecting = matches!(
            intent,
            Intent::Browse { page: 3, .. } | Intent::Request { .. } | Intent::Follow { .. }
        );
        match intent {
            Intent::CheckReply { frame } => {
                self.check_frame(screen, frame)?;
                if !screen.desktop_check_reply() {
                    return Err("busy");
                }
            }
            Intent::Compose {
                frame,
                revision,
                replying,
                anchor,
                caret,
            } => {
                if revision != self.revision {
                    return Err("stale");
                }
                // Returning switches between existing local drafts. It remains
                // possible without an offer, including during a feed gap.
                let control = if replying {
                    presentation::Control::Frame
                } else {
                    presentation::Control::Return
                };
                let view = self.check_control(screen, frame, control)?;
                if replying && view.conversation.enter {
                    let id = view.selected.as_ref().ok_or("missing")?;
                    if !screen.desktop_select_draft(&view.draft, anchor, caret) {
                        return Err("selection");
                    }
                    screen.read_session(id.clone());
                    if let Some(field) = screen.parts[Which::Prompt as usize].field()
                        && field.text() == view.draft.text
                    {
                        field.desktop_select(anchor, caret);
                    }
                } else if !replying && view.conversation.back {
                    if view.draft.editable
                        && !screen.desktop_select_draft(&view.draft, anchor, caret)
                    {
                        return Err("selection");
                    }
                    screen.desktop_return_to_prompt();
                } else {
                    return Err("destination");
                }
                screen.last_key = screen.ms;
                screen.stale = true;
            }
            // A banner is a request to read. Nothing supplied by the OS
            // selects a response, starts a review, or opens a client.
            Intent::Notice { frame, need, seen } => {
                let view = self.check_frame(screen, frame)?;
                if !view.connected || need.is_empty() || seen.is_empty() {
                    return Err("stale");
                }
                if !view.controls.choices.iter().any(|item| item.page == 3) {
                    return Err("missing_request");
                }
                // [queue.changed] A pane edit can offer a new draft for
                // the same decision. Follow only its advertised evidence.
                // The queue checks the live draft version before selection.
                let item = screen
                    .home
                    .needs
                    .iter()
                    .find(|n| n.id == need && n.review_seen() == seen && !n.waiting_for_info())
                    .ok_or("missing_request")?;
                let opening = Opening {
                    version: queue::version(item),
                    page: self.page,
                    worker: self.worker.clone(),
                    mission: self.mission.clone(),
                    log: self.show_log,
                    previous: view
                        .requests
                        .iter()
                        .find(|r| r.selected)
                        .map(|r| r.version.clone()),
                };
                self.show_request(screen, &opening.version)?;
                self.opening = Some(opening);
            }
            // [queue.changed] Navigation only. Check the displayed frame
            // including the private revision, then resolve the queue order.
            Intent::Follow { frame, index } => {
                use reader::Target;
                let view = self.check_frame(screen, frame)?;
                if !view.connected {
                    return Err("stale");
                }
                let link = view.reader_actions().get(index).ok_or("missing")?;
                match &link.to {
                    Target::Request(version) => {
                        if !view.controls.choices.iter().any(|item| item.page == 3) {
                            return Err("section");
                        }
                        let version = version.clone();
                        self.show_request(screen, &version)?;
                    }
                    Target::Recovery(offer) => {
                        if view.controls.page != 5 {
                            return Err("section");
                        }
                        let kind = review::Kind::Recovery(offer.key);
                        self.review_offer(screen, frame, self.revision, kind)?;
                    }
                    Target::Reopen(offer) => {
                        let offer = offer.clone();
                        self.review_reopen(screen, offer)?;
                    }
                    Target::Address(address) => {
                        let address = address.clone();
                        self.review_address(screen, address)?;
                    }
                    Target::Preference(offer) => {
                        if view.controls.page != 6 {
                            return Err("section");
                        }
                        let kind = review::Kind::Preference(offer.key);
                        self.review_offer(screen, frame, self.revision, kind)?;
                    }
                    Target::ToggleLog => self.show_log = !self.show_log,
                    Target::Missions => self.mission = None,
                    Target::Mission(id) => {
                        if !view.controls.choices.iter().any(|item| item.page == 4) {
                            return Err("section");
                        }
                        self.mission = Some(id.clone());
                        self.worker = None;
                        self.page = 4;
                    }
                    Target::Worker(worker) => self.worker = Some(worker.clone()),
                }
            }
            Intent::Request { frame, index } => {
                let view = self.check_frame(screen, frame)?;
                if !view.connected || view.controls.page != 3 || index >= view.requests.len() {
                    return Err("missing");
                }
                let cx = screen.cx(Which::Queue);
                if !screen.parts[Which::Queue as usize].desktop_request(&screen.home, &cx, index) {
                    return Err("stale");
                }
                screen.last_key = screen.ms;
                screen.stale = true;
            }
            Intent::Worker { frame, index } => {
                let view = self.check_frame(screen, frame)?;
                if !view.connected || !view.controls.choices.iter().any(|item| item.page == 4) {
                    return Err("section");
                }
                self.worker = Some(view.workers.get(index).ok_or("missing")?.worker.clone());
            }
            Intent::Travel { frame, forward } => self.travel(screen, frame, forward)?,
            Intent::Browse { frame, page } => {
                let view = self.check_frame(screen, frame)?;
                if !view.controls.choices.iter().any(|item| item.page == page) {
                    return Err("section");
                }
                self.worker = None;
                self.mission = None;
                self.page = page;
            }
            Intent::Pick {
                frame,
                revision,
                index,
            } => {
                if !self.available(screen).accepts(
                    presentation::Control::Document,
                    revision,
                    self.revision,
                ) {
                    return Err("stale");
                }
                let item = self
                    .check_frame(screen, frame)?
                    .destinations
                    .get(index)
                    .ok_or("destination")?;
                let cx = screen.cx(Which::Prompt);
                if !screen.parts[Which::Prompt as usize].desktop_pick(item, &screen.home, &cx) {
                    return Err("destination");
                }
                screen.stale = true;
                screen.last_key = screen.ms;
            }
            Intent::Review {
                frame,
                revision,
                kind,
            } => self.review_offer(screen, frame, revision, kind)?,
            Intent::Exposed { frame, key, area } => self.exposed(screen, frame, &key, area)?,
            Intent::Choose { frame, key, index } => self.choose(screen, frame, &key, index)?,
            Intent::Preview { frame, key } => self.preview_answer(screen, frame, &key)?,
            Intent::Cancel { key } => {
                let review = self
                    .review
                    .as_ref()
                    .filter(|r| r.matches(&key))
                    .ok_or("changed")?;
                if review.defaults() {
                    if review.saving() || !self.current(screen) || !review.still_current(screen) {
                        return Err("changed");
                    }
                    // The terminal's Later path leaves the setup list and
                    // focuses the current prompt. No save goes to the daemon.
                    screen.return_to_prompt();
                }
                self.review = None;
            }
            Intent::Confirm { frame, key } => self.confirm(screen, frame, &key)?,
            Intent::Overview {
                width,
                zoom,
                compact,
            } => {
                self.style = presentation::style(width, zoom, compact).ok_or("size")?;
                self.compact = compact;
                if screen.known && !screen.can_switch() && !self.accepts_defaults(screen) {
                    return Err("busy");
                }
                self.requested = true;
                if let Some((id, _, _)) = screen.desktop_composer() {
                    self.selected = Some(id.into());
                    self.filter = 0;
                    self.page = 1;
                } else if screen.focus == Which::Queue && screen.open.is_none() {
                    self.page = 3;
                }
                screen.leave_surface();
            }
            Intent::Resize {
                width,
                zoom,
                compact,
            } => {
                if let Some(review) = &mut self.review {
                    review.unshow();
                    // The host may already have reported the new geometry.
                    // Even with unchanged typography and zero coverage it
                    // needs a new frame to send another receipt. Invalidate
                    // old receipts before processing the next input.
                    self.frame += 1;
                    self.changed = true;
                }
                self.style = presentation::style(width, zoom, compact).ok_or("size")?;
                self.compact = compact;
            }
            Intent::DismissDelivery { frame } => {
                if self.check_frame(screen, frame)?.delivery.is_none()
                    || !screen
                        .desktop_delivery
                        .as_ref()
                        .is_some_and(delivery::Ticket::dismissible)
                {
                    return Err("stale");
                }
                screen.desktop_delivery = None;
            }
            Intent::Visible { active } => {
                if self.visible != active {
                    if !active {
                        // An unfinished answer is a draft. App switching
                        // revokes disclosure, never the field or its focus.
                        if let Some(review) =
                            self.review.as_mut().filter(|r| r.writing() || r.defaults())
                        {
                            review.unshow();
                            self.frame += 1;
                            self.changed = true;
                        } else {
                            self.review = None;
                        }
                    }
                    self.visible = active;
                    screen.leave_surface();
                }
                self.acknowledged = active && !self.requested;
            }
            Intent::Presented {
                frame,
                rows,
                reader,
                request,
            } => {
                let view = self.check_frame(screen, frame)?;
                if rows.len() > 512
                    || (request.is_some() && request != view.reveal)
                    || (view.review.is_some() && !rows.is_empty())
                    || (!rows.is_empty()
                        && !view
                            .rows
                            .windows(rows.len())
                            .any(|part| part.iter().map(|row| &row.id).eq(rows.iter())))
                    || (reader.is_some() && reader.as_deref() != view.reading())
                {
                    return Err("viewport");
                }
                // A checked receipt is proof the host consumed this frame.
                self.opening = None;
                // [queue.first] A covered reader or an older host can
                // report the session viewport without showing a request.
                if request.is_some()
                    && let Some(version) = self.reveal.take()
                {
                    screen.open_question(&version);
                }
                screen.watch_desktop(rows, reader);
            }
            Intent::Filter { frame, section } => {
                let view = self.check_frame(screen, frame)?;
                if !view.filters.iter().any(|f| f.index == section) {
                    return Err("section");
                }
                self.filter = section;
            }
            Intent::Search { query } => {
                if !self.current(screen) || query.len() > 512 || query.chars().any(char::is_control)
                {
                    return Err("search");
                }
                let cx = screen.cx(Which::Sessions);
                if !screen.parts[Which::Sessions as usize].desktop_search(&query, &screen.home, &cx)
                {
                    return Err("search");
                }
                if query.is_empty() {
                    screen.searching = false;
                }
                screen.last_key = screen.ms;
                screen.stale = true;
            }
            Intent::Pin { frame } => {
                let view = self.check_frame(screen, frame)?;
                if !view.pinnable {
                    return Err("unavailable");
                }
                let id = view.selected.as_ref().ok_or("missing")?;
                let s = screen.home.session(id).ok_or("missing")?;
                screen.desktop_pin = Some(Pin {
                    source: frame,
                    id: id.clone(),
                    started: s.started,
                });
            }
            Intent::Unpin { source } => {
                // A closing window cannot remove a newer reference.
                screen.desktop_pin.take_if(|pin| pin.source == source);
            }
            Intent::Read { frame, session } => {
                let view = self.check_frame(screen, frame)?;
                if let Some(id) = &session
                    && !view.rows.iter().any(|r| &r.id == id)
                {
                    return Err("missing");
                }
                if let Some(id) = &session {
                    let cx = screen.cx(Which::Sessions);
                    screen.parts[Which::Sessions as usize].go_to(id, &screen.home, &cx);
                }
                self.worker = None;
                self.page = u8::from(session.is_some());
                self.selected = session;
            }
            Intent::Replace {
                revision,
                anchor,
                caret,
                insert,
                typing,
            } => {
                if insert.len() > (1 << 20)
                    || insert
                        .chars()
                        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
                {
                    return Err("text");
                }
                self.edit(screen, revision, |field| {
                    field.desktop_replace(anchor, caret, &insert, typing)
                })?;
            }
            Intent::Undo { revision, redo } => {
                self.edit(screen, revision, |field| field.desktop_history(redo))?;
            }
            Intent::Terminal {
                frame,
                revision,
                anchor,
                caret,
                route,
            } => {
                if !self.available(screen).accepts(
                    presentation::Control::Return,
                    revision,
                    self.revision,
                ) {
                    return Err("stale");
                }
                let view = self.view.as_ref().ok_or("closed")?;
                if !matches!(route, Route::Resume) {
                    self.check_frame(screen, frame)?;
                }
                if !view.draft.editable && !matches!(route, Route::Resume) {
                    return Err("busy");
                }
                if matches!(route, Route::Session) && view.selected.is_none() {
                    return Err("missing");
                }
                if view.draft.reply.is_some() && !matches!(route, Route::Resume) {
                    return Err("destination");
                }
                if matches!(route, Route::Requests)
                    && self
                        .review
                        .as_ref()
                        .is_some_and(|r| !r.still_current(screen))
                {
                    return Err("changed");
                }
                let route = if view.draft.answer.is_some() {
                    if !matches!(route, Route::Resume | Route::Requests)
                        || !self.review.as_ref().is_some_and(|review| {
                            review.answer_draft(screen).as_ref() == Some(&view.draft)
                                && review
                                    .write(screen, &mut |field| field.desktop_select(anchor, caret))
                        })
                    {
                        return Err("destination");
                    }
                    Route::Requests
                } else {
                    if view.draft.editable
                        && !screen.desktop_select_draft(&view.draft, anchor, caret)
                    {
                        return Err("selection");
                    }
                    route
                };
                let review = self.review.take();
                screen.leave_surface();
                match route {
                    Route::Resume => {}
                    Route::Prompt => screen.move_to(Which::Prompt),
                    Route::Session => {
                        let id = view.selected.clone().unwrap();
                        if screen.home.session(&id).is_some() {
                            screen.read_session(id);
                        } else {
                            // Closed history requires a distinct terminal action
                            // to reopen it. Here we only select its row.
                            screen.move_to(Which::Sessions);
                            let cx = screen.cx(Which::Sessions);
                            screen.parts[Which::Sessions as usize].go_to(&id, &screen.home, &cx);
                        }
                    }
                    Route::Requests => {
                        // check_frame matched the entire ordered (id, seen) list.
                        // Entering Queue from another part starts at an edge.
                        // Jump back to the checked request without arming an answer.
                        screen.move_to(Which::Queue);
                        if !review.as_ref().is_some_and(|r| r.resume_answer(screen))
                            && let Some(item) = view.requests.iter().find(|item| item.selected)
                        {
                            let cx = screen.cx(Which::Queue);
                            screen.parts[Which::Queue as usize].go_to(
                                &item.version.0,
                                &screen.home,
                                &cx,
                            );
                        }
                    }
                    Route::Missions => screen.move_to(Which::Missions),
                    Route::Usage => screen.move_to(Which::Usage),
                    Route::Setup => screen.done(
                        Which::Prompt,
                        super::Did::And(super::Then::Focus(Which::Setup)),
                    ),
                    Route::Keys => screen.done(Which::Prompt, super::Did::And(super::Then::Keys)),
                }
                self.requested = false;
                self.acknowledged = false;
            }
        }
        if !keep_request {
            self.reveal = None;
        }
        if selecting && self.page == 3 && screen.connected() && !screen.missed {
            let cx = screen.cx(Which::Queue);
            let inbox = screen.parts[Which::Queue as usize].desktop_inbox(&screen.home, &cx);
            if inbox.can_select
                && let Some(need) = inbox.items.get(inbox.selected)
                && !matches!(inbox.question, Some(queue::QuestionStatus::Opening))
                && (explicit || !screen.reveal.tried(need))
                && queue::reveal_button(need, screen.now).is_some()
            {
                self.reveal = Some(queue::version(need));
            }
        }
        Ok(())
    }

    /// Receipts are one way. An unchanged view never asks for another receipt.
    fn apply(&mut self, screen: &mut Screen, request: Request) {
        if request.v != VERSION || request.epoch != self.epoch {
            return;
        }
        let receipt = matches!(
            request.intent,
            Intent::Presented { .. } | Intent::Exposed { .. }
        );
        if receipt {
            // A question receipt can operate a client. Defer it until
            // this turn's navigation and daemon updates have arrived.
            // A later covered viewport supersedes an uncovered one.
            if let Intent::Presented { request: shown, .. } = &request.intent {
                self.pending_question = None;
                if shown.is_some() {
                    if self.pending_navigation.is_none() {
                        self.pending_question = Some(request.intent);
                    }
                    return;
                }
            }
            let _ = self.handle(screen, request.intent);
        } else if request.id > self.last_ack {
            self.last_ack = request.id;
            self.opening = None;
            // A daemon update can arrive in this same turn before the
            // acknowledgement. Resolve reader targets against the view we
            // are about to publish. A superseding intent retires the click.
            let displaced = self.pending_navigation.take().is_some();
            self.error = match request.intent {
                nav @ (Intent::Notice { .. }
                | Intent::Request { .. }
                | Intent::Follow { .. }
                | Intent::Travel { .. }) => {
                    self.pending_question = None;
                    self.pending_navigation = Some(nav);
                    None
                }
                intent => {
                    let selecting = matches!(intent, Intent::Browse { page: 3, .. });
                    let error = self.handle(screen, intent).err();
                    if displaced && (!selecting || error.is_some()) {
                        self.reveal = None;
                    }
                    error
                }
            };
            self.changed = true;
        }
    }

    fn update(&mut self, screen: &mut Screen) -> Option<Vec<u8>> {
        if self.current(screen) && screen.desktop_composer().is_none() {
            screen.return_unsent();
        }
        // A terminal frame may already have opened Setup before the
        // first native overview. Its cached panel would otherwise keep
        // the prompt read-only until the terminal draws another frame.
        if self.requested && screen.open == Some(Which::Setup) && !screen.starting() {
            screen.sync_open_part();
        }
        self.sync_defaults(screen);
        self.expire(screen);
        let can_present = self.requested && self.can_present(screen);
        if self.requested && screen.known && !can_present {
            self.requested = false;
            // Setup may have arrived before the very first overview. In
            // that case the host is still displaying the active terminal.
            self.acknowledged = self.visible && self.view.is_none();
            self.error = Some("busy");
            self.changed = true;
            screen.leave_surface();
        }
        // Even reselecting the same request needs a fresh receipt.
        // Validate the click before retiring the old view's shortcut.
        // A rejected ordinary link has no effect on other links in
        // that document. Only a banner or an outstanding client shortcut
        // needs to invalidate a receipt for an otherwise identical view.
        let clicked = matches!(self.pending_navigation, Some(Intent::Notice { .. }))
            || (self.pending_navigation.is_some() && self.reveal.is_some());
        if let Some(intent) = self.pending_navigation.take() {
            self.error = self.handle(screen, intent).err();
            if self.error.is_some() {
                self.reveal = None;
            }
        } else if let Some(receipt) = self.pending_question.take() {
            let _ = self.handle(screen, receipt);
        }
        if let Some(opening) = self.opening.take() {
            if self.current(screen) && screen.connected() && !screen.missed && opening.live(screen)
            {
                self.opening = Some(opening);
            } else {
                self.page = opening.page;
                self.worker = opening.worker;
                self.mission = opening.mission;
                self.show_log = opening.log;
                if self.page == 3
                    && !opening.previous.is_some_and(|old| {
                        Opening::selected(screen, &old) || self.show_request(screen, &old).is_ok()
                    })
                {
                    self.page = 0;
                }
                self.error = Some("missing_request");
                self.changed = true;
            }
        }
        let next = if can_present {
            screen.desktop_visits.begin(self.frame + 1);
            let mut projection = screen.desktop_overview(self);
            // Rebuild once with the underlying reader's controls after a
            // live update withdrew the action the person was reviewing.
            if self.review.is_some()
                && projection
                    .as_ref()
                    .is_some_and(|view| view.review.is_none())
            {
                self.review = None;
                self.error = Some("changed");
                self.changed = true;
                projection = screen.desktop_overview(self);
            }
            if projection.is_none() {
                self.requested = false;
                self.acknowledged = self.visible && self.view.is_none();
                self.error = Some("unavailable");
                self.changed = true;
                screen.leave_surface();
            }
            projection
        } else {
            None
        };
        if next.is_none() {
            screen.desktop_visits = Default::default();
        }
        if next.as_ref().is_none_or(|v| v.reference.is_none()) {
            screen.desktop_pin = None;
        }
        if next.as_ref().is_none_or(|v| v.reveal.is_none()) {
            self.reveal = None;
        }
        if self.view != next || self.frame == 0 || clicked {
            if self.view.as_ref().map(|v| &v.draft) != next.as_ref().map(|v| &v.draft) {
                self.revision += 1;
            }
            self.frame += 1;
            if let Some(view) = &next {
                self.page = view.controls.page;
                self.worker.clone_from(&view.worker);
                if view.mission.is_none() || view.mission != self.mission {
                    self.show_log = false;
                }
                self.mission.clone_from(&view.mission);
                self.selected.clone_from(&view.selected);
                if !view.connected
                    || view.review.is_some()
                    || self.view.as_ref().is_none_or(|v| {
                        v.controls.page != view.controls.page
                            || v.worker != view.worker
                            || v.mission != view.mission
                            || v.selected != view.selected
                            || v.filter != view.filter
                            || v.query != view.query
                    })
                {
                    screen.watch_desktop(Vec::new(), None);
                }
            }
            self.view = next;
            self.changed = true;
        }
        if self.view.is_some() || !self.visible {
            // leave_surface invalidates the layout on return. Don't leave
            // a missed frame or expired word deadline spinning while away.
            screen.stale = false;
            screen.ticked = false;
            screen.words_due.take_if(|at| *at <= screen.ms);
        }
        if !std::mem::take(&mut self.changed) {
            return None;
        }
        let packet = Packet {
            v: VERSION,
            epoch: &self.epoch,
            frame: self.frame,
            revision: self.revision,
            ack: self.last_ack,
            error: self.error,
            overview: self.view.as_ref(),
        };
        Some(serde_json::to_vec(&packet).expect("desktop data contains only strings and numbers"))
    }
}

/// The runner calls this alongside the existing painter. An ordinary terminal
/// has no channel and follows exactly the original path.
pub(crate) struct Desktop {
    writer: Option<Writer>,
    state: State,
}

impl Desktop {
    pub(crate) fn new(files: Option<(File, File)>, events: Sender<Event>) -> Self {
        let writer = files.map(|pair| Writer::connect(pair, events));
        let mut state = State::default();
        if writer.is_some() {
            state.epoch = crate::prompt::new_key();
            // Bind the optional receipt display to this validated views
            // pipe. Older hosts hand off to the terminal after sending.
            state.setup = std::env::var_os("VAPOR_DESKTOP_VIEWS").is_some_and(|id| {
                !id.is_empty() && std::env::var_os("VAPOR_DESKTOP_SETUP").as_ref() == Some(&id)
            });
            state.receipts = std::env::var_os("VAPOR_DESKTOP_VIEWS").is_some_and(|id| {
                !id.is_empty() && std::env::var_os("VAPOR_DESKTOP_DELIVERY").as_ref() == Some(&id)
            });
        }
        Self { writer, state }
    }

    pub(crate) fn handle(&mut self, screen: &mut Screen, msg: Message, ms: u64) -> Instant {
        screen.ms = ms;
        if self.writer.is_some() {
            match msg.request {
                Some(request) => self.state.apply(screen, request),
                None => self.disconnect(screen),
            }
        }
        msg.at
    }

    fn disconnect(&mut self, screen: &mut Screen) {
        // The inherited descriptors survive for a replacement program.
        // Closing a duplicate alone cannot notify the host. A blank line
        // retires this channel before we return to the terminal.
        if let Some(writer) = self.writer.take() {
            writer.send(Vec::new());
        }
        self.state = State::default();
        screen.leave_surface();
    }

    pub(crate) fn prepare(&self, screen: &mut Screen) {
        if self.writer.is_none() || self.state.visible {
            self.state.prepare(screen);
        } else {
            screen.watch_desktop(Vec::new(), None);
        }
    }

    pub(crate) fn update(&mut self, screen: &mut Screen) {
        if let Some(writer) = &self.writer
            && let Some(bytes) = self.state.update(screen)
            && !writer.send(bytes)
        {
            self.disconnect(screen);
        }
    }

    pub(crate) fn wake_at(&self, ms: u64) -> Option<u64> {
        self.state.review.as_ref()?.wake(ms)
    }

    pub(crate) fn terminal(&self) -> bool {
        self.writer.is_none() || self.state.visible && self.state.view.is_none()
    }

    pub(crate) fn shown(&self) -> bool {
        self.writer.is_none() || self.terminal() && self.state.acknowledged
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        keys::Input,
        link::FromDaemon,
        sample,
        screen::{self, Effect},
        view::{Code, Key},
    };
    use vapor_proto::home::{HomeChange, HomeEvent, HomeRequest, MissionState};

    mod address;
    mod answers;
    mod conversation;
    mod defaults;
    mod preferences;
    mod questions;
    mod receipts;
    mod recovery;
    mod reference;
    mod reopen;
    mod visits;

    fn open() -> (Screen, State) {
        let mut screen = Screen::new(screen::parts(), None, None);
        screen.clock(sample::NOW, 0);
        screen.resize(144, 42);
        screen.daemon(
            FromDaemon::Event(HomeEvent::All(Box::new(sample::busy()))),
            0,
        );
        screen.learned(0);
        screen.settle(1000);
        let mut state = State {
            visible: true,
            epoch: "first".into(),
            receipts: true,
            ..State::default()
        };
        state
            .handle(
                &mut screen,
                Intent::Overview {
                    width: 1164,
                    zoom: 100,
                    compact: false,
                },
            )
            .unwrap();
        state.update(&mut screen).unwrap();
        assert!(state.view.as_ref().unwrap().draft.editable);
        (screen, state)
    }

    fn replace(s: &mut Screen, state: &mut State, anchor: usize, caret: usize, part: &str) {
        let revision = state.revision;
        state
            .handle(
                s,
                Intent::Replace {
                    revision,
                    anchor,
                    caret,
                    insert: part.to_owned(),
                    typing: false,
                },
            )
            .unwrap();
        state.update(s).unwrap();
        assert!(state.revision > revision);
    }

    fn page_text(screen: &Screen, section: u8, connected: bool) -> String {
        let paragraphs = if section == 4 {
            let active = screen.listed_missions();
            screen
                .mission_document(active.first().copied(), connected, false)
                .rows
        } else {
            screen
                .desktop_page(section, connected, false, &mut Vec::new())
                .unwrap()
                .rows
        };
        paragraphs
            .into_iter()
            .map(|p| p.text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    // [screen.widths] [sessions.open] [queue.changed] A link can only select
    // the request displayed by this reader. It cannot submit either draft.
    #[test]
    fn the_selected_reader_leads_with_the_result_and_links_only_its_own_request() {
        let (mut screen, mut state) = open();
        replace(&mut screen, &mut state, 0, 0, "Keep this draft");
        let need = &screen.home.needs[1];
        let id = need.session.clone().unwrap();
        let prompt = need.text.clone();
        let s = screen
            .home
            .sessions
            .iter_mut()
            .find(|s| s.id == id)
            .unwrap();
        s.summary = "**Linux passed.**".into();
        s.folder = "/repo/build".into();
        state.update(&mut screen);
        state
            .handle(
                &mut screen,
                Intent::Read {
                    frame: state.frame,
                    session: Some(id),
                },
            )
            .unwrap();
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        let words = |text: &str| {
            view.reader
                .iter()
                .position(|p| p.text.contains(text))
                .unwrap()
        };
        assert!(words("Linux passed.") < words("/repo/build"));
        assert!(words(&prompt) < words("/repo/build"));
        let data = serde_json::to_value(view).unwrap();
        assert_eq!(data["links"][0]["label"], "Review request");
        assert_eq!(data["links"][0].as_object().unwrap().len(), 2);
        let go = |frame| {
            serde_json::from_value(serde_json::json!({"op":"follow","frame":frame,"index":0}))
                .unwrap()
        };
        let stale = state.frame;
        screen.home.needs[1].seen.push('x');
        assert!(state.handle(&mut screen, go(stale)).is_err());
        state.update(&mut screen);
        assert_ne!(state.frame, stale);
        screen.effects();
        state.handle(&mut screen, go(state.frame)).unwrap();
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert_eq!(view.controls.page, 3);
        let choice = view.requests.iter().find(|n| n.selected).unwrap();
        assert_eq!(choice.version, crate::queue::version(&screen.home.needs[1]));
        assert_eq!(view.draft.text, "Keep this draft");
        assert!(view.review.is_none());
        assert!(
            !screen
                .effects()
                .iter()
                .any(|e| matches!(e, Effect::Ask(_, HomeRequest::Answer { .. })))
        );
    }

    // [screen.select] Only structured tool output can color a failed line.
    #[test]
    fn the_reader_keeps_source_offsets_and_refreshes_changed_passages() {
        let (mut screen, _) = open();
        let s = screen.home.sessions[0].clone();
        screen.home.recent = vec![
            serde_json::from_value(serde_json::json!({
                "session": s.id, "seq":1, "more":false,
                "moments":[
                    {"at":sample::NOW,"kind":"said","text":"🍇\n# Details\n\nFailed  **test**"},
                    {"at":sample::NOW,"kind":"edited","text":"a.rs","lines":[
                        {"kind":"removed","text":"α"}, {"kind":"added","text":"β"}
                    ]},
                    {"at":sample::NOW,"kind":"ran","text":"# heading","lines":[
                        {"kind":"plain","text":"+ ignore"}, {"kind":"failed","text":"exit 1"}
                    ]}
                ]
            }))
            .unwrap(),
        ];
        let first = screen
            .session_document(&s, None, true, true, &[], None)
            .unwrap();
        let shown = |rows: &[presentation::Paragraph]| {
            rows.iter()
                .flat_map(|p| {
                    p.runs.iter().map(move |&[a, b, style]| {
                        (style, p.text[a as usize..b as usize].to_owned())
                    })
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            shown(&first.rows),
            [
                (1, "# Details".to_owned()),
                (5, "**test**".to_owned()),
                (7, "- α".to_owned()),
                (6, "+ β".to_owned()),
                (8, "Failed  exit 1".to_owned()),
            ]
        );
        let again = screen
            .session_document(&s, None, true, true, &first.rows, None)
            .unwrap();
        assert_eq!(first.rows, again.rows);
        screen.home.recent[0].moments[0].text = "🧩 `cargo`".into();
        let changed = screen
            .session_document(&s, None, true, true, &first.rows, None)
            .unwrap();
        assert_eq!(shown(&changed.rows)[0], (4, "`cargo`".to_owned()));
    }

    // [sessions.open] A finished result has exactly one answer. A stale
    // preview or an unreadable record cannot supply its summary.
    #[test]
    fn native_finished_list_waits_for_the_same_result_as_the_reader() {
        let (mut screen, _) = open();
        let mut s = screen.home.sessions[0].clone();
        s.state = SessionState::Done;
        s.place = vapor_proto::home::Place::Nowhere;
        s.summary = "Tests passed.".into();
        s.summary_at = Some(100);
        screen.home.needs.clear();
        screen.home.recent.clear();
        let item = |screen: &Screen| {
            let home = &screen.home;
            let list = screen.parts[Which::Sessions as usize]
                .desktop_sessions(home)
                .unwrap();
            row(&s, &list, home, &screen.cx(Which::Sessions))
        };
        let pending = item(&screen);
        assert!(pending.excerpt.is_none() && pending.summary.is_empty());
        screen.home.recent.push(
            serde_json::from_value(serde_json::json!({
                "session": s.id, "seq":1,
                "turn":{"start":0, "asked_at":120, "answered":true},
                "moments":[{"at":130,"kind":"said","text":"Tests failed.\n\nSee CI."}]
            }))
            .unwrap(),
        );
        let pinned = item(&screen);
        assert!(pinned.summary.is_empty());
        assert_eq!(pinned.excerpt.unwrap().text, "Tests failed.");
        screen.home.recent.clear();
        assert_eq!(item(&screen), pending);
    }

    // [sessions.open] A finished result has exactly one answer.
    #[test]
    fn native_finished_results_wait_for_the_pinned_answer() {
        let (mut screen, _) = open();
        let mut s = screen.home.sessions[0].clone();
        s.state = SessionState::Done;
        s.place = vapor_proto::home::Place::Nowhere;
        s.summary = "Ready to ship.".into();
        screen.home.needs.clear();
        screen.home.recent.clear();
        let read = |screen: &Screen| {
            screen
                .session_document(&s, None, false, true, &[], None)
                .unwrap()
                .rows
                .into_iter()
                .map(|p| p.text)
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(!read(&screen).contains(&s.summary));
        screen.home.recent.push(
            serde_json::from_value(serde_json::json!({
                "session": s.id, "seq":1, "more":true,
                "moments":[{"at":sample::NOW,"kind":"said","text":"Unverified result."}]
            }))
            .unwrap(),
        );
        let shown = read(&screen);
        assert!(
            !shown.contains(&s.summary) && !shown.contains("Unverified"),
            "{shown}"
        );
        let r = &mut screen.home.recent[0];
        r.more = false;
        r.moments[0].text = "Both jobs passed.".into();
        let shown = read(&screen);
        assert!(shown.find(&s.summary).unwrap() < shown.find("Both jobs passed.").unwrap());

        // A digest with an older request time must not lead the pinned answer.
        let r = &mut screen.home.recent[0];
        r.moments[0].text = "The build failed.".into();
        r.turn = Some(vapor_proto::home::RecentTurn {
            start: 0,
            asked_at: Some(sample::NOW - 10),
            answered: true,
        });
        s.summary_at = Some(sample::NOW - 20);
        let doc = screen
            .session_document(&s, None, false, true, &[], None)
            .unwrap();
        assert!(!doc.rows.iter().any(|p| p.text.contains(&s.summary)));
        assert!(doc.rows.iter().any(|p| p.text == "The build failed."));
    }

    // [missions.list] [sessions.count] The overview and the Missions
    // page use the same order even when the earliest check changes.
    #[test]
    fn native_lists_update_in_place() {
        let (mut screen, mut state) = open();
        let ids = |state: &State| {
            let view = state.view.as_ref().unwrap();
            let sessions = view.rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
            let missions = view
                .links
                .iter()
                .filter_map(|link| match &link.to {
                    reader::Target::Mission(id) => Some(id.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            (sessions, missions)
        };
        let before = ids(&state);
        assert!(before.0.len() > 1 && before.1.len() > 1);
        let mut home = screen.home.clone();
        home.missions[0].state = MissionState::Resting;
        home.missions[0].next_check = Some(sample::NOW + 86_400);
        home.missions[2].state = MissionState::Working;
        home.sessions[0].state = SessionState::Done;
        home.version += 1;
        screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 2000);
        state.update(&mut screen);
        assert_eq!(ids(&state), before);
        state.page = 4;
        state.update(&mut screen);
        assert!(ids(&state).1.starts_with(&before.1));
    }

    // [missions.list] [queue.changed] Identical text must not redirect a link.
    #[test]
    fn overview_links_follow_the_item_that_supplied_the_heading() {
        let (mut screen, mut state) = open();
        for m in &mut screen.home.missions {
            m.title = "Same heading".into();
        }
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        let go = |index| Intent::Follow {
            frame: state.frame,
            index,
        };
        let items = screen.listed_missions();
        let name = items[1].id.clone();
        let target = reader::Target::Mission(name.clone());
        let index = view
            .links
            .iter()
            .position(|link| link.to == target)
            .unwrap();
        let request = reader::Target::Request(queue::version(&screen.home.needs[0]));
        assert!(view.links.iter().any(|link| link.to == request));
        state.handle(&mut screen, go(index)).unwrap();
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert_eq!(view.controls.page, 4);
        assert_eq!(view.mission.as_ref(), Some(&name));
    }

    // [missions.list] [queue.changed] [screen.guard]
    #[test]
    fn mission_summaries_open_individually_and_keep_the_question_close() {
        let (mut screen, mut state) = open();
        let home = &mut screen.home;
        let m = &mut home.missions[1];
        m.status = "**Build 17 passed.**".into();
        m.brief = "Run the shipping tests.".into();
        m.folder = "/repo/shipping".into();
        m.state = vapor_proto::home::MissionState::NeedsYou;
        home.needs[1].mission = Some(m.id.clone());
        home.needs[1].text = "Release build 17?".into();
        state.page = 4;
        state.update(&mut screen);
        let list = state.view.as_ref().unwrap();
        let has = |view: &Overview, word: &str| view.reader.iter().any(|p| p.text.contains(word));
        assert!(has(list, "Build 17 passed.") && has(list, "Release build 17?"));
        assert!(!has(list, "/repo/shipping"));
        let action = |state: &State, label: &str| {
            let view = serde_json::to_value(state.view.as_ref().unwrap()).unwrap();
            let index = view["links"]
                .as_array()
                .unwrap()
                .iter()
                .position(|link| link["label"] == label)
                .unwrap();
            serde_json::from_value(
                serde_json::json!({"op":"follow","frame":state.frame,"index":index}),
            )
            .unwrap()
        };
        state
            .handle(&mut screen, action(&state, "Details"))
            .unwrap();
        state.update(&mut screen);
        let detail = state.view.as_ref().unwrap();
        assert!(has(detail, "Run the shipping tests.") && has(detail, "/repo/shipping"));
        assert!(!has(detail, &screen.home.missions[0].title));
        assert!(
            detail
                .reader
                .iter()
                .take(5)
                .any(|p| p.text.contains("Release build 17?"))
        );
        state
            .handle(&mut screen, action(&state, "Review request"))
            .unwrap();
        state.update(&mut screen);
        assert!(
            state
                .view
                .as_ref()
                .unwrap()
                .requests
                .iter()
                .any(|r| r.selected && r.label.contains("Release build 17?"))
        );
    }

    // [missions.wait] [sessions.count]
    #[test]
    fn a_worker_waiting_for_usage_is_grouped_with_work_but_described_as_waiting() {
        use vapor_proto::home::{Role, SessionState};
        let (mut screen, _) = open();
        let home = &mut screen.home;
        home.missions.truncate(1);
        let row = &mut home.sessions[0];
        let mission = &mut home.missions[0];
        row.title = "Check links".into();
        row.role = Some(Role::Worker);
        row.mission = Some(mission.id.clone());
        mission.workers = vec![row.id.clone()];
        for until in [
            None,
            Some(sample::NOW - 1),
            Some(sample::NOW),
            Some(sample::NOW + 600),
        ] {
            screen.home.sessions[0].state = SessionState::WaitingForUsage { until };
            let options = pages::workers(&screen.home, screen.listed_missions());
            let choice = options
                .iter()
                .find(|c| c.worker.session == screen.home.sessions[0].id)
                .unwrap();
            assert!(choice.label.ends_with("Waiting for usage"));
            let reader = screen
                .session_document(
                    &screen.home.sessions[0],
                    Some(&choice.worker),
                    false,
                    true,
                    &[],
                    None,
                )
                .unwrap()
                .rows;
            assert!(reader[1].text.ends_with("Waiting for usage"));
            assert_eq!(screen.home.sessions[0].section(), SessionSection::Working);
            for online in [false, true] {
                let page = page_text(&screen, 4, online);
                assert!(page.contains("Check links  ·  Waiting for usage"), "{page}");
                assert!(!page.contains("Check links  ·  Working"));
            }
        }
        screen.home.sessions[0].state = SessionState::Working;
        assert!(page_text(&screen, 4, true).contains("Check links  ·  Working"));
        screen.home.sessions[0].mission = Some("another".into());
        let page = page_text(&screen, 4, true);
        assert!(page.contains("Worker details unavailable"));
        assert!(!page.contains("Check links"));
    }

    // [missions.wait] [missions.stop] [screen.guard]
    #[test]
    fn a_mission_shows_its_workers_and_only_a_check_it_can_still_make() {
        use vapor_proto::home::{MissionState, ReportPause};
        let (mut screen, mut state) = open();
        let home = &mut screen.home;
        home.missions.truncate(1);
        let row = home.sessions.first_mut().unwrap();
        row.title = "Fix the layout".into();
        let mission = &mut home.missions[0];
        row.role = Some(vapor_proto::home::Role::Worker);
        row.mission = Some(mission.id.clone());
        mission.workers = vec![row.id.clone(), "missing-private-identifier".into()];
        mission.waiting = vec!["Waiting on the layout".into()];
        mission.next_check = Some(sample::NOW + 3600);
        mission.state = MissionState::Paused;
        mission.failed = false;
        mission.report_pause = Some(ReportPause::Limited);
        state.update(&mut screen);
        let preview = state.view.as_ref().unwrap();
        assert!(
            preview
                .reader
                .iter()
                .any(|p| p.text.contains("paused at report time, stop limit reached"))
        );
        let text = page_text(&screen, 4, true);
        assert!(text.contains("stop limit reached") && text.contains("Fix the layout"));
        assert!(text.contains("Waiting on the layout"));
        assert!(
            text.contains("Worker details unavailable")
                && !text.contains("missing-private-identifier")
        );
        assert!(!text.contains("Next check"));
        screen.home.missions[0].state = MissionState::WaitingForUsage {
            until: Some(sample::NOW + 600),
        };
        let text = page_text(&screen, 4, true);
        assert!(text.contains("Usage expected") && !text.contains("Next check"));
        assert!(!page_text(&screen, 4, false).contains("Usage expected"));
        screen.home.missions[0].state = MissionState::Resting;
        assert!(page_text(&screen, 4, true).contains("Next check"));
        assert!(!page_text(&screen, 4, false).contains("Next check"));
        screen.home.missions[0].state = MissionState::Archived;
        assert!(page_text(&screen, 4, true).contains("No current missions."));
    }

    // [screen.select] [sessions.open]
    #[test]
    fn a_worker_reader_cannot_take_over_the_selection_draft_or_another_mission() {
        use vapor_proto::home::{MissionState, Role};
        let (mut screen, mut state) = open();
        replace(&mut screen, &mut state, 0, 0, "Leave my draft here");
        let revision = state.revision;
        let selected = state.view.as_ref().unwrap().rows[0].id.clone();
        let worker = |frame, index| Intent::Worker { frame, index };
        assert!(state.handle(&mut screen, worker(state.frame, 0)).is_err());
        state
            .handle(
                &mut screen,
                Intent::Read {
                    frame: state.frame,
                    session: Some(selected.clone()),
                },
            )
            .unwrap();
        state.update(&mut screen);
        let missions = |frame| Intent::Browse { frame, page: 4 };
        state.handle(&mut screen, missions(state.frame)).unwrap();
        state.update(&mut screen);
        screen.effects();
        let entries = &state.view.as_ref().unwrap().workers;
        let index = entries
            .iter()
            .position(|item| item.worker.session == "m0-w0")
            .unwrap();
        let count = entries.len();
        assert!(
            state
                .handle(&mut screen, worker(state.frame, count))
                .is_err()
        );
        let frame = state.frame;
        let reorder = |screen: &mut Screen| {
            screen
                .home
                .missions
                .iter_mut()
                .find(|m| m.id == "m0")
                .unwrap()
                .workers
                .reverse()
        };
        reorder(&mut screen);
        assert!(state.handle(&mut screen, worker(frame, index)).is_err());
        reorder(&mut screen);
        state.handle(&mut screen, worker(frame, index)).unwrap();
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert_eq!(view.reading(), Some("m0-w0"));
        assert_eq!(view.reader[0].text, "Fix the resize test");
        assert!(!view.conversation.enter);
        let seen = |frame, id: &str| Intent::Presented {
            frame,
            rows: Vec::new(),
            reader: Some(id.into()),
            request: None,
        };
        assert!(
            state
                .handle(&mut screen, seen(state.frame, &selected))
                .is_err()
        );
        state
            .handle(&mut screen, seen(state.frame, "m0-w0"))
            .unwrap();
        assert_eq!(screen.look.wanted.selected(), Some("m0-w0"));
        screen.home.recent.push(
            serde_json::from_value(serde_json::json!({
                "session":"m0-w0", "seq":2, "moments":[
                    {"at":1, "kind":"ran","text":"Previous command"},
                    {"at":2, "kind":"said","text":"The timeout is fixed."}
                ]
            }))
            .unwrap(),
        );
        reorder(&mut screen);
        state.update(&mut screen);
        assert_eq!(state.view.as_ref().unwrap().reading(), Some("m0-w0"));
        let rows = &state.view.as_ref().unwrap().reader;
        let position = |text: &str| rows.iter().position(|p| p.text == text).unwrap();
        assert!(position("The timeout is fixed.") < position("Previous command"));
        assert_eq!(
            rows.iter()
                .filter(|p| p.text == "The timeout is fixed.")
                .count(),
            1
        );
        state.handle(&mut screen, missions(state.frame)).unwrap();
        state.update(&mut screen);
        assert!(screen.look.wanted.selected().is_none());
        assert!(state.worker.is_none());
        reorder(&mut screen);
        state.update(&mut screen);
        state
            .handle(&mut screen, worker(state.frame, index))
            .unwrap();
        state.update(&mut screen);
        screen
            .home
            .sessions
            .iter_mut()
            .find(|s| s.id == "m0-w0")
            .unwrap()
            .role = Some(Role::Chat);
        state.update(&mut screen);
        assert!(state.worker.is_none());
        assert!(
            state
                .view
                .as_ref()
                .unwrap()
                .workers
                .iter()
                .all(|w| w.worker.session != "m0-w0")
        );
        screen
            .home
            .missions
            .iter_mut()
            .find(|m| m.id == "m0")
            .unwrap()
            .state = MissionState::Archived;
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert!(view.workers.iter().all(|w| w.worker.mission != "m0"));
        assert_eq!(view.selected, Some(selected));
        assert_eq!(view.draft.text, "Leave my draft here");
        assert_eq!(state.revision, revision);
        no_writes(&mut screen);
    }

    // [usage.forecast] [screen.widths]
    #[test]
    fn stale_and_signed_out_readings_cannot_look_like_current_quota() {
        use vapor_proto::home::{LoginState, Outlook};
        let (mut screen, _) = open();
        let usage = &mut screen.home.usage;
        usage.clients.truncate(1);
        usage.logins.truncate(1);
        let login = &mut usage.logins[0];
        login.windows.truncate(1);
        login.windows[0].left = 83;
        login.windows[0].resets = Some(sample::NOW + 1200);
        login.read = Some(sample::NOW);
        login.state = LoginState::SignedOut;
        let c = &mut usage.clients[0];
        c.left = Some(61);
        for outlook in [Outlook::NoneUsable, Outlook::NotRead, Outlook::NotSetUp] {
            c.outlook = outlook;
            let snapshot = pages::Balance::new(c, true);
            assert!(snapshot.left.is_none());
            assert_eq!(snapshot.label, "Last read 61%");
        }
        c.outlook = Outlook::NoneUsable;
        let text = page_text(&screen, 5, true);
        assert!(text.contains("Signed out") && text.contains("Last read 83%"));
        assert!(!text.contains("83% left") && !text.contains("Resets "));
        screen.home.usage.logins[0].state = LoginState::Ready;
        screen.home.usage.clients[0].outlook = Outlook::Depleted {
            at: sample::NOW,
            resets: None,
            to_claim: 0,
        };
        let ready = page_text(&screen, 5, true);
        assert!(ready.contains("83% left") && ready.contains("Resets "));
        assert!(ready.contains("Status  ·  Sessions paused"));
        let offline = page_text(&screen, 5, false);
        assert!(offline.contains("Last read 83%") && !offline.contains("Resets "));
        screen.home.usage.logins[0].read = Some(sample::NOW - 3600);
        let old = page_text(&screen, 5, true);
        assert!(old.contains("Stale reading") && old.contains("Last read 83%"));
        assert!(!old.contains("83% left"));
        screen.home.usage.logins[0].windows[0].left = 255;
        assert!(page_text(&screen, 5, true).contains("Unknown"));
    }

    // [screen.widths]
    #[test]
    fn split_and_compact_views_agree_about_an_unavailable_or_stale_balance() {
        use vapor_proto::home::Outlook;
        let (mut screen, mut state) = open();
        let client = screen.home.usage.clients.first_mut().unwrap();
        client.left = Some(41);
        client.outlook = Outlook::Stale { read: 1 };
        let name = client.client.name();
        state.update(&mut screen);
        let first = &state.view.as_ref().unwrap().balances[0];
        assert_eq!(first.label, "Last read 41%");
        assert!(first.left.is_none());
        state
            .handle(
                &mut screen,
                Intent::Resize {
                    width: 480,
                    zoom: 100,
                    compact: true,
                },
            )
            .unwrap();
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert!(view.balances.is_empty());
        assert!(
            view.reader
                .iter()
                .any(|line| line.text.contains(name) && line.text.contains("Last read 41%"))
        );
        screen.home.usage.clients[0].left = None;
        state.update(&mut screen);
        assert!(
            state
                .view
                .as_ref()
                .unwrap()
                .reader
                .iter()
                .any(|p| p.text.contains("Unknown"))
        );
    }

    // [missions.list] [screen.select]
    #[test]
    fn worker_choices_follow_the_mission_list_without_moving_an_open_reader() {
        let (mut screen, mut state) = open();
        replace(&mut screen, &mut state, 0, 0, "Keep my draft");
        let frame = state.frame;
        state
            .handle(&mut screen, Intent::Browse { frame, page: 4 })
            .unwrap();
        state.update(&mut screen);
        let frame = state.frame;
        assert_eq!(state.view.as_ref().unwrap().workers[0].worker.mission, "m0");
        screen.home.missions[1].state = MissionState::NeedsYou;
        let worker = |frame| Intent::Worker { frame, index: 0 };
        assert!(state.handle(&mut screen, worker(frame)).is_err());
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert_eq!(view.workers[0].worker.mission, "m1");
        let text = view
            .reader
            .iter()
            .map(|p| p.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.find("Move billing").unwrap() < text.find("Keep the test").unwrap());
        state.handle(&mut screen, worker(state.frame)).unwrap();
        state.update(&mut screen);
        screen.home.missions[1].state = MissionState::Paused;
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert_eq!(view.workers[0].worker.mission, "m0");
        assert_eq!(view.reading(), Some("m1-w0"));
        assert_eq!(view.draft.text, "Keep my draft");
        no_writes(&mut screen);
    }

    // [missions.list] Both native hosts read the same paragraphs from Home.
    #[test]
    fn mission_summary_in_the_overview_tracks_new_reports_and_the_actual_state() {
        let (mut screen, state) = open();
        let overview = |screen: &Screen| {
            screen
                .desktop_overview(&state)
                .unwrap()
                .reader
                .into_iter()
                .map(|p| p.text)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let text = overview(&screen);
        assert!(text.contains("Six answered today, none left."), "{text}");
        let issues_first = |text: &str| {
            text.find("Answer new issues").unwrap() < text.find("Translate the help").unwrap()
        };
        assert!(issues_first(&text));
        assert!(text.contains("scheduled") && text.contains("w1") && text.contains("problem"));
        assert!(!text.contains("Six issues need a reply"));
        assert!(!text.contains("Write the upgrade guide"));

        let issues = &mut screen.home.missions[2];
        issues.status = "Waiting for the count.".into();
        issues.summary.status_first = true;
        let text = overview(&screen);
        assert!(text.contains("Waiting for the count.") && !text.contains("Six answered"));
        screen.home.missions[2].summary.incomplete = true;
        let text = overview(&screen);
        assert!(text.contains("History incomplete") && !text.contains("Waiting for the count."));

        let issues = &mut screen.home.missions[2];
        issues.state = MissionState::Paused;
        issues.status.clear();
        issues.summary = Default::default();
        issues.brief = "Check the new issues.\nDetailed instructions.".into();
        let text = overview(&screen);
        assert!(text.contains("paused") && text.contains("Check the new issues."));
        assert!(!text.contains("Detailed instructions."));
        assert!(issues_first(&text));
        screen.home.missions[2].state = MissionState::Done;
        assert!(overview(&screen).contains("done, still checking"));
        screen.home.missions[2].next_check = None;
        assert!(overview(&screen).contains("brief complete"));
    }

    // [missions.list] [missions.wait] [screen.guard]
    #[test]
    fn mission_summary_keeps_the_report_but_drops_a_disconnected_timer() {
        use vapor_proto::missions::MissionActivity;
        let (mut screen, state) = open();
        let issues = screen.home.missions.remove(2);
        screen.home.missions = vec![issues];
        let overview = |screen: &Screen| {
            screen
                .desktop_overview(&state)
                .unwrap()
                .reader
                .into_iter()
                .map(|p| p.text)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let row = &mut screen.home.missions[0];
        row.state = MissionState::Resting;
        row.next_check = Some(sample::NOW + 600);
        row.summary.activity = Some(MissionActivity::Landing);
        let online = overview(&screen);
        assert!(online.contains("landing · check in 10m"), "{online}");
        assert!(online.contains("Six answered today"));
        assert!(page_text(&screen, 4, true).contains("Next check"));
        screen.missed_feed();
        let saved = overview(&screen);
        assert!(!saved.contains("check in 10m"), "{saved}");
        assert!(saved.contains("landing") && saved.contains("Six answered today"));
        let page = page_text(&screen, 4, false);
        assert!(!page.contains("Next check") && page.contains("w1 result #4"));
        no_writes(&mut screen);
    }

    fn open_mission_detail(index: usize) -> (Screen, impl Fn(&Screen) -> String) {
        let (mut screen, mut state) = open();
        let frame = state.frame;
        state
            .handle(&mut screen, Intent::Browse { frame, page: 4 })
            .unwrap();
        state.mission = Some(screen.home.missions[index].id.clone());
        let text = move |screen: &Screen| {
            let view = screen.desktop_overview(&state).unwrap();
            assert_eq!(view.mission, state.mission);
            assert_eq!(view.controls.page, 4);
            view.reader
                .into_iter()
                .map(|p| p.text)
                .collect::<Vec<_>>()
                .join("\n")
        };
        (screen, text)
    }

    // [missions.reserve] Extra capacity belongs below the latest report.
    #[test]
    fn a_mission_shows_the_forecast_after_the_report_while_the_offer_lasts() {
        use vapor_proto::missions::{ScaleBy, Scaling};
        let (mut screen, text) = open_mission_detail(0);
        let mission = &mut screen.home.missions[0];
        mission.status = "The failing test passes on Linux.".into();
        mission.summary.scalable = Some(Scaling::Offered {
            count: 1,
            by: ScaleBy::Earlier,
            until: sample::NOW + 300,
        });
        screen.home.settings.rows.clear();
        let shown = text(&screen);
        let report = shown.find("passes on Linux").unwrap();
        let offer = shown.find("an earlier pass").unwrap();
        assert!(
            report < offer && offer < shown.find("no setting").unwrap(),
            "{shown}"
        );
        screen.clock(sample::NOW + 300, 0);
        let expired = text(&screen);
        assert!(expired.contains("passes on Linux"));
        assert!(!expired.contains("an earlier pass") && !expired.contains("no setting"));
    }

    // [missions.list] Browsing the native Missions page must preserve the
    // unread reports, their order, and the earlier manager's next step.
    #[test]
    fn mission_summary_in_the_native_missions_page_keeps_evidence_and_requests() {
        use vapor_proto::missions::{MissionReview, ObjectiveStep, ObjectiveSummary};
        let (mut screen, text) = open_mission_detail(2);
        let issues = &mut screen.home.missions[2];
        issues.summary.review = Some(MissionReview {
            at: sample::NOW - 480,
            seq: Some(2),
            brief_revision: 1,
            read_through: 1,
            headline: issues.status.clone(),
        });
        issues.summary.objectives = Some(ObjectiveSummary {
            done: 2,
            remaining: 1,
            waiting: 1,
            uncertain: 0,
            step: Some(ObjectiveStep {
                key: "responses".into(),
                evidence: "The inbox was rescanned.".into(),
                next: "Check the public replies.".into(),
                changed_at: sample::NOW - 480,
                unchanged: 2,
            }),
        });
        let page = text(&screen);
        assert!(
            page.contains("w1 result #4") && page.contains("w1 problem #3"),
            "{page}"
        );
        assert!(
            page.lines()
                .any(|line| line.contains("w1 result #4") && line.contains("Six answered today"))
        );
        assert!(page.contains("Status without these reports · Six issues need a reply"));
        let offset = |needle: &str| page.find(needle).unwrap();
        assert!(offset("w1 result #4") < offset("w1 problem #3"));
        assert!(offset("w1 problem #3") < offset("Status without these reports"));
        assert!(offset("Status without these reports") < offset("Six issues need a reply"));
        assert_eq!(page.matches("Six answered today, none left.").count(), 1);
        assert!(page.contains("Manager review #2") && page.contains("read through #1"));
        assert!(page.contains("Next for responses") && page.contains("Check the public replies."));
        assert!(page.contains("Same evidence for 2 manager checks"));
        assert!(page.contains("scheduled") && !page.contains("Write the upgrade guide"));

        let issues = &mut screen.home.missions[2];
        issues.summary.status_first = true;
        issues.status = "Check limit reached.".into();
        let warning = text(&screen);
        assert!(
            warning.find("Check limit reached.").unwrap() < warning.find("w1 result #4").unwrap()
        );
        let issues = &mut screen.home.missions[2];
        issues.summary.incomplete = true;
        let gap = text(&screen);
        assert!(gap.contains("History incomplete") && !gap.contains("Six answered today"));
        let issues = &mut screen.home.missions[2];
        issues.state = MissionState::Paused;
        issues.summary = Default::default();
        issues.next_check = None;
        screen.home.needs[0].mission = Some(issues.id.clone());
        screen.home.needs[0].text = "Private choice from another pane".into();
        let paused = text(&screen);
        assert!(paused.contains("paused, needs you") && paused.contains("Private choice"));
        let list = screen.mission_document(None, true, false);
        assert!(
            list.rows
                .iter()
                .any(|p| p.text.contains("paused, needs you"))
        );
        assert!(!list.rows.iter().any(|p| p.text.contains("Private choice")));
        screen.home.needs.clear();
        assert!(text(&screen).contains("paused") && !text(&screen).contains("paused, needs you"));
        no_writes(&mut screen);
    }

    // [missions.list] The service spells out worker names in the log.
    // The full diagnostic stays there, even beside a same-second message.
    #[test]
    fn mission_summary_in_the_native_missions_page_does_not_repeat_the_log() {
        use vapor_proto::home::LogKind;
        let (mut screen, read) = open_mission_detail(2);
        let issues = &mut screen.home.missions[2];
        issues.log[0].by = "Worker 1".into();
        let page = read(&screen);
        assert_eq!(page.matches("Six answered today, none left.").count(), 1);
        assert!(!page.contains("One worker is fixing two screen tests."));
        let build = page_text(&screen, 4, true);
        assert_eq!(
            build
                .matches("One worker is fixing two screen tests.")
                .count(),
            1
        );

        let issues = &mut screen.home.missions[2];
        issues.log.remove(0);
        issues.summary.latest = issues.summary.earlier.take();
        issues.log[0].by = "Worker 1".into();
        let problem = read(&screen);
        assert!(
            problem.contains("See log entry 3.") && !problem.contains("The first check timed out.")
        );
        screen.home.missions[2].log[0].by = "Worker 2".into();
        assert!(read(&screen).contains("The first check timed out."));
        let log = &mut screen.home.missions[2].log[0];
        log.kind = LogKind::Message;
        log.by = "Worker 1".into();
        log.text = "Check the revised plan.".into();
        assert!(read(&screen).contains("Check the revised plan."));
        no_writes(&mut screen);
    }

    // [missions.list] A worker's diagnostics stay out of the summary. Only
    // opening the log shows them, without losing the mission or the draft.
    #[test]
    fn the_log_opens_only_for_the_current_mission() {
        let (mut screen, mut state) = open();
        replace(&mut screen, &mut state, 0, 0, "Keep this draft");
        state.page = 4;
        state.mission = Some("m2".into());
        state.update(&mut screen);
        let action = |state: &State, name: &str| {
            let view = serde_json::to_value(state.view.as_ref().unwrap()).unwrap();
            let index = view["links"]
                .as_array()
                .unwrap()
                .iter()
                .position(|link| link["label"] == name)
                .unwrap();
            Intent::Follow {
                frame: state.frame,
                index,
            }
        };
        let shows = |state: &State, text: &str| {
            state
                .view
                .as_ref()
                .unwrap()
                .reader
                .iter()
                .any(|p| p.text.contains(text))
        };
        let failure = "The first check timed out.";
        assert!(!shows(&state, failure));
        let old = action(&state, "Show log");
        state
            .handle(&mut screen, action(&state, "Show log"))
            .unwrap();
        state.update(&mut screen);
        assert!(shows(&state, failure));
        state
            .handle(&mut screen, action(&state, "Hide log"))
            .unwrap();
        state.update(&mut screen);
        assert!(shows(&state, "w1 result #4") && !shows(&state, failure));
        assert!(state.handle(&mut screen, old).is_err());
        assert_eq!(state.view.as_ref().unwrap().draft.text, "Keep this draft");
        no_writes(&mut screen);
    }

    // [missions.list] An elapsed estimate does not prove that usage returned.
    #[test]
    fn mission_summary_in_the_reader_keeps_an_elapsed_usage_wait() {
        let (mut screen, read) = open_mission_detail(0);
        screen.home.missions.truncate(1);
        for at in [sample::NOW - 120, sample::NOW] {
            let row = &mut screen.home.missions[0];
            row.state = MissionState::WaitingForUsage { until: Some(at) };
            row.next_check = Some(at);
            let page = read(&screen);
            assert!(
                page.contains("waits for usage") && !page.contains("waits until now"),
                "{page}"
            );
            assert!(page.contains("Waiting for a new usage reading."));
            assert!(!page.contains("Check due") && !page.contains("Next check"));
            let offline = page_text(&screen, 4, false);
            assert!(offline.contains("waits for usage"));
            assert!(!offline.contains("new usage reading") && !offline.contains("Check due"));
            screen.home.missions[0].state = MissionState::Resting;
            assert!(read(&screen).contains("Check due now"));
            assert!(!page_text(&screen, 4, false).contains("Check due"));
        }
        no_writes(&mut screen);
    }

    // [screen.select] [screen.guard]
    #[test]
    fn a_multiline_edit_and_undo_follow_one_home_across_presentations() {
        let (mut screen, mut state) = open();
        // Empty history is ordinary. Refusing it would lock the native editor.
        for redo in [false, true] {
            let revision = state.revision;
            state
                .handle(&mut screen, Intent::Undo { revision, redo })
                .unwrap();
            state.update(&mut screen);
            assert_eq!(state.revision, revision);
        }
        let text = "a👩🏽‍💻e\u{301}b";
        replace(&mut screen, &mut state, 0, 0, text);
        let revision = state.revision;
        let bad = Intent::Replace {
            revision,
            anchor: 5,
            caret: 16,
            insert: "x".into(),
            typing: false,
        };
        assert!(state.handle(&mut screen, bad).is_err());
        replace(&mut screen, &mut state, 16, 1, "café\n更新");
        assert_eq!(
            state.view.as_ref().unwrap().draft.text,
            "acafé\n更新e\u{301}b"
        );
        assert!(
            state
                .handle(
                    &mut screen,
                    Intent::Undo {
                        revision,
                        redo: false
                    }
                )
                .is_err()
        );
        state
            .handle(
                &mut screen,
                Intent::Undo {
                    revision: state.revision,
                    redo: false,
                },
            )
            .unwrap();
        state.update(&mut screen);
        assert_eq!(state.view.as_ref().unwrap().draft.text, text);
        assert_eq!(screen.shown_at, None);
        assert!(
            screen
                .effects()
                .into_iter()
                .all(|e| matches!(e, Effect::Ask(_, HomeRequest::Look { .. })))
        );
        state
            .handle(
                &mut screen,
                Intent::Terminal {
                    frame: state.frame,
                    revision: state.revision,
                    anchor: 16,
                    caret: 1,
                    route: Route::Resume,
                },
            )
            .unwrap();
        state.update(&mut screen);
        assert!(state.view.is_none());
        assert_eq!(
            screen.parts[Which::Prompt as usize]
                .field()
                .unwrap()
                .selected(),
            Some("👩🏽‍💻")
        );
        screen.frame();
        screen.input(
            Input::Key(Key {
                shift: true,
                ..Key::plain(Code::Undo)
            }),
            2_000,
        );
        screen.frame();
        assert_eq!(
            screen.parts[Which::Prompt as usize].field().unwrap().text(),
            "acafé\n更新e\u{301}b"
        );
    }

    // [sessions.search] [sessions.open]
    #[test]
    fn duplicate_titles_gain_context_without_reordering_search_results() {
        let (screen, _) = open();
        let mut sessions = screen.home.sessions[..5].to_vec();
        for (s, (id, folder)) in sessions.iter_mut().zip([
            ("beta", "/work/β/api"),
            ("main", "/work/α/api"),
            ("alpha", "/work/α/api"),
            ("other", "/work/α/web"),
            ("solo", "/work/β/api"),
        ]) {
            s.title = "Review".into();
            s.id = id.into();
            s.folder = folder.into();
            s.branch = None;
            s.state = SessionState::Working;
        }
        sessions[0].state = SessionState::Closed;
        sessions[4].title = "Different".into();
        let list = screen.parts[Which::Sessions as usize]
            .desktop_sessions(&screen.home)
            .unwrap();
        let sessions: Vec<_> = sessions.iter().collect();
        let mut rows: Vec<_> = sessions
            .iter()
            .map(|s| row(s, &list, &screen.home, &screen.cx(Which::Sessions)))
            .collect();
        context::decorate(&mut rows, &sessions, false, true);
        assert_eq!(
            rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["beta", "main", "alpha", "other", "solo"]
        );
        assert_eq!(rows[0].context.as_deref(), Some("β/api"));
        assert!(rows[1].context.as_ref().unwrap().contains("α/api"));
        assert_ne!(rows[1].context, rows[2].context);
        assert_eq!(rows[3].context.as_deref(), Some("web"));
        assert!(rows[4].context.is_none());
        assert_eq!(rows[0].cues & 1, 0);
        assert_eq!(rows[1].cues & 1, 1);
        assert_eq!(rows[2].cues & 1, 0);
        context::decorate(&mut rows, &sessions, true, true);
        assert!(rows.iter().all(|r| r.cues & 1 == 0));
        assert!(rows[..4].iter().all(|r| r.cues & 4 != 0));
    }

    // [sessions.search] [sessions.open]
    #[test]
    fn recovered_mission_chats_keep_distinct_names_in_both_orders() {
        let (screen, _) = open();
        let mut first = screen.home.sessions[0].clone();
        first.id = "m-01234567-chat".into();
        let mut next = first.clone();
        next.id.push_str("-2");
        let list = screen.parts[Which::Sessions as usize]
            .desktop_sessions(&screen.home)
            .unwrap();
        for sessions in [[&first, &next], [&next, &first]] {
            let mut rows =
                sessions.map(|s| row(s, &list, &screen.home, &screen.cx(Which::Sessions)));
            context::decorate(&mut rows, &sessions, false, true);
            for (row, s) in rows.iter().zip(sessions) {
                assert!(row.context.as_ref().unwrap().ends_with(&s.id));
                assert_eq!(row.id, s.id);
            }
            assert_ne!(rows[0].context, rows[1].context);
        }
    }

    // [sessions.search] [sessions.open]
    #[test]
    fn the_section_menu_filters_existing_matches_without_moving_the_draft() {
        let (mut screen, mut state) = open();
        replace(&mut screen, &mut state, 0, 0, "Keep me");
        let revision = state.revision;
        let view = state.view.as_ref().unwrap();
        let all: Vec<_> = view.rows.iter().map(|r| r.id.clone()).collect();
        let wanted: Vec<_> = view
            .rows
            .iter()
            .filter(|r| r.status == "Needs you")
            .map(|r| r.id.clone())
            .collect();
        let other = view
            .rows
            .iter()
            .find(|r| r.status != "Needs you")
            .unwrap()
            .id
            .clone();
        assert!(!wanted.is_empty());
        assert_eq!(view.filters[0].count as usize, all.len());
        assert_eq!(view.filters[1].count as usize, wanted.len());
        let filter = |frame, section| Intent::Filter { frame, section };
        let read = |frame| Intent::Read {
            frame,
            session: Some(other.clone()),
        };
        assert_eq!(
            state.handle(&mut screen, filter(state.frame, 255)),
            Err("section")
        );
        state.handle(&mut screen, read(state.frame)).unwrap();
        state.update(&mut screen).unwrap();
        let old = state.frame;
        state.handle(&mut screen, filter(old, 1)).unwrap();
        state.update(&mut screen).unwrap();
        let view = state.view.as_ref().unwrap();
        assert_eq!(view.filter, 1);
        assert_eq!(
            view.rows.iter().map(|r| &r.id).collect::<Vec<_>>(),
            wanted.iter().collect::<Vec<_>>()
        );
        assert!(view.selected.is_none());
        assert!(!view.controls.session());
        assert_eq!(state.handle(&mut screen, read(state.frame)), Err("missing"));
        assert_eq!(state.handle(&mut screen, filter(old, 0)), Err("stale"));
        state
            .handle(
                &mut screen,
                Intent::Search {
                    query: "no such match 39172840".into(),
                },
            )
            .unwrap();
        state.update(&mut screen).unwrap();
        let view = state.view.as_ref().unwrap();
        assert!(view.rows.is_empty());
        assert_eq!(
            view.filters
                .iter()
                .map(|c| (c.index, c.count))
                .collect::<Vec<_>>(),
            vec![(0, 0), (1, 0)]
        );
        assert_eq!(
            state.handle(&mut screen, filter(state.frame, 2)),
            Err("section")
        );
        state.handle(&mut screen, filter(state.frame, 0)).unwrap();
        state.update(&mut screen).unwrap();
        state
            .handle(
                &mut screen,
                Intent::Search {
                    query: String::new(),
                },
            )
            .unwrap();
        state.update(&mut screen).unwrap();
        let view = state.view.as_ref().unwrap();
        assert_eq!(
            view.rows.iter().map(|r| &r.id).collect::<Vec<_>>(),
            all.iter().collect::<Vec<_>>()
        );
        assert_eq!(revision, state.revision);
        assert_eq!(view.draft.text, "Keep me");
    }

    // [sessions.search] [sessions.open]
    #[test]
    fn one_search_orders_both_views_and_discards_a_late_closed_result() {
        use vapor_proto::home::{Chapter, HomeReply, Place, SessionState};
        let (mut screen, mut state) = open();
        replace(&mut screen, &mut state, 0, 0, "unsent");
        let mut closed = screen.home.sessions[0].clone();
        closed.id = "old".into();
        closed.title = "An older session".into();
        closed.summary.clear();
        closed.mission = None;
        closed.state = SessionState::Closed;
        closed.place = Place::Nowhere;
        let mut numbers = Vec::new();
        for word in ["c", "café"] {
            state
                .handle(&mut screen, Intent::Search { query: word.into() })
                .unwrap();
            state.prepare(&mut screen);
            state.update(&mut screen).unwrap();
            let view = state.view.as_ref().unwrap();
            assert!(view.draft.editable);
            assert_eq!(view.query, word);
            assert!(view.waiting);
            for effect in screen.effects() {
                if let Effect::Ask(number, HomeRequest::FindClosed { words }) = effect {
                    assert_eq!(words, word);
                    numbers.push(number);
                }
            }
            assert!(state.update(&mut screen).is_none());
        }
        assert_eq!(numbers.len(), 2);
        let found = |hit: &str| HomeReply::Found {
            sessions: vec![closed.clone()],
            chapters: vec![Chapter {
                session: closed.id.clone(),
                title: "Notes".into(),
                summary: format!("{} {hit}", "x".repeat(260)),
                number: 1,
                at: sample::NOW,
            }],
        };
        screen.daemon(FromDaemon::Reply(numbers[0], found("late café")), 2000);
        state.update(&mut screen);
        assert!(
            state
                .view
                .as_ref()
                .unwrap()
                .rows
                .iter()
                .all(|r| r.id != "old")
        );
        screen.daemon(FromDaemon::Reply(numbers[1], found("café")), 2010);
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert!(!view.waiting);
        assert_eq!(view.draft.text, "unsent");
        let item = view.rows.iter().find(|r| r.id == "old").unwrap();
        let part = item.excerpt.as_ref().unwrap();
        assert!(part.text.starts_with('…'));
        assert!(part.text.ends_with("café"));
        let [start, end] = part.ranges[0];
        assert_eq!(&part.text[start..end], "café");
        let list = screen.parts[Which::Sessions as usize]
            .desktop_sessions(&screen.home)
            .unwrap();
        assert!(
            list.rows
                .iter()
                .map(|s| &s.id)
                .eq(view.rows.iter().map(|r| &r.id))
        );
        state
            .handle(
                &mut screen,
                Intent::Read {
                    frame: state.frame,
                    session: Some("old".into()),
                },
            )
            .unwrap();
        screen.home.recent.push(
            serde_json::from_value(serde_json::json!({
                "session":"old", "seq":2, "moments":[
                    {"at":1, "kind":"said","text":"An old result."},
                    {"at":2, "kind":"ran","text":"An old command."},
                    {"at":3, "kind":"said","text":"The newest reply."}
                ]
            }))
            .unwrap(),
        );
        state.update(&mut screen);
        let reader = &state.view.as_ref().unwrap().reader;
        assert!(reader.iter().any(|p| p.text == "The newest reply."));
        assert!(!reader.iter().any(|p| p.text.starts_with("An old ")));
        state
            .handle(
                &mut screen,
                Intent::Terminal {
                    frame: state.frame,
                    revision: state.revision,
                    anchor: 0,
                    caret: 0,
                    route: Route::Session,
                },
            )
            .unwrap();
        assert_eq!(screen.focus, Which::Sessions);
        assert!(
            screen
                .effects()
                .into_iter()
                .all(|e| matches!(e, Effect::Ask(_, HomeRequest::Look { .. })))
        );
    }

    // [sessions.search] [screen.select]
    #[test]
    fn native_search_underlines_whole_emoji_and_decomposed_accents() {
        use vapor_core::find::{How, Query};
        for (word, text) in [("e", "e\u{301}"), ("👩", "👩🏽‍💻")] {
            let part = Marked::default()
                .searched(text, Text::Title, &Query::new(word), How::Start)
                .excerpt(false);
            assert_eq!(part.ranges, [[0, text.len()]]);
        }
    }

    // [sessions.live] [screen.fast]
    #[test]
    fn opening_a_reader_keeps_visible_excerpts_and_releases_hidden_ones() {
        let (mut screen, _) = open();
        let ids: Vec<_> = screen
            .home
            .sessions
            .iter_mut()
            .take(3)
            .map(|s| {
                s.state = SessionState::Done;
                s.cut_off = false;
                s.turn_end = None;
                s.summary.clear();
                s.id.clone()
            })
            .collect();
        let reader = Some(ids[1].clone());
        screen.watch_desktop(ids[..2].to_vec(), reader.clone());
        let look = &screen.look.wanted;
        assert_eq!(look.selected(), reader.as_deref());
        assert_eq!(look.sessions, [ids[1].clone(), ids[0].clone()]);
        assert!(look.rows.is_empty());
        screen.watch_desktop(ids[1..].to_vec(), reader);
        assert_eq!(screen.look.wanted.sessions, ids[1..]);
    }

    // [screen.fast] [sessions.open]
    #[test]
    fn only_a_current_viewport_can_request_the_reader_and_a_gap_retires_it() {
        let (mut screen, mut state) = open();
        let frame = state.frame;
        let id = state.view.as_ref().unwrap().rows[0].id.clone();
        state
            .handle(
                &mut screen,
                Intent::Read {
                    frame,
                    session: Some(id.clone()),
                },
            )
            .unwrap();
        state.update(&mut screen);
        let presented = |frame, rows| Intent::Presented {
            frame,
            rows,
            reader: Some(id.clone()),
            request: None,
        };
        assert!(state.handle(&mut screen, presented(frame, vec![])).is_err());
        assert!(
            state
                .handle(
                    &mut screen,
                    presented(state.frame, vec![id.clone(), id.clone()])
                )
                .is_err()
        );
        assert!(screen.look.wanted.is_empty());
        state
            .handle(&mut screen, presented(state.frame, vec![id.clone()]))
            .unwrap();
        assert_eq!(screen.look.wanted.selected(), Some(id.as_str()));
        let effects = screen.effects();
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::Ask(_, HomeRequest::Look { detail: true, .. })))
        );
        let revision = state.revision;
        let mut renamed = screen.home.session(&id).unwrap().clone();
        renamed.title = "Renamed in the background".into();
        let change = HomeChange {
            version: screen.home.version + 1,
            sessions: vec![renamed],
            ..Default::default()
        };
        screen.daemon(
            FromDaemon::Event(HomeEvent::Change(Box::new(change))),
            2_000,
        );
        screen.settle(2_000);
        state.update(&mut screen);
        assert_eq!(state.revision, revision);
        assert_eq!(state.view.as_ref().unwrap().selected.as_ref(), Some(&id));
        screen.missed_feed();
        state.update(&mut screen);
        assert!(
            state
                .handle(&mut screen, presented(state.frame, vec![]))
                .is_err()
        );
        assert!(screen.look.wanted.is_empty());
        assert!(screen.shown_at.is_none());
    }

    // [screen.restart] [screen.guard]
    #[test]
    fn a_retired_host_and_duplicate_undo_cannot_edit_a_draft() {
        let (mut screen, mut state) = open();
        replace(&mut screen, &mut state, 0, 0, "first");
        replace(&mut screen, &mut state, 5, 5, " second");
        let revision = state.revision;
        let request = |epoch: &str| Request {
            v: 1,
            epoch: epoch.to_owned(),
            id: 7,
            intent: Intent::Undo {
                revision,
                redo: false,
            },
        };
        state.apply(&mut screen, request("retired"));
        assert_eq!(state.last_ack, 0);
        state.apply(&mut screen, request("first"));
        state.apply(&mut screen, request("first"));
        state.update(&mut screen);
        assert_eq!(state.view.as_ref().unwrap().draft.text, "first");
        state
            .handle(&mut screen, Intent::Visible { active: false })
            .unwrap();
        assert!(
            state
                .handle(
                    &mut screen,
                    Intent::Undo {
                        revision: state.revision,
                        redo: false
                    }
                )
                .is_err()
        );
        assert!(screen.shown_at.is_none());
    }

    // [sessions.open] [screen.guard]
    #[test]
    fn browsing_keeps_one_draft_and_tracks_only_the_session_being_read() {
        let (mut screen, mut state) = open();
        replace(&mut screen, &mut state, 0, 0, "Return here");
        let revision = state.revision;
        let unavailable = Intent::Browse {
            frame: state.frame,
            page: 2,
        };
        assert!(state.handle(&mut screen, unavailable).is_err());
        let id = state.view.as_ref().unwrap().rows[0].id.clone();
        let seen = |frame| Intent::Presented {
            frame,
            rows: Vec::new(),
            reader: Some(id.clone()),
            request: None,
        };
        state
            .handle(
                &mut screen,
                Intent::Read {
                    frame: state.frame,
                    session: Some(id.clone()),
                },
            )
            .unwrap();
        state.update(&mut screen);
        state.handle(&mut screen, seen(state.frame)).unwrap();
        assert_eq!(screen.look.wanted.selected(), Some(id.as_str()));

        for page in [3, 4, 5, 6, 7, 0, 1, 2] {
            let frame = state.frame;
            state
                .handle(&mut screen, Intent::Browse { frame, page })
                .unwrap();
            state.update(&mut screen);
            assert!(
                state
                    .handle(&mut screen, Intent::Browse { frame, page: 3 })
                    .is_err()
            );
            assert!(screen.look.wanted.selected().is_none());
            let view = state.view.as_ref().unwrap();
            assert_eq!(view.controls.page, page);
            let direct: Vec<_> = view.controls.toolbar.iter().map(|it| it.page).collect();
            if matches!(page, 1 | 2) {
                assert_eq!(direct, [0, 1, 2]);
            } else {
                assert_eq!(direct, [0, 3, 4, 5]);
            }
            assert_eq!(view.selected.as_ref(), Some(&id));
            assert_eq!(view.draft.text, "Return here");
            assert_eq!(state.revision, revision);
            assert!(!view.reader.is_empty());
            if page == 3 {
                assert!(
                    view.reader
                        .iter()
                        .any(|p| p.text.contains(&screen.home.needs[0].text))
                );
            }
            assert_eq!(
                state.handle(&mut screen, seen(state.frame)).is_ok(),
                matches!(page, 1 | 2)
            );
            no_writes(&mut screen);
        }
        state
            .handle(
                &mut screen,
                Intent::Search {
                    query: "no matched sessions anywhere".to_string(),
                },
            )
            .unwrap();
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert_eq!(view.controls.page, 0);
        assert!(view.selected.is_none());
        assert!(screen.look.wanted.selected().is_none());
    }

    // [sessions.open]
    #[test]
    fn the_latest_answer_is_readable_without_scanning_the_command_log() {
        use vapor_proto::home::Moment;
        let mut home = sample::busy();
        let recent = home.recent.first_mut().unwrap();
        let id = recent.session.clone();
        recent.moments = [
            (MomentKind::Said, "older"),
            (MomentKind::Ran, "check"),
            (MomentKind::Said, "newest"),
            (MomentKind::Update, "progress"),
        ]
        .into_iter()
        .map(|(kind, text)| Moment {
            at: sample::NOW,
            kind,
            open: false,
            text: text.into(),
            lines: Vec::new(),
            added: None,
            removed: None,
        })
        .collect();
        let session = home.session(&id).unwrap();
        let answer = reading(&home, session, Transcript::Latest, &[]);
        assert_eq!(answer.len(), 1);
        assert_eq!(answer[0].text, "progress");
        let activity = reading(&home, session, Transcript::Activity, &[]);
        assert_eq!(activity.len(), 4);
        assert!(activity[1].code);
        assert!(!activity[2].code);
    }

    // [prompt.names] [screen.guard]
    #[test]
    fn choices_belong_to_a_specific_frame_and_do_not_rewrite_defaults_or_send() {
        use vapor_proto::home::Cost;
        for group in ["Folder", "Model", "Effort", "Login"] {
            let (mut screen, mut state) = open();
            for model in screen.home.models.iter_mut().flat_map(|r| &mut r.models) {
                model.cost = Some(Cost::for_family(model.family));
            }
            replace(&mut screen, &mut state, 0, 0, "one café");
            let frame = state.frame;
            let revision = state.revision;
            let initial = screen.home.choices.clone();
            let data = serde_json::to_value(&state.view.as_ref().unwrap().destinations).unwrap();
            let options = data.as_array().unwrap();
            let index = options
                .iter()
                .position(|o| o["group"] == group && o["selected"] == false)
                .unwrap_or_else(|| panic!("Missing {group} in {options:?}"));
            assert!(options.iter().all(|o| o.as_object().unwrap().len() == 3));
            let pick = |frame| Intent::Pick {
                frame,
                revision,
                index,
            };
            assert!(state.handle(&mut screen, pick(frame - 1)).is_err());
            assert!(
                state
                    .handle(
                        &mut screen,
                        Intent::Pick {
                            frame,
                            revision,
                            index: options.len()
                        }
                    )
                    .is_err()
            );
            state.handle(&mut screen, pick(frame)).unwrap();
            state.update(&mut screen);
            let view = state.view.as_ref().unwrap();
            assert_eq!(view.draft.text, "one café");
            assert_eq!(screen.home.choices, initial);
            if group == "Folder" {
                assert_eq!(view.draft.folder, "/src/site");
            }
            assert!(state.handle(&mut screen, pick(frame)).is_err());
            no_writes(&mut screen);
        }
    }

    #[test]
    fn an_updated_folder_list_or_price_invalidates_an_open_picker() {
        use vapor_proto::home::Cost;
        let (mut screen, mut state) = open();
        let view = state.view.as_ref().unwrap();
        assert!(!view.destinations.is_empty());
        let intent = Intent::Pick {
            frame: state.frame,
            revision: state.revision,
            index: 0,
        };
        screen.home.choices.folders.clear();
        assert!(state.handle(&mut screen, intent).is_err());
        for model in screen.home.models.iter_mut().flat_map(|r| &mut r.models) {
            model.cost = Some(Cost::PerRequest);
        }
        state.update(&mut screen);
        assert!(state.view.as_ref().unwrap().destinations.is_empty());
        no_writes(&mut screen);
    }

    // [queue.changed] A feed can replace, expire or remove a banner
    // target in the turn between receiving its click and painting the ACK.
    #[test]
    fn a_banner_acknowledges_only_the_still_live_occurrence() {
        for change in 0..5 {
            let (mut screen, mut state) = open();
            let mut wanted = screen.home.needs[1].clone();
            wanted.id = "wanted".into();
            wanted.seen = "first".into();
            wanted.until = None;
            let mut other = wanted.clone();
            other.id = "other".into();
            screen.home.needs = vec![other, wanted];
            state.update(&mut screen);
            screen.effects();
            let frame = state.frame;
            let click = Request {
                v: VERSION,
                epoch: state.epoch.clone(),
                id: state.last_ack + 1,
                intent: Intent::Notice {
                    frame,
                    need: "wanted".into(),
                    seen: "first".into(),
                },
            };
            state.apply(&mut screen, click);
            assert_ne!(state.page, 3);
            match change {
                0 => {
                    screen.home.needs[1].seen = "replacement".into();
                    screen.home.needs[1].text = "A new prompt".into();
                }
                1 => {
                    screen.home.needs.pop();
                }
                2 => screen.home.needs[1].until = Some(screen.cx(Which::Queue).now),
                3 => screen.home.needs[0].id = "wanted".into(),
                _ => {}
            }
            let bytes = state.update(&mut screen).unwrap();
            let packet: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let view = state.view.as_ref().unwrap();
            assert_eq!(packet["ack"], state.last_ack);
            if change < 4 {
                assert!(state.error.is_some());
                assert_ne!(view.controls.page, 3);
            } else {
                assert!(state.error.is_none());
                assert_eq!(view.controls.page, 3);
                assert!(view.requests[1].selected && !view.requests[0].selected);
            }
            assert!(view.review.is_none());
            no_writes(&mut screen);
        }
    }

    // [queue.changed] Intentionally do not let the writer consume the
    // first acknowledgement. Only the replacement can reach the window.
    #[test]
    fn an_unread_banner_frame_cannot_open_a_later_request() {
        for change in 0..4 {
            let (mut screen, mut state) = open();
            let mut wanted = screen.home.needs[1].clone();
            wanted.id = "wanted".into();
            wanted.seen = "original".into();
            wanted.until = None;
            let mut neighbor = wanted.clone();
            neighbor.id = "neighbor".into();
            screen.home.needs = vec![neighbor, wanted];
            replace(&mut screen, &mut state, 0, 0, "My draft");
            state.update(&mut screen);
            screen.effects();
            let initial = state.page;
            let frame = state.frame;
            let next = Arc::new(Mutex::new(None));
            let (wake, _rx) = mpsc::sync_channel(1);
            let writer = Writer {
                next: next.clone(),
                wake,
            };
            let mut desktop = Desktop {
                writer: Some(writer),
                state,
            };
            desktop.state.apply(
                &mut screen,
                Request {
                    v: VERSION,
                    epoch: "first".into(),
                    id: 3,
                    intent: Intent::Notice {
                        frame,
                        need: "wanted".into(),
                        seen: "original".into(),
                    },
                },
            );
            desktop.update(&mut screen);
            assert_eq!(desktop.state.page, 3);
            let shown = desktop.state.frame;
            assert!(shown > frame);
            if change == 3 {
                desktop
                    .state
                    .handle(
                        &mut screen,
                        Intent::Presented {
                            frame: shown,
                            rows: vec![],
                            reader: None,
                            request: None,
                        },
                    )
                    .unwrap();
                assert!(desktop.state.opening.is_none());
            }
            match change {
                1 => {
                    screen.home.needs.remove(1);
                }
                2 => screen.home.needs[1].until = Some(screen.cx(Which::Queue).now),
                _ => {
                    screen.home.needs[1].seen = "replacement".into();
                    screen.home.needs[1].text = "Another request".into();
                }
            }
            desktop.update(&mut screen);
            let data = next.lock().unwrap().take().unwrap();
            let packet: serde_json::Value = serde_json::from_slice(&data).unwrap();
            assert_eq!(packet["ack"], 3);
            assert_eq!(packet["overview"]["draft"]["text"], "My draft");
            if change == 3 {
                assert!(packet["error"].is_null());
                assert_eq!(packet["overview"]["controls"]["page"], 3);
            } else {
                assert_eq!(packet["error"], "missing_request");
                assert_eq!(packet["overview"]["controls"]["page"], initial);
            }
            no_writes(&mut screen);
        }
    }

    // [queue.changed] The banner points to the decision. Copying an answer
    // from the session pane has its own version and its own action.
    #[test]
    fn a_decision_banner_follows_the_evidence_across_pane_edits() {
        let (mut screen, mut state) = open();
        let mut decision = screen.home.needs[1].clone();
        decision.id = "layout".into();
        decision.text = "Which layout?".into();
        decision.seen = vapor_proto::below::pane_version(7, &decision);
        decision.decision = Some(vapor_proto::home::Decision {
            original: Some("1".into()),
            comparison: true,
            requested: false,
        });
        screen.home.needs = vec![screen.home.needs[0].clone(), decision];
        state.update(&mut screen);
        screen.effects();
        let emit = |frame| Intent::Notice {
            frame,
            need: "layout".into(),
            seen: "1".into(),
        };
        state.handle(&mut screen, emit(state.frame)).unwrap();
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert!(view.requests[1].selected && !view.requests[0].selected);
        assert_eq!(
            view.requests[1].version,
            queue::version(&screen.home.needs[1])
        );
        assert!(view.review.is_none());
        no_writes(&mut screen);

        let next = &mut screen.home.needs[1];
        next.seen = vapor_proto::below::pane_version(8, next);
        next.decision.as_mut().unwrap().original = Some("2".into());
        state.update(&mut screen);
        assert!(state.handle(&mut screen, emit(state.frame)).is_err());
        no_writes(&mut screen);
    }

    // [queue.changed] [screen.guard] Banners only select the advertised version.
    #[test]
    fn a_banner_follows_the_request_across_reordering_and_cannot_answer_it() {
        let (mut screen, mut state) = open();
        replace(&mut screen, &mut state, 0, 0, "Keep this prompt");
        let mut target = screen.home.needs[1].clone();
        target.id = "wanted".into();
        target.seen = "first".into();
        target.text = "Only this one".into();
        let emit = |frame, seen: &str| Intent::Notice {
            frame,
            need: "wanted".into(),
            seen: seen.into(),
        };
        let mut other = target.clone();
        other.id = "another".into();
        other.text = "Different item".into();
        screen.home.needs = vec![target, other];
        state.update(&mut screen);
        let stale = state.frame;
        screen.home.needs.swap(0, 1);
        screen.home.needs[1].seen = "replacement".into();
        state.update(&mut screen);
        screen.effects();
        assert!(state.handle(&mut screen, emit(stale, "first")).is_err());
        assert!(
            state
                .handle(&mut screen, emit(state.frame, "first"))
                .is_err()
        );
        assert_ne!(state.page, 3);
        state
            .handle(&mut screen, emit(state.frame, "replacement"))
            .unwrap();
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert_eq!(view.controls.page, 3);
        assert!(view.requests[1].selected && !view.requests[0].selected);
        assert_eq!(view.draft.text, "Keep this prompt");
        assert!(view.review.is_none());
        assert!(view.reader.iter().any(|p| p.text.contains("Only this one")));
        no_writes(&mut screen);

        screen.home.needs.remove(1);
        state.update(&mut screen);
        assert!(
            state
                .handle(&mut screen, emit(state.frame, "replacement"))
                .is_err()
        );
        no_writes(&mut screen);
    }

    // [queue.changed] [screen.guard] Picking a request changes only the terminal's highlight.
    #[test]
    fn a_replaced_question_cannot_inherit_a_request_selection() {
        let (mut screen, mut state) = open();
        replace(&mut screen, &mut state, 0, 0, "Leave my prompt alone");
        let mut question = screen.home.needs[1].clone();
        let vapor_proto::home::Reply::One { answers } = &mut question.reply else {
            unreachable!()
        };
        answers.truncate(2);
        let mut other = question.clone();
        other.id = "different".into();
        other.text = "Which account should I use?".into();
        screen.home.needs = vec![question, other.clone()];
        state.update(&mut screen);
        let select = |frame, index| Intent::Request { frame, index };
        assert!(state.handle(&mut screen, select(state.frame, 1)).is_err());
        state
            .handle(
                &mut screen,
                Intent::Browse {
                    frame: state.frame,
                    page: 3,
                },
            )
            .unwrap();
        state.update(&mut screen);
        screen.effects();
        let view = state.view.as_ref().unwrap();
        assert!(view.layout.reading.picker);
        assert_eq!(view.requests.len(), 2);
        assert!(view.requests[0].selected);
        assert!(!view.requests[1].selected);
        assert!(view.links.is_empty());
        assert_eq!(view.actions.len(), 1);
        assert!(
            matches!(&view.actions[0].to, reader::Target::Request(version) if crate::queue::is(&other, version))
        );
        let follow = |frame| Intent::Follow { index: 0, frame };
        assert!(state.handle(&mut screen, select(state.frame, 2)).is_err());
        let frame = state.frame;
        screen.home.needs[1].seen.push('x');
        assert!(state.handle(&mut screen, follow(frame)).is_err());
        assert!(state.handle(&mut screen, select(frame, 1)).is_err());
        state.update(&mut screen);
        assert_ne!(frame, state.frame);
        assert!(state.handle(&mut screen, select(frame, 1)).is_err());
        state.handle(&mut screen, follow(state.frame)).unwrap();
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert!(view.requests[1].selected);
        assert!(view.links.is_empty());
        assert_eq!(view.actions.len(), 1);
        assert!(
            matches!(&view.actions[0].to, reader::Target::Request(version) if crate::queue::is(&screen.home.needs[0], version))
        );
        assert!(view.reader.iter().any(|p| p.text.contains(&other.text)));
        assert_eq!(view.draft.text, "Leave my prompt alone");
        assert!(view.review.is_none());
        let cx = screen.cx(Which::Queue);
        let queue = &screen.parts[Which::Queue as usize];
        assert_eq!(
            queue.desktop_question(&screen.home, &cx),
            Some(&screen.home.needs[1])
        );
        state
            .review_offer(&screen, state.frame, state.revision, review::Kind::Question)
            .unwrap();
        state.update(&mut screen);
        let panel = state.view.as_ref().unwrap();
        assert!(panel.reader.iter().any(|p| p.text.contains(&other.text)));
        assert!(panel.review.as_ref().unwrap().picked.is_none());
        assert!(!panel.layout.reading.picker);
        assert!(state.handle(&mut screen, select(state.frame, 0)).is_err());
        assert!(
            screen
                .effects()
                .into_iter()
                .all(|e| matches!(e, Effect::Ask(_, HomeRequest::Look { .. })))
        );
    }

    // [queue.answer-once] [screen.guard]
    #[test]
    fn a_single_replaced_approval_invalidates_a_terminal_handoff_too() {
        let (mut screen, mut state) = open();
        screen.home.needs.truncate(1);
        state.page = 3;
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert_eq!(view.requests.len(), 1);
        assert!(!view.layout.reading.picker);
        let handoff = Intent::Terminal {
            frame: state.frame,
            revision: state.revision,
            anchor: 0,
            caret: 0,
            route: Route::Requests,
        };
        screen.home.needs[0].seen.push('x');
        assert_eq!(state.handle(&mut screen, handoff), Err("stale"));
        assert_eq!(screen.focus, Which::Prompt);
    }

    // [queue.answer-once] [screen.guard] [screen.select]
    #[test]
    fn opening_the_terminal_keeps_the_selected_approval_and_its_version() {
        let (mut screen, mut state) = open();
        screen.move_to(Which::Prompt);
        replace(&mut screen, &mut state, 0, 0, "Keep this draft");
        screen.home.needs.truncate(3);
        screen.home.needs.swap(0, 1);
        let approval = &screen.home.needs[1];
        assert_eq!(approval.kind, vapor_proto::home::NeedKind::Permission);
        let version = crate::queue::version(approval);
        state.update(&mut screen);
        state
            .handle(
                &mut screen,
                Intent::Browse {
                    frame: state.frame,
                    page: 3,
                },
            )
            .unwrap();
        state.update(&mut screen);
        state
            .handle(
                &mut screen,
                Intent::Request {
                    frame: state.frame,
                    index: 1,
                },
            )
            .unwrap();
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert!(view.requests[1].selected);
        assert!(!view.question);
        let terminal = || Intent::Terminal {
            frame: state.frame,
            revision: state.revision,
            anchor: 0,
            caret: 4,
            route: Route::Requests,
        };
        let stale = terminal();
        let current = terminal();
        screen.effects();
        screen.home.needs[1].seen.push('x');
        assert_eq!(state.handle(&mut screen, stale), Err("stale"));
        assert_eq!(screen.focus, Which::Prompt);
        screen.home.needs[1].seen.pop();
        state.handle(&mut screen, current).unwrap();
        state.update(&mut screen);
        assert!(state.view.is_none());
        screen.frame();
        assert_eq!(screen.focus, Which::Queue);
        let queue = &screen.parts[Which::Queue as usize];
        let inbox = queue.desktop_inbox(&screen.home, &screen.cx(Which::Queue));
        assert_eq!(inbox.selected, 1);
        assert!(crate::queue::is(inbox.items[inbox.selected], &version));
        assert!(
            screen
                .effects()
                .into_iter()
                .all(|e| matches!(e, Effect::Ask(_, HomeRequest::Look { .. })))
        );
    }

    fn prepared(kind: review::Kind) -> (Screen, State, String) {
        use vapor_proto::home::{Cost, Reply};
        let (mut screen, mut state) = open();
        screen.effects();
        match kind {
            review::Kind::Reply
            | review::Kind::Resolve
            | review::Kind::Address
            | review::Kind::Reopen
            | review::Kind::Steer
            | review::Kind::Permission
            | review::Kind::Defaults
            | review::Kind::Recovery(_)
            | review::Kind::Preference(_) => {
                unreachable!()
            }
            review::Kind::Prompt => {
                for model in screen.home.models.iter_mut().flat_map(|r| &mut r.models) {
                    model.cost = Some(Cost::for_family(model.family));
                }
                replace(
                    &mut screen,
                    &mut state,
                    0,
                    0,
                    "Collect the notes\nfor the café",
                );
            }
            review::Kind::Question => {
                let mut question = screen.home.needs[1].clone();
                question.detail = Some("The first release will run in one region.".into());
                let Reply::One { answers } = &mut question.reply else {
                    unreachable!()
                };
                answers.truncate(2);
                screen.home.needs = vec![question];
            }
        }
        state.update(&mut screen);
        state
            .handle(
                &mut screen,
                Intent::Review {
                    frame: state.frame,
                    revision: state.revision,
                    kind,
                },
            )
            .unwrap();
        state.update(&mut screen).unwrap();
        let panel = state.view.as_ref().unwrap().review.as_ref().unwrap();
        assert!(!panel.ready);
        assert_eq!(panel.picked, None);
        let key = panel.key.clone();
        (screen, state, key)
    }

    fn visible(top: u32, bottom: u32) -> review::Viewport {
        review::Viewport {
            width: 480,
            height: 100,
            top,
            bottom,
        }
    }

    // [screen.guard] Gaps, a cursory scroll, changed wrapping and new choices
    // cannot count as presenting the full operation.
    #[test]
    fn a_long_review_needs_every_part_of_the_current_layout() {
        let (mut screen, mut state, key) = prepared(review::Kind::Question);
        let present = |screen: &mut Screen, state: &mut State, area, elapsed, expected| {
            state
                .exposed(screen, state.frame, &key, Some(area))
                .unwrap();
            screen.ms += elapsed;
            state.update(screen);
            let panel = state.view.as_ref().unwrap().review.as_ref().unwrap();
            assert_eq!(panel.through, expected);
            assert_eq!(panel.complete, expected == 100);
            assert_eq!(panel.ready, expected == 100 && panel.picked.is_some());
            no_writes(screen);
        };
        let pause = presentation::HOLD_MS;
        present(&mut screen, &mut state, visible(70, 100), pause, 0);
        present(&mut screen, &mut state, visible(0, 35), pause - 1, 0);
        present(&mut screen, &mut state, visible(30, 75), pause, 0);
        present(&mut screen, &mut state, visible(0, 50), pause, 50);
        present(&mut screen, &mut state, visible(51, 100), pause, 50);
        present(&mut screen, &mut state, visible(49, 100), pause, 100);
        state.choose(&mut screen, state.frame, &key, 0).unwrap();
        state.update(&mut screen);
        present(&mut screen, &mut state, visible(49, 100), pause, 0);
        present(&mut screen, &mut state, visible(0, 90), pause, 90);
        let resized = review::Viewport {
            width: 470,
            ..visible(90, 100)
        };
        present(&mut screen, &mut state, resized, pause, 0);
        present(&mut screen, &mut state, visible(0, 0), pause, 0);
        present(&mut screen, &mut state, visible(0, 70), pause, 70);
        present(&mut screen, &mut state, visible(69, 100), pause, 100);
        state.exposed(&screen, state.frame, &key, None).unwrap();
        assert!(state.confirm(&mut screen, state.frame, &key).is_err());
        no_writes(&mut screen);
    }

    // [screen.guard]
    #[test]
    fn resize_invalidates_an_early_receipt_even_if_the_layout_style_did_not_change() {
        let (mut screen, mut state, key) = prepared(review::Kind::Prompt);
        let old = state.frame;
        let style = state.style;
        let area = Some(visible(0, 100));
        state.exposed(&screen, old, &key, area).unwrap();
        screen.ms += presentation::HOLD_MS - 1;
        state
            .handle(
                &mut screen,
                Intent::Resize {
                    width: 1164,
                    zoom: 100,
                    compact: false,
                },
            )
            .unwrap();
        assert_eq!(state.style, style);
        assert!(state.exposed(&screen, old, &key, area).is_err());
        state.update(&mut screen).unwrap();
        assert_ne!(state.frame, old);
        screen.ms += presentation::HOLD_MS;
        assert!(state.confirm(&mut screen, state.frame, &key).is_err());
        read_all(&mut screen, &mut state, &key);
        assert!(state.view.as_ref().unwrap().review.as_ref().unwrap().ready);
        no_writes(&mut screen);
    }

    // [screen.guard]
    #[test]
    fn reselecting_the_same_answer_preserves_the_current_receipt() {
        let (mut screen, mut state, key) = prepared(review::Kind::Question);
        state.choose(&mut screen, state.frame, &key, 0).unwrap();
        state.update(&mut screen);
        let frame = state.frame;
        state
            .exposed(&screen, frame, &key, Some(visible(0, 100)))
            .unwrap();
        screen.ms += 1;
        state.choose(&mut screen, frame, &key, 0).unwrap();
        screen.ms += presentation::HOLD_MS;
        state.update(&mut screen);
        assert!(state.view.as_ref().unwrap().review.as_ref().unwrap().ready);
        state.choose(&mut screen, state.frame, &key, 1).unwrap();
        state.update(&mut screen);
        assert!(!state.view.as_ref().unwrap().review.as_ref().unwrap().ready);
        no_writes(&mut screen);
    }

    fn read_all(screen: &mut Screen, state: &mut State, key: &str) {
        state
            .exposed(screen, state.frame, key, Some(visible(0, 100)))
            .unwrap();
        let time = screen.ms;
        screen.ms += presentation::HOLD_MS - 1;
        assert!(state.confirm(screen, state.frame, key).is_err());
        screen.ms = time + presentation::HOLD_MS;
        state.update(screen);
    }

    fn no_writes(screen: &mut Screen) {
        assert!(
            screen
                .effects()
                .into_iter()
                .all(|e| matches!(e, Effect::Ask(_, HomeRequest::Look { .. })))
        );
    }

    // [screen.guard] [prompt.names]
    #[test]
    fn only_a_fully_displayed_current_subscription_offer_can_start_once() {
        let (mut screen, mut state, key) = prepared(review::Kind::Prompt);
        let frame = state.frame;
        assert!(state.confirm(&mut screen, frame, &key).is_err());
        state.exposed(&screen, frame, &key, None).unwrap();
        screen.ms += 5000;
        assert!(state.confirm(&mut screen, frame, &key).is_err());
        read_all(&mut screen, &mut state, &key);
        assert!(state.confirm(&mut screen, frame, &key).is_err());
        assert!(state.confirm(&mut screen, state.frame, "other").is_err());
        no_writes(&mut screen);
        let frame = state.frame;
        state.confirm(&mut screen, frame, &key).unwrap();
        state.update(&mut screen);
        assert!(
            state
                .view
                .as_ref()
                .unwrap()
                .delivery
                .as_ref()
                .unwrap()
                .waiting
        );
        assert!(state.confirm(&mut screen, frame, &key).is_err());
        let effects = screen.effects();
        assert!(matches!(&effects[..], [
            Effect::Started, Effect::Ask(_, HomeRequest::Start { key, prompt, choice, .. })
        ] if !key.is_empty() && prompt == "Collect the notes\nfor the café" &&
            choice.folder.as_deref() == Some("/src/api")));
        no_writes(&mut screen);
    }

    #[test]
    fn cancellation_focus_changes_revised_prices_and_changed_logins_revoke_review() {
        use vapor_proto::home::{Cost, LoginState};
        for case in 0..5 {
            let (mut screen, mut state, key) = prepared(review::Kind::Prompt);
            read_all(&mut screen, &mut state, &key);
            let frame = state.frame;
            match case {
                0 => state
                    .handle(&mut screen, Intent::Cancel { key: key.clone() })
                    .unwrap(),
                1 => state
                    .handle(&mut screen, Intent::Visible { active: false })
                    .unwrap(),
                2 => {
                    for model in screen.home.models.iter_mut().flat_map(|r| &mut r.models) {
                        model.cost = Some(Cost::PerRequest);
                    }
                }
                3 => {
                    for login in &mut screen.home.usage.logins {
                        login.state = LoginState::SignedOut;
                    }
                }
                _ => {
                    for model in screen.home.models.iter_mut().flat_map(|r| &mut r.models) {
                        model.release = Some("new".into());
                    }
                }
            }
            assert!(state.confirm(&mut screen, frame, &key).is_err());
            state.update(&mut screen);
            assert!(state.review.is_none());
            assert!(screen.desktop_draft().text.ends_with("café"));
            no_writes(&mut screen);
        }
    }

    // [queue.answer-once] [screen.guard]
    #[test]
    fn choosing_an_answer_requires_a_new_receipt_and_keeps_the_observed_version() {
        use vapor_proto::home::Given;
        let (mut screen, mut state, key) = prepared(review::Kind::Question);
        // The native reader shows the question and its detail, even when
        // Home hasn't measured the terminal rows behind the window.
        screen.room = 0;
        read_all(&mut screen, &mut state, &key);
        assert!(state.confirm(&mut screen, state.frame, &key).is_err());
        assert!(state.choose(&mut screen, state.frame, &key, 4).is_err());
        state.choose(&mut screen, state.frame, &key, 1).unwrap();
        state.update(&mut screen);
        assert!(state.confirm(&mut screen, state.frame, &key).is_err());
        read_all(&mut screen, &mut state, &key);
        let need = screen.home.needs[0].clone();
        no_writes(&mut screen);
        let frame = state.frame;
        state.confirm(&mut screen, frame, &key).unwrap();
        assert!(state.confirm(&mut screen, frame, &key).is_err());
        let effects = screen.effects();
        assert!(matches!(&effects[..], [Effect::Ask(_, HomeRequest::Answer {
            need: id, seen, given: Given::One(answer)
        })] if *id == need.id && *seen == need.seen && answer == "1"));
    }

    #[test]
    fn a_replaced_withdrawn_or_newly_sensitive_question_loses_its_answer() {
        for case in 0..7 {
            let (mut screen, mut state, key) = prepared(review::Kind::Question);
            state.choose(&mut screen, state.frame, &key, 0).unwrap();
            state.update(&mut screen);
            read_all(&mut screen, &mut state, &key);
            match case {
                0 => screen.home.needs.clear(),
                1 => screen.home.needs[0].seen.push('x'),
                2 => screen.home.needs[0].text.push('?'),
                3 => screen.home.needs[0].care = true,
                4 => screen.home.needs[0].text = "Line\n".repeat(7),
                5 => screen.home.needs[0].unchecked = true,
                _ => screen.home.needs[0].kind = vapor_proto::home::NeedKind::Permission,
            }
            assert!(state.confirm(&mut screen, state.frame, &key).is_err());
            state.update(&mut screen);
            assert!(state.review.is_none());
            no_writes(&mut screen);
        }
    }

    // [screen.restart] The terminal stays in use if setup wins the race
    // with the first overview. No second focus event is required.
    #[test]
    fn a_denied_first_view_never_leaves_an_active_terminal_waiting_for_itself() {
        let (mut screen, mut state) = open();
        state.view = None;
        state.acknowledged = false;
        screen.more_comes(true);
        state.update(&mut screen).unwrap();
        assert!(state.acknowledged);
        assert!(!state.requested);
        assert!(state.view.is_none());
    }

    // [screen.fast] [sessions.open] A terminal reader releases its watch
    // on focus loss and lays out the same session when it is visible again.
    #[test]
    fn hidden_terminal_does_not_reclaim_the_reader() {
        let (mut screen, mut state) = open();
        let id = state.view.take().unwrap().rows[0].id.clone();
        state.requested = false;
        state.acknowledged = true;
        screen.read_session(id.clone());
        let (wake, _rx) = mpsc::sync_channel(1);
        let mut desktop = Desktop {
            writer: Some(Writer {
                next: Arc::new(Mutex::new(None)),
                wake,
            }),
            state,
        };
        desktop.prepare(&mut screen);
        assert_eq!(screen.look.wanted.selected(), Some(id.as_str()));
        screen.effects();
        for active in [false, true] {
            desktop
                .state
                .handle(&mut screen, Intent::Visible { active })
                .unwrap();
            for ms in [2_000, 3_000] {
                screen.settle(ms);
                desktop.prepare(&mut screen);
                desktop.update(&mut screen);
                assert_eq!(desktop.terminal(), active);
                assert_eq!(desktop.shown(), active);
                assert_eq!(screen.look.wanted.selected(), active.then_some(id.as_str()));
            }
        }
    }

    // [screen.guard] Native navigation cannot leave a hidden Replies reader over a session.
    #[test]
    fn the_desktop_waits_for_the_person_to_leave_replies() {
        let (mut screen, mut state) = open();
        state.view = None;
        state.requested = false;
        assert!(screen.open_inbox());
        let overview = || Intent::Overview {
            width: 1164,
            zoom: 100,
            compact: false,
        };
        assert_eq!(state.handle(&mut screen, overview()), Err("busy"));
        assert!(!state.requested);
        assert!(screen.inbox.is_some());
        screen.input(Input::Key(Key::plain(Code::Esc)), 2_000);
        assert!(screen.inbox.is_none());
        state.handle(&mut screen, overview()).unwrap();
        state.update(&mut screen);
        assert!(state.view.unwrap().draft.editable);
    }

    // [screen.guard] The terminal owns the keys while comparison images load.
    #[test]
    fn the_desktop_waits_for_the_person_to_leave_a_comparison() {
        let (mut screen, mut state) = open();
        state.view = None;
        state.requested = false;
        let mut question = screen.home.needs.remove(1);
        question.decision = Some(vapor_proto::home::Decision {
            comparison: true,
            requested: false,
            original: None,
        });
        screen.home.needs = vec![question];
        screen.show_pictures(true);
        screen.frame();
        screen.input(Input::Key(Key::plain(Code::Down)), 2_000);
        screen.frame();
        screen.input(Input::Key(Key::plain(Code::Enter)), 3_000);
        screen.frame();
        assert!(screen.comparing());
        let overview = || Intent::Overview {
            width: 1164,
            zoom: 100,
            compact: false,
        };
        assert_eq!(state.handle(&mut screen, overview()), Err("busy"));
        screen.input(Input::Key(Key::plain(Code::Esc)), 4_000);
        screen.frame();
        assert!(!screen.comparing());
        state.handle(&mut screen, overview()).unwrap();
    }

    // [screen.guard] Returning to a draft must never put Enter on a help action.
    #[test]
    fn help_and_its_bug_preview_keep_the_terminal_in_charge() {
        let (mut screen, mut state) = open();
        state.view = None;
        state.requested = false;
        screen.help = Some(Default::default());
        let overview = || Intent::Overview {
            width: 1164,
            zoom: 100,
            compact: false,
        };
        assert_eq!(state.handle(&mut screen, overview()), Err("busy"));
        assert!(!state.requested);
        assert!(screen.help.is_some());
        screen.hide_help();
        state.handle(&mut screen, overview()).unwrap();
        state.update(&mut screen);
        assert!(state.view.unwrap().draft.editable);
    }

    #[test]
    fn a_broken_connection_retires_the_host_even_with_the_inherited_pipe_open() {
        let (mut screen, state) = open();
        let next = Arc::new(Mutex::new(None));
        let (wake, rx) = mpsc::sync_channel(1);
        let writer = Writer {
            next: next.clone(),
            wake,
        };
        let mut desktop = Desktop {
            writer: Some(writer),
            state,
        };
        desktop.disconnect(&mut screen);
        assert!(desktop.shown());
        assert!(rx.try_recv().is_ok());
        assert_eq!(next.lock().unwrap().as_deref(), Some(&b"\n"[..]));
    }

    #[test]
    fn reject_unknown_commands_truncated_json_and_oversize_messages() {
        let valid = br#"{"v":1,"epoch":"x","id":1,"intent":{"op":"visible","active":true}}
"#;
        assert!(receive(&mut valid.as_slice()).is_some());
        assert!(receive(&mut &valid[..valid.len() - 1]).is_none());
        let bad = br#"{"v":1,"epoch":"x","id":1,"intent":{"op":"run","command":"other"}}
"#;
        assert!(receive(&mut bad.as_slice()).is_none());
        let data = vec![b'x'; MAX_PACKET + 1];
        assert!(receive(&mut data.as_slice()).is_none());
    }
}
