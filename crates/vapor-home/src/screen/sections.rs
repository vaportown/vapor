// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Only lists sharing the column under the prompt can give rows to one another.
//! Keep the heading, so a folded list has a count and a way back.

use super::*;

pub(super) const FOLD: &str = "fold-section";
pub(super) const SHOW: &str = "show-section";

impl Screen {
    pub(super) fn can_fold(&self, which: Which) -> bool {
        let stacked = match which {
            Which::Prompt | Which::Setup => false,
            Which::Sessions => !self.has_tiles(),
            Which::Queue => !self.home.needs.is_empty(),
            Which::Missions | Which::Usage => true,
        };
        let part = &self.parts[which as usize];
        stacked
            && self.tab.is_none()
            && !part.open()
            && part.inspected().is_none()
            && !part.is_busy()
            && !part.has_draft()
    }

    pub(super) fn folded(&self, which: Which) -> bool {
        self.folds[which as usize] && self.can_fold(which)
    }

    pub(super) fn set_fold(&mut self, which: Which, fold: bool) {
        if self.folds[which as usize] == fold || fold && !self.can_fold(which) {
            return;
        }
        self.folds[which as usize] = fold;
        self.closed = None;
        self.scroll.follow();
        self.side.pointed = None;
        // A newly exposed answer must have time to appear before Enter can choose it.
        self.unread = Some(Since::Pending);
    }

    pub(super) fn section_head(&self, which: Which, head: Head, cx: &Cx) -> Vec<Line> {
        if !self.can_fold(which) {
            return head.rows(cx.width, cx.tall, cx.focused);
        }
        let folded = self.folded(which);
        let (arrow, tap) = if folded {
            ("▸ ", SHOW)
        } else {
            ("▾ ", FOLD)
        };
        let mut rows = head.rows(cx.width.saturating_sub(2), cx.tall && !folded, cx.focused);
        let middle = rows.len() / 2;
        let row = &mut rows[middle];
        row.left.insert(0, Piece::tap(Tone::Title, arrow, tap));
        if folded {
            row.tap = Some(crate::view::Tap(SHOW.into()));
        }
        rows
    }
}
