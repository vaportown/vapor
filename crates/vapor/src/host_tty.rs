// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Host terminal control for interactive wrapped sessions.
//!
//! A wrapped provider CLI (Claude Code, Codex, `agy`) puts *its* PTY into raw mode, but
//! `vapor` sits between that PTY and the user's real terminal. Unless the real terminal is
//! raw too, the kernel line discipline echoes and line-buffers everything the terminal
//! sends back: replies to capability queries (`DA1`, `XTVERSION`, kitty keyboard, `OSC 7501`)
//! show up as `^[[?62;22c` garbage and never reach the child, and keys only arrive after
//! Enter. `RawModeGuard` makes the host terminal a transparent byte pipe for the lifetime
//! of the session and restores it on drop, panic, or a terminating signal.

use crate::autopilot::TermModes;
use std::io;
use std::sync::atomic::{AtomicU32, Ordering};

/// Rows and columns of a terminal window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermSize {
    pub rows: u16,
    pub cols: u16,
}

impl TermSize {
    /// Conservative fallback used when no terminal is attached.
    pub const FALLBACK: Self = Self { rows: 24, cols: 80 };
}

/// What to write down when a signal other than a hangup ends this program. Rex closes a pane with a
/// hangup, so another signal came from elsewhere, and nobody closed the session.
pub(crate) fn on_end_signal(hook: impl Fn(i32) + Send + Sync + 'static) {
    let _ = END_HOOK.set(Box::new(hook));
}

type EndHook = Box<dyn Fn(i32) + Send + Sync>;
static END_HOOK: std::sync::OnceLock<EndHook> = std::sync::OnceLock::new();

/// The first and the last row that Vapor has taken from the client on the main screen, or zero.
/// A panic or a signal reads it at any moment, so no lock guards it.
static TAKEN: AtomicU32 = AtomicU32::new(0);
static ICON: AtomicU32 = AtomicU32::new(0);

pub(crate) fn icon(id: u32) {
    ICON.store(id, Ordering::SeqCst);
}

/// Says which rows the terminal has to get back if this program ends at once.
pub(crate) fn takes(rows: Option<(u16, u16)>) {
    TAKEN.store(packed(rows), Ordering::SeqCst);
}

#[cfg(test)]
pub(crate) fn taken() -> Option<(u16, u16)> {
    unpacked(TAKEN.load(Ordering::SeqCst))
}

fn packed(rows: Option<(u16, u16)>) -> u32 {
    rows.map_or(0, |(first, last)| u32::from(first) << 16 | u32::from(last))
}

fn unpacked(taken: u32) -> Option<(u16, u16)> {
    let [a, b, c, d] = taken.to_be_bytes();
    (taken != 0).then(|| (u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d])))
}

/// What the terminal needs before the shell has it again, which is nothing after a client that
/// has put everything back itself.
fn reset_bytes(modes: &TermModes, taken: u32) -> Vec<u8> {
    let rows = unpacked(taken);
    let mut out = Vec::new();
    if rows.is_some() {
        // The client can have ended in the middle of a string, which would take the rest.
        out.extend(b"\x1b\\");
        vapor_vt::Dock::remove_icon(&mut out, ICON.swap(0, Ordering::SeqCst));
    }
    if modes.needs_reset() {
        out.extend(modes.reset_bytes());
    }
    out.extend(rows.map(vapor_vt::give_back).unwrap_or_default());
    out
}

