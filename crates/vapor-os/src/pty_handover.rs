// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Handing a wrapped client's terminal to a newer copy of this program.
//!
//! The wrapper replaces itself with `exec`, so its process id, its parent, and its child
//! stay the same. Only the terminal's controlling side and a small private message cross
//! the `exec`: the message travels through a pipe the new program reads once, so nothing
//! in it reaches a file. A platform without `exec` and Unix terminals says so with an
//! [`io::ErrorKind::Unsupported`] error.

use portable_pty::{Child, MasterPty};
use std::io;

/// The descriptor of the terminal's controlling side, where the platform has one.
pub fn master_fd(master: &dyn MasterPty) -> Option<i32> {
    #[cfg(unix)]
    {
        master.as_raw_fd()
    }
    #[cfg(not(unix))]
    {
        let _ = master;
        None
    }
}

/// Lets `fd` stay open in the program this process runs next.
pub fn keep_across_exec(fd: i32) -> io::Result<()> {
    #[cfg(unix)]
    {
        imp::set_cloexec(fd, false)
    }
    #[cfg(not(unix))]
    {
        let _ = fd;
        Err(crate::unsupported("keeping a descriptor across exec"))
    }
}

/// Closes `fd` again in programs this process runs next, after a handover that did not
/// happen.
pub fn close_on_exec(fd: i32) -> io::Result<()> {
    #[cfg(unix)]
    {
        imp::set_cloexec(fd, true)
    }
    #[cfg(not(unix))]
    {
        let _ = fd;
        Err(crate::unsupported("keeping a descriptor across exec"))
    }
}

/// A private message, closed for writing, whose read end stays open across `exec`.
/// Returns the read end. Nobody reads it before the `exec`.
pub fn payload_pipe(bytes: &[u8]) -> io::Result<i32> {
    #[cfg(unix)]
    {
        imp::payload_pipe(bytes)
    }
    #[cfg(not(unix))]
    {
        let _ = bytes;
        Err(crate::unsupported("passing a message across exec"))
    }
}

/// Reads the message a previous program left in the pipe `fd`, up to `limit` bytes, and
/// closes it.
pub fn read_payload(fd: i32, limit: usize) -> io::Result<Vec<u8>> {
    #[cfg(unix)]
    {
        imp::read_payload(fd, limit)
    }
    #[cfg(not(unix))]
    {
        let _ = (fd, limit);
        Err(crate::unsupported("passing a message across exec"))
    }
}

/// The terminal and child a previous program in this process ran: the controlling side
/// `master_fd` and the child `child_pid`, which is still this process's child.
pub type Adopted = (Box<dyn MasterPty + Send>, Box<dyn Child + Send + Sync>);

/// Takes over the terminal `master_fd` and the child `child_pid` a previous program in
/// this process started. Refuses a descriptor that is not a terminal and a process that
/// is not this process's child. A child that ended meanwhile keeps its exit status.
pub fn adopt(master_fd: i32, child_pid: u32) -> io::Result<Adopted> {
    #[cfg(unix)]
    {
        imp::adopt(master_fd, child_pid)
    }
    #[cfg(not(unix))]
    {
        let _ = (master_fd, child_pid);
        Err(crate::unsupported("taking over a terminal"))
    }
}

#[cfg(unix)]
mod imp {
    use super::Adopted;
    use portable_pty::{Child, ChildKiller, ExitStatus, MasterPty, PtySize};
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::sync::atomic::{AtomicBool, Ordering};

