// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Deterministic HTTP VCR cassette recorder and offline replayer for tests.
//!
//! Core matching, serialization, and secret scrubbing are zero-I/O. Tests load
//! JSON cassettes from disk (or `include_str!`) and replay HTTP interactions
//! without opening sockets or touching the network.
//!
//! To re-record cassettes against a live endpoint, set `VAPOR_VCR_RECORD=1`
//! (see [`VcrMode::from_env`]). Every recorded request and response passes
//! through [`ScrubConfig`] before serialization so authorization headers,
//! cookies, tokens, and API keys are never written to disk.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

/// Current cassette schema version.
pub const CASSETTE_VERSION: u32 = 1;

/// Replacement placeholder written in place of scrubbed credentials.
pub const REDACTED: &str = "<REDACTED>";

/// Environment variable that switches VCR harnesses from offline replay to live recording.
pub const VCR_RECORD_ENV: &str = "VAPOR_VCR_RECORD";

/// Operating mode for a VCR-backed test harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VcrMode {
    /// Offline replay from a checked-in cassette (default).
    Replay,
    /// Record live interactions, scrubbing secrets before saving.
    Record,
}

impl VcrMode {
    /// Reads [`VCR_RECORD_ENV`] and returns [`VcrMode::Record`] only when set
    /// to `1`, `true`, or `yes` (case-insensitive).
    pub fn from_env() -> Self {
        match std::env::var(VCR_RECORD_ENV) {
            Ok(val)
                if matches!(
                    val.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes"
                ) =>
            {
                Self::Record
            }
            _ => Self::Replay,
        }
    }
}

/// Errors returned while loading, saving, or replaying a VCR cassette.
#[derive(Debug)]
pub enum VcrError {
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    Json(serde_json::Error),
    UnsupportedVersion {
        found: u32,
        expected: u32,
    },
    UnmatchedRequest {
        cassette: String,
        method: String,
        host: String,
        path_and_query: String,
    },
    UnconsumedInteractions {
        cassette: String,
        remaining: usize,
    },
}

impl fmt::Display for VcrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "VCR I/O error for {}: {source}", path.display())
            }
            Self::Json(err) => write!(f, "VCR cassette JSON error: {err}"),
            Self::UnsupportedVersion { found, expected } => {
                write!(
                    f,
                    "unsupported VCR cassette version {found} (expected {expected})"
                )
            }
            Self::UnmatchedRequest {
                cassette,
                method,
                host,
                path_and_query,
            } => write!(
                f,
                "no matching interaction in cassette `{cassette}` for {method} https://{host}{path_and_query}"
            ),
            Self::UnconsumedInteractions {
                cassette,
                remaining,
            } => write!(
                f,
                "cassette `{cassette}` has {remaining} unconsumed interaction(s)"
            ),
        }
    }
}

impl std::error::Error for VcrError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Json(err) => Some(err),
            _ => None,
        }
    }
}

/// A recorded HTTP cassette containing an ordered list of scrubbed interactions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cassette {
    pub version: u32,
    pub name: String,
    pub interactions: Vec<Interaction>,
}

/// One HTTP request/response exchange in a [`Cassette`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Interaction {
    pub request: RecordedRequest,
    pub response: RecordedResponse,
}

/// Canonical representation of an HTTP request inside a cassette.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedRequest {
    pub method: String,
    pub host: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// Canonical representation of an HTTP response inside a cassette.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedResponse {
    pub status: u16,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

impl RecordedRequest {
    /// Builds a normalized [`RecordedRequest`] from raw HTTP parts.
    pub fn from_parts(
        method: &str,
        host: &str,
        path_and_query: &str,
        headers: &[(&str, String)],
        body: Option<&[u8]>,
    ) -> Self {
        let (path, query) = split_path_and_query(path_and_query);
        let mut header_map = BTreeMap::new();
        for (k, v) in headers {
            header_map.insert(k.to_ascii_lowercase(), v.clone());
        }
        Self {
            method: method.to_ascii_uppercase(),
            host: host.to_ascii_lowercase(),
            path: path.to_owned(),
            query: query.map(ToOwned::to_owned),
            headers: header_map,
            body: body
                .filter(|b| !b.is_empty())
                .map(|b| String::from_utf8_lossy(b).into_owned()),
        }
    }

