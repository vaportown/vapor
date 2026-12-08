# Dependency evaluation for `vapor-view`

This crate carries a remote browser view between two devices. Before writing a TURN client or a WebRTC stack, we evaluated the published sans-I/O crates against this repository's `cargo deny` policy and against one requirement of our own: every state machine must run in a seeded simulator that owns time and the network. This page records the checks run on 2026-12-08, against the exact versions the workspace pins.

## Verdict

| Crate | Version | Used for | Verdict |
| --- | --- | --- | --- |
| `turn-client-proto` | 0.8.0 | TURN client over UDP and TCP | Used |
| `turn-client-rustls` | 0.2.0 | TURN client over TLS, with the workspace's `rustls` on `ring` | Used |
| `turn-server-proto` | 0.8.0 | Loopback TURN server in tests (UDP, TCP) | Used, dev-dependency only |
| `turn-server-rustls` | 0.2.0 | Loopback TURN server in tests (TLS) | Used, dev-dependency only |
| `str0m` | 0.26.0, `default-features = false` | WebRTC: ICE, DTLS, SRTP, SCTP, congestion control | Used |
| `str0m-apple-crypto` | 0.7.0 | `str0m`'s DTLS and SRTP on CryptoKit, CommonCrypto, and Security | Used, Apple targets only |
| `str0m-rust-crypto`, `str0m-aws-lc-rs`, `str0m-openssl` | 0.7.0 | `str0m` crypto on other targets | Not used: each adds a second crypto stack |

The crate's own code is what these crates lack: a wrapper that drives one TURN allocation and its permissions from datagrams and time (`src/turn.rs`), the ladder that picks the next transport (`src/ladder.rs`), the glue that routes the WebRTC peer's datagrams through the allocation (`src/transport.rs`), the signalling wire types (`src/wire.rs`), and flow control (`src/flow.rs`).

## Checks

### Licences, advisories, and sources

