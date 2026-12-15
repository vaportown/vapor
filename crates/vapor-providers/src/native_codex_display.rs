// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Ephemeral identity for the local account list. Credential files are only stat'ed.
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use vapor_proto::{AccountId, AccountRecord, ProviderKind};

#[derive(Clone, PartialEq, Eq)]
pub struct ProfileStamp {
    length: u64,
    modified: SystemTime,
    #[cfg(unix)]
    file: (u64, u64),
}
impl ProfileStamp {
    pub fn read(path: &Path) -> Option<Self> {
        let meta = path.join("auth.json").symlink_metadata().ok()?;
        if !meta.is_file() {
            return None;
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            length: meta.len(),
            modified: meta.modified().ok()?,
            #[cfg(unix)]
            file: (meta.dev(), meta.ino()),
        })
    }
}

pub struct NativeCodexDisplay {
    profile: PathBuf,
    observed: u64,
    id: AccountId,
    plan: Option<String>,
    email: String,
    stamp: ProfileStamp,
}
impl NativeCodexDisplay {
    pub(crate) fn capture(
        row: &AccountRecord,
        stamp: ProfileStamp,
        email: String,
        plan: Option<String>,
        observed: u64,
    ) -> Option<Self> {
        let profile = PathBuf::from(row.config_dir.as_deref()?);
        if ProfileStamp::read(&profile) != Some(stamp.clone()) {
            return None;
        }
        Some(Self {
            id: row.id.clone(),
            profile,
            stamp,
            email,
            plan,
            observed,
        })
    }
    fn valid_email(raw: &str) -> Option<String> {
        let email = raw.trim();
        let (local, domain) = email.split_once('@')?;
        if local.is_empty()
            || domain.is_empty()
            || domain.contains('@')
            || email.len() > 254
            || email.bytes().any(|b| !b.is_ascii_graphic())
        {
            return None;
        }
        Some(email.to_owned())
    }

    fn valid_plan(raw: Option<String>) -> Option<String> {
        raw.map(|s| s.trim().to_owned()).filter(|s| {
            !s.is_empty()
                && s.len() <= 60
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_. ".contains(&b))
        })
    }

    /// Captures a verified login directly from a native Codex usage reading for any local profile,
    /// verifying that `auth.json` has not changed since `pre_stamp` was taken before the probe.
    pub fn capture_from_probe(
        row: &AccountRecord,
        pre_stamp: ProfileStamp,
        email: String,
        plan: Option<String>,
        observed: u64,
    ) -> Option<Self> {
        if !Self::local_codex(row) {
            return None;
        }
        let email = Self::valid_email(&email)?;
        let plan = Self::valid_plan(plan);
        Self::capture(row, pre_stamp, email, plan, observed)
    }

    /// Asks the profile's own Codex app-server who is signed in.
    pub fn observe(row: &AccountRecord, bin: &str, now: u64) -> Option<Self> {
        let profile = Path::new(row.config_dir.as_deref()?);
        if !Self::local_codex(row) {
            return None;
        }
        let stamp = ProfileStamp::read(profile)?;
        let timeout = std::time::Duration::from_secs(5);
        let login = crate::codex_rpc::onboarding_login(bin, profile, false, timeout)?;
        Self::capture(row, stamp, login.email, login.plan, now)
    }

    pub fn id(&self) -> &AccountId {
        &self.id
    }

    /// False once the observation nears expiry or the sign-in file changes.
    pub fn fresh_for_probe(&self, row: &AccountRecord, now: u64) -> bool {
        row.id == self.id
            && row.config_dir.as_deref().map(Path::new) == Some(&self.profile)
            && now >= self.observed
            && now - self.observed < 600
            && ProfileStamp::read(&self.profile).as_ref() == Some(&self.stamp)
    }

    fn local_codex(row: &AccountRecord) -> bool {
        row.provider == ProviderKind::Codex
            && !row.id.0.starts_with("codex:managed:")
            && row.host_id.is_none()
            && row.pinned_host.is_none()
            && row.config_dir.is_some()
    }

