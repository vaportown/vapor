// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Platform-isolated plumbing for native GPG `pinentry` and OpenSSH `SSH_ASKPASS`
//! credential handoffs inside Vapor-wrapped PTY sessions.
//!
//! This module keeps all Unix socket, TTY, and GnuPG configuration lookups inside
//! `vapor-os` so callers such as `vapor` stay free of platform conditionals:
//!
//! - Structured prompt and reply types ([`CredentialHandoffKind`], [`PromptAction`],
//!   [`CredentialPrompt`], [`RedactedSecret`], and [`CredentialReply`]) whose `Debug`
//!   and `Display` implementations never emit secret material.
//! - Safe child environment setup ([`build_handoff_env`], [`detect_gpg_tty`], and
//!   [`detect_gpg_loopback`]) that returns `None` or [`io::ErrorKind::Unsupported`] on
//!   unsupported platforms without guessing.
//! - Protocol parsers for OpenSSH `SSH_ASKPASS` prompts ([`classify_ssh_askpass_prompt`])
//!   and GPG Assuan `pinentry` lines ([`AssuanSession`] and [`run_assuan_loop`]).
//! - Length-prefixed loopback Unix-socket IPC framing ([`HandoffListener`] and
//!   [`request_handoff`]) with strict frame size caps and timeouts.

use std::fmt;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use zeroize::Zeroizing;

/// Environment variable pointing a child helper at the session's handoff socket.
pub const HANDOFF_SOCKET_ENV: &str = "VAPOR_CREDENTIAL_HANDOFF_SOCKET";

/// Environment variable identifying the Vapor session that owns the handoff socket.
pub const HANDOFF_SESSION_ENV: &str = "VAPOR_CREDENTIAL_HANDOFF_SESSION";

/// Standard OpenSSH environment variable naming the askpass helper program.
pub const SSH_ASKPASS_ENV: &str = "SSH_ASKPASS";

/// Standard OpenSSH environment variable forcing askpass use even when a TTY is attached.
pub const SSH_ASKPASS_REQUIRE_ENV: &str = "SSH_ASKPASS_REQUIRE";

/// Standard GnuPG environment variable naming the active terminal device.
pub const GPG_TTY_ENV: &str = "GPG_TTY";

/// Standard GnuPG environment variable forwarded by `gpg-agent` to pinentry helpers.
pub const PINENTRY_USER_DATA_ENV: &str = "PINENTRY_USER_DATA";

/// Maximum encoded IPC frame payload size accepted by the loopback handoff transport.
pub const MAX_FRAME_BYTES: usize = 16 * 1024;

/// Maximum Assuan input line length accepted from `gpg-agent`.
pub const MAX_ASSUAN_LINE_BYTES: usize = 4 * 1024;

/// Standard `gpg-error` code for `GPG_ERR_CANCELED` from `GPG_ERR_SOURCE_PINENTRY`.
pub const ASSUAN_ERR_CANCELLED: u32 = 83_886_179;

/// Standard `gpg-error` code for `GPG_ERR_GENERAL` from `GPG_ERR_SOURCE_PINENTRY`.
pub const ASSUAN_ERR_GENERAL: u32 = 83_886_143;

const FRAME_VERSION: &str = "v=1";
const ASSUAN_GREETING: &str = "OK Pleased to meet you\n";

/// Source protocol that requested a credential handoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialHandoffKind {
    /// GnuPG `pinentry` Assuan prompt (`GETPIN` or `CONFIRM`).
    GpgPinentry,
    /// OpenSSH `SSH_ASKPASS` passphrase, password, or host-key prompt.
    SshAskpass,
    /// Hardware security key (FIDO2 / YubiKey) user-presence touch prompt.
    SecurityKeyTouch,
}

impl CredentialHandoffKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GpgPinentry => "gpg_pinentry",
            Self::SshAskpass => "ssh_askpass",
            Self::SecurityKeyTouch => "security_key_touch",
        }
    }

    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "gpg_pinentry" => Some(Self::GpgPinentry),
            "ssh_askpass" => Some(Self::SshAskpass),
            "security_key_touch" => Some(Self::SecurityKeyTouch),
            _ => None,
        }
    }
}

/// Interaction required from the person to satisfy a [`CredentialPrompt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptAction {
    /// Collect a hidden passphrase, password, or PIN.
    Secret,
    /// Request an explicit yes/no confirmation (such as GPG `CONFIRM` or SSH host key).
    Confirm,
    /// Wait for a physical touch on a hardware security key.
    Touch,
}

impl PromptAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Secret => "secret",
            Self::Confirm => "confirm",
            Self::Touch => "touch",
        }
    }

    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "secret" => Some(Self::Secret),
            "confirm" => Some(Self::Confirm),
            "touch" => Some(Self::Touch),
            _ => None,
        }
    }
}

/// Structured credential prompt forwarded from a wrapped PTY session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialPrompt {
    pub kind: CredentialHandoffKind,
    pub action: PromptAction,
    pub title: Option<String>,
    pub prompt: String,
    pub description: Option<String>,
    pub error_message: Option<String>,
    pub ok_label: Option<String>,
    pub cancel_label: Option<String>,
    /// Optional key path, keygrip, fingerprint, or host extracted from the prompt text.
    pub subject: Option<String>,
}

/// Secret text held in zero-on-drop memory that never prints in `Debug` or `Display`.
#[derive(PartialEq, Eq)]
pub struct RedactedSecret(Zeroizing<String>);

impl RedactedSecret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(Zeroizing::new(value.into()))
    }

    pub fn from_zeroizing(value: Zeroizing<String>) -> Self {
        Self(value)
    }

    pub fn expose(&self) -> &str {
        self.0.as_str()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RedactedSecret([redacted])")
    }
}

impl fmt::Display for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

/// Reply returned to a waiting `pinentry` or `SSH_ASKPASS` helper.
#[derive(PartialEq, Eq)]
pub enum CredentialReply {
    /// Passphrase, password, or PIN supplied by the person.
    Secret(RedactedSecret),
    /// Confirmation accepted or security-key touch completed.
    Confirmed,
    /// Prompt cancelled by the person.
    Cancelled,
    /// Handoff failed with a non-secret diagnostic message.
    Error(String),
}

impl fmt::Debug for CredentialReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Secret(_) => f.write_str("CredentialReply::Secret([redacted])"),
            Self::Confirmed => f.write_str("CredentialReply::Confirmed"),
            Self::Cancelled => f.write_str("CredentialReply::Cancelled"),
            Self::Error(msg) => f.debug_tuple("CredentialReply::Error").field(msg).finish(),
        }
    }
}

impl fmt::Display for CredentialReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Secret(_) => f.write_str("secret([redacted])"),
            Self::Confirmed => f.write_str("confirmed"),
            Self::Cancelled => f.write_str("cancelled"),
            Self::Error(msg) => write!(f, "error: {msg}"),
        }
    }
}

