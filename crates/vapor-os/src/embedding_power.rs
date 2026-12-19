// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Power qualification for optional local model backfill.

/// An unknown energy state defers background work.
// spec[impl search.index.battery+2]
pub fn may_backfill() -> bool {
    platform(false)
}

/// A foreground query may use an identified battery running its normal profile.
pub fn may_query() -> bool {
    platform(true)
}

#[cfg(target_os = "macos")]
fn platform(foreground: bool) -> bool {
    use std::process::Command;
    let read = |op: &str| {
        Command::new("/usr/bin/pmset")
            .args(["-g", op])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
    };
    read("ps")
        .zip(read("custom"))
        .is_some_and(|(source, settings)| mac_ready(&source, &settings, foreground))
}

#[cfg(any(target_os = "macos", test))]
fn mac_ready(source: &str, settings: &str, foreground: bool) -> bool {
    let active_profile = match source.lines().next().map(str::trim) {
        Some("Now drawing from 'AC Power'") => "AC Power:",
        Some("Now drawing from 'Battery Power'") if foreground => "Battery Power:",
        _ => return false,
    };
    let mut active = false;
    for line in settings.lines().map(str::trim) {
        if line.ends_with(':') {
            active = line == active_profile;
            continue;
        }
        let mut tokens = line.split_whitespace();
        if active && matches!(tokens.next(), Some("lowpowermode" | "powermode")) {
            return tokens.next() == Some("0");
        }
    }
    false
}

#[cfg(target_os = "linux")]
fn platform(foreground: bool) -> bool {
    use std::{fs, path::Path};
    let Ok(sources) = fs::read_dir("/sys/class/power_supply") else {
        return false;
    };
    let mut battery = false;
    let mut online = false;
    for entry in sources {
        let Ok(entry) = entry else {
            return false;
        };
        let dir = entry.path();
        match fs::read_to_string(dir.join("type"))
            .ok()
            .as_deref()
            .map(str::trim)
        {
            Some("Battery") => battery = true,
            Some("Mains" | "USB" | "USB_C" | "USB_PD") => {
                online |= fs::read_to_string(dir.join("online")).is_ok_and(|s| s.trim() == "1")
            }
            _ => {}
        }
    }
    let policy = Path::new("/sys/firmware/acpi/platform_profile");
    let normal = match fs::read_to_string(policy) {
        Ok(mode) => matches!(
            mode.trim(),
            "balanced" | "balanced-performance" | "performance"
        ),
        Err(_) => false,
    };
    (foreground || !battery || online) && normal
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn platform(_: bool) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    // spec[verify search.index.battery+2]
    fn explicit_query_respects_the_active_power_profile_and_backfill_requires_ac() {
        let ac = "Now drawing from 'AC Power'";
        let battery = "Now drawing from 'Battery Power'";
        let profiles = "Battery Power:\n powermode 0\nAC Power:\n powermode 0\n";
        for source in [ac, battery] {
            assert!(mac_ready(source, profiles, true));
        }
        assert!(mac_ready(ac, profiles, false));
        assert!(!mac_ready(battery, profiles, false));
        assert!(mac_ready(ac, "AC Power:\n lowpowermode 0\n", false));
        for (source, settings) in [
            ("unknown", profiles),
            (
                battery,
                "Battery Power:\n lowpowermode 1\nAC Power:\n lowpowermode 0\n",
            ),
            (battery, "AC Power:\n lowpowermode 0\n"),
            (ac, "AC Power:\n powermode 1\n"),
            (ac, "AC Power:\n powermode unknown\n"),
        ] {
            assert!(!mac_ready(source, settings, true));
            assert!(!mac_ready(source, settings, false));
        }
    }
}
