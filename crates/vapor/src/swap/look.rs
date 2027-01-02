// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A permission request can be longer than its pane. Vapor stands between the client and the
//! terminal, so it can give the client alone a terminal that is large enough, for a moment.
//! The client draws the whole request there, and the person's terminal keeps its picture.
//!
//! - One look reads the request. From then on, its text stands for the menu in the pane, for
//!   the rules, the judge, and the person.
//! - It never stands for the menu when Vapor presses a key. That takes a second look, and the
//!   key goes out only while the whole menu is on the client's screen.

use super::*;
use vapor_vt::{StartupScreen, Undrawn};

/// No client wraps an ordinary line of a command here, and few requests are longer.
const SIZE: TermSize = TermSize {
    rows: 500,
    cols: 240,
};
/// How long a client has to draw the request, and later its own screen again.
pub(super) const LIMIT: Duration = Duration::from_secs(2);
/// How long a screen has to stand that still shows only a part, or nothing.
const STANDS: Duration = Duration::from_millis(200);
/// The least time between the starts of two looks. It doubles while the same menu waits.
pub(super) const APART: Duration = Duration::from_secs(1);
/// More than any client draws for one screen.
const MOST_HELD: usize = 1 << 20;

#[derive(Default)]
pub(super) struct Looks {
    on: Option<Look>,
    /// At most one private redraw for a launch folder, even if it stays clipped.
    pub(super) tried_folder: bool,
    /// Setup may be clipped before a separate, clipped folder question.
    tried_setup: bool,
    /// The menu in the pane that the look is for, until an answer was pressed.
    of: Option<ApprovalRequest>,
    /// The approver waits for a look, so that nobody hears of half a request.
    awaited: bool,
    /// The menu in the pane that had its look, and all of it if the look showed that.
    read: Option<(ApprovalRequest, Option<ApprovalRequest>)>,
    /// The person's keys when that was read.
    keys: u64,
    last: Option<(Instant, Duration)>,
    /// Since when the menu in the pane has needed a look, until one starts.
    needed: Option<Instant>,
}

enum Look {
    Folder {
        until: Instant,
        original: TermSize,
        setup: bool,
        undrawn: Undrawn,
    },
    /// The client draws for [`SIZE`].
    Large { until: Instant, undrawn: Undrawn },
    /// A larger view for a question in Needs you. Keep it only
    /// while the question is open and the terminal is untouched.
    Question {
        until: Instant,
        input: u64,
        drawn: bool,
        undrawn: Undrawn,
    },
    /// The client has the size of the pane again. Its first whole screen goes out in one piece.
    Back { until: Instant, held: Vec<u8> },
}

impl Looks {
    pub(super) const fn on(&self) -> bool {
        self.on.is_some()
    }

    pub(super) const fn question(&self) -> bool {
        matches!(self.on, Some(Look::Question { .. }))
    }

    pub(super) const fn returning(&self) -> bool {
        matches!(self.on, Some(Look::Back { .. }))
    }

    /// [queue.changed] Return to the pane on the next pass, even
    /// when the client continues to show a question.
    pub(super) fn finish_question(&mut self) {
        if let Some(Look::Question { until, .. }) = &mut self.on {
            *until = Instant::now();
        }
    }

    pub(super) const fn folder(&self) -> bool {
        matches!(self.on, Some(Look::Folder { .. }))
    }

    pub(super) const fn tried_launch(&self) -> bool {
        self.tried_folder || self.tried_setup
    }

    /// Whether this is about a request for permission.
    pub(super) const fn request(&self) -> bool {
        matches!(self.on, Some(Look::Large { .. }))
    }

    /// Whether the approver has to wait for a better view of the request.
    pub(super) const fn awaited(&self) -> bool {
        self.awaited
    }

    /// All of the request whose `menu` the pane shows only in part.
    pub(super) fn whole(&self, menu: &ApprovalRequest) -> Option<ApprovalRequest> {
        let (part, whole) = self.read.as_ref()?;
        if self.request() || !part.same_menu(menu) {
            return None;
        }
        let mut whole = whole.clone()?;
        if whole.choice_count == menu.choice_count {
            whole.selected = menu.selected;
        }
        Some(whole)
    }

