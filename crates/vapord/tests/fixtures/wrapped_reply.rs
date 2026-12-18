// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Run the packaged wrapper, a synthetic Claude process, and its delivery CLI.
//! The driver provisions an isolated profile and a host on default loopback.

use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;
use tokio::time::{Instant, sleep, timeout};

const CLIENT: &str = "FIXTURE_PANEL_CLIENT";
pub(super) const REPLY: &str = "回覆🙂";
pub(super) const NARROW: &str = "Column 48";
pub(super) const TYPED: &str = "Key received";

fn assert_disposable_project() -> PathBuf {
    let profile = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
    let project = std::env::current_dir().unwrap().canonicalize().unwrap();
    assert_eq!(project, profile.join("project").canonicalize().unwrap());
    assert_eq!(
        std::fs::read_to_string(".isolated-terminal-test").unwrap(),
        "wrapper"
    );
    assert!(profile.join(".config/vapor/host-id").is_file());
    assert!(std::env::var_os("VAPOR_AUTH_TOKEN").is_none());
    assert!(std::env::var_os("VAPOR_CLOUD_TOKEN").is_none());
    profile
}

pub(super) fn configure(command: &mut portable_pty::CommandBuilder, cli: &Path) {
    assert_disposable_project();
    assert!(std::env::var_os("VAPOR_SESSION_ID").is_none());
    command.args(["claude", "--no-primer", "--approvals", "off"]);
    command.env("VAPOR_CLAUDE_BIN", std::env::current_exe().unwrap());
    command.env("VAPOR_DISABLE_UPDATES", "1");
    command.env(CLIENT, cli);
}

// spec[verify files.agents.scoped-access]
async fn panel(cli: &Path, wrong_session: bool) -> std::process::Output {
    let mut command = Command::new(cli);
    command
        .kill_on_drop(true)
        .args(["panel", "context"])
        .env_remove("VAPOR_SESSION_TOKEN")
        .env_remove("VAPOR_SESSION_CREDENTIAL")
        .env_remove(CLIENT)
        .stdin(std::process::Stdio::null());
    if wrong_session {
        command.env("VAPOR_SESSION_ID", "other");
    }
    timeout(Duration::from_secs(4), command.output())
        .await
        .expect("delivery CLI timeout")
        .unwrap()
}

fn emit(text: &str) {
    print!("\x1b[32m{text}\x1b[0m\r\n");
    std::io::stdout().flush().unwrap();
}

// spec[verify ui.terminal.parity]
pub(super) async fn provider() -> bool {
    let Some(cli) = std::env::var_os(CLIENT) else {
        return false;
    };
    let home = assert_disposable_project();
    let host = std::fs::read_to_string(home.join(".config/vapor/host-id")).unwrap();
    let session = std::env::var("VAPOR_SESSION_ID").unwrap();
    assert!(!session.is_empty() && session != "other");
    assert!(std::env::var_os("VAPOR_SESSION_LINK_CREDENTIAL").is_some());
    assert!(std::io::stdin().is_terminal() && std::io::stdout().is_terminal());
    #[cfg(windows)]
    {
        vapor_os::console::enter(0).unwrap();
        vapor_os::console::enter(1).unwrap();
        assert_eq!(vapor_os::console::size(1), Some((30, 120)));
    }
    // The child may start before enrollment. Only retry the read.
    let deadline = Instant::now() + Duration::from_secs(10);
    let cli = Path::new(&cli);
    let first = loop {
        let reply = panel(cli, false).await;
        if reply.status.success() {
            break reply;
        }
        assert!(Instant::now() < deadline, "no enrolled panel");
        sleep(Duration::from_millis(125)).await;
    };
    let context: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(context["session_id"], session);
    assert_eq!(context["panel"]["kind"], "session");
    assert_eq!(context["panel"]["host_id"], host.trim());
    let wrong = panel(cli, true).await;
    assert!(!wrong.status.success() && wrong.stdout.is_empty());
    let next = panel(cli, false).await;
    assert!(next.status.success());
    let again: serde_json::Value = serde_json::from_slice(&next.stdout).unwrap();
    assert_eq!(again["panel"], context["panel"]);
    emit(REPLY);
    #[cfg(windows)]
    {
        timeout(Duration::from_secs(5), async {
            while vapor_os::console::size(1) != Some((30, 48)) {
                sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .expect("child did not receive the narrow size");
    }
    #[cfg(unix)]
    {
        // The Mac rehearsal waits for the same resize via the attached PTY.
        timeout(Duration::from_secs(5), async {
            loop {
                let output = Command::new("/bin/stty")
                    .arg("size")
                    .stdin(std::process::Stdio::inherit())
                    .kill_on_drop(true)
                    .output()
                    .await
                    .unwrap();
                if output.status.success() && output.stdout.starts_with(b"30 48") {
                    break;
                }
                sleep(Duration::from_millis(60)).await;
            }
        })
        .await
        .expect("child did not receive the narrow size");
    }
    emit(NARROW);
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut key = [0];
        if std::io::stdin().read_exact(&mut key).is_ok() {
            let _ = send.send(key);
        }
    });
    assert_eq!(receive.recv_timeout(Duration::from_secs(4)).unwrap(), *b"k");
    emit(TYPED);
    #[cfg(windows)]
    {
        vapor_os::console::restore(0);
        vapor_os::console::restore(1);
    }
    true
}
