// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The tests that read the engine's test probe (`Engine::with_wrapper_probe`, built only
//! under `cfg(test)`): the allowlist snapshot, which marks every wrapper by identity, and
//! the operand-length charges, which read the steps charged. Their costly tests are
//! ignored here and run after the timed run, with the engine's others (the guard in
//! `tests/engine/long_run.rs` lists them).

mod allowlist;
mod charges;

/// An entry and context in the shapes a step receives, for tests that do not care.
const PLAIN_INPUT: &str = r#"[{"n":1},{"kind":"user.tick","key":"k1","lane":"main","subject":"mission/m1","count":1,"first_at":1000,"last_at":1000,"body":{}},{"vocabulary":[],"mission":{"id":"m1"},"planned":[]}]"#;
