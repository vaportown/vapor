// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Questions about processes, process groups, and a child's output, and the watchdog that
//! ends a helper past its memory or time limit.
//!
//! Each question returns `None` (or an [`io::ErrorKind::Unsupported`] error) where this
//! platform cannot answer it. The caller decides what unknown means for it; nothing here
//! guesses.

use std::fs::Metadata;
use std::io;
use std::process::{ChildStdout, Command};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Prepare the desktop viewer for a local copy the person explicitly chose to
/// open. Pass the absolute file name as a single argument, never to a shell.
pub fn file_viewer(path: &std::path::Path) -> io::Result<Command> {
    #[cfg(target_os = "macos")]
    let mut viewer = Command::new("/usr/bin/open");
    #[cfg(windows)]
    let mut viewer =
        Command::new(std::path::PathBuf::from(system_windows_directory()?).join("explorer.exe"));
    #[cfg(target_os = "linux")]
    let mut viewer = Command::new("xdg-open");
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    {
        viewer.arg(std::path::absolute(path)?);
        Ok(viewer)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = path;
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// The only environment entry needed by a packaged network helper after
/// `env_clear`. Windows locates socket providers under the OS installation
/// directory, so obtain it directly instead of inheriting `SystemRoot`.
#[inline]
pub fn network_helper_environment() -> io::Result<Option<(&'static str, std::ffi::OsString)>> {
    #[cfg(windows)]
    {
        Ok(Some(("SystemRoot", system_windows_directory()?)))
    }
    #[cfg(not(windows))]
    {
        Ok(None)
    }
}

#[cfg(windows)]
fn system_windows_directory() -> io::Result<std::ffi::OsString> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;

    let mut buffer = vec![0u16; 260];
    loop {
        // SAFETY: the API only writes up to the provided UTF-16 buffer length.
        let length =
            unsafe { GetSystemWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        if (length as usize) < buffer.len() {
            return Ok(std::ffi::OsString::from_wide(&buffer[..length as usize]));
        }
        // When the buffer is too small, length includes the terminating NUL.
        buffer.resize(length as usize + 1, 0);
    }
}

/// The signal sent when a Unix terminal hangs up. Windows has no corresponding signal.
pub fn terminal_hangup_signal() -> Option<i32> {
    #[cfg(unix)]
    {
        Some(libc::SIGHUP)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Run once in a short-lived command that normally exits on SIGTERM. Poll the
/// flag while waiting and return promptly so local guards can clean up. Never
/// use this in the daemon or a process that owns another termination handler.
#[cfg(feature = "termination-cleanup")]
pub fn with_termination_cleanup<T>(
    run: impl FnOnce(&std::sync::atomic::AtomicBool) -> io::Result<T>,
) -> io::Result<T> {
    use std::sync::atomic::AtomicBool;

    #[cfg(not(unix))]
    return run(&AtomicBool::new(false));

    #[cfg(unix)]
    {
        use std::sync::atomic::Ordering;

        let requested = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let flag = signal_hook::flag::register(libc::SIGTERM, requested.clone())?;
        signal_hook::flag::register_conditional_default(libc::SIGTERM, finished.clone())?;
        let result = run(&requested);
        // Unregistering alone would leave SIGTERM ignored until the process exits.
        finished.store(true, Ordering::SeqCst);
        signal_hook::low_level::unregister(flag);
        if requested.load(Ordering::SeqCst) {
            let _ = signal_hook::low_level::emulate_default_handler(libc::SIGTERM);
            std::process::exit(128 + libc::SIGTERM);
        }
        result
    }
}

/// Whether a process with this pid exists. A process this one may not signal exists. A pid
/// that cannot name a process (0, or past the platform's range) is `Some(false)`.
pub fn is_alive(pid: u32) -> Option<bool> {
    #[cfg(unix)]
    {
        let Ok(raw) = libc::pid_t::try_from(pid) else {
            return Some(false);
        };
        if raw <= 0 {
            return Some(false);
        }
        // SAFETY: signal 0 only checks that the process exists; no memory is passed.
        if unsafe { libc::kill(raw, 0) } == 0 {
            return Some(true);
        }
        match io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => Some(false),
            Some(libc::EPERM) => Some(true),
            _ => None,
        }
    }
    #[cfg(windows)]
    {
        crate::peer::windows::is_alive(pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        None
    }
}

/// How long the process `pid` has been running, in seconds, or `None` when that cannot be
/// learned (no such process, no `ps`). On Unix this asks `ps` for the elapsed time.
pub fn age_secs(pid: u32) -> Option<u64> {
    #[cfg(unix)]
    {
        let out = Command::new("ps")
            .args(["-o", "etime=", "-p", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        parse_elapsed(std::str::from_utf8(&out.stdout).ok()?)
    }
    #[cfg(windows)]
    {
        crate::peer::windows::age_secs(pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        None
    }
}

/// Parses the elapsed time `ps` prints, `[[dd-]hh:]mm:ss`, into seconds.
#[cfg_attr(not(unix), allow(dead_code))]
fn parse_elapsed(text: &str) -> Option<u64> {
    let text = text.trim();
    let (days, clock) = match text.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, text),
    };
    let parts: Vec<u64> = clock
        .split(':')
        .map(|part| part.parse::<u64>().ok())
        .collect::<Option<_>>()?;
    let (hours, minutes, seconds) = match parts.as_slice() {
        [minutes, seconds] => (0, *minutes, *seconds),
        [hours, minutes, seconds] => (*hours, *minutes, *seconds),
        _ => return None,
    };
    if minutes > 59 || seconds > 59 {
        return None;
    }
    days.checked_mul(86_400)?
        .checked_add(hours.checked_mul(3600)?)?
        .checked_add(minutes * 60 + seconds)
}

/// Makes the process `command` starts lead a process group of its own, so
/// [`kill_group`] with its pid ends it and everything it started. Where groups are not
/// supported the command is left as it is, and [`kill_group`] says so.
pub fn own_group(command: &mut Command) -> &mut Command {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0)
    }
    #[cfg(not(unix))]
    {
        command
    }
}

/// Starts `program` so that it can't read what is in `folder`. Only macOS can hide one folder
/// from a program. Elsewhere, and when there is no such folder, it starts as usual.
pub fn without_folder(program: &str, folder: &std::path::Path) -> Command {
    #[cfg(target_os = "macos")]
    {
        const TOOL: &str = "/usr/bin/sandbox-exec";
        const RULE: &str = "(version 1)(allow default)\
             (deny file-read* (subpath (param \"HIDDEN\")) (with no-log))";
        // The rule compares with the path behind every link.
        if let Ok(folder) = folder.canonicalize()
            && let Some(folder) = folder.to_str()
            && std::path::Path::new(TOOL).is_file()
        {
            let mut command = Command::new(TOOL);
            // `--` keeps a program that begins with a dash from being an option.
            command.args(["-D", &format!("HIDDEN={folder}"), "-p", RULE, "--", program]);
            return command;
        }
    }
    let _ = folder;
    Command::new(program)
}

/// Ends the process group `group` (the pid of a process started with [`own_group`]) and
/// everything in it at once. Refuses 0, 1, an id past the platform's range, and the
/// caller's own group.
pub fn kill_group(group: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        // Group 0 is this process's own group, 1 is init's, and an id past pid_t's range
        // would turn negative; none of them is a helper's group, and neither is ours.
        // SAFETY: getpgrp takes no arguments and cannot fail.
        let own = unsafe { libc::getpgrp() };
        let group = libc::pid_t::try_from(group)
            .ok()
            .filter(|g| *g > 1 && *g != own)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid process group"))?;
        // SAFETY: `killpg` takes plain integers and touches no memory of this process.
        if unsafe { libc::killpg(group, libc::SIGKILL) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(unix))]
    {
        let _ = group;
        Err(crate::unsupported("ending a process group"))
    }
}


/// Tells the program `pid` that its terminal is gone. The rest of its process group hears it
/// too, unless that group is the caller's own.
pub fn hang_up(pid: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        let pid = libc::pid_t::try_from(pid)
            .ok()
            .filter(|pid| *pid > 1)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid process"))?;
        // SAFETY: both calls only look a process up.
        let (group, own) = unsafe { (libc::getpgid(pid), libc::getpgrp()) };
        let to = if group > 1 && group != own {
            -group
        } else {
            pid
        };
        // SAFETY: `kill` takes plain integers and touches no memory of this process.
        if unsafe { libc::kill(to, libc::SIGHUP) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        Err(crate::unsupported("hanging up on a program"))
    }
}

/// The shell that runs a POSIX helper script, where this system has one.
pub fn posix_shell() -> io::Result<&'static std::path::Path> {
    #[cfg(unix)]
    {
        Ok(std::path::Path::new("/bin/sh"))
    }
    #[cfg(not(unix))]
    {
        Err(crate::unsupported("running a shell helper"))
    }
}

/// Waits for output or pipe closure. A zero timeout checks readiness
/// immediately and reports an interruption as an error. For positive
/// waits, a timeout or interruption lets the caller check its deadline.
pub fn wait_readable(pipe: &ChildStdout, timeout: Duration) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let mut fd = libc::pollfd {
            fd: pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let wait_ms = if timeout.is_zero() {
            0
        } else {
            timeout.as_millis().clamp(1, i32::MAX as u128) as i32
        };
        // SAFETY: poll borrows this one initialized descriptor for the call. POLLHUP also
        // wakes it, so the caller drains the end of the output.
        let ready = unsafe { libc::poll(&mut fd, 1, wait_ms) };
        if ready > 0 {
            return Ok(true);
        }
        if ready == 0 {
            return Ok(false);
        }
        let error = io::Error::last_os_error();
        if !timeout.is_zero() && error.kind() == io::ErrorKind::Interrupted {
            Ok(false)
        } else {
            Err(error)
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (pipe, timeout);
        Err(crate::unsupported("waiting on a child's output"))
    }
}

/// Finds a named command file in one absolute search directory using metadata alone.
/// A positive result identifies a regular file with a recognized executable form.
/// An incomplete lookup (including a relative directory or UNC path) is unknown.
pub fn command_file_in(dir: &std::path::Path, name: &str) -> Option<bool> {
    if !dir.is_absolute()
        || name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return None;
    }
    #[cfg(windows)]
    if !matches!(dir.components().next(), Some(std::path::Component::Prefix(prefix))
        if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return None;
    }
    #[cfg(windows)]
    let suffixes = [".exe", ".cmd", ".bat"].as_slice();
    #[cfg(not(windows))]
    let suffixes = [""].as_slice();
    let mut result = Some(false);
    for suffix in suffixes {
        match dir.join(format!("{name}{suffix}")).metadata() {
            Ok(meta) if meta.is_file() && is_executable(&meta).unwrap_or(cfg!(windows)) => {
                return Some(true);
            }
            Ok(_) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) => {}
            Err(_) => result = None,
        }
    }
    result
}

