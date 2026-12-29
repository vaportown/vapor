// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! With Keep awake on, a Mac that nobody touched for an hour could fall asleep in the seconds
//! between two daemons. One that a service manager starts again leaves a request for that time.
#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// What a person who turned Keep awake on has in `settings.json`.
const ON: &str = r#"{"wake":"awake"}"#;

struct Daemon {
    process: Child,
    home: PathBuf,
    _folder: tempfile::TempDir,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Daemon {
    /// `around` is the program that starts it, with its arguments.
    fn start(saved: &str, manager: Option<&str>, around: &[&str]) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let home = folder.path().canonicalize().unwrap();
        let settings = home.join(vapor_proto::settings::Saved::FILE);
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(settings, saved).unwrap();
        let command = [around, &[env!("CARGO_BIN_EXE_vapord")]].concat();
        let process = Command::new(command[0])
            .args(&command[1..])
            .args(["--listen", "127.0.0.1:0", "--probe-interval-secs", "0"])
            .arg("--state")
            .arg(home.join("data/pool.json"))
            .current_dir(&home)
            .env_clear()
            .envs(manager.map(|name| ("VAPOR_SUPERVISOR", name)))
            .env("HOME", &home)
            .env("PATH", &home)
            .env("DO_NOT_TRACK", "1")
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(home.join("log")).unwrap())
            .spawn()
            .unwrap();
        Self {
            process,
            home,
            _folder: folder,
        }
    }

    fn until(&self, what: &str, ready: impl Fn() -> bool) {
        // The daemon looks again after 20 seconds.
        let done = (0..1_500).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            ready()
        });
        assert!(done, "{what}: {}", self.log());
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.home.join("log")).unwrap()
    }

    fn asks(&self) {
        let pid = self.process.id().to_string();
        let request = format!("/usr/bin/caffeinate -i -w {pid}");
        self.until("the daemon reads the saved choice", || {
            !output("/usr/bin/pgrep", &["-P", &pid, "-f", "-x", &request]).is_empty()
        });
    }

    /// Returns its exit status, and the request that it left.
    fn stop(mut self) -> (Option<i32>, Option<String>) {
        self.until("the daemon starts", || self.log().contains("listening on"));
        output("/bin/kill", &[&self.process.id().to_string()]);
        let status = self.process.wait().unwrap();
        (status.code(), left(&self.home))
    }
}

fn output(program: &str, args: &[&str]) -> String {
    let done = Command::new(program).args(args).output().unwrap();
    String::from_utf8(done.stdout).unwrap()
}

/// The request for the next daemon of this home. Other daemons on this Mac leave theirs, and
/// the working folder tells them apart.
fn left(home: &Path) -> Option<String> {
    let request = "/usr/bin/caffeinate .*-t 60";
    let all = output("/usr/bin/pgrep", &["-P", "1", "-f", "-x", request]);
    let ours = |pid: &&str| {
        let folder = output("/usr/sbin/lsof", &["-a", "-d", "cwd", "-Fn", "-p", pid]);
        let is_home = |line: &str| line.strip_prefix('n') == home.to_str();
        folder.lines().any(is_home)
    };
    all.lines().find(ours).map(str::to_owned)
}

// [screen.foot]
#[test]
fn a_daemon_that_starts_again_keeps_the_mac_awake_until_then() {
    // It looks at launchd's own process, which a test can't be. This name needs only the word.
    let daemon = Daemon::start(ON, Some("systemd"), &[]);
    daemon.asks();
    let (status, request) = daemon.stop();
    assert_eq!(status, Some(75), "the manager starts it again");
    output("/bin/kill", &[&request.expect("the Mac could fall asleep")]);
}

#[test]
fn a_mac_may_sleep_after_a_stop_and_with_the_switch_off() {
    let stopped = Daemon::start(ON, None, &[]);
    stopped.asks();
    assert_eq!(stopped.stop(), (Some(0), None));
    let off = Daemon::start("{}", Some("systemd"), &[]);
    assert_eq!(off.stop(), (Some(75), None));
}

// [screen.foot] `caffeinate` starts, and ends at once.
#[test]
fn a_mac_that_refuses_is_noticed() {
    let refuses = "(version 1)(allow default)
        (deny mach-lookup (global-name \"com.apple.PowerManagement.control\"))";
    let daemon = Daemon::start(ON, None, &["/usr/bin/sandbox-exec", "-p", refuses]);
    daemon.until("nobody noticed", || {
        daemon.log().contains("the system refused Keep awake")
    });
}
