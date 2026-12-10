// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The protected item: one JSON document per connection, in the secret store under the
//! connection's id. It holds the value and everything that decides where the value may
//! go (hosts, port, how it authenticates, extra headers, deliveries, flags), so a
//! process that can write `vapor.db` cannot redirect it.
//!
//! Values travel as standard base64 inside the item and in request bodies. Base64
//! needs no JSON escaping, so the parser hands back a slice of the buffer it was given
//! instead of building an unescaped copy of its own that nothing would zero.
//!
//! Hosts are exact DNS names. There are no wildcard entries, so no public-suffix list
//! is consulted here: an exact entry that is itself a public suffix is accepted. The
//! version that adds wildcard entries brings the public-suffix list with them, and
//! every version that delivers a value checks the item's hosts again at the moment of
//! use, rather than trusting what was accepted when the item was written.
//!
//! An item read back is checked as one being written is: its name, its id, and its
//! settings. One that fails, or two live items with one name, are reported to the
//! person by id and used for nothing until one is removed by its id.

use serde::{Deserialize, Serialize};
use vapor_os::secrets::{SecretBytes, Zeroizing};
use vapor_store::connections::ConnectionRow;

/// The item format this build writes and reads.
pub(crate) const FORMAT: u32 = 1;
/// Store keys of live connections start with this; their ids are the keys.
pub(crate) const LIVE_PREFIX: &str = "cn_";
/// Store keys of retired values (rotated away or removed) start with this.
pub(crate) const RETIRED_PREFIX: &str = "rt_";
/// Store keys of a connection's count of wrong values typed start with this, and end
/// with the connection's id.
pub(crate) const LOCK_PREFIX: &str = "lk_";
/// How long a retired value is kept, so the redaction a later version adds can still
/// find old echoes of it.
pub(crate) const RETIRED_KEEP_SECS: u64 = 90 * 24 * 60 * 60;
/// The most retired values kept per connection: the newest ones.
pub(crate) const RETIRED_PER_CONNECTION: usize = 20;

pub(crate) const MIN_VALUE_BYTES: usize = 12;
pub(crate) const MAX_VALUE_BYTES: usize = 8 * 1024;
const MAX_HOSTS: usize = 16;
const MAX_NAME_BYTES: usize = 48;
const MAX_ABOUT_CHARS: usize = 200;
const MAX_HEADERS: usize = 16;
const FP_KEY_BYTES: usize = 32;

/// How the value authenticates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scheme", rename_all = "snake_case")]
pub(crate) enum Auth {
    /// `Authorization: Bearer <value>`.
    Bearer,
    /// `<name>: <prefix><value>`.
    Header {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prefix: Option<String>,
    },
    /// HTTP basic: the value is the password.
    Basic { user: String },
    /// A query parameter. Discouraged: a value in a URL reaches server logs.
    Query { param: String },
}

impl Auth {
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Bearer => "bearer",
            Self::Header { .. } => "header",
            Self::Basic { .. } => "basic",
            Self::Query { .. } => "query",
        }
    }

    /// The header that carries the credential, lowercased, if one does.
    fn credential_header(&self) -> Option<String> {
        match self {
            Self::Bearer | Self::Basic { .. } => Some("authorization".into()),
            Self::Header { name, .. } => Some(name.to_ascii_lowercase()),
            Self::Query { .. } => None,
        }
    }
}

/// Everything about a connection but its id, name, times, and secrets. Nothing here is
/// secret, so it may be printed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Settings {
    pub about: String,
    pub hosts: Vec<String>,
    pub port: u16,
    pub auth: Auth,
    pub extra_headers: Vec<String>,
    pub idempotency_header: Option<String>,
    pub via: Vec<String>,
    pub sensitive: bool,
    pub private: bool,
    pub daily_cap: Option<u32>,
    pub unsafe_get: Vec<String>,
}

/// A live connection read from, or about to be written to, its protected item.
pub(crate) struct Connection {
    pub id: String,
    pub name: String,
    pub settings: Settings,
    pub value: SecretBytes,
    pub fp_key: SecretBytes,
    pub created_at: u64,
    pub rotated_at: Option<u64>,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("settings", &self.settings)
            .field("value", &"[redacted]")
            .field("fp_key", &"[redacted]")
            .field("created_at", &self.created_at)
            .field("rotated_at", &self.rotated_at)
            .finish()
    }
}

