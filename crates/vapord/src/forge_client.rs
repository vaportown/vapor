// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Multi-forge HTTPS + CLI adapter shared by `vapord::shepherd` and
//! `vapord::landing` across GitHub, GitLab, Bitbucket, Forgejo/Gitea/Codeberg,
//! Azure DevOps Repos, SourceHut (`sr.ht`), Gerrit, Phabricator/Phorge,
//! Tangled, and AWS CodeCommit.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use base64::Engine as _;
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use vapor_core::forge::{canonical_change_request_url, effective_host, valid_forge_host};
use vapor_core::landing::{Bucket, Check, PrState, PrView};
use vapor_core::shepherd::PrLiveObservation;
use vapor_proto::{ForgeKind, TrackedPrKind};

pub(crate) const FORGE_HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_HTTP_BODY: usize = 1024 * 1024;

#[cfg(test)]
mod vcr_hook {
    use std::collections::BTreeMap;
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex};

    use http_body_util::{BodyExt, Full};
    use hyper::body::Bytes;
    use hyper_util::rt::TokioIo;
    use tokio::net::TcpStream;
    use vapor_test_support::vcr::{
        CassettePlayer, CassetteRecorder, RecordedRequest, RecordedResponse,
    };

    #[derive(Debug)]
    pub(super) enum Session {
        Replay(CassettePlayer),
        Record(CassetteRecorder),
    }

    tokio::task_local! {
        pub(super) static SESSION: Arc<Mutex<Session>>;
        pub(super) static LOOPBACK_ADDR: SocketAddr;
    }

    pub(super) fn is_replay_active() -> bool {
        SESSION
            .try_with(|session| {
                let guard = session.lock().unwrap_or_else(|p| p.into_inner());
                matches!(&*guard, Session::Replay(_))
            })
            .unwrap_or(false)
    }

    pub(super) fn try_replay(
        host_and_port: &str,
        method: &str,
        path_and_query: &str,
    ) -> Option<Result<(u16, String), String>> {
        SESSION
            .try_with(|session| {
                let mut guard = session.lock().unwrap_or_else(|p| p.into_inner());
                match &mut *guard {
                    Session::Replay(player) => Some(
                        player
                            .replay(method, host_and_port, path_and_query)
                            .map(|resp| (resp.status, resp.body))
                            .map_err(|e| e.to_string()),
                    ),
                    Session::Record(_) => None,
                }
            })
            .ok()
            .flatten()
    }

    pub(super) async fn try_loopback_request(
        host_and_port: &str,
        method: &str,
        path_and_query: &str,
        headers: &[(&str, String)],
        body: Option<&[u8]>,
    ) -> Option<Result<(u16, BTreeMap<String, String>, String), String>> {
        let addr = LOOPBACK_ADDR.try_with(|addr| *addr).ok()?;
        Some(
            async move {
                let tcp = TcpStream::connect(addr)
                    .await
                    .map_err(|e| format!("connect loopback {addr} failed: {e}"))?;
                let io = TokioIo::new(tcp);
                let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
                    .await
                    .map_err(|e| format!("HTTP handshake with loopback {addr} failed: {e}"))?;
                let conn_task = tokio::spawn(async move {
                    let _ = conn.await;
                });

                let mut req_builder = hyper::Request::builder()
                    .method(method)
                    .uri(path_and_query)
                    .header("host", host_and_port)
                    .header("user-agent", "vapor-shepherd/0.7")
                    .header("accept", "application/json");
                let has_content_type = headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
                if body.is_some() && !has_content_type {
                    req_builder = req_builder.header("content-type", "application/json");
                }
                for (name, value) in headers {
                    req_builder = req_builder.header(*name, value.as_str());
                }
                let payload = Bytes::copy_from_slice(body.unwrap_or(&[]));
                let req = req_builder
                    .body(Full::new(payload))
                    .map_err(|e| format!("failed to build loopback HTTP request: {e}"))?;
                let resp = sender
                    .send_request(req)
                    .await
                    .map_err(|e| format!("loopback HTTP request to {addr} failed: {e}"))?;
                let status = resp.status().as_u16();
                let resp_headers: BTreeMap<String, String> = resp
                    .headers()
                    .iter()
                    .filter_map(|(k, v)| {
                        v.to_str()
                            .ok()
                            .map(|val| (k.as_str().to_ascii_lowercase(), val.to_owned()))
                    })
                    .collect();
                let mut body_stream = resp.into_body();
                let mut buf = Vec::new();
                while let Some(frame) = body_stream.frame().await {
                    let frame =
                        frame.map_err(|e| format!("reading loopback response failed: {e}"))?;
                    if let Some(chunk) = frame.data_ref() {
                        let remaining = super::MAX_HTTP_BODY.saturating_sub(buf.len());
                        if remaining == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
                    }
                }
                conn_task.abort();
                Ok((
                    status,
                    resp_headers,
                    String::from_utf8_lossy(&buf).into_owned(),
                ))
            }
            .await,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_interaction(
        host_and_port: &str,
        method: &str,
        path_and_query: &str,
        req_headers: &[(&str, String)],
        req_body: Option<&[u8]>,
        status: u16,
        resp_headers: BTreeMap<String, String>,
        resp_body: &str,
    ) {
        let _ = SESSION.try_with(|session| {
            let mut guard = session.lock().unwrap_or_else(|p| p.into_inner());
            if let Session::Record(recorder) = &mut *guard {
                let request = RecordedRequest::from_parts(
                    method,
                    host_and_port,
                    path_and_query,
                    req_headers,
                    req_body,
                );
                let response = RecordedResponse {
                    status,
                    headers: resp_headers,
                    body: resp_body.to_owned(),
                };
                recorder.record(request, response);
            }
        });
    }
}

fn vcr_replay_active() -> bool {
    #[cfg(test)]
    {
        vcr_hook::is_replay_active()
    }
    #[cfg(not(test))]
    {
        false
    }
}

/// A pull or merge request found by forge discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPr {
    pub forge: ForgeKind,
    pub forge_host: String,
    pub repo: String,
    pub pr: u64,
    pub url: String,
    pub is_draft: bool,
    pub kind: TrackedPrKind,
}

fn tls_client_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    Arc::clone(CONFIG.get_or_init(|| {
        let roots =
            rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        Arc::new(
            rustls::ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
    }))
}

/// Percent-encodes a path segment (such as a GitLab `group/subgroup/project` path).
pub(crate) fn encode_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        let safe = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Finds an executable on `PATH` or standard Homebrew directories.
pub(crate) fn find_cli(name: &str) -> Option<PathBuf> {
    let on_path = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default();
    on_path
        .into_iter()
        .chain(["/opt/homebrew/bin".into(), "/usr/local/bin".into()])
        .map(|dir| dir.join(name))
        .find(|path| crate::rex_client::is_executable_file(path))
}

/// Runs a forge CLI directly (never through a shell) with bounded timeout.
pub(crate) async fn run_cli(
    program: &str,
    args: &[&str],
    extra_env: &[(&str, &str)],
    timeout: Duration,
) -> Result<String, String> {
    let bin = find_cli(program).unwrap_or_else(|| PathBuf::from(program));
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| format!("{program} timed out after {}s", timeout.as_secs()))?
        .map_err(|e| format!("failed to run {program}: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let first = stderr.lines().next().unwrap_or("unknown error").trim();
        return Err(format!("{program} exited with error: {first}"));
    }
    String::from_utf8(output.stdout)
        .map_err(|e| format!("{program} produced non-UTF-8 output: {e}"))
}

/// Returns `true` if `ip` is loopback, private, link-local, unspecified,
/// multicast, CGNAT, or otherwise not globally routable.
pub(crate) fn is_disallowed_forge_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast()
                || (a == 100 && (64..=127).contains(&b)) // RFC 6598 CGNAT
                || a == 0
                || a >= 240
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_disallowed_forge_ip(std::net::IpAddr::V4(mapped));
            }
            let first = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (first & 0xfe00) == 0xfc00 // fc00::/7 ULA
                || (first & 0xffc0) == 0xfe80 // fe80::/10 link-local
                || (first & 0xffc0) == 0xfec0 // fec0::/10 site-local
        }
    }
}

/// Sanitizes a forge commit/revision identifier before embedding it in URLs or messages.
pub(crate) fn sanitize_commit_ref(raw: &str) -> String {
    raw.chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        .take(64)
        .collect()
}

/// Sends a bounded HTTPS/1.1 request to a validated forge hostname and returns `(status, body)`.
/// Resolves DNS and rejects loopback/private/link-local targets before connecting.
pub(crate) async fn https_request(
    host_and_port: &str,
    method: &str,
    path_and_query: &str,
    headers: &[(&str, String)],
    body: Option<&[u8]>,
) -> Result<(u16, String), String> {
    if !valid_forge_host(host_and_port) {
        return Err(format!("refusing invalid forge host `{host_and_port}`"));
    }
    if !path_and_query.starts_with('/')
        || path_and_query
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("invalid forge request path".to_owned());
    }
    #[cfg(test)]
    if let Some(replayed) = vcr_hook::try_replay(host_and_port, method, path_and_query) {
        return replayed;
    }
    #[cfg(test)]
    if let Some(result) =
        vcr_hook::try_loopback_request(host_and_port, method, path_and_query, headers, body).await
    {
        if let Ok((status, ref resp_headers, ref resp_body)) = result {
            vcr_hook::record_interaction(
                host_and_port,
                method,
                path_and_query,
                headers,
                body,
                status,
                resp_headers.clone(),
                resp_body,
            );
        }
        return result.map(|(status, _, resp_body)| (status, resp_body));
    }
    let (hostname, port) = match host_and_port.rsplit_once(':') {
        Some((h, p)) => (
            h,
            p.parse::<u16>()
                .map_err(|_| format!("invalid port in `{host_and_port}`"))?,
        ),
        None => (host_and_port, 443u16),
    };
    let server_name = rustls::pki_types::ServerName::try_from(hostname.to_owned())
        .map_err(|_| format!("invalid TLS server name `{hostname}`"))?;

    let work = async {
        let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((hostname, port))
            .await
            .map_err(|e| format!("DNS lookup for {hostname} failed: {e}"))?
            .collect();
        if addrs.is_empty() {
            return Err(format!("DNS lookup for {hostname} returned no addresses"));
        }
        for addr in &addrs {
            if is_disallowed_forge_ip(addr.ip()) {
                return Err(format!(
                    "refusing non-public forge address {} for `{hostname}`",
                    addr.ip()
                ));
            }
        }
        let target_addr = addrs[0];
        let tcp = TcpStream::connect(target_addr)
            .await
            .map_err(|e| format!("connect {hostname}:{port} failed: {e}"))?;
        let connector = TlsConnector::from(tls_client_config());
        let tls = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| format!("TLS handshake with {hostname} failed: {e}"))?;
        let io = TokioIo::new(tls);
        let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
            .await
            .map_err(|e| format!("HTTP handshake with {hostname} failed: {e}"))?;
        let conn_task = tokio::spawn(async move {
            let _ = conn.await;
        });

        let mut req_builder = hyper::Request::builder()
            .method(method)
            .uri(path_and_query)
            .header("host", host_and_port)
            .header("user-agent", "vapor-shepherd/0.7")
            .header("accept", "application/json");
        let has_content_type = headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
        if body.is_some() && !has_content_type {
            req_builder = req_builder.header("content-type", "application/json");
        }
        for (name, value) in headers {
            req_builder = req_builder.header(*name, value.as_str());
        }
        let payload = Bytes::copy_from_slice(body.unwrap_or(&[]));
        let req = req_builder
            .body(Full::new(payload))
            .map_err(|e| format!("failed to build forge HTTP request: {e}"))?;
        let resp = sender
            .send_request(req)
            .await
            .map_err(|e| format!("forge HTTP request to {hostname} failed: {e}"))?;
        let status = resp.status().as_u16();
        #[cfg(test)]
        let resp_headers: std::collections::BTreeMap<String, String> = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| {
                v.to_str()
                    .ok()
                    .map(|val| (k.as_str().to_ascii_lowercase(), val.to_owned()))
            })
            .collect();
        let mut body_stream = resp.into_body();
        let mut buf = Vec::new();
        while let Some(frame) = body_stream.frame().await {
            let frame = frame.map_err(|e| format!("reading forge response failed: {e}"))?;
            if let Some(chunk) = frame.data_ref() {
                let remaining = MAX_HTTP_BODY.saturating_sub(buf.len());
                if remaining == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
            }
        }
        conn_task.abort();
        let resp_body = String::from_utf8_lossy(&buf).into_owned();
        #[cfg(test)]
        vcr_hook::record_interaction(
            host_and_port,
            method,
            path_and_query,
            headers,
            body,
            status,
            resp_headers,
            &resp_body,
        );
        Ok::<(u16, String), String>((status, resp_body))
    };

    tokio::time::timeout(FORGE_HTTP_TIMEOUT, work)
        .await
        .map_err(|_| format!("HTTPS request to {hostname} timed out"))?
}

/// Parses an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SS[.fff]Z`) into Unix seconds.
pub(crate) fn parse_rfc3339_secs(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    if raw.len() < 20 {
        return None;
    }
    let bytes = raw.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year: i64 = raw.get(0..4)?.parse().ok()?;
    let month: u32 = raw.get(5..7)?.parse().ok()?;
    let day: u32 = raw.get(8..10)?.parse().ok()?;
    let hour: u32 = raw.get(11..13)?.parse().ok()?;
    let min: u32 = raw.get(14..16)?.parse().ok()?;
    let sec: u32 = raw.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    // Howard Hinnant civil-from-days inverse algorithm.
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    if days < 0 {
        return None;
    }
    let base_secs = (days as u64)
        .checked_mul(86_400)?
        .checked_add(u64::from(hour) * 3600 + u64::from(min) * 60 + u64::from(sec))?;
    // Parse optional fractional seconds and timezone offset (`Z`, `+HH:MM`, `-HH:MM`).
    let mut rest = raw.get(19..).unwrap_or("");
    if let Some(after_dot) = rest.strip_prefix('.') {
        let frac_len = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        rest = &after_dot[frac_len..];
    }
    let rest = rest.trim();
    if rest.is_empty() || rest.eq_ignore_ascii_case("z") {
        return Some(base_secs);
    }
    if let Some(sign) = rest.as_bytes().first().copied()
        && matches!(sign, b'+' | b'-')
    {
        let tz = &rest[1..];
        let (tz_h, tz_m) = if let Some((h, m)) = tz.split_once(':') {
            (h.parse::<u64>().ok()?, m.parse::<u64>().ok()?)
        } else if tz.len() == 4 {
            (tz[..2].parse::<u64>().ok()?, tz[2..4].parse::<u64>().ok()?)
        } else {
            return Some(base_secs);
        };
        if tz_h > 23 || tz_m > 59 {
            return None;
        }
        let offset_secs = tz_h * 3600 + tz_m * 60;
        return if sign == b'+' {
            base_secs.checked_sub(offset_secs)
        } else {
            base_secs.checked_add(offset_secs)
        };
    }
    Some(base_secs)
}

fn env_host_matches(var_name: &str, host_lc: &str) -> bool {
    std::env::var(var_name).ok().is_some_and(|raw| {
        raw.split(',')
            .map(|entry| entry.trim().to_ascii_lowercase())
            .any(|entry| !entry.is_empty() && entry == host_lc)
    })
}

