// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Build the offscreen Browser fixture with
//! `cargo build -p vapor-view-peers --example view_lab`.
//! The test process owns both peers. The pipes carry frames, input, and
//! the connected peers' DTLS fingerprint digests for the binding test.

#[path = "../tests/common/lab.rs"]
mod lab;
#[path = "../tests/common/pair.rs"]
mod pair;
#[path = "../../vapor-view/tests/sim/mod.rs"]
mod sim;

fn main() -> std::io::Result<()> {
    lab::serve(std::io::stdin().lock(), std::io::stdout().lock())
}
