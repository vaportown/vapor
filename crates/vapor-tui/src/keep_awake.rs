// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Process-local idle request; terminal instances share the person's saved preference.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    thread,
    time::{Duration, Instant},
};
use vapor_os::keep_awake::IdleInhibitor;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Applying,
    NoSettingsFolder,
    WorkerUnavailable,
    On,
    Off,
    Unavailable,
    SettingsError { retry_enabled: bool },
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Applying => "Keep awake · applying",
            Self::NoSettingsFolder => "Keep awake · no settings folder",
            Self::WorkerUnavailable => "Keep awake · restart Vapor",
            Self::On => "Keep awake · On  [F12]",
            Self::Off => "Keep awake · Off  [F12]",
            Self::Unavailable => "Keep awake failed · F12 off",
            Self::SettingsError { .. } => "Keep awake error · F12 retry",
        }
    }

    pub fn next(self) -> Option<bool> {
        match self {
            Self::Applying | Self::NoSettingsFolder | Self::WorkerUnavailable => None,
            Self::Off => Some(true),
            Self::On | Self::Unavailable => Some(false),
            Self::SettingsError { retry_enabled } => Some(retry_enabled),
        }
    }
}

pub(crate) struct Controller {
    commands: Option<SyncSender<bool>>,
    updates: Receiver<Status>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Controller {
    pub fn start() -> Option<Self> {
        if !vapor_os::keep_awake::TERMINAL_CONTROL {
            return None;
        }
        let (commands, run) = mpsc::sync_channel(1);
        let (report, updates) = mpsc::channel();
        let path = vapor_os::paths::config_dir().map(|dir| dir.join("keep-awake.off"));
        let worker = thread::Builder::new()
            .name("vapor-keep-awake".into())
            .spawn(move || {
                let Some(path) = path else {
                    let _ = report.send(Status::NoSettingsFolder);
                    return;
                };
                run_control(path, run, report);
            })
            .ok()?;
        Some(Self {
            commands: Some(commands),
            updates,
            worker: Some(worker),
        })
    }

    pub fn refresh(&self, state: &mut crate::TuiState) {
        for status in self.updates.try_iter() {
            state.keep_awake = Some(status);
        }
        if let Some(desired) = state.keep_awake_request.take() {
            state.keep_awake = Some(
                if self
                    .commands
                    .as_ref()
                    .is_some_and(|c| c.try_send(desired).is_ok())
                {
                    Status::Applying
                } else {
                    Status::SettingsError {
                        retry_enabled: desired,
                    }
                },
            );
        }
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        drop(self.commands.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

// Absence is the default. Creating or removing one marker is atomic across local clients.
// This file contains no identity, command or private data.
fn enabled(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(false),
        Ok(_) => Err(io::Error::other("invalid Keep awake setting")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

fn set_enabled(path: &Path, desired: bool) -> io::Result<()> {
    if enabled(path)? == desired {
        return Ok(());
    }
    if desired {
        return fs::remove_file(path).or_else(|e| match e.kind() {
            io::ErrorKind::NotFound => Ok(()),
            _ => Err(e),
        });
    }
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    match fs::File::create_new(path) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && !enabled(path)? => Ok(()),
        Err(e) => Err(e),
    }
}

fn run_control(path: PathBuf, commands: Receiver<bool>, report: mpsc::Sender<Status>) {
    let mut held: Option<IdleInhibitor> = None;
    let mut retry_after = Instant::now();
    let mut last_status = None;
    let mut failed_write = None;
    loop {
        let now = Instant::now();
        let desired = enabled(&path);
        if let Ok(current) = desired.as_ref()
            && failed_write == Some(*current)
        {
            failed_write = None;
        }
        let status = match desired {
            Err(_) => {
                held = None;
                Status::SettingsError {
                    retry_enabled: false,
                }
            }
            Ok(false) => {
                held = None;
                Status::Off
            }
            Ok(true) => {
                if held.as_mut().is_some_and(|guard| !guard.is_held()) {
                    held = None;
                }
                if held.is_none() && now >= retry_after {
                    held = IdleInhibitor::acquire().ok();
                    retry_after = now + Duration::from_secs(30);
                }
                if held.is_some() {
                    Status::On
                } else {
                    Status::Unavailable
                }
            }
        };
        let shown = failed_write.map_or(status, |retry_enabled| Status::SettingsError {
            retry_enabled,
        });
        if last_status != Some(shown) && report.send(shown).is_err() {
            return;
        }
        last_status = Some(shown);
        match commands.recv_timeout(Duration::from_secs(2)) {
            Ok(desired) => {
                failed_write = set_enabled(&path, desired).err().map(|_| desired);
                retry_after = Instant::now();
                last_status = None;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_instance_observes_the_saved_choice_and_invalid_settings_are_visible() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config").join("keep-awake.off");
        assert!(enabled(&path).unwrap());
        for wanted in [false, false, true, true, false] {
            set_enabled(&path, wanted).unwrap();
            assert_eq!(enabled(&path).unwrap(), wanted);
        }
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(enabled(&path).is_err());
        assert!(set_enabled(&path, true).is_err());
    }

    #[test]
    fn retry_preserves_the_choice_and_an_absent_settings_folder_has_no_action() {
        for wanted in [true, false] {
            assert_eq!(
                Status::SettingsError {
                    retry_enabled: wanted
                }
                .next(),
                Some(wanted)
            );
        }
        assert_eq!(Status::NoSettingsFolder.next(), None);
        assert_eq!(Status::WorkerUnavailable.next(), None);
    }

    #[test]
    fn footer_pointer_and_keyboard_set_the_same_local_preference() {
        use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};
        let mut state = crate::TuiState::new(
            Default::default(),
            crate::GraphicsMode::UnicodeTruecolor,
            "",
            "",
        );
        state.keep_awake = Some(Status::On);
        let mut terminal = Terminal::new(TestBackend::new(44, 15)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw_frame(frame, &state))
            .unwrap();
        let region = terminal.backend().buffer();
        let row = (0..15)
            .find(|&y| {
                let line: String = (0..44).map(|x| region[(x, y)].symbol()).collect();
                line.contains("Keep awake · On")
            })
            .expect("visible keep-awake control");
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 5,
            row,
            modifiers: KeyModifiers::NONE,
        };
        state.handle_mouse(click);
        assert_eq!(state.keep_awake_request.take(), Some(false));
        state.handle_key(KeyCode::F(12));
        assert_eq!(state.keep_awake_request.take(), Some(false));
        state.editor = vapor_app_core::InputMode::Composer;
        state.handle_key(KeyCode::F(12));
        assert!(state.keep_awake_request.is_none());
    }

    #[test]
    fn compact_footer_keeps_retry_and_disable_commands_readable() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut state = crate::TuiState::new(
            Default::default(),
            crate::GraphicsMode::UnicodeTruecolor,
            "",
            "",
        );
        let mut terminal = Terminal::new(TestBackend::new(30, 18)).unwrap();
        for (status, hint) in [
            (Status::Unavailable, "F12 off"),
            (
                Status::SettingsError {
                    retry_enabled: true,
                },
                "F12 retry",
            ),
            (Status::WorkerUnavailable, "restart"),
        ] {
            state.keep_awake = Some(status);
            terminal
                .draw(|frame| crate::ui::draw_frame(frame, &state))
                .unwrap();
            let rendered = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(rendered.contains(hint), "{status:?} lost {hint}");
        }
    }
}