    fn is_auto_slug_label(row: &AccountRecord) -> bool {
        let Some(slug) = row.id.0.strip_prefix("codex:") else {
            return false;
        };
        if slug != row.label {
            return false;
        }
        slug.strip_prefix("codex-").is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .split('-')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        })
    }

    pub fn present(&self, row: &mut AccountRecord, now: u64) {
        if !Self::local_codex(row)
            || row.id != self.id
            || row.config_dir.as_deref().map(Path::new) != Some(&self.profile)
            || now < self.observed
            || now - self.observed >= 900
            || ProfileStamp::read(&self.profile).as_ref() != Some(&self.stamp)
        {
            return;
        }
        if matches!(row.label.as_str(), "Codex (default)" | "Codex (env)") {
            row.label = format!("{} (local)", self.email);
        } else if Self::is_auto_slug_label(row) {
            row.label = self.email.clone();
        }
        row.facets.insert("vapor-native-login".into(), serde_json::json!({"email":self.email,"plan":self.plan,"observed_at_secs":self.observed}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::AccountReadiness;
    #[test]
    fn only_local_matching_unchanged_generic_enrollments_receive_recent_observations() {
        let path =
            std::env::temp_dir().join(format!("vapor-local-login-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("auth.json"), "{}\n").unwrap();
        let row = AccountRecord {
            facets: Default::default(),
            id: AccountId("codex:default".into()),
            provider: ProviderKind::Codex,
            label: "Codex (default)".into(),
            host_id: None,
            pinned_host: None,
            config_dir: Some(path.to_string_lossy().into_owned()),
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };
        let login = NativeCodexDisplay::capture(
            &row,
            ProfileStamp::read(&path).unwrap(),
            "example@example.test".into(),
            Some("pro".into()),
            10,
        )
        .unwrap();
        let mut displayed = row.clone();
        login.present(&mut displayed, 15);
        assert_eq!(displayed.label, "example@example.test (local)");
        assert_eq!(displayed.facets["vapor-native-login"]["plan"], "pro");
        let mut expired = row.clone();
        login.present(&mut expired, 910);
        assert_eq!(expired, row);
        // Custom operator labels stay intact while still exposing verified login metadata.
        let mut custom = row.clone();
        custom.label = "operator label".into();
        login.present(&mut custom, 15);
        assert_eq!(custom.label, "operator label");
        assert_eq!(
            custom.facets["vapor-native-login"]["email"],
            "example@example.test"
        );
        assert_eq!(custom.facets["vapor-native-login"]["plan"], "pro");
        // Vapor-created numbered slug profiles surface their verified email and plan.
        let mut slug_row = row.clone();
        slug_row.id = AccountId("codex:codex-5".into());
        slug_row.label = "codex-5".into();
        let slug_login = NativeCodexDisplay::capture_from_probe(
            &slug_row,
            ProfileStamp::read(&path).unwrap(),
            "builder@example.test".into(),
            Some("promax".into()),
            10,
        )
        .unwrap();
        slug_login.present(&mut slug_row, 15);
        assert_eq!(slug_row.label, "builder@example.test");
        assert_eq!(
            slug_row.facets["vapor-native-login"]["email"],
            "builder@example.test"
        );
        assert_eq!(slug_row.facets["vapor-native-login"]["plan"], "promax");

        // Operator-named single-word slugs keep their chosen label while exposing verified login metadata.
        let mut named_row = row.clone();
        named_row.id = AccountId("codex:work".into());
        named_row.label = "work".into();
        let named_login = NativeCodexDisplay::capture_from_probe(
            &named_row,
            ProfileStamp::read(&path).unwrap(),
            "builder@example.test".into(),
            Some("team".into()),
            10,
        )
        .unwrap();
        named_login.present(&mut named_row, 15);
        assert_eq!(named_row.label, "work");
        assert_eq!(
            named_row.facets["vapor-native-login"]["email"],
            "builder@example.test"
        );

        // Malformed emails, oversized/unsafe plans, managed seats, and stale pre-stamps are rejected.
        for bad_email in ["@", "a@", "@b", "a@b@c", "bad email@example.test"] {
            assert!(
                NativeCodexDisplay::capture_from_probe(
                    &slug_row,
                    ProfileStamp::read(&path).unwrap(),
                    bad_email.into(),
                    Some("pro".into()),
                    10,
                )
                .is_none(),
                "must reject malformed email {bad_email:?}"
            );
        }
        let unsafe_plan_login = NativeCodexDisplay::capture_from_probe(
            &slug_row,
            ProfileStamp::read(&path).unwrap(),
            "builder@example.test".into(),
            Some("pro\x1b[31m\n".into()),
            10,
        )
        .unwrap();
        let mut unsafe_plan_row = row.clone();
        unsafe_plan_row.id = AccountId("codex:codex-5".into());
        unsafe_plan_row.label = "codex-5".into();
        unsafe_plan_login.present(&mut unsafe_plan_row, 15);
        assert!(unsafe_plan_row.facets["vapor-native-login"]["plan"].is_null());

        let mut managed_row = row.clone();
        managed_row.id = AccountId("codex:managed:seat1".into());
        managed_row.label = "Codex work".into();
        assert!(
            NativeCodexDisplay::capture_from_probe(
                &managed_row,
                ProfileStamp::read(&path).unwrap(),
                "builder@example.test".into(),
                Some("pro".into()),
                10,
            )
            .is_none()
        );

        let pre_change_stamp = ProfileStamp::read(&path).unwrap();
        std::fs::write(path.join("auth.json"), "{\"changed\":true}\n").unwrap();
        assert!(
            NativeCodexDisplay::capture_from_probe(
                &slug_row,
                pre_change_stamp,
                "builder@example.test".into(),
                Some("pro".into()),
                15,
            )
            .is_none(),
            "changed auth.json between pre-stamp and capture must reject observation"
        );
        let mut switched = row.clone();
        login.present(&mut switched, 20);
        assert_eq!(switched, row);
        std::fs::remove_dir_all(path).unwrap();
    }
}
