//! State-of-the-art hybrid Ratatui + `tiny-skia` Kitty Graphics Protocol TUI for Vapor.

pub mod app;
pub(crate) mod canvas;
mod dictation;
pub mod graphics;
mod pointer;
pub mod surface_feed;
pub mod ui;
pub mod voice;
mod workspace;

use std::io::{self, Stdout, Write};
use std::time::{Duration, Instant};

use crossterm::{
    cursor::{Hide, Show},
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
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
    pub initial_snapshot: PoolSnapshot,
    pub override_graphics: Option<bool>,
    pub rex_summary: String,
    pub daemon_label: String,
    pub tick_rate: Duration,
    pub refresh_interval: Duration,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            initial_snapshot: PoolSnapshot::default(),
            override_graphics: None,
            rex_summary: "rex: local".to_string(),
            daemon_label: "local".to_string(),
            tick_rate: Duration::from_millis(250),
            refresh_interval: Duration::from_secs(2),
        }
    }
}

/// Panic-safe RAII guard that enters raw mode + alternate screen and restores
/// terminal state (including Kitty Graphics cleanup) on drop.
struct TerminalGuard {
    key_releases: bool,
}

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(
            stdout,
            EnterAlternateScreen,
            Hide,
            event::EnableMouseCapture,
            event::EnableBracketedPaste
        ) {
            let _ = execute!(
                stdout,
                event::DisableBracketedPaste,
                event::DisableMouseCapture,
                Show,
                LeaveAlternateScreen
            );
            let _ = disable_raw_mode();
            return Err(err);
        }
        let key_releases = crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false)
            && execute!(
                stdout,
                crossterm::event::PushKeyboardEnhancementFlags(
                    crossterm::event::KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                        | crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                )
            )
            .is_ok();
        Ok(Self { key_releases })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        if self.key_releases {
            let _ = execute!(stdout, crossterm::event::PopKeyboardEnhancementFlags);
        }
        let _ = stdout.write_all(graphics::encode_kitty_delete_all().as_bytes());
        let _ = stdout.write_all(graphics::SYNC_END.as_bytes());
        let _ = execute!(
            stdout,
            event::DisableBracketedPaste,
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
pub fn run_tui_with_updates<F, U>(
    config: TuiConfig,
    mut on_tick_or_action: F,
    mut apply_updates: U,
) -> io::Result<()>
where
    F: FnMut(Option<TuiAction>, &mut TuiState),
    U: FnMut(&mut TuiState),
{
    let mut recorder = dictation::VoiceDriver::new(Box::new(dictation::app_helper));
    let _guard = TerminalGuard::enter()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal: Terminal<CrosstermBackend<Stdout>> = Terminal::new(backend)?;

    let graphics_mode = graphics::detect_graphics_mode(config.override_graphics);
    let mut state = TuiState::new(
        config.initial_snapshot,
        graphics_mode,
        config.rex_summary,
        config.daemon_label,
    );
    state.voice.no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    let term = std::env::var("TERM").unwrap_or_default();
    let program = std::env::var("TERM_PROGRAM")
        .unwrap_or_default()
        .to_ascii_lowercase();
    state.terminal_links = term != "dumb"
        && (state.graphics_mode == GraphicsMode::KittyGraphics
            || matches!(
                program.as_str(),
                "iterm.app" | "wezterm" | "ghostty" | "vscode" | "rex"
            )
            || term.contains("kitty"));
    on_tick_or_action(None, &mut state);
    state.workspace = vapor_app_core::WorkspaceTab::Sessions;
    let mut last_refresh = Instant::now();
    let mut kitty_overlay = None;
    let mut previous_link = None;

    while !state.should_quit {
        apply_updates(&mut state);
        for action in recorder.poll(&mut state, Instant::now()) {
            on_tick_or_action(Some(action), &mut state);
        }
        render_synchronized_frame(
            &mut terminal,
            &state,
            &mut kitty_overlay,
            &mut previous_link,
        )?;

        // Hold detection without release events needs to wake between ticks.
        let wait = state.voice.deadline().map_or(config.tick_rate, |at| {
            at.saturating_duration_since(Instant::now())
                .min(config.tick_rate)
        });
        if event::poll(wait)? {
            match event::read()? {
                Event::Mouse(mouse) if !state.voice.recording() => {
                    if let Some(action) = state.handle_mouse(mouse) {
                        on_tick_or_action(Some(action), &mut state);
                    }
                }
                Event::Paste(text) if state.editor == vapor_app_core::InputMode::Composer => {
                    match state.voice_paste(&text) {
                        Some(outs) => {
                            for action in recorder.run(&mut state, outs) {
                                on_tick_or_action(Some(action), &mut state);
                            }
                        }
                        None => state.paste_draft(&text),
                    }
                }
                Event::Key(key) => {
                    let composer = state.editor == vapor_app_core::InputMode::Composer;
                    if composer
                        && key.code == KeyCode::Enter
                        && voice::parse_command(&state.draft).is_some()
                    {
                        state.voice.host = recorder.check();
                    }
                    let step = if composer {
                        state.voice_key(key, Instant::now(), _guard.key_releases)
                    } else {
                        voice::VoiceStep::Pass
                    };
                    if let voice::VoiceStep::Took(outs) = step {
                        for action in recorder.run(&mut state, outs) {
                            on_tick_or_action(Some(action), &mut state);
                        }
                    } else if key.kind != KeyEventKind::Press {
                        // Only voice reads key repeats and releases.
                    } else if key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('c')
                    {
                        state.should_quit = true;
                    } else if let Some(action) = state.handle_modified_key(key.code, key.modifiers)
                    {
                        if matches!(action, TuiAction::Dispatch(_)) {
                            state.voice_sent();
                        }
                        on_tick_or_action(Some(action), &mut state);
                    }
                }

                _ => {}
            }
        }

        if !state.should_quit && last_refresh.elapsed() >= config.refresh_interval {
            on_tick_or_action(None, &mut state);
            let size = terminal.size()?;
            let area = ratatui::layout::Rect::new(0, 0, size.width, size.height);
            let mut ids = workspace::visible_rows(&state, area)
                .into_iter()
                .take(128)
                .map(|(_, _, r)| r.task.id.clone())
                .collect::<Vec<_>>();
            if state.workspace == vapor_app_core::WorkspaceTab::Sessions {
                if let Some(selected) = state.selected_task()
                    && !ids.contains(&selected.id)
                {
                    ids.truncate(127);
                    ids.push(selected.id.clone());
                }
                on_tick_or_action(Some(TuiAction::LoadVisuals(ids)), &mut state);
            }
            if state.workspace == vapor_app_core::WorkspaceTab::Missions {
                on_tick_or_action(Some(TuiAction::LoadMissions), &mut state);
            }
            let icons = state.missing_icons(area);
            if !icons.is_empty() {
                on_tick_or_action(Some(TuiAction::LoadIcons(icons)), &mut state);
            }
            last_refresh = Instant::now();
        }
    }

    Ok(())
}

fn render_synchronized_frame(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    state: &TuiState,
    previous: &mut Option<String>,
    previous_link: &mut Option<(u16, u16)>,
) -> io::Result<()> {
    terminal
        .backend_mut()
        .write_all(graphics::SYNC_BEGIN.as_bytes())?;

    let mut frame_area = ratatui::layout::Rect::default();
    let finished = terminal.draw(|frame| {
        frame_area = frame.area();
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
        write!(
            terminal.backend_mut(),
            "\x1b7\x1b[{};{}H{}\x1b8",
            y + 1,
            x + 1,
            graphics::encode_osc8_link(uri, ui::page_link_label())
        )?;
    }

    let overlay = ui::render_kitty_overlay(state, frame_area);
    if overlay != *previous {
        if previous.is_some() {
            terminal
                .backend_mut()
                .write_all(graphics::encode_kitty_delete_all().as_bytes())?;
        }
        if let Some(commands) = &overlay {
            terminal.backend_mut().write_all(commands.as_bytes())?;
        }
        *previous = overlay;
    }

    terminal
        .backend_mut()
        .write_all(graphics::SYNC_END.as_bytes())?;
    terminal.backend_mut().flush()
}
