// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A route can lead to a captive portal. A waiting Codex session needs a
//! separate check against its subscription host before an interruption.

mod proxy;

use crate::DaemonState;
use crate::tls::Stream;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, Ipv6Addr, UdpSocket};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::time::{Instant, timeout};
use vapor_proto::network::{Reading, State};
use vapor_store::locks::Mutex as StdMutex;

const PERIOD: Duration = Duration::from_secs(5);
const SHARE: Duration = Duration::from_secs(5);
const DEADLINE: Duration = Duration::from_secs(4);

#[derive(Default)]
pub(crate) struct Network {
    path: StdMutex<Path>,
    codex: Mutex<Option<Check>>,
}

#[derive(Clone, Copy, Default)]
struct Path {
    reading: Reading,
    lost: bool,
    revision: u64,
}

impl Path {
    fn observe(&mut self, state: State, at: u64) {
        let reading = &mut self.reading;
        if reading.sampled_at_secs == 0 || reading.state != state {
            self.revision += 1;
            reading.state = state;
            reading.since_secs = at;
        }
        reading.sampled_at_secs = at;
        if state == State::Offline {
            self.lost = true;
        } else if state == State::Online && self.lost {
            reading.last_online_secs = Some(at);
            self.lost = false;
        }
    }
}

struct Check {
    revision: u64,
    at: Instant,
    wall_secs: u64,
    state: State,
}

impl Network {
    fn sample(&self) -> Path {
        let mut path = self.path.lock().unwrap_or_else(|e| e.into_inner());
        // Refresh on demand after sleep. A test supplies its own route.
        let at = DaemonState::now_secs();
        if !vapor_os::secrets::TEST_BUILD && path.reading.sampled_at_secs != at {
            path.observe(route(), at);
        }
        *path
    }

    pub(crate) fn reading(&self) -> Reading {
        self.sample().reading
    }

    pub(super) async fn codex(&self) -> State {
        self.check(codex_tls()).await
    }

    #[cfg(test)]
    pub(crate) fn set_route(&self, state: State) {
        self.path
            .lock()
            .unwrap()
            .observe(state, DaemonState::now_secs());
    }

    // A burst of sessions on one host shares one handshake. Neither changes
    // to the route nor a wake from sleep may reuse an earlier success.
    async fn check(&self, verify: impl Future<Output = bool>) -> State {
        let mut last = self.codex.lock().await;
        let path = self.sample();
        if path.reading.state != State::Online {
            return path.reading.state;
        }
        let wall_secs = path.reading.sampled_at_secs;
        if let Some(check) = last.as_ref()
            && check.revision == path.revision
            && check.at.elapsed() < SHARE
            && wall_secs.abs_diff(check.wall_secs) < SHARE.as_secs()
        {
            return check.state;
        }
        // Cancellation or timeout consumes this attempt too.
        let check = last.insert(Check {
            revision: path.revision,
            at: Instant::now(),
            wall_secs,
            state: State::Unknown,
        });
        if matches!(timeout(DEADLINE, verify).await, Ok(true)) {
            let after = self.sample();
            if after.revision == path.revision
                && after.reading.sampled_at_secs.abs_diff(wall_secs) <= DEADLINE.as_secs()
            {
                check.state = State::Online;
            }
        }
        check.state
    }
}

pub(crate) async fn watch(state: DaemonState) {
    loop {
        state.network().reading();
        tokio::time::sleep(PERIOD).await;
    }
}

// A UDP connect asks the kernel for a route. Both addresses are reserved
// for documentation. No DNS lookup, packet, or interface name is needed.
fn route() -> State {
    let v4 = via(Ipv4Addr::UNSPECIFIED, Ipv4Addr::new(192, 0, 2, 1));
    if v4 == State::Online {
        return State::Online;
    }
    let v6 = via(
        Ipv6Addr::UNSPECIFIED,
        Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1),
    );
    combine(v4, v6)
}

fn via<I: Into<std::net::IpAddr>>(local: I, remote: I) -> State {
    let Ok(socket) = UdpSocket::bind((local.into(), 0)) else {
        return State::Unknown;
    };
    match socket
        .connect((remote.into(), 443))
        .map_err(|err| err.kind())
    {
        Ok(()) => State::Online,
        Err(
            ErrorKind::NetworkUnreachable
            | ErrorKind::HostUnreachable
            | ErrorKind::NetworkDown
            | ErrorKind::AddrNotAvailable,
        ) => State::Offline,
        Err(_) => State::Unknown,
    }
}

fn combine(v4: State, v6: State) -> State {
    match (v4, v6) {
        (State::Online, _) | (_, State::Online) => State::Online,
        (State::Offline, State::Offline) => State::Offline,
        _ => State::Unknown,
    }
}

// Verify the certificate for the fixed host, then close without an HTTP request to it.
async fn codex_tls() -> bool {
    const HOST: &str = "chatgpt.com";
    if vapor_os::secrets::TEST_BUILD {
        return false;
    }
    let Ok(trusted) = vapor_tls::client_config() else {
        return false;
    };
    let var = |name: &str| std::env::var(name).ok();
    proxy::verify(HOST, var, trusted, connect).await.is_some()
}

async fn connect(host: &str, port: u16) -> Option<Box<dyn Stream>> {
    let socket = TcpStream::connect((host, port)).await.ok()?;
    Some(Box::new(socket))
}

#[cfg(test)]
mod tests;