    pub(super) fn set_cloexec(fd: RawFd, on: bool) -> io::Result<()> {
        // SAFETY: F_GETFD only reads the descriptor's flags.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        let flags = if on {
            flags | libc::FD_CLOEXEC
        } else {
            flags & !libc::FD_CLOEXEC
        };
        // SAFETY: F_SETFD only changes the descriptor's flags.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, flags) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn payload_pipe(bytes: &[u8]) -> io::Result<RawFd> {
        let read = crate::command_output::filled_pipe(bytes)?;
        set_cloexec(read.as_raw_fd(), false)?;
        Ok(std::os::fd::IntoRawFd::into_raw_fd(read))
    }

    pub(super) fn read_payload(fd: RawFd, limit: usize) -> io::Result<Vec<u8>> {
        if !message_descriptor(fd) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the handed descriptor is not a pipe",
            ));
        }
        // SAFETY: this process inherited the message descriptor and owns it from here.
        let file = unsafe { File::from_raw_fd(fd) };
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the handed message is too long",
            ));
        }
        Ok(bytes)
    }

    fn message_descriptor(fd: RawFd) -> bool {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::zeroed();
        // SAFETY: fstat fills the provided buffer when it succeeds.
        if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
            return false;
        }
        // SAFETY: fstat succeeded, so the buffer is initialized.
        let mode = unsafe { stat.assume_init() }.st_mode;
        match mode & libc::S_IFMT {
            libc::S_IFIFO => true,
            libc::S_IFSOCK => {
                // SAFETY: fstat identified a socket. Borrow it only for inspection.
                let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
                let socket = socket2::SockRef::from(&borrowed);
                socket
                    .r#type()
                    .is_ok_and(|kind| kind == socket2::Type::STREAM)
                    && socket.local_addr().is_ok_and(|addr| addr.is_unnamed())
                    && match socket.peer_addr() {
                        Ok(addr) => addr.is_unnamed(),
                        // Darwin forgets the peer address when the writer closes.
                        Err(e) => {
                            cfg!(target_vendor = "apple") && e.raw_os_error() == Some(libc::EINVAL)
                        }
                    }
                    // The sender shuts down writing before passing the stream.
                    && socket.set_nonblocking(true).is_ok()
            }
            _ => false,
        }
    }

    pub(super) fn adopt(master_fd: RawFd, child_pid: u32) -> io::Result<Adopted> {
        // SAFETY: isatty only inspects the descriptor.
        if unsafe { libc::isatty(master_fd) } != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the handed descriptor is not a terminal",
            ));
        }
        let pid = libc::pid_t::try_from(child_pid)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad child process id"))?;
        let mut child = AdoptedChild { pid, status: None };
        child.try_wait()?;
        // SAFETY: the descriptor was inherited across exec and is owned from here on.
        let fd = unsafe { OwnedFd::from_raw_fd(master_fd) };
        set_cloexec(fd.as_raw_fd(), true)?;
        let master = AdoptedMaster {
            fd,
            took_writer: AtomicBool::new(false),
        };
        Ok((Box::new(master), Box::new(child)))
    }

    struct AdoptedMaster {
        fd: OwnedFd,
        took_writer: AtomicBool,
    }

    fn other(err: io::Error) -> anyhow::Error {
        anyhow::Error::from(err)
    }

    impl MasterPty for AdoptedMaster {
        fn resize(&self, size: PtySize) -> anyhow::Result<()> {
            let ws = libc::winsize {
                ws_row: size.rows,
                ws_col: size.cols,
                ws_xpixel: size.pixel_width,
                ws_ypixel: size.pixel_height,
            };
            // SAFETY: TIOCSWINSZ reads a correctly sized `winsize`.
            if unsafe { libc::ioctl(self.fd.as_raw_fd(), libc::TIOCSWINSZ, &ws) } != 0 {
                return Err(other(io::Error::last_os_error()));
            }
            Ok(())
        }

        fn get_size(&self) -> anyhow::Result<PtySize> {
            let mut ws = std::mem::MaybeUninit::<libc::winsize>::zeroed();
            // SAFETY: TIOCGWINSZ writes a `winsize` into the provided buffer.
            if unsafe { libc::ioctl(self.fd.as_raw_fd(), libc::TIOCGWINSZ, ws.as_mut_ptr()) } != 0 {
                return Err(other(io::Error::last_os_error()));
            }
            // SAFETY: the ioctl succeeded.
            let ws = unsafe { ws.assume_init() };
            Ok(PtySize {
                rows: ws.ws_row,
                cols: ws.ws_col,
                pixel_width: ws.ws_xpixel,
                pixel_height: ws.ws_ypixel,
            })
        }

        fn try_clone_reader(&self) -> anyhow::Result<Box<dyn Read + Send>> {
            Ok(Box::new(File::from(self.fd.try_clone().map_err(other)?)))
        }

        fn take_writer(&self) -> anyhow::Result<Box<dyn Write + Send>> {
            if self.took_writer.swap(true, Ordering::AcqRel) {
                anyhow::bail!("cannot take writer more than once");
            }
            Ok(Box::new(File::from(self.fd.try_clone().map_err(other)?)))
        }

        fn process_group_leader(&self) -> Option<libc::pid_t> {
            // SAFETY: tcgetpgrp only reads the terminal's foreground group.
            match unsafe { libc::tcgetpgrp(self.fd.as_raw_fd()) } {
                pid if pid > 0 => Some(pid),
                _ => None,
            }
        }

        fn as_raw_fd(&self) -> Option<RawFd> {
            Some(self.fd.as_raw_fd())
        }

        fn tty_name(&self) -> Option<std::path::PathBuf> {
            None
        }
    }

    #[derive(Debug)]
    struct AdoptedChild {
        pid: libc::pid_t,
        status: Option<ExitStatus>,
    }

    fn exit_status(status: libc::c_int) -> ExitStatus {
        if libc::WIFEXITED(status) {
            ExitStatus::with_exit_code(libc::WEXITSTATUS(status) as u32)
        } else {
            ExitStatus::with_signal(&format!("signal {}", libc::WTERMSIG(status)))
        }
    }

    impl AdoptedChild {
        fn poll(&mut self, flags: libc::c_int) -> io::Result<Option<ExitStatus>> {
            if let Some(status) = &self.status {
                return Ok(Some(status.clone()));
            }
            loop {
                let mut status = 0;
                // SAFETY: waits only on this process's own child.
                let rc = unsafe { libc::waitpid(self.pid, &mut status, flags) };
                if rc == 0 {
                    return Ok(None);
                }
                if rc < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(err);
                }
                let status = exit_status(status);
                self.status = Some(status.clone());
                return Ok(Some(status));
            }
        }
    }

    /// Sends `signal` to a child of this process that nobody has waited for.
    fn send(signal: libc::c_int, pid: libc::pid_t) -> io::Result<()> {
        // SAFETY: `kill` takes plain integers and touches no memory of this process.
        if unsafe { libc::kill(pid, signal) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    impl ChildKiller for AdoptedChild {
        /// Ends the child as portable-pty ends one that it started: a hangup, a moment, then
        /// for good.
        fn kill(&mut self) -> io::Result<()> {
            if self.try_wait()?.is_some() {
                return Ok(());
            }
            send(libc::SIGHUP, self.pid)?;
            for _ in 0..4 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                if self.try_wait()?.is_some() {
                    return Ok(());
                }
            }
            send(libc::SIGKILL, self.pid)
        }

        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(Killer(self.pid))
        }
    }

    impl Child for AdoptedChild {
        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            self.poll(libc::WNOHANG)
        }

        fn wait(&mut self) -> io::Result<ExitStatus> {
            self.poll(0)?
                .ok_or_else(|| io::Error::other("the child did not report an exit"))
        }

        fn process_id(&self) -> Option<u32> {
            u32::try_from(self.pid).ok()
        }
    }

    #[derive(Debug)]
    struct Killer(libc::pid_t);

    impl ChildKiller for Killer {
        fn kill(&mut self) -> io::Result<()> {
            send(libc::SIGHUP, self.0)
        }

        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(Killer(self.0))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn a_small_pipe_can_give_way_to_a_private_stream() {
        use std::os::fd::IntoRawFd;
        let bytes = vec![b'x'; crate::command_output::MAX_REQUEST];
        let read = crate::command_output::filled_socket(&bytes).unwrap();
        assert_eq!(
            read_payload(read.into_raw_fd(), bytes.len()).unwrap(),
            bytes
        );
        let (read, _unfinished) = std::os::unix::net::UnixStream::pair().unwrap();
        assert!(read_payload(read.into_raw_fd(), 32).is_err());
    }

    #[test]
    fn a_message_crosses_the_pipe_once() {
        if !cfg!(unix) {
            assert!(payload_pipe(b"x").is_err());
            return;
        }
        let fd = payload_pipe(b"hello").unwrap();
        assert_eq!(read_payload(fd, 16).unwrap(), b"hello");
        let fd = payload_pipe(&[b'x'; 32]).unwrap();
        assert!(read_payload(fd, 16).is_err());
        // Nobody reads while it is written, so what doesn't fit is an error and no wait.
        let long = vec![b'x'; 64 * 1024];
        let fd = payload_pipe(&long).unwrap();
        assert_eq!(read_payload(fd, long.len()).unwrap(), long);
        assert!(payload_pipe(&[0; 64 * 1024 + 1]).is_err());
        assert!(payload_pipe(&[0; 1024 * 1024]).is_err());
    }

    /// The client can end while the next program starts. Its session then ends as usual.
    #[cfg(unix)]
    #[test]
    fn a_child_that_ended_keeps_its_exit_status() {
        let pair = portable_pty::native_pty_system()
            .openpty(Default::default())
            .unwrap();
        let mut command = portable_pty::CommandBuilder::new("sh");
        command.args(["-c", "exit 5"]);
        let ended = pair.slave.spawn_command(command).unwrap();
        let ended = ended.process_id().unwrap();
        let mut info = std::mem::MaybeUninit::zeroed();
        let leave = libc::WEXITED | libc::WNOWAIT;
        // SAFETY: waits for this test's own child, and leaves its status to be read below.
        let waited = unsafe { libc::waitid(libc::P_PID, ended, info.as_mut_ptr(), leave) };
        assert_eq!(waited, 0);
        // SAFETY: the copy of the descriptor belongs to the adopted terminal.
        let master = unsafe { libc::dup(pair.master.as_raw_fd().unwrap()) };
        let (_terminal, mut child) = adopt(master, ended).unwrap();
        assert_eq!(child.wait().unwrap().exit_code(), 5);
    }

    /// After an update of Vapor the client is an adopted one, and nothing else would end it.
    #[cfg(unix)]
    #[test]
    fn an_adopted_child_that_ignores_the_hangup_is_stopped() {
        use std::io::Read;
        let pair = portable_pty::native_pty_system()
            .openpty(Default::default())
            .unwrap();
        let mut command = portable_pty::CommandBuilder::new("sh");
        command.args(["-c", "trap '' HUP; echo ready; exec sleep 30"]);
        let running = pair.slave.spawn_command(command).unwrap();
        let mut ready = [0; 5];
        let mut output = pair.master.try_clone_reader().unwrap();
        output.read_exact(&mut ready).unwrap();
        assert_eq!(&ready, b"ready");
        // A session reads on meanwhile. macOS lets a process end only once its output was read.
        std::thread::spawn(move || std::io::copy(&mut output, &mut std::io::sink()));
        // SAFETY: the copy of the descriptor belongs to the adopted terminal.
        let master = unsafe { libc::dup(pair.master.as_raw_fd().unwrap()) };
        let (_terminal, mut child) = adopt(master, running.process_id().unwrap()).unwrap();
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
    }

    #[test]
    fn adopt_refuses_what_is_not_a_terminal_and_child() {
        if !cfg!(unix) {
            assert!(adopt(0, 1).is_err());
            return;
        }
        let fd = payload_pipe(b"").unwrap();
        assert!(adopt(fd, std::process::id()).is_err());
    }
}
