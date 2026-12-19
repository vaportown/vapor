// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Browser authorization with a one-use PKCE verifier. The loopback listener
//! exists for one login only. No browser session or password enters the CLI.

use super::{api::Router, loopback};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::FutureExt;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, Response, StatusCode, body::Bytes, header};
use ring::{
    digest::{SHA256, digest},
    rand::{SecureRandom, SystemRandom},
};
use std::{convert::Infallible, net::Ipv4Addr, process::Stdio, sync::Mutex, time::Duration};
use tokio::{
    net::TcpListener,
    process::{Child, Command},
    time::{Instant, timeout, timeout_at},
};
use vapor_os::{paths::Platform, secrets::openrouter::Login};
use zeroize::Zeroizing;

const FAILED: &str = "Could not start the OpenRouter sign-in. Try again from a personal terminal.";
const CANCELLED: &str = "OpenRouter sign-in stopped. Run vapor opencode login to try again.";
const RECEIVED: &str = "<!doctype html><meta charset=utf-8><title>Vapor</title><script>history.replaceState(null,'','/')</script><body style='color-scheme:light dark;font:18px system-ui;margin:12%'><h1>Return to Vapor</h1>Check the connection in your terminal. You can close this tab.</body>";

pub(super) fn random<const N: usize>() -> Result<[u8; N], &'static str> {
    let mut bytes = [0; N];
    SystemRandom::new().fill(&mut bytes).map_err(|_| FAILED)?;
    Ok(bytes)
}

struct Attempt {
    host: String,
    path: String,
    state: String,
    verifier: Zeroizing<String>,
}

impl Attempt {
    fn new(port: u16) -> Result<Self, &'static str> {
        Ok(Self {
            host: format!("localhost:{port}"),
            path: format!(
                "/vapor/openrouter/{}",
                URL_SAFE_NO_PAD.encode(random::<16>()?)
            ),
            state: URL_SAFE_NO_PAD.encode(random::<32>()?),
            verifier: Zeroizing::new(URL_SAFE_NO_PAD.encode(random::<32>()?)),
        })
    }

    fn url(&self) -> String {
        let challenge = URL_SAFE_NO_PAD.encode(digest(&SHA256, self.verifier.as_bytes()));
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair(
                "callback_url",
                &format!("http://{}{}", self.host, self.path),
            )
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &self.state)
            .append_pair("key_label", "Vapor")
            .finish();
        format!("https://openrouter.ai/auth?{query}")
    }

    fn response<B>(&self, request: &Request<B>) -> Option<Result<Zeroizing<String>, &'static str>> {
        if request.method() != Method::GET
            || request.uri().authority().is_some()
            || request.uri().path() != self.path
            || request.headers().get_all(header::HOST).iter().count() != 1
            || request.headers()[header::HOST].as_bytes() != self.host.as_bytes()
        {
            return None;
        }
        let query = request.uri().query()?;
        if query.len() > 4096 {
            return None;
        }
        let (mut code, mut state, mut denied) = (None, None, false);
        for (key, value) in form_urlencoded::parse(query.as_bytes()) {
            match key.as_ref() {
                "state" if state.is_none() => state = Some(value),
                "code"
                    if code.is_none()
                        && !value.is_empty()
                        && value.len() <= 2048
                        && value.bytes().all(|b| b.is_ascii_graphic()) =>
                {
                    code = Some(Zeroizing::new(value.into_owned()))
                }
                "error" if !denied => denied = true,
                "error_description" => (),
                _ => return None,
            }
        }
        if denied && code.is_none() {
            return Some(Err(CANCELLED));
        }
        if !denied && state.as_deref() == Some(self.state.as_str()) {
            return code.map(Ok);
        }
        None
    }

    async fn receive(&self, listener: TcpListener) -> Result<Zeroizing<String>, &'static str> {
        let answer = Mutex::new(None);
        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            let (stream, peer) = timeout_at(deadline, listener.accept())
                .await
                .map_err(|_| CANCELLED)?
                .map_err(|_| FAILED)?;
            if !peer.ip().is_loopback() {
                continue;
            }
            let serve =
                |request| {
                    let mut slot = answer.lock().expect("authorization result");
                    let accepted = slot.is_none()
                        && self.response(&request).is_some_and(|result| {
                            *slot = Some(result);
                            true
                        });
                    let (status, message) = if accepted {
                        (StatusCode::OK, RECEIVED)
                    } else {
                        (
                            StatusCode::BAD_REQUEST,
                            "Return to the original sign-in page.",
                        )
                    };
                    let response = Response::builder()
                    .status(status)
                    .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                    .header(header::CACHE_CONTROL, "no-store")
                    .header("referrer-policy", "no-referrer")
                    .header("content-security-policy", concat!(
                        "default-src 'none'; style-src 'unsafe-inline'; ",
                        "script-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'"
                    ))
                    .header(header::CONNECTION, "close")
                    .body(Full::new(Bytes::from_static(message.as_bytes())).boxed_unsync())
                    .expect("constant browser response");
                    std::future::ready(Ok::<_, Infallible>(response)).boxed()
                };
            let _ = timeout(
                Duration::from_secs(2),
                loopback::serve(stream, 16 * 1024, &serve),
            )
            .await;
            if let Some(result) = answer.lock().expect("authorization result").take() {
                return result;
            }
        }
    }
}