/// A value rotated away or removed, kept for [`RETIRED_KEEP_SECS`].
pub(crate) struct Retired {
    pub connection: String,
    pub name: String,
    pub auth: Auth,
    pub value: SecretBytes,
    pub retired_at: u64,
}

impl std::fmt::Debug for Retired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Retired")
            .field("connection", &self.connection)
            .field("name", &self.name)
            .field("auth", &self.auth)
            .field("value", &"[redacted]")
            .field("retired_at", &self.retired_at)
            .finish()
    }
}

#[derive(Serialize, Deserialize)]
struct LiveDoc<'a> {
    format: u32,
    id: String,
    name: String,
    #[serde(flatten)]
    settings: Settings,
    created_at: u64,
    rotated_at: Option<u64>,
    #[serde(borrow)]
    value_b64: &'a str,
    #[serde(borrow)]
    fp_key_b64: &'a str,
}

#[derive(Serialize, Deserialize)]
struct RetiredDoc<'a> {
    format: u32,
    connection: String,
    name: String,
    auth: Auth,
    retired_at: u64,
    #[serde(borrow)]
    value_b64: &'a str,
}

/// A writer into a buffer of fixed capacity that refuses to grow it, so no smaller
/// buffer holding part of a secret is freed without being zeroed.
struct Bounded<'a>(&'a mut Zeroizing<Vec<u8>>);

impl std::io::Write for Bounded<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.0.len() + buf.len() > self.0.capacity() {
            return Err(std::io::Error::other("the item outgrew its buffer"));
        }
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn to_item<T: Serialize>(
    doc: &T,
    secret_len: usize,
    rest: &impl Serialize,
) -> Result<SecretBytes, String> {
    let rest = serde_json::to_vec(rest).map_err(|_| "the item could not be written")?;
    let mut out = Zeroizing::new(Vec::with_capacity(rest.len() * 2 + secret_len + 1024));
    serde_json::to_writer(Bounded(&mut out), doc).map_err(|_| "the item could not be written")?;
    Ok(SecretBytes::from_zeroizing(out))
}

impl Connection {
    /// The protected item's bytes.
    pub(crate) fn to_item(&self) -> Result<SecretBytes, String> {
        let value = self.value.to_base64();
        let fp_key = self.fp_key.to_base64();
        let doc = LiveDoc {
            format: FORMAT,
            id: self.id.clone(),
            name: self.name.clone(),
            settings: self.settings.clone(),
            created_at: self.created_at,
            rotated_at: self.rotated_at,
            value_b64: &value,
            fp_key_b64: &fp_key,
        };
        to_item(
            &doc,
            value.len() + fp_key.len(),
            &(&self.name, &self.settings),
        )
    }

    /// Reads a protected item. Errors name no part of it.
    pub(crate) fn from_item(item: &SecretBytes) -> Result<Self, String> {
        let doc: LiveDoc<'_> = serde_json::from_slice(item.expose())
            .map_err(|_| "a protected item is not readable".to_owned())?;
        if doc.format != FORMAT {
            return Err("a protected item has a format this build does not read".into());
        }
        let value = SecretBytes::from_base64(doc.value_b64)
            .ok_or_else(|| "a protected item is not readable".to_owned())?;
        let fp_key = SecretBytes::from_base64(doc.fp_key_b64)
            .ok_or_else(|| "a protected item is not readable".to_owned())?;
        Ok(Self {
            id: doc.id,
            name: doc.name,
            settings: doc.settings,
            value,
            fp_key,
            created_at: doc.created_at,
            rotated_at: doc.rotated_at,
        })
    }

    /// Checks an item read back as one being written is checked. The refusal names
    /// what failed, never a value.
    pub(crate) fn check_read(&self) -> Result<(), String> {
        check_connection_id(&self.id)?;
        check_name(&self.name)?;
        let mut checked = self.settings.clone();
        check_settings(&mut checked)?;
        if checked != self.settings {
            return Err("its settings are not in the form this build writes".into());
        }
        if self.fp_key.len() != FP_KEY_BYTES {
            return Err("its fingerprint key is not the size this build writes".into());
        }
        check_value(&self.value)
    }

    /// A fresh key for the fingerprint.
    pub(crate) fn new_fp_key() -> Result<SecretBytes, String> {
        SecretBytes::random(FP_KEY_BYTES).map_err(|_| "the system's random source failed".into())
    }

    pub(crate) fn fingerprint(&self) -> String {
        self.value.fingerprint(&self.fp_key)
    }