#[cfg(unix)]
mod imp {
    use super::TermSize;
    use crate::autopilot::TermModes;
    use std::io::{self, Write};
    use std::mem::MaybeUninit;
    use std::os::fd::RawFd;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};

    // A stopped terminal can block a writer indefinitely. Keep the saved
    // line discipline reachable without waiting for the output lock.
    static SAVED: Mutex<Option<(RawFd, libc::termios)>> = Mutex::new(None);
    static MODES: Mutex<Option<TermModes>> = Mutex::new(None);

    /// The signals that end this program.
    const ENDS: [i32; 4] = [libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT, libc::SIGINT];

    /// Set by such a signal, before any thread hears of it.
    static ENDING: OnceLock<Arc<AtomicBool>> = OnceLock::new();

    pub fn ending() -> bool {
        ENDING.get().is_some_and(|set| set.load(Ordering::SeqCst))
    }

    pub fn wait_if_ending() {
        while ending() {
            std::thread::park();
        }
    }

    /// Observe only bytes sent to the host. A replacement client can draw
    /// privately for some time before its keyboard and mouse modes take effect.
    pub struct Output {
        stdout: io::Stdout,
        track: bool,
    }

    pub fn output() -> io::Result<Output> {
        // Even with input from a pipe, a client can enable mouse reporting
        // on the shell's terminal. Track output independently of raw stdin.
        let track = is_tty(STDOUT_FD);
        if track {
            install_signal_restore()?;
            *MODES.lock().unwrap_or_else(|e| e.into_inner()) = Some(TermModes::default());
        }
        Ok(Output {
            stdout: io::stdout(),
            track,
        })
    }

    impl Drop for Output {
        fn drop(&mut self) {
            if self.track {
                reset_output(&mut MODES.lock().unwrap_or_else(|e| e.into_inner()));
            }
        }
    }

    impl Write for Output {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if !self.track {
                return self.stdout.write(bytes);
            }
            let mut guard = MODES.lock().unwrap_or_else(|e| e.into_inner());
            let modes = guard.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
            let n = self.stdout.write(bytes)?;
            modes.feed(&bytes[..n]);
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.stdout.flush()
        }
    }

    pub fn is_tty(fd: RawFd) -> bool {
        // SAFETY: `isatty` only inspects the descriptor.
        unsafe { libc::isatty(fd) == 1 }
    }

    pub fn size(fd: RawFd) -> Option<TermSize> {
        let mut ws = MaybeUninit::<libc::winsize>::zeroed();
        // SAFETY: `TIOCGWINSZ` writes a `winsize` into the provided, correctly sized buffer.
        let rc = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, ws.as_mut_ptr()) };
        if rc != 0 {
            return None;
        }
        // SAFETY: the ioctl succeeded, so the struct is initialized.
        let ws = unsafe { ws.assume_init() };
        (ws.ws_row > 0 && ws.ws_col > 0).then_some(TermSize {
            rows: ws.ws_row,
            cols: ws.ws_col,
        })
    }

    fn get_attrs(fd: RawFd) -> io::Result<libc::termios> {
        let mut attrs = MaybeUninit::<libc::termios>::zeroed();
        // SAFETY: `tcgetattr` fills the provided `termios` buffer.
        if unsafe { libc::tcgetattr(fd, attrs.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `tcgetattr` succeeded.
        Ok(unsafe { attrs.assume_init() })
    }

    fn set_attrs(fd: RawFd, attrs: &libc::termios) -> io::Result<()> {
        // SAFETY: `attrs` is a valid `termios` obtained from `tcgetattr`.
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, attrs) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn enter_raw(fd: RawFd) -> io::Result<()> {
        let original = get_attrs(fd)?;
        let mut raw = original;
        // SAFETY: `cfmakeraw` only mutates the provided struct.
        unsafe { libc::cfmakeraw(&mut raw) };
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        install_signal_restore()?;
        let mut saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
        set_attrs(fd, &raw)?;
        *saved = Some((fd, original));
        Ok(())
    }

    fn restore_attrs(saved: &mut Option<(RawFd, libc::termios)>) {
        if let Some((fd, original)) = saved.take() {
            let _ = set_attrs(fd, &original);
        }
    }

    fn reset_output(modes: &mut Option<TermModes>) {
        let Some(modes) = modes.take() else {
            return;
        };
        let reset = super::reset_bytes(&modes, super::TAKEN.swap(0, Ordering::SeqCst));
        if !reset.is_empty() {
            let mut out = io::stdout().lock();
            let _ = out.write_all(&reset);
            let _ = out.flush();
        }
    }

    pub fn restore() {
        restore_attrs(&mut SAVED.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// A panic may have interrupted the thread holding either lock.
    pub fn restore_saved() {
        if let Ok(mut saved) = SAVED.try_lock() {
            restore_attrs(&mut saved);
        }
        if let Ok(mut modes) = MODES.try_lock() {
            reset_output(&mut modes);
        }
    }

    /// The hook writes to disk under a lock. Ending must not wait on it for long.
    fn note_end(signal: i32) {
        if signal == libc::SIGHUP {
            return;
        }
        let (done, wait) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new().spawn(move || {
            if let Some(hook) = super::END_HOOK.get() {
                hook(signal);
            }
            let _ = done.send(());
        });
        let _ = wait.recv_timeout(std::time::Duration::from_millis(500));
    }

    fn terminate(signal: i32, later: impl Iterator<Item = i32>) -> ! {
        let mut saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
        restore_attrs(&mut saved);
        note_end(signal);
        // A full output queue must not prevent termination. Give the last
        // write and reset a bounded chance to drain before re-raising.
        let (done, wait) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new().spawn(move || {
            reset_output(&mut MODES.lock().unwrap_or_else(|e| e.into_inner()));
            let _ = done.send(());
        });
        let _ = wait.recv_timeout(std::time::Duration::from_millis(200));
        // The same kill may have taken the pane's shell first, and that hangup came before it.
        later.for_each(note_end);
        let _ = signal_hook::low_level::emulate_default_handler(signal);
        std::process::exit(128 + signal);
    }

    pub(super) fn install_signal_restore() -> io::Result<()> {
        static INSTALL: OnceLock<Result<(), io::ErrorKind>> = OnceLock::new();
        INSTALL
            .get_or_init(|| {
                // Only the wakeup runs inside the signal handler. The listener can
                // synchronize with the last write, allocate the reset, and flush it.
                let mut signals =
                    signal_hook::iterator::Signals::new(ENDS).map_err(|e| e.kind())?;
                let ending = ENDING.get_or_init(Arc::default);
                for signal in ENDS {
                    signal_hook::flag::register(signal, Arc::clone(ending))
                        .map_err(|e| e.kind())?;
                }
                std::thread::Builder::new()
                    .name("terminal-restore".into())
                    .spawn(move || {
                        if let Some(signal) = signals.forever().next() {
                            terminate(signal, signals.pending());
                        }
                    })
                    .map_err(|e| e.kind())?;
                let previous = std::panic::take_hook();
                std::panic::set_hook(Box::new(move |info| {
                    restore_saved();
                    previous(info);
                }));
                Ok(())
            })
            .map_err(io::Error::from)
    }

    /// The line discipline saved when raw mode began, as bytes a later copy of this
    /// program in the same process can restore on exit.
    pub fn saved_attrs() -> Option<Vec<u8>> {
        let saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
        let (_, attrs) = saved.as_ref()?;
        // SAFETY: `termios` is plain data; the slice covers exactly one value and lives
        // only while the lock is held.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (attrs as *const libc::termios).cast::<u8>(),
                std::mem::size_of::<libc::termios>(),
            )
        };
        Some(bytes.to_vec())
    }

    /// Restores `bytes` from [`saved_attrs`] on exit instead of the raw settings this
    /// copy found. `false` when raw mode is off or the bytes are not one `termios`.
    pub fn adopt_saved(bytes: &[u8]) -> bool {
        if bytes.len() != std::mem::size_of::<libc::termios>() {
            return false;
        }
        let mut saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
        let Some((_, attrs)) = saved.as_mut() else {
            return false;
        };
        // SAFETY: the source holds exactly one `termios` written by `saved_attrs` in an
        // earlier copy of this program, and `termios` accepts any bit pattern.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                (attrs as *mut libc::termios).cast::<u8>(),
                bytes.len(),
            );
        }
        true
    }

    /// Gives the terminal on stdin and stdout ordinary line editing and echo, and turns
    /// off every mode a client may have set, when what to restore is unknown.
    pub fn reset_unknown() {
        if let Ok(mut attrs) = get_attrs(STDIN_FD) {
            attrs.c_lflag |= libc::ICANON | libc::ECHO | libc::ECHOE | libc::ISIG | libc::IEXTEN;
            attrs.c_iflag |= libc::ICRNL;
            attrs.c_oflag |= libc::OPOST | libc::ONLCR;
            let _ = set_attrs(STDIN_FD, &attrs);
        }
        if is_tty(STDOUT_FD) {
            let mut modes = TermModes::default();
            modes.feed(b"\x1b[?1049h\x1b[?1015h\x1b[?2031h");
            let mut out = io::stdout().lock();
            let _ = out.write_all(&modes.reset_bytes());
            let _ = out.flush();
        }
    }

    /// The modes the terminal holds from this session's output, as bytes that set them.
    pub fn host_modes() -> Option<Vec<u8>> {
        let modes = MODES.lock().unwrap_or_else(|e| e.into_inner());
        modes.as_ref().map(TermModes::restore_bytes)
    }

    /// Records modes an earlier copy of this program already set on the terminal, so
    /// they are reset on exit. Writes nothing.
    pub fn adopt_host_modes(bytes: &[u8]) {
        if let Some(modes) = MODES.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            modes.feed(bytes);
        }
    }

    pub const STDIN_FD: RawFd = libc::STDIN_FILENO;
    pub const STDOUT_FD: RawFd = libc::STDOUT_FILENO;
}

