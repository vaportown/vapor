// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The wrapper can enroll after its child starts, or receive a replacement
//! session credential after a host restart. A child's environment is immutable.
//! Let delivery commands fetch the wrapper's current session credential before
//! their first request. Never retry a write or send the wrapper's own token.

use super::DaemonEndpoint;
use crate::swap::SessionTokenSource;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::time::Duration;
use vapor_os::local_reply::Listener;
use vapor_os::secrets::{Zeroizing, fill_random};

pub(crate) const LINK_ENV: &str = "VAPOR_SESSION_LINK_CREDENTIAL";
pub(crate) const LINK_DIR_ENV: &str = "VAPOR_SESSION_LINK_DIR";
pub(crate) const PENDING: &str = "The session is waiting for a session credential. Keep this session open and run the command again after the host connects.";
pub(crate) const MISSING: &str = "This session started without access to the host. Delivery needs a session credential. Keep your work open and use a new Vapor session on this host for delivery.";
const MISMATCH: &str = "Vapor could not verify this session’s connection to the host. Run the command from the original session on its host.";
const MAX_PACKET: u64 = 256;

/// [usage.actions] Only the session link follows the wrapper when the client
/// has a private home. Never reuse a folder from an outer session.
pub(crate) fn apply_link_folder(cmd: &mut portable_pty::CommandBuilder, private_link: bool) {
    cmd.env_remove(LINK_DIR_ENV);
    if private_link && let Some(folder) = vapor_os::local_reply::directory() {
        cmd.env(LINK_DIR_ENV, folder);
    }
}

// An ephemeral AES-256-GCM key. No access to the connection store,
// no formatting or serialization, and no growth of a buffer holding the key.
const KEY_LEN: usize = 32;
struct LaunchKey(Zeroizing<[u8; KEY_LEN]>);

impl LaunchKey {
    fn random() -> Option<Self> {
        let mut key = Self(Zeroizing::new([0; KEY_LEN]));
        fill_random(key.0.as_mut_slice()).ok()?;
        Some(key)
    }

    fn marker(&self, address: &str) -> Option<Zeroizing<String>> {
        let size = base64::encoded_len(KEY_LEN, true)? + 1 + address.len();
        let mut value = Zeroizing::new(String::with_capacity(size));
        STANDARD.encode_string(self.0.as_slice(), &mut value);
        value.push('.');
        value.push_str(address);
        Some(value)
    }

    fn decode(encoded: &str) -> Option<Self> {
        if encoded.len() != base64::encoded_len(KEY_LEN, true)? {
            return None;
        }
        let mut key = Self(Zeroizing::new([0; KEY_LEN]));
        let len = STANDARD.decode_slice(encoded, key.0.as_mut_slice()).ok()?;
        (len == KEY_LEN).then_some(key)
    }
}

/// One key per client launch. Only the opaque address appears on disk.
/// The associated data must match the original session and local endpoint.
struct Link {
    key: LessSafeKey,
    sequence: u64,
    context: Vec<u8>,
    address: String,
}

impl Link {
    fn new(secret: &LaunchKey, session: &str, ep: &DaemonEndpoint) -> Option<Self> {
        Self::for_wrapper(secret, session, ep, std::process::id())
    }