/// File identity and change times for comparing two observations of a program.
/// Package managers can preserve the size and modification time of a replacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ProgramVersion {
    device: u64,
    inode: u64,
    length: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

/// Returns no version for a non-executable or an unsupported filesystem interface.
pub fn program_version(metadata: &Metadata) -> Option<ProgramVersion> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (metadata.is_file() && is_executable(metadata) == Some(true)).then(|| ProgramVersion {
            device: metadata.dev(),
            inode: metadata.ino(),
            length: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

/// Whether the file `metadata` describes may be run as a program by someone. `None` where
/// this platform has no such mark on a file.
pub fn is_executable(metadata: &Metadata) -> Option<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(metadata.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

/// The memory the process `pid` holds, in bytes: its physical footprint on macOS, its
/// resident set on Linux. `None` when that cannot be read (no such process, or a platform
/// with no way to ask).
pub fn footprint_bytes(pid: u32) -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        let pid = libc::c_int::try_from(pid).ok().filter(|p| *p > 0)?;
        // SAFETY: rusage_info_v2 is plain data; zeroes are a valid value for every field.
        let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
        // SAFETY: the buffer is a live rusage_info_v2, the size the V2 flavor writes.
        let status = unsafe {
            libc::proc_pid_rusage(
                pid,
                libc::RUSAGE_INFO_V2,
                (&mut info as *mut libc::rusage_info_v2).cast(),
            )
        };
        (status == 0).then_some(info.ri_phys_footprint)
    }
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        resident_bytes(&status)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = pid;
        None
    }
}

