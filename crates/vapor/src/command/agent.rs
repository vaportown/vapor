// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A single hosted turn over the app's private pipes. The local model does
//! not use this command, the subscription pool, or the daemon.

use crate::client::{
    AUTH_TOKEN_ENV, CLOUD_TOKEN_ENV, DAEMON_URL_ENV, DEFAULT_DAEMON_URL, VaporClient,
    require_person_context,
};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{self, IsTerminal, Read, Write};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tokio::time::timeout;
use vapor_core::ranking::is_account_eligible;
use vapor_proto::{
    AccountRecord, AcquireLeaseRequest, HostId, ModelTier, PoolSnapshot, ProviderKind, SessionId,
};
use vapor_providers::host_identity::{load_host_id, local_enrollment, local_hostname};

const VERSION: u32 = 1;
const FRAME: usize = 800 * 1024;
const NO_HOST: &str = "vaporUnavailable";
const NO_PROVIDER: &str = "providerUnavailable";
const INVALID: &str = "invalidRequest";
const TIMEOUT: &str = "timeout";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u32,
    prompt: Prompt,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Prompt {
    system: String,
    user: String,
    max_tokens: u32,
    temperature: f64,
}

fn receive(mut input: impl Read) -> Result<Option<Prompt>, &'static str> {
    let mut length = [0; 4];
    if input.read(&mut length[..1]).map_err(|_| INVALID)? == 0 {
        return Ok(None); // The app only requested the readiness check.
    }
    input.read_exact(&mut length[1..]).map_err(|_| INVALID)?;
    let size = u32::from_be_bytes(length) as usize;
    if !(1..=FRAME).contains(&size) {
        return Err(INVALID);
    }
    let mut bytes = vec![0; size];
    input.read_exact(&mut bytes).map_err(|_| INVALID)?;
    let Request { version, prompt } = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    if version != VERSION
        || prompt.user.is_empty()
        || prompt.system.len() + prompt.user.len() > 129 * 1024
        || !(1..=2048).contains(&prompt.max_tokens)
        || !(0.0..=2.0).contains(&prompt.temperature)
    {
        return Err(INVALID);
    }
    Ok(Some(prompt))
}

fn send(mut output: impl Write, response: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(response)?;
    if bytes.len() > FRAME {
        return Err(io::Error::other("reply too large"));
    }
    output.write_all(&(bytes.len() as u32).to_be_bytes())?;
    output.write_all(&bytes)?;
    output.flush()
}

struct Host {
    client: VaporClient,
    installation: HostId,
    provider: ProviderKind,
    snapshot: PoolSnapshot,
}

