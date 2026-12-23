// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor daemon` on Linux: `vapord` as a systemd user service (`vapord.service`), managed
//! with `systemctl --user`. The unit restarts `vapord` when it exits with a failure
//! status, and when it exits with 75: to restart itself into an installed update, or
//! after a stop signal that did not come from `systemctl --user stop`. A user
//! service stops when its user's last session ends unless lingering is on
//! (`loginctl enable-linger`).

use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};
use vapor_os::service::systemctl;

/// The user unit's name.
pub use vapor_os::service::SYSTEMD_UNIT as UNIT;

/// Whether `vapor daemon` manages a systemd user service on this machine.
pub fn applies() -> bool {
    std::env::consts::OS == "linux"
}

/// `~/.config/systemd/user/vapord.service`.
pub fn unit_path(home: &Path) -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    base.join("systemd").join("user").join(UNIT)
}

/// What the unit runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitConfig {
    pub relay: crate::daemon::RelayMode,
    pub path_env: String,
    pub listen: String,
    pub vapord_bin: PathBuf,
    pub state_path: PathBuf,
}

/// Quotes one value for a unit file: specifiers (`%`), backslashes, and quotes escaped.
fn quote(raw: &str) -> String {
    let escaped = raw
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("\"{escaped}\"")
}

/// Quotes one argument for `ExecStart=`, which also expands `$NAME`, so `$` is doubled.
/// `Environment=` does not expand variables and takes [`quote`] alone.
fn quote_arg(raw: &str) -> String {
    quote(&raw.replace('$', "$$"))
}

/// The unit file. `Restart=on-failure` brings `vapord` back after a crash. Exit status 75
/// (how `vapord` restarts into an update, and how it ends after a stop signal) counts as
/// a clean exit that is always restarted; `systemctl --user stop` leaves it stopped.
/// `KillMode=process` stops only `vapord` itself, so programs it started keep running
/// across a restart.
pub fn render_unit(cfg: &UnitConfig) -> String {
    let mut exec = vec![
        quote_arg(&cfg.vapord_bin.to_string_lossy()),
        "--listen".into(),
        quote_arg(&cfg.listen),
        "--state".into(),
        quote_arg(&cfg.state_path.to_string_lossy()),
    ];
    exec.extend(cfg.relay.args());
    format!(
        "[Unit]\nDescription=Vapor pool coordinator (vapord)\n\n\
         [Service]\nType=simple\nExecStart={}\nEnvironment={}\nEnvironment=VAPOR_SUPERVISOR=systemd\n\
         Restart=on-failure\nRestartSec=2\nSuccessExitStatus=75\nRestartForceExitStatus=75\n\
         KillMode=process\nTimeoutStopSec=25\n\n\
         [Install]\nWantedBy=default.target\n",
        exec.join(" "),
        quote(&format!("PATH={}", cfg.path_env)),
    )
}

/// The choice in the arguments of the program.
pub fn unit_relay_content(unit: &str) -> Option<vapor_providers::host_identity::RelayGrant> {
    crate::daemon::content_flag(command(unit).iter().skip(1).map(String::as_str))
}

/// The program that the unit starts.
pub(crate) fn program(unit: &str) -> Option<String> {
    let program = command(unit).into_iter().next()?;
    // systemd reads more into these signs than this does.
    (!program.contains(['%', '$'])).then_some(program)
}

/// The words of the final ExecStart line. An empty line resets prior commands.
fn command(unit: &str) -> Vec<String> {
    unit.lines()
        .filter_map(|line| line.trim_start().strip_prefix("ExecStart"))
        .filter_map(|rest| rest.trim_start().strip_prefix('='))
        .next_back()
        .map(arguments)
        .unwrap_or_default()
}

/// Splits an `ExecStart=` command into arguments, keeping a quoted value whole.
fn arguments(command: &str) -> Vec<String> {
    let (mut args, mut current) = (Vec::new(), String::new());
    let (mut quoted, mut started) = (None, false);
    let mut chars = command.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' | '\'' if quoted.is_none_or(|open| open == ch) => {
                quoted = quoted.xor(Some(ch));
                started = true;
            }
            '\\' if quoted == Some('"') => current.extend(chars.next()),
            ch if ch.is_whitespace() && quoted.is_none() => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            ch => {
                current.push(ch);
                started = true;
            }
        }
    }
    if started {
        args.push(current);
    }
    args
}

fn systemctl_ok(args: &[&str]) -> Result<(), String> {
    let out = systemctl(args)?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "`systemctl --user {}` failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

/// Writes the unit, then enables and starts it.
pub fn install(unit_path: &Path, unit: &str) -> Result<(), String> {
    if let Some(parent) = unit_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create `{}`: {e}", parent.display()))?;
    }
    std::fs::write(unit_path, unit)
        .map_err(|e| format!("failed to write `{}`: {e}", unit_path.display()))?;
    systemctl_ok(&["daemon-reload"])?;
    systemctl_ok(&["enable", UNIT])?;
    systemctl_ok(&["restart", UNIT])
}

