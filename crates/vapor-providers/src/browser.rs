//! A client for the local Vapor Browser daemon (`vapor-browser`, default
//! `http://127.0.0.1:7846`), shared by the Claude reset claimer and the Claude
//! sign-in renewal. Each Claude harness has its own browser profile, named exactly
//! the harness id.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::thread;
use std::time::{Duration, Instant};

/// Both the observation and the last check before a click must leave
/// verification to the person. Never read an input's value.
macro_rules! verification_fields {
    () => {
        r#"input[autocomplete~="one-time-code" i], input[name$="code" i], input[name*="otp" i], input[name*="verification" i], input[inputmode="numeric" i], input[aria-label*="code" i], input[placeholder*="code" i], input[data-input-otp]"#
    };
}
pub(crate) use verification_fields;

const MAX_HTTP_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Browser can reuse the same number within a profile after a restart.
/// A persistent tab can also report a unique ID that survives redirects.
#[derive(Clone)]
pub struct SignInPage {
    pub id: String,
    profile: String,
    session: Option<String>,
}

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

    fn open_sign_in_tab(
        &self,
        url: &str,
        profile: &str,
        deadline: Instant,
    ) -> Result<SignInPage, String> {
        Ok(SignInPage {
            id: self.open_tab(url, profile, deadline)?,
            profile: profile.into(),
            session: None,
        })
    }

    /// Only an explicit request to open the browser takes focus at once.
    /// Older browsers show the window without issuing a receipt.
    fn present_sign_in(
        &self,
        tab: &str,
        _profile: &str,
        message: &str,
        _focus: bool,
        deadline: Instant,
    ) -> Result<Option<String>, SignInError> {
        self.show_window(tab, true, Some(message), deadline)
            .map_err(|_| SignInError::Unavailable)?;
        Ok(None)
    }

    /// Verify the same handoff before using a tab number that Browser
    /// could have assigned to another page after a restart.
    fn sign_in_state(
        &self,
        _page: &SignInPage,
        _receipt: Option<&str>,
        _deadline: Instant,
    ) -> Result<SignInState, SignInError> {
        Ok(SignInState::Waiting)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SignInState {
    Waiting,
    Returned,
}

/// Home follows the current step of the running login. Only the
/// provider keeps the browser handle.
#[derive(Debug, PartialEq, Eq)]
pub struct SignInProgress {
    pub message: String,
    pub remaining: Duration,
    /// Opening the browser also focuses the provider's verification field.
    pub code_field: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInError {
    Cancelled,
    Gone,
    Unavailable,
}

impl SignInError {
    fn reason(self) -> &'static str {
        match self {
            Self::Cancelled => "You cancelled the sign-in.",
            Self::Gone => LOST,
            Self::Unavailable => {
                "Vapor Browser couldn't show the sign-in page. Open Vapor Browser and try again."
            }
        }
    }
}

/// Keep Browser's receipt in memory with the tab it identifies. It never
/// belongs in a Home request, a notification, or an error.
pub struct SignInWindow {
    page: SignInPage,
    message: String,
    receipt: Option<String>,
}

impl SignInWindow {
    pub fn show<T: BrowserTransport + ?Sized>(
        client: &T,
        page: &SignInPage,
        message: &str,
        focus: bool,
        deadline: Instant,
    ) -> Result<Self, SignInError> {
        // Browser can restart and reuse the tab number even before the first handoff.
        client.sign_in_state(page, None, deadline)?;
        let receipt = client.present_sign_in(&page.id, &page.profile, message, focus, deadline)?;
        Ok(Self {
            page: page.clone(),
            message: message.into(),
            receipt,
        })
    }

    fn state<T: BrowserTransport + ?Sized>(
        &self,
        client: &T,
        deadline: Instant,
    ) -> Result<SignInState, SignInError> {
        // A lost status reply need not end a sign-in. Leave time for one
        // more read within the same deadline. Never retry a cancellation.
        let poll = |by| client.sign_in_state(&self.page, self.receipt.as_deref(), by);
        match poll(deadline.min(client.now() + CHECK / 2)) {
            Err(SignInError::Unavailable) if client.now() < deadline => poll(deadline),
            state => state,
        }
    }

    pub fn reopen<T: BrowserTransport + ?Sized>(
        &mut self,
        client: &T,
        deadline: Instant,
    ) -> Result<(), SignInError> {
        let status = self.state(client, deadline)?;
        let next = client.present_sign_in(
            &self.page.id,
            &self.page.profile,
            &self.message,
            true,
            deadline,
        )?;
        // Showing an active handoff keeps its receipt. After Done, showing
        // the same tab starts a new handoff with a fresh receipt.
        if status == SignInState::Waiting && self.receipt != next {
            return Err(SignInError::Gone);
        }
        self.receipt = next;
        Ok(())
    }
}

const LOST: &str =
    "Vapor Browser lost the sign-in page. Start sign-in again and request a new code.";
const CHECK: Duration = Duration::from_secs(2);

/// A sign-in owned by a running client. A redirect, an unreadable page,
/// or a pending callback doesn't take the window away from the person.
pub(crate) struct SignInTab<'a, T: BrowserTransport + ?Sized> {
    client: &'a T,
    page: &'a SignInPage,
    pub(crate) shown: bool,
    lost: bool,
    person: Option<SignInWindow>,
    check_at: Instant,
}