/// Parameters for configuring credential handoff environment variables on a child PTY.
#[derive(Debug, Clone, Copy)]
pub struct HandoffEnvConfig<'a> {
    /// Executable path invoked by OpenSSH as `SSH_ASKPASS`.
    pub askpass_helper: &'a Path,
    /// Local Unix domain socket path bound by the owning session.
    pub socket_path: &'a Path,
    /// Vapor session identifier forwarded in `PINENTRY_USER_DATA` and env metadata.
    pub session_id: &'a str,
    /// Optional terminal path for `GPG_TTY`; falls back to [`detect_gpg_tty`] when `None`.
    pub gpg_tty: Option<&'a str>,
    /// When true, sets `SSH_ASKPASS_REQUIRE=force` so OpenSSH invokes the helper even in a PTY.
    pub force_ssh_askpass: bool,
}

#[cfg(unix)]
fn validate_env_value(label: &str, value: &str) -> io::Result<()> {
    if value.is_empty()
        || value
            .bytes()
            .any(|b| b == 0 || b == b'\n' || b == b'\r' || b < 0x20 || b == 0x7f)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid {label} value for credential handoff environment"),
        ));
    }
    Ok(())
}

/// Builds the environment variables required for GPG `pinentry` and `SSH_ASKPASS` handoffs.
///
/// Returns [`io::ErrorKind::Unsupported`] on platforms without Unix credential handoff support.
pub fn build_handoff_env(config: &HandoffEnvConfig<'_>) -> io::Result<Vec<(String, String)>> {
    #[cfg(unix)]
    {
        let helper = config.askpass_helper.to_str().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "SSH_ASKPASS helper path must be valid UTF-8",
            )
        })?;
        let socket = config.socket_path.to_str().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "credential handoff socket path must be valid UTF-8",
            )
        })?;
        validate_env_value("askpass helper path", helper)?;
        validate_env_value("handoff socket path", socket)?;
        validate_env_value("session id", config.session_id)?;

        let mut env = Vec::with_capacity(6);
        env.push((HANDOFF_SOCKET_ENV.to_owned(), socket.to_owned()));
        env.push((HANDOFF_SESSION_ENV.to_owned(), config.session_id.to_owned()));
        env.push((SSH_ASKPASS_ENV.to_owned(), helper.to_owned()));
        if config.force_ssh_askpass {
            env.push((SSH_ASKPASS_REQUIRE_ENV.to_owned(), "force".to_owned()));
        }
        env.push((
            PINENTRY_USER_DATA_ENV.to_owned(),
            format!("vapor-handoff:{}", config.session_id),
        ));

        let tty = match config.gpg_tty {
            Some(explicit) => {
                validate_env_value("GPG_TTY", explicit)?;
                Some(explicit.to_owned())
            }
            None => detect_gpg_tty(),
        };
        if let Some(tty) = tty {
            env.push((GPG_TTY_ENV.to_owned(), tty));
        }

        Ok(env)
    }
    #[cfg(not(unix))]
    {
        let _ = config;
        Err(crate::unsupported("credential handoff environment"))
    }
}

/// Returns the current controlling terminal path for `GPG_TTY`, or `None` when detached or unsupported.
pub fn detect_gpg_tty() -> Option<String> {
    #[cfg(unix)]
    {
        for fd in [libc::STDIN_FILENO, libc::STDERR_FILENO] {
            if let Some(path) = tty_name_for_fd(fd) {
                return Some(path);
            }
        }
        None
    }
    #[cfg(not(unix))]
    {
        None
    }
}

#[cfg(unix)]
fn tty_name_for_fd(fd: libc::c_int) -> Option<String> {
    // SAFETY: `isatty` takes an integer file descriptor and has no pointer arguments.
    if unsafe { libc::isatty(fd) } != 1 {
        return None;
    }
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is valid writable storage of `buf.len()` bytes for `ttyname_r`.
    let rc = unsafe { libc::ttyname_r(fd, buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return None;
    }
    let nul = buf.iter().position(|&b| b == 0)?;
    let text = std::str::from_utf8(&buf[..nul]).ok()?;
    (!text.is_empty()).then(|| text.to_owned())
}

/// Summary of `gpg-agent.conf` settings relevant to loopback pinentry handoffs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpgLoopbackStatus {
    pub allow_loopback_pinentry: bool,
    pub pinentry_program: Option<String>,
    pub config_path: PathBuf,
}

/// Parses `gpg-agent.conf` contents for `allow-loopback-pinentry` and `pinentry-program`.
pub fn parse_gpg_agent_conf(contents: &str) -> (bool, Option<String>) {
    let mut allow_loopback = false;
    let mut pinentry_program = None;

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, |c: char| c.is_ascii_whitespace());
        let key = parts.next().unwrap_or("");
        let rest = parts.next().map(str::trim).unwrap_or("");
        if key.eq_ignore_ascii_case("allow-loopback-pinentry") {
            allow_loopback = true;
        } else if key.eq_ignore_ascii_case("pinentry-program") && !rest.is_empty() {
            pinentry_program = Some(rest.to_owned());
        }
    }

    (allow_loopback, pinentry_program)
}

/// Inspects `gpg-agent.conf` in `gnupg_home` (or `$GNUPGHOME` / `$HOME/.gnupg`) for loopback pinentry.
///
/// Returns [`io::ErrorKind::Unsupported`] on non-Unix platforms.
pub fn detect_gpg_loopback(gnupg_home: Option<&Path>) -> io::Result<GpgLoopbackStatus> {
    #[cfg(unix)]
    {
        let home_dir = if let Some(dir) = gnupg_home {
            dir.to_path_buf()
        } else if let Some(env_home) = std::env::var_os("GNUPGHOME").filter(|v| !v.is_empty()) {
            PathBuf::from(env_home)
        } else {
            let home = std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "HOME is not set; cannot locate GnuPG configuration directory",
                    )
                })?;
            PathBuf::from(home).join(".gnupg")
        };

        let config_path = home_dir.join("gpg-agent.conf");
        match std::fs::read_to_string(&config_path) {
            Ok(contents) => {
                let (allow_loopback_pinentry, pinentry_program) = parse_gpg_agent_conf(&contents);
                Ok(GpgLoopbackStatus {
                    allow_loopback_pinentry,
                    pinentry_program,
                    config_path,
                })
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(GpgLoopbackStatus {
                allow_loopback_pinentry: false,
                pinentry_program: None,
                config_path,
            }),
            Err(err) => Err(err),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = gnupg_home;
        Err(crate::unsupported("GPG loopback pinentry detection"))
    }
}

