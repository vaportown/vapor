// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Section labels and content come from the same Home snapshot as the
//! prompt. Browsing cannot open the terminal, acknowledge a request,
//! or change a setting.
use super::{
    Route, Screen, Which,
    reader::{Document, Target},
};
use serde::Serialize;
use vapor_core::presentation;
use vapor_proto::home::{
    ClientUse, Home, LoginState, Mission, Outlook, Role, Secs, Session, SessionState, WakeMode,
};

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(super) struct RequestChoice {
    pub label: String,
    pub selected: bool,
    // Compare even an identical-looking replacement when checking the frame.
    #[serde(skip)]
    pub version: (String, String),
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(super) struct Balance {
    client: &'static str,
    pub label: String,
    pub left: Option<u8>,
}

impl Balance {
    pub fn new(client: &ClientUse, online: bool) -> Self {
        let last = !online
            || matches!(
                client.outlook,
                Outlook::Stale { .. } | Outlook::NotSetUp | Outlook::NoneUsable | Outlook::NotRead
            );
        let percent = client.left.filter(|p| *p <= 100);
        let label = match (percent, last) {
            (Some(left), false) => format!("{left}% left"),
            (Some(left), true) => format!("Last read {left}%"),
            _ => "Unknown".into(),
        };
        Self {
            client: client.client.name(),
            label,
            left: percent.filter(|_| !last),
        }
    }
}

pub(super) fn member<'a>(home: &'a Home, mission: &Mission, id: &str) -> Option<&'a Session> {
    home.session(id).filter(|s| {
        s.role == Some(Role::Worker) && s.mission.as_deref() == Some(mission.id.as_str())
    })
}

// The list groups a usage wait with active work. The worker itself is waiting.
pub(super) fn session_status(session: &Session) -> &'static str {
    if matches!(session.state, SessionState::WaitingForUsage { .. }) {
        "Waiting for usage"
    } else {
        super::SECTIONS[usize::from(super::section(session))]
    }
}

/// Keep a worker independent of the selected session and its reply draft.
/// Reordering a mission must not silently switch the open reader to a sibling.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub(super) struct Worker {
    pub mission: String,
    pub session: String,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(super) struct WorkerChoice {
    pub label: String,
    #[serde(skip)]
    pub worker: Worker,
}

pub(super) fn workers(home: &Home, missions: Vec<&Mission>) -> Vec<WorkerChoice> {
    let mut result = Vec::new();
    for mission in missions {
        for id in &mission.workers {
            if let Some(session) = member(home, mission, id) {
                let status = session_status(session);
                result.push(WorkerChoice {
                    label: format!("{}  ·  {}  ·  {status}", session.title, mission.title),
                    worker: Worker {
                        mission: mission.id.clone(),
                        session: id.clone(),
                    },
                });
            }
        }
    }
    result
}

const NAMES: [&str; 8] = [
    "Overview",
    "Latest answer",
    "Activity",
    "Needs you",
    "Missions",
    "Usage and connections",
    "Settings",
    "Keyboard shortcuts",
];

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(super) struct Choice {
    pub page: u8,
    label: &'static str,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(super) struct Controls {
    pub page: u8,
    pub choices: Vec<Choice>,
    pub toolbar: Vec<Choice>,
    action: u8,
    terminal: Route,
}

impl Controls {
    pub fn new(page: u8, caps: [bool; 7], wide: bool, replying: bool) -> Option<Self> {
        let plan = presentation::navigation(page, caps)?;
        let links = plan.toolbar(wide, replying);
        let choices: Vec<_> = (0..8u8)
            .filter(|i| plan.menu & (1 << i) != 0)
            .map(|page| Choice {
                page,
                label: NAMES[usize::from(page)],
            })
            .collect();
        let toolbar = choices
            .iter()
            .filter(|item| links & (1 << item.page) != 0)
            .map(|item| Choice {
                page: item.page,
                label: if item.page == 5 { "Usage" } else { item.label },
            })
            .collect();
        let terminal = match plan.terminal {
            0 => Route::Resume,
            1 => Route::Session,
            2 => Route::Requests,
            3 => Route::Missions,
            4 => Route::Usage,
            5 => Route::Setup,
            6 => Route::Keys,
            _ => return None,
        };
        Some(Self {
            page: plan.page,
            choices,
            toolbar,
            action: plan.action,
            terminal,
        })
    }

