// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use axum::serve::Listener;
use std::io;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, UnixListener};

use super::Peer;

/// Only the accepted transport varies. Both listeners keep Axum's native retry
/// policy. Each accepted connection carries what is known of its peer: the two
/// addresses of a TCP connection, or the process on the other end of the socket.
pub(super) enum ApiListener {
    Tcp(TcpListener),
    Unix(UnixListener),
}

pub(super) trait ApiStream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> ApiStream for T {}

impl Listener for ApiListener {
    type Io = Box<dyn ApiStream>;
    type Addr = Peer;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self {
            Self::Tcp(listener) => {
                let (stream, client) = Listener::accept(listener).await;
                let peer = match stream.local_addr() {
                    Ok(server) => Peer::Tcp { server, client },
                    Err(_) => Peer::Unknown,
                };
                (Box::new(stream), peer)
            }
            Self::Unix(listener) => {
                let (stream, _) = Listener::accept(listener).await;
                let peer = stream
                    .peer_cred()
                    .ok()
                    .and_then(|cred| cred.pid())
                    .and_then(|pid| u32::try_from(pid).ok())
                    .map_or(Peer::Unknown, Peer::Process);
                (Box::new(stream), peer)
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        match self {
            Self::Tcp(listener) => listener.local_addr().map(|server| Peer::Tcp {
                server,
                client: server,
            }),
            Self::Unix(listener) => listener.local_addr().map(|_| Peer::Unknown),
        }
    }
}

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, ApiListener>> for Peer {
    fn connect_info(stream: axum::serve::IncomingStream<'_, ApiListener>) -> Self {
        *stream.remote_addr()
    }
}