/// Classifies an OpenSSH `SSH_ASKPASS` prompt into a structured [`CredentialPrompt`].
///
/// Distinguishes hardware security-key touch prompts (`SecurityKeyTouch` / `Touch`),
/// host-key or yes/no confirmations (`SshAskpass` / `Confirm`), and passphrase/PIN/password
/// prompts (`SshAskpass` / `Secret`).
pub fn classify_ssh_askpass_prompt(raw_prompt: &str) -> CredentialPrompt {
    let trimmed = raw_prompt.trim();
    let lower = trimmed.to_ascii_lowercase();

    if is_security_key_touch_prompt(&lower) {
        let subject = extract_after_prefix_ci(trimmed, "for key ")
            .map(|s| s.trim_end_matches([':', '.', ' ']).to_owned())
            .filter(|s| !s.is_empty());
        return CredentialPrompt {
            kind: CredentialHandoffKind::SecurityKeyTouch,
            action: PromptAction::Touch,
            title: Some("Security key confirmation".to_owned()),
            prompt: trimmed.to_owned(),
            description: None,
            error_message: None,
            ok_label: Some("Done".to_owned()),
            cancel_label: Some("Cancel".to_owned()),
            subject,
        };
    }

    if is_ssh_confirmation_prompt(&lower) {
        let subject = extract_quoted_after_ci(trimmed, "authenticity of host ");
        return CredentialPrompt {
            kind: CredentialHandoffKind::SshAskpass,
            action: PromptAction::Confirm,
            title: Some("SSH host confirmation".to_owned()),
            prompt: trimmed.to_owned(),
            description: None,
            error_message: None,
            ok_label: Some("Yes".to_owned()),
            cancel_label: Some("No".to_owned()),
            subject,
        };
    }

    let subject = extract_ssh_secret_subject(trimmed);
    let title = if lower.contains("pin") {
        "SSH PIN"
    } else if lower.contains("passphrase") {
        "SSH passphrase"
    } else {
        "SSH authentication"
    };

    CredentialPrompt {
        kind: CredentialHandoffKind::SshAskpass,
        action: PromptAction::Secret,
        title: Some(title.to_owned()),
        prompt: trimmed.to_owned(),
        description: None,
        error_message: None,
        ok_label: Some("Unlock".to_owned()),
        cancel_label: Some("Cancel".to_owned()),
        subject,
    }
}

fn is_security_key_touch_prompt(lower: &str) -> bool {
    lower.contains("confirm user presence")
        || lower.contains("touch your yubikey")
        || lower.contains("tap your yubikey")
        || lower.contains("touch your security key")
        || lower.contains("tap your security key")
        || lower.contains("press the button on your security key")
}

fn is_ssh_confirmation_prompt(lower: &str) -> bool {
    lower.contains("authenticity of host")
        || lower.contains("are you sure you want to continue connecting")
        || lower.contains("(yes/no")
        || lower.contains("(y/n)")
}

fn extract_after_prefix_ci<'a>(text: &'a str, needle_lower: &str) -> Option<&'a str> {
    let lower = text.to_ascii_lowercase();
    let idx = lower.find(needle_lower)?;
    let start = idx + needle_lower.len();
    text.get(start..)
}

