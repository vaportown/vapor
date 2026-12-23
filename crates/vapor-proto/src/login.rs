// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Display details the local host verified with a provider.

use crate::{AccountReadiness, AccountRecord};

pub const NATIVE_LOGIN: &str = "vapor-native-login";

/// Restrict login names to a single address that fits on one line of terminal output.
pub fn login_address(raw: &str) -> Option<&str> {
    let address = raw.trim();
    let (name, domain) = address.split_once('@')?;
    (!name.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && address.len() <= 254
        && address.bytes().all(|b| b.is_ascii_graphic()))
    .then_some(address)
}

/// Provider plan codes can be absent and must never contain terminal commands.
pub fn login_plan_code(raw: &str) -> Option<&str> {
    let code = raw.trim();
    (!code.is_empty()
        && code.len() < 80
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" -_.()".contains(&b)))
    .then_some(code)
}

impl AccountRecord {
    /// The verified email is an aid to recognition. Commands address the harness by ID.
    pub fn login_email(&self) -> Option<&str> {
        if self.readiness == AccountReadiness::SignedOut {
            return None;
        }
        self.last_email()
    }

    /// The address of the last sign-in, also while the login is signed out.
    pub fn last_email(&self) -> Option<&str> {
        login_address(self.facets.get(NATIVE_LOGIN)?.get("email")?.as_str()?)
    }

    pub fn display_name(&self) -> &str {
        self.login_email().unwrap_or(&self.label)
    }

    pub fn login_plan(&self) -> Option<&str> {
        self.login_email()?;
        let code = login_plan_code(self.facets.get(NATIVE_LOGIN)?.get("plan")?.as_str()?)?;
        Some(match code.to_ascii_lowercase().as_str() {
            "free" => "Free",
            "go" => "Go",
            "plus" => "Plus",
            "pro" => "Pro",
            "prolite" | "pro_lite" => "Pro Lite",
            "promax" | "pro_max" => "Pro Max",
            "pro_plus" => "Pro Plus",
            "max" => "Max",
            "max_5x" => "Max 5x",
            "max_20x" => "Max 20x",
            "team" => "Team",
            "business" => "Business",
            "enterprise" => "Enterprise",
            "edu" => "Edu",
            _ => code,
        })
    }

    /// Other local enrollments with the same provider-confirmed subscription identity.
    pub fn same_login_as(&self) -> impl Iterator<Item = &str> {
        self.login_email()
            .and_then(|_| {
                self.facets
                    .get(NATIVE_LOGIN)?
                    .get("same_login_as")?
                    .as_array()
            })
            .into_iter()
            .flatten()
            .filter_map(|id| id.as_str())
            .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_graphic()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_or_a_terminal_escape_is_not_a_login() {
        for bad in [
            "",
            "@invalid",
            "work@",
            "a@b@c",
            "a b@c",
            "a\n@b",
            "a@b\x1b[2J",
        ] {
            assert_eq!(login_address(bad), None);
        }
        assert_eq!(login_address(" User@work.test "), Some("User@work.test"));
    }
}
