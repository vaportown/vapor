//! Signalling wire types of a remote view.
//!
//! A viewer and the host's browser exchange these bodies through sealed requests that
//! the daemon and its helper carry as [`ViewEnvelope`]s. Those carriers never parse an
//! envelope and are trusted for nothing: every check here runs at the two ends.
//!
//! Every request after the challenge is a [`Signed`] payload: the exact payload bytes
//! and a signature by the per-view viewer key over [`signing_bytes`]. The receiver
//! verifies the signature over the bytes it received, then parses them, so no JSON
//! canonical form is needed. Unknown fields are ignored and unknown enum values parse
//! as `Unknown`, so a newer peer's additions do not break an older one.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::fmt;

/// Domain tag of the presence statement a viewer signs with its presence key.
pub const PRESENCE_DOMAIN: &str = "vapor-view-presence-v2";
/// Domain tag of a signed request from a viewer.
pub const REQUEST_DOMAIN: &str = "vapor-view-request-v1";
/// Domain tag of a signed answer from the host's browser.
pub const ANSWER_DOMAIN: &str = "vapor-view-answer-v1";
/// A challenge is accepted once, within this many milliseconds of being issued.
pub const CHALLENGE_TTL_MS: u64 = 60_000;
/// A request whose `sent_ms` is further than this from the host's clock is refused.
pub const MAX_SKEW_MS: u64 = 60_000;
/// The most input messages one `input` request carries.
pub const MAX_INPUT_BATCH: usize = 64;

/// Bytes carried as unpadded base64url on the wire.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct B64(pub Vec<u8>);

impl fmt::Debug for B64 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "B64({} bytes)", self.0.len())
    }
}

impl Serialize for B64 {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&URL_SAFE_NO_PAD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for B64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        URL_SAFE_NO_PAD
            .decode(text.as_bytes())
            .map(B64)
            .map_err(serde::de::Error::custom)
    }
}

/// A 32-byte single-use challenge issued by the host's browser.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Challenge(pub [u8; 32]);

impl fmt::Debug for Challenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Challenge(..)")
    }
}

impl Serialize for Challenge {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        B64(self.0.to_vec()).serialize(s)
    }
}

impl<'de> Deserialize<'de> for Challenge {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let bytes = B64::deserialize(d)?.0;
        <[u8; 32]>::try_from(bytes.as_slice())
            .map(Challenge)
            .map_err(|_| serde::de::Error::custom("a challenge is 32 bytes"))
    }
}

/// A session description. Its body is never printed: `Debug` shows only its length.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Sdp(pub String);

impl fmt::Debug for Sdp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sdp({} bytes)", self.0.len())
    }
}

/// A sealed request's plaintext as the daemon and its helper carry it: bytes they
/// pass on unchanged and never interpret. `Debug` shows only the length.
#[derive(Clone, PartialEq, Eq)]
pub struct ViewEnvelope(Vec<u8>);

impl ViewEnvelope {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

impl fmt::Debug for ViewEnvelope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ViewEnvelope({} bytes)", self.0.len())
    }
}

/// What the person at the viewer asks to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Open,
    Take,
    Renew,
    Resume,
    #[serde(other)]
    Unknown,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Take => "take",
            Self::Renew => "renew",
            Self::Resume => "resume",
            Self::Unknown => "unknown",
        }
    }
}

/// Whether the viewer watches or controls the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Watch,
    Control,
    #[serde(other)]
    Unknown,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Watch => "watch",
            Self::Control => "control",
            Self::Unknown => "unknown",
        }
    }
}

/// The page a viewer asks for: a tab, a handoff, or a presentation.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Target {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<String>,
}

/// The viewer's viewport in points and its scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Viewport {
    pub w: u32,
    pub h: u32,
    pub scale: u32,
}

/// `view.challenge`: the one request with no view yet and no per-view signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChallengeRequest {
    /// The viewer's device id. The host's browser binds the challenge to it and checks
    /// the later proof against the presence key it pinned for this id.
    pub viewer: String,
    pub target: Target,
    pub action: Action,
}

/// The answer to `view.challenge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChallengeAnswer {
    /// The id of the view the challenge opens; later requests carry it.
    pub view: String,
    pub challenge: Challenge,
    pub expires_in_ms: u64,
}

