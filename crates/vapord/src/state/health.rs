// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The daemon's place in the local health report, for those who write to it.

use super::DaemonState;
use std::sync::OnceLock;
use vapor_store::local_health::{Development, Permit};

#[derive(Default)]
pub(super) struct Health {
    writes: crate::blocking::HealthWrites,
    local: OnceLock<Development>,
}

impl DaemonState {
    pub(crate) fn health_writes(&self) -> &crate::blocking::HealthWrites {
        &self.inner.runtime.health.writes
    }

    pub(crate) fn local_health(&self, local: Option<Development>) {
        if let Some(local) = local {
            let _ = self.inner.runtime.health.local.set(local);
        }
    }

    pub(crate) async fn begin_observation(&self) -> Option<Permit> {
        let local = self.inner.runtime.health.local.get()?.clone();
        crate::blocking::run(move || local.permit()).await.ok()?
    }
}