fn extract_quoted_after_ci(text: &str, needle_lower: &str) -> Option<String> {
    let rest = extract_after_prefix_ci(text, needle_lower)?.trim_start();
    let quote = rest.chars().next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    let inner = &rest[quote.len_utf8()..];
    let end = inner.find(quote)?;
    let value = inner[..end].trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn extract_ssh_secret_subject(text: &str) -> Option<String> {
    if let Some(key_path) = extract_quoted_after_ci(text, "for key ") {
        return Some(key_path);
    }
    if let Some(rest) = extract_after_prefix_ci(text, "for ") {
        let candidate = rest
            .trim()
            .trim_end_matches([':', ' '])
            .trim_matches(['\'', '"']);
        if !candidate.is_empty() {
            return Some(candidate.to_owned());
        }
    }
    let lower = text.to_ascii_lowercase();
    if let Some(idx) = lower.find("'s password") {
        let target = text[..idx].trim();
        if !target.is_empty() {
            return Some(target.to_owned());
        }
    }
    None
}

fn decode_assuan_percent_bytes(input: &str) -> Zeroizing<Vec<u8>> {
    let bytes = input.as_bytes();
    let mut out = Zeroizing::new(Vec::with_capacity(bytes.len()));
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn decode_assuan_percent_zeroizing(input: &str) -> Zeroizing<String> {
    let mut bytes = decode_assuan_percent_bytes(input);
    let raw = std::mem::take(&mut *bytes);
    match String::from_utf8(raw) {
        Ok(text) => Zeroizing::new(text),
        Err(err) => {
            let bad = Zeroizing::new(err.into_bytes());
            Zeroizing::new(String::from_utf8_lossy(&bad).into_owned())
        }
    }
}

/// Decodes Assuan percent-escapes (`%XX`) into UTF-8 text.
pub fn decode_assuan_percent(input: &str) -> String {
    let out = decode_assuan_percent_bytes(input);
    String::from_utf8_lossy(&out).into_owned()
}

fn encoded_assuan_len(input: &str) -> usize {
    input
        .chars()
        .map(|ch| match ch {
            '%' | '\r' | '\n' | '\0' => 3,
            _ => ch.len_utf8(),
        })
        .sum()
}

/// Encodes Assuan `D <data>` payload text, escaping `%`, `\r`, `\n`, and `\0` into a zero-on-drop buffer.
pub fn encode_assuan_data(input: &str) -> Zeroizing<String> {
    let mut out = Zeroizing::new(String::with_capacity(encoded_assuan_len(input)));
    for ch in input.chars() {
        match ch {
            '%' => out.push_str("%25"),
            '\r' => out.push_str("%0D"),
            '\n' => out.push_str("%0A"),
            '\0' => out.push_str("%00"),
            _ => out.push(ch),
        }
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn sanitize_single_line(input: &str) -> String {
    input
        .chars()
        .map(|c| {
            if c == '\r' || c == '\n' || c == '\0' {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Result of feeding one Assuan command line to [`AssuanSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssuanStep {
    /// Blank or `#` comment line ignored without emitting a response.
    Ignore,
    /// Immediate response lines to send back to `gpg-agent`.
    Respond(String),
    /// A credential prompt that must be answered before writing a response.
    Prompt(CredentialPrompt),
    /// Final `OK closing connection\n` response ending the Assuan session.
    Bye(String),
}

/// Stateful parser and responder for the GnuPG `pinentry` Assuan line protocol.
#[derive(Debug, Default)]
pub struct AssuanSession {
    title: Option<String>,
    prompt: Option<String>,
    description: Option<String>,
    error_message: Option<String>,
    ok_label: Option<String>,
    cancel_label: Option<String>,
    key_info: Option<String>,
}

impl AssuanSession {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn greeting() -> &'static str {
        ASSUAN_GREETING
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Feeds one line from `gpg-agent` (with or without trailing `\r\n`) and returns the next step.
    pub fn feed_line(&mut self, raw_line: &str) -> AssuanStep {
        let line = raw_line.trim_end_matches(['\r', '\n']).trim_start();
        if line.is_empty() || line.starts_with('#') {
            return AssuanStep::Ignore;
        }

        let mut parts = line.splitn(2, |c: char| c.is_ascii_whitespace());
        let cmd = parts.next().unwrap_or("").to_ascii_uppercase();
        let arg = parts.next().map(str::trim_start).unwrap_or("");

        match cmd.as_str() {
            "SETDESC" => {
                self.description = Some(decode_assuan_percent(arg));
                AssuanStep::Respond("OK\n".to_owned())
            }
            "SETPROMPT" => {
                self.prompt = Some(decode_assuan_percent(arg));
                AssuanStep::Respond("OK\n".to_owned())
            }
            "SETTITLE" => {
                self.title = Some(decode_assuan_percent(arg));
                AssuanStep::Respond("OK\n".to_owned())
            }
            "SETERROR" => {
                self.error_message = Some(decode_assuan_percent(arg));
                AssuanStep::Respond("OK\n".to_owned())
            }
            "SETOK" => {
                self.ok_label = Some(decode_assuan_percent(arg));
                AssuanStep::Respond("OK\n".to_owned())
            }
            "SETCANCEL" => {
                self.cancel_label = Some(decode_assuan_percent(arg));
                AssuanStep::Respond("OK\n".to_owned())
            }
            "SETKEYINFO" => {
                let decoded = decode_assuan_percent(arg);
                self.key_info = (!decoded.is_empty()).then_some(decoded);
                AssuanStep::Respond("OK\n".to_owned())
            }
            "SETNOTOK" | "SETREPEAT" | "SETREPEATERROR" | "SETQUALITYBAR" | "SETQUALITYBAR_TT"
            | "OPTION" | "NOP" => AssuanStep::Respond("OK\n".to_owned()),
            "RESET" => {
                self.reset();
                AssuanStep::Respond("OK\n".to_owned())
            }
            "GETINFO" => self.handle_getinfo(arg),
            "GETPIN" => {
                let prompt = self.build_prompt(PromptAction::Secret, "Passphrase:");
                self.error_message = None;
                AssuanStep::Prompt(prompt)
            }
            "CONFIRM" => {
                let prompt = self.build_prompt(PromptAction::Confirm, "Confirm");
                self.error_message = None;
                AssuanStep::Prompt(prompt)
            }
            "MESSAGE" => {
                let prompt = self.build_prompt(PromptAction::Confirm, "Notice");
                self.error_message = None;
                AssuanStep::Prompt(prompt)
            }
            "BYE" => AssuanStep::Bye("OK closing connection\n".to_owned()),
            _ => AssuanStep::Respond(format!(
                "ERR {ASSUAN_ERR_GENERAL} Unknown command <Pinentry>\n"
            )),
        }
    }

    fn handle_getinfo(&self, arg: &str) -> AssuanStep {
        match arg.trim().to_ascii_lowercase().as_str() {
            "flavor" => AssuanStep::Respond("D vapor\nOK\n".to_owned()),
            "version" => AssuanStep::Respond(format!("D {}\nOK\n", env!("CARGO_PKG_VERSION"))),
            "pid" => AssuanStep::Respond(format!("D {}\nOK\n", std::process::id())),
            _ => AssuanStep::Respond(format!(
                "ERR {ASSUAN_ERR_GENERAL} Unknown GETINFO item <Pinentry>\n"
            )),
        }
    }

    fn build_prompt(&self, action: PromptAction, default_prompt: &str) -> CredentialPrompt {
        CredentialPrompt {
            kind: CredentialHandoffKind::GpgPinentry,
            action,
            title: self.title.clone(),
            prompt: self
                .prompt
                .clone()
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| default_prompt.to_owned()),
            description: self.description.clone().filter(|d| !d.is_empty()),
            error_message: self.error_message.clone().filter(|e| !e.is_empty()),
            ok_label: self.ok_label.clone().filter(|v| !v.is_empty()),
            cancel_label: self.cancel_label.clone().filter(|v| !v.is_empty()),
            subject: self.key_info.clone(),
        }
    }

    /// Formats a [`CredentialReply`] into the Assuan response wire bytes (zeroed on drop).
    pub fn format_reply(action: PromptAction, reply: &CredentialReply) -> Zeroizing<String> {
        match (action, reply) {
            (PromptAction::Secret, CredentialReply::Secret(secret)) => {
                let encoded = encode_assuan_data(secret.expose());
                let mut out = Zeroizing::new(String::with_capacity(encoded.len() + 6));
                out.push_str("D ");
                out.push_str(&encoded);
                out.push_str("\nOK\n");
                out
            }
            (PromptAction::Confirm | PromptAction::Touch, CredentialReply::Confirmed) => {
                Zeroizing::new("OK\n".to_owned())
            }
            (_, CredentialReply::Cancelled) => Zeroizing::new(format!(
                "ERR {ASSUAN_ERR_CANCELLED} Operation cancelled <Pinentry>\n"
            )),
            (_, CredentialReply::Error(msg)) => {
                let clean = sanitize_single_line(msg);
                let detail = if clean.is_empty() {
                    "Handoff failed".to_owned()
                } else {
                    clean
                };
                Zeroizing::new(format!("ERR {ASSUAN_ERR_GENERAL} {detail} <Pinentry>\n"))
            }
            (PromptAction::Secret, CredentialReply::Confirmed) => Zeroizing::new(format!(
                "ERR {ASSUAN_ERR_GENERAL} Unexpected confirmation for GETPIN <Pinentry>\n"
            )),
            (PromptAction::Confirm | PromptAction::Touch, CredentialReply::Secret(_)) => {
                Zeroizing::new(format!(
                    "ERR {ASSUAN_ERR_GENERAL} Unexpected secret for CONFIRM <Pinentry>\n"
                ))
            }
        }
    }
}

/// Runs a complete synchronous Assuan `pinentry` conversation over `reader` and `writer`.
pub fn run_assuan_loop<R, W, F>(mut reader: R, mut writer: W, mut handler: F) -> io::Result<()>
where
    R: BufRead,
    W: Write,
    F: FnMut(CredentialPrompt) -> CredentialReply,
{
    writer.write_all(AssuanSession::greeting().as_bytes())?;
    writer.flush()?;

    let mut session = AssuanSession::new();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let read = reader
            .by_ref()
            .take((MAX_ASSUAN_LINE_BYTES + 1) as u64)
            .read_until(b'\n', &mut buf)?;
        if read == 0 {
            break;
        }
        if buf.len() > MAX_ASSUAN_LINE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Assuan command line exceeds size limit",
            ));
        }
        let line = std::str::from_utf8(&buf).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Assuan command line is not valid UTF-8",
            )
        })?;

        match session.feed_line(line) {
            AssuanStep::Ignore => {}
            AssuanStep::Respond(resp) => {
                writer.write_all(resp.as_bytes())?;
                writer.flush()?;
            }
            AssuanStep::Prompt(prompt) => {
                let action = prompt.action;
                let reply = handler(prompt);
                let wire = AssuanSession::format_reply(action, &reply);
                writer.write_all(wire.as_bytes())?;
                writer.flush()?;
            }
            AssuanStep::Bye(resp) => {
                writer.write_all(resp.as_bytes())?;
                writer.flush()?;
                break;
            }
        }
    }
    Ok(())
}

fn push_kv(out: &mut String, key: &str, value: &str) {
    out.push_str(key);
    out.push('=');
    for ch in value.chars() {
        match ch {
            '%' => out.push_str("%25"),
            '\r' => out.push_str("%0D"),
            '\n' => out.push_str("%0A"),
            '\0' => out.push_str("%00"),
            _ => out.push(ch),
        }
    }
    out.push('\n');
}

