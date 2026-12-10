// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Hybrid post-quantum TLS 1.3 provider (`X25519MLKEM768`) over `ring`.
//!
//! Keeps `ring` as the workspace's single classical TLS provider (avoiding `aws-lc-rs`
//! C/CMake build overhead and static binary bloat on Linux musl and Apple XCFrameworks)
//! while prepending standard `NamedGroup::X25519MLKEM768` (`0x11EC`,
//! `draft-ietf-tls-ecdhe-mlkem`) backed by pure-Rust FIPS 203 ML-KEM-768.

#![forbid(unsafe_code)]

use std::sync::Arc;

use fips203::ml_kem_768;
use fips203::traits::{Decaps, Encaps, KeyGen, SerDes};
use fips203::{CryptoRng, RngCore, RngError};
use ring::rand::{SecureRandom, SystemRandom};
use rustls::crypto::{
    ActiveKeyExchange, CompletedKeyExchange, CryptoProvider, SharedSecret, SupportedKxGroup,
};
use rustls::ffdhe_groups::FfdheGroup;
use rustls::{ClientConfig, Error, NamedGroup, PeerMisbehaved, ProtocolVersion};

const INVALID_KEY_SHARE: Error = Error::PeerMisbehaved(PeerMisbehaved::InvalidKeyShare);

/// Length of an X25519 key share in bytes.
pub const X25519_SHARE_LEN: usize = 32;
/// Length of an ML-KEM-768 encapsulation key in bytes (FIPS 203).
pub const MLKEM768_ENCAP_LEN: usize = ml_kem_768::EK_LEN;
/// Length of an ML-KEM-768 ciphertext in bytes (FIPS 203).
pub const MLKEM768_CIPHERTEXT_LEN: usize = ml_kem_768::CT_LEN;
/// Length of an `X25519MLKEM768` client `key_share` (`ML-KEM-768 EK || X25519 PK`).
pub const X25519MLKEM768_CLIENT_SHARE_LEN: usize = MLKEM768_ENCAP_LEN + X25519_SHARE_LEN;
/// Length of an `X25519MLKEM768` server `key_share` (`ML-KEM-768 CT || X25519 PK`).
pub const X25519MLKEM768_SERVER_SHARE_LEN: usize = MLKEM768_CIPHERTEXT_LEN + X25519_SHARE_LEN;

/// Standard TLS 1.3 hybrid post-quantum key exchange group (`0x11EC`, `X25519MLKEM768`).
///
/// Follows `draft-ietf-tls-ecdhe-mlkem`:
/// - Client share: `ML-KEM-768 encapsulation key (1184 B) || X25519 public key (32 B)`
/// - Server share: `ML-KEM-768 ciphertext (1088 B) || X25519 public key (32 B)`
/// - Shared secret: `ML-KEM-768 shared secret (32 B) || X25519 shared secret (32 B)`
pub static X25519MLKEM768: &dyn SupportedKxGroup = &HybridX25519MlKem768;

/// Builds Vapor's `rustls` `CryptoProvider`: `ring` with `X25519MLKEM768` offered first,
/// followed by `X25519`, `secp256r1`, and `secp384r1` for clean 1-RTT classical fallback.
pub fn crypto_provider() -> CryptoProvider {
    #[allow(deprecated)]
    let mut provider = rustls::crypto::ring::default_provider();
    #[allow(deprecated)]
    {
        provider.kx_groups = vec![
            X25519MLKEM768,
            rustls::crypto::ring::kx_group::X25519,
            rustls::crypto::ring::kx_group::SECP256R1,
            rustls::crypto::ring::kx_group::SECP384R1,
        ];
    }
    provider
}

/// Installs Vapor's hybrid post-quantum `CryptoProvider` as the process default.
/// Subsequent calls are harmless no-ops.
pub fn install_default_provider() {
    let _ = crypto_provider().install_default();
}