impl Host {
    async fn connect(provider: ProviderKind) -> Result<Self, &'static str> {
        require_person_context("App requests").map_err(|_| NO_HOST)?;
        let home = vapor_os::paths::local_client_home().ok_or(NO_HOST)?;
        // Only the default host or an explicitly selected local Unix socket.
        // An app request never borrows a session or a relay credential.
        if [AUTH_TOKEN_ENV, CLOUD_TOKEN_ENV, "VAPOR_HOST_ID"]
            .into_iter()
            .any(|key| std::env::var_os(key).is_some())
            || std::env::var(DAEMON_URL_ENV).is_ok_and(|url| {
                url.trim_end_matches('/') != DEFAULT_DAEMON_URL && !url.starts_with("unix:///")
            })
        {
            return Err(NO_HOST);
        }
        let installation = load_host_id(&home).ok_or(NO_HOST)?;
        let client = VaporClient::local_from_env().map_err(|_| NO_HOST)?;
        let snapshot = client.snapshot().await.map_err(|_| NO_HOST)?;
        let host = Self {
            client,
            installation,
            provider,
            snapshot,
        };
        if !host
            .snapshot
            .accounts
            .iter()
            .any(|a| host.eligible(a, host.snapshot.generated_at_secs))
        {
            return Err(NO_PROVIDER);
        }
        Ok(host)
    }

    fn eligible(&self, account: &AccountRecord, now: u64) -> bool {
        account.provider == self.provider
            && local_enrollment(account, Some(&self.installation), &local_hostname())
            && is_account_eligible(
                account,
                account.pinned_host.as_ref().unwrap_or(&self.installation),
                &[],
                false,
                now,
            )
    }

    fn lease_request(&self) -> Result<AcquireLeaseRequest, &'static str> {
        let mut id = [0; 16];
        SystemRandom::new().fill(&mut id).map_err(|_| NO_HOST)?;
        let now = self.snapshot.generated_at_secs;
        let first = vapor_core::ranking::rank_accounts(&self.snapshot.accounts, now)
            .into_iter()
            .find(|a| self.eligible(a, now))
            .ok_or(NO_PROVIDER)?;
        Ok(AcquireLeaseRequest {
            session_id: SessionId(format!("app-{:032x}", u128::from_be_bytes(id))),
            host_id: first
                .pinned_host
                .clone()
                .unwrap_or_else(|| self.installation.clone()),
            provider: self.provider,
            tier: ModelTier::Frontier,
            exclude_accounts: self
                .snapshot
                .accounts
                .iter()
                .filter(|a| !self.eligible(a, now))
                .map(|a| a.id.clone())
                .collect(),
            allow_model_fallback: false,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 120,
        })
    }

    async fn complete(
        &self,
        prompt: Prompt,
        connected: Arc<AtomicBool>,
    ) -> Result<String, &'static str> {
        let request = self.lease_request()?;
        let lease = timeout(Duration::from_secs(4), self.client.acquire_lease(&request))
            .await
            .map_err(|_| TIMEOUT)?
            .map_err(|_| NO_HOST)?
            .ok_or(NO_PROVIDER)?;
        let result = async {
            if lease.session_id != request.session_id
                || lease.host_id != request.host_id
                || lease.provider != self.provider
                || request.exclude_accounts.contains(&lease.account_id)
            {
                return Err(NO_PROVIDER);
            }
            let current = timeout(Duration::from_secs(4), self.client.snapshot())
                .await
                .map_err(|_| TIMEOUT)?
                .map_err(|_| NO_HOST)?;
            let account = current
                .accounts
                .into_iter()
                .find(|a| {
                    a.id == lease.account_id
                        && self.eligible(a, current.generated_at_secs)
                        && a.pinned_host
                            .as_ref()
                            .is_none_or(|pinned| pinned == &lease.host_id)
                })
                .ok_or(NO_PROVIDER)?;
            tokio::task::spawn_blocking(move || {
                vapor_providers::agent::complete(&account, &prompt.system, &prompt.user, &|| {
                    connected.load(Ordering::Acquire)
                })
            })
            .await
            .map_err(|_| "generationFailed")?
        }
        .await;
        // Even a rejected, disconnected, or failed turn releases its slot. The
        // expiry also covers abrupt termination or a stopped host.
        let _ = timeout(
            Duration::from_secs(2),
            self.client.release_lease(lease.token),
        )
        .await;
        result
    }
}

/// The caller holds stdin open until the reply. EOF after the request
/// cancels generation, including a child that has stopped producing output.
async fn read_turn() -> Result<Option<(Prompt, Arc<AtomicBool>)>, &'static str> {
    let (send, receive_prompt) = tokio::sync::oneshot::channel();
    let connected = Arc::new(AtomicBool::new(true));
    let live = connected.clone();
    std::thread::Builder::new()
        .spawn(move || {
            let mut input = io::stdin().lock();
            let request = receive(&mut input);
            let active = matches!(request, Ok(Some(_)));
            if send.send(request).is_ok() && active {
                let _ = input.read(&mut [0]);
            }
            live.store(false, Ordering::Release);
        })
        .map_err(|_| NO_HOST)?;
    let request = timeout(Duration::from_secs(8), receive_prompt)
        .await
        .map_err(|_| TIMEOUT)?
        .map_err(|_| INVALID)??;
    Ok(request.map(|prompt| (prompt, connected)))
}

