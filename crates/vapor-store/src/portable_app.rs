// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Verify a portable app release without opening private records or granting access.

use ring::signature::{ED25519, UnparsedPublicKey};
use serde::Serialize;
use sha2::{Digest, Sha256};
use vapor_proto::portable_app::{AppDefinition, AppRelease, MAX_APP_BYTES};

/// The publisher signed the enclosed definition and reuse terms.
/// The caller decides whether this publisher and source are acceptable.
#[derive(Debug)]
pub struct VerifiedApp(AppRelease);

impl VerifiedApp {
    #[must_use]
    pub fn release(&self) -> &AppRelease {
        &self.0
    }
}

pub(super) fn label(text: &str, limit: usize) -> bool {
    !text.is_empty()
        && text.chars().count() <= limit
        && text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}') == text
        && !text.chars().any(|c| {
            c.is_control()
                || matches!(
                    c,
                    '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                )
        })
}

pub(super) fn supported(app: &AppDefinition) -> bool {
    app.format == "vapor-app-v1"
        && app.id.len() <= 64
        && app
            .id
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_lowercase)
        && app
            .id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && (1..=i32::MAX as u32).contains(&app.version)
        && label(&app.name, 80)
        && label(&app.item_label, 40)
        && app.query == "items.list"
        && app.fields.len() <= 5
        && app
            .fields
            .iter()
            .enumerate()
            .all(|(i, field)| !app.fields[..i].contains(field))
}

pub(super) fn lowercase_hex(text: &str, bytes: usize) -> Result<Vec<u8>, &'static str> {
    let digit = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let pairs = text.as_bytes().chunks(2);
    let read = pairs.map(|pair| Some(digit(pair[0])? << 4 | digit(*pair.get(1)?)?));
    read.collect::<Option<Vec<_>>>()
        .filter(|read| read.len() == bytes)
        .ok_or("Invalid app key or signature encoding.")
}

pub(super) fn signing_input(release: &AppRelease) -> Result<Vec<u8>, &'static str> {
    // A struct preserves the signed key order independently of JSON map ordering.
    #[derive(Serialize)]
    struct Body<'a> {
        format: &'a str,
        publisher: &'a str,
        definition: &'a AppDefinition,
        reusable: bool,
    }
    serde_json::to_vec(&Body {
        format: &release.format,
        publisher: &release.publisher,
        definition: &release.definition,
        reusable: release.reusable,
    })
    .map_err(|_| "Cannot encode the signed app definition.")
}

/// Check one compact UTF-8 release, including the exact bytes the publisher signed.
pub fn verify_release(bytes: &[u8]) -> Result<VerifiedApp, &'static str> {
    if bytes.len() > MAX_APP_BYTES {
        return Err("App release exceeds the file size limit.");
    }
    let release: AppRelease = serde_json::from_slice(bytes).map_err(|_| "Invalid app release.")?;
    if release.format != "vapor-app-release-v1" || !supported(&release.definition) {
        return Err("Unsupported app release or definition.");
    }
    if serde_json::to_vec(&release).map_err(|_| "Cannot encode the app release.")? != bytes {
        return Err("App release requires canonical JSON.");
    }
    let key = lowercase_hex(&release.publisher, 32)?;
    let signature = lowercase_hex(&release.signature, 64)?;
    let body = signing_input(&release)?;
    if release.digest != format!("{:x}", Sha256::digest(&body)) {
        return Err("App release digest mismatch.");
    }
    UnparsedPublicKey::new(&ED25519, key)
        .verify(&body, &signature)
        .map_err(|_| "Invalid app release signature.")?;
    Ok(VerifiedApp(release))
}

#[cfg(test)]
mod tests;
