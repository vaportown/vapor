//! `vapor daemon` on Linux: `vapord` as a systemd user service (`vapord.service`), managed
//! with `systemctl --user`. The unit restarts `vapord` when it exits with a failure
//! status, which is how `vapord` restarts itself into an installed update.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The user unit's name.
pub const UNIT: &str = "vapord.service";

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
    pub vapord_bin: PathBuf,
    pub listen: String,
    pub state_path: PathBuf,
    pub path_env: String,
    pub relay: bool,
}

/// Quotes one argument for a unit file's `ExecStart=`.
fn quote(raw: &str) -> String {
    let escaped = raw
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    format!("\"{escaped}\"")
}

/// The unit file. `Restart=on-failure` brings `vapord` back after a crash and after it
/// exits to restart into an update; `systemctl --user stop` leaves it stopped.
pub fn render_unit(cfg: &UnitConfig) -> String {
    let mut exec = vec![
        quote(&cfg.vapord_bin.to_string_lossy()),
        "--listen".into(),
        quote(&cfg.listen),
        "--state".into(),
        quote(&cfg.state_path.to_string_lossy()),
    ];
    if cfg.relay {
        exec.push("--relay".into());
    }
    format!(
        "[Unit]\nDescription=Vapor pool coordinator (vapord)\nAfter=network-online.target\n\n\
         [Service]\nType=simple\nExecStart={}\nEnvironment={}\nRestart=on-failure\nRestartSec=2\nTimeoutStopSec=25\n\n\
         [Install]\nWantedBy=default.target\n",
        exec.join(" "),
        quote(&format!("PATH={}", cfg.path_env)),
    )
}

fn systemctl(args: &[&str]) -> Result<std::process::Output, String> {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .map_err(|e| format!("failed to run `systemctl --user {}`: {e}", args.join(" ")))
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
    systemctl_ok(&["start", UNIT])?;
    println!("Started `{UNIT}`.");
    Ok(())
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

    #[test]
    fn renders_a_user_unit_that_restarts_on_failure() {
        let unit = render_unit(&UnitConfig {
            vapord_bin: "/home/a b/.local/bin/vapord".into(),
            listen: "127.0.0.1:7845".into(),
            state_path: "/home/a b/.config/vapor/pool.json".into(),
            path_env: "/home/a b/.local/bin:/usr/bin".into(),
            relay: true,
        });
        assert!(unit.contains(
            "ExecStart=\"/home/a b/.local/bin/vapord\" --listen \"127.0.0.1:7845\" --state \"/home/a b/.config/vapor/pool.json\" --relay\n"
        ));
        assert!(unit.contains("Restart=on-failure\n"));
        assert!(unit.contains("Environment=\"PATH=/home/a b/.local/bin:/usr/bin\"\n"));
        assert!(unit.contains("WantedBy=default.target"));
        assert_eq!(quote("100%$x"), "\"100%%$$x\"");
    }
}