    /// The display copy's row for this connection.
    pub(crate) fn row(&self) -> ConnectionRow {
        ConnectionRow {
            id: self.id.clone(),
            name: self.name.clone(),
            about: self.settings.about.clone(),
            kind: self.settings.auth.kind().to_owned(),
            hosts: self.settings.hosts.clone(),
            via: self.settings.via.clone(),
            sensitive: self.settings.sensitive,
            private: self.settings.private,
            fingerprint: self.fingerprint(),
            created_at: self.created_at,
            rotated_at: self.rotated_at,
            last_used_at: None,
        }
    }
}

impl Retired {
    pub(crate) fn to_item(&self) -> Result<SecretBytes, String> {
        let value = self.value.to_base64();
        let doc = RetiredDoc {
            format: FORMAT,
            connection: self.connection.clone(),
            name: self.name.clone(),
            auth: self.auth.clone(),
            retired_at: self.retired_at,
            value_b64: &value,
        };
        to_item(&doc, value.len(), &(&self.name, &self.auth))
    }

    pub(crate) fn from_item(item: &SecretBytes) -> Result<Self, String> {
        let doc: RetiredDoc<'_> = serde_json::from_slice(item.expose())
            .map_err(|_| "a retired value is not readable".to_owned())?;
        if doc.format != FORMAT {
            return Err("a retired value has a format this build does not read".into());
        }
        check_connection_id(&doc.connection)?;
        check_name(&doc.name)?;
        check_auth(&doc.auth).map_err(|_| "a retired authentication method is invalid")?;
        let value = SecretBytes::from_base64(doc.value_b64)
            .ok_or_else(|| "a retired value is not readable".to_owned())?;
        check_value(&value)?;
        Ok(Self {
            connection: doc.connection,
            name: doc.name,
            auth: doc.auth,
            value,
            retired_at: doc.retired_at,
        })
    }
}

/// How many wrong values were typed for one connection, and when the last was.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Lockout {
    pub connection: String,
    pub failures: u32,
    pub last_failure_at: u64,
}

impl Lockout {
    pub(crate) fn key(connection: &str) -> String {
        format!("{LOCK_PREFIX}{connection}")
    }

    pub(crate) fn to_item(&self) -> Result<SecretBytes, String> {
        let bytes = serde_json::to_vec(self).map_err(|_| "the count could not be written")?;
        Ok(SecretBytes::copy_of(&bytes))
    }

    pub(crate) fn from_item(item: &SecretBytes) -> Result<Self, String> {
        serde_json::from_slice(item.expose())
            .map_err(|_| "a count of wrong values is not readable".into())
    }
}

/// A connection id or a retired value's key: the prefix, then a ULID (48 bits of
/// milliseconds, 80 random bits) in lowercase Crockford base32.
pub(crate) fn mint_id(prefix: &str, now_ms: u64) -> Result<String, String> {
    const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
    let mut random = [0u8; 10];
    vapor_os::secrets::fill_random(&mut random)
        .map_err(|_| "the system's random source failed".to_owned())?;
    let mut bits: u128 = u128::from(now_ms & ((1 << 48) - 1)) << 80;
    for (i, byte) in random.iter().enumerate() {
        bits |= u128::from(*byte) << (72 - 8 * i);
    }
    let mut out = String::with_capacity(prefix.len() + 26);
    out.push_str(prefix);
    for i in (0..26).rev() {
        out.push(ALPHABET[((bits >> (5 * i)) & 31) as usize] as char);
    }
    Ok(out)
}

fn check_connection_id(id: &str) -> Result<(), String> {
    if id
        .strip_prefix(LIVE_PREFIX)
        .is_some_and(|ulid| ulid.len() == 26 && vapor_os::secrets::valid_key(id))
    {
        Ok(())
    } else {
        Err("its id is not a connection id".into())
    }
}

/// Checks a value the person supplied: 12 bytes to 8 KiB of UTF-8 text with no control
/// characters. Shorter values cannot be redacted safely. The refusal never quotes it.
pub(crate) fn check_value(value: &SecretBytes) -> Result<(), String> {
    let bytes = value.expose();
    if bytes.len() < MIN_VALUE_BYTES {
        return Err("a connection's value is at least 12 bytes".into());
    }
    if bytes.len() > MAX_VALUE_BYTES {
        return Err("a connection's value is at most 8 KiB".into());
    }
    if std::str::from_utf8(bytes).is_err() {
        return Err("a connection's value is UTF-8 text".into());
    }
    if bytes.iter().any(|&b| b < 0x20 || b == 0x7f) {
        return Err("a connection's value has no control characters or line breaks".into());
    }
    Ok(())
}

