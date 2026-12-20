// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! First-run setup shares the workspace's terminal guard and signal handling.
//! Only the local CLI can supply the service and import operations.
use crate::ui::{color, shortcut_rows_with_targets};
use crossterm::event::{
    self, Event, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph, Wrap},
};
use std::{io, thread::JoinHandle, time::Duration};
use vapor_core::mission_routing::MissionRoutingPreferences;
use vapor_proto::{ProviderKind, surface};

mod summaries;
pub use summaries::SummarySetup;

pub type Request = fn(Action) -> io::Result<JoinHandle<Step>>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Action {
    Check,
    Install,
    Start,
    Retry,
    Import,
    SummaryStatus,
    Summarize(SummarySetup),
    Originals(String),
}

#[derive(Debug, Eq, PartialEq)]
pub enum Step {
    Waiting(Action),
    Install,
    ResumeInstall,
    Start,
    Retry(&'static str),
    Foreground(String),
    AddHarnesses,
    SignIn,
    Unavailable,
    Routing {
        ready: Vec<ProviderKind>,
        unavailable: usize,
        preferences: Option<MissionRoutingPreferences>,
    },
    Summaries(SummarySetup),
    Review(SummarySetup),
    Unconfirmed,
    Workspace,
    OpenCode,
    Quit,
}

pub struct Panel {
    step: Step,
    offer_opencode: bool,
    details: bool,
    offset: u16,
    last: u16,
    visible: u16,
    targets: Vec<(Rect, KeyCode)>,
}

impl Panel {
    pub fn new(step: Step) -> Self {
        Self {
            step,
            offer_opencode: false,
            details: false,
            offset: 0,
            last: 0,
            visible: 0,
            targets: Vec::new(),
        }
    }

    /// Show the separate OpenCode launch only when the caller can handle it.
    pub fn with_opencode(mut self, available: bool) -> Self {
        self.offer_opencode = available;
        self
    }

    pub fn update(&mut self, step: Step) {
        // A worker may finish between the last keypress and the next poll.
        if !matches!(self.step, Step::Quit | Step::Workspace | Step::OpenCode) {
            *self = Self::new(step).with_opencode(self.offer_opencode);
        }
    }

    fn can_start_opencode(&self) -> bool {
        // The separate launch needs neither a running service nor an import.
        self.offer_opencode
            && matches!(
                self.step,
                Step::Install
                    | Step::ResumeInstall
                    | Step::Start
                    | Step::Retry(_)
                    | Step::Foreground(_)
                    | Step::AddHarnesses
                    | Step::SignIn
                    | Step::Unavailable
            )
    }

    pub fn key(&mut self, key: KeyCode) -> Option<Action> {
        use KeyCode::*;
        // Separate keys keep a repeated installation command from consenting to import.
        if let Step::Summaries(setup) = &mut self.step
            && setup.change(key)
        {
            self.offset = 0;
            return None;
        }
        let action = match (&self.step, key) {
            (_, Char('q')) => return self.finish(Step::Quit),
            (Step::Waiting(Action::Check | Action::Retry | Action::SummaryStatus), Esc) => {
                return self.finish(Step::Workspace);
            }
            (Step::Waiting(_), _) => return None,
            (Step::Routing { .. }, Char('d')) if !self.details => return self.show_details(true),
            (Step::Routing { .. }, Esc) if self.details => return self.show_details(false),
            (Step::Routing { .. } | Step::Unavailable, Esc) => {
                return self.finish(Step::AddHarnesses);
            }
            (Step::Routing { .. }, Enter) | (Step::Unconfirmed, Char('r')) => Action::SummaryStatus,
            (Step::Summaries(setup), Char('s')) if setup.selected().is_some() => {
                return self.finish(Step::Review(setup.clone()));
            }
            (Step::Summaries(setup), Char('o')) => Action::Originals(setup.host.clone()),
            (Step::Review(setup), Esc) => return self.finish(Step::Summaries(setup.clone())),
            (Step::Review(setup), Char('y')) if self.visible > 0 && self.offset >= self.last => {
                Action::Summarize(setup.clone())
            }
            (_, Esc) | (Step::Unavailable | Step::Unconfirmed, Enter) => {
                return self.finish(Step::Workspace);
            }
            (Step::Install, Char('i')) | (Step::ResumeInstall, Char('r')) => Action::Install,
            (Step::Start, Char('s')) => Action::Start,
            (
                Step::Retry(_)
                | Step::Foreground(_)
                | Step::Install
                | Step::Start
                | Step::Unavailable,
                Char('r'),
            ) => Action::Retry,
            (_, Char('o')) if self.can_start_opencode() => return self.finish(Step::OpenCode),
            (Step::AddHarnesses | Step::SignIn | Step::Unavailable, Char('f')) => Action::Import,
            (_, Up | PageUp | Down | PageDown | Home | End) => {
                self.offset = crate::scroll::position(
                    key,
                    self.offset.into(),
                    self.last.into(),
                    self.visible.into(),
                )? as u16;
                return None;
            }
            _ => return None,
        };
        self.update(Step::Waiting(action.clone()));
        Some(action)
    }

