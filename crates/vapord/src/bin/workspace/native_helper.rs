// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Enter a platform-enforced sandbox in the isolated child before executing native plugin code.
use vapor_os::private_file;
use vapor_os::sandbox::{Confinement, Profile, exec_confined};

/// `args` is `[--protect <folder>]... <policy> <program> [<argument>...]`. The daemon
/// names, with `--protect`, its home folder and every folder it keeps files in; the
/// sandbox refuses a root that is or holds one of them, besides the home folder in the
/// password database. Nothing is read from this process's environment, which carries
/// the plugin's or job's own variables.
pub(super) fn run(args: &[String]) -> Result<(), String> {
    let mut args = args;
    let mut protected = Vec::new();
    while let [flag, folder, rest @ ..] = args
        && flag == "--protect"
    {
        protected.push(std::path::PathBuf::from(folder));
        args = rest;
    }
    let [policy, program, argv @ ..] = args else {
        return Err("missing native helper policy or executable".into());
    };
    if !matches!(policy.as_str(), "read-only" | "private-data") {
        return Err("unknown native helper policy".into());
    }
    let root = std::env::current_dir()
        .and_then(std::fs::canonicalize)
        .map_err(|e| e.to_string())?;
    if root.parent().is_none() {
        return Err("sandbox needs a package directory".into());
    }
    let data = if policy == "private-data" {
        let dir = root.join("data");
        match private_file::create_dir(&dir, false) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.to_string()),
        }
        if !std::fs::symlink_metadata(&dir)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_dir()
        {
            return Err("data must be a real package directory".into());
        }
        Some(dir)
    } else {
        None
    };
    // Plugins and trigger commands never reach the network.
    let confinement = Confinement::new(Profile::NoNetwork, &root, data.as_deref(), &protected)?;
    match exec_confined(&confinement, program, argv)? {}
}
