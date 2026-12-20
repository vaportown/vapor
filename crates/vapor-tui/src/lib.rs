// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! State-of-the-art hybrid Ratatui + `tiny-skia` Kitty Graphics Protocol TUI for Vapor.

pub mod app;
pub(crate) mod canvas;
pub mod compose;
mod dictation;
pub mod directory;
mod document;
mod external_editor;
mod forum_panel;
mod forum_thread;
pub mod graphics;
mod keep_awake;
mod local_apps;
pub mod onboarding;
pub use local_apps::spaces::{SpaceRequest, SpaceTransport};
mod pointer;
mod provider_marks;
mod replies;
mod scroll;
mod session_detail;
pub mod sessions_view;
pub mod surface_feed;
pub mod ui;
pub mod voice;
pub mod workflow_view;
mod workspace;
mod wrapped;

use std::io::{self, Write};
use std::time::{Duration, Instant};

use crossterm::{
    cursor::{Hide, Show},
    event::{self, Event, KeyCode, KeyModifiers},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend};
use vapor_proto::PoolSnapshot;

pub use app::{ActivePane, TuiAction, TuiState};
pub use dictation::SpeechEvent;
pub use graphics::GraphicsMode;

/// Configuration for launching the interactive Vapor TUI.
#[derive(Debug, Clone)]
pub struct TuiConfig {
    /// Only bare Vapor in a personal terminal offers first-run setup.
    pub first_run: Option<onboarding::Request>,
    /// Only a person using a local terminal can open the device's Apps library.
    pub local_apps: Option<std::path::PathBuf>,
    pub space_transport: Option<SpaceTransport>,
    pub tick_rate: Duration,
    pub rex_summary: String,
    pub rex_focus_available: bool,
    pub daemon_label: String,
    pub override_graphics: Option<bool>,
    pub initial_snapshot: PoolSnapshot,
    pub refresh_interval: Duration,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            first_run: None,
            local_apps: None,
            space_transport: None,
            initial_snapshot: PoolSnapshot::default(),
            override_graphics: None,
            rex_summary: "rex: local".to_string(),
            rex_focus_available: true,
            daemon_label: "local".to_string(),
            tick_rate: Duration::from_millis(250),
            refresh_interval: Duration::from_secs(2),
        }
    }
}

/// Panic-safe RAII guard that enters raw mode + alternate screen and restores
/// terminal state (including Kitty Graphics cleanup) on drop.
struct TerminalGuard {
    input: Option<vapor_os::terminal_input::RawInput>,
    keyboard_flags_pushed: bool,
    overlay: graphics::Overlay,
}

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let input = vapor_os::terminal_input::RawInput::prepare().inspect_err(|_| {
            let _ = disable_raw_mode();
        })?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(
            stdout,
            EnterAlternateScreen,
            Hide,
            event::EnableMouseCapture,
            event::EnableFocusChange,
            event::EnableBracketedPaste
        ) {
            let _ = execute!(
                stdout,
                event::DisableBracketedPaste,
                event::DisableFocusChange,
                event::DisableMouseCapture,
                Show,
                LeaveAlternateScreen
            );
            let _ = disable_raw_mode();
            return Err(err);
        }
        // A terminal without a device-attributes reply can stall the support
        // query for two seconds on every entry. Ask for enhanced events in
        // the same way we request focus events. Learn from actual input.
        let keyboard_flags_pushed = execute!(
            stdout,
            crossterm::event::PushKeyboardEnhancementFlags(
                crossterm::event::KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                    | crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
            )
        )
        .is_ok();
        Ok(Self {
            input,
            keyboard_flags_pushed,
            overlay: Default::default(),
        })
    }

    fn poll(&self, timeout: Duration) -> io::Result<bool> {
        // The tty reader skips buffered keys at a zero deadline. Give it
        // one short probe before waiting, including when draining a paste.
        const PROBE: Duration = Duration::from_micros(32);
        let Some(input) = &self.input else {
            return event::poll(timeout.max(PROBE));
        };
        if event::poll(PROBE)? {
            return Ok(true);
        }
        // Wait in the OS so a hangup can end the wait, even without SIGHUP.
        input.wait(timeout)?;
        event::poll(PROBE)
    }
}