    /// Returns the reconstructed path and optional query string.
    pub fn path_and_query(&self) -> String {
        match &self.query {
            Some(q) if !q.is_empty() => format!("{}?{q}", self.path),
            _ => self.path.clone(),
        }
    }
}

impl Cassette {
    /// Creates an empty cassette at [`CASSETTE_VERSION`].
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            version: CASSETTE_VERSION,
            name: name.into(),
            interactions: Vec::new(),
        }
    }

    /// Parses and validates a cassette from a JSON string (zero I/O).
    pub fn from_json_str(json: &str) -> Result<Self, VcrError> {
        let cassette: Self = serde_json::from_str(json).map_err(VcrError::Json)?;
        if cassette.version != CASSETTE_VERSION {
            return Err(VcrError::UnsupportedVersion {
                found: cassette.version,
                expected: CASSETTE_VERSION,
            });
        }
        Ok(cassette)
    }

    /// Serializes the cassette as deterministic, pretty-printed JSON with a trailing newline.
    pub fn to_json_pretty(&self) -> Result<String, VcrError> {
        let mut rendered = serde_json::to_string_pretty(self).map_err(VcrError::Json)?;
        rendered.push('\n');
        Ok(rendered)
    }

    /// Returns a copy of this cassette with all sensitive headers, query parameters,
    /// and body tokens scrubbed.
    pub fn scrubbed(&self, config: &ScrubConfig) -> Self {
        Self {
            version: self.version,
            name: self.name.clone(),
            interactions: self
                .interactions
                .iter()
                .map(|i| config.scrub_interaction(i))
                .collect(),
        }
    }

    /// Loads a cassette from a JSON file on disk.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, VcrError> {
        let path = path.as_ref();
        let raw = std::fs::read_to_string(path).map_err(|source| VcrError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_json_str(&raw)
    }

    /// Scrubs secrets using [`ScrubConfig::default`] and writes the cassette to disk.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), VcrError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|source| VcrError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let scrubbed = self.scrubbed(&ScrubConfig::default());
        let json = scrubbed.to_json_pretty()?;
        std::fs::write(path, json).map_err(|source| VcrError::Io {
            path: path.to_path_buf(),
            source,
        })
    }
}

/// Configuration for scrubbing secrets and credentials from recorded HTTP traffic.
#[derive(Debug, Clone, Default)]
pub struct ScrubConfig {
    extra_sensitive_headers: Vec<String>,
    extra_sensitive_params: Vec<String>,
}

impl ScrubConfig {
    /// Adds an additional header name (case-insensitive) to scrub.
    pub fn with_sensitive_header(mut self, name: impl Into<String>) -> Self {
        self.extra_sensitive_headers
            .push(name.into().to_ascii_lowercase());
        self
    }

    /// Adds an additional query or form parameter name (case-insensitive) to scrub.
    pub fn with_sensitive_param(mut self, name: impl Into<String>) -> Self {
        self.extra_sensitive_params
            .push(name.into().to_ascii_lowercase());
        self
    }

    /// Returns `true` if `name` is a header that can carry credentials or session state.
    pub fn is_sensitive_header(&self, name: &str) -> bool {
        let lc = name.trim().to_ascii_lowercase();
        if self.extra_sensitive_headers.iter().any(|h| h == &lc) {
            return true;
        }
        matches!(
            lc.as_str(),
            "authorization"
                | "proxy-authorization"
                | "cookie"
                | "set-cookie"
                | "private-token"
                | "x-api-key"
                | "x-auth-token"
                | "x-gitlab-token"
                | "x-github-token"
                | "x-csrf-token"
                | "x-xsrf-token"
                | "x-amz-security-token"
                | "api-key"
        ) || lc.contains("token")
            || lc.contains("secret")
            || lc.contains("password")
            || lc.contains("passwd")
            || lc.contains("credential")
            || lc.contains("cookie")
            || lc.contains("api-key")
            || lc.contains("apikey")
            || lc.contains("auth")
    }

