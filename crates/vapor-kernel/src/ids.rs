// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Names the kernel keeps: mission ids, child names, references, and keys.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A mission's id: `root`, or `m_` and 26 lowercase Crockford base32 digits.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct MissionId(String);

/// The id of the daemon's root supervisor.
pub const ROOT: &str = "root";

const CROCKFORD: &str = "0123456789abcdefghjkmnpqrstvwxyz";

/// 26 Crockford base32 digits of the SHA-256 of `text`: the kernel's derived ids.
pub(crate) fn digits26(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let alphabet = CROCKFORD.as_bytes();
    let mut out = String::with_capacity(26);
    let (mut bits, mut acc) = (0u32, 0u64);
    for byte in digest.iter() {
        acc = (acc << 8) | u64::from(*byte);
        bits += 8;
        while bits >= 5 && out.len() < 26 {
            bits -= 5;
            let idx = usize::try_from((acc >> bits) & 31).unwrap_or(0);
            out.push(char::from(*alphabet.get(idx).unwrap_or(&b'0')));
        }
    }
    out
}

macro_rules! string_id {
    ($ty:ident) => {
        impl TryFrom<String> for $ty {
            type Error = IdError;
            fn try_from(text: String) -> Result<Self, IdError> {
                Self::parse(&text)
            }
        }
        impl From<$ty> for String {
            fn from(id: $ty) -> String {
                id.0
            }
        }
    };
}

string_id!(MissionId);
string_id!(ChildRef);
string_id!(OnceKey);
string_id!(DecisionId);

impl MissionId {
    /// Parses `root` or a minted id; anything else is refused.
    pub fn parse(text: &str) -> Result<Self, IdError> {
        if text == ROOT {
            return Ok(Self(text.to_owned()));
        }
        let digits = text.strip_prefix("m_").ok_or(IdError::Mission)?;
        if digits.len() == 26 && digits.chars().all(|c| CROCKFORD.contains(c)) {
            Ok(Self(text.to_owned()))
        } else {
            Err(IdError::Mission)
        }
    }

    /// The root supervisor.
    #[must_use]
    pub fn root() -> Self {
        Self(ROOT.to_owned())
    }

    #[must_use]
    pub fn is_root(&self) -> bool {
        self.0 == ROOT
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The mission's address, `mission/<id>`.
    #[must_use]
    pub fn address(&self) -> String {
        format!("mission/{}", self.0)
    }
}

impl fmt::Display for MissionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A logical child's name within its mission: `[a-z0-9][a-z0-9-]{0,62}`. Children
/// handed to root are named by their mission and name, `<mission id>/<name>`, which
/// only the kernel makes; [`ChildName::fragment`] percent-encodes the `/` in a
/// `#child=` fragment.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ChildName(String);

impl TryFrom<String> for ChildName {
    type Error = IdError;
    fn try_from(text: String) -> Result<Self, IdError> {
        Self::parse(&text).or_else(|e| Self::parse_handed(&text).ok_or(e))
    }
}

impl From<ChildName> for String {
    fn from(name: ChildName) -> String {
        name.0
    }
}

impl ChildName {
    fn parse_handed(text: &str) -> Option<Self> {
        let (mission, name) = text.split_once('/')?;
        MissionId::parse(mission).ok()?;
        Self::parse(name).ok()?;
        Some(Self(text.to_owned()))
    }

    pub fn parse(text: &str) -> Result<Self, IdError> {
        let mut chars = text.chars();
        let first_ok = chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
        let rest_ok = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if first_ok && rest_ok && text.len() <= 63 {
            Ok(Self(text.to_owned()))
        } else {
            Err(IdError::ChildName)
        }
    }

    /// The name a child takes when it is handed to root.
    #[must_use]
    pub fn handed(from: &MissionId, name: &ChildName) -> Self {
        Self(format!("{}/{}", from.as_str(), name.0))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The name as a fragment value: `/` (only in a handed name) is `%2F`.
    #[must_use]
    pub fn fragment(&self) -> String {
        self.0.replace('/', "%2F")
    }
}

impl fmt::Display for ChildName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What carries a logical child now: `session/<record id>` or `mission/<id>`. A
/// continuation replaces it in the same child row.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ChildRef(String);

impl ChildRef {
    /// The session id a start mints when it is planned, `session/s_<26 digits>`,
    /// derived from the start's address: a child row names its child from the moment
    /// the start is planned, and the executor creates the session under this id.
    #[must_use]
    pub fn minted_session(mission: &MissionId, key: EffectKey) -> Self {
        Self(format!("session/s_{}", digits26(&key.address(mission))))
    }