#[cfg(not(unix))]
mod imp {
    use super::TermSize;
    use crate::autopilot::TermModes;
    use std::io::{self, Write};
    use vapor_os::console;

    pub const STDIN_FD: i32 = 0;
    pub const STDOUT_FD: i32 = 1;

    pub fn ending() -> bool {
        false
    }
    pub fn wait_if_ending() {}
    pub fn saved_attrs() -> Option<Vec<u8>> {
        None
    }
    pub fn reset_unknown() {}
    pub fn adopt_saved(_: &[u8]) -> bool {
        false
    }
    pub fn host_modes() -> Option<Vec<u8>> {
        None
    }
    pub fn adopt_host_modes(_: &[u8]) {}

    pub fn is_tty(fd: i32) -> bool {
        console::is_tty(fd)
    }
    pub fn size(fd: i32) -> Option<TermSize> {
        console::size(fd).map(|(rows, cols)| TermSize { rows, cols })
    }
    pub fn enter_raw(fd: i32) -> io::Result<()> {
        console::enter(fd)
    }
    pub fn restore() {
        console::restore(STDIN_FD);
    }
    pub fn restore_saved() {
        restore();
        console::restore(STDOUT_FD);
    }

    pub struct Output {
        stdout: console::TextOutput<io::Stdout>,
        modes: Option<TermModes>,
    }

