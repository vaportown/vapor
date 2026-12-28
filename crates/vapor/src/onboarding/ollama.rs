// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local Ollama discovery, lifecycle, model download, and warm-up helpers.
//!
//! Every network call targets `127.0.0.1:{port}` over plain HTTP/1.1 without redirects,
//! proxies, or credentials, and reads bounded response bodies.

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::{Request, Response, StatusCode, header};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::time::timeout;
use vapor_home::first_run::{LocalModelInfo, LocalState, OllamaStatus, PullProgress};
use vapor_os::paths::Platform;
use vapor_providers::opencode::local::{
    DEFAULT_KEEP_ALIVE, Installed, LoadedModel, OLLAMA_DOWNLOAD_URL, PullEvent, UNREADABLE,
    format_gb, parse_ps, parse_pull_line, parse_tags, required_disk_bytes, validate_pull_tag,
    warm_request,
};

pub(crate) const PORT: u16 = 11434;

const PROBE_TIMEOUT: Duration = Duration::from_millis(1_500);
const START_CHECK_TIMEOUT: Duration = Duration::from_secs(1);
const START_POLL_TIMEOUT: Duration = Duration::from_millis(500);
const START_WAIT: Duration = Duration::from_secs(10);
const PULL_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const PULL_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const WARM_TIMEOUT: Duration = Duration::from_secs(120);
const BREW_INSTALL_TIMEOUT: Duration = Duration::from_secs(600);

const TAGS_LIMIT: usize = 2 * 1024 * 1024;
const PS_LIMIT: usize = 2 * 1024 * 1024;
const WARM_LIMIT: usize = 128 * 1024;
const ERROR_LIMIT: usize = 4 * 1024;
const PULL_LINE_LIMIT: usize = 64 * 1024;

/// Runs a local async future on a temporary single-threaded Tokio runtime for synchronous callers.
fn wait<T>(work: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("Vapor could not start local Ollama runtime: {error}"))?
        .block_on(work)
}

fn find_program_in(
    path_var: Option<&OsStr>,
    platform: Platform,
    name: &str,
    fallbacks: &[PathBuf],
) -> Option<PathBuf> {
    if let Some(paths) = path_var {
        for dir in std::env::split_paths(paths) {
            if platform == Platform::Windows {
                let exe = dir.join(format!("{name}.exe"));
                if exe.is_file() {
                    return Some(exe);
                }
            }
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    fallbacks.iter().find(|path| path.is_file()).cloned()
}

pub(crate) fn find_ollama() -> Option<PathBuf> {
    let platform = Platform::current();
    let fallbacks: Vec<PathBuf> = match platform {
        Platform::MacOs => vec![
            PathBuf::from("/Applications/Ollama.app/Contents/Resources/ollama"),
            PathBuf::from("/opt/homebrew/bin/ollama"),
            PathBuf::from("/usr/local/bin/ollama"),
        ],
        Platform::Linux => vec![
            PathBuf::from("/usr/local/bin/ollama"),
            PathBuf::from("/usr/bin/ollama"),
        ],
        Platform::Windows | Platform::Other => Vec::new(),
    };
    find_program_in(
        std::env::var_os("PATH").as_deref(),
        platform,
        "ollama",
        &fallbacks,
    )
}

pub(crate) fn find_brew() -> Option<PathBuf> {
    let platform = Platform::current();
    let fallbacks: Vec<PathBuf> = match platform {
        Platform::MacOs => vec![
            PathBuf::from("/opt/homebrew/bin/brew"),
            PathBuf::from("/usr/local/bin/brew"),
        ],
        Platform::Linux => vec![
            Path::new("/home")
                .join("linuxbrew")
                .join(".linuxbrew/bin/brew"),
        ],
        Platform::Windows | Platform::Other => Vec::new(),
    };
    find_program_in(
        std::env::var_os("PATH").as_deref(),
        platform,
        "brew",
        &fallbacks,
    )
}

fn has_ollama_app() -> bool {
    Platform::current() == Platform::MacOs && Path::new("/Applications/Ollama.app").is_dir()
}

fn models_dir_with(home: &Path, ollama_models: Option<&OsStr>) -> PathBuf {
    if let Some(dir) = ollama_models
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    home.join(".ollama").join("models")
}

pub(crate) fn models_dir(home: &Path) -> PathBuf {
    models_dir_with(home, std::env::var_os("OLLAMA_MODELS").as_deref())
}

pub(crate) fn free_disk_bytes(home: &Path) -> Option<u64> {
    vapor_os::disk::space(&models_dir(home)).map(|space| space.available_bytes)
}

async fn send_local_request(
    port: u16,
    method: &str,
    path: &str,
    body: Option<Bytes>,
    limit: Duration,
) -> Result<Response<Incoming>, String> {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, format!("127.0.0.1:{port}"))
        .header(header::CONNECTION, "close");
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let request = builder
        .body(
            Full::new(body.unwrap_or_default())
                .map_err(|never| match never {})
                .boxed_unsync(),
        )
        .map_err(|err| format!("Could not build Ollama request: {err}"))?;
    let cannot_reach =
        || format!("Cannot reach Ollama on 127.0.0.1:{port}. Start Ollama and try again.");
    timeout(limit, async {
        let socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|_| cannot_reach())?;
        let mut tx = crate::http1::sender(Box::new(socket))
            .await
            .map_err(|_| cannot_reach())?;
        tx.send_request(request).await.map_err(|_| cannot_reach())
    })
    .await
    .map_err(|_| format!("Ollama on 127.0.0.1:{port} timed out."))?
}

