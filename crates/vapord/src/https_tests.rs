// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};

// [missions.reads-only]
#[test]
fn proxy_selection_is_specific_to_https_and_honors_exclusions() {
    let mut env = BTreeMap::new();
    assert_eq!(select(CODEX, &env), Ok(None));
    env.insert("HTTP_PROXY".into(), "http://other.invalid".into());
    assert_eq!(select(CODEX, &env), Ok(None));
    env.insert("ALL_PROXY".into(), "socks5h://fallback.invalid:1080".into());
    let proxy = |s: &str| Some(s.parse::<Uri>().unwrap());
    assert_eq!(
        select(CODEX, &env).unwrap(),
        proxy("socks5h://fallback.invalid:1080")
    );
    env.insert("HTTPS_PROXY".into(), "https://upper.invalid:3128".into());
    assert_eq!(
        select(CODEX, &env).unwrap(),
        proxy("https://upper.invalid:3128")
    );
    env.insert("https_proxy".into(), "http://lower.invalid:8123".into());
    for (host, exclusion) in [
        (CODEX, "*"),
        (CODEX, "other.invalid, .CHATGPT.com"),
        (CODEX, "chatgpt.com:443"),
        ("sub.example.com", "*.example.com"),
        ("sub.example.com.", "example.com."),
        ("1.2.3.4", "1.2.3.0/24"),
        ("1.2.3.4", "*"),
        ("[2001:db8::1]", "[2001:db8::1]:443"),
    ] {
        env.insert("no_proxy".into(), exclusion.into());
        assert_eq!(select(host, &env), Ok(None), "{host} {exclusion}");
    }
    for exclusion in [
        "chatgpt.com:444",
        "gpt.com",
        "chatgpt.com.invalid",
        "*.CHATGPT.com",
        "*.chatgpt.com.:443",
    ] {
        env.insert("no_proxy".into(), exclusion.into());
        assert_eq!(
            select(CODEX, &env).unwrap(),
            proxy("http://lower.invalid:8123")
        );
    }
    env.insert("https_proxy".into(), "unexpected://proxy.invalid".into());
    assert_eq!(select(CODEX, &env), Err(SETTINGS));
}

async fn proxy(scheme: &str) -> (TcpListener, Uri) {
    let service = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("{scheme}://{}", service.local_addr().unwrap())
        .parse()
        .unwrap();
    (service, url)
}

// [missions.reads-only] The listener never connects outside this test.
#[tokio::test]
async fn connect_names_only_the_selected_address_or_the_fixed_codex_host() {
    for (pinned, expected) in [
        (None, "chatgpt.com:443"),
        (Some("1.2.3.4:443".parse().unwrap()), "1.2.3.4:443"),
        (
            Some("[2001:db8::1]:443".parse().unwrap()),
            "[2001:db8::1]:443",
        ),
    ] {
        for status in [200, 301, 403, 407] {
            let (listener, url) = proxy("http").await;
            let test = async {
                let request = connect(pinned, Some(url));
                let server = async {
                    let (mut tcp, _) = timeout(Duration::from_secs(2), listener.accept())
                        .await
                        .unwrap()
                        .unwrap();
                    let headers =
                        format!("CONNECT {expected} HTTP/1.1\r\nHost: {expected}\r\n\r\n");
                    let mut bytes = vec![0; headers.len()];
                    tcp.read_exact(&mut bytes).await.unwrap();
                    assert_eq!(bytes, headers.as_bytes());
                    tcp.write_all(format!("HTTP/1.1 {status} Test\r\n\r\n").as_bytes())
                        .await
                        .unwrap();
                };
                let (result, ()) = tokio::join!(request, server);
                assert_eq!(result.is_ok(), status == 200);
                if let Err(reason) = result {
                    assert_eq!(reason, UNREACHABLE);
                }
            };
            timeout(Duration::from_secs(2), test).await.unwrap();
        }
    }
}

// [missions.reads-only]
#[tokio::test]
async fn socks_cannot_resolve_a_mission_hostname_twice() {
    for scheme in ["socks5", "socks5h"] {
        let (listener, url) = proxy(scheme).await;
        let address = "1.2.3.4:443".parse().unwrap();
        let test = async {
            let request = connect(Some(address), Some(url));
            let server = async {
                let (mut tcp, _) = timeout(Duration::from_secs(2), listener.accept())
                    .await
                    .unwrap()
                    .unwrap();
                let mut greeting = [0; 3];
                tcp.read_exact(&mut greeting).await.unwrap();
                assert_eq!(greeting, [5, 1, 0]);
                tcp.write_all(&[5, 0]).await.unwrap();
                let mut target = [0; 10];
                tcp.read_exact(&mut target).await.unwrap();
                assert_eq!(target, [5, 1, 0, 1, 1, 2, 3, 4, 1, 187]);
                tcp.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
                    .await
                    .unwrap();
            };
            let (result, ()) = tokio::join!(request, server);
            assert!(result.is_ok());
        };
        timeout(Duration::from_secs(2), test).await.unwrap();
    }
}
