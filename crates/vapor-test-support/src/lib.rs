// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Helpers shared by the workspace's tests. Nothing here is built into a shipped binary.
#![cfg(unix)]

#[cfg(feature = "grok")]
pub mod grok;
pub mod vcr;

use std::io::{PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Mutex;

/// Writes an executable script with permission bits `mode` for a test to run directly.
///
/// The test process never holds the file open for writing. Another test thread that forks
/// while this process holds a file open for writing carries the writer into its child until
/// that child execs, and running the script meanwhile fails with "Text file busy"
/// (`ETXTBSY` on Linux). Renaming the file afterwards does not help a writer in the test
/// process: the busy count belongs to the file, which keeps it through a rename.
///
/// One writer process per test binary does the writing. It is forked the first time this is
/// called, and right away closes every descriptor it inherited but its two pipe ends, so it
/// holds no file another test opened; that, not the moment of the fork, is what makes it
/// safe. It receives the path, mode, and bytes over a pipe, writes them to a temporary name
/// in the same folder, sets the mode, closes the file, and renames it over `path`, so a
/// script being rewritten is never seen half-written. It answers once that is done, and it
/// exits when the test binary does, since its input then closes.
///
/// The rename replaces the file at `path`: other hard links to the old file keep the old
/// bytes. A symbolic link at `path` is refused rather than replaced, since a test that
/// passes one expects its target to change.
///
/// # Panics
///
/// If `path` is a symbolic link, if its last component leaves no room for the temporary
/// name, or if the writer cannot be started, has died, or cannot write the file.
pub fn write_executable(path: impl AsRef<Path>, body: impl AsRef<[u8]>, mode: u32) {
    request(path.as_ref(), Request::Write(body.as_ref()), mode);
}

/// Prepare a script before starting a timed probe. On a busy Mac, the first
/// launch of a new executable can take longer than the probe's entire deadline.
/// Exit before the body so setup can't consume a reply or record a client call.
pub fn write_ready_script(path: impl AsRef<Path>, script: &str, mode: u32) {
    use vapor_os::paths::Platform;

    // Other platforms can run the file directly. An extra interpreter
    // process per fixture adds up across the timed Linux workspace run.
    if Platform::current() != Platform::MacOs {
        return write_executable(path, script, mode);
    }
    prepare_script(path.as_ref(), script, mode);
}

fn prepare_script(path: &Path, script: &str, mode: u32) {
    let (interpreter, body) = script.split_once('\n').expect("missing interpreter");
    let prepare = match interpreter {
        "#!/bin/sh" => "if [ \"$VAPOR_TEST_PREPARE\" = 1 ]; then exit 0; fi",
        "#!/usr/bin/env python3" => {
            "import os\nif os.getenv('VAPOR_TEST_PREPARE') == '1': raise SystemExit(0)"
        }
        _ => panic!("unsupported test interpreter {interpreter}"),
    };
    let script = format!("{interpreter}\n{prepare}\n{body}");
    write_executable(path, script, mode);
    let status = std::process::Command::new(path)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("VAPOR_TEST_PREPARE", "1")
        .status()
        .unwrap_or_else(|e| panic!("could not launch {}: {e}", path.display()));
    assert!(
        status.success(),
        "preparing {} returned {status}",
        path.display()
    );
}

/// Copies the program at `from` to `to` with its permission bits, the way
/// [`write_executable`] writes a script: the writer process reads `from` and writes the
/// copy, so the test process never holds `to` open for writing.
///
/// # Panics
///
/// As [`write_executable`] does, and if `from` cannot be read.
pub fn copy_executable(from: impl AsRef<Path>, to: impl AsRef<Path>) {
    use std::os::unix::fs::PermissionsExt;
    let from = from.as_ref();
    let mode = std::fs::metadata(from)
        .unwrap_or_else(|e| panic!("vapor-test-support could not read {}: {e}", from.display()))
        .permissions()
        .mode()
        & 0o7777;
    request(
        to.as_ref(),
        Request::Copy(from.as_os_str().as_bytes()),
        mode,
    );
}

/// What the writer puts at a path: these bytes, or a copy of the file at this path.
enum Request<'a> {
    Write(&'a [u8]),
    Copy(&'a [u8]),
}

fn request(path: &Path, what: Request<'_>, mode: u32) {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        panic!(
            "vapor-test-support will not write {}: it is a symbolic link, which the writer \
             would replace rather than write through; pass the link's target",
            path.display()
        );
    }
    let name = path.file_name().map_or(0, |name| name.len());
    if name + PARTIAL.len() > NAME_MAX {
        panic!(
            "vapor-test-support will not write {}: its name is over {} bytes, so the \
             temporary name it is written under first would be too long",
            path.display(),
            NAME_MAX - PARTIAL.len()
        );
    }
    // A test that panicked while writing left the writer cleared, never half-used.
    let mut slot = WRITER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Err(error) = exchange(&mut slot, path.as_os_str().as_bytes(), mode, what) {
        // Start a fresh writer next time: the pipes may be out of step after a failure.
        if let Some(writer) = slot.take() {
            writer.stop();
        }
        panic!(
            "vapor-test-support could not write {}: {error}",
            path.display()
        );
    }
}

