// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Bounded output from short-lived helpers. The deadline covers inherited pipes too.

use std::io;
use std::process::{Command, ExitStatus, Output};

struct ReapOnDrop {
    child: std::process::Child,
    reaped: bool,
}

impl ReapOnDrop {
    fn new(child: std::process::Child) -> Self {
        Self {
            child,
            reaped: false,
        }
    }

    fn mark_reaped(&mut self) {
        self.reaped = true;
    }
}

impl Drop for ReapOnDrop {
    fn drop(&mut self) {
        if !self.reaped {
            // Child::kill cannot signal a process whose status has been reaped.
            if !matches!(self.child.try_wait(), Ok(Some(_))) {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
    }
}

/// Run one helper with stdin, stdout, and stderr discarded. Poll until the child exits
/// or the caller's deadline expires, killing and reaping the child synchronously on
/// timeout, error, or unwind.
pub fn status(command: &mut Command, mut expired: impl FnMut() -> bool) -> io::Result<ExitStatus> {
    use std::process::Stdio;
    use std::time::Duration;

    let mut guard = ReapOnDrop::new(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    );
    loop {
        if expired() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "command timed out"));
        }
        match guard.child.try_wait()? {
            Some(status) => {
                guard.mark_reaped();
                return Ok(status);
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// Run one helper with no stdin. Stop reading at EOF on both pipes, at the byte
/// limit on either, or at the caller's deadline. Only the helper itself belongs
/// to this call. A child it launched may be a long-lived session.
pub fn capture(
    command: &mut Command,
    max_bytes: usize,
    expired: impl FnMut() -> bool,
) -> io::Result<Output> {
    capture_with_input(command, &[], max_bytes, expired)
}

/// Give a short private request to a helper without exposing it in argv.
/// Reject a request that cannot fit in a pipe before starting the child.
pub fn capture_with_input(
    command: &mut Command,
    input: &[u8],
    max_bytes: usize,
    expired: impl FnMut() -> bool,
) -> io::Result<Output> {
    #[cfg(unix)]
    {
        use std::process::Stdio;
        let stdin = if input.is_empty() {
            Stdio::null()
        } else {
            Stdio::from(filled_pipe(input)?)
        };
        let mut guard = ReapOnDrop::new(
            command
                .stdin(stdin)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?,
        );
        let output = collect(&mut guard.child, max_bytes, expired)?;
        guard.mark_reaped();
        Ok(output)
    }
    #[cfg(not(unix))]
    {
        let _ = (command, input, max_bytes, expired);
        Err(crate::unsupported("bounded command output"))
    }
}

/// Largest private request sent before the reader starts.
pub const MAX_REQUEST: usize = 64 * 1024;

/// Keep the pipe used by earlier releases when the message fits. Under per-user
/// pipe limits even a new Linux pipe can be smaller than the message.
#[cfg(unix)]
pub(crate) fn filled_pipe(bytes: &[u8]) -> io::Result<std::os::fd::OwnedFd> {
    use std::io::Write;
    if bytes.len() > MAX_REQUEST {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let (read, mut write) = io::pipe()?;
    rustix::fs::fcntl_setfl(&write, rustix::fs::OFlags::NONBLOCK)?;
    match write.write_all(bytes) {
        Ok(()) => Ok(read.into()),
        // Discard both ends, including any prefix written before WouldBlock.
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => filled_socket(bytes),
        Err(e) => Err(e),
    }
}

/// No helper process or file. Closing the only writer gives the reader EOF.
#[cfg(unix)]
pub(crate) fn filled_socket(bytes: &[u8]) -> io::Result<std::os::fd::OwnedFd> {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    let (read, mut write) = UnixStream::pair()?;
    socket2::SockRef::from(&write).set_send_buffer_size(2 * MAX_REQUEST)?;
    socket2::SockRef::from(&read).set_recv_buffer_size(2 * MAX_REQUEST)?;
    write.set_nonblocking(true)?;
    write.write_all(bytes)?;
    // A concurrent fork can hold a copy of the writer until it execs.
    write.shutdown(std::net::Shutdown::Write)?;
    Ok(read.into())
}

#[cfg(unix)]
fn collect(
    child: &mut std::process::Child,
    max_bytes: usize,
    mut expired: impl FnMut() -> bool,
) -> io::Result<Output> {
    use std::io::Read;
    use std::os::fd::AsRawFd;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing stdout"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("missing stderr"))?;
    let descriptor = |fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let mut fds = [
        descriptor(stdout.as_raw_fd()),
        descriptor(stderr.as_raw_fd()),
    ];
    let mut bytes = [Vec::new(), Vec::new()];
    let mut chunk = [0; 8192];
    let mut status = None;
    loop {
        if expired() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if status.is_none() {
            status = child.try_wait()?;
        }
        if let Some(status) = status
            && fds.iter().all(|pipe| pipe.fd < 0)
        {
            let [stdout, stderr] = bytes;
            return Ok(Output {
                status,
                stdout,
                stderr,
            });
        }
        // SAFETY: Both descriptors are borrowed from the live pipes above. poll
        // ignores negative descriptors, used here for pipes already read to EOF.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, 5) };
        if ready < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        for (index, pipe) in fds.iter_mut().enumerate() {
            if pipe.revents == 0 {
                continue;
            }
            // The only reader, and at most one chunk from each ready pipe per pass.
            let read = if index == 0 {
                stdout.read(&mut chunk)
            } else {
                stderr.read(&mut chunk)
            };
            match read {
                Ok(0) => pipe.fd = -1,
                Ok(n) if n <= max_bytes - bytes[index].len() => {
                    bytes[index].extend_from_slice(&chunk[..n])
                }
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "helper output exceeded its limit",
                    ));
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
    }
}

#[cfg(all(unix, test))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn a_private_request_arrives_on_stdin_with_eof_and_the_same_output_limit() {
        let mut child = Command::new("cat");
        let start = Instant::now();
        let expired = || start.elapsed() >= Duration::from_secs(10);
        let request = "café\nsecond line".as_bytes();
        let result = capture_with_input(&mut child, request, request.len(), expired).unwrap();
        assert!(result.status.success());
        assert_eq!(result.stdout, request);
        assert!(child.get_args().next().is_none());
        let full = vec![b'x'; MAX_REQUEST];
        let result = capture_with_input(&mut child, &full, full.len(), expired).unwrap();
        assert_eq!(result.stdout, full);
        let error = capture_with_input(&mut child, request, 1, expired).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn both_streams_are_drained_before_accepting_a_reply() {
        let start = Instant::now();
        let mut child = Command::new("/bin/sh");
        child.args(["-c", "printf abc; printf xyz >&2; exit 7"]);
        let result = capture(&mut child, 3, || start.elapsed() >= Duration::from_secs(10)).unwrap();
        assert_eq!(result.status.code(), Some(7));
        assert_eq!(result.stdout, b"abc");
        assert_eq!(result.stderr, b"xyz");
    }

    #[test]
    fn neither_a_partial_reply_nor_an_expired_one_is_a_success() {
        for command in ["printf 1234", "printf 1234 >&2"] {
            let start = Instant::now();
            let result = capture(Command::new("/bin/sh").args(["-c", command]), 3, || {
                start.elapsed() >= Duration::from_secs(10)
            });
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
        let result = capture(&mut Command::new("/usr/bin/true"), 1024, || true);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn status_timeout_kills_and_reaps_synchronously_without_zombie() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let pid_tmp = dir.path().join("pid.tmp");
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            r#"echo $$ > "$1" && mv "$1" "$2"; exec sleep 60"#,
            "_",
            pid_tmp.to_str().unwrap(),
            pid_file.to_str().unwrap(),
        ]);
        let safety_deadline = Instant::now() + Duration::from_secs(5);
        let mut child_pid = None;
        let err = status(&mut command, || {
            if let Ok(text) = std::fs::read_to_string(&pid_file)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                child_pid = Some(pid);
                return true;
            }
            Instant::now() >= safety_deadline
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        let pid = child_pid.expect("helper wrote its pid before expiry");
        let mut raw = 0;
        // SAFETY: checks whether this process still holds a zombie entry for `pid`.
        let waited = unsafe { libc::waitpid(pid as libc::pid_t, &mut raw, libc::WNOHANG) };
        assert_eq!(waited, -1, "child must already be reaped");
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
        assert_eq!(crate::process::is_alive(pid), Some(false));

        // Verify normal exit codes are preserved as well.
        let start = Instant::now();
        let mut ok_cmd = Command::new("/bin/sh");
        ok_cmd.args(["-c", "exit 7"]);
        let exit = status(&mut ok_cmd, || start.elapsed() >= Duration::from_secs(5)).unwrap();
        assert_eq!(exit.code(), Some(7));
    }

    #[test]
    fn panicking_expired_still_kills_and_reaps_child() {
        for use_capture in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let pid_file = dir.path().join("pid");
            let pid_tmp = dir.path().join("pid.tmp");
            let mut command = Command::new("/bin/sh");
            command.args([
                "-c",
                r#"echo $$ > "$1" && mv "$1" "$2"; exec sleep 60"#,
                "_",
                pid_tmp.to_str().unwrap(),
                pid_file.to_str().unwrap(),
            ]);
            let safety_deadline = Instant::now() + Duration::from_secs(5);
            let mut child_pid = None;
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let expired = || {
                    if let Ok(text) = std::fs::read_to_string(&pid_file)
                        && let Ok(pid) = text.trim().parse::<u32>()
                    {
                        child_pid = Some(pid);
                        panic!("expired callback panicked");
                    }
                    Instant::now() >= safety_deadline
                };
                if use_capture {
                    let _ = capture(&mut command, 1024, expired);
                } else {
                    let _ = status(&mut command, expired);
                }
            }));
            assert!(panicked.is_err(), "expired panic must propagate");
            let pid = child_pid.expect("helper wrote its pid before panic");
            let mut raw = 0;
            // SAFETY: checks whether this process still holds a child or zombie for `pid`.
            let waited = unsafe { libc::waitpid(pid as libc::pid_t, &mut raw, libc::WNOHANG) };
            let errno = io::Error::last_os_error().raw_os_error();
            let alive = crate::process::is_alive(pid);
            if waited >= 0 {
                // Clean up a leaked child before failing the assertion.
                // SAFETY: `pid` is our direct child that was not reaped yet.
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGKILL);
                    libc::waitpid(pid as libc::pid_t, &mut raw, 0);
                }
            }
            assert_eq!(
                waited, -1,
                "child must already be killed and reaped on panic (use_capture={use_capture})"
            );
            assert_eq!(errno, Some(libc::ECHILD));
            assert_eq!(alive, Some(false));
        }
    }
}

