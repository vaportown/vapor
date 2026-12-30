// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The platform half of installing a new Vapor release: which release archive fits this
//! build, symbolic links swapped in one step, and replacing this process with a new
//! program.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// Resolve only the installer's release folders. A standalone program may
/// intentionally keep helpers beside a link in a different directory.
pub fn release_program(versions: &Path, program: &Path) -> Option<PathBuf> {
    let versions = versions.canonicalize().ok()?;
    let program = program.canonicalize().ok()?;
    (program.parent()?.parent()? == versions).then_some(program)
}

/// On macOS current_exe can name the link through `current`. Resolve it once
/// when the process marks its release, before looking up any sibling helpers.
pub fn running_program() -> io::Result<PathBuf> {
    static PROGRAM: OnceLock<PathBuf> = OnceLock::new();
    if let Some(program) = PROGRAM.get() {
        return Ok(program.clone());
    }
    let exe = std::env::current_exe()?;
    Ok(PROGRAM
        .get_or_init(|| {
            crate::paths::Folders::current()
                .and_then(|folders| release_program(&folders.data.join("versions"), &exe))
                .unwrap_or(exe)
        })
        .clone())
}

/// The release archive target this program was built as, the name the release workflow
/// gives its archive (`aarch64-apple-darwin`, `x86_64-unknown-linux-gnu`, and so on).
/// `None` for a build no release archive matches.
pub fn release_target() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("aarch64-apple-darwin")
    } else if cfg!(all(
        target_os = "linux",
        target_arch = "x86_64",
        target_env = "musl"
    )) {
        Some("x86_64-unknown-linux-musl")
    } else if cfg!(all(
        target_os = "linux",
        target_arch = "x86_64",
        target_env = "gnu"
    )) {
        Some("x86_64-unknown-linux-gnu")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("aarch64-unknown-linux-musl")
    } else {
        None
    }
}

/// CPU features used when choosing between baseline and optimized binaries.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Cpu {
    Arm64,
    X64 {
        sse42: bool,
        popcnt: bool,
        avx: bool,
        avx2: bool,
    },
    Other,
}

impl Cpu {
    pub fn current() -> Self {
        #[cfg(target_arch = "x86_64")]
        {
            Self::X64 {
                sse42: std::is_x86_feature_detected!("sse4.2"),
                popcnt: std::is_x86_feature_detected!("popcnt"),
                avx: std::is_x86_feature_detected!("avx"),
                avx2: std::is_x86_feature_detected!("avx2"),
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        if cfg!(target_arch = "aarch64") {
            Self::Arm64
        } else {
            Self::Other
        }
    }
}

/// Loader required by a dynamically linked Linux program.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum LinuxLibc {
    Gnu,
    Musl,
}

/// A static Vapor binary can run on either kind of host. Check the dynamic
/// loader itself before installing another program that depends on it.
pub fn linux_libc() -> Option<LinuxLibc> {
    if crate::paths::Platform::current() != crate::paths::Platform::Linux {
        return None;
    }
    linux_loader(std::env::consts::ARCH, |path| Path::new(path).is_file())
}

fn linux_loader(arch: &str, exists: impl Fn(&str) -> bool) -> Option<LinuxLibc> {
    let (gnu, musl) = match arch {
        "x86_64" => ("/lib64/ld-linux-x86-64.so.2", "/lib/ld-musl-x86_64.so.1"),
        "aarch64" => ("/lib/ld-linux-aarch64.so.1", "/lib/ld-musl-aarch64.so.1"),
        _ => return None,
    };
    // Alpine may provide a glibc compatibility loader as well as musl.
    if exists("/etc/alpine-release") && exists(musl) {
        Some(LinuxLibc::Musl)
    } else if exists(gnu) {
        Some(LinuxLibc::Gnu)
    } else {
        exists(musl).then_some(LinuxLibc::Musl)
    }
}

/// Creates a symbolic link at `link` that points to `target`.
pub fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(not(unix))]
    {
        let _ = (target, link);
        Err(crate::unsupported("creating a symbolic link"))
    }
}

/// Points `link` at `target` in one step: a new link is made beside it under a private
/// name, then renamed over `link`. A reader sees the old link or the new one, never no
/// link. A file already at `link` is replaced the same way, and a process running it
/// keeps its own copy.
pub fn replace_with_symlink(target: &Path, link: &Path) -> io::Result<()> {
    let name = link
        .file_name()
        .ok_or_else(|| io::Error::other("a link needs a file name"))?
        .to_string_lossy();
    let parent = link.parent().unwrap_or_else(|| Path::new("."));
    let staged = parent.join(format!(".{name}.swap.{}", std::process::id()));
    let _ = std::fs::remove_file(&staged);
    symlink(target, &staged)?;
    std::fs::rename(&staged, link).inspect_err(|_| {
        let _ = std::fs::remove_file(&staged);
    })
}

/// Waits for an exclusive `flock(2)` lock on `file`, the lock `scripts/install.sh` takes
/// with `flock`, Perl, or Python on the same file. Closing the file releases it.
pub fn lock_exclusive(file: &std::fs::File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        loop {
            // SAFETY: the descriptor belongs to `file`, which outlives the call.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Err(crate::unsupported("locking a file"))
    }
}

