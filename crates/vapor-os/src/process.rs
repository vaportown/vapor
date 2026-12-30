// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Questions about processes, process groups, and a child's output, and the watchdog that
//! ends a helper past its memory or time limit.
//!
//! Each question returns `None` (or an [`io::ErrorKind::Unsupported`] error) where this
//! platform cannot answer it. The caller decides what unknown means for it; nothing here
//! guesses.

use std::fs::Metadata;
use std::io;
use std::process::{ChildStdout, Command};
use std::time::{Duration, Instant};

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
        use std::sync::{Arc, atomic::Ordering};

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

/// Whether somebody typed this command at the prompt of a shell, which gives each such command a
/// process group of its own. What a script starts stays in the script's group, and what a
/// terminal starts without a shell leads a session.
pub fn typed_at_a_prompt() -> bool {
    #[cfg(unix)]
    {
        // SAFETY: the three calls only read numbers of this process.
        let (own, group, session) = unsafe { (libc::getpid(), libc::getpgrp(), libc::getsid(0)) };
        group == own && session != own
    }
    #[cfg(not(unix))]
    false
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

/// The files that a client writes. Its login's data is in `folder`. Vapor starts the client, or
/// a launcher that starts it, so the client is the first program from `root_pid` down that
/// writes there. What runs below it says nothing about the conversation: a server, a browser, a
/// build, or another client. When no program writes there, these are the files of all of them.
pub fn client_writer_scan(
    root_pid: u32,
    folder: &std::path::Path,
    deadline: Instant,
) -> WriterScan {
    let mut level: Vec<u32> = (root_pid != 0).then_some(root_pid).into_iter().collect();
    while !level.is_empty() {
        let mut unread = None;
        for &pid in &level {
            match writer_scan(pid, false, deadline) {
                WriterScan::Complete(files) if files.iter().any(|f| f.starts_with(folder)) => {
                    return WriterScan::Complete(files);
                }
                WriterScan::Complete(_) => {}
                other => unread = Some(other),
            }
        }
        // That one can be the client, and then nothing below it is.
        if let Some(unread) = unread {
            return unread;
        }
        let below = level.into_iter().flat_map(children);
        level = below.filter_map(|pid| pid.try_into().ok()).collect();
    }
    tree_writer_scan(root_pid, deadline)
}

/// Inspect a tree before the caller's retry deadline. macOS bounds the wait
/// for native queries by that same deadline, including any time in the queue.
pub fn tree_writer_scan(root_pid: u32, deadline: Instant) -> WriterScan {
    writer_scan(root_pid, true, deadline)
}

fn writer_scan(root_pid: u32, descendants: bool, deadline: Instant) -> WriterScan {
    if Instant::now() >= deadline {
        return WriterScan::Incomplete;
    }
    #[cfg(target_os = "macos")]
    {
        macos_writers::scan(root_pid, descendants, deadline)
    }
    #[cfg(not(target_os = "macos"))]
    {
        writable_paths(root_pid, descendants).map_or(WriterScan::Incomplete, WriterScan::Complete)
    }
}

/// Writable files of this process alone. Billing attribution must not follow a
/// tool or worker spawned from the client.
pub fn writable_files(pid: u32) -> Option<Vec<std::path::PathBuf>> {
    writable_paths(pid, false)
}

/// An incomplete query or a tree larger than 64 processes yields no ownership evidence.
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
    !children(pid).is_empty()
}

/// Process IDs of this process's direct children, including any that have ended and
/// have not yet been reaped. Returns an empty list where the platform cannot enumerate
/// them.
#[must_use]
pub fn direct_children() -> Vec<u32> {
    let mut pids: Vec<u32> = children(std::process::id())
        .into_iter()
        .filter_map(|pid| (pid > 0).then_some(pid.cast_unsigned()))
        .collect();
    pids.sort_unstable();
    pids.dedup();
    pids
}

