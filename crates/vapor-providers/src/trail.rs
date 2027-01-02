// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Shared contract with the versioned Vapor Trail binary in the release archive.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    io,
    path::{Path, PathBuf},
};
use vapor_proto::ProviderKind;

/// The `trail` binary from the pinned vapor-trail release, staged beside `vapor` and `vapord`.
pub const EXECUTABLE: &str = "vapor-trail-0.6.27";

pub fn executable_path() -> io::Result<PathBuf> {
    let mut name = std::ffi::OsString::from(EXECUTABLE);
    name.push(std::env::consts::EXE_SUFFIX);
    let path = vapor_os::update::running_program()?.with_file_name(&name);
    if !path.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "missing {} beside the executable; install the complete Vapor release",
                name.to_string_lossy()
            ),
        ));
    }
    Ok(path)
}

/// Only pass known billing providers to Trail's receipt batch. An unknown
/// name would invalidate the other quotes in the batch. [missions.fuel]
pub fn accepts_usage(name: &str) -> bool {
    ProviderKind::ALL
        .into_iter()
        .any(|kind| provider(kind) == name)
}

pub fn provider(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Codex => "openai",
        ProviderKind::Claude => "anthropic",
        ProviderKind::Antigravity => "google",
        ProviderKind::Grok => "xai",
    }
}

/// Compatible with Trail's account_key(provider, native_account_id).
pub fn account_key(kind: ProviderKind, subject: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(provider(kind));
    hash.update(b":");
    hash.update(subject);
    format!("{:x}", hash.finalize())
}

pub fn valid_account_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

/// Supply a native session identifier for a new interactive Claude child. Custom
/// argument modes may replace or resume the session; leave those invocations alone.
pub fn new_claude_id(args: &[String]) -> Option<String> {
    if !(args.is_empty()
        || (args.len() == 2 && args[0] == "--model")
        || crate::mission_routing::metered_options(
            ProviderKind::Claude,
            args.iter().map(String::as_str),
        ))
    {
        return None;
    }
    Some(random_conversation_id())
}

/// A new random Claude conversation id (a version 4 UUID).
pub fn random_conversation_id() -> String {
    let value = (rand::random::<u128>() & !(0xf000_u128 << 64 | 0xc000_u128 << 48))
        | (0x4000_u128 << 64 | 0x8000_u128 << 48);
    let raw = format!("{value:032x}");
    format!(
        "{}-{}-{}-{}-{}",
        &raw[..8],
        &raw[8..12],
        &raw[12..16],
        &raw[16..20],
        &raw[20..]
    )
}

/// Bind to the directory originally opened by this child, including replacements at the same path.
#[cfg(unix)]
pub fn profile_key(path: &Path) -> Option<String> {
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
    let path = path.canonicalize().ok()?;
    let metadata = path.metadata().ok()?;
    if !metadata.is_dir() {
        return None;
    }
    let mut hash = Sha256::new();
    hash.update(metadata.dev().to_le_bytes());
    hash.update(metadata.ino().to_le_bytes());
    hash.update(path.as_os_str().as_bytes());
    Some(format!("{:x}", hash.finalize()))
}

#[cfg(not(unix))]
pub fn profile_key(_: &Path) -> Option<String> {
    None
}

pub fn codex_subject(reading: &crate::codex_rpc::CodexRateLimitsReading) -> Option<String> {
    if !reading.verified_chatgpt {
        return None;
    }
    let id = reading.account_id.as_deref()?;
    match reading
        .plan
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some(
            "plus" | "pro" | "prolite" | "promax" | "pro_lite" | "pro_max" | "pro_plus" | "free"
            | "go",
        ) => Some(id.to_owned()),
        _ => {
            let seat = reading.email.as_deref()?.trim().to_ascii_lowercase();
            if seat.is_empty() {
                return None;
            }
            serde_json::to_string(&(id, seat)).ok()
        }
    }
}