    pub fn output() -> io::Result<Output> {
        let track = is_tty(STDOUT_FD);
        if track {
            console::enter(STDOUT_FD)?;
        }
        Ok(Output {
            stdout: console::TextOutput::new(io::stdout(), track),
            modes: track.then(TermModes::default),
        })
    }

    impl Write for Output {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let n = self.stdout.write(bytes)?;
            if let Some(modes) = &mut self.modes {
                modes.feed(&bytes[..n]);
            }
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.stdout.flush()
        }
    }

    impl Drop for Output {
        fn drop(&mut self) {
            if let Some(modes) = self.modes.take() {
                let taken = super::TAKEN.swap(0, super::Ordering::SeqCst);
                let _ = self.stdout.finish();
                let _ = self.stdout.write_all(&super::reset_bytes(&modes, taken));
                let _ = self.stdout.flush();
                console::restore(STDOUT_FD);
            }
        }
    }
}

/// Restores the saved input flags and resets modes sent to the terminal.
/// A panic hook may call it without taking the terminal lock twice.
pub fn restore_terminal() {
    imp::restore_saved();
}

/// Whether a signal is ending this program.
pub(crate) fn ending() -> bool {
    imp::ending()
}

/// Never returns while a signal ends this program. The same signal may have ended the client a
/// moment before, and then the session didn't end by itself.
pub(crate) fn wait_if_ending() {
    imp::wait_if_ending();
}

/// Returns `true` when both stdin and stdout are attached to a terminal.
#[must_use]
pub fn stdio_is_interactive() -> bool {
    imp::is_tty(imp::STDIN_FD) && imp::is_tty(imp::STDOUT_FD)
}

/// Current size of the terminal attached to stdout (falling back to stdin).
#[must_use]
pub fn current_size() -> Option<TermSize> {
    imp::size(imp::STDOUT_FD).or_else(|| imp::size(imp::STDIN_FD))
}

