// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The desktop is another presentation of this Home. Only the running
//! Screen knows the current draft, ordered sessions, and live connection.
//! The host can request a route. It cannot supply a key, answer or command.
use super::{InView, Screen, Since, Which};
use crate::missions;
use crate::run::{DESKTOP_PROTOCOL as VERSION, Event};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::{
    Arc, Mutex,
    mpsc::{self, Sender, SyncSender},
};
use std::time::Instant;
use vapor_core::{find::Query, presentation};
use vapor_proto::home::{Home, LineKind, MomentKind, Session, SessionSection};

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
    Visible {
        active: bool,
    },
    Presented {
        frame: u64,
        rows: Vec<String>,
        reader: Option<String>,
    },
    Search {
        query: String,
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
    Terminal {
        frame: u64,
        revision: u64,
        anchor: usize,
        caret: usize,
        route: Route,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Route {
    Prompt,
    Session,
    Requests,
    Missions,
    Usage,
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
    folder: String,
    summary: String,
}

fn row(session: &Session) -> Row {
    let status = match session.section() {
        SessionSection::NeedsYou => "Needs you",
        SessionSection::Working => "Working",
        SessionSection::Done => "Done",
        SessionSection::Landing => "Landing",
        SessionSection::Idle => "Idle",
        SessionSection::Closed => "Closed",
    };
    Row {
        id: session.id.clone(),
        title: session.title.clone(),
        status,
        client: session.client.name(),
        folder: session.folder.clone(),
        summary: session.summary.clone(),
    }
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct Passage {
    label: &'static str,
    text: String,
    code: bool,
}

fn reading(home: &Home, id: &str) -> Vec<Passage> {
    let Some(recent) = home.recent.iter().find(|r| r.session == id) else {
        return vec![];
    };
    recent
        .moments
        .iter()
        .map(|m| {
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
            for line in &m.lines {
                text.push('\n');
                text.push_str(match line.kind {
                    LineKind::Added => "+ ",
                    LineKind::Removed => "- ",
                    LineKind::Failed => "Failed  ",
                    LineKind::Plain => "",
                });
                text.push_str(&line.text);
            }
            Passage { label, text, code }
        })
        .collect()
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct Overview {
    style: [u16; 8],
    connected: bool,
    draft: Draft,
    query: String,
    rows: Vec<Row>,
    selected: Option<String>,
    total: usize,
    reader: Vec<presentation::Paragraph>,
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

#[derive(Default)]
struct State {
    epoch: String,
    requested: bool,
    visible: bool,
    acknowledged: bool,
    style: [u16; 8],
    query: String,
    selected: Option<String>,
    frame: u64,
    revision: u64,
    last_ack: u64,
    error: Option<&'static str>,
    changed: bool,
    view: Option<Overview>,
}

impl Screen {
    pub(super) fn can_switch(&self) -> bool {
        self.known
            && self.block.is_none()
            && !self.starting()
            && self.help.is_none()
            && self.links.is_none()
            && self.paste_notice.is_none()
            && !self.more_comes
            && !self.is_busy()
            && self.letters.wake_at().is_none()
    }

    fn desktop_draft(&self) -> Draft {
        let home = &self.home;
        let prompt = &self.parts[Which::Prompt as usize];
        if let Some(field) = prompt.desktop_prompt() {
            let (model, folder) = prompt.desktop_choice(home);
            Draft {
                text: field.text().to_owned(),
                anchor: field.anchor(),
                caret: field.at(),
                model,
                folder,
                editable: self.focus == Which::Prompt
                    && !self.replies.open()
                    && self.open.is_none(),
            }
        } else {
            Draft::default()
        }
    }

    fn desktop_overview(&self, state: &State) -> Option<Overview> {
        let home = &self.home;
        let draft = self.desktop_draft();
        let list = self.parts[Which::Sessions as usize].desktop_sessions(home);
        let total = list.len();
        let query = Query::new(&state.query);
        let rows: Vec<_> = if query.is_empty() {
            list.into_iter().map(row).collect()
        } else {
            let mut matches: Vec<_> = list
                .into_iter()
                .filter_map(|s| {
                    let chapters = home
                        .chapters
                        .iter()
                        .rev()
                        .filter(|c| c.session == s.id)
                        .map(|c| (c.title.as_str(), c.summary.as_str()));
                    Some((query.find(&s.title, chapters, &s.summary)?.rank(), s))
                })
                .collect();
            matches.sort_by_key(|m| m.0);
            matches.into_iter().take(50).map(|(_, s)| row(s)).collect()
        };
        let selected = state
            .selected
            .clone()
            .filter(|key| rows.iter().any(|r| &r.id == key));
        let active = rows.iter().find(|row| Some(&row.id) == selected.as_ref());
        let passages = selected
            .as_deref()
            .map(|id| reading(home, id))
            .unwrap_or_default();
        let texts: Vec<_> = passages
            .iter()
            .map(|p| (p.label, p.text.as_str(), p.code))
            .collect();
        let subtitle = active
            .map(|row| format!("{}  ·  {}", row.client, row.status))
            .unwrap_or_default();
        let needs: Vec<_> = home
            .needs
            .iter()
            .map(|n| (n.from.as_str(), n.text.as_str()))
            .collect();
        let updates = if active.is_none() {
            missions::overview(home, &self.cx(Which::Missions))
        } else {
            Vec::new()
        };
        let missions: Vec<_> = updates
            .iter()
            .map(|(title, text)| (*title, text.as_str()))
            .collect();
        let usage = home
            .usage
            .clients
            .iter()
            .map(|client| {
                let left = client
                    .left
                    .map_or_else(|| "Unknown".to_string(), |p| format!("{p}% left"));
                format!("{}  {left}", client.client.name())
            })
            .collect::<Vec<_>>()
            .join("     ");
        let connected = self.connected() && !self.missed;
        let reader = presentation::Reader {
            selection: active.map(|row| {
                [
                    row.title.as_str(),
                    subtitle.as_str(),
                    row.folder.as_str(),
                    row.summary.as_str(),
                ]
            }),
            passages: &texts,
            connected,
            empty: rows.is_empty(),
            filtered: !query.is_empty(),
            usage: &usage,
            missions: &missions,
            needs: &needs,
        }
        .paragraphs()?;
        Some(Overview {
            style: state.style,
            connected,
            draft,
            query: state.query.clone(),
            rows,
            total,
            selected,
            reader,
        })
    }

    fn watch_desktop(&mut self, mut rows: Vec<String>, reader: Option<String>) {
        rows.sort_unstable();
        self.watch(InView {
            drafts: self.replies.protected_sessions(),
            detail: reader.is_some(),
            sessions: reader.into_iter().collect(),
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
        self.prompt_returned = self.prompt_returned.map(|_| Since::Pending);
        self.came_back = self.came_back.map(|_| Since::Pending);
        self.unread = self.unread.map(|_| Since::Pending);
    }
}
impl State {
    // Laying out a hidden terminal would change the focused field
    // and overwrite the window's last viewport receipt.
    fn prepare(&self, screen: &mut Screen) {
        if !self.requested || !screen.can_switch() {
            screen.prepare();
        }
    }

    fn current(&self, screen: &Screen) -> bool {
        self.requested && self.visible && screen.can_switch() && self.view.is_some()
    }

    fn available(&self, screen: &Screen) -> presentation::Availability {
        presentation::Availability {
            active: self.current(screen),
            connected: screen.connected() && !screen.missed,
            editable: self.view.as_ref().is_some_and(|v| v.draft.editable),
            reviewed: false,
        }
    }

    fn check_frame(&self, screen: &Screen, frame: u64) -> Result<&Overview, &'static str> {
        let Some(view) = self.view.as_ref() else {
            return Err("closed");
        };
        if !self
            .available(screen)
            .accepts(presentation::Control::Frame, frame, self.frame)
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
        if draft != &screen.desktop_draft() {
            return Err("destination");
        }
        if !screen.parts[Which::Prompt as usize].desktop_edit(&mut apply, &screen.home) {
            return Err("edit");
        }
        screen.stale = true;
        screen.last_key = screen.ms;
        Ok(())
    }

    fn handle(&mut self, screen: &mut Screen, intent: Intent) -> Result<(), &'static str> {
        match intent {
            Intent::Overview {
                width,
                zoom,
                compact,
            } => {
                self.style = presentation::style(width, zoom, compact).ok_or("size")?;
                if screen.known && !screen.can_switch() {
                    return Err("busy");
                }
                self.requested = true;
                screen.leave_surface();
            }
            Intent::Resize {
                width,
                zoom,
                compact,
            } => {
                self.style = presentation::style(width, zoom, compact).ok_or("size")?;
            }
            Intent::Visible { active } => {
                if self.visible != active {
                    self.visible = active;
                    screen.leave_surface();
                }
                self.acknowledged = active && !self.requested;
            }
            Intent::Presented {
                frame,
                rows,
                reader,
            } => {
                let view = self.check_frame(screen, frame)?;
                if rows.len() > 512
                    || (!rows.is_empty()
                        && !view
                            .rows
                            .windows(rows.len())
                            .any(|part| part.iter().map(|row| &row.id).eq(rows.iter())))
                    || (reader.is_some() && reader != view.selected)
                {
                    return Err("viewport");
                }
                screen.watch_desktop(rows, reader);
            }
            Intent::Search { query } => {
                if !self.current(screen) || query.len() > 512 || query.chars().any(char::is_control)
                {
                    return Err("search");
                }
                self.query = query;
            }
            Intent::Read { frame, session } => {
                let view = self.check_frame(screen, frame)?;
                if let Some(id) = &session
                    && !view.rows.iter().any(|r| &r.id == id)
                {
                    return Err("missing");
                }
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
                if view.draft.editable
                    && (screen.desktop_draft() != view.draft
                        || !screen.parts[Which::Prompt as usize]
                            .field()
                            .is_some_and(|field| field.desktop_select(anchor, caret)))
                {
                    return Err("selection");
                }
                screen.leave_surface();
                match route {
                    Route::Resume => {}
                    Route::Prompt => screen.move_to(Which::Prompt),
                    Route::Session => screen.read_session(view.selected.clone().unwrap()),
                    Route::Requests => screen.move_to(Which::Queue),
                    Route::Missions => screen.move_to(Which::Missions),
                    Route::Usage => screen.move_to(Which::Usage),
                }
                self.requested = false;
                self.acknowledged = false;
            }
        }
        Ok(())
    }

    /// Receipts are one way. An unchanged view never asks for another receipt.
    fn apply(&mut self, screen: &mut Screen, request: Request) {
        if request.v != VERSION || request.epoch != self.epoch {
            return;
        }
        let receipt = matches!(request.intent, Intent::Presented { .. });
        if receipt {
            let _ = self.handle(screen, request.intent);
        } else if request.id > self.last_ack {
            self.last_ack = request.id;
            self.error = self.handle(screen, request.intent).err();
            self.changed = true;
        }
    }

    fn update(&mut self, screen: &mut Screen) -> Option<Vec<u8>> {
        if self.requested && screen.known && !screen.can_switch() {
            self.requested = false;
            // Setup may have arrived before the very first overview. In
            // that case the host is still displaying the active terminal.
            self.acknowledged = self.visible && self.view.is_none();
            self.error = Some("busy");
            self.changed = true;
            screen.leave_surface();
        }
        let next = if self.requested && screen.can_switch() {
            let projection = screen.desktop_overview(self);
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
        if self.view != next || self.frame == 0 {
            if self.view.as_ref().map(|v| &v.draft) != next.as_ref().map(|v| &v.draft) {
                self.revision += 1;
            }
            self.frame += 1;
            if let Some(view) = &next {
                self.selected.clone_from(&view.selected);
                if !view.connected
                    || self
                        .view
                        .as_ref()
                        .is_none_or(|v| v.selected != view.selected || v.query != view.query)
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
        assert!(text.find("Translate the help").unwrap() < text.find("Answer new issues").unwrap());
        screen.home.missions[2].state = MissionState::Done;
        assert!(overview(&screen).contains("done, still checking"));
        screen.home.missions[2].next_check = None;
        assert!(overview(&screen).contains("brief complete"));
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