/// A presence proof: a signature by the viewer's presence key over
/// [`presence_statement`], made with a fresh biometric check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceProof {
    /// The per-view viewer public key the proof certifies. It signs every later
    /// request of the view.
    pub view_key: B64,
    /// The viewer's clock when it signed, in milliseconds since the Unix epoch.
    pub time_ms: u64,
    pub sig: B64,
}

/// A control operation inside `view.control`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlOp {
    Return,
    Cancel,
    Take,
    Renew,
    Viewport,
    Copy,
    Paste,
    #[serde(other)]
    Unknown,
}

/// The body of a signed request, tagged by `kind`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RequestBody {
    Open {
        challenge: Challenge,
        proof: PresenceProof,
        mode: Mode,
        viewport: Viewport,
        /// The viewer's complete offer with every candidate gathered.
        offer: Sdp,
    },
    Restart {
        offer: Sdp,
    },
    Still {
        last: u64,
    },
    Input {
        /// Input messages, interpreted by the browser; at most [`MAX_INPUT_BATCH`].
        events: Vec<serde_json::Value>,
    },
    Control {
        op: ControlOp,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        challenge: Option<Challenge>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proof: Option<PresenceProof>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        viewport: Option<Viewport>,
    },
    Close {
        reason: String,
    },
    #[serde(other)]
    Unknown,
}

/// The signed part of every request after `view.challenge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub view: String,
    /// Starts at 1 and rises by one with each request of the view.
    pub seq: u64,
    /// The viewer's clock in milliseconds since the Unix epoch.
    pub sent_ms: u64,
    pub body: RequestBody,
}

/// TURN credentials for a viewer, minted for a short time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnGrant {
    pub urls: Vec<String>,
    pub username: String,
    pub credential: crate::turn::Secret,
    pub ttl_s: u64,
}

/// The time limits of a view, enforced on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub idle_ms: u64,
    pub absolute_ms: u64,
}

/// The body of a signed answer from the host's browser, tagged by `kind`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AnswerBody {
    Open {
        answer: Sdp,
        /// The browser's per-view public key; it signs every later answer.
        host_view_key: B64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<TurnGrant>,
        limits: Limits,
    },
    Restart {
        answer: Sdp,
    },
    Still {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        jpeg: Option<B64>,
    },
    Input {
        applied: u32,
    },
    Control {
        ok: bool,
    },
    Refused {
        reason: Refusal,
    },
    #[serde(other)]
    Unknown,
}

/// The signed part of an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub view: String,
    /// The `seq` of the request this answers.
    pub seq: u64,
    pub body: AnswerBody,
}

/// Exact payload bytes and a signature over [`signing_bytes`] of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signed {
    pub payload: B64,
    pub sig: B64,
}

impl Signed {
    /// Parse the payload. Call only after the signature over [`signing_bytes`] of
    /// `self.payload` verified.
    pub fn parse<T: for<'de> Deserialize<'de>>(&self) -> Result<T, WireError> {
        serde_json::from_slice(&self.payload.0).map_err(|_| WireError::Malformed)
    }
}

/// The bytes a key signs for a payload under a domain tag.
pub fn signing_bytes(domain: &str, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(domain.len() + payload.len() + 8);
    put(&mut out, domain.as_bytes());
    put(&mut out, payload);
    out
}

/// Why an end refused a body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    Malformed,
    /// The `seq` is not greater than the last one accepted for the view.
    Replayed,
    /// `sent_ms` is more than [`MAX_SKEW_MS`] from the host's clock.
    Stale,
    TooLarge,
    #[serde(other)]
    Unknown,
}

/// A wire body that could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    Malformed,
    /// The session description has no DTLS fingerprint.
    NoFingerprint,
    /// The session description names two different DTLS fingerprints.
    ConflictingFingerprints,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Malformed => "malformed view body",
            Self::NoFingerprint => "the session description has no DTLS fingerprint",
            Self::ConflictingFingerprints => "the session description names two DTLS fingerprints",
        })
    }
}

impl std::error::Error for WireError {}

