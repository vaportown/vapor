// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Confining a helper under a named profile before it runs.
//!
//! A helper process calls [`exec_confined`] on itself: it closes every descriptor but its
//! three standard streams, confines itself, and replaces itself with the program. When a
//! step fails, the program never runs and the error comes back; a helper is never left
//! running unconfined.
//!
//! Every profile reads only the helper's own folder and the system's libraries and writes
//! only the one writable folder it is given (if any). No profile lets the helper fork, so
//! it cannot run a second process beside itself. It can replace itself by `exec`
//! with any program it can read (on Linux that includes a file it wrote in its writable
//! folder); the new program keeps the same confinement and cannot widen it.
//! [`Profile::NoNetwork`] opens no socket. [`Profile::NetworkClient`] may connect out over
//! TCP and UDP but may not bind or listen; it is refused until CI has qualified it
//! ([`NETWORK_CLIENT_QUALIFIED`]).
//!
//! - macOS: `sandbox-exec` with a Seatbelt profile.
//! - Linux on x86-64 and ARM64: Landlock for files, with a seccomp filter that allows a
//!   fixed list of system calls.
//! - Anywhere else: refused.

use std::convert::Infallible;
use std::path::{Path, PathBuf};

/// Whether [`Profile::NetworkClient`] may be used. It stays off until a CI qualification
/// shows, on each platform, that a helper under it cannot bind, listen, write outside its
/// folder, or start a second process; until then [`Confinement::new`] and
/// [`exec_confined`] both refuse it.
///
/// That qualification must also answer whether a network client may reach loopback
/// addresses. As written, both platforms allow it (`remote ip "*:*"` on macOS, any
/// `AF_INET` or `AF_INET6` address on Linux), so a helper could reach the daemon's
/// loopback port or any other local service.
pub const NETWORK_CLIENT_QUALIFIED: bool = false;

/// The error for a profile that is not qualified yet.
const NOT_QUALIFIED: &str = "the network_client sandbox profile is not qualified yet";

/// Refuses a profile whose switch is off.
fn qualified(profile: Profile) -> Result<(), String> {
    if profile == Profile::NetworkClient && !NETWORK_CLIENT_QUALIFIED {
        return Err(NOT_QUALIFIED.into());
    }
    Ok(())
}

/// What a confined helper may do beyond reading its folder and writing its writable one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    /// No network at all.
    NoNetwork,
    /// Outbound TCP and UDP connections only; no binding or listening.
    NetworkClient,
}

impl Profile {
    /// The profile's name in settings and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoNetwork => "no_network",
            Self::NetworkClient => "network_client",
        }
    }
}

/// Where a confined helper may read and write, verified when it is made.
#[derive(Clone, Debug)]
pub struct Confinement {
    profile: Profile,
    root: PathBuf,
    writable: Option<PathBuf>,
}

impl Confinement {
    /// A confinement under `profile` that reads `root` and writes only `writable`.
    ///
    /// `root` must be an absolute path to a folder that exists; it is resolved, so
    /// `/usr/..` is refused as `/`. The resolved root may not be `/`, the root of a
    /// volume (on macOS, `/System/Volumes/Data` and the other volume-group folders by
    /// name), or a protected folder or a folder above one. `writable`, when given, must be
    /// an absolute path, not a link, to a folder that exists strictly inside the resolved
    /// root. A profile that is not qualified yet is refused.
    ///
    /// The protected folders are the union of two sources, and nothing is read from
    /// this process's environment, which a helper's caller sets:
    /// - `given`: the folders the program that starts the helper names, absolute paths
    ///   (Vapor's daemon passes its home folder and every folder it keeps files in);
    /// - the home folder in the password database for this process's real user id
    ///   ([`paths::account_home`](crate::paths::account_home)), with Vapor's state folder
    ///   under it ([`Folders::for_home`](crate::paths::Folders::for_home), no XDG
    ///   variable), when the database has an entry.
    ///
    /// When neither source names a folder, every confinement is refused.
    pub fn new(
        profile: Profile,
        root: &Path,
        writable: Option<&Path>,
        given: &[PathBuf],
    ) -> Result<Self, String> {
        let protected = protected_folders(crate::paths::account_home(), given)?;
        Self::within(profile, root, writable, &protected)
    }