fn frame_payload(payload: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
    if payload.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "credential handoff frame exceeds size limit",
        ));
    }
    let len = u32::try_from(payload.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "credential handoff frame length overflow",
        )
    })?;
    let mut framed = Zeroizing::new(Vec::with_capacity(4 + payload.len()));
    framed.extend_from_slice(&len.to_be_bytes());
    framed.extend_from_slice(payload);
    Ok(framed)
}

/// Encodes a [`CredentialPrompt`] into a length-prefixed IPC frame.
pub fn encode_prompt_frame(prompt: &CredentialPrompt) -> io::Result<Vec<u8>> {
    let mut body = String::new();
    body.push_str(FRAME_VERSION);
    body.push('\n');
    push_kv(&mut body, "kind", prompt.kind.as_str());
    push_kv(&mut body, "action", prompt.action.as_str());
    push_kv(&mut body, "prompt", &prompt.prompt);
    if let Some(title) = &prompt.title {
        push_kv(&mut body, "title", title);
    }
    if let Some(description) = &prompt.description {
        push_kv(&mut body, "description", description);
    }
    if let Some(error_message) = &prompt.error_message {
        push_kv(&mut body, "error_message", error_message);
    }
    if let Some(ok_label) = &prompt.ok_label {
        push_kv(&mut body, "ok_label", ok_label);
    }
    if let Some(cancel_label) = &prompt.cancel_label {
        push_kv(&mut body, "cancel_label", cancel_label);
    }
    if let Some(subject) = &prompt.subject {
        push_kv(&mut body, "subject", subject);
    }
    Ok(frame_payload(body.as_bytes())?.to_vec())
}

/// Decodes a [`CredentialPrompt`] from the payload bytes of an IPC frame (without length prefix).
pub fn decode_prompt_payload(payload: &[u8]) -> io::Result<CredentialPrompt> {
    if payload.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "credential prompt frame exceeds size limit",
        ));
    }
    let text = std::str::from_utf8(payload).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "credential prompt frame is not valid UTF-8",
        )
    })?;

    let mut version_ok = false;
    let mut kind = None;
    let mut action = None;
    let mut prompt = None;
    let mut title = None;
    let mut description = None;
    let mut error_message = None;
    let mut ok_label = None;
    let mut cancel_label = None;
    let mut subject = None;

    for line in text.lines() {
        if line == FRAME_VERSION {
            version_ok = true;
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "malformed key-value line in credential prompt frame",
            ));
        };
        let decoded = decode_assuan_percent(v);
        match k {
            "kind" => kind = CredentialHandoffKind::from_tag(&decoded),
            "action" => action = PromptAction::from_tag(&decoded),
            "prompt" => prompt = Some(decoded),
            "title" => title = Some(decoded),
            "description" => description = Some(decoded),
            "error_message" => error_message = Some(decoded),
            "ok_label" => ok_label = Some(decoded),
            "cancel_label" => cancel_label = Some(decoded),
            "subject" => subject = Some(decoded),
            _ => {}
        }
    }

    if !version_ok {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing or unsupported credential prompt frame version",
        ));
    }

    Ok(CredentialPrompt {
        kind: kind.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "missing credential handoff kind",
            )
        })?,
        action: action.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "missing credential prompt action",
            )
        })?,
        prompt: prompt.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "missing credential prompt text")
        })?,
        title,
        description,
        error_message,
        ok_label,
        cancel_label,
        subject,
    })
}

/// Encodes a [`CredentialReply`] into a length-prefixed, zero-on-drop IPC frame.
pub fn encode_reply_frame(reply: &CredentialReply) -> io::Result<Zeroizing<Vec<u8>>> {
    let body = match reply {
        CredentialReply::Secret(secret) => {
            let encoded = encode_assuan_data(secret.expose());
            let exact_len =
                FRAME_VERSION.len() + 1 + "status=secret\nsecret=".len() + encoded.len() + 1;
            let mut body = Zeroizing::new(String::with_capacity(exact_len));
            body.push_str(FRAME_VERSION);
            body.push('\n');
            body.push_str("status=secret\nsecret=");
            body.push_str(&encoded);
            body.push('\n');
            debug_assert_eq!(body.len(), exact_len);
            body
        }
        CredentialReply::Confirmed => {
            let exact_len = FRAME_VERSION.len() + 1 + "status=confirmed\n".len();
            let mut body = Zeroizing::new(String::with_capacity(exact_len));
            body.push_str(FRAME_VERSION);
            body.push('\n');
            push_kv(&mut body, "status", "confirmed");
            body
        }
        CredentialReply::Cancelled => {
            let exact_len = FRAME_VERSION.len() + 1 + "status=cancelled\n".len();
            let mut body = Zeroizing::new(String::with_capacity(exact_len));
            body.push_str(FRAME_VERSION);
            body.push('\n');
            push_kv(&mut body, "status", "cancelled");
            body
        }
        CredentialReply::Error(msg) => {
            let exact_len = FRAME_VERSION.len()
                + 1
                + "status=error\nmessage=".len()
                + encoded_assuan_len(msg)
                + 1;
            let mut body = Zeroizing::new(String::with_capacity(exact_len));
            body.push_str(FRAME_VERSION);
            body.push('\n');
            push_kv(&mut body, "status", "error");
            push_kv(&mut body, "message", msg);
            body
        }
    };
    frame_payload(body.as_bytes())
}

/// Decodes a [`CredentialReply`] from the payload bytes of an IPC frame (without length prefix).
pub fn decode_reply_payload(payload: &[u8]) -> io::Result<CredentialReply> {
    if payload.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "credential reply frame exceeds size limit",
        ));
    }
    let text = std::str::from_utf8(payload).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "credential reply frame is not valid UTF-8",
        )
    })?;

    let mut version_ok = false;
    let mut status = None;
    let mut secret: Option<RedactedSecret> = None;
    let mut message = None;

    for line in text.lines() {
        if line == FRAME_VERSION {
            version_ok = true;
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "malformed key-value line in credential reply frame",
            ));
        };
        match k {
            "status" => status = Some(v.to_owned()),
            "secret" => {
                secret = Some(RedactedSecret::from_zeroizing(
                    decode_assuan_percent_zeroizing(v),
                ));
            }
            "message" => message = Some(decode_assuan_percent(v)),
            _ => {}
        }
    }

    if !version_ok {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing or unsupported credential reply frame version",
        ));
    }

    match status.as_deref() {
        Some("secret") => Ok(CredentialReply::Secret(secret.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "missing secret payload in reply",
            )
        })?)),
        Some("confirmed") => Ok(CredentialReply::Confirmed),
        Some("cancelled") => Ok(CredentialReply::Cancelled),
        Some("error") => Ok(CredentialReply::Error(
            message.unwrap_or_else(|| "credential handoff failed".to_owned()),
        )),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unknown credential reply status",
        )),
    }
}

