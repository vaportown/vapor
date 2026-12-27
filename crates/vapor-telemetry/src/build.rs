// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What kind of build this is and how it was installed.

use std::path::Path;

/// The workspace version this build was made from.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Whether the release workflow made this build. Only those builds send: the workflow
/// sets `VAPOR_OFFICIAL_BUILD=1` for tag builds of `vaportown/vapor`, so debug, test,
/// pull request, fork, and source builds never do.
pub fn official() -> bool {
    !cfg!(debug_assertions) && option_env!("VAPOR_OFFICIAL_BUILD") == Some("1")
}

/// `stable`, `beta` for a prerelease version, or `dev` for builds the release
/// workflow did not make.
pub fn channel(official: bool) -> &'static str {
    if !official {
        "dev"
    } else if VERSION.contains('-') {
        "beta"
    } else {
        "stable"
    }
}

/// The source commit the release workflow built, shortened, or `local`.
pub fn build_id() -> &'static str {
    match option_env!("VAPOR_BUILD_COMMIT") {
        Some(sha) if sha.len() >= 12 && sha.bytes().all(|b| b.is_ascii_hexdigit()) => &sha[..12],
        _ => "local",
    }
}

/// `macos`, `linux`, or the platform's own name.
pub fn os() -> &'static str {
    std::env::consts::OS
}

/// The first two numbers of a version (`15.2.1` gives `15.2`, `6.8.0-49-generic`
/// gives `6.8`); `unknown` when there are none.
pub fn major_minor(raw: &str) -> String {
    let mut parts = raw
        .split(|c: char| !c.is_ascii_digit())
        .take_while(|p| !p.is_empty());
    match (parts.next(), parts.next()) {
        (Some(major), Some(minor)) if major.len() <= 4 && minor.len() <= 4 => {
            format!("{major}.{minor}")
        }
        (Some(major), None) if major.len() <= 4 => format!("{major}.0"),
        _ => "unknown".to_owned(),
    }
}

/// How the running executable was installed, from where it sits.
pub fn install_method(exe: Option<&Path>, official: bool) -> &'static str {
    let Some(exe) = exe else {
        return "unknown";
    };
    let path = exe.to_string_lossy().to_ascii_lowercase();
    if path.contains("/cellar/") || path.contains("/homebrew/") || path.contains("/linuxbrew/") {
        "brew"
    } else if path.contains("/node_modules/") {
        "npm"
    } else if path.contains("/site-packages/") || path.contains("/dist-packages/") {
        "pip"
    } else if official && script_receipt(exe) {
        "script"
    } else if official {
        "unknown"
    } else {
        "source"
    }
}

// Only a receipt for this binary is evidence of a script install. Keep the
// folder, timestamp, target, and receipt contents on this machine.
fn script_receipt(exe: &Path) -> bool {
    use std::io::Read;
    let Some(config) = vapor_os::paths::config_dir() else {
        return false;
    };
    let Ok(file) = vapor_os::private_file::open_regular(&config.join("install.json")) else {
        return false;
    };
    #[derive(serde::Deserialize)]
    struct Receipt {
        install_method: String,
        install_dir: std::path::PathBuf,
    }
    let Ok(receipt) = serde_json::from_reader::<_, Receipt>(file.take(8192)) else {
        return false;
    };
    receipt.install_method == "script"
        && (exe.parent() == Some(receipt.install_dir.as_path())
            || vapor_os::paths::data_dir()
                .is_some_and(|data| exe.starts_with(data.join("versions"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_builds_are_never_official() {
        assert!(!official());
        assert_eq!(channel(false), "dev");
    }

    #[test]
    fn versions_keep_major_and_minor_only() {
        assert_eq!(major_minor("15.2.1"), "15.2");
        assert_eq!(major_minor("6.8.0-49-generic"), "6.8");
        assert_eq!(major_minor("26"), "26.0");
        assert_eq!(major_minor(""), "unknown");
    }

    #[test]
    fn install_methods_come_from_the_executable_path() {
        let m = |p: &str, o| install_method(Some(Path::new(p)), o);
        assert_eq!(
            m("/opt/homebrew/Cellar/vapor/0.7.9/bin/vapor", true),
            "brew"
        );
        assert_eq!(
            m("/x/lib/node_modules/@vaportown/vapor/bin/vapor", true),
            "npm"
        );
        assert_eq!(
            m("/x/lib/python3.12/site-packages/vapor/bin/vapor", true),
            "pip"
        );
        assert_eq!(m("/home/me/.local/bin/vapor", true), "unknown");
        assert_eq!(m("/home/me/src/vapor/target/debug/vapor", false), "source");
        assert_eq!(install_method(None, true), "unknown");
    }
}
