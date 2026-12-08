//! Arbitrary and mutated server bytes into the TURN client over UDP, TCP, and TLS.
//! Nothing a server sends may panic the client or grow its memory without bound.
//!
//! The cases start from what the loopback TURN server sends during a real
//! allocation, then cut, splice, and corrupt it, or replace it with random bytes.
//! Over TLS the bytes arrive two ways: as raw records, and as plaintext inside a
//! valid session, so the TURN parser behind the TLS layer sees them too. A counting
//! allocator measures the bytes each case holds live on its own thread.
//!
//! Off Apple platforms this runs in its own CI step (`scripts/check-view-peers.sh`),
//! outside the timed workspace run.

#![cfg(any(target_vendor = "apple", feature = "peer-sim"))]

mod sim;

use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed, TestRunner};
use sim::{Packet, TurnStandIn, Wire, addr};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::io::{Read, Write};
use std::time::{Duration, Instant};
use vapor_view::turn::{Relay, RelayServer, RelayState, RelayTransport};

// ---- A per-thread count of live heap bytes ---------------------------------------

struct Counting;

thread_local! {
    static LIVE: Cell<i64> = const { Cell::new(0) };
    static PEAK: Cell<i64> = const { Cell::new(0) };
}

fn count(delta: i64) {
    let _ = LIVE.try_with(|live| {
        let now = live.get() + delta;
        live.set(now);
        let _ = PEAK.try_with(|peak| peak.set(peak.get().max(now)));
    });
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            count(layout.size() as i64);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        count(-(layout.size() as i64));
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let out = unsafe { System.realloc(ptr, layout, new_size) };
        if !out.is_null() {
            count(new_size as i64 - layout.size() as i64);
        }
        out
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Start measuring: the peak restarts at the bytes live now, which it returns.
fn mark() -> i64 {
    let live = LIVE.with(Cell::get);
    PEAK.with(|peak| peak.set(live));
    live
}

fn peak() -> i64 {
    PEAK.with(Cell::get)
}

/// The most a client may hold above its starting point while a case runs.
const MAX_GROWTH: i64 = 2 * 1024 * 1024;

// ---- Recording a real allocation -------------------------------------------------

fn server(transport: RelayTransport) -> RelayServer {
    sim::relay_servers()
        .into_iter()
        .find(|s| s.transport == transport)
        .unwrap()
}

fn relay(transport: RelayTransport) -> Relay {
    Relay::new(
        server(transport),
        &sim::credentials(),
        addr(sim::VIEWER_IP, 6000),
        sim::origin(),
        Some(sim::tls_client()),
    )
    .unwrap()
}

/// Every chunk the loopback server sends while a relay allocates and asks for a
/// permission: the starting material for mutations.
fn record(transport: RelayTransport) -> Vec<Vec<u8>> {
    let mut relay = relay(transport);
    let mut turn = TurnStandIn::new();
    let wire = if transport == RelayTransport::Udp {
        Wire::Udp
    } else {
        Wire::Tcp
    };
    let mut now = sim::origin();
    let mut chunks = Vec::new();
    let mut permitted = false;
    for _ in 0..200 {
        while let Some(bytes) = relay.poll_transmit(now) {
            let packet = Packet {
                wire,
                from: relay.local_addr(),
                to: relay.server().addr,
                bytes,
            };
            for reply in turn.handle(now, packet) {
                chunks.push(reply.bytes.clone());
                relay.handle_input(now, &reply.bytes);
            }
        }
        if !permitted && relay.relayed_addr().is_some() {
            permitted = true;
            relay.permit(now, addr(sim::HOST_PUBLIC, 0).ip());
        }
        relay.poll_timeout(now);
        now += Duration::from_millis(10);
    }
    assert!(
        matches!(relay.state(), RelayState::Allocated(_)),
        "{transport:?}: the recording never allocated"
    );
    chunks
}

// ---- Cases ----------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Input {
    Random(Vec<u8>),
    /// A recorded chunk with byte edits, a cut, and a copy of another chunk spliced in.
    Mutated {
        chunk: usize,
        edits: Vec<(usize, u8)>,
        cut: Option<usize>,
        splice: Option<usize>,
    },
}

fn inputs() -> impl Strategy<Value = Vec<Input>> {
    let one = prop_oneof![
        proptest::collection::vec(any::<u8>(), 0..1500).prop_map(Input::Random),
        (
            any::<usize>(),
            proptest::collection::vec((any::<usize>(), any::<u8>()), 0..6),
            any::<Option<usize>>(),
            any::<Option<usize>>()
        )
            .prop_map(|(chunk, edits, cut, splice)| Input::Mutated {
                chunk,
                edits,
                cut,
                splice
            }),
    ];
    proptest::collection::vec(one, 1..24)
}

