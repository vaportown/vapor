// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! OpenCode and named connections prepare their own commands and own
//! their child processes. In Rex they share the same terminal rows and
//! input routing as the switching clients. A broker can read an edit to
//! its own form. This relay never sends automatic input.

use super::{
    HostInputQueue, REDRAW_NUDGE_GAP, RawModeGuard, TermSize, VtScreen,
    dock::{Docked, Fit},
    host_tty,
};
use crate::below::Rows;
use std::{
    io::{self, Read, Write},
    process::{Command, ExitStatus},
    sync::Arc,
    time::{Duration, Instant},
};
use vapor_os::{
    client_pty::Terminal,
    terminal_input::{self, HandoffGate},
};

pub(crate) struct Child {
    process: tokio::process::Child,
    relay: Option<Box<Relay>>,
}

impl std::fmt::Debug for Child {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Child")
            .field("pid", &self.id())
            .finish_non_exhaustive()
    }
}

impl Child {
    pub(crate) fn spawn(command: Command) -> io::Result<Self> {
        Self::start(command, false)
    }

    pub(crate) fn opencode(command: Command) -> io::Result<Self> {
        let forms = command.get_args().any(|arg| arg == "--server");
        Self::start(command, forms)
    }

    fn start(mut command: Command, broker: bool) -> io::Result<Self> {
        let rex = crate::rex::is_inside_rex();
        if (rex || broker)
            && host_tty::stdio_is_interactive()
            && let Some(size) = host_tty::current_size()
            && size.rows > 0
            && size.cols > 0
            // If the host can't spare a terminal, start the original
            // command unchanged. Never retry a spawn with a prompt.
            && let Ok(output) = host_tty::output()
            && let Ok((reader, gate)) = terminal_input::handoff_reader()
            && let Ok(Some(raw)) = RawModeGuard::enter()
            && let Ok(Some(terminal)) = Terminal::attach(&mut command, size.rows, size.cols)
        {
            let rows = Rows::default();
            rows.resize(size.cols, size.rows);
            // Outside Rex the broker reads the live editor without
            // reserving any rows or intercepting the person's keys.
            let display = if rex { rows.clone() } else { Rows::default() };
            let mut dock = Docked::new(output, display.clone());
            dock.size = Some(Arc::new(host_tty::current_size));
            let screen = VtScreen::new(size.rows.into(), size.cols.into(), 0);
            let mut poll = tokio::time::interval(Duration::from_millis(12));
            poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // Finish fallible preparation before starting a command that
            // might submit a prompt. Only a running client owns the keyboard.
            let process = launch(command)?;
            let input = HostInputQueue::read_from(display, move |send| reader.run(send));
            let relay = Relay {
                terminal,
                window: Window {
                    size,
                    restore: None,
                },
                screen,
                dock,
                rows,
                broker,
                input,
                gate,
                pending: Vec::new(),
                written: 0,
                poll,
                _raw: raw,
            };
            return Ok(Self {
                process,
                relay: Some(Box::new(relay)),
            });
        }
        Ok(Self {
            process: launch(command)?,
            relay: None,
        })
    }

    pub(crate) fn rows(&self) -> Option<Rows> {
        self.relay.as_ref().map(|r| r.rows.clone())
    }

    pub(crate) fn id(&self) -> Option<u32> {
        self.process.id()
    }

    /// A broker may cancel and resume this wait whenever another client
    /// connects. The keyboard, partial writes, and timer stay with the child.
    pub(crate) async fn wait(&mut self) -> io::Result<ExitStatus> {
        let Some(relay) = self.relay.as_mut() else {
            return self.process.wait().await;
        };
        let status = loop {
            tokio::select! {
                result = self.process.wait() => break result?,
                _ = relay.poll.tick() => relay.pump()?,
            }
        };
        // Reap first. Some clients write their last line just before exit.
        relay.output()?;
        self.relay.take();
        Ok(status)
    }
}

fn launch(command: Command) -> io::Result<tokio::process::Child> {
    tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()
}