/// Clears away the programs that a daemon left behind when it started this one in its own place
/// ([`crate::update::start_over`]), each as soon as it ends. Call it before this process starts
/// anything itself.
pub fn clear_inherited() {
    #[cfg(unix)]
    for pid in direct_children() {
        let wait = move || {
            let (pid, status) = (pid.cast_signed(), std::ptr::null_mut());
            // SAFETY: this waits for one child, and gives up once something else cleared it away.
            while unsafe { libc::waitpid(pid, status, 0) } == -1
                && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
            {}
        };
        let _ = std::thread::Builder::new()
            .name("inherited".into())
            .spawn(wait);
    }
}

/// From here on, a signal that stops this process ends it at once, with this status. It is for a
/// daemon that is about to start again and doesn't read those signals any more. The next program
/// has the defaults.
pub fn end_when_stopped(status: u8) {
    #[cfg(unix)]
    {
        use std::sync::atomic::{AtomicI32, Ordering};
        static STATUS: AtomicI32 = AtomicI32::new(0);
        extern "C" fn end(_: libc::c_int) {
            // SAFETY: a signal handler may call this. It ends the process and does nothing else.
            unsafe { libc::_exit(STATUS.load(Ordering::Relaxed)) }
        }
        STATUS.store(status.into(), Ordering::Relaxed);
        for signal in [libc::SIGTERM, libc::SIGINT] {
            // SAFETY: the handler has the type that the system calls.
            unsafe { libc::signal(signal, end as *const () as libc::sighandler_t) };
        }
    }
    #[cfg(not(unix))]
    let _ = status;
}

/// The programs that `pid` started, with those that ended and that it hasn't cleared away.
pub(crate) fn children(pid: u32) -> Vec<i32> {
    #[cfg(target_os = "linux")]
    {
        let mut found = Vec::new();
        let threads = std::fs::read_dir(format!("/proc/{pid}/task"));
        for thread in threads.into_iter().flatten().flatten() {
            let children = std::fs::read_to_string(thread.path().join("children"));
            let children = children.unwrap_or_default();
            found.extend(children.split_whitespace().flat_map(str::parse::<i32>));
        }
        found
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return Vec::new();
        };
        let mut found: Vec<libc::pid_t> = vec![0; 1024];
        let size = std::mem::size_of_val(found.as_slice()) as libc::c_int;
        // SAFETY: the system writes no more process IDs than the buffer holds.
        let count = unsafe { libc::proc_listchildpids(pid, found.as_mut_ptr().cast(), size) };
        found.truncate(count.try_into().unwrap_or(0));
        found
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = pid;
        Vec::new()
    }
}

/// The program that runs in the process `pid` and its arguments. Empty once it ended.
#[cfg(target_os = "macos")]
pub(crate) fn arguments(pid: i32) -> Vec<String> {
    let mut question = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    // Arguments and variables can't take more. The system refuses a larger buffer.
    let mut answer = vec![0_u8; 1 << 20];
    let mut size = answer.len();
    let buffer = answer.as_mut_ptr().cast();
    // SAFETY: the system writes no more than `size` bytes, and then how many it wrote.
    let failed = unsafe {
        let nothing = std::ptr::null_mut();
        libc::sysctl(question.as_mut_ptr(), 3, buffer, &mut size, nothing, 0)
    };
    answer.truncate(if failed == 0 { size } else { 0 });
    // How many there are, the program's file, zeros up to a word, the arguments, and variables.
    let Some((count, text)) = answer.split_first_chunk() else {
        return Vec::new();
    };
    let count = usize::try_from(i32::from_ne_bytes(*count)).unwrap_or(0);
    let words = text.split(|byte| *byte == 0).skip(1);
    let words = words.skip_while(|word| word.is_empty()).take(count);
    let words = words.map(|word| String::from_utf8_lossy(word).into_owned());
    words.collect()
}