struct Screen(Terminal<CrosstermBackend<Box<dyn Write>>>);

impl Screen {
    fn open() -> io::Result<Self> {
        let writer: Box<dyn Write> = Box::new(io::stdout());
        Terminal::new(CrosstermBackend::new(writer)).map(Self)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // TerminalGuard restores the cursor with the other modes. Ratatui's
        // own drop prints to stderr if showing the cursor fails, which can
        // panic when both streams belonged to the disconnected terminal.
        *self.0.backend_mut() = CrosstermBackend::new(Box::new(io::sink()));
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        if self.keyboard_flags_pushed {
            let _ = execute!(stdout, crossterm::event::PopKeyboardEnhancementFlags);
        }
        let _ = stdout.write_all(
            graphics::Overlay::default()
                .changes(&self.overlay)
                .as_bytes(),
        );
        let _ = stdout.write_all(graphics::SYNC_END.as_bytes());
        let _ = execute!(
            stdout,
            event::DisableBracketedPaste,
            event::DisableFocusChange,
            event::DisableMouseCapture,
            Show,
            LeaveAlternateScreen
        );
        let _ = stdout.flush();
        let _ = disable_raw_mode();
    }
}

/// Runs the interactive Vapor TUI event loop with DEC 2026 synchronized output,
/// 250ms input polling, 2s auto-refresh, and clean Kitty Graphics cleanup on exit.
///
/// `on_tick_or_action` is invoked with `Some(action)` when the user triggers an action
/// (`ProbeNow`, `OpenResetUrl`), and with `None` on each auto-refresh interval.
pub fn run_tui<F>(config: TuiConfig, on_tick_or_action: F) -> io::Result<()>
where
    F: FnMut(Option<TuiAction>, &mut TuiState),
{
    run_tui_with_updates(config, on_tick_or_action, |_| {})
}

/// Paints already-received session events on each input tick; network I/O stays off the terminal thread.
///
/// SIGHUP and SIGTERM end the loop like a quit, so an open recording's helper is stopped
/// before the process ends with the signal's usual result.
pub fn run_tui_with_updates<F, U>(
    config: TuiConfig,
    on_tick_or_action: F,
    apply_updates: U,
) -> io::Result<()>
where
    F: FnMut(Option<TuiAction>, &mut TuiState),
    U: FnMut(&mut TuiState),
{
    run_tui_with_feed(config, on_tick_or_action, apply_updates, || None)
}

/// Check for queued host events between draws while sessions run. The
/// callback must only inspect the local queue. Return None without a feed.
pub fn run_tui_with_feed<F, U>(
    config: TuiConfig,
    on_tick_or_action: F,
    apply_updates: U,
    feed_ready: impl Fn() -> Option<bool>,
) -> io::Result<()>
where
    F: FnMut(Option<TuiAction>, &mut TuiState),
    U: FnMut(&mut TuiState),
{
    run_tui_with_launch(config, false, on_tick_or_action, apply_updates, feed_ready).map(|_| ())
}

/// Whether the workspace closed for OpenCode or the person quit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TuiExit {
    Quit,
    OpenCode,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OpenCodeLaunch {
    Disabled,
    Offered,
    Requested,
}

/// Hand the terminal to a caller that manages its own launch.
pub fn run_tui_with_launch<F, U>(
    config: TuiConfig,
    offer_opencode: bool,
    on_tick_or_action: F,
    apply_updates: U,
    feed_ready: impl Fn() -> Option<bool>,
) -> io::Result<TuiExit>
where
    F: FnMut(Option<TuiAction>, &mut TuiState),
    U: FnMut(&mut TuiState),
{
    run_tui_with_chooser(
        config,
        offer_opencode.then_some(|| true),
        on_tick_or_action,
        apply_updates,
        feed_ready,
    )
}