    /// The client took an answer. The next menu gets a look of its own at once, also when it
    /// ends in the same rows.
    pub(super) fn answered(&mut self) {
        self.read = None;
        self.of = None;
        self.last = None;
    }

    fn wants(&self, view: &ScreenView, answering: bool) -> bool {
        let Some(menu) = &view.approval else {
            return false;
        };
        if view.remembered {
            return answering;
        }
        let tried = |(part, _): &(ApprovalRequest, _)| part.same_menu(menu);
        menu.unclear.is_some() && !self.read.as_ref().is_some_and(tried)
    }

    /// How long until the next look may start.
    fn wait(&self, now: Instant) -> Duration {
        self.last.map_or(Duration::ZERO, |(at, apart)| {
            apart.saturating_sub(now.saturating_duration_since(at))
        })
    }

    /// The menu is gone, or the person uses it.
    fn forget(&mut self) {
        self.read = None;
        if let Some((_, apart)) = &mut self.last {
            *apart = APART;
        }
    }
}

/// What the session loop knows when it asks for a look.
#[derive(Clone, Copy)]
pub(super) struct Occasion<'a> {
    pub(super) at: Instant,
    /// What the client has of the person's terminal.
    pub(super) size: TermSize,
    /// An answer waits for the whole menu.
    pub(super) answering: bool,
    /// Counts the person's keys. Someone who types needs no look. A pointer that crosses the
    /// pane must not take away what the person can answer.
    pub(super) keys: u64,
    /// Counts the keys and what the pointer did.
    pub(super) input: u64,
    /// Whether they used the keys a moment ago.
    pub(super) typing: bool,
    /// The same for the keys and the pointer.
    pub(super) pointing: bool,
    pub(super) person: &'a InputProgress,
}

/// Only offer a resize when at least one dimension can grow.
pub(super) fn question_size(size: (usize, usize)) -> Option<TermSize> {
    question_size_for(size, 200)
}

pub(super) fn question_size_for((rows, cols): (usize, usize), width: u16) -> Option<TermSize> {
    if (rows >= 80 && cols >= usize::from(width)) || rows > 500 || cols > 500 {
        return None;
    }
    Some(TermSize {
        rows: (rows as u16).max(80),
        cols: (cols as u16).max(width),
    })
}

impl LivePty {
    /// [approvals.judge] During a private setup redraw the client is
    /// already drawing at the larger size. Keep that one request alive
    /// and give the client the latest pane size when setup ends.
    pub(super) fn pane_changed(&mut self, at: Instant, size: TermSize, resized: bool) {
        if let Some(Look::Folder {
            setup: true,
            original,
            ..
        }) = &mut self.looks.on
        {
            *original = size;
            return;
        }
        self.look_ends(at);
        if resized {
            self.redraw_restore = None;
            self.resize(size);
        } else {
            self.force_redraw(size);
        }
    }

    /// Antigravity can repeat the smaller picture before it paints the new one.
    pub(super) fn folder_stood(&self, at: Instant) -> bool {
        !self.looks.folder() || at.saturating_duration_since(self.last_change) >= STANDS
    }

    pub(super) fn clipped_folder(&self, question: &FolderQuestion) -> bool {
        // A short Codex screen can omit the worktree and show only
        // the (possibly abbreviated) root, outside the worker's path.
        match question.repository.as_deref() {
            None => question.folder.is_none(),
            Some(root) => {
                self.provider == ProviderKind::Codex
                    && (root.contains('…')
                        || (question.folder.is_none() && !Path::new(&self.cwd).starts_with(root)))
            }
        }
    }

