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

/// Still-running direct children inherited across `exec` from an older wrapper release,
/// excluding the handed-over terminal child.
///
/// Poll [`Self::reap_ready`] periodically until [`Self::is_empty`] is true. It polls
/// only those exact pre-exec PIDs and never calls `waitpid(-1)`, so it cannot race with
/// the adopted terminal child or any child spawned after `exec`.
#[derive(Debug, Default)]
pub struct LegacyOrphans {
    pids: Vec<u32>,
}

impl LegacyOrphans {
    /// Whether no pre-exec orphan children remain to be reaped.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pids.is_empty()
    }

    /// Number of tracked pre-exec orphan children not yet reaped.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pids.len()
    }

    /// Tracked pre-exec orphan PIDs not yet reaped.
    #[must_use]
    pub fn pids(&self) -> &[u32] {
        #[cfg(unix)]
        {
            &self.pids
        }
        #[cfg(not(unix))]
        {
            &[]
        }
    }

    /// Poll each tracked pre-exec PID with `WNOHANG` and reap any that have exited.
    /// Returns the number of orphan children reaped in this call.
    pub fn reap_ready(&mut self) -> usize {
        #[cfg(unix)]
        {
            imp::reap_legacy_orphans(&mut self.pids)
        }
        #[cfg(not(unix))]
        {
            self.pids.clear();
            0
        }
    }
}

/// Takes over the terminal `master_fd` and the child `child_pid` a previous program in
/// this process started. Refuses a descriptor that is not a terminal and a process that
/// is not this process's child. A child that ended meanwhile keeps its exit status.
pub fn adopt(master_fd: i32, child_pid: u32) -> io::Result<Adopted> {
    adopt_with_orphans(master_fd, child_pid).map(|(adopted, _)| adopted)
}

