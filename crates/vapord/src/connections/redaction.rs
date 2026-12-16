// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Redact registered values on the computer that holds the protected items.
use super::item::MIN_VALUE_BYTES;
use super::*;
use aho_corasick::{Input, automaton::Automaton, nfa::contiguous::NFA};
use std::collections::BTreeMap;
use std::ops::Range;
use std::time::{Duration, Instant};
use vapor_os::secrets::Zeroizing;

const MAX_PATTERN_BYTES: usize = 4 * 1024 * 1024;
const MAX_MATCHES: usize = MAX_BODY;
const MAX_BATCH: usize = 64;

fn unavailable() -> Refused {
    refuse(
        StatusCode::SERVICE_UNAVAILABLE,
        "Registered-value redaction is unavailable.",
    )
}

#[derive(Default)]
pub(super) struct Cache {
    matcher: Option<(u64, Matcher)>,
    since: Option<Instant>,
    requests: u32,
    by_writer: BTreeMap<String, u32>,
}

impl Cache {
    pub(super) fn invalidate(&mut self) {
        self.matcher = None;
    }

    fn admit(&mut self, actor: &str, now: Instant) -> Result<(), Refused> {
        if self
            .since
            .is_none_or(|start| now.saturating_duration_since(start) >= Duration::from_secs(60))
        {
            self.since = Some(now);
            self.requests = 0;
            self.by_writer.clear();
        }
        if self.requests >= 256 || self.by_writer.get(actor).copied().unwrap_or(0) >= 60 {
            return Err(refuse(
                StatusCode::TOO_MANY_REQUESTS,
                "Redaction is busy. Keep the pending batch and retry later.",
            ));
        }
        self.requests += 1;
        *self.by_writer.entry(actor.to_owned()).or_default() += 1;
        Ok(())
    }
}

pub(super) async fn redact(
    State(state): State<DaemonState>,
    Extension(rule): Extension<HostRule>,
    writer: Option<Extension<Writer>>,
    info: PeerInfo,
    bytes: Bytes,
) -> Response {
    let result = crate::blocking::run(move || {
        let result = redact_request(&state, rule, writer.map(|w| w.0), peer_of(info), &bytes);
        wipe(bytes);
        result
    })
    .await;
    match result {
        Ok(Ok(texts)) => Json(json!({"texts":texts})).into_response(),
        Ok(Err(err)) => err.into_response(),
        Err(_) => unavailable().into_response(),
    }
}

fn redact_request(
    state: &DaemonState,
    rule: HostRule,
    writer: Option<Writer>,
    peer: Option<Peer>,
    bytes: &[u8],
) -> Result<Vec<String>, Refused> {
    if !state.connections_on() {
        return Err(refuse(StatusCode::NOT_FOUND, NOT_AVAILABLE));
    }
    if matches!(rule, HostRule::Remote | HostRule::Relay) {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "Redaction requires a local connection.",
        ));
    }
    let actor = match writer {
        Some(Writer::Person) => {
            not_from_a_session(state, peer)?;
            "person".to_owned()
        }
        Some(Writer::Wrapper { session }) => format!("wrapper/{session}"),
        _ => {
            return Err(refuse(
                StatusCode::FORBIDDEN,
                "Redaction requires the person or the session wrapper.",
            ));
        }
    };
    let notes = state.connection_notes();
    let mut access = notes.redaction.lock().unwrap_or_else(|e| e.into_inner());
    access.admit(&actor, Instant::now())?;
    drop(access);
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Batch {
        texts: Vec<String>,
    }
    let texts = Zeroizing::new(
        serde_json::from_slice::<Batch>(bytes)
            .map_err(|_| bad("Invalid redaction batch."))?
            .texts,
    );
    if texts.is_empty() || texts.len() > MAX_BATCH {
        return Err(bad("A batch must contain one to 64 text entries."));
    }
    with_matcher(state, |matcher| {
        texts.iter().map(|text| matcher.replace(text)).collect()
    })
}

/// Hold one current registration snapshot for the whole operation.
fn with_matcher<T>(
    state: &DaemonState,
    use_matcher: impl FnOnce(&Matcher) -> Result<T, Refused>,
) -> Result<T, Refused> {
    let notes = state.connection_notes();
    let _write = notes.writes.lock().unwrap_or_else(|e| e.into_inner());
    let mut cache = notes.redaction.lock().unwrap_or_else(|e| e.into_inner());
    use_matcher(current_matcher(state, &mut cache, now_secs())?)
}

