// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The terminal that a full-screen program draws in.
//!
//! One wait covers keys, a new size, and the signals that end the program, so a screen with
//! nothing to do sleeps until something happens.

#[cfg(feature = "terminal")]
pub use device::{Deaf, Ear, Stop, Terminal, end_with};
#[cfg(feature = "terminal")]
mod motion;
#[cfg(all(feature = "terminal", unix))]
pub use motion::desktop_channel;
#[cfg(feature = "terminal")]
pub use motion::{desktop_reduces_motion, pass_desktop_pipes};

/// How large the terminal is, in cells and in pixels. A terminal that doesn't say its size
/// in pixels reports zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    pub width: u16,
    pub height: u16,
}

/// What [`Ear::wait`] heard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heard {
    /// This many bytes of input are in the buffer.
    Bytes(usize),
    /// The terminal has a new size.
    Resized,
    /// The desktop changed its motion preference independently of keyboard input.
    ReduceMotion(bool),
    /// This signal asks the program to end.
    End(i32),
    /// The terminal is gone.
    HungUp,
    /// [`Stop::stop`] was called.
    Stopped,
}

/// Milliseconds on a clock shared by processes on this boot. It advances
/// during sleep and ignores changes to the time on the wall.
pub fn continuous_millis() -> Option<u64> {
    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
    {
        // Darwin's uptime clock stops during sleep. Its monotonic clock does not.
        #[cfg(target_vendor = "apple")]
        let clock = libc::CLOCK_MONOTONIC_RAW;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let clock = libc::CLOCK_BOOTTIME;
        let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
        // SAFETY: clock_gettime initializes the timespec on success.
        let time = unsafe {
            if libc::clock_gettime(clock, time.as_mut_ptr()) != 0 {
                return None;
            }
            time.assume_init()
        };
        u64::try_from(time.tv_sec)
            .ok()?
            .checked_mul(1000)?
            .checked_add(u64::try_from(time.tv_nsec).ok()? / 1_000_000)
    }
    #[cfg(windows)]
    {
        let mut ticks = 0;
        // SAFETY: QueryInterruptTime writes one u64 in units of 100 ns.
        unsafe { windows_sys::Win32::System::WindowsProgramming::QueryInterruptTime(&mut ticks) };
        Some(ticks / 10_000)
    }
    #[cfg(not(any(
        target_vendor = "apple",
        target_os = "linux",
        target_os = "android",
        windows
    )))]
    {
        None
    }
}

/// Seconds to add to this Unix time for the time on the wall here.
pub fn utc_offset(at: u64) -> Option<i32> {
    #[cfg(unix)]
    {
        let at = libc::time_t::try_from(at).ok()?;
        let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
        // SAFETY: localtime_r reads `at` and fills `tm`, and returns null when it didn't.
        let tm = unsafe {
            if libc::localtime_r(&raw const at, tm.as_mut_ptr()).is_null() {
                return None;
            }
            tm.assume_init()
        };
        i32::try_from(tm.tm_gmtoff).ok()
    }
    #[cfg(not(unix))]
    {
        let _ = at;
        None
    }
}