#[cfg(unix)]
fn read_frame<R: Read>(reader: &mut R) -> io::Result<Zeroizing<Vec<u8>>> {
    let mut header = [0u8; 4];
    reader.read_exact(&mut header)?;
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "credential handoff frame size out of bounds",
        ));
    }
    let mut payload = Zeroizing::new(vec![0u8; len]);
    reader.read_exact(&mut payload)?;
    Ok(payload)
}

#[cfg(unix)]
fn verify_peer_uid(stream: &std::os::unix::net::UnixStream) -> io::Result<()> {
    use std::os::unix::io::AsRawFd as _;

    // SAFETY: `geteuid` takes no arguments and returns the caller's effective UID.
    let expected_uid = unsafe { libc::geteuid() };

    #[cfg(any(target_os = "linux", target_os = "android"))]
    let peer_uid = {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `cred` and `len` point to valid writable storage matching `SO_PEERCRED`.
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        cred.uid
    };

    #[cfg(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    let peer_uid = {
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        // SAFETY: `uid` and `gid` are valid writable out-parameters for `getpeereid`.
        let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        uid
    };

    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )))]
    let peer_uid: libc::uid_t = {
        let _ = (stream, expected_uid);
        return Err(crate::unsupported("credential handoff peer UID check"));
    };

    if peer_uid != expected_uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "credential handoff peer UID does not match listener owner",
        ));
    }
    Ok(())
}

/// Private loopback Unix-socket listener for a wrapped session's credential handoffs.
pub struct HandoffListener {
    path: PathBuf,
    #[cfg(unix)]
    listener: std::os::unix::net::UnixListener,
}

impl HandoffListener {
    /// Binds a private (`0600`) Unix domain socket at `path`, removing any stale socket first.
    ///
    /// Returns [`io::ErrorKind::Unsupported`] on non-Unix platforms.
    pub fn bind(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
            use std::os::unix::net::UnixListener;

            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                crate::private_file::create_dir(parent, true)?;
            }
            match std::fs::symlink_metadata(path) {
                Ok(meta) => {
                    if meta.file_type().is_socket() {
                        std::fs::remove_file(path)?;
                    } else {
                        return Err(io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            "refusing to replace non-socket path for credential handoff listener",
                        ));
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
            let listener = UnixListener::bind(path)?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            listener.set_nonblocking(true)?;
            Ok(Self {
                path: path.to_path_buf(),
                listener,
            })
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            Err(crate::unsupported("credential handoff listener"))
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Waits up to `timeout` for a single helper connection, dispatches its prompt, and writes the reply.
    pub fn accept_one(
        &self,
        timeout: Duration,
        handler: impl FnOnce(CredentialPrompt) -> CredentialReply,
    ) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd as _;
            use std::time::Instant;

            let deadline = Instant::now() + timeout;
            let mut stream = loop {
                match self.listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        let rem = deadline.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "timed out waiting for credential handoff client",
                            ));
                        }
                        let wait_ms = rem.as_millis().min(i32::MAX as u128) as libc::c_int;
                        let mut pfd = libc::pollfd {
                            fd: self.listener.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        };
                        // SAFETY: `pfd` points to one valid `pollfd` struct.
                        let ready = unsafe { libc::poll(&mut pfd, 1, wait_ms.max(1)) };
                        if ready < 0 {
                            let err = io::Error::last_os_error();
                            if err.kind() == io::ErrorKind::Interrupted {
                                continue;
                            }
                            return Err(err);
                        }
                        if ready == 0 {
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "timed out waiting for credential handoff client",
                            ));
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => return Err(err),
                }
            };

            verify_peer_uid(&stream)?;
            stream.set_nonblocking(false)?;
            let io_timeout = deadline
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(100));
            stream.set_read_timeout(Some(io_timeout))?;
            stream.set_write_timeout(Some(io_timeout))?;

            let payload = read_frame(&mut stream)?;
            let prompt = decode_prompt_payload(&payload)?;
            let reply = handler(prompt);
            let encoded = encode_reply_frame(&reply)?;
            stream.write_all(&encoded)?;
            stream.flush()?;
            Ok(())
        }
        #[cfg(not(unix))]
        {
            let _ = (timeout, handler);
            Err(crate::unsupported("credential handoff listener"))
        }
    }
}

