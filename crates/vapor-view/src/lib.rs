//! The transport of a remote browser view, without I/O.
//!
//! A remote view shows one browser tab on another device and carries the person's
//! input back. This crate holds the parts of it that touch the network, as state
//! machines that take time and bytes as inputs and return bytes to send:
//!
//! - [`wire`]: the signalling bodies with their per-view `seq`, `sent_ms`, challenge,
//!   and presence proof, and the host's replay check.
//! - [`flow`]: frame headers, acknowledgements, and the sender's window.
//! - [`turn`]: a TURN client over UDP, TCP, or TLS to the server.
//! - [`ladder`]: the choice between a direct path, a relayed one, and JPEG stills.
//! - `peer` and `transport` (Apple platforms): the WebRTC peer on `str0m` with the
//!   system's crypto, and one end of a view that joins the peer, the relay, and the
//!   ladder.
//!
//! The crate opens no socket and reads no clock. It never logs, and its `Debug`
//! output leaves out session descriptions, signalling envelopes, and credentials.

pub mod flow;
pub mod ladder;
pub mod turn;
pub mod wire;

#[cfg(target_vendor = "apple")]
pub mod peer;
#[cfg(target_vendor = "apple")]
pub mod transport;