/// A partial query can be retried. Once the tree or a writer changes during
/// inspection, a fresh query cannot establish ownership for that observation.
#[derive(Debug, PartialEq, Eq)]
pub enum WriterScan {
    Complete(Vec<std::path::PathBuf>),
    Incomplete,
    Changed,
}

impl WriterScan {
    pub fn into_files(self) -> Option<Vec<std::path::PathBuf>> {
        match self {
            Self::Complete(files) => Some(files),
            Self::Incomplete | Self::Changed => None,
        }
    }
}

/// Inspect a tree before the caller's retry deadline. macOS bounds the wait
/// for native queries by that same deadline, including any time in the queue.
pub fn tree_writer_scan(root_pid: u32, deadline: Instant) -> WriterScan {
    if Instant::now() >= deadline {
        return WriterScan::Incomplete;
    }
    #[cfg(target_os = "macos")]
    {
        macos_writers::scan(root_pid, true, deadline)
    }
    #[cfg(not(target_os = "macos"))]
    {
        writable_paths(root_pid, true).map_or(WriterScan::Incomplete, WriterScan::Complete)
    }
}

/// Files held open for writing by the process or its descendants. An incomplete
/// query or a tree larger than 64 processes yields no ownership evidence.
pub fn tree_writable_files(root_pid: u32) -> Option<Vec<std::path::PathBuf>> {
    writable_paths(root_pid, true)
}

/// Writable files of this process alone. Billing attribution must not follow a
/// tool or worker spawned from the client.
pub fn writable_files(pid: u32) -> Option<Vec<std::path::PathBuf>> {
    writable_paths(pid, false)
}

fn writable_paths(root_pid: u32, descendants: bool) -> Option<Vec<std::path::PathBuf>> {
    if root_pid == 0 {
        return Some(Vec::new());
    }
    #[cfg(target_os = "linux")]
    {
        let pids = if descendants {
            linux_tree_pids(root_pid)?
        } else {
            vec![root_pid]
        };
        let mut out = Vec::new();
        for pid in pids {
            let base = std::path::PathBuf::from(format!("/proc/{pid}"));
            let entries = std::fs::read_dir(base.join("fd")).ok()?;
            for entry in entries {
                let entry = entry.ok()?;
                let flags =
                    match std::fs::read_to_string(base.join("fdinfo").join(entry.file_name())) {
                        Ok(flags) => flags,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(_) => return None,
                    };
                let value = flags.lines().find_map(|s| s.strip_prefix("flags:"))?;
                let bits = u64::from_str_radix(value.trim(), 8).ok()?;
                if bits & 3 == 0 {
                    continue;
                }
                let target = match std::fs::read_link(entry.path()) {
                    Ok(target) => target,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(_) => return None,
                };
                if target.is_absolute() && !target.to_string_lossy().ends_with(" (deleted)") {
                    out.push(target);
                }
            }
        }
        Some(out)
    }
    #[cfg(target_os = "macos")]
    {
        macos_writers::scan(
            root_pid,
            descendants,
            Instant::now() + macos_writers::MAX_WAIT,
        )
        .into_files()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (root_pid, descendants);
        None
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
const MAX_TREE_PIDS: usize = 64;

#[cfg(target_os = "linux")]
fn collect_descendants(root_pid: u32, pairs: &[(u32, u32)]) -> Option<Vec<u32>> {
    let mut tree = vec![root_pid];
    let mut cursor = 0;
    while cursor < tree.len() {
        let parent = tree[cursor];
        cursor += 1;
        for &(pid, ppid) in pairs {
            if ppid == parent && !tree.contains(&pid) {
                // Truncation could hide a second writer. Inspect the last
                // admitted node too, and retry later if the tree is too large.
                if tree.len() >= MAX_TREE_PIDS {
                    return None;
                }
                tree.push(pid);
            }
        }
    }
    Some(tree)
}

#[cfg(target_os = "linux")]
fn linux_tree_pids(root_pid: u32) -> Option<Vec<u32>> {
    let entries = std::fs::read_dir("/proc").ok()?;
    let mut pairs = Vec::new();
    for entry in entries {
        let entry = entry.ok()?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let stat = match std::fs::read(entry.path().join("stat")) {
            Ok(stat) => stat,
            Err(e)
                if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH) =>
            {
                continue;
            }
            Err(_) => return None,
        };
        // The comm field may contain arbitrary bytes and ')' characters.
        let end = stat.iter().rposition(|&ch| ch == b')')?;
        let after_comm = std::str::from_utf8(&stat[end + 1..]).ok()?;
        let ppid = after_comm
            .split_ascii_whitespace()
            .nth(1)?
            .parse::<u32>()
            .ok()?;
        pairs.push((pid, ppid));
    }
    collect_descendants(root_pid, &pairs)
}

/// Keeps every program that runs under this process there, also when the one that started it
/// ends before it. Only Linux can. Call [`clear_orphans`] from time to time afterwards.
pub fn adopt_orphans() {
    #[cfg(target_os = "linux")]
    // SAFETY: this sets one flag of this process.
    unsafe {
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0);
    }
}

