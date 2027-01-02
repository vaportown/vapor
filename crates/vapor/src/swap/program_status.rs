// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use crate::autopilot::Status;
use std::collections::VecDeque;
use vapor_proto::home::client_prompt_hint;
use vapor_proto::{AttentionKind, ProviderKind, SessionActivity};
use vapor_vt::{BlockedKind, ProgramStatus, StatusReport};

/// Whether `report` is Claude Code's top-level untyped `blocked` notice for an open modal
/// dialog (`state=blocked`, `app=claude-code`, no `id`, no `kind`, no `title`, and message
/// `"dialog open"`).
pub(super) fn is_modal_dialog_report(report: &StatusReport) -> bool {
    report.state == ProgramStatus::Blocked
        && report.app == "claude-code"
        && report.id.is_none()
        && report.kind.is_none()
        && report.title.is_none()
        && report
            .message
            .as_deref()
            .is_some_and(|msg| msg.trim().eq_ignore_ascii_case("dialog open"))
}

/// Whether the client says about itself that its sign-in is gone. Claude Code does so when a
/// request failed for that reason.
fn is_sign_in_report(report: &StatusReport) -> bool {
    report.state == ProgramStatus::Blocked
        && report.id.is_none()
        && report.kind == Some(BlockedKind::Auth)
}

struct ReportedRecord {
    id: Option<String>,
    status: Status,
    modal_dialog: bool,
    named_question: bool,
    // Supervision also treats errors and answered questions as idle.
    claude_state: Option<ProgramStatus>,
}

impl ReportedRecord {
    /// Whether the client itself waits for the person, not its background work.
    fn asks(&self) -> bool {
        own(self.id.as_deref()) && self.status.activity == SessionActivity::NeedsYou
    }

    /// What [`is_sign_in_report`] left.
    fn signed_out(&self) -> bool {
        self.id.is_none() && matches!(self.status.attention, Some((AttentionKind::Auth, _)))
    }
}

/// Codex names the questions of its start, such as `startup/trust`.
fn own(id: Option<&str>) -> bool {
    id.is_none_or(|id| id.starts_with("startup/"))
}

/// [approvals.judge] A single terminal read can replace a sign-in request
/// with an idle report or a setup notice. Remember interruptions at each
/// report, before the active records lose that information.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SetupReports {
    #[default]
    Quiet,
    ClaudeDialog,
    AntigravityStarting,
    FinishSetup,
    Interrupted,
}

impl SetupReports {
    fn observe(&mut self, report: &StatusReport, modal_dialog: bool) {
        use SetupReports::*;
        if *self == Interrupted {
            return;
        }
        if !matches!(
            report.state,
            ProgramStatus::Working | ProgramStatus::Blocked
        ) {
            if report.id.is_none() {
                self.end_notice();
            }
            return;
        }
        let agy = report.app == "antigravity"
            && report.id.is_none()
            && report.title.is_none()
            && report.progress.is_none();
        *self = match *self {
            Quiet | ClaudeDialog if modal_dialog => ClaudeDialog,
            Quiet | AntigravityStarting
                if agy
                    && report.state == ProgramStatus::Working
                    && report.kind.is_none()
                    && report.message.is_none() =>
            {
                AntigravityStarting
            }
            Quiet | AntigravityStarting | FinishSetup
                if agy
                    && report.state == ProgramStatus::Blocked
                    && report.kind == Some(BlockedKind::Question)
                    && report.message.as_deref() == Some("Finish setup") =>
            {
                FinishSetup
            }
            _ => Interrupted,
        };
    }

    fn end_notice(&mut self) {
        if matches!(self, Self::AntigravityStarting | Self::FinishSetup) {
            *self = Self::Interrupted;
        }
    }
}

/// OSC 7501 records belong to this PTY. Keep them in update order for bounded eviction.
#[derive(Default)]
pub(super) struct ReportedStatuses {
    records: VecDeque<ReportedRecord>,
    setup: SetupReports,
    /// How often the client's own state changed. Its background work has records of its own.
    pub(super) changes: u64,
    /// How often the client itself said that it waits for the person.
    asked: u64,
    /// Whether the client itself has worked.
    worked: bool,
}