fn launch(url: &str) -> Result<Child, &'static str> {
    let opener = match Platform::current() {
        Platform::MacOs => "/usr/bin/open",
        Platform::Linux => "/usr/bin/xdg-open",
        _ => return Err(FAILED),
    };
    Command::new(opener)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| FAILED)
}

pub(super) async fn connect(router: Router) -> Result<Login, &'static str> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|_| FAILED)?;
    let flow = Attempt::new(listener.local_addr().map_err(|_| FAILED)?.port())?;
    eprintln!(
        "Approve Vapor in your browser. Check that OpenRouter shows {}.\nReturn here to finish. Press Ctrl+C to cancel.",
        flow.host
    );
    let mut browser = launch(&flow.url())?;
    let receive = flow.receive(listener);
    tokio::pin!(receive);
    let code = tokio::select! {
        result = &mut receive => result?,
        status = browser.wait() => {
            if !status.is_ok_and(|s| s.success()) {
                return Err(FAILED);
            }
            receive.await?
        }
    };
    #[derive(serde::Serialize)]
    struct Exchange<'a> {
        code: &'a str,
        code_verifier: &'a str,
        code_challenge_method: &'static str,
    }
    let body = Zeroizing::new(
        serde_json::to_vec(&Exchange {
            code: &code,
            code_verifier: &flow.verifier,
            code_challenge_method: "S256",
        })
        .map_err(|_| FAILED)?,
    );
    let id = format!("{:032x}", u128::from_ne_bytes(random()?));
    let login = router.exchange(body, &id).await?;
    router.usage(&login).await?;
    Ok(login)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorization_is_bound_to_this_listener_and_one_state() {
        let attempt = Attempt::new(1299).unwrap();
        let url = attempt.url();
        assert!(url.starts_with("https://openrouter.ai/auth?"));
        assert!(!url.contains(attempt.verifier.as_str()));
        assert!(url.contains("code_challenge_method=S256"));
        assert_ne!(Attempt::new(1299).unwrap().state, attempt.state);
        let request = |path: &str, host: &str, query: &str| {
            Request::get(format!("{path}?{query}"))
                .header("host", host)
                .body(())
                .unwrap()
        };
        let query = format!("code=synthetic&state={}", attempt.state);
        let valid = request(&attempt.path, &attempt.host, &query);
        assert_eq!(
            attempt.response(&valid).unwrap().unwrap().as_str(),
            "synthetic"
        );
        assert!(
            attempt
                .response(&request("/", &attempt.host, &query))
                .is_none()
        );
        assert!(
            attempt
                .response(&request(&attempt.path, "other", &query))
                .is_none()
        );
        for query in [
            "code=synthetic",
            "code=a&code=b",
            "code=c&state=wrong",
            &format!("{query}&code=d"),
            &format!("{query}&%73tate=duplicate"),
            &format!("{query}&error=denied"),
            &format!("{query}&other=y"),
        ] {
            assert!(
                attempt
                    .response(&request(&attempt.path, &attempt.host, query))
                    .is_none()
            );
        }
        let mut duplicate = valid;
        duplicate
            .headers_mut()
            .append(header::HOST, "other".parse().unwrap());
        assert!(attempt.response(&duplicate).is_none());
        assert!(
            attempt
                .response(&request(
                    &attempt.path,
                    &attempt.host,
                    "error=access_denied"
                ))
                .unwrap()
                .is_err()
        );
    }

    #[tokio::test]
    async fn callback_ignores_stray_connections_then_closes_without_echoing_the_code() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let attempt = Attempt::new(address.port()).unwrap();
        let send = |query: String| {
            let request = format!(
                "GET {}?{query} HTTP/1.1\r\nHost: {}\r\n\r\n",
                attempt.path, attempt.host
            );
            async move {
                let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
                stream.write_all(request.as_bytes()).await.unwrap();
                let mut result = String::new();
                stream.read_to_string(&mut result).await.unwrap();
                assert!(!result.contains("test-grant") && !result.contains("wrong"));
                assert!(result.to_lowercase().contains("cache-control: no-store"));
                result
            }
        };
        let (answer, _) = tokio::join!(attempt.receive(listener), async {
            assert!(
                send("code=ignored&state=wrong".into())
                    .await
                    .starts_with("HTTP/1.1 400")
            );
            assert!(
                send(format!("code=test-grant&state={}", attempt.state))
                    .await
                    .starts_with("HTTP/1.1 200")
            );
        });
        assert_eq!(answer.unwrap().as_str(), "test-grant");
    }
}