    /// Returns `true` if `name` is a query, form, or JSON key that can carry a secret.
    pub fn is_sensitive_param(&self, name: &str) -> bool {
        let lc = name.trim().to_ascii_lowercase();
        if self.extra_sensitive_params.iter().any(|p| p == &lc) {
            return true;
        }
        matches!(
            lc.as_str(),
            "token"
                | "access_token"
                | "refresh_token"
                | "id_token"
                | "private_token"
                | "api_token"
                | "api.token"
                | "api_key"
                | "apikey"
                | "client_secret"
                | "secret"
                | "password"
                | "passwd"
                | "auth"
                | "session_token"
                | "bearer_token"
                | "signature"
                | "sig"
        )
    }

    /// Scrubs sensitive headers, query parameters, and body tokens from a request.
    pub fn scrub_request(&self, request: &RecordedRequest) -> RecordedRequest {
        let headers = self.scrub_headers(&request.headers);
        let query = request.query.as_deref().map(|q| self.scrub_kv_pairs(q));
        let content_type = request
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.as_str());
        let body = request
            .body
            .as_deref()
            .map(|b| self.scrub_body(b, content_type));
        RecordedRequest {
            method: request.method.to_ascii_uppercase(),
            host: request.host.to_ascii_lowercase(),
            path: request.path.clone(),
            query,
            headers,
            body,
        }
    }

    /// Scrubs sensitive headers and JSON token fields from a response.
    pub fn scrub_response(&self, response: &RecordedResponse) -> RecordedResponse {
        let headers = self.scrub_headers(&response.headers);
        let content_type = response
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.as_str());
        let body = self.scrub_body(&response.body, content_type);
        RecordedResponse {
            status: response.status,
            headers,
            body,
        }
    }

    /// Scrubs both request and response in an [`Interaction`].
    pub fn scrub_interaction(&self, interaction: &Interaction) -> Interaction {
        Interaction {
            request: self.scrub_request(&interaction.request),
            response: self.scrub_response(&interaction.response),
        }
    }

    fn scrub_headers(&self, headers: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for (name, value) in headers {
            let lc = name.to_ascii_lowercase();
            let scrubbed = if self.is_sensitive_header(&lc) || value_looks_like_secret(value) {
                REDACTED.to_owned()
            } else {
                value.clone()
            };
            out.insert(lc, scrubbed);
        }
        out
    }

    fn scrub_kv_pairs(&self, raw: &str) -> String {
        raw.split('&')
            .map(|pair| match pair.split_once('=') {
                Some((k, v)) if self.is_sensitive_param(k) || value_looks_like_secret(v) => {
                    format!("{k}={REDACTED}")
                }
                _ => pair.to_owned(),
            })
            .collect::<Vec<_>>()
            .join("&")
    }

    fn scrub_body(&self, body: &str, content_type: Option<&str>) -> String {
        let is_form = content_type
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("x-www-form-urlencoded"))
            || (!body.trim_start().starts_with('{')
                && !body.trim_start().starts_with('[')
                && body.contains('=')
                && body.split('&').any(|p| {
                    p.split_once('=')
                        .is_some_and(|(k, _)| self.is_sensitive_param(k))
                }));
        if is_form {
            return self.scrub_kv_pairs(body);
        }
        if let Ok(mut value) = serde_json::from_str::<serde_json::Value>(body)
            && self.scrub_json_value(&mut value)
            && let Ok(serialized) = serde_json::to_string(&value)
        {
            return serialized;
        }
        body.to_owned()
    }

    fn scrub_json_value(&self, value: &mut serde_json::Value) -> bool {
        let mut changed = false;
        match value {
            serde_json::Value::Object(map) => {
                for (k, v) in map.iter_mut() {
                    if self.is_sensitive_param(k) {
                        if v.as_str() != Some(REDACTED) {
                            *v = serde_json::Value::String(REDACTED.to_owned());
                            changed = true;
                        }
                    } else if self.scrub_json_value(v) {
                        changed = true;
                    }
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    if self.scrub_json_value(item) {
                        changed = true;
                    }
                }
            }
            serde_json::Value::String(s) if value_looks_like_secret(s) && s != REDACTED => {
                *s = REDACTED.to_owned();
                changed = true;
            }
            _ => {}
        }
        changed
    }
}