/// The host terminal's state a later copy of this program takes over across `exec`.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct HostCarry {
    /// The line discipline to restore on exit, as one platform `termios`.
    pub attrs: Option<Vec<u8>>,
    /// Bytes that set the modes this session's output turned on.
    pub modes: Option<Vec<u8>>,
}

/// What [`adopt_host`] needs in the next copy of this program.
pub(crate) fn host_carry() -> HostCarry {
    HostCarry {
        attrs: imp::saved_attrs(),
        modes: imp::host_modes(),
    }
}

/// Takes over the host terminal state `carry` an earlier copy of this program held. Call
/// after raw mode and output tracking began.
pub(crate) fn adopt_host(carry: &HostCarry) {
    if let Some(attrs) = &carry.attrs {
        imp::adopt_saved(attrs);
    }
    if let Some(modes) = &carry.modes {
        imp::adopt_host_modes(modes);
    }
}

/// The person's terminal as a handed-over session found it, held from the new
/// program's first step: raw, in the client's modes, and restored to what the first copy
/// found when dropped, even if the session fails before its runner starts.
pub(crate) struct HandedTerminal {
    _raw: Option<RawModeGuard>,
    _output: Option<imp::Output>,
}

/// Gives the person a usable terminal after a handed session whose terminal state could
/// not be read: line editing and echo on, and every client mode off.
pub(crate) fn reset_lost_handover() {
    imp::reset_unknown();
}

/// Takes over the terminal a session was handed with. See [`HandedTerminal`].
pub(crate) fn hold_handed(carry: &HostCarry) -> HandedTerminal {
    let output = imp::output().ok();
    let raw = RawModeGuard::enter().ok().flatten();
    adopt_host(carry);
    HandedTerminal {
        _raw: raw,
        _output: output,
    }
}

/// Puts the terminal on stdin into raw mode and restores it when dropped.
pub struct RawModeGuard(());

pub(crate) use imp::{Output, output};

impl RawModeGuard {
    /// Enters raw mode on stdin. Returns `Ok(None)` when stdin is not a terminal (piped
    /// input, tests), in which case there is nothing to change or restore.
    pub fn enter() -> io::Result<Option<Self>> {
        if !imp::is_tty(imp::STDIN_FD) {
            return Ok(None);
        }
        imp::enter_raw(imp::STDIN_FD)?;
        Ok(Some(Self(())))
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        imp::restore();
    }
}