/// The space the client owns. During a repaint the PTY itself is
/// briefly one row shorter, just as in LivePty::force_redraw.
struct Window {
    size: TermSize,
    restore: Option<Instant>,
}

impl Window {
    fn follow(&mut self, fit: Fit, now: Instant) -> Option<TermSize> {
        if fit.size != self.size {
            self.restore = None;
            self.size = fit.size;
            return Some(fit.size);
        }
        // A terminal resize can move the picture without changing the
        // client's share. Setting the same size sends no SIGWINCH.
        if fit.moved && self.size.rows > 1 {
            self.restore = Some(now + REDRAW_NUDGE_GAP);
            return Some(TermSize {
                rows: self.size.rows - 1,
                ..self.size
            });
        }
        if self.restore.is_some_and(|at| now >= at) {
            self.restore = None;
            return Some(self.size);
        }
        None
    }
}

struct Relay {
    terminal: Terminal,
    window: Window,
    screen: VtScreen,
    dock: Docked<host_tty::Output>,
    rows: Rows,
    broker: bool,
    input: HostInputQueue,
    gate: HandoffGate,
    pending: Vec<u8>,
    written: usize,
    poll: tokio::time::Interval,
    _raw: RawModeGuard,
}

impl Relay {
    fn pump(&mut self) -> io::Result<()> {
        self.output()?;
        if let Some(whole) = host_tty::current_size().filter(|s| s.rows > 0 && s.cols > 0) {
            let now = Instant::now();
            let fit = self.dock.fit(whole, &self.screen, false, now)?;
            if let Some(size) = self.window.follow(fit, now) {
                self.screen.resize(size.rows.into(), size.cols.into());
                if let Err(error) = self.terminal.resize(size.rows, size.cols)
                    && !Terminal::hung_up(&error)
                {
                    return Err(error);
                }
            }
        } else {
            self.dock.flush()?;
        }
        if self.broker {
            self.rows.opencode(&self.screen);
        }
        // Bound both directions. A large paste or a stream of output
        // must leave the broker a turn and the other side a chance to drain.
        for _ in 0..64 {
            if self.written == self.pending.len() {
                let Some(bytes) = self
                    .input
                    .try_bytes()
                    .map_err(|_| io::ErrorKind::BrokenPipe)?
                else {
                    break;
                };
                self.pending = bytes;
                self.written = 0;
                if self.pending.is_empty() {
                    continue;
                }
            }
            match self.terminal.master.write(&self.pending[self.written..]) {
                Ok(0) => break,
                Ok(n) => self.written += n,
                Err(error) if paused(&error) => break,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn output(&mut self) -> io::Result<()> {
        let mut buffer = [0; 16 * 1024];
        for _ in 0..64 {
            match self.terminal.master.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    self.screen.feed(&buffer[..n]);
                    self.dock.write_all(&buffer[..n])?;
                }
                Err(error) if paused(&error) => break,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

fn paused(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    ) || Terminal::hung_up(error)
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.gate.stop_if(|| true);
        let _ = self.dock.end();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [sessions.live]
    #[test]
    fn a_moved_picture_gets_two_sizes_unless_a_real_resize_arrives() {
        let size = TermSize { rows: 7, cols: 80 };
        let mut window = Window {
            size,
            restore: None,
        };
        let now = Instant::now();
        let due = now + REDRAW_NUDGE_GAP;
        let moved = Fit { size, moved: true };
        let still = Fit { size, moved: false };
        let short = TermSize { rows: 6, ..size };
        assert_eq!(window.follow(moved, now), Some(short));
        assert_eq!(window.follow(still, now), None);
        assert_eq!(window.follow(still, due), Some(size));
        assert_eq!(window.follow(still, due), None);

        let later = Fit {
            size: TermSize { rows: 10, ..size },
            ..moved
        };
        assert_eq!(window.follow(moved, due), Some(short));
        assert_eq!(window.follow(later, due), Some(later.size));
        assert_eq!(
            window.follow(
                Fit {
                    moved: false,
                    ..later
                },
                due + REDRAW_NUDGE_GAP
            ),
            None
        );
    }
}