/// Whether this process runs as the superuser. `None` where the platform cannot tell.
pub fn is_root() -> Option<bool> {
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no preconditions.
        Some(unsafe { libc::geteuid() } == 0)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Starts the next release of a daemon in its own place, as [`exec`] does. The new program gets
/// the standard streams, and no other file that this one has open. Until it takes the signal that
/// asks for a restart ([`crate::service::restart_in_place`]), it ignores it. With `end_group`, the
/// rest of this process's group is asked to end first, as launchd does it when a daemon has ended.
/// Returns only when the start fails, with the reason.
pub fn start_over(command: &mut Command, end_group: bool) -> io::Error {
    #[cfg(unix)]
    {
        if end_group {
            end_rest_of_group();
        }
        close_files_on_exec();
        // SAFETY: this changes only how this process and the next program take one signal.
        unsafe { libc::signal(libc::SIGUSR2, libc::SIG_IGN) };
    }
    #[cfg(not(unix))]
    let _ = end_group;
    exec(command)
}

/// Asks the other programs in the group that this process leads to end.
#[cfg(unix)]
fn end_rest_of_group() {
    // SAFETY: these calls take plain integers. They change only how this process takes one signal.
    unsafe {
        let own = libc::getpid();
        // For process 1, the call below would mean every program.
        if own > 1 && libc::getpgrp() == own {
            libc::signal(libc::SIGTERM, libc::SIG_IGN);
            libc::killpg(own, libc::SIGTERM);
            // The next program would ignore it, too.
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
        }
    }
}

/// Rust opens files so that the next program doesn't get them. The system and libraries don't
/// always do that.
#[cfg(unix)]
fn close_files_on_exec() {
    let open: Vec<libc::c_int> = std::fs::read_dir("/dev/fd")
        .into_iter()
        .flatten()
        .filter_map(|file| file.ok()?.file_name().to_str()?.parse::<libc::c_int>().ok())
        .filter(|file| *file > libc::STDERR_FILENO)
        .collect();
    for file in open {
        // SAFETY: this sets one flag, or fails when another thread has closed the file.
        unsafe { libc::fcntl(file, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
}

/// Replaces this process with `command`, keeping its process id. Returns only when that
/// fails, with the reason.
pub fn exec(command: &mut Command) -> io::Error {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.exec()
    }
    #[cfg(not(unix))]
    {
        let _ = command;
        crate::unsupported("replacing this process")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_matches_the_current_architecture() {
        match Cpu::current() {
            Cpu::Arm64 => assert_eq!(std::env::consts::ARCH, "aarch64"),
            Cpu::X64 { .. } => assert_eq!(std::env::consts::ARCH, "x86_64"),
            Cpu::Other => assert!(!matches!(std::env::consts::ARCH, "aarch64" | "x86_64")),
        }
    }

    #[test]
    fn select_the_runtime_loader_independently_of_vapors_build() {
        for arch in ["aarch64", "x86_64"] {
            assert_eq!(
                linux_loader(arch, |p| p.contains("musl")),
                Some(LinuxLibc::Musl)
            );
            assert_eq!(
                linux_loader(arch, |p| p.contains("ld-linux")),
                Some(LinuxLibc::Gnu)
            );
            assert_eq!(linux_loader(arch, |_| true), Some(LinuxLibc::Musl));
            assert_eq!(linux_loader(arch, |_| false), None);
        }
    }

    #[test]
    fn this_build_names_a_release_target_on_the_released_platforms() {
        let target = release_target();
        if cfg!(any(
            all(target_os = "macos", target_arch = "aarch64"),
            target_os = "linux"
        )) {
            assert!(target.is_some());
        }
    }

    #[test]
    fn a_held_lock_blocks_a_second_holder_until_it_is_released() {
        let path = std::env::temp_dir().join(format!("vapor-os-lock-{}", std::process::id()));
        let first = std::fs::File::create(&path).unwrap();
        lock_exclusive(&first).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = {
            let path = path.clone();
            std::thread::spawn(move || {
                let second = std::fs::File::open(&path).unwrap();
                lock_exclusive(&second).unwrap();
                tx.send(()).unwrap();
            })
        };
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(50))
                .is_err()
        );
        drop(first);
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        waiter.join().unwrap();
        let _ = std::fs::remove_file(path);
        assert!(is_root().is_some() || !cfg!(unix));
    }

    #[test]
    fn a_swapped_link_points_at_the_new_target_and_leaves_no_staged_name() {
        let dir = std::env::temp_dir().join(format!("vapor-os-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::create_dir_all(dir.join("b")).unwrap();
        let link = dir.join("current");
        replace_with_symlink(Path::new("a"), &link).unwrap();
        let exe = link.join("vapor");
        std::fs::write(&exe, "old").unwrap();
        let old = release_program(&dir, &exe).unwrap();
        assert_eq!(release_program(&dir.join("a"), &exe), None);
        assert_eq!(std::fs::read_link(&link).unwrap(), Path::new("a"));
        replace_with_symlink(Path::new("b"), &link).unwrap();
        std::fs::write(&exe, "new").unwrap();
        assert_eq!(std::fs::read(old).unwrap(), b"old");
        assert_eq!(std::fs::read(exe).unwrap(), b"new");
        assert_eq!(std::fs::read_link(&link).unwrap(), Path::new("b"));
        // A plain file at the name is replaced too.
        let file = dir.join("vapor");
        std::fs::write(&file, b"old").unwrap();
        replace_with_symlink(&dir.join("b"), &file).unwrap();
        assert!(
            std::fs::symlink_metadata(&file)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.starts_with('.'))
            .collect();
        assert!(names.is_empty(), "{names:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