impl<'a, T: BrowserTransport + ?Sized> SignInTab<'a, T> {
    pub(crate) fn new(client: &'a T, page: &'a SignInPage) -> Self {
        Self {
            client,
            page,
            shown: false,
            lost: false,
            person: None,
            check_at: client.now(),
        }
    }

    pub(crate) fn waiting(&self) -> bool {
        self.person.is_some()
    }

    /// Don't let a stalled inspection hold off Cancel or Open browser for
    /// the full duration of the sign-in.
    pub(crate) fn inspect_by(&self, deadline: Instant) -> Instant {
        deadline.min(self.client.now() + CHECK)
    }

    pub(crate) fn verify(&self, deadline: Instant) -> Result<(), SignInError> {
        if self.lost {
            return Err(SignInError::Gone);
        }
        let by = self.inspect_by(deadline);
        match &self.person {
            Some(window) => window.state(self.client, by),
            None => self.client.sign_in_state(self.page, None, by),
        }
        .map(|_| ())
    }

    /// Check for cancellation since the observation. Only an explicit
    /// false means that the page refused the click. If the reply gets
    /// lost, the click may have run and must not be repeated.
    pub(crate) fn click(
        &self,
        expression: &str,
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<bool, &'static str> {
        self.verify(deadline).map_err(SignInError::reason)?;
        if cancelled() {
            return Err(SignInError::Cancelled.reason());
        }
        let reply = self
            .client
            .eval_js(&self.page.id, expression, self.inspect_by(deadline));
        Ok(!matches!(reply, Ok(Value::Bool(false))))
    }

    pub(crate) fn show(
        &mut self,
        message: String,
        deadline: Instant,
    ) -> Result<SignInProgress, SignInError> {
        let window = SignInWindow::show(
            self.client,
            self.page,
            &message,
            false,
            self.inspect_by(deadline),
        )
        .inspect_err(|error| self.lost = *error == SignInError::Gone)?;
        self.shown = true;
        self.check_at = self.client.now() + CHECK;
        self.person = Some(window);
        Ok(SignInProgress {
            message,
            remaining: deadline.saturating_duration_since(self.client.now()),
            code_field: false,
        })
    }

    pub(crate) fn poll(&mut self, again: bool, deadline: Instant) -> Result<(), &'static str> {
        let Some(window) = &mut self.person else {
            return Ok(());
        };
        let now = self.client.now();
        if again {
            window
                .reopen(self.client, deadline.min(now + CHECK))
                .map_err(SignInError::reason)?;
        } else if now >= self.check_at {
            window
                .state(self.client, deadline.min(now + CHECK))
                .map_err(SignInError::reason)?;
        } else {
            return Ok(());
        }
        self.check_at = now + CHECK;
        Ok(())
    }
}

