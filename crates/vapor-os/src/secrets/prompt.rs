// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Reading a secret the person types or pipes.
//!
//! Both readers read straight from the file descriptor, one byte at a time into one
//! buffer of fixed capacity, with no buffered reader in between, so the only copy in
//! this process is the [`SecretBytes`] they return. The terminal's own input queue is
//! the kernel's.
//!
//! The hidden prompt puts the terminal in a mode with no line editing and no echo, so
//! no line limit of the terminal applies: a value of up to [`MAX_VALUE_BYTES`] can be
//! typed or pasted, and a longer one is refused, never cut short. Enter ends the
//! value, Backspace removes the last character, Ctrl-U clears it, and Ctrl-C, Ctrl-\
//! or Ctrl-D cancels. The terminal's settings are put back before the reader returns,
//! however it returns, and also when the process is ended by an interrupt, hang-up,
//! quit, or termination signal while the prompt is open.

use std::io;

use zeroize::Zeroizing;

use super::{MAX_VALUE_BYTES, SecretBytes};

fn too_long() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "the value is longer than 8 KiB; nothing was kept",
    )
}

#[cfg_attr(not(unix), allow(dead_code))]
fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
}

/// Drops one line ending (`\n` or `\r\n`) from the end of `buf`.
fn trim_line_end(buf: &mut Zeroizing<Vec<u8>>) {
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
}

/// Reads one byte, retrying an interrupted read. `None` at the end of the input.
fn next_byte(
    read: &mut impl FnMut(&mut [u8]) -> io::Result<usize>,
    byte: &mut Zeroizing<[u8; 1]>,
) -> io::Result<Option<u8>> {
    loop {
        match read(&mut byte[..]) {
            Ok(0) => return Ok(None),
            Ok(_) => return Ok(Some(byte[0])),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

/// Reads the whole input into one buffer of fixed capacity, dropping one final line
/// ending. Longer than [`MAX_VALUE_BYTES`] is refused.
fn read_all(
    mut read: impl FnMut(&mut [u8]) -> io::Result<usize>,
) -> io::Result<Zeroizing<Vec<u8>>> {
    let mut buf = Zeroizing::new(Vec::with_capacity(MAX_VALUE_BYTES + 2));
    let mut byte = Zeroizing::new([0u8; 1]);
    while let Some(b) = next_byte(&mut read, &mut byte)? {
        if buf.len() == buf.capacity() {
            return Err(too_long());
        }
        buf.push(b);
    }
    trim_line_end(&mut buf);
    if buf.len() > MAX_VALUE_BYTES {
        return Err(too_long());
    }
    Ok(buf)
}

/// Reads keys from a terminal in a mode without line editing, and does the editing:
/// Enter ends, Backspace and Ctrl-U edit, Ctrl-C, Ctrl-\ and Ctrl-D cancel. Any other
/// control key is refused. Longer than [`MAX_VALUE_BYTES`] is refused.
#[cfg_attr(not(unix), allow(dead_code))]
fn read_keys(
    mut read: impl FnMut(&mut [u8]) -> io::Result<usize>,
) -> io::Result<Zeroizing<Vec<u8>>> {
    let mut buf = Zeroizing::new(Vec::with_capacity(MAX_VALUE_BYTES));
    let mut byte = Zeroizing::new([0u8; 1]);
    loop {
        let Some(b) = next_byte(&mut read, &mut byte)? else {
            return Err(cancelled());
        };
        match b {
            b'\r' | b'\n' => return Ok(buf),
            0x03 | 0x1c | 0x04 => return Err(cancelled()),
            0x7f | 0x08 => {
                // One character: the last byte, and the UTF-8 continuation bytes before it.
                while let Some(last) = buf.pop() {
                    if last & 0xc0 != 0x80 {
                        break;
                    }
                }
            }
            0x15 => buf.clear(),
            b if b < 0x20 => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "the value holds a control key; nothing was kept",
                ));
            }
            b => {
                if buf.len() == MAX_VALUE_BYTES {
                    return Err(too_long());
                }
                buf.push(b);
            }
        }
    }
}

#[cfg(unix)]
mod terminal {
    //! The terminal's saved settings, put back by a guard or by a signal handler.

    use std::cell::UnsafeCell;
    use std::mem::MaybeUninit;
    use std::sync::atomic::{AtomicI32, Ordering};

    struct Saved(UnsafeCell<MaybeUninit<libc::termios>>);
    // SAFETY: written only while no descriptor is armed, read only while one is.
    unsafe impl Sync for Saved {}

    static SAVED: Saved = Saved(UnsafeCell::new(MaybeUninit::uninit()));
    /// The descriptor whose settings are saved, or -1.
    static ARMED: AtomicI32 = AtomicI32::new(-1);

