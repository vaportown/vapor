// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Running a child process within a deadline and an output limit, for landing. Plugins are
//! gone: the registry below finds and runs nothing, and is here until its callers go.

use serde::Serialize;
use serde::de::DeserializeOwned;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Child;

const HOOK_TERMINATE_GRACE: Duration = Duration::from_millis(50);

/// The hook starts as this group's leader. Keep that child unreaped until all
/// group signals have been sent, so the numeric group ID cannot be reused.
#[cfg(unix)]
struct OwnedHookGroup {
    id: nix::unistd::Pid,
    armed: bool,
}

#[cfg(unix)]
impl OwnedHookGroup {
    /// The caller spawned this child with `Command::process_group(0)` and has
    /// not reaped it. Successful spawn establishes group ownership even if the
    /// leader has already exited: macOS's getpgid then returns ESRCH while its
    /// descendants can still hold the inherited pipes and group alive.
    fn for_spawned_group_leader(child: &Child) -> Result<Self, String> {
        let id = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .map(nix::unistd::Pid::from_raw)
            .ok_or_else(|| "hook child has no live process identity".to_string())?;
        match nix::unistd::getpgid(Some(id)) {
            Ok(group) if group == id => {}
            // The known spawn contract and unreaped child retain ownership
            // when macOS can no longer look up the exited group leader.
            Err(nix::errno::Errno::ESRCH) => {}
            Ok(_) => return Err("hook child does not own its process group".to_string()),
            Err(err) => return Err(err.to_string()),
        }
        Ok(Self { id, armed: true })
    }

    fn signal(&self, signal: nix::sys::signal::Signal) -> Result<(), String> {
        match nix::sys::signal::killpg(self.id, signal) {
            Ok(()) | Err(nix::errno::Errno::ESRCH) => Ok(()),
            Err(err) => Err(format!(
                "failed sending {signal} to owned hook group: {err}"
            )),
        }
    }

    fn force_stop(&mut self) -> Result<(), String> {
        let result = self.signal(nix::sys::signal::Signal::SIGKILL);
        self.armed = false;
        result
    }
}

#[cfg(unix)]
impl Drop for OwnedHookGroup {
    fn drop(&mut self) {
        if self.armed {
            // Cancellation cannot await a grace period. Enforce this invocation's
            // lifetime before Child's kill-on-drop can reap the group leader.
            let _ = self.signal(nix::sys::signal::Signal::SIGTERM);
            let _ = self.force_stop();
        }
    }
}

/// An empty registry.
#[derive(Debug, Clone, Default)]
pub struct PluginRegistry {}

impl PluginRegistry {
    pub fn active_capability_plugin(&self, _capability: &str) -> Option<String> {
        None
    }

    pub async fn invoke_json_action<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        _capability: &str,
        _request: &Req,
        _max_timeout: Option<Duration>,
    ) -> Option<Result<(String, Resp), String>> {
        None
    }
}

pub(crate) struct ProcessOutput {
    pub(crate) status: std::process::ExitStatus,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
    /// Bytes past [`Keep::Truncate`]'s limit, read and dropped.
    pub(crate) stdout_dropped: u64,
    pub(crate) stderr_dropped: u64,
}

/// What a process's output beyond its limit does.
#[derive(Clone, Copy)]
pub(crate) enum Keep {
    /// Each stream keeps its first this many bytes and counts the rest, which it
    /// reads and drops so the process never blocks on a full pipe.
    Truncate(u64),
    /// Each stream keeps its last this many bytes and counts the rest, for output
    /// whose end says what went wrong.
    Tail(u64),
}

/// Why a process gave no output: it ran past its deadline, or it failed.
pub(crate) enum Stopped {
    TimedOut(String),
    Failed(String),
}