impl<T: BrowserTransport + ?Sized> Drop for SignInTab<'_, T> {
    fn drop(&mut self) {
        if matches!(
            self.verify(self.client.now() + CHECK),
            Err(SignInError::Gone | SignInError::Unavailable)
        ) {
            // An unconfirmed tab number is unsafe to hide or close.
            return;
        }
        if self.shown {
            let _ = self
                .client
                .show_window(&self.page.id, false, None, self.client.now() + CHECK);
        }
        self.client.close_tab(&self.page.id);
    }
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

    fn sign_in_rpc(&self, request: Value, deadline: Instant) -> Result<Value, SignInError> {
        http_json_request(
            &self.base_url,
            "POST",
            "/rpc",
            Some(&request),
            self.token.as_deref(),
            deadline,
        )
        .map_err(|_| SignInError::Unavailable)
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
        self.open_sign_in_tab(url, profile, deadline)
            .map(|page| page.id)
    }

    fn open_sign_in_tab(
        &self,
        url: &str,
        profile: &str,
        deadline: Instant,
    ) -> Result<SignInPage, String> {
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
        let data = &resp["data"];
        let id = data["tabId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("openTab response missing data.tabId")?;
        if !data["profile"].is_null() && data["profile"] != profile {
            return Err("Browser opened a different profile.".into());
        }
        let session = match &data["sessionId"] {
            Value::Null => None,
            Value::String(value) if !value.trim().is_empty() && value.len() <= 256 => {
                Some(value.clone())
            }
            _ => return Err("Browser returned an invalid tab identity.".into()),
        };
        Ok(SignInPage {
            id: id.into(),
            profile: profile.into(),
            session,
        })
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

    fn present_sign_in(
        &self,
        tab: &str,
        profile: &str,
        message: &str,
        focus: bool,
        deadline: Instant,
    ) -> Result<Option<String>, SignInError> {
        let reply = self.sign_in_rpc(
            json!({"presentWindow":{
                "tabId": tab, "message": message, "claim": false, "now": focus,
            }}),
            deadline,
        )?;
        if reply["ok"] == false
            && reply["error"]
                .as_str()
                .is_some_and(|e| e.starts_with("Invalid DaemonCommand JSON"))
        {
            self.show_window(tab, true, Some(message), deadline)
                .map_err(|_| SignInError::Unavailable)?;
            return Ok(None);
        }
        let data = &reply["data"];
        if reply["ok"] != true {
            return Err(SignInError::Unavailable);
        }
        if data["tabId"] != tab || data["profile"] != profile {
            return Err(SignInError::Gone);
        }
        match data["presentation"]["mode"].as_str() {
            Some("shown" | "shownWithoutFocus") => {}
            Some(
                "shownBehind" | "waitingForReturn" | "waitingForTypingPause" | "waitingForTurn",
            ) if !focus => {}
            _ => return Err(SignInError::Unavailable),
        }
        data["waitToken"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= 256)
            .map(|s| Some(s.to_owned()))
            .ok_or(SignInError::Unavailable)
    }

    fn sign_in_state(
        &self,
        page: &SignInPage,
        receipt: Option<&str>,
        deadline: Instant,
    ) -> Result<SignInState, SignInError> {
        let (tab, profile) = (page.id.as_str(), page.profile.as_str());
        let Some(receipt) = receipt else {
            // A missing ID cannot confirm a page that had one when it opened.
            let reply = self.sign_in_rpc(json!({"listTabs":{"profile":profile}}), deadline)?;
            let tabs = reply["data"]
                .as_array()
                .filter(|_| reply["ok"] == true)
                .ok_or(SignInError::Unavailable)?;
            return tabs
                .iter()
                .any(|t| {
                    t["tabId"] == tab
                        && t["profile"] == profile
                        && match &page.session {
                            Some(id) => t["sessionId"] == id.as_str(),
                            None => t["sessionId"].is_null(),
                        }
                })
                .then_some(SignInState::Waiting)
                .ok_or(SignInError::Gone);
        };
        let reply = self.sign_in_rpc(
            json!({"awaitHandoff":{"tabId":tab,"token":receipt,"timeoutSecs":0}}),
            deadline,
        )?;
        let data = &reply["data"];
        // A rejected call can mean the browser is busy. Only replace a
        // reset page when Browser confirms the tab or handoff went away.
        // Its diagnostic may quote the URL. Keep it out of the result.
        if reply["ok"] == false
            && reply["error"].as_str().is_some_and(|why| {
                why.starts_with("This handoff ended:")
                    || why == format!("Tab '{tab}' does not exist.")
                    || why == format!("Tab '{tab}' is closed and cannot be used.")
            })
        {
            return Err(SignInError::Gone);
        }
        if reply["ok"] != true || data["tabId"] != tab {
            return Err(SignInError::Unavailable);
        }
        match data["status"].as_str() {
            Some("needsYou") if data["waitToken"] == receipt => Ok(SignInState::Waiting),
            Some("needsYou") => Err(SignInError::Gone),
            Some("done") => Ok(SignInState::Returned),
            Some("cancelled") => Err(SignInError::Cancelled),
            _ => Err(SignInError::Unavailable),
        }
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

    // An older browser rejects an unknown command before dispatch. Allow
    // the caller to recognize that one structured error and use showWindow.
    if status_code == 400
        && body.is_some_and(|request| request.get("presentWindow").is_some())
        && let Ok(reply) = serde_json::from_slice::<Value>(&decoded_body)
        && reply["ok"] == false
    {
        return Ok(reply);
    }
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