/// The fields a presence proof binds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresenceFields<'a> {
    pub host: &'a str,
    pub viewer: &'a str,
    pub challenge: &'a Challenge,
    pub action: Action,
    pub mode: Mode,
    pub tab: &'a str,
    /// [`fingerprint_digest`] of the viewer's offer.
    pub fingerprint_digest: [u8; 32],
    pub view_key: &'a [u8],
    pub time_ms: u64,
}

/// The bytes a viewer's presence key signs. Each field is length-prefixed, so no
/// value can shift into its neighbour.
pub fn presence_statement(fields: &PresenceFields<'_>) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    put(&mut out, PRESENCE_DOMAIN.as_bytes());
    put(&mut out, fields.host.as_bytes());
    put(&mut out, fields.viewer.as_bytes());
    put(&mut out, &fields.challenge.0);
    put(&mut out, fields.action.as_str().as_bytes());
    put(&mut out, fields.mode.as_str().as_bytes());
    put(&mut out, fields.tab.as_bytes());
    put(&mut out, &fields.fingerprint_digest);
    put(&mut out, fields.view_key);
    put(&mut out, &fields.time_ms.to_be_bytes());
    out
}

fn put(out: &mut Vec<u8>, bytes: &[u8]) {
    // Every field this crate writes is far below 4 GiB; saturate rather than wrap.
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
}

/// The DTLS fingerprint a session description names, normalized to
/// `"<algorithm lowercase> <HEX:UPPER>"`. Every `a=fingerprint` line must agree.
pub fn dtls_fingerprint(sdp: &str) -> Result<String, WireError> {
    let mut found: Option<String> = None;
    for line in sdp.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let Some(value) = line.strip_prefix("a=fingerprint:") else {
            continue;
        };
        let mut parts = value.split_whitespace();
        let (Some(algorithm), Some(hash), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err(WireError::Malformed);
        };
        let valid_hash = !hash.is_empty()
            && hash
                .split(':')
                .all(|octet| octet.len() == 2 && octet.bytes().all(|b| b.is_ascii_hexdigit()));
        if algorithm.is_empty() || !algorithm.is_ascii() || !valid_hash {
            return Err(WireError::Malformed);
        }
        let normal = format!(
            "{} {}",
            algorithm.to_ascii_lowercase(),
            hash.to_ascii_uppercase()
        );
        match &found {
            Some(previous) if *previous != normal => {
                return Err(WireError::ConflictingFingerprints);
            }
            _ => found = Some(normal),
        }
    }
    found.ok_or(WireError::NoFingerprint)
}

/// SHA-256 of the normalized DTLS fingerprint of a session description: the value a
/// presence proof binds.
pub fn fingerprint_digest(sdp: &str) -> Result<[u8; 32], WireError> {
    let normal = dtls_fingerprint(sdp)?;
    Ok(Sha256::digest(normal.as_bytes()).into())
}

/// The host's replay check for one view: `seq` must rise, and `sent_ms`, corrected by
/// the clock offset measured at `view.open`, must be within [`MAX_SKEW_MS`] of the
/// host's clock. Bodies on the WebRTC data channels need no such check: DTLS gives
/// them replay protection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeqGuard {
    last: u64,
    /// Host clock minus viewer clock at open, in milliseconds.
    offset_ms: i64,
}

impl SeqGuard {
    /// Start the guard from an accepted `view.open` with `seq` 1.
    pub fn at_open(open: &Request, host_now_ms: u64) -> Result<Self, Refusal> {
        if open.seq != 1 {
            return Err(Refusal::Replayed);
        }
        let offset_ms = i64::try_from(host_now_ms)
            .ok()
            .zip(i64::try_from(open.sent_ms).ok())
            .map(|(host, viewer)| host - viewer)
            .ok_or(Refusal::Malformed)?;
        Ok(Self { last: 1, offset_ms })
    }

    /// Accept or refuse a later request. A refused request changes nothing.
    pub fn check(&mut self, request: &Request, host_now_ms: u64) -> Result<(), Refusal> {
        if request.seq <= self.last {
            return Err(Refusal::Replayed);
        }
        let viewer = i128::from(request.sent_ms) + i128::from(self.offset_ms);
        if (viewer - i128::from(host_now_ms)).unsigned_abs() > u128::from(MAX_SKEW_MS) {
            return Err(Refusal::Stale);
        }
        if let RequestBody::Input { events } = &request.body
            && events.len() > MAX_INPUT_BATCH
        {
            return Err(Refusal::TooLarge);
        }
        self.last = request.seq;
        Ok(())
    }