/// Builds a `rustls::ClientConfig` using Vapor's hybrid post-quantum provider and
/// `webpki-roots` trust anchors.
pub fn client_config() -> Result<Arc<ClientConfig>, Error> {
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = ClientConfig::builder_with_provider(Arc::new(crypto_provider()))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

struct RingRng(SystemRandom);

impl RingRng {
    fn new() -> Self {
        Self(SystemRandom::new())
    }
}

impl RngCore for RingRng {
    fn next_u32(&mut self) -> u32 {
        let mut buf = [0u8; 4];
        self.fill_bytes(&mut buf);
        u32::from_le_bytes(buf)
    }

    fn next_u64(&mut self) -> u64 {
        let mut buf = [0u8; 8];
        self.fill_bytes(&mut buf);
        u64::from_le_bytes(buf)
    }

    fn fill_bytes(&mut self, dest: &mut [u8]) {
        self.try_fill_bytes(dest)
            .expect("OS CSPRNG via ring::SystemRandom failed");
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), RngError> {
        self.0
            .fill(dest)
            .map_err(|_| RngError::from(std::num::NonZeroU32::new(1).expect("non-zero")))
    }
}

impl CryptoRng for RingRng {}

#[derive(Debug)]
struct HybridX25519MlKem768;

impl SupportedKxGroup for HybridX25519MlKem768 {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        #[allow(deprecated)]
        let classical = rustls::crypto::ring::kx_group::X25519.start()?;
        let mut rng = RingRng::new();
        let (ek, dk) = ml_kem_768::KG::try_keygen_with_rng(&mut rng)
            .map_err(|_| Error::General("ML-KEM-768 key generation failed".into()))?;
        let ek_bytes = ek.into_bytes();

        let mut combined_pub_key = Vec::with_capacity(X25519MLKEM768_CLIENT_SHARE_LEN);
        combined_pub_key.extend_from_slice(&ek_bytes);
        combined_pub_key.extend_from_slice(classical.pub_key());

        Ok(Box::new(ActiveHybridX25519MlKem768 {
            classical,
            dk,
            combined_pub_key,
        }))
    }

    fn start_and_complete(&self, client_share: &[u8]) -> Result<CompletedKeyExchange, Error> {
        if client_share.len() != X25519MLKEM768_CLIENT_SHARE_LEN {
            return Err(INVALID_KEY_SHARE);
        }
        let (pq_share, classical_share) = client_share.split_at(MLKEM768_ENCAP_LEN);

        let ek_arr: [u8; MLKEM768_ENCAP_LEN] =
            pq_share.try_into().map_err(|_| INVALID_KEY_SHARE)?;
        let ek = ml_kem_768::EncapsKey::try_from_bytes(ek_arr).map_err(|_| INVALID_KEY_SHARE)?;

        let mut rng = RingRng::new();
        let (pq_secret, ct) = ek
            .try_encaps_with_rng(&mut rng)
            .map_err(|_| INVALID_KEY_SHARE)?;

        #[allow(deprecated)]
        let cl = rustls::crypto::ring::kx_group::X25519.start_and_complete(classical_share)?;

        let ct_bytes = ct.into_bytes();
        let mut pub_key = Vec::with_capacity(X25519MLKEM768_SERVER_SHARE_LEN);
        pub_key.extend_from_slice(&ct_bytes);
        pub_key.extend_from_slice(&cl.pub_key);

        let pq_ss_bytes = pq_secret.into_bytes();
        let mut secret = Vec::with_capacity(pq_ss_bytes.len() + cl.secret.secret_bytes().len());
        secret.extend_from_slice(&pq_ss_bytes);
        secret.extend_from_slice(cl.secret.secret_bytes());

        Ok(CompletedKeyExchange {
            group: NamedGroup::X25519MLKEM768,
            pub_key,
            secret: SharedSecret::from(secret),
        })
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        None
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }

    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        version == ProtocolVersion::TLSv1_3
    }
}

struct ActiveHybridX25519MlKem768 {
    classical: Box<dyn ActiveKeyExchange>,
    dk: ml_kem_768::DecapsKey,
    combined_pub_key: Vec<u8>,
}

impl ActiveKeyExchange for ActiveHybridX25519MlKem768 {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, Error> {
        if peer_pub_key.len() != X25519MLKEM768_SERVER_SHARE_LEN {
            return Err(INVALID_KEY_SHARE);
        }
        let (pq_ct_slice, classical_share) = peer_pub_key.split_at(MLKEM768_CIPHERTEXT_LEN);