    fn for_wrapper(
        secret: &LaunchKey,
        session: &str,
        ep: &DaemonEndpoint,
        wrapper: u32,
    ) -> Option<Self> {
        if session.is_empty() || session.len() > 256 {
            return None;
        }
        // Both ends must make the same bytes, also when the wrapper is an older Vapor.
        let context =
            serde_json::to_vec(&("vapor-session-link-1", session, wrapper, ep.url(), "")).ok()?;
        let hash = Sha256::new()
            .chain_update(secret.0.as_slice())
            .chain_update(&context)
            .finalize();
        let address = vapor_os::local_reply::socket_name(wrapper, &format!("{hash:x}")[..24]);
        let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, secret.0.as_slice()).ok()?);
        Some(Self {
            key,
            sequence: 0,
            context,
            address,
        })
    }

    fn path(&self) -> Option<PathBuf> {
        vapor_os::local_reply::endpoint(&self.address)
    }

    fn from_env_value(value: &str, session: &str, ep: &DaemonEndpoint) -> Option<Self> {
        let (encoded, address) = value.split_once('.')?;
        let secret = LaunchKey::decode(encoded)?;
        let wrapper = vapor_os::local_reply::owner_pid(address)?;
        Self::for_wrapper(&secret, session, ep, wrapper).filter(|link| link.address == address)
    }

    fn seal(&mut self, token: String) -> Option<Vec<u8>> {
        let mut bytes = Zeroizing::new(token.into_bytes());
        if !is_session_token(&bytes) {
            return None;
        }
        // Each PTY creates a fresh key and owns the only sender. Consume
        // a nonce before sealing, even if the subsequent write fails.
        self.sequence = self.sequence.checked_add(1)?;
        let mut nonce = [0; NONCE_LEN];
        nonce[4..].copy_from_slice(&self.sequence.to_be_bytes());
        let tag = self
            .key
            .seal_in_place_separate_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(&self.context),
                &mut bytes,
            )
            .ok()?;
        Some([&nonce[..], &bytes[..], tag.as_ref()].concat())
    }

    fn open(&self, packet: Vec<u8>) -> Option<Zeroizing<String>> {
        let mut packet = Zeroizing::new(packet);
        let (nonce, body) = packet.split_at_mut_checked(NONCE_LEN)?;
        let bytes = self
            .key
            .open_in_place(
                Nonce::try_assume_unique_for_key(nonce).ok()?,
                Aad::from(&self.context),
                body,
            )
            .ok()?;
        if !is_session_token(bytes) {
            return None;
        }
        Some(Zeroizing::new(std::str::from_utf8(bytes).ok()?.to_owned()))
    }
}

// The local host issues separate wrapper and session roles. Only a session
// credential belongs on this channel. No arbitrary bearer or error text.
fn is_session_token(value: &[u8]) -> bool {
    std::str::from_utf8(value)
        .ok()
        .and_then(|value| vapor_proto::session_approval::ReportRole::Session.parts(value))
        .is_some()
}

pub(crate) struct Prepared {
    socket: Listener,
    link: Link,
    /// The launch key, kept for a later copy of this program to serve the same link.
    secret: LaunchKey,
}

impl Prepared {
    pub(crate) fn prepare(session: &str, ep: &DaemonEndpoint) -> Option<(Self, Zeroizing<String>)> {
        tokio::runtime::Handle::try_current().ok()?;
        vapor_os::peer::process_birth(std::process::id())?;
        let secret = LaunchKey::random()?;
        let link = Link::new(&secret, session, ep)?;
        let socket = Listener::bind(&link.path()?).ok()?;
        let marker = secret.marker(&link.address)?;
        Some((
            Self {
                socket,
                link,
                secret,
            },
            marker,
        ))
    }

    /// Serves again the link a previous program in this process prepared with `key`
    /// (from [`Active::carry`]), for the client it already started.
    pub(crate) fn resume(session: &str, ep: &DaemonEndpoint, key: &str) -> Option<Self> {
        tokio::runtime::Handle::try_current().ok()?;
        let secret = LaunchKey::decode(key)?;
        let link = Link::new(&secret, session, ep)?;
        let socket = Listener::bind(&link.path()?).ok()?;
        Some(Self {
            socket,
            link,
            secret,
        })
    }

    pub(crate) fn serve(mut self, pid: u32, token: SessionTokenSource) -> Option<Active> {
        let birth = vapor_os::peer::process_birth(pid)?;
        let runtime = tokio::runtime::Handle::try_current().ok()?;
        let mut key = Zeroizing::new(String::with_capacity(base64::encoded_len(KEY_LEN, true)?));
        STANDARD.encode_string(self.secret.0.as_slice(), &mut key);
        Some(Active(
            key,
            super::spawn_session_task(&runtime, async move {
                while self
                    .socket
                    .reply(pid, &birth, || self.link.seal(token()?))
                    .await
                    .is_ok()
                {}
            }),
        ))
    }
}

