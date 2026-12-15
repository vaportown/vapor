// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Outbound secret-scrubbing boundary preventing credentials or host-private paths from entering
//! `_vapor_outbox` or leaving the host via D1/R2 sync.

use serde_json::Value;

fn decimal(part: &str) -> bool {
    !part.is_empty()
        && (part == "0" || !part.starts_with('0'))
        && part.len() <= 20
        && part.bytes().all(|byte| byte.is_ascii_digit())
        && part.parse::<u64>().is_ok()
}

/// Host-minted task identifiers end their fixed prefix in the generic bearer marker.
pub(crate) fn is_host_task_id(value: &str) -> bool {
    value
        .strip_prefix("task-")
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(time, sequence)| decimal(time) && decimal(sequence))
}

/// Each resume keeps the original task ID and adds one decimal suffix after `-resume-`.
fn task_base(id: &str) -> Option<&str> {
    let base = match id.split_once("-resume-") {
        Some((base, at)) if decimal(at) => base,
        Some(_) => return None,
        None => id,
    };
    is_host_task_id(base).then_some(base)
}

/// Preserve identity only in the typed positions of a matching task record.
/// Older outbox rows can carry the exact scrubbed spelling of their primary key.
/// After this step, the outbox calls `blank_task_envelope` on every send to
/// clear the local title and pin without losing this identity.
// spec[impl sync.compat.released-apps+2]
pub(crate) fn scrub_task_envelope(pk: &str, envelope: &mut Value) {
    let base = task_base(pk).filter(|_| {
        envelope["id"]
            .as_str()
            .is_some_and(|id| id == pk || id == scrub_text_secrets(pk).0)
    });
    // A second resume can refer to the first one. Never guess a masked predecessor.
    let from = base.filter(|&base| base != pk).and_then(|base| {
        envelope["facets"][vapor_proto::RESUME_FACET]["from"]
            .as_str()
            .filter(|&from| from != pk && task_base(from) == Some(base))
            .map(str::to_owned)
    });
    scrub_secrets(envelope);
    if base.is_some() {
        envelope["id"] = Value::String(pk.to_owned());
    }
    if let Some(from) = from {
        envelope["facets"][vapor_proto::RESUME_FACET]["from"] = Value::String(from);
    }
}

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

/// Title a session record carries off its host when no person chose one.
pub const UNKNOWN_HOST_TITLE: &str = "Session on another computer";

/// Session record fields that hold a person's words or a path and leave the host empty.
pub const UNSENT_TASK_TEXT: &[&str] = &["prompt", "cwd", "project", "headline", "rex_session"];

/// Empties the prompt, folder, automatic title, project, headline, terminal session
/// names, and attention message of a `core_tasks` envelope in place, leaving every key
/// where released decoders expect it. A queued title from an older client gets
/// the same neutral text. Apply this only to what leaves the device.
// spec[impl sync.never.prompt]
// spec[impl sync.compat.released-apps+2]
pub fn blank_task_envelope(envelope: &mut Value) {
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
    if fields.contains_key("title") || fields.contains_key("title_pinned") {
        fields.insert("title".into(), Value::String(UNKNOWN_HOST_TITLE.to_owned()));
        fields.insert("title_pinned".into(), Value::Bool(false));
    }
    if let Some(message) = fields
        .get_mut("attention")
        .and_then(Value::as_object_mut)
        .and_then(|attention| attention.get_mut("message"))
    {
        *message = Value::String(String::new());
    }
    if let Some(facets) = fields.get_mut("facets") {
        blank_session_facets(facets);
    }
}

/// Session facet namespaces that leave a device as they are: their values are ids,
/// counters, states, times, a class, a version, a colour, a glyph, or a digest.
pub const SENT_SESSION_FACETS: &[&str] = &[
    "vapor.native_session",
    "vapor.resume",
    "vapor.lost",
    "vapor.trigger",
    "vapor.mission",
    "vapor.routing",
    "vapor.settings",
    "session-art",
];

/// The session facet namespace that leaves with some fields blank.
pub const LANDING_NAMESPACE: &str = "vapor.landing";

/// The landing fields that leave a device as `""`: the repository, the URL, and the
/// free-text detail.
pub const UNSENT_LANDING_FIELDS: &[&str] = &["repo", "url", "detail"];

/// An object whose only key is `_vapor_blob`: an upload reference.
fn upload_reference(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|fields| fields.len() == 1 && fields.contains_key("_vapor_blob"))
}

/// The landing phases a landing leaves with; any other phase is dropped.
pub const LANDING_PHASES: &[&str] = &[
    "checking",
    "failed",
    "merging",
    "merged",
    "advisory",
    "abandoned",
];

/// The longest `fallback_glyph` that leaves a device, in Unicode scalar values.
pub const MAX_ART_GLYPH_CHARS: usize = 2;

/// The largest integer a landing number or count leaves with: the largest integer every
/// JSON reader holds exactly.
const MAX_SENT_INTEGER: u64 = (1 << 53) - 1;

fn empty() -> Value {
    Value::Object(serde_json::Map::new())
}

fn integer_at_most(value: &Value, max: u64) -> bool {
    value.as_u64().is_some_and(|n| n <= max)
}