struct Writer {
    requests: PipeWriter,
    answers: PipeReader,
    pid: libc::pid_t,
}

impl Writer {
    /// Closes the writer's input, so it exits, and reaps it, so it leaves no zombie.
    fn stop(self) {
        let Writer {
            requests,
            answers,
            pid,
        } = self;
        drop(requests);
        drop(answers);
        let mut status = 0;
        // SAFETY: `pid` is this writer's own child, reaped only here.
        while unsafe { libc::waitpid(pid, &mut status, 0) } == -1 && errno() == libc::EINTR {}
    }
}

static WRITER: Mutex<Option<Writer>> = Mutex::new(None);

fn exchange(
    slot: &mut Option<Writer>,
    path: &[u8],
    mode: u32,
    what: Request<'_>,
) -> Result<(), String> {
    let (kind, body) = match what {
        Request::Write(body) => (WRITE, body),
        Request::Copy(source) => (COPY, source),
    };
    for path in [path, if kind == COPY { body } else { path }] {
        if path.is_empty() || path.len() > PATH_MAX || path.contains(&0) {
            return Err("a path is empty, too long, or holds a NUL byte".into());
        }
    }
    if slot.is_none() {
        *slot = Some(start()?);
    }
    let writer = slot.as_mut().expect("writer started");
    let mut request = Vec::with_capacity(17 + path.len());
    request.push(kind);
    request.extend_from_slice(&(path.len() as u32).to_ne_bytes());
    request.extend_from_slice(path);
    request.extend_from_slice(&mode.to_ne_bytes());
    request.extend_from_slice(&(body.len() as u64).to_ne_bytes());
    let dead = |e: std::io::Error| format!("the script writer process has stopped ({e})");
    writer.requests.write_all(&request).map_err(dead)?;
    writer.requests.write_all(body).map_err(dead)?;
    let mut answer = [0u8; 4];
    writer.answers.read_exact(&mut answer).map_err(dead)?;
    match i32::from_ne_bytes(answer) {
        0 => Ok(()),
        errno => Err(std::io::Error::from_raw_os_error(errno).to_string()),
    }
}

const PATH_MAX: usize = 4096;
/// The longest file name, in bytes, on Linux and macOS file systems.
const NAME_MAX: usize = 255;
/// Appended to a script's path for the name it is written under before the rename. Short,
/// since the name with it has to stay within `NAME_MAX`.
const PARTIAL: &[u8] = b".~w";
/// The request kinds: write the bytes sent, or copy the file at the path sent.
const WRITE: u8 = 0;
const COPY: u8 = 1;

