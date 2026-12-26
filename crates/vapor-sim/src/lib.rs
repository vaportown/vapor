// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Deterministic Simulation Testing (DST) engine for Vapor.
//!
//! Inspired by TigerBeetle and FoundationDB, `vapor-sim` drives `vapor-core`'s
//! `PoolLedger` and `InPlaceRotation` together with `vapor-vt`'s `VtScreen` and
//! classifiers across a multi-host virtual mesh under seeded fault injection.

pub mod clock;
pub mod faults;
pub mod landing;
#[cfg(test)]
mod missions;
pub mod recovery;
pub mod world;

pub use clock::SimClock;
pub use faults::{FaultConfig, FaultInjector};
pub use landing::{LandingFaults, LandingReport, run_landing_seed};
pub use recovery::{
    InvariantKind, InvariantViolation, RecoveryBug, RecoveryFaults, RecoveryReport,
    run_recovery_seed, try_run_recovery_seed,
};
pub use world::{SimReport, SimWorld, run_seed, write_trace_jsonl};
