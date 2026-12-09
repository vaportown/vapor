//! Outbound secret-scrubbing boundary preventing credentials or host-private paths from entering
//! `_vapor_outbox` or leaving the host via D1/R2 sync.

use serde_json::Value;

const REDACTED: &str = "[REDACTED]";

const SENSITIVE_FIELD_NAMES: &[&str] = &[
    "config_dir",
    "transcript_path",
    "auth_token",
    "access_token",
    "refresh_token",
    "api_key",
    "secret",
    "client_secret",
    "password",
    "authorization",
    "cookie",
    "private_key",
    "configdir",
    "transcriptpath",
    "claudesessionkey",
    "claude_session_key",
    "accesstoken",
    "refreshtoken",
    "id_token",
    "idtoken",
    "apikey",
    "secret_key",
    "secretkey",
    "privatekey",
    "clientsecret",
    "token_hash",
    "__proto__",
    "constructor",
    "prototype",
];

const TOKEN_PREFIXES: &[&str] = &[
    "sk-",
    "sk_live_",
    "sk_test_",
    "rk_live_",
    "rk_test_",
    "whsec_",
    "vpt_",
    "ghu_",
    "ghs_",
    "ghr_",
    "xoxa-",
    "xoxr-",
    "xoxs-",
    "cfut_",
    "cfat_",
    "cfk_",
    "AKIA",
    "sk-ant-",
    "sk-proj-",
    "sk-live-",
    "ghp_",
    "gho_",
    "github_pat_",
    "xoxb-",
    "xoxp-",
    "AIzaSy",
];

/// Title a session record carries off its host when no person chose one, if the host's
/// name is unknown.
pub const UNKNOWN_HOST_TITLE: &str = "Session on another computer";

/// Session record fields that hold a person's words or a path and leave the host empty.
pub const UNSENT_TASK_TEXT: &[&str] = &["prompt", "cwd", "project", "headline", "rex_session"];

/// The title another device shows for a session from `host_name`.
#[must_use]
pub fn neutral_task_title(host_name: Option<&str>) -> String {
    match host_name.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => format!("Session on {name}"),
        None => UNKNOWN_HOST_TITLE.to_owned(),
    }
}

/// Empties the prompt, folder, automatic title, project, headline, terminal session
/// names, and attention message of a `core_tasks` envelope in place, leaving every key
/// where it was: released decoders require them. A title a person pinned is kept. Apply
/// it to what leaves the device, never to the local record.
pub fn blank_task_envelope(envelope: &mut Value, host_name: Option<&str>) {
    let Some(fields) = envelope.as_object_mut() else {
        return;
    };
    for key in UNSENT_TASK_TEXT {
        if let Some(value) = fields.get_mut(*key) {
            *value = Value::String(String::new());
        }
    }
    for key in ["rex_window", "rex_block"] {
        if let Some(value) = fields.get_mut(key) {
            *value = Value::Null;
        }
    }
    if fields.get("title_pinned") != Some(&Value::Bool(true))
        && let Some(title) = fields.get_mut("title")
    {
        *title = Value::String(neutral_task_title(host_name));
    }
    if let Some(message) = fields
        .get_mut("attention")
        .and_then(Value::as_object_mut)
        .and_then(|attention| attention.get_mut("message"))
    {
        *message = Value::String(String::new());
    }
}

/// Scrubs secret fields and inline bearer/API tokens from a JSON payload in place.
/// Returns the number of redactions performed.
pub fn scrub_secrets(value: &mut Value) -> usize {
    match value {
        Value::Object(map) => {
            let mut count = 0;
            map.retain(|key, value| {
                let lower = key.to_ascii_lowercase();
                let private = SENSITIVE_FIELD_NAMES.iter().any(|field| {
                    lower
                        .strip_suffix(field)
                        .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('_'))
                });
                if private {
                    count += 1;
                } else {
                    count += scrub_secrets(value);
                }
                !private
            });
            count
        }
        Value::Array(items) => items.iter_mut().map(scrub_secrets).sum(),
        Value::String(s) => {
            let (text, token_hits) = scrub_text_secrets(s);
            let (cleaned, path_hits) = scrub_local_paths(&text);
            let hits = token_hits + path_hits;
            if hits > 0 {
                *s = cleaned;
            }
            hits
        }
        _ => 0,
    }
}

