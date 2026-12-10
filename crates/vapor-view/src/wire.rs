// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Signalling wire types of a remote view.
//!
//! A viewer and the host's browser exchange these bodies through sealed requests that
//! the daemon and its helper carry as [`ViewEnvelope`]s. Those carriers never parse an
//! envelope and are trusted for nothing: every check here runs at the two ends.
//!
//! Every request after the challenge is a [`Signed`] payload: the exact payload bytes
//! and a signature by the per-view viewer key over [`signing_bytes`]. The receiver
//! checks the payload's length for the kind of body it expects, verifies the signature
//! over the bytes it received, then parses them, so no JSON canonical form is needed.
//! Every string and list has a limit the parser enforces as it reads. Unknown fields
//! are ignored and unknown enum values parse as `Unknown`, so a newer peer's additions
//! do not break an older one; no statement signs or verifies an `Unknown` value.
//!
//! The stills rung has no wire format here. Its pictures and input travel inside the
//! envelope, which the carriers can open, so they need an inner seal between the two
//! per-view keys first; [`StillsBody`] holds the place and cannot be sent.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::de::{self, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::fmt;
use std::marker::PhantomData;

/// Domain tag of the presence statement a viewer signs with its presence key.
pub const PRESENCE_DOMAIN: &str = "vapor-view-presence-v2";
/// Domain tag of a signed request from a viewer.
pub const REQUEST_DOMAIN: &str = "vapor-view-request-v1";
/// Domain tag of a later answer, signed with the browser's per-view key.
pub const ANSWER_DOMAIN: &str = "vapor-view-answer-v1";
/// Domain tag of the open answer, signed with the host's pinned key.
pub const HOST_OPEN_DOMAIN: &str = "vapor-view-host-open-v1";
/// A challenge is accepted once, within this many milliseconds of being issued.
pub const CHALLENGE_TTL_MS: u64 = 60_000;
/// A request whose `sent_ms` is further than this from the host's clock is refused.
pub const MAX_SKEW_MS: u64 = 60_000;

/// The longest id: a device, view, tab, handoff, or presentation.
pub const MAX_ID_BYTES: usize = 64;
/// The longest free-text reason.
pub const MAX_REASON_BYTES: usize = 256;
/// The longest session description, and the most lines it may have.
pub const MAX_SDP_BYTES: usize = 8 * 1024;
pub const MAX_SDP_LINES: usize = 256;
/// The longest public key or signature.
pub const MAX_KEY_BYTES: usize = 160;
/// TURN grant limits.
pub const MAX_TURN_URLS: usize = 4;
pub const MAX_URL_BYTES: usize = 256;
pub const MAX_USERNAME_BYTES: usize = 128;
pub const MAX_CREDENTIAL_BYTES: usize = 128;
/// The longest signed payload of any kind; [`Kind::max_payload_bytes`] is tighter.
pub const MAX_PAYLOAD_BYTES: usize = 12 * 1024;
/// The longest serialized [`Signed`]: the payload in base64 and a signature.
pub const MAX_SIGNED_BYTES: usize = MAX_PAYLOAD_BYTES * 4 / 3 + 512;

// ---- Bounded readers ------------------------------------------------------------

fn bounded_str<'de, D: Deserializer<'de>>(d: D, max: usize) -> Result<String, D::Error> {
    struct V(usize);
    impl Visitor<'_> for V {
        type Value = String;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "a string of at most {} bytes", self.0)
        }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<String, E> {
            if v.len() > self.0 {
                return Err(E::custom("string too long"));
            }
            Ok(v.to_owned())
        }
    }
    d.deserialize_str(V(max))
}

fn decode_b64<E: de::Error>(text: &str, max: usize) -> Result<Vec<u8>, E> {
    // Check the encoded length first, so nothing longer than `max` is ever decoded.
    if text.len() > max.div_ceil(3) * 4 {
        return Err(E::custom("base64 value too long"));
    }
    let bytes = URL_SAFE_NO_PAD.decode(text.as_bytes()).map_err(E::custom)?;
    if bytes.len() > max {
        return Err(E::custom("base64 value too long"));
    }
    Ok(bytes)
}

fn bounded_b64<'de, D: Deserializer<'de>, const MAX: usize>(d: D) -> Result<B64, D::Error> {
    struct V(usize);
    impl Visitor<'_> for V {
        type Value = B64;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "base64url of at most {} bytes", self.0)
        }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<B64, E> {
            decode_b64(v, self.0).map(B64)
        }
    }
    d.deserialize_str(V(MAX))
}

