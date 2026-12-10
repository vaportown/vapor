//! A client for the local Vapor Browser daemon (`vapor-browser`, default
//! `http://127.0.0.1:7846`), shared by the Claude reset claimer and the Claude
//! sign-in renewal. Each Claude harness has its own browser profile, named exactly
//! the harness id.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::thread;
use std::time::{Duration, Instant};

const MAX_HTTP_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// The calls Vapor makes to Vapor Browser. Tests replace it with a mock that keeps
/// virtual time.
pub trait BrowserTransport {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&self, duration: Duration) {
        thread::sleep(duration);
    }

    fn list_connected_profiles(&self, deadline: Instant) -> Result<Vec<String>, String>;
    fn open_tab(&self, url: &str, profile: &str, deadline: Instant) -> Result<String, String>;
    fn eval_js(&self, tab_id: &str, expression: &str, deadline: Instant) -> Result<Value, String>;
    fn close_tab(&self, tab_id: &str);
    /// Shows the window holding `tab_id` and brings it to the front, or hides it.
    /// Vapor Browser shows `message` in the window's banner while it is visible.
    fn show_window(
        &self,
        tab_id: &str,
        visible: bool,
        message: Option<&str>,
        deadline: Instant,
    ) -> Result<(), String>;
}

/// The HTTP client of the Vapor Browser daemon.
pub struct HttpBrowserClient {
    base_url: String,
    token: Option<String>,
}

impl HttpBrowserClient {
    pub fn new(base_url: &str, token: Option<&str>) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            token: token.map(str::to_string),
        }
    }
}

impl BrowserTransport for HttpBrowserClient {
    fn list_connected_profiles(&self, deadline: Instant) -> Result<Vec<String>, String> {
        let resp = http_json_request(
            &self.base_url,
            "GET",
            "/profiles",
            None,
            self.token.as_deref(),
            deadline,
        )?;
        let ok = resp.get("ok").and_then(Value::as_bool).unwrap_or(false);
        if !ok {
            let err = resp
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown vapor-browser error");
            return Err(err.to_string());
        }

        let mut names = Vec::new();
        if let Some(arr) = resp
            .get("data")
            .and_then(|d| d.get("profiles"))
            .and_then(Value::as_array)
        {
            for item in arr {
                let persisted = item
                    .get("persisted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let open_tabs = item.get("openTabs").and_then(Value::as_u64).unwrap_or(0);
                if (persisted || open_tabs > 0)
                    && let Some(name) = item.get("profile").and_then(Value::as_str)
                {
                    names.push(name.to_string());
                }
            }
        }
        Ok(names)
    }

    fn open_tab(&self, url: &str, profile: &str, deadline: Instant) -> Result<String, String> {
        let body = json!({
            "openTab": {
                "url": url,
                "profile": profile,
            }
        });
        let resp = http_json_request(
            &self.base_url,
            "POST",
            "/rpc",
            Some(&body),
            self.token.as_deref(),
            deadline,
        )?;
        if resp.get("ok").and_then(Value::as_bool) != Some(true) {
            let err = resp
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("openTab failed");
            return Err(err.to_string());
        }
        resp.get("data")
            .and_then(|d| d.get("tabId"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| "openTab response missing data.tabId".to_string())
    }

    fn eval_js(&self, tab_id: &str, expression: &str, deadline: Instant) -> Result<Value, String> {
        let body = json!({
            "eval": {
                "tabId": tab_id,
                "expression": expression,
            }
        });
        let resp = http_json_request(
            &self.base_url,
            "POST",
            "/rpc",
            Some(&body),
            self.token.as_deref(),
            deadline,
        )?;
        if resp.get("ok").and_then(Value::as_bool) != Some(true) {
            let err = resp
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("eval failed");
            return Err(err.to_string());
        }
        Ok(resp
            .get("data")
            .and_then(|d| d.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }

    fn close_tab(&self, tab_id: &str) {
        let body = json!({
            "closeTab": {
                "tabId": tab_id,
            }
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        let _ = http_json_request(
            &self.base_url,
            "POST",
            "/rpc",
            Some(&body),
            self.token.as_deref(),
            deadline,
        );
    }

    fn show_window(
        &self,
        tab_id: &str,
        visible: bool,
        message: Option<&str>,
        deadline: Instant,
    ) -> Result<(), String> {
        let mut show = json!({ "tabId": tab_id, "visible": visible });
        if let Some(message) = message {
            show["message"] = Value::String(message.to_string());
        }
        let body = json!({ "showWindow": show });
        let resp = http_json_request(
            &self.base_url,
            "POST",
            "/rpc",
            Some(&body),
            self.token.as_deref(),
            deadline,
        )?;
        if resp.get("ok").and_then(Value::as_bool) != Some(true) {
            let err = resp
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("showWindow failed");
            return Err(err.to_string());
        }
        Ok(())
    }
}

/// Closes its tab when dropped, on every exit path.
pub struct TabGuard<'a, T: BrowserTransport + ?Sized> {
    client: &'a T,
    tab_id: String,
}

impl<'a, T: BrowserTransport + ?Sized> TabGuard<'a, T> {
    pub fn new(client: &'a T, tab_id: String) -> Self {
        Self { client, tab_id }
    }
}

impl<T: BrowserTransport + ?Sized> Drop for TabGuard<'_, T> {
    fn drop(&mut self) {
        self.client.close_tab(&self.tab_id);
    }
}

fn parse_http_host_port(base_url: &str) -> Result<(String, u16, String), String> {
    let rest = base_url
        .strip_prefix("http://")
        .ok_or_else(|| format!("unsupported vapor-browser URL scheme: {base_url}"))?;
    let (authority, prefix) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].trim_end_matches('/')),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(format!("missing host in vapor-browser URL: {base_url}"));
    }
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let end = stripped
            .find(']')
            .ok_or_else(|| format!("invalid IPv6 host in URL: {base_url}"))?;
        let host = &stripped[..end];
        let after = &stripped[end + 1..];
        let port = if let Some(p) = after.strip_prefix(':') {
            p.parse::<u16>()
                .map_err(|_| format!("invalid port in URL: {base_url}"))?
        } else {
            80
        };
        (host.to_string(), port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p
            .parse::<u16>()
            .map_err(|_| format!("invalid port in URL: {base_url}"))?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), 80)
    };

    Ok((host, port, prefix.to_string()))
}