    fn finish(&mut self, step: Step) -> Option<Action> {
        self.update(step);
        None
    }

    fn show_details(&mut self, show: bool) -> Option<Action> {
        self.details = show;
        self.offset = 0;
        self.targets.clear();
        None
    }

    pub fn mouse(&mut self, mouse: MouseEvent) -> Option<Action> {
        if !mouse.modifiers.is_empty() {
            return None;
        }
        let key = match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let at = Position::new(mouse.column, mouse.row);
                self.targets.iter().find(|(rect, _)| rect.contains(at))?.1
            }
            MouseEventKind::ScrollDown => KeyCode::Down,
            MouseEventKind::ScrollUp => KeyCode::Up,
            _ => return None,
        };
        self.key(key)
    }

    fn content(&self) -> (&'static str, Vec<Line<'static>>) {
        let accent = Style::new().fg(color(surface::ACCENT));
        let service = "Local service";
        let add = "Add harnesses";
        match &self.step {
            Step::Waiting(action) => {
                let message = match action {
                    Action::Check | Action::Retry => "Checking the local service…",
                    Action::Install => "Installing the local service…",
                    Action::Start => "Starting the local service…",
                    Action::Import => "Finding and importing sign-ins…",
                    Action::SummaryStatus => "Checking summary settings and models on this host…",
                    Action::Summarize(_) | Action::Originals(_) => "Confirming your summary settings…",
                };
                (match action {
                    Action::Import => add,
                    Action::SummaryStatus | Action::Summarize(_) | Action::Originals(_) => "Session summaries",
                    _ => service,
                }, vec![message.into()])
            }
            Step::Install => (service, vec![
                "Vapor uses a local service to manage your sign-ins and sessions.".into(),
                "Install it for your user and start it at login.".into(),
            ]),
            Step::ResumeInstall => (service, vec![
                "Vapor saved the service file but did not finish setup.".into(),
                "Retry to reload the service, enable it at login, and start it.".into(),
            ]),
            Step::Start => (service, vec![
                "The local Vapor service is installed but stopped.".into(),
                "Start it to manage your sign-ins and sessions.".into(),
            ]),
            Step::Retry(message) => (service, vec![(*message).into()]),
            Step::Foreground(binary) => (service, vec![
                "The user service is unavailable. Run this in a second terminal and leave it open.".into(),
                Line::styled(format!("{} --state ~/.config/vapor/pool.json", shell_words::quote(binary)), accent),
                "Return here and retry.".into(),
            ]),
            // spec[impl onboarding.harness.first]
            Step::AddHarnesses => (add, vec![
                "Each AI subscription you add is a harness.".into(),
                "Find and import sign-ins for Claude Code, Codex, and Antigravity on this machine.".into(),
            ]),
            Step::SignIn => (add, vec![
                "Open a second terminal.".into(),
                "Sign in to Claude Code, Codex, or Antigravity on this machine.".into(),
                "Return here to find and import your sign-ins.".into(),
            ]),
            Step::Unavailable => (add, vec![
                "No harness is ready. Retry to check again.".into(),
                "Sign in from a second terminal if needed, then choose Find and import.".into(),
                "For limits and holds, open the workspace and press 2 for Pool.".into(),
            ]),
            // spec[impl harness.provider.grouping]
            // spec[impl onboarding.harness.several]
            // spec[impl routing.config.visible]
            Step::Routing { preferences, .. } if self.details => {
                let mut lines = Vec::new();
                if let Some(prefs) = preferences {
                    lines.push("For Missions, Vapor tries available model families in this order.".into());
                    for (label, families) in [
                        ("Writing and design", &prefs.taste),
                        ("Complex work", &prefs.complex),
                        ("Routine work", &prefs.routine),
                    ] {
                        let names = families.iter().map(|f| format!("{f:?}")).collect::<Vec<_>>();
                        lines.push(format!("{label} · {}", names.join(", ")).into());
                    }
                } else {
                    lines.push("Vapor could not read your Mission settings. Check ~/.config/vapor/mission-routing.json.".into());
                }
                ("Routing details", lines)
            }
            Step::Routing { ready, unavailable, .. } => {
                let mut lines = vec!["Start a session in your project folder.".into()];
                for (provider, name, command) in [
                    (ProviderKind::Claude, "Claude Code", "vapor claude"),
                    (ProviderKind::Codex, "Codex", "vapor codex"),
                    (ProviderKind::Antigravity, "Antigravity", "vapor agy"),
                ] {
                    let n = ready.iter().filter(|p| **p == provider).count();
                    if n > 0 {
                        let noun = if n == 1 { "harness" } else { "harnesses" };
                        lines.push(format!("{name} · {n} {noun} ready").into());
                        lines.push(Line::styled(command, accent));
                    }
                }
                if *unavailable > 0 {
                    lines.push(format!("{unavailable} unavailable. Check your sign-ins and quota, then go back to retry.").into());
                }
                lines.push(Line::default());
                lines.push("Vapor picks a subscription based on quota and active sessions.".into());
                ("Set up routing", lines)
            }
            Step::Summaries(setup) => ("Session summaries", setup.options()),
            Step::Review(setup) => ("Review summaries", setup.disclosure()),
            Step::Unconfirmed => ("Check summary settings",vec![
                "Vapor couldn’t confirm your choice. Retry to read the host’s settings, or continue without changes.".into(),
                "Use vapor history auto-summaries status to check this host.".into(),
            ]),
            Step::Workspace | Step::Quit | Step::OpenCode => ("", Vec::new()),
        }
    }

    pub fn draw(&mut self, frame: &mut Frame<'_>) {
        use KeyCode::{Char, Down, Enter, Esc, Up};
        self.targets.clear();
        let area = frame.area();
        if area.is_empty() {
            return;
        }
        let width = area.width.saturating_sub(2).clamp(1, 68);
        let x = area.x + (area.width - width) / 2;
        let (heading, lines) = self.content();
        let text = Style::new().fg(color(surface::PAPER));
        let paragraph = Paragraph::new(lines).style(text).wrap(Wrap { trim: true });
        let rows = paragraph.line_count(width).min(u16::MAX as usize) as u16;
        let mut keys = match self.step {
            Step::Install => vec![("i Install and start", Char('i')), ("r Retry", Char('r'))],
            Step::Start => vec![("s Start service", Char('s')), ("r Retry", Char('r'))],
            Step::Retry(_) | Step::Foreground(_) | Step::ResumeInstall => {
                vec![("r Retry", Char('r'))]
            }
            Step::Unavailable => vec![
                ("r Retry", Char('r')),
                ("f Find and import", Char('f')),
                ("Enter Open workspace", Enter),
            ],
            Step::AddHarnesses | Step::SignIn => vec![("f Find and import", Char('f'))],
            Step::Routing { .. } => vec![("Enter Summaries", Enter)],
            Step::Summaries(ref setup) => {
                let mut options = vec![("o Original replies", Char('o'))];
                if setup.selected().is_some() {
                    options.insert(0, ("s Review summaries", Char('s')));
                    options.push(("a Sources", Char('a')));
                    if setup.has_models() {
                        options.push(("m Model", Char('m')));
                    }
                    if setup.has_efforts() {
                        options.push(("e Effort", Char('e')));
                    }
                }
                options
            }
            Step::Review(_) => vec![("y Send to Claude Sonnet", Char('y'))],
            Step::Unconfirmed => vec![("r Retry", Char('r')), ("Enter Continue", Enter)],
            _ => Vec::new(),
        };
        if self.can_start_opencode() {
            keys.push(("o OpenCode · local or paid", Char('o')));
        }
        if matches!(self.step, Step::Routing { .. }) && !self.details {
            keys.push(("d Details", Char('d')));
        }
        if !matches!(
            self.step,
            Step::Waiting(
                Action::Install
                    | Action::Start
                    | Action::Import
                    | Action::Summarize(_)
                    | Action::Originals(_)
            )
        ) {
            keys.push((
                if matches!(
                    self.step,
                    Step::Routing { .. } | Step::Unavailable | Step::Review(_)
                ) {
                    "Esc Back"
                } else {
                    "Esc Skip"
                },
                Esc,
            ));
        }
        keys.push(("q Quit", Char('q')));
        let mut shortcuts = |keys: &[(&'static str, KeyCode)]| {
            self.targets.clear();
            let labels: Vec<_> = keys.iter().map(|(label, _)| *label).collect();
            shortcut_rows_with_targets(width, 3, &labels, |index, rect| {
                self.targets.push((rect, keys[index].1));
            })
        };
        let mut hints = shortcuts(&keys);
        if rows.saturating_add(1 + hints.len() as u16) > area.height {
            keys.extend([("↑ Up", Up), ("↓ Down", Down)]);
            hints = shortcuts(&keys);
        }
        let footer = hints.len() as u16;
        let gap = u16::from(rows.saturating_add(footer + 3) <= area.height);
        let body = area.height.saturating_sub(footer + 1 + gap * 2).min(rows);
        let y = area.y + area.height.saturating_sub(footer + 1 + gap * 2 + body) / 2;
        let bottom = y.saturating_add(1 + gap * 2 + body);
        for (rect, _) in &mut self.targets {
            rect.x += x;
            rect.y = rect.y.saturating_add(bottom);
        }
        self.last = rows.saturating_sub(body);
        self.visible = body;
        self.offset = self.offset.min(self.last);
        frame.render_widget(
            Block::default().style(Style::new().bg(color(surface::PANEL))),
            area,
        );
        frame.render_widget(
            Line::from(vec![
                Span::styled("Vapor · ", Style::new().fg(color(surface::ACCENT))),
                Span::styled(heading, text.add_modifier(Modifier::BOLD)),
            ]),
            Rect::new(x, y, width, 1),
        );
        frame.render_widget(
            paragraph.scroll((self.offset, 0)),
            Rect::new(x, y + 1 + gap, width, body).intersection(area),
        );
        frame.render_widget(
            Paragraph::new(hints),
            Rect::new(x, bottom, width, footer).intersection(area),
        );
    }
}