/// A list read one element at a time, refused at the first element past `max`.
fn bounded_vec<'de, D, T, const MAX: usize>(d: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct V<T>(usize, PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
        type Value = Vec<T>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "a list of at most {} items", self.0)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
            let mut out = Vec::new();
            while let Some(item) = seq.next_element()? {
                if out.len() == self.0 {
                    return Err(de::Error::custom("list too long"));
                }
                out.push(item);
            }
            Ok(out)
        }
    }
    d.deserialize_seq(V(MAX, PhantomData))
}

fn url<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    bounded_str(d, MAX_URL_BYTES)
}

#[derive(Deserialize)]
#[serde(transparent)]
struct Url(#[serde(deserialize_with = "url")] String);

fn urls<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    let urls: Vec<Url> = bounded_vec::<D, Url, MAX_TURN_URLS>(d)?;
    Ok(urls.into_iter().map(|u| u.0).collect())
}

fn reason<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    bounded_str(d, MAX_REASON_BYTES)
}

fn username<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    bounded_str(d, MAX_USERNAME_BYTES)
}

fn credential<'de, D: Deserializer<'de>>(d: D) -> Result<crate::turn::Secret, D::Error> {
    bounded_str(d, MAX_CREDENTIAL_BYTES).map(crate::turn::Secret::new)
}

// ---- Values ---------------------------------------------------------------------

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
    /// Bounded by [`MAX_KEY_BYTES`]: keys and signatures. Longer values use a
    /// field-specific reader.
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        bounded_b64::<D, MAX_KEY_BYTES>(d)
    }
}

/// An id: at most [`MAX_ID_BYTES`] bytes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct Id(String);

impl Id {
    /// `None` when `id` is longer than [`MAX_ID_BYTES`].
    pub fn new(id: &str) -> Option<Self> {
        (id.len() <= MAX_ID_BYTES).then(|| Self(id.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for Id {
    /// For literals in tests and fixtures; panics past [`MAX_ID_BYTES`].
    fn from(id: &str) -> Self {
        match Self::new(id) {
            Some(id) => id,
            None => panic!("an id is at most {MAX_ID_BYTES} bytes"),
        }
    }
}

impl<'de> Deserialize<'de> for Id {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        bounded_str(d, MAX_ID_BYTES).map(Id)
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
        let bytes = bounded_b64::<D, 32>(d)?.0;
        <[u8; 32]>::try_from(bytes.as_slice())
            .map(Challenge)
            .map_err(|_| de::Error::custom("a challenge is 32 bytes"))
    }
}

/// A session description: at most [`MAX_SDP_BYTES`] bytes and [`MAX_SDP_LINES`]
/// lines. Its body is never printed: `Debug` shows only its length.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Sdp(pub String);

impl fmt::Debug for Sdp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sdp({} bytes)", self.0.len())
    }
}

impl<'de> Deserialize<'de> for Sdp {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = bounded_str(d, MAX_SDP_BYTES)?;
        if text.split('\n').count() > MAX_SDP_LINES {
            return Err(de::Error::custom("session description has too many lines"));
        }
        Ok(Sdp(text))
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
    /// The name a statement binds; `None` for `Unknown`, which is never signed.
    pub fn signed_name(self) -> Option<&'static str> {
        match self {
            Self::Open => Some("open"),
            Self::Take => Some("take"),
            Self::Renew => Some("renew"),
            Self::Resume => Some("resume"),
            Self::Unknown => None,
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
    /// The name a statement binds; `None` for `Unknown`, which is never signed.
    pub fn signed_name(self) -> Option<&'static str> {
        match self {
            Self::Watch => Some("watch"),
            Self::Control => Some("control"),
            Self::Unknown => None,
        }
    }
}

/// The page a viewer asks for. The kind travels with the id, so a proof for one kind
/// never matches another that shares an id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    Tab {
        id: Id,
    },
    Handoff {
        id: Id,
    },
    Presentation {
        id: Id,
    },
    #[serde(other)]
    Unknown,
}

impl Target {
    /// The kind and id a statement binds; `None` for `Unknown`.
    pub fn signed_parts(&self) -> Option<(&'static str, &str)> {
        match self {
            Self::Tab { id } => Some(("tab", id.as_str())),
            Self::Handoff { id } => Some(("handoff", id.as_str())),
            Self::Presentation { id } => Some(("presentation", id.as_str())),
            Self::Unknown => None,
        }
    }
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
    pub viewer: Id,
    pub target: Target,
    pub action: Action,
}

/// The answer to `view.challenge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChallengeAnswer {
    /// The id of the view the challenge opens; later requests carry it.
    pub view: Id,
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
    #[serde(other)]
    Unknown,
}

/// A body of the stills rung: a picture from the host, or input from the viewer.
///
/// Its format arrives with an inner seal between the two per-view keys, so that the
/// daemon and its helper, which open the envelope, read neither pictures nor typed
/// text. Until then this type has no values: nothing can build one, so no request or
/// answer carries one, and a `still` or `input` kind parses as `Unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StillsBody {}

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
    /// An ICE restart: the viewer's new offer.
    Restart { offer: Sdp },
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
        #[serde(deserialize_with = "reason")]
        reason: String,
    },
    #[serde(other)]
    Unknown,
}

