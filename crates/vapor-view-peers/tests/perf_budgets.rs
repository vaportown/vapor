// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The view transport's loopback figure: transport-in to transport-out.
//!
//! The host hands an access unit to its transport; the figure is the time until the
//! viewer's transport hands back the whole unit. The simulated link adds no delay, so
//! the figure is the transport's own time: packetizing, pacing, SRTP, and
//! depacketizing. Virtual time advances by the wall-clock time each call into the
//! stack takes, which is where the computing time enters. The encoder and decoder
//! live in the apps and are not part of it.
//!
//! The apps ship the peer on Apple platforms, so the figure is measured on the macOS
//! runner with the system crypto (`scripts/check-view-budgets.sh`).

#![cfg(target_vendor = "apple")]

#[path = "common/pair.rs"]
mod pair;
#[path = "../../vapor-view/tests/sim/mod.rs"]
mod sim;

use pair::Pair;
use sim::{Firewall, Link};
use std::time::Duration;
use vapor_view::ladder::Policy;

fn loopback_ms_p50(seed: u64, frames: usize) -> f64 {
    let mut pair = Pair::new(seed, Link::clean(0), Firewall::default(), Policy::Any);
    assert!(pair.connect(), "the loopback pair did not connect");
    pair.charge_cpu = true;
    // A moving page at 30 frames a second: a keyframe, then deltas of 4 to 20 KB.
    pair.schedule_frames(seed, frames, 30, 4_000..20_000);
    let done = pair.run_until(Duration::from_secs(60), |p| p.frames.len() >= frames);
    assert!(done, "{} of {frames} frames arrived", pair.frames.len());
    let mut latencies: Vec<f64> = pair
        .frames
        .iter()
        .zip(&pair.sent_at)
        .map(|((arrived, _), sent)| arrived.duration_since(*sent).as_secs_f64() * 1000.0)
        .collect();
    latencies.sort_by(f64::total_cmp);
    latencies[latencies.len() / 2]
}

#[test]
fn measure_view_budgets() {
    if cfg!(debug_assertions) {
        // The workspace suite runs this unoptimized, where no figure is judged.
        loopback_ms_p50(61, 3);
        return;
    }
    let p50 = (61..64)
        .map(|seed| loopback_ms_p50(seed, 150))
        .fold(f64::INFINITY, f64::min);
    println!("PERF_METRIC view_loopback_ms_p50={p50:.2}");
}