// spec[impl onboarding.first-run.cli]
pub(super) fn run<W: io::Write>(
    terminal: &mut Terminal<CrosstermBackend<W>>,
    guard: &crate::TerminalGuard,
    signals: &crate::ExitSignals,
    request: Request,
    offer_opencode: bool,
) -> io::Result<Option<crate::TuiExit>> {
    let mut panel = Panel::new(Step::Waiting(Action::Check)).with_opencode(offer_opencode);
    let no_color = crate::graphics::no_color();
    let mut pending = Some(request(Action::Check));
    let mut redraw = true;
    while signals.received().is_none() {
        // Each worker produces exactly one step. Quit and Skip can detach a
        // pending check, so only join a worker once it has finished.
        if let Some(job) = pending.take_if(|result| match result {
            Ok(worker) => worker.is_finished(),
            Err(_) => true,
        }) {
            let step = job.ok().and_then(|worker| worker.join().ok());
            panel.update(step.unwrap_or(Step::Retry(
                "Setup stopped. Retry to check the local service.",
            )));
            redraw = true;
        }
        match panel.step {
            Step::Workspace => return Ok(None),
            Step::OpenCode => return Ok(Some(crate::TuiExit::OpenCode)),
            Step::Quit => break,
            _ => {}
        }
        if redraw {
            terminal.draw(|frame| {
                panel.draw(frame);
                crate::ui::finish_frame(frame, no_color);
            })?;
            redraw = false;
        }
        if !guard.poll(Duration::from_millis(60))? {
            continue;
        }
        let action = match event::read()? {
            Event::Key(k) if crate::scroll::navigable_event(k) => {
                if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
                    break;
                }
                if !k.modifiers.is_empty() {
                    continue;
                }
                panel.key(k.code)
            }
            Event::Mouse(mouse) => panel.mouse(mouse),
            Event::Resize(..) => None,
            _ => continue,
        };
        if let Some(action) = action {
            pending = Some(request(action));
        }
        redraw = true;
    }
    Ok(Some(crate::TuiExit::Quit))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use ratatui::backend::TestBackend;

    fn screen(panel: &mut Panel, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| panel.draw(frame)).unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    // spec[verify onboarding.harness.first]
    #[test]
    fn first_run_offers_opencode_only_when_the_cli_can_launch_it() {
        for (width, height) in [(30, 14), (100, 24)] {
            let mut fresh = Panel::new(Step::Install).with_opencode(true);
            let service = screen(&mut fresh, width, height);
            assert!(service.contains("o OpenCode · local or paid"), "{service}");
            assert_eq!(fresh.key(KeyCode::Char('o')), None);
            assert_eq!(fresh.step, Step::OpenCode);
            let mut panel = Panel::new(Step::AddHarnesses);
            assert!(!screen(&mut panel, width, height).contains("OpenCode"));
            assert_eq!(panel.key(KeyCode::Char('o')), None);
            assert_eq!(panel.step, Step::AddHarnesses);
            let mut panel = panel.with_opencode(true);
            let visible = screen(&mut panel, width, height);
            assert!(visible.contains("o OpenCode · local or paid"), "{visible}");
            assert!(visible.contains("f Find and import"), "{visible}");
            assert_eq!(panel.key(KeyCode::Char('f')), Some(Action::Import));
            assert_eq!(panel.key(KeyCode::Char('o')), None);
            assert_eq!(panel.step, Step::Waiting(Action::Import));
            panel.update(Step::SignIn);
            assert!(screen(&mut panel, width, height).contains("o OpenCode"));
            let &(rect, _) = panel
                .targets
                .iter()
                .find(|(_, key)| *key == KeyCode::Char('o'))
                .unwrap();
            let click = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: rect.x,
                row: rect.y,
                modifiers: KeyModifiers::NONE,
            };
            assert_eq!(panel.mouse(click), None);
            panel.update(Step::AddHarnesses);
            assert_eq!(panel.step, Step::OpenCode);
        }
    }

    #[test]
    fn first_run_a_queued_reply_cannot_undo_quit_or_skip() {
        for (key, expected) in [
            (KeyCode::Char('q'), Step::Quit),
            (KeyCode::Esc, Step::Workspace),
        ] {
            let mut panel = Panel::new(Step::Waiting(Action::Check));
            panel.key(key);
            panel.update(Step::Install);
            assert_eq!(panel.step, expected);
        }
    }

    #[test]
    fn first_run_keeps_the_launch_command_and_routing_explanation_above_the_fold() {
        let mut panel = Panel::new(Step::Routing {
            ready: vec![ProviderKind::Claude],
            unavailable: 0,
            preferences: None,
        });
        let compact = screen(&mut panel, 30, 13);
        assert!(
            compact.contains("vapor claude") && compact.contains("quota"),
            "{compact}"
        );
        assert_eq!(panel.last, 0, "{compact}");
        assert!(!compact.contains("↓ Down"));
        assert_eq!(panel.key(KeyCode::Enter), Some(Action::SummaryStatus));
        assert_eq!(panel.step, Step::Waiting(Action::SummaryStatus));
    }

    // spec[verify summary.turn.automatic] spec[verify helper.vendor-setting]
    #[test]
    fn setup_needs_a_separate_review_before_sending_and_can_choose_replies() {
        let choice = SummarySetup::new(
            "test".into(),
            vec![
                ("sonnet".into(), vec!["low".into(), "medium".into()]),
                ("claude-sonnet-4-6".into(), vec!["low".into()]),
            ],
        );
        let mut panel = Panel::new(Step::Summaries(choice.clone()));
        let wide = screen(&mut panel, 82, 25);
        assert!(wide.contains("Recommended") && wide.contains("Claude Sonnet"));
        assert_eq!(panel.key(KeyCode::Enter), None);
        assert_eq!(panel.key(KeyCode::Char('a')), None);
        assert_eq!(panel.key(KeyCode::Char('e')), None);
        assert_eq!(panel.key(KeyCode::Char('s')), None);
        let narrow = screen(&mut panel, 30, 12);
        assert!(narrow.contains("Review"));
        assert_eq!(panel.key(KeyCode::Char('s')), None);
        assert_eq!(
            panel.key(KeyCode::Char('y')),
            None,
            "consent below the fold"
        );
        panel.key(KeyCode::End);
        let Some(Action::Summarize(send)) = panel.key(KeyCode::Char('y')) else {
            panic!("expected confirmed selection");
        };
        assert!(send.all);
        assert_eq!(send.selected(), Some(("sonnet", "medium")));
        assert_eq!(panel.key(KeyCode::Char('y')), None);
        let mut cancel = Panel::new(Step::Summaries(choice.clone()));
        cancel.key(KeyCode::Char('s'));
        cancel.key(KeyCode::Esc);
        assert_eq!(cancel.key(KeyCode::Char('y')), None);
        assert_eq!(
            cancel.key(KeyCode::Char('o')),
            Some(Action::Originals("test".into()))
        );
        let mut unavailable = Panel::new(Step::Summaries(SummarySetup::new("test".into(), vec![])));
        assert_eq!(unavailable.key(KeyCode::Char('s')), None);
        assert_eq!(unavailable.key(KeyCode::Char('y')), None);
    }

    #[test]
    fn first_run_retries_a_custom_installation_and_can_skip_or_quit() {
        let mut panel = Panel::new(Step::Foreground("/opt/Dev Tools/vapord".to_owned()));
        assert!(screen(&mut panel, 100, 20).contains("'/opt/Dev Tools/vapord' --state"));
        assert_eq!(panel.key(KeyCode::Char('r')), Some(Action::Retry));
        panel.key(KeyCode::Esc);
        assert_eq!(panel.step, Step::Workspace);
        panel = Panel::new(Step::Start);
        assert_eq!(panel.key(KeyCode::Char('i')), None);
        assert_eq!(panel.key(KeyCode::Char('s')), Some(Action::Start));
        panel.key(KeyCode::Char('q'));
        assert_eq!(panel.step, Step::Quit);
    }

    #[test]
    fn first_run_explains_which_retry_changes_the_service() {
        let mut panel = Panel::new(Step::ResumeInstall);
        let retry = screen(&mut panel, 100, 20);
        assert!(retry.contains("enable it at login") && retry.contains("r Retry"));
        assert_eq!(panel.key(KeyCode::Char('r')), Some(Action::Install));
        panel.update(Step::Unavailable);
        let limited = screen(&mut panel, 30, 18);
        assert!(
            limited.contains("Pool") && limited.contains("Enter Open"),
            "{limited}"
        );
        assert!(
            limited.contains("Sign in") && limited.contains("f Find and import"),
            "{limited}"
        );
        assert_eq!(panel.key(KeyCode::Char('f')), Some(Action::Import));
        panel.update(Step::Unavailable);
        assert_eq!(panel.key(KeyCode::Char('r')), Some(Action::Retry));
        panel.update(Step::Unavailable);
        panel.key(KeyCode::Enter);
        assert_eq!(panel.step, Step::Workspace);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(16))]
        #[test]
        fn first_run_resizing_and_scrolling_never_changes_the_pool(
            events in prop::collection::vec((1..100u16, 1..25u16, 0..4usize), 1..8)
        ) {
            let mut panel = Panel::new(Step::Routing {
                ready: vec![ProviderKind::Claude, ProviderKind::Codex, ProviderKind::Antigravity],
                unavailable: 1,
                preferences: Some(Default::default()),
            });
            for (width, height, index) in events {
                let key = [KeyCode::Down, KeyCode::Up, KeyCode::Char('d'), KeyCode::Esc][index];
                prop_assert_eq!(panel.key(key), None);
                screen(&mut panel, width, height);
                prop_assert!(panel.offset <= panel.last);
            }
        }
    }
}