    /// [approvals.judge] At the smallest sizes even the hints can fall
    /// off the pane. Ask for room once without classifying the visible
    /// fragment as a menu. Only the new screen can authorize a key.
    pub(super) fn setup_out_of_view(&self, view: &ScreenView) -> bool {
        if self.looks.tried_setup
            || (self.screen.cols() >= 12 && self.screen.rows() > 8)
            || !self.screen.redrawn()
            || self.declinable.get().is_some()
            || self.enters_written.get() != 0
            || view.agent_focus
            || view.startup.is_some()
            || view.folder_question.is_some()
            || view.approval.is_some()
            || view.dialog.is_some()
            || view.account_copy.is_some()
        {
            return false;
        }
        let hidden = self.screen.cursor_hidden()
            && self
                .reported
                .as_ref()
                .is_none_or(|r| r.allows_setup(self.provider));
        match self.provider {
            ProviderKind::Antigravity => self
                .reported
                .as_ref()
                .is_some_and(ReportedStatuses::finishing_setup),
            // Claude's primary screen scrolls the entire menu away in
            // one row. Never use the old text to decide what to press.
            ProviderKind::Claude => {
                hidden && !self.screen.alternate() && self.screen.scrollback_len() > 0
            }
            // Codex indents the title by two columns. With no room for
            // text, it can draw the receipt's check mark in the same row.
            ProviderKind::Codex => {
                hidden
                    && self.screen.rows() == 1
                    && self.screen.cols() <= 2
                    && self
                        .screen
                        .visible_lines()
                        .iter()
                        .all(|line| matches!(line.as_str(), "" | "✓"))
            }
            _ => false,
        }
    }

    /// Give clipped setup and folder pages more room once each. The launch
    /// reader must verify the new frame before each key. Hidden replacements
    /// have no host picture to restore.
    // [approvals.judge]
    pub(super) fn fit_folder(
        &mut self,
        at: Instant,
        view: &ScreenView,
        answerer: &FolderAnswerer,
        automatic: bool,
        local: Option<MenuSelection<'_>>,
    ) -> bool {
        let allowed = automatic
            && answerer.enabled()
            && !answerer.answered()
            && answerer.left_to_person().is_none()
            && at.saturating_duration_since(self.started) <= crate::autopilot::STARTUP_WINDOW
            && local.is_none_or(|input| input.generation == 0 && input.read == 0);
        // A recognized setup menu can also repaint on the primary screen.
        // Remember that through blank frames at the larger size.
        let repaints = self.screen.alternate() || self.provider == ProviderKind::Claude;
        if let Some(Look::Folder {
            until,
            original,
            setup,
            ..
        }) = self.looks.on
        {
            let whole =
                self.output_current() && self.screen.frame_complete() && self.screen.redrawn();
            if allowed
                && at < until
                && (repaints || setup)
                && (!whole
                    || view.folder_question.is_some()
                    || view.startup.is_some()
                    || setup && self.screen_erased()
                    || at.saturating_duration_since(self.last_change) < STANDS)
            {
                return false;
            }
            if local.is_some() {
                self.look_ends(at);
            } else {
                self.looks.on = None;
                self.looks.awaited = false;
            }
            // If the pane grew to exactly the private size the kernel
            // would omit SIGWINCH. The host needs the hidden rows too.
            if local.is_some()
                && self.screen.rows() == usize::from(original.rows)
                && self.screen.cols() == usize::from(original.cols)
            {
                self.force_redraw(original);
            } else {
                self.resize(original);
            }
            return true;
        }
        let setup = view.startup == Some(StartupScreen::Clipped) || self.setup_out_of_view(view);
        if !allowed
            || (setup && self.looks.tried_setup)
            || (!setup && self.looks.tried_folder)
            || self.looks.on()
            || self.redraw_restore.is_some()
            || !(repaints || setup)
            || !self.screen.frame_complete()
            || !self.output_current()
        {
            return false;
        }
        let clipped = setup
            || match &view.folder_question {
                Some(q) => self.clipped_folder(q),
                None => {
                    view.menu
                        && vapor_vt::folder_question::has_trust_choice(
                            to_vt_provider(self.provider),
                            &self.screen.visible_lines(),
                        )
                }
            };
        if !clipped {
            return false;
        }
        let (rows, cols) = (self.screen.rows(), self.screen.cols());
        let Some(size) = question_size((rows, cols)) else {
            return false;
        };
        if local.is_some_and(|input| !input.router.input.hold_pointer(input.generation)) {
            return false;
        }
        self.looks.tried_setup |= setup;
        self.looks.tried_folder |= !setup;
        self.looks.on = Some(Look::Folder {
            setup,
            // The sharing page has two separately verified pointer moves.
            until: at + if setup { LIMIT * 4 } else { LIMIT },
            original: TermSize {
                rows: rows as u16,
                cols: cols as u16,
            },
            undrawn: Undrawn::default(),
        });
        self.looks.awaited = true;
        self.resize(size);
        true
    }

