// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read only the requested process and, for recovery, its descendants. A
//! partial result must never make two conversation writers look like one.

mod pool;

use super::{MAX_TREE_PIDS, WriterScan};
use libc::{pid_t, proc_fdinfo};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const MAX_DESCRIPTORS: usize = 65_536;
const MAX_PATH_BYTES: usize = 8 * 1024 * 1024;
pub(super) const MAX_WAIT: Duration = Duration::from_millis(250);

unsafe extern "C" {
    fn vapor_writer_process(
        pid: pid_t,
        stamp: *mut u64,
        children: *mut pid_t,
        capacity: usize,
    ) -> i32;
    fn vapor_writer_vnode(
        pid: pid_t,
        fd: i32,
        file: *mut u64,
        path: *mut u8,
        capacity: usize,
    ) -> i32;
}

// Parent pid and process start time (seconds, microseconds).
type Stamp = [u64; 3];
type Tree = Vec<(pid_t, Stamp)>;

#[derive(Debug, PartialEq, Eq)]
enum Failure {
    Incomplete,
    Changed,
}

use Failure::{Changed, Incomplete};

fn process(pid: pid_t, descendants: bool) -> Result<(Stamp, Vec<pid_t>), Failure> {
    let mut stamp = [0; 3];
    let mut children = [0; MAX_TREE_PIDS];
    let capacity = if descendants { children.len() } else { 0 };
    // SAFETY: the shim writes three u64s and at most capacity child process IDs.
    let count =
        unsafe { vapor_writer_process(pid, stamp.as_mut_ptr(), children.as_mut_ptr(), capacity) };
    if count == -1 {
        return Err(Incomplete);
    }
    let mut children = children
        .get(..usize::try_from(count).map_err(|_| Changed)?)
        .ok_or(Changed)?
        .to_vec();
    children.sort_unstable();
    Ok((stamp, children))
}

#[cfg(feature = "local-reply")]
pub(super) fn only_child(root: u32) -> Option<u32> {
    let (_, children) = process(root.try_into().ok()?, true).ok()?;
    let [pid] = children.as_slice() else {
        return None;
    };
    u32::try_from(*pid).ok().filter(|&pid| pid != 0)
}

#[cfg(feature = "local-reply")]
pub(super) fn open_writers(
    child: u32,
    deadline: Instant,
) -> Option<super::child_writers::OpenWriters> {
    let pid = pid_t::try_from(child).ok()?;
    let (stamp, _) = process(pid, false).ok()?;
    let files = writers(&vec![(pid, stamp)], deadline).ok()?;
    Some(
        files
            .into_iter()
            .map(|w| (PathBuf::from(w.path), (w.file[0], w.file[1])))
            .collect(),
    )
}

fn tree(
    root: pid_t,
    mut read: impl FnMut(pid_t) -> Result<(Stamp, Vec<pid_t>), Failure>,
) -> Result<Tree, Failure> {
    let mut pending = vec![(root, None)];
    let mut seen = Vec::new();
    while let Some(&(pid, parent)) = pending.get(seen.len()) {
        let (stamp, children) = read(pid)?;
        if parent.is_some_and(|ppid| stamp[0] != ppid)
            || pending.len() + children.len() > MAX_TREE_PIDS
        {
            return Err(Changed);
        }
        for child in children {
            if child <= 0 || pending.iter().any(|&(p, _)| p == child) {
                return Err(Changed);
            }
            pending.push((child, Some(pid as u64)));
        }
        seen.push((pid, stamp));
    }
    Ok(seen)
}

fn descriptors(pid: pid_t, limit: usize, deadline: Instant) -> Result<Vec<proc_fdinfo>, Failure> {
    let empty = proc_fdinfo {
        proc_fd: -1,
        proc_fdtype: 0,
    };
    let mut fds = vec![empty; (limit + 1).min(128)];
    loop {
        if Instant::now() >= deadline {
            return Err(Incomplete);
        }
        let bytes = std::mem::size_of_val(fds.as_slice());
        // SAFETY: the supplied byte count is the size of the initialized slice.
        let wrote = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDLISTFDS,
                0,
                fds.as_mut_ptr().cast(),
                bytes.try_into().map_err(|_| Changed)?,
            )
        };
        let wrote = usize::try_from(wrote).map_err(|_| Incomplete)?;
        if Instant::now() >= deadline || wrote == 0 {
            return Err(Incomplete);
        }
        if wrote > bytes || !wrote.is_multiple_of(size_of::<proc_fdinfo>()) {
            return Err(Changed);
        }
        if wrote < bytes {
            fds.truncate(wrote / size_of::<proc_fdinfo>());
            fds.sort_unstable_by_key(|fd| fd.proc_fd);
            return Ok(fds);
        }
        // A full buffer can hide descriptors. Grow within the tree-wide limit,
        // allowing one extra entry to detect overflow at the limit itself.
        if fds.len() > limit {
            return Err(Changed);
        }
        fds.resize((fds.len() * 2).min(limit + 1), empty);
    }
}