#[cfg(target_os = "macos")]
mod macos_writers;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn a_child_has_its_arguments_until_it_ends() {
        let mut child = Command::new("/bin/cat")
            .args(["-", "", "two words"])
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id().cast_signed();
        assert_eq!(arguments(pid), ["/bin/cat", "-", "", "two words"]);
        drop(child.stdin.take());
        child.wait().unwrap();
        assert!(arguments(pid).is_empty());
    }

    #[test]
    fn only_a_mac_runs_a_thread_before_others() {
        // On a thread of its own, so that the other tests keep theirs.
        let raised = std::thread::spawn(raise_priority).join().unwrap();
        assert_eq!(raised, cfg!(target_os = "macos"));
    }

    // The test starts itself as a shell does it for a person, as a script does, and as a terminal.
    #[cfg(unix)]
    #[test]
    fn only_a_command_from_a_prompt_has_a_group_and_no_session() {
        use std::os::unix::process::CommandExt;
        const ASKED: &str = "VAPOR_OS_TEST_TYPED";
        if std::env::var_os(ASKED).is_some() {
            println!("typed: {}", typed_at_a_prompt());
            return;
        }
        let ask = |start: &dyn Fn(&mut Command)| {
            let mut test = Command::new(std::env::current_exe().unwrap());
            let name = "process::tests::only_a_command_from_a_prompt_has_a_group_and_no_session";
            test.args(["--exact", name, "--nocapture"]).env(ASKED, "1");
            start(&mut test);
            let said = String::from_utf8(test.output().unwrap().stdout).unwrap();
            let typed = said.contains("typed: true");
            assert!(typed || said.contains("typed: false"), "{said}");
            typed
        };
        assert!(ask(&|test| {
            own_group(test);
        }));
        assert!(!ask(&|_| {}));
        let session = || match unsafe { libc::setsid() } {
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        };
        // SAFETY: the new process only makes one system call before it becomes the test.
        assert!(!ask(&|test| unsafe {
            test.pre_exec(session);
        }));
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

    /// A Codex session can run a server, a browser, a build, and `codex exec`. Its launcher can
    /// be the program that Vapor started.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_client_is_the_first_program_that_writes_in_its_logins_folder() {
        use std::io::Read;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().canonicalize().unwrap();
        let script = r#"/bin/sh -c '
            exec 5<&0; i=0
            while [ $i -lt 70 ]; do cat <&5 >/dev/null & i=$((i+1)); done
            exec 3>>own
            /bin/sh -c "exec 3>&- 4>>other; printf .; read -r line"; :'; :"#;
        let piped = std::process::Stdio::piped;
        let mut launcher = Command::new("/bin/sh")
            .current_dir(&folder)
            .args(["-c", script])
            .stdin(piped())
            .stdout(piped())
            .spawn()
            .unwrap();
        let mut ready = launcher.stdout.take().unwrap();
        ready.read_exact(&mut [0]).unwrap();
        let later = || Instant::now() + Duration::from_secs(5);
        let files = client_writer_scan(launcher.id(), &folder, later()).into_files();
        let files = files.expect("the client answers");
        assert!(files.contains(&folder.join("own")), "{files:?}");
        assert!(!files.contains(&folder.join("other")), "{files:?}");
        // The whole tree is too large for a look at each program.
        assert_eq!(tree_writer_scan(launcher.id(), later()).into_files(), None);
        // Every program ends with its input.
        drop(launcher.stdin.take());
        launcher.wait().unwrap();
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_program_has_children_while_one_of_them_runs() {
        let piped = std::process::Stdio::piped();
        let mut child = Command::new("cat").stdin(piped).spawn().unwrap();
        let child_pid = child.id();
        assert!(has_children(std::process::id()));
        assert!(direct_children().contains(&child_pid));
        assert!(!has_children(child_pid));
        drop(child.stdin.take());
        child.wait().unwrap();
        assert!(!direct_children().contains(&child_pid));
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
    fn files_held_open_for_writing_are_found() {
        assert_eq!(writable_files(0), Some(Vec::new()));
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let pid = std::process::id();
            assert_eq!(
                (writable_paths(pid, true), writable_files(pid)),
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
            let listed = writable_paths(writer.id(), true);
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