/// Temporarily yield the terminal to the personal OpenCode chooser. Return
/// true once the child has started. On cancel or failure, restore the TUI.
pub fn run_tui_with_chooser<F, U>(
    config: TuiConfig,
    choose: Option<impl FnMut() -> bool>,
    on_tick_or_action: F,
    apply_updates: U,
    feed_ready: impl Fn() -> Option<bool>,
) -> io::Result<TuiExit>
where
    F: FnMut(Option<TuiAction>, &mut TuiState),
    U: FnMut(&mut TuiState),
{
    ExitSignals::run(|signals| {
        run_loop(
            config,
            choose,
            on_tick_or_action,
            apply_updates,
            signals,
            feed_ready,
        )
    })
}

/// SIGHUP (the terminal closed) and SIGTERM, recorded for the run loop to end on.
pub(crate) struct ExitSignals {
    received: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ids: Vec<signal_hook::SigId>,
}

fn terminal_exit_signals() -> impl Iterator<Item = i32> {
    vapor_os::process::terminal_hangup_signal()
        .into_iter()
        .chain([signal_hook::consts::SIGTERM])
}

/// Whether the signals' default action (ending the process) runs, which is the case
/// whenever no terminal interface is watching. signal-hook keeps its handler installed once
/// registered, so the default comes back through this flag rather than through `SIG_DFL`.
fn default_armed() -> &'static std::sync::Arc<std::sync::atomic::AtomicBool> {
    static ARMED: std::sync::OnceLock<std::sync::Arc<std::sync::atomic::AtomicBool>> =
        std::sync::OnceLock::new();
    ARMED.get_or_init(|| {
        let armed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        for signal in terminal_exit_signals() {
            let _ = signal_hook::flag::register_conditional_default(signal, armed.clone());
        }
        armed
    })
}

impl ExitSignals {
    /// Release the screen, terminal modes, and any recorder before
    /// delivering the signal that ended the reader.
    fn run<T>(reader: impl FnOnce(&Self) -> io::Result<T>) -> io::Result<T> {
        let signals = Self::watch()?;
        let result = reader(&signals);
        if let Some(signal) = signals.received() {
            drop(signals);
            signal_hook::low_level::emulate_default_handler(signal)?;
        }
        result
    }

    pub(crate) fn watch() -> io::Result<Self> {
        default_armed().store(false, std::sync::atomic::Ordering::SeqCst);
        let received = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut ids = Vec::new();
        for signal in terminal_exit_signals() {
            ids.push(signal_hook::flag::register_usize(
                signal,
                received.clone(),
                signal as usize,
            )?);
        }
        Ok(Self { received, ids })
    }

    pub(crate) fn received(&self) -> Option<i32> {
        match self.received.load(std::sync::atomic::Ordering::SeqCst) {
            0 => None,
            signal => i32::try_from(signal).ok(),
        }
    }

