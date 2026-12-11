// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::autopilot::Status;
use std::collections::VecDeque;
use vapor_proto::SessionActivity;
use vapor_vt::StatusReport;

/// OSC 7501 records belong to this PTY. Keep them in update order for bounded eviction.
#[derive(Default)]
pub(super) struct ReportedStatuses {
    records: VecDeque<(Option<String>, Status)>,
}

impl ReportedStatuses {
    const MAX_RECORDS: usize = 256;

    pub(super) fn update(&mut self, report: StatusReport) {
        let status = Status::from_report(&report);
        if let Some(index) = self.records.iter().position(|(id, _)| *id == report.id) {
            self.records.remove(index);
        } else if self.records.len() == Self::MAX_RECORDS {
            self.records.pop_front();
        }
        self.records.push_back((report.id, status));
    }

    pub(super) fn clear(&mut self, id: Option<&str>) {
        if let Some(parent) = id {
            self.records.retain(|(id, _)| {
                !id.as_deref()
                    .and_then(|id| id.strip_prefix(parent))
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            });
        } else {
            self.records.clear();
        }
    }

    pub(super) fn shell_prompt(&mut self) {
        // Native done, error and idle records all have idle supervision and survive a prompt.
        self.records
            .retain(|(_, status)| status.activity == SessionActivity::Idle);
    }

    // spec[impl notification.needs-you.detected]
    pub(super) fn current(&self) -> Status {
        // Present an actionable record before active work, then idle. At equal priority use
        // a stable ID order so an identical replay cannot move attention between questions.
        self.records
            .iter()
            .min_by_key(|(id, status)| {
                let priority = match status.activity {
                    SessionActivity::NeedsYou => 0,
                    SessionActivity::Working => 1,
                    SessionActivity::Idle => 2,
                };
                (priority, id.as_deref())
            })
            .map_or_else(Status::idle, |(_, status)| status.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_vt::ProgramStatus;

    #[test]
    fn replay_keeps_the_same_question_visible_until_its_owner_clears_it() {
        let mut first = StatusReport::from_vapor(ProgramStatus::Blocked, "First?");
        first.id = Some("one".into());
        let mut second = StatusReport::from_vapor(ProgramStatus::Blocked, "Second?");
        second.id = Some("two".into());
        let first_status = Status::from_report(&first);
        let second_status = Status::from_report(&second);
        let mut other_pane = ReportedStatuses::default();
        other_pane.update(first.clone());
        let mut pane = ReportedStatuses::default();
        for report in [second.clone(), first.clone(), second, first] {
            pane.update(report);
            if pane.records.len() == 2 {
                assert_eq!(pane.current(), first_status);
            }
        }
        pane.clear(Some("one"));
        assert_eq!(pane.current(), second_status);
        pane.clear(None);
        assert_eq!(pane.current(), Status::idle());
        assert_eq!(other_pane.current(), first_status);
    }

    #[test]
    fn prompt_drops_only_the_transient_records() {
        let mut pane = ReportedStatuses::default();
        for state in [
            ProgramStatus::Idle,
            ProgramStatus::Working,
            ProgramStatus::Done,
            ProgramStatus::Blocked,
            ProgramStatus::Error,
        ] {
            let mut report = StatusReport::from_vapor(state, "");
            report.id = Some(state.as_str().into());
            pane.update(report);
        }
        pane.shell_prompt();
        let retained: Vec<_> = pane
            .records
            .iter()
            .filter_map(|(id, _)| id.as_deref())
            .collect();
        assert_eq!(retained, ["idle", "done", "error"]);
        pane.clear(None);
        assert!(pane.records.is_empty());
    }

    #[test]
    fn bounds_new_records_and_keeps_a_refreshed_question() {
        let mut pane = ReportedStatuses::default();
        let mut waiting = StatusReport::from_vapor(ProgramStatus::Blocked, "Confirm?");
        waiting.id = Some("ask".into());
        pane.update(waiting.clone());
        for i in 0..ReportedStatuses::MAX_RECORDS - 1 {
            let mut busy = StatusReport::from_vapor(ProgramStatus::Working, "");
            busy.id = Some(i.to_string());
            pane.update(busy);
        }
        pane.update(waiting);
        pane.update(StatusReport::from_vapor(ProgramStatus::Idle, ""));
        assert_eq!(pane.records.len(), ReportedStatuses::MAX_RECORDS);
        assert_eq!(pane.records[0].0.as_deref(), Some("1"));
        assert_eq!(pane.current().activity, SessionActivity::NeedsYou);
        pane.clear(Some("ask"));
        assert_eq!(pane.current().activity, SessionActivity::Working);
    }
}