fn value_looks_like_secret(value: &str) -> bool {
    let trimmed = value.trim();
    let lc = trimmed.to_ascii_lowercase();
    lc.starts_with("bearer ")
        || lc.starts_with("basic ")
        || lc.starts_with("token ")
        || trimmed.starts_with("ghp_")
        || trimmed.starts_with("gho_")
        || trimmed.starts_with("github_pat_")
        || trimmed.starts_with("glpat-")
        || trimmed.starts_with("ATATT")
        || trimmed.starts_with("sk-ant-")
}

/// Splits `path?query` into `(path, Option<query>)`.
pub fn split_path_and_query(path_and_query: &str) -> (&str, Option<&str>) {
    match path_and_query.split_once('?') {
        Some((path, query)) if !query.is_empty() => (path, Some(query)),
        Some((path, _)) => (path, None),
        None => (path_and_query, None),
    }
}

/// Deterministic offline replayer backed by an in-memory [`Cassette`].
#[derive(Debug, Clone)]
pub struct CassettePlayer {
    cassette: Cassette,
    consumed: Vec<bool>,
    scrubber: ScrubConfig,
}

impl CassettePlayer {
    /// Creates a player for `cassette` with default secret scrubbing applied to
    /// incoming query strings during matching.
    pub fn new(cassette: Cassette) -> Self {
        let len = cassette.interactions.len();
        Self {
            cassette,
            consumed: vec![false; len],
            scrubber: ScrubConfig::default(),
        }
    }

    /// Parses a JSON string and returns a [`CassettePlayer`] with zero disk I/O.
    pub fn from_json_str(json: &str) -> Result<Self, VcrError> {
        Ok(Self::new(Cassette::from_json_str(json)?))
    }

    /// Loads a cassette from `path` and returns a [`CassettePlayer`].
    pub fn load(path: impl AsRef<Path>) -> Result<Self, VcrError> {
        Ok(Self::new(Cassette::load(path)?))
    }

    /// Replays the first unconsumed interaction matching `(method, host, path_and_query)`.
    ///
    /// Sensitive query parameters on the incoming request are scrubbed before
    /// comparison so live-style requests match scrubbed cassettes.
    pub fn replay(
        &mut self,
        method: &str,
        host: &str,
        path_and_query: &str,
    ) -> Result<RecordedResponse, VcrError> {
        let want_method = method.to_ascii_uppercase();
        let want_host = host.to_ascii_lowercase();
        let (want_path, raw_query) = split_path_and_query(path_and_query);
        let want_query = raw_query.map(|q| self.scrubber.scrub_kv_pairs(q));

        for (idx, interaction) in self.cassette.interactions.iter().enumerate() {
            if self.consumed[idx] {
                continue;
            }
            let req = &interaction.request;
            if req.method.eq_ignore_ascii_case(&want_method)
                && req.host.eq_ignore_ascii_case(&want_host)
                && req.path == want_path
                && req.query == want_query
            {
                self.consumed[idx] = true;
                return Ok(interaction.response.clone());
            }
        }

        let scrubbed_path_and_query = match &want_query {
            Some(q) if !q.is_empty() => format!("{want_path}?{q}"),
            _ => want_path.to_owned(),
        };

        Err(VcrError::UnmatchedRequest {
            cassette: self.cassette.name.clone(),
            method: want_method,
            host: want_host,
            path_and_query: scrubbed_path_and_query,
        })
    }

    /// Number of interactions in the cassette that have not yet been replayed.
    pub fn remaining(&self) -> usize {
        self.consumed.iter().filter(|used| !**used).count()
    }

    /// Returns `Ok(())` when every recorded interaction in the cassette has been replayed.
    pub fn assert_exhausted(&self) -> Result<(), VcrError> {
        let remaining = self.remaining();
        if remaining == 0 {
            Ok(())
        } else {
            Err(VcrError::UnconsumedInteractions {
                cassette: self.cassette.name.clone(),
                remaining,
            })
        }
    }
}

