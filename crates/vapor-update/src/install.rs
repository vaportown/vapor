// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! How this copy of Vapor was installed: the receipt the installer writes, and the
//! signs a package manager leaves. Only an installer copy updates itself; every other
//! copy is told the command that updates it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The install methods the telemetry and update-check endpoints name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallMethod {
    Unknown,
    Source,
    Script,
    Pip,
    Brew,
    Npm,
}

impl InstallMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Script => "script",
            Self::Brew => "brew",
            Self::Npm => "npm",
            Self::Pip => "pip",
            Self::Source => "source",
            Self::Unknown => "unknown",
        }
    }

    pub fn is_package_manager(self) -> bool {
        matches!(self, Self::Brew | Self::Npm | Self::Pip)
    }

    /// The command that updates a copy this tool does not update itself.
    pub fn update_hint(self) -> &'static str {
        match self {
            Self::Script => "vapor update",
            // The formula stopped at 0.7.7.
            Self::Brew => "brew uninstall vapor && curl -fsSL https://vapor.town/install.sh | sh",
            Self::Npm => "npm update --global (the package that installed vapor)",
            Self::Pip => "pipx upgrade (or pip install --upgrade) the package that installed vapor",
            Self::Source => {
                "cargo install --git https://github.com/vaportown/vapor.git vapor vapord --force"
            }
            Self::Unknown => {
                "curl -fsSL https://raw.githubusercontent.com/vaportown/vapor/main/scripts/install.sh | sh"
            }
        }
    }

    fn from_name(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "script" => Self::Script,
            "brew" | "homebrew" => Self::Brew,
            "npm" => Self::Npm,
            "pip" | "pipx" | "uv" => Self::Pip,
            "source" | "cargo" => Self::Source,
            _ => Self::Unknown,
        }
    }
}

/// `~/.config/vapor/install.json`, written by `scripts/install.sh` and by each update.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub install_method: String,
    pub install_dir: PathBuf,
    pub version: String,
    pub target: String,
    pub installed_at: String,
    /// `linked` (release folders under the data folder) or `plain` (files in the install
    /// folder, as root or outside HOME). Receipts from before this field say nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
}

impl Receipt {
    pub fn path(config_dir: &Path) -> PathBuf {
        config_dir.join("install.json")
    }

    pub fn load(config_dir: &Path) -> Option<Self> {
        let text = std::fs::read(Self::path(config_dir)).ok()?;
        serde_json::from_slice(&text).ok()
    }

    pub fn save(&self, config_dir: &Path) -> std::io::Result<()> {
        let mut bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        bytes.push(b'\n');
        crate::write_atomic(&Self::path(config_dir), &bytes)
    }
}

/// What detection looks at.
pub struct Evidence<'a> {
    /// `VAPOR_MANAGED_BY`, set by a package that wraps Vapor.
    pub managed_by: Option<&'a str>,
    pub receipt: Option<&'a Receipt>,
    /// This program's path as it was started, and with every link resolved.
    pub exe: &'a Path,
    pub canonical_exe: &'a Path,
    /// The installer's folders: where it puts the commands, and its versions folder.
    pub install_dir: &'a Path,
    pub versions_dir: &'a Path,
}