/// Clears away the adopted programs that have ended. This process waits for its `clients`
/// itself, and for its helpers, which it starts in its own terminal session.
pub fn clear_orphans(clients: &[u32]) {
    #[cfg(target_os = "linux")]
    {
        let mut adopts: libc::c_int = 0;
        // SAFETY: the kernel writes one integer.
        unsafe { libc::prctl(libc::PR_GET_CHILD_SUBREAPER, &mut adopts, 0, 0, 0) };
        if adopts == 0 {
            return;
        }
        // SAFETY: getsid only looks a process up.
        let session = |pid| unsafe { libc::getsid(pid) };
        for pid in children(std::process::id()) {
            if clients.contains(&pid.cast_unsigned()) || session(pid) == session(0) {
                continue;
            }
            // SAFETY: this looks at one child, and takes only one that has ended.
            unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = clients;
}

/// Whether a program that `pid` started still runs.
pub fn has_children(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        !children(pid).is_empty()
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        let mut child: libc::pid_t = 0;
        let size = std::mem::size_of::<libc::pid_t>() as libc::c_int;
        // SAFETY: the buffer holds the one process ID that this asks for.
        unsafe { libc::proc_listchildpids(pid, (&raw mut child).cast(), size) > 0 }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = pid;
        false
    }
}

#[cfg(target_os = "linux")]
fn children(pid: u32) -> Vec<libc::pid_t> {
    let mut found = Vec::new();
    let threads = std::fs::read_dir(format!("/proc/{pid}/task"));
    for thread in threads.into_iter().flatten().flatten() {
        let children = std::fs::read_to_string(thread.path().join("children"));
        let children = children.unwrap_or_default();
        found.extend(
            children
                .split_whitespace()
                .flat_map(str::parse::<libc::pid_t>),
        );
    }
    found
}

#[cfg(target_os = "macos")]
mod macos_writers;

#[cfg(feature = "local-reply")]
mod child_writers;
#[cfg(feature = "local-reply")]
pub(crate) use child_writers::owned_child_writers;

/// The target this build runs on, as `arch-os-env` (for example
/// `x86_64-linux-gnu`): what a measurement that depends on the compiled code, such as
/// stack depth, is valid for.
pub fn target() -> &'static str {
    let env = if cfg!(target_env = "musl") {
        "musl"
    } else if cfg!(target_env = "gnu") {
        "gnu"
    } else if cfg!(target_env = "msvc") {
        "msvc"
    } else {
        "none"
    };
    static TARGET: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TARGET.get_or_init(|| format!("{}-{}-{env}", std::env::consts::ARCH, std::env::consts::OS))
}

/// Asks the system to run this thread before background work. A Mac that builds and tests in
/// other windows otherwise answers a key press tens of milliseconds late. Linux already shares
/// the processor fairly between terminal sessions, so nothing is asked there.
pub fn raise_priority() -> bool {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: the call takes two plain values and changes only the calling thread.
        unsafe {
            libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0)
                == 0
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// The resident set a Linux `/proc/<pid>/status` file reports, in bytes.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn resident_bytes(status: &str) -> Option<u64> {
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    let mut words = line["VmRSS:".len()..].split_whitespace();
    let kib: u64 = words.next()?.parse().ok()?;
    (words.next()? == "kB").then(|| kib.checked_mul(1024))?
}

/// What one look at a watched helper found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sample {
    /// It has exited, whether or not its parent has collected it yet.
    Ended,
    /// It is running and holds this many bytes.
    Bytes(u64),
    /// It may be running, but its memory could not be read.
    Unknown,
}

/// Looks at the helper `pid` for the watchdog.
fn sample(pid: u32) -> Sample {
    #[cfg(target_os = "linux")]
    {
        linux_read(std::fs::read_to_string(format!("/proc/{pid}/status")))
    }
    #[cfg(not(target_os = "linux"))]
    {
        // An exited macOS process that is not yet collected reads as zero bytes.
        footprint_bytes(pid).map_or(Sample::Unknown, Sample::Bytes)
    }
}

/// The result of reading a Linux `/proc/<pid>/status` file, as a sample. A file that
/// cannot be read, missing included, proves nothing: where `/proc` is not mounted or not
/// visible a running helper has none. It is `Unknown`, and the watchdog asks whether the
/// process exists before it counts that as a breach.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn linux_read(status: io::Result<String>) -> Sample {
    status.map_or(Sample::Unknown, |status| linux_sample(&status))
}