impl Drop for HandoffListener {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Sends a [`CredentialPrompt`] to a session's loopback handoff socket and returns its reply.
///
/// Returns [`io::ErrorKind::Unsupported`] on non-Unix platforms.
pub fn request_handoff(
    socket_path: &Path,
    prompt: &CredentialPrompt,
    timeout: Duration,
) -> io::Result<CredentialReply> {
    #[cfg(unix)]
    {
        use std::os::unix::net::UnixStream;

        let mut stream = UnixStream::connect(socket_path)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;

        let frame = encode_prompt_frame(prompt)?;
        stream.write_all(&frame)?;
        stream.flush()?;

        let payload = read_frame(&mut stream)?;
        decode_reply_payload(&payload)
    }
    #[cfg(not(unix))]
    {
        let _ = (socket_path, prompt, timeout);
        Err(crate::unsupported("credential handoff IPC"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_never_appear_in_debug_or_display() {
        let canary = "vcanary_super_secret_passphrase_98765";
        let secret = RedactedSecret::new(canary);
        assert_eq!(secret.expose(), canary);
        assert_eq!(secret.len(), canary.len());
        assert!(!secret.is_empty());

        let debug_secret = format!("{secret:?}");
        let display_secret = format!("{secret}");
        assert!(!debug_secret.contains(canary));
        assert!(!display_secret.contains(canary));
        assert!(debug_secret.contains("[redacted]"));
        assert_eq!(display_secret, "[redacted]");

        let reply = CredentialReply::Secret(secret);
        let debug_reply = format!("{reply:?}");
        let display_reply = format!("{reply}");
        assert!(!debug_reply.contains(canary));
        assert!(!display_reply.contains(canary));
        assert!(debug_reply.contains("[redacted]"));
        assert!(display_reply.contains("[redacted]"));
    }

    #[test]
    fn classifies_ssh_askpass_passphrase_and_pin_prompts() {
        let p1 =
            classify_ssh_askpass_prompt("Enter passphrase for key '/home/alice/.ssh/id_ed25519': ");
        assert_eq!(p1.kind, CredentialHandoffKind::SshAskpass);
        assert_eq!(p1.action, PromptAction::Secret);
        assert_eq!(p1.subject.as_deref(), Some("/home/alice/.ssh/id_ed25519"));

        let p2 = classify_ssh_askpass_prompt("Enter PIN for ED25519-SK key SHA256:abc123: ");
        assert_eq!(p2.kind, CredentialHandoffKind::SshAskpass);
        assert_eq!(p2.action, PromptAction::Secret);
        assert_eq!(p2.title.as_deref(), Some("SSH PIN"));
        assert_eq!(p2.subject.as_deref(), Some("ED25519-SK key SHA256:abc123"));

        let p3 = classify_ssh_askpass_prompt("git@github.com's password: ");
        assert_eq!(p3.kind, CredentialHandoffKind::SshAskpass);
        assert_eq!(p3.action, PromptAction::Secret);
        assert_eq!(p3.subject.as_deref(), Some("git@github.com"));
    }

    #[test]
    fn classifies_ssh_security_key_touch_prompts() {
        let p1 =
            classify_ssh_askpass_prompt("Confirm user presence for key ED25519-SK SHA256:xyz789");
        assert_eq!(p1.kind, CredentialHandoffKind::SecurityKeyTouch);
        assert_eq!(p1.action, PromptAction::Touch);
        assert_eq!(p1.subject.as_deref(), Some("ED25519-SK SHA256:xyz789"));

        let p2 = classify_ssh_askpass_prompt("Touch your YubiKey to continue.");
        assert_eq!(p2.kind, CredentialHandoffKind::SecurityKeyTouch);
        assert_eq!(p2.action, PromptAction::Touch);
    }

    #[test]
    fn classifies_ssh_host_key_confirmation_prompts() {
        let raw = "The authenticity of host 'github.com (140.82.121.3)' can't be established.\n\
                   ED25519 key fingerprint is SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU.\n\
                   Are you sure you want to continue connecting (yes/no/[fingerprint])?";
        let prompt = classify_ssh_askpass_prompt(raw);
        assert_eq!(prompt.kind, CredentialHandoffKind::SshAskpass);
        assert_eq!(prompt.action, PromptAction::Confirm);
        assert_eq!(prompt.subject.as_deref(), Some("github.com (140.82.121.3)"));
    }

    #[test]
    fn assuan_getpin_and_confirm_protocol_flow() {
        let input = concat!(
            "OPTION grab\n",
            "SETTITLE GPG%20Signing\n",
            "SETDESC Please%20enter%20the%20passphrase%0Afor%20your%20signing%20key.\n",
            "SETPROMPT Passphrase:\n",
            "SETKEYINFO n/ABCDEF123456\n",
            "GETINFO flavor\n",
            "GETPIN\n",
            "SETOK Allow\n",
            "SETCANCEL Deny\n",
            "CONFIRM\n",
            "BYE\n",
        );

        let mut prompts = Vec::new();
        let mut output = Vec::new();
        run_assuan_loop(input.as_bytes(), &mut output, |prompt| {
            prompts.push(prompt.clone());
            match prompt.action {
                PromptAction::Secret => {
                    CredentialReply::Secret(RedactedSecret::new("p@ss%word\nline2"))
                }
                PromptAction::Confirm => CredentialReply::Confirmed,
                PromptAction::Touch => CredentialReply::Confirmed,
            }
        })
        .unwrap();

        assert_eq!(prompts.len(), 2);
        assert_eq!(prompts[0].kind, CredentialHandoffKind::GpgPinentry);
        assert_eq!(prompts[0].action, PromptAction::Secret);
        assert_eq!(prompts[0].title.as_deref(), Some("GPG Signing"));
        assert_eq!(
            prompts[0].description.as_deref(),
            Some("Please enter the passphrase\nfor your signing key.")
        );
        assert_eq!(prompts[0].subject.as_deref(), Some("n/ABCDEF123456"));

        assert_eq!(prompts[1].action, PromptAction::Confirm);
        assert_eq!(prompts[1].ok_label.as_deref(), Some("Allow"));
        assert_eq!(prompts[1].cancel_label.as_deref(), Some("Deny"));

        let wire = String::from_utf8(output).unwrap();
        assert!(wire.starts_with(ASSUAN_GREETING));
        assert!(wire.contains("D vapor\nOK\n"));
        assert!(wire.contains("D p@ss%25word%0Aline2\nOK\n"));
        assert!(wire.ends_with("OK closing connection\n"));
    }

    #[test]
    fn assuan_cancel_and_error_responses() {
        let cancelled =
            AssuanSession::format_reply(PromptAction::Secret, &CredentialReply::Cancelled);
        assert_eq!(
            cancelled.as_str(),
            format!("ERR {ASSUAN_ERR_CANCELLED} Operation cancelled <Pinentry>\n")
        );

        let errored = AssuanSession::format_reply(
            PromptAction::Confirm,
            &CredentialReply::Error("bridge\ndisconnected".to_owned()),
        );
        assert_eq!(
            errored.as_str(),
            format!("ERR {ASSUAN_ERR_GENERAL} bridge disconnected <Pinentry>\n")
        );

        let mismatch =
            AssuanSession::format_reply(PromptAction::Secret, &CredentialReply::Confirmed);
        assert!(mismatch.starts_with(&format!("ERR {ASSUAN_ERR_GENERAL} ")));
    }

    #[test]
    fn parses_gpg_agent_conf_loopback_and_pinentry_program() {
        let conf = "\
            # comment\n\
            default-cache-ttl 600\n\
            allow-loopback-pinentry\n\
            pinentry-program /opt/homebrew/bin/pinentry-mac\n\
        ";
        let (allow, program) = parse_gpg_agent_conf(conf);
        assert!(allow);
        assert_eq!(program.as_deref(), Some("/opt/homebrew/bin/pinentry-mac"));

        let (allow_empty, program_empty) = parse_gpg_agent_conf("# allow-loopback-pinentry\n");
        assert!(!allow_empty);
        assert!(program_empty.is_none());
    }

    #[test]
    fn ipc_frames_round_trip_prompts_and_replies() {
        let prompt = CredentialPrompt {
            kind: CredentialHandoffKind::GpgPinentry,
            action: PromptAction::Secret,
            title: Some("Sign commit".to_owned()),
            prompt: "Passphrase:".to_owned(),
            description: Some("Line 1\n100% verified".to_owned()),
            error_message: Some("Bad passphrase".to_owned()),
            ok_label: Some("Unlock".to_owned()),
            cancel_label: Some("Cancel".to_owned()),
            subject: Some("keygrip-1".to_owned()),
        };

        let framed = encode_prompt_frame(&prompt).unwrap();
        let len = u32::from_be_bytes(framed[..4].try_into().unwrap()) as usize;
        assert_eq!(len, framed.len() - 4);
        let decoded = decode_prompt_payload(&framed[4..]).unwrap();
        assert_eq!(decoded, prompt);

        let replies = [
            CredentialReply::Secret(RedactedSecret::new("s%cr\net")),
            CredentialReply::Confirmed,
            CredentialReply::Cancelled,
            CredentialReply::Error("timed out".to_owned()),
        ];
        for reply in replies {
            let wire = encode_reply_frame(&reply).unwrap();
            let decoded_reply = decode_reply_payload(&wire[4..]).unwrap();
            assert_eq!(decoded_reply, reply);
        }

        assert!(decode_prompt_payload(b"not-a-valid-frame").is_err());
        assert!(decode_reply_payload(b"v=1\nstatus=unknown\n").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn handoff_env_builds_expected_variables_and_rejects_control_chars() {
        let env = build_handoff_env(&HandoffEnvConfig {
            askpass_helper: Path::new("/usr/local/bin/vapor-askpass"),
            socket_path: Path::new("/tmp/vapor-cred.sock"),
            session_id: "sess-401",
            gpg_tty: Some("/dev/ttys004"),
            force_ssh_askpass: true,
        })
        .unwrap();

        let map: std::collections::BTreeMap<_, _> = env.into_iter().collect();
        assert_eq!(
            map.get(HANDOFF_SOCKET_ENV).map(String::as_str),
            Some("/tmp/vapor-cred.sock")
        );
        assert_eq!(
            map.get(HANDOFF_SESSION_ENV).map(String::as_str),
            Some("sess-401")
        );
        assert_eq!(
            map.get(SSH_ASKPASS_ENV).map(String::as_str),
            Some("/usr/local/bin/vapor-askpass")
        );
        assert_eq!(
            map.get(SSH_ASKPASS_REQUIRE_ENV).map(String::as_str),
            Some("force")
        );
        assert_eq!(
            map.get(PINENTRY_USER_DATA_ENV).map(String::as_str),
            Some("vapor-handoff:sess-401")
        );
        assert_eq!(
            map.get(GPG_TTY_ENV).map(String::as_str),
            Some("/dev/ttys004")
        );

        let bad = build_handoff_env(&HandoffEnvConfig {
            askpass_helper: Path::new("/usr/local/bin/vapor-askpass"),
            socket_path: Path::new("/tmp/vapor-cred.sock"),
            session_id: "sess\n401",
            gpg_tty: None,
            force_ssh_askpass: true,
        });
        assert_eq!(bad.unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(unix)]
    #[test]
    fn loopback_unix_socket_handoff_round_trip_and_timeout() {
        let unique = format!(
            "vapor-cred-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        let sock_path = dir.join("handoff.sock");

        let listener = HandoffListener::bind(&sock_path).unwrap();
        let prompt = classify_ssh_askpass_prompt("Enter passphrase for key '/tmp/id_ed25519': ");
        let client_sock = sock_path.clone();
        let client_prompt = prompt.clone();

        let client = std::thread::spawn(move || {
            request_handoff(&client_sock, &client_prompt, Duration::from_secs(2))
        });

        listener
            .accept_one(Duration::from_secs(2), |received| {
                assert_eq!(received, prompt);
                CredentialReply::Secret(RedactedSecret::new("vcanary_loopback_secret"))
            })
            .unwrap();

        let reply = client.join().unwrap().unwrap();
        match reply {
            CredentialReply::Secret(secret) => {
                assert_eq!(secret.expose(), "vcanary_loopback_secret")
            }
            other => panic!("expected secret reply, got {other:?}"),
        }

        // Accepting with no client times out promptly rather than hanging.
        let timeout_err = listener
            .accept_one(Duration::from_millis(20), |_| CredentialReply::Cancelled)
            .unwrap_err();
        assert_eq!(timeout_err.kind(), io::ErrorKind::TimedOut);

        drop(listener);
        assert!(!sock_path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn utf8_non_ascii_passphrases_and_prompts_round_trip() {
        let secret = "pässwörd-🔑%100\nline2\0tail";
        let encoded = encode_assuan_data(secret);
        assert_eq!(decode_assuan_percent(&encoded), secret);

        // Assuan loop round-trip with non-ASCII passphrase.
        let mut output = Vec::new();
        run_assuan_loop(b"GETPIN\nBYE\n".as_slice(), &mut output, |_| {
            CredentialReply::Secret(RedactedSecret::new("pässwörd-🔑"))
        })
        .unwrap();
        let wire = String::from_utf8(output).unwrap();
        assert!(wire.contains("D pässwörd-🔑\nOK\n"));

        // IPC prompt and reply frame round-trips with non-ASCII UTF-8.
        let prompt = CredentialPrompt {
            kind: CredentialHandoffKind::GpgPinentry,
            action: PromptAction::Secret,
            title: Some("Schlüssel entsperren 🔑".to_owned()),
            prompt: "Passwort:".to_owned(),
            description: Some("Für Schlüssel «id_ed25519»\n100% sicher".to_owned()),
            error_message: Some("Ungültiges Passwort".to_owned()),
            ok_label: Some("Öffnen".to_owned()),
            cancel_label: Some("Abbrechen".to_owned()),
            subject: Some("clé-🔑".to_owned()),
        };
        let prompt_frame = encode_prompt_frame(&prompt).unwrap();
        let decoded_prompt = decode_prompt_payload(&prompt_frame[4..]).unwrap();
        assert_eq!(decoded_prompt, prompt);

        let reply = CredentialReply::Secret(RedactedSecret::new(secret));
        let reply_frame = encode_reply_frame(&reply).unwrap();
        let decoded_reply = decode_reply_payload(&reply_frame[4..]).unwrap();
        assert_eq!(decoded_reply, reply);
    }

    #[test]
    fn assuan_loop_rejects_oversized_lines_without_unbounded_read() {
        let mut huge_with_newline = b"SETDESC ".to_vec();
        huge_with_newline.resize(MAX_ASSUAN_LINE_BYTES + 64, b'a');
        huge_with_newline.push(b'\n');

        let mut out = Vec::new();
        let err = run_assuan_loop(huge_with_newline.as_slice(), &mut out, |_| {
            CredentialReply::Cancelled
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        let huge_no_newline = vec![b'a'; MAX_ASSUAN_LINE_BYTES + 1];
        let mut out2 = Vec::new();
        let err2 = run_assuan_loop(huge_no_newline.as_slice(), &mut out2, |_| {
            CredentialReply::Cancelled
        })
        .unwrap_err();
        assert_eq!(err2.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn assuan_comments_and_blank_lines_emit_no_response() {
        let mut session = AssuanSession::new();
        assert_eq!(session.feed_line("\n"), AssuanStep::Ignore);
        assert_eq!(session.feed_line("   \r\n"), AssuanStep::Ignore);
        assert_eq!(session.feed_line("# comment line\n"), AssuanStep::Ignore);

        let input = "# leading comment\n\n   \nBYE\n";
        let mut output = Vec::new();
        run_assuan_loop(input.as_bytes(), &mut output, |_| {
            CredentialReply::Cancelled
        })
        .unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            format!("{ASSUAN_GREETING}OK closing connection\n")
        );
    }

    #[cfg(unix)]
    #[test]
    fn bind_refuses_regular_file_and_symlink() {
        use std::os::unix::fs::symlink;

        let unique = format!(
            "vapor-cred-safety-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&dir).unwrap();

        // Regular file must not be removed or replaced.
        let regular = dir.join("regular.txt");
        std::fs::write(&regular, b"keep me").unwrap();
        let err = HandoffListener::bind(&regular).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&regular).unwrap(), b"keep me");

        // Symlink to existing file must not be removed or followed.
        let link = dir.join("link.sock");
        symlink(&regular, &link).unwrap();
        let err = HandoffListener::bind(&link).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read(&regular).unwrap(), b"keep me");

        // Dangling symlink must also be refused.
        let dangling = dir.join("dangling.sock");
        symlink(dir.join("nonexistent"), &dangling).unwrap();
        let err = HandoffListener::bind(&dangling).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert!(
            std::fs::symlink_metadata(&dangling)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