#[derive(PartialEq)]
struct Writer {
    pid: pid_t,
    fd: i32,
    file: [u64; 2], // Device and inode.
    path: OsString,
}

fn writers(processes: &Tree, deadline: Instant) -> Result<Vec<Writer>, Failure> {
    let mut slots = MAX_DESCRIPTORS;
    let mut bytes = MAX_PATH_BYTES;
    let mut writers = Vec::new();
    for &(pid, _) in processes {
        let fds = descriptors(pid, slots, deadline).map_err(|reason| match reason {
            Changed => Changed,
            Incomplete => unavailable(&writers),
        })?;
        slots = slots.checked_sub(fds.len()).ok_or(Changed)?;
        let mut previous = -1;
        for entry in fds {
            let fd = entry.proc_fd;
            if fd <= previous || Instant::now() >= deadline {
                return Err(Changed);
            }
            previous = fd;
            if entry.proc_fdtype != libc::PROX_FDTYPE_VNODE as u32 {
                continue;
            }
            let mut file = [0; 2];
            let mut path = [0u8; libc::PATH_MAX as usize];
            // SAFETY: the shim writes two u64s and at most path.len() path bytes.
            let n = unsafe {
                vapor_writer_vnode(pid, fd, file.as_mut_ptr(), path.as_mut_ptr(), path.len())
            };
            if n == -1 {
                return Err(unavailable(&writers));
            }
            let n = usize::try_from(n).map_err(|_| Changed)?;
            if n != 0 {
                bytes = bytes.checked_sub(n).ok_or(Changed)?;
                let path = OsString::from_vec(path.get(..n).ok_or(Changed)?.to_vec());
                writers.push(Writer {
                    pid,
                    fd,
                    file,
                    path,
                });
            }
        }
    }
    Ok(writers)
}

fn unavailable(observed: &[Writer]) -> Failure {
    // Never discard an observed writer to retry a later failed descriptor.
    if observed.is_empty() {
        Incomplete
    } else {
        Changed
    }
}

pub(super) fn scan(root: u32, descendants: bool, deadline: Instant) -> WriterScan {
    if root == 0 {
        return WriterScan::Complete(Vec::new());
    }
    let Ok(root) = pid_t::try_from(root) else {
        return WriterScan::Incomplete;
    };
    let deadline = deadline.min(Instant::now() + MAX_WAIT);
    pool::run(deadline, move || {
        match checked_files(
            deadline,
            || {
                tree(root, |pid| {
                    if Instant::now() >= deadline {
                        return Err(Incomplete);
                    }
                    process(pid, descendants)
                })
            },
            writers,
        ) {
            Ok(paths) => WriterScan::Complete(paths),
            Err(Incomplete) => WriterScan::Incomplete,
            Err(Changed) => WriterScan::Changed,
        }
    })
}