        let ct_arr: [u8; MLKEM768_CIPHERTEXT_LEN] =
            pq_ct_slice.try_into().map_err(|_| INVALID_KEY_SHARE)?;
        let ct = ml_kem_768::CipherText::try_from_bytes(ct_arr).map_err(|_| INVALID_KEY_SHARE)?;

        let pq_secret = self.dk.try_decaps(&ct).map_err(|_| INVALID_KEY_SHARE)?;
        let cl_secret = self.classical.complete(classical_share)?;

        let pq_ss_bytes = pq_secret.into_bytes();
        let mut secret = Vec::with_capacity(pq_ss_bytes.len() + cl_secret.secret_bytes().len());
        secret.extend_from_slice(&pq_ss_bytes);
        secret.extend_from_slice(cl_secret.secret_bytes());

        Ok(SharedSecret::from(secret))
    }

    /// Expose the classical X25519 component so `rustls` offers both `X25519MLKEM768`
    /// and `X25519` in the initial `ClientHello` for 1-RTT fallback with classical peers.
    fn hybrid_component(&self) -> Option<(NamedGroup, &[u8])> {
        Some((self.classical.group(), self.classical.pub_key()))
    }

    fn complete_hybrid_component(
        self: Box<Self>,
        peer_pub_key: &[u8],
    ) -> Result<SharedSecret, Error> {
        self.classical.complete(peer_pub_key)
    }

