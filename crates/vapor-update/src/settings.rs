// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Who may update, and how: the environment opt-outs and the `[update]` table of
//! `~/.config/vapor/config.toml`.
//!
//! ```toml
//! [update]
//! mode = "auto"      # or "notify", or "off"
//! channel = "stable" # or "beta"
//! ```

use crate::install::InstallMethod;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Check in the background, download, verify, and install.
    Auto,
    /// Check in the background and say when a release is available.
    Notify,
    /// No background checks.
    Off,
}

impl Mode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "auto" => Some(Self::Auto),
            "notify" => Some(Self::Notify),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Stable,
    Beta,
}

impl Channel {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "stable" => Some(Self::Stable),
            "beta" => Some(Self::Beta),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub mode: Mode,
    pub channel: Channel,
    /// `VAPOR_DISABLE_UPDATES`: no update checks or installs at all.
    pub updates_disabled: bool,
    /// `VAPOR_DISABLE_AUTOUPDATE` or `CI`: no background checks.
    pub background_disabled: bool,
    /// The check endpoint base: `VAPOR_UPDATE_URL`, or vapor.town.
    pub base_url: String,
}

impl Settings {
    /// Reads the settings from `var` (the environment) and the text of `config.toml`.
    pub fn resolve(
        var: impl Fn(&str) -> Option<String>,
        config: Option<&str>,
        method: InstallMethod,
    ) -> Self {
        let set = |name: &str| {
            var(name).is_some_and(|v| {
                let v = v.trim();
                !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false")
            })
        };
        let table = config.map(update_table).unwrap_or_default();
        let default_mode = if method.is_package_manager() {
            Mode::Notify
        } else {
            Mode::Auto
        };
        Self {
            mode: table
                .get("mode")
                .and_then(|m| Mode::parse(m))
                .unwrap_or(default_mode),
            channel: table
                .get("channel")
                .and_then(|c| Channel::parse(c))
                .unwrap_or(Channel::Stable),
            updates_disabled: set("VAPOR_DISABLE_UPDATES"),
            background_disabled: set("VAPOR_DISABLE_AUTOUPDATE") || var("CI").is_some(),
            base_url: var("VAPOR_UPDATE_URL")
                .map(|u| u.trim().trim_end_matches('/').to_string())
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| crate::check::DEFAULT_BASE.to_string()),
        }
    }

    /// Whether `vapord` checks on its own.
    pub fn background_checks(&self) -> bool {
        !self.updates_disabled && !self.background_disabled && self.mode != Mode::Off
    }
}

/// The string keys of the `[update]` table. Only `key = "value"` lines are read; the
/// rest of the file is left to its other readers.
fn update_table(text: &str) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    let mut inside = false;
    for line in text.lines() {
        let line = line.split_once('#').map_or(line, |(l, _)| l).trim();
        if line.starts_with('[') {
            inside = line == "[update]";
            continue;
        }
        if !inside {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let value = value.trim();
            if let Some(value) = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            {
                out.insert(key.trim().to_string(), value.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn defaults_to_auto_for_script_installs_and_notify_for_package_managers() {
        let s = Settings::resolve(env(&[]), None, InstallMethod::Script);
        assert_eq!(s.mode, Mode::Auto);
        assert!(s.background_checks());
        assert_eq!(s.base_url, "https://vapor.town");
        let s = Settings::resolve(env(&[]), None, InstallMethod::Brew);
        assert_eq!(s.mode, Mode::Notify);
    }

    #[test]
    fn reads_the_update_table_and_ignores_other_tables() {
        let config = "mode = \"off\"\n[other]\nmode = \"off\"\n[update]\nmode = \"notify\" # comment\nchannel = 'beta'\n[later]\nchannel = \"stable\"\n";
        let s = Settings::resolve(env(&[]), Some(config), InstallMethod::Script);
        assert_eq!((s.mode, s.channel), (Mode::Notify, Channel::Beta));
        let s = Settings::resolve(
            env(&[]),
            Some("[update]\nmode = \"off\""),
            InstallMethod::Script,
        );
        assert!(!s.background_checks());
    }

    #[test]
    fn every_opt_out_is_honoured() {
        for pairs in [
            &[("VAPOR_DISABLE_UPDATES", "1")][..],
            &[("VAPOR_DISABLE_AUTOUPDATE", "1")][..],
            &[("CI", "true")][..],
        ] {
            let s = Settings::resolve(env(pairs), None, InstallMethod::Script);
            assert!(!s.background_checks(), "{pairs:?}");
        }
        let s = Settings::resolve(
            env(&[("VAPOR_DISABLE_UPDATES", "0")]),
            None,
            InstallMethod::Script,
        );
        assert!(s.background_checks());
        let s = Settings::resolve(
            env(&[("VAPOR_UPDATE_URL", "http://127.0.0.1:9/")]),
            None,
            InstallMethod::Script,
        );
        assert_eq!(s.base_url, "http://127.0.0.1:9");
    }
}