fn start() -> Result<Writer, String> {
    // Both pipes are close-on-exec, so programs other tests start do not keep them.
    let (request_in, requests) = std::io::pipe().map_err(|e| format!("pipe: {e}"))?;
    let (answers, answer_out) = std::io::pipe().map_err(|e| format!("pipe: {e}"))?;
    let (keep_in, keep_out) = (request_in.as_raw_fd(), answer_out.as_raw_fd());
    let last = fallback_last();
    // SAFETY: the child calls only async-signal-safe functions (close, dup2, open, read,
    // write, fchmod, rename, unlink, _exit) and allocates nothing, so forking a threaded process is sound.
    match unsafe { libc::fork() } {
        -1 => Err(format!("fork: {}", std::io::Error::last_os_error())),
        0 => unsafe { serve(keep_in, keep_out, last) },
        pid => Ok(Writer {
            requests,
            answers,
            pid,
        }),
    }
}

/// The writer process: it keeps only its two pipe ends, so it holds nothing another test
/// waits on, then writes each requested file until its input closes.
unsafe fn serve(input: RawFd, output: RawFd, last: RawFd) -> ! {
    unsafe {
        let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
        for fd in 0..3 {
            if null >= 0 && null != fd {
                libc::dup2(null, fd);
            }
        }
        close_all_but(input, output, null, last);
        let mut path = [0u8; PATH_MAX + 1];
        let mut partial = [0u8; PATH_MAX + PARTIAL.len() + 1];
        let mut source = [0u8; PATH_MAX + 1];
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let mut kind = [0u8; 1];
            if !read_exact(input, &mut kind) {
                libc::_exit(0);
            }
            let mut word = [0u8; 4];
            if !read_exact(input, &mut word) {
                libc::_exit(1);
            }
            let length = u32::from_ne_bytes(word) as usize;
            if length > PATH_MAX || !read_exact(input, &mut path[..length]) {
                libc::_exit(1);
            }
            path[length] = 0;
            partial[..length].copy_from_slice(&path[..length]);
            partial[length..length + PARTIAL.len()].copy_from_slice(PARTIAL);
            partial[length + PARTIAL.len()] = 0;
            let mut long = [0u8; 8];
            if !read_exact(input, &mut word) || !read_exact(input, &mut long) {
                libc::_exit(1);
            }
            let mode = u32::from_ne_bytes(word);
            let mut left = u64::from_ne_bytes(long);
            let fd = libc::open(
                partial.as_ptr().cast(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            );
            let mut error = if fd < 0 { errno() } else { 0 };
            if kind[0] == COPY {
                let length = left as usize;
                if length > PATH_MAX || !read_exact(input, &mut source[..length]) {
                    libc::_exit(1);
                }
                source[length] = 0;
                let from = libc::open(source.as_ptr().cast(), libc::O_RDONLY | libc::O_CLOEXEC);
                if from < 0 && error == 0 {
                    error = errno();
                }
                while from >= 0 && error == 0 {
                    let n = libc::read(from, buffer.as_mut_ptr().cast(), buffer.len());
                    if n > 0 {
                        if !write_all(fd, &buffer[..n as usize]) {
                            error = errno();
                        }
                    } else if n == 0 {
                        break;
                    } else if errno() != libc::EINTR {
                        error = errno();
                    }
                }
                if from >= 0 {
                    libc::close(from);
                }
                left = 0;
            }
            while left > 0 {
                let take = left.min(buffer.len() as u64) as usize;
                if !read_exact(input, &mut buffer[..take]) {
                    libc::_exit(1);
                }
                left -= take as u64;
                if error == 0 && !write_all(fd, &buffer[..take]) {
                    error = errno();
                }
            }
            if fd >= 0 {
                if error == 0 && libc::fchmod(fd, mode as libc::mode_t) != 0 {
                    error = errno();
                }
                if libc::close(fd) != 0 && error == 0 {
                    error = errno();
                }
                if error == 0 && libc::rename(partial.as_ptr().cast(), path.as_ptr().cast()) != 0 {
                    error = errno();
                }
                if error != 0 {
                    libc::unlink(partial.as_ptr().cast());
                }
            }
            if !write_all(output, &error.to_ne_bytes()) {
                libc::_exit(1);
            }
        }
    }
}