pub fn start() -> Result<(), String> {
    start_for_setup()?;
    println!("Started `{UNIT}`.");
    Ok(())
}

// The pending name records the original contents. Linking it to the installed
// unit also records the file's identity. Neither an edit nor a replacement
// can authorize enabling a service that the person previously disabled.
fn pending_name(path: &Path, contents: &[u8]) -> PathBuf {
    path.with_file_name(format!(".vapord-setup-{:x}", Sha256::digest(contents)))
}

pub(crate) fn pending_install(path: &Path) -> Option<PathBuf> {
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let marker = pending_name(path, &fs::read(path).ok()?);
    if !marker.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let unit = fs::File::open(path).ok()?;
    let original = fs::File::open(&marker).ok()?;
    vapor_os::object_dir::same_file(&unit, &original)
        .ok()?
        .then_some(marker)
}

pub(crate) fn install_for_setup(unit_path: &Path, unit: &str) -> Result<(), String> {
    if !unit_path.try_exists().map_err(|e| e.to_string())? {
        let marker = pending_name(unit_path, unit.as_bytes());
        if !marker.try_exists().map_err(|e| e.to_string())? {
            crate::daemon::write_new_service(&marker, unit)?;
        }
        if !marker.symlink_metadata().is_ok_and(|m| m.is_file())
            || !fs::read(&marker).is_ok_and(|body| body == unit.as_bytes())
        {
            return Err("The saved service file changed.".into());
        }
        fs::hard_link(marker, unit_path).map_err(|e| e.to_string())?;
    }
    let pending = pending_install(unit_path).ok_or("A different service is installed.")?;
    systemctl_ok(&["daemon-reload"])?;
    if pending_install(unit_path).as_ref() != Some(&pending) {
        return Err("The service changed during setup.".into());
    }
    systemctl_ok(&["enable", "--now", UNIT])?;
    fs::remove_file(pending).map_err(|e| e.to_string())
}

pub(crate) fn start_for_setup() -> Result<(), String> {
    systemctl_ok(&["start", UNIT])
}

pub fn restart() -> Result<(), String> {
    systemctl_ok(&["restart", UNIT])?;
    println!("Restarted `{UNIT}`.");
    Ok(())
}

pub fn stop() -> Result<(), String> {
    systemctl_ok(&["stop", UNIT])?;
    println!("Stopped `{UNIT}`.");
    Ok(())
}

pub fn uninstall(unit_path: &Path) -> Result<(), String> {
    let _ = systemctl(&["disable", "--now", UNIT]);
    if unit_path.exists() {
        std::fs::remove_file(unit_path)
            .map_err(|e| format!("failed to remove `{}`: {e}", unit_path.display()))?;
    }
    let _ = systemctl(&["daemon-reload"]);
    println!("Uninstalled `{UNIT}` ({}).", unit_path.display());
    Ok(())
}

