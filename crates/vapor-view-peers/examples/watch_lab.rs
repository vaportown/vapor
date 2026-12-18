// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One synthetic Browser watch over two in-memory WebRTC peers.
//! Build with `cargo build --locked -p vapor-view-peers --example watch_lab`.
//! Never connect these test pipes to a product, network, or personal session.

#[path = "../tests/common/pair.rs"]
mod pair;
#[path = "../tests/common/picture_link.rs"]
mod picture_link;
#[path = "../../vapor-view/tests/sim/mod.rs"]
mod sim;
#[path = "../tests/common/watch.rs"]
mod watch;

fn main() -> std::io::Result<()> {
    // A partial command cannot hold the visit open. The example exits when
    // this function returns, even if the reader is waiting for the next byte.
    let (tx, rx) = std::sync::mpsc::sync_channel(0);
    std::thread::spawn(move || {
        let mut input = std::io::stdin().lock();
        while let Some(record) = watch::read(&mut input) {
            if tx.send(record).is_err() {
                return;
            }
        }
    });
    watch::serve(rx, std::io::stdout().lock())
}
