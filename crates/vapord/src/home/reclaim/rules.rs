// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Consider only named caches at the root of one checkout. Never take a path
//! from Git output, a project file, or a saved schedule as a deletion target.

use super::activity;
use crate::shepherd_sweep::run_git;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use vapor_os::disk::{self, Space};
use vapor_os::private_file::{directory_identity, open_regular_below};
use vapor_proto::reclaim::Project;

const UNAVAILABLE: &str = "Choose a writable Git checkout with a commit.";
const CHANGED: &str = "The checkout changed. Preview it again.";
const UNSAFE: &str = "Shepherd couldn't verify an ignored, untracked cache.";
const TAG: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Checkout {
    pub root: PathBuf,
    pub repository: PathBuf,
    pub identity: (u64, u64),
    pub shared: (u64, u64),
}

impl Checkout {
    pub fn open(project: &Project) -> Result<(Self, Space), &'static str> {
        if !project.valid() {
            return Err("Choose an absolute checkout path and an idle period of 1 to 365 days.");
        }
        let root = PathBuf::from(&project.directory);
        if root.canonicalize().as_ref().ok() != Some(&root) || root.parent().is_none() {
            return Err(UNAVAILABLE);
        }
        let space = disk::space(&root)
            .filter(|s| !s.ancestor)
            .ok_or(UNAVAILABLE)?;
        let repository = activity::repository(&root)?.ok_or(UNAVAILABLE)?;
        let shared = repository
            .symlink_metadata()
            .ok()
            .as_ref()
            .and_then(directory_identity)
            .ok_or(UNAVAILABLE)?;
        let result = run_git(
            &root,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--git-common-dir",
            ],
            deadline(),
        )
        .map_err(|_| UNAVAILABLE)?;
        if result != format!("{}\n{}\n", root.display(), repository.display()) {
            return Err(UNAVAILABLE);
        }
        Ok((
            Self {
                root,
                repository,
                identity: space.identity,
                shared,
            },
            space,
        ))
    }

    pub fn verify(&self, project: &Project) -> Result<u64, &'static str> {
        let (current, space) = Self::open(project)?;
        if self != &current {
            return Err(CHANGED);
        }
        Ok(space.available_bytes)
    }
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

#[derive(Clone, Copy)]
enum Kind {
    Cargo,
    Node,
    Python,
    Swift,
    Test,
}

pub(super) struct Rule(pub &'static str, Kind);

pub(super) const CACHES: &[Rule] = &[
    Rule("target/debug/incremental", Kind::Cargo),
    Rule("target/release/incremental", Kind::Cargo),
    Rule("node_modules/.cache", Kind::Node),
    Rule(".next/cache", Kind::Node),
    Rule(".pytest_cache", Kind::Python),
    Rule(".mypy_cache", Kind::Python),
    Rule(".ruff_cache", Kind::Python),
    Rule(".test/cache", Kind::Test),
    Rule(".build/arm64-apple-macosx/debug/ModuleCache", Kind::Swift),
    Rule(".build/arm64-apple-macosx/release/ModuleCache", Kind::Swift),
    Rule(".build/x86_64-apple-macosx/debug/ModuleCache", Kind::Swift),
    Rule(
        ".build/x86_64-apple-macosx/release/ModuleCache",
        Kind::Swift,
    ),
    Rule(
        ".build/x86_64-unknown-linux-gnu/debug/ModuleCache",
        Kind::Swift,
    ),
    Rule(
        ".build/x86_64-unknown-linux-gnu/release/ModuleCache",
        Kind::Swift,
    ),
    Rule(
        ".build/aarch64-unknown-linux-gnu/debug/ModuleCache",
        Kind::Swift,
    ),
    Rule(
        ".build/aarch64-unknown-linux-gnu/release/ModuleCache",
        Kind::Swift,
    ),
];

fn tagged(root: &Path, folder: &Path) -> bool {
    let mut header = [0; TAG.len()];
    open_regular_below(root, &folder.join("CACHEDIR.TAG"))
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok()
        && header == TAG
}

impl Rule {
    fn sibling(&self) -> PathBuf {
        let path = Path::new(self.0);
        path.with_file_name(format!(
            ".vapor-reclaim-{}",
            path.file_name().unwrap().to_string_lossy()
        ))
    }

    /// Inspect each parent before looking for markers. The descriptor walk
    /// inside vapor-os repeats the check and never follows a substituted link.
    pub fn present(&self, root: &Path) -> Result<bool, &'static str> {
        let mut path = root.to_path_buf();
        for name in Path::new(self.0).parent().unwrap() {
            path.push(name);
            match path.symlink_metadata() {
                Ok(m) if m.is_dir() => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                _ => return Err(UNSAFE),
            }
            if !path
                .join(".git")
                .symlink_metadata()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                return Err(UNSAFE);
            }
        }
        if !root
            .join(self.sibling())
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Err("Inspect the .vapor-reclaim- sibling from a prior run before retrying.");
        }
        match root.join(self.0).symlink_metadata() {
            Ok(m) if m.is_dir() => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && matches!(self.1, Kind::Test) => {
                Err("No dedicated cache here. Shepherd keeps other files in .test.")
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            _ => Err(UNSAFE),
        }
    }

    // The tag moves with the cache. A tag on its parent never covers it.
    fn has_tag(&self, root: &Path) -> bool {
        let path = Path::new(self.0);
        match root.join(path).symlink_metadata() {
            Ok(m) => m.is_dir() && tagged(root, path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => tagged(root, &self.sibling()),
            Err(_) => false,
        }
    }

    /// This check also runs while the candidate is at its staging name.
    pub fn confirm(&self, root: &Path) -> Result<(), &'static str> {
        let regular = |name: &str| open_regular_below(root, Path::new(name)).is_ok();
        let recognized = match self.1 {
            Kind::Cargo => regular("Cargo.toml") && tagged(root, Path::new("target")),
            Kind::Node => {
                regular("package.json")
                    && [
                        "bun.lock",
                        "bun.lockb",
                        "package-lock.json",
                        "pnpm-lock.yaml",
                        "yarn.lock",
                    ]
                    .iter()
                    .any(|p| regular(p))
            }
            Kind::Swift => regular("Package.swift") && regular(".build/build.db"),
            Kind::Python => regular("pyproject.toml") && self.has_tag(root),
            Kind::Test if !self.has_tag(root) => {
                return Err("A test cache needs its own valid .test/cache/CACHEDIR.TAG.");
            }
            Kind::Test => true,
        };
        if !recognized {
            return Err("The project or cache marker is missing.");
        }
        let end = deadline();
        let name = format!("{}/", self.0);
        if run_git(root, &["check-ignore", "--no-index", "--", &name], end).map_err(|_| UNSAFE)?
            != format!("{name}\n")
        {
            return Err(UNSAFE);
        }
        // Include staged additions and files removed from the index but kept
        // in HEAD. A case-only difference matters on a case-insensitive volume.
        let pathspec = format!(":(icase,literal){}", self.0);
        let staged = format!(":(icase,literal){}", self.sibling().display());
        if !run_git(
            root,
            &[
                "ls-files",
                "-z",
                "--with-tree=HEAD",
                "--",
                &pathspec,
                &staged,
            ],
            end,
        )
        .map_err(|_| UNSAFE)?
        .is_empty()
        {
            return Err("Git tracks files at the cache or staging path.");
        }
        Ok(())
    }
}