fn checked_files(
    deadline: Instant,
    mut snapshot: impl FnMut() -> Result<Tree, Failure>,
    mut inspect: impl FnMut(&Tree, Instant) -> Result<Vec<Writer>, Failure>,
) -> Result<Vec<PathBuf>, Failure> {
    let before = snapshot()?;
    let files = inspect(&before, deadline)?;
    // Bracket both scans with the tree and birth times. A helper exiting,
    // a PID being reused, or a writer changing makes this sample inconclusive.
    if Instant::now() >= deadline
        || !inspect(&before, deadline).is_ok_and(|other| other == files)
        || !snapshot().is_ok_and(|after| after == before)
        || Instant::now() >= deadline
    {
        return Err(Changed);
    }
    Ok(files
        .into_iter()
        .map(|writer| PathBuf::from(writer.path))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::super::writable_paths;
    use super::*;

    // spec[ref session.rotation.at-limit]
    #[test]
    fn dropping_one_of_two_writers_in_a_stable_tree_is_a_conflict() {
        let writer = |fd| Writer {
            pid: 1,
            fd,
            file: [1, fd as u64],
            path: format!("/test/{fd}").into(),
        };
        let mut reads = [vec![writer(3), writer(4)], vec![writer(3)]].into_iter();
        let snapshot = || Ok(vec![(1, [0, 1, 2])]);
        let deadline = Instant::now() + Duration::from_secs(5);
        let changed = checked_files(deadline, snapshot, |_, _| Ok(reads.next().unwrap()));
        assert_eq!(reads.len(), 0);
        assert_eq!(changed, Err(Changed));
        assert_eq!(
            checked_files(deadline, || Err(Incomplete), writers),
            Err(Incomplete)
        );
        assert_eq!(unavailable(&[writer(3)]), Changed);
        assert_eq!(unavailable(&[]), Incomplete);
    }

    #[test]
    fn a_partial_process_tree_is_never_a_unique_writer() {
        let inspect = |extra| {
            tree(1, |pid| {
                let children = match pid {
                    1 => (2..=64).collect(),
                    64 if extra => vec![65],
                    _ => Vec::new(),
                };
                Ok(([1, 2, 3], children))
            })
        };
        assert_eq!(inspect(false).unwrap().len(), MAX_TREE_PIDS);
        assert_eq!(inspect(true), Err(Changed));
        let orphan = tree(1, |pid| {
            Ok(([0, 2, 3], if pid == 1 { vec![2] } else { Vec::new() }))
        });
        assert_eq!(orphan, Err(Changed));
        let conflict = checked_files(
            Instant::now() + MAX_WAIT,
            || tree(1, |_| Ok(([1, 2, 3], vec![2, 2]))),
            |_, _| panic!("cannot inspect an inconsistent tree"),
        );
        assert_eq!(conflict, Err(Changed));
        assert!(writable_paths(u32::MAX, true).is_none());
    }

    // spec[ref session.rotation.at-limit]
    #[test]
    fn a_short_lived_helper_cannot_turn_two_writers_into_one() {
        use std::io::{Read, Write};
        use std::process::{Command, Stdio};

        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("vapor-os-child-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let mut child = Command::new("/bin/sh")
            .current_dir(&dir)
            .env_clear()
            .args([
                "-ec",
                r#"
                exec 3>>client
                /bin/sh -ec 'exec 3>&- 4>>worker; printf .; read -r value'
                printf .
                read -r value || :
            "#,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let mut ready = child.stdout.take().unwrap();
        ready.read_exact(&mut [0]).unwrap();
        // A descriptor list truncated to the first entry must not count as complete.
        assert!(matches!(
            descriptors(pid as pid_t, 1, Instant::now() + MAX_WAIT),
            Err(Changed)
        ));
        let clients = tree(pid as pid_t, |p| process(p, true)).unwrap();
        assert!(writers(&clients, Instant::now()).is_err());
        for _ in 0..4 {
            assert_eq!(writable_paths(pid, false), Some(vec![dir.join("client")]));
            assert_eq!(
                writable_paths(pid, true),
                Some(vec![dir.join("client"), dir.join("worker")])
            );
        }
        let mut previous = false;
        let reused = checked_files(
            Instant::now() + MAX_WAIT,
            || {
                let mut stamp = process(pid as pid_t, false)?.0;
                if previous {
                    stamp[2] += 1;
                }
                previous = true;
                Ok(vec![(pid as pid_t, stamp)])
            },
            writers,
        );
        assert_eq!(reused, Err(Changed), "a reused PID cannot confirm a writer");
        let mut first = true;
        let interrupted = checked_files(
            Instant::now() + MAX_WAIT,
            || {
                if !first {
                    // The child exits after inspection but before the final tree check.
                    child.stdin.as_mut().unwrap().write_all(b"done\n").unwrap();
                    ready.read_exact(&mut [0]).unwrap();
                }
                first = false;
                tree(pid as pid_t, |p| process(p, true))
            },
            writers,
        );
        let settled = writable_paths(pid, true);
        assert!(child.wait().unwrap().success());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(interrupted, Err(Changed));
        assert_eq!(settled, Some(vec![dir.join("client")]));
    }
}
