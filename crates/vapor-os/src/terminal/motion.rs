// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The desktop owns the write end of a pipe. Its only messages are '1' (reduce)
//! and '0' (allow). They never reach the PTY, even while an editor has it.
//!
//! The Linux window reads a second pipe for what somebody copies, because its terminal ignores
//! OSC 52. Each text ends with a NUL.

#[cfg(unix)]
use rustix::fs::OFlags;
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
#[cfg(unix)]
const COPIES: &str = "VAPOR_DESKTOP_COPY_PIPE";
// Reserved by desktop.py in the same way.
#[cfg(unix)]
const WRITER: i32 = 62;

// Inherited only by a desktop Home. Both ends are blocking and used on
// separate threads. A PTY editor must inherit neither descriptor.
#[cfg(unix)]
const INTENTS: &str = "VAPOR_DESKTOP_INTENTS";
#[cfg(unix)]
const VIEWS: &str = "VAPOR_DESKTOP_VIEWS";
#[cfg(unix)]
const INPUT: i32 = 60;
#[cfg(unix)]
const OUTPUT: i32 = 61;

struct Desktop {
    reduced: AtomicBool,
    #[cfg(unix)]
    pipe: Option<File>,
    #[cfg(unix)]
    copies: Option<File>,
    #[cfg(unix)]
    intents: Option<File>,
    #[cfg(unix)]
    views: Option<File>,
}

static DESKTOP: LazyLock<Desktop> = LazyLock::new(|| Desktop {
    reduced: AtomicBool::new(std::env::var(INITIAL).as_deref() == Ok("1")),
    #[cfg(unix)]
    intents: std::env::var(INTENTS)
        .ok()
        .and_then(|id| inherited(INPUT, &id, OFlags::RDONLY)),
    #[cfg(unix)]
    views: std::env::var(VIEWS)
        .ok()
        .and_then(|id| inherited(OUTPUT, &id, OFlags::WRONLY)),
    #[cfg(unix)]
    pipe: std::env::var(PIPE)
        .ok()
        .and_then(|id| inherited(READER, &id, OFlags::NONBLOCK)),
    #[cfg(unix)]
    copies: std::env::var(COPIES)
        .ok()
        .and_then(|id| inherited(WRITER, &id, OFlags::WRONLY | OFlags::NONBLOCK)),
});

/// The desktop's preference. The person's VAPOR_REDUCE_MOTION overrides it separately.
pub fn desktop_reduces_motion() -> bool {
    DESKTOP.reduced.load(Relaxed)
}

/// The pipe at this descriptor, if it is the one that the desktop named and has this mode.
#[cfg(unix)]
fn inherited(at: i32, id: &str, mode: OFlags) -> Option<File> {
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    // SAFETY: F_GETFD inspects the descriptor, F_DUPFD_CLOEXEC returns a new one.
    let fd = unsafe {
        if libc::fcntl(at, libc::F_GETFD) != 0 {
            return None;
        }
        libc::fcntl(at, libc::F_DUPFD_CLOEXEC, 0)
    };
    if fd < 0 {
        return None;
    }
    // SAFETY: only the fresh duplicate changes ownership. A stale environment
    // must never close somebody else's descriptor.
    let pipe = unsafe { File::from_raw_fd(fd) };
    let meta = pipe.metadata().ok()?;
    let flags = rustix::fs::fcntl_getfl(&pipe).ok()?;
    if !meta.file_type().is_fifo()
        || id != format!("{}:{}", meta.dev(), meta.ino())
        || (flags & (OFlags::ACCMODE | OFlags::NONBLOCK)) != mode
    {
        return None;
    }
    // SAFETY: keep the matching inherited pipe private to this process.
    (unsafe { libc::fcntl(at, libc::F_SETFD, libc::FD_CLOEXEC) } == 0).then_some(pipe)
}

/// The desktop is present only if both directions belong to this Home instance.
#[cfg(unix)]
pub fn desktop_channel() -> Option<(File, File)> {
    Some((
        DESKTOP.intents.as_ref()?.try_clone().ok()?,
        DESKTOP.views.as_ref()?.try_clone().ok()?,
    ))
}