    const SIGNALS: [libc::c_int; 4] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT];

    extern "C" fn on_signal(signal: libc::c_int) {
        let fd = ARMED.swap(-1, Ordering::SeqCst);
        if fd >= 0 {
            // SAFETY: SAVED was written before ARMED named `fd`; tcsetattr, sigaction
            // and raise are async-signal-safe.
            unsafe {
                libc::tcsetattr(fd, libc::TCSANOW, (*SAVED.0.get()).as_ptr());
            }
        }
        // SAFETY: restores the default action and raises the signal again, so the
        // process ends as it would have.
        unsafe {
            let mut default: libc::sigaction = std::mem::zeroed();
            default.sa_sigaction = libc::SIG_DFL;
            libc::sigaction(signal, &default, std::ptr::null_mut());
            libc::raise(signal);
        }
    }

    /// The terminal in key mode, until dropped.
    pub(super) struct Raw {
        fd: i32,
        saved: libc::termios,
        old: [libc::sigaction; 4],
    }

    impl Raw {
        pub(super) fn enter(fd: i32) -> std::io::Result<Self> {
            // SAFETY: termios is plain data; tcgetattr fills it for an open descriptor.
            let mut saved: libc::termios = unsafe { std::mem::zeroed() };
            if unsafe { libc::tcgetattr(fd, &mut saved) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if ARMED.load(Ordering::SeqCst) >= 0 {
                return Err(std::io::Error::other("a hidden prompt is already open"));
            }
            // SAFETY: no descriptor is armed, so no handler reads SAVED now.
            unsafe { (*SAVED.0.get()).write(saved) };
            ARMED.store(fd, Ordering::SeqCst);
            // SAFETY: zeroed sigaction structs are valid; the handler is installed for
            // the four ending signals and the old actions kept to put back.
            let mut old: [libc::sigaction; 4] = unsafe { std::mem::zeroed() };
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
                libc::sigemptyset(&mut action.sa_mask);
                for (signal, old) in SIGNALS.iter().zip(old.iter_mut()) {
                    libc::sigaction(*signal, &action, old);
                }
            }
            let raw = Self { fd, saved, old };
            let mut keys = saved;
            keys.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN);
            keys.c_cc[libc::VMIN] = 1;
            keys.c_cc[libc::VTIME] = 0;
            // SAFETY: sets settings derived from the ones read above.
            if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &keys) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(raw)
        }
    }

    impl Drop for Raw {
        fn drop(&mut self) {
            ARMED.store(-1, Ordering::SeqCst);
            // SAFETY: puts back the settings and signal actions read in `enter`.
            // Keys typed after the prompt ended are dropped, not left for the shell.
            unsafe {
                libc::tcflush(self.fd, libc::TCIFLUSH);
                libc::tcsetattr(self.fd, libc::TCSANOW, &self.saved);
                for (signal, old) in SIGNALS.iter().zip(self.old.iter()) {
                    libc::sigaction(*signal, old, std::ptr::null_mut());
                }
            }
        }
    }
}

/// Prints `prompt` on `tty` and reads one value from it, keys hidden.
#[cfg(unix)]
fn read_hidden_on(mut tty: std::fs::File, prompt: &str) -> io::Result<SecretBytes> {
    use std::io::{Read as _, Write as _};
    use std::os::fd::AsRawFd as _;

    let raw = terminal::Raw::enter(tty.as_raw_fd())?;
    tty.write_all(prompt.as_bytes())?;
    tty.flush()?;
    let value = read_keys(|buf| tty.read(buf));
    drop(raw);
    let _ = tty.write_all(b"\n");
    Ok(SecretBytes::from_zeroizing(value?))
}

/// Prints `prompt` on the controlling terminal and reads one value from it with the
/// keys hidden. See the module's description for the keys and the limit.
pub fn read_hidden(prompt: &str) -> io::Result<SecretBytes> {
    #[cfg(unix)]
    {
        let tty = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "no terminal to read the value from; pipe it with --value-stdin",
                )
            })?;
        read_hidden_on(tty, prompt)
    }
    #[cfg(not(unix))]
    {
        let _ = prompt;
        Err(crate::unsupported("reading a hidden value"))
    }
}

