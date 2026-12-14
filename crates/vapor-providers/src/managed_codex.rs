// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local Diocles work seats. Keys select authority bindings, never executable paths.
use serde::Deserialize;
use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use vapor_core::contracts::SpawnSpec;
use vapor_proto::{AccountRecord, UsageSnapshot};

pub const PREFIX: &str = "codex:managed:";

#[derive(Debug, Deserialize)]
pub struct ManagedCodexSeat {
    pub label: String,
    pub profile_key: String,
    pub reason: String,
    pub identity: Option<String>,
    pub ready: bool,
}

#[derive(Deserialize)]
pub struct Observation {
    pub reason: String,
    pub usage: Option<UsageSnapshot>,
    pub payer_key: Option<String>,
    pub plan: Option<String>,
}

pub fn valid_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// Old/manual enrollments must not turn a managed, personal or control home into a raw launch.
pub fn owns_profile(_home: &Path, path: &Path) -> bool {
    fn reserved(path: &Path) -> bool {
        path.ancestors().any(|dir| {
            dir.file_name()
                .and_then(OsStr::to_str)
                .is_some_and(valid_key)
                && dir
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(OsStr::to_str)
                    .is_some_and(|name| matches!(name, "codex-profiles" | "codex-personal"))
        })
    }
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    reserved(path) || reserved(&resolved)
}

fn node() -> io::Result<PathBuf> {
    for bin in [
        "/opt/homebrew/bin/node",
        "/usr/local/bin/node",
        "/usr/bin/node",
    ] {
        if Path::new(bin).is_file() {
            return Ok(bin.into());
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "Diocles requires a system Node runtime",
    ))
}

fn arguments(home: &Path, op: &str) -> io::Result<Vec<String>> {
    const LEN: usize = include_bytes!("managed_codex.mjs").len();
    let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/managed_codex.z"));
    let script = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(bytes, LEN)
        .ok()
        .filter(|text| text.len() == LEN)
        .and_then(|text| String::from_utf8(text).ok())
        .ok_or_else(|| {
            io::Error::other("Cannot read the managed Codex client. Reinstall Vapor.")
        })?;
    Ok(vec![
        "--input-type=module".into(),
        "-e".into(),
        script,
        "--".into(),
        op.into(),
        home.to_string_lossy().into_owned(),
    ])
}

fn read_output(home: &Path, op: &str, key: Option<&str>) -> io::Result<Vec<u8>> {
    let mut command = Command::new(node()?);
    command
        .args(arguments(home, op)?)
        .args(key)
        .current_dir(std::env::temp_dir())
        .env("HOME", home)
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH");
    let (status, bytes) = if matches!(op, "qualify" | "observe") {
        command.arg("--watch-parent");
        // The bridge cancels first. EOF also asks the manager to finalize its journal.
        // Verification allows two 15s startup RPCs after its 60s soft deadline.
        // Both paths leave a separate grace period for native close and journal finalization.
        crate::native_output::read_observer(
            command,
            Duration::from_secs(if op == "qualify" { 90 } else { 35 }),
            131072,
            Duration::from_secs(15),
        )?
    } else {
        crate::native_output::read(command, Duration::from_secs(8), 131072)?
    };
    if !status.success() {
        return Err(io::Error::other("Diocles authority unavailable"));
    }
    Ok(bytes)
}

fn read<T: serde::de::DeserializeOwned>(home: &Path, op: &str, key: Option<&str>) -> io::Result<T> {
    serde_json::from_slice(&read_output(home, op, key)?).map_err(io::Error::other)
}

pub fn inventory(home: &Path) -> io::Result<Vec<ManagedCodexSeat>> {
    if !home.join(".config/oh/config.json").is_file()
        && !home.join(".config/diocles/config.json").is_file()
    {
        return Ok(vec![]);
    }
    let rows: Vec<ManagedCodexSeat> = read(home, "inventory", None)?;
    if rows.len() > 64
        || rows.iter().any(|r| {
            !valid_key(&r.profile_key)
                || r.label.is_empty()
                || r.label.len() > 254
                || r.ready != (r.reason == "ready")
        })
    {
        return Err(io::Error::other("Invalid Diocles inventory"));
    }
    Ok(rows)
}
/// Only the profile manager can open the qualified app server for a managed seat.
pub(crate) fn models(home: &Path, key: &str, deadline: Instant) -> io::Result<String> {
    if !valid_key(key) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid Diocles binding",
        ));
    }
    let mut command = Command::new(node()?);
    command
        .args(arguments(home, "models")?)
        .arg(key)
        .current_dir(std::env::temp_dir())
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH");
    catalog_output(home, key, command, deadline)
}