/// Reads one stream within `keep`: the bytes kept and how many were dropped.
pub(crate) async fn read_stream(
    stream: Option<impl tokio::io::AsyncRead + Unpin>,
    keep: Keep,
    what: &str,
) -> Result<(Vec<u8>, u64), String> {
    let mut buf = Vec::new();
    let Some(stream) = stream else {
        return Ok((buf, 0));
    };
    let limit = match keep {
        Keep::Truncate(n) => n,
        Keep::Tail(n) => return read_tail(stream, n as usize, what).await,
    };
    let mut taken = stream.take(limit + 1);
    taken
        .read_to_end(&mut buf)
        .await
        .map_err(|err| format!("failed reading {what}: {err}"))?;
    if buf.len() as u64 <= limit {
        return Ok((buf, 0));
    }
    buf.truncate(limit as usize);
    let rest = tokio::io::copy(&mut taken.into_inner(), &mut tokio::io::sink())
        .await
        .map_err(|err| format!("failed reading {what}: {err}"))?;
    Ok((buf, rest + 1))
}

/// Reads a stream to its end and keeps its last `keep` bytes, holding at most
/// twice that at once.
async fn read_tail(
    mut stream: impl tokio::io::AsyncRead + Unpin,
    keep: usize,
    what: &str,
) -> Result<(Vec<u8>, u64), String> {
    let mut buf = Vec::new();
    let mut dropped = 0u64;
    let mut chunk = [0u8; 8192];
    loop {
        let read = stream
            .read(&mut chunk)
            .await
            .map_err(|err| format!("failed reading {what}: {err}"))?;
        if read == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..read]);
        if buf.len() > keep.saturating_mul(2).max(chunk.len()) {
            let excess = buf.len() - keep;
            buf.drain(..excess);
            dropped += excess as u64;
        }
    }
    if buf.len() > keep {
        let excess = buf.len() - keep;
        buf.drain(..excess);
        dropped += excess as u64;
    }
    Ok((buf, dropped))
}