/// Whether a terminal can be opened for a prompt.
pub fn has_terminal() -> bool {
    #[cfg(unix)]
    {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .is_ok()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Reads the whole of standard input as the value, dropping one final line ending.
pub fn read_stdin() -> io::Result<SecretBytes> {
    #[cfg(unix)]
    {
        use std::io::Read as _;
        use std::os::fd::FromRawFd as _;
        // SAFETY: descriptor 0 stays open for the process; ManuallyDrop keeps this
        // handle from closing it.
        let mut stdin = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(0) });
        Ok(SecretBytes::from_zeroizing(read_all(|buf| {
            stdin.read(buf)
        })?))
    }
    #[cfg(not(unix))]
    {
        use std::io::Read as _;
        let mut stdin = io::stdin().lock();
        Ok(SecretBytes::from_zeroizing(read_all(|buf| {
            stdin.read(buf)
        })?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feeder(input: &[u8]) -> impl FnMut(&mut [u8]) -> io::Result<usize> + '_ {
        let mut at = 0;
        move |buf| {
            if at == input.len() {
                return Ok(0);
            }
            buf[0] = input[at];
            at += 1;
            Ok(1)
        }
    }

    #[test]
    fn piped_input_drops_one_line_end() {
        assert_eq!(&read_all(feeder(b"abc\n")).unwrap()[..], b"abc");
        assert_eq!(&read_all(feeder(b"abc\r\n")).unwrap()[..], b"abc");
        assert_eq!(&read_all(feeder(b"a\nb\n")).unwrap()[..], b"a\nb");
        assert_eq!(&read_all(feeder(b"")).unwrap()[..], b"");
    }

    #[test]
    fn keys_are_edited_and_enter_ends() {
        assert_eq!(&read_keys(feeder(b"abc\rrest")).unwrap()[..], b"abc");
        assert_eq!(&read_keys(feeder(b"abc\n")).unwrap()[..], b"abc");
        assert_eq!(&read_keys(feeder(b"abx\x7fc\r")).unwrap()[..], b"abc");
        assert_eq!(
            &read_keys(feeder("aé\x08b\r".as_bytes())).unwrap()[..],
            b"ab"
        );
        assert_eq!(&read_keys(feeder(b"wrong\x15abc\r")).unwrap()[..], b"abc");
        for cancel in [&b"ab\x03"[..], b"ab\x1c", b"ab\x04", b"ab"] {
            assert_eq!(
                read_keys(feeder(cancel)).unwrap_err().kind(),
                io::ErrorKind::Interrupted
            );
        }
        assert_eq!(
            read_keys(feeder(b"a\x1b[Ab\r")).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn a_value_past_the_limit_is_refused_without_growing_the_buffer() {
        let mut at_limit = vec![b'x'; MAX_VALUE_BYTES];
        let read = read_all(feeder(&at_limit)).unwrap();
        assert_eq!(read.len(), MAX_VALUE_BYTES);
        assert_eq!(read.capacity(), MAX_VALUE_BYTES + 2);
        at_limit.push(b'\r');
        let keyed = read_keys(feeder(&at_limit)).unwrap();
        assert_eq!(keyed.len(), MAX_VALUE_BYTES);
        assert_eq!(keyed.capacity(), MAX_VALUE_BYTES);
        let over = vec![b'x'; MAX_VALUE_BYTES + 1];
        assert_eq!(
            read_all(feeder(&over)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            read_keys(feeder(&over)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    /// On a pseudo-terminal this test opens and closes itself: a value far past the
    /// terminal's line limit is read whole, and the settings are put back.
    #[cfg(unix)]
    #[test]
    fn a_long_value_is_read_from_a_terminal_and_its_settings_put_back() {
        use std::io::{Read as _, Write as _};
        use std::os::fd::FromRawFd as _;

        let (mut primary, secondary) = {
            let (mut p, mut s) = (-1, -1);
            // SAFETY: openpty fills two new descriptors, owned below.
            let rc = unsafe {
                libc::openpty(
                    &mut p,
                    &mut s,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            assert_eq!(rc, 0, "{}", io::Error::last_os_error());
            // SAFETY: both descriptors were just opened and are owned here.
            unsafe { (std::fs::File::from_raw_fd(p), std::fs::File::from_raw_fd(s)) }
        };
        let fd = std::os::fd::AsRawFd::as_raw_fd(&secondary);
        let before = {
            // SAFETY: termios is plain data filled for an open descriptor.
            let mut t: libc::termios = unsafe { std::mem::zeroed() };
            assert_eq!(unsafe { libc::tcgetattr(fd, &mut t) }, 0);
            t
        };
        let value = vec![b'k'; 1100];
        let mut typed = value.clone();
        typed.push(b'\r');
        let tty = secondary.try_clone().unwrap();
        let reader = std::thread::spawn(move || read_hidden_on(tty, "Value: "));
        let mut prompt = [0u8; 7];
        primary.read_exact(&mut prompt).unwrap();
        assert_eq!(&prompt, b"Value: ");
        primary.write_all(&typed).unwrap();
        let read = reader.join().unwrap().unwrap();
        // Nothing is echoed: the next output is the line end after the prompt. Reading
        // it lets the terminal close without waiting for its output to drain.
        let mut end = [0u8; 1];
        loop {
            primary.read_exact(&mut end).unwrap();
            assert!(matches!(end[0], b'\r' | b'\n'), "{end:?}");
            if end[0] == b'\n' {
                break;
            }
        }
        assert_eq!(read.expose(), &value[..]);
        // SAFETY: as above.
        let mut after: libc::termios = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::tcgetattr(fd, &mut after) }, 0);
        // The system may mark input pending for retyping (PENDIN) on the way back to
        // line mode; every other flag is as it was.
        let pendin = libc::PENDIN as libc::tcflag_t;
        assert_eq!(
            after.c_lflag & !pendin,
            before.c_lflag & !pendin,
            "the settings are back"
        );
        assert_eq!(after.c_cc, before.c_cc);
        drop(secondary);
    }
}