    /// Whether a SIGHUP or SIGTERM now ends the process, as it does once the interface
    /// has returned.
    #[cfg(test)]
    pub(crate) fn default_restored() -> bool {
        default_armed().load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// When the interface returns, both signals end the process again, so a hang in later
/// shutdown code can still be ended by them.
impl Drop for ExitSignals {
    fn drop(&mut self) {
        for id in self.ids.drain(..) {
            signal_hook::low_level::unregister(id);
        }
        default_armed().store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

fn choose_opencode(
    terminal: &mut Terminal<CrosstermBackend<Box<dyn Write>>>,
    guard: TerminalGuard,
    choose: &mut Option<impl FnMut() -> bool>,
) -> io::Result<Option<TerminalGuard>> {
    drop(guard);
    // The chooser owns input here. Hangup and termination must still
    // end the process while the TUI is no longer polling for signals.
    default_armed().store(true, std::sync::atomic::Ordering::SeqCst);
    if choose.as_mut().is_some_and(|start| start()) {
        return Ok(None);
    }
    default_armed().store(false, std::sync::atomic::Ordering::SeqCst);
    let guard = TerminalGuard::enter()?;
    terminal.clear()?;
    Ok(Some(guard))
}

fn run_loop<F, U>(
    config: TuiConfig,
    mut choose: Option<impl FnMut() -> bool>,
    mut on_tick_or_action: F,
    mut apply_updates: U,
    signals: &ExitSignals,
    feed_ready: impl Fn() -> Option<bool>,
) -> io::Result<TuiExit>
where
    F: FnMut(Option<TuiAction>, &mut TuiState),
    U: FnMut(&mut TuiState),
{
    let mut recorder = dictation::VoiceDriver::new(Box::new(dictation::app_helper));
    let mut guard = TerminalGuard::enter()?;
    let mut screen = Screen::open()?;
    let terminal = &mut screen.0;
    let offer_opencode = choose.is_some();
    if let Some(request) = config.first_run {
        // Recheck first-run state after a cancellation. No install or
        // import is repeated when setup starts with its read-only check.
        while let Some(exit) = onboarding::run(terminal, &guard, signals, request, offer_opencode)?
        {
            if exit != TuiExit::OpenCode || signals.received().is_some() {
                return Ok(TuiExit::Quit);
            }
            let Some(restored) = choose_opencode(terminal, guard, &mut choose)? else {
                return Ok(TuiExit::OpenCode);
            };
            guard = restored;
        }
    }

    let receiver = graphics::detect_terminal(config.override_graphics);
    let mut state = TuiState::new(
        config.initial_snapshot,
        receiver.graphics,
        config.rex_summary,
        config.daemon_label,
    );
    state.rex_focus_available = config.rex_focus_available;
    if offer_opencode {
        state.opencode = OpenCodeLaunch::Offered;
    }
    state.apps_directory = config.local_apps;
    if state.apps_directory.is_some() {
        state.apps_worker.transport = config.space_transport;
    }
    let keep_awake = keep_awake::Controller::start();
    state.keep_awake = vapor_os::keep_awake::TERMINAL_CONTROL.then_some(if keep_awake.is_some() {
        keep_awake::Status::Applying
    } else {
        keep_awake::Status::WorkerUnavailable
    });
    state.no_color = receiver.no_color;
    state.voice.terminal_app = voice::terminal_app(&receiver.program).map(str::to_owned);
    state.terminal_links = receiver.links;
    state.workspace = vapor_app_core::WorkspaceTab::Sessions;
    on_tick_or_action(None, &mut state);
    let mut last_refresh = Instant::now();
    let animate =
        (!state.no_color && std::env::var_os("VAPOR_REDUCE_MOTION").is_none()).then(Instant::now);
    let mut previous_link = None;
    let mut key_releases = false;

    while !state.should_quit && signals.received().is_none() {
        // Time the loop spends on other work is not time a held key could have repeated.
        let busy = Instant::now();
        if let Some(controller) = &keep_awake {
            controller.refresh(&mut state);
        }
        apply_updates(&mut state);
        state.poll_apps();
        state.summary_phase = animate.map(|start| (start.elapsed().as_millis() / 250) as usize);
        state.voice_stall(busy.elapsed());
        if std::mem::take(&mut state.external_editor_requested)
            && state.editor == vapor_app_core::InputMode::Composer
        {
            drop(guard);
            let edited = external_editor::edit(&state.draft);
            guard = TerminalGuard::enter()?;
            key_releases &= guard.keyboard_flags_pushed;
            previous_link = None;
            terminal.clear()?;
            match edited {
                Ok(text) => state.replace_composer_text(&text),
                Err(err) => state.status_message = Some(err.to_string()),
            }
        }
        state.advance_pool_clock(Instant::now());
        let area = render_synchronized_frame(
            terminal,
            &mut state,
            &mut guard.overlay,
            &mut previous_link,
        )?;
        if let Some(action) = state.visual_update(area, false) {
            on_tick_or_action(Some(action), &mut state);
        }
        if let Some(action) = state.icon_update(area) {
            on_tick_or_action(Some(action), &mut state);
        }

        // Hold detection without release events needs to wake between ticks.
        let wait = state.voice.deadline().map_or(config.tick_rate, |at| {
            at.saturating_duration_since(Instant::now())
                .min(config.tick_rate)
        });
        // A worker reply cannot wake crossterm. Paint it promptly before
        // accepting shortcuts for the new screen.
        let wait = if state.apps.as_ref().is_some_and(|page| page.waiting()) {
            wait.min(Duration::from_millis(50))
        } else {
            wait
        };
        let mut ready = state.poll_input(&guard, wait, &feed_ready)?;
        let started = Instant::now();
        while ready && !state.should_quit {
            let event = event::read()?;
            if guard.keyboard_flags_pushed
                && matches!(&event, Event::Key(k) if k.kind != event::KeyEventKind::Press)
            {
                key_releases = true;
            }
            let reflow = matches!(
                event,
                Event::Resize(..) | Event::FocusLost | Event::FocusGained
            );
            if matches!(event, Event::FocusLost | Event::FocusGained) {
                state.activity_focus(matches!(event, Event::FocusGained));
            }
            if reflow {
                state.frame.borrow_mut().clear();
                state.hover = None;
                state.drag = None;
            }
            let busy = Instant::now();
            for action in handle_event(&mut state, &mut recorder, event, key_releases) {
                on_tick_or_action(Some(action), &mut state);
            }
            state.check_activity_focus();
            state.voice_stall(busy.elapsed());
            // A continuous wheel stream must not starve painting. Finish
            // draining voice input before evaluating a held-key deadline.
            if state.external_editor_requested
                || (!state.voice.recording()
                    && (reflow || started.elapsed() >= Duration::from_millis(8)))
            {
                break;
            }
            ready = guard.poll(Duration::ZERO)?;
        }
        // Voice decides that a hold ended only after every pending key was read.
        let busy = Instant::now();
        for action in recorder.poll(&mut state, Instant::now()) {
            on_tick_or_action(Some(action), &mut state);
        }
        state.voice_stall(busy.elapsed());

        if state.opencode == OpenCodeLaunch::Requested && signals.received().is_none() {
            recorder.close(&mut state, Instant::now());
            let Some(restored) = choose_opencode(terminal, guard, &mut choose)? else {
                return Ok(TuiExit::OpenCode);
            };
            guard = restored;
            previous_link = None;
            key_releases = false;
            state.opencode = OpenCodeLaunch::Offered;
            state.should_quit = false;
            continue;
        }

        // Keep background refreshes out of an open recording.
        if !state.should_quit
            && state.apps.is_none()
            && !state.voice.recording()
            && last_refresh.elapsed() >= config.refresh_interval
        {
            on_tick_or_action(None, &mut state);
            let size = terminal.size()?;
            let area = ratatui::layout::Rect::new(0, 0, size.width, size.height);
            if let Some(action) = state.visual_update(area, true) {
                on_tick_or_action(Some(action), &mut state);
            }
            if state.workspace == vapor_app_core::WorkspaceTab::Missions {
                on_tick_or_action(Some(TuiAction::LoadMissions), &mut state);
            }
            last_refresh = Instant::now();
        }
    }

    // A quit or a signal: the helper's last words go into the draft, never out.
    recorder.close(&mut state, Instant::now());
    Ok(TuiExit::Quit)
}

/// One terminal event, voice first in the composer. Returns the actions for the caller.
fn handle_event(
    state: &mut TuiState,
    recorder: &mut dictation::VoiceDriver,
    event: Event,
    releases: bool,
) -> Vec<TuiAction> {
    if state.workflows.is_some() {
        match event {
            Event::Key(key) if scroll::navigable_event(key) => {
                state.handle_modified_key(key.code, key.modifiers);
            }
            Event::Mouse(mouse) => {
                state.handle_mouse(mouse);
            }
            _ => {}
        }
        return Vec::new();
    }
    let composer = state.editor == vapor_app_core::InputMode::Composer;
    match event {
        Event::Paste(_) if state.guide.is_some() || state.returning_from_guide.get() => vec![],
        Event::Paste(text) if state.replying() => {
            state.paste_reply(&text);
            vec![]
        }
        Event::Paste(text) if state.editing_reader() => {
            state.paste_reading(&text);
            vec![]
        }
        Event::Paste(text) if state.apps.is_some() => {
            if let Some(apps) = &mut state.apps {
                apps.paste(&text);
            }
            vec![]
        }
        Event::Mouse(mouse) if !state.voice.recording() => {
            state.handle_mouse(mouse).into_iter().collect()
        }
        Event::Paste(text) if composer => match state.voice_paste(&text) {
            Some(outs) => recorder.run(state, outs),
            None => {
                state.paste_draft(&text);
                vec![]
            }
        },
        Event::Key(key) => {
            if composer
                && key.code == KeyCode::Enter
                && voice::parse_command(&state.draft).is_some()
            {
                state.voice.host = recorder.check();
            }
            let step = if composer {
                state.voice_key(key, Instant::now(), releases)
            } else {
                voice::VoiceStep::Pass
            };
            if let voice::VoiceStep::Took(outs) = step {
                return recorder.run(state, outs);
            }
            if !scroll::navigable_event(key) {
                return vec![];
            }
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                state.should_quit = true;
                return vec![];
            }
            let action = state.handle_modified_key(key.code, key.modifiers);
            if matches!(action, Some(TuiAction::Dispatch(_))) {
                state.voice_sent();
            }
            action.into_iter().collect()
        }
        _ => vec![],
    }
}

fn render_synchronized_frame<W: Write>(
    terminal: &mut Terminal<CrosstermBackend<W>>,
    state: &mut TuiState,
    previous: &mut graphics::Overlay,
    previous_link: &mut Option<(u16, u16)>,
) -> io::Result<ratatui::layout::Rect> {
    terminal
        .backend_mut()
        .write_all(graphics::SYNC_BEGIN.as_bytes())?;

    let mut frame_area = ratatui::layout::Rect::default();
    let finished = terminal.draw(|frame| {
        frame_area = frame.area();
        state.set_terminal_width(frame_area.width);
        ui::draw_frame(frame, state);
    })?;

    let link = ui::page_hyperlink(state, frame_area);
    let position = link.map(|(x, y, _)| (x, y));
    if *previous_link != position
        && let Some((x, y)) = previous_link.take()
    {
        // OSC 8 is an attribute of terminal cells. Explicitly repaint cells that were
        // linked even if Ratatui's visual diff saw the same glyph after a resize/tab change.
        let cells: Vec<_> = (x..x.saturating_add(ui::page_link_label().len() as u16))
            .filter_map(|col| {
                finished
                    .buffer
                    .cell((col, y))
                    .map(|cell| (col, y, cell.clone()))
            })
            .collect();
        ratatui::backend::Backend::draw(
            terminal.backend_mut(),
            cells.iter().map(|(x, y, c)| (*x, *y, c)),
        )?;
    }
    *previous_link = position;
    if let Some((x, y, uri)) = link {
        // This write replaces the cells Ratatui just drew. Keep the link
        // distinct on terminals that use the default ink for OSC 8.
        let (start, end) = if state.no_color {
            ("\x1b[4m", "\x1b[24m")
        } else {
            ("", "")
        };
        write!(
            terminal.backend_mut(),
            "\x1b7\x1b[{};{}H{start}{}{end}\x1b8",
            y + 1,
            x + 1,
            graphics::encode_osc8_link(uri, ui::page_link_label())
        )?;
    }

    let overlay = ui::kitty_overlay(state, frame_area);
    let commands = overlay.changes(previous);
    *previous = overlay;
    terminal.backend_mut().write_all(commands.as_bytes())?;

    terminal
        .backend_mut()
        .write_all(graphics::SYNC_END.as_bytes())?;
    terminal.backend_mut().flush()?;
    Ok(frame_area)
}