    fn pub_key(&self) -> &[u8] {
        &self.combined_pub_key
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        None
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{ClientConnection, ServerConfig, ServerConnection};
    use rustls_pki_types::{CertificateDer, PrivateKeyDer, ServerName};
    use std::io::{Read, Write};

    fn test_roots() -> rustls::RootCertStore {
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(CertificateDer::from(
                include_bytes!("../../vapor-view/tests/fixtures/turn-test-ca.der").to_vec(),
            ))
            .expect("valid test CA");
        roots
    }

    fn test_server_config(provider: CryptoProvider) -> Arc<ServerConfig> {
        let cert = CertificateDer::from(
            include_bytes!("../../vapor-view/tests/fixtures/turn-test-leaf.der").to_vec(),
        );
        let key = PrivateKeyDer::Pkcs8(
            include_bytes!("../../vapor-view/tests/fixtures/turn-test-leaf.key.der")
                .to_vec()
                .into(),
        );
        Arc::new(
            ServerConfig::builder_with_provider(Arc::new(provider))
                .with_safe_default_protocol_versions()
                .expect("safe versions")
                .with_no_client_auth()
                .with_single_cert(vec![cert], key)
                .expect("valid test cert"),
        )
    }

    fn test_client_config(provider: CryptoProvider) -> Arc<ClientConfig> {
        Arc::new(
            ClientConfig::builder_with_provider(Arc::new(provider))
                .with_safe_default_protocol_versions()
                .expect("safe versions")
                .with_root_certificates(test_roots())
                .with_no_client_auth(),
        )
    }

    fn drive_handshake(client: &mut ClientConnection, server: &mut ServerConnection) {
        let mut c2s = Vec::new();
        let mut s2c = Vec::new();
        for _ in 0..16 {
            c2s.clear();
            while client.wants_write() {
                client.write_tls(&mut c2s).expect("client write_tls");
            }
            if !c2s.is_empty() {
                let mut cursor = c2s.as_slice();
                while !cursor.is_empty() {
                    server.read_tls(&mut cursor).expect("server read_tls");
                    server.process_new_packets().expect("server process");
                }
            }
            s2c.clear();
            while server.wants_write() {
                server.write_tls(&mut s2c).expect("server write_tls");
            }
            if !s2c.is_empty() {
                let mut cursor = s2c.as_slice();
                while !cursor.is_empty() {
                    client.read_tls(&mut cursor).expect("client read_tls");
                    client.process_new_packets().expect("client process");
                }
            }
            if !client.is_handshaking() && !server.is_handshaking() {
                break;
            }
        }
        assert!(!client.is_handshaking(), "client handshake did not finish");
        assert!(!server.is_handshaking(), "server handshake did not finish");
    }

    #[test]
    fn provider_offers_x25519mlkem768_first() {
        let provider = crypto_provider();
        assert_eq!(provider.kx_groups[0].name(), NamedGroup::X25519MLKEM768);
        assert!(provider.kx_groups[0].usable_for_version(ProtocolVersion::TLSv1_3));
        assert!(!provider.kx_groups[0].usable_for_version(ProtocolVersion::TLSv1_2));
    }

    #[test]
    fn direct_hybrid_key_exchange_matches_and_rejects_malformed_shares() {
        let client = X25519MLKEM768.start().expect("client start");
        assert_eq!(client.pub_key().len(), X25519MLKEM768_CLIENT_SHARE_LEN);
        assert_eq!(client.pub_key().len(), 1216);
        let (fallback_group, fallback_pub) = client.hybrid_component().expect("hybrid component");
        assert_eq!(fallback_group, NamedGroup::X25519);
        assert_eq!(fallback_pub.len(), 32);

        let completed = X25519MLKEM768
            .start_and_complete(client.pub_key())
            .expect("server start_and_complete");
        assert_eq!(completed.group, NamedGroup::X25519MLKEM768);
        assert_eq!(completed.pub_key.len(), X25519MLKEM768_SERVER_SHARE_LEN);
        assert_eq!(completed.pub_key.len(), 1120);
        assert_eq!(completed.secret.secret_bytes().len(), 64);

        let client_secret = client
            .complete(&completed.pub_key)
            .expect("client complete");
        assert_eq!(
            client_secret.secret_bytes(),
            completed.secret.secret_bytes()
        );

        // Short or oversized shares are rejected cleanly.
        assert!(X25519MLKEM768.start_and_complete(&[0u8; 32]).is_err());
        assert!(X25519MLKEM768.start_and_complete(&[0u8; 1217]).is_err());
        let client2 = X25519MLKEM768.start().expect("client2 start");
        assert!(client2.complete(&[0u8; 64]).is_err());
    }

    #[test]
    fn tls13_handshake_negotiates_x25519mlkem768() {
        let server_cfg = test_server_config(crypto_provider());
        let client_cfg = test_client_config(crypto_provider());
        let name = ServerName::try_from("turn.test").expect("server name");
        let mut client = ClientConnection::new(client_cfg, name).expect("client");
        let mut server = ServerConnection::new(server_cfg).expect("server");

        drive_handshake(&mut client, &mut server);

        assert_eq!(client.protocol_version(), Some(ProtocolVersion::TLSv1_3));
        assert_eq!(
            client
                .negotiated_key_exchange_group()
                .expect("kx group")
                .name(),
            NamedGroup::X25519MLKEM768
        );
        assert_eq!(
            server
                .negotiated_key_exchange_group()
                .expect("kx group")
                .name(),
            NamedGroup::X25519MLKEM768
        );

        // Verify encrypted application data round-trips cleanly.
        client.writer().write_all(b"vapor-pq-ok").expect("write");
        let mut wire = Vec::new();
        client.write_tls(&mut wire).expect("write_tls");
        server.read_tls(&mut wire.as_slice()).expect("read_tls");
        server.process_new_packets().expect("process");
        let mut buf = [0u8; 32];
        let n = server.reader().read(&mut buf).expect("read");
        assert_eq!(&buf[..n], b"vapor-pq-ok");
    }

    #[test]
    fn tls13_handshake_falls_back_cleanly_to_classical_x25519_server() {
        #[allow(deprecated)]
        let mut classical_provider = rustls::crypto::ring::default_provider();
        #[allow(deprecated)]
        {
            classical_provider.kx_groups = vec![rustls::crypto::ring::kx_group::X25519];
        }
        let classical_server = test_server_config(classical_provider);
        let pq_client = test_client_config(crypto_provider());
        let name = ServerName::try_from("turn.test").expect("server name");
        let mut client = ClientConnection::new(pq_client, name).expect("client");
        let mut server = ServerConnection::new(classical_server).expect("server");

        drive_handshake(&mut client, &mut server);

        assert_eq!(client.protocol_version(), Some(ProtocolVersion::TLSv1_3));
        assert_eq!(
            client
                .negotiated_key_exchange_group()
                .expect("kx group")
                .name(),
            NamedGroup::X25519
        );
    }

    #[test]
    fn client_config_builds_with_webpki_roots() {
        let cfg = client_config().expect("client_config");
        assert_eq!(
            cfg.crypto_provider().kx_groups[0].name(),
            NamedGroup::X25519MLKEM768
        );
    }
}
