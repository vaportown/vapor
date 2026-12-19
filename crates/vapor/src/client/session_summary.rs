// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{CONNECT_TIMEOUT, DaemonEndpoint, actor_io_timeout, http_request_async_with_auth};

/// Only the calling session can make this request. Keep the same scope on
/// older hosts by returning the error without a separate health request.
// spec[impl summary.turn.automatic]
pub(crate) async fn check() -> Result<Vec<u8>, String> {
    let endpoint = super::local_endpoint()?;
    if endpoint.is_tls() {
        return Err("Run this check on the session’s host.".into());
    }
    let access = super::session_access::for_delivery(&endpoint).await?;
    request(&endpoint, access.as_str()).await
}

async fn request(endpoint: &DaemonEndpoint, access: &str) -> Result<Vec<u8>, String> {
    let path = "/v1/history/auto-summaries/check";
    let response = http_request_async_with_auth(
        endpoint,
        "GET",
        path,
        None,
        Some(access),
        CONNECT_TIMEOUT,
        actor_io_timeout("GET", path),
    )
    .await?;
    match response.status {
        200 => Ok(response.body),
        401 | 403 => Err("Resume the Vapor session on this host to check its summaries.".into()),
        404 => Err("This host does not offer session summary checks. Ask the person to check the host version.".into()),
        _ => Err("The host could not check this session’s summaries.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::accept_tcp_bounded;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    // spec[verify summary.turn.automatic]
    #[tokio::test]
    async fn an_older_host_receives_only_the_session_summary_check() {
        for (status, message) in [
            ("404 Not Found", "host version"),
            ("401 Unauthorized", "Resume"),
            ("403 Forbidden", "Resume"),
            ("503 Service Unavailable", "could not check"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let endpoint = DaemonEndpoint::parse(&url).unwrap();
            let call = request(&endpoint, "fixture-session");
            let serve = async {
                let mut stream = accept_tcp_bounded(&listener).await;
                let mut headers = Vec::new();
                while !headers.ends_with(b"\r\n\r\n") {
                    headers.push(stream.read_u8().await.unwrap());
                }
                let headers = String::from_utf8(headers).unwrap();
                assert!(headers.starts_with("GET /v1/history/auto-summaries/check HTTP/1.1\r\n"));
                assert_eq!(
                    headers
                        .lines()
                        .filter(|h| h.starts_with("Authorization:"))
                        .collect::<Vec<_>>(),
                    ["Authorization: Bearer fixture-session"]
                );
                assert!(
                    !headers
                        .to_ascii_lowercase()
                        .contains("vapor-acting-session")
                );
                let reply =
                    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                stream.write_all(reply.as_bytes()).await.unwrap();
                drop(stream);
                accept_tcp_bounded(&listener).await;
            };
            tokio::select! {
                biased;
                () = serve => panic!("unexpected second request for a session check"),
                result = call => assert!(result.unwrap_err().contains(message)),
            }
        }
    }
}