/// The signed part of every request after `view.challenge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub view: Id,
    /// Starts at 1 and rises by one with each request of the view.
    pub seq: u64,
    /// The viewer's clock in milliseconds since the Unix epoch.
    pub sent_ms: u64,
    pub body: RequestBody,
}

/// TURN credentials for a viewer, minted for a short time. `Debug` shows neither the
/// username, which carries the device id, nor the credential.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnGrant {
    #[serde(deserialize_with = "urls")]
    pub urls: Vec<String>,
    #[serde(deserialize_with = "username")]
    pub username: String,
    #[serde(deserialize_with = "credential")]
    pub credential: crate::turn::Secret,
    pub ttl_s: u64,
}

impl fmt::Debug for TurnGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurnGrant")
            .field("urls", &self.urls)
            .field("ttl_s", &self.ttl_s)
            .finish_non_exhaustive()
    }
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
    /// Signed with the host's pinned key over [`host_open_statement`].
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
    pub view: Id,
    /// The `seq` of the request this answers.
    pub seq: u64,
    pub body: AnswerBody,
}

/// What a receiver expects a payload to hold. The RPC method names it, so the
/// receiver knows the limit before it reads a byte of the payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Challenge,
    Open,
    Restart,
    Control,
    Close,
    /// Any answer from the host's browser.
    Answer,
}

impl Kind {
    /// The longest payload of this kind.
    pub const fn max_payload_bytes(self) -> usize {
        match self {
            Self::Challenge => 512,
            // A full offer, a presence proof, and the fields around them.
            Self::Open | Self::Answer => MAX_PAYLOAD_BYTES,
            Self::Restart => MAX_SDP_BYTES + 1024,
            Self::Control => 2 * 1024,
            Self::Close => 1024,
        }
    }

    fn matches(self, body: &RequestBody) -> bool {
        matches!(
            (self, body),
            (Self::Open, RequestBody::Open { .. })
                | (Self::Restart, RequestBody::Restart { .. })
                | (Self::Control, RequestBody::Control { .. })
                | (Self::Close, RequestBody::Close { .. })
        )
    }
}

/// Exact payload bytes and a signature over [`signing_bytes`] of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signed {
    #[serde(deserialize_with = "bounded_b64::<_, MAX_PAYLOAD_BYTES>")]
    pub payload: B64,
    pub sig: B64,
}

impl Signed {
    /// Read a signed body from its bytes, refusing anything over
    /// [`MAX_SIGNED_BYTES`] before parsing.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        if bytes.len() > MAX_SIGNED_BYTES {
            return Err(WireError::TooLarge);
        }
        serde_json::from_slice(bytes).map_err(|_| WireError::Malformed)
    }

    /// Parse a request of `kind`: the length is checked first, then the body must be
    /// of that kind. Call only after the signature over [`signing_bytes`] of
    /// `self.payload` verified.
    pub fn parse_request(&self, kind: Kind) -> Result<Request, WireError> {
        if kind == Kind::Challenge || kind == Kind::Answer {
            return Err(WireError::Malformed);
        }
        let request: Request = parse_limited(&self.payload.0, kind)?;
        if !kind.matches(&request.body) {
            return Err(WireError::Malformed);
        }
        Ok(request)
    }

    /// Parse an answer. Call only after its signature verified.
    pub fn parse_answer(&self) -> Result<Answer, WireError> {
        parse_limited(&self.payload.0, Kind::Answer)
    }
}

/// Parse `view.challenge`, which carries no signature.
pub fn parse_challenge(bytes: &[u8]) -> Result<ChallengeRequest, WireError> {
    parse_limited(bytes, Kind::Challenge)
}

fn parse_limited<T: for<'de> Deserialize<'de>>(bytes: &[u8], kind: Kind) -> Result<T, WireError> {
    if bytes.len() > kind.max_payload_bytes() {
        return Err(WireError::TooLarge);
    }
    serde_json::from_slice(bytes).map_err(|_| WireError::Malformed)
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
    /// The request names another view.
    WrongView,
    #[serde(other)]
    Unknown,
}

