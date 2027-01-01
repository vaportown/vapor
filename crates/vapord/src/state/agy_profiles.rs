// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A separate Antigravity sign-in never signs out the shared login. The service
//! verifies the folder itself before committing the login and the person's choice
//! of a default in one pool update. [usage.actions]

use super::*;
use vapor_proto::{
    AGY_DEFAULT, AGY_PROFILE, AgyProfile, AgySignIn, ExclusiveSlotMeta, ExclusiveSlotState,
};
use vapor_providers::{LOGIN_STATUS_TIMEOUT, agy_profile, antigravity, import};

const CHANGED: &str = "The Antigravity login changed. Check Usage and try again.";
const DUPLICATE: &str = "That address already has an Antigravity login. Choose its ID in Usage.";
const BUSY: &str = "A session is using this login. Sign in again when it finishes.";

fn refuse(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, why)
}

struct Verified {
    ask: AgySignIn,
    private: Option<(String, AgyProfile)>,
}

impl Verified {
    fn check(
        home: &Path,
        bin: &str,
        ask: AgySignIn,
        saved: Option<AccountRecord>,
    ) -> io::Result<Self> {
        if vapor_proto::login_address(&ask.email) != Some(ask.email.as_str())
            || ask.folder.is_none() && (!ask.prefer || saved.is_none())
        {
            return Err(refuse(CHANGED));
        }
        let matches = |email: &str| ask.email.eq_ignore_ascii_case(email);
        if let Some(name) = &ask.folder {
            let dir = agy_profile::resolve(home, name)?;
            let profile = agy_profile::identity(home, &dir, bin, LOGIN_STATUS_TIMEOUT)?;
            if !matches(&profile.email) {
                return Err(refuse(CHANGED));
            }
            let shared = import::antigravity_email_at(bin, home, LOGIN_STATUS_TIMEOUT)?;
            if shared.as_deref().is_some_and(matches) {
                return Err(refuse(DUPLICATE));
            }
            let path = dir.to_str().ok_or_else(|| refuse(CHANGED))?.to_owned();
            return Ok(Self {
                ask,
                private: Some((path, profile)),
            });
        }
        let row = saved.ok_or_else(|| refuse(CHANGED))?;
        if row.has_agy_profile() {
            agy_profile::verified_command_in(home, &row, bin, LOGIN_STATUS_TIMEOUT)?;
            let profile = row
                .agy_profile()
                .filter(|p| matches(&p.email))
                .ok_or_else(|| refuse(CHANGED))?;
            let path = row.config_dir.ok_or_else(|| refuse(CHANGED))?;
            Ok(Self {
                ask,
                private: Some((path, profile)),
            })
        } else {
            if !import::antigravity_email_at(bin, home, LOGIN_STATUS_TIMEOUT)?
                .as_deref()
                .is_some_and(matches)
            {
                return Err(refuse(CHANGED));
            }
            Ok(Self { ask, private: None })
        }
    }

