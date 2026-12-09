//! Names the kernel keeps: mission ids, child names, references, and keys.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A mission's id: `root`, or `m_` and 26 lowercase Crockford base32 digits.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct MissionId(String);

/// The id of the daemon's root supervisor.
pub const ROOT: &str = "root";

const CROCKFORD: &str = "0123456789abcdefghjkmnpqrstvwxyz";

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
/// handed to root keep their old mission in the name (`<mission>/<name>`), which only
/// the kernel makes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ChildName(String);

impl ChildName {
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
}

impl fmt::Display for ChildName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What carries a logical child now: `session/<record id>` or `mission/<id>`. A
/// continuation replaces it in the same child row.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ChildRef(String);

impl ChildRef {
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

/// An effect's positional key: index `index` of committed step `step`, `c:n.i`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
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

/// A caller's key that makes an effect happen once across steps: 1 to 128 bytes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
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

/// A Decision's id. The kernel names a Decision by its asker's request id, which is
/// unique, so asking twice makes one Decision; the store adds the minted `dc_` id.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct DecisionId(String);

impl DecisionId {
    #[must_use]
    pub fn from_request(request: &str) -> Self {
        Self(request.to_owned())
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
    ChildRef,
    Once,
}

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Mission => "not a mission id",
            Self::ChildName => "not a child name",
            Self::ChildRef => "not a session or mission reference",
            Self::Once => "not a once key",
        })
    }
}

impl std::error::Error for IdError {}