`cargo deny check advisories licenses bans sources` (cargo-deny 0.22.3, this repository's `deny.toml`) passes with the crate in the workspace. Every added crate is `MIT OR Apache-2.0`, `MIT`, `Apache-2.0`, or `BSD-3-Clause`; none needs a licence exception. No added crate has an advisory. All come from crates.io.

### One TLS stack, no second crypto stack

- TLS to a TURN server uses the workspace's `rustls` 0.23 with the caller's `ClientConfig`. Neither TURN crate enables a `rustls` crypto provider, so the workspace's `ring` provider stays the only one. Tests build the configuration with `ring`.
- `str0m` is built without default features, so `aws-lc-rs` is not linked. On Apple targets its DTLS (`dimpl`, sans-I/O) and SRTP use `str0m-apple-crypto`, which calls the system frameworks through a small Swift shim compiled by its build script. It links no crypto library.
- `stun-proto` brings the RustCrypto digests `hmac` 0.13, `sha1` 0.11, `sha2` 0.11, and `md-5` 0.11 for STUN message integrity and the TURN long-term credential key. The workspace already links `sha1` and `sha2` 0.10 from the same family, so these add newer majors of one family, not a second stack. `cargo deny` reports them as duplicate versions, which this policy warns on.
- `str0m-apple-crypto` adds X.509 and key encoding crates (`der`, `pkcs8`, `sec1`, `spki`, `x509-cert`) for its certificate. They encode and parse; they hold no primitives.

**Other targets.** `str0m` needs a crypto provider for DTLS and SRTP, and every provider that builds on Linux (`rust-crypto`, `aws-lc-rs`, `openssl`) is a second crypto stack beside `ring`. We did not add one. The WebRTC peer (`peer`, `transport`) therefore compiles on Apple targets only. The wire types, flow control, the TURN client, and the ladder build and run everywhere, and their tests run in the Linux workspace suite. The peer's simulations and its measurement run on the macOS runner. A provider written on `ring` would remove the split; it is not part of this change.

### Dependency weight

The crate adds 62 packages to `Cargo.lock`, test-only crates included. `cargo tree -e normal` lists 132 crates for the crate on `aarch64-apple-darwin` and 111 on `x86_64-unknown-linux-gnu`. `vapord`, `vapor`, `vapor-runtime`, and the shipped `vapor-app-core` link none of them: `scripts/verify-repo.sh` checks that with `cargo tree` on every run. The executable size of a helper that links the crate is unmeasured, because the helper is not built in this change.

### Maintenance

| Project | Last push | Latest release | Downloads (90 days) | Open issues |
| --- | --- | --- | --- | --- |
| `algesten/str0m` | 2026-12-07 | 0.26.0, 2026-11-22 | 1.7 million | 55 |
| `algesten/dimpl` | 2026-12-07 | 0.9.0, 2026-10-25 | 1.9 million | 13 |
| `str0m-apple-crypto` (in `algesten/str0m`) | 2026-12-07 | 0.7.0, 2026-11-03 | 18,000 | |
| `ystreet/turn-proto` | 2026-11-09 | 0.8.0, 2026-11-09 | 40,000 | 1 |

`str0m` is in production use as a server SFU; its own README says peer-to-peer use has had less testing. The TURN crates have one maintainer and a small user base. Both are acceptable for a crate whose behaviour our own simulator checks.

### Fit with a simulator driven by virtual time

- `str0m` takes every `Instant` as input and never reads a clock in library code. Its single-mutation contract (drain `poll_output` to a timeout after each input) is what `Peer::poll` and `ViewTransport` follow.
- The TURN crates use their own `Instant`, built here from nanoseconds since a fixed epoch the caller supplies, so they never read a clock.
- `rustls` checks certificate validity with its time provider. The crate takes the caller's `ClientConfig`, so the caller decides; the test configuration uses the default provider and a test certificate valid until 2126.
- Randomness is not seeded: ICE credentials, DTLS randoms, SCTP tags, and STUN transaction ids come from each crate's own random source. The simulator seeds the network (delay, jitter, loss, reordering, firewalls) and checks outcomes, not byte-identical traces.
- `str0m` has no TURN client, as its README's comparison table says. It accepts relayed candidates; `ViewTransport` sends every datagram from the relayed address through `Relay`.

### Gaps found and how the crate handles them

- `turn-client-rustls` unwraps `ClientConnection::new` when it allocates. It fails only for an invalid client configuration, which the caller supplies once.
- While its TLS handshake runs, `turn-client-rustls` asks to be polled again in 60 seconds. `Relay::poll_timeout` caps every wait at one second, so a stalled handshake is retried and timed out by the ladder.
- The TURN client needs a permission before it relays to a peer. `Relay::send_to` asks for one on first use and drops that datagram; ICE and DTLS retransmit.
- `turn-types` derives `Debug` for its credentials, password included. The crate never formats the inner client: `Relay`'s `Debug` prints the server and state only, and `Secret` prints `Secret(..)`. Neither the crate nor its dependencies write logs unless a process installs a `tracing` subscriber; the crate installs none.
- RFC 6062 TCP allocations are not used: the relayed side is always UDP, which is what the TURN service issues.

## Open: a run on a physical iPhone

`str0m` lists `aarch64-apple-ios` as untested. The crate passes `cargo check --target aarch64-apple-ios` with the Xcode SDK, which builds the Swift shim for the device SDK. Running it needs a person and a device, so it is open. The run must:

1. Build a test app for a physical iPhone that links `vapor-view` (through `vapor-app-core` with the `view` feature) and runs a `ViewTransport` in the viewer role over the phone's UDP and TCP sockets.
2. Run a host on a Mac on the same Wi-Fi network: `ViewTransport` in the host role on a UDP socket, sending 300 synthetic access units of 4 to 20 KB at 30 frames a second after the data channel opens.
3. Exchange the offer and answer by hand or over a local test channel.
4. Repeat three times: on the same network (expect the direct rung), on cellular with the Mac on Wi-Fi, and with the viewer forced to relay (`Policy::RelayOnly`) through a TURN server with short-lived credentials.
5. On each run, record: the rung the viewer reports, the time from the first offer to `Connected`, frames sent and received with byte counts (they must match), DTLS handshake success with `str0m-apple-crypto` on the device, the p50 and p95 of host send to viewer receive measured on one clock (the Mac stamps a sequence number; the phone echoes it on the data channel), and any crash or error.
6. For the TLS rung, run once from a network that blocks UDP, with only TCP 443 open.

If DTLS or SRTP fails on the device, the phone's transport is reopened before any viewer builds on this crate.