fn errno() -> i32 {
    std::io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO)
}

unsafe fn read_exact(fd: RawFd, mut buf: &mut [u8]) -> bool {
    while !buf.is_empty() {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            buf = &mut buf[n as usize..];
        } else if n == 0 || errno() != libc::EINTR {
            return false;
        }
    }
    true
}

unsafe fn write_all(fd: RawFd, mut buf: &[u8]) -> bool {
    while !buf.is_empty() {
        let n = unsafe { libc::write(fd, buf.as_ptr().cast(), buf.len()) };
        if n > 0 {
            buf = &buf[n as usize..];
        } else if n == 0 || errno() != libc::EINTR {
            return false;
        }
    }
    true
}

/// Keep other tests' descriptors out of a fixture after exec. The child's
/// error pipe must remain open until exec so spawn can report a failure.
pub fn inherit_only_stdio(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;

    // Resolve the fallback limit before the fork. The callback must not call sysconf.
    let last = fallback_last();
    // SAFETY: after fork, use only close_range or fcntl in the child.
    unsafe {
        command.pre_exec(move || {
            close_range(3, RawFd::MAX, Close::OnExec, last);
            Ok(())
        });
    }
}

enum Close {
    Immediately,
    OnExec,
}

// Bound the number of calls on systems without a range syscall.
fn fallback_last() -> RawFd {
    // SAFETY: sysconf takes a constant and does not dereference pointers.
    match unsafe { libc::sysconf(libc::_SC_OPEN_MAX) } {
        limit @ 1..=65_536 => limit as RawFd - 1,
        _ => 65_535,
    }
}

/// Closes every descriptor from 3 up except the ones kept.
unsafe fn close_all_but(a: RawFd, b: RawFd, c: RawFd, last: RawFd) {
    let mut keep = [a, b, c];
    keep.sort_unstable();
    let mut from = 3;
    for fd in keep {
        if fd >= from {
            unsafe { close_range(from, fd - 1, Close::Immediately, last) };
            from = fd + 1;
        }
    }
    unsafe { close_range(from, RawFd::MAX, Close::Immediately, last) };
}

