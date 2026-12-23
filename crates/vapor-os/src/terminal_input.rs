// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Wait for a key or the loss of the terminal, including terminals that
//! do not send a hangup signal to this process.

use std::io;
use std::time::Duration;

/// A reference to the input selected when the application entered raw mode.
pub struct RawInput {
    #[cfg(unix)]
    tty: std::fs::File,
}

impl RawInput {
    /// Call between the terminal library's raw mode entry and restoration.
    /// Its saved attributes restore the read settings along with the other modes.
    /// On platforms without a Unix terminal, use the library's own event wait.
    pub fn prepare() -> io::Result<Option<Self>> {
        #[cfg(unix)]
        {
            Self::from_raw_terminal(terminal()?).map(Some)
        }
        #[cfg(not(unix))]
        Ok(None)
    }

    #[cfg(unix)]
    fn from_raw_terminal(tty: std::fs::File) -> io::Result<Self> {
        use rustix::termios::{self, LocalModes, OptionalActions, SpecialCodeIndex};

        let mut mode = termios::tcgetattr(&tty)?;
        if mode.local_modes.contains(LocalModes::ICANON) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // The decoder can issue another read on a split key or paste.
        // Return control to poll when it has consumed the available bytes.
        // O_NONBLOCK would also affect the shell sharing this descriptor.
        mode.special_codes[SpecialCodeIndex::VMIN] = 0;
        mode.special_codes[SpecialCodeIndex::VTIME] = 0;
        termios::tcsetattr(&tty, OptionalActions::Now, &mode)?;
        Ok(Self { tty })
    }

    #[cfg(unix)]
    fn events(&self, timeout: Duration) -> io::Result<rustix::event::PollFlags> {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};

        let mut fds = [PollFd::new(&self.tty, PollFlags::IN)];
        let time = Timespec::try_from(timeout).map_err(|_| io::ErrorKind::InvalidInput)?;
        match poll(&mut fds, Some(&time)) {
            Err(rustix::io::Errno::INTR) => return Ok(PollFlags::empty()),
            result => result?,
        };
        Ok(fds[0].revents())
    }

    // Darwin reports POLLNVAL for /dev/tty while it is open. The alias
    // stays a tty even after the master closes. In raw mode a readable
    // descriptor with no queued bytes distinguishes EOF from idle input.
    #[cfg(target_os = "macos")]
    fn wait_on_alias(&self, timeout: Duration) -> io::Result<bool> {
        use rustix::event::{FdSetElement, Timespec, fd_set_insert, fd_set_num_elements, select};
        use std::os::fd::AsRawFd;

        let fd = self.tty.as_raw_fd();
        let bound = fd.checked_add(1).ok_or(io::ErrorKind::InvalidInput)?;
        let mut read = vec![FdSetElement::default(); fd_set_num_elements(1, bound)];
        fd_set_insert(&mut read, fd);
        let time = Timespec::try_from(timeout).map_err(|_| io::ErrorKind::InvalidInput)?;
        // SAFETY: The only bit set refers to self.tty, which stays open
        // throughout the call. The set covers every descriptor below bound.
        match unsafe { select(bound, Some(&mut read), None, None, Some(&time)) } {
            Ok(0) | Err(rustix::io::Errno::INTR) => Ok(false),
            Err(error) => Err(error.into()),
            Ok(_) if rustix::io::ioctl_fionread(&self.tty)? == 0 => {
                Err(io::ErrorKind::UnexpectedEof.into())
            }
            Ok(_) => Ok(true),
        }
    }

    /// Leave pending bytes for the decoder. Interruptions (including a resize)
    /// return to the event loop. A closed terminal ends the wait with EOF.
    /// Returns whether something is there to read.
    pub fn wait(&self, timeout: Duration) -> io::Result<bool> {
        #[cfg(unix)]
        {
            use rustix::event::PollFlags;
            let events = self.events(timeout)?;
            #[cfg(target_os = "macos")]
            if events.contains(PollFlags::NVAL) {
                return self.wait_on_alias(timeout);
            }
            if events.intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL) {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            Ok(events.contains(PollFlags::IN))
        }
        #[cfg(not(unix))]
        {
            let _ = timeout;
            Err(crate::unsupported("waiting for terminal input"))
        }
    }
}

/// Waits this long for the person to press Enter, while the terminal still hands over whole
/// lines. Returns whether they did, and drops the line.
pub fn enter_within(timeout: Duration) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut input = RawInput { tty: terminal()? };
        // The line is there, so reading it doesn't wait.
        Ok(input.wait(timeout)? && input.tty.read(&mut [0; 4096])? > 0)
    }
    #[cfg(not(unix))]
    {
        let _ = timeout;
        Err(crate::unsupported("waiting for Enter"))
    }
}

/// The terminal that the person types in.
#[cfg(unix)]
fn terminal() -> io::Result<std::fs::File> {
    use std::io::IsTerminal;
    use std::os::fd::AsFd;

    let stdin = io::stdin();
    if stdin.is_terminal() {
        return Ok(std::fs::File::from(stdin.as_fd().try_clone_to_owned()?));
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
}

#[cfg(all(test, unix, feature = "pty-handover"))]
mod tests {
    use super::*;
    use portable_pty::{PtySize, native_pty_system};
    use rustix::termios::{self, OptionalActions};
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    #[test]
    fn raw_wait_keeps_the_key_distinct_from_idle_and_hangup() {
        use std::io::Write;
        let pair = native_pty_system().openpty(PtySize::default()).unwrap();
        let mut tty = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open(pair.master.tty_name().unwrap())
            .unwrap();
        let mut mode = termios::tcgetattr(&tty).unwrap();
        assert!(RawInput::from_raw_terminal(tty.try_clone().unwrap()).is_err());
        mode.make_raw();
        termios::tcsetattr(&tty, OptionalActions::Now, &mode).unwrap();
        let input = RawInput::from_raw_terminal(tty.try_clone().unwrap()).unwrap();
        let mut writer = pair.master.take_writer().unwrap();
        let mut buf = [0; 2];
        assert!(!input.wait(Duration::ZERO).unwrap());
        writer.write_all(b"ab").unwrap();
        assert!(input.wait(Duration::from_secs(1)).unwrap());
        tty.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ab");
        assert_eq!(tty.read(&mut buf).unwrap(), 0);
        drop(writer);
        drop(pair.master);
        // A program that another test starts at this moment has a copy of it for an instant, and
        // a signal that another test sends ends a wait early.
        let end = std::time::Instant::now() + Duration::from_secs(10);
        let why = loop {
            match input.wait(Duration::from_millis(50)) {
                Err(why) => break why,
                Ok(_) => assert!(std::time::Instant::now() < end, "the terminal is open"),
            }
        };
        assert_eq!(why.kind(), io::ErrorKind::UnexpectedEof);
    }
}
