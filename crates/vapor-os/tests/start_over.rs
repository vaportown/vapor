// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A daemon that starts the next release in its own place. This changes a whole process, so the
//! test starts itself: once as the old daemon, which then becomes the new one.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::os::fd::AsRawFd;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use vapor_os::{process, update};

const PART: &str = "VAPOR_OS_TEST_START_OVER";
const NAME: &str = "the_next_daemon_gets_the_process_and_nothing_else";

fn this_test(part: &str) -> Command {
    let mut test = Command::new(std::env::current_exe().unwrap());
    test.args(["--exact", NAME, "--nocapture"]).env(PART, part);
    test
}

/// The signal that ended this child. None while it runs.
fn ended_by(pid: i32, wait: bool) -> Option<i32> {
    let (mut status, flags) = (0, if wait { 0 } else { libc::WNOHANG });
    // SAFETY: this waits for one child of this process.
    let found = unsafe { libc::waitpid(pid, &mut status, flags) };
    assert!(found == pid || found == 0, "{pid} is no child");
    (found == pid).then(|| libc::WTERMSIG(status))
}

/// The old daemon has a helper in its process group, one in a group of its own, and a file
/// without the mark that closes it when another program starts.
fn old(end_group: bool) -> ! {
    let sleep = || {
        let mut sleep = Command::new("sleep");
        sleep.arg("20").stdout(Stdio::null());
        sleep
    };
    let near = sleep().spawn().unwrap().id();
    let far = process::own_group(&mut sleep()).spawn().unwrap().id();
    let file = std::fs::File::open("/dev/null").unwrap();
    // SAFETY: this makes one more descriptor for the file.
    let unmarked = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 200) };
    assert!(unmarked >= 200);
    let me = std::process::id();
    let mut next = this_test(&format!("new {me} {near} {far} {unmarked} {end_group}"));
    panic!("{}", update::start_over(&mut next, end_group));
}

fn new(before: i32, near: i32, far: i32, unmarked: i32, end_group: bool) {
    assert_eq!(std::process::id().cast_signed(), before);
    // SAFETY: these calls only read a flag, and set the default that is there already.
    let (flags, term) = unsafe {
        let flags = libc::fcntl(unmarked, libc::F_GETFD);
        (flags, libc::signal(libc::SIGTERM, libc::SIG_DFL))
    };
    assert_eq!(flags, -1, "a file of the old daemon is still open");
    assert_eq!(term, libc::SIG_DFL, "the next daemon would ignore a stop");
    // Somebody can ask for a restart before this daemon takes that signal. The default ends it.
    // SAFETY: this signals only this thread.
    assert_eq!(unsafe { libc::raise(libc::SIGUSR2) }, 0);

    let term = end_group.then_some(libc::SIGTERM);
    assert_eq!(ended_by(near, end_group), term, "the helper in the group");
    assert_eq!(ended_by(far, false), None, "the helper in its own group");
    // What the old daemon left is cleared away when it ends.
    process::clear_inherited();
    // Another program can have the number of the one that has ended.
    let running = if end_group { &[far][..] } else { &[near, far] };
    for helper in running {
        // SAFETY: this signals a program that this test started. It ran a moment ago, and sleeps.
        unsafe { libc::kill(*helper, libc::SIGKILL) };
    }
    let end = Instant::now() + Duration::from_secs(10);
    while !process::direct_children().is_empty() {
        assert!(Instant::now() < end, "an ended helper stays");
        std::thread::sleep(Duration::from_millis(1));
    }
    println!("the next daemon runs as {before}");
}

#[test]
fn the_next_daemon_gets_the_process_and_nothing_else() {
    if let Ok(part) = std::env::var(PART) {
        let words: Vec<&str> = part.split(' ').collect();
        let number = |n: usize| words[n].parse().unwrap();
        return match words[0] {
            "old" => old(words[1] == "true"),
            _ => new(
                number(1),
                number(2),
                number(3),
                number(4),
                words[5] == "true",
            ),
        };
    }
    for end_group in [true, false] {
        let mut daemon = this_test(&format!("old {end_group}"));
        let daemon = process::own_group(&mut daemon);
        let daemon = daemon.stdout(Stdio::piped()).stderr(Stdio::piped());
        let daemon = daemon.spawn().unwrap();
        let says = format!("the next daemon runs as {}", daemon.id());
        let done = daemon.wait_with_output().unwrap();
        let said = String::from_utf8_lossy(&done.stdout);
        let wrong = String::from_utf8_lossy(&done.stderr);
        assert!(
            done.status.success() && said.contains(&says),
            "{said}{wrong}"
        );
    }
}
