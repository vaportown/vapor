// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Ephemeral identity for the local account list. Credential files are only stat'ed.
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use vapor_proto::{AccountId, AccountRecord, ProviderKind};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ProfileStamp {
    length: u64,
    modified: SystemTime,
    #[cfg(unix)]
    file: (u64, u64),
}
impl ProfileStamp {
    pub(crate) fn read(path: &Path) -> Option<Self> {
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
    /// Captures a verified login directly from a native Codex usage reading for any local profile.
    pub fn capture_from_probe(
        row: &AccountRecord,
        email: String,
        plan: Option<String>,
        observed: u64,
    ) -> Option<Self> {
        if !Self::local_codex(row) {
            return None;
        }
        let email = email.trim().to_owned();
        if !email.contains('@') || email.len() > 254 || email.bytes().any(|b| !b.is_ascii_graphic())
        {
            return None;
        }
        let profile = Path::new(row.config_dir.as_deref()?);
        let stamp = ProfileStamp::read(profile)?;
        Self::capture(row, stamp, email, plan, observed)
    }

    /// Asks the profile's own Codex app-server who is signed in.
    pub fn observe(row: &AccountRecord, _home: &Path, bin: &str, now: u64) -> Option<Self> {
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
            && row.host_id.is_none()
            && row.pinned_host.is_none()
            && row.config_dir.is_some()
    }

    fn is_auto_slug_label(row: &AccountRecord) -> bool {
        row.id
            .0
            .strip_prefix("codex:")
            .is_some_and(|slug| slug == row.label && !slug.contains('@'))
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
        // Vapor-created slug profiles surface their verified email and plan.
        let mut slug_row = row.clone();
        slug_row.id = AccountId("codex:codex-5".into());
        slug_row.label = "codex-5".into();
        let slug_login = NativeCodexDisplay::capture_from_probe(
            &slug_row,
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
        std::fs::write(path.join("auth.json"), "{\"changed\":true}\n").unwrap();
        let mut switched = row.clone();
        login.present(&mut switched, 20);
        assert_eq!(switched, row);
        std::fs::remove_dir_all(path).unwrap();
    }
}