/// Returns `true` only when `target_host` is trusted to receive ambient forge
/// credentials from `vapord`'s environment (either the forge's canonical SaaS
/// host or an explicitly allowlisted self-hosted hostname via `*_HOST` or
/// `VAPOR_FORGE_HOSTS`). Prevents prompt-injected URLs from exfiltrating tokens.
pub(crate) fn host_allows_ambient_token(forge: ForgeKind, target_host: &str) -> bool {
    let lc = target_host
        .trim()
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if lc.is_empty() {
        return false;
    }
    if env_host_matches("VAPOR_FORGE_HOSTS", &lc) {
        return true;
    }
    match forge {
        ForgeKind::GitHub => lc == "github.com" || env_host_matches("GH_HOST", &lc),
        ForgeKind::GitLab => lc == "gitlab.com" || env_host_matches("GITLAB_HOST", &lc),
        ForgeKind::Bitbucket => {
            lc == "bitbucket.org"
                || lc == "api.bitbucket.org"
                || env_host_matches("BITBUCKET_HOST", &lc)
        }
        ForgeKind::Forgejo => {
            lc == "codeberg.org"
                || env_host_matches("FORGEJO_HOST", &lc)
                || env_host_matches("GITEA_HOST", &lc)
        }
        ForgeKind::AzureDevOps => {
            lc == "dev.azure.com" || env_host_matches("AZURE_DEVOPS_HOST", &lc)
        }
        ForgeKind::SourceHut => {
            lc == "lists.sr.ht"
                || lc == "builds.sr.ht"
                || env_host_matches("SRHT_HOST", &lc)
                || env_host_matches("SOURCEHUT_HOST", &lc)
        }
        ForgeKind::Gerrit => {
            lc.ends_with(".googlesource.com") || env_host_matches("GERRIT_HOST", &lc)
        }
        ForgeKind::Phabricator => {
            env_host_matches("PHABRICATOR_HOST", &lc) || env_host_matches("CONDUIT_HOST", &lc)
        }
        ForgeKind::Tangled => {
            lc == "tangled.org" || lc == "tangled.sh" || env_host_matches("TANGLED_HOST", &lc)
        }
        ForgeKind::CodeCommit => false,
    }
}

fn gitlab_headers(target_host: &str) -> Vec<(&'static str, String)> {
    if vcr_replay_active() || !host_allows_ambient_token(ForgeKind::GitLab, target_host) {
        return Vec::new();
    }
    let token = std::env::var("GITLAB_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("GL_TOKEN")
                .ok()
                .filter(|s| !s.trim().is_empty())
        });
    match token {
        Some(t) => vec![("private-token", t.trim().to_owned())],
        None => Vec::new(),
    }
}

fn bitbucket_headers(target_host: &str) -> Vec<(&'static str, String)> {
    if vcr_replay_active() || !host_allows_ambient_token(ForgeKind::Bitbucket, target_host) {
        return Vec::new();
    }
    if let Ok(token) = std::env::var("BITBUCKET_TOKEN")
        && !token.trim().is_empty()
    {
        return vec![("authorization", format!("Bearer {}", token.trim()))];
    }
    if let (Ok(user), Ok(pass)) = (
        std::env::var("BITBUCKET_USERNAME"),
        std::env::var("BITBUCKET_APP_PASSWORD"),
    ) && !user.trim().is_empty()
        && !pass.trim().is_empty()
    {
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", user.trim(), pass));
        return vec![("authorization", format!("Basic {encoded}"))];
    }
    Vec::new()
}

fn forgejo_headers(target_host: &str) -> Vec<(&'static str, String)> {
    if vcr_replay_active() || !host_allows_ambient_token(ForgeKind::Forgejo, target_host) {
        return Vec::new();
    }
    let token = std::env::var("FORGEJO_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("GITEA_TOKEN")
                .ok()
                .filter(|s| !s.trim().is_empty())
        });
    match token {
        Some(t) => vec![("authorization", format!("token {}", t.trim()))],
        None => Vec::new(),
    }
}

fn azure_headers(target_host: &str) -> Vec<(&'static str, String)> {
    if vcr_replay_active() || !host_allows_ambient_token(ForgeKind::AzureDevOps, target_host) {
        return Vec::new();
    }
    let pat = std::env::var("AZURE_DEVOPS_EXT_PAT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("AZDO_PAT")
                .ok()
                .filter(|s| !s.trim().is_empty())
        });
    match pat {
        Some(p) => {
            let encoded =
                base64::engine::general_purpose::STANDARD.encode(format!(":{}", p.trim()));
            vec![("authorization", format!("Basic {encoded}"))]
        }
        None => Vec::new(),
    }
}

fn sourcehut_headers(target_host: &str) -> Vec<(&'static str, String)> {
    if vcr_replay_active() || !host_allows_ambient_token(ForgeKind::SourceHut, target_host) {
        return Vec::new();
    }
    let token = std::env::var("SRHT_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("SOURCEHUT_TOKEN")
                .ok()
                .filter(|s| !s.trim().is_empty())
        });
    match token {
        Some(t) => vec![("authorization", format!("Bearer {}", t.trim()))],
        None => Vec::new(),
    }
}

fn gerrit_headers(target_host: &str) -> Vec<(&'static str, String)> {
    if vcr_replay_active() || !host_allows_ambient_token(ForgeKind::Gerrit, target_host) {
        return Vec::new();
    }
    if let Ok(token) = std::env::var("GERRIT_TOKEN")
        && !token.trim().is_empty()
    {
        return vec![("authorization", format!("Bearer {}", token.trim()))];
    }
    if let (Ok(user), Ok(pass)) = (
        std::env::var("GERRIT_USER"),
        std::env::var("GERRIT_PASSWORD"),
    ) && !user.trim().is_empty()
        && !pass.trim().is_empty()
    {
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", user.trim(), pass));
        return vec![("authorization", format!("Basic {encoded}"))];
    }
    Vec::new()
}