    pub fn session(&self) -> bool {
        matches!(self.page, 1 | 2)
    }
}

impl Screen {
    pub(super) fn desktop_page(
        &self,
        section: u8,
        connected: bool,
        can_reveal: bool,
        requests: &mut Vec<RequestChoice>,
    ) -> Option<Document> {
        let home = &self.home;
        let time = |at: Secs| crate::tiles::time(at, self.now, self.utc_offset);
        let mut entries = Vec::<(String, String)>::new();
        let mut actions = std::collections::BTreeMap::new();
        let summary = match section {
            3 => {
                let inbox =
                    self.parts[Which::Queue as usize].desktop_inbox(home, &self.cx(Which::Queue));
                // Even a lone request needs its version in the checked frame.
                // A replacement can have exactly the same visible wording.
                let selectable = connected && inbox.can_select;
                for (index, item) in inbox.items.iter().enumerate() {
                    let selected = inbox.selected == index;
                    if selectable {
                        let first = item
                            .text
                            .lines()
                            .find(|line| !line.trim().is_empty())
                            .unwrap_or("");
                        let title: String = first.trim().chars().take(120).collect();
                        requests.push(RequestChoice {
                            label: format!("{}. {}  ·  {title}", index + 1, item.from),
                            selected,
                            version: crate::queue::version(item),
                        });
                    }
                    let mut body = vec![item.text.as_str()];
                    body.extend(item.detail.as_deref());
                    body.extend(item.held.as_deref());
                    if selected && let Some(status) = inbox.question {
                        body.push(status.text());
                        if can_reveal
                            && selectable
                            && matches!(status, crate::queue::QuestionStatus::Failed(_))
                            && crate::queue::reveal_button(item, self.now).is_some()
                        {
                            body.push("Select this request again to retry.");
                        }
                    }
                    if item.decision.is_some() {
                        body.push(if item.waiting_for_info() {
                            "Waiting for more information."
                        } else {
                            "Open Terminal to review this decision."
                        });
                    }
                    let marker = if selected { "Selected  ·  " } else { "" };
                    entries.push((
                        format!(
                            "{marker}{}. {}  ·  {}",
                            index + 1,
                            item.from,
                            time(item.since)
                        ),
                        body.join("\n"),
                    ));
                }
                if entries.is_empty() {
                    "You're caught up."
                } else if requests.len() > 1 {
                    entries[..=inbox.selected].rotate_right(1);
                    for (order, choice) in requests.iter().enumerate() {
                        if !choice.selected {
                            let at = if order < inbox.selected {
                                order + 1
                            } else {
                                order
                            };
                            actions.insert(at, Target::Request(choice.version.clone()));
                        }
                    }
                    "Select a request here or use Requests. Review it before answering. Open Terminal for approvals."
                } else {
                    "Review each request before you answer. Open Terminal for approvals and other actions."
                }
            }
            5 => {
                for client in &home.usage.clients {
                    let name = client.client.name();
                    let mut amount = Balance::new(client, connected).label;
                    if connected
                        && let Some(next) =
                            crate::forecast::line(client.outlook, self.now, self.utc_offset)
                    {
                        let kind = match client.outlook {
                            Outlook::Depleted { at, .. } if at > self.now => "Estimate",
                            Outlook::Spare { .. } | Outlook::OnPace { .. } => "Estimate",
                            _ => "Status",
                        };
                        amount.push_str(&format!("\n{kind}  ·  {next}"));
                    }
                    entries.push((name.into(), amount));
                }
                use crate::usage::RecoveryKey;
                use vapor_proto::home::{Client, Rex};
                let menu = if connected {
                    self.recovery_menu(&self.desktop_draft())
                } else {
                    None
                };
                for (index, login) in home.usage.logins.iter().enumerate() {
                    if let Some(offer) = menu
                        .as_ref()
                        .and_then(|menu| menu.offer(RecoveryKey::Login(index)))
                    {
                        actions.insert(entries.len(), Target::Recovery(Box::new(offer)));
                    }
                    let late = crate::usage::late(login, self.now);
                    let fresh = connected && late.is_none();
                    let state = match &login.state {
                        LoginState::Ready if !fresh => "Last seen ready",
                        LoginState::Ready => "Ready",
                        LoginState::Empty => "Out of usage",
                        LoginState::SignedOut => "Signed out",
                        LoginState::OnHold { .. } => "On hold",
                        LoginState::Parked => "Waiting for shared sign-in",
                        LoginState::Kept => "Reserved for a mission",
                        LoginState::Unknown => "Not checked yet",
                    };
                    let mut lines = vec![state.to_string()];
                    let count = login.agents();
                    let noun = if login.agents.is_some() {
                        "agent"
                    } else {
                        "session"
                    };
                    let plural = if count == 1 { "" } else { "s" };
                    lines.push(format!("{count} {noun}{plural}"));
                    if let Some(age) = late {
                        lines.push(format!("Stale reading  ·  {age}"));
                    } else if connected
                        && login.state == LoginState::Ready
                        && let Some(speed) = login.speed.filter(|s| *s > 0)
                    {
                        lines.push(format!(
                            "Three-hour average  ·  {}",
                            crate::usage::rate(speed)
                        ));
                    }
                    if let LoginState::OnHold { reason, until } = &login.state {
                        lines.push(reason.clone());
                        if connected && let Some(at) = until.filter(|at| *at > self.now) {
                            let time = crate::forecast::clock(at, self.now, self.utc_offset);
                            lines.push(format!("Hold ends  ·  {time}"));
                        }
                    }
                    if let Some(read) = login.read {
                        lines.push(format!("Last checked  ·  {}", time(read)));
                    }
                    lines.extend(login.trouble.iter().cloned());
                    for window in &login.windows {
                        let live = fresh
                            && matches!(
                                login.state,
                                LoginState::Ready | LoginState::Empty | LoginState::Kept
                            );
                        let mut line = match window.left {
                            101.. => format!("{}  ·  Unknown", window.name),
                            left if live => format!("{}  ·  {left}% left", window.name),
                            left => format!("{}  ·  Last read {left}%", window.name),
                        };
                        if live && let Some(at) = window.resets.filter(|at| *at > self.now) {
                            let time = crate::forecast::clock(at, self.now, self.utc_offset);
                            line.push_str(&format!("  ·  Resets {time}"));
                        }
                        lines.push(line);
                    }
                    entries.push((
                        format!("{}  ·  {}", login.client.name(), login.name),
                        lines.join("\n"),
                    ));
                }
                if let Some(menu) = menu {
                    for (client, _) in Client::subscriptions() {
                        if let Some(offer) = menu.offer(RecoveryKey::Add(client)) {
                            let subject = offer.subject.clone();
                            actions.insert(entries.len(), Target::Recovery(Box::new(offer)));
                            entries.push((subject, "Opens a sign-in pane in Rex.".into()));
                        }
                    }
                }
                if crate::picker::restricted(home) {
                    "Open Terminal to check connection requirements for this folder."
                } else if connected && home.rex != Rex::Connected {
                    "Connect Rex to open sign-in panes. Terminal has setup details."
                } else if entries.is_empty() {
                    "No usage readings yet. Open Terminal to connect an account."
                } else if actions.is_empty() {
                    "Open Terminal to manage connections."
                } else {
                    "Review a reading or sign-in before continuing. Terminal has more login actions."
                }
            }
            6 => {
                let settings = &home.settings;
                if let Some(quality) = &settings.quality {
                    let mut description = vec![quality.means(quality.value)];
                    description.extend(quality.note.as_deref());
                    description.extend(quality.fixed.as_deref());
                    entries.push((
                        format!("Default effort  ·  {}", quality.value.label()),
                        description.join("\n"),
                    ));
                }
                let draft = self.desktop_draft();
                for row in &settings.rows {
                    if connected && let Some(offer) = self.preference(row.setting, &draft) {
                        actions.insert(entries.len(), Target::Preference(offer));
                    }
                    let value = if row.on { "On" } else { "Off" };
                    let mut description = vec![row.says()];
                    description.extend(row.fixed.as_deref());
                    entries.push((
                        format!("{}  ·  {value}", row.setting.label()),
                        description.join("\n"),
                    ));
                }
                if let Some(model) = &settings.local_model {
                    entries.push(("Local model".into(), model.clone()));
                }
                let awake = match home.wake.mode {
                    WakeMode::Automatic => "Automatic during work",
                    WakeMode::Awake => "Keep awake until turned off",
                    WakeMode::Unlocked => "Keep the display on while idle",
                };
                entries.push(("Keep awake".into(), awake.into()));
                if settings.confirmed {
                    if actions.is_empty() {
                        "Open Terminal for setup, model choices and more settings."
                    } else {
                        "Select a switch to review one change. Open Terminal for setup and model choices."
                    }
                } else {
                    "These are suggestions. Review them in Terminal before continuing."
                }
            }
            7 => {
                entries.extend([
                    (
                        "Find sessions".into(),
                        "Command F on Mac, Ctrl F on Linux. Return opens the first result.".into(),
                    ),
                    (
                        "Filter sessions by status".into(),
                        "Option Command F on Mac, Ctrl Shift F on Linux. Choose All to remove the filter.".into(),
                    ),
                    (
                        "Focus the prompt".into(),
                        "Command L on Mac, Ctrl L on Linux".into(),
                    ),
                    (
                        "Change text size".into(),
                        "Command + or − on Mac, Ctrl + or − on Linux".into(),
                    ),
                    (
                        "Undo and redo in the prompt".into(),
                        "Command Z and Shift Command Z on Mac, Ctrl Z and Shift Ctrl Z on Linux"
                            .into(),
                    ),
                    ("Find in reader".into(), "Shift Command F on Mac, Ctrl Alt F on Linux. Return finds the next match. Shift Return goes back. Escape closes Find.".into()),
                    ("Copy a text block".into(), "Select text in the reader, then press Option Command C on Mac or Ctrl Alt C on Linux.".into()),
                    ("Show or hide the sidebar".into(), "Control Command S on Mac, Ctrl Shift S on Linux".into()),
                    ("Go to a section".into(), "Command K on Mac, Ctrl K on Linux".into()),
                    ("Reply to the selected session".into(), "Command R on Mac, Ctrl R on Linux".into()),
                    ("Return to a new prompt".into(), "Command N on Mac, Ctrl N on Linux".into()),
                    ("Insert file paths".into(), "Shift Command O on Mac, Shift Ctrl O on Linux".into()),
                    ("Review a draft".into(), "Shift Command Return on Mac, Shift Ctrl Return on Linux. Sending requires a separate confirmation.".into()),
                    ("Cancel a review".into(), "Escape".into()),
                    ("Keep a copy beside your work".into(), "Command Shift P on Mac, Ctrl Shift P on Linux. The copy is read-only.".into()),
                ]);
                "Open Terminal for the full list of terminal keys."
            }
            _ => return None,
        };
        let passages: Vec<_> = entries
            .iter()
            .map(|(label, text)| (label.as_str(), text.as_str(), false))
            .collect();
        let mut doc = Document::default();
        doc.rows = presentation::Reader {
            selection: Some([NAMES[usize::from(section)], "", "", summary]),
            passages: &passages,
            connected,
            empty: false,
            filtered: false,
            usage: "",
            needs: &[],
            missions: &[],
        }
        .paragraphs_with_items(|paragraph, source| {
            if let presentation::ReaderItem::Heading(at) = source
                && let Some(action) = actions.remove(&at)
            {
                doc.page_link(paragraph, action);
            }
        })?;
        Some(doc)
    }
}