impl ReportedStatuses {
    const MAX_RECORDS: usize = 256;

    pub(super) fn update(&mut self, report: StatusReport) {
        let status = Status::from_report(&report);
        let modal_dialog = is_modal_dialog_report(&report);
        self.setup.observe(&report, modal_dialog);
        let named_question = report.kind == Some(BlockedKind::Question)
            && matches!(&status.attention, Some((AttentionKind::Question, text)) if text != vapor_proto::CLIENT_QUESTION);
        let known = self.records.iter().position(|r| r.id == report.id);
        let before = known.map(|index| self.records[index].status.activity);
        if report.id.is_none() && before != Some(status.activity) {
            self.changes += 1;
        }
        if own(report.id.as_deref()) && status.activity == SessionActivity::NeedsYou {
            self.asked += 1;
        }
        self.worked |= report.id.is_none() && status.activity == SessionActivity::Working;
        if let Some(index) = known {
            self.records.remove(index);
        } else if self.records.len() == Self::MAX_RECORDS {
            self.records.pop_front();
        }
        self.records.push_back(ReportedRecord {
            id: report.id,
            status,
            modal_dialog,
            named_question,
            claude_state: (report.app == "claude-code").then_some(report.state),
        });
    }

    pub(super) fn clear(&mut self, id: Option<&str>) {
        if let Some(parent) = id {
            self.records.retain(|record| {
                !record
                    .id
                    .as_deref()
                    .and_then(|id| id.strip_prefix(parent))
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            });
        } else {
            self.records.clear();
            self.setup.end_notice();
        }
    }

    pub(super) fn shell_prompt(&mut self) {
        self.setup.end_notice();
        // Native done, error and idle records all have idle supervision and survive a prompt.
        self.records
            .retain(|record| record.status.activity == SessionActivity::Idle);
    }

    /// Whether every active status record is consistent with Claude Code's visible modal
    /// limit dialog: either idle or the generic `"dialog open"` report, with no active
    /// working record or permission/auth/question block.
    pub(super) fn allows_limit_dialog(&self) -> bool {
        self.records
            .iter()
            .all(|record| record.status.activity == SessionActivity::Idle || record.modal_dialog)
    }

    /// [approvals.judge] The terminal can name a new question before it
    /// redraws. The visible setup page must agree with every active report.
    pub(super) fn allows_setup(&self, provider: ProviderKind) -> bool {
        match self.setup {
            SetupReports::Quiet => true,
            SetupReports::ClaudeDialog => provider == ProviderKind::Claude,
            SetupReports::FinishSetup => provider == ProviderKind::Antigravity,
            SetupReports::AntigravityStarting | SetupReports::Interrupted => false,
        }
    }

    /// [approvals.judge] Antigravity can report work while restoring a
    /// login. Only its bare foreground report permits waiting for setup.
    pub(super) fn antigravity_starting(&self) -> bool {
        self.setup == SetupReports::AntigravityStarting
    }

    /// [approvals.judge] Only the client's own setup notice, with no
    /// competing work or request, can stand in for a missing title.
    pub(super) fn finishing_setup(&self) -> bool {
        self.setup == SetupReports::FinishSetup
    }

    /// Whether the client itself waits at a dialog that it doesn't name.
    pub(super) fn unnamed_dialog(&self) -> bool {
        self.records.iter().any(|record| record.modal_dialog)
    }

    /// Whether [`Self::current`] is such a dialog. A question with words comes before it.
    pub(super) fn waits_at_unnamed_dialog(&self) -> bool {
        self.first().is_some_and(|record| record.modal_dialog)
    }

    /// [`Self::allows_limit_dialog`] once the limit menu has outlasted the grace period:
    /// running work no longer holds the session, but a permission, question, sign-in, or
    /// other specific block still does.
    pub(super) fn allows_limit_dialog_beside_work(&self) -> bool {
        self.records.iter().all(|record| {
            record.status.activity != SessionActivity::NeedsYou || record.modal_dialog
        })
    }

    /// For non-modal limit notices (`ClientResetWait` or Codex's usage-limit notice) once
    /// the grace period elapses: running background work no longer holds the session, but
    /// any `NeedsYou` block (including Claude's generic `"dialog open"` modal report)
    /// still does.
    pub(super) fn allows_limit_notice_beside_work(&self) -> bool {
        self.records
            .iter()
            .all(|record| record.status.activity != SessionActivity::NeedsYou)
    }

