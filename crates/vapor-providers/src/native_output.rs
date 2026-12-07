//! Capture a bounded native CLI response without logging its contents.
use std::{
    io::{self, Read},
    os::fd::AsRawFd,
    process::{Child, ChildStdout, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

pub(crate) fn read(
    command: Command,
    timeout: Duration,
    limit: usize,
) -> io::Result<(ExitStatus, Vec<u8>)> {
    read_and_reap(command, timeout, limit, None)
}

/// A passive authority owns the app-server and its journal. Closing its stdin
/// asks it to cancel and collect its child before the final process watchdog.
pub(crate) fn read_observer(
    command: Command,
    timeout: Duration,
    limit: usize,
    cleanup: Duration,
) -> io::Result<(ExitStatus, Vec<u8>)> {
    read_and_reap(command, timeout, limit, Some(cleanup))
}

fn read_and_reap(
    mut command: Command,
    timeout: Duration,
    limit: usize,
    cleanup: Option<Duration>,
) -> io::Result<(ExitStatus, Vec<u8>)> {
    let deadline = Instant::now() + timeout;
    let mut child = command
        .stdin(if cleanup.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let output = child.stdout.take().expect("requested piped stdout");
    let result = collect(output, &mut child, deadline, limit);
    if result.is_err() && child.try_wait()?.is_none() {
        if let Some(grace) = cleanup {
            drop(child.stdin.take());
            let deadline = Instant::now() + grace;
            while child.try_wait()?.is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        if child.try_wait()?.is_none() {
            child.kill()?;
            child.wait()?;
        }
    }
    result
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
    let mut fd = libc::pollfd {
        fd: output.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(timed_out)?;
        if remaining.is_zero() {
            return Err(timed_out());
        }
        let wait_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
        // SAFETY: poll borrows this one initialized descriptor for the call.
        // This function is the pipe's only reader. POLLHUP also wakes it to drain EOF.
        let ready = unsafe { libc::poll(&mut fd, 1, wait_ms) };
        if ready == 0 {
            continue;
        }
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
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
    use std::fs;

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
    fn observer_can_finalize_after_the_read_deadline() {
        let directory =
            std::env::temp_dir().join(format!("vapor-observer-{:x}", rand::random::<u128>()));
        fs::create_dir(&directory).unwrap();
        let mut command = Command::new("/bin/sh");
        command
            .current_dir(&directory)
            .args(["-c", "read -r control; echo collected > result"]);
        let error = read_observer(
            command,
            Duration::from_millis(100),
            1024,
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(
            fs::read_to_string(directory.join("result")).unwrap(),
            "collected\n"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn deadline_closes_stdout_even_if_a_helper_inherited_it() {
        let directory =
            std::env::temp_dir().join(format!("vapor-inherited-{:x}", rand::random::<u128>()));
        fs::create_dir(&directory).unwrap();
        // Keep stdout open until read returns, then record whether the receiver closed it.
        let mut command = Command::new("/bin/sh");
        command.current_dir(&directory).args([
            "-c",
            r#"
            trap '' PIPE
            (while [ ! -f release ]; do sleep 0.01; done
             if echo x | /bin/cat; then echo open > result; else echo closed > result; fi) &
        "#,
        ]);
        let result = read(command, Duration::from_millis(150), 1024);
        fs::write(directory.join("release"), []).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let marker = loop {
            if let Ok(value) = fs::read_to_string(directory.join("result"))
                && !value.is_empty()
            {
                break value;
            }
            assert!(Instant::now() < deadline, "fixture did not exit");
            std::thread::sleep(Duration::from_millis(5));
        };
        fs::remove_dir_all(directory).unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(marker.trim(), "closed");
    }
}