    /// [`Confinement::new`] with the folders a root may not be or contain passed in.
    fn within(
        profile: Profile,
        root: &Path,
        writable: Option<&Path>,
        protected: &[PathBuf],
    ) -> Result<Self, String> {
        qualified(profile)?;
        if !root.is_absolute() {
            return Err("sandbox needs an absolute folder".into());
        }
        let root = std::fs::canonicalize(root).map_err(|e| format!("sandbox folder: {e}"))?;
        if root.parent().is_none() || !root.is_dir() {
            return Err("sandbox needs a folder of its own".into());
        }
        if is_volume_root(&root) || is_volume_group_folder(&root) {
            return Err("sandbox folder is the root of a volume".into());
        }
        // On macOS the data volume's folders are also reached under its mount point
        // (`/System/Volumes/Data/Users` is `/Users`); judge a root in both forms.
        let firmlinked = root
            .strip_prefix(DATA_VOLUME)
            .ok()
            .map(|rest| Path::new("/").join(rest));
        for folder in protected {
            let folder = resolve_existing(folder);
            if folder.starts_with(&root)
                || firmlinked.as_ref().is_some_and(|r| folder.starts_with(r))
            {
                return Err("sandbox folder holds the home or Vapor state folder".into());
            }
        }
        let writable = match writable {
            None => None,
            Some(dir) => {
                if !dir.is_absolute() {
                    return Err("the sandbox's writable folder must be an absolute path".into());
                }
                // The name itself first: a link there is refused wherever it leads.
                let named = std::fs::symlink_metadata(dir)
                    .map_err(|e| format!("sandbox writable folder: {e}"))?;
                if named.file_type().is_symlink() {
                    return Err("the sandbox's writable folder is a link".into());
                }
                let dir = std::fs::canonicalize(dir)
                    .map_err(|e| format!("sandbox writable folder: {e}"))?;
                if !dir.is_dir() || dir == root || !dir.starts_with(&root) {
                    return Err("the sandbox's writable folder must be a folder inside it".into());
                }
                Some(dir)
            }
        };
        Ok(Self {
            profile,
            root,
            writable,
        })
    }

    pub fn profile(&self) -> Profile {
        self.profile
    }

    /// The resolved folder the helper reads.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The resolved folder the helper may write in, if any.
    pub fn writable(&self) -> Option<&Path> {
        self.writable.as_deref()
    }
}

/// Where macOS mounts the data volume whose folders appear at `/Users`, `/private`, and
/// the rest. The path is only a name to compare with, on every platform.
const DATA_VOLUME: &str = "/System/Volumes/Data";

/// The folders a sandbox root may not be or contain: `given`, and `home` with Vapor's
/// state folder under it. With neither, everything is refused: a guard that cannot be
/// held is not skipped.
fn protected_folders(home: Option<PathBuf>, given: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    if let Some(relative) = given.iter().find(|p| !p.is_absolute()) {
        return Err(format!(
            "sandbox protected folder is not absolute: {}",
            relative.display()
        ));
    }
    if home.is_none() && given.is_empty() {
        return Err("sandbox cannot learn this user's home folder".into());
    }
    let mut protected = given.to_vec();
    if let Some(home) = home {
        let state =
            crate::paths::Folders::for_home(crate::paths::Platform::current(), &home, Path::exists)
                .map(|f| f.state);
        protected.extend(std::iter::once(home).chain(state));
    }
    Ok(protected)
}