async fn read_bounded(body: Incoming, max_bytes: usize, limit: Duration) -> Result<Bytes, String> {
    timeout(limit, Limited::new(body, max_bytes).collect())
        .await
        .map_err(|_| "Ollama timed out while sending a response.".to_owned())?
        .map(|collected| collected.to_bytes())
        .map_err(|_| "Ollama returned an unreadable or oversized response.".to_owned())
}

pub(crate) async fn get_tags(port: u16, limit: Duration) -> Result<Vec<Installed>, String> {
    let response = send_local_request(port, "GET", "/api/tags", None, limit).await?;
    if response.status() != StatusCode::OK {
        return Err(format!(
            "Ollama returned HTTP {} for /api/tags.",
            response.status().as_u16()
        ));
    }
    let bytes = read_bounded(response.into_body(), TAGS_LIMIT, limit).await?;
    parse_tags(&bytes).map_err(str::to_owned)
}

fn parse_verified_offline_tag(body: &[u8], tag: &str) -> Result<Installed, String> {
    let value: Value = serde_json::from_slice(body).map_err(|_| UNREADABLE.to_owned())?;
    let entries = value["models"]
        .as_array()
        .ok_or_else(|| UNREADABLE.to_owned())?;
    // Reject duplicate raw "name" entries even when a duplicate is a cloud alias
    // or remote entry, matching vapord's local summary verification.
    let mut seen_names = HashSet::new();
    for entry in entries {
        if let Some(name) = entry["name"].as_str()
            && !seen_names.insert(name)
        {
            return Err(format!(
                "Ollama reported duplicate model entries for {}; refusing to use ambiguous weights.",
                crate::shared::label(name)
            ));
        }
    }
    entries
        .iter()
        .filter_map(Installed::parse)
        .find(|weights| weights.id == tag)
        .ok_or_else(|| format!("Model {tag} is not installed as local offline weights in Ollama."))
}

pub(crate) async fn verify_installed_offline_at_async(
    port: u16,
    tag: &str,
    limit: Duration,
) -> Result<Installed, String> {
    validate_pull_tag(tag).map_err(str::to_owned)?;
    let response = send_local_request(port, "GET", "/api/tags", None, limit).await?;
    if response.status() != StatusCode::OK {
        return Err(format!(
            "Ollama returned HTTP {} for /api/tags.",
            response.status().as_u16()
        ));
    }
    let bytes = read_bounded(response.into_body(), TAGS_LIMIT, limit).await?;
    parse_verified_offline_tag(&bytes, tag)
}

pub(crate) async fn get_ps(port: u16, limit: Duration) -> Result<Vec<LoadedModel>, String> {
    let response = send_local_request(port, "GET", "/api/ps", None, limit).await?;
    if response.status() != StatusCode::OK {
        return Err(format!(
            "Ollama returned HTTP {} for /api/ps.",
            response.status().as_u16()
        ));
    }
    let bytes = read_bounded(response.into_body(), PS_LIMIT, limit).await?;
    parse_ps(&bytes).map_err(str::to_owned)
}

pub(crate) async fn probe_local_at_async(home: &Path, port: u16) -> LocalState {
    let ram_bytes = vapor_os::host::memory_bytes();
    let free_disk_bytes = free_disk_bytes(home);
    let brew_installed = find_brew().is_some();
    let can_brew =
        brew_installed && matches!(Platform::current(), Platform::MacOs | Platform::Linux);
    let (tags, ps) = tokio::join!(get_tags(port, PROBE_TIMEOUT), get_ps(port, PROBE_TIMEOUT),);
    match tags {
        Ok(mut installed_weights) => {
            let loaded_ids: HashSet<String> = ps
                .unwrap_or_default()
                .into_iter()
                .map(|loaded| loaded.weights.id)
                .collect();
            installed_weights.sort_by(|a, b| a.id.cmp(&b.id));
            installed_weights.sort_by_key(|model| !model.is_glimmer_1_5());
            let installed = installed_weights
                .into_iter()
                .map(|model| LocalModelInfo {
                    loaded: loaded_ids.contains(&model.id),
                    size_bytes: model.size(),
                    id: model.id,
                })
                .collect();
            LocalState {
                status: OllamaStatus::Running,
                ram_bytes,
                free_disk_bytes,
                installed,
                can_brew,
                brew_installed,
            }
        }
        Err(_) => {
            let status = if find_ollama().is_some() || has_ollama_app() {
                OllamaStatus::Stopped
            } else {
                OllamaStatus::NotInstalled
            };
            LocalState {
                status,
                ram_bytes,
                free_disk_bytes,
                installed: Vec::new(),
                can_brew,
                brew_installed,
            }
        }
    }
}

