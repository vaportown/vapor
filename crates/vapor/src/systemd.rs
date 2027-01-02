// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! `vapor daemon` on Linux: `vapord` as a systemd user service (`vapord.service`), managed
//! with `systemctl --user`. The unit restarts `vapord` when it exits with a failure
//! status, and when it exits with 75: after a stop signal that did not come from
//! `systemctl --user stop`, or when it couldn't start an installed update in its own
//! place. A user service stops when its user's last session ends unless lingering is on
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
    pub path_env: String,
    pub network_env: Vec<(String, String)>,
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
/// (how `vapord` ends after a stop signal, or when it can't start an update in its own
/// place) counts as a clean exit that is always restarted; `systemctl --user stop` leaves
/// it stopped.
/// `KillMode=process` stops only `vapord` itself, so programs it started keep running
/// across a restart.
pub fn render_unit(cfg: &UnitConfig) -> String {
    let exec = [
        quote_arg(&cfg.vapord_bin.to_string_lossy()),
        "--listen".into(),
        quote_arg(&cfg.listen),
        "--state".into(),
        quote_arg(&cfg.state_path.to_string_lossy()),
    ];
    let network: String = cfg
        .network_env
        .iter()
        .filter(|(key, value)| crate::daemon::service_network_setting(key, value))
        .map(|(key, value)| format!("Environment={}\n", quote(&format!("{key}={value}"))))
        .collect();
    format!(
        "[Unit]\nDescription=Vapor pool coordinator (vapord)\n\n\
         [Service]\nType=simple\nExecStart={}\nEnvironment={}\nEnvironment=VAPOR_SUPERVISOR=systemd\n{network}\
         Restart=on-failure\nRestartSec=2\nSuccessExitStatus=75\nRestartForceExitStatus=75\n\
         KillMode=process\nTimeoutStopSec=25\n\n\
         [Install]\nWantedBy=default.target\n",
        exec.join(" "),
        quote(&format!("PATH={}", cfg.path_env)),
    )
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
    if pending_install(unit_path).is_some() {
        // Finish that setup. If this fails too, the next try still knows of it.
        install_for_setup(unit_path, unit)?;
    } else {
        crate::daemon::write_service(unit_path, unit)
            .map_err(|e| format!("failed to write `{}`: {e}", unit_path.display()))?;
        systemctl_ok(&["daemon-reload"])?;
        systemctl_ok(&["enable", UNIT])?;
    }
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
    let identity =
        |file: &Path| vapor_os::private_file::file_identity(&file.symlink_metadata().ok()?);
    (identity(path)? == identity(&marker)?).then_some(marker)
}

/// Only publish to a free path. A matching pending link lets setup retry the
/// same file. Another terminal can complete setup at any point, so a stale
/// observation must never authorize removing the unit.
pub(crate) fn install_for_setup(unit_path: &Path, unit: &str) -> Result<(), String> {
    let marker = pending_name(unit_path, unit.as_bytes());
    if !unit_path.try_exists().map_err(|e| e.to_string())? {
        if !marker.try_exists().map_err(|e| e.to_string())? {
            crate::daemon::write_new_service(&marker, unit)?;
        }
        if !marker.symlink_metadata().is_ok_and(|m| m.is_file())
            || !fs::read(&marker).is_ok_and(|body| body == unit.as_bytes())
        {
            return Err("The saved service file changed.".into());
        }
        fs::hard_link(&marker, unit_path).map_err(|e| e.to_string())?;
    }
    let verify = || match pending_install(unit_path) {
        Some(pending) if pending == marker => Ok(()),
        Some(_) => Err("Service settings changed. Retry with the original settings."),
        None => Err("A different service is installed."),
    };
    verify()?;
    systemctl_ok(&["daemon-reload"])?;
    verify()?;
    systemctl_ok(&["enable", "--now", UNIT])?;
    verify()?;
    fs::remove_file(marker).map_err(|e| e.to_string())
}

pub(crate) fn start_for_setup() -> Result<(), String> {
    systemctl_ok(&["start", UNIT])
}

pub fn restart() -> Result<(), String> {
    systemctl_ok(&["restart", UNIT])
}

/// Ends the service. An open screen starts a missing service once, and that cancels a stop
/// which still goes on. Several screens can be open.
fn end() -> Result<(), String> {
    let stop = || systemctl_ok(&["stop", UNIT]);
    (0..4).fold(stop(), |ended, _| ended.or_else(|_| stop()))
}

pub fn stop() -> Result<(), String> {
    end()?;
    println!("Stopped `{UNIT}`.");
    Ok(())
}