    // [queue.unsure] A clipped question may have no safe key. Use the
    // same private redraw and pointer fence as a long permission menu.
    pub(super) fn expand_question(&mut self, local: MenuSelection<'_>) -> bool {
        self.expand_for(local, 200)
    }

    pub(super) fn expand_for(&mut self, local: MenuSelection<'_>, width: u16) -> bool {
        let Some(mut size) = question_size_for((self.screen.rows(), self.screen.cols()), width)
        else {
            return false;
        };
        match self.provider {
            ProviderKind::Codex => {}
            ProviderKind::Grok => {
                // Grok pins the write-in below a scrolling menu. Its
                // option count grows with the height. Preserve wraps.
                size.rows = 200.max(self.screen.rows() as u16);
                size.cols = self.screen.cols() as u16;
            }
            ProviderKind::Antigravity => {
                // A write-in holds up to 4000 bytes. Ask for one line,
                // so the three-row editor cannot hide either end.
                size.rows = self.screen.rows() as u16;
                size.cols = 4096;
            }
            _ => return false,
        }
        if self.looks.on()
            || self.redraw_restore.is_some()
            || !self.output_current()
            || !local.router.input.hold_pointer(local.generation)
        {
            return false;
        }
        self.looks.on = Some(Look::Question {
            until: Instant::now() + LIMIT,
            input: local.generation,
            drawn: false,
            undrawn: Undrawn::default(),
        });
        self.looks.awaited = true;
        self.resize(size);
        true
    }

    /// Passes the client's output on to the person's terminal, or keeps it during a look.
    pub(super) fn show<W: Write>(&mut self, host: &mut W, chunk: &[u8]) -> io::Result<()> {
        match &mut self.looks.on {
            None => host.write_all(chunk)?,
            Some(
                Look::Large { undrawn, .. }
                | Look::Question { undrawn, .. }
                | Look::Folder { undrawn, .. },
            ) => host.write_all(&undrawn.pass(chunk))?,
            Some(Look::Back { held, .. }) => held.extend_from_slice(chunk),
        }
        host.flush()
    }

