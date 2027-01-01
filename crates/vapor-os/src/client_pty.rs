// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Give an already configured command its own terminal. In particular the
//! caller's cleared environment, working directory and arguments stay intact.
//! The caller still owns the process and waits for it in the usual way.

use std::{fs::File, io, process::Command};

pub struct Terminal {
    /// Nonblocking, so that a slow child cannot prevent a resize or cleanup.
    pub master: File,
}

impl Terminal {
    /// Unsupported hosts keep the command's original standard streams.
    /// An error leaves the command intact so the client can still start.
    pub fn attach(command: &mut Command, rows: u16, cols: u16) -> io::Result<Option<Self>> {
        #[cfg(unix)]
        {
            use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
            use std::os::{
                fd::{AsRawFd, FromRawFd},
                unix::process::CommandExt,
            };

            let (mut master, mut slave) = (-1, -1);
            let null = std::ptr::null_mut();
            // SAFETY: both descriptors have storage. No name, attributes or
            // initial window are requested. We set the size before spawn.
            if unsafe { libc::openpty(&mut master, &mut slave, null, null.cast(), null.cast()) } < 0
            {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: openpty returned two separate owned file descriptors.
            let (master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
            for fd in [&master, &slave] {
                crate::pty_handover::close_on_exec(fd.as_raw_fd())?;
            }
            fcntl_setfl(&master, fcntl_getfl(&master)? | OFlags::NONBLOCK)?;
            let terminal = Self { master };
            terminal.resize(rows, cols)?;
            let stdin = slave.try_clone()?;
            let stdout = slave.try_clone()?;
            command.stdin(stdin).stdout(stdout).stderr(slave);
            // SAFETY: the child only creates its own session and takes its
            // newly installed stdin as the controlling tty before exec.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            Ok(Some(terminal))
        }
        #[cfg(not(unix))]
        {
            let _ = (command, rows, cols);
            Ok(None)
        }
    }

    pub fn resize(&self, rows: u16, cols: u16) -> io::Result<()> {
        #[cfg(unix)]
        {
            rustix::termios::tcsetwinsize(
                &self.master,
                rustix::termios::Winsize {
                    ws_row: rows,
                    ws_col: cols,
                    ws_xpixel: 0,
                    ws_ypixel: 0,
                },
            )?;
            Ok(())
        }
        #[cfg(not(unix))]
        {
            let _ = (rows, cols);
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    /// On some Unix hosts the master reports EIO after the last slave closes.
    pub fn hung_up(error: &io::Error) -> bool {
        #[cfg(unix)]
        {
            error.raw_os_error() == Some(libc::EIO)
        }
        #[cfg(not(unix))]
        {
            let _ = error;
            false
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
    use std::io::{Read, Write};
    use std::os::unix::process::ExitStatusExt;

    // [sessions.live] Start with the same private environment, change
    // the size, and prove that the status and last bytes survive the relay.
    #[test]
    fn the_original_command_keeps_its_environment_and_wait_status() {
        let mut command = Command::new("/bin/sh");
        command.env_clear().env("SAMPLE", "fixture").arg("-c")
          .arg("test -t 0 && test -t 1 && test -t 2 || exit 7; stty -echo; stty size; printf '%s' \"$SAMPLE\"; read -r reply; exit 23");
        let tty = Terminal::attach(&mut command, 16, 80).unwrap().unwrap();
        tty.resize(21, 60).unwrap();
        let mut child = command.spawn().unwrap();
        drop(command);
        // A macOS slave may wait on the reader as it closes. Drain first.
        let mut master = tty.master;
        let flags = fcntl_getfl(&master).unwrap();
        assert!(flags.contains(OFlags::NONBLOCK));
        fcntl_setfl(&master, flags - OFlags::NONBLOCK).unwrap();
        let expected = b"21 60\r\nfixture";
        let mut bytes = [0; 14];
        master.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, expected);
        master.write_all(b"ok\n").unwrap();
        let status = child.wait().unwrap();
        assert_eq!(status.code(), Some(23), "signal {:?}", status.signal());
    }
}