/// In-memory recorder that scrubs every HTTP interaction before storing or saving it.
#[derive(Debug, Clone)]
pub struct CassetteRecorder {
    cassette: Cassette,
    scrubber: ScrubConfig,
}

impl CassetteRecorder {
    /// Creates a new recorder with [`ScrubConfig::default`].
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            cassette: Cassette::new(name),
            scrubber: ScrubConfig::default(),
        }
    }

    /// Overrides the [`ScrubConfig`] used when recording interactions.
    pub fn with_scrubber(mut self, scrubber: ScrubConfig) -> Self {
        self.scrubber = scrubber;
        self
    }

    /// Scrubs and appends an HTTP interaction to the cassette.
    pub fn record(&mut self, request: RecordedRequest, response: RecordedResponse) {
        let interaction = self
            .scrubber
            .scrub_interaction(&Interaction { request, response });
        self.cassette.interactions.push(interaction);
    }

    /// Finishes recording and returns the scrubbed [`Cassette`].
    pub fn into_cassette(self) -> Cassette {
        self.cassette
    }

    /// Finishes recording and writes the scrubbed cassette to `path`.
    pub fn save(self, path: impl AsRef<Path>) -> Result<(), VcrError> {
        self.cassette.save(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorder_scrubs_headers_query_and_form_or_json_tokens() {
        let mut recorder = CassetteRecorder::new("scrub-test");
        let req = RecordedRequest::from_parts(
            "post",
            "Reviews.Example",
            "/api/differential.revision.search?private_token=glpat-secret123&page=1",
            &[
                ("Authorization", "Bearer top-secret-token".to_owned()),
                ("PRIVATE-TOKEN", "glpat-abcdef".to_owned()),
                ("Cookie", "session=xyz".to_owned()),
                ("Accept", "application/json".to_owned()),
                (
                    "Content-Type",
                    "application/x-www-form-urlencoded".to_owned(),
                ),
            ],
            Some(b"api.token=api-secret999&constraints[ids][0]=48210"),
        );
        let resp = RecordedResponse {
            status: 200,
            headers: BTreeMap::from([
                ("Set-Cookie".to_owned(), "sid=supersecret".to_owned()),
                ("Content-Type".to_owned(), "application/json".to_owned()),
            ]),
            body: r#"{"result":{"ok":true,"access_token":"tok-123"}}"#.to_owned(),
        };
        recorder.record(req, resp);

        let cassette = recorder.into_cassette();
        let json = cassette.to_json_pretty().unwrap();
        assert!(!json.contains("top-secret-token"), "leaked bearer: {json}");
        assert!(!json.contains("glpat-"), "leaked gitlab token: {json}");
        assert!(!json.contains("api-secret999"), "leaked form token: {json}");
        assert!(!json.contains("supersecret"), "leaked set-cookie: {json}");
        assert!(!json.contains("tok-123"), "leaked json token: {json}");

        let interaction = &cassette.interactions[0];
        assert_eq!(interaction.request.method, "POST");
        assert_eq!(interaction.request.host, "reviews.example");
        assert_eq!(
            interaction
                .request
                .headers
                .get("authorization")
                .map(String::as_str),
            Some(REDACTED)
        );
        assert_eq!(
            interaction
                .request
                .headers
                .get("private-token")
                .map(String::as_str),
            Some(REDACTED)
        );
        assert_eq!(
            interaction
                .request
                .headers
                .get("cookie")
                .map(String::as_str),
            Some(REDACTED)
        );
        assert_eq!(
            interaction
                .request
                .headers
                .get("accept")
                .map(String::as_str),
            Some("application/json")
        );
        assert_eq!(
            interaction.request.query.as_deref(),
            Some("private_token=<REDACTED>&page=1")
        );
        assert_eq!(
            interaction.request.body.as_deref(),
            Some("api.token=<REDACTED>&constraints[ids][0]=48210")
        );
        assert_eq!(
            interaction
                .response
                .headers
                .get("set-cookie")
                .map(String::as_str),
            Some(REDACTED)
        );
    }

    #[test]
    fn player_replays_deterministically_and_rejects_unexpected_requests() {
        let mut recorder = CassetteRecorder::new("gitlab-replay");
        recorder.record(
            RecordedRequest::from_parts(
                "GET",
                "gitlab.com",
                "/api/v4/projects/acme%2Fapi/merge_requests/14",
                &[("PRIVATE-TOKEN", "glpat-live".to_owned())],
                None,
            ),
            RecordedResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: r#"{"state":"opened"}"#.to_owned(),
            },
        );
        recorder.record(
            RecordedRequest::from_parts(
                "GET",
                "gitlab.com",
                "/api/v4/projects/acme%2Fapi/merge_requests/14/notes?per_page=100",
                &[],
                None,
            ),
            RecordedResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: r#"[]"#.to_owned(),
            },
        );

        let serialized = recorder.into_cassette().to_json_pretty().unwrap();
        let mut player = CassettePlayer::from_json_str(&serialized).unwrap();
        assert_eq!(player.remaining(), 2);

        let first = player
            .replay(
                "GET",
                "gitlab.com",
                "/api/v4/projects/acme%2Fapi/merge_requests/14",
            )
            .unwrap();
        assert_eq!(first.status, 200);
        assert_eq!(first.body, r#"{"state":"opened"}"#);

        // Replaying the same consumed interaction fails instead of looping silently.
        let dup = player.replay(
            "GET",
            "gitlab.com",
            "/api/v4/projects/acme%2Fapi/merge_requests/14",
        );
        assert!(matches!(dup, Err(VcrError::UnmatchedRequest { .. })));

        let second = player
            .replay(
                "GET",
                "gitlab.com",
                "/api/v4/projects/acme%2Fapi/merge_requests/14/notes?per_page=100",
            )
            .unwrap();
        assert_eq!(second.body, "[]");
        player.assert_exhausted().unwrap();
    }

    #[test]
    fn rejects_unknown_cassette_version() {
        let bad = r#"{"version":99,"name":"future","interactions":[]}"#;
        let err = Cassette::from_json_str(bad).unwrap_err();
        assert!(matches!(
            err,
            VcrError::UnsupportedVersion {
                found: 99,
                expected: CASSETTE_VERSION
            }
        ));
    }

    #[test]
    fn scrub_json_redacts_secret_values_under_non_sensitive_keys() {
        let mut recorder = CassetteRecorder::new("json-secret-values");
        let req = RecordedRequest::from_parts(
            "POST",
            "api.github.com",
            "/graphql",
            &[("Content-Type", "application/json".to_owned())],
            Some(
                br#"{"note":"ghp_topsecret123","items":["Bearer live-token","safe-value"],"nested":{"header":"glpat-abc123"}}"#,
            ),
        );
        let resp = RecordedResponse {
            status: 200,
            headers: BTreeMap::from([("Content-Type".to_owned(), "application/json".to_owned())]),
            body: r#"{"message":"sk-ant-secret999","ok":true}"#.to_owned(),
        };
        recorder.record(req, resp);

        let cassette = recorder.into_cassette();
        let json = cassette.to_json_pretty().unwrap();
        assert!(!json.contains("ghp_topsecret123"), "leaked ghp_: {json}");
        assert!(!json.contains("live-token"), "leaked bearer: {json}");
        assert!(!json.contains("glpat-abc123"), "leaked glpat-: {json}");
        assert!(!json.contains("sk-ant-secret999"), "leaked sk-ant-: {json}");
        assert!(
            json.contains("safe-value"),
            "over-scrubbed safe value: {json}"
        );
    }

    #[test]
    fn unmatched_request_error_scrubs_sensitive_query_params() {
        let mut player = CassettePlayer::new(Cassette::new("empty"));
        let err = player
            .replay(
                "GET",
                "gitlab.com",
                "/api/v4/projects?private_token=glpat-secret999&page=2",
            )
            .unwrap_err();
        let rendered = err.to_string();
        assert!(
            !rendered.contains("glpat-secret999"),
            "leaked query secret in error: {rendered}"
        );
        assert!(
            rendered.contains("/api/v4/projects?private_token=<REDACTED>&page=2"),
            "unexpected error display: {rendered}"
        );
    }
}
