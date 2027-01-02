// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Codex repaints its clock, cursor, and title many times between changes to the text.
//! Reuse only answers that depend on the visible rows. Approval checks also need to
//! know which rows were redrawn after a resize, and limits depend on the client's status.

use std::cell::Cell;
use vapor_vt::{ClientPrompts, ProviderKind, VtScreen};

/// Each PTY owns one screen and its readings. Resizing advances the screen epoch too.
#[derive(Default)]
pub(super) struct Readings {
    codex: Cell<Option<(u64, Editor)>>,
    paid: Cell<Option<(u64, bool)>>,
    #[cfg(test)]
    pub(super) scans: Cell<usize>,
}

#[derive(Clone, Copy)]
pub(super) struct Editor {
    pub(super) prompts: ClientPrompts,
    pub(super) recap_card: bool,
    pub(super) empty_while_working: bool,
}

impl Readings {
    pub(super) fn editor(
        &self,
        provider: ProviderKind,
        screen: &VtScreen,
        lines: &[String],
    ) -> Editor {
        let codex = provider == ProviderKind::Codex;
        let read = || {
            #[cfg(test)]
            self.scans.set(self.scans.get() + 1);
            let mut prompts = vapor_vt::client_prompts(provider, lines);
            // [queue.changed] At narrow widths Claude drops its navigation
            // hint when the cursor leaves the draft. Only a live, styled
            // question can identify the saved note beside a named choice.
            if provider == ProviderKind::ClaudeCode
                && prompts.dialog.is_none()
                && vapor_vt::question::read_live_question(provider, screen, lines)
                    .is_some_and(|q| matches!(q.control, vapor_vt::question::Control::Native(_)))
            {
                prompts.dialog = Some(vapor_vt::ClientDialog::Question);
            }
            Editor {
                prompts,
                recap_card: codex && vapor_vt::codex_recap_card_lines(lines),
                empty_while_working: prompts.dialog.is_none()
                    && vapor_vt::has_empty_working_composer_lines(
                        provider,
                        lines,
                        Some(screen.cols()),
                        Some(screen.cursor()),
                    ),
            }
        };
        // Claude Code can move the cursor onto a suggestion without changing a cell.
        if codex {
            by_text(&self.codex, screen, read)
        } else {
            read()
        }
    }

    pub(super) fn offers_paid_usage(&self, screen: &VtScreen) -> bool {
        by_text(&self.paid, screen, || vapor_vt::offers_paid_usage(screen))
    }
}

fn by_text<T: Copy>(
    last: &Cell<Option<(u64, T)>>,
    screen: &VtScreen,
    read: impl FnOnce() -> T,
) -> T {
    let epoch = screen.screen_epoch();
    if epoch != u64::MAX
        && let Some((previous, answer)) = last.get()
        && previous == epoch
    {
        return answer;
    }
    let answer = read();
    last.set(Some((epoch, answer)));
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paid_choices_follow_the_text_even_during_a_split_redraw() {
        let readings = Readings::default();
        let mut screen = VtScreen::new(24, 100, 0);
        let choice = "❯ 1. Switch to usage credits";
        for (bytes, paid) in [
            ("\x1b[?2026h", false),
            (choice, true),
            ("\x1b[?2026l", true),
            ("\x1b[1;1H\x1b[2K", false),
            (choice, true),
            ("\x1bc", false),
        ] {
            screen.feed(bytes.as_bytes());
            assert_eq!(readings.offers_paid_usage(&screen), paid);
        }
        screen.screen_epoch = u64::MAX;
        screen.feed(choice.as_bytes());
        assert!(readings.offers_paid_usage(&screen));
        screen.feed(b"\x1b[2J");
        assert!(!readings.offers_paid_usage(&screen));
    }
}
