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
