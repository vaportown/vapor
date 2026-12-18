// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    AutoFollowup, Continuation, InboxAtExit, PendingHandoff, RecoveryOutcome, RunnerConfig,
    SessionFacts, TitleWatch, unix_ms,
};
use std::time::{Instant, SystemTime};

/// The launch goal belongs to the first conversation, even if the
/// client changes its title or Vapor changes the harness.
pub(super) struct ConversationContext<'a> {
    initial_goal: Option<&'a str>,
    pub(super) facts: SessionFacts,
    pub(super) titles: TitleWatch,
}

impl<'a> ConversationContext<'a> {
    pub(super) fn new(config: &'a RunnerConfig) -> Self {
        let initial_goal = config
            .initial_prompt
            .as_deref()
            .filter(|p| !config.private_mailbox && !p.trim().is_empty());
        Self {
            initial_goal,
            facts: SessionFacts {
                private_mailbox: config.private_mailbox,
                cwd: config.cwd.clone(),
                home: std::env::var("HOME").ok(),
                task: initial_goal.map(|p| p.chars().take(2_000).collect()),
            },
            titles: TitleWatch::new(config.pace.title_report_pause),
        }
    }

    pub(super) fn followup_goal(&self) -> Option<&str> {
        if self.facts.private_mailbox {
            return None;
        }
        self.initial_goal.or(self.facts.task.as_deref())
    }

    /// On exit, report the last title regardless of the usual pause.
    pub(super) fn take_title(&mut self, now: Option<Instant>) -> Option<String> {
        let title = match now {
            Some(now) => self.titles.take_due(now),
            None => self.titles.take_last(),
        };
        title.filter(|_| !self.facts.private_mailbox)
    }

    // A typed reset and a native conversation change retire exactly
    // the same decisions, including those awaiting an echo or a judge.
    // spec[impl session.commands.durable+2]
    pub(super) fn reset(
        &mut self,
        inbox: &mut InboxAtExit<'_>,
        continuation: &mut Continuation,
        followup: &mut AutoFollowup,
        pending: &mut Option<PendingHandoff>,
    ) {
        self.initial_goal = None;
        self.facts.task = None;
        self.titles.reset();
        if let Some(mut handoff) = pending.take() {
            handoff.finish_check(RecoveryOutcome::Withdrawn);
        }
        let now_ms = unix_ms(SystemTime::now());
        continuation.client_replaced(now_ms);
        followup.policy_changed(now_ms);
        inbox.conversation_reset();
        if let Some(link) = inbox.link {
            link.request_reset();
        }
    }
}
