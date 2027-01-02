// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.first] One status for the whole Needs you list in the pane that displays it.
//! Rex decides which visits count as read. Keep the person's words out of its activity list.

use crate::queue;
use std::collections::HashSet;
use vapor_proto::home::Need;
use vapor_vt::{ProgramStatus, StatusReport, encode_status_report};

/// Clearing the root would also erase statuses from other programs in this pane.
const ID: &str = "vapor-needs";

#[derive(Default)]
pub(super) struct RexNeeds {
    active: HashSet<(String, String)>,
    only_results: bool,
}

impl RexNeeds {
    /// Like the desktop notifications, distinguish versions by (id, seen). A new request
    /// behind an older one counts. A renamed session, a snooze, and a redraw don't.
    pub(super) fn update(&mut self, needs: &[Need]) -> Option<String> {
        // [missions.stop] While a question waits, a report arriving
        // behind it must not raise a second blocked alert. When the last
        // question leaves, replace that alert even if the report is old.
        let results = needs.iter().all(queue::completed);
        let next = needs
            .iter()
            .filter(|need| results || !queue::completed(need))
            .map(queue::version)
            .collect();
        let previous = std::mem::replace(&mut self.active, next);
        if self.active.is_empty() {
            return (!previous.is_empty()).then(|| format!("\x1b]7501;state=clear:id={ID}\x1b\\"));
        }
        if self.only_results == results && self.active.is_subset(&previous) {
            return None;
        }
        self.only_results = results;
        let mut report = if results {
            StatusReport::from_vapor(ProgramStatus::Done, queue::RESULTS)
        } else {
            StatusReport::from_vapor(ProgramStatus::Blocked, "Needs you")
        };
        report.id = Some(ID.into());
        Some(encode_status_report(&report))
    }
}