/// A connection's name: a slug of at most 48 bytes.
pub(crate) fn check_name(name: &str) -> Result<(), String> {
    let ok = (1..=MAX_NAME_BYTES).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(())
    } else {
        Err("a connection's name is 1 to 48 lowercase letters, digits, and '-', starting with a letter or digit".into())
    }
}

/// One host entry, normalised: lowercase ASCII with one trailing dot dropped. This
/// version accepts exact DNS names only. Wildcards wait for the public-suffix check
/// that refuses `*.` of a public suffix; IP literals and `localhost` are refused.
/// Names outside ASCII are refused: write their `xn--` form.
pub(crate) fn normalise_host(entry: &str) -> Result<String, String> {
    let host = entry
        .strip_suffix('.')
        .unwrap_or(entry)
        .to_ascii_lowercase();
    if !host.is_ascii() {
        return Err(format!(
            "{} is not ASCII; write the name's xn-- form",
            printable(entry)
        ));
    }
    if host.starts_with("*.") {
        return Err(format!(
            "{host}: wildcard entries are not accepted yet; list each exact host"
        ));
    }
    let labels: Vec<&str> = host.split('.').collect();
    let label_ok = |l: &&str| {
        (1..=63).contains(&l.len())
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    if host.len() > 253 || labels.len() < 2 || !labels.iter().all(label_ok) {
        return Err(format!("{} is not an exact host name", printable(entry)));
    }
    if labels
        .last()
        .is_some_and(|l| l.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(format!(
            "{host}: IP addresses are not accepted; name the host"
        ));
    }
    if labels.last() == Some(&"localhost") || host == "localhost.localdomain" {
        return Err(format!("{host}: local names are not accepted"));
    }
    Ok(host)
}

/// Text from a request, safe to put in a refusal: printable ASCII, at most 64 chars.
fn printable(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_ascii_graphic())
        .take(64)
        .collect()
}

fn token_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// Header names a session may never send, whatever a connection lists.
fn refused_header(lower: &str) -> bool {
    const REFUSED: &[&str] = &[
        "host",
        ":authority",
        "authorization",
        "proxy-authorization",
        "cookie",
        "forwarded",
        "x-original-url",
        "x-rewrite-url",
        "x-http-method-override",
        "x-http-method",
        "x-method-override",
        "range",
        "if-range",
        "connection",
        "keep-alive",
        "transfer-encoding",
        "te",
        "upgrade",
        "expect",
        "content-length",
        "proxy-connection",
        "trailer",
        "x-forwarded",
        "x-real-ip",
        "x-original-host",
        "x-host",
        "true-client-ip",
    ];
    REFUSED.contains(&lower) || lower.starts_with("x-forwarded-")
}

/// Header names that can never carry the credential.
fn framing_header(lower: &str) -> bool {
    refused_header(lower) && !matches!(lower, "authorization")
}

fn check_auth(auth: &Auth) -> Result<(), String> {
    match auth {
        Auth::Bearer => Ok(()),
        Auth::Header { name, prefix } => {
            if !token_name(name) || framing_header(&name.to_ascii_lowercase()) {
                return Err(format!("{} cannot carry a credential", printable(name)));
            }
            if prefix
                .as_ref()
                .is_some_and(|p| p.len() > 64 || p.bytes().any(|b| !(0x20..0x7f).contains(&b)))
            {
                return Err("a header prefix is at most 64 printable ASCII characters".into());
            }
            Ok(())
        }
        Auth::Basic { user } => {
            if user.is_empty()
                || user.len() > 256
                || user.contains(':')
                || user.chars().any(char::is_control)
            {
                return Err(
                    "a basic user is 1 to 256 characters, with no ':' or control characters".into(),
                );
            }
            Ok(())
        }
        Auth::Query { param } => {
            if !(1..=64).contains(&param.len())
                || !param
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            {
                return Err(
                    "a query parameter name is 1 to 64 letters, digits, '_', '.', or '-'".into(),
                );
            }
            Ok(())
        }
    }
}

/// How a later version may hand the value on. None of them hands the value itself to a
/// session.
const DELIVERIES: &[&str] = &["request", "helper:git"];