fn hex(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The landing as it leaves: only its known fields, each only with its known type.
/// `repo`, `url`, and `detail` leave as `""` where present.
fn sent_landing(fields: &serde_json::Map<String, Value>) -> Value {
    let mut sent = serde_json::Map::new();
    for (key, value) in fields {
        let keep = match key.as_str() {
            name if UNSENT_LANDING_FIELDS.contains(&name) => {
                sent.insert(key.clone(), Value::String(String::new()));
                continue;
            }
            "pr" => integer_at_most(value, MAX_SENT_INTEGER),
            "checks_passed" | "checks_total" => integer_at_most(value, u64::from(u32::MAX)),
            "phase" => value.as_str().is_some_and(|p| LANDING_PHASES.contains(&p)),
            "merge" | "merge_refused" => value.is_boolean(),
            _ => false,
        };
        if keep {
            sent.insert(key.clone(), value.clone());
        }
    }
    Value::Object(sent)
}

pub(crate) fn is_icon_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Session art as it leaves: the icon digest (64 lowercase hex digits), a fallback glyph
/// of 1 to [`MAX_ART_GLYPH_CHARS`] non-ASCII, non-control characters, and the accent
/// colour (`#` and 6 or 8 hex digits). Anything else is dropped.
fn sent_art(fields: &serde_json::Map<String, Value>) -> Value {
    let mut sent = serde_json::Map::new();
    for (key, value) in fields {
        let Some(text) = value.as_str() else {
            continue;
        };
        let keep = match key.as_str() {
            "icon_sha256" => is_icon_digest(text),
            "fallback_glyph" => {
                let count = text.chars().count();
                (1..=MAX_ART_GLYPH_CHARS).contains(&count)
                    && text.chars().all(|c| !c.is_ascii() && !c.is_control())
            }
            "accent_hex" => text
                .strip_prefix('#')
                .is_some_and(|digits| matches!(digits.len(), 6 | 8) && hex(digits)),
            _ => false,
        };
        if keep {
            sent.insert(key.clone(), value.clone());
        }
    }
    Value::Object(sent)
}

/// Blanks one session facet as it leaves the device, in place. `vapor.landing` leaves by
/// its typed allow-list, `session-art` by its own, the other [`SENT_SESSION_FACETS`] as
/// they are, and every other namespace as `{}`, so released apps still decode its key. A
/// landing or art value that is not an object, or is an upload reference, leaves as `{}`.
/// The relay applies the same rule; both read `session_facet_blanking.json`.
// spec[impl sync.facets.readable-blank]
// spec[impl sync.facets.allow-list]
// spec[impl sync.facets.typed-fields]
// spec[impl sync.facets.relay-same]
pub fn blank_session_facet(namespace: &str, value: &mut Value) {
    let typed = match namespace {
        LANDING_NAMESPACE => Some(sent_landing as fn(&serde_json::Map<String, Value>) -> Value),
        "session-art" => Some(sent_art as fn(&serde_json::Map<String, Value>) -> Value),
        _ if SENT_SESSION_FACETS.contains(&namespace) => return,
        _ => None,
    };
    *value = match (typed, value.as_object()) {
        (Some(send), Some(fields)) if !upload_reference(value) => send(fields),
        _ => empty(),
    };
}

/// Blanks a session record's facets bag as it leaves the device, in place: every key
/// kept, each value by [`blank_session_facet`]. A bag that is not an object, or is an
/// upload reference, leaves as `{}`.
pub fn blank_session_facets(bag: &mut Value) {
    if upload_reference(bag) || !bag.is_object() {
        *bag = empty();
        return;
    }
    if let Some(namespaces) = bag.as_object_mut() {
        for (namespace, value) in namespaces.iter_mut() {
            blank_session_facet(namespace, value);
        }
    }
}

/// Blanks what leaves the device for one queued op, in place: a session record by
/// [`blank_task_envelope`], and the `value` of a session facet row (key
/// `["session",<id>,<namespace>]`) by [`blank_session_facet`]. Other ops are untouched.
pub fn blank_sent_envelope(namespace: &str, table: &str, pk: &str, envelope: &mut Value) {
    if namespace != "core" {
        return;
    }
    match table {
        "core_tasks" => blank_task_envelope(envelope),
        "core_record_facets" => {
            if let Ok([kind, _, facet]) = serde_json::from_str::<[String; 3]>(pk)
                && kind == "session"
                && let Some(value) = envelope.get_mut("value")
            {
                blank_session_facet(&facet, value);
            }
        }
        _ => {}
    }
}

/// Whether a JSON field names a private value or a host-only path.
pub fn sensitive_field_name(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SENSITIVE_FIELD_NAMES.iter().any(|field| {
        lower
            .strip_suffix(field)
            .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('_'))
    })
}

/// Scrubs secret fields and inline bearer/API tokens from a JSON payload in place.
/// Returns the number of redactions performed.
pub fn scrub_secrets(value: &mut Value) -> usize {
    match value {
        Value::Object(map) => {
            let mut count = 0;
            map.retain(|key, value| {
                let private = sensitive_field_name(key);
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
