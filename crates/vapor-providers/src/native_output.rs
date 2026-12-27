// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Capture a bounded native CLI response without logging its contents.
use std::{
    io::{self, Read},
    process::{Child, ChildStdout, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

pub(crate) fn read(
    mut command: Command,
    timeout: Duration,
    limit: usize,
) -> io::Result<(ExitStatus, Vec<u8>)> {
    let deadline = Instant::now() + timeout;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let output = child.stdout.take().expect("requested piped stdout");
    let result = collect(output, &mut child, deadline, limit);
    if result.is_err() {
        let _ = reap_after_error(&mut child, Child::kill);
    }
    result
}

fn reap_after_error(
    child: &mut Child,
    kill: impl FnOnce(&mut Child) -> io::Result<()>,
) -> io::Result<()> {
    if !matches!(child.try_wait(), Ok(Some(_))) {
        let _ = kill(child);
        child.wait()?;
    }
    Ok(())
}

fn collect(
    mut output: ChildStdout,
    child: &mut Child,
    deadline: Instant,
    limit: usize,
) -> io::Result<(ExitStatus, Vec<u8>)> {
    let timed_out = || io::Error::new(io::ErrorKind::TimedOut, "Native status timed out");
    let mut bytes = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(timed_out)?;
        if remaining.is_zero() {
            return Err(timed_out());
        }
        // This function is the pipe's only reader. A closed pipe also wakes it to drain EOF.
        if !vapor_os::process::wait_readable(&output, remaining)? {
            continue;
        }
        match output.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) if n <= limit - bytes.len() => bytes.extend_from_slice(&buffer[..n]),
            Ok(_) => return Err(io::Error::other("Native response too large")),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok((status, bytes));
        }
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(timed_out)?;
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_native_status_from_a_pipe_even_on_nonzero_exit() {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            r#"test -p /dev/stdout || exit 2; printf '%s\n' '{"loggedIn":false}'; exit 1"#,
        ]);
        let (status, bytes) = read(command, Duration::from_secs(3), 65536).unwrap();
        assert_eq!(status.code(), Some(1));
        assert_eq!(bytes, b"{\"loggedIn\":false}\n");
    }

    #[test]
    fn deadline_closes_stdout_even_if_a_helper_inherited_it() {
        use std::io::Write;
        use std::os::fd::{AsRawFd, OwnedFd};
        use std::sync::mpsc;

        // The helper keeps a copy of stdout after the client exits. Start the
        // deadline only once we're sure the client can no longer close that copy.
        let (reader, mut writer) = io::pipe().unwrap();
        let mut child = Command::new("/bin/sh")
            .args(["-c", "printf partial"])
            .stdout(writer.try_clone().unwrap())
            .spawn()
            .unwrap();
        assert!(child.wait().unwrap().success());
        let output = ChildStdout::from(OwnedFd::from(reader));
        let (release, returned) = mpsc::channel();
        let helper = std::thread::spawn(move || {
            // Release the pipe even if a regression makes collect wait for EOF.
            returned.recv_timeout(Duration::from_secs(10)).unwrap();
            // Another test can fork with a copy of the reader just before
            // collect drops it. Wait for that copy to close at exec too.
            let mut pipe = libc::pollfd {
                fd: writer.as_raw_fd(),
                events: libc::POLLHUP | libc::POLLERR,
                revents: 0,
            };
            // SAFETY: writer stays open and poll borrows one initialized descriptor.
            assert_eq!(unsafe { libc::poll(&mut pipe, 1, 5000) }, 1);
            writer.write_all(b"after").unwrap_err().kind()
        });
        let deadline = Instant::now() + Duration::from_millis(1);
        let result = collect(output, &mut child, deadline, 1024);
        release.send(()).unwrap();
        assert_eq!(helper.join().unwrap(), io::ErrorKind::BrokenPipe);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn reap_after_error_waits_even_if_kill_errors() {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "IFS= read -r line; exit 0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let stdin = child.stdin.take().unwrap();
        let result = reap_after_error(&mut child, |_| {
            drop(stdin);
            Err(io::ErrorKind::PermissionDenied.into())
        });
        assert!(
            result.is_ok(),
            "wait must run even if kill errors: {result:?}"
        );
        assert!(child.try_wait().unwrap().is_some());
        assert_eq!(vapor_os::process::is_alive(pid), Some(false));
    }
}