/// Scrubs inline API keys, Bearer tokens, and JWTs from free-form text.
#[must_use]
pub fn scrub_text_secrets(input: &str) -> (String, usize) {
    if input.contains("PRIVATE KEY-----") {
        return (REDACTED.into(), 1);
    }
    // Ordinary prose and artifact payloads take the optimized substring search path.
    // Keep the same candidate list as the full recognizer below.
    if !["Bearer ", "bearer ", "eyJ"]
        .iter()
        .chain(TOKEN_PREFIXES)
        .any(|p| input.contains(p))
    {
        return (input.to_owned(), 0);
    }
    let mut out = String::with_capacity(input.len());
    let mut hits = 0usize;
    let bytes = input.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        let rem = &input[i..];
        if let Some(rest) = rem
            .strip_prefix("Bearer ")
            .or_else(|| rem.strip_prefix("bearer "))
        {
            let tok_len = token_span_len(rest);
            if tok_len >= 12 {
                out.push_str("Bearer ");
                out.push_str(REDACTED);
                i += 7 + tok_len;
                hits += 1;
                continue;
            }
        }

        if let Some(prefix) = TOKEN_PREFIXES.iter().find(|p| rem.starts_with(*p)) {
            let tok_len = token_span_len(rem);
            if tok_len >= prefix.len() + 8 {
                out.push_str(REDACTED);
                i += tok_len;
                hits += 1;
                continue;
            }
        }

        // JWT pattern: eyJ<base64url>.eyJ<base64url>.<sig>
        if rem.starts_with("eyJ") {
            let jwt_len = jwt_span_len(rem);
            if jwt_len > 0 {
                out.push_str(REDACTED);
                i += jwt_len;
                hits += 1;
                continue;
            }
        }

        let ch = rem.chars().next().expect("i < bytes.len()");
        out.push(ch);
        i += ch.len_utf8();
    }

    (out, hits)
}

fn scrub_local_paths(input: &str) -> (String, usize) {
    if !input.contains("/Users/") && !input.contains("/home/") && !input.contains(r":\Users\") {
        return (input.to_owned(), 0);
    }
    let mut out = String::with_capacity(input.len());
    let mut hits = 0;
    let mut i = 0;
    while i < input.len() {
        let rem = &input[i..];
        // Replace only the host-specific home prefix, including in prose. Remaining path
        // components retain the relative project context for a second machine.
        let unix = rem
            .strip_prefix("/Users/")
            .or_else(|| rem.strip_prefix("/home/"));
        let windows = rem
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
            .then(|| rem.get(1..).and_then(|r| r.strip_prefix(":\\Users\\")))
            .flatten();
        if let Some((rest, separator)) = unix
            .map(|s| (s, '/'))
            .or_else(|| windows.map(|s| (s, '\\')))
        {
            let len = rest
                .find(|ch: char| ch == separator || ch.is_whitespace())
                .unwrap_or(rest.len());
            if len > 0 {
                out.push('~');
                i += rem.len() - rest.len() + len;
                hits += 1;
                continue;
            }
        }
        let ch = rem.chars().next().expect("nonempty");
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, hits)
}

fn token_span_len(s: &str) -> usize {
    s.bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        .count()
}

fn jwt_span_len(s: &str) -> usize {
    let span: usize = s
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        .count();
    let candidate = &s[..span];
    let mut parts = candidate.split('.');
    if let (Some(h), Some(p), Some(sig), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
        && h.len() >= 8
        && p.starts_with("eyJ")
        && sig.len() >= 8
    {
        return span;
    }
    0
}