pub(super) async fn run(provider: ProviderKind) -> Result<i32, String> {
    if io::stdin().is_terminal() || io::stdout().is_terminal() {
        return Err("Connect the app through private input and output pipes.".into());
    }
    let host = timeout(Duration::from_secs(5), Host::connect(provider))
        .await
        .unwrap_or(Err(TIMEOUT));
    let name = if provider == ProviderKind::Antigravity {
        "agy"
    } else {
        provider.as_str()
    };
    let greeting = json!({
        "version": VERSION, "provider": name, "ready": host.is_ok(), "issue": host.as_ref().err()
    });
    let write = |value: &Value| {
        send(io::stdout().lock(), value).map_err(|_| "The app disconnected.".to_owned())
    };
    write(&greeting)?;
    let Ok(host) = host else { return Ok(0) };
    let response = match read_turn().await {
        Ok(None) => return Ok(0),
        Ok(Some((prompt, connected))) => host.complete(prompt, connected).await,
        Err(issue) => Err(issue),
    };
    match response {
        Ok(text) => write(&json!({"text":text}))?,
        Err(issue) => write(&json!({"issue":issue}))?,
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::LocalPoolStore;
    use vapor_proto::{AccountId, AccountReadiness};

    #[test]
    fn one_request_rejects_unknown_keys_bad_lengths_and_old_versions() {
        let valid = json!({"version":1, "prompt":{"system":"","user":"Hello","maxTokens":32,"temperature":0.2}});
        let mut bytes = Vec::new();
        send(&mut bytes, &valid).unwrap();
        assert_eq!(receive(bytes.as_slice()).unwrap().unwrap().user, "Hello");
        for prefix in 1..bytes.len() {
            assert!(receive(&bytes[..prefix]).is_err());
        }
        assert!(receive([0xff; 4].as_slice()).is_err());
        assert!(receive([].as_slice()).unwrap().is_none());
        for (key, value) in [
            ("version", json!(2)),
            ("provider", json!("other")),
            ("argv", json!([])),
        ] {
            let mut bad = valid.clone();
            bad[key] = value;
            let mut bytes = Vec::new();
            send(&mut bytes, &bad).unwrap();
            assert!(receive(bytes.as_slice()).is_err());
        }
    }

    #[test]
    fn only_the_requested_local_provider_can_get_the_lease() {
        let temp = tempfile::tempdir().unwrap();
        let store = LocalPoolStore::open(temp.path().join("pool.json")).unwrap();
        let mut account = AccountRecord {
            id: AccountId("codex:a".into()),
            provider: ProviderKind::Codex,
            label: "Local".into(),
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: false,
            facets: Default::default(),
        };
        store.upsert_account(account.clone()).unwrap();
        account.id = AccountId("codex:b".into());
        account.host_id = Some(HostId("different-installation".into()));
        store.upsert_account(account.clone()).unwrap();
        let mut host = Host {
            snapshot: store.snapshot().unwrap(),
            client: VaporClient::standalone(store),
            installation: HostId("test".into()),
            provider: ProviderKind::Claude,
        };
        assert!(host.lease_request().is_err());
        host.provider = ProviderKind::Codex;
        let request = host.lease_request().unwrap();
        assert!(!request.allow_cross_provider && !request.allow_model_fallback);
        assert_eq!(request.exclude_accounts, vec![account.id]);
        assert_eq!(request.host_id, host.installation);
    }

    #[test]
    fn the_command_accepts_no_provider_options_or_prompt() {
        for provider in ["claude", "codex", "agy"] {
            assert!(matches!(
                super::super::parse_args(["agent", provider, "--stdio"].map(String::from)),
                Ok(super::super::Command::Agent(_))
            ));
        }
        for args in [
            vec!["agent", "local", "--stdio"],
            vec!["agent", "claude", "--stdio", "prompt"],
            vec!["agent", "agy", "--auto-approve"],
        ] {
            assert!(super::super::parse_args(args.into_iter().map(String::from)).is_err());
        }
    }
}