/// A wire body that could not be read or signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    Malformed,
    /// Longer than its kind allows; refused before parsing.
    TooLarge,
    /// The session description has no DTLS fingerprint.
    NoFingerprint,
    /// The session description names two different DTLS fingerprints.
    ConflictingFingerprints,
    /// A fingerprint other than SHA-256 with 32 octets.
    UnsupportedFingerprint,
    /// A statement would bind an `Unknown` action, mode, or target.
    Unsignable,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Malformed => "malformed view body",
            Self::TooLarge => "view body too large",
            Self::NoFingerprint => "the session description has no DTLS fingerprint",
            Self::ConflictingFingerprints => "the session description names two DTLS fingerprints",
            Self::UnsupportedFingerprint => "the DTLS fingerprint is not SHA-256",
            Self::Unsignable => "a statement cannot bind an unknown value",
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
    pub target: &'a Target,
    /// [`fingerprint_digest`] of the viewer's offer.
    pub fingerprint_digest: [u8; 32],
    pub view_key: &'a [u8],
    pub time_ms: u64,
}

/// The bytes a viewer's presence key signs. Each field is length-prefixed, so no
/// value can shift into its neighbour. An `Unknown` action, mode, or target has no
/// statement, so it can be neither signed nor verified.
pub fn presence_statement(fields: &PresenceFields<'_>) -> Result<Vec<u8>, WireError> {
    let action = fields.action.signed_name().ok_or(WireError::Unsignable)?;
    let mode = fields.mode.signed_name().ok_or(WireError::Unsignable)?;
    let (kind, id) = fields.target.signed_parts().ok_or(WireError::Unsignable)?;
    let mut out = Vec::with_capacity(256);
    put(&mut out, PRESENCE_DOMAIN.as_bytes());
    put(&mut out, fields.host.as_bytes());
    put(&mut out, fields.viewer.as_bytes());
    put(&mut out, &fields.challenge.0);
    put(&mut out, action.as_bytes());
    put(&mut out, mode.as_bytes());
    put(&mut out, kind.as_bytes());
    put(&mut out, id.as_bytes());
    put(&mut out, &fields.fingerprint_digest);
    put(&mut out, fields.view_key);
    put(&mut out, &fields.time_ms.to_be_bytes());
    Ok(out)
}

/// The fields the host's pinned key binds in the open answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostOpenFields<'a> {
    pub host: &'a str,
    pub viewer: &'a str,
    pub view: &'a str,
    pub challenge: &'a Challenge,
    /// [`fingerprint_digest`] of the viewer's offer the answer accepts.
    pub offer_digest: [u8; 32],
    /// [`fingerprint_digest`] of the answer.
    pub answer_digest: [u8; 32],
    /// The browser's per-view key that signs every later answer.
    pub host_view_key: &'a [u8],
    /// The exact answer payload bytes.
    pub payload: &'a [u8],
}

/// The bytes the host's pinned key signs for the open answer. It binds the answer to
/// the challenge and to the viewer's offer, not only to the view id.
pub fn host_open_statement(fields: &HostOpenFields<'_>) -> Vec<u8> {
    let mut out = Vec::with_capacity(fields.payload.len() + 256);
    put(&mut out, HOST_OPEN_DOMAIN.as_bytes());
    put(&mut out, fields.host.as_bytes());
    put(&mut out, fields.viewer.as_bytes());
    put(&mut out, fields.view.as_bytes());
    put(&mut out, &fields.challenge.0);
    put(&mut out, &fields.offer_digest);
    put(&mut out, &fields.answer_digest);
    put(&mut out, fields.host_view_key);
    put(&mut out, fields.payload);
    out
}

fn put(out: &mut Vec<u8>, bytes: &[u8]) {
    // Every field this crate writes is far below 4 GiB; saturate rather than wrap.
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
}

/// The DTLS fingerprint a session description names, normalized to
/// `"sha-256 <HEX:UPPER>"`. Every `a=fingerprint` line must agree, and each must be
/// SHA-256 with 32 octets.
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
        let valid_hash = hash
            .split(':')
            .all(|octet| octet.len() == 2 && octet.bytes().all(|b| b.is_ascii_hexdigit()));
        if !valid_hash {
            return Err(WireError::Malformed);
        }
        if !algorithm.eq_ignore_ascii_case("sha-256") || hash.split(':').count() != 32 {
            return Err(WireError::UnsupportedFingerprint);
        }
        let normal = format!("sha-256 {}", hash.to_ascii_uppercase());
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