fn phabricator_token(target_host: &str) -> Option<String> {
    if vcr_replay_active() {
        return Some("vcr-replay-token".to_owned());
    }
    if !host_allows_ambient_token(ForgeKind::Phabricator, target_host) {
        return None;
    }
    std::env::var("CONDUIT_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("PHABRICATOR_TOKEN")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .map(|s| s.trim().to_owned())
}

fn tangled_headers(target_host: &str) -> Vec<(&'static str, String)> {
    if vcr_replay_active() || !host_allows_ambient_token(ForgeKind::Tangled, target_host) {
        return Vec::new();
    }
    std::env::var("TANGLED_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|t| vec![("authorization", format!("Bearer {}", t.trim()))])
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// GitLab REST API v4 / glab parsers & operations
// ---------------------------------------------------------------------------

pub(crate) fn parse_gitlab_mr_landing_view(mr_json: &str) -> Result<PrView, String> {
    let v: Value = serde_json::from_str(mr_json)
        .map_err(|e| format!("invalid GitLab merge request JSON: {e}"))?;
    let state = match v["state"].as_str().unwrap_or("") {
        "opened" => PrState::Open,
        "merged" => PrState::Merged,
        "closed" => PrState::Closed,
        other => return Err(format!("unexpected GitLab MR state `{other}`")),
    };
    let draft =
        v["draft"].as_bool().unwrap_or(false) || v["work_in_progress"].as_bool().unwrap_or(false);
    let head_sha = v["sha"]
        .as_str()
        .or_else(|| v["diff_refs"]["head_sha"].as_str())
        .unwrap_or("")
        .to_owned();
    let labels = v["labels"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let auto_merge = v["merge_when_pipeline_succeeds"].as_bool().unwrap_or(false)
        || v["auto_merge_enabled"].as_bool().unwrap_or(false);
    let conflicting = v["has_conflicts"].as_bool().unwrap_or(false)
        || v["detailed_merge_status"].as_str() == Some("conflict");
    Ok(PrView {
        state,
        draft,
        head_sha,
        labels,
        auto_merge,
        conflicting,
    })
}

pub(crate) fn parse_gitlab_jobs_as_checks(jobs_json: &str) -> Result<Vec<Check>, String> {
    let jobs: Vec<Value> =
        serde_json::from_str(jobs_json).map_err(|e| format!("invalid GitLab jobs JSON: {e}"))?;
    let mut out = Vec::with_capacity(jobs.len());
    for job in jobs {
        let name = job["name"].as_str().unwrap_or("job").to_owned();
        let status = job["status"].as_str().unwrap_or("");
        let allow_failure = job["allow_failure"].as_bool().unwrap_or(false);
        let bucket = match status {
            "success" => Bucket::Pass,
            "failed" if allow_failure => Bucket::Pass,
            "failed" => Bucket::Fail,
            "canceled" => Bucket::Cancel,
            "skipped" => Bucket::Skipping,
            "manual" if allow_failure => Bucket::Skipping,
            _ => Bucket::Pending,
        };
        let workflow = job["stage"].as_str().unwrap_or("pipeline").to_owned();
        let link = job["web_url"].as_str().unwrap_or("").to_owned();
        out.push(Check {
            name,
            bucket,
            workflow,
            link,
        });
    }
    Ok(out)
}

pub(crate) fn parse_gitlab_mr_observation(
    mr_json: &str,
    notes_json: Option<&str>,
    jobs_json: Option<&str>,
) -> Result<PrLiveObservation, String> {
    let view = parse_gitlab_mr_landing_view(mr_json)?;
    let v: Value = serde_json::from_str(mr_json)
        .map_err(|e| format!("invalid GitLab merge request JSON: {e}"))?;
    let mr_author = v["author"]["username"].as_str().unwrap_or("");
    let updated_at_secs = v["updated_at"]
        .as_str()
        .and_then(parse_rfc3339_secs)
        .unwrap_or(0);
    let mut failed_check = None;
    if let Some(jobs) = jobs_json
        && let Ok(checks) = parse_gitlab_jobs_as_checks(jobs)
    {
        failed_check = checks
            .into_iter()
            .find(|c| c.bucket.failed())
            .map(|c| c.name);
    }
    if failed_check.is_none() && v["head_pipeline"]["status"].as_str() == Some("failed") {
        failed_check = Some("pipeline".to_owned());
    }
    let mut latest_external_activity_at: Option<u64> = None;
    let mut latest_external_author: Option<String> = None;
    if let Some(notes_str) = notes_json
        && let Ok(notes) = serde_json::from_str::<Vec<Value>>(notes_str)
    {
        for note in notes {
            if note["system"].as_bool().unwrap_or(false) {
                continue;
            }
            let author = note["author"]["username"].as_str().unwrap_or("");
            if author.is_empty() || author.eq_ignore_ascii_case(mr_author) {
                continue;
            }
            let Some(ts) = note["created_at"].as_str().and_then(parse_rfc3339_secs) else {
                continue;
            };
            if latest_external_activity_at.is_none_or(|prev| ts > prev) {
                latest_external_activity_at = Some(ts);
                latest_external_author = Some(author.to_owned());
            }
        }
    }
    Ok(PrLiveObservation {
        state: view.state,
        is_draft: view.draft,
        head_sha: view.head_sha,
        conflicting: view.conflicting,
        failed_check,
        latest_external_activity_at,
        latest_external_author,
        latest_external_excerpt: None,
        updated_at_secs,
    })
}

pub(crate) fn parse_gitlab_search_results(
    host: &str,
    json: &str,
    kind: TrackedPrKind,
) -> Result<Vec<DiscoveredPr>, String> {
    let items: Vec<Value> =
        serde_json::from_str(json).map_err(|e| format!("invalid GitLab MR search JSON: {e}"))?;
    let mut out = Vec::new();
    for item in items {
        let Some(url) = item["web_url"].as_str() else {
            continue;
        };
        if let Ok(parsed) =
            vapor_core::forge::parse_change_request_url(url, Some(ForgeKind::GitLab))
        {
            out.push(DiscoveredPr {
                forge: ForgeKind::GitLab,
                forge_host: if host.is_empty() {
                    parsed.host
                } else {
                    host.to_ascii_lowercase()
                },
                repo: parsed.repo,
                pr: parsed.number,
                url: parsed.url,
                is_draft: item["draft"].as_bool().unwrap_or(false),
                kind,
            });
        }
    }
    Ok(out)
}

pub(crate) async fn gitlab_get(host: &str, api_path: &str) -> Result<String, String> {
    let eff = effective_host(ForgeKind::GitLab, host);
    let headers = gitlab_headers(&eff);
    if !vcr_replay_active() && headers.is_empty() && find_cli("glab").is_some() {
        let env = [("GITLAB_HOST", eff.as_str())];
        let trimmed = api_path.strip_prefix("/api/v4/").unwrap_or(api_path);
        if !trimmed.starts_with('-')
            && let Ok(out) =
                run_cli("glab", &["api", "--", trimmed], &env, FORGE_HTTP_TIMEOUT).await
        {
            return Ok(out);
        }
    }
    let (status, body) = https_request(&eff, "GET", api_path, &headers, None).await?;
    if !(200..300).contains(&status) {
        return Err(format!("GitLab API {api_path} returned HTTP {status}"));
    }
    Ok(body)
}

pub(crate) async fn gitlab_inspect(
    host: &str,
    repo: &str,
    pr: u64,
) -> Result<PrLiveObservation, String> {
    let proj = encode_segment(repo);
    let mr_path = format!("/api/v4/projects/{proj}/merge_requests/{pr}");
    let mr_json = gitlab_get(host, &mr_path).await?;
    let notes_path =
        format!("/api/v4/projects/{proj}/merge_requests/{pr}/notes?per_page=30&sort=desc");
    let notes_json = gitlab_get(host, &notes_path).await.ok();
    let jobs_json = serde_json::from_str::<Value>(&mr_json)
        .ok()
        .and_then(|v| v["head_pipeline"]["id"].as_u64())
        .map(|pid| format!("/api/v4/projects/{proj}/pipelines/{pid}/jobs?per_page=100"));
    let jobs_body = match jobs_json {
        Some(path) => gitlab_get(host, &path).await.ok(),
        None => None,
    };
    parse_gitlab_mr_observation(&mr_json, notes_json.as_deref(), jobs_body.as_deref())
}

pub(crate) async fn gitlab_discover(
    host: &str,
    owner: Option<&str>,
    author: Option<&str>,
) -> Result<Vec<DiscoveredPr>, String> {
    let eff = effective_host(ForgeKind::GitLab, host);
    let mut found = Vec::new();
    if let Some(group) = owner.map(str::trim).filter(|s| !s.is_empty()) {
        let path = format!(
            "/api/v4/groups/{}/merge_requests?state=opened&per_page=50",
            encode_segment(group)
        );
        match gitlab_get(&eff, &path).await {
            Ok(body) => found.extend(parse_gitlab_search_results(
                &eff,
                &body,
                TrackedPrKind::Internal,
            )?),
            Err(err) if author.is_some() && err.contains("HTTP 404") => {
                // Owner may be a personal user namespace rather than a GitLab group.
            }
            Err(err) => return Err(err),
        }
    }
    if let Some(user) = author.map(str::trim).filter(|s| !s.is_empty()) {
        let path = format!(
            "/api/v4/merge_requests?state=opened&scope=all&author_username={}&per_page=50",
            encode_segment(user)
        );
        let body = gitlab_get(&eff, &path).await?;
        found.extend(parse_gitlab_search_results(
            &eff,
            &body,
            TrackedPrKind::External,
        )?);
    }
    Ok(found)
}

// ---------------------------------------------------------------------------
// Bitbucket REST API 2.0 parsers & operations
// ---------------------------------------------------------------------------

pub(crate) fn parse_bitbucket_pr_landing_view(pr_json: &str) -> Result<PrView, String> {
    let v: Value = serde_json::from_str(pr_json)
        .map_err(|e| format!("invalid Bitbucket pull request JSON: {e}"))?;
    let state = match v["state"].as_str().unwrap_or("") {
        "OPEN" => PrState::Open,
        "MERGED" => PrState::Merged,
        "DECLINED" | "SUPERSEDED" => PrState::Closed,
        other => return Err(format!("unexpected Bitbucket PR state `{other}`")),
    };
    let draft = v["draft"].as_bool().unwrap_or(false);
    let head_sha = sanitize_commit_ref(
        v["source"]["commit"]["hash"]
            .as_str()
            .or_else(|| v["fromRef"]["latestCommit"].as_str())
            .unwrap_or(""),
    );
    let conflicting = v["properties"]["mergeResult"]["conflicted"]
        .as_bool()
        .unwrap_or(false)
        || v["properties"]["mergeResult"]["outcome"].as_str() == Some("CONFLICTED");
    Ok(PrView {
        state,
        draft,
        head_sha,
        labels: Vec::new(),
        auto_merge: false,
        conflicting,
    })
}

pub(crate) fn parse_bitbucket_statuses_as_checks(
    statuses_json: &str,
) -> Result<Vec<Check>, String> {
    let v: Value = serde_json::from_str(statuses_json)
        .map_err(|e| format!("invalid Bitbucket statuses JSON: {e}"))?;
    let values = v["values"].as_array().cloned().unwrap_or_default();
    let mut out = Vec::with_capacity(values.len());
    for item in values {
        let name = item["name"]
            .as_str()
            .or_else(|| item["key"].as_str())
            .unwrap_or("build")
            .to_owned();
        let bucket = match item["state"].as_str().unwrap_or("") {
            "SUCCESSFUL" => Bucket::Pass,
            "FAILED" => Bucket::Fail,
            "STOPPED" => Bucket::Cancel,
            _ => Bucket::Pending,
        };
        let link = item["url"].as_str().unwrap_or("").to_owned();
        out.push(Check {
            name,
            bucket,
            workflow: String::new(),
            link,
        });
    }
    Ok(out)
}

pub(crate) fn parse_bitbucket_pr_observation(
    pr_json: &str,
    comments_json: Option<&str>,
    statuses_json: Option<&str>,
) -> Result<PrLiveObservation, String> {
    let view = parse_bitbucket_pr_landing_view(pr_json)?;
    let v: Value = serde_json::from_str(pr_json)
        .map_err(|e| format!("invalid Bitbucket pull request JSON: {e}"))?;
    let pr_author = v["author"]["nickname"]
        .as_str()
        .or_else(|| v["author"]["username"].as_str())
        .unwrap_or("");
    let updated_at_secs = v["updated_on"]
        .as_str()
        .and_then(parse_rfc3339_secs)
        .unwrap_or(0);
    let failed_check = statuses_json
        .and_then(|s| parse_bitbucket_statuses_as_checks(s).ok())
        .and_then(|checks| {
            checks
                .into_iter()
                .find(|c| c.bucket.failed())
                .map(|c| c.name)
        });
    let mut latest_external_activity_at: Option<u64> = None;
    let mut latest_external_author: Option<String> = None;
    if let Some(cjson) = comments_json
        && let Ok(cv) = serde_json::from_str::<Value>(cjson)
        && let Some(values) = cv["values"].as_array()
    {
        for comment in values {
            let author = comment["user"]["nickname"]
                .as_str()
                .or_else(|| comment["user"]["username"].as_str())
                .unwrap_or("");
            if author.is_empty() || author.eq_ignore_ascii_case(pr_author) {
                continue;
            }
            let Some(ts) = comment["created_on"].as_str().and_then(parse_rfc3339_secs) else {
                continue;
            };
            if latest_external_activity_at.is_none_or(|prev| ts > prev) {
                latest_external_activity_at = Some(ts);
                latest_external_author = Some(author.to_owned());
            }
        }
    }
    Ok(PrLiveObservation {
        state: view.state,
        is_draft: view.draft,
        head_sha: view.head_sha,
        conflicting: view.conflicting,
        failed_check,
        latest_external_activity_at,
        latest_external_author,
        latest_external_excerpt: None,
        updated_at_secs,
    })
}

pub(crate) fn bitbucket_is_cloud(host: &str) -> bool {
    effective_host(ForgeKind::Bitbucket, host) == "bitbucket.org"
}

pub(crate) fn bitbucket_api_host(host: &str) -> String {
    let eff = effective_host(ForgeKind::Bitbucket, host);
    if eff == "bitbucket.org" {
        "api.bitbucket.org".to_owned()
    } else {
        eff
    }
}

fn bitbucket_dc_paths(repo: &str, pr: u64) -> Result<(String, String), String> {
    let (project, slug) = repo
        .split_once('/')
        .ok_or("Bitbucket Data Center repo requires project/repo")?;
    let base = format!(
        "/rest/api/1.0/projects/{}/repos/{}/pull-requests/{pr}",
        encode_segment(project),
        encode_segment(slug)
    );
    Ok((base.clone(), format!("{base}/activities?limit=30")))
}

pub(crate) async fn bitbucket_inspect(
    host: &str,
    repo: &str,
    pr: u64,
) -> Result<PrLiveObservation, String> {
    let api_host = bitbucket_api_host(host);
    let headers = bitbucket_headers(&api_host);
    if bitbucket_is_cloud(host) {
        let pr_path = format!("/2.0/repositories/{repo}/pullrequests/{pr}");
        let (status, pr_json) = https_request(&api_host, "GET", &pr_path, &headers, None).await?;
        if !(200..300).contains(&status) {
            return Err(format!("Bitbucket API {pr_path} returned HTTP {status}"));
        }
        let comments_path = format!(
            "/2.0/repositories/{repo}/pullrequests/{pr}/comments?pagelen=30&sort=-created_on"
        );
        let comments_json = https_request(&api_host, "GET", &comments_path, &headers, None)
            .await
            .ok()
            .filter(|(s, _)| (200..300).contains(s))
            .map(|(_, b)| b);
        let statuses_path =
            format!("/2.0/repositories/{repo}/pullrequests/{pr}/statuses?pagelen=50");
        let statuses_json = https_request(&api_host, "GET", &statuses_path, &headers, None)
            .await
            .ok()
            .filter(|(s, _)| (200..300).contains(s))
            .map(|(_, b)| b);
        parse_bitbucket_pr_observation(&pr_json, comments_json.as_deref(), statuses_json.as_deref())
    } else {
        let (pr_path, _activities_path) = bitbucket_dc_paths(repo, pr)?;
        let (status, pr_json) = https_request(&api_host, "GET", &pr_path, &headers, None).await?;
        if !(200..300).contains(&status) {
            return Err(format!(
                "Bitbucket Data Center API {pr_path} returned HTTP {status}"
            ));
        }
        let view = parse_bitbucket_pr_landing_view(&pr_json)?;
        let statuses_json = if !view.head_sha.is_empty() {
            let spath = format!(
                "/rest/build-status/1.0/commits/{}",
                encode_segment(&view.head_sha)
            );
            https_request(&api_host, "GET", &spath, &headers, None)
                .await
                .ok()
                .filter(|(s, _)| (200..300).contains(s))
                .map(|(_, b)| b)
        } else {
            None
        };
        parse_bitbucket_pr_observation(&pr_json, None, statuses_json.as_deref())
    }
}

// ---------------------------------------------------------------------------
// Forgejo / Gitea / Codeberg REST API v1 parsers & operations
// ---------------------------------------------------------------------------

pub(crate) fn parse_forgejo_pr_landing_view(pr_json: &str) -> Result<PrView, String> {
    let v: Value = serde_json::from_str(pr_json)
        .map_err(|e| format!("invalid Forgejo/Gitea pull request JSON: {e}"))?;
    let merged = v["merged"].as_bool().unwrap_or(false);
    let state = if merged {
        PrState::Merged
    } else {
        match v["state"].as_str().unwrap_or("") {
            "open" => PrState::Open,
            "closed" => PrState::Closed,
            other => return Err(format!("unexpected Forgejo/Gitea PR state `{other}`")),
        }
    };
    let draft = v["draft"].as_bool().unwrap_or(false);
    let head_sha = sanitize_commit_ref(v["head"]["sha"].as_str().unwrap_or(""));
    let labels = v["labels"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|l| l["name"].as_str())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let conflicting = v["mergeable"].as_bool() == Some(false);
    Ok(PrView {
        state,
        draft,
        head_sha,
        labels,
        auto_merge: false,
        conflicting,
    })
}

pub(crate) fn parse_forgejo_status_as_checks(status_json: &str) -> Result<Vec<Check>, String> {
    let v: Value = serde_json::from_str(status_json)
        .map_err(|e| format!("invalid Forgejo/Gitea status JSON: {e}"))?;
    let statuses = v["statuses"].as_array().cloned().unwrap_or_default();
    let mut out = Vec::with_capacity(statuses.len());
    for item in statuses {
        let name = item["context"].as_str().unwrap_or("status").to_owned();
        let bucket = match item["status"].as_str().unwrap_or("") {
            "success" => Bucket::Pass,
            "failure" | "error" => Bucket::Fail,
            "warning" => Bucket::Pass,
            _ => Bucket::Pending,
        };
        let link = item["target_url"].as_str().unwrap_or("").to_owned();
        out.push(Check {
            name,
            bucket,
            workflow: String::new(),
            link,
        });
    }
    Ok(out)
}

pub(crate) fn parse_forgejo_pr_observation(
    pr_json: &str,
    comments_json: Option<&str>,
    status_json: Option<&str>,
) -> Result<PrLiveObservation, String> {
    let view = parse_forgejo_pr_landing_view(pr_json)?;
    let v: Value = serde_json::from_str(pr_json)
        .map_err(|e| format!("invalid Forgejo/Gitea pull request JSON: {e}"))?;
    let pr_author = v["user"]["login"].as_str().unwrap_or("");
    let updated_at_secs = v["updated_at"]
        .as_str()
        .and_then(parse_rfc3339_secs)
        .unwrap_or(0);
    let failed_check = status_json
        .and_then(|s| parse_forgejo_status_as_checks(s).ok())
        .and_then(|checks| {
            checks
                .into_iter()
                .find(|c| c.bucket.failed())
                .map(|c| c.name)
        });
    let mut latest_external_activity_at: Option<u64> = None;
    let mut latest_external_author: Option<String> = None;
    if let Some(cjson) = comments_json
        && let Ok(comments) = serde_json::from_str::<Vec<Value>>(cjson)
    {
        for comment in comments {
            let author = comment["user"]["login"].as_str().unwrap_or("");
            if author.is_empty() || author.eq_ignore_ascii_case(pr_author) {
                continue;
            }
            let Some(ts) = comment["created_at"].as_str().and_then(parse_rfc3339_secs) else {
                continue;
            };
            if latest_external_activity_at.is_none_or(|prev| ts > prev) {
                latest_external_activity_at = Some(ts);
                latest_external_author = Some(author.to_owned());
            }
        }
    }
    Ok(PrLiveObservation {
        state: view.state,
        is_draft: view.draft,
        head_sha: view.head_sha,
        conflicting: view.conflicting,
        failed_check,
        latest_external_activity_at,
        latest_external_author,
        latest_external_excerpt: None,
        updated_at_secs,
    })
}

pub(crate) async fn forgejo_inspect(
    host: &str,
    repo: &str,
    pr: u64,
) -> Result<PrLiveObservation, String> {
    let eff = effective_host(ForgeKind::Forgejo, host);
    let headers = forgejo_headers(&eff);
    let pr_path = format!("/api/v1/repos/{repo}/pulls/{pr}");
    let (status, pr_json) = https_request(&eff, "GET", &pr_path, &headers, None).await?;
    if !(200..300).contains(&status) {
        return Err(format!("Forgejo API {pr_path} returned HTTP {status}"));
    }
    let comments_path = format!("/api/v1/repos/{repo}/issues/{pr}/comments?limit=50");
    let comments_json = https_request(&eff, "GET", &comments_path, &headers, None)
        .await
        .ok()
        .filter(|(s, _)| (200..300).contains(s))
        .map(|(_, b)| b);
    let sha = sanitize_commit_ref(
        serde_json::from_str::<Value>(&pr_json)
            .ok()
            .and_then(|v| v["head"]["sha"].as_str().map(str::to_owned))
            .as_deref()
            .unwrap_or(""),
    );
    let status_json = if !sha.is_empty() {
        let spath = format!(
            "/api/v1/repos/{repo}/commits/{}/status",
            encode_segment(&sha)
        );
        https_request(&eff, "GET", &spath, &headers, None)
            .await
            .ok()
            .filter(|(s, _)| (200..300).contains(s))
            .map(|(_, b)| b)
    } else {
        None
    };
    parse_forgejo_pr_observation(&pr_json, comments_json.as_deref(), status_json.as_deref())
}

// ---------------------------------------------------------------------------
// Azure DevOps Repos REST API 7.1 / az CLI parsers & operations
// ---------------------------------------------------------------------------

pub(crate) fn parse_azure_devops_pr_landing_view(pr_json: &str) -> Result<PrView, String> {
    let v: Value = serde_json::from_str(pr_json)
        .map_err(|e| format!("invalid Azure DevOps pull request JSON: {e}"))?;
    let state = match v["status"].as_str().unwrap_or("") {
        "active" => PrState::Open,
        "completed" => PrState::Merged,
        "abandoned" => PrState::Closed,
        other => return Err(format!("unexpected Azure DevOps PR status `{other}`")),
    };
    let draft = v["isDraft"].as_bool().unwrap_or(false);
    let head_sha = sanitize_commit_ref(
        v["lastMergeSourceCommit"]["commitId"]
            .as_str()
            .unwrap_or(""),
    );
    let labels = v["labels"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|l| l["name"].as_str())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let auto_merge = v["autoCompleteSetBy"].is_object();
    let conflicting = v["mergeStatus"].as_str() == Some("conflicts");
    Ok(PrView {
        state,
        draft,
        head_sha,
        labels,
        auto_merge,
        conflicting,
    })
}

pub(crate) fn parse_azure_devops_statuses_as_checks(
    statuses_json: &str,
) -> Result<Vec<Check>, String> {
    let v: Value = serde_json::from_str(statuses_json)
        .map_err(|e| format!("invalid Azure DevOps statuses JSON: {e}"))?;
    let values = v["value"].as_array().cloned().unwrap_or_default();
    let mut out = Vec::with_capacity(values.len());
    for item in values {
        let name = item["context"]["name"]
            .as_str()
            .or_else(|| item["description"].as_str())
            .unwrap_or("status")
            .to_owned();
        let bucket = match item["state"].as_str().unwrap_or("") {
            "succeeded" => Bucket::Pass,
            "failed" | "error" => Bucket::Fail,
            "notApplicable" => Bucket::Skipping,
            _ => Bucket::Pending,
        };
        let link = item["targetUrl"].as_str().unwrap_or("").to_owned();
        out.push(Check {
            name,
            bucket,
            workflow: item["context"]["genre"].as_str().unwrap_or("").to_owned(),
            link,
        });
    }
    Ok(out)
}

pub(crate) fn parse_azure_devops_pr_observation(
    pr_json: &str,
    threads_json: Option<&str>,
    statuses_json: Option<&str>,
) -> Result<PrLiveObservation, String> {
    let view = parse_azure_devops_pr_landing_view(pr_json)?;
    let v: Value = serde_json::from_str(pr_json)
        .map_err(|e| format!("invalid Azure DevOps pull request JSON: {e}"))?;
    let pr_author = v["createdBy"]["uniqueName"]
        .as_str()
        .or_else(|| v["createdBy"]["displayName"].as_str())
        .unwrap_or("");
    let updated_at_secs = v["closedDate"]
        .as_str()
        .or_else(|| v["lastMergeSourceCommit"]["committer"]["date"].as_str())
        .or_else(|| v["creationDate"].as_str())
        .and_then(parse_rfc3339_secs)
        .unwrap_or(0);
    let failed_check = statuses_json
        .and_then(|s| parse_azure_devops_statuses_as_checks(s).ok())
        .and_then(|checks| {
            checks
                .into_iter()
                .find(|c| c.bucket.failed())
                .map(|c| c.name)
        });
    let mut latest_external_activity_at: Option<u64> = None;
    let mut latest_external_author: Option<String> = None;
    if let Some(tjson) = threads_json
        && let Ok(tv) = serde_json::from_str::<Value>(tjson)
        && let Some(threads) = tv["value"].as_array()
    {
        for thread in threads {
            if let Some(comments) = thread["comments"].as_array() {
                for comment in comments {
                    if comment["commentType"].as_str() == Some("system") {
                        continue;
                    }
                    let author = comment["author"]["uniqueName"]
                        .as_str()
                        .or_else(|| comment["author"]["displayName"].as_str())
                        .unwrap_or("");
                    if author.is_empty() || author.eq_ignore_ascii_case(pr_author) {
                        continue;
                    }
                    let Some(ts) = comment["publishedDate"]
                        .as_str()
                        .and_then(parse_rfc3339_secs)
                    else {
                        continue;
                    };
                    if latest_external_activity_at.is_none_or(|prev| ts > prev) {
                        latest_external_activity_at = Some(ts);
                        latest_external_author = Some(
                            comment["author"]["displayName"]
                                .as_str()
                                .unwrap_or(author)
                                .to_owned(),
                        );
                    }
                }
            }
        }
    }
    Ok(PrLiveObservation {
        state: view.state,
        is_draft: view.draft,
        head_sha: view.head_sha,
        conflicting: view.conflicting,
        failed_check,
        latest_external_activity_at,
        latest_external_author,
        latest_external_excerpt: None,
        updated_at_secs,
    })
}

pub(crate) async fn azure_devops_inspect(
    host: &str,
    repo: &str,
    pr: u64,
) -> Result<PrLiveObservation, String> {
    let eff = effective_host(ForgeKind::AzureDevOps, host);
    let mut parts = repo.splitn(3, '/');
    let org = parts
        .next()
        .ok_or("Azure DevOps repo requires org/project/repo")?;
    let project = parts
        .next()
        .ok_or("Azure DevOps repo requires org/project/repo")?;
    let name = parts
        .next()
        .ok_or("Azure DevOps repo requires org/project/repo")?;
    let headers = azure_headers(&eff);
    if !vcr_replay_active() && headers.is_empty() && find_cli("az").is_some() {
        let org_url = format!("https://{eff}/{org}");
        let id_str = pr.to_string();
        if let Ok(pr_json) = run_cli(
            "az",
            &[
                "repos", "pr", "show", "--id", &id_str, "--org", &org_url, "-o", "json",
            ],
            &[],
            FORGE_HTTP_TIMEOUT,
        )
        .await
        {
            return parse_azure_devops_pr_observation(&pr_json, None, None);
        }
    }
    let pr_path =
        format!("/{org}/{project}/_apis/git/repositories/{name}/pullrequests/{pr}?api-version=7.1");
    let (status, pr_json) = https_request(&eff, "GET", &pr_path, &headers, None).await?;
    if !(200..300).contains(&status) {
        return Err(format!("Azure DevOps API {pr_path} returned HTTP {status}"));
    }
    let threads_path = format!(
        "/{org}/{project}/_apis/git/repositories/{name}/pullrequests/{pr}/threads?api-version=7.1"
    );
    let threads_json = https_request(&eff, "GET", &threads_path, &headers, None)
        .await
        .ok()
        .filter(|(s, _)| (200..300).contains(s))
        .map(|(_, b)| b);
    let statuses_path = format!(
        "/{org}/{project}/_apis/git/repositories/{name}/pullrequests/{pr}/statuses?api-version=7.1"
    );
    let statuses_json = https_request(&eff, "GET", &statuses_path, &headers, None)
        .await
        .ok()
        .filter(|(s, _)| (200..300).contains(s))
        .map(|(_, b)| b);
    parse_azure_devops_pr_observation(&pr_json, threads_json.as_deref(), statuses_json.as_deref())
}

// ---------------------------------------------------------------------------
// SourceHut (lists.sr.ht GraphQL + builds.sr.ht) parsers & operations
// ---------------------------------------------------------------------------

pub(crate) fn parse_sourcehut_patchset_landing_view(graphql_json: &str) -> Result<PrView, String> {
    let v: Value = serde_json::from_str(graphql_json)
        .map_err(|e| format!("invalid SourceHut GraphQL JSON: {e}"))?;
    let ps = &v["data"]["user"]["list"]["patchset"];
    if ps.is_null() {
        return Err("SourceHut GraphQL response missing patchset".to_owned());
    }
    let status = ps["status"].as_str().unwrap_or("PROPOSED");
    let state = match status {
        "APPLIED" => PrState::Merged,
        "REJECTED" | "SUPERSEDED" => PrState::Closed,
        "PROPOSED" | "NEEDS_REVISION" | "APPROVED" | "RFC" => PrState::Open,
        other => return Err(format!("unexpected SourceHut patchset status `{other}`")),
    };
    let draft = status == "RFC";
    let head_sha = ps["patches"]
        .as_array()
        .and_then(|arr| arr.last())
        .and_then(|p| p["commit"].as_str())
        .map(sanitize_commit_ref)
        .filter(|s| !s.is_empty())
        .or_else(|| ps["version"].as_u64().map(|v| format!("v{v}")))
        .or_else(|| ps["version"].as_str().map(sanitize_commit_ref))
        .or_else(|| ps["id"].as_u64().map(|id| format!("ps-{id}")))
        .unwrap_or_default();
    Ok(PrView {
        state,
        draft,
        head_sha,
        labels: Vec::new(),
        auto_merge: false,
        conflicting: false,
    })
}

pub(crate) fn parse_sourcehut_builds_as_checks(builds_json: &str) -> Result<Vec<Check>, String> {
    let v: Value = serde_json::from_str(builds_json)
        .map_err(|e| format!("invalid SourceHut builds JSON: {e}"))?;
    let results = v["data"]["jobs"]["results"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::with_capacity(results.len());
    for job in results {
        let id = job["id"].as_u64().unwrap_or(0);
        let name = job["note"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("build-{id}"));
        let bucket = match job["status"].as_str().unwrap_or("") {
            "SUCCESS" => Bucket::Pass,
            "FAILED" | "TIMEOUT" => Bucket::Fail,
            "CANCELLED" => Bucket::Cancel,
            _ => Bucket::Pending,
        };
        let owner = job["owner"]["canonicalName"].as_str().unwrap_or("");
        let link = if !owner.is_empty() && id > 0 {
            format!("https://builds.sr.ht/{owner}/job/{id}")
        } else {
            String::new()
        };
        out.push(Check {
            name,
            bucket,
            workflow: "builds.sr.ht".to_owned(),
            link,
        });
    }
    Ok(out)
}

pub(crate) fn parse_sourcehut_patchset_observation(
    graphql_json: &str,
    builds_json: Option<&str>,
) -> Result<PrLiveObservation, String> {
    let view = parse_sourcehut_patchset_landing_view(graphql_json)?;
    let v: Value = serde_json::from_str(graphql_json)
        .map_err(|e| format!("invalid SourceHut GraphQL JSON: {e}"))?;
    let ps = &v["data"]["user"]["list"]["patchset"];
    let updated_at_secs = ps["updated"]
        .as_str()
        .or_else(|| ps["created"].as_str())
        .and_then(parse_rfc3339_secs)
        .unwrap_or(0);
    let failed_check = builds_json
        .and_then(|b| parse_sourcehut_builds_as_checks(b).ok())
        .and_then(|checks| {
            checks
                .into_iter()
                .find(|c| c.bucket.failed())
                .map(|c| c.name)
        });
    let status = ps["status"].as_str().unwrap_or("");
    let (latest_external_activity_at, latest_external_author) = if status == "NEEDS_REVISION" {
        (
            (updated_at_secs > 0).then_some(updated_at_secs),
            Some("maintainer".to_owned()),
        )
    } else {
        (None, None)
    };
    Ok(PrLiveObservation {
        state: view.state,
        is_draft: view.draft,
        head_sha: view.head_sha,
        conflicting: false,
        failed_check,
        latest_external_activity_at,
        latest_external_author,
        latest_external_excerpt: None,
        updated_at_secs,
    })
}

async fn sourcehut_fetch_patchset_json(host: &str, repo: &str, pr: u64) -> Result<String, String> {
    let eff = effective_host(ForgeKind::SourceHut, host);
    let (raw_owner, list_name) = repo
        .split_once('/')
        .ok_or("SourceHut repo requires ~owner/list")?;
    let owner = raw_owner.trim_start_matches('~');
    let headers = sourcehut_headers(&eff);
    let query = serde_json::json!({
        "query": "query($owner: String!, $list: String!, $id: Int!) { user(username: $owner) { list(name: $list) { patchset(id: $id) { id version status subject updated created submitter { canonicalName } } } } }",
        "variables": {
            "owner": owner,
            "list": list_name,
            "id": pr,
        }
    })
    .to_string();
    let (status, body) =
        https_request(&eff, "POST", "/query", &headers, Some(query.as_bytes())).await?;
    if !(200..300).contains(&status) {
        return Err(format!("SourceHut GraphQL returned HTTP {status}"));
    }
    Ok(body)
}

pub(crate) async fn sourcehut_inspect(
    host: &str,
    repo: &str,
    pr: u64,
) -> Result<PrLiveObservation, String> {
    let body = sourcehut_fetch_patchset_json(host, repo, pr).await?;
    parse_sourcehut_patchset_observation(&body, None)
}

// ---------------------------------------------------------------------------
// Gerrit Code Review REST API (with XSSI `)]}'` guard) parsers & operations
// ---------------------------------------------------------------------------

pub(crate) fn strip_gerrit_xssi(raw: &str) -> &str {
    let trimmed = raw.trim_start();
    if let Some(rest) = trimmed.strip_prefix(")]}'") {
        rest.trim_start()
    } else {
        trimmed
    }
}

pub(crate) fn parse_gerrit_change_landing_view(raw: &str) -> Result<PrView, String> {
    let v: Value = serde_json::from_str(strip_gerrit_xssi(raw))
        .map_err(|e| format!("invalid Gerrit change JSON: {e}"))?;
    let state = match v["status"].as_str().unwrap_or("") {
        "NEW" => PrState::Open,
        "MERGED" => PrState::Merged,
        "ABANDONED" => PrState::Closed,
        other => return Err(format!("unexpected Gerrit change status `{other}`")),
    };
    let draft = v["work_in_progress"].as_bool().unwrap_or(false);
    let head_sha = sanitize_commit_ref(v["current_revision"].as_str().unwrap_or(""));
    let conflicting = v["mergeable"].as_bool() == Some(false);
    let labels = v["hashtags"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Ok(PrView {
        state,
        draft,
        head_sha,
        labels,
        auto_merge: false,
        conflicting,
    })
}

pub(crate) fn parse_gerrit_checks(
    checks_raw: Option<&str>,
    detail_raw: Option<&str>,
) -> Result<Vec<Check>, String> {
    if let Some(raw) = checks_raw {
        let v: Value = serde_json::from_str(strip_gerrit_xssi(raw))
            .map_err(|e| format!("invalid Gerrit checks JSON: {e}"))?;
        let items = v
            .as_array()
            .or_else(|| v["checks"].as_array())
            .cloned()
            .unwrap_or_default();
        if !items.is_empty() {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let name = item["checker_name"]
                    .as_str()
                    .or_else(|| item["checker_uuid"].as_str())
                    .unwrap_or("check")
                    .to_owned();
                let bucket = match item["state"].as_str().unwrap_or("") {
                    "SUCCESSFUL" => Bucket::Pass,
                    "FAILED" => Bucket::Fail,
                    "NOT_RELEVANT" => Bucket::Skipping,
                    _ => Bucket::Pending,
                };
                let link = item["url"].as_str().unwrap_or("").to_owned();
                out.push(Check {
                    name,
                    bucket,
                    workflow: "gerrit-checks".to_owned(),
                    link,
                });
            }
            return Ok(out);
        }
    }
    if let Some(raw) = detail_raw
        && let Ok(v) = serde_json::from_str::<Value>(strip_gerrit_xssi(raw))
    {
        let verified = &v["labels"]["Verified"];
        if verified.is_object() {
            if verified["rejected"].is_object() {
                return Ok(vec![Check {
                    name: "Verified".to_owned(),
                    bucket: Bucket::Fail,
                    workflow: "gerrit-labels".to_owned(),
                    link: String::new(),
                }]);
            }
            if verified["approved"].is_object() {
                return Ok(vec![Check {
                    name: "Verified".to_owned(),
                    bucket: Bucket::Pass,
                    workflow: "gerrit-labels".to_owned(),
                    link: String::new(),
                }]);
            }
        }
    }
    Ok(Vec::new())
}

pub(crate) fn parse_gerrit_change_observation(
    detail_raw: &str,
    checks_raw: Option<&str>,
) -> Result<PrLiveObservation, String> {
    let view = parse_gerrit_change_landing_view(detail_raw)?;
    let v: Value = serde_json::from_str(strip_gerrit_xssi(detail_raw))
        .map_err(|e| format!("invalid Gerrit change JSON: {e}"))?;
    let owner_id = v["owner"]["_account_id"].as_u64();
    let owner_name = v["owner"]["username"]
        .as_str()
        .or_else(|| v["owner"]["name"].as_str())
        .unwrap_or("");
    let updated_at_secs = v["updated"]
        .as_str()
        .and_then(parse_rfc3339_secs)
        .unwrap_or(0);
    let failed_check = parse_gerrit_checks(checks_raw, Some(detail_raw))
        .ok()
        .and_then(|checks| {
            checks
                .into_iter()
                .find(|c| c.bucket.failed())
                .map(|c| c.name)
        });
    let mut latest_external_activity_at: Option<u64> = None;
    let mut latest_external_author: Option<String> = None;
    if let Some(messages) = v["messages"].as_array() {
        for msg in messages {
            let msg_id = msg["author"]["_account_id"].as_u64();
            let author = msg["author"]["username"]
                .as_str()
                .or_else(|| msg["author"]["name"].as_str())
                .unwrap_or("");
            if author.is_empty()
                || (owner_id.is_some() && msg_id == owner_id)
                || author.eq_ignore_ascii_case(owner_name)
            {
                continue;
            }
            let Some(ts) = msg["date"].as_str().and_then(parse_rfc3339_secs) else {
                continue;
            };
            if latest_external_activity_at.is_none_or(|prev| ts > prev) {
                latest_external_activity_at = Some(ts);
                latest_external_author = Some(author.to_owned());
            }
        }
    }
    Ok(PrLiveObservation {
        state: view.state,
        is_draft: view.draft,
        head_sha: view.head_sha,
        conflicting: view.conflicting,
        failed_check,
        latest_external_activity_at,
        latest_external_author,
        latest_external_excerpt: None,
        updated_at_secs,
    })
}

pub(crate) fn parse_gerrit_search_results(
    host: &str,
    raw: &str,
    kind: TrackedPrKind,
) -> Result<Vec<DiscoveredPr>, String> {
    let eff = effective_host(ForgeKind::Gerrit, host);
    let items: Vec<Value> = serde_json::from_str(strip_gerrit_xssi(raw))
        .map_err(|e| format!("invalid Gerrit search JSON: {e}"))?;
    let mut out = Vec::new();
    for item in items {
        let Some(number) = item["_number"].as_u64() else {
            continue;
        };
        let repo = item["project"]
            .as_str()
            .unwrap_or("change")
            .to_ascii_lowercase();
        let url = canonical_change_request_url(ForgeKind::Gerrit, &eff, &repo, number);
        out.push(DiscoveredPr {
            forge: ForgeKind::Gerrit,
            forge_host: eff.clone(),
            repo,
            pr: number,
            url,
            is_draft: item["work_in_progress"].as_bool().unwrap_or(false),
            kind,
        });
    }
    Ok(out)
}

pub(crate) async fn gerrit_inspect(
    host: &str,
    _repo: &str,
    pr: u64,
) -> Result<PrLiveObservation, String> {
    let eff = effective_host(ForgeKind::Gerrit, host);
    let headers = gerrit_headers(&eff);
    let prefix = if headers.is_empty() { "" } else { "/a" };
    let detail_path =
        format!("{prefix}/changes/{pr}/detail?o=CURRENT_REVISION&o=LABELS&o=MESSAGES");
    let (status, detail_raw) = https_request(&eff, "GET", &detail_path, &headers, None).await?;
    if !(200..300).contains(&status) {
        return Err(format!("Gerrit API {detail_path} returned HTTP {status}"));
    }
    let checks_path = format!("{prefix}/changes/{pr}/revisions/current/checks");
    let checks_raw = https_request(&eff, "GET", &checks_path, &headers, None)
        .await
        .ok()
        .filter(|(s, _)| (200..300).contains(s))
        .map(|(_, b)| b);
    parse_gerrit_change_observation(&detail_raw, checks_raw.as_deref())
}

pub(crate) async fn gerrit_discover(
    host: &str,
    owner: Option<&str>,
    author: Option<&str>,
) -> Result<Vec<DiscoveredPr>, String> {
    let eff = effective_host(ForgeKind::Gerrit, host);
    let headers = gerrit_headers(&eff);
    let prefix = if headers.is_empty() { "" } else { "/a" };
    let mut found = Vec::new();
    if let Some(project) = owner.map(str::trim).filter(|s| !s.is_empty()) {
        let path = format!(
            "{prefix}/changes/?q=status:open+project:{}&n=50",
            encode_segment(project)
        );
        let (status, body) = https_request(&eff, "GET", &path, &headers, None).await?;
        if (200..300).contains(&status) {
            found.extend(parse_gerrit_search_results(
                &eff,
                &body,
                TrackedPrKind::Internal,
            )?);
        }
    }
    if let Some(user) = author.map(str::trim).filter(|s| !s.is_empty()) {
        let path = format!(
            "{prefix}/changes/?q=status:open+owner:{}&n=50",
            encode_segment(user)
        );
        let (status, body) = https_request(&eff, "GET", &path, &headers, None).await?;
        if (200..300).contains(&status) {
            found.extend(parse_gerrit_search_results(
                &eff,
                &body,
                TrackedPrKind::External,
            )?);
        }
    }
    Ok(found)
}

// ---------------------------------------------------------------------------
// Phabricator / Phorge (Differential Conduit API) parsers & operations
// ---------------------------------------------------------------------------

pub(crate) fn parse_phabricator_revision_landing_view(raw: &str) -> Result<PrView, String> {
    let v: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid Phabricator Conduit JSON: {e}"))?;
    if let Some(err) = v["error_info"].as_str().filter(|s| !s.is_empty()) {
        return Err(format!("Phabricator Conduit error: {err}"));
    }
    let rev = v["result"]["data"]
        .as_array()
        .and_then(|arr| arr.first())
        .ok_or("Phabricator revision not found")?;
    let fields = &rev["fields"];
    let status = fields["status"]["value"].as_str().unwrap_or("");
    let state = match status {
        "published" | "closed" => PrState::Merged,
        "abandoned" => PrState::Closed,
        "draft" | "needs-review" | "needs-revision" | "accepted" | "changes-planned" => {
            PrState::Open
        }
        other => return Err(format!("unexpected Phabricator revision status `{other}`")),
    };
    let draft = status == "draft";
    let head_sha = sanitize_commit_ref(fields["diffPHID"].as_str().unwrap_or(""));
    Ok(PrView {
        state,
        draft,
        head_sha,
        labels: Vec::new(),
        auto_merge: false,
        conflicting: false,
    })
}

pub(crate) fn parse_phabricator_harbormaster_checks(
    host: &str,
    raw: &str,
) -> Result<Vec<Check>, String> {
    let eff = effective_host(ForgeKind::Phabricator, host);
    let v: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid Harbormaster JSON: {e}"))?;
    let items = v["result"]["data"].as_array().cloned().unwrap_or_default();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let fields = &item["fields"];
        let name = fields["name"].as_str().unwrap_or("build").to_owned();
        let bucket = match fields["buildStatus"]["value"].as_str().unwrap_or("") {
            "passed" => Bucket::Pass,
            "failed" | "error" => Bucket::Fail,
            "aborted" => Bucket::Cancel,
            _ => Bucket::Pending,
        };
        let id = item["id"].as_u64().unwrap_or(0);
        let link = if id > 0 {
            format!("https://{eff}/B{id}")
        } else {
            String::new()
        };
        out.push(Check {
            name,
            bucket,
            workflow: "harbormaster".to_owned(),
            link,
        });
    }
    Ok(out)
}

pub(crate) fn parse_phabricator_revision_observation(
    host: &str,
    raw: &str,
    builds_raw: Option<&str>,
) -> Result<PrLiveObservation, String> {
    let view = parse_phabricator_revision_landing_view(raw)?;
    let v: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid Phabricator Conduit JSON: {e}"))?;
    let rev = &v["result"]["data"][0];
    let fields = &rev["fields"];
    let updated_at_secs = fields["dateModified"].as_u64().unwrap_or(0);
    let failed_check = builds_raw
        .and_then(|b| parse_phabricator_harbormaster_checks(host, b).ok())
        .and_then(|checks| {
            checks
                .into_iter()
                .find(|c| c.bucket.failed())
                .map(|c| c.name)
        });
    let status = fields["status"]["value"].as_str().unwrap_or("");
    let (latest_external_activity_at, latest_external_author) = if status == "needs-revision" {
        let reviewer = rev["attachments"]["reviewers"]["reviewers"]
            .as_array()
            .and_then(|arr| {
                arr.iter().find_map(|r| {
                    matches!(r["status"].as_str(), Some("rejected" | "blocking"))
                        .then(|| r["reviewerPHID"].as_str().map(str::to_owned))
                        .flatten()
                })
            })
            .unwrap_or_else(|| "reviewer".to_owned());
        (
            (updated_at_secs > 0).then_some(updated_at_secs),
            Some(reviewer),
        )
    } else {
        (None, None)
    };
    Ok(PrLiveObservation {
        state: view.state,
        is_draft: view.draft,
        head_sha: view.head_sha,
        conflicting: false,
        failed_check,
        latest_external_activity_at,
        latest_external_author,
        latest_external_excerpt: None,
        updated_at_secs,
    })
}

async fn phabricator_post_conduit(
    host: &str,
    method: &str,
    form_body: &str,
) -> Result<String, String> {
    let eff = effective_host(ForgeKind::Phabricator, host);
    let headers = vec![(
        "content-type",
        "application/x-www-form-urlencoded".to_owned(),
    )];
    let (status, body) = https_request(
        &eff,
        "POST",
        &format!("/api/{method}"),
        &headers,
        Some(form_body.as_bytes()),
    )
    .await?;
    if !(200..300).contains(&status) {
        return Err(format!(
            "Phabricator Conduit {method} returned HTTP {status}"
        ));
    }
    Ok(body)
}

async fn phabricator_fetch_builds_for_diff(
    host: &str,
    token: &str,
    diff_phid: &str,
) -> Option<String> {
    if diff_phid.is_empty() {
        return None;
    }
    let buildable_form = format!(
        "api.token={}&constraints[objectPHIDs][0]={}",
        encode_segment(token),
        encode_segment(diff_phid)
    );
    let buildable_body =
        phabricator_post_conduit(host, "harbormaster.buildable.search", &buildable_form)
            .await
            .ok()?;
    let buildable_phid = serde_json::from_str::<Value>(&buildable_body)
        .ok()?
        .get("result")?
        .get("data")?
        .as_array()?
        .first()?
        .get("phid")?
        .as_str()?
        .to_owned();
    let build_form = format!(
        "api.token={}&constraints[buildables][0]={}",
        encode_segment(token),
        encode_segment(&buildable_phid)
    );
    phabricator_post_conduit(host, "harbormaster.build.search", &build_form)
        .await
        .ok()
}

pub(crate) async fn phabricator_inspect(
    host: &str,
    _repo: &str,
    pr: u64,
) -> Result<PrLiveObservation, String> {
    let eff = effective_host(ForgeKind::Phabricator, host);
    let token = phabricator_token(&eff).ok_or(
        "Phabricator/Phorge requires CONDUIT_TOKEN or PHABRICATOR_TOKEN and PHABRICATOR_HOST / VAPOR_FORGE_HOSTS",
    )?;
    let form = format!(
        "api.token={}&constraints[ids][0]={pr}&attachments[reviewers]=1",
        encode_segment(&token)
    );
    let rev_json = phabricator_post_conduit(&eff, "differential.revision.search", &form).await?;
    let diff_phid = parse_phabricator_revision_landing_view(&rev_json)
        .map(|v| v.head_sha)
        .unwrap_or_default();
    let builds_json = phabricator_fetch_builds_for_diff(&eff, &token, &diff_phid).await;
    parse_phabricator_revision_observation(&eff, &rev_json, builds_json.as_deref())
}

// ---------------------------------------------------------------------------
// Tangled (tangled.org / ATProto) parsers & operations
// ---------------------------------------------------------------------------

pub(crate) fn parse_tangled_pr_landing_view(raw: &str) -> Result<PrView, String> {
    let v: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid Tangled pull request JSON: {e}"))?;
    let pull = if v["pull"].is_object() {
        &v["pull"]
    } else {
        &v
    };
    let state = match pull["state"]
        .as_str()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "open" => PrState::Open,
        "merged" => PrState::Merged,
        "closed" => PrState::Closed,
        other => return Err(format!("unexpected Tangled PR state `{other}`")),
    };
    let draft = pull["draft"].as_bool().unwrap_or(false);
    let head_sha = sanitize_commit_ref(
        pull["headSha"]
            .as_str()
            .or_else(|| pull["head"]["sha"].as_str())
            .or_else(|| pull["source"]["sha"].as_str())
            .unwrap_or(""),
    );
    let conflicting = pull["conflicting"].as_bool().unwrap_or(false)
        || pull["mergeable"].as_bool() == Some(false);
    Ok(PrView {
        state,
        draft,
        head_sha,
        labels: Vec::new(),
        auto_merge: false,
        conflicting,
    })
}

pub(crate) fn parse_tangled_pr_observation(raw: &str) -> Result<PrLiveObservation, String> {
    let view = parse_tangled_pr_landing_view(raw)?;
    let v: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid Tangled pull request JSON: {e}"))?;
    let pull = if v["pull"].is_object() {
        &v["pull"]
    } else {
        &v
    };
    let pr_author = pull["author"]["handle"]
        .as_str()
        .or_else(|| pull["author"].as_str())
        .unwrap_or("");
    let updated_at_secs = pull["updatedAt"]
        .as_str()
        .or_else(|| pull["updated_at"].as_str())
        .or_else(|| pull["createdAt"].as_str())
        .and_then(parse_rfc3339_secs)
        .unwrap_or(0);
    let failed_check = pull["checks"].as_array().and_then(|arr| {
        arr.iter().find_map(|c| {
            let status = c["status"].as_str().unwrap_or("").to_ascii_lowercase();
            matches!(status.as_str(), "failed" | "failure" | "error")
                .then(|| c["name"].as_str().unwrap_or("spindle").to_owned())
        })
    });
    let mut latest_external_activity_at: Option<u64> = None;
    let mut latest_external_author: Option<String> = None;
    if let Some(comments) = pull["comments"].as_array() {
        for c in comments {
            let author = c["author"]["handle"]
                .as_str()
                .or_else(|| c["author"].as_str())
                .unwrap_or("");
            if author.is_empty() || author.eq_ignore_ascii_case(pr_author) {
                continue;
            }
            let Some(ts) = c["createdAt"]
                .as_str()
                .or_else(|| c["created_at"].as_str())
                .and_then(parse_rfc3339_secs)
            else {
                continue;
            };
            if latest_external_activity_at.is_none_or(|prev| ts > prev) {
                latest_external_activity_at = Some(ts);
                latest_external_author = Some(author.to_owned());
            }
        }
    }
    Ok(PrLiveObservation {
        state: view.state,
        is_draft: view.draft,
        head_sha: view.head_sha,
        conflicting: view.conflicting,
        failed_check,
        latest_external_activity_at,
        latest_external_author,
        latest_external_excerpt: None,
        updated_at_secs,
    })
}

pub(crate) fn parse_tangled_checks(raw: &str) -> Result<Vec<Check>, String> {
    let v: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid Tangled pull request JSON: {e}"))?;
    let pull = if v["pull"].is_object() {
        &v["pull"]
    } else {
        &v
    };
    let items = pull["checks"].as_array().cloned().unwrap_or_default();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let name = item["name"].as_str().unwrap_or("spindle").to_owned();
        let status = item["status"].as_str().unwrap_or("").to_ascii_lowercase();
        let bucket = match status.as_str() {
            "passed" | "pass" | "success" | "succeeded" => Bucket::Pass,
            "failed" | "failure" | "error" => Bucket::Fail,
            "cancelled" | "canceled" => Bucket::Cancel,
            "skipped" => Bucket::Skipping,
            _ => Bucket::Pending,
        };
        let link = item["url"].as_str().unwrap_or("").to_owned();
        out.push(Check {
            name,
            bucket,
            workflow: "spindle".to_owned(),
            link,
        });
    }
    Ok(out)
}

async fn tangled_fetch_pull_json(host: &str, repo: &str, pr: u64) -> Result<String, String> {
    let eff = effective_host(ForgeKind::Tangled, host);
    let headers = tangled_headers(&eff);
    let xrpc_path = format!(
        "/xrpc/sh.tangled.repo.pull.get?repo={}&id={pr}",
        encode_segment(repo)
    );
    let (status, body) = https_request(&eff, "GET", &xrpc_path, &headers, None).await?;
    if (200..300).contains(&status) {
        return Ok(body);
    }
    Err(format!("Tangled API {xrpc_path} returned HTTP {status}"))
}

pub(crate) async fn tangled_inspect(
    host: &str,
    repo: &str,
    pr: u64,
) -> Result<PrLiveObservation, String> {
    let body = tangled_fetch_pull_json(host, repo, pr).await?;
    parse_tangled_pr_observation(&body)
}

// ---------------------------------------------------------------------------
// AWS CodeCommit (`aws codecommit` CLI) parsers & operations
// ---------------------------------------------------------------------------

fn codecommit_region_and_name(repo: &str) -> (Option<&str>, &str) {
    match repo.split_once('/') {
        Some((region, name)) => (Some(region), name),
        None => (None, repo),
    }
}

fn parse_aws_timestamp(v: &Value) -> Option<u64> {
    if let Some(secs) = v.as_u64() {
        return Some(secs);
    }
    if let Some(f) = v.as_f64()
        && f >= 0.0
    {
        return Some(f as u64);
    }
    v.as_str().and_then(parse_rfc3339_secs)
}

pub(crate) fn parse_codecommit_pr_landing_view(raw: &str) -> Result<PrView, String> {
    let v: Value = serde_json::from_str(raw)
        .map_err(|e| format!("invalid AWS CodeCommit pull request JSON: {e}"))?;
    let pr = &v["pullRequest"];
    let target = &pr["pullRequestTargets"][0];
    let merged = target["mergeMetadata"]["isMerged"]
        .as_bool()
        .unwrap_or(false);
    let state = if merged {
        PrState::Merged
    } else {
        match pr["pullRequestStatus"].as_str().unwrap_or("") {
            "OPEN" => PrState::Open,
            "CLOSED" => PrState::Closed,
            other => return Err(format!("unexpected AWS CodeCommit PR status `{other}`")),
        }
    };
    let head_sha = sanitize_commit_ref(target["sourceCommit"].as_str().unwrap_or(""));
    Ok(PrView {
        state,
        draft: false,
        head_sha,
        labels: Vec::new(),
        auto_merge: false,
        conflicting: false,
    })
}

pub(crate) fn parse_codecommit_pr_observation(
    pr_json: &str,
    comments_json: Option<&str>,
) -> Result<PrLiveObservation, String> {
    let view = parse_codecommit_pr_landing_view(pr_json)?;
    let v: Value = serde_json::from_str(pr_json)
        .map_err(|e| format!("invalid AWS CodeCommit pull request JSON: {e}"))?;
    let pr = &v["pullRequest"];
    let pr_author = pr["authorArn"].as_str().unwrap_or("");
    let updated_at_secs = parse_aws_timestamp(&pr["lastActivityDate"])
        .or_else(|| parse_aws_timestamp(&pr["creationDate"]))
        .unwrap_or(0);
    let mut latest_external_activity_at: Option<u64> = None;
    let mut latest_external_author: Option<String> = None;
    if let Some(cjson) = comments_json
        && let Ok(cv) = serde_json::from_str::<Value>(cjson)
        && let Some(groups) = cv["commentsForPullRequestData"].as_array()
    {
        for group in groups {
            if let Some(comments) = group["comments"].as_array() {
                for comment in comments {
                    let arn = comment["authorArn"].as_str().unwrap_or("");
                    if arn.is_empty() || arn.eq_ignore_ascii_case(pr_author) {
                        continue;
                    }
                    let Some(ts) = parse_aws_timestamp(&comment["creationDate"]) else {
                        continue;
                    };
                    if latest_external_activity_at.is_none_or(|prev| ts > prev) {
                        latest_external_activity_at = Some(ts);
                        let short = arn.rsplit('/').next().unwrap_or(arn);
                        latest_external_author = Some(short.to_owned());
                    }
                }
            }
        }
    }
    Ok(PrLiveObservation {
        state: view.state,
        is_draft: false,
        head_sha: view.head_sha,
        conflicting: false,
        failed_check: None,
        latest_external_activity_at,
        latest_external_author,
        latest_external_excerpt: None,
        updated_at_secs,
    })
}

pub(crate) async fn codecommit_inspect(repo: &str, pr: u64) -> Result<PrLiveObservation, String> {
    let (region, _name) = codecommit_region_and_name(repo);
    let id = pr.to_string();
    let mut args = vec![
        "codecommit",
        "get-pull-request",
        "--pull-request-id",
        &id,
        "--output",
        "json",
    ];
    if let Some(r) = region {
        args.extend(["--region", r]);
    }
    let pr_json = run_cli("aws", &args, &[], FORGE_HTTP_TIMEOUT).await?;
    let mut c_args = vec![
        "codecommit",
        "get-comments-for-pull-request",
        "--pull-request-id",
        &id,
        "--output",
        "json",
    ];
    if let Some(r) = region {
        c_args.extend(["--region", r]);
    }
    let comments_json = run_cli("aws", &c_args, &[], FORGE_HTTP_TIMEOUT).await.ok();
    parse_codecommit_pr_observation(&pr_json, comments_json.as_deref())
}

// ---------------------------------------------------------------------------
// Multi-forge landing helpers (checks, log tails, merge & recall)
// ---------------------------------------------------------------------------

pub(crate) async fn non_github_landing_pr(
    forge: ForgeKind,
    host: &str,
    repo: &str,
    pr: u64,
) -> Result<PrView, String> {
    match forge {
        ForgeKind::GitHub => Err("GitHub is handled by GhForge".into()),
        ForgeKind::GitLab => {
            let proj = encode_segment(repo);
            let body = gitlab_get(
                host,
                &format!("/api/v4/projects/{proj}/merge_requests/{pr}"),
            )
            .await?;
            parse_gitlab_mr_landing_view(&body)
        }
        ForgeKind::Bitbucket => {
            let api_host = bitbucket_api_host(host);
            let headers = bitbucket_headers(&api_host);
            let pr_path = if bitbucket_is_cloud(host) {
                format!("/2.0/repositories/{repo}/pullrequests/{pr}")
            } else {
                bitbucket_dc_paths(repo, pr)?.0
            };
            let (status, body) = https_request(&api_host, "GET", &pr_path, &headers, None).await?;
            if !(200..300).contains(&status) {
                return Err(format!("Bitbucket returned HTTP {status}"));
            }
            parse_bitbucket_pr_landing_view(&body)
        }
        ForgeKind::Forgejo => {
            let eff = effective_host(ForgeKind::Forgejo, host);
            let headers = forgejo_headers(&eff);
            let (status, body) = https_request(
                &eff,
                "GET",
                &format!("/api/v1/repos/{repo}/pulls/{pr}"),
                &headers,
                None,
            )
            .await?;
            if !(200..300).contains(&status) {
                return Err(format!("Forgejo returned HTTP {status}"));
            }
            parse_forgejo_pr_landing_view(&body)
        }
        ForgeKind::AzureDevOps => {
            let eff = effective_host(ForgeKind::AzureDevOps, host);
            let mut parts = repo.splitn(3, '/');
            let (org, project, name) = (
                parts.next().ok_or("invalid Azure DevOps repo")?,
                parts.next().ok_or("invalid Azure DevOps repo")?,
                parts.next().ok_or("invalid Azure DevOps repo")?,
            );
            let headers = azure_headers(&eff);
            let (status, body) = https_request(
                &eff,
                "GET",
                &format!("/{org}/{project}/_apis/git/repositories/{name}/pullrequests/{pr}?api-version=7.1"),
                &headers,
                None,
            )
            .await?;
            if !(200..300).contains(&status) {
                return Err(format!("Azure DevOps returned HTTP {status}"));
            }
            parse_azure_devops_pr_landing_view(&body)
        }
        ForgeKind::SourceHut => {
            let body = sourcehut_fetch_patchset_json(host, repo, pr).await?;
            parse_sourcehut_patchset_landing_view(&body)
        }
        ForgeKind::Gerrit => {
            let eff = effective_host(ForgeKind::Gerrit, host);
            let headers = gerrit_headers(&eff);
            let prefix = if headers.is_empty() { "" } else { "/a" };
            let (status, body) = https_request(
                &eff,
                "GET",
                &format!("{prefix}/changes/{pr}/detail?o=CURRENT_REVISION&o=LABELS"),
                &headers,
                None,
            )
            .await?;
            if !(200..300).contains(&status) {
                return Err(format!("Gerrit returned HTTP {status}"));
            }
            parse_gerrit_change_landing_view(&body)
        }
        ForgeKind::Phabricator => {
            let eff = effective_host(ForgeKind::Phabricator, host);
            let token = phabricator_token(&eff).ok_or(
                "Phabricator/Phorge requires CONDUIT_TOKEN or PHABRICATOR_TOKEN and PHABRICATOR_HOST / VAPOR_FORGE_HOSTS",
            )?;
            let form = format!(
                "api.token={}&constraints[ids][0]={pr}",
                encode_segment(&token)
            );
            let body =
                phabricator_post_conduit(&eff, "differential.revision.search", &form).await?;
            parse_phabricator_revision_landing_view(&body)
        }
        ForgeKind::Tangled => {
            let body = tangled_fetch_pull_json(host, repo, pr).await?;
            parse_tangled_pr_landing_view(&body)
        }
        ForgeKind::CodeCommit => {
            let (region, _name) = codecommit_region_and_name(repo);
            let id = pr.to_string();
            let mut args = vec![
                "codecommit",
                "get-pull-request",
                "--pull-request-id",
                &id,
                "--output",
                "json",
            ];
            if let Some(r) = region {
                args.extend(["--region", r]);
            }
            let body = run_cli("aws", &args, &[], FORGE_HTTP_TIMEOUT).await?;
            parse_codecommit_pr_landing_view(&body)
        }
    }
}

pub(crate) async fn non_github_landing_checks(
    forge: ForgeKind,
    host: &str,
    repo: &str,
    pr: u64,
) -> Result<Vec<Check>, String> {
    match forge {
        ForgeKind::GitHub => Err("GitHub is handled by GhForge".into()),
        ForgeKind::GitLab => {
            let proj = encode_segment(repo);
            let mr_body = gitlab_get(
                host,
                &format!("/api/v4/projects/{proj}/merge_requests/{pr}"),
            )
            .await?;
            let pid = serde_json::from_str::<Value>(&mr_body)
                .ok()
                .and_then(|v| v["head_pipeline"]["id"].as_u64());
            let Some(pid) = pid else {
                return Ok(Vec::new());
            };
            let jobs_body = gitlab_get(
                host,
                &format!("/api/v4/projects/{proj}/pipelines/{pid}/jobs?per_page=100"),
            )
            .await?;
            parse_gitlab_jobs_as_checks(&jobs_body)
        }
        ForgeKind::Bitbucket => {
            let api_host = bitbucket_api_host(host);
            let headers = bitbucket_headers(&api_host);
            let path = if bitbucket_is_cloud(host) {
                format!("/2.0/repositories/{repo}/pullrequests/{pr}/statuses?pagelen=50")
            } else {
                let view = non_github_landing_pr(ForgeKind::Bitbucket, host, repo, pr).await?;
                if view.head_sha.is_empty() {
                    return Ok(Vec::new());
                }
                format!(
                    "/rest/build-status/1.0/commits/{}",
                    encode_segment(&view.head_sha)
                )
            };
            let (status, body) = https_request(&api_host, "GET", &path, &headers, None).await?;
            if !(200..300).contains(&status) {
                return Err(format!("Bitbucket statuses returned HTTP {status}"));
            }
            parse_bitbucket_statuses_as_checks(&body)
        }
        ForgeKind::Forgejo => {
            let eff = effective_host(ForgeKind::Forgejo, host);
            let headers = forgejo_headers(&eff);
            let view = non_github_landing_pr(ForgeKind::Forgejo, host, repo, pr).await?;
            if view.head_sha.is_empty() {
                return Ok(Vec::new());
            }
            let (status, body) = https_request(
                &eff,
                "GET",
                &format!(
                    "/api/v1/repos/{repo}/commits/{}/status",
                    encode_segment(&view.head_sha)
                ),
                &headers,
                None,
            )
            .await?;
            if !(200..300).contains(&status) {
                return Err(format!("Forgejo commit status returned HTTP {status}"));
            }
            parse_forgejo_status_as_checks(&body)
        }
        ForgeKind::AzureDevOps => {
            let eff = effective_host(ForgeKind::AzureDevOps, host);
            let mut parts = repo.splitn(3, '/');
            let (org, project, name) = (
                parts.next().ok_or("invalid Azure DevOps repo")?,
                parts.next().ok_or("invalid Azure DevOps repo")?,
                parts.next().ok_or("invalid Azure DevOps repo")?,
            );
            let headers = azure_headers(&eff);
            let (status, body) = https_request(
                &eff,
                "GET",
                &format!("/{org}/{project}/_apis/git/repositories/{name}/pullrequests/{pr}/statuses?api-version=7.1"),
                &headers,
                None,
            )
            .await?;
            if !(200..300).contains(&status) {
                return Err(format!("Azure DevOps statuses returned HTTP {status}"));
            }
            parse_azure_devops_statuses_as_checks(&body)
        }
        ForgeKind::SourceHut => {
            // SourceHut patchsets are email-driven and not bound to a single repo build endpoint;
            // keep landing watch-only (`--no-merge`) without pulling unrelated builds.sr.ht jobs.
            Ok(Vec::new())
        }
        ForgeKind::Gerrit => {
            let eff = effective_host(ForgeKind::Gerrit, host);
            let headers = gerrit_headers(&eff);
            let prefix = if headers.is_empty() { "" } else { "/a" };
            let checks_raw = https_request(
                &eff,
                "GET",
                &format!("{prefix}/changes/{pr}/revisions/current/checks"),
                &headers,
                None,
            )
            .await
            .ok()
            .filter(|(s, _)| (200..300).contains(s))
            .map(|(_, b)| b);
            let detail_raw = https_request(
                &eff,
                "GET",
                &format!("{prefix}/changes/{pr}/detail?o=LABELS"),
                &headers,
                None,
            )
            .await
            .ok()
            .filter(|(s, _)| (200..300).contains(s))
            .map(|(_, b)| b);
            parse_gerrit_checks(checks_raw.as_deref(), detail_raw.as_deref())
        }
        ForgeKind::Phabricator => {
            let eff = effective_host(ForgeKind::Phabricator, host);
            let Some(token) = phabricator_token(&eff) else {
                return Ok(Vec::new());
            };
            let view = non_github_landing_pr(ForgeKind::Phabricator, &eff, repo, pr).await?;
            let Some(body) = phabricator_fetch_builds_for_diff(&eff, &token, &view.head_sha).await
            else {
                return Ok(Vec::new());
            };
            parse_phabricator_harbormaster_checks(&eff, &body)
        }
        ForgeKind::Tangled => {
            let body = tangled_fetch_pull_json(host, repo, pr).await?;
            parse_tangled_checks(&body)
        }
        ForgeKind::CodeCommit => {
            let (region, _name) = codecommit_region_and_name(repo);
            let id = pr.to_string();
            let mut pr_args = vec![
                "codecommit",
                "get-pull-request",
                "--pull-request-id",
                &id,
                "--output",
                "json",
            ];
            if let Some(r) = region {
                pr_args.extend(["--region", r]);
            }
            let pr_body = run_cli("aws", &pr_args, &[], FORGE_HTTP_TIMEOUT).await?;
            let rev_id = serde_json::from_str::<Value>(&pr_body)
                .ok()
                .and_then(|v| v["pullRequest"]["revisionId"].as_str().map(str::to_owned))
                .unwrap_or_default();
            if rev_id.is_empty() {
                return Ok(Vec::new());
            }
            let mut eval_args = vec![
                "codecommit",
                "evaluate-pull-request-approval-rules",
                "--pull-request-id",
                &id,
                "--revision-id",
                &rev_id,
                "--output",
                "json",
            ];
            if let Some(r) = region {
                eval_args.extend(["--region", r]);
            }
            let eval_body = run_cli("aws", &eval_args, &[], FORGE_HTTP_TIMEOUT).await?;
            let approved = serde_json::from_str::<Value>(&eval_body)
                .ok()
                .and_then(|v| v["evaluation"]["approved"].as_bool())
                .unwrap_or(false);
            Ok(vec![Check {
                name: "approval-rules".to_owned(),
                bucket: if approved {
                    Bucket::Pass
                } else {
                    Bucket::Pending
                },
                workflow: "codecommit".to_owned(),
                link: canonical_change_request_url(ForgeKind::CodeCommit, host, repo, pr),
            }])
        }
    }
}

pub(crate) fn gitlab_merge_squash(method: vapor_proto::MergeMethod) -> bool {
    matches!(method, vapor_proto::MergeMethod::Squash)
}

pub(crate) fn bitbucket_cloud_merge_strategy(method: vapor_proto::MergeMethod) -> &'static str {
    match method {
        vapor_proto::MergeMethod::Squash => "squash",
        vapor_proto::MergeMethod::Merge => "merge_commit",
        vapor_proto::MergeMethod::Rebase => "fast_forward",
    }
}

pub(crate) fn forgejo_merge_do(method: vapor_proto::MergeMethod) -> &'static str {
    match method {
        vapor_proto::MergeMethod::Squash => "squash",
        vapor_proto::MergeMethod::Merge => "merge",
        vapor_proto::MergeMethod::Rebase => "rebase",
    }
}