fn catalog_output(
    home: &Path,
    key: &str,
    mut command: Command,
    deadline: Instant,
) -> io::Result<String> {
    use std::collections::BTreeSet;
    use std::sync::{Condvar, LazyLock, Mutex};
    type Binding = (PathBuf, String);
    static PENDING: LazyLock<Mutex<BTreeSet<Binding>>> = LazyLock::new(Mutex::default);
    static AVAILABLE: Condvar = Condvar::new();

    // The worker owns the slot, including during cleanup after a caller times out.
    // Spawn failure and unwinding release it through the same path.
    struct Slot(Binding);
    impl Drop for Slot {
        fn drop(&mut self) {
            PENDING
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.0);
            AVAILABLE.notify_all();
        }
    }

    let binding = (home.to_owned(), key.to_owned());
    let slot = {
        let pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        let (mut pending, _) = AVAILABLE
            .wait_timeout_while(
                pending,
                deadline.saturating_duration_since(Instant::now()),
                |p| p.len() >= 4 || p.contains(&binding),
            )
            .unwrap_or_else(|e| e.into_inner());
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Managed model check timed out",
            ));
        }
        pending.insert(binding.clone());
        Slot(binding)
    };
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    // Diocles closes the app server and archive under its work-profile lock. A
    // short preview timeout cannot kill that transaction or launch another one.
    std::thread::Builder::new()
        .name("vapor-seat-catalog".into())
        .spawn(move || {
            let result = (|| {
                let mut child = command
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .stdout(Stdio::piped())
                    .spawn()?;
                let mut bytes = Vec::new();
                let read = child
                    .stdout
                    .take()
                    .ok_or_else(|| io::Error::other("Missing catalog pipe"))?
                    .take(131073)
                    .read_to_end(&mut bytes);
                let status = child.wait()?;
                read?;
                if !status.success() || bytes.len() > 131072 {
                    return Err(io::Error::other("Managed model check unavailable"));
                }
                String::from_utf8(bytes).map_err(io::Error::other)
            })();
            drop(slot);
            let _ = send.send(result);
        })?;
    receive
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Managed model check timed out"))?
}

pub fn observe(home: &Path, key: &str) -> io::Result<Observation> {
    if !valid_key(key) {
        return Err(io::Error::other("Invalid Diocles binding"));
    }
    read(home, "observe", Some(key))
}
/// Renew the local authority's account-only work proof. This never signs a user in.
pub fn qualify(home: &Path, key: &str) -> io::Result<ManagedCodexSeat> {
    if !valid_key(key) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid Diocles binding",
        ));
    }
    read(home, "qualify", Some(key))
}
pub fn spawn_spec(
    account: &AccountRecord,
    cwd: &str,
    args: Vec<String>,
) -> Result<SpawnSpec, String> {
    let key = account
        .id
        .0
        .strip_prefix(PREFIX)
        .filter(|k| valid_key(k))
        .ok_or("Invalid managed Codex seat")?;
    if account.config_dir.is_some() {
        return Err("A managed Codex seat cannot supply a config directory".into());
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("No local home")?;
    let exe = vapor_os::update::running_program().map_err(|e| e.to_string())?;
    let mut argv = arguments(&home, "launch").map_err(|e| e.to_string())?;
    argv.push(key.into());
    argv.push(exe.to_string_lossy().into_owned());
    argv.extend(args);
    Ok(SpawnSpec {
        program: node()
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .into_owned(),
        argv,
        env: vec![
            ("VAPOR_MANAGED_CODEX_MODEL_BINDING".into(), String::new()),
            ("NODE_OPTIONS".into(), String::new()),
            ("NODE_PATH".into(), String::new()),
        ],
        cwd: cwd.into(),
        initial_prompt_via_queue: true,
    })
}

#[cfg(test)]
mod catalog_tests {
    use super::*;

    #[test]
    fn pass_the_exact_managed_client_script_to_node() {
        let home = Path::new("mock home");
        for op in ["launch", "models", "qualify"] {
            let args = arguments(home, op).unwrap();
            assert_eq!(
                args,
                [
                    "--input-type=module",
                    "-e",
                    include_str!("managed_codex.mjs"),
                    "--",
                    op,
                    "mock home"
                ]
            );
        }
    }

    #[test]
    fn expired_preview_leaves_the_authority_time_to_close_its_work_profile() {
        let dir = std::env::temp_dir().join(format!(
            "vapor-managed-catalog-{:032x}",
            rand::random::<u128>()
        ));
        std::fs::create_dir(&dir).unwrap();
        let mut command = Command::new("/bin/sh");
        command.current_dir(&dir).args([
            "-c",
            "while test ! -f release; do sleep 0.02; done; touch finalized; echo '[]'",
        ]);
        let result = catalog_output(
            &dir,
            "seat",
            command,
            Instant::now() + Duration::from_millis(20),
        );
        // A second request with a budget should wait for the manager's lock instead of
        // treating an overlapping preview as a missing subscription.
        let blocked = catalog_output(
            &dir,
            "seat",
            Command::new("/usr/bin/true"),
            Instant::now() + Duration::from_millis(1),
        );
        std::fs::write(dir.join("release"), "").unwrap();
        let stop = Instant::now() + Duration::from_secs(5);
        while !dir.join("finalized").is_file() && Instant::now() < stop {
            std::thread::sleep(Duration::from_millis(10));
        }
        let finalized = dir.join("finalized").is_file();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(blocked.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(
            finalized,
            "The timed-out model check must let the profile manager finish its operation"
        );
    }
}