/// Takes over the terminal `master_fd` and the child `child_pid` a previous program in
/// this process started, reaps pre-exec zombie children without losing `child_pid`'s
/// exit status, and returns any still-running pre-exec direct children in
/// [`LegacyOrphans`] for targeted reaping.
pub fn adopt_with_orphans(master_fd: i32, child_pid: u32) -> io::Result<(Adopted, LegacyOrphans)> {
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
    use super::{Adopted, LegacyOrphans};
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

    const MAX_PRE_EXEC_REAPS: usize = 1024;

    pub(super) fn drain_pre_exec_zombies(handed_pid: libc::pid_t, status: &mut Option<ExitStatus>) {
        for _ in 0..MAX_PRE_EXEC_REAPS {
            let mut raw = 0;
            // SAFETY: reaps only already-exited direct children of this process right
            // after exec, before the new image spawns any children of its own.
            let rc = unsafe { libc::waitpid(-1, &mut raw, libc::WNOHANG) };
            if rc > 0 {
                if rc == handed_pid && status.is_none() {
                    *status = Some(exit_status(raw));
                }
                continue;
            }
            if rc == 0 {
                break;
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
    }

    pub(super) fn reap_legacy_orphans(pids: &mut Vec<u32>) -> usize {
        let mut reaped = 0;
        pids.retain(|&raw_pid| {
            let Ok(pid) = libc::pid_t::try_from(raw_pid) else {
                return false;
            };
            if pid <= 0 {
                return false;
            }
            loop {
                let mut status = 0;
                // SAFETY: polls only this one pre-exec child PID without blocking.
                let rc = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
                if rc > 0 {
                    reaped += 1;
                    return false;
                }
                if rc == 0 {
                    return true;
                }
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return false;
            }
        });
        reaped
    }

    pub(super) fn adopt(master_fd: RawFd, child_pid: u32) -> io::Result<(Adopted, LegacyOrphans)> {
        // SAFETY: isatty only inspects the descriptor.
        if unsafe { libc::isatty(master_fd) } != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the handed descriptor is not a terminal",
            ));
        }
        let pid = libc::pid_t::try_from(child_pid)
            .ok()
            .filter(|&pid| pid > 0)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "bad child process id"))?;
        let mut child = AdoptedChild { pid, status: None };
        child.try_wait()?;
        // SAFETY: the descriptor was inherited across exec and is owned from here on.
        let fd = unsafe { OwnedFd::from_raw_fd(master_fd) };
        set_cloexec(fd.as_raw_fd(), true)?;
        drain_pre_exec_zombies(pid, &mut child.status);
        let mut orphan_pids = crate::process::direct_children();
        orphan_pids.retain(|&orphan| orphan != child_pid);
        let orphans = LegacyOrphans { pids: orphan_pids };
        let master = AdoptedMaster {
            fd,
            took_writer: AtomicBool::new(false),
        };
        Ok(((Box::new(master), Box::new(child)), orphans))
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
        crate::isolated_ownership_test(|| {
            let pair = portable_pty::native_pty_system()
                .openpty(Default::default())
                .unwrap();
            let mut command = portable_pty::CommandBuilder::new("sh");
            command.args(["-c", "exit 5"]);
            let ended = pair.slave.spawn_command(command).unwrap();
            let ended = ended.process_id().unwrap();
            wait_for_zombie(ended);
            // SAFETY: the copy of the descriptor belongs to the adopted terminal.
            let master = unsafe { libc::dup(pair.master.as_raw_fd().unwrap()) };
            let (_terminal, mut child) = adopt(master, ended).unwrap();
            assert_eq!(child.wait().unwrap().exit_code(), 5);
        });
    }

    /// After an update of Vapor the client is an adopted one, and nothing else would end it.
    #[cfg(unix)]
    #[test]
    fn an_adopted_child_that_ignores_the_hangup_is_stopped() {
        crate::isolated_ownership_test(|| {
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
        });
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

    #[cfg(unix)]
    fn wait_for_zombie(pid: u32) {
        let mut info = std::mem::MaybeUninit::zeroed();
        let leave = libc::WEXITED | libc::WNOWAIT;
        loop {
            // SAFETY: waits for this test's own child while keeping its exit status for reap.
            let waited = unsafe { libc::waitid(libc::P_PID, pid, info.as_mut_ptr(), leave) };
            if waited == 0 {
                return;
            }
            let err = io::Error::last_os_error();
            assert_eq!(
                err.kind(),
                io::ErrorKind::Interrupted,
                "waitid failed: {err}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn adopt_reaps_pre_exec_zombies_without_losing_handed_child_status() {
        crate::isolated_ownership_test(|| {
            use std::io::Read;
            use std::process::{Command, Stdio};

            // (a) PTY child still running while an orphan already exited before exec.
            let pair = portable_pty::native_pty_system()
                .openpty(Default::default())
                .unwrap();
            let mut cmd = portable_pty::CommandBuilder::new("sh");
            cmd.args(["-c", "echo ready; exec sleep 30"]);
            let running = pair.slave.spawn_command(cmd).unwrap();
            let pty_pid = running.process_id().unwrap();
            let mut ready = [0; 5];
            let mut output = pair.master.try_clone_reader().unwrap();
            output.read_exact(&mut ready).unwrap();
            assert_eq!(&ready, b"ready");
            std::thread::spawn(move || std::io::copy(&mut output, &mut std::io::sink()));

            let orphan = Command::new("/usr/bin/true")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let orphan_pid = orphan.id();
            std::mem::forget(orphan);
            wait_for_zombie(orphan_pid);
            assert_eq!(crate::process::is_alive(orphan_pid), Some(true));

            // SAFETY: the copy of the descriptor belongs to the adopted terminal.
            let master = unsafe { libc::dup(pair.master.as_raw_fd().unwrap()) };
            let ((_terminal, mut child), orphans) = adopt_with_orphans(master, pty_pid).unwrap();
            assert!(orphans.is_empty());
            assert_eq!(crate::process::is_alive(orphan_pid), Some(false));
            let mut raw = 0;
            // SAFETY: checks that the orphan zombie has already been reaped.
            assert_eq!(
                unsafe { libc::waitpid(orphan_pid as libc::pid_t, &mut raw, libc::WNOHANG) },
                -1
            );
            assert_eq!(
                io::Error::last_os_error().raw_os_error(),
                Some(libc::ECHILD)
            );
            assert!(child.try_wait().unwrap().is_none());
            child.kill().unwrap();
            assert!(!child.wait().unwrap().success());
            drop(pair);

            // (b) PTY child exited with non-zero code 7 alongside a pre-exec zombie orphan.
            let pair = portable_pty::native_pty_system()
                .openpty(Default::default())
                .unwrap();
            let mut cmd = portable_pty::CommandBuilder::new("sh");
            cmd.args(["-c", "exit 7"]);
            let exited = pair.slave.spawn_command(cmd).unwrap();
            let exited_pid = exited.process_id().unwrap();
            wait_for_zombie(exited_pid);

            let orphan2 = Command::new("/usr/bin/true")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let orphan2_pid = orphan2.id();
            std::mem::forget(orphan2);
            wait_for_zombie(orphan2_pid);

            // SAFETY: the copy of the descriptor belongs to the adopted terminal.
            let master = unsafe { libc::dup(pair.master.as_raw_fd().unwrap()) };
            let ((_terminal, mut child), orphans) = adopt_with_orphans(master, exited_pid).unwrap();
            assert!(orphans.is_empty());
            assert_eq!(crate::process::is_alive(orphan2_pid), Some(false));
            assert_eq!(child.wait().unwrap().exit_code(), 7);

            // (c) Direct drain preserves handed child exit status if it exits right before
            // the waitpid(-1) loop runs.
            let handed = Command::new("/bin/sh")
                .args(["-c", "exit 9"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let handed_pid = handed.id();
            std::mem::forget(handed);
            wait_for_zombie(handed_pid);

            let orphan3 = Command::new("/usr/bin/true")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let orphan3_pid = orphan3.id();
            std::mem::forget(orphan3);
            wait_for_zombie(orphan3_pid);

            let mut captured = None;
            imp::drain_pre_exec_zombies(handed_pid as libc::pid_t, &mut captured);
            assert_eq!(crate::process::is_alive(orphan3_pid), Some(false));
            assert_eq!(
                captured.expect("handed child status preserved").exit_code(),
                9
            );

            // (d) Direct drain never overwrites an already-captured exit status if a
            // reused PID matches `handed_pid`.
            let reused = Command::new("/bin/sh")
                .args(["-c", "exit 9"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let reused_pid = reused.id();
            std::mem::forget(reused);
            wait_for_zombie(reused_pid);

            let mut existing = Some(portable_pty::ExitStatus::with_exit_code(42));
            imp::drain_pre_exec_zombies(reused_pid as libc::pid_t, &mut existing);
            assert_eq!(crate::process::is_alive(reused_pid), Some(false));
            assert_eq!(
                existing
                    .expect("already-captured status preserved")
                    .exit_code(),
                42
            );
        });
    }

    #[cfg(unix)]
    #[test]
    fn legacy_orphans_reaped_after_delayed_exit_without_touching_adopted_child() {
        crate::isolated_ownership_test(|| {
            use std::io::Read;
            use std::process::{Command, Stdio};

            let pair = portable_pty::native_pty_system()
                .openpty(Default::default())
                .unwrap();
            let mut cmd = portable_pty::CommandBuilder::new("sh");
            cmd.args(["-c", "echo ready; exec sleep 30"]);
            let running = pair.slave.spawn_command(cmd).unwrap();
            let pty_pid = running.process_id().unwrap();
            let mut ready = [0; 5];
            let mut output = pair.master.try_clone_reader().unwrap();
            output.read_exact(&mut ready).unwrap();
            assert_eq!(&ready, b"ready");
            std::thread::spawn(move || std::io::copy(&mut output, &mut std::io::sink()));

            // Still-running orphan from before exec that exits when its stdin closes.
            let mut orphan = Command::new("/bin/sh")
                .args(["-c", "IFS= read -r line; exit 0"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let orphan_pid = orphan.id();
            let orphan_stdin = orphan.stdin.take().unwrap();
            std::mem::forget(orphan);

            // SAFETY: the copy of the descriptor belongs to the adopted terminal.
            let master = unsafe { libc::dup(pair.master.as_raw_fd().unwrap()) };
            let ((_terminal, mut child), mut orphans) =
                adopt_with_orphans(master, pty_pid).unwrap();
            assert!(!orphans.is_empty());
            assert_eq!(orphans.len(), 1);
            assert_eq!(orphans.pids(), &[orphan_pid]);
            assert_eq!(orphans.reap_ready(), 0);
            assert_eq!(orphans.len(), 1);
            assert!(child.try_wait().unwrap().is_none());

            // Let the orphan exit into a zombie, then reap it via LegacyOrphans.
            drop(orphan_stdin);
            wait_for_zombie(orphan_pid);
            assert_eq!(crate::process::is_alive(orphan_pid), Some(true));
            assert_eq!(orphans.reap_ready(), 1);
            assert!(orphans.is_empty());
            assert_eq!(orphans.len(), 0);
            assert!(orphans.pids().is_empty());
            assert_eq!(crate::process::is_alive(orphan_pid), Some(false));

            // The adopted terminal child remains untouched until we stop it.
            assert!(child.try_wait().unwrap().is_none());
            child.kill().unwrap();
            assert!(!child.wait().unwrap().success());
        });
    }
}