pub(crate) fn azure_merge_strategy(method: vapor_proto::MergeMethod) -> &'static str {
    match method {
        vapor_proto::MergeMethod::Squash => "squash",
        vapor_proto::MergeMethod::Merge => "noFastForward",
        vapor_proto::MergeMethod::Rebase => "rebase",
    }
}

pub(crate) fn codecommit_merge_subcommand(method: vapor_proto::MergeMethod) -> &'static str {
    match method {
        vapor_proto::MergeMethod::Squash => "merge-pull-request-by-squash",
        vapor_proto::MergeMethod::Merge => "merge-pull-request-by-three-way",
        vapor_proto::MergeMethod::Rebase => "merge-pull-request-by-fast-forward",
    }
}

pub(crate) async fn non_github_queue_merge(
    forge: ForgeKind,
    host: &str,
    repo: &str,
    pr: u64,
    sha: &str,
    method: vapor_proto::MergeMethod,
) -> Result<(), (bool, String)> {
    // Err((refused, reason)): refused = true means forge explicitly rejected (no merge queued).
    match forge {
        ForgeKind::GitHub => Err((true, "GitHub is handled by GhForge".into())),
        ForgeKind::GitLab => {
            let eff = effective_host(ForgeKind::GitLab, host);
            let proj = encode_segment(repo);
            let headers = gitlab_headers(&eff);
            let payload = serde_json::json!({
                "squash": gitlab_merge_squash(method),
                "merge_when_pipeline_succeeds": true,
                "sha": sha,
            })
            .to_string();
            let (status, body) = https_request(
                &eff,
                "PUT",
                &format!("/api/v4/projects/{proj}/merge_requests/{pr}/merge"),
                &headers,
                Some(payload.as_bytes()),
            )
            .await
            .map_err(|e| (false, e))?;
            if (200..300).contains(&status) {
                Ok(())
            } else {
                Err((true, format!("GitLab merge returned HTTP {status}: {body}")))
            }
        }
        ForgeKind::Bitbucket => {
            let api_host = bitbucket_api_host(host);
            let headers = bitbucket_headers(&api_host);
            // Re-verify head commit SHA before merging because Bitbucket Cloud lacks match-head-commit.
            let current = non_github_landing_pr(ForgeKind::Bitbucket, host, repo, pr)
                .await
                .map_err(|e| (false, e))?;
            if !sha.is_empty() && !current.head_sha.is_empty() && current.head_sha != sha {
                return Err((
                    true,
                    format!(
                        "Bitbucket PR head moved from {} to {} before merge",
                        sha, current.head_sha
                    ),
                ));
            }
            let (path, payload) = if bitbucket_is_cloud(host) {
                (
                    format!("/2.0/repositories/{repo}/pullrequests/{pr}/merge"),
                    serde_json::json!({
                        "merge_strategy": bitbucket_cloud_merge_strategy(method),
                        "close_source_branch": true,
                    })
                    .to_string(),
                )
            } else {
                let (base, _) = bitbucket_dc_paths(repo, pr).map_err(|e| (true, e))?;
                (
                    format!("{base}/merge"),
                    serde_json::json!({ "version": 0 }).to_string(),
                )
            };
            let (status, body) =
                https_request(&api_host, "POST", &path, &headers, Some(payload.as_bytes()))
                    .await
                    .map_err(|e| (false, e))?;
            if (200..300).contains(&status) {
                Ok(())
            } else {
                Err((
                    true,
                    format!("Bitbucket merge returned HTTP {status}: {body}"),
                ))
            }
        }
        ForgeKind::Forgejo => {
            let eff = effective_host(ForgeKind::Forgejo, host);
            let headers = forgejo_headers(&eff);
            let payload = serde_json::json!({
                "Do": forgejo_merge_do(method),
                "head_commit_id": sha,
                "delete_branch_after_merge": true,
            })
            .to_string();
            let (status, body) = https_request(
                &eff,
                "POST",
                &format!("/api/v1/repos/{repo}/pulls/{pr}/merge"),
                &headers,
                Some(payload.as_bytes()),
            )
            .await
            .map_err(|e| (false, e))?;
            if (200..300).contains(&status) {
                Ok(())
            } else {
                Err((
                    true,
                    format!("Forgejo merge returned HTTP {status}: {body}"),
                ))
            }
        }
        ForgeKind::AzureDevOps => {
            let eff = effective_host(ForgeKind::AzureDevOps, host);
            let mut parts = repo.splitn(3, '/');
            let (org, project, name) = (
                parts
                    .next()
                    .ok_or((true, "invalid Azure DevOps repo".into()))?,
                parts
                    .next()
                    .ok_or((true, "invalid Azure DevOps repo".into()))?,
                parts
                    .next()
                    .ok_or((true, "invalid Azure DevOps repo".into()))?,
            );
            let headers = azure_headers(&eff);
            // Fetch creator id so autoCompleteSetBy can be set cleanly.
            let pr_path = format!(
                "/{org}/{project}/_apis/git/repositories/{name}/pullrequests/{pr}?api-version=7.1"
            );
            let (get_status, pr_body) = https_request(&eff, "GET", &pr_path, &headers, None)
                .await
                .map_err(|e| (false, e))?;
            if !(200..300).contains(&get_status) {
                return Err((
                    true,
                    format!("Azure DevOps PR read returned HTTP {get_status}"),
                ));
            }
            let creator_id = serde_json::from_str::<Value>(&pr_body)
                .ok()
                .and_then(|v| v["createdBy"]["id"].as_str().map(str::to_owned))
                .ok_or((true, "Azure DevOps PR missing createdBy.id".into()))?;
            let payload = serde_json::json!({
                "autoCompleteSetBy": { "id": creator_id },
                "completionOptions": {
                    "mergeStrategy": azure_merge_strategy(method),
                    "deleteSourceBranch": true,
                }
            })
            .to_string();
            let (status, body) =
                https_request(&eff, "PATCH", &pr_path, &headers, Some(payload.as_bytes()))
                    .await
                    .map_err(|e| (false, e))?;
            if (200..300).contains(&status) {
                Ok(())
            } else {
                Err((
                    true,
                    format!("Azure DevOps auto-complete returned HTTP {status}: {body}"),
                ))
            }
        }
        ForgeKind::Gerrit => {
            let eff = effective_host(ForgeKind::Gerrit, host);
            let headers = gerrit_headers(&eff);
            let prefix = if headers.is_empty() { "" } else { "/a" };
            let clean_sha = sanitize_commit_ref(sha);
            if clean_sha.is_empty() {
                return Err((true, "Gerrit submit requires a verified revision SHA".into()));
            }
            let (status, body) = https_request(
                &eff,
                "POST",
                &format!(
                    "{prefix}/changes/{pr}/revisions/{}/submit",
                    encode_segment(&clean_sha)
                ),
                &headers,
                Some(b"{}"),
            )
            .await
            .map_err(|e| (false, e))?;
            if (200..300).contains(&status) {
                Ok(())
            } else {
                Err((true, format!("Gerrit submit returned HTTP {status}: {body}")))
            }
        }
        ForgeKind::CodeCommit => {
            let clean_sha = sanitize_commit_ref(sha);
            if clean_sha.is_empty() || clean_sha.starts_with('-') {
                return Err((true, "CodeCommit merge requires a valid commit SHA".into()));
            }
            let (region, name) = codecommit_region_and_name(repo);
            let id = pr.to_string();
            let mut args = vec![
                "codecommit",
                codecommit_merge_subcommand(method),
                "--pull-request-id",
                &id,
                "--repository-name",
                name,
                "--source-commit-id",
                &clean_sha,
                "--output",
                "json",
            ];
            if let Some(r) = region {
                args.extend(["--region", r]);
            }
            run_cli("aws", &args, &[], FORGE_HTTP_TIMEOUT)
                .await
                .map(|_| ())
                .map_err(|e| (true, e))
        }
        ForgeKind::SourceHut => Err((
            true,
            "SourceHut uses email patchsets; apply locally with `hut lists patchset apply` or `git am`".into(),
        )),
        ForgeKind::Phabricator => Err((
            true,
            "Phabricator/Phorge revisions are landed locally via `arc land`".into(),
        )),
        ForgeKind::Tangled => Err((
            true,
            "Tangled pull requests are merged on the knot or web UI".into(),
        )),
    }
}