    /// Reconcile with the current pool under the write lock. A named request
    /// must never enroll a different person or recreate a removed login.
    fn stage(
        &self,
        next: &mut PoolLedger,
        host: &HostId,
    ) -> io::Result<(AccountRecord, Vec<AccountRecord>)> {
        let local = |row: &AccountRecord| {
            row.provider == ProviderKind::Antigravity && crate::trail::local_enrollment(row, host)
        };
        let matches = |row: &AccountRecord| {
            ExclusiveSlotMeta::email_for(row)
                .is_some_and(|mail| mail.eq_ignore_ascii_case(&self.ask.email))
        };
        let named = if let Some(id) = &self.ask.id {
            Some(
                next.get_account(id)
                    .filter(|a| local(a))
                    .ok_or_else(|| refuse(CHANGED))?,
            )
        } else {
            None
        };
        let same: Vec<_> = next.accounts().filter(|a| local(a) && matches(a)).collect();
        if same.len() > 1 || named.zip(same.first()).is_some_and(|(a, b)| a.id != b.id) {
            return Err(refuse(DUPLICATE));
        }
        let previous = named.or_else(|| same.first().copied());
        let owner = antigravity::local_owner(next.accounts(), Some(host), &local_hostname());
        let mut row = match previous {
            Some(row) => row.clone(),
            None => {
                let base = import::default_harness_id(ProviderKind::Antigravity, &self.ask.email)
                    .ok_or_else(|| refuse(CHANGED))?;
                let used = next.accounts().map(|a| a.id.clone()).collect();
                AccountRecord {
                    id: import::next_unique_account_id(base, &used),
                    label: self.ask.email.clone(),
                    provider: ProviderKind::Antigravity,
                    facets: Default::default(),
                    host_id: None,
                    pinned_host: None,
                    config_dir: None,
                    readiness: AccountReadiness::Ready,
                    usage: None,
                    active_sessions: 0,
                    active_frontier_sessions: 0,
                    supports_images: false,
                }
            }
        };
        if let Some((path, profile)) = &self.private {
            let enrolled = row.has_agy_profile();
            if previous.is_some() && !matches(&row) {
                return Err(refuse(CHANGED));
            }
            if self.ask.folder.is_none() && !enrolled {
                return Err(refuse(CHANGED));
            }
            if enrolled {
                if row.config_dir.as_ref() != Some(path) || row.agy_profile().is_none() {
                    return Err(refuse(CHANGED));
                }
            } else if previous.is_some()
                && !ExclusiveSlotMeta::from_record(&row)
                    .is_some_and(|slot| slot.state == ExclusiveSlotState::Parked)
            {
                return Err(refuse(
                    "Choose a standby login, or add a different Antigravity account.",
                ));
            }
            if next
                .accounts()
                .any(|other| other.id != row.id && other.config_dir.as_ref() == Some(path))
            {
                return Err(refuse(DUPLICATE));
            }
            if !enrolled
                && (row.active_sessions != 0
                    || next.leases().any(|lease| lease.account_id == row.id))
            {
                return Err(refuse(BUSY));
            }
            if !enrolled {
                row.usage = None;
                row.facets.remove(vapor_proto::NATIVE_LOGIN);
            }
            row.host_id = Some(host.clone());
            row.pinned_host = Some(host.clone());
            row.config_dir = Some(path.clone());
            row.facets
                .insert(AGY_PROFILE.into(), serde_json::to_value(profile)?);
            // Older releases may only see a parked login. Give them no address
            // or browser identity to use for a shared sign-in.
            ExclusiveSlotMeta {
                state: ExclusiveSlotState::Parked,
                email: None,
                browser_profile: None,
                last_active_at_secs: None,
                last_switch_error: None,
            }
            .apply_to_record(&mut row);
            if self.ask.folder.is_some() && row.readiness == AccountReadiness::SignedOut {
                row.readiness = AccountReadiness::Ready;
            }
        } else if owner.is_none_or(|a| a.id != row.id)
            || ExclusiveSlotMeta::email_for(&row).is_some() && !matches(&row)
        {
            return Err(refuse(CHANGED));
        }
        let mut changed = Vec::new();
        if self.ask.prefer {
            if self.ask.folder.is_none() && row.readiness != AccountReadiness::Ready {
                return Err(refuse("Choose a ready Antigravity login."));
            }
            for other in next
                .accounts()
                .filter(|a| local(a) && a.id != row.id && a.agy_default())
            {
                let mut old = other.clone();
                old.facets.remove(AGY_DEFAULT);
                changed.push(old);
            }
            row.facets.insert(AGY_DEFAULT.into(), true.into());
        }
        for old in &changed {
            next.upsert_account(old.clone());
        }
        next.upsert_account(row.clone());
        Ok((row, changed))
    }
}

impl DaemonState {
    pub(crate) async fn sign_in_agy(&self, ask: AgySignIn) -> io::Result<AccountRecord> {
        self.subscription_access()?;
        let home = self.clients_home().ok_or_else(|| refuse(CHANGED))?;
        let bin = crate::probe::resolve_agy_bin();
        let saved = match &ask.id {
            Some(id) => Some(
                self.account(id)
                    .await
                    .filter(|a| {
                        a.provider == ProviderKind::Antigravity
                            && crate::trail::local_enrollment(a, self.host_id())
                    })
                    .ok_or_else(|| refuse(CHANGED))?,
            ),
            None => None,
        };
        let verified = crate::blocking::run(move || Verified::check(&home, &bin, ask, saved))
            .await
            .map_err(io::Error::other)?
            // No write has started. A direct refusal lets the caller discard
            // its new folder. A timeout during the commit stays unconfirmed.
            .map_err(|e| match e.kind() {
                io::ErrorKind::TimedOut => io::Error::new(io::ErrorKind::WouldBlock, e),
                _ => e,
            })?;
        self.commit_agy(verified).await
    }

