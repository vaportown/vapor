// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::local_reply::{Listener, endpoint, socket_name};
use crate::peer::{loopback_client_pid, owns_loopback_connection, parent_pid};
use std::process::{Stdio, id};
use tokio::net::{TcpListener, TcpStream};

fn address(owner: u32, letter: &str) -> std::path::PathBuf {
    endpoint(&socket_name(owner, &letter.repeat(24))).unwrap()
}

#[tokio::test]
async fn one_child_and_one_parent_own_opposite_loopback_endpoints() {
    const CONTROL: &str = "VAPOR_TEST_WINDOWS_PIPE";
    const LIMIT: Duration = Duration::from_secs(10);
    if let Ok(input) = std::env::var(CONTROL) {
        let (socket, parent) = input.split_once('/').unwrap();
        let parent: u32 = parent.parse().unwrap();
        let mut control = timeout(LIMIT, TcpStream::connect(socket))
            .await
            .unwrap()
            .unwrap();
        let me = control.local_addr().unwrap();
        let peer = control.peer_addr().unwrap();
        assert_eq!(parent_pid(id()), Some(parent));
        assert_eq!(loopback_client_pid(peer, me), Some(id()));
        assert!(owns_loopback_connection(parent, peer, me));
        assert!(!owns_loopback_connection(parent, me, peer));
        assert_eq!(timeout(LIMIT, control.read_u8()).await.unwrap().unwrap(), 1);
        let reply = receive(&address(parent, "a"), 4).await.unwrap();
        assert_eq!(reply, b"test");
        std::process::exit(42);
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let service = listener.local_addr().unwrap();
    let path = address(id(), "a");
    let server = Listener::bind(&path).unwrap();
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--test-threads=1",
        ])
        .env(CONTROL, format!("{service}/{}", id()))
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = child.id().unwrap();
    let (mut client, peer) = timeout(LIMIT, listener.accept()).await.unwrap().unwrap();
    let birth = process_birth(pid).unwrap();
    // A client that opens then closes before the first accept must not
    // terminate the listener for the legitimate child waiting below. Only a
    // new instance is open to clients before the server accepts.
    drop(
        ClientOptions::new()
            .open(pipe_name(&path).unwrap().0)
            .unwrap(),
    );
    server
        .reply(pid, &birth, || panic!("unrelated client"))
        .await
        .unwrap();
    assert_eq!(loopback_client_pid(service, peer), Some(pid));
    assert!(owns_loopback_connection(pid, peer, service));
    assert!(owns_loopback_connection(id(), service, peer));
    assert!(!owns_loopback_connection(pid, service, peer));
    assert!(!owns_loopback_connection(id(), peer, service));
    assert_eq!(descends_from(pid, &[id()]), Some(true));
    assert_eq!(descends_from(id(), &[pid]), Some(false));
    // Even the owner process cannot ask on behalf of a child that is waiting.
    let (sent, denied) = tokio::join!(
        server.reply(pid, &birth, || panic!("unrelated client")),
        receive(&path, 4)
    );
    sent.unwrap();
    assert!(denied.unwrap().is_empty());
    timeout(LIMIT, client.write_u8(1)).await.unwrap().unwrap();
    server
        .reply(pid, &birth, || Some(b"test".to_vec()))
        .await
        .unwrap();
    assert_eq!(
        timeout(LIMIT, child.wait()).await.unwrap().unwrap().code(),
        Some(42)
    );
    assert!(process_birth(pid).is_none());
    assert_eq!(crate::process::is_alive(pid), Some(false));
    let (sent, denied) = tokio::join!(
        server.reply(pid, &birth, || panic!("expired child")),
        receive(&path, 4)
    );
    sent.unwrap();
    assert!(denied.unwrap().is_empty());
}

#[tokio::test]
async fn only_a_bounded_reply_from_the_live_wrapper_is_accepted() {
    let path = address(id(), "b");
    let server = Listener::bind(&path).unwrap();
    assert!(Listener::bind(&path).is_err());
    assert!(Listener::bind(&address(id() + 1, "b")).is_err());
    assert!(endpoint("wrong").is_none());
    let birth = process_birth(id()).unwrap();
    let (sent, denied) = tokio::join!(
        server.reply(id(), "stale", || panic!("stale client")),
        receive(&path, 4)
    );
    sent.unwrap();
    assert!(denied.unwrap().is_empty());
    let (sent, wrong) = tokio::join!(
        server.reply(id(), &birth, || Some(vec![1; 5])),
        receive(&path, 4)
    );
    sent.unwrap();
    assert_eq!(wrong.unwrap_err().kind(), io::ErrorKind::InvalidData);
    let (sent, fresh) = tokio::join!(
        server.reply(id(), &birth, || Some(vec![1; 4])),
        receive(&path, 4)
    );
    sent.unwrap();
    assert_eq!(fresh.unwrap(), [1; 4]);
}

#[tokio::test]
async fn mismatched_server_and_extra_data_never_trigger_a_credential_fallback() {
    for name in [address(id() + 1, "c"), address(id(), "d")] {
        let (pipe, owner) = pipe_name(&name).unwrap();
        let mut listener = crate::private_file::windows::security::reply_pipe(&pipe).unwrap();
        let rogue = async {
            timeout(Duration::from_secs(5), listener.connect())
                .await
                .unwrap()
                .unwrap();
            if owner == id() {
                listener.write_all(&[0, 1, 12, 13]).await.unwrap();
                assert_eq!(listener.read_u8().await.unwrap(), ACK);
            }
        };
        let (_, result) = timeout(Duration::from_secs(6), async {
            tokio::join!(rogue, receive(&name, 4))
        })
        .await
        .unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}

#[tokio::test]
async fn disconnect_before_ack_does_not_poison_the_next_client() {
    let path = address(id(), "e");
    let server = Listener::bind(&path).unwrap();
    let birth = process_birth(id()).unwrap();
    let early = async {
        let mut client = ClientOptions::new()
            .open(pipe_name(&path).unwrap().0)
            .unwrap();
        assert_eq!(client.read_u16().await.unwrap(), 4);
        let mut bytes = [0; 4];
        client.read_exact(&mut bytes).await.unwrap();
        assert_eq!(bytes, *b"lost");
        drop(client);
    };
    let (result, _) = timeout(Duration::from_secs(6), async {
        tokio::join!(server.reply(id(), &birth, || Some(b"lost".to_vec())), early)
    })
    .await
    .unwrap();
    result.unwrap();
    let (result, fresh) = tokio::join!(
        server.reply(id(), &birth, || Some(b"next".to_vec())),
        receive(&path, 4)
    );
    result.unwrap();
    assert_eq!(fresh.unwrap(), b"next");
}