/// `systemctl --user is-active vapord.service`, or `None` without systemd.
pub fn active_state() -> Option<String> {
    let out = systemctl(&["is-active", UNIT]).ok()?;
    let state = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!state.is_empty()).then_some(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::RelayMode;

    #[test]
    fn first_run_retries_enable_only_for_the_unit_it_installed() {
        use std::{env, fs, process::Command};
        const CHILD: &str = "VAPOR_SYSTEMD_SETUP_FIXTURE";
        if env::var_os(CHILD).is_none() {
            let dir = tempfile::tempdir().unwrap();
            vapor_test_support::write_executable(
                dir.path().join("systemctl"),
                r#"#!/bin/sh
echo "$*" >> "$HOME/calls"
[ "$2" != enable ] || [ -f "$HOME/retry" ]
"#,
                0o700,
            );
            let output = Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "systemd::tests::first_run_retries_enable_only_for_the_unit_it_installed",
                    "--nocapture",
                ])
                .env_clear()
                .env(CHILD, dir.path())
                .env("HOME", dir.path())
                .env("PATH", dir.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                fs::read_to_string(dir.path().join("calls")).unwrap(),
                "--user daemon-reload\n--user enable --now vapord.service\n".repeat(2)
            );
            return;
        }
        let home = PathBuf::from(env::var_os(CHILD).unwrap());
        assert_eq!(env::var_os("PATH").as_deref(), Some(home.as_os_str()));
        let path = unit_path(&home);
        let unit = "[Unit]\nDescription=Setup fixture\n";
        assert!(install_for_setup(&path, unit).is_err());
        assert!(pending_install(&path).is_some());
        fs::write(home.join("retry"), "").unwrap();
        install_for_setup(&path, unit).unwrap();
        assert!(pending_install(&path).is_none());
        assert_eq!(fs::read_to_string(&path).unwrap(), unit);
        assert!(install_for_setup(&path, unit).is_err());
    }

    #[test]
    fn first_run_never_enables_an_edited_or_replaced_unit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(UNIT);
        let contents = b"[Unit]\nDescription=Setup fixture\n";
        let marker = pending_name(&path, contents);
        fs::write(&marker, contents).unwrap();
        fs::write(&path, contents).unwrap();
        assert!(pending_install(&path).is_none());
        fs::remove_file(&path).unwrap();
        fs::hard_link(&marker, &path).unwrap();
        assert_eq!(pending_install(&path), Some(marker));
        fs::write(&path, "custom settings").unwrap();
        assert!(pending_install(&path).is_none());
    }

    #[test]
    fn unit_starts_vapord_in_the_chosen_relay_mode() {
        let render = |relay| {
            render_unit(&UnitConfig {
                vapord_bin: "/usr/bin/vapord".into(),
                listen: "127.0.0.1:7845".into(),
                state_path: "/home/dev/pool.json".into(),
                path_env: "/usr/bin".into(),
                relay,
            })
        };
        let exec = "ExecStart=\"/usr/bin/vapord\" --listen \"127.0.0.1:7845\" --state \"/home/dev/pool.json\"";
        let off = render(RelayMode::Off);
        assert!(off.contains(&format!("{exec}\n")));
        assert_eq!(unit_relay_content(&off), None);
        let status = render(RelayMode::StatusOnly);
        assert!(status.contains(&format!("{exec} --relay\n")));
        assert_eq!(unit_relay_content(&status), None);
        let grant = vapor_providers::host_identity::RelayGrant::for_account(
            "https://relay.invalid",
            "host",
            "user",
        )
        .unwrap();
        let content = render(RelayMode::Content(grant));
        assert!(content.contains(&format!("{exec} --relay {}\n", grant.argument())));
        assert_eq!(unit_relay_content(&content), Some(grant));
    }

    #[test]
    fn a_reinstall_reads_the_relay_mode_from_the_unit_arguments_alone() {
        use crate::daemon::relay_mode;
        let grant = vapor_providers::host_identity::RelayGrant::for_account(
            "https://relay.invalid",
            "host",
            "user",
        )
        .unwrap();
        let arg = grant.argument();
        let unit = |relay, state: &str, path_env: &str| {
            render_unit(&UnitConfig {
                vapord_bin: "/usr/bin/vapord".into(),
                listen: "127.0.0.1:7845".into(),
                state_path: state.into(),
                path_env: path_env.into(),
                relay,
            })
        };
        for mode in [RelayMode::Content(grant), RelayMode::StatusOnly] {
            let text = unit(mode, "/home/dev/pool.json", "/usr/bin");
            assert_eq!(
                relay_mode(true, None, Some(grant), unit_relay_content(&text)),
                Ok(mode)
            );
        }
        let named = unit(
            RelayMode::StatusOnly,
            &format!("/home/dev/ {arg} /pool.json"),
            &arg,
        );
        assert_eq!(unit_relay_content(&named), None);
        for text in [
            format!("# ExecStart=vapord --relay {arg}"),
            format!("ExecStart=/usr/bin/vapord --listen 127.0.0.1:7845 --state {arg} --relay"),
            format!("ExecStart=/usr/bin/vapord --state '/home/dev/a {arg}' --relay"),
            format!("ExecStart=vapord --relay {arg}\nExecStart=\nExecStart=vapord --relay"),
            format!("Description={arg}"),
            String::from("ExecStart=vapord --relay --relay-content"),
            String::new(),
        ] {
            assert_eq!(unit_relay_content(&text), None, "{text}");
        }
        for text in [
            format!("ExecStart=/usr/bin/vapord --state '/home/dev/a b' --relay '{arg}'"),
            format!("ExecStart=/usr/bin/vapord {arg} --relay"),
            format!("  ExecStart = /usr/bin/vapord --relay \"{arg}\""),
        ] {
            assert_eq!(unit_relay_content(&text), Some(grant), "{text}");
        }
    }

    #[test]
    fn renders_a_user_unit_that_restarts_on_failure() {
        let unit = render_unit(&UnitConfig {
            vapord_bin: "/home/a b/.local/bin/vapord".into(),
            listen: "127.0.0.1:7845".into(),
            state_path: "/home/a b/.config/vapor/pool.json".into(),
            path_env: "/home/a b/.local/bin:/usr/bin".into(),
            relay: RelayMode::StatusOnly,
        });
        assert!(unit.contains(
            "ExecStart=\"/home/a b/.local/bin/vapord\" --listen \"127.0.0.1:7845\" --state \"/home/a b/.config/vapor/pool.json\" --relay\n"
        ));
        assert!(unit.contains("Restart=on-failure\n"));
        assert!(unit.contains("SuccessExitStatus=75\nRestartForceExitStatus=75\n"));
        assert!(unit.contains("KillMode=process\n"));
        assert!(unit.contains("Environment=VAPOR_SUPERVISOR=systemd\n"));
        assert!(!unit.contains("network-online"));
        assert!(unit.contains("Environment=\"PATH=/home/a b/.local/bin:/usr/bin\"\n"));
        assert!(unit.contains("WantedBy=default.target"));
        assert_eq!(quote_arg("100%$x"), "\"100%%$$x\"");
        // Environment= takes `$` as it is.
        assert_eq!(quote("PATH=/a$b"), "\"PATH=/a$b\"");
    }
}