    pub fn parse(text: &str) -> Result<Self, IdError> {
        let ok = match text.split_once('/') {
            Some(("session", id)) => !id.is_empty() && id.len() <= 128 && !id.contains('/'),
            Some(("mission", id)) => MissionId::parse(id).is_ok(),
            _ => false,
        };
        if ok {
            Ok(Self(text.to_owned()))
        } else {
            Err(IdError::ChildRef)
        }
    }

    #[must_use]
    pub fn of_mission(id: &MissionId) -> Self {
        Self(id.address())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The mission this reference names, when it names one.
    #[must_use]
    pub fn mission(&self) -> Option<MissionId> {
        self.0
            .strip_prefix("mission/")
            .and_then(|id| MissionId::parse(id).ok())
    }
}

impl fmt::Display for ChildRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An effect's positional key: index `index` of committed step `step`, `c:n.i`. It
/// serialises as that text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct EffectKey {
    /// The number of the mission's current claim by a host; 1 until a mission can
    /// move between hosts. Two hosts that run the same step under different claims
    /// give different keys.
    pub claim: u64,
    pub step: u64,
    pub index: u32,
}

impl EffectKey {
    /// The full address, `mission/<id>#fx=c:n.i`, which outside paths take as their
    /// key. `:` is allowed in a fragment value (RFC 3986 `pchar`), so the address
    /// needs no escaping.
    #[must_use]
    pub fn address(&self, mission: &MissionId) -> String {
        format!("{}#fx={self}", mission.address())
    }
}

impl fmt::Display for EffectKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}.{}", self.claim, self.step, self.index)
    }
}

impl FromStr for EffectKey {
    type Err = IdError;
    fn from_str(text: &str) -> Result<Self, IdError> {
        let parse = || {
            let (claim, rest) = text.split_once(':')?;
            let (step, index) = rest.split_once('.')?;
            Some(Self {
                claim: claim.parse().ok()?,
                step: step.parse().ok()?,
                index: index.parse().ok()?,
            })
        };
        parse()
            .filter(|k| k.to_string() == text)
            .ok_or(IdError::Key)
    }
}

impl TryFrom<String> for EffectKey {
    type Error = IdError;
    fn try_from(text: String) -> Result<Self, IdError> {
        text.parse()
    }
}

impl From<EffectKey> for String {
    fn from(key: EffectKey) -> String {
        key.to_string()
    }
}

/// A caller's key that makes an effect happen once across steps: 1 to 128 bytes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct OnceKey(String);

impl OnceKey {
    pub fn parse(text: &str) -> Result<Self, IdError> {
        if (1..=128).contains(&text.len()) && !text.chars().any(char::is_control) {
            Ok(Self(text.to_owned()))
        } else {
            Err(IdError::Once)
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A Decision's own id, `dc_<26 digits>`. A Decision is asked under a request id;
/// the request id and a re-open count name one record, and a request id resolves to
/// its newest record, so a Decision can be re-opened elsewhere (when its session
/// moves) under the same request.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DecisionId(String);

impl DecisionId {
    /// The id of record `reopen` of `request`.
    #[must_use]
    pub fn mint(request: &str, reopen: u32) -> Self {
        Self(format!("dc_{}", digits26(&format!("{request}\n{reopen}"))))
    }

    pub fn parse(text: &str) -> Result<Self, IdError> {
        let digits = text.strip_prefix("dc_").ok_or(IdError::Decision)?;
        if digits.len() == 26 && digits.chars().all(|c| CROCKFORD.contains(c)) {
            Ok(Self(text.to_owned()))
        } else {
            Err(IdError::Decision)
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DecisionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A name that does not parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdError {
    Mission,
    ChildName,
    Once,
    ChildRef,
    Decision,
    Key,
}

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Mission => "not a mission id",
            Self::ChildName => "not a child name",
            Self::ChildRef => "not a session or mission reference",
            Self::Once => "not a once key",
            Self::Key => "not an effect key",
            Self::Decision => "not a decision id",
        })
    }
}

impl std::error::Error for IdError {}
