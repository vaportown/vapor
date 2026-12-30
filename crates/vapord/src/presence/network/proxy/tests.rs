// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::presence::network::{DEADLINE, connect};
use crate::tls::turn_test;
use proptest::prelude::*;
use std::time::Duration;
use tokio::io::{DuplexStream, duplex};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::time::timeout;

const HOST: &str = "turn.test";
const OPEN: &str = "HTTP/1.1 200 Connection established\r\n\r\n";
// Only a broken check waits this long.
const LIMIT: Duration = Duration::from_secs(20);

/// Looks up variables in text such as `HTTPS_PROXY=http://proxy.test:3128;NO_PROXY=*`.
fn var(environment: &str) -> impl Fn(&str) -> Option<String> {
    move |name| {
        let mut set = environment.split(';').filter_map(|one| one.split_once('='));
        set.find_map(|(key, value)| (key == name).then(|| value.to_owned()))
    }
}

/// A route as text. [`Proxy`] doesn't implement `Debug`, which could show a password.
fn shown(route: Route) -> String {
    match route {
        Route::Direct => "direct".into(),
        Route::Unusable => "unusable".into(),
        Route::Proxy(proxy) => {
            let tls = if proxy.tls { "tls " } else { "" };
            let login = proxy.login.map(|login| format!(" {login}"));
            let login = login.unwrap_or_default();
            format!("{tls}{} {}{login}", proxy.host, proxy.port)
        }
    }
}

fn trusting() -> Arc<ClientConfig> {
    turn_test().1
}

/// Answers one request as a proxy would, then speaks TLS as `turn.test`.
async fn serve(mut socket: impl Stream, reply: &str, seen: oneshot::Sender<String>) {
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        request.push(socket.read_u8().await.unwrap());
    }
    let _ = seen.send(String::from_utf8(request).unwrap());
    // The check may hang up first.
    let _ = socket.write_all(reply.as_bytes()).await;
    let _ = socket.flush().await;
    let _ = turn_test().0.accept(socket).await;
}

/// Runs the check for `host` with a proxy on this machine that sends `reply`.
/// Returns the result and the request, if one reached the proxy.
async fn check(
    host: &str,
    reply: &'static str,
    trusted: Arc<ClientConfig>,
) -> (bool, Option<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (seen, mut request) = oneshot::channel();
    tokio::spawn(async move {
        let (socket, _) = timeout(LIMIT, listener.accept()).await.unwrap().unwrap();
        serve(socket, reply, seen).await;
    });
    let environment = format!("HTTPS_PROXY=http://user:pass@{address}");
    let verified = verify(host, var(&environment), trusted, connect);
    let verified = timeout(LIMIT, verified).await.unwrap();
    (verified.is_some(), request.try_recv().ok())
}

/// Runs the check with a connection in memory to the proxy at `address`.
async fn over(address: &str, near: DuplexStream) -> bool {
    let environment = format!("HTTPS_PROXY={address}");
    let connect = async |_: &str, _: u16| Some(Box::new(near) as Box<dyn Stream>);
    let verified = verify(HOST, var(&environment), trusting(), connect).await;
    verified.is_some()
}

// [settings.now]
#[tokio::test]
async fn the_check_reaches_the_host_through_the_proxy_in_the_environment() {
    let (verified, request) = check(HOST, OPEN, trusting()).await;
    assert!(verified);
    assert_eq!(
        request.unwrap(),
        "CONNECT turn.test:443 HTTP/1.1\r\nHost: turn.test:443\r\n\
         Proxy-Authorization: Basic dXNlcjpwYXNz\r\n\r\n"
    );
}

// [settings.now] A page from the proxy itself must never pass for the service.
#[tokio::test]
async fn a_tunnel_counts_only_with_a_trusted_certificate_for_the_host() {
    let release = vapor_tls::client_config().unwrap();
    assert!(!check(HOST, OPEN, release).await.0);
    assert!(!check("other.test", OPEN, trusting()).await.0);
}

#[tokio::test]
async fn a_refusal_opens_no_tunnel() {
    for reply in [
        "HTTP/1.1 407 Proxy Authentication Required\r\n\r\n",
        "HTTP/1.1 502 Bad Gateway\r\nX-Note: 200\r\n\r\n",
        "HTTP/1.1 204 No Content\r\n\r\n",
        "HTTP/1.1 2000 OK\r\n\r\n",
        "HTTP/1.1\t200 OK\r\n\r\n",
        "HTTP/1.1\r200 OK\r\n\r\n",
        "HTTP/1.9 200 OK\r\n\r\n",
        "\r\n\r\n",
    ] {
        assert!(!check(HOST, reply, trusting()).await.0, "{reply:?}");
    }
}

// [settings.now] A connection that Codex wouldn't use says nothing about its turn.
#[tokio::test]
async fn the_check_contacts_only_the_address_that_codex_would() {
    const PROXY: &str = "HTTPS_PROXY=http://a.test:1";
    for (environment, reply, address, online) in [
        ("", OPEN, Some("turn.test 443"), true),
        (PROXY, OPEN, Some("a.test 1"), true),
        (PROXY, "HTTP/1.0 200\r\n\r\n", Some("a.test 1"), true),
        (PROXY, "HTTP/1.1 503 Busy\r\n\r\n", Some("a.test 1"), false),
        ("ALL_PROXY=socks5://a.test:1", OPEN, None, false),
    ] {
        let mut contacted = None;
        let connect = async |host: &str, port: u16| {
            contacted = Some(format!("{host} {port}"));
            let (near, far) = duplex(MAX_REPLY);
            if host == HOST {
                tokio::spawn(async move { drop(turn_test().0.accept(far).await) });
            } else {
                tokio::spawn(serve(far, reply, oneshot::channel().0));
            }
            Some(Box::new(near) as Box<dyn Stream>)
        };
        let verified = verify(HOST, var(environment), trusting(), connect).await;
        assert_eq!(verified.is_some(), online, "{environment} {reply}");
        assert_eq!(contacted.as_deref(), address, "{environment} {reply}");
    }
}