    /// One pass of the session loop, after the view of the client's screen was read. Returns
    /// whether the view has to be read again.
    pub(super) fn look<W: Write>(
        &mut self,
        host: &mut W,
        view: &ScreenView,
        now: Occasion<'_>,
    ) -> io::Result<bool> {
        let at = now.at;
        let whole_frame = self.screen.frame_complete() && self.output_current();
        let stood = at.saturating_duration_since(self.last_change);
        match &mut self.looks.on {
            Some(Look::Folder { .. }) => return Ok(false),
            None => {
                // Also when the client of the last look is gone.
                now.person.pass_pointer();
                let settled = whole_frame && stood >= APPROVAL_REDRAW_SETTLE;
                let went_on = view.at_empty_prompt || at_work(view.classification);
                let gone = settled && view.approval.is_none() && (went_on || stood >= STANDS);
                if gone || self.looks.keys != now.keys {
                    self.looks.forget();
                }
                self.looks.keys = now.keys;
                let wait = self.looks.wait(at);
                let needed = !now.typing
                    && wait <= APART
                    && self.screen.alternate()
                    && self.redraw_restore.is_none()
                    && self.looks.wants(view, now.answering);
                // The look starts once the pointer and the client rest. The approver waits for
                // that only so long, because the person has to hear of the request.
                let since = self.looks.needed.unwrap_or(at);
                self.looks.needed = needed.then_some(since);
                self.looks.awaited = needed && at.saturating_duration_since(since) < APART * 2;
                if !needed || now.pointing || !settled || !wait.is_zero() {
                    return Ok(false);
                }
                // The person clicks on the picture of their pane, not on what the client draws.
                if !now.person.hold_pointer(now.input) {
                    return Ok(false);
                }
                let again = self.looks.last.map_or(APART, |(_, apart)| apart * 2);
                self.looks.last = Some((at, again));
                self.looks.needed = None;
                self.looks.of.clone_from(&view.approval);
                self.looks.on = Some(Look::Large {
                    until: at + LIMIT,
                    undrawn: Undrawn::default(),
                });
                self.resize(TermSize {
                    rows: now.size.rows.max(SIZE.rows),
                    cols: now.size.cols.max(SIZE.cols),
                });
            }
            Some(Look::Question {
                until,
                input,
                drawn,
                ..
            }) => {
                let complete = whole_frame && self.screen.redrawn();
                let asking = view.person_question() || view.working_question;
                if !*drawn && complete && asking {
                    *drawn = true;
                    *until = at + Duration::from_secs(45);
                }
                // The action already captured all earlier typing, including
                // a search edited inside APART. Only later input cancels it.
                if now.input == *input
                    && at < *until
                    && view.approval.is_none()
                    && (!complete || asking || stood < STANDS)
                {
                    return Ok(false);
                }
                self.look_ends(at);
                self.resize(now.size);
            }
            Some(Look::Large { until, .. }) => {
                let drawn = whole_frame && self.screen.redrawn();
                let shown = view.approval.as_ref().filter(|_| drawn);
                let whole = shown.filter(|menu| menu.unclear.is_none());
                self.looks.awaited = whole.is_none();
                let enough = match whole {
                    Some(_) => !now.answering && stood >= APPROVAL_REDRAW_SETTLE,
                    // The client went on with the answer that it got.
                    None if self.looks.of.is_none() => drawn,
                    None => drawn && stood >= STANDS,
                };
                let enough = enough || at >= *until;
                if !enough && !now.typing && self.screen.alternate() {
                    return Ok(false);
                }
                // A look that was broken off showed nothing.
                let whole = whole.cloned();
                let of = self.looks.of.take().filter(|_| enough);
                self.looks.read = of.map(|part| (part, whole));
                self.look_ends(at);
                self.resize(now.size);
            }
            Some(Look::Back { until, held }) => {
                // Antigravity draws the rows of the last size once more, and only then its own.
                let same = match (&self.looks.read, &view.approval) {
                    (Some((part, _)), Some(menu)) => view.remembered || part.same_menu(menu),
                    (Some(_), None) => false,
                    (None, _) => true,
                };
                let whole = whole_frame && self.screen.redrawn();
                let drawn = whole && (same || stood >= STANDS);
                let left = !self.screen.alternate() || held.len() >= MOST_HELD;
                if !drawn && !left && at < *until {
                    // Codex asks where the cursor is, and draws nothing until it knows. So a
                    // client that goes quiet too early gets its question to the terminal.
                    if !whole && stood >= APPROVAL_REDRAW_SETTLE {
                        let quiet = std::mem::take(held);
                        host.write_all(&quiet).and_then(|()| host.flush())?;
                    }
                    return Ok(false);
                }
                host.write_all(held).and_then(|()| host.flush())?;
                now.person.pass_pointer();
                self.looks.on = None;
                self.looks.awaited = false;
                // The client can draw the menu's rows in another way than before.
                let provider = to_vt_provider(self.provider);
                if let Some(menu) = vapor_vt::read_approval_request(provider, &self.screen)
                    && let Some((part, whole)) = &mut self.looks.read
                    && whole.as_ref().unwrap_or(part).could_be(&menu)
                {
                    *part = menu;
                }
                // A client that hadn't read the large size yet finds the one it had, and draws
                // nothing. Vapor goes by a row only when the client drew it for its size.
                if !left && !self.screen.redrawn() {
                    self.force_redraw(now.size);
                }
            }
        }
        Ok(true)
    }

    /// The caller gives the client the size of the pane.
    pub(super) fn look_ends(&mut self, now: Instant) {
        if let Some(
            Look::Large { undrawn, .. }
            | Look::Question { undrawn, .. }
            | Look::Folder { undrawn, .. },
        ) = &self.looks.on
        {
            self.looks.on = Some(Look::Back {
                until: now + LIMIT,
                held: undrawn.begun(),
            });
            self.looks.awaited = true;
        }
    }

    /// The client is gone. What it drew last belongs on the person's terminal.
    pub(super) fn look_over<W: Write>(&mut self, host: &mut W) {
        if let Some(Look::Back { held, .. }) = self.looks.on.take() {
            let _ = host.write_all(&held).and_then(|()| host.flush());
        }
    }
}