    /// Whether `report` says that a turn lost its sign-in. The turn is over then, and the
    /// client takes the next message.
    pub(super) fn lost_sign_in(&self, report: &StatusReport) -> bool {
        self.worked && is_sign_in_report(report)
    }

    /// Whether nothing runs and no question waits. A turn that lost its sign-in is over too:
    /// it goes on at another login, or here once the person has signed in.
    pub(super) fn turn_over(&self) -> bool {
        self.records.iter().all(|record| {
            record.status.activity == SessionActivity::Idle || self.worked && record.signed_out()
        })
    }

    /// While the client itself waits for the person: how often it has said so.
    pub(super) fn asked(&self) -> Option<u64> {
        self.records
            .iter()
            .any(ReportedRecord::asks)
            .then_some(self.asked)
    }

    /// The client's own question is over. Its background work asks for itself.
    pub(super) fn end_question(&mut self) {
        self.setup.end_notice();
        for record in self.records.iter_mut().filter(|record| record.asks()) {
            record.status = Status::idle();
            record.modal_dialog = false;
        }
    }

    /// Whether the client waits for the person's answer to the question with this ID.
    pub(super) fn asks(&self, id: &str) -> bool {
        self.records.iter().any(|record| {
            record.id.as_deref() == Some(id) && record.status.activity == SessionActivity::NeedsYou
        })
    }

    /// How many agents, commands, and tasks run beside the turn, whose own report has no ID. A
    /// workflow (`w…`) has a line of its own, which counts its agents.
    pub(super) fn beside(&self) -> u32 {
        let beside = |record: &&ReportedRecord| {
            let id = record.id.as_deref();
            record.status.activity == SessionActivity::Working
                && id.is_some_and(|id| !id.starts_with('w'))
        };
        self.records.iter().filter(beside).count() as u32
    }

    pub(super) fn foreground_working(&self) -> bool {
        self.records.iter().any(|record| {
            record.id.is_none() && record.claude_state == Some(ProgramStatus::Working)
        })
    }

    /// Claude Code explicitly finished its turn and only named jobs are working.
    /// A missing or evicted report is not evidence that the turn finished.
    pub(super) fn background_only(&self) -> bool {
        let mut finished = false;
        let mut running = false;
        for record in &self.records {
            match record.status.activity {
                SessionActivity::NeedsYou => return false,
                SessionActivity::Working => {
                    if own(record.id.as_deref())
                        || record.claude_state != Some(ProgramStatus::Working)
                    {
                        return false;
                    }
                    running = true;
                }
                SessionActivity::Idle if record.id.is_none() => {
                    finished = matches!(
                        record.claude_state,
                        Some(ProgramStatus::Idle | ProgramStatus::Done)
                    );
                }
                SessionActivity::Idle => {}
            }
        }
        finished && running
    }

    /// What the client says it does, once it has said anything.
    pub(super) fn activity(&self) -> Option<SessionActivity> {
        (!self.records.is_empty()).then(|| self.current().activity)
    }

    pub(super) fn current(&self) -> Status {
        self.first()
            .map_or_else(Status::idle, |record| record.status.clone())
    }

    /// What the client asks the person, in its own words.
    pub(super) fn question(&self) -> Option<&str> {
        let (kind, words) = self.first()?.status.attention.as_ref()?;
        let named = *kind == AttentionKind::Question && client_prompt_hint(words).is_none();
        named.then_some(words)
    }

