// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A client reports that it waits for an answer, and something newer once it has one. When
//! nothing newer comes, its question would hold the session for good. Where Vapor gave the
//! answer, the screen tells that the question is over.

use super::*;

/// How long the editor must be free after Vapor's answer.
const FREE_FOR: Duration = Duration::from_secs(1);

/// Vapor pressed Enter in a menu or a question of the client.
#[derive(Clone, Copy, Debug)]
pub(super) enum Answered {
    /// The question can still be on the screen. What the client reports is about it.
    Pressed,
    /// It is gone, and the client had asked so many times until then. Since when the editor is
    /// free.
    Gone { asked: u64, free: Option<Instant> },
}

impl LivePty {
    pub(super) fn pressed_enter(&self) {
        self.answered.set(Some(Answered::Pressed));
    }

    /// Takes in one look at the screen. Returns whether the report of a question that Vapor
    /// answered ended with it. A question that opened later has a report of its own.
    pub(super) fn end_answered_question(&mut self, now: Instant) -> bool {
        let Some(answered) = self.answered.get() else {
            return false;
        };
        if !self.screen.frame_complete()
            || !self.screen.drawn_since_resize()
            || !self.output_current()
        {
            return false;
        }
        // Beside the report, a limit on the screen reads as nothing.
        let reports = self.reported.take();
        let view = ScreenView::read(self);
        let free = self.editor_is_free(&view);
        self.reported = reports;
        let shown = view.asks()
            || view.dialog.is_some()
            || vapor_vt::read_claude_limit_menu(&self.screen).is_some();
        let asked = self.reported.as_ref().and_then(ReportedStatuses::asked);
        let (before, since) = match answered {
            Answered::Pressed if shown => return false,
            Answered::Pressed => (asked, None),
            Answered::Gone { asked, free } => (Some(asked), free),
        };
        let Some(before) = before.filter(|before| asked == Some(*before)) else {
            // The client has said something newer, or asks again.
            self.answered.set(None);
            return false;
        };
        let since = free.then(|| since.unwrap_or(now));
        let over = since.is_some_and(|since| now.duration_since(since) >= FREE_FOR);
        if !over {
            let gone = Answered::Gone {
                asked: before,
                free: since,
            };
            self.answered.set(Some(gone));
            return false;
        }
        self.answered.set(None);
        self.end_question();
        true
    }

    /// The client no longer waits for the person, although it hasn't said so.
    pub(super) fn end_question(&mut self) {
        if let Some(reports) = &mut self.reported {
            reports.end_question();
        }
        self.report_epoch = self.report_epoch.wrapping_add(1);
    }
}