pub(crate) async fn non_github_recall_merge(
    forge: ForgeKind,
    host: &str,
    repo: &str,
    pr: u64,
) -> Result<(), String> {
    match forge {
        ForgeKind::GitHub => Err("GitHub is handled by GhForge".into()),
        ForgeKind::GitLab => {
            let eff = effective_host(ForgeKind::GitLab, host);
            let proj = encode_segment(repo);
            let headers = gitlab_headers(&eff);
            let (status, _) = https_request(
                &eff,
                "POST",
                &format!("/api/v4/projects/{proj}/merge_requests/{pr}/cancel_merge_when_pipeline_succeeds"),
                &headers,
                None,
            )
            .await?;
            if (200..300).contains(&status) {
                Ok(())
            } else {
                Err(format!("GitLab cancel auto-merge returned HTTP {status}"))
            }
        }
        ForgeKind::AzureDevOps => {
            let eff = effective_host(ForgeKind::AzureDevOps, host);
            let mut parts = repo.splitn(3, '/');
            let (org, project, name) = (
                parts.next().ok_or("invalid Azure DevOps repo")?,
                parts.next().ok_or("invalid Azure DevOps repo")?,
                parts.next().ok_or("invalid Azure DevOps repo")?,
            );
            let headers = azure_headers(&eff);
            let pr_path = format!(
                "/{org}/{project}/_apis/git/repositories/{name}/pullrequests/{pr}?api-version=7.1"
            );
            let payload = serde_json::json!({ "autoCompleteSetBy": null }).to_string();
            let (status, _) =
                https_request(&eff, "PATCH", &pr_path, &headers, Some(payload.as_bytes())).await?;
            if (200..300).contains(&status) {
                Ok(())
            } else {
                Err(format!("Azure DevOps recall returned HTTP {status}"))
            }
        }
        ForgeKind::Bitbucket
        | ForgeKind::Forgejo
        | ForgeKind::SourceHut
        | ForgeKind::Gerrit
        | ForgeKind::Phabricator
        | ForgeKind::Tangled
        | ForgeKind::CodeCommit => {
            // Direct-merge or local-apply forges hold no queued auto-merge to withdraw.
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gitlab_mr_jobs_notes_and_search_results() {
        let mr = r#"{
            "state": "opened",
            "draft": false,
            "sha": "abc1234deadbeef",
            "labels": ["ci"],
            "has_conflicts": false,
            "merge_when_pipeline_succeeds": true,
            "updated_at": "2026-12-11T05:00:00Z",
            "author": {"username": "alice"},
            "head_pipeline": {"id": 99, "status": "failed"}
        }"#;
        let notes = r#"[
            {"system": true, "author": {"username": "bob"}, "created_at": "2026-12-11T06:00:00Z"},
            {"system": false, "author": {"username": "carol"}, "created_at": "2026-12-11T05:30:00Z"}
        ]"#;
        let jobs = r#"[
            {"name": "clippy", "stage": "lint", "status": "success", "web_url": "https://gitlab.com/g/p/-/jobs/1"},
            {"name": "unit-tests", "stage": "test", "status": "failed", "allow_failure": false, "web_url": "https://gitlab.com/g/p/-/jobs/2"}
        ]"#;
        let view = parse_gitlab_mr_landing_view(mr).unwrap();
        assert_eq!(view.state, PrState::Open);
        assert!(view.auto_merge);
        assert_eq!(view.head_sha, "abc1234deadbeef");

        let checks = parse_gitlab_jobs_as_checks(jobs).unwrap();
        assert_eq!(checks.len(), 2);
        assert_eq!(checks[0].bucket, Bucket::Pass);
        assert_eq!(checks[1].bucket, Bucket::Fail);

        let obs = parse_gitlab_mr_observation(mr, Some(notes), Some(jobs)).unwrap();
        assert_eq!(obs.failed_check.as_deref(), Some("unit-tests"));
        assert_eq!(obs.latest_external_author.as_deref(), Some("carol"));

        let search = r#"[{"web_url": "https://gitlab.com/acme/sub/api/-/merge_requests/14", "draft": false}]"#;
        let found =
            parse_gitlab_search_results("gitlab.com", search, TrackedPrKind::Internal).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].repo, "acme/sub/api");
        assert_eq!(found[0].pr, 14);
    }

    #[test]
    fn parses_bitbucket_forgejo_and_azure_devops_payloads() {
        let bb_pr = r#"{
            "state": "OPEN",
            "draft": false,
            "updated_on": "2026-12-11T04:00:00Z",
            "author": {"nickname": "alice"},
            "source": {"commit": {"hash": "11223344"}}
        }"#;
        let bb_statuses = r#"{"values":[{"name":"pipelines","state":"FAILED","url":"https://bitbucket.org/a/b/pipelines/1"}]}"#;
        let bb_obs = parse_bitbucket_pr_observation(bb_pr, None, Some(bb_statuses)).unwrap();
        assert_eq!(bb_obs.state, PrState::Open);
        assert_eq!(bb_obs.failed_check.as_deref(), Some("pipelines"));

        let fj_pr = r#"{
            "state": "open",
            "merged": false,
            "draft": false,
            "mergeable": false,
            "updated_at": "2026-12-11T04:00:00Z",
            "user": {"login": "alice"},
            "head": {"sha": "deadbeef1234"}
        }"#;
        let fj_obs = parse_forgejo_pr_observation(fj_pr, None, None).unwrap();
        assert!(fj_obs.conflicting);
        assert_eq!(fj_obs.head_sha, "deadbeef1234");

        let ado_pr = r#"{
            "status": "active",
            "isDraft": false,
            "mergeStatus": "conflicts",
            "autoCompleteSetBy": {"id": "user-1"},
            "creationDate": "2026-12-11T04:00:00Z",
            "createdBy": {"uniqueName": "alice@example.com"},
            "lastMergeSourceCommit": {"commitId": "cafe0123"}
        }"#;
        let ado_view = parse_azure_devops_pr_landing_view(ado_pr).unwrap();
        assert!(ado_view.auto_merge);
        assert!(ado_view.conflicting);
        assert_eq!(ado_view.head_sha, "cafe0123");
    }

    #[test]
    fn canonical_url_helper_is_reexported_and_valid() {
        assert_eq!(
            canonical_change_request_url(ForgeKind::GitLab, "git.corp.example", "a/b/c", 7),
            "https://git.corp.example/a/b/c/-/merge_requests/7"
        );
    }

    #[test]
    fn parses_sourcehut_gerrit_phabricator_tangled_and_codecommit_payloads() {
        let srht = r#"{
            "data": {
                "user": {
                    "list": {
                        "patchset": {
                            "id": 54321,
                            "status": "NEEDS_REVISION",
                            "updated": "2026-12-11T05:00:00Z",
                            "patches": [{"commit": "deadbeef01"}]
                        }
                    }
                }
            }
        }"#;
        let srht_builds = r#"{
            "data": {
                "jobs": {
                    "results": [
                        {"id": 91, "status": "FAILED", "note": "alpine-x86_64", "owner": {"canonicalName": "~alice"}}
                    ]
                }
            }
        }"#;
        let srht_obs = parse_sourcehut_patchset_observation(srht, Some(srht_builds)).unwrap();
        assert_eq!(srht_obs.state, PrState::Open);
        assert_eq!(srht_obs.head_sha, "deadbeef01");
        assert_eq!(srht_obs.failed_check.as_deref(), Some("alpine-x86_64"));
        assert_eq!(
            srht_obs.latest_external_author.as_deref(),
            Some("maintainer")
        );

        let gerrit = ")]}'\n{\"status\":\"NEW\",\"work_in_progress\":false,\"current_revision\":\"aabbccdd\",\"mergeable\":false,\"updated\":\"2026-12-11 04:00:00.000000000\",\"owner\":{\"_account_id\":1,\"username\":\"alice\"},\"labels\":{\"Verified\":{\"rejected\":{\"_account_id\":2}}},\"messages\":[{\"author\":{\"_account_id\":2,\"username\":\"bob\"},\"date\":\"2026-12-11 04:15:00.000000000\"}]}";
        let gerrit_obs = parse_gerrit_change_observation(gerrit, None).unwrap();
        assert_eq!(gerrit_obs.state, PrState::Open);
        assert!(gerrit_obs.conflicting);
        assert_eq!(gerrit_obs.failed_check.as_deref(), Some("Verified"));
        assert_eq!(gerrit_obs.latest_external_author.as_deref(), Some("bob"));

        let phab = r#"{
            "result": {
                "data": [{
                    "id": 48210,
                    "fields": {
                        "status": {"value": "needs-revision"},
                        "diffPHID": "PHID-DIFF-1234",
                        "dateModified": 1797000000
                    },
                    "attachments": {
                        "reviewers": {
                            "reviewers": [{"reviewerPHID": "PHID-USER-9", "status": "rejected"}]
                        }
                    }
                }]
            }
        }"#;
        let phab_obs =
            parse_phabricator_revision_observation("reviews.freebsd.org", phab, None).unwrap();
        assert_eq!(phab_obs.state, PrState::Open);
        assert_eq!(phab_obs.head_sha, "PHID-DIFF-1234");
        assert_eq!(
            phab_obs.latest_external_author.as_deref(),
            Some("PHID-USER-9")
        );

        let hm_builds = r#"{"result":{"data":[{"id":77,"fields":{"name":"ci-linux","buildStatus":{"value":"passed"}}}]}}"#;
        let hm_checks =
            parse_phabricator_harbormaster_checks("reviews.freebsd.org", hm_builds).unwrap();
        assert_eq!(hm_checks.len(), 1);
        assert_eq!(hm_checks[0].link, "https://reviews.freebsd.org/B77");

        let tangled = r#"{
            "pull": {
                "state": "open",
                "draft": false,
                "headSha": "feed1234",
                "updatedAt": "2026-12-11T05:00:00Z",
                "author": {"handle": "alice.bsky.social"},
                "checks": [{"name": "spindle-ci", "status": "failed"}],
                "comments": [{"author": {"handle": "bob.bsky.social"}, "createdAt": "2026-12-11T05:10:00Z"}]
            }
        }"#;
        let tangled_obs = parse_tangled_pr_observation(tangled).unwrap();
        assert_eq!(tangled_obs.head_sha, "feed1234");
        assert_eq!(tangled_obs.failed_check.as_deref(), Some("spindle-ci"));
        assert_eq!(
            tangled_obs.latest_external_author.as_deref(),
            Some("bob.bsky.social")
        );
        let tangled_checks = parse_tangled_checks(tangled).unwrap();
        assert_eq!(tangled_checks.len(), 1);
        assert_eq!(tangled_checks[0].bucket, Bucket::Fail);

        let aws = r#"{
            "pullRequest": {
                "pullRequestStatus": "CLOSED",
                "authorArn": "arn:aws:iam::123456789012:user/alice",
                "lastActivityDate": 1797000500,
                "pullRequestTargets": [{
                    "sourceCommit": "1234abcd",
                    "mergeMetadata": {"isMerged": true}
                }]
            }
        }"#;
        let aws_obs = parse_codecommit_pr_observation(aws, None).unwrap();
        assert_eq!(aws_obs.state, PrState::Merged);
        assert_eq!(aws_obs.head_sha, "1234abcd");
    }

    #[test]
    fn ssrf_ip_filter_ambient_token_host_scoping_and_rfc3339_offsets() {
        use std::net::IpAddr;
        for blocked in [
            "127.0.0.1",
            "10.0.0.1",
            "169.254.169.254",
            "172.16.0.5",
            "192.168.1.1",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fe80::1",
            "fc00::1",
            "::ffff:127.0.0.1",
        ] {
            let ip: IpAddr = blocked.parse().unwrap();
            assert!(is_disallowed_forge_ip(ip), "expected blocked IP {blocked}");
        }
        assert!(!is_disallowed_forge_ip("140.82.121.4".parse().unwrap()));
        assert!(!is_disallowed_forge_ip(
            "2606:50c0:8000::153".parse().unwrap()
        ));

        // Ambient tokens must only go to canonical SaaS hosts (unless explicitly allowlisted).
        assert!(host_allows_ambient_token(ForgeKind::GitLab, "gitlab.com"));
        assert!(!host_allows_ambient_token(
            ForgeKind::GitLab,
            "attacker.example"
        ));
        assert!(host_allows_ambient_token(
            ForgeKind::Gerrit,
            "go-review.googlesource.com"
        ));
        assert!(!host_allows_ambient_token(
            ForgeKind::Gerrit,
            "evil.example"
        ));
        assert!(!host_allows_ambient_token(
            ForgeKind::Phabricator,
            "evil.example"
        ));

        // RFC 3339 timezone offset conversion to UTC.
        let utc = parse_rfc3339_secs("2026-12-11T05:00:00Z").unwrap();
        let plus_two = parse_rfc3339_secs("2026-12-11T07:00:00+02:00").unwrap();
        let minus_five = parse_rfc3339_secs("2026-12-11T00:00:00-05:00").unwrap();
        assert_eq!(utc, plus_two);
        assert_eq!(utc, minus_five);

        // Bitbucket Data Center JSON fields (fromRef.latestCommit + properties.mergeResult.conflicted).
        let dc_pr = r#"{
            "state": "OPEN",
            "fromRef": {"latestCommit": "abcdef012345"},
            "properties": {"mergeResult": {"conflicted": true}}
        }"#;
        let dc_view = parse_bitbucket_pr_landing_view(dc_pr).unwrap();
        assert_eq!(dc_view.head_sha, "abcdef012345");
        assert!(dc_view.conflicting);
    }

    #[test]
    fn non_github_merge_method_mappings_cover_all_three_strategies() {
        use vapor_proto::MergeMethod;
        assert!(gitlab_merge_squash(MergeMethod::Squash));
        assert!(!gitlab_merge_squash(MergeMethod::Merge));
        assert!(!gitlab_merge_squash(MergeMethod::Rebase));

        assert_eq!(
            bitbucket_cloud_merge_strategy(MergeMethod::Squash),
            "squash"
        );
        assert_eq!(
            bitbucket_cloud_merge_strategy(MergeMethod::Merge),
            "merge_commit"
        );
        assert_eq!(
            bitbucket_cloud_merge_strategy(MergeMethod::Rebase),
            "fast_forward"
        );

        assert_eq!(forgejo_merge_do(MergeMethod::Squash), "squash");
        assert_eq!(forgejo_merge_do(MergeMethod::Merge), "merge");
        assert_eq!(forgejo_merge_do(MergeMethod::Rebase), "rebase");

        assert_eq!(azure_merge_strategy(MergeMethod::Squash), "squash");
        assert_eq!(azure_merge_strategy(MergeMethod::Merge), "noFastForward");
        assert_eq!(azure_merge_strategy(MergeMethod::Rebase), "rebase");

        assert_eq!(
            codecommit_merge_subcommand(MergeMethod::Squash),
            "merge-pull-request-by-squash"
        );
        assert_eq!(
            codecommit_merge_subcommand(MergeMethod::Merge),
            "merge-pull-request-by-three-way"
        );
        assert_eq!(
            codecommit_merge_subcommand(MergeMethod::Rebase),
            "merge-pull-request-by-fast-forward"
        );
    }

    fn vcr_fixture_path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/vcr")
            .join(format!("{name}.json"))
    }

    async fn run_with_vcr_mode<F, T>(
        name: &str,
        mode: vapor_test_support::vcr::VcrMode,
        cassette_json: &str,
        output_path: &std::path::Path,
        f: F,
    ) -> T
    where
        F: std::future::Future<Output = T>,
    {
        use std::sync::{Arc, Mutex};
        use vapor_test_support::vcr::{CassettePlayer, CassetteRecorder, VcrMode};

        let session = match mode {
            VcrMode::Replay => vcr_hook::Session::Replay(
                CassettePlayer::from_json_str(cassette_json).expect("valid VCR cassette"),
            ),
            VcrMode::Record => vcr_hook::Session::Record(CassetteRecorder::new(name)),
        };
        let session = Arc::new(Mutex::new(session));
        let out = vcr_hook::SESSION.scope(Arc::clone(&session), f).await;
        let session = Arc::try_unwrap(session)
            .expect("VCR session should have no remaining references")
            .into_inner()
            .unwrap_or_else(|p| p.into_inner());
        match session {
            vcr_hook::Session::Replay(player) => {
                player
                    .assert_exhausted()
                    .expect("every recorded cassette interaction must be replayed");
            }
            vcr_hook::Session::Record(recorder) => {
                recorder
                    .save(output_path)
                    .expect("failed to save recorded VCR cassette");
            }
        }
        out
    }

    async fn run_with_vcr<F, T>(name: &str, cassette_json: &str, f: F) -> T
    where
        F: std::future::Future<Output = T>,
    {
        let mode = vapor_test_support::vcr::VcrMode::from_env();
        let output_path = vcr_fixture_path(name);
        run_with_vcr_mode(name, mode, cassette_json, &output_path, f).await
    }

    #[tokio::test]
    async fn vcr_replays_all_ten_forge_families_offline() {
        // 1. GitHub
        {
            use vapor_test_support::vcr::CassettePlayer;
            let mut player = CassettePlayer::from_json_str(include_str!(
                "../tests/fixtures/vcr/github_pr_inspect.json"
            ))
            .unwrap();
            let resp = player.replay("POST", "api.github.com", "/graphql").unwrap();
            assert_eq!(resp.status, 200);
            let obs = crate::shepherd::parse_pr_observation(&resp.body).unwrap();
            assert_eq!(obs.state, PrState::Open);
            assert_eq!(obs.head_sha, "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b");
            assert_eq!(obs.failed_check.as_deref(), Some("clippy"));
            assert_eq!(obs.latest_external_author.as_deref(), Some("carol"));
            player.assert_exhausted().unwrap();
        }

        // 2. GitLab (inspect + group discovery)
        run_with_vcr(
            "gitlab_mr_inspect",
            include_str!("../tests/fixtures/vcr/gitlab_mr_inspect.json"),
            async {
                let obs = gitlab_inspect("gitlab.com", "acme/platform/api", 42)
                    .await
                    .unwrap();
                assert_eq!(obs.state, PrState::Open);
                assert_eq!(obs.head_sha, "abc1234deadbeef");
                assert_eq!(obs.failed_check.as_deref(), Some("integration"));
                assert_eq!(obs.latest_external_author.as_deref(), Some("carol"));

                let discovered = gitlab_discover("gitlab.com", Some("acme"), None)
                    .await
                    .unwrap();
                assert_eq!(discovered.len(), 1);
                assert_eq!(discovered[0].repo, "acme/platform/api");
                assert_eq!(discovered[0].pr, 42);
            },
        )
        .await;

        // 3. Bitbucket Cloud
        run_with_vcr(
            "bitbucket_pr_inspect",
            include_str!("../tests/fixtures/vcr/bitbucket_pr_inspect.json"),
            async {
                let obs = bitbucket_inspect("bitbucket.org", "myteam/backend", 19)
                    .await
                    .unwrap();
                assert_eq!(obs.state, PrState::Open);
                assert_eq!(obs.head_sha, "11223344aabb");
                assert_eq!(obs.failed_check.as_deref(), Some("pipelines"));
                assert_eq!(obs.latest_external_author.as_deref(), Some("dave"));
            },
        )
        .await;

        // 4. Forgejo / Gitea / Codeberg
        run_with_vcr(
            "forgejo_pr_inspect",
            include_str!("../tests/fixtures/vcr/forgejo_pr_inspect.json"),
            async {
                let obs = forgejo_inspect("codeberg.org", "alice/crate", 5)
                    .await
                    .unwrap();
                assert_eq!(obs.state, PrState::Open);
                assert!(obs.conflicting);
                assert_eq!(obs.head_sha, "deadbeef1234");
                assert_eq!(obs.failed_check.as_deref(), Some("woodpecker/ci"));
                assert_eq!(obs.latest_external_author.as_deref(), Some("erin"));
            },
        )
        .await;

        // 5. Azure DevOps
        run_with_vcr(
            "azure_devops_pr_inspect",
            include_str!("../tests/fixtures/vcr/azure_devops_pr_inspect.json"),
            async {
                let obs = azure_devops_inspect("dev.azure.com", "contoso/webapp/frontend", 301)
                    .await
                    .unwrap();
                assert_eq!(obs.state, PrState::Open);
                assert!(obs.conflicting);
                assert_eq!(obs.head_sha, "cafe0123");
                assert_eq!(obs.failed_check.as_deref(), Some("azure-pipelines"));
                assert_eq!(
                    obs.latest_external_author.as_deref(),
                    Some("frank@example.com")
                );
            },
        )
        .await;

        // 6. SourceHut
        run_with_vcr(
            "sourcehut_patchset_inspect",
            include_str!("../tests/fixtures/vcr/sourcehut_patchset_inspect.json"),
            async {
                let obs = sourcehut_inspect("lists.sr.ht", "~alice/dev", 54321)
                    .await
                    .unwrap();
                assert_eq!(obs.state, PrState::Open);
                assert_eq!(obs.head_sha, "deadbeef01");
                assert_eq!(obs.latest_external_author.as_deref(), Some("maintainer"));
            },
        )
        .await;

        // 7. Gerrit (inspect + discovery with XSSI guard)
        run_with_vcr(
            "gerrit_change_inspect",
            include_str!("../tests/fixtures/vcr/gerrit_change_inspect.json"),
            async {
                let obs = gerrit_inspect("review.example", "team/api", 32)
                    .await
                    .unwrap();
                assert_eq!(obs.state, PrState::Open);
                assert!(obs.conflicting);
                assert_eq!(obs.head_sha, "aabbccdd");
                assert_eq!(obs.failed_check.as_deref(), Some("presubmit"));
                assert_eq!(obs.latest_external_author.as_deref(), Some("bob"));

                let discovered = gerrit_discover("review.example", Some("team/api"), None)
                    .await
                    .unwrap();
                assert_eq!(discovered.len(), 1);
                assert_eq!(discovered[0].repo, "team/api");
                assert_eq!(discovered[0].pr, 32);
            },
        )
        .await;

        // 8. Phabricator / Phorge (Conduit POST with scrubbed api.token)
        run_with_vcr(
            "phabricator_revision_inspect",
            include_str!("../tests/fixtures/vcr/phabricator_revision_inspect.json"),
            async {
                let obs = phabricator_inspect("reviews.example", "D", 48210)
                    .await
                    .unwrap();
                assert_eq!(obs.state, PrState::Open);
                assert_eq!(obs.head_sha, "PHID-DIFF-1234");
                assert_eq!(obs.failed_check.as_deref(), Some("ci-linux"));
                assert_eq!(obs.latest_external_author.as_deref(), Some("PHID-USER-9"));
            },
        )
        .await;

        // 9. Tangled (ATProto XRPC)
        run_with_vcr(
            "tangled_pull_inspect",
            include_str!("../tests/fixtures/vcr/tangled_pull_inspect.json"),
            async {
                let obs = tangled_inspect("tangled.org", "@alice.bsky.social/vapor", 17)
                    .await
                    .unwrap();
                assert_eq!(obs.state, PrState::Open);
                assert_eq!(obs.head_sha, "feed1234");
                assert_eq!(obs.failed_check.as_deref(), Some("spindle-ci"));
                assert_eq!(
                    obs.latest_external_author.as_deref(),
                    Some("bob.bsky.social")
                );
            },
        )
        .await;

        // 10. AWS CodeCommit
        {
            use vapor_test_support::vcr::CassettePlayer;
            let mut player = CassettePlayer::from_json_str(include_str!(
                "../tests/fixtures/vcr/codecommit_pr_inspect.json"
            ))
            .unwrap();
            let resp = player
                .replay("POST", "codecommit.us-east-1.amazonaws.com", "/")
                .unwrap();
            assert_eq!(resp.status, 200);
            let obs = parse_codecommit_pr_observation(&resp.body, None).unwrap();
            assert_eq!(obs.state, PrState::Merged);
            assert_eq!(obs.head_sha, "1234abcd");
            player.assert_exhausted().unwrap();
        }
    }

    #[tokio::test]
    async fn vcr_rejects_unmatched_request_without_network_io() {
        use std::sync::{Arc, Mutex};
        use vapor_test_support::vcr::{Cassette, CassettePlayer};

        let session = Arc::new(Mutex::new(vcr_hook::Session::Replay(CassettePlayer::new(
            Cassette::new("empty"),
        ))));
        let err = vcr_hook::SESSION
            .scope(session, async {
                https_request("gitlab.com", "GET", "/api/v4/projects/missing", &[], None).await
            })
            .await
            .unwrap_err();
        assert!(
            err.contains("no matching interaction in cassette `empty`"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn vcr_record_mode_records_and_scrubs_cassette() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use vapor_test_support::vcr::{Cassette, ScrubConfig, VcrMode};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .expect("loopback VCR test server timed out waiting for connection")
                .unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).await.unwrap();
            let body = r#"{"ok":true,"access_token":"tok-live-secret","note":"ghp_leakedtoken"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: sid=supersecret\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        });

        let dir = tempfile::tempdir().unwrap();
        let cassette_path = dir.path().join("loopback_record_test.json");
        let (status, live_body) = vcr_hook::LOOPBACK_ADDR
            .scope(
                addr,
                run_with_vcr_mode(
                    "loopback_record_test",
                    VcrMode::Record,
                    "",
                    &cassette_path,
                    async {
                        assert!(
                            !vcr_replay_active(),
                            "VcrMode::Record must not report replay mode active"
                        );
                        https_request(
                            "gitlab.example",
                            "POST",
                            "/api/v4/test?private_token=glpat-query123&page=1",
                            &[
                                ("PRIVATE-TOKEN", "glpat-header999".to_owned()),
                                ("Authorization", "Bearer live-bearer".to_owned()),
                                (
                                    "Content-Type",
                                    "application/x-www-form-urlencoded".to_owned(),
                                ),
                            ],
                            Some(b"api.token=conduit-secret&id=42"),
                        )
                        .await
                        .unwrap()
                    },
                ),
            )
            .await;
        server.await.unwrap();
        assert_eq!(status, 200);
        assert!(live_body.contains("tok-live-secret"));

        let saved_json = std::fs::read_to_string(&cassette_path).unwrap();
        for secret in [
            "glpat-query123",
            "glpat-header999",
            "live-bearer",
            "conduit-secret",
            "supersecret",
            "tok-live-secret",
            "ghp_leakedtoken",
        ] {
            assert!(
                !saved_json.contains(secret),
                "saved cassette leaked `{secret}`: {saved_json}"
            );
        }

        let parsed = Cassette::load(&cassette_path).unwrap();
        assert_eq!(parsed.name, "loopback_record_test");
        assert_eq!(parsed.interactions.len(), 1);
        assert_eq!(parsed, parsed.scrubbed(&ScrubConfig::default()));

        // Replay the newly recorded cassette offline without LOOPBACK_ADDR.
        let (replayed_status, replayed_body) = run_with_vcr_mode(
            "loopback_record_test",
            VcrMode::Replay,
            &saved_json,
            &cassette_path,
            async {
                assert!(vcr_replay_active());
                https_request(
                    "gitlab.example",
                    "POST",
                    "/api/v4/test?private_token=glpat-different&page=1",
                    &[],
                    None,
                )
                .await
                .unwrap()
            },
        )
        .await;
        assert_eq!(replayed_status, 200);
        assert!(!replayed_body.contains("tok-live-secret"));
        assert!(!replayed_body.contains("ghp_leakedtoken"));
    }

    #[test]
    fn checked_in_vcr_cassettes_contain_no_unscrubbed_secrets() {
        use vapor_test_support::vcr::{Cassette, ScrubConfig};

        let cassettes = [
            include_str!("../tests/fixtures/vcr/github_pr_inspect.json"),
            include_str!("../tests/fixtures/vcr/gitlab_mr_inspect.json"),
            include_str!("../tests/fixtures/vcr/bitbucket_pr_inspect.json"),
            include_str!("../tests/fixtures/vcr/forgejo_pr_inspect.json"),
            include_str!("../tests/fixtures/vcr/azure_devops_pr_inspect.json"),
            include_str!("../tests/fixtures/vcr/sourcehut_patchset_inspect.json"),
            include_str!("../tests/fixtures/vcr/gerrit_change_inspect.json"),
            include_str!("../tests/fixtures/vcr/phabricator_revision_inspect.json"),
            include_str!("../tests/fixtures/vcr/tangled_pull_inspect.json"),
            include_str!("../tests/fixtures/vcr/codecommit_pr_inspect.json"),
        ];
        let scrubber = ScrubConfig::default();
        for raw in cassettes {
            let parsed = Cassette::from_json_str(raw).expect("valid cassette");
            assert_eq!(
                parsed,
                parsed.scrubbed(&scrubber),
                "cassette `{}` contains unscrubbed credentials",
                parsed.name
            );
        }
    }
}