/// The active PTY owns the listener. A replacement creates its own link.
pub(crate) struct Active(Zeroizing<String>, tokio::task::JoinHandle<()>);
impl Active {
    /// The launch key, for a later copy of this program in the same process.
    pub(crate) fn carry(&self) -> Zeroizing<String> {
        self.0.clone()
    }
}
impl Drop for Active {
    fn drop(&mut self) {
        self.1.abort();
    }
}

/// The Files, Forum, panel and Links clients consult this link. An explicitly
/// empty credential stays a refusal. A missing link keeps old clients working.
pub(crate) async fn for_delivery(ep: &DaemonEndpoint) -> Result<Zeroizing<String>, String> {
    let Some(value) = std::env::var_os(LINK_ENV) else {
        return super::local_actor_token(None).map(Zeroizing::new);
    };
    let original = super::session_token_from_env().map(Zeroizing::new);
    if original.is_none()
        && super::SESSION_CREDENTIAL_ENVS
            .iter()
            .any(|k| std::env::var_os(k).is_some())
    {
        return Err(MISSING.into());
    }
    let value = Zeroizing::new(value.into_string().map_err(|_| MISMATCH)?);
    let session = std::env::var(crate::swap::SESSION_ID_ENV).map_err(|_| MISMATCH)?;
    let link = Link::from_env_value(&value, &session, ep).ok_or(MISMATCH)?;
    let folder = std::env::var_os(LINK_DIR_ENV).map(PathBuf::from);
    let path = vapor_os::local_reply::endpoint_in(&link.address, folder).ok_or(PENDING)?;
    let token = match tokio::time::timeout(
        Duration::from_millis(500),
        vapor_os::local_reply::receive(&path, MAX_PACKET),
    )
    .await
    {
        Ok(Ok(packet)) => link.open(packet),
        // A sandbox may permit the original host but block the private socket.
        // An empty or malformed reply never falls back to the launch credential.
        Ok(Err(e))
            if matches!(
                e.kind(),
                std::io::ErrorKind::PermissionDenied
                    | std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            original.filter(|value| is_session_token(value.as_bytes()))
        }
        _ => None,
    }
    .ok_or(PENDING)?;
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn fixture(value: &str) -> String {
        format!("vapor-session-{}.{}", "1".repeat(16), value.repeat(64))
    }

    fn local() -> DaemonEndpoint {
        DaemonEndpoint::parse("http://127.0.0.1:7845").unwrap()
    }

    #[test]
    fn link_folder_never_comes_from_a_parent_session() {
        let mut cmd = portable_pty::CommandBuilder::new("agy");
        cmd.env(LINK_DIR_ENV, "outer");
        apply_link_folder(&mut cmd, true);
        let folder = vapor_os::local_reply::directory();
        assert_eq!(
            cmd.get_env(LINK_DIR_ENV),
            folder.as_deref().map(std::path::Path::as_os_str)
        );
        cmd.env(LINK_DIR_ENV, "outer");
        apply_link_folder(&mut cmd, false);
        assert!(cmd.get_env(LINK_DIR_ENV).is_none());
    }

    #[test]
    fn session_host_and_launch_must_all_match() {
        let secret = LaunchKey::random().unwrap();
        let ep = local();
        let mut link = Link::new(&secret, "session", &ep).unwrap();
        let value = secret.marker(&link.address).unwrap();
        let client = Link::from_env_value(&value, "session", &ep).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&link.context).unwrap(),
            serde_json::json!([
                "vapor-session-link-1",
                "session",
                std::process::id(),
                "http://127.0.0.1:7845",
                ""
            ]),
            "sessions that an older Vapor started seal with this"
        );
        let token = fixture("a");
        let packet = link.seal(token.clone()).unwrap();
        let second = link.seal(token.clone()).unwrap();
        assert_ne!(&packet[..NONCE_LEN], &second[..NONCE_LEN]);
        assert!(*client.open(second).unwrap() == token);
        link.sequence = u64::MAX;
        assert!(link.seal(token.clone()).is_none());
        assert!(packet.len() as u64 <= MAX_PACKET);
        assert!(!packet.windows(token.len()).any(|w| w == token.as_bytes()));
        assert!(*client.open(packet.clone()).unwrap() == token);
        let other = DaemonEndpoint::parse("http://127.0.0.1:7846").unwrap();
        for (session, host) in [("other", &ep), ("session", &other)] {
            assert!(Link::from_env_value(&value, session, host).is_none());
            let different = Link::new(&secret, session, host).unwrap();
            assert!(different.open(packet.clone()).is_none());
        }
        let different = Link::new(&LaunchKey::random().unwrap(), "session", &ep).unwrap();
        assert!(different.open(packet.clone()).is_none());
        let replacement =
            Link::for_wrapper(&secret, "session", &ep, std::process::id() + 1).unwrap();
        assert!(replacement.open(packet).is_none());
    }

    #[test]
    fn interrupted_changed_and_wrong_role_replies_fail_closed() {
        let secret = LaunchKey::random().unwrap();
        let ep = local();
        let mut link = Link::new(&secret, "session", &ep).unwrap();
        // 31, 32, and 33 bytes have the same padded base64 length.
        for len in [KEY_LEN - 1, KEY_LEN, KEY_LEN + 1] {
            let encoded = STANDARD.encode(vec![0; len]);
            assert_eq!(LaunchKey::decode(&encoded).is_some(), len == KEY_LEN);
        }
        assert!(LaunchKey::decode(&"☁".repeat(15)).is_none());
        for invalid in ["", "bad", "bad.path", "☁", "../elsewhere"] {
            assert!(Link::from_env_value(invalid, "session", &ep).is_none());
        }
        for bad in [
            String::new(),
            "person".to_string(),
            fixture("x"),
            fixture("a").replace("session", "wrapper"),
        ] {
            assert!(link.seal(bad).is_none());
        }
        let packet = link.seal(fixture("2")).unwrap();
        for i in 0..packet.len() {
            assert!(link.open(packet[..i].to_vec()).is_none());
            let mut modified = packet.clone();
            modified[i] ^= 1;
            assert!(link.open(modified).is_none());
        }
        assert!(link.open([packet, vec![0]].concat()).is_none());
    }

    #[tokio::test]
    async fn a_running_client_can_enroll_late_and_replace_a_refused_credential() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private/reply");
        let socket = match Listener::bind(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported => return,
            result => result.unwrap(),
        };
        let secret = LaunchKey::random().unwrap();
        let key_copy = LaunchKey(Zeroizing::new(*secret.0));
        let link = Link::new(&secret, "session", &local()).unwrap();
        let client = Link::new(&secret, "session", &local()).unwrap();
        let current = Arc::new(Mutex::new(None));
        let source = Arc::clone(&current);
        let mut active = Prepared {
            socket,
            link,
            secret,
        }
        .serve(
            std::process::id(),
            Arc::new(move || source.lock().unwrap().clone()),
        )
        .unwrap();
        // Before enrollment, after a late grant, during refusal, after renewal.
        for next in [None, Some(fixture("a")), None, Some(fixture("b"))] {
            *current.lock().unwrap() = next.clone();
            let packet = tokio::time::timeout(
                Duration::from_secs(3),
                vapor_os::local_reply::receive(&path, MAX_PACKET),
            )
            .await
            .unwrap()
            .unwrap();
            let reply = client.open(packet);
            assert!(reply.as_deref() == next.as_ref());
        }
        assert_eq!(
            LaunchKey::decode(&active.carry()).map(|k| *k.0),
            Some(*key_copy.0)
        );
        active.1.abort();
        assert!((&mut active.1).await.unwrap_err().is_cancelled());
        assert!(!path.exists());
    }
}
