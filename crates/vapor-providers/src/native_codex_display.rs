// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Ephemeral identity for the local account list. Credential files are only stat'ed.
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use vapor_proto::{AccountId, AccountRecord, ProviderKind};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ProfileStamp {
    auth: FileStamp,
    config: Option<FileStamp>,
}

impl ProfileStamp {
    pub(crate) fn read(path: &Path) -> Option<Self> {
        let auth = FileStamp::read(path.join("auth.json").symlink_metadata().ok()?)?;
        // A login that shares the first one's settings has a link here.
        let config = match path.join("config.toml").metadata() {
            Ok(meta) => Some(FileStamp::read(meta)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            _ => return None,
        };
        Some(Self { auth, config })
    }
}

#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    length: u64,
    modified: SystemTime,
    #[cfg(unix)]
    file: (u64, u64),
}
impl FileStamp {
    fn read(meta: std::fs::Metadata) -> Option<Self> {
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
    label: String,
    subject: Option<String>,
    compared: bool,
}
impl NativeCodexDisplay {
    pub(crate) fn capture(
        row: &AccountRecord,
        stamp: ProfileStamp,
        login: &crate::codex_rpc::OnboardingLogin,
        observed: u64,
        compared: bool,
    ) -> Option<Self> {
        let email = vapor_proto::login_address(&login.email)?.to_owned();
        let profile = PathBuf::from(row.config_dir.as_deref()?);
        if !profile.is_absolute() || ProfileStamp::read(&profile).as_ref() != Some(&stamp) {
            return None;
        }
        Some(Self {
            id: row.id.clone(),
            profile,
            stamp,
            email,
            plan: login.plan.clone(),
            observed,
            label: row.label.clone(),
            subject: login.identity.clone(),
            compared,
        })
    }

    pub fn id(&self) -> &AccountId {
        &self.id
    }

    /// A quota probe can see a new tier before the next profile comparison.
    /// Keep the original expiry, profile stamp, and seat comparison.
    pub fn observe_plan(
        &mut self,
        row: &AccountRecord,
        email: &str,
        plan: Option<String>,
        at: u64,
    ) {
        if self.current(row, at, 900) && self.email.eq_ignore_ascii_case(email) {
            self.plan = plan;
        }
    }

    /// A single profile needs a new comparison when a peer appears. A missing
    /// identity after an attempted comparison should keep the usual cache lifetime.
    pub fn comparison_attempted(&self) -> bool {
        self.compared
    }

    /// False once the observation nears expiry or the sign-in file changes.
    pub fn fresh_for_probe(&self, row: &AccountRecord, now: u64) -> bool {
        self.current(row, now, 600)
    }

    fn current(&self, row: &AccountRecord, now: u64, lifetime: u64) -> bool {
        row.provider == ProviderKind::Codex
            && row.readiness != vapor_proto::AccountReadiness::SignedOut
            && row.id == self.id
            && row.label == self.label
            && row.config_dir.as_deref().map(Path::new) == Some(&self.profile)
            && now >= self.observed
            && now - self.observed < lifetime
            && ProfileStamp::read(&self.profile).as_ref() == Some(&self.stamp)
    }

    /// Display the effective login. Return an alias key only if onboarding
    /// established the payer and workspace across a quiet native comparison.
    pub fn present(&self, row: &mut AccountRecord, now: u64) -> Option<&str> {
        if !self.current(row, now, 900) {
            return None;
        }
        if row.host_id.is_none()
            && row.pinned_host.is_none()
            && matches!(row.label.as_str(), "Codex (default)" | "Codex (env)")
        {
            row.label = format!("{} (local)", self.email);
        }
        row.facets.insert(vapor_proto::NATIVE_LOGIN.into(), serde_json::json!({"email":self.email,"plan":self.plan,"observed_at_secs":self.observed}));
        self.subject.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::AccountReadiness;
    #[test]
    fn only_matching_unchanged_profiles_receive_recent_observations() {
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
            &crate::codex_rpc::OnboardingLogin {
                email: "example@example.test".into(),
                plan: Some("pro".into()),
                identity: None,
            },
            10,
            false,
        )
        .unwrap();
        assert!(!login.comparison_attempted());
        let mut displayed = row.clone();
        login.present(&mut displayed, 15);
        assert_eq!(displayed.label, "example@example.test (local)");
        assert_eq!(displayed.facets["vapor-native-login"]["plan"], "pro");
        let mut expired = row.clone();
        login.present(&mut expired, 910);
        assert_eq!(expired, row);
        let mut custom = row.clone();
        custom.label = "operator label".into();
        let expected = custom.clone();
        login.present(&mut custom, 15);
        assert_eq!(custom, expected);
        let mut signed_out = row.clone();
        signed_out.readiness = AccountReadiness::SignedOut;
        login.present(&mut signed_out, 15);
        assert!(signed_out.facets.is_empty());
        let config = path.join("config.toml");
        std::fs::write(&config, "cli_auth_credentials_store = \"keyring\"\n").unwrap();
        let mut configured = row.clone();
        login.present(&mut configured, 15);
        assert_eq!(configured, row);
        std::fs::remove_file(&config).unwrap();
        // The settings can be those of another login, which may have none yet.
        let first = path.join("first.toml");
        vapor_os::private_file::link(&first, &config).unwrap();
        let mut sharing = row.clone();
        login.present(&mut sharing, 15);
        assert_eq!(sharing, displayed);
        std::fs::write(&first, "model = \"gpt-6.3-astra\"\n").unwrap();
        let shared = ProfileStamp::read(&path);
        assert!(shared.is_some());
        std::fs::write(&first, "cli_auth_credentials_store = \"keyring\"\n").unwrap();
        assert!(ProfileStamp::read(&path) != shared);
        let mut changed = row.clone();
        login.present(&mut changed, 15);
        assert_eq!(changed, row);
        std::fs::remove_file(config).unwrap();
        std::fs::write(path.join("auth.json"), "{\"changed\":true}\n").unwrap();
        let mut switched = row.clone();
        login.present(&mut switched, 20);
        assert_eq!(switched, row);
        std::fs::remove_dir_all(path).unwrap();
    }
}