// Each operation holds both locks while it uses the current registration.
// Keep cache preparation shared across the readers' different return types.
#[inline(never)]
fn current_matcher<'a>(
    state: &DaemonState,
    cache: &'a mut Cache,
    now: u64,
) -> Result<&'a Matcher, Refused> {
    if cache
        .matcher
        .as_ref()
        .is_none_or(|(expires, _)| now >= *expires)
    {
        cache.invalidate();
        let store = state.connection_store().map_err(|_| unavailable())?;
        let db = state.vapor_store().map_err(|_| unavailable())?;
        let loaded = load(&*store, &db, now).map_err(|_| unavailable())?;
        if loaded.blocked || !loaded.problems.is_empty() {
            return Err(unavailable());
        }
        let expires = loaded
            .retired
            .iter()
            .map(|(_, c)| {
                c.retired_at
                    .saturating_add(RETIRED_KEEP_SECS)
                    .saturating_add(1)
            })
            .min()
            .unwrap_or(u64::MAX);
        cache.matcher = Some((expires, Matcher::build(&loaded)?));
    }
    let (_, matcher) = cache.matcher.as_ref().ok_or_else(unavailable)?;
    Ok(matcher)
}

impl DaemonState {
    /// The caller runs on the blocking pool. Keep the connection revision fixed across
    /// the bounded Forum read/write and scan each full string before projecting any range.
    pub(crate) fn with_forum_quote_check<T>(
        &self,
        work: impl FnOnce(&vapor_store::forum_quotes::TextCheck<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        if !self.connections_on() {
            return work(&|_| Ok(true));
        }
        with_matcher(self, |matcher| {
            Ok(work(&|text| {
                matcher
                    .locate(text)
                    .map(|hits| hits.is_empty())
                    .map_err(|_| String::from("Forum source unavailable"))
            }))
        })
        .map_err(|_| String::from("Forum source unavailable"))?
    }

    pub(crate) async fn checked_name_text(&self, text: String) -> std::io::Result<String> {
        if !self.connections_on() {
            return Ok(text);
        }
        let checked = self.checked_name_data(Value::String(text)).await?;
        serde_json::from_value(checked).map_err(std::io::Error::from)
    }

    /// Scrub a helper's structured input or output using only this daemon's store.
    /// Callers that cannot obtain a checked copy must defer the write or call.
    pub(crate) async fn checked_name_data(&self, data: Value) -> std::io::Result<Value> {
        self.checked_bounded_data(data, MAX_BODY, None).await
    }

    /// Panel documents have their own size budget. Scan whole fields and
    /// their wire representation so a match cannot straddle an artificial
    /// chunk boundary. A cancelled caller must not release the permit early.
    pub(crate) async fn checked_document_data(
        &self,
        data: Value,
        limit: usize,
    ) -> std::io::Result<Value> {
        static DOCUMENT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        if !self.connections_on() {
            return Ok(data);
        }
        let permit = DOCUMENT
            .try_acquire()
            .map_err(|_| std::io::ErrorKind::WouldBlock)?;
        self.checked_bounded_data(data, limit, Some(permit)).await
    }

    async fn checked_bounded_data(
        &self,
        mut data: Value,
        limit: usize,
        permit: Option<tokio::sync::SemaphorePermit<'static>>,
    ) -> std::io::Result<Value> {
        let unavailable = || {
            std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "Session name redaction is unavailable.",
            )
        };
        let invalid = || bad("This name cannot be safely represented.");
        let state = self.clone();
        crate::blocking::run(move || {
            // Limit the data the matcher will scan before loading protected items.
            let _permit = permit;
            let mut bytes = Zeroizing::new(vec![0; limit]);
            serde_json::to_writer(std::io::Cursor::new(&mut bytes[..]), &data)
                .map_err(|_| invalid())?;
            with_matcher(&state, |matcher| {
                matcher.redact_fields(&mut data).map_err(|_| invalid())?;
                // A value can also span punctuation or occur in an object key or
                // numeric field. Refuse a document whose wire form still matches.
                let mut writer = std::io::Cursor::new(&mut bytes[..]);
                serde_json::to_writer(&mut writer, &data).map_err(|_| invalid())?;
                let len = writer.position() as usize;
                let wire = std::str::from_utf8(&bytes[..len]).map_err(|_| invalid())?;
                if !matcher.locate(wire).map_err(|_| invalid())?.is_empty() {
                    return Err(invalid());
                }
                Ok(data)
            })
        })
        .await
        .map_err(|_| unavailable())?
        .map_err(|err| {
            if err.0 == StatusCode::BAD_REQUEST {
                std::io::Error::new(std::io::ErrorKind::InvalidData, err.1)
            } else {
                unavailable()
            }
        })
    }
}

// The automaton contains patterns derived from protected bytes. It has no Debug
// or serialization implementation here, and never crosses the daemon boundary.
struct Matcher {
    search: NFA,
    owners: Vec<usize>,
    names: Vec<String>,
}