fn materialize(input: &Input, recorded: &[Vec<u8>]) -> Vec<u8> {
    match input {
        Input::Random(bytes) => bytes.clone(),
        Input::Mutated {
            chunk,
            edits,
            cut,
            splice,
        } => {
            let mut bytes = recorded[chunk % recorded.len()].clone();
            for (at, byte) in edits {
                if !bytes.is_empty() {
                    let at = at % bytes.len();
                    bytes[at] ^= byte | 1;
                }
            }
            if let Some(cut) = cut
                && !bytes.is_empty()
            {
                bytes.truncate(cut % bytes.len());
            }
            if let Some(other) = splice {
                bytes.extend_from_slice(&recorded[other % recorded.len()]);
            }
            bytes
        }
    }
}

/// Feed bytes and run every output path the transport uses.
fn feed(relay: &mut Relay, now: &mut Instant, bytes: &[u8]) {
    relay.handle_input(*now, bytes);
    while relay.poll_transmit(*now).is_some() {}
    while relay.poll_received().is_some() {}
    relay.poll_timeout(*now);
    let _ = relay.send_to(*now, addr(sim::HOST_PUBLIC, 4000), b"probe");
    *now += Duration::from_millis(3);
}

fn runner(seed: u64) -> TestRunner {
    TestRunner::new(Config {
        cases: 96,
        rng_seed: RngSeed::Fixed(seed),
        failure_persistence: None,
        ..Config::default()
    })
}

fn check_raw(transport: RelayTransport, seed: u64) {
    let recorded = record(transport);
    runner(seed)
        .run(&inputs(), |inputs| {
            let mut relay = relay(transport);
            let mut now = sim::origin();
            while relay.poll_transmit(now).is_some() {}
            let start = mark();
            for input in &inputs {
                feed(&mut relay, &mut now, &materialize(input, &recorded));
            }
            drop(relay);
            prop_assert!(
                peak() - start <= MAX_GROWTH,
                "{transport:?}: {} bytes held",
                peak() - start
            );
            Ok(())
        })
        .unwrap();
}

#[test]
fn udp_input_never_panics_and_stays_bounded() {
    check_raw(RelayTransport::Udp, 0x5eed_0101);
}

#[test]
fn tcp_input_never_panics_and_stays_bounded() {
    check_raw(RelayTransport::Tcp, 0x5eed_0102);
}

#[test]
fn raw_tls_records_never_panic_and_stay_bounded() {
    check_raw(RelayTransport::Tls, 0x5eed_0103);
}

/// A relay whose TLS session with a test server is up, and that server's session.
fn tls_session(now: Instant) -> (Relay, rustls::ServerConnection) {
    let mut relay = relay(RelayTransport::Tls);
    let mut server = rustls::ServerConnection::new(sim::tls_server()).unwrap();
    for _ in 0..10 {
        while let Some(bytes) = relay.poll_transmit(now) {
            server.read_tls(&mut bytes.as_slice()).unwrap();
            server.process_new_packets().unwrap();
        }
        // Drain whatever plaintext (the TURN allocate) the server has read.
        let mut sink = Vec::new();
        let _ = server.reader().read_to_end(&mut sink);
        let mut out = Vec::new();
        while server.wants_write() {
            server.write_tls(&mut out).unwrap();
        }
        if !out.is_empty() {
            relay.handle_input(now, &out);
        }
        if !server.is_handshaking() && out.is_empty() {
            break;
        }
    }
    assert!(
        !server.is_handshaking(),
        "the test TLS session never came up"
    );
    (relay, server)
}

#[test]
fn plaintext_inside_a_tls_session_never_panics_and_stays_bounded() {
    // The TURN parser behind TLS reads the same stream framing as over TCP.
    let recorded = record(RelayTransport::Tcp);
    runner(0x5eed_0104)
        .run(&inputs(), |inputs| {
            let mut now = sim::origin();
            let (mut relay, mut server) = tls_session(now);
            let start = mark();
            for input in &inputs {
                let plain = materialize(input, &recorded);
                if server.writer().write_all(&plain).is_err() {
                    break;
                }
                let mut records = Vec::new();
                while server.wants_write() {
                    server.write_tls(&mut records).unwrap();
                }
                feed(&mut relay, &mut now, &records);
            }
            drop(relay);
            drop(server);
            prop_assert!(
                peak() - start <= MAX_GROWTH,
                "TLS plaintext: {} bytes held",
                peak() - start
            );
            Ok(())
        })
        .unwrap();
}