#[cfg(all(test, unix))]
pub(crate) mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    /// Rex closes a pane with a hangup. Every other signal is written down. After none of them is
    /// the session reported as ended. The signal ends the program, so each one gets its own.
    #[test]
    fn a_signal_from_elsewhere_is_written_down_and_nothing_else_is_said() {
        use std::os::unix::process::ExitStatusExt;
        const ASKED: &str = "VAPOR_TEST_END_SIGNAL";
        if let Ok(asked) = std::env::var(ASKED) {
            let (signal, noted) = asked.split_once(' ').unwrap();
            let (noted, said) = (noted.to_owned(), format!("{noted}.said"));
            on_end_signal(move |signal| std::fs::write(&noted, signal.to_string()).unwrap());
            imp::install_signal_restore().unwrap();
            // SAFETY: `raise` only sends this program the signal.
            unsafe { libc::raise(signal.parse().unwrap()) };
            wait_if_ending();
            std::fs::write(said, "ended").unwrap();
            loop {
                std::thread::park();
            }
        }
        let home = tempfile::tempdir().unwrap();
        for signal in [libc::SIGHUP, libc::SIGTERM, libc::SIGINT] {
            let noted = home.path().join(signal.to_string());
            let name = "a_signal_from_elsewhere_is_written_down_and_nothing_else_is_said";
            let ended = std::process::Command::new(std::env::current_exe().unwrap())
                .args([&format!("host_tty::tests::{name}"), "--exact"])
                .env(ASKED, format!("{signal} {}", noted.display()))
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert_eq!(ended.signal(), Some(signal));
            let written = std::fs::read_to_string(&noted).ok();
            let expected = (signal != libc::SIGHUP).then(|| signal.to_string());
            assert_eq!(written, expected, "{signal}");
            assert!(!noted.with_extension("said").exists(), "{signal}");
        }
    }

    #[test]
    fn the_shell_gets_back_the_rows_that_a_killed_session_had_taken() {
        let alone = TermModes::default();
        assert!(reset_bytes(&alone, packed(None)).is_empty());
        for left in ["", "\x1b]0;half a title", "\x1b[?1049h\x1b[2Jother screen"] {
            let mut screen = vapor_vt::VtScreen::new(10, 20, 0);
            let mut modes = TermModes::default();
            let sent = format!("client\x1b7\x1b[1;7r\x1b[8;1Hasks\x1b8{left}");
            screen.feed(sent.as_bytes());
            modes.feed(sent.as_bytes());
            screen.feed(&reset_bytes(&modes, packed(Some((8, 10)))));
            assert_eq!(screen.visible_lines().join(""), "client", "{left:?}");
            screen.feed("\r\nshell".repeat(30).as_bytes());
            assert!(screen.visible_lines().iter().all(|row| row == "shell"));
        }
    }

    fn open_pty_pair() -> (std::fs::File, std::fs::File) {
        use std::os::fd::FromRawFd;
        let mut master: libc::c_int = 0;
        let mut slave: libc::c_int = 0;
        // SAFETY: `openpty` writes two valid descriptors on success.
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(rc, 0, "openpty failed");
        // SAFETY: both descriptors were just returned by `openpty` and are owned here.
        unsafe {
            (
                std::fs::File::from_raw_fd(master),
                std::fs::File::from_raw_fd(slave),
            )
        }
    }

    pub(crate) fn lflag(fd: i32) -> libc::tcflag_t {
        let mut attrs = std::mem::MaybeUninit::<libc::termios>::zeroed();
        // SAFETY: `fd` is a live terminal descriptor owned by the test.
        assert_eq!(unsafe { libc::tcgetattr(fd, attrs.as_mut_ptr()) }, 0);
        // SAFETY: `tcgetattr` succeeded.
        unsafe { attrs.assume_init() }.c_lflag
    }

    /// Regression: without raw mode the kernel echoes terminal query replies
    /// (`^[[?62;22c`) into the session and line-buffers keys until Enter.
    #[test]
    fn raw_mode_disables_echo_and_line_buffering_then_restores() {
        let (_master, slave) = open_pty_pair();
        let fd = slave.as_raw_fd();
        assert!(imp::is_tty(fd));

        let before = lflag(fd);
        assert_ne!(
            before & libc::ECHO,
            0,
            "fresh PTY starts in cooked echo mode"
        );
        assert_ne!(before & libc::ICANON, 0);

        imp::enter_raw(fd).expect("enter raw mode");
        let raw = lflag(fd);
        assert_eq!(raw & libc::ECHO, 0, "raw mode must not echo input");
        assert_eq!(raw & libc::ICANON, 0, "raw mode must not line-buffer input");
        assert_eq!(raw & libc::ISIG, 0, "Ctrl-C must reach the child as a byte");

        imp::restore();
        // `PENDIN` is kernel bookkeeping the tty sets by itself when canonical mode returns.
        assert_eq!(
            lflag(fd) & !libc::PENDIN,
            before & !libc::PENDIN,
            "terminal state must be restored exactly"
        );
    }

    #[test]
    fn size_reads_the_window_size_of_a_terminal() {
        let (_master, slave) = open_pty_pair();
        let fd = slave.as_raw_fd();
        let ws = libc::winsize {
            ws_row: 41,
            ws_col: 132,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: `TIOCSWINSZ` reads a valid `winsize`.
        assert_eq!(unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &ws) }, 0);
        assert_eq!(
            imp::size(fd),
            Some(TermSize {
                rows: 41,
                cols: 132
            })
        );
    }

    #[test]
    fn non_terminal_descriptors_are_reported_as_such() {
        let file = std::fs::File::open("/dev/null").expect("open /dev/null");
        assert!(!imp::is_tty(file.as_raw_fd()));
        assert_eq!(imp::size(file.as_raw_fd()), None);
    }
}