    pub fn last_seq(&self) -> u64 {
        self.last
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const OFFER: &str = "v=0\r\no=- 1 2 IN IP4 0.0.0.0\r\ns=-\r\na=fingerprint:SHA-256 ab:cd:EF:01\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=fingerprint:sha-256 AB:CD:ef:01\r\n";

    #[test]
    fn fingerprint_is_normalized_across_sections() {
        assert_eq!(dtls_fingerprint(OFFER).unwrap(), "sha-256 AB:CD:EF:01");
        let digest = fingerprint_digest(OFFER).unwrap();
        assert_eq!(
            digest,
            <[u8; 32]>::from(Sha256::digest(b"sha-256 AB:CD:EF:01"))
        );
    }

    #[test]
    fn conflicting_or_missing_fingerprints_are_refused() {
        let two = format!("{OFFER}a=fingerprint:sha-256 AB:CD:EF:02\r\n");
        assert_eq!(
            dtls_fingerprint(&two),
            Err(WireError::ConflictingFingerprints)
        );
        assert_eq!(dtls_fingerprint("v=0\r\n"), Err(WireError::NoFingerprint));
        assert_eq!(
            dtls_fingerprint("a=fingerprint:sha-256\r\n"),
            Err(WireError::Malformed)
        );
        assert_eq!(
            dtls_fingerprint("a=fingerprint:sha-256 G1:00\r\n"),
            Err(WireError::Malformed)
        );
    }

    #[test]
    fn presence_statement_binds_every_field() {
        let challenge = Challenge([7; 32]);
        let base = PresenceFields {
            host: "dev_host",
            viewer: "dev_phone",
            challenge: &challenge,
            action: Action::Open,
            mode: Mode::Control,
            tab: "t7",
            fingerprint_digest: [1; 32],
            view_key: b"key",
            time_ms: 5,
        };
        let statement = presence_statement(&base);
        let other_challenge = Challenge([8; 32]);
        let variants = [
            PresenceFields {
                host: "dev_hos",
                ..base.clone()
            },
            PresenceFields {
                viewer: "dev_phone2",
                ..base.clone()
            },
            PresenceFields {
                challenge: &other_challenge,
                ..base.clone()
            },
            PresenceFields {
                action: Action::Take,
                ..base.clone()
            },
            PresenceFields {
                mode: Mode::Watch,
                ..base.clone()
            },
            PresenceFields {
                tab: "t8",
                ..base.clone()
            },
            PresenceFields {
                fingerprint_digest: [2; 32],
                ..base.clone()
            },
            PresenceFields {
                view_key: b"kez",
                ..base.clone()
            },
            PresenceFields {
                time_ms: 6,
                ..base.clone()
            },
        ];
        for variant in variants {
            assert_ne!(presence_statement(&variant), statement, "{variant:?}");
        }
        // Moving a byte between neighbours changes the statement too.
        let shifted = PresenceFields {
            host: "dev_hostd",
            viewer: "ev_phone",
            ..base.clone()
        };
        assert_ne!(presence_statement(&shifted), statement);
    }

    fn request(seq: u64, sent_ms: u64) -> Request {
        Request {
            view: "rv_1".into(),
            seq,
            sent_ms,
            body: RequestBody::Close {
                reason: "done".into(),
            },
        }
    }

    #[test]
    fn seq_guard_refuses_replay_reorder_and_stale() {
        let open = Request {
            seq: 1,
            ..request(1, 1_000_000)
        };
        // The viewer's clock runs 5 s behind the host's.
        let mut guard = SeqGuard::at_open(&open, 1_005_000).unwrap();
        assert_eq!(guard.check(&request(2, 1_001_000), 1_006_000), Ok(()));
        assert_eq!(
            guard.check(&request(2, 1_001_000), 1_006_000),
            Err(Refusal::Replayed)
        );
        assert_eq!(guard.check(&request(4, 1_002_000), 1_007_000), Ok(()));
        // A request overtaken by a later one is refused, not applied out of order.
        assert_eq!(
            guard.check(&request(3, 1_001_500), 1_007_000),
            Err(Refusal::Replayed)
        );
        // 61 seconds off after the offset is stale; a refusal does not advance seq.
        assert_eq!(
            guard.check(&request(5, 1_002_000), 1_068_001),
            Err(Refusal::Stale)
        );
        assert_eq!(guard.check(&request(5, 1_063_000), 1_068_001), Ok(()));
        assert_eq!(guard.last_seq(), 5);
        assert_eq!(
            SeqGuard::at_open(&request(2, 0), 0),
            Err(Refusal::Replayed),
            "an open must carry seq 1"
        );
    }

    #[test]
    fn oversized_input_batch_is_refused() {
        let mut guard = SeqGuard::at_open(&request(1, 0), 0).unwrap();
        let body = RequestBody::Input {
            events: vec![serde_json::Value::Null; MAX_INPUT_BATCH + 1],
        };
        let big = Request {
            body,
            ..request(2, 0)
        };
        assert_eq!(guard.check(&big, 0), Err(Refusal::TooLarge));
        assert_eq!(guard.last_seq(), 1);
    }

    #[test]
    fn unknown_fields_and_values_are_tolerated() {
        let text = r#"{"view":"rv_1","seq":3,"sent_ms":9,"later":true,
            "body":{"kind":"zoom","factor":2}}"#;
        let parsed: Request = serde_json::from_str(text).unwrap();
        assert_eq!(parsed.body, RequestBody::Unknown);
        let text = r#"{"viewer":"d","target":{"tab":"t1","window":"w"},"action":"peek"}"#;
        let parsed: ChallengeRequest = serde_json::from_str(text).unwrap();
        assert_eq!(parsed.action, Action::Unknown);
        let text = r#"{"kind":"control","op":"pinch","extra":1}"#;
        let parsed: RequestBody = serde_json::from_str(text).unwrap();
        assert!(matches!(
            parsed,
            RequestBody::Control {
                op: ControlOp::Unknown,
                ..
            }
        ));
    }