fn http_json_request(
    base_url: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
    token: Option<&str>,
    deadline: Instant,
) -> Result<Value, String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err("timed out before contacting vapor-browser".to_string());
    }

    let (host, port, prefix) = parse_http_host_port(base_url)?;
    let addr: SocketAddr = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| format!("failed resolving {host}:{port}: {e}"))?
        .next()
        .ok_or_else(|| format!("no socket address resolved for {host}:{port}"))?;

    let mut stream = TcpStream::connect_timeout(&addr, remaining.min(Duration::from_secs(3)))
        .map_err(|e| format!("failed connecting to vapor-browser at {host}:{port}: {e}"))?;
    let io_timeout = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(100));
    let _ = stream.set_read_timeout(Some(io_timeout));
    let _ = stream.set_write_timeout(Some(io_timeout));

    let body_bytes = match body {
        Some(v) => serde_json::to_vec(v).map_err(|e| format!("failed encoding JSON body: {e}"))?,
        None => Vec::new(),
    };

    let full_path = format!("{prefix}{path}");
    let mut req = format!(
        "{method} {full_path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\nAccept: application/json\r\n"
    );
    if let Some(tok) = token {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    if !body_bytes.is_empty() {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
    }
    req.push_str("\r\n");

    stream
        .write_all(req.as_bytes())
        .and_then(|()| stream.write_all(&body_bytes))
        .and_then(|()| stream.flush())
        .map_err(|e| format!("failed writing HTTP request to vapor-browser: {e}"))?;

    let mut raw = Vec::new();
    stream
        .take((MAX_HTTP_RESPONSE_BYTES as u64) + 1)
        .read_to_end(&mut raw)
        .map_err(|e| format!("failed reading HTTP response from vapor-browser: {e}"))?;

    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed HTTP response from vapor-browser".to_string())?;
    let header_str = String::from_utf8_lossy(&raw[..header_end]);
    let status_line = header_str.lines().next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);

    let is_chunked = header_str.lines().any(|line| {
        line.to_ascii_lowercase().starts_with("transfer-encoding:")
            && line.to_ascii_lowercase().contains("chunked")
    });

    let body_slice = &raw[header_end + 4..];
    let decoded_body = if is_chunked {
        decode_chunked_body(body_slice)?
    } else {
        body_slice.to_vec()
    };

    if status_code >= 400 {
        let snippet = String::from_utf8_lossy(&decoded_body);
        return Err(format!(
            "vapor-browser HTTP {status_code}: {}",
            snippet.trim()
        ));
    }

    serde_json::from_slice(&decoded_body)
        .map_err(|e| format!("invalid JSON from vapor-browser: {e}"))
}

fn decode_chunked_body(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(crlf) = data.windows(2).position(|w| w == b"\r\n") {
        let size_str = std::str::from_utf8(&data[..crlf])
            .map_err(|_| "invalid chunk size encoding".to_string())?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| format!("invalid hex chunk size: {size_str}"))?;
        data = &data[crlf + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            return Err("truncated chunked HTTP body".to_string());
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Ok(out)
}
