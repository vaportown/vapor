// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Section labels and content come from the same Home snapshot as the
//! prompt. Browsing cannot open the terminal, acknowledge a request,
//! or change a setting.
use super::{Route, Screen, Which};
use crate::missions;
use serde::Serialize;
use vapor_core::presentation;
use vapor_proto::home::{ClientUse, LoginState, Mission, Outlook, Secs, WakeMode};

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(super) struct Balance {
    client: &'static str,
    pub label: String,
    pub left: Option<u8>,
}

impl Balance {
    pub fn new(client: &ClientUse, online: bool) -> Self {
        let last = !online || matches!(client.outlook, Outlook::Stale { .. });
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
    action: u8,
    terminal: Route,
}

impl Controls {
    pub fn new(page: u8, caps: [bool; 6]) -> Option<Self> {
        let plan = presentation::navigation(page, caps)?;
        let choices = (0..8u8)
            .filter(|i| plan.menu & (1 << i) != 0)
            .map(|page| Choice {
                page,
                label: NAMES[usize::from(page)],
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
            action: plan.action,
            terminal,
        })
    }

    pub fn session(&self) -> bool {
        matches!(self.page, 1 | 2)
    }
}

/// [missions.list] The full reader has room for both reports. Name the
/// older manager status so that it cannot look like a newer observation.
fn updates(mission: &Mission, now: Secs) -> Vec<String> {
    let summary = &mission.summary;
    let mut lines = Vec::new();
    if !summary.incomplete {
        let status = mission.status.trim();
        if summary.status_first && !status.is_empty() {
            lines.push(status.to_owned());
        }
        for report in summary.reports() {
            lines.push(format!(
                "{} · {}",
                missions::report_heading(report, now),
                report.text
            ));
        }
        if status.is_empty() {
            lines.push(mission.brief.clone());
        } else if !summary.status_first {
            lines.push(if summary.latest.is_some() {
                format!("{} · {status}", missions::status_heading(summary))
            } else {
                status.to_owned()
            });
        }
    }
    lines.extend(missions::progress_lines(summary, now));
    lines
}

impl Screen {
    pub(super) fn desktop_page(
        &self,
        section: u8,
        connected: bool,
    ) -> Option<Vec<presentation::Paragraph>> {
        let home = &self.home;
        let time = |at: Secs| crate::tiles::time(at, self.now, self.utc_offset);
        let mut entries = Vec::<(String, String)>::new();
        let summary = match section {
            3 => {
                for item in &home.needs {
                    let mut body = vec![item.text.as_str()];
                    body.extend(item.detail.as_deref());
                    body.extend(item.held.as_deref());
                    entries.push((
                        format!("{}  ·  {}", item.from, time(item.since)),
                        body.join("\n"),
                    ));
                }
                if entries.is_empty() {
                    "You're caught up."
                } else {
                    "Review each request before you answer. Open Terminal for approvals and other actions."
                }
            }
            4 => {
                let cx = self.cx(Which::Missions);
                for mission in missions::in_order(home, false) {
                    let state = missions::session_state(
                        mission,
                        mission.request(&home.needs).is_some(),
                        &cx,
                    );
                    let mut lines = updates(mission, self.now);
                    if !mission.folder.is_empty() {
                        lines.push(mission.folder.clone());
                    }
                    if let Some((week, all)) = missions::used(mission) {
                        lines.push(format!("{week}  ·  {all}"));
                        if let Some(limit) = mission.limit.filter(|n| *n > 0) {
                            lines.push(format!("Weekly limit  ·  {limit} fuel"));
                        }
                        lines.push(crate::fuel::PRICE.into());
                    }
                    if let Some(checks) = &mission.checks {
                        lines.push(checks.summary());
                        lines.extend(checks.problem.iter().cloned());
                    }
                    if let Some(next) = mission.next_check {
                        let label = if next <= self.now {
                            "Check due"
                        } else {
                            "Next check"
                        };
                        lines.push(format!("{label}  ·  {}", time(next)));
                    }
                    if !mission.workers.is_empty() {
                        lines.push(format!("Workers  ·  {}", mission.workers.len()));
                    }
                    lines.extend(mission.findings.iter().map(|f| f.text.clone()));
                    lines.extend(mission.waiting.iter().cloned());
                    if let Some(log) = mission.log.first()
                        && !mission.summary.incomplete
                        && log.text.trim() != mission.status.trim()
                        && !missions::covered(mission, log)
                    {
                        lines.push(format!("{}  ·  {}\n{}", log.by, time(log.at), log.text));
                    }
                    entries.push((format!("{}  ·  {state}", mission.title), lines.join("\n")));
                }
                if entries.is_empty() {
                    "No current missions."
                } else {
                    "Open Terminal for full histories and mission controls."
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
                            Outlook::Spare { .. }
                            | Outlook::Depleted { .. }
                            | Outlook::OnPace { .. } => "Estimate",
                            _ => "Status",
                        };
                        amount.push_str(&format!("\n{kind}  ·  {next}"));
                    }
                    entries.push((name.into(), amount));
                }
                for login in &home.usage.logins {
                    let state = match &login.state {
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
                    if let Some(age) = crate::usage::late(login, self.now) {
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
                    if let LoginState::OnHold { reason, .. } = &login.state {
                        lines.push(reason.clone());
                    }
                    if let Some(read) = login.read {
                        lines.push(format!("Last checked  ·  {}", time(read)));
                    }
                    lines.extend(login.trouble.iter().cloned());
                    for window in &login.windows {
                        let mut line = format!("{}  ·  {}% left", window.name, window.left);
                        if let Some(at) = window.resets {
                            line.push_str(&format!("  ·  Resets {}", time(at)));
                        }
                        lines.push(line);
                    }
                    entries.push((
                        format!("{}  ·  {}", login.client.name(), login.name),
                        lines.join("\n"),
                    ));
                }
                if entries.is_empty() {
                    "No usage readings yet. Open Terminal to connect an account."
                } else {
                    "Open Terminal to manage connections."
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
                for row in &settings.rows {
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
                    "Open Terminal to change these settings."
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
                    ("Copy a text block".into(), "Select text in the reader, then press Option Command C on Mac or Ctrl Alt C on Linux.".into()),
                    ("Show or hide the sidebar".into(), "Control Command S on Mac, Ctrl Shift S on Linux".into()),
                    ("Go to a section".into(), "Command K on Mac, Ctrl K on Linux".into()),
                    ("Reply to the selected session".into(), "Command R on Mac, Ctrl R on Linux".into()),
                    ("Return to a new prompt".into(), "Command N on Mac, Ctrl N on Linux".into()),
                    ("Insert file paths".into(), "Shift Command O on Mac, Shift Ctrl O on Linux".into()),
                    ("Review a draft".into(), "Shift Command Return on Mac, Shift Ctrl Return on Linux. Sending requires a separate confirmation.".into()),
                    ("Cancel a review".into(), "Escape".into()),
                ]);
                "Open Terminal for the full list of terminal keys."
            }
            _ => return None,
        };
        let passages: Vec<_> = entries
            .iter()
            .map(|(label, text)| (label.as_str(), text.as_str(), false))
            .collect();
        presentation::Reader {
            selection: Some([NAMES[usize::from(section)], "", "", summary]),
            passages: &passages,
            connected,
            empty: false,
            filtered: false,
            usage: "",
            needs: &[],
            missions: &[],
        }
        .paragraphs()
    }
}
