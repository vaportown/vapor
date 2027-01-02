// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use State::{Offline, Online, Unknown};

// [shepherd.disk]
#[test]
fn a_return_follows_a_lost_route_even_across_an_unreadable_sample() {
    let mut path = Path::default();
    for (at, state, since, last_online) in [
        (1, Unknown, 1, None),
        (2, Online, 2, None),
        (3, Unknown, 3, None),
        (4, Online, 4, None),
        (5, Offline, 5, None),
        (6, Offline, 5, None),
        (7, Unknown, 7, None),
        (8, Online, 8, Some(8)),
        (9, Online, 8, Some(8)),
        (10, Offline, 10, Some(8)),
        (11, Online, 11, Some(11)),
    ] {
        path.observe(state, at);
        assert_eq!(
            path.reading,
            Reading {
                state,
                since_secs: since,
                sampled_at_secs: at,
                last_online_secs: last_online,
            }
        );
    }
}

#[test]
fn either_address_family_can_supply_a_route() {
    for (v4, v6, expected) in [
        (Online, Unknown, Online),
        (Offline, Online, Online),
        (Offline, Unknown, Unknown),
        (Unknown, Unknown, Unknown),
        (Offline, Offline, Offline),
    ] {
        assert_eq!(combine(v4, v6), expected);
    }
}

// [shepherd.disk]
#[tokio::test(start_paused = true)]
async fn callers_share_a_check_until_it_expires_or_the_path_changes() {
    let network = Network::default();
    let check = |result| network.check(async move { result });
    network.set_route(Online);
    let (one, two) = tokio::join!(biased; check(true), check(false));
    assert_eq!((one, two), (Online, Online));
    tokio::time::advance(SHARE).await;
    assert_eq!(check(false).await, Unknown);
    assert_eq!(check(true).await, Unknown);
    network.set_route(Offline);
    assert_eq!(check(true).await, Offline);
    network.set_route(Online);
    assert_eq!(check(true).await, Online);
    network.set_route(Offline);
    network.set_route(Online);
    assert_eq!(check(false).await, Unknown);
}

#[tokio::test(start_paused = true)]
async fn a_timeout_or_a_route_change_during_tls_cannot_resume_a_session() {
    let network = Network::default();
    network.set_route(Online);
    assert_eq!(network.check(std::future::pending()).await, Unknown);
    tokio::time::advance(SHARE).await;
    let interrupted = async {
        network.set_route(Offline);
        network.set_route(Online);
        true
    };
    assert_eq!(network.check(interrupted).await, Unknown);
}

#[tokio::test(start_paused = true)]
async fn the_isolated_probe_preserves_an_offline_route_and_never_claims_a_handshake() {
    let network = Network::default();
    for (path, expected) in [(Offline, Offline), (Unknown, Unknown), (Online, Unknown)] {
        network.set_route(path);
        assert_eq!(network.codex().await, expected);
        assert_eq!(network.reading().state, path);
    }
}

#[tokio::test(start_paused = true)]
async fn a_local_proxy_can_reach_codex_without_a_default_route() {
    for path in [Offline, Unknown] {
        let network = Network::default();
        network.set_route(path);
        let proxy = Some("http://proxy.invalid:3128".parse().unwrap());
        assert_eq!(network.check(async { true }).await, path);
        assert_eq!(
            network.check_via(proxy.clone(), async { true }).await,
            Online
        );
        assert_eq!(network.check(async { true }).await, path);
        tokio::time::advance(SHARE).await;
        assert_eq!(
            network.check_via(proxy.clone(), async { false }).await,
            Unknown
        );
        tokio::time::advance(SHARE).await;
        let changed = async {
            network.set_route(Online);
            true
        };
        assert_eq!(network.check_via(proxy, changed).await, Unknown);
    }
}

#[tokio::test(start_paused = true)]
async fn a_saved_route_change_invalidates_the_last_handshake() {
    let network = Network::default();
    network.set_route(Online);
    let proxy = Some("http://proxy.invalid:3128".parse().unwrap());
    assert_eq!(network.check(async { true }).await, Online);
    assert_eq!(
        network.check_via(proxy.clone(), async { false }).await,
        Unknown
    );
    assert_eq!(network.check_via(proxy, async { true }).await, Unknown);
    assert_eq!(network.check(async { true }).await, Online);
}

#[tokio::test]
async fn a_proxy_accepting_a_tunnel_does_not_count_as_codex_returning() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", proxy.local_addr().unwrap())
        .parse()
        .unwrap();
    let request = codex_tls(Some(url));
    let accept = async {
        let (mut tcp, _) = timeout(DEADLINE, proxy.accept()).await.unwrap().unwrap();
        let expected = b"CONNECT chatgpt.com:443 HTTP/1.1\r\nHost: chatgpt.com:443\r\n\r\n";
        let mut frame = [0; 128];
        tcp.read_exact(&mut frame[..expected.len()]).await.unwrap();
        assert_eq!(&frame[..expected.len()], expected);
        tcp.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
        assert_eq!(tcp.read_u8().await.unwrap(), 22);
        // No TLS service beyond this proxy.
    };
    let (online, ()) = timeout(DEADLINE, async { tokio::join!(request, accept) })
        .await
        .unwrap();
    assert!(!online);
}