/// `path` with its nearest existing ancestor resolved and the rest appended, so a
/// folder that does not exist yet compares in the same form as a resolved root.
fn resolve_existing(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = path;
    loop {
        if let Ok(resolved) = std::fs::canonicalize(at) {
            return rest.iter().rev().fold(resolved, |p, name| p.join(name));
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                at = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// `/System/Volumes` or a folder directly in it: macOS's volume-group mount points,
/// which share a device with their parent on APFS and so pass [`is_volume_root`].
fn is_volume_group_folder(dir: &Path) -> bool {
    let volumes = Path::new("/System/Volumes");
    dir == volumes || dir.parent() == Some(volumes)
}

/// Whether `dir` is the root of a mounted volume: its parent is on another device.
fn is_volume_root(dir: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Some(parent) = dir.parent() else {
            return true;
        };
        match (std::fs::metadata(dir), std::fs::metadata(parent)) {
            (Ok(dir), Ok(parent)) => dir.dev() != parent.dev(),
            // Unknown is refused.
            _ => true,
        }
    }
    #[cfg(not(unix))]
    {
        // No profile can be applied here: exec_confined refuses every confinement.
        let _ = dir;
        false
    }
}

/// Confines this process as `confinement` says and replaces it with `program` and
/// `args`. Returns only when that failed, with the reason; the program has not run.
pub fn exec_confined(
    confinement: &Confinement,
    program: &str,
    args: &[String],
) -> Result<Infallible, String> {
    // Refused when the confinement was made, and again here before anything is changed.
    qualified(confinement.profile)?;
    platform::exec(confinement, program, args)
}

/// The Seatbelt profile for `profile`, with a rule for the `DATA` parameter when the
/// helper has a writable folder. `PACKAGE` names the helper's folder.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn seatbelt(profile: Profile, writable: bool) -> String {
    let mut text = String::from(
        r#"(version 1)
(deny default)
(import "dyld-support.sb")
(allow syscall*)
(allow process-exec)
(allow sysctl-read)
(allow file-read-metadata)
(allow file-read* file-map-executable (subpath "/System") (subpath "/usr/lib") (subpath "/usr/bin")
                  (subpath "/bin") (literal "/dev/null") (literal "/dev/urandom") (subpath (param "PACKAGE")))
(allow file-write* (literal "/dev/null"))
"#,
    );
    if profile == Profile::NetworkClient {
        text.push_str(
            r#"(allow network-outbound (remote ip "*:*"))
(allow mach-lookup (global-name "com.apple.dnssd.service"))
(allow file-read* (literal "/private/etc/hosts") (literal "/private/etc/resolv.conf") (literal "/private/var/run/resolv.conf"))
"#,
        );
    }
    if writable {
        text.push_str("(allow file-write* (subpath (param \"DATA\")))\n");
    }
    text
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{Confinement, Infallible, seatbelt};
    use std::os::unix::process::CommandExt;

    pub(super) fn exec(
        confinement: &Confinement,
        program: &str,
        args: &[String],
    ) -> Result<Infallible, String> {
        // A descriptor inherited from the daemon must never outlive the sandbox bootstrap.
        // Darwin exposes the current process's open descriptors through /dev/fd.
        for entry in std::fs::read_dir("/dev/fd").map_err(|e| e.to_string())? {
            let name = entry.map_err(|e| e.to_string())?.file_name();
            if let Some(fd) = name
                .to_str()
                .and_then(|s| s.parse::<i32>().ok())
                .filter(|fd| *fd > 2)
            {
                // SAFETY: fcntl sets a descriptor flag and has no pointer arguments.
                if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
                    let error = std::io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::EBADF) {
                        return Err(error.to_string());
                    }
                }
            }
        }
        let profile = seatbelt(confinement.profile, confinement.writable.is_some());
        let mut cmd = std::process::Command::new("/usr/bin/sandbox-exec");
        cmd.arg("-D").arg(format!(
            "PACKAGE={}",
            confinement.root.to_str().ok_or("invalid package path")?
        ));
        if let Some(data) = &confinement.writable {
            cmd.arg("-D").arg(format!(
                "DATA={}",
                data.to_str().ok_or("invalid data path")?
            ));
        }
        // `--` ends sandbox-exec's options, so a program name that begins with a dash cannot
        // set a sandbox parameter.
        Err(cmd
            .args(["-p", &profile, "--", program])
            .args(args)
            .exec()
            .to_string())
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{Confinement, Infallible, Profile};
    use std::path::Path;

    pub(super) fn exec(
        confinement: &Confinement,
        program: &str,
        args: &[String],
    ) -> Result<Infallible, String> {
        use landlock::{
            ABI, Access, AccessFs, CompatLevel, Compatible, PathBeneath, PathFd, Ruleset,
            RulesetAttr, RulesetCreatedAttr, RulesetStatus,
        };
        use std::os::unix::{fs::OpenOptionsExt, process::CommandExt};
        let abi = ABI::V3;
        let ro = AccessFs::from_read(abi);
        let mut rules = Ruleset::default()
            .set_compatibility(CompatLevel::HardRequirement)
            .handle_access(AccessFs::from_all(abi))
            .map_err(|e| e.to_string())?
            .create()
            .map_err(|e| e.to_string())?;
        let resolver: &[&Path] = match confinement.profile {
            Profile::NoNetwork => &[],
            Profile::NetworkClient => &[
                Path::new("/etc/hosts"),
                Path::new("/etc/resolv.conf"),
                Path::new("/etc/nsswitch.conf"),
            ],
        };
        for path in [
            confinement.root.as_path(),
            Path::new("/usr/bin"),
            Path::new("/bin"),
            Path::new("/lib"),
            Path::new("/lib64"),
            Path::new("/usr/lib"),
            Path::new("/usr/lib64"),
            Path::new("/usr/share/locale"),
            Path::new("/usr/share/zoneinfo"),
            Path::new("/etc/ld.so.cache"),
            Path::new("/dev/null"),
            Path::new("/dev/urandom"),
        ]
        .into_iter()
        .chain(resolver.iter().copied())
        {
            if !path.exists() {
                continue;
            }
            let access = if path.is_dir() {
                ro
            } else if path == Path::new("/dev/null") {
                AccessFs::ReadFile | AccessFs::WriteFile
            } else {
                AccessFs::ReadFile.into()
            };
            rules = rules
                .add_rule(PathBeneath::new(
                    PathFd::new(path).map_err(|e| e.to_string())?,
                    access,
                ))
                .map_err(|e| e.to_string())?;
        }
        if let Some(dir) = &confinement.writable {
            let fd = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(dir)
                .map_err(|e| e.to_string())?;
            let writable = ro
                | AccessFs::WriteFile
                | AccessFs::Truncate
                | AccessFs::RemoveFile
                | AccessFs::RemoveDir
                | AccessFs::MakeDir
                | AccessFs::MakeReg
                | AccessFs::Refer;
            rules = rules
                .add_rule(PathBeneath::new(fd, writable))
                .map_err(|e| e.to_string())?;
        }
        let status = rules
            .restrict_self()
            .map_err(|e| format!("Landlock confinement unavailable: {e}"))?;
        if status.ruleset != RulesetStatus::FullyEnforced {
            return Err("Landlock confinement unavailable".into());
        }
        // The program receives only the three pipes owned by its parent.
        if unsafe { libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32) } != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        seccomp::restrict(confinement.profile)?;
        Err(std::process::Command::new(program)
            .args(args)
            .exec()
            .to_string())
    }

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    pub(super) mod seccomp {
        use super::Profile;
        use libc::*;
        use seccompiler::{
            BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition,
            SeccompFilter, SeccompRule,
        };
        use std::collections::BTreeMap;

        /// The system calls a helper under `profile` may make, with the rules that narrow
        /// some of them. Every other call fails with `EPERM`.
        pub(crate) fn allowed(profile: Profile) -> Result<BTreeMap<i64, Vec<SeccompRule>>, String> {
            // Positive list for ordinary dynamically linked compute/file helpers. Network, process tracing,
            // signal delivery to peers, session escape and new kernel interfaces stay closed.
            let calls = [
                SYS_read,
                SYS_write,
                SYS_readv,
                SYS_writev,
                SYS_close,
                SYS_fstat,
                SYS_newfstatat,
                SYS_statx,
                SYS_lseek,
                SYS_pread64,
                SYS_pwrite64,
                SYS_openat,
                SYS_faccessat,
                SYS_faccessat2,
                SYS_getdents64,
                SYS_readlinkat,
                SYS_mkdirat,
                SYS_unlinkat,
                SYS_renameat,
                SYS_renameat2,
                SYS_ftruncate,
                SYS_fsync,
                SYS_fdatasync,
                SYS_copy_file_range,
                SYS_getcwd,
                SYS_chdir,
                SYS_fchdir,
                SYS_dup,
                SYS_dup3,
                SYS_fcntl,
                SYS_pipe2,
                SYS_ppoll,
                SYS_pselect6,
                SYS_mmap,
                SYS_munmap,
                SYS_mremap,
                SYS_mprotect,
                SYS_madvise,
                SYS_brk,
                SYS_rt_sigaction,
                SYS_rt_sigprocmask,
                SYS_rt_sigreturn,
                SYS_sigaltstack,
                SYS_exit,
                SYS_exit_group,
                SYS_execve,
                SYS_set_tid_address,
                SYS_set_robust_list,
                SYS_rseq,
                SYS_futex,
                SYS_sched_yield,
                SYS_sched_getaffinity,
                SYS_clock_gettime,
                SYS_clock_nanosleep,
                SYS_nanosleep,
                SYS_gettimeofday,
                SYS_getrandom,
                SYS_uname,
                SYS_sysinfo,
                SYS_getpid,
                SYS_getppid,
                SYS_gettid,
                SYS_getuid,
                SYS_geteuid,
                SYS_getgid,
                SYS_getegid,
                SYS_getgroups,
                SYS_getpgid,
                SYS_wait4,
                SYS_getrlimit,
                SYS_umask,
                SYS_times,
                #[cfg(target_arch = "x86_64")]
                SYS_arch_prctl,
                #[cfg(target_arch = "x86_64")]
                SYS_open,
                #[cfg(target_arch = "x86_64")]
                SYS_stat,
                #[cfg(target_arch = "x86_64")]
                SYS_lstat,
                #[cfg(target_arch = "x86_64")]
                SYS_access,
                #[cfg(target_arch = "x86_64")]
                SYS_readlink,
                #[cfg(target_arch = "x86_64")]
                SYS_dup2,
                #[cfg(target_arch = "x86_64")]
                SYS_pipe,
                #[cfg(target_arch = "x86_64")]
                SYS_poll,
                #[cfg(target_arch = "x86_64")]
                SYS_select,
                #[cfg(target_arch = "x86_64")]
                SYS_getpgrp,
                #[cfg(target_arch = "x86_64")]
                SYS_time,
                #[cfg(target_arch = "x86_64")]
                SYS_mkdir,
                #[cfg(target_arch = "x86_64")]
                SYS_unlink,
                #[cfg(target_arch = "x86_64")]
                SYS_rename,
            ];
            // Sockets for IPv4 and IPv6 only (narrowed below), connected out. bind, listen,
            // and accept stay closed.
            let client: &[i64] = match profile {
                Profile::NoNetwork => &[],
                Profile::NetworkClient => &[
                    SYS_socket,
                    SYS_connect,
                    SYS_sendto,
                    SYS_recvfrom,
                    SYS_sendmsg,
                    SYS_recvmsg,
                    SYS_getsockopt,
                    SYS_setsockopt,
                    SYS_getsockname,
                    SYS_getpeername,
                    SYS_shutdown,
                ],
            };
            let mut allowed: BTreeMap<i64, Vec<SeccompRule>> = calls
                .into_iter()
                .chain(client.iter().copied())
                .map(|n| (n, vec![]))
                .collect();
            let equals = |index, value| {
                SeccompCondition::new(index, SeccompCmpArgLen::Qword, SeccompCmpOp::Eq, value)
                    .map_err(|e| e.to_string())
            };
            // libc uses prlimit64 to read its own process limits. Restrict both the target PID
            // and the optional update pointer so a helper cannot change any process's limits.
            let own_limits =
                SeccompRule::new(vec![equals(0, 0)?, equals(2, 0)?]).map_err(|e| e.to_string())?;
            allowed.insert(SYS_prlimit64, vec![own_limits]);
            if let Some(rules) = allowed.get_mut(&SYS_socket) {
                for family in [AF_INET, AF_INET6] {
                    rules.push(
                        SeccompRule::new(vec![equals(0, family as u64)?])
                            .map_err(|e| e.to_string())?,
                    );
                }
            }
            Ok(allowed)
        }

        pub(super) fn restrict(profile: Profile) -> Result<(), String> {
            let target = std::env::consts::ARCH
                .try_into()
                .map_err(|_| "unsupported seccomp ABI")?;
            let filter: BpfProgram = SeccompFilter::new(
                allowed(profile)?,
                SeccompAction::Errno(EPERM as u32),
                SeccompAction::Allow,
                target,
            )
            .map_err(|e| e.to_string())?
            .try_into()
            .map_err(|e: seccompiler::BackendError| e.to_string())?;
            seccompiler::apply_filter(&filter).map_err(|e| e.to_string())
        }
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    mod seccomp {
        pub(super) fn restrict(_: super::Profile) -> Result<(), String> {
            Err("unsupported native sandbox architecture".into())
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod platform {
    use super::{Confinement, Infallible};

    pub(super) fn exec(_: &Confinement, _: &str, _: &[String]) -> Result<Infallible, String> {
        Err("native sandbox unavailable on this OS".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Seatbelt profile the plugin sandbox has used, byte for byte.
    const PLUGIN_PROFILE: &str = r#"(version 1)
(deny default)
(import "dyld-support.sb")
(allow syscall*)
(allow process-exec)
(allow sysctl-read)
(allow file-read-metadata)
(allow file-read* file-map-executable (subpath "/System") (subpath "/usr/lib") (subpath "/usr/bin")
                  (subpath "/bin") (literal "/dev/null") (literal "/dev/urandom") (subpath (param "PACKAGE")))
(allow file-write* (literal "/dev/null"))
"#;

    #[test]
    fn no_network_is_the_plugin_sandbox_profile_unchanged() {
        assert_eq!(seatbelt(Profile::NoNetwork, false), PLUGIN_PROFILE);
        assert_eq!(
            seatbelt(Profile::NoNetwork, true),
            format!("{PLUGIN_PROFILE}(allow file-write* (subpath (param \"DATA\")))\n")
        );
    }

    #[test]
    fn network_client_adds_only_outbound_connections_and_name_lookup() {
        let base = seatbelt(Profile::NoNetwork, true);
        let client = seatbelt(Profile::NetworkClient, true);
        let added: Vec<&str> = client
            .lines()
            .filter(|line| !base.lines().any(|b| b == *line))
            .collect();
        assert_eq!(added.len(), 3, "{added:?}");
        assert!(added[0].starts_with("(allow network-outbound "));
        assert!(added[1].starts_with("(allow mach-lookup "));
        assert!(added[2].starts_with("(allow file-read* "));
        for profile in [Profile::NoNetwork, Profile::NetworkClient] {
            let text = seatbelt(profile, true);
            // Neither profile may start a process, bind, or listen.
            for denied in [
                "process-fork",
                "network-bind",
                "network-inbound",
                "network*",
            ] {
                assert!(
                    !text.contains(denied),
                    "{} allows {denied}",
                    profile.as_str()
                );
            }
        }
        assert!(!seatbelt(Profile::NoNetwork, true).contains("network"));
    }

    /// A temporary folder holding a helper folder `root` and a folder beside it.
    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn temp(label: &str) -> Temp {
        let dir =
            std::env::temp_dir().join(format!("vapor-os-sandbox-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("root/data")).unwrap();
        std::fs::create_dir_all(dir.join("beside")).unwrap();
        std::fs::write(dir.join("root/file"), "x").unwrap();
        Temp(dir)
    }

    // These build confinements only. None calls exec_confined, so a broken check fails
    // the test instead of replacing the test process.
    #[test]
    fn a_root_that_is_relative_missing_or_resolves_to_slash_is_refused() {
        let t = temp("root");
        for root in ["/", "/usr/..", "relative/folder", ""] {
            let made = Confinement::within(Profile::NoNetwork, Path::new(root), None, &[]);
            assert!(made.is_err(), "{root:?} was accepted");
        }
        let missing = t.0.join("missing");
        assert!(Confinement::within(Profile::NoNetwork, &missing, None, &[]).is_err());
        let file = t.0.join("root/file");
        assert!(Confinement::within(Profile::NoNetwork, &file, None, &[]).is_err());
    }

    #[test]
    fn a_writable_folder_must_be_an_existing_folder_inside_the_root() {
        let t = temp("writable");
        let root = t.0.join("root");
        let refused = [
            t.0.join("beside"),
            root.clone(),
            root.join("data/.."),
            root.join("missing"),
            root.join("file"),
            PathBuf::from("/"),
            // Relative: it would be read against whatever the current folder is.
            PathBuf::from("data"),
        ];
        for writable in &refused {
            let made = Confinement::within(Profile::NoNetwork, &root, Some(writable), &[]);
            assert!(made.is_err(), "{writable:?} was accepted");
        }
        #[cfg(unix)]
        {
            // A link at the writable name is refused, wherever it leads.
            let link = root.join("out");
            std::os::unix::fs::symlink(t.0.join("beside"), &link).unwrap();
            assert!(Confinement::within(Profile::NoNetwork, &root, Some(&link), &[]).is_err());
        }
        // The plugin host's shape: the root and its data folder, both resolved.
        let made =
            Confinement::within(Profile::NoNetwork, &root, Some(&root.join("data")), &[]).unwrap();
        let resolved = std::fs::canonicalize(&root).unwrap();
        assert_eq!(made.root(), resolved);
        assert_eq!(made.writable(), Some(resolved.join("data").as_path()));
        assert_eq!(made.profile(), Profile::NoNetwork);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_writable_name_is_refused_even_when_it_leads_inside_the_root() {
        let t = temp("writable-link");
        let root = t.0.join("root");
        let link = root.join("data-link");
        std::os::unix::fs::symlink(root.join("data"), &link).unwrap();
        let made = Confinement::within(Profile::NoNetwork, &root, Some(&link), &[]);
        assert_eq!(made.unwrap_err(), "the sandbox's writable folder is a link");
    }

    #[test]
    fn a_root_that_holds_the_home_or_state_folder_is_refused() {
        let t = temp("protected");
        let home = t.0.join("root/home");
        let state = t.0.join("beside/state/vapor");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        let protected = [home.clone(), state.clone()];
        let refused = "sandbox folder holds the home or Vapor state folder";
        // The home folder itself, a folder above it, the state folder, and one above it.
        for root in [&home, &t.0.join("root"), &state, &t.0.join("beside")] {
            let made = Confinement::within(Profile::NoNetwork, root, None, &protected);
            assert_eq!(made.unwrap_err(), refused, "{root:?}");
        }
        // A folder inside the home folder, or beside both, is a root of its own.
        let inside = home.join("plugin");
        std::fs::create_dir(&inside).unwrap();
        assert!(Confinement::within(Profile::NoNetwork, &inside, None, &protected).is_ok());
        assert!(
            Confinement::within(Profile::NoNetwork, &t.0.join("root/data"), None, &protected)
                .is_ok()
        );
    }

    #[test]
    fn without_a_home_every_confinement_is_refused() {
        assert_eq!(
            protected_folders(None, &[]).unwrap_err(),
            "sandbox cannot learn this user's home folder"
        );
        let protected = protected_folders(Some(PathBuf::from("/home/user")), &[]).unwrap();
        assert_eq!(protected[0], Path::new("/home/user"));
        if cfg!(unix) {
            assert_eq!(protected[1], Path::new("/home/user/.local/state/vapor"));
        }
    }

    /// The two sources of protected folders, each alone and together.
    #[test]
    fn the_daemons_folders_and_the_password_home_are_both_protected() {
        let t = temp("sources");
        let daemon_home = t.0.join("root/daemon-home");
        let state = t.0.join("root/elsewhere/state");
        let entry_home = t.0.join("beside/entry-home");
        for dir in [&daemon_home, &state, &entry_home] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let holds = "sandbox folder holds the home or Vapor state folder";
        let roots = |home: Option<PathBuf>, given: &[PathBuf]| {
            let protected = protected_folders(home, given).unwrap();
            move |root: &Path| Confinement::within(Profile::NoNetwork, root, None, &protected)
        };
        // No password entry, the daemon's list: it runs, and the daemon's home and the
        // folder it was given with --state elsewhere are refused as roots.
        let given = [daemon_home.clone(), state.clone()];
        let check = roots(None, &given);
        assert_eq!(check(&daemon_home).unwrap_err(), holds);
        assert_eq!(check(&state).unwrap_err(), holds);
        assert_eq!(check(&t.0.join("root/elsewhere")).unwrap_err(), holds);
        assert!(check(&t.0.join("root/data")).is_ok());
        // A password entry and a different daemon home: both are protected.
        let check = roots(Some(entry_home.clone()), std::slice::from_ref(&daemon_home));
        assert_eq!(check(&entry_home).unwrap_err(), holds);
        assert_eq!(check(&daemon_home).unwrap_err(), holds);
        assert!(check(&t.0.join("root/data")).is_ok());
        // Neither: refused before any root is looked at. A relative name is refused too.
        assert!(protected_folders(None, &[]).is_err());
        assert!(protected_folders(None, &[PathBuf::from("relative")]).is_err());
    }

    #[test]
    fn a_folder_that_does_not_exist_yet_resolves_through_its_nearest_ancestor() {
        let t = temp("ancestor");
        let missing = t.0.join("state/vapor");
        let resolved = std::fs::canonicalize(&t.0).unwrap().join("state/vapor");
        assert_eq!(resolve_existing(&missing), resolved);
    }

    #[test]
    fn the_data_volume_and_its_firmlinked_forms_are_refused() {
        for name in [
            "/System/Volumes",
            "/System/Volumes/Data",
            "/System/Volumes/Preboot",
        ] {
            assert!(is_volume_group_folder(Path::new(name)), "{name}");
        }
        assert!(!is_volume_group_folder(Path::new(
            "/System/Volumes/Data/Users"
        )));
        // Where the data volume exists (macOS), its Users folder holds every home folder.
        let users = Path::new("/System/Volumes/Data/Users");
        if users.is_dir() {
            let protected = [PathBuf::from("/Users/nobody-in-particular")];
            for root in [users, Path::new(DATA_VOLUME)] {
                let made = Confinement::within(Profile::NoNetwork, root, None, &protected);
                assert!(made.is_err(), "{root:?} was accepted");
            }
        }
    }

    /// `Confinement::new` itself, in a child copy of this test binary run with no
    /// environment and with a `HOME` that is not the user's: the home folder comes from
    /// the account database either way.
    #[cfg(unix)]
    #[test]
    fn new_protects_the_account_home_whatever_the_environment_says() {
        const CHILD: &str = "VAPOR_OS_NEW_CHILD";
        const NAME: &str =
            "sandbox::tests::new_protects_the_account_home_whatever_the_environment_says";
        if let Some(accepted) = std::env::var_os(CHILD) {
            let home = crate::paths::account_home().unwrap();
            let refused =
                |root: &Path| Confinement::new(Profile::NoNetwork, root, None, &[]).is_err();
            let mut ok = refused(&home) && home.parent().is_none_or(refused);
            ok &= Confinement::new(Profile::NoNetwork, Path::new(&accepted), None, &[]).is_ok();
            std::process::exit(if ok { 42 } else { 1 });
        }
        let t = temp("new-child");
        let accepted = t.0.join("root");
        // No environment; a home that does not exist; and a home at the very folder the
        // child must accept, which a check reading HOME would refuse.
        for home in [
            None,
            Some(PathBuf::from("/nonexistent")),
            Some(accepted.clone()),
        ] {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", NAME, "--test-threads=1"])
                .env_clear()
                .env(CHILD, &accepted)
                .stdin(std::process::Stdio::null());
            if let Some(home) = &home {
                command.env("HOME", home);
            }
            let out = command.output().unwrap();
            assert_eq!(
                out.status.code(),
                Some(42),
                "HOME {home:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_root_of_a_volume_is_refused() {
        // /dev is a file system of its own on macOS and Linux.
        let made = Confinement::within(Profile::NoNetwork, Path::new("/dev"), None, &[]);
        assert_eq!(made.unwrap_err(), "sandbox folder is the root of a volume");
        assert!(is_volume_root(Path::new("/dev")));
        let t = temp("volume");
        assert!(!is_volume_root(&t.0.join("root")));
    }

    #[test]
    fn network_client_is_refused_until_qualified() {
        let t = temp("client");
        let made = Confinement::within(Profile::NetworkClient, &t.0.join("root"), None, &[]);
        if NETWORK_CLIENT_QUALIFIED {
            assert!(made.is_ok());
        } else {
            assert_eq!(made.unwrap_err(), NOT_QUALIFIED);
        }
        assert_eq!(Profile::NoNetwork.as_str(), "no_network");
        assert_eq!(Profile::NetworkClient.as_str(), "network_client");
    }

    /// Runs `exec_confined` in a child copy of this test binary, never in the test process:
    /// if the guard ever let the program start, only the child would be replaced, and its
    /// exit status would fail this test.
    #[test]
    fn exec_confined_refuses_an_unqualified_profile_in_a_child_before_anything_runs() {
        const CHILD: &str = "VAPOR_OS_EXEC_CONFINED_CHILD";
        if std::env::var_os(CHILD).is_some() {
            // Built directly, past the constructor's own refusal.
            let confinement = Confinement {
                profile: Profile::NetworkClient,
                root: std::env::temp_dir(),
                writable: None,
            };
            let args = ["-c".to_string(), "exit 7".to_string()];
            let refused = exec_confined(&confinement, "/bin/sh", &args);
            // A code of its own, so a child that never reached this line cannot pass.
            std::process::exit(match refused {
                Err(e) if e == NOT_QUALIFIED => 42,
                _ => 1,
            });
        }
        if NETWORK_CLIENT_QUALIFIED {
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "sandbox::tests::exec_confined_refuses_an_unqualified_profile_in_a_child_before_anything_runs",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(42),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    #[test]
    fn seccomp_lists_start_no_process_and_open_sockets_only_for_the_network_client() {
        use super::platform::seccomp::allowed;
        let none = allowed(Profile::NoNetwork).unwrap();
        let client = allowed(Profile::NetworkClient).unwrap();
        let process = [libc::SYS_clone, libc::SYS_clone3];
        let listen = [libc::SYS_bind, libc::SYS_listen, libc::SYS_accept4];
        let net = [libc::SYS_socket, libc::SYS_connect, libc::SYS_socketpair];
        for call in process.iter().chain(&listen).chain(&net) {
            assert!(!none.contains_key(call), "no_network allows {call}");
        }
        for call in process.iter().chain(&listen).chain([&libc::SYS_socketpair]) {
            assert!(!client.contains_key(call), "network_client allows {call}");
        }
        assert_eq!(client[&libc::SYS_socket].len(), 2);
        assert!(client.contains_key(&libc::SYS_connect));
        #[cfg(target_arch = "x86_64")]
        for call in [libc::SYS_fork, libc::SYS_vfork, libc::SYS_accept] {
            assert!(!none.contains_key(&call) && !client.contains_key(&call));
        }
        // The network client allows the no-network list and only socket calls beyond it.
        assert!(none.keys().all(|call| client.contains_key(call)));
        assert_eq!(client.len() - none.len(), 11);
    }
}
