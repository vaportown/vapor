// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local command metadata only. A working wrapper need not live in a Codex package.

use crate::host_facts::{bounded_scan, search_directories};
use serde::Serialize;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::Path;
use vapor_os::paths::Platform;
use vapor_os::process::{command_file_in, is_executable};

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    NotFoundInSearch,
    External,
    HelperMissing,
    HelperFound,
    Unknown,
}

impl Status {
    fn message(self) -> &'static str {
        match self {
            Self::NotFoundInSearch => {
                "Vapor found no Codex command on this PATH. Add Codex to PATH or install the full Codex CLI package."
            }
            Self::External => {
                "Vapor found a Codex command outside a recognized package. If you use a wrapper, check its target. If you copied only codex, install the full Codex CLI package with codex-code-mode-host."
            }
            Self::HelperMissing => {
                "The Codex package lacks an executable codex-code-mode-host. Repair the full package with the installer or package manager you used."
            }
            Self::HelperFound => {
                "The Codex package includes codex-code-mode-host. This file check cannot verify launch or sign-in."
            }
            Self::Unknown => {
                "Vapor couldn't check the Codex command. Check the directories on PATH and try again."
            }
        }
    }
}

pub(crate) fn run(json: bool) -> i32 {
    let status = bounded_scan(scan).unwrap_or(Status::Unknown);
    let message = status.message();
    if json {
        println!(
            "{}",
            serde_json::json!({
                "version": 1, "scope": "local_process", "status": status, "message": message
            })
        );
    } else {
        println!("{message}");
    }
    0
}

fn scan(path: Option<&OsStr>) -> Status {
    let Some((directories, complete)) = search_directories(path) else {
        return Status::Unknown;
    };
    for dir in directories {
        match command_file_in(&dir, "codex") {
            Some(false) => continue,
            Some(true) => return inspect(&dir).unwrap_or(Status::Unknown),
            // An earlier unexamined entry could shadow a later command.
            None => return Status::Unknown,
        }
    }
    if complete {
        Status::NotFoundInSearch
    } else {
        Status::Unknown
    }
}

fn regular(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match path.metadata() {
        Ok(file) => Ok(file.is_file().then_some(file)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

fn inspect(dir: &Path) -> io::Result<Status> {
    let (command, helper) = match Platform::current() {
        Platform::MacOs | Platform::Linux => ("codex", "codex-code-mode-host"),
        Platform::Windows => ("codex.exe", "codex-code-mode-host.exe"),
        Platform::Other => return Ok(Status::Unknown),
    };
    let command_path = dir.join(command);
    if Platform::current() == Platform::Windows && regular(&command_path)?.is_none() {
        // The command-file probe also recognizes .cmd and .bat wrappers.
        return Ok(Status::External);
    }
    let resolved = command_path.canonicalize()?;
    let Some(bin) = resolved.parent() else {
        return Ok(Status::Unknown);
    };
    let Some(root) = bin.parent() else {
        return Ok(Status::External);
    };
    if resolved.file_name() != Some(OsStr::new(command))
        || bin.file_name() != Some(OsStr::new("bin"))
        || regular(&root.join("codex-package.json"))?.is_none()
    {
        return Ok(Status::External);
    }
    // OpenAI's install context prefers a bundled resource, then the binary's
    // sibling. A same-named program farther down PATH cannot replace either.
    for location in [root.join("codex-resources").join(helper), bin.join(helper)] {
        if let Some(file) = regular(&location)? {
            return Ok(if is_executable(&file) == Some(false) {
                Status::HelperMissing
            } else {
                Status::HelperFound
            });
        }
    }
    Ok(Status::HelperMissing)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observe(dirs: &[&Path]) -> Status {
        let paths = std::env::join_paths(dirs).unwrap();
        scan(Some(&paths))
    }

    fn command(dir: &Path, name: &str) {
        let file = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        fs::hard_link(std::env::current_exe().unwrap(), file).unwrap();
    }

    #[test]
    fn missing_command_wrappers_and_incomplete_searches_are_distinct() {
        let exe = std::env::current_exe().unwrap();
        let fixture = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
        let dir = fixture.path();
        assert_eq!(observe(&[dir]), Status::NotFoundInSearch);
        assert_eq!(observe(&[dir; 65]), Status::Unknown);
        assert_eq!(scan(None), Status::Unknown);
        assert_eq!(scan(Some(OsStr::new(""))), Status::Unknown);
        command(dir, "codex");
        assert_eq!(observe(&[dir]), Status::External);
        assert_eq!(observe(&[Path::new("untrusted"), dir]), Status::Unknown);
        assert_eq!(observe(&[dir, Path::new("untrusted")]), Status::External);
    }

    #[test]
    fn inspect_only_the_first_package_and_its_own_helper_in_lookup_order() {
        let exe = std::env::current_exe().unwrap();
        let fixture = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
        let root = fixture.path();
        let bin = root.join("bin");
        let resources = root.join("codex-resources");
        fs::create_dir(&bin).unwrap();
        fs::create_dir(&resources).unwrap();
        command(&bin, "codex");
        command(root, "codex");
        command(root, "codex-code-mode-host");
        let check = || observe(&[&bin, root]);
        assert_eq!(check(), Status::External);
        fs::write(root.join("codex-package.json"), "{}").unwrap();
        assert_eq!(check(), Status::HelperMissing);
        assert_eq!(observe(&[root, &bin]), Status::External);
        command(&bin, "codex-code-mode-host");
        assert_eq!(check(), Status::HelperFound);

        if Platform::current() == Platform::Windows {
            return;
        }
        let resource = resources.join("codex-code-mode-host");
        fs::write(&resource, "not executable").unwrap();
        assert_eq!(check(), Status::HelperMissing);
        fs::remove_file(resource).unwrap();
        fs::remove_file(bin.join("codex-code-mode-host")).unwrap();
        command(&resources, "codex-code-mode-host");
        assert_eq!(check(), Status::HelperFound);
        let aliases = root.join("aliases");
        fs::create_dir(&aliases).unwrap();
        vapor_os::update::symlink(&bin.join("codex"), &aliases.join("codex")).unwrap();
        assert_eq!(observe(&[&aliases]), Status::HelperFound);
    }
}