    async fn commit_agy(&self, verified: Verified) -> io::Result<AccountRecord> {
        let (writer, mut live) = self.lock_native_login(true).await;
        self.subscription_access()?;
        if self.switching_antigravity() {
            return Err(refuse(CHANGED));
        }
        let mut next = live.clone();
        let (mut row, changed) = verified.stage(&mut next, self.host_id())?;
        if let Some(writer) = writer {
            self.save_native_login(writer, live, next).await?;
        } else {
            *live = next;
            drop(live);
        }
        for mut old in changed {
            only_shown(&mut old);
            self.emit_event(PoolEvent::AccountUpdated(old));
        }
        only_shown(&mut row);
        self.emit_event(PoolEvent::AccountUpdated(row.clone()));
        self.mission_accounts_changed();
        Ok(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::{ModelTier, SessionId};

    fn login(name: &str, slot: ExclusiveSlotState) -> AccountRecord {
        let mut row = AccountRecord {
            facets: Default::default(),
            id: AccountId(format!("agy:{name}")),
            provider: ProviderKind::Antigravity,
            label: name.into(),
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: false,
        };
        ExclusiveSlotMeta {
            state: slot,
            email: Some(format!("{name}@example.org")),
            browser_profile: None,
            last_active_at_secs: None,
            last_switch_error: None,
        }
        .apply_to_record(&mut row);
        row
    }

    fn private(path: &Path) -> Verified {
        let email = "work@example.org".to_owned();
        Verified {
            ask: AgySignIn {
                id: Some(AccountId("agy:work".into())),
                email: email.clone(),
                folder: Some(agy_profile::folder(path).unwrap().into()),
                prefer: true,
            },
            private: Some((
                path.to_str().unwrap().to_owned(),
                AgyProfile {
                    email,
                    version: agy_profile::VERSION.into(),
                },
            )),
        }
    }

    fn request(id: &str) -> AcquireLeaseRequest {
        AcquireLeaseRequest {
            session_id: SessionId(id.into()),
            host_id: HostId("local".into()),
            provider: ProviderKind::Antigravity,
            tier: ModelTier::Standard,
            allow_model_fallback: false,
            allow_cross_provider: false,
            exclude_accounts: Vec::new(),
            has_queued_images: false,
            ttl_secs: 600,
        }
    }

    // [usage.actions] The caller's address and folder are hints, never proof.
    #[tokio::test]
    #[ignore = "starts the Antigravity stand-in"]
    async fn private_agy_verifies_both_clients_before_accepting_a_default() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().canonicalize().unwrap();
        let path = agy_profile::create(&home).unwrap();
        let script = home.join("agy");
        vapor_test_support::write_ready_script(
            &script,
            r#"#!/bin/sh
set -eu
root=${0%/*}
case "$HOME" in
  "$root") test "$*" = "login --status"
           test ! -f "$root/slow" || sleep 6
           echo "Signed in as personal@example.org" ;;
  "$root"/.config/vapor/profiles/agy/*)
    test "$AGY_CLI_FORCE_FILE_TOKEN_STORAGE" = 1
    case "$*" in
      --version) echo 1.6.7 ;;
      "--no-server login --status") echo "Signed in as $(cat "$root/who")" ;;
      *) exit 2 ;;
    esac ;;
  *) exit 2 ;;
esac
"#,
            0o755,
        );
        let bin = script.to_str().unwrap();
        let state = DaemonState::new(Default::default(), None, None);
        let active = login("personal", ExclusiveSlotState::Active);
        let standby = login("work", ExclusiveSlotState::Parked);
        {
            let mut pool = state.ledger().write().await;
            pool.upsert_account(active.clone());
            pool.upsert_account(standby.clone());
        }
        let mut ask = private(&path).ask;
        ask.id = None;
        let who = home.join("who");
        std::fs::write(&who, "personal@example.org").unwrap();
        assert!(Verified::check(&home, bin, ask.clone(), None).is_err());
        let mut duplicate = ask.clone();
        duplicate.email = "personal@example.org".into();
        assert!(Verified::check(&home, bin, duplicate, None).is_err());
        std::fs::write(&who, "work@example.org").unwrap();
        // The shared client also needs time to answer before we can rule out a duplicate.
        std::fs::write(home.join("slow"), "").unwrap();
        let verified = Verified::check(&home, bin, ask.clone(), None).unwrap();
        let saved = state.commit_agy(verified).await.unwrap();
        assert_eq!(saved.id, standby.id);
        assert!(saved.agy_default());
        ask.id = Some(saved.id.clone());
        ask.folder = None;
        assert!(Verified::check(&home, bin, ask.clone(), Some(saved.clone())).is_ok());
        std::fs::write(&who, "other@example.org").unwrap();
        assert!(Verified::check(&home, bin, ask, Some(saved)).is_err());
        assert_eq!(state.account(&active.id).await.unwrap(), active);
        assert_eq!(state.snapshot().await.accounts.len(), 2);
    }

    // [usage.actions] A new service keeps a live shared lease while a
    // private login becomes the default. A wrapper from before the update
    // can only get a lease for the shared account.
    #[tokio::test]
    async fn private_agy_default_survives_restart_beside_live_shared_sessions() {
        let root = tempfile::tempdir().unwrap();
        let dir = agy_profile::create(root.path()).unwrap();
        let host = vapor_providers::host_identity::load_or_create_host_id(root.path()).unwrap();
        let path = root.path().join("pool.json");
        let open = || {
            DaemonState::load_for_host(Default::default(), Some(path.clone()), None, host.clone())
                .unwrap()
        };
        let state = open();
        let active = login("personal", ExclusiveSlotState::Active);
        let standby = login("work", ExclusiveSlotState::Parked);
        {
            let mut ledger = state.ledger().write().await;
            ledger.upsert_account(active.clone());
            ledger.upsert_account(standby.clone());
        }
        let leased = state.acquire_lease(request("old")).await.unwrap().unwrap();
        assert_eq!(leased.account_id, active.id);
        let saved = state.commit_agy(private(&dir)).await.unwrap();
        assert_eq!(saved.id, standby.id);
        assert_eq!(saved.last_email(), Some("work@example.org"));
        assert!(saved.agy_default());
        assert_eq!(
            saved.facets[vapor_proto::EXCLUSIVE_SLOT_FACET]["state"],
            "parked"
        );
        let almost = state.snapshot().await;
        assert_eq!(almost.leases.len(), 1);
        assert_eq!(almost.leases[0].token, leased.token);
        drop(state);
        let state = open();
        let fresh = state
            .acquire_lease(request("fresh"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fresh.account_id, standby.id);
        let legacy = state
            .acquire_by(
                request("legacy"),
                crate::state::LeaseSource::Ordinary { local: true },
                false,
                false,
                None,
                false,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(legacy.account_id, active.id);
        let prefer_shared = Verified {
            ask: AgySignIn {
                id: Some(active.id.clone()),
                folder: None,
                email: "personal@example.org".into(),
                prefer: true,
            },
            private: None,
        };
        state.commit_agy(prefer_shared).await.unwrap();
        let pool = state.snapshot().await;
        assert_eq!(
            pool.accounts.iter().filter(|row| row.agy_default()).count(),
            1
        );
        assert!(
            pool.accounts
                .iter()
                .any(|row| row.id == active.id && row.agy_default())
        );
        assert_eq!(pool.leases.len(), 3);
        state.ledger().read().await.verify_invariants().unwrap();
    }

    #[tokio::test]
    async fn private_agy_wrong_or_stale_login_cannot_replace_a_registration() {
        let root = tempfile::tempdir().unwrap();
        let dir = agy_profile::create(root.path()).unwrap();
        let state = DaemonState::new(Default::default(), None, None);
        let mut row = login("work", ExclusiveSlotState::Parked);
        for slot in [ExclusiveSlotState::Active, ExclusiveSlotState::Switching] {
            let before = login("work", slot);
            state.ledger().write().await.upsert_account(before.clone());
            assert!(state.commit_agy(private(&dir)).await.is_err());
            assert_eq!(state.account(&before.id).await, Some(before));
        }
        row.readiness = AccountReadiness::Held {
            reason: "Review".into(),
        };
        state.ledger().write().await.upsert_account(row.clone());
        let mut different = private(&dir);
        different.ask.email = "someone@example.org".into();
        assert!(state.commit_agy(different).await.is_err());
        assert_eq!(state.account(&row.id).await, Some(row.clone()));
        let held = state.commit_agy(private(&dir)).await.unwrap();
        assert_eq!(held.readiness, row.readiness);
        let elsewhere = agy_profile::create(root.path()).unwrap();
        assert!(state.commit_agy(private(&elsewhere)).await.is_err());
        assert_eq!(state.account(&row.id).await, Some(held));
    }

    #[tokio::test]
    async fn private_agy_failed_save_keeps_the_old_slot_and_default() {
        let root = tempfile::tempdir().unwrap();
        let dir = agy_profile::create(root.path()).unwrap();
        let file = root.path().join("blocked");
        std::fs::write(&file, "occupied").unwrap();
        let state = DaemonState::new(Default::default(), Some(file.join("pool.json")), None);
        let mut active = login("personal", ExclusiveSlotState::Active);
        active.facets.insert(AGY_DEFAULT.into(), true.into());
        let standby = login("work", ExclusiveSlotState::Parked);
        {
            let mut ledger = state.ledger().write().await;
            ledger.upsert_account(active.clone());
            ledger.upsert_account(standby.clone());
        }
        assert!(state.commit_agy(private(&dir)).await.is_err());
        assert_eq!(state.account(&standby.id).await, Some(standby));
        assert_eq!(state.account(&active.id).await, Some(active));
    }
}
