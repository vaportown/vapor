// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! This action opens a fixed page. The site owns sign-in, funding, and any
//! payment challenge. No checkout data crosses the process boundary.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use vapor_os::{command_output, paths::Platform};

use super::{ask, confirm};

const URL: &str = "https://openrouter.ai/settings/credits";
const APP: &str = "Applications/VaporBrowser.app";
const HELPER: &str = "Applications/Vapor.app/Contents/Helpers/VaporBrowser.app";
const EXECUTABLE: &str = "Contents/MacOS/vapor-browser";
// Match the signed release's Developer ID requirement, including the
// application's identifier. Verify the bundle before even running --help.
const REQUIREMENT: &str = r#"-R=identifier "town.vapor.browser" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] and certificate leaf[field.1.2.840.113635.100.6.1.13] and certificate leaf[subject.OU] = "8AAP53VTW3""#;

pub(super) fn command(path: &Path) -> Command {
    let mut command = Command::new(path);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir("/")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for key in [
        "HOME",
        "USER",
        "LOGNAME",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "DBUS_SESSION_BUS_ADDRESS",
        "XDG_RUNTIME_DIR",
        "XAUTHORITY",
    ] {
        if let Some(v) = std::env::var_os(key) {
            command.env(key, v);
        }
    }
    command
}

fn probe(mut cmd: Command) -> Option<Vec<u8>> {
    let started = Instant::now();
    let output = command_output::capture(&mut cmd, 128 * 1024, || {
        started.elapsed() > Duration::from_secs(5)
    })
    .ok()?;
    output.status.success().then_some(output.stdout)
}

fn signed(bundle: &Path) -> bool {
    if !bundle.is_absolute() || !bundle.join(EXECUTABLE).is_file() {
        return false;
    }
    let mut check = command(Path::new("/usr/bin/codesign"));
    check
        .args(["--verify", "--strict", REQUIREMENT])
        .arg(bundle);
    probe(check).is_some()
}

fn supported(bundle: &Path) -> bool {
    if !signed(bundle) {
        return false;
    }
    let mut help = command(&bundle.join(EXECUTABLE));
    help.arg("--help");
    probe(help).is_some_and(|output| {
        String::from_utf8_lossy(&output)
            .lines()
            .any(|s| s.trim_start().starts_with("checkout openrouter "))
    })
}

fn vapor_browser() -> Option<PathBuf> {
    if Platform::current() != Platform::MacOs {
        return None;
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let system = Path::new("/");
    [
        home.join(APP),
        system.join(APP),
        home.join(HELPER),
        system.join(HELPER),
    ]
    .into_iter()
    .find(|p| supported(p))
}

const MAC: &[(&str, &str)] = &[
    (
        "Chrome",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    ),
    (
        "Firefox",
        "/Applications/Firefox.app/Contents/MacOS/firefox",
    ),
    (
        "Brave",
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    ),
];
const LINUX: &[(&str, &str)] = &[
    ("Firefox", "/usr/bin/firefox"),
    ("Chromium", "/usr/bin/chromium"),
    ("Chrome", "/usr/bin/google-chrome"),
    ("Brave", "/usr/bin/brave-browser"),
    ("Chromium", "/usr/bin/chromium-browser"),
];

fn private_window(name: &str, path: &Path, profile: &Path) -> Command {
    let mut cmd = command(path);
    cmd.stdin(Stdio::null());
    if name == "Firefox" {
        cmd.args(["-no-remote", "-profile"])
            .arg(profile)
            .arg("-private-window");
    } else {
        cmd.args([
            "--incognito",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--disable-sync",
            "--new-window",
        ])
        .arg(format!("--user-data-dir={}", profile.display()));
    }
    cmd.arg(URL);
    cmd
}

fn private_profile() -> std::io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix("vapor-checkout-")
        .permissions(vapor_os::private_file::directory_permissions()?)
        .tempdir()
}

fn fallback() -> Result<(), String> {
    let options = match Platform::current() {
        Platform::MacOs => MAC,
        Platform::Linux => LINUX,
        _ => &[],
    };
    let Some((name, path)) = options.iter().find(|(_, p)| Path::new(p).is_file()) else {
        eprintln!("Open a private window at {URL}");
        ask("Press Enter after checkout to refresh credits.")?;
        return Ok(());
    };
    if !confirm(&format!(
        "Open a private {name} window for OpenRouter? [y/N]"
    ))? {
        return Ok(());
    }
    let profile = private_profile().map_err(|_| "Could not create a temporary browser profile.")?;
    eprintln!("Close the private window when you finish to refresh credits.");
    if !private_window(name, Path::new(path), profile.path())
        .status()
        .is_ok_and(|s| s.success())
    {
        eprintln!(
            "The private window closed unexpectedly. Check the balance before trying another payment."
        );
    }
    Ok(())
}

pub(super) fn open() -> Result<(), String> {
    eprintln!(
        "OpenRouter sells the credits. Use the same OpenRouter\naccount in the private window. Vapor receives no card\ndetails. Adding credits leaves your allowance unchanged."
    );
    if let Some(bundle) = vapor_browser() {
        if !confirm("Open private checkout in Vapor Browser? [y/N]")? {
            return Ok(());
        }
        if !signed(&bundle) {
            return fallback();
        }
        match command(&bundle.join(EXECUTABLE))
            .args(["checkout", "openrouter"])
            .status()
            .ok()
            .and_then(|s| s.code())
        {
            Some(0) => return Ok(()),
            Some(3) => (),
            _ => {
                eprintln!(
                    "The window closed unexpectedly. Check the balance before trying another payment."
                );
                return Ok(());
            }
        }
    }
    fallback()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_uninstalled_browser_cannot_pass_checkout_discovery() {
        assert!(!supported(Path::new(APP)));
        let home = tempfile::tempdir().unwrap();
        assert!(!supported(&home.path().join(APP)));
    }

    #[test]
    fn private_checkout_profiles_are_owner_only_and_discarded() {
        let a = private_profile().unwrap();
        let b = private_profile().unwrap();
        let path = a.path().to_owned();
        assert_ne!(path, b.path());
        assert_eq!(
            vapor_os::private_file::is_private(&path.metadata().unwrap()),
            Some(true)
        );
        drop(a);
        assert!(!path.exists());
        assert!(b.path().exists());
    }

    #[test]
    fn fallback_uses_a_fresh_profile_and_a_fixed_credits_url() {
        for (name, file) in MAC.iter().chain(LINUX) {
            let cmd = private_window(name, Path::new(file), Path::new("/tmp/example"));
            let args = cmd
                .get_args()
                .filter_map(|x| x.to_str())
                .collect::<Vec<_>>();
            assert_eq!(args.last(), Some(&URL));
            assert!(args.contains(&"--incognito") || args.contains(&"-private-window"));
            assert!(args.iter().any(|s| s.ends_with("/tmp/example")));
            assert!(
                !cmd.get_envs()
                    .any(|(k, _)| k.to_string_lossy().contains("VAPOR"))
            );
        }
    }
}
