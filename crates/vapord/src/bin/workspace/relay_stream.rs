// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Carries the client's bytes to a daemon on another host over TLS.
use std::io::{BufRead, Read};
use tokio::io::{AsyncWriteExt, copy};

pub(super) fn run() -> Result<(), String> {
    let mut origin = String::new();
    std::io::stdin()
        .lock()
        .take(2049)
        .read_line(&mut origin)
        .map_err(|e| e.to_string())?;
    let origin = origin.trim_end();
    if origin.len() > 2048 {
        return Err("invalid origin".into());
    }
    let uri: hyper::Uri = origin.parse().map_err(|_| "invalid origin")?;
    if !matches!(uri.scheme_str(), Some("https" | "wss")) {
        return Err("TLS origin required".into());
    }
    let host = uri.host().ok_or("missing host")?.trim_matches(['[', ']']);
    let name =
        rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(|e| e.to_string())?;
    vapor_tls::install_default_provider();
    let config = vapor_tls::client_config().map_err(|e| e.to_string())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let result = runtime
        .block_on(async {
            let socket =
                tokio::net::TcpStream::connect((host, uri.port_u16().unwrap_or(443))).await?;
            let stream = tokio_rustls::TlsConnector::from(config)
                .connect(name, socket)
                .await?;
            let (mut rx, mut tx) = tokio::io::split(stream);
            let (mut input, mut output) = (tokio::io::stdin(), tokio::io::stdout());
            // Signal that stdin is ready for the WebSocket handshake. No application
            // bytes are sent before the blocking origin read has relinquished stdin.
            output.write_all(&[1]).await?;
            output.flush().await?;
            tokio::select! {
                result=copy(&mut input,&mut tx)=>{result?;tx.shutdown().await?;},
                result=copy(&mut rx,&mut output)=>{result?;output.flush().await?;},
            }
            Ok::<_, std::io::Error>(())
        })
        .map_err(|e| e.to_string());
    runtime.shutdown_background();
    result
}