/// How the running copy was installed.
pub fn detect(e: &Evidence<'_>) -> InstallMethod {
    if let Some(manager) = e.managed_by.filter(|m| !m.trim().is_empty()) {
        return InstallMethod::from_name(manager);
    }
    let canonical = e.canonical_exe.to_string_lossy().replace('\\', "/");
    let in_versions = e.canonical_exe.starts_with(e.versions_dir);
    if let Some(receipt) = e.receipt
        && InstallMethod::from_name(&receipt.install_method) == InstallMethod::Script
        && (in_versions || e.exe.parent() == Some(receipt.install_dir.as_path()))
    {
        return InstallMethod::Script;
    }
    const SIGNS: &[(&str, InstallMethod)] = &[
        ("/Cellar/", InstallMethod::Brew),
        ("/homebrew/", InstallMethod::Brew),
        ("/linuxbrew/", InstallMethod::Brew),
        ("/node_modules/", InstallMethod::Npm),
        ("/site-packages/", InstallMethod::Pip),
        ("/dist-packages/", InstallMethod::Pip),
        ("/pipx/", InstallMethod::Pip),
        ("/target/release/", InstallMethod::Source),
        ("/target/debug/", InstallMethod::Source),
        ("/.cargo/bin/", InstallMethod::Source),
    ];
    if let Some((_, method)) = SIGNS.iter().find(|(sign, _)| canonical.contains(sign)) {
        return *method;
    }
    // An installer copy from before the receipt: plain files in the install folder.
    if in_versions || e.exe.parent() == Some(e.install_dir) {
        return InstallMethod::Script;
    }
    InstallMethod::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detect_at(
        exe: &str,
        canonical: &str,
        managed_by: Option<&str>,
        receipt: Option<&Receipt>,
    ) -> InstallMethod {
        detect(&Evidence {
            managed_by,
            receipt,
            exe: Path::new(exe),
            canonical_exe: Path::new(canonical),
            install_dir: Path::new("/home/u/.local/bin"),
            versions_dir: Path::new("/home/u/.local/share/vapor/versions"),
        })
    }

    #[test]
    fn package_managers_are_recognised_by_where_they_put_vapor() {
        let at = |p: &str| detect_at(p, p, None, None);
        assert_eq!(
            at("/opt/homebrew/Cellar/vapor/0.8.0/bin/vapor"),
            InstallMethod::Brew
        );
        assert_eq!(
            at("/opt/linuxbrew/.linuxbrew/bin/vapor"),
            InstallMethod::Brew
        );
        assert_eq!(
            at("/usr/lib/node_modules/vapor/bin/vapor"),
            InstallMethod::Npm
        );
        assert_eq!(
            at("/home/u/.local/pipx/venvs/vapor/bin/vapor"),
            InstallMethod::Pip
        );
        assert_eq!(
            at("/home/u/src/vapor/target/release/vapor"),
            InstallMethod::Source
        );
        assert_eq!(at("/home/u/.cargo/bin/vapor"), InstallMethod::Source);
        assert_eq!(at("/usr/bin/vapor"), InstallMethod::Unknown);
        assert!(InstallMethod::Brew.is_package_manager());
        assert!(!InstallMethod::Source.is_package_manager());
    }

    #[test]
    fn the_managed_by_variable_wins_over_every_other_sign() {
        let exe = "/home/u/.local/bin/vapor";
        assert_eq!(detect_at(exe, exe, Some("npm"), None), InstallMethod::Npm);
        assert_eq!(
            detect_at(exe, exe, Some("homebrew"), None),
            InstallMethod::Brew
        );
        assert_eq!(
            detect_at(exe, exe, Some("something"), None),
            InstallMethod::Unknown
        );
        assert_eq!(detect_at(exe, exe, Some(""), None), InstallMethod::Script);
    }

    #[test]
    fn installer_copies_are_recognised_with_or_without_a_receipt() {
        let receipt = Receipt {
            install_method: "script".into(),
            install_dir: "/opt/tools".into(),
            version: "0.8.0".into(),
            target: "x86_64-unknown-linux-gnu".into(),
            installed_at: "2026-12-09T00:00:00Z".into(),
            layout: None,
        };
        // A linked install resolves into the versions folder.
        assert_eq!(
            detect_at(
                "/opt/tools/vapor",
                "/home/u/.local/share/vapor/versions/0.8.0/vapor",
                None,
                Some(&receipt)
            ),
            InstallMethod::Script
        );
        // A custom VAPOR_INSTALL_DIR named in the receipt.
        assert_eq!(
            detect_at("/opt/tools/vapor", "/opt/tools/vapor", None, Some(&receipt)),
            InstallMethod::Script
        );
        // A plain-file install from before receipts.
        let exe = "/home/u/.local/bin/vapor";
        assert_eq!(detect_at(exe, exe, None, None), InstallMethod::Script);
        // A receipt does not claim a copy somewhere else.
        assert_eq!(
            detect_at("/usr/bin/vapor", "/usr/bin/vapor", None, Some(&receipt)),
            InstallMethod::Unknown
        );
    }
}