pub(crate) async fn collect_output(
    child: &mut Child,
    stdin_payload: &str,
    deadline: tokio::time::Instant,
    name: &str,
    keep: Keep,
) -> Result<ProcessOutput, Stopped> {
    #[cfg(unix)]
    let mut group = OwnedHookGroup::for_spawned_group_leader(child).map_err(Stopped::Failed)?;
    let timeout = deadline.saturating_duration_since(tokio::time::Instant::now());
    // Reserve cleanup inside the caller's budget, including short routing caps.
    let grace = HOOK_TERMINATE_GRACE.min(timeout / 4);
    let io_deadline = deadline - grace * 2;
    let child_stdin = child.stdin.take();
    let child_stdout = child.stdout.take();
    let child_stderr = child.stderr.take();

    let io_and_wait = async {
        let write_stdin = async {
            if let Some(mut stdin) = child_stdin {
                let mut buf = Vec::with_capacity(stdin_payload.len() + 1);
                buf.extend_from_slice(stdin_payload.as_bytes());
                buf.push(b'\n');
                if let Err(err) = stdin.write_all(&buf).await
                    && err.kind() != std::io::ErrorKind::BrokenPipe
                {
                    return Err(format!("failed writing stdin: {err}"));
                }
                let _ = stdin.shutdown().await;
                drop(stdin);
            }
            Ok::<(), String>(())
        };

        let ((), (stdout_bytes, stdout_dropped), (stderr_bytes, stderr_dropped)) = tokio::try_join!(
            write_stdin,
            read_stream(child_stdout, keep, "stdout"),
            read_stream(child_stderr, keep, "stderr"),
        )?;
        // Do not reap while descendants can keep inherited pipes open. A pending
        // wait retains the leader; a completed wait disarms synchronously before
        // any further await, including exceptional loss of child ownership.
        let status_res = child.wait().await;
        #[cfg(unix)]
        {
            group.armed = false;
        }
        let status = status_res.map_err(|err| format!("failed waiting on process: {err}"))?;

        Ok::<ProcessOutput, String>(ProcessOutput {
            status,
            stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
            stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
            stdout_dropped,
            stderr_dropped,
        })
    };

    let result = match tokio::time::timeout_at(io_deadline, io_and_wait).await {
        Ok(result) => result.map_err(Stopped::Failed),
        Err(_) => Err(Stopped::TimedOut(format!(
            "{} timed out after {}ms",
            name,
            timeout.as_millis()
        ))),
    };
    let error = match result {
        Ok(output) => return Ok(output),
        Err(error) => error,
    };
    #[cfg(unix)]
    if group.armed {
        let terminate_result = group.signal(nix::sys::signal::Signal::SIGTERM);
        tokio::time::sleep_until((tokio::time::Instant::now() + grace).min(deadline)).await;
        let stop_result = group.force_stop();
        let _ = tokio::time::timeout_at(deadline, child.wait()).await;
        if let Err(cleanup_error) = terminate_result.and(stop_result) {
            return Err(match error {
                Stopped::TimedOut(m) => Stopped::TimedOut(format!("{m}; {cleanup_error}")),
                Stopped::Failed(m) => Stopped::Failed(format!("{m}; {cleanup_error}")),
            });
        }
    }
    #[cfg(not(unix))]
    {
        let _ = child.start_kill();
        let _ = tokio::time::timeout_at(deadline, child.wait()).await;
    }
    Err(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::path::{Path, PathBuf};
    #[cfg(unix)]
    use std::process::Stdio;
    #[cfg(unix)]
    use std::sync::atomic::{AtomicU64, Ordering};
    #[cfg(unix)]
    use tokio::process::Command;

    #[cfg(unix)]
    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    #[cfg(unix)]
    struct TempDir {
        path: PathBuf,
    }

    #[cfg(unix)]
    impl TempDir {
        fn new(prefix: &str) -> Self {
            let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "vapord-plugins-{prefix}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    #[cfg(unix)]
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "after the timed run: waits on a plugin timeout and reaps its child (scripts/long-tests.sh)"]
    async fn routing_execution_deadline_kills_and_reaps_the_owned_child() {
        // The child has no way to exit until the routing deadline stops it.
        let mut child = Command::new("/bin/sh")
            .args(["-c", "while :; do :; done"])
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        assert!(child.id().is_some());
        let result = collect_output(
            &mut child,
            "{}",
            tokio::time::Instant::now() + Duration::from_millis(40),
            "blocked-router",
            Keep::Truncate(1024),
        )
        .await;
        assert!(
            matches!(result, Err(Stopped::TimedOut(_))),
            "a process past its deadline must be reported as timed out"
        );
        assert!(
            child.try_wait().unwrap().is_some(),
            "timed-out child must be reaped"
        );
        assert!(child.id().is_none());
    }

    #[cfg(unix)]
    async fn spawn_descendant_fixture(
        tmp: &TempDir,
        ignore_termination: bool,
    ) -> (Child, tokio::net::UnixStream, PathBuf) {
        let socket_path = tmp.path().join("s");
        let marker = tmp.path().join("survived");
        let listener = tokio::net::UnixListener::bind(&socket_path).unwrap();
        let child = Command::new("python3")
            .args([
                "-c",
                r#"import os, pathlib, signal, socket, sys
if sys.argv[3] == 'ignore':
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
if os.fork():
    sys.exit(0)
with socket.socket(socket.AF_UNIX) as connection:
    connection.connect(sys.argv[1])
    connection.sendall(b'R')
    if connection.recv(1):
        pathlib.Path(sys.argv[2]).touch()
        connection.sendall(b'W')
"#,
            ])
            .arg(&socket_path)
            .arg(&marker)
            .arg(if ignore_termination {
                "ignore"
            } else {
                "handle"
            })
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        // The limit covers the Python start, which a loaded runner can stretch past
        // two seconds; the fixture connects as soon as it runs.
        let (mut connection, _) = tokio::time::timeout(Duration::from_secs(20), listener.accept())
            .await
            .expect("owned descendant connects")
            .unwrap();
        assert_eq!(connection.read_u8().await.unwrap(), b'R');
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                // Observe the leader's exit without reaping it: its descendant
                // still owns the pipes, and cleanup must retain the group ID.
                let mut info = unsafe { std::mem::zeroed::<nix::libc::siginfo_t>() };
                let result = unsafe {
                    nix::libc::waitid(
                        nix::libc::P_PID,
                        child.id().unwrap() as nix::libc::id_t,
                        &mut info,
                        nix::libc::WEXITED | nix::libc::WNOWAIT | nix::libc::WNOHANG,
                    )
                };
                assert_eq!(result, 0, "observe unreaped fixture leader");
                if info.si_signo == nix::libc::SIGCHLD {
                    break;
                }
                // A timer rather than a spin, which held a CPU the fixture needed.
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("fixture leader exits before hook collection");
        (child, connection, marker)
    }

    #[cfg(unix)]
    async fn assert_descendant_stopped(connection: &mut tokio::net::UnixStream, marker: &Path) {
        // If the timed-out descendant is still running, let it finish itself
        // before asserting, so the red regression leaves no fixture orphan.
        let _ = connection.write_all(b"P").await;
        let mut acknowledgement = [0];
        let response = tokio::time::timeout(
            Duration::from_secs(1),
            connection.read(&mut acknowledgement),
        )
        .await;
        // Linux can reset the socket when the killed peer has unread data;
        // macOS reports EOF. Both prove closure, while a surviving child sends
        // an acknowledgement and writes the marker checked below.
        assert!(
            matches!(&response, Ok(Ok(0)))
                || matches!(&response, Ok(Err(error)) if error.kind() == std::io::ErrorKind::ConnectionReset),
            "descendant survived: {response:?}"
        );
        assert!(
            !marker.exists(),
            "descendant wrote after its hook timed out"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "after the timed run: starts Python and waits on its descendant (scripts/long-tests.sh)"]
    async fn routing_timeout_stops_descendant_after_its_parent_exits() {
        for ignore_termination in [false, true] {
            let tmp = TempDir::new("d");
            let (mut child, mut connection, marker) =
                spawn_descendant_fixture(&tmp, ignore_termination).await;
            let result = collect_output(
                &mut child,
                "{}",
                tokio::time::Instant::now() + Duration::from_millis(40),
                "descendant-router",
                Keep::Truncate(1024),
            )
            .await;
            assert_descendant_stopped(&mut connection, &marker).await;
            assert!(
                matches!(result, Err(Stopped::TimedOut(_))),
                "a process past its deadline must be reported as timed out"
            );
            assert!(child.try_wait().unwrap().is_some());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "after the timed run: starts a child process (scripts/long-tests.sh)"]
    async fn hook_group_rejects_a_live_child_outside_its_owned_group() {
        let mut child = Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let result = OwnedHookGroup::for_spawned_group_leader(&child);
        let rejected = result.is_err();
        drop(result);
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        assert!(rejected, "a live foreign group must remain rejected");
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "after the timed run: starts Python and waits on its descendant (scripts/long-tests.sh)"]
    async fn cancelled_routing_hook_stops_its_owned_descendant() {
        use std::future::Future;
        use std::task::Poll;

        let tmp = TempDir::new("d");
        let (mut child, mut connection, marker) = spawn_descendant_fixture(&tmp, true).await;
        let mut operation = Box::pin(collect_output(
            &mut child,
            "{}",
            tokio::time::Instant::now() + Duration::from_secs(30),
            "cancelled-router",
            Keep::Truncate(1024),
        ));
        let pending =
            std::future::poll_fn(|cx| Poll::Ready(operation.as_mut().poll(cx).is_pending())).await;
        assert!(pending, "fixture must be blocked before cancellation");
        drop(operation);
        assert_descendant_stopped(&mut connection, &marker).await;
        tokio::time::timeout(Duration::from_secs(1), child.wait())
            .await
            .expect("cancelled owned leader is reaped")
            .unwrap();
    }
}
