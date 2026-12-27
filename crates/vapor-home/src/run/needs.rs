// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! [queue.first] One status for the whole Needs you list in the pane that displays it.
//! Rex decides which visits count as read. Keep the person's words out of its activity list.

use std::collections::HashSet;
use vapor_proto::home::Need;
use vapor_vt::{ProgramStatus, StatusReport, encode_status_report};

/// Clearing the root would also erase statuses from other programs in this pane.
const ID: &str = "vapor-needs";

#[derive(Default)]
pub(super) struct RexNeeds {
    active: HashSet<(String, String)>,
}

impl RexNeeds {
    /// Like the desktop notifications, distinguish versions by (id, seen). A new request
    /// behind an older one counts. A renamed session, a snooze, and a redraw don't.
    pub(super) fn update(&mut self, needs: &[Need]) -> Option<String> {
        let next = needs.iter().map(crate::queue::version).collect();
        let previous = std::mem::replace(&mut self.active, next);
        if self.active.is_empty() && !previous.is_empty() {
            return Some(format!("\x1b]7501;state=clear:id={ID}\x1b\\"));
        }
        if self.active.is_subset(&previous) {
            return None;
        }
        let mut report = StatusReport::from_vapor(ProgramStatus::Blocked, "Needs you");
        report.id = Some(ID.into());
        Some(encode_status_report(&report))
    }
}
