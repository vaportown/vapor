// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keep terminal adoption in its own process. Between openpty and setting
//! close-on-exec, a child spawned by a writer test can inherit the terminal.

#![cfg(feature = "pty-handover")]

use vapor_os::pty_handover::{adopt, master_fd};

#[test]
fn adopted_terminal_reads_writes_and_waits_like_a_spawned_one() {
    use std::io::{Read, Write};
    if !cfg!(unix) {
        return;
    }
    let pair = portable_pty::native_pty_system()
        .openpty(portable_pty::PtySize::default())
        .unwrap();
    let mut cmd = portable_pty::CommandBuilder::new("sh");
    // Fail after five seconds without a byte, including a lost newline.
    cmd.args([
        "-c",
        "stty raw -echo min 0 time 50 && IFS= read -r line || exit 5; \
         printf 'got:%s' \"$line\"; exit 7",
    ]);
    let child = pair.slave.spawn_command(cmd).unwrap();
    drop(pair.slave);
    let fd = master_fd(pair.master.as_ref()).unwrap();
    let pid = child.process_id().unwrap();
    // Keep the original handles from closing the terminal or reaping the child.
    std::mem::forget(pair.master);
    std::mem::forget(child);
    let (master, mut child) = adopt(fd, pid).unwrap();
    assert_eq!(master_fd(master.as_ref()), Some(fd));
    let mut writer = master.take_writer().unwrap();
    assert!(master.take_writer().is_err());
    // A line feed ends the shell read both before and after stty switches
    // to raw mode. A carriage return works only before the switch.
    writer.write_all(b"ping\n").unwrap();
    let mut reader = master.try_clone_reader().unwrap();
    let mut seen = Vec::new();
    let mut buf = [0u8; 64];
    while !String::from_utf8_lossy(&seen).contains("got:ping") {
        let n = reader.read(&mut buf).unwrap();
        assert!(n > 0, "{}", String::from_utf8_lossy(&seen));
        seen.extend_from_slice(&buf[..n]);
    }
    assert_eq!(child.wait().unwrap().exit_code(), 7);
}