/// A Linux `/proc/<pid>/status` file read as a sample: a zombie (`Z`) or a dead (`X`)
/// process has ended, and has no resident set line.
///
/// This relies on a confined helper having one thread: the seccomp list denies `clone`
/// and `clone3`. A thread-group leader that exits while its other threads run also reads
/// `Z` and has no resident set line, although the process is alive. If a profile ever
/// allows threads, this rule must change (for example, to look at `/proc/<pid>/task`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn linux_sample(status: &str) -> Sample {
    let state = status
        .lines()
        .find_map(|l| l.strip_prefix("State:"))
        .and_then(|rest| rest.split_whitespace().next());
    if matches!(state, Some("Z" | "X")) {
        return Sample::Ended;
    }
    resident_bytes(status).map_or(Sample::Unknown, Sample::Bytes)
}

/// The most memory and wall time a watched helper may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub memory_bytes: u64,
    pub wall: Duration,
}

/// Why the watchdog ended a helper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Breach {
    /// It held this many bytes, more than its limit.
    Memory(u64),
    /// It ran past its wall time.
    Time,
    /// It was running but its memory could not be read, so its limit could not be held.
    Unmeasured,
}

impl Limits {
    /// The limit a helper that has run for `elapsed` and holds `footprint` bytes has
    /// passed, if any. An unknown footprint counts as passed: a limit that cannot be
    /// checked is not held.
    pub fn check(&self, footprint: Option<u64>, elapsed: Duration) -> Option<Breach> {
        if elapsed > self.wall {
            return Some(Breach::Time);
        }
        match footprint {
            None => Some(Breach::Unmeasured),
            Some(bytes) if bytes > self.memory_bytes => Some(Breach::Memory(bytes)),
            Some(_) => None,
        }
    }
}

/// Samples a helper's memory and wall time on a thread of its own, and ends the helper's
/// whole process group the first time it passes a limit. Memory is measured on the group's
/// leader only (a confined helper cannot fork). A helper that has exited, collected or
/// not, has ended: the watch stops without a kill. It is taken as ended only on evidence
/// (`kill(pid, 0)` finds no such process, or Linux reports it a zombie; see
/// `linux_sample` for the one-thread assumption that rests on); a helper that exists but
/// cannot be measured counts as past its limit. The operating system's own resource
/// limits are not relied on: macOS does not enforce one on memory.
///
/// The watch knows the helper only by its pid, so it must end before the helper is
/// collected: once `wait` has collected it, its pid (and group id) may name another
/// process. The watchdog borrows the helper's [`Child`](std::process::Child) for as long
/// as it runs, so `wait` cannot be called until [`Watchdog::stop`] or a drop, which also
/// stops the watch and joins its thread.
pub struct Watchdog<'a> {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<Option<Breach>>>,
    _helper: std::marker::PhantomData<&'a std::process::Child>,
}

impl<'a> Watchdog<'a> {
    /// Starts watching `helper`, started with [`own_group`] so its pid names its group,
    /// from now, sampling every `interval`.
    pub fn start(
        helper: &'a std::process::Child,
        limits: Limits,
        interval: Duration,
    ) -> io::Result<Self> {
        Self::watch_group(helper.id(), limits, interval)
    }

    fn watch_group(group: u32, limits: Limits, interval: Duration) -> io::Result<Self> {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let signal = Arc::clone(&stop);
        let started = Instant::now();
        let thread = std::thread::Builder::new()
            .name("vapor-os-watchdog".into())
            .spawn(move || {
                watch(
                    &limits,
                    || stopped_within(&signal, interval),
                    || is_alive(group),
                    || sample(group),
                    || started.elapsed(),
                    || {
                        let _ = kill_group(group);
                    },
                )
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
            _helper: std::marker::PhantomData,
        })
    }

    /// Stops watching. Returns the limit the helper passed when the watchdog ended it.
    pub fn stop(mut self) -> Option<Breach> {
        self.finish()
    }

    fn finish(&mut self) -> Option<Breach> {
        let (flag, wake) = &*self.stop;
        *flag.lock().unwrap_or_else(|e| e.into_inner()) = true;
        wake.notify_all();
        self.thread.take()?.join().ok().flatten()
    }
}

impl Drop for Watchdog<'_> {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Waits up to `interval` for a stop request; `true` when one came.
fn stopped_within(stop: &(Mutex<bool>, Condvar), interval: Duration) -> bool {
    let (flag, wake) = stop;
    let guard = flag.lock().unwrap_or_else(|e| e.into_inner());
    let (guard, _) = wake
        .wait_timeout_while(guard, interval, |stopped| !*stopped)
        .unwrap_or_else(|e| e.into_inner());
    *guard
}

