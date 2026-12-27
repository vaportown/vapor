// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{Connection, Source};
use std::net::{Ipv4Addr, Ipv6Addr};

/// Check a declaration without resolving a key, launching a client, or changing a folder.
pub fn validate(c: &Connection) -> Result<(), String> {
    use Source::*;
    crate::connections::validate_fields(c)?;
    let google = matches!(c.source, Vertex | AgyAdc);
    for (flag, field, required) in [
        (
            "endpoint",
            &c.endpoint,
            matches!(c.source, CodexProvider | ClaudeGateway),
        ),
        ("provider", &c.provider, c.source == CodexProvider),
        ("project", &c.project, google || c.source == Foundry),
        ("location", &c.location, google || c.source == Bedrock),
        ("cloud-profile", &c.cloud_profile, c.source == Bedrock),
        (
            "credential-env",
            &c.credential_env,
            c.source != Bedrock && (!google || c.credential_env.is_some()),
        ),
    ] {
        if required && field.is_none() {
            return Err(format!("Add --{flag} for this source."));
        }
        if !required && field.is_some() {
            return Err(format!("Remove --{flag} for this source."));
        }
    }

    if c.credential_env
        .as_deref()
        .is_some_and(|name| super::SESSION_ENV.contains(&name) || name == "HOME")
    {
        return Err("Give --credential-env a dedicated variable for this connection.".into());
    }
    if c.endpoint.as_deref().is_some_and(|s| !endpoint_allowed(s)) {
        return Err("Use an HTTPS base URL without credentials, escapes, a query, or a fragment. Local HTTP needs a loopback address and port.".into());
    }
    if let Some(id) = &c.provider
        && (id.contains('.')
            || matches!(
                id.to_ascii_lowercase().as_str(),
                "openai"
                    | "ollama"
                    | "lmstudio"
                    | "gcp"
                    | "amazon-bedrock"
                    | "amazon-bedrock-runtime"
            ))
    {
        return Err(
            "Choose a custom Codex provider ID with letters, digits, underscores, or hyphens."
                .into(),
        );
    }
    if let Some(id) = &c.project
        && (!host_label(id) || google && id.bytes().any(|b| b.is_ascii_uppercase()))
    {
        return Err("Use a project ID or Foundry resource name with letters, digits, and hyphens. Google Cloud IDs use lowercase letters.".into());
    }
    if let Some(location) = c.location.as_deref() {
        if c.source == AgyAdc && !matches!(location, "global" | "us" | "eu") {
            return Err("Set --location to global, us, or eu for Antigravity ADC.".into());
        }
        if !host_label(location)
            || !location.as_bytes()[0].is_ascii_lowercase()
            || location.bytes().any(|b| b.is_ascii_uppercase())
            || location.contains("--")
        {
            return Err("Use a lowercase cloud location such as us-east-1 or us-east5.".into());
        }
    }
    Ok(())
}

fn host_label(s: &str) -> bool {
    (1..=63).contains(&s.len())
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Accept only literal base URLs common to the native clients. Reject alternate IPv4
/// spellings, userinfo, parameters, backslashes, and escapes before any client parses them.
pub(super) fn endpoint_allowed(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if url.len() > 2048
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-~".contains(&b))
        || path.starts_with('/')
        || path.contains("//")
        || path.split('/').any(|p| matches!(p, "." | ".."))
    {
        return false;
    }
    let port =
        |s: &str| s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u16>().is_ok_and(|p| p > 0);
    let (host, has_port) = match authority.rsplit_once(':') {
        Some((host, number)) if port(number) => (host, true),
        _ => (authority, false),
    };
    if scheme == "http" {
        return has_port && matches!(host, "localhost" | "127.0.0.1" | "[::1]");
    }
    if scheme != "https" || host.len() > 253 {
        return false;
    }
    if let Some(addr) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return addr.parse::<Ipv6Addr>().is_ok();
    }
    let last = host.rsplit('.').next().unwrap_or_default();
    if last.bytes().all(|b| b.is_ascii_digit())
        || last
            .strip_prefix("0x")
            .or_else(|| last.strip_prefix("0X"))
            .is_some_and(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return host.parse::<Ipv4Addr>().is_ok();
    }
    host.split('.').all(host_label)
}