unsafe fn close_range(first: RawFd, last: RawFd, when: Close, fallback: RawFd) {
    if first > last {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        let flags = match when {
            Close::Immediately => 0,
            Close::OnExec => libc::CLOSE_RANGE_CLOEXEC,
        };
        if unsafe { libc::syscall(libc::SYS_close_range, first as u32, last as u32, flags) } == 0 {
            return;
        }
    }
    for fd in first..=last.min(fallback) {
        match when {
            Close::Immediately => unsafe { libc::close(fd) },
            Close::OnExec => unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    fn dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("vapor-test-support-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn preparing_a_script_leaves_the_first_call_to_the_test() {
        let dir = dir("ready");
        for (name, body) in [
            ("sh", "#!/bin/sh\necho \"$*\" >> \"$0.calls\"\nexit 3\n"),
            (
                "python",
                r#"#!/usr/bin/env python3
import sys
with open(sys.argv[0] + '.calls', 'a') as f:
    print(*sys.argv[1:], file=f)
sys.exit(3)
"#,
            ),
        ] {
            let script = dir.join(name);
            let calls = script.with_extension("calls");
            // Exercise the Mac preparation branch on Linux CI too.
            prepare_script(&script, body, 0o700);
            assert!(!calls.exists());
            let status = Command::new(&script)
                .args(["auth", "status"])
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(3));
            assert_eq!(std::fs::read_to_string(calls).unwrap(), "auth status\n");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_written_script_runs_with_its_mode() {
        let dir = dir("mode");
        let script = dir.join("say");
        write_executable(&script, "#!/bin/sh\necho \"it's $1\"\n", 0o700);
        let mode = std::fs::metadata(&script).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let out = Command::new(&script).arg("ok").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "it's ok\n");
        // A second write replaces the file whole, by a rename (a new inode), leaves no
        // partial file behind, and a large body arrives whole.
        use std::os::unix::fs::MetadataExt;
        let before = std::fs::metadata(&script).unwrap().ino();
        let big = format!("#!/bin/sh\n# {}\necho big\n", "x".repeat(200_000));
        write_executable(&script, &big, 0o755);
        assert_eq!(std::fs::read(&script).unwrap(), big.as_bytes());
        assert_ne!(std::fs::metadata(&script).unwrap().ino(), before);
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("say")]);
        let out = Command::new(&script).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "big\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_write_the_writer_cannot_make_fails_the_test_and_the_next_one_works() {
        let dir = dir("missing");
        write_executable(dir.join("first"), "#!/bin/sh\n", 0o755);
        let old = WRITER.lock().unwrap().as_ref().map(|w| w.pid).unwrap();
        let failed = std::panic::catch_unwind(|| {
            write_executable(dir.join("no/such/folder/x"), "#!/bin/sh\n", 0o755)
        });
        let message = *failed.unwrap_err().downcast::<String>().unwrap();
        assert!(message.contains("could not write"), "{message}");
        // The replaced writer was reaped, not left a zombie.
        let mut status = 0;
        assert_eq!(
            unsafe { libc::waitpid(old, &mut status, libc::WNOHANG) },
            -1
        );
        assert_eq!(errno(), libc::ECHILD);
        write_executable(dir.join("x"), "#!/bin/sh\n", 0o755);
        assert!(dir.join("x").is_file());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_copied_program_keeps_its_bytes_and_mode_and_runs() {
        let dir = dir("copy");
        let source = dir.join("source");
        write_executable(&source, "#!/bin/sh\necho copied\n", 0o750);
        let copy = dir.join("copy");
        copy_executable(&source, &copy);
        assert_eq!(
            std::fs::read(&copy).unwrap(),
            std::fs::read(&source).unwrap()
        );
        let mode = std::fs::metadata(&copy).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o750);
        let out = Command::new(&copy).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "copied\n");
        let missing = std::panic::catch_unwind(|| copy_executable(dir.join("none"), &copy));
        assert!(missing.is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_symbolic_link_or_an_overlong_name_is_refused_with_the_reason() {
        let dir = dir("refused");
        let target = dir.join("target");
        write_executable(&target, "#!/bin/sh\n", 0o755);
        let link = dir.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let refused = std::panic::catch_unwind(|| write_executable(&link, "#!/bin/sh\n", 0o755));
        let message = *refused.unwrap_err().downcast::<String>().unwrap();
        assert!(message.contains("symbolic link"), "{message}");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let longest = dir.join("n".repeat(NAME_MAX - PARTIAL.len()));
        write_executable(&longest, "#!/bin/sh\n", 0o755);
        let over = dir.join("n".repeat(NAME_MAX - PARTIAL.len() + 1));
        let refused = std::panic::catch_unwind(|| write_executable(&over, "#!/bin/sh\n", 0o755));
        let message = *refused.unwrap_err().downcast::<String>().unwrap();
        assert!(message.contains("temporary name"), "{message}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    // Many threads write and at once run fresh scripts while others spawn programs.
    #[test]
    fn scripts_run_at_once_while_other_threads_spawn() {
        let dir = dir("race");
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    for i in 0..10 {
                        let script = dir.join(format!("s{t}-{i}"));
                        write_executable(&script, format!("#!/bin/sh\necho {t}-{i}\n"), 0o755);
                        let out = Command::new(&script)
                            .output()
                            .expect("run the fresh script");
                        assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{t}-{i}\n"));
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