/// The plan attached to both the native reading and model discovery.
pub fn claude_plan(status: &Value) -> Option<&str> {
    let family = status.get("subscriptionType")?.as_str()?;
    match (family, status.get("planTier").and_then(Value::as_str)) {
        ("max", Some(tier @ ("max_5x" | "max_20x"))) => Some(tier),
        _ => Some(family),
    }
}

/// Returns the first-party organization/seat identity from the native CLI in this profile.
pub fn claude_subject(v: &Value, profile: &Path) -> Option<String> {
    if v.get("loggedIn")?.as_bool() != Some(true)
        || v.get("authMethod")?.as_str() != Some("claude.ai")
        || v.get("apiProvider")
            .and_then(Value::as_str)
            .is_some_and(|p| p != "firstParty")
    {
        return None;
    }
    if let Some(actual) = v.get("configDirectory").and_then(Value::as_str)
        && Path::new(actual).canonicalize().ok()? != profile.canonicalize().ok()?
    {
        return None;
    }
    let org = v.get("orgId")?.as_str()?.trim();
    let user = v
        .get("accountId")
        .and_then(Value::as_str)
        .or_else(|| v.get("email")?.as_str())?
        .trim();
    if user.is_empty() || org.is_empty() {
        return None;
    }
    serde_json::to_string(&(org, user.to_ascii_lowercase())).ok()
}

pub fn model_id(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 160
        && text.as_bytes()[0].is_ascii_alphanumeric()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._:-".contains(&b))
}

#[test]
fn a_personal_codex_seat_keeps_its_payer_across_pro_tiers() {
    let mut reading = crate::codex_rpc::parse_rate_limits_response(
        &serde_json::json!({"accountId":"test-seat","email":"seat@example.test"}),
        30,
    )
    .unwrap();
    reading.verified_chatgpt = true;
    for plan in ["pro", "prolite", "promax", "pro_max", "PRO_LITE"] {
        reading.plan = Some(plan.to_owned());
        assert_eq!(
            codex_subject(&reading).as_deref(),
            Some("test-seat"),
            "{plan}"
        );
    }
    reading.plan = Some("business".into());
    assert_ne!(codex_subject(&reading).as_deref(), Some("test-seat"));
    reading.verified_chatgpt = false;
    assert_eq!(codex_subject(&reading), None);
}

// [missions.fuel] Payers and price queries share the subscription registry.
#[test]
fn every_subscription_has_a_trail_provider() {
    for client in ProviderKind::ALL {
        assert!(accepts_usage(provider(client)), "{client:?}");
    }
    assert_eq!(provider(ProviderKind::Grok), "xai");
    assert!(!accepts_usage("grok"));
}

#[test]
fn bundled_trail_uses_one_release() {
    let version = EXECUTABLE.strip_prefix("vapor-trail-").unwrap();
    let parts: Vec<_> = version.split('.').collect();
    assert_eq!(parts.len(), 3);
    assert!(parts.iter().all(|v| v.parse::<u32>().is_ok()));
    let stage = include_str!("../../../scripts/stage-trail.sh");
    let versions: Vec<_> = stage
        .lines()
        .filter_map(|line| line.strip_prefix("version="))
        .collect();
    assert_eq!(versions, [version]);

    let mut assets = std::collections::BTreeSet::new();
    for pin in include_str!("../../../scripts/trail-release.sha256").lines() {
        let (digest, asset) = pin.split_once("  ").unwrap();
        assert_eq!(digest.len(), 64);
        assert!(
            digest
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        assert!(assets.insert(asset));
    }
    assert_eq!(
        assets,
        std::collections::BTreeSet::from([
            "trail-aarch64-apple-darwin",
            "trail-aarch64-unknown-linux-musl",
            "trail-x86_64-pc-windows-msvc.exe",
            "trail-x86_64-unknown-linux-gnu",
            "trail-x86_64-unknown-linux-musl",
        ])
    );
}