// Without a limit, the check waits for more, and the paused clock jumps to the deadline.
#[tokio::test(start_paused = true)]
async fn an_endless_reply_ends_the_check() {
    let (near, mut far) = duplex(MAX_REPLY * 3);
    let endless = format!("HTTP/1.1 200 OK\r\nX-Note: {}", "x".repeat(MAX_REPLY));
    far.write_all(endless.as_bytes()).await.unwrap();
    let check = over("http://proxy.test:3128", near);
    assert_eq!(timeout(DEADLINE, check).await, Ok(false));
}

#[tokio::test]
async fn a_proxy_with_an_https_address_gets_tls() {
    let (near, far) = duplex(MAX_REPLY);
    let (seen, mut request) = oneshot::channel();
    let server = turn_test().0;
    tokio::spawn(async move { serve(server.accept(far).await.unwrap(), OPEN, seen).await });
    assert!(over("https://turn.test", near).await);
    assert_eq!(
        request.try_recv().unwrap(),
        "CONNECT turn.test:443 HTTP/1.1\r\nHost: turn.test:443\r\n\r\n"
    );
}

// The proxy has to prove its own name first. It could read the login otherwise.
#[tokio::test]
async fn a_proxy_with_another_certificate_gets_no_request() {
    let (near, far) = duplex(MAX_REPLY);
    let server = tokio::spawn(async move { turn_test().0.accept(far).await.is_ok() });
    assert!(!over("https://user:pass@other.test", near).await);
    assert!(!server.await.unwrap());
}

// [settings.now] These are the rules for Codex's own HTTPS requests.
#[test]
fn the_route_follows_the_environment_as_codex_does() {
    for (environment, expected) in [
        ("", "direct"),
        ("HTTPS_PROXY=http://a.test:1", "a.test 1"),
        ("https_proxy=http://a.test:1", "a.test 1"),
        ("ALL_PROXY=http://a.test:1", "a.test 1"),
        ("all_proxy=http://a.test:1", "a.test 1"),
        ("HTTP_PROXY=a.test:1;http_proxy=a.test:1", "direct"),
        // The upper-case name decides if it is set, even to nothing.
        ("HTTPS_PROXY=a.test:1;https_proxy=b.test:2", "a.test 1"),
        ("HTTPS_PROXY=;https_proxy=b.test:2", "direct"),
        ("HTTPS_PROXY=a.test:1;ALL_PROXY=b.test:2", "a.test 1"),
        ("HTTPS_PROXY=;ALL_PROXY=b.test:2", "b.test 2"),
        // An address can lack a port, or contain a user and a password.
        ("HTTPS_PROXY=http://a.test/", "a.test 80"),
        ("HTTPS_PROXY=https://a.test", "tls a.test 443"),
        ("HTTPS_PROXY=http://[::1]:1", "::1 1"),
        ("HTTPS_PROXY=http://u@a.test:1", "a.test 1 dTo="),
        ("HTTPS_PROXY=http://u:p%40@a.test:1", "a.test 1 dTpwQA=="),
        // The first @ ends the login, and the rest has to be an address.
        ("HTTPS_PROXY=http://u:p@b@a.test:1", "a.test 1 dTpw"),
        ("HTTPS_PROXY=http://u:p[@b]@a.test:1", "direct"),
        // Nothing is known behind a SOCKS proxy. What is no address at all is ignored.
        ("HTTPS_PROXY=socks4://a.test;ALL_PROXY=b.test", "unusable"),
        ("HTTPS_PROXY=socks4a://a.test:1", "unusable"),
        ("ALL_PROXY=socks5://a.test:1", "unusable"),
        ("ALL_PROXY=socks5h://a.test:1", "unusable"),
        ("HTTPS_PROXY=a.test:1;ALL_PROXY=socks5://b.test", "a.test 1"),
        ("HTTPS_PROXY=ftp://a.test:1", "direct"),
        ("HTTPS_PROXY=a proxy;ALL_PROXY=b.test:2", "b.test 2"),
        ("HTTPS_PROXY=a.test:1;NO_PROXY=localhost, .Test", "direct"),
        ("HTTPS_PROXY=a.test:1;no_proxy=turn.test", "direct"),
        ("HTTPS_PROXY=a.test:1;no_proxy=urn.test", "a.test 1"),
        ("HTTPS_PROXY=a.test:1;NO_PROXY=;no_proxy=*", "a.test 1"),
    ] {
        let route = Route::find(HOST, var(environment));
        assert_eq!(shown(route), expected, "{environment}");
    }
}

proptest! {
    #[test]
    fn an_exception_covers_a_domain_and_everything_below_it(
        parts in prop::collection::vec(
            prop::sample::select(vec!["turn", "test", "TEST", "t", ".", ",", " ", "*"]),
            0..10,
        ),
    ) {
        let list = parts.concat();
        let covered = list.split(',').map(str::trim).any(|entry| {
            let entry = entry.to_ascii_lowercase();
            ["*", "turn.test", ".turn.test", "test", ".test"].contains(&entry.as_str())
        });
        prop_assert_eq!(exempt(&list, HOST), covered, "{}", list);
    }

    #[test]
    fn any_text_in_the_environment_yields_a_route(proxy in ".*", exceptions in ".*") {
        Route::find(HOST, |name| Some(match name {
            "NO_PROXY" => exceptions.clone(),
            _ => proxy.clone(),
        }));
    }
}
