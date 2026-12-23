// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Only Linux adopts orphans, and it does so for the whole process, so this has its own.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use vapor_os::{peer, process};

/// Waits until a child of this process has ended, and leaves it. False when it's no child.
fn ended(pid: u32) -> bool {
    // SAFETY: siginfo_t is plain data, which waitid fills for this one child.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT) == 0
    }
}

#[test]
fn a_program_left_behind_stays_with_the_wrapper_and_is_cleared_when_it_ends() {
    process::adopt_orphans();
    // One program stays in its client's terminal session, and one leads its own.
    let script = "(sleep 1000 >&- & echo $!; setsid sleep 1000 >&- & echo $!); echo; exec cat";
    let mut client: Child = Command::new("setsid")
        .args(["sh", "-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(client.stdout.take().unwrap()).lines();
    let mut line = || lines.next().unwrap().unwrap();
    let left: [u32; 2] = [line().parse().unwrap(), line().parse().unwrap()];
    line();
    let mut helper = Command::new("true").spawn().unwrap();
    let me = std::process::id();
    for pid in left {
        assert_eq!(peer::parent_pid(pid), Some(me));
        assert_eq!(peer::belongs_to(pid, &[me]), Some(true));
    }

    process::clear_orphans(&[client.id()]);
    for pid in left {
        assert_eq!(peer::parent_pid(pid), Some(me), "it still runs");
        // SAFETY: this signals a program that this test started.
        unsafe { libc::kill(pid.cast_signed(), libc::SIGKILL) };
        assert!(ended(pid));
    }
    client.kill().unwrap();
    assert!(ended(client.id()) && ended(helper.id()));
    process::clear_orphans(&[client.id()]);
    for pid in left {
        assert!(!ended(pid), "it is cleared");
    }
    client.wait().unwrap();
    assert!(helper.wait().unwrap().success());
}