/// The watchdog's loop, with the clock, the process, and the kill passed in.
fn watch(
    limits: &Limits,
    mut stopped: impl FnMut() -> bool,
    mut alive: impl FnMut() -> Option<bool>,
    mut sample: impl FnMut() -> Sample,
    mut elapsed: impl FnMut() -> Duration,
    kill: impl FnOnce(),
) -> Option<Breach> {
    loop {
        if stopped() || alive() == Some(false) {
            return None;
        }
        let footprint = match sample() {
            Sample::Ended => return None,
            Sample::Bytes(bytes) => Some(bytes),
            // A helper that ended between the two questions passed nothing.
            Sample::Unknown if alive() == Some(false) => return None,
            Sample::Unknown => None,
        };
        if let Some(breach) = limits.check(footprint, elapsed()) {
            kill();
            return Some(breach);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_mac_runs_a_thread_before_others() {
        // On a thread of its own, so that the other tests keep theirs.
        let raised = std::thread::spawn(raise_priority).join().unwrap();
        assert_eq!(raised, cfg!(target_os = "macos"));
    }

    #[cfg(unix)]
    #[test]
    fn a_hangup_ends_a_program_and_its_group_but_never_ours() {
        use std::io::Read;
        use std::os::unix::process::ExitStatusExt;
        let hung_up = |mut program: std::process::Child| {
            hang_up(program.id()).unwrap();
            program.wait().unwrap().signal() == Some(libc::SIGHUP)
        };
        // This one shares the group of the test.
        assert!(hung_up(Command::new("sleep").arg("60").spawn().unwrap()));

        let mut shell = Command::new("sh");
        shell.args(["-c", "sleep 60 & echo; wait"]);
        shell.stdout(std::process::Stdio::piped());
        let mut shell = own_group(&mut shell).spawn().unwrap();
        let mut out = shell.stdout.take().unwrap();
        out.read_exact(&mut [0]).unwrap();
        assert!(hung_up(shell));
        // The other program in the group has the pipe open until it ends.
        assert_eq!(out.read(&mut [0]).unwrap(), 0);
        for pid in [0, 1, u32::MAX] {
            assert!(hang_up(pid).is_err());
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_program_has_children_while_one_of_them_runs() {
        let piped = std::process::Stdio::piped();
        let mut child = Command::new("cat").stdin(piped).spawn().unwrap();
        assert!(has_children(std::process::id()));
        assert!(!has_children(child.id()));
        drop(child.stdin.take());
        child.wait().unwrap();
        assert!(!has_children(u32::MAX));
    }

    #[cfg(unix)]
    #[test]
    fn a_program_reads_around_the_hidden_folder() {
        let dir = tempfile::tempdir().unwrap();
        let hidden = dir.path().join("a \"hidden\" folder");
        let (open, secret) = (dir.path().join("open"), hidden.join("secret"));
        std::fs::create_dir(&hidden).unwrap();
        std::fs::write(&open, "open").unwrap();
        std::fs::write(&secret, "secret").unwrap();
        let read = |folder: &std::path::Path, file: &std::path::Path| {
            let mut command = without_folder("cat", folder);
            command.arg(file).output().unwrap().stdout
        };
        assert_eq!(read(&hidden, &open), b"open");
        let shown = !cfg!(target_os = "macos");
        assert_eq!(read(&hidden, &secret) == b"secret", shown);
        assert_eq!(read(&dir.path().join("missing"), &secret), b"secret");
    }

    #[cfg(unix)]
    #[test]
    fn zero_wait_distinguishes_buffered_output_an_empty_pipe_and_eof() {
        use std::io::Read as _;
        use std::process::Stdio;

        let mut child = Command::new("sh")
            .env_clear()
            .args(["-c", "printf a; printf b >&2; cat >/dev/null"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = child.stdout.take().unwrap();
        child.stderr.take().unwrap().read_exact(&mut [0]).unwrap();
        assert!(wait_readable(&output, Duration::ZERO).unwrap());
        output.read_exact(&mut [0]).unwrap();
        assert!(!wait_readable(&output, Duration::ZERO).unwrap());
        assert!(child.wait().unwrap().success());
        assert!(wait_readable(&output, Duration::ZERO).unwrap());
        assert_eq!(output.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn program_version_requires_an_executable_file() {
        let program = std::env::current_exe().unwrap();
        let version = program_version(&program.metadata().unwrap());
        assert_eq!(version.is_some(), cfg!(unix));
        assert_eq!(version, program_version(&program.metadata().unwrap()));
        assert_eq!(
            program_version(&program.parent().unwrap().metadata().unwrap()),
            None
        );
    }

    #[test]
    fn this_process_is_alive_and_impossible_pids_are_not() {
        assert_eq!(
            is_alive(std::process::id()),
            cfg!(any(unix, windows)).then_some(true)
        );
        if cfg!(unix) {
            assert_eq!(is_alive(0), Some(false));
            assert_eq!(is_alive(u32::MAX), Some(false));
            // Past every platform's pid range, so no process has it.
            assert_eq!(is_alive(i32::MAX as u32), Some(false));
            // pid 1 belongs to another user (or to root, when tests run as root): either
            // way it exists.
            assert_eq!(is_alive(1), Some(true));
        }
    }

    #[test]
    fn the_machine_start_read_from_pid_1_is_in_the_past() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let age = age_secs(1);
        if cfg!(unix) {
            assert!(age.is_some_and(|a| a > 0 && a < now), "{age:?}");
        } else {
            assert_eq!(age, None);
        }
    }

    #[test]
    fn elapsed_times_from_ps_are_read_in_all_their_shapes() {
        assert_eq!(parse_elapsed("00:07"), Some(7));
        assert_eq!(parse_elapsed("  12:34\n"), Some(754));
        assert_eq!(parse_elapsed("01:02:03"), Some(3723));
        assert_eq!(
            parse_elapsed("3-04:05:06"),
            Some(3 * 86_400 + 4 * 3600 + 5 * 60 + 6)
        );
        for junk in ["", "7", "aa:bb", "1:2:3:4", "00:99", "-00:01", "1-"] {
            assert_eq!(parse_elapsed(junk), None, "{junk:?}");
        }
    }

    #[test]
    fn a_group_that_would_be_this_process_is_never_killed() {
        #[cfg(unix)]
        {
            // SAFETY: getpgrp takes no arguments and cannot fail.
            let own = unsafe { libc::getpgrp() } as u32;
            for group in [0, 1, u32::MAX, i32::MAX as u32 + 1, own] {
                let err = kill_group(group).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            }
        }
        #[cfg(not(unix))]
        assert_eq!(
            kill_group(1).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
    }

    #[test]
    fn this_process_has_a_footprint_where_the_platform_can_tell() {
        let bytes = footprint_bytes(std::process::id());
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            assert!(bytes.is_some_and(|b| b > 0), "{bytes:?}");
        } else {
            assert_eq!(bytes, None);
        }
        assert_eq!(footprint_bytes(0), None);
    }

    #[test]
    fn linux_status_files_give_the_resident_set() {
        let status = "Name:\tx\nVmPeak:\t  9000 kB\nVmRSS:\t    1234 kB\nThreads:\t1\n";
        assert_eq!(resident_bytes(status), Some(1234 * 1024));
        // A zombie has no resident set line.
        assert_eq!(resident_bytes("Name:\tx\nState:\tZ (zombie)\n"), None);
        assert_eq!(resident_bytes("VmRSS:\t12 MB\n"), None);
    }

    #[test]
    fn limits_end_a_helper_past_time_or_memory_or_when_memory_is_unknown() {
        let limits = Limits {
            memory_bytes: 100,
            wall: Duration::from_secs(10),
        };
        let second = Duration::from_secs(1);
        assert_eq!(limits.check(Some(100), second), None);
        assert_eq!(limits.check(Some(101), second), Some(Breach::Memory(101)));
        assert_eq!(limits.check(None, second), Some(Breach::Unmeasured));
        assert_eq!(
            limits.check(Some(1), Duration::from_secs(11)),
            Some(Breach::Time)
        );
        assert_eq!(limits.check(Some(1), Duration::from_secs(10)), None);
    }

    #[test]
    fn the_watchdog_kills_once_at_the_first_breach_and_never_after_a_stop() {
        let limits = Limits {
            memory_bytes: 100,
            wall: Duration::from_secs(10),
        };
        // Memory grows each sample; the third is past the limit.
        let mut samples = [10, 50, 150, 10].into_iter();
        let mut kills = 0;
        let breach = watch(
            &limits,
            || false,
            || Some(true),
            || samples.next().map_or(Sample::Unknown, Sample::Bytes),
            || Duration::from_secs(1),
            || kills += 1,
        );
        assert_eq!(breach, Some(Breach::Memory(150)));
        assert_eq!(kills, 1);

        // Time runs out on the second sample.
        let mut clock = [1, 11].into_iter().map(Duration::from_secs);
        let mut killed = false;
        let breach = watch(
            &limits,
            || false,
            || Some(true),
            || Sample::Bytes(1),
            || clock.next().unwrap(),
            || killed = true,
        );
        assert_eq!((breach, killed), (Some(Breach::Time), true));

        // A stop, or a helper that ended, ends the watch without a kill.
        let mut killed = false;
        assert_eq!(
            watch(
                &limits,
                || true,
                || Some(true),
                || Sample::Bytes(1000),
                || Duration::ZERO,
                || killed = true
            ),
            None
        );
        let mut alive = [Some(true), Some(false)].into_iter();
        assert_eq!(
            watch(
                &limits,
                || false,
                || alive.next().unwrap(),
                || Sample::Unknown,
                || Duration::ZERO,
                || killed = true
            ),
            None
        );
        assert!(!killed);
    }

    #[test]
    fn linux_zombies_have_ended_and_running_processes_have_a_size() {
        let zombie = "Name:\tx\nState:\tZ (zombie)\nThreads:\t1\n";
        assert_eq!(linux_sample(zombie), Sample::Ended);
        assert_eq!(linux_sample("State:\tX (dead)\n"), Sample::Ended);
        let running = "State:\tR (running)\nVmRSS:\t  8 kB\n";
        assert_eq!(linux_sample(running), Sample::Bytes(8192));
        assert_eq!(linux_sample("State:\tS (sleeping)\n"), Sample::Unknown);
    }

    /// Linux sampling without a real `/proc`: the reader's result is injected. Ended only
    /// on positive evidence; an unreadable status while the process exists is a breach.
    #[test]
    fn a_linux_helper_is_ended_only_when_gone_or_a_zombie_and_unreadable_is_a_breach() {
        let limits = Limits {
            memory_bytes: 1 << 30,
            wall: Duration::from_secs(3600),
        };
        let missing = || Err(io::Error::from(io::ErrorKind::NotFound));
        let run = |alive: [Option<bool>; 2], read: &dyn Fn() -> io::Result<String>| {
            let mut alive = alive.into_iter();
            let mut killed = false;
            let breach = watch(
                &limits,
                || false,
                || alive.next().unwrap(),
                || linux_read(read()),
                || Duration::ZERO,
                || killed = true,
            );
            (breach, killed)
        };
        // Gone: kill(pid, 0) says no such process once the status cannot be read.
        assert_eq!(run([Some(true), Some(false)], &missing), (None, false));
        // A zombie: its state says so, and it is not killed.
        let zombie = || Ok("Name:\tx\nState:\tZ (zombie)\n".to_string());
        assert_eq!(run([Some(true), Some(true)], &zombie), (None, false));
        // Missing or hidden /proc while the process exists: unmeasurable, so a breach.
        assert_eq!(
            run([Some(true), Some(true)], &missing),
            (Some(Breach::Unmeasured), true)
        );
        let denied = || Err(io::Error::from(io::ErrorKind::PermissionDenied));
        assert_eq!(
            run([Some(true), Some(true)], &denied),
            (Some(Breach::Unmeasured), true)
        );
        // Unknown liveness is not proof of an end either.
        assert_eq!(
            run([Some(true), None], &missing),
            (Some(Breach::Unmeasured), true)
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_exited_unreaped_helper_has_ended_and_is_not_killed() {
        let mut command = Command::new("/usr/bin/true");
        let mut child = own_group(&mut command).spawn().unwrap();
        let pid = child.id();
        // Wait for it to exit without collecting it, so it stays a zombie.
        // SAFETY: siginfo_t is plain data; waitid writes it for this one child.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let waited = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        assert_eq!(waited, 0, "{}", io::Error::last_os_error());
        assert_eq!(is_alive(pid), Some(true), "a zombie still answers kill(0)");
        #[cfg(target_os = "linux")]
        {
            // The shape that once read as unmeasured: state Z and no resident set line.
            let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
            assert!(
                status.lines().any(|l| l.starts_with("State:\tZ")),
                "{status}"
            );
            assert_eq!(footprint_bytes(pid), None);
            assert_eq!(sample(pid), Sample::Ended);
        }
        let limits = Limits {
            memory_bytes: 1,
            wall: Duration::from_secs(3600),
        };
        let mut looks = 0;
        let mut killed = false;
        let breach = watch(
            &limits,
            || {
                looks += 1;
                looks > 2
            },
            || is_alive(pid),
            || sample(pid),
            || Duration::ZERO,
            || killed = true,
        );
        assert_eq!((breach, killed), (None, false));
        // The watchdog itself on the same helper: it holds the child until stopped, and
        // only then can the helper be collected.
        let watchdog = Watchdog::start(&child, limits, Duration::from_secs(3600)).unwrap();
        assert_eq!(watchdog.stop(), None);
        child.wait().unwrap();
    }

    #[test]
    fn a_stopped_watchdog_returns_at_once() {
        // A pid no process has, limits nothing passes, and a stop before the first
        // sample: no wait and no kill.
        let limits = Limits {
            memory_bytes: u64::MAX,
            wall: Duration::from_secs(3600),
        };
        let watchdog =
            Watchdog::watch_group(i32::MAX as u32, limits, Duration::from_secs(3600)).unwrap();
        assert_eq!(watchdog.stop(), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_partial_process_tree_is_never_a_unique_writer() {
        let children: Vec<_> = (2..=64).map(|pid| (pid, 1)).collect();
        let at_limit = collect_descendants(1, &children);
        assert_eq!(at_limit.unwrap().len(), 64);
        let mut hidden = children;
        hidden.push((65, 64));
        let overflow = collect_descendants(1, &hidden);
        assert!(overflow.is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_writer_requires_live_writable_regular_files() {
        use std::io::Read;
        use std::process::Stdio;

        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("vapor-os-modes-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("read"), b"").unwrap();
        let mut child = Command::new("/bin/sh")
            .env_clear()
            .current_dir(&dir)
            .args([
                "-c",
                "exec 3<read 4>>append 5<>both || exit 1; printf .; read line || :",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child.stdout.as_mut().unwrap().read_exact(&mut [0]).unwrap();
        let pid = child.id();
        let held = writable_files(pid);
        std::fs::hard_link(dir.join("append"), dir.join("alias")).unwrap();
        let ambiguous = writable_files(pid);
        let conflict = tree_writer_scan(pid, Instant::now() + Duration::from_secs(1));
        std::fs::remove_file(dir.join("alias")).unwrap();
        // A new file using an unlinked writer's name is not its file.
        std::fs::remove_file(dir.join("append")).unwrap();
        std::fs::write(dir.join("append"), b"").unwrap();
        let replaced = writable_files(pid);
        assert!(child.wait().unwrap().success());
        let exited = writable_files(pid);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(ambiguous.is_none());
        assert_eq!(conflict, WriterScan::Changed);
        assert!(replaced.is_none());
        assert!(exited.is_none());
        assert_eq!(held, Some(vec![dir.join("append"), dir.join("both")]));
    }

    #[test]
    fn tree_writable_files_finds_files_held_open_for_writing() {
        assert_eq!(writable_files(0), Some(Vec::new()));
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let pid = std::process::id();
            assert_eq!(
                (tree_writable_files(pid), writable_files(pid)),
                (None, None)
            );
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            use std::io::Read;
            use std::process::Stdio;

            let path =
                std::env::temp_dir().join(format!("vapor-os-writable-{}.tmp", std::process::id()));
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&path)
                .unwrap();
            let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
            // Sibling tests start and reap helpers. Losing one during a scan of
            // the test runner's tree correctly yields no ownership evidence.
            // The loader can also close a descriptor during a scan. Wait for a
            // builtin to signal readiness on stdout, then keep the file open
            // on stderr until wait closes the input pipe after both probes.
            let mut writer = Command::new("/bin/sh")
                .env_clear()
                .args(["-c", "printf .; read line || :"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(file)
                .spawn()
                .unwrap();
            writer
                .stdout
                .as_mut()
                .unwrap()
                .read_exact(&mut [0])
                .unwrap();
            let listed = tree_writable_files(writer.id());
            let direct = writable_files(writer.id());
            let status = writer.wait().unwrap();
            let _ = std::fs::remove_file(&path);
            assert!(status.success());
            let own = direct.expect("a direct writer");
            assert!(own.iter().any(|p| p == &canonical || p == &path));
            let files = listed.expect("macOS and Linux report open writable files");
            assert!(
                files.iter().any(|p| p == &canonical || p == &path),
                "expected {} in {files:?}",
                canonical.display()
            );
        }
    }
}