/// The host's replay check for one view: the request must name the view, `seq` must
/// rise, and `sent_ms`, corrected by the clock offset measured at `view.open`, must
/// be within [`MAX_SKEW_MS`] of the host's clock. Bodies on the WebRTC data channels
/// need no such check: DTLS gives them replay protection.
///
/// This is the reference the browser's own check follows; the browser enforces it,
/// never a carrier that links this crate. The offset absorbs however long a carrier
/// held `view.open`, up to the challenge's lifetime, so a carrier can stretch the
/// skew window by that much. A viewer that restarts counts from 1 again, which every
/// later request of the view refuses: it opens a new view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeqGuard {
    view: Id,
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
        Ok(Self {
            view: open.view.clone(),
            last: 1,
            offset_ms,
        })
    }

    /// Accept or refuse a later request. A refused request changes nothing. An
    /// accepted one returns how many `seq` values it skipped: a gap shows requests a
    /// carrier dropped or holds back, and those are refused if they arrive later.
    pub fn check(&mut self, request: &Request, host_now_ms: u64) -> Result<u64, Refusal> {
        if request.view != self.view {
            return Err(Refusal::WrongView);
        }
        if request.seq <= self.last {
            return Err(Refusal::Replayed);
        }
        let viewer = i128::from(request.sent_ms) + i128::from(self.offset_ms);
        if (viewer - i128::from(host_now_ms)).unsigned_abs() > u128::from(MAX_SKEW_MS) {
            return Err(Refusal::Stale);
        }
        let skipped = request.seq - self.last - 1;
        self.last = request.seq;
        Ok(skipped)
    }

    pub fn last_seq(&self) -> u64 {
        self.last
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const HASH: &str = "6B:8B:13:F8:2C:A4:B1:93:0E:62:B9:1C:42:9C:3A:61:5A:63:DC:3D:A1:73:F0:0D:5E:11:27:7A:8A:62:9A:C9";

    fn offer() -> String {
        format!(
            "v=0\r\no=- 1 2 IN IP4 0.0.0.0\r\ns=-\r\na=fingerprint:SHA-256 {}\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=fingerprint:sha-256 {}\r\n",
            HASH.to_ascii_lowercase(),
            HASH
        )
    }

    #[test]
    fn fingerprint_is_normalized_across_sections() {
        let expected = format!("sha-256 {HASH}");
        assert_eq!(dtls_fingerprint(&offer()).unwrap(), expected);
        let digest = fingerprint_digest(&offer()).unwrap();
        assert_eq!(
            digest,
            <[u8; 32]>::from(Sha256::digest(expected.as_bytes()))
        );
    }

    #[test]
    fn conflicting_missing_or_weak_fingerprints_are_refused() {
        let other = HASH.replacen("6B", "6C", 1);
        let two = format!("{}a=fingerprint:sha-256 {other}\r\n", offer());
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
        let sha1 = format!("a=fingerprint:sha-1 {}\r\n", &HASH[..59]);
        assert_eq!(
            dtls_fingerprint(&sha1),
            Err(WireError::UnsupportedFingerprint)
        );
        let short = format!("a=fingerprint:sha-256 {}\r\n", &HASH[..92]);
        assert_eq!(
            dtls_fingerprint(&short),
            Err(WireError::UnsupportedFingerprint)
        );
    }

    fn fields<'a>(challenge: &'a Challenge, target: &'a Target) -> PresenceFields<'a> {
        PresenceFields {
            host: "dev_host",
            viewer: "dev_phone",
            challenge,
            action: Action::Open,
            mode: Mode::Control,
            target,
            fingerprint_digest: [1; 32],
            view_key: b"key",
            time_ms: 5,
        }
    }

    #[test]
    fn presence_statement_binds_every_field_and_the_target_kind() {
        let challenge = Challenge([7; 32]);
        let tab = Target::Tab { id: "t7".into() };
        let base = fields(&challenge, &tab);
        let statement = presence_statement(&base).unwrap();
        let other_challenge = Challenge([8; 32]);
        let other_tab = Target::Tab { id: "t8".into() };
        let handoff = Target::Handoff { id: "t7".into() };
        let presentation = Target::Presentation { id: "t7".into() };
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
                target: &other_tab,
                ..base.clone()
            },
            PresenceFields {
                target: &handoff,
                ..base.clone()
            },
            PresenceFields {
                target: &presentation,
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
            assert_ne!(
                presence_statement(&variant).unwrap(),
                statement,
                "{variant:?}"
            );
        }
        // Moving a byte between neighbours changes the statement too.
        let shifted = PresenceFields {
            host: "dev_hostd",
            viewer: "ev_phone",
            ..base.clone()
        };
        assert_ne!(presence_statement(&shifted).unwrap(), statement);
    }

    #[test]
    fn unknown_values_cannot_be_signed_or_verified() {
        let challenge = Challenge([7; 32]);
        let tab = Target::Tab { id: "t7".into() };
        let unknown = Target::Unknown;
        let base = fields(&challenge, &tab);
        for refused in [
            PresenceFields {
                action: Action::Unknown,
                ..base.clone()
            },
            PresenceFields {
                mode: Mode::Unknown,
                ..base.clone()
            },
            PresenceFields {
                target: &unknown,
                ..base.clone()
            },
        ] {
            assert_eq!(presence_statement(&refused), Err(WireError::Unsignable));
        }
        // A newer peer's values parse as Unknown and so have no statement either.
        let parsed: ChallengeRequest = serde_json::from_str(
            r#"{"viewer":"d","target":{"kind":"window","id":"w1"},"action":"peek"}"#,
        )
        .unwrap();
        assert_eq!(
            (parsed.action, &parsed.target),
            (Action::Unknown, &Target::Unknown)
        );
    }

    #[test]
    fn every_statement_has_its_own_domain() {
        let domains = [
            PRESENCE_DOMAIN,
            REQUEST_DOMAIN,
            ANSWER_DOMAIN,
            HOST_OPEN_DOMAIN,
        ];
        for (i, a) in domains.iter().enumerate() {
            for b in &domains[i + 1..] {
                assert_ne!(a, b);
            }
        }
        let challenge = Challenge([7; 32]);
        let tab = Target::Tab { id: "t7".into() };
        let presence = presence_statement(&fields(&challenge, &tab)).unwrap();
        let host_open = host_open_statement(&HostOpenFields {
            host: "dev_host",
            viewer: "dev_phone",
            view: "rv_1",
            challenge: &challenge,
            offer_digest: [1; 32],
            answer_digest: [2; 32],
            host_view_key: b"key",
            payload: b"{}",
        });
        let request = signing_bytes(REQUEST_DOMAIN, b"{}");
        let answer = signing_bytes(ANSWER_DOMAIN, b"{}");
        for (bytes, domain) in [
            (&presence, PRESENCE_DOMAIN),
            (&host_open, HOST_OPEN_DOMAIN),
            (&request, REQUEST_DOMAIN),
            (&answer, ANSWER_DOMAIN),
        ] {
            let mut tag = (domain.len() as u32).to_be_bytes().to_vec();
            tag.extend_from_slice(domain.as_bytes());
            assert!(bytes.starts_with(&tag), "{domain}");
        }
    }

    #[test]
    fn host_open_statement_binds_challenge_offer_and_answer() {
        let challenge = Challenge([7; 32]);
        let base = HostOpenFields {
            host: "dev_host",
            viewer: "dev_phone",
            view: "rv_1",
            challenge: &challenge,
            offer_digest: [1; 32],
            answer_digest: [2; 32],
            host_view_key: b"key",
            payload: b"{\"seq\":1}",
        };
        let statement = host_open_statement(&base);
        let other = Challenge([8; 32]);
        for variant in [
            HostOpenFields {
                view: "rv_2",
                ..base.clone()
            },
            HostOpenFields {
                challenge: &other,
                ..base.clone()
            },
            HostOpenFields {
                offer_digest: [3; 32],
                ..base.clone()
            },
            HostOpenFields {
                answer_digest: [3; 32],
                ..base.clone()
            },
            HostOpenFields {
                host_view_key: b"kez",
                ..base.clone()
            },
            HostOpenFields {
                payload: b"{\"seq\":2}",
                ..base.clone()
            },
        ] {
            assert_ne!(host_open_statement(&variant), statement, "{variant:?}");
        }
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
    fn seq_guard_refuses_replay_reorder_stale_and_other_views() {
        let open = request(1, 1_000_000);
        // The viewer's clock runs 5 s behind the host's.
        let mut guard = SeqGuard::at_open(&open, 1_005_000).unwrap();
        assert_eq!(guard.check(&request(2, 1_001_000), 1_006_000), Ok(0));
        assert_eq!(
            guard.check(&request(2, 1_001_000), 1_006_000),
            Err(Refusal::Replayed)
        );
        // A gap is accepted and reported.
        assert_eq!(guard.check(&request(4, 1_002_000), 1_007_000), Ok(1));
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
        let elsewhere = Request {
            view: "rv_2".into(),
            ..request(5, 1_063_000)
        };
        assert_eq!(guard.check(&elsewhere, 1_068_001), Err(Refusal::WrongView));
        assert_eq!(guard.check(&request(5, 1_063_000), 1_068_001), Ok(0));
        assert_eq!(guard.last_seq(), 5);
        assert_eq!(
            SeqGuard::at_open(&request(2, 0), 0),
            Err(Refusal::Replayed),
            "an open must carry seq 1"
        );
    }

    #[test]
    fn stills_and_input_bodies_parse_as_unknown() {
        for text in [
            r#"{"view":"rv_1","seq":3,"sent_ms":9,"body":{"kind":"still","last":4}}"#,
            r#"{"view":"rv_1","seq":3,"sent_ms":9,"body":{"kind":"input","events":[{"type":"text","text":"a"}]}}"#,
        ] {
            let parsed: Request = serde_json::from_str(text).unwrap();
            assert_eq!(parsed.body, RequestBody::Unknown);
        }
        let text = r#"{"view":"rv_1","seq":3,"body":{"kind":"still","jpeg":"AAAA"}}"#;
        assert_eq!(
            serde_json::from_str::<Answer>(text).unwrap().body,
            AnswerBody::Unknown
        );
    }

    #[test]
    fn unknown_fields_and_values_are_tolerated() {
        let text = r#"{"view":"rv_1","seq":3,"sent_ms":9,"later":true,
            "body":{"kind":"zoom","factor":2}}"#;
        let parsed: Request = serde_json::from_str(text).unwrap();
        assert_eq!(parsed.body, RequestBody::Unknown);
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

    fn signed(payload: Vec<u8>) -> Signed {
        Signed {
            payload: B64(payload),
            sig: B64(vec![1; 64]),
        }
    }

    #[test]
    fn payloads_over_their_kind_limit_are_refused_before_parsing() {
        // Not JSON at all: a parser would say Malformed; the limit answers first.
        for kind in [Kind::Open, Kind::Restart, Kind::Control, Kind::Close] {
            let long = signed(vec![b'x'; kind.max_payload_bytes() + 1]);
            assert_eq!(
                long.parse_request(kind),
                Err(WireError::TooLarge),
                "{kind:?}"
            );
        }
        assert_eq!(
            signed(vec![b'x'; MAX_PAYLOAD_BYTES + 1]).parse_answer(),
            Err(WireError::TooLarge)
        );
        assert_eq!(parse_challenge(&[b'x'; 513]), Err(WireError::TooLarge));
        assert_eq!(
            Signed::from_bytes(&vec![b' '; MAX_SIGNED_BYTES + 1]),
            Err(WireError::TooLarge)
        );
        // A close is refused where an open is expected.
        let close = serde_json::to_vec(&request(2, 0)).unwrap();
        assert_eq!(
            signed(close.clone()).parse_request(Kind::Open),
            Err(WireError::Malformed)
        );
        assert!(signed(close).parse_request(Kind::Close).is_ok());
    }

    #[test]
    fn strings_and_lists_past_their_limits_are_refused() {
        let id = "a".repeat(MAX_ID_BYTES + 1);
        let text = format!(
            r#"{{"view":"{id}","seq":2,"sent_ms":0,"body":{{"kind":"close","reason":""}}}}"#
        );
        assert!(
            signed(text.into_bytes())
                .parse_request(Kind::Close)
                .is_err()
        );
        let reason = "r".repeat(MAX_REASON_BYTES + 1);
        let text = format!(
            r#"{{"view":"rv","seq":2,"sent_ms":0,"body":{{"kind":"close","reason":"{reason}"}}}}"#
        );
        assert!(
            signed(text.into_bytes())
                .parse_request(Kind::Close)
                .is_err()
        );
        let lines = "a=x\r\n".repeat(MAX_SDP_LINES);
        let text = format!(
            r#"{{"view":"rv","seq":2,"sent_ms":0,"body":{{"kind":"restart","offer":"{}"}}}}"#,
            lines.replace("\r\n", "\\r\\n")
        );
        assert!(
            signed(text.into_bytes())
                .parse_request(Kind::Restart)
                .is_err()
        );
        let urls = ["\"turn:t\""; MAX_TURN_URLS + 1].join(",");
        let text = format!(r#"{{"urls":[{urls}],"username":"u","credential":"c","ttl_s":1}}"#);
        assert!(serde_json::from_str::<TurnGrant>(&text).is_err());
        let urls = ["\"turn:t\""; MAX_TURN_URLS].join(",");
        let text = format!(r#"{{"urls":[{urls}],"username":"u","credential":"c","ttl_s":1}}"#);
        assert!(serde_json::from_str::<TurnGrant>(&text).is_ok());
        let key = URL_SAFE_NO_PAD.encode(vec![4u8; MAX_KEY_BYTES + 1]);
        assert!(serde_json::from_str::<B64>(&format!("\"{key}\"")).is_err());
    }

    #[test]
    fn debug_never_prints_bodies_or_secrets() {
        let sdp = Sdp(offer());
        let envelope = ViewEnvelope::new(b"sealed plaintext".to_vec());
        let grant = TurnGrant {
            urls: vec!["turn:t".into()],
            username: "1700000000:dev_phone".into(),
            credential: crate::turn::Secret::new("pw-123".into()),
            ttl_s: 600,
        };
        let shown = format!("{sdp:?} {envelope:?} {:?} {grant:?}", Challenge([9; 32]));
        assert!(!shown.contains("fingerprint") && !shown.contains("plaintext"));
        assert!(
            !shown.contains("dev_phone") && !shown.contains("pw-123"),
            "{shown}"
        );
        assert!(!shown.contains('9'), "{shown}");
    }

    /// Bodies close to valid: well-formed requests of every kind with fields near
    /// their limits, then cut, spliced, or with bytes replaced.
    fn near_valid() -> impl Strategy<Value = (Kind, Vec<u8>)> {
        let id = proptest::string::string_regex("[a-z0-9_]{0,70}").unwrap();
        let text = || proptest::string::string_regex("[ -~]{0,300}").unwrap();
        let body = prop_oneof![
            text().prop_map(|reason| (Kind::Close, serde_json::json!({"kind": "close", "reason": reason}))),
            (text(), 0usize..300).prop_map(|(line, n)| {
                (Kind::Restart, serde_json::json!({"kind": "restart", "offer": format!("{line}\r\n").repeat(n)}))
            }),
            (any::<u32>(), any::<u32>()).prop_map(|(w, h)| {
                (Kind::Control, serde_json::json!({"kind": "control", "op": "viewport", "viewport": {"w": w, "h": h, "scale": 2}}))
            }),
            text().prop_map(|key| {
                (Kind::Open, serde_json::json!({"kind": "open", "challenge": URL_SAFE_NO_PAD.encode([7u8; 32]),
                    "proof": {"view_key": key, "time_ms": 1, "sig": "AAAA"}, "mode": "watch",
                    "viewport": {"w": 1, "h": 1, "scale": 1}, "offer": "v=0\r\n"}))
            }),
        ];
        (
            id,
            any::<u64>(),
            body,
            proptest::collection::vec((any::<usize>(), any::<u8>()), 0..4),
            any::<Option<usize>>(),
        )
            .prop_map(|(view, seq, (kind, body), edits, cut)| {
                let mut bytes = serde_json::to_vec(
                    &serde_json::json!({"view": view, "seq": seq, "sent_ms": 0, "body": body}),
                )
                .unwrap();
                for (at, byte) in edits {
                    if !bytes.is_empty() {
                        let at = at % bytes.len();
                        bytes[at] = byte;
                    }
                }
                if let Some(cut) = cut
                    && !bytes.is_empty()
                {
                    bytes.truncate(cut % bytes.len());
                }
                (kind, bytes)
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 256,
            rng_seed: proptest::test_runner::RngSeed::Fixed(0x5eed_0001),
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        #[test]
        fn fingerprint_parser_never_panics(text in "(a=fingerprint:[ -~]{0,40}\r?\n|[ -~]{0,30}\r?\n){0,6}") {
            let _ = dtls_fingerprint(&text);
        }

        #[test]
        fn fingerprint_parser_reads_any_sha256(bytes in proptest::array::uniform32(any::<u8>()), upper in any::<bool>()) {
            let hex: Vec<String> = bytes.iter().map(|b| if upper { format!("{b:02X}") } else { format!("{b:02x}") }).collect();
            let sdp = format!("v=0\r\na=fingerprint:sha-256 {}\r\n", hex.join(":"));
            let expected: Vec<String> = bytes.iter().map(|b| format!("{b:02X}")).collect();
            prop_assert_eq!(dtls_fingerprint(&sdp).unwrap(), format!("sha-256 {}", expected.join(":")));
        }

        #[test]
        fn request_parser_never_panics_on_random_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..200)) {
            let _ = signed(bytes.clone()).parse_request(Kind::Open);
            let _ = signed(bytes.clone()).parse_answer();
            let _ = parse_challenge(&bytes);
            let _ = Signed::from_bytes(&bytes);
        }

        #[test]
        fn near_valid_requests_parse_within_their_limits((kind, bytes) in near_valid()) {
            match signed(bytes.clone()).parse_request(kind) {
                Ok(request) => {
                    prop_assert!(bytes.len() <= kind.max_payload_bytes());
                    prop_assert!(request.view.as_str().len() <= MAX_ID_BYTES);
                    prop_assert!(kind.matches(&request.body));
                    match &request.body {
                        RequestBody::Close { reason } => prop_assert!(reason.len() <= MAX_REASON_BYTES),
                        RequestBody::Restart { offer } | RequestBody::Open { offer, .. } => {
                            prop_assert!(offer.0.len() <= MAX_SDP_BYTES);
                            prop_assert!(offer.0.split('\n').count() <= MAX_SDP_LINES);
                        }
                        _ => {}
                    }
                }
                Err(WireError::TooLarge) => prop_assert!(bytes.len() > kind.max_payload_bytes()),
                Err(_) => {}
            }
        }

        #[test]
        fn seq_guard_accepts_exactly_rising_seqs(seqs in proptest::collection::vec(1u64..40, 1..30)) {
            let mut guard = SeqGuard::at_open(&request(1, 0), 0).unwrap();
            let mut last = 1;
            for seq in seqs {
                let accepted = guard.check(&request(seq, 0), 0);
                prop_assert_eq!(accepted.is_ok(), seq > last);
                if let Ok(skipped) = accepted {
                    prop_assert_eq!(skipped, seq - last - 1);
                    last = seq;
                }
            }
        }
    }
}