#[cfg(all(unix, feature = "terminal"))]
mod device {
    use super::{Heard, Size};
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use rustix::fs::{Mode, OFlags, open};
    use rustix::io::Errno;
    use rustix::termios::{self, OptionalActions, SpecialCodeIndex, Termios};
    use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGWINCH};
    use std::fs::File;
    use std::io::{self, IsTerminal, PipeReader, PipeWriter, Read, Write};
    use std::os::fd::AsFd;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    use std::sync::{Arc, OnceLock};

    /// Signals that end the program after it has put the terminal back.
    const ENDINGS: [i32; 3] = [SIGHUP, SIGTERM, SIGINT];
    /// The terminal sends these to every process in the foreground.
    const KEYS: [i32; 2] = [SIGINT, SIGQUIT];

    /// While the editor has the terminal, discard its Ctrl+C and Ctrl+\ in the screen.
    /// Clearing a flag afterwards could miss a handler that runs late on another thread.
    #[must_use]
    pub struct Deaf(Vec<(i32, libc::sigaction)>);

    impl Deaf {
        pub fn new() -> io::Result<Self> {
            let mut deaf = Self(Vec::with_capacity(KEYS.len()));
            for signal in KEYS {
                // SAFETY: SIG_IGN runs no handler. Both actions live through the call,
                // which fills the previous action on success.
                unsafe {
                    let mut ignore: libc::sigaction = std::mem::zeroed();
                    ignore.sa_sigaction = libc::SIG_IGN;
                    libc::sigemptyset(&raw mut ignore.sa_mask);
                    let mut before = std::mem::zeroed();
                    if libc::sigaction(signal, &raw const ignore, &raw mut before) == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    deaf.0.push((signal, before));
                }
            }
            Ok(deaf)
        }

        /// An ignored signal stays ignored across exec. Restore both keys in the child.
        pub fn lend_to(program: &mut std::process::Command) {
            use std::os::unix::process::CommandExt;
            // SAFETY: between fork and exec the child only resets its own signals
            // with async-signal-safe calls.
            unsafe {
                program.pre_exec(|| {
                    for signal in KEYS {
                        if libc::signal(signal, libc::SIG_DFL) == libc::SIG_ERR {
                            return Err(io::Error::last_os_error());
                        }
                    }
                    Ok(())
                });
            }
        }
    }

    impl Drop for Deaf {
        fn drop(&mut self) {
            for (signal, before) in &self.0 {
                // SAFETY: each action came from sigaction for this same signal.
                unsafe { libc::sigaction(*signal, before, std::ptr::null_mut()) };
            }
        }
    }

    /// A terminal, and the modes it had before.
    #[derive(Debug)]
    pub struct Terminal {
        tty: File,
        output: File,
        before: Termios,
        ended: Arc<AtomicUsize>,
    }

    impl Terminal {
        /// The terminal that this program runs in. Both input and output must be one.
        pub fn open() -> io::Result<Self> {
            let (input, output) = (io::stdin(), io::stdout());
            if !input.is_terminal() || !output.is_terminal() {
                return Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "Vapor needs a terminal for input and output.",
                ));
            }
            // macOS can't wait on /dev/tty, which a script may have put in place of input.
            // Output then still names the terminal itself.
            let input = input.as_fd().try_clone_to_owned()?;
            let mut fds = [PollFd::new(&input, PollFlags::IN)];
            poll(&mut fds, Some(&rustix::event::Timespec::default()))?;
            let tty = if fds[0].revents().contains(PollFlags::NVAL) {
                output.as_fd().try_clone_to_owned()?
            } else {
                input
            };
            Self::on(File::from(tty))
        }

        /// This terminal device, such as one end of a pair in a test.
        pub fn on(tty: File) -> io::Result<Self> {
            let before = termios::tcgetattr(&tty)?;
            // Open a separate file so O_NONBLOCK stays local to the screen.
            let flags = OFlags::WRONLY
                | OFlags::NONBLOCK
                | OFlags::NOCTTY
                | OFlags::CLOEXEC
                | OFlags::NOFOLLOW;
            // A container can hide the device name, and after su the terminal may
            // still belong to another user. Preserve the shell's flags on a duplicate.
            let output = termios::ttyname(&tty, Vec::new())
                .and_then(|name| open(name.as_c_str(), flags, Mode::empty()))
                .map(File::from)
                .or_else(|_| tty.try_clone())?;
            Ok(Self {
                tty,
                output,
                before,
                ended: Arc::default(),
            })
        }

        /// Hands every key to the program as it is typed, without printing it.
        pub fn raw(&self) -> io::Result<()> {
            let mut mode = self.before.clone();
            mode.make_raw();
            // A read never waits. Waiting is the job of `Ear`, which also hears signals.
            mode.special_codes[SpecialCodeIndex::VMIN] = 0;
            mode.special_codes[SpecialCodeIndex::VTIME] = 0;
            Ok(termios::tcsetattr(&self.tty, OptionalActions::Now, &mode)?)
        }

        /// Puts the modes back that the terminal had before. Answers that the terminal sent
        /// too late for this program would otherwise land in the shell's next command.
        pub fn restore(&self) -> io::Result<()> {
            let flushed = termios::tcflush(&self.tty, termios::QueueSelector::IFlush);
            rustix::io::retry_on_intr(|| {
                termios::tcsetattr(&self.tty, OptionalActions::Now, &self.before)
            })?;
            flushed.map_err(Into::into)
        }

        pub fn size(&self) -> io::Result<Size> {
            let size = termios::tcgetwinsize(&self.tty)?;
            Ok(Size {
                cols: size.ws_col,
                rows: size.ws_row,
                width: size.ws_xpixel,
                height: size.ws_ypixel,
            })
        }

        /// The handler sets this even before the input thread starts.
        pub fn signal(&self) -> Option<i32> {
            i32::try_from(self.ended.load(SeqCst))
                .ok()
                .filter(|&s| s != 0)
        }

        /// A cancelled frame may have filled the queue. Give each reset one short
        /// wait for space, even after a signal, in case the reader is still there.
        pub fn write_cleanup(&self, bytes: &[u8]) -> io::Result<()> {
            self.send(&self.output, bytes, true)
        }

        /// A signal can interrupt a stalled frame when we have nonblocking output.
        pub fn write(&self, bytes: &[u8]) -> io::Result<()> {
            self.send(&self.output, bytes, false)
        }

        /// Hands the Linux window a text for the clipboard. False where the terminal has to do
        /// it. A signal ends this too, because a window that hangs takes nothing.
        pub fn copy_to_desktop(&self, text: &str) -> io::Result<bool> {
            let Some(pipe) = super::motion::copies() else {
                return Ok(false);
            };
            let text = text.replace('\0', "") + "\0";
            match self.send(pipe, text.as_bytes(), false) {
                Err(error) if self.signal().is_some() => Err(error),
                sent => Ok(sent.is_ok()),
            }
        }

        fn send(&self, mut output: &File, mut bytes: &[u8], cleanup: bool) -> io::Result<()> {
            const CHECK: Timespec = Timespec {
                tv_sec: 0,
                tv_nsec: 50_000_000,
            };
            let mut waited = false;
            while !bytes.is_empty() {
                if !cleanup && self.signal().is_some() {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                match output.write(bytes) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(n) => bytes = &bytes[n..],
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        if cleanup && waited {
                            return Err(e);
                        }
                        waited = true;
                        match poll(&mut [PollFd::new(output, PollFlags::OUT)], Some(&CHECK)) {
                            Ok(_) | Err(Errno::INTR) => {}
                            Err(e) => return Err(e.into()),
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        }

        /// Starts to listen for signals, and gives the end that waits and the end that stops
        /// the wait. The signals do what they usually do again once the ear is dropped.
        pub fn listen(&self) -> io::Result<(Ear, Stop)> {
            let (bell, ring) = io::pipe()?;
            self.ended.store(0, SeqCst);
            let stopped = Arc::new(AtomicBool::new(false));
            let mut ear = Ear {
                tty: self.tty.try_clone()?,
                bell,
                motion: super::motion::reader(),
                ended: self.ended.clone(),
                stopped: stopped.clone(),
                ids: Vec::new(),
                empty: 0,
            };
            for signal in ENDINGS {
                let id = signal_hook::flag::register_usize(
                    signal,
                    ear.ended.clone(),
                    signal.unsigned_abs() as usize,
                )?;
                ear.ids.push(id);
            }
            for signal in ENDINGS.into_iter().chain([SIGWINCH]) {
                let id = signal_hook::low_level::pipe::register(signal, ring.try_clone()?)?;
                ear.ids.push(id);
            }
            usual()?.store(false, SeqCst);
            Ok((ear, Stop { ring, stopped }))
        }
    }

    // On macOS the session leader can wait for terminal output at exit even when
    // every write was nonblocking. Give the reader time to take the reset commands.
    // If it stopped reading, discard what is left before closing the terminal.
    #[cfg(target_os = "macos")]
    impl Drop for Terminal {
        fn drop(&mut self) {
            use std::os::fd::AsRawFd;
            use std::time::{Duration, Instant};

            if self.signal().is_none() {
                return;
            }
            let until = Instant::now() + Duration::from_millis(200);
            loop {
                let mut queued: libc::c_int = 0;
                // SAFETY: TIOCOUTQ writes one int and the descriptor is still open.
                let result = unsafe {
                    libc::ioctl(self.output.as_raw_fd(), libc::TIOCOUTQ, &raw mut queued)
                };
                if result == 0 && queued == 0 {
                    return;
                }
                if Instant::now() >= until {
                    let _ = termios::tcflush(&self.output, termios::QueueSelector::OFlush);
                    return;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }

    /// Whether the ending signals do what they usually do. A handler stays in place once it
    /// is registered, so without this nothing could end the program after its screen closed.
    fn usual() -> io::Result<&'static Arc<AtomicBool>> {
        static USUAL: OnceLock<Arc<AtomicBool>> = OnceLock::new();
        if let Some(usual) = USUAL.get() {
            return Ok(usual);
        }
        let usual = Arc::new(AtomicBool::new(false));
        for signal in ENDINGS {
            signal_hook::flag::register_conditional_default(signal, usual.clone())?;
        }
        Ok(USUAL.get_or_init(|| usual))
    }

    /// Ends this program the way the signal would have.
    pub fn end_with(signal: i32) -> io::Result<()> {
        signal_hook::low_level::emulate_default_handler(signal)
    }

    /// Waits for input, a new size, and signals.
    #[derive(Debug)]
    pub struct Ear {
        tty: File,
        bell: PipeReader,
        motion: Option<&'static File>,
        ended: Arc<AtomicUsize>,
        stopped: Arc<AtomicBool>,
        ids: Vec<signal_hook::SigId>,
        /// Reads in a row that found nothing where a wait had promised something.
        empty: u8,
    }

    /// Ends a wait from another thread.
    #[derive(Debug)]
    pub struct Stop {
        ring: PipeWriter,
        stopped: Arc<AtomicBool>,
    }

    impl Stop {
        pub fn stop(&mut self) {
            self.stopped.store(true, SeqCst);
            // The reader is gone when this fails, and then there is no wait to end.
            let _ = self.ring.write(b".");
        }
    }

    impl Ear {
        /// Sleeps until something happens, and puts input into `buffer`.
        pub fn wait(&mut self, buffer: &mut [u8]) -> Heard {
            loop {
                let mut fds = [
                    PollFd::new(&self.tty, PollFlags::IN),
                    PollFd::new(&self.bell, PollFlags::IN),
                    PollFd::new(self.motion.unwrap_or(&self.tty), PollFlags::IN),
                ];
                let count = if self.motion.is_some() { 3 } else { 2 };
                match poll(&mut fds[..count], None) {
                    Ok(_) => {}
                    Err(Errno::INTR) => continue,
                    Err(_) => return Heard::HungUp,
                }
                let (input, bell) = (fds[0].revents(), fds[1].revents());
                if !bell.is_empty() {
                    // One read takes every ring so far, so ten resizes are one event.
                    let _ = self.bell.read(&mut [0; 64]);
                    if self.stopped.swap(false, SeqCst) {
                        return Heard::Stopped;
                    }
                    return match i32::try_from(self.ended.load(SeqCst)) {
                        Ok(signal) if signal != 0 => Heard::End(signal),
                        _ => Heard::Resized,
                    };
                }
                if !fds[2].revents().is_empty() {
                    if let Some(reduced) = super::motion::update(&mut self.motion) {
                        return Heard::ReduceMotion(reduced);
                    }
                    if input.is_empty() {
                        continue;
                    }
                }
                if input.contains(PollFlags::IN) {
                    match (&self.tty).read(buffer) {
                        Ok(n) if n > 0 => {
                            self.empty = 0;
                            return Heard::Bytes(n);
                        }
                        // Another program may have taken the bytes. A terminal that is gone
                        // promises bytes and never has any.
                        Ok(_) if self.empty < 3 => self.empty += 1,
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                            ) => {}
                        Ok(_) | Err(_) => return Heard::HungUp,
                    }
                } else if !input.is_empty() {
                    return Heard::HungUp;
                }
            }
        }
    }

    impl Drop for Ear {
        fn drop(&mut self) {
            for id in self.ids.drain(..) {
                signal_hook::low_level::unregister(id);
            }
            if let Ok(usual) = usual() {
                usual.store(true, SeqCst);
            }
        }
    }
}

#[cfg(all(not(unix), feature = "terminal"))]
mod device {
    use super::{Heard, Size};
    use std::io;

    /// There is no terminal of this kind here.
    #[derive(Debug)]
    pub enum Terminal {}
    #[derive(Debug)]
    pub enum Ear {}
    #[derive(Debug)]
    pub enum Stop {}
    pub enum Deaf {}

    impl Deaf {
        pub fn new() -> io::Result<Self> {
            Err(crate::unsupported("handing the terminal to an editor"))
        }

        pub fn lend_to(_program: &mut std::process::Command) {}
    }

    impl Terminal {
        pub fn open() -> io::Result<Self> {
            Err(crate::unsupported("drawing in this terminal"))
        }
        pub fn raw(&self) -> io::Result<()> {
            match *self {}
        }
        pub fn restore(&self) -> io::Result<()> {
            match *self {}
        }
        pub fn size(&self) -> io::Result<Size> {
            match *self {}
        }
        pub fn write(&self, _bytes: &[u8]) -> io::Result<()> {
            match *self {}
        }
        pub fn write_cleanup(&self, _bytes: &[u8]) -> io::Result<()> {
            match *self {}
        }
        pub fn copy_to_desktop(&self, _text: &str) -> io::Result<bool> {
            match *self {}
        }
        pub fn signal(&self) -> Option<i32> {
            match *self {}
        }
        pub fn listen(&self) -> io::Result<(Ear, Stop)> {
            match *self {}
        }
    }

    impl Stop {
        pub fn stop(&mut self) {
            match *self {}
        }
    }

    impl Ear {
        pub fn wait(&mut self, _buffer: &mut [u8]) -> Heard {
            match *self {}
        }
    }

    pub fn end_with(_signal: i32) -> io::Result<()> {
        Err(crate::unsupported("ending with a signal"))
    }
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn the_offset_is_a_whole_number_of_quarter_hours() {
        // 2026-12-22. Every place on Earth is within 14 hours of UTC today.
        let offset = super::utc_offset(1_797_940_800).unwrap();
        assert_eq!(offset % 900, 0);
        assert!(offset.abs() <= 14 * 3600);
    }

    #[cfg(all(feature = "terminal", feature = "pty-handover"))]
    #[test]
    fn one_wait_hears_keys_a_resize_and_a_hangup() {
        // Signal dispositions belong to the whole process.
        crate::isolated_ownership_test(terminal_events);
    }

    #[cfg(all(feature = "terminal", feature = "pty-handover"))]
    fn terminal_events() {
        use super::{Deaf, Heard, Terminal};
        use portable_pty::{PtySize, native_pty_system};
        use rustix::fs::fcntl_getfl;
        use signal_hook::consts::{SIGINT, SIGQUIT, SIGTERM, SIGWINCH};
        use signal_hook::low_level::raise;
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;

        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 800,
                pixel_height: 480,
            })
            .unwrap();
        let tty = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open(pair.master.tty_name().unwrap())
            .unwrap();
        let flags = fcntl_getfl(&tty).unwrap();
        let terminal = Terminal::on(tty.try_clone().unwrap()).unwrap();
        let size = terminal.size().unwrap();
        assert_eq!((size.cols, size.rows), (80, 24));
        assert_eq!((size.width, size.height), (800, 480));
        terminal.raw().unwrap();
        assert_eq!(
            fcntl_getfl(&tty).unwrap(),
            flags,
            "the shell shares this file"
        );
        drop(tty);
        let (mut ear, mut stop) = terminal.listen().unwrap();
        let mut buffer = [0; 8];

        let mut keys = pair.master.take_writer().unwrap();
        keys.write_all(b"ab").unwrap();
        assert_eq!(ear.wait(&mut buffer), Heard::Bytes(2));
        assert_eq!(&buffer[..2], b"ab");

        raise(SIGWINCH).unwrap();
        assert_eq!(ear.wait(&mut buffer), Heard::Resized);

        stop.stop();
        assert_eq!(ear.wait(&mut buffer), Heard::Stopped);
        let deaf = Deaf::new().unwrap();
        raise(SIGINT).unwrap();
        raise(SIGQUIT).unwrap();
        drop(deaf);
        raise(SIGWINCH).unwrap();
        assert_eq!(ear.wait(&mut buffer), Heard::Resized);

        // The screen's own handler is back.
        for signal in [SIGINT, SIGTERM] {
            raise(signal).unwrap();
            assert_eq!(terminal.signal(), Some(signal));
            assert_eq!(ear.wait(&mut buffer), Heard::End(signal));
        }

        drop(ear);
        let (mut ear, _stop) = terminal.listen().unwrap();
        drop(keys);
        drop(pair);
        // The writer sends an end of input when it closes, which may still arrive.
        let last = loop {
            match ear.wait(&mut buffer) {
                Heard::Bytes(_) => {}
                other => break other,
            }
        };
        assert_eq!(last, Heard::HungUp);
    }

    // After `sudo -iu agent` or `su`, the terminal still belongs to the person who signed in.
    // The shell may use it, but nobody else may open it by its name.
    #[cfg(all(feature = "terminal", feature = "pty-handover"))]
    #[test]
    fn a_terminal_that_belongs_to_someone_else_takes_the_screen() {
        use super::Terminal;
        use portable_pty::{PtySize, native_pty_system};
        use rustix::fs::{OFlags, fcntl_getfl};
        use std::io::Read;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        let pair = native_pty_system().openpty(PtySize::default()).unwrap();
        let mut reader = pair.master.try_clone_reader().unwrap();
        let tty = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open(pair.master.tty_name().unwrap())
            .unwrap();
        let permissions = tty.metadata().unwrap().permissions();
        tty.set_permissions(std::fs::Permissions::from_mode(0o000))
            .unwrap();
        let terminal = Terminal::on(tty.try_clone().unwrap());
        tty.set_permissions(permissions).unwrap();
        terminal.unwrap().write(b"Vapor").unwrap();
        // The shell shares this terminal and expects its reads to wait.
        assert!(!fcntl_getfl(&tty).unwrap().contains(OFlags::NONBLOCK));
        let mut shown = [0; 5];
        reader.read_exact(&mut shown).unwrap();
        assert_eq!(&shown, b"Vapor");
    }

    #[cfg(feature = "terminal")]
    #[test]
    fn the_editor_receives_interrupts_while_the_screen_ignores_them() {
        use std::os::unix::process::ExitStatusExt;
        use std::process::Command;

        crate::isolated_ownership_test(|| {
            let _deaf = super::Deaf::new().unwrap();
            let mut editor = Command::new("sh");
            editor.args(["-c", "kill -INT $$; exit 0"]);
            super::Deaf::lend_to(&mut editor);
            assert_eq!(editor.status().unwrap().signal(), Some(libc::SIGINT));
        });
    }
}
