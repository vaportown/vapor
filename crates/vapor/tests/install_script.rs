// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The last words of `scripts/install.sh`, which somebody new reads before anything else, and
//! the service that an earlier copy of Vapor leaves behind.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;
use vapor::daemon::{LaunchAgentConfig, RelayMode, default_plist_path, render_launch_agent_plist};
use vapor::systemd::{UnitConfig, render_unit};
use vapor_test_support::write_executable;

/// A home folder where the script has installed Vapor, and where another copy is too.
struct Computer {
    home: TempDir,
}

impl Computer {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        for (folder, name) in [(".local/bin", "this one"), ("other", "another one")] {
            let folder = home.path().join(folder);
            fs::create_dir_all(&folder).unwrap();
            let program = folder.join("vapor");
            write_executable(&program, format!("#!/bin/sh\necho {name}\n"), 0o755);
            fs::hard_link(program, folder.join("vapord")).unwrap();
        }
        Self { home }
    }

    fn installed(&self) -> PathBuf {
        self.home.path().join(".local/bin")
    }

    fn other(&self) -> PathBuf {
        self.home.path().join("other")
    }

    /// What a shell says to this when it looks for programs in these folders.
    fn shell(&self, folders: &[PathBuf], run: &str) -> String {
        let system = ["/usr/bin".into(), "/bin".into()];
        let path = std::env::join_paths(folders.iter().chain(&system)).unwrap();
        let out = Command::new("/bin/sh")
            .args(["-c", run])
            .env_clear()
            .env("HOME", self.home.path())
            .env("PATH", path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{run}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    /// What one function of the script says after it installed 0.8.0, while a daemon of this
    /// version runs.
    fn script(&self, folders: &[PathBuf], system: &str, daemon: &str, function: &str) -> String {
        let script = include_str!("../../../scripts/install.sh");
        let functions = script.strip_suffix("main \"$@\"\n").unwrap();
        let run = format!(
            "{functions}
             uname() {{ echo {system}; }}
             curl() {{ echo '{{\"version\":\"{daemon}\"}}'; }}
             version=v0.8.0
             {function}"
        );
        self.shell(folders, &run)
    }

    /// Installs the service with this program as `vapor daemon install` does.
    fn service(&self, system: &str, vapord_bin: &Path) {
        let home = self.home.path();
        let (vapord_bin, state_path) = (vapord_bin.to_owned(), home.join("pool.json"));
        let (listen, relay) = ("127.0.0.1:7845".to_owned(), RelayMode::Off);
        let path_env = "/usr/bin".to_owned();
        let (file, text) = if system == "Darwin" {
            let text = render_launch_agent_plist(&LaunchAgentConfig {
                label: "town.vapor.vapord".into(),
                vapord_bin,
                listen,
                state_path,
                log_path: home.join("log"),
                path_env,
                relay,
            });
            (default_plist_path(home), text)
        } else {
            let text = render_unit(&UnitConfig {
                vapord_bin,
                listen,
                state_path,
                path_env,
                relay,
            });
            (home.join(".config/systemd/user/vapord.service"), text)
        };
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
}

#[test]
fn the_last_line_starts_this_copy_in_the_shell_that_ran_the_script() {
    let computer = Computer::new();
    let (ours, other) = (computer.installed(), computer.other());
    for (folders, found) in [
        (vec![ours.clone(), other.clone()], true),
        (vec![], false),
        (vec![other, ours], false),
    ] {
        let says = |function| computer.script(&folders, "Linux", "", function);
        let said = says("next_step");
        let last = said.lines().last().unwrap();
        assert_eq!(computer.shell(&folders, last), "this one\n", "{said}");
        // What it says to add to the profile makes `vapor` this copy in every new terminal.
        let line = said.lines().find(|line| line.starts_with("  export "));
        assert_eq!(line.is_none(), found, "{said}");
        if let Some(line) = line {
            let new = computer.shell(&folders, &format!("{line}\nvapor"));
            assert_eq!(new, "this one\n", "{said}");
        }
        // The person asked it to open Vapor, so that isn't theirs to do.
        assert_eq!(
            says("next_step --open"),
            said.split("\nNext").next().unwrap()
        );
    }
}

#[test]
fn an_update_says_what_becomes_of_the_daemon() {
    for system in ["Darwin", "Linux"] {
        let computer = Computer::new();
        let ours = computer.installed().join("vapord");
        let says = |daemon| computer.script(&[], system, daemon, "report_daemon");
        assert_eq!(says(""), "");
        let update = says("0.7.84");
        assert!(update.contains("run `vapor daemon restart`"), "{update}");
        computer.service(system, &ours);
        assert_eq!([says(""), says("0.8.0"), says("0.7.84")], ["", "", &update]);
        // A restart would only end the daemon of a package that is gone.
        for program in [computer.other().join("vapord"), "/gone/vapord".into()] {
            computer.service(system, &program);
            for daemon in ["", "0.8.0", "0.7.84"] {
                let said = says(daemon);
                assert!(said.contains(program.to_str().unwrap()), "{said}");
                assert!(said.contains("run `vapor daemon install`"), "{said}");
                assert!(!said.contains("restart"), "{said}");
            }
        }
    }
}

/// `brew uninstall vapor` leaves its service file behind, and its daemon runs on.
#[test]
fn a_daemon_that_cannot_come_back_is_never_stopped() {
    let computer = Computer::new();
    let mut daemon = Command::new("sleep")
        .arg("600")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Like launchctl and systemctl for a service that runs, and that ends for good.
    let manager = format!(
        "#!/bin/sh
         case \"$*\" in
         *print*) printf 'service = {{\\n  state = running\\n  pid = {0}\\n}}\\n' ;;
         *show*) printf 'LoadState=loaded\\nActiveState=active\\nMainPID={0}\\n' ;;
         *) kill {0} ;;
         esac",
        daemon.id()
    );
    for name in ["launchctl", "systemctl"] {
        write_executable(computer.other().join(name), &manager, 0o755);
    }
    let linux = vapor::systemd::applies();
    let system = if linux { "Linux" } else { "Darwin" };
    computer.service(system, Path::new("/gone/vapord"));
    let vapor = env!("CARGO_BIN_EXE_vapor");
    let ran = ["start", "restart", "restart --force"].map(|command| {
        let run = format!(
            "DO_NOT_TRACK=1 '{vapor}' daemon {command} 2>&1 && echo It worked. || echo It failed."
        );
        computer.shell(&[computer.other()], &run)
    });
    let runs = daemon.try_wait().unwrap().is_none();
    let _ = daemon.kill();
    daemon.wait().unwrap();
    for said in ran {
        let why = "starts /gone/vapord, which is gone. Run `vapor daemon install`.";
        assert!(
            said.contains(why) && said.ends_with("It failed.\n"),
            "{said}"
        );
    }
    assert!(runs, "the daemon was stopped");
}
