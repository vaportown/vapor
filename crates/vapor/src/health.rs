// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local measurements of a session's start and of Codex's turns, for a person who turned
//! them on under an earlier version.

mod native;
pub(crate) use native::NativeTiming;

use vapor_store::local_health::Development;

/// Start at the local client's submission boundary. No timing field
/// enters the HTTP request. The host and client share one private store.
pub(crate) struct Submission {
    permit: vapor_store::local_health::Permit,
    start: std::time::Instant,
    submitted_ms: u64,
}

fn wall_ms() -> Option<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis()
        .try_into()
        .ok()
}

impl Submission {
    pub(crate) async fn begin() -> Option<Self> {
        let start = std::time::Instant::now();
        let submitted_ms = wall_ms()?;
        let permit = tokio::task::spawn_blocking(|| Development::local()?.permit())
            .await
            .ok()??;
        Some(Self {
            permit,
            start,
            submitted_ms,
        })
    }

    pub(crate) async fn confirmed(self, task: &str) {
        // Reject crossed clocks instead of attributing their skew to the
        // network. The resulting observation never changes the launch.
        if let Some(wall) = wall_ms().and_then(|now| now.checked_sub(self.submitted_ms))
            && u128::from(wall).abs_diff(self.start.elapsed().as_millis()) <= 25
        {
            let id = task.to_owned();
            let _ = tokio::task::spawn_blocking(move || {
                self.permit.record_submission(&id, self.submitted_ms);
            })
            .await;
        }
    }
}
