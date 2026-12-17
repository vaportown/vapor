// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Finished local objects admitted explicitly by a Vapor client.

use std::fmt;
use std::io;

use ring::hmac;
use serde::{Deserialize, Serialize};

mod binding;
pub mod library;
pub mod manifest;
mod objects;
pub use objects::{Audit, Facts, Staged, backup};
pub mod preview;
pub mod screening;
#[cfg(feature = "sealed-files")]
pub mod sealed;

pub use vapor_os::import_file::{ImportFile, open_for_import};

pub const DEFAULT_MAX_BYTES: u64 = 1 << 30;
const CROCKFORD: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Way {
    Made,
    Pasted,
    Fetched,
    Imported,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Placement {
    All,
    OnOpen,
    OriginOnly,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FileKind {
    Image,
    Pdf,
    Page,
    Markdown,
    Audio,
    Transcript,
    Segments,
    Value,
    Rowpack,
    TrailExport,
    Export,
    Other,
}

impl FileKind {
    pub fn placement(self) -> Placement {
        match self {
            Self::Markdown | Self::Value | Self::Transcript | Self::Image => Placement::All,
            Self::Audio | Self::Export => Placement::OriginOnly,
            Self::Page
            | Self::Pdf
            | Self::Segments
            | Self::Rowpack
            | Self::TrailExport
            | Self::Other => Placement::OnOpen,
        }
    }
}

/// The first 130 bits of the account-keyed, domain-separated whole-file digest.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct FileId(String);

impl FileId {
    pub fn from_digest(name_key: &[u8; 32], sha256: &[u8; 32]) -> Self {
        Self(address("f_", b"vapor-file-v1", name_key, sha256, 26))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl AsRef<str> for FileId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}
impl fmt::Display for FileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
impl TryFrom<String> for FileId {
    type Error = io::Error;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        if s.strip_prefix("f_")
            .is_some_and(|id| id.len() == 26 && id.bytes().all(|b| CROCKFORD.contains(&b)))
        {
            Ok(Self(s))
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid Vapor file id",
            ))
        }
    }
}
impl From<FileId> for String {
    fn from(id: FileId) -> Self {
        id.0
    }
}

/// Only the display basename can enter a file record. Byte limits include the extension.
pub fn check_name(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name == "."
        || name.len() > 255
        || name.contains("..")
        || name.contains(['/', '\\'])
        || name.chars().any(char::is_control)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a file basename of up to 255 bytes",
        ));
    }
    Ok(())
}

fn address(
    prefix: &str,
    domain: &[u8],
    name_key: &[u8; 32],
    digest: &[u8; 32],
    digits: usize,
) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, name_key);
    let mut ctx = hmac::Context::with_key(&key);
    ctx.update(domain);
    ctx.update(digest);
    let tag = ctx.sign();
    let mut out = String::from(prefix);
    for digit in 0..digits {
        let bit = digit * 5;
        let pair = u16::from_be_bytes([tag.as_ref()[bit / 8], tag.as_ref()[bit / 8 + 1]]);
        out.push(CROCKFORD[((pair >> (11 - bit % 8)) & 31) as usize] as char);
    }
    out
}
