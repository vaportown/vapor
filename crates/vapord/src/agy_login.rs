// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The native status line identifies the Google account behind this host's shared login.

use serde::{Deserialize, Serialize};
use std::{path::Path, process::Stdio};
use tokio::process::Command;
use vapor_proto::{AccountRecord, HostId, ProviderKind};

const MAX_AGE_SECS: u64 = 900;
// Leave time for a normal three-minute probe tick and for that native read to finish.
const REFRESH_AFTER_SECS: u64 = 11 * 60;
use vapor_proto::NATIVE_LOGIN as FACET;

#[derive(Deserialize, Serialize)]
pub(crate) struct NativeLogin {
    email: String,
    plan: Option<String>,
}

impl NativeLogin {
    pub(crate) fn email(&self) -> &str {
        &self.email
    }
}

/// A scan can invalidate an observation while the preceding native probe is finishing.
#[derive(Default)]
pub(crate) struct LoginCache {
    pub generation: u64,
    pub reading: Option<CachedLogin>,
}

impl LoginCache {
    pub fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.reading = None;
    }
}
pub(crate) struct CachedLogin {
    account_id: vapor_proto::AccountId,
    login: Option<NativeLogin>,
    pin: Option<HostId>,
    observed_at: u64,
    directory: Option<String>,
    host: Option<HostId>,
}

impl CachedLogin {
    pub fn new(row: &AccountRecord, login: Option<NativeLogin>) -> Self {
        Self {
            account_id: row.id.clone(),
            observed_at: crate::DaemonState::now_secs(),
            directory: row.config_dir.clone(),
            host: row.host_id.clone(),
            pin: row.pinned_host.clone(),
            login,
        }
    }

    fn recent_for(&self, row: &AccountRecord, seconds: u64) -> bool {
        row.provider == ProviderKind::Antigravity
            && row.id == self.account_id
            && row.config_dir == self.directory
            && row.host_id == self.host
            && row.pinned_host == self.pin
            && crate::DaemonState::now_secs().saturating_sub(self.observed_at) < seconds
    }

    pub fn fresh_for_probe(&self, row: &AccountRecord) -> bool {
        let retry_after = if self.login.is_some() {
            REFRESH_AFTER_SECS
        } else {
            60
        };
        self.recent_for(row, retry_after)
    }

    pub fn present(&self, row: &mut AccountRecord) {
        if let Some(login) = &self.login
            && self.recent_for(row, MAX_AGE_SECS)
        {
            if row.label == "Antigravity (local)" {
                row.label = format!("{} (local)", login.email);
            }
            row.facets.insert(
                FACET.into(),
                serde_json::json!({
                    "email": login.email, "plan": login.plan, "observed_at_secs": self.observed_at,
                }),
            );
        }
    }
}

pub(crate) fn native_index(rows: &[AccountRecord], host: &HostId) -> Option<usize> {
    let local: Vec<(usize, &AccountRecord)> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            row.provider == ProviderKind::Antigravity && crate::trail::local_enrollment(row, host)
        })
        .collect();
    if let Some((index, _)) = local.iter().find(|(_, row)| {
        vapor_proto::ExclusiveSlotMeta::from_record(row)
            .is_some_and(|meta| meta.state == vapor_proto::ExclusiveSlotState::Active)
    }) {
        return Some(*index);
    }
    let [(index, row)] = local.as_slice() else {
        return None;
    };
    vapor_providers::import::is_local_antigravity_id(&row.id.0).then_some(*index)
}

pub(crate) async fn observe(binary: &str, home: &Path) -> Option<NativeLogin> {
    // The helper owns and reaps its isolated PTY process, including on its internal deadline.
    let output = Command::new("python3")
        .args(["-I", "-c", include_str!("agy_login.py"), binary])
        .env("HOME", home)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    if output.status.code() == Some(3) {
        eprintln!("vapord: Antigravity status process exceeded its shutdown deadline");
    }
    if !output.status.success() || output.stdout.len() > 2048 {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::{AccountId, AccountReadiness, HostId};

    fn native() -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId("antigravity:local".into()),
            label: "Antigravity (local)".into(),
            provider: ProviderKind::Antigravity,
            host_id: None,
            pinned_host: Some(HostId("local".into())),
            config_dir: Some("/example/native".into()),
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: false,
        }
    }

    #[test]
    fn native_name_refines_only_the_matching_generic_enrollment() {
        let row = native();
        let observation = CachedLogin::new(
            &row,
            Some(NativeLogin {
                email: "builder@example.org".into(),
                plan: Some("Google AI Ultra".into()),
            }),
        );
        let mut shown = row.clone();
        observation.present(&mut shown);
        assert_eq!(shown.label, "builder@example.org (local)");
        assert_eq!(
            shown.facets["vapor-native-login"]["plan"],
            "Google AI Ultra"
        );
        shown.label = "Studio".into();
        observation.present(&mut shown);
        assert_eq!(shown.label, "Studio");
        let mut moved = row;
        moved.config_dir = Some("/another/native".into());
        observation.present(&mut moved);
        assert!(!moved.facets.contains_key("vapor-native-login"));
    }

    #[test]
    fn periodic_probe_refreshes_while_verified_login_is_still_visible() {
        let row = native();
        let mut reading = CachedLogin::new(
            &row,
            Some(NativeLogin {
                email: "builder@example.org".into(),
                plan: None,
            }),
        );
        assert!(reading.fresh_for_probe(&row));
        reading.observed_at -= 12 * 60;
        let mut shown = row.clone();
        reading.present(&mut shown);
        assert_eq!(
            shown.facets[FACET]["observed_at_secs"].as_u64(),
            Some(reading.observed_at)
        );
        assert!(
            !reading.fresh_for_probe(&row),
            "refresh before the hard display expiry"
        );

        reading.observed_at -= 3 * 60;
        let mut expired = row.clone();
        reading.present(&mut expired);
        assert!(!expired.facets.contains_key(FACET));

        let mut missing = CachedLogin::new(&row, None);
        assert!(missing.fresh_for_probe(&row));
        missing.observed_at -= 60;
        assert!(!missing.fresh_for_probe(&row));
        missing.present(&mut expired);
        assert!(!expired.facets.contains_key(FACET));
    }
}