/// Send at most one request after verifying a child's startup response.
/// No child is started if the platform cannot bound writes or observe stderr
/// independently. The caller remains responsible for stopping the child.
pub struct Handshake {
    #[cfg(unix)]
    input: Option<std::os::unix::net::UnixStream>,
    #[cfg(unix)]
    diagnostic: std::os::unix::net::UnixStream,
}

impl Handshake {
    pub fn spawn(command: &mut Command) -> io::Result<(std::process::Child, Self)> {
        #[cfg(unix)]
        {
            use std::os::{fd::OwnedFd, unix::net::UnixStream};
            use std::process::Stdio;
            let (input, reader) = UnixStream::pair()?;
            let (diagnostic, writer) = UnixStream::pair()?;
            diagnostic.set_nonblocking(true)?;
            let child = crate::process::own_group(command)
                .stdin(Stdio::from(OwnedFd::from(reader)))
                .stdout(Stdio::piped())
                .stderr(Stdio::from(OwnedFd::from(writer)))
                .spawn()?;
            Ok((
                child,
                Self {
                    input: Some(input),
                    diagnostic,
                },
            ))
        }
        #[cfg(not(unix))]
        {
            let _ = command;
            Err(crate::unsupported("bounded interactive command"))
        }
    }

    /// True only when the child has produced no pending diagnostic bytes.
    pub fn quiet(&mut self) -> bool {
        #[cfg(unix)]
        {
            use std::io::Read;
            match self.diagnostic.read(&mut [0]) {
                Ok(0) => true,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => true,
                _ => false,
            }
        }
        #[cfg(not(unix))]
        false
    }

    pub fn send_once(&mut self, bytes: &[u8], deadline: std::time::Instant) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::{io::Write, time::Instant};
            let mut input = self
                .input
                .take()
                .ok_or_else(|| io::Error::other("request already sent"))?;
            let mut rest = bytes;
            while !rest.is_empty() {
                let remaining = deadline
                    .checked_duration_since(Instant::now())
                    .ok_or(io::ErrorKind::TimedOut)?;
                input.set_write_timeout(Some(remaining))?;
                let written = input.write(rest)?;
                if written == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                rest = &rest[written..];
            }
            Ok(())
        }
        #[cfg(not(unix))]
        {
            let _ = (bytes, deadline);
            Err(crate::unsupported("bounded interactive command"))
        }
    }
}
