// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The desktop owns the write end of a pipe. Its only messages are '1' (reduce)
//! and '0' (allow). They never reach the PTY, even while an editor has it.

#[cfg(unix)]
use std::fs::File;
use std::process::Command;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

const INITIAL: &str = "VAPOR_DESKTOP_REDUCE_MOTION";
#[cfg(unix)]
const PIPE: &str = "VAPOR_DESKTOP_MOTION_PIPE";
// Reserved by VaporApp and desktop.py in their --here child only. The environment
// identifies the pipe, never a descriptor number or path to read.
#[cfg(unix)]
const READER: i32 = 63;

struct Desktop {
    reduced: AtomicBool,
    #[cfg(unix)]
    pipe: Option<File>,
}

static DESKTOP: LazyLock<Desktop> = LazyLock::new(|| Desktop {
    reduced: AtomicBool::new(std::env::var(INITIAL).as_deref() == Ok("1")),
    #[cfg(unix)]
    pipe: std::env::var(PIPE).ok().and_then(|id| inherited(&id)),
});

/// The desktop's preference. The person's VAPOR_REDUCE_MOTION overrides it separately.
pub fn desktop_reduces_motion() -> bool {
    DESKTOP.reduced.load(Relaxed)
}

#[cfg(unix)]
fn inherited(id: &str) -> Option<File> {
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    // SAFETY: F_GETFD inspects the descriptor, F_DUPFD_CLOEXEC returns a new one.
    let fd = unsafe {
        if libc::fcntl(READER, libc::F_GETFD) != 0 {
            return None;
        }
        libc::fcntl(READER, libc::F_DUPFD_CLOEXEC, 0)
    };
    if fd < 0 {
        return None;
    }
    // SAFETY: only the fresh duplicate changes ownership. A stale environment
    // must never close somebody else's descriptor.
    let pipe = unsafe { File::from_raw_fd(fd) };
    let meta = pipe.metadata().ok()?;
    let flags = rustix::fs::fcntl_getfl(&pipe).ok()?;
    use rustix::fs::OFlags;
    if !meta.file_type().is_fifo()
        || id != format!("{}:{}", meta.dev(), meta.ino())
        || (flags & (OFlags::ACCMODE | OFlags::NONBLOCK)) != OFlags::NONBLOCK
    {
        return None;
    }
    // SAFETY: keep the matching inherited reader private to this process.
    (unsafe { libc::fcntl(READER, libc::F_SETFD, libc::FD_CLOEXEC) } == 0).then_some(pipe)
}

/// Only a replacement screen inherits the pipe, with the last value it read.
pub fn pass_desktop_motion(command: &mut Command) {
    #[cfg(unix)]
    if DESKTOP.pipe.is_some() {
        use std::os::unix::process::CommandExt;
        command.env(INITIAL, if desktop_reduces_motion() { "1" } else { "0" });
        // SAFETY: the original reader lives for this process. Before exec
        // change only its descriptor flags, using an async-signal-safe call.
        unsafe {
            command.pre_exec(|| {
                libc::fcntl(READER, libc::F_SETFD, 0);
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    let _ = command;
}

#[cfg(unix)]
pub(super) fn reader() -> Option<&'static File> {
    DESKTOP.pipe.as_ref()
}

#[cfg(unix)]
pub(super) fn update(pipe: &mut Option<&File>) -> Option<bool> {
    use std::io::{ErrorKind, Read};

    let mut bytes = [0; 256];
    match pipe.as_mut()?.read(&mut bytes) {
        Ok(n) if n > 0 && bytes[..n].iter().all(|b| matches!(b, b'0' | b'1')) => {
            // An editor may have kept the terminal for several changes.
            let reduced = bytes[n - 1] == b'1';
            (DESKTOP.reduced.swap(reduced, Relaxed) != reduced).then_some(reduced)
        }
        Err(e) if matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock) => None,
        _ => {
            // Hangup, bad data, or an error. Stop polling the pipe and keep the PTY.
            *pipe = None;
            None
        }
    }
}

#[cfg(all(test, unix, feature = "pty-handover"))]
#[test]
// [screen.fast] [screen.restart] Preferences never become input or reach the editor.
fn motion_follows_the_desktop_across_a_screen_restart() {
    use super::{Heard, Terminal};
    use portable_pty::{PtySize, native_pty_system};
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::os::unix::process::CommandExt;

    // A child whose filter matched no tests also exits successfully.
    const COMPLETED: i32 = 42;
    const STAGE: &str = "VAPOR_TEST_DESKTOP_MOTION";
    let child = |stage: &str| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", std::thread::current().name().unwrap()]);
        command.env(STAGE, stage);
        command
    };
    let run = |mut command: Command| {
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(COMPLETED), "{output:?}");
    };
    match std::env::var(STAGE).as_deref() {
        Ok("editor") => {
            assert!(reader().is_none(), "the editor inherited the pipe");
            std::process::exit(COMPLETED);
        }
        Ok("replacement") => {
            assert!(reader().is_some());
            assert!(!desktop_reduces_motion(), "replayed the launch value");
            std::process::exit(COMPLETED);
        }
        Ok("screen") => {}
        _ => {
            // Duplicate only in a fresh child, even when another test owns fd 63.
            let pipe = File::from(crate::command_output::filled_pipe(b"10").unwrap());
            rustix::fs::fcntl_setfl(&pipe, rustix::fs::OFlags::NONBLOCK).unwrap();
            let meta = pipe.metadata().unwrap();
            let mut launch = child("screen");
            launch
                .env(INITIAL, "1")
                .env(PIPE, format!("{}:{}", meta.dev(), meta.ino()));
            // SAFETY: the child only maps the owned file and clears close-on-exec.
            unsafe {
                launch.pre_exec(move || {
                    if libc::dup2(pipe.as_raw_fd(), READER) < 0
                        || libc::fcntl(READER, libc::F_SETFD, 0) < 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            run(launch);
            return;
        }
    }

    // A stale identifier cannot close or consume the matching pipe.
    assert!(inherited("0:0").is_none());
    assert!(desktop_reduces_motion());
    assert!(reader().is_some());
    let pair = native_pty_system().openpty(PtySize::default()).unwrap();
    let tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(pair.master.tty_name().unwrap())
        .unwrap();
    let terminal = Terminal::on(tty).unwrap();
    terminal.raw().unwrap();
    let (mut ear, _stop) = terminal.listen().unwrap();
    let mut buffer = [0; 8];
    let mut keys = pair.master.take_writer().unwrap();
    keys.write_all(b"x").unwrap();
    assert_eq!(ear.wait(&mut buffer), Heard::ReduceMotion(false));
    assert_eq!(ear.wait(&mut buffer), Heard::Bytes(1));
    assert_eq!(buffer[0], b'x');
    for bytes in [&b""[..], b"bad"] {
        let pipe = File::from(crate::command_output::filled_pipe(bytes).unwrap());
        let mut input = Some(&pipe);
        assert_eq!(update(&mut input), None);
        assert!(input.is_none(), "the next poll would wake again");
    }
    run(child("editor"));
    let mut replacement = child("replacement");
    pass_desktop_motion(&mut replacement);
    run(replacement);
    std::process::exit(COMPLETED);
}