    /// The record that speaks for the session.
    fn first(&self) -> Option<&ReportedRecord> {
        // [queue.unsure] Prefer a question with text to the generic dialog.
        // A background sign-in or permission has its own timing and cannot
        // replace that dialog. Preserve the stable order among equal requests.
        let dialog = self.unnamed_dialog();
        self.records.iter().min_by_key(|record| {
            let priority = match record.status.activity {
                SessionActivity::NeedsYou => 0,
                SessionActivity::Working => 1,
                SessionActivity::Idle => 2,
            };
            (
                priority,
                !(dialog && record.named_question),
                record.id.as_deref(),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [queue.unsure] [queue.changed]
    #[test]
    fn background_work_never_hides_a_question_or_an_unidentified_dialog() {
        let report = |state, text: &str| {
            let mut report = StatusReport::from_vapor(state, text);
            report.app = "claude-code".into();
            report
        };
        let mut pane = ReportedStatuses::default();
        let mut job = report(ProgramStatus::Working, "Run tests");
        job.id = Some("build".into());
        pane.update(job);
        assert!(!pane.background_only());
        pane.update(report(ProgramStatus::Done, ""));
        assert!(pane.background_only());

        let mut question = report(ProgramStatus::Blocked, "Which build?");
        question.id = Some("worker/1".into());
        question.kind = Some(BlockedKind::Question);
        pane.update(question.clone());
        assert!(!pane.background_only());
        let dialog = report(ProgramStatus::Blocked, "dialog open");
        pane.update(dialog.clone());
        assert_eq!(pane.current(), Status::from_report(&question));
        assert!(!pane.background_only());
        pane.clear(Some("worker"));
        assert_eq!(pane.current(), Status::from_report(&dialog));
        assert!(!pane.background_only());
        pane.update(report(ProgramStatus::Done, ""));
        assert!(pane.background_only());
        pane.clear(Some("build"));
        assert!(!pane.background_only());
    }

    // [queue.unsure] [queue.changed]
    #[test]
    fn notification_context_keeps_the_dialog_kind_until_a_question_has_words() {
        let mut dialog = StatusReport::from_vapor(ProgramStatus::Blocked, "dialog open");
        dialog.app = "claude-code".into();
        let mut pane = ReportedStatuses::default();
        pane.update(dialog.clone());
        for (kind, text) in [
            (Some(BlockedKind::Auth), "Sign in"),
            (Some(BlockedKind::Permission), "Run a command"),
            (Some(BlockedKind::Question), "dialog open"),
            (None, "Another dialog"),
        ] {
            let mut other = StatusReport::from_vapor(ProgramStatus::Blocked, text);
            other.id = Some("worker".into());
            other.kind = kind;
            pane.update(other);
            assert_eq!(pane.current(), Status::from_report(&dialog));
        }
    }

    // [queue.unsure] [queue.changed]
    #[test]
    fn notification_context_prefers_a_named_request_until_it_clears() {
        let mut dialog = StatusReport::from_vapor(ProgramStatus::Blocked, "dialog open");
        dialog.app = "claude-code".into();
        let mut request = StatusReport::from_vapor(ProgramStatus::Blocked, "Which build?");
        request.kind = Some(BlockedKind::Question);
        request.id = Some("worker/1".into());
        let mut pane = ReportedStatuses::default();
        pane.update(dialog.clone());
        pane.update(request.clone());
        pane.update(dialog.clone());
        assert_eq!(pane.current(), Status::from_report(&request));
        assert!(pane.unnamed_dialog() && !pane.waits_at_unnamed_dialog());
        assert!(!pane.allows_limit_dialog());
        pane.clear(Some("worker"));
        assert_eq!(pane.current(), Status::from_report(&dialog));
        assert!(pane.waits_at_unnamed_dialog() && pane.allows_limit_dialog());
        pane.clear(None);
        assert_eq!(pane.current(), Status::idle());
        assert!(!pane.waits_at_unnamed_dialog());
    }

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
    fn a_lost_sign_in_ends_the_turn_and_a_question_or_other_work_does_not() {
        use BlockedKind::{Auth, Permission, Question};
        use ProgramStatus::{Blocked, Error, Working};
        let mut pane = ReportedStatuses::default();
        assert!(pane.turn_over());
        for (state, kind, id, over) in [
            // A client that starts without a sign-in can't take a message.
            (Blocked, Some(Auth), None, false),
            (Working, None, None, false),
            (Blocked, Some(Auth), None, true),
            (Blocked, Some(Permission), None, false),
            (Blocked, Some(Question), None, false),
            (Blocked, None, None, false),
            (Error, None, None, true),
            (Blocked, Some(Auth), None, true),
            // A helper goes on, or asks for a sign-in of its own.
            (Working, None, Some("a1"), false),
            (Blocked, Some(Auth), Some("a1"), false),
        ] {
            let mut report = StatusReport::from_vapor(state, "Please run /login");
            (report.kind, report.id) = (kind, id.map(str::to_owned));
            pane.update(report);
            assert_eq!(pane.turn_over(), over, "{state:?} {kind:?} {id:?}");
        }
        pane.clear(Some("a1"));
        assert!(pane.turn_over());
    }

    /// The IDs have the forms that Claude Code 2.1.357 gives them.
    #[test]
    fn what_runs_beside_the_turn_counts_until_its_client_clears_it() {
        let mut pane = ReportedStatuses::default();
        let mut says = |state, id: Option<&str>| {
            let mut report = StatusReport::from_vapor(state, "Sort the menu");
            report.id = id.map(str::to_owned);
            pane.update(report);
            pane.beside()
        };
        use ProgramStatus::{Blocked, Idle, Working};
        assert_eq!(says(Working, None), 0);
        assert_eq!(says(Working, Some("aaa3d59624c1eac21")), 1);
        assert_eq!(says(Working, Some("b6kwclo75")), 2);
        assert_eq!(says(Working, Some("b6kwclo75")), 2);
        // Its line of its own counts its agents.
        assert_eq!(says(Working, Some("wfwn9zni3")), 2);
        assert_eq!(says(Blocked, Some("b91tg8jdn")), 2);
        // The turn ends, and they go on.
        assert_eq!(says(Idle, None), 2);
        pane.clear(Some("aaa3d59624c1eac21"));
        assert_eq!(pane.beside(), 1);
        pane.clear(None);
        assert_eq!(pane.beside(), 0);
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
            .filter_map(|record| record.id.as_deref())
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
        assert_eq!(pane.records[0].id.as_deref(), Some("1"));
        assert_eq!(pane.current().activity, SessionActivity::NeedsYou);
        pane.clear(Some("ask"));
        assert_eq!(pane.current().activity, SessionActivity::Working);
    }

    #[test]
    fn allows_limit_dialog_only_without_working_or_specific_blocks() {
        let mut pane = ReportedStatuses::default();
        assert!(pane.allows_limit_dialog());

        let dialog = StatusReport {
            state: ProgramStatus::Blocked,
            app: "claude-code".into(),
            kind: None,
            id: None,
            progress: None,
            title: None,
            message: Some("dialog open".into()),
        };
        pane.update(dialog.clone());
        assert!(pane.allows_limit_dialog());

        // A concurrent background-work record blocks rotation even when `current()` prefers
        // the `NeedsYou` dialog record.
        let mut bg = StatusReport::from_vapor(ProgramStatus::Working, "");
        bg.id = Some("bg".into());
        pane.update(bg);
        assert_eq!(pane.current().activity, SessionActivity::NeedsYou);
        assert!(!pane.allows_limit_dialog());
        pane.clear(Some("bg"));
        assert!(pane.allows_limit_dialog());

        // Any typed blocked kind, scoped id, foreign/empty app, title, or unrelated blocked
        // message is rejected.
        for kind in [
            Some(BlockedKind::Permission),
            Some(BlockedKind::Question),
            Some(BlockedKind::Auth),
        ] {
            let mut typed = dialog.clone();
            typed.kind = kind;
            pane.update(typed);
            assert!(!pane.allows_limit_dialog());
        }
        let mut scoped = dialog.clone();
        scoped.id = Some("worker/1".into());
        pane.update(dialog.clone());
        pane.update(scoped);
        assert!(!pane.allows_limit_dialog());
        pane.clear(Some("worker/1"));
        assert!(pane.allows_limit_dialog());

        for app in ["", "codex", "other-tool"] {
            let mut foreign = dialog.clone();
            foreign.app = app.into();
            pane.update(foreign);
            assert!(!pane.allows_limit_dialog(), "app={app:?}");
        }

        let mut titled = dialog.clone();
        titled.title = Some("Confirm delete".into());
        pane.update(titled);
        assert!(!pane.allows_limit_dialog());

        pane.update(StatusReport::from_vapor(
            ProgramStatus::Blocked,
            "sandbox request",
        ));
        assert!(!pane.allows_limit_dialog());
    }
}