pub(crate) fn probe_local_at(home: &Path, port: u16) -> LocalState {
    wait(async { Ok(probe_local_at_async(home, port).await) }).unwrap_or_else(|_| {
        let brew_installed = find_brew().is_some();
        let can_brew =
            brew_installed && matches!(Platform::current(), Platform::MacOs | Platform::Linux);
        let status = if find_ollama().is_some() || has_ollama_app() {
            OllamaStatus::Stopped
        } else {
            OllamaStatus::NotInstalled
        };
        LocalState {
            status,
            ram_bytes: vapor_os::host::memory_bytes(),
            free_disk_bytes: free_disk_bytes(home),
            installed: Vec::new(),
            can_brew,
            brew_installed,
        }
    })
}

pub(crate) fn install_with_brew() -> Result<(), String> {
    let brew = find_brew().ok_or_else(|| {
        format!("Homebrew is not installed. Download Ollama from {OLLAMA_DOWNLOAD_URL}.")
    })?;
    wait(async move {
        let mut cmd = tokio::process::Command::new(brew);
        cmd.args(["install", "ollama"])
            .env("HOMEBREW_NO_AUTO_UPDATE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let output = timeout(BREW_INSTALL_TIMEOUT, cmd.output())
            .await
            .map_err(|_| {
                format!(
                    "Homebrew did not finish installing Ollama within {} minutes. Run `brew install ollama` in a terminal or download from {OLLAMA_DOWNLOAD_URL}.",
                    BREW_INSTALL_TIMEOUT.as_secs() / 60
                )
            })?
            .map_err(|err| format!("Could not run Homebrew to install Ollama: {err}"))?;
        if output.status.success() {
            return Ok(());
        }
        let detail = String::from_utf8_lossy(&output.stderr)
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .map(|line| crate::shared::label(line.trim()))
            .filter(|line| !line.is_empty());
        match detail {
            Some(msg) => Err(format!(
                "Homebrew could not install Ollama ({msg}). Download Ollama from {OLLAMA_DOWNLOAD_URL}."
            )),
            None => Err(format!(
                "Homebrew could not install Ollama. Download Ollama from {OLLAMA_DOWNLOAD_URL}."
            )),
        }
    })
}

fn reap_in_background(mut child: std::process::Child) {
    // Reap the detached process if it exits while a long-running Vapor process stays open.
    let _ = std::thread::Builder::new()
        .name("ollama-reap".into())
        .spawn(move || {
            let _ = child.wait();
        });
}

async fn wait_for_ollama_start(
    port: u16,
    mut child: Option<std::process::Child>,
    wait_limit: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + wait_limit;
    while Instant::now() < deadline {
        if let Some(proc) = child.as_mut()
            && let Ok(Some(status)) = proc.try_wait()
        {
            return Err(format!("Ollama exited while starting ({status})."));
        }
        if get_tags(port, START_POLL_TIMEOUT).await.is_ok() {
            if let Some(proc) = child.take() {
                reap_in_background(proc);
            }
            return Ok(());
        }
        if let Some(proc) = child.as_mut()
            && let Ok(Some(status)) = proc.try_wait()
        {
            return Err(format!("Ollama exited while starting ({status})."));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if let Some(mut proc) = child.take() {
        if let Ok(Some(status)) = proc.try_wait() {
            return Err(format!("Ollama exited while starting ({status})."));
        }
        reap_in_background(proc);
    }
    Err(format!(
        "Ollama did not answer on 127.0.0.1:{port} within {} seconds. Start Ollama and try again.",
        wait_limit.as_secs()
    ))
}

pub(crate) async fn start_ollama_at_async(port: u16) -> Result<(), String> {
    if get_tags(port, START_CHECK_TIMEOUT).await.is_ok() {
        return Ok(());
    }
    let mut launched = false;
    if port == PORT && has_ollama_app() {
        let opened = timeout(
            Duration::from_secs(5),
            tokio::process::Command::new("open")
                .args(["-ga", "Ollama"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
        )
        .await;
        if matches!(opened, Ok(Ok(status)) if status.success()) {
            launched = true;
        }
    }
    let child = if launched {
        None
    } else {
        let binary = find_ollama().ok_or_else(|| {
            format!("Ollama is not installed. Download it from {OLLAMA_DOWNLOAD_URL}.")
        })?;
        let mut cmd = std::process::Command::new(binary);
        cmd.arg("serve")
            .env("OLLAMA_HOST", format!("127.0.0.1:{port}"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        vapor_os::process::own_group(&mut cmd);
        Some(
            cmd.spawn()
                .map_err(|err| format!("Could not start Ollama: {err}"))?,
        )
    };
    wait_for_ollama_start(port, child, START_WAIT).await
}

pub(crate) fn start_ollama_at(port: u16) -> Result<(), String> {
    wait(start_ollama_at_async(port))
}

async fn pull_model_with_disk(
    free_disk: Option<u64>,
    port: u16,
    tag: &str,
    mut on_progress: impl FnMut(PullProgress) -> bool,
    cancel: impl Future<Output = ()>,
) -> Result<(), String> {
    validate_pull_tag(tag).map_err(str::to_owned)?;
    let needed = required_disk_bytes(tag);
    if let Some(free) = free_disk
        && free < needed
    {
        return Err(format!(
            "Not enough free disk space to download {tag}. Need {}, but only {} is available.",
            format_gb(needed),
            format_gb(free),
        ));
    }
    let payload = serde_json::to_vec(&json!({ "name": tag, "stream": true }))
        .map_err(|err| err.to_string())?;
    tokio::pin!(cancel);
    let response = tokio::select! {
        biased;
        () = &mut cancel => return Err("Download cancelled.".into()),
        res = send_local_request(
            port,
            "POST",
            "/api/pull",
            Some(Bytes::from(payload)),
            PULL_CONNECT_TIMEOUT,
        ) => res?,
    };
    if response.status() != StatusCode::OK {
        let status = response.status().as_u16();
        let detail = tokio::select! {
            biased;
            () = &mut cancel => return Err("Download cancelled.".into()),
            bytes = read_bounded(response.into_body(), ERROR_LIMIT, Duration::from_secs(2)) => {
                bytes.ok()
            }
        }
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| {
            value["error"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(crate::shared::label)
        });
        return match detail {
            Some(msg) => Err(format!(
                "Ollama rejected the download (HTTP {status}): {msg}"
            )),
            None => Err(format!("Ollama rejected the download with HTTP {status}.")),
        };
    }

    let mut body = response.into_body();
    let mut buf: Vec<u8> = Vec::new();

    let mut process_line = |raw: &[u8]| -> Result<bool, String> {
        let text = std::str::from_utf8(raw)
            .map_err(|_| "Ollama sent non-UTF-8 data during download.".to_owned())?;
        match parse_pull_line(text)? {
            None => Ok(false),
            Some(PullEvent::Done) => Ok(true),
            Some(PullEvent::Error(msg)) => Err(crate::shared::label(&msg)),
            Some(PullEvent::Progress {
                status,
                completed,
                total,
                ..
            }) => {
                let keep_going = on_progress(PullProgress {
                    status: crate::shared::label(&status),
                    completed,
                    total,
                });
                if !keep_going {
                    return Err("Download cancelled.".into());
                }
                Ok(false)
            }
            Some(PullEvent::Status(status)) => {
                let keep_going = on_progress(PullProgress {
                    status: crate::shared::label(&status),
                    completed: 0,
                    total: 0,
                });
                if !keep_going {
                    return Err("Download cancelled.".into());
                }
                Ok(false)
            }
        }
    };

    loop {
        let next = tokio::select! {
            biased;
            () = &mut cancel => return Err("Download cancelled.".into()),
            frame = timeout(PULL_IDLE_TIMEOUT, body.frame()) => {
                frame.map_err(|_| "Ollama stopped sending download progress.".to_owned())?
            }
        };
        match next {
            None => break,
            Some(Err(err)) => {
                return Err(format!("Lost connection to Ollama during download: {err}"));
            }
            Some(Ok(frame)) => {
                let Ok(data) = frame.into_data() else {
                    continue;
                };
                for &byte in data.as_ref() {
                    if byte == b'\n' {
                        if process_line(&buf)? {
                            return Ok(());
                        }
                        buf.clear();
                    } else {
                        if buf.len() >= PULL_LINE_LIMIT {
                            return Err("Ollama sent an oversized progress line.".into());
                        }
                        buf.push(byte);
                    }
                }
            }
        }
    }

    if !buf.is_empty() && process_line(&buf)? {
        return Ok(());
    }
    Err("Ollama closed the download stream before finishing.".into())
}

pub(crate) async fn pull_model_stream(
    home: &Path,
    port: u16,
    tag: &str,
    on_progress: impl FnMut(PullProgress) -> bool,
    cancel: impl Future<Output = ()>,
) -> Result<(), String> {
    pull_model_with_disk(free_disk_bytes(home), port, tag, on_progress, cancel).await
}

pub(crate) fn pull_model_at(
    home: &Path,
    port: u16,
    tag: &str,
    cancel: &AtomicBool,
    on_progress: impl FnMut(PullProgress) -> bool,
) -> Result<(), String> {
    wait(pull_model_stream(home, port, tag, on_progress, async {
        while !cancel.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }))
}

pub(crate) async fn warm_model_at_async(port: u16, tag: &str) -> Result<(), String> {
    verify_installed_offline_at_async(port, tag, PROBE_TIMEOUT).await?;
    let payload = serde_json::to_vec(&warm_request(tag, DEFAULT_KEEP_ALIVE))
        .map_err(|err| err.to_string())?;
    let response = send_local_request(
        port,
        "POST",
        "/api/generate",
        Some(Bytes::from(payload)),
        WARM_TIMEOUT,
    )
    .await?;
    let status = response.status();
    let bytes = read_bounded(response.into_body(), WARM_LIMIT, WARM_TIMEOUT).await?;
    if let Ok(value) = serde_json::from_slice::<Value>(&bytes)
        && let Some(err) = value["error"].as_str().filter(|s| !s.is_empty())
    {
        return Err(crate::shared::label(err));
    }
    if status != StatusCode::OK {
        return Err(format!(
            "Ollama could not load {tag} (HTTP {}).",
            status.as_u16()
        ));
    }
    Ok(())
}

pub(crate) fn warm_model_at(port: u16, tag: &str) -> Result<(), String> {
    wait(warm_model_at_async(port, tag))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream as StdTcpStream};
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Condvar, Mutex};
    use std::thread;

    struct RawRequest {
        first_line: String,
        body: Vec<u8>,
        stream: StdTcpStream,
    }

    fn mock_server(handler: impl Fn(RawRequest) + Send + Sync + 'static) -> u16 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let handler = Arc::new(handler);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let handler = Arc::clone(&handler);
                thread::spawn(move || {
                    let mut reader = BufReader::new(stream);
                    let mut head = String::new();
                    while !head.ends_with("\r\n\r\n") {
                        match reader.read_line(&mut head) {
                            Ok(0) | Err(_) => return,
                            Ok(_) => {}
                        }
                    }
                    let first_line = head.lines().next().unwrap_or_default().to_owned();
                    let length = head
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    let mut body = vec![0u8; length];
                    if reader.read_exact(&mut body).is_err() {
                        return;
                    }
                    handler(RawRequest {
                        first_line,
                        body,
                        stream: reader.into_inner(),
                    });
                });
            }
        });
        port
    }

    fn write_http(stream: &mut StdTcpStream, status: &str, body: &str) {
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(reply.as_bytes());
        let _ = stream.flush();
    }

    fn write_chunk(stream: &mut StdTcpStream, chunk: &[u8]) -> std::io::Result<()> {
        write!(stream, "{:x}\r\n", chunk.len())?;
        stream.write_all(chunk)?;
        stream.write_all(b"\r\n")?;
        stream.flush()
    }

    #[test]
    fn find_program_and_models_dir_honor_paths_and_env() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let ollama = bin.join("ollama");
        std::fs::write(&ollama, "").unwrap();
        let path_var = std::env::join_paths([&bin]).unwrap();
        assert_eq!(
            find_program_in(Some(&path_var), Platform::Linux, "ollama", &[]),
            Some(ollama)
        );

        let fallback_file = dir.path().join("fallback-ollama");
        std::fs::write(&fallback_file, "").unwrap();
        assert_eq!(
            find_program_in(
                None,
                Platform::MacOs,
                "ollama",
                std::slice::from_ref(&fallback_file),
            ),
            Some(fallback_file)
        );

        assert_eq!(
            models_dir_with(dir.path(), None),
            dir.path().join(".ollama/models")
        );
        assert_eq!(
            models_dir_with(dir.path(), Some(OsStr::new(""))),
            dir.path().join(".ollama/models")
        );
        assert_eq!(
            models_dir_with(dir.path(), Some(OsStr::new("/var/models"))),
            PathBuf::from("/var/models")
        );
    }

    #[test]
    fn probe_local_filters_cloud_aliases_and_marks_loaded_models() {
        let digest = "3f2693b5ab12fd2daa553a1ea6f1866cde3c0e3687283c31a637ffdff82e2edf";
        let other = "a".repeat(64);
        let tags_body = json!({
            "models": [
                {"name": "qwen3.5:9b", "digest": other, "size": 6_550_825_550_u64},
                {"name": "muse-glimmer-1.5:30b", "digest": digest, "size": 19_234_564_765_u64},
                {"name": "vendor:cloud", "digest": other, "size": 100},
                {"name": "proxied:7b", "digest": other, "size": 200, "remote_host": "https://example.invalid"}
            ]
        })
        .to_string();
        let ps_body = json!({
            "models": [
                {"name": "qwen3.5:9b", "digest": other, "size": 6_550_825_550_u64, "size_vram": 6_000_000_000_u64}
            ]
        })
        .to_string();
        let port = mock_server(move |mut req| match req.first_line.as_str() {
            "GET /api/tags HTTP/1.1" => write_http(&mut req.stream, "200 OK", &tags_body),
            "GET /api/ps HTTP/1.1" => write_http(&mut req.stream, "200 OK", &ps_body),
            _ => write_http(&mut req.stream, "404 Not Found", "{}"),
        });
        let home = tempfile::tempdir().unwrap();
        let state = probe_local_at(home.path(), port);
        assert_eq!(state.status, OllamaStatus::Running);
        assert_eq!(state.installed.len(), 2);
        // Verified Glimmer 1.5 release sorts first.
        assert_eq!(state.installed[0].id, "muse-glimmer-1.5:30b");
        assert_eq!(state.installed[0].size_bytes, 19_234_564_765);
        assert!(!state.installed[0].loaded);
        assert_eq!(state.installed[1].id, "qwen3.5:9b");
        assert_eq!(state.installed[1].size_bytes, 6_550_825_550);
        assert!(state.installed[1].loaded);
    }

    #[test]
    fn pull_model_streams_chunked_ndjson_progress_to_success() {
        let received_body = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&received_body);
        let port = mock_server(move |mut req| {
            assert_eq!(req.first_line, "POST /api/pull HTTP/1.1");
            *captured.lock().unwrap() = req.body;
            let header = "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
            req.stream.write_all(header.as_bytes()).unwrap();
            // Split an NDJSON line right across two HTTP chunks to test framing.
            write_chunk(&mut req.stream, b"{\"status\":\"pulling manifest\"}\n").unwrap();
            write_chunk(
                &mut req.stream,
                b"{\"status\":\"pulling layer\",\"total\":1000,",
            )
            .unwrap();
            write_chunk(&mut req.stream, b"\"completed\":400}\n").unwrap();
            write_chunk(
                &mut req.stream,
                b"{\"status\":\"pulling layer\",\"total\":1000,\"completed\":1000}\n{\"status\":\"success\"}\n",
            )
            .unwrap();
            let _ = req.stream.write_all(b"0\r\n\r\n");
            let _ = req.stream.flush();
        });
        let mut seen = Vec::new();
        let result = wait(pull_model_with_disk(
            Some(50_000_000_000),
            port,
            "qwen3.5:4b",
            |progress| {
                seen.push(progress);
                true
            },
            std::future::pending(),
        ));
        assert_eq!(result, Ok(()));
        let sent: Value = serde_json::from_slice(&received_body.lock().unwrap()).unwrap();
        assert_eq!(sent, json!({"name": "qwen3.5:4b", "stream": true}));
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[0].status, "pulling manifest");
        assert_eq!((seen[1].completed, seen[1].total), (400, 1000));
        assert_eq!((seen[2].completed, seen[2].total), (1000, 1000));
    }

    #[test]
    fn pull_model_cancels_mid_stream_when_callback_returns_false() {
        let port = mock_server(move |mut req| {
            let header =
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
            let _ = req.stream.write_all(header.as_bytes());
            let _ = write_chunk(
                &mut req.stream,
                b"{\"status\":\"pulling\",\"total\":1000,\"completed\":100}\n",
            );
            for i in 2..=20 {
                thread::sleep(Duration::from_millis(15));
                let line = format!(
                    "{{\"status\":\"pulling\",\"total\":1000,\"completed\":{}}}\n",
                    i * 50
                );
                if write_chunk(&mut req.stream, line.as_bytes()).is_err() {
                    return;
                }
            }
            let _ = write_chunk(&mut req.stream, b"{\"status\":\"success\"}\n");
            let _ = req.stream.write_all(b"0\r\n\r\n");
        });
        let mut calls = 0;
        let err = wait(pull_model_with_disk(
            Some(50_000_000_000),
            port,
            "qwen3.5:4b",
            |_progress| {
                calls += 1;
                calls < 2
            },
            std::future::pending(),
        ))
        .unwrap_err();
        assert!(err.contains("cancelled"), "{err}");
        assert_eq!(calls, 2);
    }

    #[test]
    fn pull_model_handles_errors_bad_responses_cloud_aliases_and_low_disk() {
        let connections = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&connections);
        let unused_port = mock_server(move |_req| {
            count.fetch_add(1, Ordering::SeqCst);
        });
        // Cloud alias rejected before network.
        let cloud_err = wait(pull_model_with_disk(
            Some(100_000_000_000),
            unused_port,
            "deepseek:cloud",
            |_| true,
            std::future::pending(),
        ))
        .unwrap_err();
        assert!(cloud_err.contains("Cloud aliases"), "{cloud_err}");
        // Low disk rejected before network.
        let disk_err = wait(pull_model_with_disk(
            Some(2_000_000_000),
            unused_port,
            "muse-glimmer-1.5:30b",
            |_| true,
            std::future::pending(),
        ))
        .unwrap_err();
        assert!(disk_err.contains("disk space"), "{disk_err}");
        assert!(disk_err.contains("2.0 GB"), "{disk_err}");
        assert_eq!(connections.load(Ordering::SeqCst), 0);

        // Ollama stream error event.
        let err_port = mock_server(|mut req| {
            write_http(
                &mut req.stream,
                "200 OK",
                "{\"status\":\"pulling manifest\"}\n{\"error\":\"pull model manifest: file does not exist\"}\n",
            );
        });
        let err = wait(pull_model_with_disk(
            Some(50_000_000_000),
            err_port,
            "qwen3.5:4b",
            |_| true,
            std::future::pending(),
        ))
        .unwrap_err();
        assert!(err.contains("file does not exist"), "{err}");

        // HTTP 500 error.
        let http_500_port = mock_server(|mut req| {
            write_http(
                &mut req.stream,
                "500 Internal Server Error",
                "{\"error\":\"registry unreachable\"}",
            );
        });
        let err = wait(pull_model_with_disk(
            Some(50_000_000_000),
            http_500_port,
            "qwen3.5:4b",
            |_| true,
            std::future::pending(),
        ))
        .unwrap_err();
        assert!(
            err.contains("500") && err.contains("registry unreachable"),
            "{err}"
        );

        // Malformed JSON line.
        let bad_json_port = mock_server(|mut req| {
            write_http(&mut req.stream, "200 OK", "{not json}\n");
        });
        let err = wait(pull_model_with_disk(
            Some(50_000_000_000),
            bad_json_port,
            "qwen3.5:4b",
            |_| true,
            std::future::pending(),
        ))
        .unwrap_err();
        assert!(err.contains("Malformed pull event"), "{err}");

        // Premature EOF without success event.
        let eof_port = mock_server(|mut req| {
            write_http(
                &mut req.stream,
                "200 OK",
                "{\"status\":\"pulling\",\"total\":1000,\"completed\":500}\n",
            );
        });
        let err = wait(pull_model_with_disk(
            Some(50_000_000_000),
            eof_port,
            "qwen3.5:4b",
            |_| true,
            std::future::pending(),
        ))
        .unwrap_err();
        assert!(err.contains("before finishing"), "{err}");
    }

    #[test]
    fn warm_model_sends_keep_alive_and_reports_errors() {
        let digest = "a".repeat(64);
        let tags_body = json!({
            "models": [
                {"name": "qwen3.5:9b", "digest": digest, "size": 6_550_825_550_u64}
            ]
        })
        .to_string();

        let received = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&received);
        let ok_tags = tags_body.clone();
        let ok_port = mock_server(move |mut req| match req.first_line.as_str() {
            "GET /api/tags HTTP/1.1" => write_http(&mut req.stream, "200 OK", &ok_tags),
            "POST /api/generate HTTP/1.1" => {
                *captured.lock().unwrap() = req.body;
                write_http(
                    &mut req.stream,
                    "200 OK",
                    r#"{"model":"qwen3.5:9b","response":"","done":true}"#,
                );
            }
            _ => write_http(&mut req.stream, "404 Not Found", "{}"),
        });
        assert_eq!(warm_model_at(ok_port, "qwen3.5:9b"), Ok(()));
        let sent: Value = serde_json::from_slice(&received.lock().unwrap()).unwrap();
        assert_eq!(sent["model"], "qwen3.5:9b");
        assert_eq!(sent["keep_alive"], DEFAULT_KEEP_ALIVE);
        assert_eq!(sent["prompt"], "");
        assert_eq!(sent["stream"], false);

        let err_tags = tags_body.clone();
        let err_port = mock_server(move |mut req| match req.first_line.as_str() {
            "GET /api/tags HTTP/1.1" => write_http(&mut req.stream, "200 OK", &err_tags),
            "POST /api/generate HTTP/1.1" => write_http(
                &mut req.stream,
                "404 Not Found",
                r#"{"error":"model 'qwen3.5:9b' not found"}"#,
            ),
            _ => write_http(&mut req.stream, "404 Not Found", "{}"),
        });
        let err = warm_model_at(err_port, "qwen3.5:9b").unwrap_err();
        assert!(err.contains("not found"), "{err}");

        let status_tags = tags_body;
        let status_err_port = mock_server(move |mut req| match req.first_line.as_str() {
            "GET /api/tags HTTP/1.1" => write_http(&mut req.stream, "200 OK", &status_tags),
            "POST /api/generate HTTP/1.1" => {
                write_http(&mut req.stream, "500 Internal Server Error", "boom");
            }
            _ => write_http(&mut req.stream, "404 Not Found", "{}"),
        });
        let err = warm_model_at(status_err_port, "qwen3.5:9b").unwrap_err();
        assert!(err.contains("500"), "{err}");
    }

    #[test]
    fn warm_model_refuses_proxied_or_duplicate_tags_before_generate() {
        let digest = "a".repeat(64);

        // Remote/proxied entry must be rejected before POST /api/generate.
        let proxied_calls = Arc::new(AtomicUsize::new(0));
        let proxied_count = Arc::clone(&proxied_calls);
        let proxied_tags = json!({
            "models": [
                {
                    "name": "proxied:7b",
                    "digest": digest,
                    "size": 4_000_000_000_u64,
                    "remote_host": "https://example.invalid"
                }
            ]
        })
        .to_string();
        let proxied_port = mock_server(move |mut req| match req.first_line.as_str() {
            "GET /api/tags HTTP/1.1" => write_http(&mut req.stream, "200 OK", &proxied_tags),
            "POST /api/generate HTTP/1.1" => {
                proxied_count.fetch_add(1, Ordering::SeqCst);
                write_http(
                    &mut req.stream,
                    "200 OK",
                    r#"{"model":"proxied:7b","response":"","done":true}"#,
                );
            }
            _ => write_http(&mut req.stream, "404 Not Found", "{}"),
        });
        let err = warm_model_at(proxied_port, "proxied:7b").unwrap_err();
        assert!(
            err.contains("not installed as local offline weights"),
            "{err}"
        );
        assert_eq!(proxied_calls.load(Ordering::SeqCst), 0);

        // Duplicate raw model names (including remote or cloud duplicates) must be rejected.
        for dup_tags in [
            json!({
                "models": [
                    {"name": "qwen3.5:9b", "digest": digest, "size": 6_550_825_550_u64},
                    {
                        "name": "qwen3.5:9b",
                        "digest": digest,
                        "size": 6_550_825_550_u64,
                        "remote_host": "https://example.invalid"
                    }
                ]
            })
            .to_string(),
            json!({
                "models": [
                    {"name": "qwen3.5:9b", "digest": digest, "size": 6_550_825_550_u64},
                    {"name": "vendor:cloud", "digest": digest, "size": 100},
                    {"name": "vendor:cloud", "digest": digest, "size": 100}
                ]
            })
            .to_string(),
        ] {
            let dup_calls = Arc::new(AtomicUsize::new(0));
            let dup_count = Arc::clone(&dup_calls);
            let dup_port = mock_server(move |mut req| match req.first_line.as_str() {
                "GET /api/tags HTTP/1.1" => write_http(&mut req.stream, "200 OK", &dup_tags),
                "POST /api/generate HTTP/1.1" => {
                    dup_count.fetch_add(1, Ordering::SeqCst);
                    write_http(
                        &mut req.stream,
                        "200 OK",
                        r#"{"model":"qwen3.5:9b","response":"","done":true}"#,
                    );
                }
                _ => write_http(&mut req.stream, "404 Not Found", "{}"),
            });
            let err = warm_model_at(dup_port, "qwen3.5:9b").unwrap_err();
            assert!(err.contains("duplicate model entries"), "{err}");
            assert_eq!(dup_calls.load(Ordering::SeqCst), 0);
        }

        // Verified offline weights proceed to POST /api/generate.
        let ok_calls = Arc::new(AtomicUsize::new(0));
        let ok_count = Arc::clone(&ok_calls);
        let ok_tags = json!({
            "models": [
                {"name": "qwen3.5:9b", "digest": digest, "size": 6_550_825_550_u64}
            ]
        })
        .to_string();
        let ok_port = mock_server(move |mut req| match req.first_line.as_str() {
            "GET /api/tags HTTP/1.1" => write_http(&mut req.stream, "200 OK", &ok_tags),
            "POST /api/generate HTTP/1.1" => {
                ok_count.fetch_add(1, Ordering::SeqCst);
                write_http(
                    &mut req.stream,
                    "200 OK",
                    r#"{"model":"qwen3.5:9b","response":"","done":true}"#,
                );
            }
            _ => write_http(&mut req.stream, "404 Not Found", "{}"),
        });
        assert_eq!(warm_model_at(ok_port, "qwen3.5:9b"), Ok(()));
        assert_eq!(ok_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn pull_model_at_cancels_promptly_while_stalled_on_headers_or_stream() {
        let home = tempfile::tempdir().unwrap();

        // Stall before sending HTTP response headers.
        let header_release = Arc::new((Mutex::new(false), Condvar::new()));
        let header_gate = Arc::clone(&header_release);
        let header_stall_port = mock_server(move |_req| {
            let (lock, cvar) = &*header_gate;
            let guard = lock.lock().unwrap();
            let _ = cvar.wait_timeout_while(guard, Duration::from_secs(5), |done| !*done);
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_flag = Arc::clone(&cancel);
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            cancel_flag.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let err = pull_model_at(home.path(), header_stall_port, "custom:7b", &cancel, |_| {
            true
        })
        .unwrap_err();
        let elapsed = started.elapsed();
        {
            let (lock, cvar) = &*header_release;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
        trigger.join().unwrap();
        assert_eq!(err, "Download cancelled.");
        assert!(elapsed < Duration::from_secs(1), "took {elapsed:?}");

        // Stall mid-stream after sending one status line.
        let stream_release = Arc::new((Mutex::new(false), Condvar::new()));
        let stream_gate = Arc::clone(&stream_release);
        let stream_stall_port = mock_server(move |mut req| {
            let header =
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
            let _ = req.stream.write_all(header.as_bytes());
            let _ = write_chunk(
                &mut req.stream,
                b"{\"status\":\"verifying sha256 digest\"}\n",
            );
            let (lock, cvar) = &*stream_gate;
            let guard = lock.lock().unwrap();
            let _ = cvar.wait_timeout_while(guard, Duration::from_secs(5), |done| !*done);
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_flag = Arc::clone(&cancel);
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            cancel_flag.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let err = pull_model_at(home.path(), stream_stall_port, "custom:7b", &cancel, |_| {
            true
        })
        .unwrap_err();
        let elapsed = started.elapsed();
        {
            let (lock, cvar) = &*stream_release;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
        trigger.join().unwrap();
        assert_eq!(err, "Download cancelled.");
        assert!(elapsed < Duration::from_secs(1), "took {elapsed:?}");
    }

    #[test]
    fn wait_for_ollama_start_fails_immediately_when_child_exits() {
        let port = mock_server(|mut req| {
            write_http(&mut req.stream, "503 Service Unavailable", "{}");
        });
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--vapor-nonexistent-flag-for-exit-test")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let started = Instant::now();
        let err = wait(wait_for_ollama_start(port, Some(child), START_WAIT)).unwrap_err();
        let elapsed = started.elapsed();
        assert!(err.contains("Ollama exited while starting"), "{err}");
        assert!(elapsed < Duration::from_secs(1), "took {elapsed:?}");
    }
}