pub fn uninstall(unit_path: &Path) -> Result<(), String> {
    let _ = systemctl(&["disable", UNIT]);
    let remove = |file: &Path| {
        fs::remove_file(file).map_err(|e| format!("failed to remove `{}`: {e}", file.display()))
    };
    // Remove the marker while the unit occupies its name. A fresh setup can
    // publish after the single unlink below and must keep its own marker.
    let mut removed = pending_install(unit_path).map_or(Ok(()), |marker| remove(&marker));
    // Without its file, an open screen can't start the service again. It ends in any case.
    if removed.is_ok() && unit_path.exists() {
        removed = remove(unit_path);
    }
    let _ = end();
    let _ = systemctl(&["daemon-reload"]);
    removed?;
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
            let ran = String::from_utf8_lossy(&output.stdout).contains("1 passed");
            assert!(ran, "{output:?}");
            return;
        }
        let home = PathBuf::from(env::var_os(CHILD).unwrap());
        assert_eq!(env::var_os("PATH").as_deref(), Some(home.as_os_str()));
        let path = unit_path(&home);
        let files = || fs::read_dir(path.parent().unwrap()).unwrap().count();
        let retry = home.join("retry");
        let units = ["proxy.example:8080", "http://[::1]:3128"].map(|endpoint| {
            render_unit(&UnitConfig {
                vapord_bin: home.join("vapord"),
                listen: "127.0.0.1:7845".into(),
                state_path: home.join("pool.json"),
                path_env: String::new(),
                network_env: vec![
                    ("HTTP_PROXY".into(), endpoint.into()),
                    ("https_proxy".into(), "fixture@omitted.invalid".into()),
                ],
            })
        });
        let [first, second] = &units;
        assert!(install_for_setup(&path, first).is_err());
        let marker = pending_install(&path).unwrap();
        let saved = fs::read_to_string(&marker).unwrap();
        assert!(!saved.contains("omitted.invalid"));
        assert!(saved.contains("proxy.example:8080"));
        assert!(second.contains("http://[::1]:3128"));
        let calls = fs::read_to_string(home.join("calls")).unwrap();
        fs::write(&retry, "").unwrap();
        // The first terminal could finish while a second retries with different settings.
        for attempt in [install_for_setup, install] {
            assert!(attempt(&path, second).is_err());
            assert_eq!(pending_install(&path).as_ref(), Some(&marker));
            assert_eq!(&fs::read_to_string(&path).unwrap(), first);
            assert_eq!(files(), 2);
            assert_eq!(fs::read_to_string(home.join("calls")).unwrap(), calls);
        }
        install_for_setup(&path, first).unwrap();
        assert!(pending_install(&path).is_none());
        for unit in &units {
            assert!(install_for_setup(&path, unit).is_err());
            assert_eq!(&fs::read_to_string(&path).unwrap(), first);
        }
        // Never enable a completed service again. The person may have disabled it.
        assert_eq!(
            fs::read_to_string(home.join("calls")).unwrap(),
            "--user daemon-reload\n--user enable --now vapord.service\n".repeat(2)
        );
        let ended = "--user stop vapord.service\n--user daemon-reload\n";
        for left in [Some(first.as_str()), None] {
            fs::remove_file(&path).unwrap();
            fs::remove_file(&retry).unwrap();
            assert!(install_for_setup(&path, first).is_err());
            // An installation that fails as well doesn't make it a finished one.
            assert!(install(&path, first).is_err());
            assert!(pending_install(&path).is_some());
            fs::write(&retry, "").unwrap();
            if left.is_some() {
                install(&path, first).unwrap();
            } else {
                // The service ends even if its files can't go. Only root could remove them here.
                if vapor_os::update::is_root() == Some(false) {
                    let folder = path.parent().unwrap();
                    let open = fs::metadata(folder).unwrap().permissions();
                    let mut shut = open.clone();
                    shut.set_readonly(true);
                    fs::set_permissions(folder, shut).unwrap();
                    let stuck = uninstall(&path);
                    fs::set_permissions(folder, open).unwrap();
                    let stuck = stuck.unwrap_err();
                    assert!(stuck.contains(marker.to_str().unwrap()), "{stuck}");
                    assert_eq!(pending_install(&path).as_ref(), Some(&marker));
                    let calls = fs::read_to_string(home.join("calls")).unwrap();
                    assert!(calls.ends_with(ended), "{calls}");
                }
                uninstall(&path).unwrap();
            }
            assert_eq!(fs::read_to_string(&path).ok().as_deref(), left);
            assert_eq!(files(), usize::from(left.is_some()));
            // A service that already runs gets its new settings only from a restart.
            let last = left.map_or(ended, |_| "--user restart vapord.service\n");
            let calls = fs::read_to_string(home.join("calls")).unwrap();
            assert!(calls.ends_with(last), "{calls}");
        }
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
    fn renders_a_user_unit_that_restarts_on_failure() {
        let unit = render_unit(&UnitConfig {
            vapord_bin: "/home/a b/.local/bin/vapord".into(),
            listen: "127.0.0.1:7845".into(),
            state_path: "/home/a b/.config/vapor/pool.json".into(),
            path_env: "/home/a b/.local/bin:/usr/bin".into(),
            network_env: Vec::new(),
        });
        assert!(unit.contains(
            "ExecStart=\"/home/a b/.local/bin/vapord\" --listen \"127.0.0.1:7845\" --state \"/home/a b/.config/vapor/pool.json\"\n"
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
