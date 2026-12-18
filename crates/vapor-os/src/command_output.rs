// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Bounded output from short-lived helpers. The deadline covers inherited pipes too.

use std::io;
use std::process::{Command, Output};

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
/// Reject a request that cannot fit in the socket before starting the child.
pub fn capture_with_input(
    command: &mut Command,
    input: &[u8],
    max_bytes: usize,
    expired: impl FnMut() -> bool,
) -> io::Result<Output> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::{fd::OwnedFd, unix::net::UnixStream};
        use std::process::Stdio;
        let stdin = if input.is_empty() {
            Stdio::null()
        } else {
            let (reader, mut writer) = UnixStream::pair()?;
            writer.set_nonblocking(true)?;
            writer.write_all(input)?;
            Stdio::from(OwnedFd::from(reader))
        };
        let mut child = command
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let result = collect(&mut child, max_bytes, expired);
        if result.is_err() {
            // Child::kill cannot signal a process whose status has been reaped.
            if !matches!(child.try_wait(), Ok(Some(_))) {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        result
    }
    #[cfg(not(unix))]
    {
        let _ = (command, input, max_bytes, expired);
        Err(crate::unsupported("bounded command output"))
    }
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
}
