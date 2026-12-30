// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! TLS over any connection. The callers share one function on a boxed stream,
//! so the daemon needs only one copy of the handshake.

use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};

pub(crate) trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// Start TLS and verify that `host` is on the other end of `socket`.
pub(crate) async fn secure(
    socket: Box<dyn Stream>,
    host: &str,
    trusted: Arc<ClientConfig>,
) -> Result<Box<dyn Stream>, String> {
    let name = ServerName::try_from(host.to_owned()).map_err(|e| e.to_string())?;
    let stream = tokio_rustls::TlsConnector::from(trusted)
        .connect(name, socket)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Box::new(stream))
}

/// A server with a certificate for `turn.test`, and a client that trusts it.
#[cfg(test)]
pub(crate) fn turn_test() -> (tokio_rustls::TlsAcceptor, Arc<ClientConfig>) {
    let provider = || Arc::new(vapor_tls::crypto_provider());
    let leaf = include_bytes!("../../vapor-tls/tests/fixtures/turn-test-leaf.der");
    let key = include_bytes!("../../vapor-tls/tests/fixtures/turn-test-leaf.key.der");
    let server = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.to_vec().into()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(key.to_vec().into()),
        )
        .unwrap();
    let mut roots = rustls::RootCertStore::empty();
    let ca = include_bytes!("../../vapor-tls/tests/fixtures/turn-test-ca.der");
    roots.add(ca.to_vec().into()).unwrap();
    let client = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    (Arc::new(server).into(), Arc::new(client))
}