    #[test]
    fn debug_never_prints_bodies_or_secrets() {
        let sdp = Sdp(OFFER.into());
        let envelope = ViewEnvelope::new(b"sealed plaintext".to_vec());
        let shown = format!("{sdp:?} {envelope:?} {:?}", Challenge([9; 32]));
        assert!(!shown.contains("fingerprint") && !shown.contains("plaintext"));
        assert!(!shown.contains('9'), "{shown}");
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 64,
            rng_seed: proptest::test_runner::RngSeed::Fixed(0x5eed_0001),
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        #[test]
        fn fingerprint_parser_never_panics(text in "(a=fingerprint:[ -~]{0,40}\r?\n|[ -~]{0,30}\r?\n){0,6}") {
            let _ = dtls_fingerprint(&text);
        }

        #[test]
        fn fingerprint_parser_reads_any_well_formed_hash(bytes in proptest::collection::vec(any::<u8>(), 1..48), upper in any::<bool>()) {
            let hex: Vec<String> = bytes.iter().map(|b| if upper { format!("{b:02X}") } else { format!("{b:02x}") }).collect();
            let sdp = format!("v=0\r\na=fingerprint:sha-256 {}\r\n", hex.join(":"));
            let expected: Vec<String> = bytes.iter().map(|b| format!("{b:02X}")).collect();
            prop_assert_eq!(dtls_fingerprint(&sdp).unwrap(), format!("sha-256 {}", expected.join(":")));
        }

        #[test]
        fn request_parser_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..200)) {
            let signed = Signed { payload: B64(bytes), sig: B64(vec![]) };
            let _ = signed.parse::<Request>();
            let _ = signed.parse::<Answer>();
        }

        #[test]
        fn seq_guard_accepts_exactly_rising_seqs(seqs in proptest::collection::vec(1u64..40, 1..30)) {
            let mut guard = SeqGuard::at_open(&request(1, 0), 0).unwrap();
            let mut last = 1;
            for seq in seqs {
                let accepted = guard.check(&request(seq, 0), 0).is_ok();
                prop_assert_eq!(accepted, seq > last);
                if accepted { last = seq; }
            }
        }
    }
}