/// Only a replacement screen inherits the pipes, with the last value it read.
pub fn pass_desktop_pipes(command: &mut Command) {
    #[cfg(unix)]
    for (pipe, at) in [
        (&DESKTOP.pipe, READER),
        (&DESKTOP.copies, WRITER),
        (&DESKTOP.intents, INPUT),
        (&DESKTOP.views, OUTPUT),
    ] {
        use std::os::unix::process::CommandExt;
        if pipe.is_none() {
            continue;
        }
        command.env(INITIAL, if desktop_reduces_motion() { "1" } else { "0" });
        // SAFETY: the original descriptor lives for this process. Before exec
        // change only its flags, using an async-signal-safe call.
        unsafe {
            command.pre_exec(move || {
                libc::fcntl(at, libc::F_SETFD, 0);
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
pub(super) fn copies() -> Option<&'static File> {
    DESKTOP.copies.as_ref()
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
// [screen.fast] [screen.restart] [screen.select] Preferences never become input, and the editor
// gets neither pipe.
fn the_desktop_keeps_its_pipes_across_a_screen_restart() {
    use super::{Heard, Terminal};
    use portable_pty::{PtySize, native_pty_system};
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, OwnedFd};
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
    let on_a_terminal = || {
        let pair = native_pty_system().openpty(PtySize::default()).unwrap();
        let tty = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open(pair.master.tty_name().unwrap())
            .unwrap();
        (pair, Terminal::on(tty).unwrap())
    };
    match std::env::var(STAGE).as_deref() {
        Ok("editor") => {
            let (_pair, terminal) = on_a_terminal();
            assert!(reader().is_none(), "the editor inherited the pipe");
            assert!(!terminal.copy_to_desktop("editor").unwrap());
            // It has neither one under another number.
            assert!(desktop_channel().is_none());
            let pipes = [PIPE, COPIES, INTENTS, VIEWS].map(|name| std::env::var(name).unwrap());
            for fd in 0..256 {
                // SAFETY: fstat only fills in the zeroed value, and fails for a closed one.
                let (found, stat) = unsafe {
                    let mut stat: libc::stat = std::mem::zeroed();
                    (libc::fstat(fd, &mut stat) == 0, stat)
                };
                let id = format!("{}:{}", stat.st_dev, stat.st_ino);
                assert!(!found || !pipes.contains(&id), "{fd} is {id}");
            }
            std::process::exit(COMPLETED);
        }
        Ok("replacement") => {
            assert!(reader().is_some());
            assert!(!desktop_reduces_motion(), "replayed the launch value");
            let (_pair, terminal) = on_a_terminal();
            assert!(terminal.copy_to_desktop("the last\0 one").unwrap());
            let (mut input, mut views) = desktop_channel().unwrap();
            let mut bytes = [0; 5];
            input.read_exact(&mut bytes).unwrap();
            assert_eq!(&bytes, b"hello");
            views.write_all(b"ready").unwrap();
            std::process::exit(COMPLETED);
        }
        Ok("screen") => {}
        _ => {
            // Duplicate only in a fresh child, even when another test owns fd 63.
            let pipe = File::from(crate::command_output::filled_pipe(b"10").unwrap());
            rustix::fs::fcntl_setfl(&pipe, OFlags::NONBLOCK).unwrap();
            let (mut copied, copies) = std::io::pipe().unwrap();
            rustix::fs::fcntl_setfl(&copies, OFlags::NONBLOCK).unwrap();
            // Neither may sit where the child puts the other one.
            let high = |fd| File::from(rustix::io::fcntl_dupfd_cloexec(fd, 64).unwrap());
            let (pipe, copies) = (high(OwnedFd::from(pipe)), high(copies.into()));
            let intents = high(crate::command_output::filled_pipe(b"hello").unwrap());
            let (mut shown, views) = std::io::pipe().unwrap();
            let views = high(views.into());
            let mut launch = child("screen");
            launch.env(INITIAL, "1");
            for (pipe, name, at) in [
                (pipe, PIPE, READER),
                (copies, COPIES, WRITER),
                (intents, INTENTS, INPUT),
                (views, VIEWS, OUTPUT),
            ] {
                let meta = pipe.metadata().unwrap();
                launch.env(name, format!("{}:{}", meta.dev(), meta.ino()));
                // SAFETY: the child only maps the owned file and clears close-on-exec.
                unsafe {
                    launch.pre_exec(move || {
                        if libc::dup2(pipe.as_raw_fd(), at) < 0
                            || libc::fcntl(at, libc::F_SETFD, 0) < 0
                        {
                            return Err(std::io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }
            }
            run(launch);
            let mut presented = Vec::new();
            shown.read_to_end(&mut presented).unwrap();
            assert_eq!(presented, b"ready");
            let mut texts = String::new();
            copied.read_to_string(&mut texts).unwrap();
            let (whole, cut) = texts.rsplit_once('\0').unwrap();
            assert_eq!(whole, "Zwölf\nzwei\0the last one");
            assert!(!cut.is_empty() && cut.len() < 100_000);
            return;
        }
    }

    // A stale identifier cannot close or consume the matching pipe.
    assert!(inherited(READER, "0:0", OFlags::NONBLOCK).is_none());
    let mode = OFlags::WRONLY | OFlags::NONBLOCK;
    assert!(inherited(WRITER, "0:0", mode).is_none());
    assert!(desktop_reduces_motion());
    assert!(desktop_channel().is_some());
    assert!(reader().is_some());
    let (pair, terminal) = on_a_terminal();
    terminal.raw().unwrap();
    assert!(terminal.copy_to_desktop("Zwölf\nzwei").unwrap());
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
    pass_desktop_pipes(&mut replacement);
    run(replacement);
    // The window hangs and takes nothing more. A signal still ends the screen.
    // SAFETY: the alarm only ends this child, in case the copy never does.
    unsafe { libc::alarm(20) };
    let signal = std::thread::spawn(|| {
        let at_once = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let has_room = || {
            let mut pipe = [PollFd::new(copies().unwrap(), PollFlags::OUT)];
            poll(&mut pipe, Some(&at_once)).unwrap() > 0
        };
        while has_room() {
            std::thread::yield_now();
        }
        signal_hook::low_level::raise(libc::SIGTERM).unwrap();
    });
    assert!(terminal.copy_to_desktop(&"x".repeat(100_000)).is_err());
    signal.join().unwrap();
    std::process::exit(COMPLETED);
}