/// Checks and normalises settings for an add or an edit.
pub(crate) fn check_settings(settings: &mut Settings) -> Result<(), String> {
    if settings.about.chars().count() > MAX_ABOUT_CHARS
        || settings.about.chars().any(char::is_control)
    {
        return Err("about is at most 200 characters, on one line".into());
    }
    if settings.hosts.is_empty() || settings.hosts.len() > MAX_HOSTS {
        return Err("a connection names 1 to 16 hosts".into());
    }
    let mut hosts = Vec::with_capacity(settings.hosts.len());
    for entry in &settings.hosts {
        let host = normalise_host(entry)?;
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    settings.hosts = hosts;
    if settings.port == 0 {
        return Err("the port is 1 to 65535".into());
    }
    check_auth(&settings.auth)?;
    let credential = settings.auth.credential_header();
    if settings.extra_headers.len() > MAX_HEADERS {
        return Err("a connection lists at most 16 extra headers".into());
    }
    for name in settings
        .extra_headers
        .iter()
        .chain(settings.idempotency_header.iter())
    {
        let lower = name.to_ascii_lowercase();
        if !token_name(name) || refused_header(&lower) || credential.as_deref() == Some(&lower) {
            return Err(format!("{} cannot be sent by a session", printable(name)));
        }
    }
    let mut seen: Vec<String> = Vec::with_capacity(settings.extra_headers.len());
    settings.extra_headers.retain(|name| {
        let lower = name.to_ascii_lowercase();
        let first = !seen.contains(&lower);
        seen.push(lower);
        first
    });
    if settings.via.is_empty() {
        settings.via.push("request".into());
    }
    for via in &settings.via {
        if !DELIVERIES.contains(&via.as_str()) {
            return Err(format!(
                "{} is not a delivery: use request or helper:git",
                printable(via)
            ));
        }
    }
    settings.via.sort();
    settings.via.dedup();
    if settings
        .daily_cap
        .is_some_and(|cap| cap == 0 || cap > 1_000_000)
    {
        return Err("a daily cap is 1 to 1000000 uses".into());
    }
    let mut unsafe_get = Vec::with_capacity(settings.unsafe_get.len());
    for entry in &settings.unsafe_get {
        let host = normalise_host(entry)?;
        if !settings.hosts.contains(&host) {
            return Err(format!(
                "{host} is marked unsafe for GET but is not one of the hosts"
            ));
        }
        if !unsafe_get.contains(&host) {
            unsafe_get.push(host);
        }
    }
    settings.unsafe_get = unsafe_get;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn settings() -> Settings {
        Settings {
            about: "the forge's API".into(),
            hosts: vec!["API.example.com.".into()],
            port: 443,
            auth: Auth::Bearer,
            extra_headers: vec!["X-Api-Version".into()],
            idempotency_header: None,
            via: Vec::new(),
            sensitive: false,
            private: false,
            daily_cap: None,
            unsafe_get: Vec::new(),
        }
    }

    const VALUE: &[u8] = b"vcanary_0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn an_item_round_trips_and_debug_redacts() {
        let mut s = settings();
        check_settings(&mut s).unwrap();
        assert_eq!(s.hosts, ["api.example.com"]);
        assert_eq!(s.via, ["request"]);
        let conn = Connection {
            id: mint_id(LIVE_PREFIX, 1_700_000_000_000).unwrap(),
            name: "forge".into(),
            settings: s,
            value: SecretBytes::copy_of(VALUE),
            fp_key: Connection::new_fp_key().unwrap(),
            created_at: 5,
            rotated_at: None,
        };
        let item = conn.to_item().unwrap();
        let back = Connection::from_item(&item).unwrap();
        assert!(back.value.same_as(&conn.value));
        assert_eq!(back.settings, conn.settings);
        assert_eq!(back.fingerprint(), conn.fingerprint());
        assert_eq!(back.row(), conn.row());
        let debug = format!("{back:?}");
        assert!(!debug.contains("vcanary"), "{debug}");
        let encoded = SecretBytes::copy_of(VALUE).to_base64();
        assert!(!debug.contains(encoded.as_str()));
        assert!(!format!("{:?}", back.row()).contains("vcanary"));

        let retired = Retired {
            connection: conn.id.clone(),
            name: "forge".into(),
            auth: Auth::Basic { user: "me".into() },
            value: SecretBytes::copy_of(VALUE),
            retired_at: 9,
        };
        let back = Retired::from_item(&retired.to_item().unwrap()).unwrap();
        assert!(back.value.same_as(&retired.value));
        assert_eq!(back.auth, retired.auth);
        assert!(!format!("{back:?}").contains("vcanary"));
    }

    #[test]
    fn an_unreadable_item_is_refused_without_quoting_it() {
        let item = SecretBytes::copy_of(b"{\"value_b64\": \"vcanary_\\u0041 not base64\"}");
        let err = Connection::from_item(&item).unwrap_err();
        assert!(!err.contains("vcanary"), "{err}");
    }

    #[test]
    fn ids_are_ulids_with_their_prefix() {
        let a = mint_id(LIVE_PREFIX, 1).unwrap();
        let b = mint_id(LIVE_PREFIX, 1).unwrap();
        assert_eq!(a.len(), 29);
        assert!(a.starts_with("cn_0000000001"), "{a}");
        assert_ne!(a, b);
        assert!(vapor_os::secrets::valid_key(&a));
        assert!(mint_id(RETIRED_PREFIX, 2).unwrap().starts_with("rt_"));
    }

    #[test]
    fn values_are_checked_without_being_quoted() {
        for (bad, why) in [
            (&b"short"[..], "at least 12"),
            (&b"has a\nline break"[..], "control"),
            (&[0xffu8; 16][..], "UTF-8"),
        ] {
            let err = check_value(&SecretBytes::copy_of(bad)).unwrap_err();
            assert!(err.contains(why), "{err}");
        }
        assert!(check_value(&SecretBytes::copy_of(&vec![b'x'; MAX_VALUE_BYTES + 1])).is_err());
        check_value(&SecretBytes::copy_of(VALUE)).unwrap();
    }

    #[test]
    fn names_and_hosts_are_checked() {
        for good in ["github", "a", "my-api-2"] {
            check_name(good).unwrap();
        }
        for bad in ["", "-x", "Upper", "a_b", &"x".repeat(49)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
        assert_eq!(normalise_host("Api.GitHub.com.").unwrap(), "api.github.com");
        for bad in [
            "*.example.com",
            "localhost",
            "x.localhost",
            "localhost.localdomain",
            "127.0.0.1",
            "[::1]",
            "com",
            "bad_host.example",
            "-x.example.com",
            "bücher.example",
            "a..b",
        ] {
            assert!(normalise_host(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn settings_refuse_what_could_reroute_a_credential() {
        let refuse = |edit: &dyn Fn(&mut Settings)| {
            let mut s = settings();
            edit(&mut s);
            check_settings(&mut s).unwrap_err()
        };
        for header in [
            "Host",
            "authorization",
            "X-Forwarded-Host",
            "Cookie",
            "Range",
            "Transfer-Encoding",
            "X-Real-IP",
            "X-Forwarded",
            "True-Client-IP",
            "X-Original-Host",
            "bad name",
        ] {
            let h = header.to_owned();
            refuse(&move |s: &mut Settings| s.extra_headers = vec![h.clone()]);
        }
        refuse(&|s| {
            s.auth = Auth::Header {
                name: "X-Api-Key".into(),
                prefix: None,
            };
            s.extra_headers = vec!["x-api-key".into()];
        });
        refuse(&|s| {
            s.auth = Auth::Header {
                name: "Host".into(),
                prefix: None,
            }
        });
        refuse(&|s| s.auth = Auth::Basic { user: "a:b".into() });
        refuse(&|s| {
            s.auth = Auth::Query {
                param: "a b".into(),
            }
        });
        refuse(&|s| s.hosts.clear());
        refuse(&|s| s.hosts = (0..17).map(|i| format!("h{i}.example.com")).collect());
        refuse(&|s| s.port = 0);
        refuse(&|s| s.via = vec!["ssh".into()]);
        refuse(&|s| s.via = vec!["env".into()]);
        refuse(&|s| s.daily_cap = Some(0));
        refuse(&|s| s.unsafe_get = vec!["other.example.com".into()]);
        refuse(&|s| s.about = "two\nlines".into());

        let mut s = settings();
        s.auth = Auth::Header {
            name: "Authorization".into(),
            prefix: Some("token ".into()),
        };
        s.via = vec!["request".into(), "helper:git".into(), "request".into()];
        s.extra_headers = vec!["X-Api-Version".into(), "x-api-version".into()];
        s.unsafe_get = vec!["api.example.com".into()];
        check_settings(&mut s).unwrap();
        assert_eq!(s.via, ["helper:git", "request"]);
        assert_eq!(s.extra_headers, ["X-Api-Version"], "repeats are dropped");
    }
}