type Hit = (Range<usize>, usize);
impl Matcher {
    fn redact_fields(&self, value: &mut Value) -> Result<(), Refused> {
        match value {
            Value::String(text) => *text = self.replace(text)?,
            Value::Array(items) => {
                for item in items {
                    self.redact_fields(item)?;
                }
            }
            Value::Object(fields) => {
                for (key, item) in fields {
                    if !self.locate(key)?.is_empty() {
                        return Err(unavailable());
                    }
                    self.redact_fields(item)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn build(loaded: &Loaded) -> Result<Self, Refused> {
        let mut names = Vec::new();
        let mut owners = Vec::new();
        let mut patterns = Zeroizing::new(Vec::<Vec<u8>>::new());
        let mut pattern_bytes = 0usize;
        let items = loaded
            .live
            .iter()
            .map(|c| (&c.name, &c.settings.auth, &c.value))
            .chain(
                loaded
                    .retired
                    .iter()
                    .map(|(_, c)| (&c.name, &c.auth, &c.value)),
            );
        for (name, auth, value) in items {
            let raw = value.expose();
            let owner = names.len();
            names.push(name.clone());
            // Bound total work before copying any bytes for this registration.
            pattern_bytes = pattern_bytes.saturating_add(8 * raw.len() + 512);
            if pattern_bytes > MAX_PATTERN_BYTES {
                return Err(unavailable());
            }
            patterns.push(raw.to_vec());
            owners.push(owner);
            for digits in [b"0123456789abcdef", b"0123456789ABCDEF"] {
                let mut hex = Vec::with_capacity(raw.len() * 2);
                for &b in raw {
                    hex.extend_from_slice(&[digits[(b >> 4) as usize], digits[(b & 15) as usize]]);
                }
                patterns.push(hex);
                owners.push(owner);
            }
            let prefix = match auth {
                Auth::Basic { user } => Some((user.as_bytes(), b':')),
                Auth::Bearer => Some((b"Bearer".as_slice(), b' ')),
                _ => None,
            };
            if let Some((prefix, sep)) = prefix {
                let mut joined = Vec::with_capacity(prefix.len() + 1 + raw.len());
                joined.extend_from_slice(prefix);
                joined.push(sep);
                joined.extend_from_slice(raw);
                patterns.push(joined);
                owners.push(owner);
            }
        }
        let search = NFA::builder()
            .prefilter(false)
            .build(patterns.iter())
            .map_err(|_| unavailable())?;
        Ok(Self {
            search,
            owners,
            names,
        })
    }

    fn scan(
        &self,
        bytes: &[u8],
        hits: &mut Vec<Hit>,
        source: impl Fn(usize, usize) -> Range<usize>,
    ) -> Result<(), Refused> {
        let matches = self
            .search
            .try_find_overlapping_iter(Input::new(bytes))
            .map_err(|_| unavailable())?;
        for m in matches {
            if hits.len() >= MAX_MATCHES {
                return Err(unavailable());
            }
            hits.push((
                source(m.start(), m.end()),
                self.owners[m.pattern().as_usize()],
            ));
        }
        Ok(())
    }

    fn locate(&self, text: &str) -> Result<Vec<Hit>, Refused> {
        let mut hits = Vec::new();
        if self.owners.is_empty() {
            return Ok(hits);
        }
        self.scan(text.as_bytes(), &mut hits, |s, e| s..e)?;
        let normalized = View::decoded(text);
        if normalized.bytes.as_slice() != text.as_bytes() {
            self.scan(&normalized.bytes, &mut hits, |s, e| normalized.range(s, e))?;
        }
        self.scan_base64(&normalized, &mut hits)?;
        Ok(hits)
    }

    fn replace(&self, text: &str) -> Result<String, Refused> {
        let mut hits = self.locate(text)?;
        if hits.is_empty() {
            return Ok(text.to_owned());
        }
        hits.sort_unstable_by_key(|(r, owner)| (r.start, std::cmp::Reverse(r.end), *owner));
        let mut merged: Vec<Hit> = Vec::new();
        for (range, owner) in hits {
            if let Some((last, _)) = merged.last_mut()
                && last.end > range.start
            {
                last.end = last.end.max(range.end);
            } else {
                merged.push((range, owner));
            }
        }
        let mut out = String::new();
        let mut after = 0;
        for (r, owner) in merged {
            let start = text.floor_char_boundary(r.start);
            if start > after {
                out.push_str(&text[after..start]);
            }
            out.push_str("[connection ");
            out.push_str(&self.names[owner]);
            out.push(']');
            after = after.max(text.ceil_char_boundary(r.end));
        }
        out.push_str(&text[after..]);
        // A display name or a join between two pieces could itself contain a
        // registered value. Never return a response that still matches.
        if !self.locate(&out)?.is_empty() {
            return Err(unavailable());
        }
        Ok(out)
    }

    fn scan_base64(&self, view: &View, hits: &mut Vec<Hit>) -> Result<(), Refused> {
        let mut pos = 0;
        while pos < view.bytes.len() {
            if sextet(view.bytes[pos]).is_none() {
                pos += 1;
                continue;
            }
            let start = pos;
            let mut count = 0;
            let mut last = pos;
            while pos < view.bytes.len() {
                let b = view.bytes[pos];
                if sextet(b).is_some() {
                    count += 1;
                    last = pos;
                } else if b != b'\r' && b != b'\n' {
                    break;
                }
                pos += 1;
            }
            // Twelve protected bytes need at least sixteen base64 symbols.
            // Ordinary short words need no projection or position allocation.
            if count < (MIN_VALUE_BYTES * 8).div_ceil(6) {
                continue;
            }
            let positions: Vec<_> = (start..=last)
                .filter(|&p| sextet(view.bytes[p]).is_some())
                .collect();
            let mut padding_end = last + 1;
            if padding_end == pos {
                while padding_end < view.bytes.len() && view.bytes[padding_end] == b'=' {
                    padding_end += 1;
                }
            }
            for offset in 0..4 {
                let symbols = &positions[offset..];
                let mut decoded = Zeroizing::new(Vec::with_capacity(symbols.len() * 3 / 4));
                let mut acc = 0u16;
                let mut bits = 0;
                for &idx in symbols {
                    acc = (acc << 6) | u16::from(sextet(view.bytes[idx]).unwrap_or(0));
                    bits += 6;
                    if bits >= 8 {
                        bits -= 8;
                        decoded.push((acc >> bits) as u8);
                    }
                }
                self.scan(&decoded, hits, |s, e| {
                    let first = s * 8 / 6;
                    let end = (e * 8).div_ceil(6);
                    let finish = if end == symbols.len() {
                        padding_end
                    } else {
                        symbols[end - 1] + 1
                    };
                    view.range(symbols[first], finish)
                })?;
            }
        }
        Ok(())
    }
}

fn sextet(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

// Keep input byte positions so quoting, Unicode escapes and MIME wrapping are
// replaced in the original text without rewriting the surrounding document.
struct View {
    bytes: Zeroizing<Vec<u8>>,
    source: Vec<Range<usize>>,
}
impl View {
    fn range(&self, start: usize, end: usize) -> Range<usize> {
        self.source[start].start..self.source[end - 1].end
    }
    fn decoded(text: &str) -> Self {
        let raw = text.as_bytes();
        let mut view = Self {
            bytes: Zeroizing::new(Vec::with_capacity(raw.len())),
            source: Vec::with_capacity(raw.len()),
        };
        let mut pos = 0;
        while pos < raw.len() {
            let mut scratch = [0u8; 4];
            let start = pos;
            let n = if raw[pos] == b'%'
                && let Some(pair) = raw.get(pos + 1..pos + 3)
                && let Some(b) = hex_byte(pair)
            {
                pos += 3;
                scratch[0] = b;
                1
            } else if raw[pos] == b'\\'
                && let Some((len, ch)) = json_escape(&raw[pos..])
            {
                pos += len;
                ch.encode_utf8(&mut scratch).len()
            } else {
                scratch[0] = raw[pos];
                pos += 1;
                1
            };
            view.bytes.extend_from_slice(&scratch[..n]);
            view.source.extend(std::iter::repeat_n(start..pos, n));
        }
        view
    }
}
fn hex_byte(pair: &[u8]) -> Option<u8> {
    let hi = char::from(pair[0]).to_digit(16)?;
    let lo = char::from(pair[1]).to_digit(16)?;
    Some((hi * 16 + lo) as u8)
}
fn json_escape(raw: &[u8]) -> Option<(usize, char)> {
    let ch = match *raw.get(1)? {
        b'"' => '"',
        b'/' => '/',
        b'\\' => '\\',
        b'b' => '\u{0008}',
        b'f' => '\u{000c}',
        b'n' => '\n',
        b'r' => '\r',
        b't' => '\t',
        b'u' => {
            let word = |b: &[u8]| u16::from_str_radix(std::str::from_utf8(b).ok()?, 16).ok();
            let hi = word(raw.get(2..6)?)?;
            if (0xd800..=0xdbff).contains(&hi) {
                if raw.get(6..8)? != b"\\u" {
                    return None;
                }
                let lo = word(raw.get(8..12)?)?;
                if !(0xdc00..=0xdfff).contains(&lo) {
                    return None;
                }
                return Some((
                    12,
                    char::from_u32(
                        0x10000 + ((u32::from(hi) - 0xd800) << 10) + u32::from(lo) - 0xdc00,
                    )?,
                ));
            }
            return Some((6, char::from_u32(u32::from(hi))?));
        }
        _ => return None,
    };
    Some((2, ch))
}
