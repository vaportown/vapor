// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Supervision that keeps a wrapped agent moving and says when it cannot.
//!
//! Three small state machines, each a pure function of what the session loop observed and
//! the time it observed it, so every rule is unit-tested without a terminal:
//!
//! - [`FolderAnswerer`] answers the folder question a client asks at launch, and
//!   [`AccountCopier`] Claude Code's questions about a conversation another account
//!   started, with the same rules.
//! - [`StatusTracker`] turns the client's own status reports (or, without them, the screen)
//!   into `SessionStatus` events, so "needs you" means a person really is being waited on.
//! - [`Continuation`] retypes a turn that died of a transient failure.
//!
//! All three act on structure the session loop has already read. None of them matches
//! phrases, and each stops for good once a person types.
//!
//! A fourth, [`Inbox`], types the one-line messages the daemon holds for the session,
//! under the same rules as [`Continuation`].

use crate::approvals::ApprovalNotice;
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant, SystemTime};

use vapor_core::typed_input::{self, TypedTextRefused};
use vapor_proto::home::client_prompt_hint;
use vapor_proto::session_input;
use vapor_proto::{
    AttentionKind, InboxMessage, InboxSettle, LiveActivity, PoolEvent, SessionActivity, SessionId,
    TaskAttention,
};
use vapor_providers::interrupted::{
    CONTINUE_PROMPT, ContinuationDecision, ContinuationPolicy, TOO_MANY, TurnFailure,
};
use vapor_vt::{
    AccountCopyQuestion, AccountCopyStage, AddedFolder, BlockedKind, FolderQuestion, FolderStep,
    ImportsQuestion, ProgramStatus, ResumeQuestion, StartupPage, StatusReport, VtScreen,
};

// ---------------------------------------------------------------------------
// Pace
// ---------------------------------------------------------------------------

/// How long supervision waits at each step. The defaults are the values to run with; a
/// test or a simulation that drives a mock client can shorten them all in proportion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pace {
    /// The client must have been silent this long, so a question is not still being drawn.
    pub output_quiet: Duration,
    /// A menu must have been on the screen this long before Vapor presses a key in it. Claude
    /// Code loses every key of the first 150 ms, so that somebody who is typing doesn't answer
    /// a menu by accident.
    pub menu_ready: Duration,
    /// A reading of the folder question must have stood this long before it is acted on.
    pub settle: Duration,
    /// Extra patience per arrow key already sent, for a client that redraws slowly.
    pub settle_per_move: Duration,
    pub settle_cap: Duration,
    /// Kept for callers that construct a Pace. Time alone cannot authorize another arrow.
    pub resend_after: Duration,
    /// Time from first seeing the folder question to giving up on answering it.
    pub deadline: Duration,
    /// After Enter, how long the answered question may stay on screen before it counts as
    /// waiting on the person after all.
    pub answer_grace: Duration,
    /// A request must stand this long before it is reported as needing a person, so a
    /// prompt that is answered or redrawn within a moment never raises a badge.
    pub needs_you_hold: Duration,
    /// The same when the client asks for a sign-in. Vapor first looks for another login that
    /// can go on with the turn, and says so itself when there is none.
    pub sign_in_hold: Duration,
    /// The session must have sat at an empty prompt this long before its conversation is
    /// read for a failed turn.
    pub idle_settle: Duration,
    /// While idle the conversation is read again this often, in case the client did not
    /// report the turn that failed.
    pub idle_recheck: Duration,
    /// Pause between typing the continue sentence and pressing Enter.
    pub enter_delay: Duration,
    /// Wait for a pasted line to appear in the composer. An inbox redraw in
    /// progress at this deadline can finish within the same 90 second budget
    /// as the retries. The message's own expiry always takes precedence.
    pub echo_wait: Duration,
    /// How long text that Vapor typed may stand in the editor before the session asks for the
    /// person.
    pub text_waits: Duration,
    /// The least time between two reports of the client's window title to the daemon.
    pub title_report_pause: Duration,
    /// How often the profile is read for the conversation a copy made, after the client
    /// copied one to this account.
    pub copy_watch_every: Duration,
    /// When no harness could take over at a limit, the pool is walked again at the
    /// earliest reset Vapor knows of, but never sooner than this.
    pub rewalk_floor: Duration,
    /// When no reset time is known, the pool is walked again after this long.
    pub rewalk_unknown: Duration,
    /// The longest a session at its limit waits before walking the pool again.
    pub rewalk_ceiling: Duration,
    /// How long a refusal must stay on the screen before Vapor takes it for the limit while
    /// the client says that it works. A turn that began after the refusal says so before it is
    /// painted, and a busy machine can need seconds for that. Background work says the same for
    /// as long as it runs, and never paints over the refusal.
    pub limit_background_grace: Duration,
    /// After this long without a key, the person has left the pane. Until then a limit is
    /// theirs to answer, and their session waits for no other one.
    pub person_left: Duration,
    /// How long the client of an interrupted turn waits for the daemon's word before it opens.
    /// A word that comes later is typed.
    pub launch_word: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            output_quiet: Duration::from_millis(200),
            menu_ready: Duration::from_millis(300),
            settle: Duration::from_millis(250),
            settle_per_move: Duration::from_millis(300),
            settle_cap: Duration::from_millis(1200),
            resend_after: Duration::from_millis(1500),
            deadline: Duration::from_secs(8),
            answer_grace: Duration::from_secs(3),
            needs_you_hold: Duration::from_millis(600),
            sign_in_hold: Duration::from_secs(10),
            idle_settle: Duration::from_millis(1500),
            idle_recheck: Duration::from_secs(20),
            enter_delay: Duration::from_millis(150),
            echo_wait: Duration::from_secs(30),
            text_waits: Duration::from_secs(60),
            title_report_pause: Duration::from_secs(2),
            copy_watch_every: Duration::from_millis(500),
            rewalk_floor: Duration::from_secs(60),
            rewalk_unknown: Duration::from_secs(30 * 60),
            rewalk_ceiling: Duration::from_secs(6 * 3600),
            limit_background_grace: Duration::from_secs(5),
            person_left: Duration::from_secs(60),
            launch_word: Duration::from_secs(3),
        }
    }
}

impl Pace {
    /// Time left for a paste to appear once its first Enter is due.
    pub(crate) fn echo_grace(&self) -> Duration {
        self.echo_wait
            .saturating_sub(self.enter_delay)
            .max(self.answer_grace)
    }

    /// The longest wait after an Enter into a client that showed the typed text late.
    fn late_enter_grace(&self) -> Duration {
        self.echo_wait * 2 / 3
    }

    /// How long the session has to start a turn after an Enter that went in `took`
    /// after the text. A client that showed the text late takes Enter as slowly, so
    /// it gets as long again, up to a cap, before another Enter or a verdict.
    fn enter_grace(&self, took: Duration) -> Duration {
        if took <= self.enter_delay + self.answer_grace {
            self.answer_grace
        } else {
            took.min(self.late_enter_grace()).max(self.answer_grace)
        }
    }

    /// Every wait divided by `factor`.
    #[must_use]
    pub fn faster(self, factor: u32) -> Self {
        let factor = factor.max(1);
        Self {
            output_quiet: self.output_quiet / factor,
            menu_ready: self.menu_ready / factor,
            settle: self.settle / factor,
            settle_per_move: self.settle_per_move / factor,
            settle_cap: self.settle_cap / factor,
            resend_after: self.resend_after / factor,
            deadline: self.deadline / factor,
            answer_grace: self.answer_grace / factor,
            needs_you_hold: self.needs_you_hold / factor,
            sign_in_hold: self.sign_in_hold / factor,
            idle_settle: self.idle_settle / factor,
            idle_recheck: self.idle_recheck / factor,
            enter_delay: self.enter_delay / factor,
            echo_wait: self.echo_wait / factor,
            // The pauses between two Enters stay as they are, too.
            text_waits: self.text_waits,
            title_report_pause: self.title_report_pause / factor,
            copy_watch_every: self.copy_watch_every / factor,
            rewalk_floor: self.rewalk_floor / factor,
            rewalk_unknown: self.rewalk_unknown / factor,
            rewalk_ceiling: self.rewalk_ceiling / factor,
            limit_background_grace: self.limit_background_grace / factor,
            person_left: self.person_left / factor,
            launch_word: self.launch_word / factor,
        }
    }
}

/// The pause before the next Enter when the client has left the text in its editor.
pub(crate) fn enter_pause(enters: usize) -> Duration {
    Duration::from_secs([1, 3, 10, 30].get(enters).copied().unwrap_or(60))
}

pub(crate) const TEXT_WAITS: &str =
    "Text that Vapor typed waits in the editor. Press Enter to send it.";

// ---------------------------------------------------------------------------
// Terminal modes the child has switched on
// ---------------------------------------------------------------------------

const BRACKETED_PASTE_START: &[u8] = b"\x1b[200~";
const BRACKETED_PASTE_END: &[u8] = b"\x1b[201~";

/// Kitty keeps separate stacks on the primary and alternate screens. Only
/// pushes by this child belong to Vapor when the child stops.
#[derive(Debug, Default)]
struct Keyboard {
    pushes: VecDeque<u8>,
    modify_other_keys: Option<u8>,
}

impl Keyboard {
    fn empty(&self) -> bool {
        self.pushes.is_empty() && self.modify_other_keys.is_none()
    }

    fn observe(&mut self, prefix: u8, params: &[u8], end: u8) {
        // Bound both retained state and the number of commands at handoff.
        const MAX_PUSHES: usize = 16;
        let number = || std::str::from_utf8(params).ok()?.parse::<u8>().ok();
        match (prefix, end) {
            (b'>', b'u') => {
                let Some(flags @ 0..=31) = number() else {
                    return;
                };
                if self.pushes.len() == MAX_PUSHES {
                    self.pushes.pop_front();
                }
                self.pushes.push_back(flags);
            }
            (b'<', b'u') => {
                let count = if params.is_empty() {
                    1
                } else {
                    number().unwrap_or(0)
                };
                self.pushes
                    .truncate(self.pushes.len().saturating_sub(usize::from(count)));
            }
            (b'>', b'm') => match params {
                b"4" => self.modify_other_keys = None,
                [b'4', b';', level @ b'0'..=b'2'] => self.modify_other_keys = Some(*level),
                _ => {}
            },
            _ => {}
        }
    }

    fn reset(&self, out: &mut Vec<u8>) {
        if self.modify_other_keys.is_some() {
            out.extend_from_slice(b"\x1b[>4m");
        }
        for _ in &self.pushes {
            out.extend_from_slice(b"\x1b[<u");
        }
    }

    fn restore(&self, out: &mut Vec<u8>) {
        // Codex disables modifyOtherKeys before pushing Kitty flags. Claude
        // Code enables it after the push.
        if self.modify_other_keys == Some(b'0') {
            out.extend_from_slice(b"\x1b[>4;0m");
        }
        for flags in &self.pushes {
            out.extend_from_slice(format!("\x1b[>{flags}u").as_bytes());
        }
        if let Some(level @ b'1'..=b'2') = self.modify_other_keys {
            out.extend_from_slice(b"\x1b[>4;");
            out.extend_from_slice(&[level, b'm']);
        }
    }
}

/// Private modes used to encode input and transfer a terminal to a replacement client.
#[derive(Debug, Default)]
pub struct TermModes {
    pub app_cursor: bool,
    pub alt_screen: bool,
    pub mouse_x10: bool,
    pub mouse_button: bool,
    pub mouse_any: bool,
    pub focus_events: bool,
    pub mouse_sgr: bool,
    mouse_rxvt: bool,
    mouse_pixels: bool,
    pub bracketed_paste: bool,
    /// A replacement that enabled paste during startup must finish
    /// preparing the draft even if it turns the mode off for a redraw.
    pub(crate) enabled_paste: bool,
    pub cursor_hidden: bool,
    alternate_scroll: Option<bool>,
    color_events: bool,
    synchronized_output: bool,
    primary: Keyboard,
    alternate: Keyboard,
    carry: Vec<u8>,
}

impl TermModes {
    /// A client that balanced its own modes needs no output after its last line.
    pub(crate) fn needs_reset(&self) -> bool {
        self.alt_screen
            || self.app_cursor
            || self.mouse_x10
            || self.mouse_button
            || self.mouse_any
            || self.focus_events
            || self.mouse_sgr
            || self.mouse_rxvt
            || self.mouse_pixels
            || self.bracketed_paste
            || self.cursor_hidden
            || self.alternate_scroll == Some(false)
            || self.color_events
            || self.synchronized_output
            || !self.primary.empty()
            || !self.alternate.empty()
    }

    /// Leave the banner on the primary screen. Unwind each stack while its
    /// screen is selected, even if the client left the alternate screen early.
    #[must_use]
    pub fn reset_bytes(&self) -> Vec<u8> {
        let mut out = b"\x1b[?2026l\x1b[?1l".to_vec();
        if self.alt_screen || !self.alternate.empty() {
            if !self.alt_screen {
                out.extend_from_slice(b"\x1b[?1049h");
            }
            self.alternate.reset(&mut out);
            out.extend_from_slice(b"\x1b[?1049l");
        }
        self.primary.reset(&mut out);
        if self.alternate_scroll == Some(false) {
            out.extend_from_slice(b"\x1b[?1007h");
        }
        if self.color_events {
            out.extend_from_slice(b"\x1b[?2031l");
        }
        if self.mouse_rxvt {
            out.extend_from_slice(b"\x1b[?1015l");
        }
        if self.mouse_pixels {
            out.extend_from_slice(b"\x1b[?1016l");
        }
        out.extend_from_slice(
            b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1004l\x1b[?1006l\x1b[?2004l\x1b[?25h",
        );
        out
    }

    /// Keep only a partial control sequence, regardless of the size of a read.
    pub fn feed(&mut self, chunk: &[u8]) {
        let mut seq = std::mem::take(&mut self.carry);
        for &byte in chunk {
            if byte == 0x1b {
                seq.clear();
                seq.push(byte);
                continue;
            }
            match seq.as_slice() {
                [] => {}
                [0x1b] if byte == b'[' => seq.push(byte),
                [0x1b, b'['] if matches!(byte, b'?' | b'>' | b'<') => seq.push(byte),
                [_, _, prefix, params @ ..] => {
                    if byte.is_ascii_digit() || byte == b';' {
                        if params.len() < 32 {
                            seq.push(byte);
                            continue;
                        }
                    } else {
                        self.mode(*prefix, params, byte);
                    }
                    seq.clear();
                }
                _ => seq.clear(),
            }
        }
        self.carry = seq;
    }

    fn mode(&mut self, prefix: u8, params: &[u8], end: u8) {
        if prefix == b'?' && matches!(end, b'h' | b'l') {
            let on = end == b'h';
            for param in params.split(|b| *b == b';') {
                match param {
                    b"1" => self.app_cursor = on,
                    b"25" => self.cursor_hidden = !on,
                    b"47" | b"1047" | b"1049" => self.alt_screen = on,
                    b"1000" => self.mouse_x10 = on,
                    b"1002" => self.mouse_button = on,
                    b"1003" => self.mouse_any = on,
                    b"1004" => self.focus_events = on,
                    b"1006" => {
                        self.mouse_sgr = on;
                        self.mouse_pixels = false;
                    }
                    b"1007" => self.alternate_scroll = Some(on),
                    b"1015" => self.mouse_rxvt = on,
                    b"1016" => self.mouse_pixels = on,
                    b"2004" => {
                        self.bracketed_paste = on;
                        self.enabled_paste |= on;
                    }
                    b"2026" => self.synchronized_output = on,
                    b"2031" => self.color_events = on,
                    _ => {}
                }
            }
        } else if self.alt_screen {
            self.alternate.observe(prefix, params, end);
        } else {
            self.primary.observe(prefix, params, end);
        }
    }

    /// Restore both screens before the first frame, ending on the active one.
    #[must_use]
    pub fn restore_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let active = if self.alt_screen {
            self.primary.restore(&mut out);
            out.extend_from_slice(b"\x1b[?1049h");
            &self.alternate
        } else {
            if !self.alternate.empty() {
                out.extend_from_slice(b"\x1b[?1049h");
                self.alternate.restore(&mut out);
                out.extend_from_slice(b"\x1b[?1049l");
            }
            &self.primary
        };
        if self.app_cursor {
            out.extend_from_slice(b"\x1b[?1h");
        }
        if self.mouse_x10 {
            out.extend_from_slice(b"\x1b[?1000h");
        }
        if self.mouse_button {
            out.extend_from_slice(b"\x1b[?1002h");
        }
        if self.mouse_any {
            out.extend_from_slice(b"\x1b[?1003h");
        }
        if self.focus_events {
            out.extend_from_slice(b"\x1b[?1004h");
        }
        if self.mouse_rxvt {
            out.extend_from_slice(b"\x1b[?1015h");
        }
        if self.mouse_sgr {
            out.extend_from_slice(b"\x1b[?1006h");
        }
        // The last of these three counts.
        if self.mouse_pixels {
            out.extend_from_slice(b"\x1b[?1016h");
        }
        if let Some(scroll) = self.alternate_scroll {
            out.extend_from_slice(if scroll {
                b"\x1b[?1007h"
            } else {
                b"\x1b[?1007l"
            });
        }
        if self.bracketed_paste {
            out.extend_from_slice(b"\x1b[?2004h");
        }
        if self.color_events {
            out.extend_from_slice(b"\x1b[?2031h");
        }
        active.restore(&mut out);
        if self.cursor_hidden {
            out.extend_from_slice(b"\x1b[?25l");
        }
        out
    }

    /// The bytes of `step` in the cursor-key mode the child is in.
    #[must_use]
    pub fn key_for(&self, step: FolderStep) -> &'static [u8] {
        match (step, self.app_cursor) {
            (FolderStep::MoveDown, true) => b"\x1bOB",
            (FolderStep::MoveUp, true) => b"\x1bOA",
            (FolderStep::MoveRight, true) => b"\x1bOC",
            _ => step.key_bytes(),
        }
    }

    /// `text` as the child expects typed-in text: one bracketed paste when it asked for
    /// those, so a long sentence arrives whole rather than as keystrokes.
    ///
    /// Every prompt Vapor types into a client goes through here. Its lines are first
    /// joined into one, with a tab typed as a space outside a bracketed paste; then text
    /// that still holds a character the client may read as something other than text,
    /// or that is too long, is refused whole ([`typed_input::typed_line`]).
    ///
    /// # Errors
    ///
    /// Why the text was refused. No bytes are produced for refused text, so nothing of it
    /// can be written.
    pub fn typed_text(&self, text: &str) -> Result<Vec<u8>, TypedTextRefused> {
        let line = typed_input::typed_line(text, self.bracketed_paste)?;
        Ok(if self.bracketed_paste {
            let mut bytes = BRACKETED_PASTE_START.to_vec();
            bytes.extend_from_slice(line.as_bytes());
            bytes.extend_from_slice(BRACKETED_PASTE_END);
            bytes
        } else {
            line.into_bytes()
        })
    }
}

// ---------------------------------------------------------------------------
// The folder question at launch
// ---------------------------------------------------------------------------

/// How long after a client starts its folder question is still a launch question.
pub(crate) const STARTUP_WINDOW: Duration = Duration::from_secs(300);
/// Arrow keys sent in total before giving up.
const MAX_MOVES: u32 = 4;

/// Why a launch question was left for the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftToPerson {
    /// A person typed in this terminal: the session is theirs.
    Typed,
    /// The person turned off automatic answers while this question stood.
    Disabled,
    /// The question names a folder other than the one the session was started in, a
    /// repository that the session may not answer for, or an account other than the one the
    /// profile is signed in to.
    OtherFolder,
    /// The person said no to the folder on a login of this client, or nobody can tell. Or the
    /// session moved there, and they trust it on no login.
    Declined,
    /// The pointer never reached the accepting choice.
    Stuck,
}

/// A question a client asks at launch that the wrapper may answer: a menu with one
/// accepting choice, about something the wrapper can check.
pub trait LaunchQuestion: Clone + PartialEq {
    /// The next key toward the accepting choice.
    fn next_step(&self) -> FolderStep;
    /// Whether the question is only about what `allowed` names, and at most a repository
    /// whose root is one of `repositories`. `None` when the question names nothing to check,
    /// which leaves it unverified.
    fn names_only(&self, allowed: &[String], repositories: &[String]) -> Option<bool>;
    /// Whether the same question shows the one move the client was asked to make.
    /// A reader that cannot check the pointer must leave the next key to the person.
    fn follows_arrow(&self, _previous: &Self) -> bool {
        false
    }
}

fn one_row_closer(previous: usize, current: usize, target: usize) -> bool {
    previous.abs_diff(current) == 1 && current.abs_diff(target) < previous.abs_diff(target)
}

impl LaunchQuestion for FolderQuestion {
    fn next_step(&self) -> FolderStep {
        FolderQuestion::next_step(self)
    }

    fn names_only(&self, allowed: &[String], repositories: &[String]) -> Option<bool> {
        FolderQuestion::names_only(self, allowed, repositories)
    }

    fn follows_arrow(&self, previous: &Self) -> bool {
        self.provider == previous.provider
            && self.folder == previous.folder
            && self.repository == previous.repository
            && self.choice_count == previous.choice_count
            && self.accept == previous.accept
            && one_row_closer(previous.selected, self.selected, self.accept)
    }
}

impl LaunchQuestion for AccountCopyQuestion {
    fn next_step(&self) -> FolderStep {
        AccountCopyQuestion::next_step(self)
    }

    /// `allowed` holds the account the profile is signed in to. With none known the copy is
    /// never confirmed.
    fn names_only(&self, allowed: &[String], _repositories: &[String]) -> Option<bool> {
        Some(allowed.iter().any(|login| self.copies_to(login)))
    }

    fn follows_arrow(&self, previous: &Self) -> bool {
        self.stage == previous.stage
            && self.login == previous.login
            && self.choice_count == previous.choice_count
            && self.accept == previous.accept
            && one_row_closer(previous.selected, self.selected, self.accept)
    }
}

impl LaunchQuestion for AddedFolder {
    fn next_step(&self) -> FolderStep {
        AddedFolder::next_step(self)
    }

    /// `allowed` holds a folder that the person added in this session.
    fn names_only(&self, allowed: &[String], _repositories: &[String]) -> Option<bool> {
        Some(allowed.iter().any(|folder| self.names(folder)))
    }

    fn follows_arrow(&self, previous: &Self) -> bool {
        self.moved_from(previous)
    }
}

impl LaunchQuestion for ResumeQuestion {
    fn next_step(&self) -> FolderStep {
        ResumeQuestion::next_step(self)
    }

    /// It is about the conversation that Vapor opened.
    fn names_only(&self, _: &[String], _: &[String]) -> Option<bool> {
        Some(true)
    }

    fn follows_arrow(&self, previous: &Self) -> bool {
        self.accept == previous.accept
            && one_row_closer(previous.selected, self.selected, self.accept)
    }
}

impl LaunchQuestion for ImportsQuestion {
    fn next_step(&self) -> FolderStep {
        ImportsQuestion::next_step(self)
    }

    /// Whoever reads it has the person's answer for this project.
    fn names_only(&self, _: &[String], _: &[String]) -> Option<bool> {
        Some(true)
    }

    fn follows_arrow(&self, previous: &Self) -> bool {
        self.accept == previous.accept
            && one_row_closer(previous.selected, self.selected, self.accept)
    }
}

// [approvals.judge] The reader has verified the whole page. In
// particular, Enter on SharingOff would turn data sharing on.
impl LaunchQuestion for StartupPage {
    fn next_step(&self) -> FolderStep {
        match self {
            Self::SharingOff => FolderStep::MoveDown,
            Self::Previous => FolderStep::MoveRight,
            Self::Done | Self::Theme | Self::SecurityNotes | Self::SignedIn => FolderStep::Confirm,
        }
    }

    fn names_only(&self, _: &[String], _: &[String]) -> Option<bool> {
        Some(true)
    }

    fn follows_arrow(&self, previous: &Self) -> bool {
        // The focused control on the next page may vary on a resumed
        // setup. Once we move it, only the expected next control counts.
        matches!(
            (previous, self),
            (
                Self::Theme,
                Self::SharingOff | Self::Previous | Self::Done | Self::SecurityNotes
            ) | (Self::SharingOff, Self::Previous)
                | (Self::Previous, Self::Done)
        )
    }
}

/// Answers one launch question, one key at a time.
///
/// Enter is sent exactly once, only while the pointer is drawn on the accepting choice,
/// only for what the session may answer for (its own folder, its own account), and never
/// after a person has typed.
#[derive(Debug)]
pub struct LaunchAnswerer<Q> {
    reading: Option<Q>,
    answered: bool,
    last_sent: Option<Instant>,
    allowed_folders: Vec<String>,
    /// Roots of repositories around the session's folder that an answer may cover.
    repositories: Vec<String>,
    /// More such roots, from a thread that is still reading what the person trusts.
    trusted: Option<Receiver<Vec<String>>>,
    started: Instant,
    enabled: bool,
    moves: u32,
    reading_since: Instant,
    first_seen: Option<Instant>,
    left: Option<LeftToPerson>,
    acted_on: Option<Q>,
    /// The moves, `acted_on`, and `last_sent` from before the last key.
    undo: Option<(u32, Option<Q>, Option<Instant>)>,
    pace: Pace,
}

/// Answers the folder question a client asks at launch.
pub type FolderAnswerer = LaunchAnswerer<FolderQuestion>;
/// Answers for one folder beside the session's own. Claude Code asks about one after the other.
pub(crate) type AddedAnswerer = LaunchAnswerer<AddedFolder>;

impl LaunchAnswerer<StartupPage> {
    pub(crate) fn at_launch(folder: &FolderAnswerer) -> Self {
        Self::new(folder.enabled, Vec::new(), folder.started, folder.pace)
    }

    /// Start a new deadline on the next page. Keep the last key until
    /// its successor settles so a repaint cannot confirm the theme twice.
    pub(crate) fn advance(&mut self, page: StartupPage) {
        if self.answered()
            && self
                .acted_on
                .as_ref()
                .is_some_and(|last| page.follows_arrow(last))
        {
            self.answered = false;
            self.first_seen = None;
        }
    }
}

impl<Q: LaunchQuestion> LaunchAnswerer<Q> {
    /// `allowed_folders` is what the question may name: the session's folder in every
    /// spelling the client may print, or the account the profile is signed in to.
    #[must_use]
    pub fn new(enabled: bool, allowed_folders: Vec<String>, started: Instant, pace: Pace) -> Self {
        Self {
            enabled,
            pace,
            allowed_folders,
            repositories: Vec::new(),
            trusted: None,
            started,
            first_seen: None,
            reading: None,
            reading_since: started,
            acted_on: None,
            undo: None,
            last_sent: None,
            moves: 0,
            answered: false,
            left: None,
        }
    }

    /// An answerer for another question of the same client.
    pub(crate) fn beside<R: LaunchQuestion>(&self) -> LaunchAnswerer<R> {
        LaunchAnswerer::new(true, Vec::new(), self.started, self.pace)
    }

    /// Whether this one is for what the question names.
    pub(crate) fn is_for(&self, question: &Q) -> bool {
        question.names_only(&self.allowed_folders, &self.repositories) == Some(true)
    }

    /// Lets an answer cover the repositories with these roots.
    #[must_use]
    pub(crate) fn for_repositories(mut self, roots: Vec<String>) -> Self {
        self.repositories = roots;
        self
    }

    /// Lets an answer also cover the roots that `trusted` brings. Every question waits for
    /// them. If they never come, it is the person's, also about the session's own folder.
    #[must_use]
    pub(crate) fn for_trusted(mut self, trusted: Option<Receiver<Vec<String>>>) -> Self {
        self.trusted = trusted;
        self
    }

    /// An answerer that never answers: for a child that is past its launch.
    #[must_use]
    pub fn finished(now: Instant) -> Self {
        let mut answerer = Self::new(false, Vec::new(), now, Pace::default());
        answerer.answered = true;
        answerer
    }

    /// Whether this answerer is enabled for automatic replies.
    #[must_use]
    pub(crate) const fn enabled(&self) -> bool {
        self.enabled
    }

    /// Whether a question is on screen that this answerer is still going to answer. While
    /// it is, the session does not need a person.
    #[must_use]
    pub fn engaged(&self) -> bool {
        self.enabled && self.reading.is_some() && !self.answered && self.left.is_none()
    }

    /// Whether the wrapper is dealing with the question itself: still answering it, or it
    /// just pressed Enter and the client has not redrawn yet.
    #[must_use]
    pub fn answering(&self, now: Instant) -> bool {
        self.engaged()
            || (self.answered
                && self
                    .last_sent
                    .is_some_and(|sent| now.duration_since(sent) < self.pace.answer_grace))
    }

    /// Why the question was left alone, if it was.
    #[must_use]
    pub fn left_to_person(&self) -> Option<LeftToPerson> {
        self.left
    }

    /// Preserve a question already being answered for the person after a policy change.
    pub(crate) fn yield_current(&mut self) {
        if self.first_seen.is_some() && !self.answered && self.left.is_none() {
            self.left = Some(LeftToPerson::Disabled);
        }
    }

    /// Nobody may answer for now. After that the question has its whole time again.
    pub(crate) fn begin_again(&mut self) {
        self.first_seen = None;
    }

    /// Whether Enter went to the accepting choice.
    #[must_use]
    pub fn answered(&self) -> bool {
        self.answered && self.last_sent.is_some()
    }

    /// The key to send now, if any. Call whenever the screen was read and on every idle
    /// tick; `question` is the current reading and `quiet_for` the time since the child
    /// last wrote anything.
    pub fn observe(
        &mut self,
        now: Instant,
        question: Option<&Q>,
        quiet_for: Duration,
        person_typed: bool,
        modes: &TermModes,
    ) -> Option<&'static [u8]> {
        if !self.enabled || self.answered || self.left.is_some() {
            return None;
        }
        if person_typed {
            self.left = Some(LeftToPerson::Typed);
            return None;
        }
        if self.reading.as_ref() != question {
            self.reading = question.cloned();
            self.reading_since = now;
        }
        let question = question?;
        if now.duration_since(self.started) > STARTUP_WINDOW {
            self.left = Some(LeftToPerson::Stuck);
            return None;
        }
        if let Some(trusted) = &self.trusted {
            match trusted.try_recv() {
                Ok(roots) => self.repositories.extend(roots),
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    self.left = Some(LeftToPerson::Declined);
                    return None;
                }
            }
            self.trusted = None;
        }
        if question.names_only(&self.allowed_folders, &self.repositories) != Some(true) {
            self.left = Some(LeftToPerson::OtherFolder);
            return None;
        }
        let first_seen = *self.first_seen.get_or_insert(now);
        if now.duration_since(first_seen) > self.pace.deadline {
            self.left = Some(LeftToPerson::Stuck);
            return None;
        }
        let pace = self.pace;
        let settle = (pace.settle + pace.settle_per_move * self.moves)
            .min(pace.settle_cap)
            .max(pace.menu_ready);
        if quiet_for < pace.output_quiet || now.duration_since(self.reading_since) < settle {
            return None;
        }

        // A slow redraw and a lost arrow look identical. A second arrow can
        // overshoot the target. Keep the original deadline through blank frames.
        if let Some(previous) = &self.acted_on {
            if previous == question {
                return None;
            }
            if !question.follows_arrow(previous) {
                self.left = Some(LeftToPerson::Stuck);
                return None;
            }
        }
        let step = question.next_step();
        let before = (self.moves, self.acted_on.clone(), self.last_sent);
        if step == FolderStep::Confirm {
            self.answered = true;
        } else {
            if self.moves >= MAX_MOVES {
                self.left = Some(LeftToPerson::Stuck);
                return None;
            }
            self.moves += 1;
        }
        self.undo = Some(before);
        self.acted_on = Some(question.clone());
        self.last_sent = Some(now);
        Some(modes.key_for(step))
    }

    /// The client wrote something before the key could go out, so it never got the key. The
    /// next pass reads that and decides again, until the same deadline.
    pub(crate) fn key_deferred_for_output(&mut self) {
        if let Some((moves, acted_on, last_sent)) = self.undo.take() {
            self.answered = false;
            (self.moves, self.acted_on, self.last_sent) = (moves, acted_on, last_sent);
        }
    }

    /// A withheld or failed key cannot confirm the displayed choice. The
    /// client may have consumed part of the write, so leave the next key to
    /// the person.
    pub(crate) fn key_withheld(&mut self) {
        self.answered = false;
        self.last_sent = None;
        self.left = Some(LeftToPerson::Stuck);
    }
}

// ---------------------------------------------------------------------------
// A conversation another account started
// ---------------------------------------------------------------------------

/// Answers Claude Code's two questions about a resumed conversation that another account
/// started: "Copy to <account> and continue", then "Continue". Copying is what a switch to
/// another harness needs to keep the conversation; the client makes a new conversation id
/// for the copy on the signed-in account and leaves the original where it was.
///
/// Each question is answered like the folder question ([`LaunchAnswerer`]): arrow keys
/// one at a time, Enter only on the copying choice, never "Change login", never after a
/// person has typed, and only for the account the profile is signed in to, which both
/// questions name. With that account unknown neither question is answered. The second
/// question is answered only after this copier chose to copy on the first.
#[derive(Debug)]
pub struct AccountCopier {
    other: LaunchAnswerer<AccountCopyQuestion>,
    confirm: LaunchAnswerer<AccountCopyQuestion>,
    copied_at: Option<SystemTime>,
    /// The signed-in login is still being looked up: no key, and no person needed yet.
    login_pending: bool,
}

impl AccountCopier {
    /// `login` is the email address the profile is signed in to, when it is known.
    #[must_use]
    pub fn new(enabled: bool, login: Option<String>, started: Instant, pace: Pace) -> Self {
        let allowed: Vec<String> = login.into_iter().collect();
        Self {
            other: LaunchAnswerer::new(enabled, allowed.clone(), started, pace),
            confirm: LaunchAnswerer::new(enabled, allowed, started, pace),
            copied_at: None,
            login_pending: false,
        }
    }

    /// Holds the copier while the signed-in login is looked up. Until
    /// [`Self::learn_login`] it sends no key and counts as answering, so the session waits
    /// for the lookup rather than asking for the person. Only before the copier has acted
    /// or left a question, and only when it is switched on.
    pub fn await_login(&mut self) {
        self.login_pending = self.other.enabled
            && self.other.first_seen.is_none()
            && self.other.left.is_none()
            && self.confirm.left.is_none();
    }

    /// The login the lookup found, or `None` when it found none it can trust. It replaces
    /// the login the copier was made with. Only the first answer after
    /// [`Self::await_login`] counts.
    pub fn learn_login(&mut self, login: Option<String>) {
        if !self.login_pending {
            return;
        }
        self.login_pending = false;
        let allowed: Vec<String> = login.into_iter().collect();
        self.other.allowed_folders.clone_from(&allowed);
        self.confirm.allowed_folders = allowed;
    }

    /// Whether the login is still being looked up.
    #[must_use]
    pub fn awaits_login(&self) -> bool {
        self.login_pending
    }

    /// The key to send now, if any. Call whenever the screen was read and on every idle
    /// tick, with the question on screen.
    pub fn observe(
        &mut self,
        now: Instant,
        question: Option<&AccountCopyQuestion>,
        quiet_for: Duration,
        person_typed: bool,
        modes: &TermModes,
    ) -> Option<&'static [u8]> {
        if self.login_pending {
            return None;
        }
        let at = |stage| question.filter(|q| q.stage == stage);
        let other = at(AccountCopyStage::OtherAccount);
        if let Some(key) = self
            .other
            .observe(now, other, quiet_for, person_typed, modes)
        {
            return Some(key);
        }
        if !self.other.answered() {
            return None;
        }
        let confirm = at(AccountCopyStage::ConfirmCopy);
        let key = self
            .confirm
            .observe(now, confirm, quiet_for, person_typed, modes)?;
        if self.confirm.answered() && self.copied_at.is_none() {
            self.copied_at = Some(SystemTime::now());
        }
        Some(key)
    }

    pub(crate) fn key_deferred_for_output(&mut self, stage: AccountCopyStage) {
        match stage {
            AccountCopyStage::OtherAccount => self.other.key_deferred_for_output(),
            AccountCopyStage::ConfirmCopy => self.confirm.key_deferred_for_output(),
        }
        self.copied_at = None;
    }

    pub(crate) fn key_withheld(&mut self, stage: AccountCopyStage) {
        match stage {
            AccountCopyStage::OtherAccount => self.other.key_withheld(),
            AccountCopyStage::ConfirmCopy => self.confirm.key_withheld(),
        }
        self.copied_at = None;
    }

    /// Whether the copier is dealing with a question itself, or just answered one and the
    /// client has not redrawn yet. While it is, the session does not need a person.
    #[must_use]
    pub fn answering(&self, now: Instant) -> bool {
        self.login_pending || self.other.answering(now) || self.confirm.answering(now)
    }

    /// Why a question was left for the person, if one was.
    #[must_use]
    pub fn left_to_person(&self) -> Option<LeftToPerson> {
        self.confirm
            .left_to_person()
            .or(self.other.left_to_person())
    }

    pub(crate) fn begin_again(&mut self) {
        self.other.begin_again();
        self.confirm.begin_again();
    }

    pub(crate) fn yield_current(&mut self) {
        self.other.yield_current();
        self.confirm.yield_current();
        if self.other.answered() && !self.confirm.answered() {
            self.confirm.left = Some(LeftToPerson::Disabled);
        }
        self.login_pending = false;
    }

    /// Whether this copier answers at all.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.other.enabled
    }

    /// When Enter confirmed the copy, if it did.
    #[must_use]
    pub fn copied_at(&self) -> Option<SystemTime> {
        self.copied_at
    }
}

// ---------------------------------------------------------------------------
// Session status
// ---------------------------------------------------------------------------

/// What a session is doing, as reported to the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub activity: SessionActivity,
    detail: Option<LiveActivity>,
    /// A wait, or a question that the person can answer while the turn continues.
    pub attention: Option<(AttentionKind, String)>,
}

impl Status {
    #[must_use]
    pub const fn working() -> Self {
        Self {
            activity: SessionActivity::Working,
            detail: Some(LiveActivity::Working),
            attention: None,
        }
    }

    pub(crate) fn waiting_for_network(mut self) -> Self {
        if self.activity == SessionActivity::Working {
            self.detail = Some(LiveActivity::WaitingForNetwork);
        }
        self
    }

    #[must_use]
    pub const fn switching() -> Self {
        Self {
            activity: SessionActivity::Working,
            detail: Some(LiveActivity::Switching),
            attention: None,
        }
    }

    #[must_use]
    pub const fn idle() -> Self {
        Self {
            activity: SessionActivity::Idle,
            detail: None,
            attention: None,
        }
    }

    #[must_use]
    pub fn needs_you(kind: AttentionKind, message: impl Into<String>) -> Self {
        Self {
            activity: SessionActivity::NeedsYou,
            detail: None,
            attention: Some((kind, message.into())),
        }
    }

    // The terminal classifier has already established that work is underway.
    // Only a bounded public status prefix may refine it. Preserve no screen text.
    pub(crate) fn with_working_frame(
        mut self,
        provider: vapor_proto::ProviderKind,
        grid: &[Vec<char>],
    ) -> Self {
        if self.activity == SessionActivity::Working {
            self.detail = Some(working_label(provider, grid));
        }
        self
    }

    /// The status a client's own report describes.
    #[must_use]
    pub fn from_report(report: &StatusReport) -> Self {
        match report.state {
            ProgramStatus::Working => Self::working(),
            ProgramStatus::Idle | ProgramStatus::Done | ProgramStatus::Error => Self::idle(),
            ProgramStatus::Blocked => {
                let (kind, fallback) = match report.kind {
                    Some(BlockedKind::Permission) => {
                        (AttentionKind::Permission, "Waiting for your approval")
                    }
                    Some(BlockedKind::Auth) => (AttentionKind::Auth, "Sign-in required"),
                    Some(BlockedKind::Question) => {
                        (AttentionKind::Question, vapor_proto::CLIENT_QUESTION)
                    }
                    // An untyped block can be any dialog. Keep it for the person.
                    None => (AttentionKind::Question, vapor_proto::CLIENT_DIALOG),
                };
                // [queue.unsure] Claude Code can name the request in the title
                // while the message only reports that a dialog opened.
                let useful = |text: &&str| client_prompt_hint(text).is_none();
                // Antigravity sends the session title in a second report
                // for the same question. Only its message names the prompt.
                let title = report
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(useful)
                    .filter(|_| {
                        report.app != "antigravity" || report.kind != Some(BlockedKind::Question)
                    });
                let message = report.message.as_deref().map(str::trim).filter(useful);
                let words = match (title, message) {
                    (Some(title), Some(body))
                        if kind == AttentionKind::Question && !body.starts_with(title) =>
                    {
                        Cow::Owned(format!("{title}\n{body}"))
                    }
                    _ => Cow::Borrowed(message.or(title).unwrap_or(fallback)),
                };
                // This status can also become a saved notification.
                Self::needs_you(kind, vapor_core::secrets::redact_secrets(&words))
            }
        }
    }
}

/// Identify the activity from a bounded prefix, but check the entire timer
/// even when a long command pushes it past the prefix. With two panes the
/// working conversation may be on either side.
pub(crate) fn codex_activity_row(row: &[char], require_timer: bool) -> bool {
    if !matches!(row, ['◦' | '•', ' ', ..]) {
        return false;
    }
    // Work back from the first interrupt hint. A command may contain
    // parentheses and a second hint cannot repair a malformed first one.
    let Some(hint) = row
        .windows(6)
        .position(|part| part == ['e', 's', 'c', ' ', 't', 'o'])
    else {
        // Bare tool rows also use a solid bullet. A cut-off clock is ambiguous.
        return !require_timer
            && !row
                .windows(3)
                .any(|part| matches!(part, [' ', '(', '0'..='9']));
    };
    let Some(start) = row[..hint].windows(2).rposition(|pair| pair == [' ', '(']) else {
        return false;
    };
    let Some(end) = row.iter().rposition(|c| !c.is_whitespace()) else {
        return false;
    };
    let suffix = &row[start..=end];
    if suffix.len() > 96 {
        return false;
    }
    let suffix: String = suffix.iter().collect();
    let Some((status, hint)) = suffix.split_once("esc to interrupt)") else {
        return false;
    };
    if !hint.is_empty() && hint != " · 1 background terminal running" {
        let Some(count) = hint
            .strip_prefix(" · ")
            .and_then(|s| s.strip_suffix(" background terminals running"))
        else {
            return false;
        };
        if !matches!(count.as_bytes().first(), Some(b'1'..=b'9'))
            || !matches!(count.parse::<u32>(), Ok(2..))
        {
            return false;
        }
    }
    let Some(timer) = status
        .strip_suffix(" • ")
        .or_else(|| status.strip_suffix(" · "))
        .and_then(|s| s.strip_prefix(" ("))
    else {
        return false;
    };
    let mut parts = timer.split(' ').peekable();
    for unit in ['h', 'm', 's'] {
        if let Some(amount) = parts.peek().and_then(|s| s.strip_suffix(unit)) {
            if amount.is_empty() || !amount.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            parts.next();
        }
    }
    parts.next().is_none()
}

/// What a call of one of a client's own tools is, by the name that the client shows.
fn tool_activity(provider: vapor_proto::ProviderKind, name: &str) -> LiveActivity {
    use vapor_proto::ProviderKind::{Antigravity, Claude, Codex};
    match (provider, name) {
        (Claude, "Read") | (Codex, "read_file" | "view_image") | (Antigravity, "read_file") => {
            LiveActivity::ReadingFiles
        }
        (Claude, "Write" | "Edit" | "MultiEdit" | "NotebookEdit")
        | (Codex, "apply_patch")
        | (Antigravity, "edit_file" | "write_file") => LiveActivity::EditingFiles,
        (Claude, "Bash" | "Monitor")
        | (Codex, "exec" | "exec_command" | "shell" | "local_shell")
        | (Antigravity, "run_command") => LiveActivity::RunningCommands,
        (Claude, "Glob" | "Grep" | "LS" | "WebSearch" | "ToolSearch" | "WebFetch")
        | (Codex, "list_dir" | "grep_files" | "web_search")
        | (Antigravity, "search_web") => LiveActivity::Searching,
        (
            Claude,
            "Agent" | "Task" | "Workflow" | "SendMessage" | "AskUserQuestion" | "TodoWrite"
            | "ExitPlanMode" | "ScheduleWakeup" | "CronCreate",
        )
        | (
            Codex,
            "update_plan"
            | "collaboration.spawn_agent"
            | "collaboration.send_message"
            | "collaboration.followup_task"
            | "send_message_to_user_async"
            | "request_user_input_async",
        )
        | (
            Antigravity,
            "update_steps" | "send_message" | "invoke_subagent" | "schedule" | "ask_question",
        ) => LiveActivity::CallingTools,
        (_, name) if name.starts_with("mcp__") => LiveActivity::CallingTools,
        _ => LiveActivity::Working,
    }
}

fn working_label(provider: vapor_proto::ProviderKind, grid: &[Vec<char>]) -> LiveActivity {
    use vapor_proto::ProviderKind;
    let mut above_queue = false;
    // A short conversation leaves the rows below it empty.
    let filled = |row: &Vec<char>| row.iter().any(|c| !c.is_whitespace());
    let end = grid.iter().rposition(filled).map_or(0, |last| last + 1);
    let grid = match provider {
        ProviderKind::Codex => &grid[..end],
        _ => above_prompt(&grid[..end]),
    };
    for row in grid.iter().rev().take(12) {
        let label: String = row.iter().take(96).collect();
        let open_circle = provider == ProviderKind::Codex && label.starts_with('◦');
        if provider == ProviderKind::Codex {
            if row.contains(&'│') && row.iter().any(|c| matches!(c, '•' | '◦')) {
                return LiveActivity::Working;
            }
            if !above_queue {
                // Codex indents the content of queued prompts and tool output.
                if label.starts_with(char::is_whitespace) {
                    continue;
                }
                if label.trim_end() == "• Queued follow-up inputs"
                    && row.iter().skip(96).all(|c| c.is_whitespace())
                {
                    above_queue = true;
                    continue;
                }
            }
            // Only a complete timer directly above the queue identifies its
            // current activity. Never fall through to an older tool call.
            let require_timer = above_queue || open_circle;
            if (require_timer || label.starts_with('•')) && !codex_activity_row(row, require_timer)
            {
                return LiveActivity::Working;
            }
        }
        // Claude Code's spinner changes its mark with each frame, and passes through `·`. Without
        // that row, an older tool call above it would name the turn for one frame.
        let spinner = provider == ProviderKind::Claude && vapor_vt::claude_progress_row(&label);
        let mut label = label.trim();
        let Some(marker) = label.chars().next() else {
            continue;
        };
        if !open_circle
            && !spinner
            && !matches!(
                marker,
                '⏺' | '•' | '●' | '✽' | '✻' | '✶' | '✳' | '✢' | '✷' | '✦' | '⠁'..='⣿'
            )
        {
            continue;
        }
        label = label[marker.len_utf8()..].trim_start();
        // A sentence of the agent can begin with the same words, and goes on.
        let says = |words: &str| {
            let rest = label.strip_prefix(words);
            rest.is_some_and(|rest| {
                rest.is_empty() || ["…", "...", " ("].iter().any(|end| rest.starts_with(end))
            })
        };
        if says("Thinking") {
            return LiveActivity::Thinking;
        }
        // Codex shortens its context, and the others their conversation.
        if says("Compacting conversation") || says("Compacting context") {
            return LiveActivity::Compacting;
        }
        if label.starts_with("Running ") || label.starts_with("Running…") {
            return LiveActivity::RunningCommands;
        }
        if label.starts_with("Reading ") || label.starts_with("Reading…") {
            return LiveActivity::ReadingFiles;
        }
        if label.starts_with("Editing ") || label.starts_with("Editing…") {
            return LiveActivity::EditingFiles;
        }
        if label.starts_with("Searching ") || label.starts_with("Searching…") {
            return LiveActivity::Searching;
        }
        if label.starts_with("Calling ") {
            return LiveActivity::CallingTools;
        }
        if let Some((name, _)) = label.split_once('(') {
            return tool_activity(provider, name.trim_end());
        }
        // A newer unrecognized activity overrides old tool labels above it.
        return LiveActivity::Working;
    }
    LiveActivity::Working
}

/// The rows above the two rules around the prompt. Claude Code lists its agents under them, and
/// each has a mark in front, too.
fn above_prompt(grid: &[Vec<char>]) -> &[Vec<char>] {
    let mut rules = (0..grid.len())
        .rev()
        .filter(|at| grid[*at].first() == Some(&'─'));
    match (rules.next(), rules.next()) {
        (Some(_), Some(top)) => &grid[..top],
        _ => grid,
    }
}

/// A menu read off the screen. An answer is never an authorization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ScreenQuestion {
    /// The client's own question.
    Answer(String),
    /// Claude Code waits at something that has no reader of its own. Home calls such a wait a
    /// prompt of the session, and a permission would promise choices.
    Titled(String),
    Permission(Cow<'static, str>),
}

impl ScreenQuestion {
    /// `asks` is what the client says that it asks.
    pub(crate) fn answer(asks: Option<&str>) -> Self {
        Self::Answer(asks.unwrap_or(vapor_proto::CLIENT_QUESTION).to_owned())
    }

    /// A title can have words of the project.
    pub(crate) fn titled(title: &str) -> Self {
        Self::Titled(vapor_core::secrets::redact_secrets(title))
    }

    /// Claude Code waits until the person closes this panel.
    pub(crate) fn behind_panel(title: &str) -> Self {
        Self::titled(&format!(
            "Press Esc in this session to close its {title} panel. Its work waits until then."
        ))
    }

    pub(crate) fn kind(&self) -> AttentionKind {
        match self {
            Self::Answer(_) | Self::Titled(_) => AttentionKind::Question,
            Self::Permission(_) => AttentionKind::Permission,
        }
    }

    pub(crate) fn message(&self) -> &str {
        match self {
            Self::Answer(message) | Self::Titled(message) => message,
            Self::Permission(message) => message,
        }
    }
}

/// Decides when a change of status is worth telling the daemon.
#[derive(Debug)]
pub struct StatusTracker {
    session_id: SessionId,
    needs_you_hold: Duration,
    sign_in_hold: Duration,
    /// What the client last reported, or what the screen last showed.
    base: Option<Status>,
    /// A queued question changes the report without blocking the editor.
    working_question: Option<Status>,
    /// Something only the wrapper knows that outranks `base`: no account left to switch
    /// to, a question it declined to answer, a failure it stopped retrying.
    hold: Option<Status>,
    /// True while the wrapper is walking candidate logins at a limit.
    switching: bool,
    /// Shown while the client has nothing to do. Unlike `hold`, it leaves the session open to
    /// messages and follow-ups.
    notice: Option<Status>,
    /// Only a wait published for the client's panel belongs to its redraw.
    panel_question: bool,
    /// When true, `hold` is already confirmed (for example a settled approval escalation)
    /// and must be reported on the same tick without waiting out `needs_you_hold`.
    hold_immediate: bool,
    /// The last request until a different status is queued.
    last_approval: Option<ApprovalNotice>,
    desired: Option<Status>,
    desired_since: Instant,
    desired_since_secs: u64,
    /// Last change handed to the background sender. It owns delivery and retries.
    queued: Option<Status>,
}

impl StatusTracker {
    #[must_use]
    pub fn new(session_id: SessionId, now: Instant, pace: Pace) -> Self {
        Self {
            session_id,
            needs_you_hold: pace.needs_you_hold,
            sign_in_hold: pace.sign_in_hold,
            base: None,
            working_question: None,
            hold: None,
            switching: false,
            notice: None,
            panel_question: false,
            hold_immediate: false,
            last_approval: None,
            desired: None,
            desired_since: now,
            desired_since_secs: 0,
            queued: None,
        }
    }

    pub fn set_base(&mut self, status: Status) {
        self.base = Some(status);
    }

    /// Names what the turn does. Half a frame keeps the name from the last whole one: Codex
    /// redraws many times a second, and the daemon records each change.
    pub(crate) fn name_work(
        &self,
        mut status: Status,
        provider: vapor_proto::ProviderKind,
        screen: &VtScreen,
    ) -> Status {
        if screen.frame_complete() && screen.drawn_since_resize() {
            return status.with_working_frame(provider, screen.grid());
        }
        if status.activity == SessionActivity::Working
            && let Some(last) = &self.base
            && last.activity == SessionActivity::Working
        {
            status.detail = last.detail;
        }
        status
    }

    pub fn set_switching(&mut self, active: bool) {
        self.switching = active;
    }

    /// Keep the editor idle for the person's reply. Report a decision separately
    /// so it cannot replace a live prompt or change input eligibility.
    pub(crate) fn idle_detail(&mut self, detail: Option<LiveActivity>) {
        if let Some(base) = self
            .base
            .as_mut()
            .filter(|s| s.activity == SessionActivity::Idle)
        {
            base.detail = detail;
        }
    }

    pub(crate) fn notice(&mut self) -> &mut Option<Status> {
        &mut self.notice
    }

    /// The editor could not be verified, so asking for Enter could answer a dialog.
    pub(crate) fn unverified_draft(&mut self, waits: bool) {
        const REVIEW: &str =
            "Vapor couldn't verify the message in the editor. Review the draft before continuing.";
        self.draft_notice(REVIEW, waits);
    }

    pub(crate) fn text_waits(&mut self, waits: bool) {
        self.draft_notice(TEXT_WAITS, waits);
    }

    /// Leave unrelated notices in place when the editor changes.
    fn draft_notice(&mut self, text: &'static str, waits: bool) {
        if waits {
            (self.notice).get_or_insert_with(|| Status::needs_you(AttentionKind::Error, text));
        } else {
            let says_so = |notice: &mut Status| {
                (notice.attention.as_ref()).is_some_and(|(_, message)| message == text)
            };
            self.notice.take_if(says_so);
        }
    }

    /// A full reset invalidated the observed screen. A wrapper-owned hold still applies.
    pub(crate) fn forget_base(&mut self) {
        self.base = None;
        self.working_question = None;
    }

    pub(crate) fn working_question(&mut self, visible: bool) {
        if visible != self.working_question.is_some() {
            self.working_question = visible.then(|| Status {
                attention: Some((AttentionKind::Question, vapor_proto::CLIENT_QUESTION.into())),
                ..Status::working()
            });
        }
    }

    pub fn set_hold(&mut self, status: Option<Status>) {
        self.panel_question = false;
        self.hold = status;
        self.hold_immediate = false;
    }

    /// Sets a wrapper-owned hold that is already confirmed (such as an approval request
    /// that Vapor explicitly escalated) and should be reported immediately with zero hold delay.
    pub fn set_hold_immediate(&mut self, status: Option<Status>) {
        self.panel_question = false;
        self.hold_immediate = status.is_some();
        self.hold = status;
    }

    pub(crate) fn wrapper_question(&self) -> bool {
        self.hold_kind() == Some(AttentionKind::Question) && !self.panel_question
    }

    /// One permission menu can replace another without an idle frame between
    /// them. A confirmed handoff takes effect even during the folder delay.
    pub(crate) fn sync_permission(
        &mut self,
        question: Option<ScreenQuestion>,
        approval: Option<ApprovalNotice>,
        drawn: bool,
    ) {
        if self.wrapper_question()
            || !matches!(
                self.hold_kind(),
                None | Some(AttentionKind::Permission | AttentionKind::Question)
            )
        {
            return;
        }
        if let Some(notice) = approval {
            let ApprovalNotice::Waiting { sequence, message } = notice else {
                // A review replaces the previous wait even when the client
                // hasn't reported an activity. Keep the client's own status
                // for when the review ends.
                self.set_hold(Some(Status::working()));
                return;
            };
            if self.hold_immediate && self.last_approval == Some(notice) {
                return;
            }
            // The daemon folds identical permission messages into one wait.
            // Distinguish consecutive requests even within the same second.
            let text = match self.last_approval {
                Some(ApprovalNotice::Waiting {
                    sequence: prior,
                    message: reason,
                }) if prior != sequence && reason == message => {
                    format!("Request {sequence}. {message}")
                }
                _ => message.to_owned(),
            };
            self.set_hold_immediate(Some(Status::needs_you(AttentionKind::Permission, text)));
            self.last_approval = Some(notice);
            return;
        }
        let Some(question) = question else {
            // Preserve the question until the first complete redraw after a resize.
            if drawn && self.hold.is_some() {
                self.set_hold(None);
            }
            return;
        };
        if !self.hold_immediate
            && self
                .hold
                .as_ref()
                .and_then(|s| s.attention.as_ref())
                .is_some_and(|(kind, held)| *kind == question.kind() && held == question.message())
        {
            return;
        }
        self.set_hold(Some(Status::needs_you(question.kind(), question.message())));
        self.panel_question = question.kind() == AttentionKind::Question;
    }

    /// The hold's kind, if one is set.
    #[must_use]
    pub fn hold_kind(&self) -> Option<AttentionKind> {
        self.hold
            .as_ref()
            .and_then(|status| status.attention.as_ref())
            .map(|(kind, _)| *kind)
    }

    /// Whether the session is, as far as is known, sitting at an empty prompt.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        !self.switching
            && self.hold.is_none()
            && self
                .base
                .as_ref()
                .is_some_and(|status| status.activity == SessionActivity::Idle)
    }

    #[must_use]
    pub fn is_working(&self) -> bool {
        self.base
            .as_ref()
            .is_some_and(|status| status.activity == SessionActivity::Working)
    }

    /// The event to send now, if the status changed. `answering` is true while the
    /// wrapper is itself answering what is on screen.
    pub fn poll(&mut self, now: Instant, now_secs: u64, answering: bool) -> Option<PoolEvent> {
        self.poll_with_network(now, now_secs, answering, false)
    }

    pub(crate) fn poll_with_network(
        &mut self,
        now: Instant,
        now_secs: u64,
        answering: bool,
        checking_route: bool,
    ) -> Option<PoolEvent> {
        let switching = self.switching.then(Status::switching);
        let notice = self.notice.as_ref().filter(|_| self.is_idle());
        let question = self.working_question.as_ref().filter(|_| self.is_working());
        // Shepherd sees a pending retry. The client itself is idle and can
        // accept input, including a message that cancels this retry.
        let network =
            (checking_route && self.is_idle()).then(|| Status::working().waiting_for_network());
        // [queue.first] Only a review of this answer can request a decision.
        // Never publish the reviewer's rationale or a copy of the conversation.
        let input = vapor_proto::home::TurnEnd::Input;
        let decision = self
            .base
            .as_ref()
            .filter(|base| base.detail == Some(LiveActivity::TurnEnd(input)))
            .map(|_| Status::needs_you(AttentionKind::Question, input.label()));
        let desired = switching
            .as_ref()
            .or(self.hold.as_ref())
            .or(notice)
            .or(question)
            .or(network.as_ref())
            .or(decision.as_ref())
            .or(self.base.as_ref());
        if desired != self.desired.as_ref() {
            self.desired = desired.cloned();
            self.desired_since = now;
            self.desired_since_secs = now_secs;
        }
        let Some(desired) = desired else {
            // A withdrawal can be the last thing a quiet client shows.
            // Clear a published permission once, without inferring that
            // the client accepted an answer or has an empty prompt.
            // A clipped question has no approval record. Retire the wait
            // we published even in that case. Also retire a published
            // switching status if a walk exits on an unknown screen.
            let queued = self.queued.as_ref()?;
            let stale_switching = *queued == Status::switching();
            let stale_prompt = matches!(
                queued.attention,
                Some((AttentionKind::Permission | AttentionKind::Question, _))
            );
            if !stale_switching && !stale_prompt {
                return None;
            }
            self.last_approval = None;
            self.queued = None;
            return Some(PoolEvent::SessionStatus {
                session_id: self.session_id.clone(),
                activity: SessionActivity::Working,
                attention: None,
                detail: Some(vapor_proto::AWAITING_CLIENT.into()),
            });
        };
        if self.queued.as_ref() == Some(desired) {
            return None;
        }
        // A confirmed approval handoff must not wait on an unrelated
        // launch answerer's grace period.
        if desired.attention.is_some() && !self.hold_immediate {
            if answering {
                self.desired_since = now;
                return None;
            }
            let signed_out = matches!(desired.attention, Some((AttentionKind::Auth, _)));
            let hold = if signed_out && self.hold.is_none() {
                self.sign_in_hold
            } else {
                self.needs_you_hold
            };
            if now.duration_since(self.desired_since) < hold {
                return None;
            }
        }
        if !self.hold_immediate {
            self.last_approval = None;
        }
        self.queued = Some(desired.clone());
        Some(PoolEvent::SessionStatus {
            session_id: self.session_id.clone(),
            activity: desired.activity,
            attention: desired
                .attention
                .clone()
                .map(|(kind, message)| TaskAttention {
                    kind,
                    message,
                    since_secs: self.desired_since_secs,
                }),
            detail: desired.detail.map(|activity| activity.label().to_owned()),
        })
    }
}

// ---------------------------------------------------------------------------
// Continuing a turn that failed transiently
// ---------------------------------------------------------------------------

/// How far before the typed sentence a keystroke still counts as typed after it.
const TYPED_SLACK_MS: u64 = 5;

/// An asynchronous writer lookup has its own wakeup. Do not spend an idle
/// interval, or discard the pending retry, while it is still in flight.
pub(crate) enum FailureRead {
    Pending,
    Ready(Option<TurnFailure>),
    /// The same eligible lookup remained under supervision through the outage.
    Reconnected {
        failure: TurnFailure,
        eligible_ms: u64,
    },
}

/// What the session loop saw at one instant.
#[derive(Debug, Clone, Copy)]
pub struct Observed {
    pub now: Instant,
    /// The same instant in Unix milliseconds.
    pub now_ms: u64,
    /// The client is positively known to be idle at an empty composer.
    pub at_empty_prompt: bool,
    /// The client is running a turn.
    pub working: bool,
    /// When a person last typed in this terminal, in Unix milliseconds.
    pub last_typed_ms: Option<u64>,
    /// Nothing stands between a typed line and the client: no question or menu is on
    /// screen, no account switch is under way, and nothing is waiting on the person.
    pub clear_to_submit: bool,
}

/// What [`Continuation::tick`] wants done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContinueAction {
    Nothing,
    /// Verify connectivity for this failure without charging an attempt.
    CheckNetwork(String),
    /// Write these bytes to the client.
    Type(Vec<u8>),
    /// Retrying stopped; tell the person, with this summary of the last failure.
    GaveUp(String),
    /// The continue sentence was refused by the typing rules and nothing was typed.
    /// Continuing stops for this session; tell the person why.
    Refused(TypedTextRefused),
}

/// Retypes a turn that ended in a transient failure (an overloaded or unreachable API),
/// with a growing wait between attempts and a cap, and never once a person has typed.
#[derive(Debug)]
pub struct Continuation {
    /// After Enter: how long the client has to start, and when the sentence was sent
    /// (Unix milliseconds).
    submitted: Option<(Instant, u64)>,
    enabled: bool,
    policy: ContinuationPolicy,
    pace: Pace,
    /// When the client being supervised started, in Unix milliseconds. Failures recorded
    /// before it came with a resumed conversation and are not this session's to retry.
    client_started_ms: u64,
    attempts_ms: Vec<u64>,
    idle_since: Option<Instant>,
    next_read: Option<Instant>,
    /// A failure to continue once its wait is over: its id and when it is due.
    waiting: Option<(String, u64)>,
    /// Enter still to be sent for a typed sentence: when it is due, and when the sentence
    /// went in (Unix milliseconds), and the failure that authorized it.
    pending_enter: Option<(Instant, u64, String)>,
    /// The same three for the last Enter, until the client has taken it.
    entered: Option<(Instant, u64, String)>,
    /// How many of them the sentence has got.
    enters: usize,
    gave_up_on: Option<String>,
    /// This client was seen running a turn. Until it has, it has written no conversation
    /// of its own, and one found on disk would be somebody else's.
    turn_seen: bool,
    /// The sentence typed to continue: [`CONTINUE_PROMPT`] outside tests.
    prompt: &'static str,
}

impl Continuation {
    /// Don't interrupt a client if the retry would exceed its budget.
    pub(crate) fn may_retry(&self, failure: &TurnFailure, seen: Observed) -> bool {
        self.enabled
            && self.is_quiet()
            && self.entered.is_none()
            && matches!(
                self.policy.decide(
                    failure,
                    self.client_started_ms,
                    &self.attempts_ms,
                    seen.last_typed_ms,
                    seen.now_ms,
                ),
                ContinuationDecision::Continue
            )
    }

    /// Whether no retry is waiting for its time or for its Enter.
    pub(crate) fn is_quiet(&self) -> bool {
        self.waiting.is_none() && self.pending_enter.is_none()
    }

    #[must_use]
    pub fn new(enabled: bool, client_started_ms: u64) -> Self {
        Self {
            enabled,
            submitted: None,
            policy: ContinuationPolicy::default(),
            pace: Pace::default(),
            client_started_ms,
            attempts_ms: Vec::new(),
            idle_since: None,
            next_read: None,
            waiting: None,
            pending_enter: None,
            entered: None,
            enters: 0,
            gave_up_on: None,
            turn_seen: false,
            prompt: CONTINUE_PROMPT,
        }
    }

    /// Replaces the retry policy and the pace of supervision.
    #[must_use]
    pub fn with_timing(mut self, policy: ContinuationPolicy, pace: Pace) -> Self {
        self.policy = policy;
        self.pace = pace;
        self
    }

    /// A new client took over the session (an account switch). Attempts already made still
    /// count toward the cap.
    pub fn client_replaced(&mut self, client_started_ms: u64) {
        self.submitted = None;
        self.client_started_ms = client_started_ms;
        self.idle_since = None;
        self.next_read = None;
        self.waiting = None;
        self.pending_enter = None;
        self.entered = None;
        self.turn_seen = false;
    }

    /// The continue sentence is in the composer and its Enter is still to come.
    #[must_use]
    pub fn typing(&self) -> bool {
        self.pending_enter.is_some()
    }

    pub(crate) fn waiting_for_transcript(&self) -> bool {
        self.next_read.is_some() && self.waiting.is_none() && !self.typing()
    }

    /// Only advance an idle read. A pending retry keeps its deadline
    /// and must still match the failure that scheduled it.
    pub(crate) fn transcript_changed(&mut self) {
        if self.waiting_for_transcript() {
            self.next_read = None;
        }
    }

    /// Nothing of the last action reached the client: it was drawing, or the settings took a
    /// moment to read. A sentence that didn't go in is no attempt. Its Enter is tried again
    /// after a moment.
    pub(crate) fn refused(&mut self) {
        if let Some((due, typed_ms, failure)) = self.entered.take() {
            self.pending_enter = Some((due + self.pace.enter_delay, typed_ms, failure));
        } else {
            self.attempts_ms.pop();
            self.withheld();
        }
    }

    /// Discard the planned Enter if a write failed part-way or lost its permission.
    /// The sentence may have reached the editor. Keep the attempt charged.
    pub(crate) fn withheld(&mut self) {
        self.pending_enter = None;
        self.entered = None;
        self.idle_since = None;
        self.next_read = None;
    }

    /// Wait from the successful write. Keep the earlier observation time
    /// for detecting keys typed while the writer was busy.
    pub(crate) fn written(&mut self, now: Instant, observed_ms: u64) {
        if let Some((due, ..)) = &mut self.pending_enter {
            *due = now + self.pace.enter_delay;
            return;
        }
        let wait = (self.pace.answer_grace * 2).max(enter_pause(self.enters));
        self.submitted = Some((now + wait, observed_ms));
        self.enters += 1;
    }

    /// One supervision step. When Enter is due, clear_to_submit must also
    /// certify that only this sentence is in the focused editor.
    pub fn tick(
        &mut self,
        seen: Observed,
        modes: &TermModes,
        read_failure: &mut dyn FnMut() -> Option<TurnFailure>,
    ) -> ContinueAction {
        self.tick_in_editor(
            seen,
            modes,
            &mut || FailureRead::Ready(read_failure()),
            |_| seen.clear_to_submit,
        )
    }

    /// The terminal can distinguish a safe frame from the exact echoed draft.
    /// Wait briefly for a client that paints the sentence in several frames.
    pub(crate) fn tick_in_editor(
        &mut self,
        seen: Observed,
        modes: &TermModes,
        read_failure: &mut dyn FnMut() -> FailureRead,
        draft_shown: impl Fn(&str) -> bool,
    ) -> ContinueAction {
        let Observed {
            now,
            now_ms,
            at_empty_prompt,
            working,
            last_typed_ms,
            clear_to_submit,
        } = seen;
        if !self.enabled {
            return ContinueAction::Nothing;
        }
        if working {
            self.turn_seen = true;
        }
        if let Some((until, sent)) = self.submitted {
            let typed = last_typed_ms.is_some_and(|at| at.saturating_add(TYPED_SLACK_MS) >= sent);
            if !typed && !working && now < until && clear_to_submit {
                return ContinueAction::Nothing;
            }
            self.submitted = None;
        }
        if working || at_empty_prompt {
            self.entered = None;
        }
        // A client that has left the sentence in its editor gets another Enter, after the same
        // checks as for the first.
        if clear_to_submit
            && self.entered.is_some()
            && self.pending_enter.is_none()
            && draft_shown(self.prompt)
        {
            self.pending_enter = self.entered.take().map(|(_, at, id)| (now, at, id));
        }
        if let Some((due, typed_ms, expected)) = &self.pending_enter {
            // Enter submits whatever the composer holds and answers whatever has focus. It
            // is sent only if the sentence is still all there is: a person who typed since,
            // or a question or menu that appeared since, keeps it. The sentence then stays
            // in the composer for the person, and this failure is not tried again.
            // With a few milliseconds to spare: the two times come from clocks read at
            // different instants, and a key from just before the sentence would have
            // stopped the sentence itself.
            let person_typed_since =
                last_typed_ms.is_some_and(|at| at.saturating_add(TYPED_SLACK_MS) >= *typed_ms);
            if person_typed_since
                || !clear_to_submit
                || working
                || now.saturating_duration_since(*due) >= self.pace.echo_grace()
                    && !draft_shown(self.prompt)
            {
                self.withheld();
                return ContinueAction::Nothing;
            }
            if now < *due || !draft_shown(self.prompt) {
                return ContinueAction::Nothing;
            }
            // A live conversation can advance without changing the composer.
            // Verify the same unresolved failure immediately before Enter.
            match read_failure() {
                FailureRead::Pending => return ContinueAction::Nothing,
                FailureRead::Ready(Some(latest))
                    if latest.id == *expected
                        && latest.kind == vapor_providers::interrupted::FailureKind::Transient => {}
                FailureRead::Reconnected { failure, .. }
                    if failure.id == *expected
                        && failure.kind
                            == vapor_providers::interrupted::FailureKind::CodexRouting => {}
                _ => {
                    self.withheld();
                    return ContinueAction::Nothing;
                }
            }
            self.entered = self.pending_enter.take();
            self.idle_since = None;
            self.next_read = None;
            return ContinueAction::Type(b"\r".to_vec());
        }
        if !at_empty_prompt || !clear_to_submit || working || !self.turn_seen {
            self.idle_since = None;
            self.next_read = None;
            return ContinueAction::Nothing;
        }
        let idle_since = *self.idle_since.get_or_insert(now);
        if now.duration_since(idle_since) < self.pace.idle_settle {
            return ContinueAction::Nothing;
        }
        match &self.waiting {
            Some((_, due_ms)) if now_ms < *due_ms => return ContinueAction::Nothing,
            Some(_) => {}
            None => {
                if self.next_read.is_some_and(|at| now < at) {
                    return ContinueAction::Nothing;
                }
            }
        }
        // Always a fresh read. An unfinished probe keeps the original
        // deadline and failure identity, and wakes this loop on completion.
        let (read, policy_ms) = match read_failure() {
            FailureRead::Pending => return ContinueAction::Nothing,
            FailureRead::Ready(read) => (read, now_ms),
            // Freeze the age of an already eligible retry, not the time of
            // the failure, the last keystroke, or an actual attempt.
            FailureRead::Reconnected {
                mut failure,
                eligible_ms,
            } => {
                if eligible_ms > now_ms
                    || failure.kind != vapor_providers::interrupted::FailureKind::CodexRouting
                {
                    return ContinueAction::Nothing;
                }
                failure.kind = vapor_providers::interrupted::FailureKind::Transient;
                (Some(failure), eligible_ms)
            }
        };
        self.next_read = Some(now + self.pace.idle_recheck);
        let waited_for = self.waiting.take().map(|(id, _)| id);
        let Some(failure) = read else {
            return ContinueAction::Nothing;
        };
        match self.policy.decide(
            &failure,
            self.client_started_ms,
            &self.attempts_ms,
            last_typed_ms,
            policy_ms,
        ) {
            ContinuationDecision::WaitUntil(due_ms) => {
                self.waiting = Some((failure.id, due_ms));
                ContinueAction::Nothing
            }
            ContinuationDecision::CheckNetwork => ContinueAction::CheckNetwork(failure.id),
            ContinuationDecision::Continue => {
                if waited_for.is_some_and(|id| id != failure.id) {
                    // A different failure than the one waited for: give it its own look.
                    self.next_read = None;
                    return ContinueAction::Nothing;
                }
                match modes.typed_text(self.prompt) {
                    Ok(bytes) => {
                        self.attempts_ms.push(now_ms);
                        self.entered = None;
                        self.enters = 0;
                        self.pending_enter =
                            Some((now + self.pace.enter_delay, now_ms, failure.id));
                        ContinueAction::Type(bytes)
                    }
                    Err(refused) => {
                        // The sentence is fixed: a refusal now is a refusal every time.
                        self.enabled = false;
                        ContinueAction::Refused(refused)
                    }
                }
            }
            ContinuationDecision::LeaveToPerson(reason) => {
                if reason == TOO_MANY && self.gave_up_on.as_deref() != Some(failure.id.as_str()) {
                    self.gave_up_on = Some(failure.id);
                    return ContinueAction::GaveUp(failure.summary);
                }
                ContinueAction::Nothing
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Typing the messages the daemon holds for the session
// ---------------------------------------------------------------------------

/// A message is typed only once the person's last keystroke is older than this.
pub const INBOX_PERSON_QUIET_MS: u64 = 3_000;
#[cfg(test)]
const INBOX_MAX_TYPED: usize = vapor_proto::selection_effects::MAX_TYPED;
#[cfg(test)]
const INBOX_MAX_TEXT: usize = INBOX_MAX_TYPED - INBOX_PREFIX.len();
/// Every message is typed behind this, so its first character is never one a client
/// reads as a command: `/` for a slash command, `!` for a shell line, `#` for a note.
pub use vapor_proto::selection_effects::{PREFIX as INBOX_PREFIX, inbox_line_with_limit};
/// Enter is pressed at most this many times for one message.
const INBOX_ENTER_ATTEMPTS: u32 = 3;
/// How many message ids are remembered, so one offered again is not typed again.
const INBOX_REMEMBERED: usize = 256;
/// A single offer can represent a whole backlog. The next wrapper must
/// know the outcome of every member if the daemon retries them separately.
const INBOX_HANDED: usize = vapor_proto::MAX_PEER_BACKLOG;
const _: () =
    assert!(vapor_proto::MAX_PEER_BATCH <= INBOX_HANDED && INBOX_HANDED <= INBOX_REMEMBERED);
/// Outcome of a message with nothing in it to type.
pub const INBOX_EMPTY: &str = "empty";
/// Outcome of a message whose bytes the client's terminal refused.
pub const INBOX_WRITE_FAILED: &str = "write_failed";
/// Outcome of a message the session still held when it ended, or was typing when
/// another client took the session over.
pub const INBOX_SESSION_ENDED: &str = "session_ended";
/// Outcome of a message the typing rules refused; nothing of it was typed.
pub const INBOX_REFUSED: &str = "refused";
/// Outcome of a message retired untyped because the person started a new
/// conversation (`/new` or `/clear`) inside the same terminal.
pub const INBOX_STALE: &str = "stale";
/// Outcome of a message longer than the inline typing limit; nothing of it was typed.
pub const INBOX_TOO_LONG: &str = InboxSettle::TOO_LONG;
/// The wrapper wrote to the client but could not confirm delivery.
pub const INBOX_UNCONFIRMED: &str = InboxSettle::UNCONFIRMED;
/// What another Vapor can say about a message. Any other word counts as unconfirmed.
const INBOX_OUTCOMES: [&str; 10] = [
    InboxSettle::SENT,
    InboxSettle::NOTIFIED,
    InboxSettle::LEFT_IN_EDITOR,
    InboxSettle::EXPIRED,
    INBOX_EMPTY,
    INBOX_WRITE_FAILED,
    INBOX_SESSION_ENDED,
    INBOX_REFUSED,
    INBOX_STALE,
    INBOX_TOO_LONG,
];

// Mission effect addresses survive a daemon upgrade. Older daemons send these
// same IDs without any separate field for the delivery policy.
fn mission_prompt(id: &str) -> bool {
    id.starts_with("mission/") && id.contains("#fx=")
}

// [missions.turn] Both a numbered worker instruction and a monitor wake
// can start a turn before the client redraws the editor. Only the older
// effect keys use the refusal policy in untyped_on_exit.
fn single_enter(id: &str) -> bool {
    mission_prompt(id) || id.starts_with("monitor/") || InboxMessage::is_worker_instruction(id)
}

/// Only an untyped Mission prompt is safe to refuse when the session ends.
pub(crate) fn untyped_on_exit(id: &str) -> &'static str {
    if mission_prompt(id) {
        INBOX_REFUSED
    } else {
        INBOX_SESSION_ENDED
    }
}

/// What [`Inbox::tick`] wants done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboxAction {
    Nothing,
    /// Write these bytes to the client. Call [`Inbox::withheld`] if they were refused,
    /// or [`Inbox::write_failed`] if writing them failed.
    Type(Vec<u8>),
    /// Tell the daemon what became of the message with this id.
    Settled {
        id: String,
        outcome: &'static str,
    },
}

/// The last bytes [`Inbox::tick`] asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InboxWrite {
    Text,
    Enter { previous: InboxStep },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InboxStep {
    /// The text went in and Enter has not.
    Enter,
    /// A redraw started before the first Enter. It may cross the echo deadline.
    Redrawing,
    /// Enter went in. A partial frame showing work rules out another Enter
    /// even before the full screen can confirm delivery.
    Started { retry_at: Option<Instant> },
}

#[derive(Debug)]
struct InboxTyping {
    message: InboxMessage,
    /// When the text went in, in Unix milliseconds.
    typed_ms: u64,
    /// When the text went in.
    typed_at: Instant,
    /// How long the session has to start a turn after each Enter.
    grace: Duration,
    /// The first Enter is due at this instant.
    enter_due: Instant,
    /// Deadline for the client's echo, including time before the first Enter.
    enter_by: Instant,
    /// The total budget includes all waits after Enter. A redraw can use
    /// the remaining time, but cannot restart this clock.
    settle_by: Instant,
    /// How many times Enter went in.
    enters: u32,
    step: InboxStep,
}

impl InboxTyping {
    // A refused write restores the Enter count. A partial write cannot.
    fn interrupted(&self, before_enter: &'static str) -> &'static str {
        if self.enters > 0 && InboxMessage::is_worker_instruction(&self.message.id) {
            INBOX_UNCONFIRMED
        } else {
            before_enter
        }
    }

    fn started(&self, now: Instant) -> InboxStep {
        InboxStep::Started {
            retry_at: Some((now + self.grace).min(self.settle_by)),
        }
    }

    fn enter(&mut self, now: Instant) -> InboxWrite {
        let previous = self.step;
        self.enters += 1;
        self.step = self.started(now);
        InboxWrite::Enter { previous }
    }
}

/// Types the messages the daemon holds for this session, one at a time: the text at an
/// empty prompt the person has left alone, then Enter, only while the composer shows
/// that text and nothing else. Each message id is typed at most once, however often
/// the daemon offers it again.
#[derive(Debug)]
pub struct Inbox {
    pace: Pace,
    waiting: VecDeque<InboxMessage>,
    /// The ids offered most recently, with each one's outcome once it has one. The
    /// daemon offers a message again when it has not heard what became of it.
    known: HashMap<String, Option<&'static str>>,
    /// The other messages in each peer prompt still in hand, keyed by its carrier.
    peers: HashMap<String, (Vec<String>, bool)>,
    /// The ids in `known`, oldest first.
    remembered: VecDeque<String>,
    /// Outcomes still to be reported.
    settled: VecDeque<(String, &'static str)>,
    idle_since: Option<Instant>,
    typing: Option<InboxTyping>,
    unconfirmed: Option<InboxWrite>,
    /// The Vapor before this one didn't say which messages it had.
    unsure: bool,
    /// The client that takes the messages, once [`Self::suit`] has told.
    client: Option<vapor_proto::ProviderKind>,
    side: Option<SideChat>,
}

/// A side question that went into Codex, which opens a tab for it and gives that tab the
/// keyboard. Later messages need Main's editor.
#[derive(Debug)]
struct SideChat {
    /// When the question was typed, in Unix milliseconds. A key the person pressed since can
    /// belong to the tab.
    asked_ms: u64,
    /// After this, a side tab with the keyboard is one the person opened.
    until: Instant,
    /// Since when Main has had the keyboard. A question that Codex refuses opens no tab.
    main_since: Option<Instant>,
}

/// How long Codex may take to open the tab. It copies the conversation first: 39 MB took it
/// 1.2 seconds on December 30, 2026.
const SIDE_TAB_OPENS: Duration = Duration::from_secs(30);

#[cfg(test)]
fn inbox_line(text: &str) -> String {
    inbox_line_with_limit(text, INBOX_MAX_TEXT)
}

/// The unchanged receipt, before or after the wrapper adds its prefix.
pub(crate) fn merge_news(message: &InboxMessage) -> Option<&str> {
    use vapor_core::landing::{MERGE_SUMMARY, is_merged_line, split_message_key};
    split_message_key(&message.id)?;
    let news = message.text.strip_suffix(MERGE_SUMMARY)?;
    is_merged_line(news.strip_prefix(INBOX_PREFIX).unwrap_or(news)).then_some(news)
}

impl Inbox {
    // [sessions.open] A delivery can wait for more than one frame. Drop
    // the request on an interruption, but leave a paste in flight intact.
    pub(crate) fn check_merge_summary(
        &mut self,
        prompt: vapor_proto::SessionDeliveryState,
        enabled: bool,
    ) {
        if enabled && prompt == vapor_proto::SessionDeliveryState::IdlePrompt {
            return;
        }
        for message in &mut self.waiting {
            if let Some(news) = merge_news(message) {
                message.text.truncate(news.len());
            }
        }
    }

    #[must_use]
    pub fn new(pace: Pace) -> Self {
        Self {
            pace,
            waiting: VecDeque::new(),
            known: HashMap::new(),
            peers: HashMap::new(),
            remembered: VecDeque::new(),
            settled: VecDeque::new(),
            idle_since: None,
            typing: None,
            unconfirmed: None,
            unsure: false,
            client: None,
            side: None,
        }
    }

    /// What became of the last messages, for a newer Vapor that goes on with this session.
    pub(crate) fn outcomes(&self) -> Vec<(String, String)> {
        let earlier = self.remembered.len().saturating_sub(INBOX_HANDED);
        let last = self.remembered.iter().skip(earlier);
        last.filter_map(|id| {
            let outcome = (*self.known.get(id)?)?;
            Some((id.clone(), outcome.to_owned()))
        })
        .collect()
    }

    /// Goes on for an earlier Vapor. The daemon offers a message again if it never heard what
    /// became of it, for example because it was restarting. Version 0.8.0 names no outcomes.
    pub(crate) fn goes_on(&mut self, outcomes: Option<&[(String, String)]>) {
        self.unsure = outcomes.is_none();
        for (id, said) in outcomes.unwrap_or_default() {
            let known = INBOX_OUTCOMES.into_iter().find(|known| **known == **said);
            self.remember(id);
            self.known
                .insert(id.clone(), Some(known.unwrap_or(INBOX_UNCONFIRMED)));
        }
    }

    /// Whether nothing is waiting, being typed, or waiting for its outcome to be told.
    pub(crate) fn is_quiet(&self) -> bool {
        self.waiting.is_empty()
            && self.settled.is_empty()
            && self.typing.is_none()
            && self.unconfirmed.is_none()
    }

    pub(crate) fn confirming_reply(&self) -> bool {
        self.typing.as_ref().is_some_and(|t| {
            matches!(t.step, InboxStep::Started { .. })
                && t.message.id.starts_with(session_input::INBOX_REF)
        })
    }

    /// The line and sender that hold the editor, including while the paste waits.
    pub(crate) fn current_message(&self) -> Option<&InboxMessage> {
        self.typing
            .as_ref()
            .map(|t| &t.message)
            .or_else(|| self.waiting.front())
    }

    pub(crate) fn next_is_btw(&self) -> bool {
        self.waiting.front().is_some_and(|message| {
            message.delivery_mode == vapor_proto::MessageDeliveryMode::BtwSideChat
        })
    }

    /// Reviewed input belongs to the idle recipient that claimed it.
    pub(crate) fn bound_to_prompt(&self) -> bool {
        self.typing
            .as_ref()
            .map(|t| &t.message)
            .or_else(|| self.waiting.front())
            .is_some_and(|message| message.selection_binding.is_some())
    }

    /// A focused side tab can acknowledge a submitted question without
    /// ever making its composer available for another message.
    pub(crate) fn confirm_btw(&mut self, received: impl FnOnce(&str) -> bool) {
        if let Some(sent) = self.typing.take_if(|t| {
            matches!(t.step, InboxStep::Started { .. })
                && t.message.delivery_mode == vapor_proto::MessageDeliveryMode::BtwSideChat
                && received(&t.message.text)
        }) {
            self.settle(sent.message.id, InboxSettle::SENT);
        }
    }

    /// Whether the tab of a side question took the keyboard from Codex's Main, so Vapor is to
    /// give it back. The caller looks whether a side tab has it.
    pub(crate) fn owes_keyboard(&mut self, seen: Observed) -> bool {
        // The tab confirms the question only while it has the keyboard.
        if self.typing.is_some() {
            return false;
        }
        let Some(side) = &mut self.side else {
            return false;
        };
        let typed_since = (seen.last_typed_ms)
            .is_some_and(|at| at.saturating_add(TYPED_SLACK_MS) >= side.asked_ms);
        let main_free = seen.at_empty_prompt && seen.clear_to_submit;
        side.main_since = main_free.then(|| side.main_since.unwrap_or(seen.now));
        let refused = side
            .main_since
            .is_some_and(|since| seen.now.duration_since(since) >= self.pace.idle_settle);
        if typed_since || refused || seen.now >= side.until {
            self.side = None;
        }
        self.side.is_some() && !main_free
    }

    /// The switch key went in, or must not.
    pub(crate) fn keyboard_settled(&mut self) {
        self.side = None;
    }

    /// Puts every waiting message the way `client` takes it. The daemon has done so already, but
    /// the session can go on with another client before the message is typed.
    pub(crate) fn suit(&mut self, client: vapor_proto::ProviderKind) {
        self.client = Some(client);
        for message in &mut self.waiting {
            let mode = vapor_core::messaging::mode_in_session(
                &message.id,
                message.delivery_mode,
                Some(client),
                client.supports_btw(),
            );
            if mode != message.delivery_mode {
                let line = message.text.strip_prefix("/btw ");
                let line = line.unwrap_or(&message.text);
                let line = line.strip_prefix(INBOX_PREFIX).unwrap_or(line);
                message.text =
                    vapor_core::messaging::format_wrapper_prompt(INBOX_PREFIX, line, mode);
                message.delivery_mode = mode;
            }
        }
    }

    /// Takes a message the daemon handed over. One whose id was offered before is not
    /// typed again: if its outcome is known, the outcome is reported once more.
    pub fn offer(&mut self, mut message: InboxMessage) {
        match self.known.get(&message.id) {
            Some(Some(outcome)) => self.settled.push_back((message.id, outcome)),
            Some(None) => {}
            // It can stand in the conversation already, and an instruction must not run twice.
            None if self.unsure && message.offered_before => {
                self.remember(&message.id);
                self.settle(message.id, INBOX_UNCONFIRMED);
            }
            None => {
                let accepted = self.remember_peers(&mut message);
                self.remember(&message.id);
                if !accepted {
                    self.settle(message.id, INBOX_REFUSED);
                    return;
                }
                // A person's reviewed line must arrive unchanged or be refused whole.
                if let Some(id) = message.id.strip_prefix(session_input::INBOX_REF) {
                    if message.selection_binding.as_ref().is_some_and(|b| {
                        b.provider != vapor_proto::ProviderKind::Codex
                            || !vapor_vt::codex_reply_ambiguous(&message.text)
                    }) && message.delivery_mode == vapor_proto::MessageDeliveryMode::MainTurn
                        && vapor_proto::selection_effects::request_id(id)
                        && session_input::valid_text(&message.text)
                    {
                        self.waiting.push_back(message);
                    } else {
                        self.settle(message.id, INBOX_REFUSED);
                    }
                    return;
                }
                let limit = vapor_core::messaging::max_inbox_text_chars(message.delivery_mode);
                let line =
                    match vapor_proto::selection_effects::inbox_line_exact(&message.text, limit) {
                        Ok(line) => line,
                        Err(_) => {
                            self.settle(message.id, INBOX_TOO_LONG);
                            return;
                        }
                    };
                if line.is_empty() {
                    self.settle(message.id, INBOX_EMPTY);
                } else {
                    let formatted = vapor_core::messaging::format_wrapper_prompt(
                        INBOX_PREFIX,
                        &line,
                        message.delivery_mode,
                    );
                    self.waiting.push_back(InboxMessage {
                        text: formatted,
                        ..message
                    });
                }
            }
        }
    }

    /// [sessions.open] Check the whole batch before reserving any of its ids.
    fn remember_peers(&mut self, message: &mut InboxMessage) -> bool {
        let ids = &message.peer_ids;
        if ids.is_empty() {
            return !message.read_batch;
        }
        let limit = if message.read_batch {
            vapor_proto::MAX_PEER_BACKLOG
        } else {
            vapor_proto::MAX_PEER_BATCH
        };
        if ids.len() >= limit
            || !vapor_proto::valid_peer_message_id(&message.id)
            || message.from_session.as_deref().is_none_or(str::is_empty)
            || message.offered_before
            || !message.delivery_mode.is_main_turn()
            || message.selection_binding.is_some()
            || message.expires_at_secs.is_some()
            || ids.iter().enumerate().any(|(i, id)| {
                !vapor_proto::valid_peer_message_id(id)
                    || id == &message.id
                    || self.known.contains_key(id)
                    || ids[..i].contains(id)
            })
        {
            return false;
        }
        for id in ids {
            self.remember(id);
        }
        self.peers.insert(
            message.id.clone(),
            (std::mem::take(&mut message.peer_ids), message.read_batch),
        );
        true
    }

    /// Records a new id, and forgets the oldest settled one past [`INBOX_REMEMBERED`].
    /// An id still in hand is never forgotten.
    fn remember(&mut self, id: &str) {
        self.known.insert(id.to_owned(), None);
        self.remembered.push_back(id.to_owned());
        if self.remembered.len() > INBOX_REMEMBERED
            && let Some(at) = self
                .remembered
                .iter()
                .position(|id| self.known.get(id).is_some_and(Option::is_some))
            && let Some(old) = self.remembered.remove(at)
        {
            self.known.remove(&old);
        }
    }

    /// A message is waiting, being typed, or has an outcome still to report. The daemon
    /// is not asked for another one meanwhile.
    #[must_use]
    pub fn holding(&self) -> bool {
        !self.waiting.is_empty() || self.typing.is_some() || !self.settled.is_empty()
    }

    /// A message's text is in the composer and the message is not settled.
    #[must_use]
    pub fn typing(&self) -> bool {
        self.typing.is_some()
    }

    /// The text that has just gone in, before its first Enter.
    pub(crate) fn needs_enter(&self) -> Option<&str> {
        (self.typing.as_ref())
            .filter(|typing| typing.enters == 0)
            .map(|typing| typing.message.text.as_str())
    }

    fn earliest_enter_secs(&self, now_ms: u64) -> u64 {
        let delay = u64::try_from(self.pace.enter_delay.as_millis()).unwrap_or(u64::MAX);
        now_ms.saturating_add(delay) / 1000
    }

    /// A suspended process or a blocked writer can outlive the observation
    /// that authorized a paste or Enter. Check again under the writer lock.
    pub(crate) fn write_current(&self, now: Instant, now_ms: u64) -> bool {
        let Some(typing) = &self.typing else {
            return false;
        };
        match self.unconfirmed {
            Some(InboxWrite::Text) => {
                now + self.pace.enter_delay < typing.enter_by
                    && !typing.message.expired(self.earliest_enter_secs(now_ms))
            }
            Some(InboxWrite::Enter { previous }) => {
                let deadline = if previous == InboxStep::Enter {
                    typing.enter_by
                } else {
                    typing.settle_by
                };
                now < deadline && !typing.message.expired(now_ms / 1000)
            }
            None => false,
        }
    }

    /// Time spent waiting for the writer cannot count as time the client
    /// had to process a paste or Enter. Keep both original deadlines.
    pub(crate) fn written(&mut self, now: Instant) {
        match (self.unconfirmed.take(), &mut self.typing) {
            (Some(InboxWrite::Text), Some(typing)) => {
                typing.typed_at = now;
                typing.enter_due = now + self.pace.enter_delay;
            }
            (Some(InboxWrite::Enter { .. }), Some(typing)) => {
                typing.step = typing.started(now);
                if self.client == Some(vapor_proto::ProviderKind::Codex)
                    && typing.message.delivery_mode == vapor_proto::MessageDeliveryMode::BtwSideChat
                {
                    self.side = Some(SideChat {
                        asked_ms: typing.typed_ms,
                        until: now + SIDE_TAB_OPENS,
                        main_since: None,
                    });
                }
            }
            _ => {}
        }
    }

    /// Whether the message currently in the composer may be submitted while the
    /// client is actively working (`/btw` side-chat or urgent interrupt).
    #[must_use]
    pub fn typing_allows_working(&self) -> bool {
        self.typing.as_ref().is_some_and(|t| {
            matches!(
                t.message.delivery_mode,
                vapor_proto::MessageDeliveryMode::BtwSideChat
                    | vapor_proto::MessageDeliveryMode::UrgentInterrupt
            )
        })
    }

    /// The bytes [`InboxAction::Type`] asked for were refused and none were written: a
    /// frame was part-way drawn, or the screen offered paid usage. Text that never went
    /// in is typed later, from the start. Restore the exact state before a refused
    /// Enter. The next step checks the draft and the original deadlines again.
    pub fn withheld(&mut self) {
        match (self.unconfirmed.take(), self.typing.take()) {
            (Some(InboxWrite::Text), Some(typing)) => {
                self.waiting.push_front(typing.message);
                self.idle_since = None;
            }
            (Some(InboxWrite::Enter { previous }), Some(mut typing)) => {
                typing.enters -= 1;
                typing.step = previous;
                self.typing = Some(typing);
            }
            (_, typing) => self.typing = typing,
        }
    }

    /// Writing the bytes [`InboxAction::Type`] asked for failed part-way. How much of
    /// them the client holds is unknown, so the message is given up.
    pub fn write_failed(&mut self) {
        if self.unconfirmed.take().is_some()
            && let Some(typing) = self.typing.take()
        {
            let outcome = typing.interrupted(INBOX_WRITE_FAILED);
            self.settle(typing.message.id, outcome);
        }
    }

    /// A claimed disclosure names one exact recipient. A rotating or replaced provider
    /// cannot inherit either its pending paste or an Enter for its existing draft.
    pub fn verify_selection_recipient(
        &mut self,
        child: u32,
        provider: vapor_proto::ProviderKind,
        payer: &str,
    ) {
        let current = |m: &InboxMessage| {
            m.selection_binding.as_ref().is_none_or(|b| {
                b.pid == std::process::id()
                    && b.child_pid == child
                    && b.provider == provider
                    && b.payer == payer
            })
        };
        if self.typing.as_ref().is_some_and(|m| !current(&m.message)) {
            let m = self.typing.take().unwrap();
            self.unconfirmed = None;
            self.settle(m.message.id, INBOX_UNCONFIRMED);
        }
        self.drop_selections(|m| !current(m));
    }

    fn drop_selections(&mut self, drop: impl Fn(&InboxMessage) -> bool) {
        let mut index = 0;
        while index < self.waiting.len() {
            if drop(&self.waiting[index]) {
                let id = self.waiting.remove(index).expect("valid waiting index").id;
                self.settle(id, INBOX_REFUSED);
            } else {
                index += 1
            }
        }
    }

    /// A new client took over the session (an account switch). A message that was being
    /// typed went to the old one, and is given up; messages not yet typed wait on.
    pub fn client_replaced(&mut self) {
        self.drop_selections(|m| m.selection_binding.is_some());
        self.unconfirmed = None;
        self.idle_since = None;
        self.side = None;
        if let Some(typing) = self.typing.take() {
            let id = &typing.message.id;
            let outcome = if mission_prompt(id) || id.starts_with("monitor/") {
                INBOX_UNCONFIRMED
            } else {
                typing.interrupted(INBOX_SESSION_ENDED)
            };
            self.settle(typing.message.id, outcome);
        }
    }

    /// The person started a new conversation (`/new` or `/clear`) inside the same
    /// terminal. Retire every message held from the previous conversation so it is
    /// never typed into the fresh prompt.
    pub fn conversation_reset(&mut self) {
        self.drop_selections(|m| m.selection_binding.is_some());
        self.unconfirmed = None;
        self.idle_since = None;
        self.side = None;
        if let Some(typing) = self.typing.take() {
            let outcome = typing.interrupted(INBOX_STALE);
            self.settle(typing.message.id, outcome);
        }
        while let Some(message) = self.waiting.pop_front() {
            self.settle(message.id, INBOX_STALE);
        }
    }

    /// The session is over. Returns every outcome still to report, and gives up each
    /// message still in hand, so the daemon hears about all of them.
    pub fn session_ended(&mut self) -> Vec<(String, &'static str)> {
        self.client_replaced();
        while let Some(message) = self.waiting.pop_front() {
            let outcome = untyped_on_exit(&message.id);
            self.settle(message.id, outcome);
        }
        self.settled.drain(..).collect()
    }

    fn settle(&mut self, id: String, mut outcome: &'static str) {
        // The daemon settles the batch from one receipt. If it misses that receipt,
        // it offers each message again under its own id.
        if let Some((peers, notice)) = self.peers.remove(&id) {
            if notice && outcome == InboxSettle::SENT {
                outcome = InboxSettle::NOTIFIED;
            }
            for peer in peers {
                self.known.insert(peer, Some(outcome));
            }
        }
        if let Some(known) = self.known.get_mut(&id) {
            *known = Some(outcome);
        }
        self.settled.push_back((id, outcome));
        self.idle_since = None;
    }

    /// One supervision step.
    ///
    /// `draft_shown` reads the screen: whether the client's composer shows exactly the
    /// given text, with no question over it. Enter goes in only when it does. A client
    /// classifies a typed draft and a menu it does not know the same way, so nothing
    /// in `seen` can stand in for that reading.
    pub fn tick(
        &mut self,
        seen: Observed,
        modes: &TermModes,
        draft_shown: &mut dyn FnMut(&str) -> bool,
    ) -> InboxAction {
        self.tick_frame(seen, modes, true, draft_shown)
    }

    /// A redraw, resize or unread PTY output can hide the draft precisely
    /// when a retry comes due. Only a complete frame can settle that question.
    pub(crate) fn tick_frame(
        &mut self,
        seen: Observed,
        modes: &TermModes,
        current: bool,
        draft_shown: &mut dyn FnMut(&str) -> bool,
    ) -> InboxAction {
        let Observed {
            now,
            now_ms,
            at_empty_prompt,
            working,
            last_typed_ms,
            clear_to_submit,
        } = seen;
        self.unconfirmed = None;
        if let Some((id, outcome)) = self.settled.pop_front() {
            return InboxAction::Settled { id, outcome };
        }
        if let Some(typing) = &mut self.typing {
            // With a few milliseconds to spare, as for the continue sentence: the two
            // times come from clocks read at different instants.
            let allows_while_working = matches!(
                typing.message.delivery_mode,
                vapor_proto::MessageDeliveryMode::BtwSideChat
                    | vapor_proto::MessageDeliveryMode::UrgentInterrupt
            );
            let reply = typing.message.id.starts_with(session_input::INBOX_REF);
            let person_typed_since = last_typed_ms
                .is_some_and(|at| at.saturating_add(TYPED_SLACK_MS) >= typing.typed_ms);
            let uninterrupted =
                !person_typed_since && clear_to_submit && !typing.message.expired(now_ms / 1000);
            let progress = working && !allows_while_working;
            let may_enter = uninterrupted && !progress;
            // Remember a redraw across observations on opposite sides of
            // the deadline. A complete frame before it ends the exception.
            match typing.step {
                InboxStep::Enter if !current && typing.message.selection_binding.is_none() => {
                    typing.step = InboxStep::Redrawing;
                }
                InboxStep::Redrawing if current && now < typing.enter_by => {
                    typing.step = InboxStep::Enter;
                }
                _ => {}
            }
            let outcome = match typing.step {
                InboxStep::Enter | InboxStep::Redrawing
                    if !may_enter || now >= typing.settle_by =>
                {
                    InboxSettle::LEFT_IN_EDITOR
                }
                InboxStep::Enter if now >= typing.enter_by => InboxSettle::LEFT_IN_EDITOR,
                InboxStep::Enter | InboxStep::Redrawing if !current || now < typing.enter_due => {
                    return InboxAction::Nothing;
                }
                InboxStep::Enter | InboxStep::Redrawing if draft_shown(&typing.message.text) => {
                    typing.grace = self
                        .pace
                        .enter_grace(now.saturating_duration_since(typing.typed_at));
                    self.unconfirmed = Some(typing.enter(now));
                    return InboxAction::Type(b"\r".to_vec());
                }
                InboxStep::Enter => return InboxAction::Nothing,
                InboxStep::Redrawing => InboxSettle::LEFT_IN_EDITOR,
                InboxStep::Started { .. } if person_typed_since && reply => INBOX_UNCONFIRMED,
                InboxStep::Started { .. } if !current => {
                    if now < typing.settle_by && uninterrupted {
                        // A working composer and its status row can arrive in
                        // separate PTY reads. Wait for the rest without retrying.
                        if progress {
                            typing.step = InboxStep::Started { retry_at: None };
                        }
                        return InboxAction::Nothing;
                    }
                    INBOX_UNCONFIRMED
                }
                // A busy indicator can cover an unsent draft. After a split
                // working frame, require a current, empty composer.
                InboxStep::Started { retry_at: None } => {
                    if at_empty_prompt && uninterrupted && now < typing.settle_by {
                        InboxSettle::SENT
                    } else {
                        INBOX_UNCONFIRMED
                    }
                }
                InboxStep::Started { .. }
                    if progress && (!reply || (at_empty_prompt && clear_to_submit)) =>
                {
                    InboxSettle::SENT
                }
                // Observe receipts and interruptions throughout the wait. A
                // later frame can show the same words in another prompt.
                InboxStep::Started { .. }
                    if at_empty_prompt && clear_to_submit && !person_typed_since =>
                {
                    InboxSettle::SENT
                }
                InboxStep::Started { retry_at: Some(at) } if now < at && may_enter => {
                    return InboxAction::Nothing;
                }
                // A quick echo can precede a slow Enter. Give the client time
                // to clear the composer. A reply never gets a second Enter.
                InboxStep::Started { retry_at: Some(at) }
                    if reply
                        && clear_to_submit
                        && !at_empty_prompt
                        && now < at + self.pace.echo_wait.saturating_sub(typing.grace) =>
                {
                    return InboxAction::Nothing;
                }
                InboxStep::Started { .. } => {
                    // A stale frame can show the draft after the client accepted Enter.
                    let draft = draft_shown(&typing.message.text);
                    if draft && single_enter(&typing.message.id) {
                        INBOX_UNCONFIRMED
                    } else if draft {
                        // Enter was taken as part of a paste, or not at all: the
                        // message sits in the composer and the session waits on nobody.
                        if may_enter
                            && typing.message.selection_binding.is_none()
                            && typing.enters < INBOX_ENTER_ATTEMPTS
                            && now < typing.settle_by
                        {
                            // Claude Code can be slow instead. It holds a message for the turn
                            // that runs, and another Enter can send that at once and stop the turn.
                            if working && self.client == Some(vapor_proto::ProviderKind::Claude) {
                                return InboxAction::Nothing;
                            }
                            self.unconfirmed = Some(typing.enter(now));
                            return InboxAction::Type(b"\r".to_vec());
                        }
                        InboxSettle::LEFT_IN_EDITOR
                    } else {
                        INBOX_UNCONFIRMED
                    }
                }
            };
            if let Some(typing) = self.typing.take() {
                self.settle(typing.message.id, outcome);
            }
            return match self.settled.pop_front() {
                Some((id, outcome)) => InboxAction::Settled { id, outcome },
                None => InboxAction::Nothing,
            };
        }
        // Check even when the screen is blocked. Never spend a later prompt
        // on a side question held across a long pause or a refused write.
        let enter_at = self.earliest_enter_secs(now_ms);
        if let Some(message) = self.waiting.pop_front_if(|m| m.expired(enter_at)) {
            self.settle(message.id, InboxSettle::EXPIRED);
            let (id, outcome) = self.settled.pop_front().expect("expired outcome");
            return InboxAction::Settled { id, outcome };
        }
        // A claim takes one idle opportunity. If local input, another turn or a
        // question got there first, the host must not submit it at a later prompt.
        let recently_typed =
            last_typed_ms.is_some_and(|at| now_ms.saturating_sub(at) <= INBOX_PERSON_QUIET_MS);
        if (!at_empty_prompt || !clear_to_submit || working || recently_typed)
            && self
                .waiting
                .front()
                .is_some_and(|m| m.id.starts_with(session_input::INBOX_REF))
        {
            let m = self.waiting.pop_front().expect("the claimed reply");
            self.settle(m.id, INBOX_REFUSED);
            let (id, outcome) = self.settled.pop_front().expect("refused reply");
            return InboxAction::Settled { id, outcome };
        }
        let next_allows_working = self.waiting.front().is_some_and(|m| {
            matches!(
                m.delivery_mode,
                vapor_proto::MessageDeliveryMode::BtwSideChat
                    | vapor_proto::MessageDeliveryMode::UrgentInterrupt
            )
        });
        if !current || !at_empty_prompt || !clear_to_submit || (working && !next_allows_working) {
            self.idle_since = None;
            return InboxAction::Nothing;
        }
        let idle_since = *self.idle_since.get_or_insert(now);
        // A working client can redraw faster than an idle prompt settles.
        // Take the first safe frame for a live message. The writer rechecks
        // input and unread output, and Enter requires the complete echo.
        let live = self
            .waiting
            .front()
            .is_some_and(|m| InboxMessage::is_live(&m.id, m.delivery_mode));
        if self.waiting.is_empty()
            || (!live && now.duration_since(idle_since) < self.pace.idle_settle)
        {
            return InboxAction::Nothing;
        }
        if recently_typed {
            return InboxAction::Nothing;
        }
        let Some(message) = self.waiting.pop_front() else {
            return InboxAction::Nothing;
        };
        let bytes = match modes.typed_text(&message.text) {
            Ok(bytes) => bytes,
            Err(_) => {
                // Nothing was typed. The message is given up, and the daemon records why.
                self.settle(message.id.clone(), INBOX_REFUSED);
                return match self.settled.pop_front() {
                    Some((id, outcome)) => InboxAction::Settled { id, outcome },
                    None => InboxAction::Nothing,
                };
            }
        };
        // A reply can wait for the exact text on this same prompt. A key,
        // question, turn, or change of recipient ends the wait immediately.
        // A selection sent to one recipient keeps its short deadline.
        let grace = if message.selection_binding.is_some()
            && !message.id.starts_with(session_input::INBOX_REF)
        {
            self.pace.answer_grace
        } else {
            self.pace.echo_grace()
        };
        let enter_due = now + self.pace.enter_delay;
        let enter_by = enter_due + grace;
        self.typing = Some(InboxTyping {
            message,
            typed_ms: now_ms,
            typed_at: now,
            grace: self.pace.answer_grace,
            enter_due,
            enter_by,
            settle_by: enter_by
                + self.pace.late_enter_grace().max(self.pace.answer_grace) * INBOX_ENTER_ATTEMPTS,
            enters: 0,
            step: InboxStep::Enter,
        });
        self.unconfirmed = Some(InboxWrite::Text);
        InboxAction::Type(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_providers::interrupted::FailureKind;
    use vapor_vt::ProviderKind as VtProvider;

    fn question(selected: usize, accept: usize) -> FolderQuestion {
        FolderQuestion {
            provider: VtProvider::ClaudeCode,
            folder: Some("/work/app".to_string()),
            repository: None,
            selected,
            accept,
            choice_count: 2,
        }
    }

    fn answerer(start: Instant) -> FolderAnswerer {
        FolderAnswerer::new(true, vec!["/work/app".to_string()], start, Pace::default())
    }

    const QUIET: Duration = Duration::from_secs(1);
    const NEEDS_YOU_HOLD: Duration = Duration::from_millis(600);
    const IDLE_SETTLE: Duration = Duration::from_millis(1500);
    const IDLE_RECHECK: Duration = Duration::from_secs(20);
    const ENTER_DELAY: Duration = Duration::from_millis(150);

    #[test]
    fn the_default_pace_is_the_documented_one_and_scales_as_a_whole() {
        let pace = Pace::default();
        assert_eq!(pace.needs_you_hold, NEEDS_YOU_HOLD);
        assert_eq!(pace.idle_settle, IDLE_SETTLE);
        assert_eq!(pace.idle_recheck, IDLE_RECHECK);
        assert_eq!(pace.enter_delay, ENTER_DELAY);
        // Twice as long as Claude Code loses keys.
        assert_eq!(pace.menu_ready, Duration::from_millis(300));
        assert_eq!(pace.echo_wait, Duration::from_secs(30));
        // The copy watch reads the profile twice a second in production.
        assert_eq!(pace.copy_watch_every, Duration::from_millis(500));
        let fast = pace.faster(10);
        assert_eq!(fast.copy_watch_every, Duration::from_millis(50));
        assert_eq!(fast.settle, Duration::from_millis(25));
        assert_eq!(fast.deadline, Duration::from_millis(800));
        assert_eq!(fast.echo_wait, Duration::from_secs(3));
        // A typed message is settled before a live one would expire.
        assert_eq!(pace.late_enter_grace(), Duration::from_secs(20));
        assert!(
            pace.echo_wait + pace.late_enter_grace() * INBOX_ENTER_ATTEMPTS
                < Duration::from_secs(InboxMessage::LIVE_SECS)
        );
        assert_eq!(pace.faster(0), pace);
    }

    #[test]
    fn modes_follow_the_child_across_chunk_boundaries() {
        let mut modes = TermModes::default();
        modes.feed(b"hello\x1b[?20");
        assert!(!modes.bracketed_paste);
        modes.feed(b"04h\x1b[?1;25h text \x1b");
        assert!(modes.bracketed_paste && modes.app_cursor);
        assert_eq!(modes.key_for(FolderStep::MoveDown), b"\x1bOB");
        assert_eq!(modes.key_for(FolderStep::Confirm), b"\r");
        assert_eq!(modes.typed_text("go"), Ok(b"\x1b[200~go\x1b[201~".to_vec()));
        modes.feed(b"[?1l\x1b[?2004l\x1b[2J");
        assert!(!modes.bracketed_paste && !modes.app_cursor);
        assert_eq!(modes.key_for(FolderStep::MoveUp), b"\x1b[A");
        assert_eq!(modes.typed_text("go"), Ok(b"go".to_vec()));

        // Alternate screen, mouse tracking, focus reporting, hidden cursor, and Kitty keyboard.
        modes.feed(b"\x1b[?1049h\x1b[?1000;1006h\x1b[?1004h\x1b[?25l\x1b[>");
        modes.feed(b"7u");
        assert!(modes.alt_screen && modes.mouse_x10 && modes.mouse_sgr && modes.focus_events);
        assert!(modes.cursor_hidden);
        assert_eq!(modes.alternate.pushes.back(), Some(&7));
        assert_eq!(
            modes.restore_bytes(),
            b"\x1b[?1049h\x1b[?1000h\x1b[?1004h\x1b[?1006h\x1b[>7u\x1b[?25l"
        );
        modes.feed(b"\x1b[?1049l\x1b[?25h\x1b[<1u");
        assert!(!modes.alt_screen && !modes.cursor_hidden);
        assert!(modes.primary.empty());
        assert_eq!(modes.alternate.pushes.back(), Some(&7));
        assert_eq!(
            modes.restore_bytes(),
            b"\x1b[?1049h\x1b[>7u\x1b[?1049l\x1b[?1000h\x1b[?1004h\x1b[?1006h"
        );
    }

    #[test]
    fn modes_reset_only_pending_state_on_exit() {
        let mut modes = TermModes::default();
        // A partial sequence cannot enable tracking. A full sequence split
        // between reads must be disabled even outside the alternate screen.
        modes.feed(b"\x1b[?101");
        assert!(!modes.needs_reset());
        modes.feed(b"5h");
        assert!(modes.needs_reset());
        let reset = String::from_utf8(modes.reset_bytes()).unwrap();
        assert!(reset.contains("\x1b[?1015l"));
        assert!(!reset.contains("\x1b[?1049"));
        modes.feed(reset.as_bytes());
        assert!(!modes.needs_reset());
        modes.feed(b"\x1b[?2026h");
        assert!(modes.needs_reset());
        modes.feed(b"\x1b[?2026l\x1b[?1049h\x1b[>7u\x1b[<u\x1b[?1049l");
        assert!(!modes.needs_reset());
    }

    #[test]
    fn modes_keep_a_pointer_that_counts_in_pixels() {
        let mut modes = TermModes::default();
        modes.feed(b"\x1b[?1000;1006;1016h");
        assert_eq!(modes.restore_bytes(), b"\x1b[?1000h\x1b[?1006h\x1b[?1016h");
        let reset = modes.reset_bytes();
        assert!(String::from_utf8_lossy(&reset).contains("\x1b[?1016l"));
        modes.feed(&reset);
        assert!(!modes.needs_reset());
        // The last one counts.
        modes.feed(b"\x1b[?1016h\x1b[?1006h");
        assert_eq!(modes.restore_bytes(), b"\x1b[?1006h");
    }

    #[test]
    fn modes_handoff_keeps_independent_keyboard_stacks() {
        let mut modes = TermModes::default();
        modes.feed(b"\x1b[>7u\x1b[?1049h\x1b[>5u\x1b[<u\x1b[?1049l");
        assert_eq!(modes.restore_bytes(), b"\x1b[>7u");
        modes.feed(b"\x1b[>0u\x1b[>3u\x1b[<2u");
        assert_eq!(modes.restore_bytes(), b"\x1b[>7u");
        modes.feed(b"\x1b[<u");
        assert!(modes.restore_bytes().is_empty());
    }

    #[test]
    fn modes_handoff_replays_both_screens_of_recorded_clients() {
        for (raw, keyboard, private, undo) in [
            (
                &include_bytes!("../../vapor-vt/tests/fixtures/codex-command-approval-120x40.raw")
                    [..],
                "\x1b[>4;0m\x1b[>7u",
                "\x1b[?1007l",
                "\x1b[?1007h",
            ),
            (
                &include_bytes!(
                    "../../vapor-vt/tests/fixtures/claude-read-file-approval-120x40.raw"
                )[..],
                "\x1b[>5u\x1b[>4;2m",
                "\x1b[?2031h",
                "\x1b[?2031l",
            ),
        ] {
            for size in [1, 23, raw.len()] {
                let mut modes = TermModes::default();
                for chunk in raw.chunks(size) {
                    modes.feed(chunk);
                }
                let restore = String::from_utf8(modes.restore_bytes()).unwrap();
                let (primary, alternate) = restore.split_once("\x1b[?1049h").unwrap();
                for screen in [primary, alternate] {
                    assert_eq!(screen.matches(keyboard).count(), 1, "{restore:?}");
                }
                assert!(restore.contains(private));
                assert!(!restore.contains("\x1b[<"));
                let reset = String::from_utf8(modes.reset_bytes()).unwrap();
                let (alternate, primary) = reset.split_once("\x1b[?1049l").unwrap();
                for screen in [alternate, primary] {
                    assert_eq!(screen.matches("\x1b[<u").count(), 1, "{reset:?}");
                    assert!(screen.contains("\x1b[>4m"));
                }
                assert!(reset.contains(undo));
            }
        }
    }

    #[test]
    fn modes_handoff_bounds_oversized_and_unbalanced_input() {
        let mut modes = TermModes::default();
        modes.feed(b"\x1b[<u\x1b[>256u\x1b[>4;7m\x1b[>1;2u\x1b[>");
        modes.feed(&[b'0'; 4096]);
        modes.feed(b"u");
        assert!(modes.restore_bytes().is_empty());
        assert!(
            !String::from_utf8(modes.reset_bytes())
                .unwrap()
                .contains("\x1b[<")
        );
        for _ in 0..100 {
            modes.feed(b"\x1b[>5u");
        }
        modes.feed(b"\x1b[>7u\x1b[>4;2m\x1b[>4m");
        assert_eq!(
            modes.restore_bytes(),
            format!("{}\x1b[>7u", "\x1b[>5u".repeat(15)).as_bytes()
        );
        modes.feed(b"\x1b[<99u");
        assert!(modes.restore_bytes().is_empty());
    }

    /// One representative of each class the typing rules refuse, as a code point.
    const REFUSED_POINTS: [(u32, TypedTextRefused); 6] = [
        (0x0007, TypedTextRefused::Control),
        (0x001B, TypedTextRefused::Control),
        (0x009B, TypedTextRefused::Control),
        (0x202E, TypedTextRefused::Layout),
        (0x2068, TypedTextRefused::Layout),
        (0xE0041, TypedTextRefused::HiddenTag),
    ];

    /// Ordinary text with the character at `point` in the middle of it.
    fn holding(point: u32) -> String {
        format!("Continue with {} the work.", char::from_u32(point).unwrap())
    }

    #[test]
    fn typed_text_refuses_each_class_whole_in_either_mode_and_produces_no_bytes() {
        for bracketed_paste in [false, true] {
            let modes = TermModes {
                bracketed_paste,
                ..TermModes::default()
            };
            for (point, class) in REFUSED_POINTS {
                assert_eq!(
                    modes.typed_text(&holding(point)),
                    Err(class),
                    "U+{point:04X}"
                );
            }
            // A tab is text inside a paste and a space outside one.
            let tab = modes.typed_text("Continue\tthe work.").unwrap();
            let line = if bracketed_paste {
                "Continue\tthe work."
            } else {
                "Continue the work."
            };
            assert!(tab.windows(line.len()).any(|w| w == line.as_bytes()));
            // The fixed continue sentence always passes.
            assert!(modes.typed_text(CONTINUE_PROMPT).is_ok());
        }
    }

    #[test]
    fn typed_text_joins_every_kind_of_line_break_and_never_types_one() {
        for bracketed_paste in [false, true] {
            let modes = TermModes {
                bracketed_paste,
                ..TermModes::default()
            };
            let expected = modes.typed_text("first second third").unwrap();
            for brk in ["\n", "\r\n", "\r"] {
                let text = format!("first{brk}second {brk}{brk} third{brk}");
                let typed = modes.typed_text(&text).unwrap();
                assert_eq!(typed, expected, "{brk:?}");
            }
        }
        // Outside a paste a lone carriage return would be the key that submits a turn.
        let raw = TermModes::default().typed_text("one\rtwo").unwrap();
        assert!(!raw.contains(&b'\r') && !raw.contains(&b'\n'));
        assert_eq!(raw, b"one two".to_vec());
    }

    #[test]
    fn a_refused_continue_sentence_is_reported_and_continuing_stops() {
        let start = Instant::now();
        let mut c = Continuation::new(true, STARTED_MS).with_timing(
            ContinuationPolicy {
                first_wait_ms: 0,
                ..ContinuationPolicy::default()
            },
            Pace::default(),
        );
        c.turn_seen = true;
        c.prompt = "Continue \u{202E}the turn.";
        let failed_at = STARTED_MS + 60_000;
        let mut read = || Some(failure("f1", failed_at, 1));
        let modes = TermModes::default();
        let idle = |now, now_ms| Observed {
            now,
            now_ms,
            at_empty_prompt: true,
            working: false,
            last_typed_ms: None,
            clear_to_submit: true,
        };
        assert_eq!(
            c.tick(idle(start, failed_at + 100), &modes, &mut read),
            ContinueAction::Nothing
        );
        assert_eq!(
            c.tick(
                idle(start + IDLE_SETTLE, failed_at + 2_000),
                &modes,
                &mut read
            ),
            ContinueAction::Refused(TypedTextRefused::Layout)
        );
        assert!(!c.typing(), "no Enter waits for text that was not typed");
        assert!(c.attempts_ms.is_empty(), "a refusal is not an attempt");
        let later = start + IDLE_SETTLE + Duration::from_secs(600);
        assert_eq!(
            c.tick(idle(later, failed_at + 600_000), &modes, &mut read),
            ContinueAction::Nothing
        );
    }

    #[test]
    fn a_question_gets_no_key_while_its_client_would_lose_it() {
        let start = Instant::now();
        let modes = TermModes::default();
        let pace = Pace {
            output_quiet: Duration::ZERO,
            settle: Duration::ZERO,
            ..Pace::default()
        };
        let mut a = FolderAnswerer::new(true, vec!["/work/app".to_string()], start, pace);
        let asked = question(0, 0);
        let mut at = |now| a.observe(now, Some(&asked), QUIET, false, &modes);
        assert_eq!(at(start), None);
        let ready = start + pace.menu_ready;
        assert_eq!(at(ready - Duration::from_millis(1)), None);
        assert_eq!(at(ready), Some(b"\r".as_slice()));
    }

    #[test]
    fn a_question_opening_on_the_refusing_choice_is_moved_then_confirmed_once() {
        let start = Instant::now();
        let modes = TermModes::default();
        let mut a = answerer(start);
        let on_no = question(1, 0);
        let on_yes = question(0, 0);

        // Just drawn: nothing until it has stood still.
        assert_eq!(a.observe(start, Some(&on_no), QUIET, false, &modes), None);
        assert!(a.engaged());
        let t1 = start + Duration::from_millis(300);
        assert_eq!(
            a.observe(t1, Some(&on_no), QUIET, false, &modes),
            Some(b"\x1b[A".as_slice())
        );
        // Same screen a moment later: the key is not repeated, and Enter is never sent
        // while the pointer is still on the refusing choice.
        let t2 = t1 + Duration::from_millis(700);
        assert_eq!(a.observe(t2, Some(&on_no), QUIET, false, &modes), None);

        // The client redrew with the pointer on the accepting choice.
        let t3 = t2 + Duration::from_millis(50);
        assert_eq!(a.observe(t3, Some(&on_yes), QUIET, false, &modes), None);
        let t4 = t3 + Duration::from_millis(600);
        assert_eq!(
            a.observe(t4, Some(&on_yes), QUIET, false, &modes),
            Some(b"\r".as_slice())
        );
        // Enter is sent exactly once, whatever the screen shows afterwards.
        let t5 = t4 + Duration::from_secs(3);
        assert_eq!(a.observe(t5, Some(&on_yes), QUIET, false, &modes), None);
        assert!(!a.engaged());
        assert_eq!(a.left_to_person(), None);
    }

    fn copy_question(stage: AccountCopyStage, selected: usize) -> AccountCopyQuestion {
        let (accept, choice_count) = match stage {
            AccountCopyStage::OtherAccount => (2, 3),
            AccountCopyStage::ConfirmCopy => (0, 2),
        };
        AccountCopyQuestion {
            stage,
            login: "user@example.com".to_string(),
            selected,
            accept,
            choice_count,
        }
    }

    /// Feeds `copier` each screen until it sends a key, and returns that key.
    fn next_key(
        copier: &mut AccountCopier,
        now: &mut Instant,
        question: Option<&AccountCopyQuestion>,
    ) -> Option<&'static [u8]> {
        let modes = TermModes::default();
        for _ in 0..10 {
            *now += Duration::from_millis(400);
            if let Some(key) = copier.observe(*now, question, QUIET, false, &modes) {
                return Some(key);
            }
        }
        None
    }

    #[test]
    fn both_copy_questions_are_walked_to_the_copy_with_arrows_then_enter() {
        use AccountCopyStage::{ConfirmCopy, OtherAccount};
        let start = Instant::now();
        let mut now = start;
        let mut copier = AccountCopier::new(
            true,
            Some("User@Example.com".into()),
            start,
            Pace::default(),
        );
        // Exit Claude Code, Change login, then the copy: Down, Down, Enter.
        for (selected, key) in [(0, b"\x1b[B".as_slice()), (1, b"\x1b[B"), (2, b"\r")] {
            let q = copy_question(OtherAccount, selected);
            assert_eq!(next_key(&mut copier, &mut now, Some(&q)), Some(key));
            assert!(copier.answering(now));
        }
        assert_eq!(copier.copied_at(), None);
        // Go Back, then Continue: Up, Enter.
        for (selected, key) in [(1, b"\x1b[A".as_slice()), (0, b"\r")] {
            let q = copy_question(ConfirmCopy, selected);
            assert_eq!(next_key(&mut copier, &mut now, Some(&q)), Some(key));
        }
        assert!(copier.copied_at().is_some());
        assert_eq!(copier.left_to_person(), None);
        // Nothing more, whatever the screen shows.
        let again = copy_question(ConfirmCopy, 0);
        assert_eq!(next_key(&mut copier, &mut now, Some(&again)), None);
    }

    #[test]
    fn no_copy_is_confirmed_for_another_or_an_unknown_account_or_after_typing() {
        use AccountCopyStage::{ConfirmCopy, OtherAccount};
        let start = Instant::now();
        let first = copy_question(OtherAccount, 0);
        for login in [Some("other@example.com".to_string()), None] {
            let mut now = start;
            let mut copier = AccountCopier::new(true, login.clone(), start, Pace::default());
            assert_eq!(
                next_key(&mut copier, &mut now, Some(&first)),
                None,
                "{login:?}"
            );
            assert_eq!(copier.left_to_person(), Some(LeftToPerson::OtherFolder));
            assert!(!copier.answering(now));
        }
        // Switched off.
        let mut now = start;
        let mut off = AccountCopier::new(
            false,
            Some("user@example.com".into()),
            start,
            Pace::default(),
        );
        assert_eq!(next_key(&mut off, &mut now, Some(&first)), None);
        // A person typed: the session is theirs.
        let mut typed = AccountCopier::new(
            true,
            Some("user@example.com".into()),
            start,
            Pace::default(),
        );
        let later = start + Duration::from_secs(1);
        assert_eq!(
            typed.observe(later, Some(&first), QUIET, true, &TermModes::default()),
            None
        );
        assert_eq!(typed.left_to_person(), Some(LeftToPerson::Typed));
        // The second question is never answered unless this copier chose to copy.
        let mut now = start;
        let mut fresh = AccountCopier::new(
            true,
            Some("user@example.com".into()),
            start,
            Pace::default(),
        );
        let confirm = copy_question(ConfirmCopy, 0);
        assert_eq!(next_key(&mut fresh, &mut now, Some(&confirm)), None);
        assert_eq!(fresh.copied_at(), None);
    }

    #[test]
    fn a_copier_waits_for_its_login_and_then_answers_only_for_it() {
        use AccountCopyStage::OtherAccount;
        let start = Instant::now();
        let first = copy_question(OtherAccount, 0);
        let mut now = start;
        let mut copier = AccountCopier::new(true, None, start, Pace::default());
        assert!(!copier.awaits_login());
        copier.await_login();
        assert!(copier.awaits_login());
        // No key and no person needed while the lookup runs.
        assert_eq!(next_key(&mut copier, &mut now, Some(&first)), None);
        assert!(copier.answering(now));
        assert_eq!(copier.left_to_person(), None);
        copier.learn_login(Some("user@example.com".into()));
        assert!(!copier.awaits_login());
        // A later answer does not change the first.
        copier.learn_login(None);
        assert_eq!(
            next_key(&mut copier, &mut now, Some(&first)),
            Some(b"\x1b[B".as_slice())
        );

        // A lookup that found nothing to trust leaves the question to the person.
        let mut now = start;
        let mut unknown = AccountCopier::new(
            true,
            Some("user@example.com".into()),
            start,
            Pace::default(),
        );
        unknown.await_login();
        unknown.learn_login(None);
        assert_eq!(next_key(&mut unknown, &mut now, Some(&first)), None);
        assert_eq!(unknown.left_to_person(), Some(LeftToPerson::OtherFolder));

        // Switched off, it waits for nothing.
        let mut off = AccountCopier::new(false, None, start, Pace::default());
        off.await_login();
        assert!(!off.awaits_login());
        assert!(!off.answering(start));
        // Nor once it has left a question to the person.
        let mut now = start;
        let mut left = AccountCopier::new(true, None, start, Pace::default());
        assert_eq!(next_key(&mut left, &mut now, Some(&first)), None);
        left.await_login();
        assert!(!left.awaits_login());
    }

    #[test]
    fn a_delayed_launch_redraw_gets_one_arrow_then_one_enter() {
        let start = Instant::now();
        let modes = TermModes::default();
        let mut a = answerer(start);
        let before = question(0, 1);
        let after = question(1, 1);
        let mut at = |ms, reading: Option<&FolderQuestion>| {
            a.observe(
                start + Duration::from_millis(ms),
                reading,
                QUIET,
                false,
                &modes,
            )
        };
        assert_eq!(at(0, Some(&before)), None);
        assert_eq!(at(300, Some(&before)), Some(&b"\x1b[B"[..]));
        // The client has read the arrow but has not painted the next row.
        assert_eq!(at(1_800, Some(&before)), None);
        assert_eq!(at(2_000, None), None);
        assert_eq!(at(2_050, Some(&before)), None);
        assert_eq!(at(2_650, Some(&before)), None);
        assert_eq!(at(2_700, Some(&after)), None);
        assert_eq!(at(3_300, Some(&after)), Some(&b"\r"[..]));
        assert_eq!(at(6_000, Some(&after)), None);
        assert!(a.answered());
    }

    // [approvals.judge] Any page can be the first one on a returning
    // login. A missing redraw, a jump or a wrap cannot confirm a choice.
    #[test]
    fn setup_requires_the_expected_focus_after_each_arrow() {
        use StartupPage::*;
        let start = Instant::now();
        let modes = TermModes {
            app_cursor: true,
            ..Default::default()
        };
        for (first, key, next) in [
            (Theme, &b"\r"[..], None),
            (SecurityNotes, b"\r", None),
            (SignedIn, b"\r", None),
            (SharingOff, b"\x1bOB", Some((Previous, &b"\x1bOC"[..]))),
            (Previous, b"\x1bOC", Some((Done, b"\r"))),
            (Done, b"\r", None),
        ] {
            for after in [Theme, SecurityNotes, SignedIn, SharingOff, Previous, Done] {
                let mut a = LaunchAnswerer::at_launch(&answerer(start));
                let mut at = |ms, page: Option<StartupPage>| {
                    a.observe(
                        start + Duration::from_millis(ms),
                        page.as_ref(),
                        QUIET,
                        false,
                        &modes,
                    )
                };
                assert_eq!(at(0, Some(first)), None);
                assert_eq!(at(300, Some(first)), Some(key));
                assert_eq!(at(900, Some(first)), None);
                assert_eq!(at(1000, None), None);
                assert_eq!(at(1100, Some(after)), None);
                assert_eq!(
                    at(2000, Some(after)),
                    next.filter(|(p, _)| *p == after).map(|(_, k)| k)
                );
                assert_eq!(at(3000, Some(after)), None);
            }
        }
    }

    // [approvals.judge]
    #[test]
    fn setup_never_accepts_a_repainted_theme_a_second_time() {
        use StartupPage::*;
        let start = Instant::now();
        let modes = TermModes::default();
        for (page, key) in [
            (SharingOff, &b"\x1b[B"[..]),
            (Previous, b"\x1b[C"),
            (Done, b"\r"),
            (SecurityNotes, b"\r"),
        ] {
            let mut answer = LaunchAnswerer::at_launch(&answerer(start));
            let mut at = |ms, page| {
                answer.advance(page);
                answer.observe(
                    start + Duration::from_millis(ms),
                    Some(&page),
                    QUIET,
                    false,
                    &modes,
                )
            };
            assert_eq!(at(0, Theme), None);
            assert_eq!(at(300, Theme), Some(&b"\r"[..]));
            assert_eq!(at(400, page), None);
            assert_eq!(at(500, Theme), None);
            assert_eq!(at(900, Theme), None);
            assert_eq!(at(1000, page), None);
            assert_eq!(at(1400, page), Some(key), "{page:?}");
            assert_eq!(at(1800, page), None);
        }
    }

    #[test]
    fn a_copy_arrow_cannot_confirm_a_different_menu_or_a_skipped_row() {
        use AccountCopyStage::OtherAccount;
        let start = Instant::now();
        let first = copy_question(OtherAccount, 0);
        let mut changed = copy_question(OtherAccount, 1);
        changed.accept = 1;
        let mut extra = copy_question(OtherAccount, 1);
        extra.choice_count += 1;
        for unexpected in [copy_question(OtherAccount, 2), changed, extra] {
            let mut copier =
                AccountCopier::new(true, Some(first.login.clone()), start, Pace::default());
            let mut now = start;
            assert_eq!(
                next_key(&mut copier, &mut now, Some(&first)),
                Some(&b"\x1b[B"[..])
            );
            assert_eq!(next_key(&mut copier, &mut now, Some(&unexpected)), None);
            assert_eq!(copier.copied_at(), None);
        }
    }

    #[test]
    fn an_unanswered_arrow_waits_until_the_original_deadline_without_a_retry() {
        let start = Instant::now();
        let modes = TermModes::default();
        let mut a = answerer(start);
        let on_no = question(1, 0);
        let mut now = start;
        let mut sent = 0;
        for _ in 0..40 {
            now += Duration::from_millis(400);
            if a.observe(now, Some(&on_no), QUIET, false, &modes).is_some() {
                sent += 1;
            }
        }
        assert_eq!(sent, 1);
        assert_eq!(a.left_to_person(), Some(LeftToPerson::Stuck));
        assert!(!a.engaged());
    }

    // [approvals.judge]
    #[test]
    fn a_repository_is_answered_for_only_with_its_root_allowed_or_trusted() {
        let start = Instant::now();
        let modes = TermModes::default();
        let later = start + Duration::from_secs(1);
        let mut asked = question(0, 0);
        asked.folder = None;
        asked.repository = Some("/work".to_string());
        let look = |answerer: &mut FolderAnswerer, at: Instant| {
            answerer.observe(at, Some(&asked), QUIET, false, &modes)
        };

        // The folder alone says nothing about the repository around it.
        let mut folder = answerer(start);
        assert_eq!(look(&mut folder, later), None);
        assert_eq!(folder.left_to_person(), Some(LeftToPerson::OtherFolder));

        // The session worked in this folder before.
        let mut worked = answerer(start).for_repositories(vec!["/work".to_string()]);
        assert_eq!(look(&mut worked, later), None);
        assert_eq!(
            look(&mut worked, later + Duration::from_secs(1)),
            Some(&b"\r"[..])
        );

        // What the person trusts elsewhere is still being read: no key, and nobody is asked.
        let (send, roots) = std::sync::mpsc::channel();
        let mut waits = answerer(start).for_trusted(Some(roots));
        assert_eq!(look(&mut waits, later), None);
        assert!(waits.engaged());
        send.send(vec!["/work".to_string()]).unwrap();
        assert_eq!(
            look(&mut waits, later + Duration::from_secs(1)),
            Some(&b"\r"[..])
        );

        // Another root leaves the question to the person.
        let (send, roots) = std::sync::mpsc::channel();
        send.send(vec!["/work/other".to_string()]).unwrap();
        let mut left = answerer(start).for_trusted(Some(roots));
        assert_eq!(look(&mut left, later), None);
        assert_eq!(left.left_to_person(), Some(LeftToPerson::OtherFolder));
    }

    /// The person can have said no on another login, also to the session's own folder.
    #[test]
    fn no_question_is_answered_before_the_logins_were_read() {
        let start = Instant::now();
        let modes = TermModes::default();
        let (later, settled) = (Duration::from_secs(1), Duration::from_secs(2));
        let mut root = question(0, 0);
        root.repository = Some("/work".to_string());
        for (asked, roots) in [(question(0, 0), vec![]), (root, vec!["/work".to_string()])] {
            for read in [true, false] {
                let (send, trusted) = std::sync::mpsc::channel();
                let mut waits = answerer(start).for_trusted(Some(trusted));
                let mut look = |after| {
                    let key = waits.observe(start + after, Some(&asked), QUIET, false, &modes);
                    (key, waits.engaged(), waits.left_to_person())
                };
                assert_eq!(look(later), (None, true, None));
                if read {
                    send.send(roots.clone()).unwrap();
                }
                drop(send);
                let first = look(later);
                let then = look(settled);
                if read {
                    assert_eq!(first, (None, true, None));
                    assert_eq!(then, (Some(&b"\r"[..]), false, None));
                } else {
                    let left = (None, false, Some(LeftToPerson::Declined));
                    assert_eq!((first, then), (left, left));
                }
            }
        }
    }

    #[test]
    fn nothing_is_sent_while_drawing_after_typing_or_for_another_folder() {
        let start = Instant::now();
        let modes = TermModes::default();
        let later = start + Duration::from_secs(1);
        let on_yes = question(0, 0);

        let mut drawing = answerer(start);
        let busy = Duration::from_millis(20);
        assert_eq!(
            drawing.observe(later, Some(&on_yes), busy, false, &modes),
            None
        );
        assert_eq!(drawing.left_to_person(), None);

        let mut typed = answerer(start);
        assert_eq!(
            typed.observe(later, Some(&on_yes), QUIET, true, &modes),
            None
        );
        assert_eq!(typed.left_to_person(), Some(LeftToPerson::Typed));
        let much_later = later + Duration::from_secs(2);
        assert_eq!(
            typed.observe(much_later, Some(&on_yes), QUIET, false, &modes),
            None
        );

        let mut elsewhere = answerer(start);
        let mut other = question(0, 0);
        other.folder = Some("/work/other".to_string());
        assert_eq!(
            elsewhere.observe(later, Some(&other), QUIET, false, &modes),
            None
        );
        assert_eq!(elsewhere.left_to_person(), Some(LeftToPerson::OtherFolder));

        let mut unnamed = answerer(start);
        let mut nameless = question(0, 0);
        nameless.folder = None;
        assert_eq!(
            unnamed.observe(later, Some(&nameless), QUIET, false, &modes),
            None
        );
        assert_eq!(unnamed.left_to_person(), Some(LeftToPerson::OtherFolder));

        let mut off =
            FolderAnswerer::new(false, vec!["/work/app".to_string()], start, Pace::default());
        assert_eq!(
            off.observe(later, Some(&on_yes), QUIET, false, &modes),
            None
        );
        assert!(!off.engaged());

        let mut late = answerer(start);
        let after_launch = start + STARTUP_WINDOW + Duration::from_secs(1);
        assert_eq!(
            late.observe(after_launch, Some(&on_yes), QUIET, false, &modes),
            None
        );
        assert_eq!(late.left_to_person(), Some(LeftToPerson::Stuck));
    }

    fn status_event(event: Option<PoolEvent>) -> Option<(SessionActivity, Option<TaskAttention>)> {
        match event? {
            PoolEvent::SessionStatus {
                activity,
                attention,
                ..
            } => Some((activity, attention)),
            other => panic!("unexpected event {other:?}"),
        }
    }

    #[test]
    fn visible_activity_uses_only_fixed_labels_and_tracks_changes_without_repeating_them() {
        use vapor_proto::ProviderKind::{Antigravity, Claude, Codex};
        let start = Instant::now();
        let mut tracker = StatusTracker::new(SessionId("s1".into()), start, Pace::default());
        for (provider, rows, expected) in [
            (Claude, "✽ Thinking… (12s · ↓ 1.2k tokens)", "Thinking"),
            (Claude, "⏺ Read(/private/folder/example)", "Reading files"),
            (
                Codex,
                "• Running cargo test --workspace",
                "Running commands",
            ),
            (Codex, "• apply_patch(omitted)", "Editing files"),
            (Antigravity, "✦ Searching for example", "Searching"),
            (
                Claude,
                "✻ Compacting conversation… (12s · esc to interrupt)",
                "Compacting the conversation",
            ),
            (
                Claude,
                "⏺ Compacting conversation logs saves room.",
                "Working",
            ),
            (
                Codex,
                "• Compacting context (54s • esc to interrupt)",
                "Compacting the conversation",
            ),
            (
                Claude,
                "⏺ mcp__server__action(private argument)",
                "Calling tools",
            ),
            (
                Antigravity,
                "⣾ Compacting conversation...",
                "Compacting the conversation",
            ),
            (
                Codex,
                "• Running old\n• Working (1m · esc to interrupt)\n› Thinking…",
                "Working",
            ),
            (
                Claude,
                "✻ Compacting conversation… (12s)\n\n───\n❯\n───\n  auto mode on\n\n  ⏺ main\n  ◯ general-purpose  Sort the menu",
                "Compacting the conversation",
            ),
        ] {
            let grid: Vec<Vec<_>> = rows.lines().map(|line| line.chars().collect()).collect();
            let status = Status::working().with_working_frame(provider, &grid);
            tracker.set_base(status.clone());
            assert!(
                matches!(tracker.poll(start, 100, false), Some(PoolEvent::SessionStatus {
                detail: Some(label), ..}) if label == expected)
            );
            tracker.set_base(status);
            assert!(tracker.poll(start, 100, false).is_none());
            let mut tall = grid.clone();
            tall.resize(grid.len() + 30, vec![' '; 40]);
            let same = Status::working().with_working_frame(provider, &tall);
            assert_eq!(same.detail.map(|label| label.label()), Some(expected));
            assert_eq!(
                Status::idle().with_working_frame(provider, &grid),
                Status::idle()
            );
        }
    }

    // [sessions.live] A redraw is no news.
    #[test]
    fn half_a_frame_keeps_the_label_of_the_last_whole_one() {
        use vapor_proto::ProviderKind::Codex;
        let start = Instant::now();
        let mut tracker = StatusTracker::new(SessionId("s1".into()), start, Pace::default());
        let mut screen = VtScreen::new(24, 80, 0);
        let mut told = Vec::new();
        let mut read = |cols: usize, bytes: &str, status: Status| {
            screen.resize(24, cols);
            screen.feed(bytes.as_bytes());
            let status = tracker.name_work(status, Codex, &screen);
            tracker.set_base(status);
            if let Some(PoolEvent::SessionStatus { detail, .. }) = tracker.poll(start, 100, false) {
                told.push(detail.unwrap_or_default());
            }
        };
        // Each redraw arrives in two reads.
        let begin = "\x1b[?2026h\x1b[1;1H\x1b[2K";
        for second in 1..=30 {
            read(80, begin, Status::working());
            let row = format!("• Running the checks ({second}s • esc to interrupt)");
            let rest = format!("{row}\r\n\r\n› \x1b[?2026l");
            read(80, &rest, Status::working());
        }
        // A narrower window cuts the row until Codex draws it again.
        read(40, "", Status::working());
        // The next turn begins without the name of this one.
        read(40, begin, Status::idle());
        read(40, begin, Status::working());
        assert_eq!(told, ["Working", "Running commands", "", "Working"]);
    }

    // [sessions.live]
    #[test]
    fn each_frame_of_claude_codes_spinner_has_the_same_label() {
        use vapor_proto::ProviderKind::Claude;
        let label = |above: &str, row: &str| {
            let rows = format!("{above}\n\n{row}\n\n────\n❯\n────");
            let grid: Vec<Vec<_>> = rows.lines().map(|line| line.chars().collect()).collect();
            working_label(Claude, &grid)
        };
        for (says, expected) in [
            ("Whirlpooling… (7s · ↓ 1.2k tokens)", LiveActivity::Working),
            ("Thinking… (7s)", LiveActivity::Thinking),
            ("Compacting conversation… (7s)", LiveActivity::Compacting),
        ] {
            for mark in ['·', '✢', '✳', '✶', '✻', '✽'] {
                let row = format!("{mark} {says}");
                assert_eq!(label("⏺ Searching the notes", &row), expected, "{row}");
            }
        }
        // Other rows can begin with such a mark, or end like the spinner.
        for row in ["     · Thinking…", "· Thinking", "❯ Thinking…"] {
            assert_eq!(
                label("⏺ Read(a.md)", row),
                LiveActivity::ReadingFiles,
                "{row}"
            );
        }
    }

    #[test]
    fn codex_open_circle_activity_uses_the_latest_status_row() {
        use vapor_proto::ProviderKind::{Claude, Codex};
        let activity = |client, rows: &str| {
            let grid: Vec<Vec<_>> = rows.lines().map(|line| line.chars().collect()).collect();
            Status::working().with_working_frame(client, &grid).detail
        };
        assert_eq!(
            activity(Codex, "• Running old\n◦ Working (2s • esc to interrupt)"),
            Some(LiveActivity::Working)
        );
        assert_eq!(
            activity(
                Codex,
                "• Thinking…\n◦ Running cargo test (2s • esc to interrupt)"
            ),
            Some(LiveActivity::RunningCommands)
        );
        for row in [
            "◦ Running a test is useful.",
            "◦ Running a test? Press esc to interrupt)",
            "• Running old\n◦ Unknown status (2s • esc to interrupt)",
            "  ◦ Running quoted (2s • esc to interrupt)",
            "› ◦ Reading quoted (2s • esc to interrupt)",
            "◦ Running a test (2s • esc to interrupt) was the old status.",
            "◦ Running truncated (2s • esc to inter",
            "◦ Working (3s • esc to interrupt) · 1 background terminal running",
        ] {
            assert_eq!(activity(Codex, row), Some(LiveActivity::Working), "{row}");
        }
        assert_eq!(
            activity(Claude, "◦ Running cargo test (2s • esc to interrupt)"),
            Some(LiveActivity::Working)
        );
    }

    #[test]
    fn codex_activity_stays_the_same_across_spinners_and_queue_updates() {
        use vapor_proto::ProviderKind::Codex;
        let start = Instant::now();
        let mut tracker = StatusTracker::new(SessionId("s".into()), start, Pace::default());
        let status = |rows: &str| {
            let grid: Vec<Vec<_>> = rows.lines().map(|line| line.chars().collect()).collect();
            Status::working().with_working_frame(Codex, &grid)
        };
        for (index, rows) in [
            "• Running private argument (1s • esc to interrupt)",
            "◦ Running private argument (2s • esc to interrupt) · 1 background terminal running",
            "• Running private argument (1m · esc to interrupt) · 2 background terminals running",
            "◦ Running private argument (1m 2s • esc to interrupt)\n• Queued follow-up inputs\n  • Editing queued text\n› Ask Codex to do anything",
        ]
        .into_iter()
        .enumerate()
        {
            let frame = status(rows);
            assert_eq!(frame.detail, Some(LiveActivity::RunningCommands), "{rows}");
            tracker.set_base(frame);
            let event = tracker.poll(start, 100, false);
            if index == 0 {
                assert!(matches!(event, Some(PoolEvent::SessionStatus {
                    detail: Some(label), ..}) if label == "Running commands"));
            } else {
                assert_eq!(event, None);
            }
        }
        for marker in ['•', '◦'] {
            let rows = format!(
                "{marker} Searching private (1h 38m 22s • esc to interrupt)\n• Queued follow-up inputs\n  ? 1 question\n    ⇧← to answer"
            );
            assert_eq!(
                status(&rows).detail,
                Some(LiveActivity::Searching),
                "{rows}"
            );
        }
    }

    #[test]
    fn codex_activity_does_not_infer_work_from_history_or_an_incomplete_status() {
        use vapor_proto::ProviderKind::{Claude, Codex};
        let queue = "• Queued follow-up inputs";
        for rows in [
            "• Running old",
            "• Running old\n◦ Working (3s • esc to interrupt)",
            "• Running old (2s • esc to interrupt)\nA later message",
            "  • Running indented (2s • esc to interrupt)",
            "◦ Running prose (press esc to interrupt)",
            "◦ Running clipped (3s • esc to inter",
            "◦ Running example (1s • esc to interrupt) · 0 background terminals running",
            "◦ Running example (1s • esc to interrupt) · 2 background terminal running",
            "◦ Running example (1s • esc to interrupt) · 1 background terminal running later",
        ] {
            let rows = format!("{rows}\n{queue}\n  ? 1 question");
            let grid: Vec<Vec<_>> = rows.lines().map(|line| line.chars().collect()).collect();
            assert_eq!(working_label(Codex, &grid), LiveActivity::Working, "{rows}");
        }
        let grid = [
            "• Searching private (3s • esc to interrupt)"
                .chars()
                .collect(),
            queue.chars().collect(),
        ];
        assert_eq!(working_label(Claude, &grid), LiveActivity::Working);
    }

    #[test]
    fn codex_activity_checks_the_whole_background_hint_for_both_markers() {
        use vapor_proto::ProviderKind::Codex;
        for marker in ['•', '◦'] {
            for fragment in [
                "a delay • esc to interrupt) · 1 background terminal running",
                "2s • esc to interrupt) · 01 background terminal running",
                "2s • esc to interrupt) · 02 background terminals running",
                "2s • esc to interrupt) · 3 background terminals run",
                "2s • esc to interrupt) · 1 background terminal running again",
                "2s • esc to interrupt) · 1 background terminal running (1s • esc to interrupt)",
                "2s • esc to interrupt) · ３ background terminals running",
            ] {
                let row = format!("{marker} Running example ({fragment}");
                let grid = [row.chars().collect()];
                assert_eq!(working_label(Codex, &grid), LiveActivity::Working, "{row}");
            }
        }
    }

    #[test]
    fn codex_activity_checks_the_timer_beyond_the_label_prefix() {
        use vapor_proto::ProviderKind::Codex;
        for marker in ['•', '◦'] {
            let timer = "(1m 30s • esc to interrupt) · 2 background terminals running";
            for width in [95, 96, 97, 107, 172, 260] {
                let start = format!("{marker} Running ");
                let command = "x".repeat(width - start.chars().count() - timer.chars().count() - 1);
                let row = format!("{start}{command} {timer}");
                assert_eq!(row.chars().count(), width);
                for (extra, expected) in [
                    ("", LiveActivity::RunningCommands),
                    (" again", LiveActivity::Working),
                    ("x", LiveActivity::Working),
                ] {
                    let grid = [format!("{row}{extra:<40}").chars().collect()];
                    assert_eq!(
                        working_label(Codex, &grid),
                        expected,
                        "{marker} {width} {extra}"
                    );
                }
            }
        }
    }

    #[test]
    fn codex_activity_does_not_attribute_clipped_or_split_rows() {
        use vapor_proto::ProviderKind::Codex;
        for marker in ['•', '◦'] {
            for width in [72, 97, 140] {
                let running = format!("{marker} Running tests (3s • esc to interrupt)");
                let old = "• Reading old";
                for row in [
                    format!("{marker} Running clipped (3s • esc to inter"),
                    format!("{marker} Running prose (press esc to interrupt)"),
                    format!("{marker} Thinking (esc to interrupt)"),
                    format!(
                        "{marker} Reading {} (later esc to interrupt)",
                        "x".repeat(width)
                    ),
                    format!("{running:<width$}│"),
                    format!("{old:<width$}│{running}"),
                ] {
                    let grid = [row.chars().collect()];
                    assert_eq!(working_label(Codex, &grid), LiveActivity::Working, "{row}");
                }
            }
        }
    }

    #[test]
    fn codex_activity_finds_the_timer_after_parentheses_and_ignores_side_work() {
        use vapor_proto::ProviderKind::Codex;
        let long = format!(
            "◦ Running (example) {} (1s • esc to interrupt)",
            "x".repeat(112)
        );
        for row in ["• Running a command (debug)", long.as_str()] {
            assert_eq!(
                working_label(Codex, &[row.chars().collect()]),
                LiveActivity::RunningCommands
            );
        }
        let grid = [
            "• Reading old".chars().collect(),
            format!("{:110}│◦ Running example (2s • esc to interrupt)", "")
                .chars()
                .collect(),
        ];
        assert_eq!(working_label(Codex, &grid), LiveActivity::Working);
    }

    #[test]
    fn undifferentiated_working_activity_is_explicit_and_does_not_claim_thinking() {
        let start = Instant::now();
        let mut tracker = StatusTracker::new(SessionId("s1".to_string()), start, Pace::default());
        tracker.set_base(Status::working());
        assert!(matches!(tracker.poll(start, 100, false),
            Some(PoolEvent::SessionStatus {detail: Some(label), ..}) if label == "Working"));
    }

    #[test]
    fn a_reset_does_not_withdraw_an_error() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut t = StatusTracker::new(SessionId("s1".into()), start, Pace::default());
        t.set_base(Status::needs_you(AttentionKind::Error, "client error"));
        assert!(t.poll(at(0), 0, false).is_none());
        let (_, Some(alert)) = status_event(t.poll(at(1), 1, false)).unwrap() else {
            panic!("expected a published error")
        };
        assert_eq!(alert.kind, AttentionKind::Error);
        t.forget_base();
        assert!(t.poll(at(2), 2, false).is_none());
    }

    #[test]
    fn a_request_is_reported_once_it_has_stood_and_not_while_being_answered() {
        let start = Instant::now();
        let mut tracker = StatusTracker::new(SessionId("s1".to_string()), start, Pace::default());
        assert_eq!(tracker.poll(start, 100, false), None);

        tracker.set_base(Status::working());
        assert_eq!(
            status_event(tracker.poll(start, 100, false)),
            Some((SessionActivity::Working, None))
        );
        assert_eq!(tracker.poll(start, 100, false), None, "sent once");

        tracker.set_base(Status::needs_you(
            AttentionKind::Permission,
            "Allow Bash: ls",
        ));
        let t1 = start + Duration::from_millis(100);
        assert_eq!(tracker.poll(t1, 101, false), None, "too fresh");
        // While the wrapper answers the prompt itself, the clock does not run.
        let t2 = t1 + Duration::from_secs(2);
        assert_eq!(tracker.poll(t2, 103, true), None);
        let t3 = t2 + Duration::from_millis(300);
        assert_eq!(tracker.poll(t3, 103, false), None);
        let t4 = t2 + NEEDS_YOU_HOLD;
        assert_eq!(
            status_event(tracker.poll(t4, 104, false)),
            Some((
                SessionActivity::NeedsYou,
                Some(TaskAttention {
                    kind: AttentionKind::Permission,
                    message: "Allow Bash: ls".to_string(),
                    since_secs: 101,
                })
            ))
        );

        // A prompt that goes away before it has stood is never reported.
        tracker.set_base(Status::working());
        assert!(tracker.poll(t4, 104, false).is_some());
        tracker.set_base(Status::needs_you(AttentionKind::Question, "Pick one"));
        assert_eq!(tracker.poll(t4, 104, false), None);
        tracker.set_base(Status::working());
        let t5 = t4 + Duration::from_secs(5);
        assert_eq!(tracker.poll(t5, 109, false), None, "still working, as sent");
    }

    #[test]
    fn a_working_question_reports_once_and_clears_without_a_hold() {
        let start = Instant::now();
        let mut tracker = StatusTracker::new(SessionId("s".into()), start, Pace::default());
        tracker.set_base(Status::working());
        assert!(tracker.poll(start, 100, false).is_some());
        tracker.working_question(true);
        assert!(tracker.poll(start, 100, false).is_none());
        let due = start + NEEDS_YOU_HOLD;
        let (activity, question) = status_event(tracker.poll(due, 101, false)).unwrap();
        assert_eq!(activity, SessionActivity::Working);
        assert_eq!(question.unwrap().kind, AttentionKind::Question);
        assert!(tracker.is_working());
        assert_eq!(tracker.hold_kind(), None);
        tracker.set_base(Status::working());
        tracker.working_question(true);
        assert!(tracker.poll(due, 102, false).is_none());
        tracker.working_question(false);
        assert_eq!(
            status_event(tracker.poll(due, 103, false)),
            Some((SessionActivity::Working, None))
        );
    }

    #[test]
    fn approval_notice_is_immediate_during_another_answerers_grace_period() {
        let start = Instant::now();
        let mut tracker = StatusTracker::new(SessionId("s".into()), start, Pace::default());
        tracker.set_base(Status::idle());
        tracker.sync_permission(
            None,
            Some(ApprovalNotice::Waiting {
                sequence: 1,
                message: "Review timed out",
            }),
            true,
        );
        let (_, attention) = status_event(tracker.poll(start, 1, true)).unwrap();
        assert_eq!(attention.unwrap().message, "Review timed out");
        assert!(tracker.poll(start, 2, false).is_none());
        tracker.sync_permission(
            Some(ScreenQuestion::Permission("Folder question".into())),
            None,
            true,
        );
        assert!(tracker.poll(start, 3, false).is_none());
        let later = start + NEEDS_YOU_HOLD;
        let (_, attention) = status_event(tracker.poll(later, 4, false)).unwrap();
        assert_eq!(attention.unwrap().message, "Folder question");
    }

    #[test]
    fn approval_notice_clears_once_when_a_full_redraw_supplies_no_activity() {
        let now = Instant::now();
        let mut tracker = StatusTracker::new(SessionId("s".into()), now, Pace::default());
        tracker.sync_permission(
            None,
            Some(ApprovalNotice::Waiting {
                sequence: 1,
                message: "Review timed out",
            }),
            true,
        );
        assert!(matches!(
            tracker.poll(now, 1, false),
            Some(PoolEvent::SessionStatus {
                activity: SessionActivity::NeedsYou,
                ..
            })
        ));
        tracker.forget_base();
        tracker.sync_permission(None, None, false);
        assert!(tracker.poll(now, 1, false).is_none());
        assert_eq!(tracker.hold_kind(), Some(AttentionKind::Permission));
        tracker.sync_permission(None, None, true);
        assert!(
            matches!(tracker.poll(now,2,false),
                Some(PoolEvent::SessionStatus {activity:SessionActivity::Working,attention:None,detail:Some(detail),..})
                if detail=="Waiting for client status"
            ),
            "the last request left an open notification"
        );
        assert!(tracker.poll(now, 3, false).is_none());
        assert!(!tracker.is_idle() && !tracker.is_working());
        tracker.set_base(Status::working());
        assert!(matches!(tracker.poll(now,4,false),
            Some(PoolEvent::SessionStatus {activity:SessionActivity::Working,attention:None,detail:Some(detail),..})
            if detail=="Working"
        ));
    }

    #[test]
    fn approval_notice_during_review_preserves_unrelated_holds_and_the_client_status() {
        let now = Instant::now();
        for kind in [
            AttentionKind::Error,
            AttentionKind::Limit,
            AttentionKind::Question,
        ] {
            let mut tracker = StatusTracker::new(SessionId("s".into()), now, Pace::default());
            tracker.set_base(Status::idle());
            tracker.set_hold(Some(Status::needs_you(kind, "Other hold")));
            tracker.sync_permission(None, Some(ApprovalNotice::Reviewing), true);
            assert_eq!(tracker.hold_kind(), Some(kind));
            tracker.set_hold(None);
            tracker.sync_permission(None, Some(ApprovalNotice::Reviewing), true);
            assert_eq!(
                status_event(tracker.poll(now, 1, true)),
                Some((SessionActivity::Working, None))
            );
            assert!(
                !tracker.is_idle() && !tracker.is_working(),
                "review isn't client activity"
            );
            tracker.sync_permission(None, None, true);
            assert!(tracker.is_idle());
            assert_eq!(
                status_event(tracker.poll(now, 2, false)),
                Some((SessionActivity::Idle, None))
            );
        }
    }

    #[test]
    fn approval_notice_tracks_the_question_on_screen_without_an_idle_gap() {
        let start = Instant::now();
        let mut tracker = StatusTracker::new(SessionId("s".into()), start, Pace::default());
        tracker.set_base(Status::idle());
        tracker.sync_permission(
            Some(ScreenQuestion::Permission("Folder question".into())),
            None,
            true,
        );
        assert!(tracker.poll(start, 1, false).is_none());

        let mut t = start + Duration::from_millis(1);
        for (time, message) in [(2, "Review timed out"), (3, "Command wraps")] {
            let notice = Some(ApprovalNotice::Waiting {
                sequence: time,
                message,
            });
            tracker.sync_permission(None, notice, true);
            let (activity, attention) = status_event(tracker.poll(t, time, false)).unwrap();
            assert_eq!(activity, SessionActivity::NeedsYou);
            let reported = attention.unwrap();
            assert_eq!(reported.kind, AttentionKind::Permission);
            assert_eq!(reported.message, message);
            assert_eq!(reported.since_secs, time);
            tracker.sync_permission(None, notice, true);
            assert!(tracker.poll(t, time, false).is_none());
            tracker.sync_permission(None, None, false);
            assert_eq!(tracker.hold_kind(), Some(AttentionKind::Permission));
            t += Duration::from_secs(1);
        }
        tracker.sync_permission(None, None, true);
        assert_eq!(
            status_event(tracker.poll(t, 4, false)),
            Some((SessionActivity::Idle, None))
        );

        tracker.set_hold(Some(Status::needs_you(AttentionKind::Limit, "Limit")));
        tracker.sync_permission(
            None,
            Some(ApprovalNotice::Waiting {
                sequence: 4,
                message: "Command wraps",
            }),
            true,
        );
        assert_eq!(tracker.hold_kind(), Some(AttentionKind::Limit));
    }

    #[test]
    fn a_hold_outranks_what_the_client_reports_until_it_is_cleared() {
        let start = Instant::now();
        let mut tracker = StatusTracker::new(SessionId("s1".to_string()), start, Pace::default());
        tracker.set_base(Status::idle());
        assert!(tracker.is_idle());
        tracker.set_hold(Some(Status::needs_you(
            AttentionKind::Limit,
            "All accounts are out of usage",
        )));
        assert!(!tracker.is_idle());
        assert_eq!(tracker.hold_kind(), Some(AttentionKind::Limit));
        assert_eq!(tracker.poll(start, 5, false), None);
        let later = start + NEEDS_YOU_HOLD;
        let (activity, attention) = status_event(tracker.poll(later, 6, false)).unwrap();
        assert_eq!(activity, SessionActivity::NeedsYou);
        assert_eq!(attention.unwrap().kind, AttentionKind::Limit);

        tracker.set_hold(None);
        assert_eq!(
            status_event(tracker.poll(later, 6, false)),
            Some((SessionActivity::Idle, None))
        );

        // An explicitly escalated approval reports NeedsYou immediately with 0 ms hold.
        tracker.set_hold_immediate(Some(Status::needs_you(
            AttentionKind::Permission,
            "Waiting for you to approve a command",
        )));
        let (activity, attention) = status_event(tracker.poll(later, 7, false)).unwrap();
        assert_eq!(activity, SessionActivity::NeedsYou);
        assert_eq!(attention.unwrap().kind, AttentionKind::Permission);
    }

    #[test]
    fn status_tracker_switching_overrides_idle_and_limit_hold_and_reconciles_on_exit() {
        let start = Instant::now();

        // 1. Idle -> switching -> Idle, and is_idle() is false while switching.
        let mut tracker = StatusTracker::new(SessionId("s1".into()), start, Pace::default());
        tracker.set_base(Status::idle());
        assert!(tracker.is_idle());
        assert_eq!(
            tracker.poll(start, 1, false),
            Some(PoolEvent::SessionStatus {
                session_id: SessionId("s1".into()),
                activity: SessionActivity::Idle,
                attention: None,
                detail: None,
            })
        );
        tracker.set_switching(true);
        assert!(!tracker.is_idle());
        assert_eq!(
            tracker.poll(start, 2, true),
            Some(PoolEvent::SessionStatus {
                session_id: SessionId("s1".into()),
                activity: SessionActivity::Working,
                attention: None,
                detail: Some(vapor_proto::SWITCHING_LOGIN.into()),
            })
        );
        // Deduplicated while unchanged.
        assert_eq!(tracker.poll(start, 3, true), None);
        tracker.set_switching(false);
        assert!(tracker.is_idle());
        assert_eq!(
            tracker.poll(start, 4, false),
            Some(PoolEvent::SessionStatus {
                session_id: SessionId("s1".into()),
                activity: SessionActivity::Idle,
                attention: None,
                detail: None,
            })
        );

        // 2. Limit hold -> switching (zero delay) -> Limit hold.
        let mut tracker = StatusTracker::new(SessionId("s2".into()), start, Pace::default());
        tracker.set_base(Status::idle());
        tracker.set_hold(Some(Status::needs_you(
            AttentionKind::Limit,
            "All accounts are out of usage",
        )));
        assert_eq!(tracker.poll(start, 5, false), None);
        let held = start + NEEDS_YOU_HOLD;
        let (activity, attention) = status_event(tracker.poll(held, 6, false)).unwrap();
        assert_eq!(activity, SessionActivity::NeedsYou);
        assert_eq!(attention.unwrap().kind, AttentionKind::Limit);

        tracker.set_switching(true);
        assert!(!tracker.is_idle());
        assert_eq!(
            tracker.poll(held, 7, true),
            Some(PoolEvent::SessionStatus {
                session_id: SessionId("s2".into()),
                activity: SessionActivity::Working,
                attention: None,
                detail: Some(vapor_proto::SWITCHING_LOGIN.into()),
            })
        );
        tracker.set_switching(false);
        assert!(!tracker.is_idle());
        assert_eq!(tracker.poll(held, 8, false), None);
        let restored = held + NEEDS_YOU_HOLD;
        let (activity, attention) = status_event(tracker.poll(restored, 9, false)).unwrap();
        assert_eq!(activity, SessionActivity::NeedsYou);
        assert_eq!(attention.unwrap().kind, AttentionKind::Limit);

        // 3. Unknown base -> switching -> AWAITING_CLIENT (once).
        let mut tracker = StatusTracker::new(SessionId("s3".into()), start, Pace::default());
        assert!(!tracker.is_idle());
        tracker.set_switching(true);
        assert!(!tracker.is_idle());
        assert_eq!(
            tracker.poll(start, 10, false),
            Some(PoolEvent::SessionStatus {
                session_id: SessionId("s3".into()),
                activity: SessionActivity::Working,
                attention: None,
                detail: Some(vapor_proto::SWITCHING_LOGIN.into()),
            })
        );
        tracker.set_switching(false);
        assert_eq!(
            tracker.poll(start, 11, false),
            Some(PoolEvent::SessionStatus {
                session_id: SessionId("s3".into()),
                activity: SessionActivity::Working,
                attention: None,
                detail: Some(vapor_proto::AWAITING_CLIENT.into()),
            })
        );
        assert_eq!(tracker.poll(start, 12, false), None);
    }

    #[test]
    fn a_lost_sign_in_is_told_when_no_other_login_goes_on_with_the_turn() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let told = |tracker: &mut StatusTracker, ms| {
            status_event(tracker.poll(at(ms), ms / 1000, false)).map(|(activity, _)| activity)
        };
        let lost = || {
            let mut tracker = StatusTracker::new(SessionId("s1".into()), start, Pace::default());
            tracker.set_base(Status::working());
            assert_eq!(told(&mut tracker, 0), Some(SessionActivity::Working));
            tracker.set_base(Status::needs_you(AttentionKind::Auth, "Please run /login"));
            assert_eq!(told(&mut tracker, 1_000), None);
            assert_eq!(told(&mut tracker, 6_000), None);
            tracker
        };
        // The client of another login says what it does.
        let mut moved = lost();
        moved.set_base(Status::idle());
        assert_eq!(told(&mut moved, 7_000), Some(SessionActivity::Idle));
        // Vapor has looked, and no login has room.
        let mut stays = lost();
        stays.set_hold(Some(Status::needs_you(AttentionKind::Auth, "Sign in")));
        assert_eq!(told(&mut stays, 7_000), None);
        assert_eq!(told(&mut stays, 7_600), Some(SessionActivity::NeedsYou));
        // Vapor has nothing to say about it.
        let mut quiet = lost();
        assert_eq!(told(&mut quiet, 10_999), None);
        assert_eq!(told(&mut quiet, 11_000), Some(SessionActivity::NeedsYou));
    }

    #[test]
    fn a_notice_stands_whenever_the_client_is_idle_and_keeps_the_session_open_to_messages() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut tracker = StatusTracker::new(SessionId("s1".into()), start, Pace::default());
        let lost = Status::needs_you(AttentionKind::Error, "Tell the new client what to do next.");
        *tracker.notice() = Some(lost);
        let shown = |tracker: &mut StatusTracker, s| {
            assert!(tracker.hold_kind().is_none());
            assert!(tracker.poll(at(s), s, false).is_none_or(|event| {
                status_event(Some(event)).unwrap().0 != SessionActivity::NeedsYou
            }));
            status_event(tracker.poll(at(s + 1), s + 1, false))
        };
        // The recap itself, then the wait for the person.
        tracker.set_base(Status::working());
        assert_eq!(shown(&mut tracker, 0), None);
        tracker.set_base(Status::idle());
        let (_, Some(first)) = shown(&mut tracker, 2).unwrap() else {
            panic!("expected the notice")
        };
        assert_eq!(first.kind, AttentionKind::Error);
        assert!(tracker.is_idle());
        // A message from Vapor or another session answers nothing.
        tracker.set_base(Status::working());
        assert_eq!(shown(&mut tracker, 4), None);
        tracker.set_base(Status::idle());
        assert!(shown(&mut tracker, 6).unwrap().1.is_some());
        // The person does.
        *tracker.notice() = None;
        assert_eq!(
            status_event(tracker.poll(at(8), 8, false)),
            Some((SessionActivity::Idle, None))
        );
    }

    #[test]
    fn an_erased_screen_supplies_no_turn_evidence_and_preserves_wrapper_holds() {
        let now = Instant::now();
        let mut tracker = StatusTracker::new(SessionId("s".into()), now, Pace::default());
        tracker.set_base(Status::working());
        tracker.set_hold(Some(Status::needs_you(
            AttentionKind::Error,
            "Handoff failed",
        )));
        tracker.forget_base();
        assert!(!tracker.is_working() && !tracker.is_idle());
        assert_eq!(tracker.hold_kind(), Some(AttentionKind::Error));
        tracker.set_hold(None);
        assert_eq!(tracker.poll(now, 1, false), None);
        tracker.set_base(Status::idle());
        assert_eq!(
            status_event(tracker.poll(now, 2, false)),
            Some((SessionActivity::Idle, None))
        );
    }

    // [queue.unsure]
    #[test]
    fn notification_context_redacts_client_words_before_they_become_a_status() {
        let mut report = StatusReport::from_vapor(ProgramStatus::Blocked, "dialog open");
        report.title = Some("Check password=fixture-value".into());
        for message in ["dialog open", "Check password=fixture-value"] {
            report.message = Some(message.into());
            let (_, text) = Status::from_report(&report).attention.unwrap();
            assert!(!text.contains("fixture-value"));
        }
    }

    // [queue.unsure]
    #[test]
    fn antigravity_naming_the_session_does_not_replace_the_question() {
        let mut report = StatusReport::from_vapor(ProgramStatus::Blocked, "Which format?");
        report.app = "antigravity".into();
        report.kind = Some(BlockedKind::Question);
        let ask = Status::from_report(&report);
        assert_eq!(
            ask,
            Status::needs_you(AttentionKind::Question, "Which format?")
        );
        report.title = Some("Prepare the images".into());
        assert_eq!(Status::from_report(&report), ask);
        report.message = Some("input needed".into());
        assert_eq!(
            Status::from_report(&report),
            Status::needs_you(AttentionKind::Question, vapor_proto::CLIENT_QUESTION)
        );
    }

    // [queue.unsure]
    #[test]
    fn notification_context_keeps_a_question_behind_a_dialog_marker() {
        let title = "Which release should I check?";
        let mut report = StatusReport::from_vapor(ProgramStatus::Blocked, "");
        report.app = "claude-code".into();
        for kind in [None, Some(BlockedKind::Question)] {
            report.kind = kind;
            report.title = Some(title.into());
            for msg in [None, Some("  "), Some(" Dialog OPEN "), Some(title)] {
                report.message = msg.map(str::to_owned);
                assert_eq!(
                    Status::from_report(&report),
                    Status::needs_you(AttentionKind::Question, title)
                );
            }
            report.message = Some("Both builds passed.".into());
            assert_eq!(
                Status::from_report(&report),
                Status::needs_you(
                    AttentionKind::Question,
                    format!("{title}\nBoth builds passed.")
                )
            );
        }
        report.kind = None;
        report.title = None;
        report.message = Some("dialog open".into());
        let status = Status::from_report(&report);
        assert_eq!(status.activity, SessionActivity::NeedsYou);
        let (kind, text) = status.attention.unwrap();
        assert_eq!(kind, AttentionKind::Question);
        assert!(
            text.contains("session") && !text.contains("your answer"),
            "{text}"
        );
    }

    #[test]
    fn client_reports_map_to_statuses() {
        let mut report = StatusReport::from_vapor(ProgramStatus::Blocked, "");
        // [queue.unsure] Claude Code says the last two about words that are too long for a report.
        let general = ["", "dialog open", "input needed", "permission prompt"];
        for says_nothing in [None].into_iter().chain(general.map(Some)) {
            report.message = says_nothing.map(str::to_owned);
            report.kind = None;
            assert_eq!(
                Status::from_report(&report),
                Status::needs_you(AttentionKind::Question, vapor_proto::CLIENT_DIALOG)
            );
            report.kind = Some(BlockedKind::Question);
            assert_eq!(
                Status::from_report(&report),
                Status::needs_you(
                    AttentionKind::Question,
                    "Open the session to read the question."
                )
            );
            report.kind = Some(BlockedKind::Permission);
            assert_eq!(
                Status::from_report(&report),
                Status::needs_you(AttentionKind::Permission, "Waiting for your approval")
            );
        }
        report.kind = None;
        report.message = Some("Choose a folder".into());
        assert_eq!(
            Status::from_report(&report),
            Status::needs_you(AttentionKind::Question, "Choose a folder")
        );
        report.kind = Some(BlockedKind::Permission);
        report.message = Some("Allow Bash: cargo test".to_string());
        assert_eq!(
            Status::from_report(&report),
            Status::needs_you(AttentionKind::Permission, "Allow Bash: cargo test")
        );
        report.kind = Some(BlockedKind::Auth);
        report.message = Some("   ".to_string());
        assert_eq!(
            Status::from_report(&report),
            Status::needs_you(AttentionKind::Auth, "Sign-in required")
        );
        for state in [
            ProgramStatus::Idle,
            ProgramStatus::Done,
            ProgramStatus::Error,
        ] {
            assert_eq!(
                Status::from_report(&StatusReport::from_vapor(state, "x")),
                Status::idle()
            );
        }
        assert_eq!(
            Status::from_report(&StatusReport::from_vapor(ProgramStatus::Working, "x")),
            Status::working()
        );
    }

    fn failure(id: &str, at_ms: u64, recent: u32) -> TurnFailure {
        TurnFailure {
            id: id.to_string(),
            kind: FailureKind::Transient,
            at_ms,
            summary: "API error: overloaded".to_string(),
            recent,
        }
    }

    const STARTED_MS: u64 = 1_000_000;

    #[allow(clippy::too_many_arguments)]
    fn tick(
        continuation: &mut Continuation,
        now: Instant,
        now_ms: u64,
        at_empty_prompt: bool,
        working: bool,
        last_typed_ms: Option<u64>,
        modes: &TermModes,
        read_failure: &mut dyn FnMut() -> Option<TurnFailure>,
    ) -> ContinueAction {
        let seen = Observed {
            now,
            now_ms,
            at_empty_prompt,
            working,
            last_typed_ms,
            clear_to_submit: !working,
        };
        continuation.tick(seen, modes, read_failure)
    }

    /// Runs a continuation up to the point where the sentence has been typed and Enter is
    /// still to come. Returns it with the instant and the Unix time of the typing.
    fn typed_and_awaiting_enter() -> (Continuation, Instant, u64) {
        let start = Instant::now();
        let mut c = Continuation::new(true, STARTED_MS).with_timing(
            ContinuationPolicy {
                first_wait_ms: 0,
                ..ContinuationPolicy::default()
            },
            Pace::default(),
        );
        c.turn_seen = true;
        let failed_at = STARTED_MS + 60_000;
        let mut read = || Some(failure("f1", failed_at, 1));
        let modes = TermModes::default();
        let idle = |now, now_ms| Observed {
            now,
            now_ms,
            at_empty_prompt: true,
            working: false,
            last_typed_ms: None,
            clear_to_submit: true,
        };
        assert_eq!(
            c.tick(idle(start, failed_at + 100), &modes, &mut read),
            ContinueAction::Nothing
        );
        let typed_at = start + IDLE_SETTLE;
        let typed_ms = failed_at + 2_000;
        assert_eq!(
            c.tick(idle(typed_at, typed_ms), &modes, &mut read),
            ContinueAction::Type(CONTINUE_PROMPT.as_bytes().to_vec())
        );
        (c, typed_at, typed_ms)
    }

    // [sessions.by-hand] Age a failure past the retry window while the
    // same wrapper waits offline. A fresh reader cannot start that wait.
    #[test]
    fn only_an_outstanding_lookup_survives_an_overnight_outage() {
        let start = Instant::now();
        let mut lookup = failure("lookup", STARTED_MS + 1000, 1);
        lookup.kind = FailureKind::CodexRouting;
        let eligible_ms = STARTED_MS + 30_000;
        let morning = eligible_ms + 8 * 3_600_000;
        for (supervised, typed, expect) in [
            (false, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            let mut c = Continuation::new(true, STARTED_MS);
            c.turn_seen = true;
            c.idle_since = Some(start);
            let modes = TermModes::default();
            let mut seen = Observed {
                now: start + IDLE_SETTLE,
                now_ms: eligible_ms,
                at_empty_prompt: true,
                working: false,
                last_typed_ms: Some(STARTED_MS),
                clear_to_submit: true,
            };
            if supervised {
                let check = c.tick(seen, &modes, &mut || Some(lookup.clone()));
                assert_eq!(check, ContinueAction::CheckNetwork(lookup.id.clone()));
                assert!(c.attempts_ms.is_empty());
                c.transcript_changed();
            }
            seen.now_ms = morning;
            if typed {
                seen.last_typed_ms = Some(morning - 1000);
            }
            let mut read = || {
                if supervised {
                    FailureRead::Reconnected {
                        failure: lookup.clone(),
                        eligible_ms,
                    }
                } else {
                    FailureRead::Ready(Some(lookup.clone()))
                }
            };
            let action = c.tick_in_editor(seen, &modes, &mut read, |_| false);
            assert_eq!(matches!(action, ContinueAction::Type(_)), expect);
            assert_eq!(c.attempts_ms.len(), usize::from(expect));
        }
    }

    #[test]
    fn continuation_keeps_the_deadline_across_a_probe_and_rechecks_before_enter() {
        for still_failed in [true, false] {
            let (mut c, at, millis) = typed_and_awaiting_enter();
            let seen = Observed {
                now: at + ENTER_DELAY,
                now_ms: millis + 150,
                at_empty_prompt: false,
                working: false,
                last_typed_ms: None,
                clear_to_submit: true,
            };
            let modes = TermModes::default();
            assert_eq!(
                c.tick_in_editor(seen, &modes, &mut || FailureRead::Pending, |_| true),
                ContinueAction::Nothing
            );
            assert!(c.typing());
            let mut read =
                || FailureRead::Ready(still_failed.then(|| failure("f1", STARTED_MS + 60_000, 1)));
            assert_eq!(
                c.tick_in_editor(seen, &modes, &mut read, |_| true),
                if still_failed {
                    ContinueAction::Type(vec![b'\r'])
                } else {
                    ContinueAction::Nothing
                }
            );
            assert!(!c.typing());
        }
    }

    #[test]
    fn disabling_vapor_approve_after_typing_never_sends_the_unfinished_enter() {
        let (mut continuation, at, millis) = typed_and_awaiting_enter();
        assert!(continuation.typing());
        continuation.client_replaced(millis + 1);
        let seen = Observed {
            now: at + ENTER_DELAY,
            now_ms: millis + 150,
            at_empty_prompt: true,
            working: false,
            last_typed_ms: None,
            clear_to_submit: true,
        };
        assert!(!continuation.typing());
        assert_eq!(
            continuation.tick(seen, &TermModes::default(), &mut || panic!(
                "retired failure was polled"
            )),
            ContinueAction::Nothing
        );
    }

    #[test]
    fn a_continuation_waits_after_each_delayed_write() {
        let (mut c, at, ms) = typed_and_awaiting_enter();
        let seen = |wait: Duration| Observed {
            now: at + wait,
            now_ms: ms + u64::try_from(wait.as_millis()).unwrap(),
            at_empty_prompt: false,
            working: false,
            last_typed_ms: None,
            clear_to_submit: true,
        };
        let modes = TermModes::default();
        let mut read = || Some(failure("f1", STARTED_MS + 60_000, 1));
        let pasted = Duration::from_secs(8);
        c.written(at + pasted, ms);
        assert_eq!(
            c.tick(seen(pasted), &modes, &mut read),
            ContinueAction::Nothing
        );
        let selected = seen(pasted + ENTER_DELAY);
        assert_eq!(
            c.tick(selected, &modes, &mut read),
            ContinueAction::Type(b"\r".to_vec())
        );
        let entered = pasted * 2;
        c.written(at + entered, selected.now_ms);
        assert_eq!(
            c.tick(seen(entered), &modes, &mut read),
            ContinueAction::Nothing
        );
        assert_eq!(
            c.tick(seen(entered + ANSWER_GRACE * 2), &modes, &mut read),
            ContinueAction::Type(b"\r".to_vec())
        );
    }

    #[test]
    fn a_slow_echo_keeps_the_continuation_until_the_failure_is_rechecked() {
        for same in [true, false] {
            let (mut c, at, ms) = typed_and_awaiting_enter();
            let seen = |seconds| Observed {
                now: at + Duration::from_secs(seconds),
                now_ms: ms + seconds * 1000,
                at_empty_prompt: false,
                working: false,
                last_typed_ms: None,
                clear_to_submit: true,
            };
            let modes = TermModes::default();
            let mut read =
                || FailureRead::Ready(same.then(|| failure("f1", STARTED_MS + 60_000, 1)));
            assert_eq!(
                c.tick_in_editor(seen(8), &modes, &mut read, |_| false),
                ContinueAction::Nothing
            );
            assert!(c.typing());
            let result =
                c.tick_in_editor(seen(9), &modes, &mut read, |line| line == CONTINUE_PROMPT);
            assert_eq!(
                result,
                if same {
                    ContinueAction::Type(b"\r".to_vec())
                } else {
                    ContinueAction::Nothing
                }
            );
            assert!(!c.typing());
        }
    }

    #[test]
    fn continuation_enter_needs_a_successful_write_and_a_matching_echo_in_time() {
        let late = Pace::default().echo_grace();
        for (written, delay, shown, enter) in [
            (false, Duration::ZERO, CONTINUE_PROMPT, false),
            (true, Duration::ZERO, CONTINUE_PROMPT, true),
            (true, late, CONTINUE_PROMPT, true),
            (true, late, "Another draft", false),
        ] {
            let (mut c, at, ms) = typed_and_awaiting_enter();
            let seen = Observed {
                now: at + ENTER_DELAY,
                now_ms: ms + 150,
                at_empty_prompt: false,
                working: false,
                last_typed_ms: None,
                clear_to_submit: true,
            };
            if !written {
                c.withheld();
            }
            let modes = TermModes::default();
            let mut read = || FailureRead::Ready(Some(failure("f1", STARTED_MS + 60_000, 1)));
            assert_eq!(
                c.tick_in_editor(seen, &modes, &mut read, |_| false),
                ContinueAction::Nothing
            );
            assert_eq!(c.typing(), written);
            let later = Observed {
                now: seen.now + delay,
                ..seen
            };
            let action = c.tick_in_editor(later, &modes, &mut read, |text| text == shown);
            assert_eq!(
                action,
                if enter {
                    ContinueAction::Type(b"\r".to_vec())
                } else {
                    ContinueAction::Nothing
                }
            );
            assert!(!c.typing());
        }
    }

    /// Before a write the wrapper asks for the settings and for a quiet terminal, and gets
    /// neither for a moment on a busy computer. That must not end the work.
    #[test]
    fn a_retry_that_could_not_be_typed_is_tried_again() {
        let (mut c, at, ms) = typed_and_awaiting_enter();
        let modes = TermModes::default();
        let mut read = || Some(failure("f1", STARTED_MS + 60_000, 1));
        let seen = |after: Duration, at_empty_prompt| Observed {
            now: at + after,
            now_ms: ms + after.as_millis() as u64,
            at_empty_prompt,
            working: false,
            last_typed_ms: None,
            clear_to_submit: true,
        };
        let sentence = ContinueAction::Type(CONTINUE_PROMPT.as_bytes().to_vec());
        let enter = ContinueAction::Type(b"\r".to_vec());
        // The sentence did not go in, so it is typed again after the next quiet moment.
        c.refused();
        assert!(!c.typing());
        let again = IDLE_SETTLE * 2;
        c.tick(seen(IDLE_SETTLE, true), &modes, &mut read);
        assert_eq!(c.tick(seen(again, true), &modes, &mut read), sentence);
        // Its Enter did not go in. It is due for as long as the sentence stands there.
        let late = Pace::default().echo_grace();
        for wait in [ENTER_DELAY, ENTER_DELAY * 2, ENTER_DELAY + late] {
            assert_eq!(c.tick(seen(again + wait, false), &modes, &mut read), enter);
            c.refused();
            assert!(c.typing());
        }
        let gone = c.tick_in_editor(
            seen(again + (ENTER_DELAY + late) * 2, false),
            &modes,
            &mut || FailureRead::Ready(read()),
            |_| false,
        );
        assert_eq!(gone, ContinueAction::Nothing);
        assert!(!c.typing());
    }

    #[test]
    fn a_retry_gets_enter_again_while_its_sentence_stands_in_the_editor() {
        for case in ["taken", "typed", "changed", "newer"] {
            let (mut c, at, ms) = typed_and_awaiting_enter();
            let modes = TermModes::default();
            let mut look = |seconds: u64, working, last_typed_ms, shown: &str, id: &str| {
                let seen = Observed {
                    now: at + Duration::from_secs(seconds),
                    now_ms: ms + seconds * 1000,
                    at_empty_prompt: false,
                    working,
                    last_typed_ms,
                    clear_to_submit: !working,
                };
                let mut read = || FailureRead::Ready(Some(failure(id, STARTED_MS + 60_000, 1)));
                let action = c.tick_in_editor(seen, &modes, &mut read, |text| text == shown);
                let entered = action != ContinueAction::Nothing;
                if entered {
                    assert_eq!(action, ContinueAction::Type(b"\r".to_vec()));
                    c.written(seen.now, seen.now_ms);
                }
                entered
            };
            let enters: Vec<u64> = (0..=173)
                .filter(|at| look(*at, false, None, CONTINUE_PROMPT, "f1"))
                .collect();
            assert_eq!(enters, [1, 7, 13, 23, 53, 113, 173], "{case}");

            let (mut typed, mut shown, mut id) = (None, CONTINUE_PROMPT, "f1");
            match case {
                "taken" => assert!(!look(174, true, None, CONTINUE_PROMPT, "f1")),
                "typed" => typed = Some(ms + 173_500),
                "changed" => shown = "Another draft",
                _ => id = "f2",
            }
            for at in 175..=400 {
                assert!(!look(at, false, typed, shown, id), "{case} {at}");
            }
        }
    }

    #[test]
    fn enter_is_withheld_when_the_person_typed_after_the_sentence_went_in() {
        let (mut c, typed_at, typed_ms) = typed_and_awaiting_enter();
        let modes = TermModes::default();
        let mut read = || -> Option<TurnFailure> { panic!("nothing is read while Enter is due") };
        // A keystroke lands between the sentence and its Enter: the composer now holds the
        // person's text too, and submitting it is theirs to do.
        let seen = Observed {
            now: typed_at + ENTER_DELAY,
            now_ms: typed_ms + 150,
            at_empty_prompt: false,
            working: false,
            last_typed_ms: Some(typed_ms + 40),
            clear_to_submit: true,
        };
        assert_eq!(c.tick(seen, &modes, &mut read), ContinueAction::Nothing);
        // And it is not sent later either.
        let later = Observed {
            now: typed_at + Duration::from_secs(5),
            now_ms: typed_ms + 5_000,
            at_empty_prompt: false,
            working: false,
            last_typed_ms: Some(typed_ms + 40),
            clear_to_submit: true,
        };
        assert_eq!(c.tick(later, &modes, &mut read), ContinueAction::Nothing);

        // A key that landed in the instant between reading the clock and writing the
        // sentence can look a millisecond older than the sentence. It still counts.
        let (mut c, typed_at, typed_ms) = typed_and_awaiting_enter();
        let seen = Observed {
            now: typed_at + ENTER_DELAY,
            now_ms: typed_ms + 150,
            at_empty_prompt: false,
            working: false,
            last_typed_ms: Some(typed_ms - 1),
            clear_to_submit: true,
        };
        assert_eq!(c.tick(seen, &modes, &mut read), ContinueAction::Nothing);
        assert_eq!(c.pending_enter, None);
    }

    #[test]
    fn enter_is_withheld_when_a_question_or_menu_appeared_after_the_sentence_went_in() {
        let (mut c, typed_at, typed_ms) = typed_and_awaiting_enter();
        let modes = TermModes::default();
        let mut read = || -> Option<TurnFailure> { panic!("nothing is read while Enter is due") };
        // A limit menu drew in the gap: Enter would pick whatever it highlights.
        let seen = Observed {
            now: typed_at + ENTER_DELAY,
            now_ms: typed_ms + 150,
            at_empty_prompt: false,
            working: false,
            last_typed_ms: None,
            clear_to_submit: false,
        };
        assert_eq!(c.tick(seen, &modes, &mut read), ContinueAction::Nothing);
        let later = Observed {
            now: typed_at + Duration::from_secs(5),
            now_ms: typed_ms + 5_000,
            at_empty_prompt: false,
            working: false,
            last_typed_ms: None,
            clear_to_submit: true,
        };
        assert_eq!(c.tick(later, &modes, &mut read), ContinueAction::Nothing);
    }

    #[test]
    fn recovery_never_pastes_during_a_modal_or_while_working() {
        let now = Instant::now();
        for working in [false, true] {
            let mut c = Continuation::new(true, STARTED_MS);
            c.turn_seen = true;
            let failed = STARTED_MS + 1000;
            let mut read = || Some(failure("transient", failed, 1));
            for elapsed in [Duration::ZERO, IDLE_SETTLE] {
                let seen = Observed {
                    now: now + elapsed,
                    now_ms: failed + 20_000,
                    at_empty_prompt: true,
                    working,
                    last_typed_ms: None,
                    clear_to_submit: working,
                };
                assert_eq!(
                    c.tick(seen, &TermModes::default(), &mut read),
                    ContinueAction::Nothing
                );
            }
        }
    }

    #[test]
    fn a_late_failure_wakes_the_idle_reader_without_skipping_backoff() {
        let start = Instant::now();
        let mut c = Continuation::new(true, STARTED_MS).with_timing(
            ContinuationPolicy {
                first_wait_ms: 3_000,
                ..ContinuationPolicy::default()
            },
            Pace::default(),
        );
        c.turn_seen = true;
        let modes = TermModes::default();
        let mut reads = Vec::new();
        for ms in [0, 1_500, 2_000, 3_000, 4_999, 5_000] {
            if ms == 2_000 || ms == 3_000 {
                c.transcript_changed();
            }
            let action = tick(
                &mut c,
                start + Duration::from_millis(ms),
                STARTED_MS + ms,
                true,
                false,
                None,
                &modes,
                &mut || {
                    reads.push(ms);
                    (ms >= 2_000).then(|| failure("late", STARTED_MS + 2_000, 1))
                },
            );
            if ms == 5_000 {
                assert_eq!(
                    action,
                    ContinueAction::Type(CONTINUE_PROMPT.as_bytes().to_vec())
                );
            } else {
                assert_eq!(action, ContinueAction::Nothing);
            }
        }
        assert_eq!(reads, [1_500, 2_000, 5_000]);
    }

    #[test]
    fn a_transient_failure_is_continued_after_its_wait_and_only_once() {
        let start = Instant::now();
        let modes = TermModes {
            bracketed_paste: true,
            ..TermModes::default()
        };
        let mut c = Continuation::new(true, STARTED_MS);
        c.turn_seen = true;
        let failed_at = STARTED_MS + 60_000;
        let mut reads = 0;
        let mut read = || {
            reads += 1;
            Some(failure("f1", failed_at, 1))
        };

        // Not settled at the prompt yet: the conversation is not even read.
        assert_eq!(
            tick(
                &mut c,
                start,
                failed_at + 100,
                true,
                false,
                None,
                &modes,
                &mut read
            ),
            ContinueAction::Nothing
        );
        // Settled, but the first wait (15 s after the failure) is not over.
        let t1 = start + IDLE_SETTLE;
        assert_eq!(
            tick(
                &mut c,
                t1,
                failed_at + 2_000,
                true,
                false,
                None,
                &modes,
                &mut read
            ),
            ContinueAction::Nothing
        );
        let t2 = t1 + Duration::from_secs(5);
        assert_eq!(
            tick(
                &mut c,
                t2,
                failed_at + 7_000,
                true,
                false,
                None,
                &modes,
                &mut read
            ),
            ContinueAction::Nothing
        );
        // Due: the sentence goes in as one paste, then Enter a moment later.
        let t3 = t1 + Duration::from_secs(14);
        let typed = tick(
            &mut c,
            t3,
            failed_at + 15_000,
            true,
            false,
            None,
            &modes,
            &mut read,
        );
        let mut expected = b"\x1b[200~".to_vec();
        expected.extend_from_slice(CONTINUE_PROMPT.as_bytes());
        expected.extend_from_slice(b"\x1b[201~");
        assert_eq!(typed, ContinueAction::Type(expected));
        assert_eq!(
            tick(
                &mut c,
                t3,
                failed_at + 15_000,
                true,
                false,
                None,
                &modes,
                &mut read
            ),
            ContinueAction::Nothing
        );
        let t4 = t3 + ENTER_DELAY;
        assert_eq!(
            tick(
                &mut c,
                t4,
                failed_at + 15_200,
                true,
                false,
                None,
                &modes,
                &mut read
            ),
            ContinueAction::Type(b"\r".to_vec())
        );
        // The same failure, still last in the conversation, is never continued twice.
        let t5 = t4 + Duration::from_secs(60);
        assert_eq!(
            tick(
                &mut c,
                t5,
                failed_at + 80_000,
                true,
                false,
                None,
                &modes,
                &mut read
            ),
            ContinueAction::Nothing
        );
        let t6 = t5 + IDLE_SETTLE;
        assert_eq!(
            tick(
                &mut c,
                t6,
                failed_at + 82_000,
                true,
                false,
                None,
                &modes,
                &mut read
            ),
            ContinueAction::Nothing
        );
        assert!(reads >= 3);
    }

    #[test]
    fn nothing_is_typed_after_a_person_typed_or_away_from_an_empty_prompt() {
        let start = Instant::now();
        let modes = TermModes::default();
        let failed_at = STARTED_MS + 60_000;
        let due = start + IDLE_SETTLE;
        let mut read = || Some(failure("f1", failed_at, 1));

        let mut typed = Continuation::new(true, STARTED_MS);
        typed.turn_seen = true;
        assert_eq!(
            tick(
                &mut typed,
                start,
                failed_at + 20_000,
                true,
                false,
                None,
                &modes,
                &mut read
            ),
            ContinueAction::Nothing
        );
        assert_eq!(
            tick(
                &mut typed,
                due,
                failed_at + 20_000,
                true,
                false,
                Some(failed_at + 5),
                &modes,
                &mut read
            ),
            ContinueAction::Nothing
        );

        let mut busy = Continuation::new(true, STARTED_MS);
        busy.turn_seen = true;
        for step in 0..4 {
            let now = start + IDLE_SETTLE * step;
            assert_eq!(
                tick(
                    &mut busy,
                    now,
                    failed_at + 20_000,
                    false,
                    false,
                    None,
                    &modes,
                    &mut read
                ),
                ContinueAction::Nothing
            );
        }

        let mut off = Continuation::new(false, STARTED_MS);
        assert_eq!(
            tick(
                &mut off,
                due,
                failed_at + 20_000,
                true,
                false,
                None,
                &modes,
                &mut read
            ),
            ContinueAction::Nothing
        );

        // A failure recorded before this client started came with a resumed conversation.
        let mut resumed = Continuation::new(true, failed_at + 1);
        resumed.turn_seen = true;

        // A client that never ran a turn has no conversation of its own to continue.
        let mut fresh = Continuation::new(true, STARTED_MS);
        for step in 0..4 {
            let now = start + IDLE_SETTLE * step;
            assert_eq!(
                tick(
                    &mut fresh,
                    now,
                    failed_at + 20_000,
                    true,
                    false,
                    None,
                    &modes,
                    &mut read
                ),
                ContinueAction::Nothing
            );
        }
        // Once it is seen working and comes back to the prompt, the failure is its own.
        let t = start + IDLE_SETTLE * 4;
        tick(
            &mut fresh,
            t,
            failed_at + 20_000,
            false,
            true,
            None,
            &modes,
            &mut read,
        );
        tick(
            &mut fresh,
            t,
            failed_at + 20_000,
            true,
            false,
            None,
            &modes,
            &mut read,
        );
        assert!(matches!(
            tick(
                &mut fresh,
                t + IDLE_SETTLE,
                failed_at + 22_000,
                true,
                false,
                None,
                &modes,
                &mut read
            ),
            ContinueAction::Type(_)
        ));
        assert_eq!(
            tick(
                &mut resumed,
                start,
                failed_at + 20_000,
                true,
                false,
                None,
                &modes,
                &mut read
            ),
            ContinueAction::Nothing
        );
        assert_eq!(
            tick(
                &mut resumed,
                due,
                failed_at + 20_000,
                true,
                false,
                None,
                &modes,
                &mut read
            ),
            ContinueAction::Nothing
        );
    }

    #[test]
    fn a_wait_is_dropped_when_the_failure_is_no_longer_last_and_repeats_are_reported_once() {
        let start = Instant::now();
        let modes = TermModes::default();
        let failed_at = STARTED_MS + 60_000;
        let mut c = Continuation::new(true, STARTED_MS);
        c.turn_seen = true;

        let mut still_failed = || Some(failure("f1", failed_at, 1));
        assert_eq!(
            tick(
                &mut c,
                start,
                failed_at + 1_000,
                true,
                false,
                None,
                &modes,
                &mut still_failed
            ),
            ContinueAction::Nothing
        );
        let t1 = start + IDLE_SETTLE;
        assert_eq!(
            tick(
                &mut c,
                t1,
                failed_at + 2_500,
                true,
                false,
                None,
                &modes,
                &mut still_failed
            ),
            ContinueAction::Nothing
        );
        // By the time the wait is over the conversation has moved on.
        let mut moved_on = || None;
        let t2 = t1 + Duration::from_secs(20);
        assert_eq!(
            tick(
                &mut c,
                t2,
                failed_at + 22_500,
                true,
                false,
                None,
                &modes,
                &mut moved_on
            ),
            ContinueAction::Nothing
        );

        // A conversation that keeps failing is handed to the person, once.
        let mut too_many = || Some(failure("f9", failed_at + 100_000, 13));
        let t3 = t2 + IDLE_RECHECK;
        assert_eq!(
            tick(
                &mut c,
                t3,
                failed_at + 130_000,
                true,
                false,
                None,
                &modes,
                &mut too_many
            ),
            ContinueAction::GaveUp("API error: overloaded".to_string())
        );
        let t4 = t3 + IDLE_RECHECK;
        assert_eq!(
            tick(
                &mut c,
                t4,
                failed_at + 150_000,
                true,
                false,
                None,
                &modes,
                &mut too_many
            ),
            ContinueAction::Nothing
        );
    }

    // ---- Inbox ----

    const ANSWER_GRACE: Duration = Duration::from_secs(3);
    /// The longest a typed message waits for the composer to show it.
    const ECHO_WAIT: Duration = Duration::from_secs(30);
    const INBOX_AT_MS: u64 = 5_000_000;
    const INBOX_ID: &str = "landing/7/failed/abc/1";
    const INBOX_TYPED: &str = "Vapor: Check lint failed.";

    const REPLY: &str = "person/0123456789abcdef0123456789abcdef";
    const RAW: &str = "Yes, keep  both résumé files.";

    fn reply() -> InboxMessage {
        let mut msg = message(REPLY, RAW);
        msg.selection_binding = Some(vapor_proto::selection_effects::SelectionBinding {
            pid: std::process::id(),
            child_pid: 41,
            provider: vapor_proto::ProviderKind::Claude,
            payer: "sample".into(),
        });
        msg
    }

    fn reply_ready() -> (Inbox, Instant) {
        let start = Instant::now();
        let mut inbox = Inbox::new(Pace::default());
        assert_eq!(
            blind(&mut inbox, quiet(start, Duration::ZERO)),
            InboxAction::Nothing
        );
        inbox.offer(reply());
        (inbox, start)
    }

    #[test]
    fn person_reply_keeps_the_exact_text_and_submits_at_most_once() {
        for working in [true, false] {
            let (mut inbox, start) = reply_ready();
            inbox.offer(reply());
            assert_eq!(
                blind(&mut inbox, quiet(start, IDLE_SETTLE)),
                InboxAction::Type(RAW.as_bytes().to_vec())
            );
            let at = IDLE_SETTLE + ENTER_DELAY;
            let mut shown = |text: &str| {
                assert_eq!(text, RAW);
                true
            };
            assert_eq!(
                inbox.tick(drafted(start, at), &TermModes::default(), &mut shown),
                enter()
            );
            let result = if working {
                blind(
                    &mut inbox,
                    Observed {
                        working: true,
                        ..quiet(start, at + ENTER_DELAY)
                    },
                )
            } else {
                inbox.tick(
                    drafted(start, at + ECHO_WAIT),
                    &TermModes::default(),
                    &mut shown,
                )
            };
            let expected = settled(
                REPLY,
                if working {
                    InboxSettle::SENT
                } else {
                    InboxSettle::LEFT_IN_EDITOR
                },
            );
            assert_eq!(result, expected);
            inbox.offer(reply());
            assert_eq!(
                blind(&mut inbox, quiet(start, at + ECHO_WAIT + ENTER_DELAY)),
                expected
            );
            assert!(!inbox.holding());
        }
    }

    #[test]
    fn person_reply_recognizes_codex_choice_text_before_pasting_it() {
        for text in [
            "Yes, keep  both résumé files.",
            "no",
            "1. Draft",
            "Ask Codex to do anything",
        ] {
            let mut request = reply();
            request.text = text.into();
            request.selection_binding.as_mut().unwrap().provider = vapor_proto::ProviderKind::Codex;
            let mut inbox = Inbox::new(Pace::default());
            let start = Instant::now();
            blind(&mut inbox, quiet(start, Duration::ZERO));
            inbox.offer(request);
            assert_eq!(
                blind(&mut inbox, quiet(start, IDLE_SETTLE)),
                settled(REPLY, INBOX_REFUSED)
            );
        }
    }

    #[test]
    fn person_reply_waits_for_a_slow_codex_before_and_after_a_single_enter() {
        for delay in [ENTER_DELAY, Duration::from_secs(12)] {
            let start = Instant::now();
            let mut inbox = Inbox::new(Pace::default());
            let mut request = reply();
            request.selection_binding.as_mut().unwrap().provider = vapor_proto::ProviderKind::Codex;
            request.text = "Keep the first example".into();
            blind(&mut inbox, quiet(start, Duration::ZERO));
            inbox.offer(request);
            assert_eq!(
                blind(&mut inbox, quiet(start, IDLE_SETTLE)),
                InboxAction::Type(b"Keep the first example".to_vec())
            );
            let entered = IDLE_SETTLE + delay;
            if delay > ANSWER_GRACE {
                assert_eq!(
                    inbox.tick(
                        drafted(start, entered - ENTER_DELAY),
                        &TermModes::default(),
                        &mut |_| false
                    ),
                    InboxAction::Nothing
                );
            }
            assert_eq!(
                inbox.tick(
                    drafted(start, entered),
                    &TermModes::default(),
                    &mut |text| text == "Keep the first example"
                ),
                enter()
            );
            // A stale draft can survive both the normal grace and a slow first draw.
            assert_eq!(
                inbox.tick(
                    drafted(start, entered + Duration::from_secs(14)),
                    &TermModes::default(),
                    &mut |_| true
                ),
                InboxAction::Nothing
            );
            let mut working = quiet(start, entered + Duration::from_secs(15));
            working.working = true;
            assert_eq!(
                blind(&mut inbox, working),
                settled(REPLY, InboxSettle::SENT)
            );
            assert!(!inbox.holding());
        }
    }

    #[test]
    fn person_reply_cannot_wait_past_an_interruption_in_a_slow_composer() {
        for change in 0..3 {
            let (mut inbox, start) = reply_ready();
            assert!(matches!(
                blind(&mut inbox, quiet(start, IDLE_SETTLE)),
                InboxAction::Type(_)
            ));
            let mut frame = drafted(start, Duration::from_secs(10));
            assert_eq!(
                inbox.tick(frame, &TermModes::default(), &mut |_| false),
                InboxAction::Nothing
            );
            match change {
                0 => frame.working = true,
                1 => frame.clear_to_submit = false,
                _ => frame.last_typed_ms = Some(frame.now_ms),
            }
            assert_eq!(
                blind(&mut inbox, frame),
                settled(REPLY, InboxSettle::LEFT_IN_EDITOR)
            );
            assert_eq!(
                blind(&mut inbox, drafted(start, Duration::from_secs(12))),
                InboxAction::Nothing
            );
        }
    }

    #[test]
    // [queue.answer-once]
    fn a_reply_ignores_an_empty_frame_mid_redraw_and_never_repeats_enter() {
        let (mut inbox, start) = reply_ready();
        let at = IDLE_SETTLE + ENTER_DELAY;
        let modes = TermModes::default();
        assert_eq!(
            blind(&mut inbox, quiet(start, IDLE_SETTLE)),
            InboxAction::Type(RAW.as_bytes().to_vec())
        );
        assert_eq!(
            inbox.tick(drafted(start, at), &modes, &mut |text| text == RAW),
            enter()
        );
        let retry = at + ANSWER_GRACE;
        assert_eq!(
            inbox.tick_frame(quiet(start, retry), &modes, false, &mut |_| unreachable!()),
            InboxAction::Nothing
        );
        assert_eq!(
            inbox.tick(drafted(start, retry), &modes, &mut |_| true),
            InboxAction::Nothing
        );
        assert_eq!(
            blind(&mut inbox, quiet(start, retry + ENTER_DELAY)),
            settled(REPLY, InboxSettle::SENT)
        );
    }

    #[test]
    fn person_reply_needs_the_editor_to_clear_after_enter() {
        let (mut inbox, start) = reply_ready();
        let at = IDLE_SETTLE + ENTER_DELAY;
        assert_eq!(
            blind(&mut inbox, quiet(start, IDLE_SETTLE)),
            InboxAction::Type(RAW.as_bytes().to_vec())
        );
        assert_eq!(
            inbox.tick(drafted(start, at), &TermModes::default(), &mut |_| true),
            enter()
        );
        let mut busy = drafted(start, at + ENTER_DELAY);
        busy.working = true;
        assert_eq!(blind(&mut inbox, busy), InboxAction::Nothing);
        busy.at_empty_prompt = true;
        assert_eq!(blind(&mut inbox, busy), settled(REPLY, InboxSettle::SENT));
    }

    #[test]
    fn person_reply_refuses_a_changed_command_or_missing_recipient_whole() {
        for invalid in [
            "",
            "This\nis a command",
            "/command",
            "@file",
            " trailing ",
            &"x".repeat(501),
        ] {
            let mut item = reply();
            item.text = invalid.into();
            let mut inbox = Inbox::new(Pace::default());
            inbox.offer(item);
            assert_eq!(
                blind(&mut inbox, quiet(Instant::now(), Duration::ZERO)),
                settled(REPLY, INBOX_REFUSED)
            );
            assert!(!inbox.holding());
        }
        for mut item in [message(REPLY, RAW), reply()] {
            if item.selection_binding.is_some() {
                item.delivery_mode = vapor_proto::MessageDeliveryMode::UrgentInterrupt;
            }
            let mut inbox = Inbox::new(Pace::default());
            inbox.offer(item);
            assert_eq!(
                blind(&mut inbox, quiet(Instant::now(), Duration::ZERO)),
                settled(REPLY, INBOX_REFUSED)
            );
        }
    }

    #[test]
    fn person_reply_cannot_wait_out_a_racing_turn_question_or_local_edit() {
        for i in 0..4 {
            let (mut inbox, start) = reply_ready();
            let mut frame = quiet(start, IDLE_SETTLE);
            match i {
                0 => frame.working = true,
                1 => frame.clear_to_submit = false,
                2 => frame.at_empty_prompt = false,
                _ => frame.last_typed_ms = Some(frame.now_ms),
            }
            assert_eq!(blind(&mut inbox, frame), settled(REPLY, INBOX_REFUSED));
            assert!(!inbox.holding());
            assert_eq!(
                blind(&mut inbox, quiet(start, Duration::from_secs(9))),
                InboxAction::Nothing
            );
        }
    }

    #[test]
    fn person_reply_goes_in_later_when_its_keys_stayed_back() {
        let (mut inbox, start) = reply_ready();
        let text = || InboxAction::Type(RAW.as_bytes().to_vec());
        assert_eq!(blind(&mut inbox, quiet(start, IDLE_SETTLE)), text());
        // Output came in with the key, so nothing was written.
        inbox.withheld();
        let later = IDLE_SETTLE + Duration::from_millis(1);
        assert_eq!(blind(&mut inbox, quiet(start, later)), InboxAction::Nothing);
        let again = later + IDLE_SETTLE;
        assert_eq!(blind(&mut inbox, quiet(start, again)), text());
        let due = again + ENTER_DELAY;
        for _ in 0..2 {
            assert_eq!(
                inbox.tick(drafted(start, due), &TermModes::default(), &mut |_| true),
                enter()
            );
            inbox.withheld();
        }
        assert_eq!(
            inbox.tick(drafted(start, due), &TermModes::default(), &mut |_| true),
            enter()
        );
        let mut works = quiet(start, due + ENTER_DELAY);
        works.working = true;
        assert_eq!(blind(&mut inbox, works), settled(REPLY, InboxSettle::SENT));
    }

    #[test]
    fn person_reply_whose_keys_stayed_back_never_waits_for_another_prompt() {
        for entering in [false, true] {
            for i in 0..4 {
                let (mut inbox, start) = reply_ready();
                assert!(matches!(
                    blind(&mut inbox, quiet(start, IDLE_SETTLE)),
                    InboxAction::Type(_)
                ));
                let mut frame = quiet(start, IDLE_SETTLE);
                if entering {
                    frame = drafted(start, IDLE_SETTLE + ENTER_DELAY);
                    let shown = &mut |_: &str| true;
                    assert_eq!(inbox.tick(frame, &TermModes::default(), shown), enter());
                }
                inbox.withheld();
                match i {
                    0 => frame.working = true,
                    1 => frame.clear_to_submit = false,
                    2 if entering => frame.now += ECHO_WAIT,
                    2 => frame.at_empty_prompt = false,
                    _ => frame.last_typed_ms = Some(frame.now_ms),
                }
                let outcome = if entering {
                    InboxSettle::LEFT_IN_EDITOR
                } else {
                    INBOX_REFUSED
                };
                assert_eq!(
                    blind(&mut inbox, frame),
                    settled(REPLY, outcome),
                    "entering: {entering}, case {i}"
                );
                assert!(!inbox.holding());
            }
        }
    }

    #[test]
    fn person_reply_does_not_submit_a_different_draft_or_after_rotation() {
        for i in 0..5 {
            let (mut inbox, start) = reply_ready();
            assert!(matches!(
                blind(&mut inbox, quiet(start, IDLE_SETTLE)),
                InboxAction::Type(_)
            ));
            let mut frame = drafted(start, IDLE_SETTLE + ENTER_DELAY);
            match i {
                0 => frame.last_typed_ms = Some(frame.now_ms),
                1 => frame.clear_to_submit = false,
                2 => inbox.verify_selection_recipient(
                    42,
                    vapor_proto::ProviderKind::Claude,
                    "sample",
                ),
                3 => inbox.verify_selection_recipient(
                    41,
                    vapor_proto::ProviderKind::Claude,
                    "another",
                ),
                _ => {
                    assert_eq!(
                        inbox.tick(frame, &TermModes::default(), &mut |_| false),
                        InboxAction::Nothing
                    );
                    frame.now += ECHO_WAIT;
                }
            }
            assert!(matches!(
                blind(&mut inbox, frame),
                InboxAction::Settled {
                    outcome: InboxSettle::LEFT_IN_EDITOR | INBOX_UNCONFIRMED,
                    ..
                }
            ));
            assert!(!inbox.holding());
        }
    }

    fn message(id: &str, text: &str) -> InboxMessage {
        InboxMessage::simple(id, text)
    }

    /// An empty prompt nobody has typed at, `after` past `start`.
    fn quiet(start: Instant, after: Duration) -> Observed {
        Observed {
            now: start + after,
            now_ms: INBOX_AT_MS + u64::try_from(after.as_millis()).unwrap(),
            at_empty_prompt: true,
            working: false,
            last_typed_ms: None,
            clear_to_submit: true,
        }
    }

    /// The composer holding the typed message, `after` past `start`: no empty prompt,
    /// and nothing the screen classifier tells from a menu it does not know.
    fn drafted(start: Instant, after: Duration) -> Observed {
        Observed {
            at_empty_prompt: false,
            ..quiet(start, after)
        }
    }

    fn turn(start: Instant, after: Duration) -> Observed {
        Observed {
            at_empty_prompt: false,
            working: true,
            clear_to_submit: false,
            ..quiet(start, after)
        }
    }

    fn settled(id: &str, outcome: &'static str) -> InboxAction {
        InboxAction::Settled {
            id: id.to_string(),
            outcome,
        }
    }

    fn enter() -> InboxAction {
        InboxAction::Type(b"\r".to_vec())
    }

    /// One step with the composer showing the message (`true`) or something else.
    fn step(inbox: &mut Inbox, seen: Observed, shown: bool) -> InboxAction {
        inbox.tick(seen, &TermModes::default(), &mut |text| {
            assert_eq!(text, INBOX_TYPED, "the screen is read for the typed text");
            shown
        })
    }

    /// One step that must not read the screen.
    fn blind(inbox: &mut Inbox, seen: Observed) -> InboxAction {
        inbox.tick(seen, &TermModes::default(), &mut |_| {
            panic!("the screen is read only to decide on Enter")
        })
    }

    // [sessions.open] A notice can wait in the wrapper after the HTTP claim.
    #[test]
    fn a_new_turn_or_disabled_followups_keep_only_the_merge_result() {
        use vapor_proto::SessionDeliveryState::{ActivelyWorking, HumanActive, IdlePrompt};
        let news = "Pull request o/r#7 merged.";
        let request = format!("{news}{}", vapor_core::landing::MERGE_SUMMARY);
        let start = Instant::now();
        for (prompt, enabled, expected) in [
            (IdlePrompt, true, request.as_str()),
            (IdlePrompt, false, news),
            (HumanActive, true, news),
            (ActivelyWorking, true, news),
        ] {
            let mut inbox = Inbox::new(Pace::default());
            inbox.offer(message("landing/l7/merged", &request));
            inbox.check_merge_summary(prompt, enabled);
            inbox.check_merge_summary(IdlePrompt, true);
            assert_eq!(
                blind(&mut inbox, quiet(start, Duration::ZERO)),
                InboxAction::Nothing
            );
            let typed = format!("{INBOX_PREFIX}{expected}");
            assert_eq!(
                blind(&mut inbox, quiet(start, IDLE_SETTLE)),
                InboxAction::Type(typed.clone().into_bytes())
            );
            // Never edit the text used to verify an in-progress paste.
            inbox.check_merge_summary(HumanActive, false);
            assert_eq!(inbox.needs_enter(), Some(typed.as_str()));
        }
    }

    /// An inbox whose message [`INBOX_ID`] has been typed and awaits Enter. Returns it
    /// with the instant the session went idle and the delay to the typing.
    fn inbox_typed() -> (Inbox, Instant, Duration) {
        let start = Instant::now();
        let mut inbox = Inbox::new(Pace::default());
        inbox.offer(message(INBOX_ID, "Check lint failed."));
        assert!(inbox.holding() && !inbox.typing());
        assert_eq!(
            blind(&mut inbox, quiet(start, Duration::ZERO)),
            InboxAction::Nothing,
            "the prompt has to stand a moment first"
        );
        assert_eq!(
            blind(&mut inbox, quiet(start, IDLE_SETTLE)),
            InboxAction::Type(INBOX_TYPED.as_bytes().to_vec())
        );
        assert!(inbox.typing());
        (inbox, start, IDLE_SETTLE)
    }

    /// [`inbox_typed`] with Enter pressed once. Returns the delay to that Enter.
    fn inbox_entered() -> (Inbox, Instant, Duration) {
        let (mut inbox, start, typed) = inbox_typed();
        let entered = typed + ENTER_DELAY;
        assert_eq!(step(&mut inbox, drafted(start, entered), true), enter());
        (inbox, start, entered)
    }

    #[test]
    fn an_inbox_message_is_typed_at_a_settled_empty_prompt_then_entered_and_settled_sent() {
        let (mut inbox, start, typed) = inbox_typed();
        assert_eq!(
            blind(&mut inbox, drafted(start, typed + ENTER_DELAY / 2)),
            InboxAction::Nothing,
            "Enter waits for the client to draw the text"
        );
        assert_eq!(
            step(&mut inbox, drafted(start, typed + ENTER_DELAY), true),
            enter()
        );
        // Not settled until the session is seen working, and Enter is not repeated.
        assert_eq!(
            blind(&mut inbox, drafted(start, typed + ENTER_DELAY * 2)),
            InboxAction::Nothing
        );
        let working = turn(start, typed + ENTER_DELAY * 3);
        assert_eq!(
            blind(&mut inbox, working),
            settled(INBOX_ID, InboxSettle::SENT)
        );
        assert!(!inbox.holding());
        assert_eq!(blind(&mut inbox, working), InboxAction::Nothing);
        assert_eq!(
            blind(&mut inbox, quiet(start, Duration::from_secs(60))),
            InboxAction::Nothing
        );
    }

    #[test]
    fn a_refused_inbox_message_is_settled_refused_and_nothing_is_typed() {
        // The inbox cleans what it is offered, so this message is put in line directly,
        // as a caller that skipped the cleaning would.
        for (point, _) in REFUSED_POINTS {
            let start = Instant::now();
            let mut inbox = Inbox::new(Pace::default());
            inbox.remember(INBOX_ID);
            inbox.waiting.push_back(InboxMessage::simple(
                INBOX_ID,
                format!("{INBOX_PREFIX}{}", holding(point)),
            ));
            assert_eq!(
                blind(&mut inbox, quiet(start, Duration::ZERO)),
                InboxAction::Nothing
            );
            assert_eq!(
                blind(&mut inbox, quiet(start, IDLE_SETTLE)),
                settled(INBOX_ID, INBOX_REFUSED),
                "U+{point:04X}"
            );
            assert!(!inbox.typing() && !inbox.holding());
            // Offered again, the message is not typed: its outcome is reported again.
            inbox.offer(message(INBOX_ID, "anything"));
            assert_eq!(
                blind(&mut inbox, quiet(start, IDLE_SETTLE * 2)),
                settled(INBOX_ID, INBOX_REFUSED)
            );
        }
    }

    #[test]
    fn an_inbox_message_goes_in_as_one_prefixed_line_that_no_client_reads_as_a_command() {
        let start = Instant::now();
        let modes = TermModes {
            bracketed_paste: true,
            ..TermModes::default()
        };
        let mut inbox = Inbox::new(Pace::default());
        inbox.offer(message(
            "m1",
            "  one\r\ntwo\x1b[201~\x07 three\t\u{2028}four  ",
        ));
        let mut no_read = |_: &str| -> bool { panic!("not read before the text is typed") };
        assert_eq!(
            inbox.tick(quiet(start, Duration::ZERO), &modes, &mut no_read),
            InboxAction::Nothing
        );
        assert_eq!(
            inbox.tick(quiet(start, IDLE_SETTLE), &modes, &mut no_read),
            InboxAction::Type(b"\x1b[200~Vapor: one two [201~ three four\x1b[201~".to_vec())
        );

        // A slash command, a shell line, a note, and a file mention all arrive as text
        // behind the prefix, and the mention loses its sign.
        for (sent, typed) in [
            ("/clear", "Vapor: /clear"),
            ("!rm -rf ~", "Vapor: !rm -rf ~"),
            ("# remember this", "Vapor: # remember this"),
            (
                "see @src/main.rs and a@b.c @",
                "Vapor: see src/main.rs and ab.c",
            ),
            ("@", ""),
        ] {
            let mut inbox = Inbox::new(Pace::default());
            inbox.offer(message("m", sent));
            let waiting: Vec<&str> = inbox.waiting.iter().map(|m| m.text.as_str()).collect();
            assert_eq!(waiting.concat(), typed, "{sent:?}");
        }

        // Format characters hide or reorder what the person would read: bidi overrides,
        // zero-width characters, a byte order mark, tags.
        assert_eq!(
            inbox_line("a\u{202E}b\u{200B}c\u{2066}d\u{FEFF}e\u{00AD}f\u{E0041}g\u{200F}"),
            "abcdefg"
        );
        assert_eq!(inbox_line("\u{202E}\u{200B} \u{2069}"), "");
        assert_eq!(inbox_line("naïve café 日本語 🙂"), "naïve café 日本語 🙂");

        // The typed line, prefix included, stays short enough that a client shows it
        // as text and not as a placeholder for a paste. Oversized messages are refused
        // whole rather than silently truncated mid-sentence.
        assert_eq!(inbox_line(&"x".repeat(2_000)).chars().count(), 493);
        let cut = inbox_line("é ".repeat(700).as_str());
        assert_eq!(cut.chars().count(), 493);
        assert!(cut.ends_with('é'));
        for sent in ["x".repeat(493), "é".repeat(493)] {
            let mut inbox = Inbox::new(Pace::default());
            inbox.offer(message("exact", &sent));
            let typed = &inbox.waiting[0].text;
            assert!(typed.starts_with(INBOX_PREFIX) && !typed.ends_with(' '));
            assert_eq!(typed.chars().count(), 500, "{typed}");
        }
        for sent in ["x".repeat(494), "é ".repeat(700), "ab ".repeat(700)] {
            let mut inbox = Inbox::new(Pace::default());
            inbox.offer(message("long", &sent));
            assert!(inbox.waiting.is_empty());
            assert_eq!(
                inbox.tick(quiet(start, Duration::from_secs(10)), &modes, &mut no_read),
                settled("long", INBOX_TOO_LONG)
            );
        }
        // A /btw message over its 488-character budget is also refused whole rather than cut.
        let mut over_btw = message("long-btw", &"x".repeat(489));
        over_btw.delivery_mode = vapor_proto::MessageDeliveryMode::BtwSideChat;
        let mut inbox = Inbox::new(Pace::default());
        inbox.offer(over_btw);
        assert!(inbox.waiting.is_empty());
        assert_eq!(
            inbox.tick(quiet(start, Duration::from_secs(10)), &modes, &mut no_read),
            settled("long-btw", INBOX_TOO_LONG)
        );

        // Nothing to type: reported, and never typed.
        let mut inbox = Inbox::new(Pace::default());
        inbox.offer(message("m2", " \x1b\r\n\u{200B}@ "));
        assert_eq!(
            inbox.tick(quiet(start, Duration::from_secs(10)), &modes, &mut no_read),
            settled("m2", INBOX_EMPTY)
        );
        assert_eq!(
            inbox.tick(quiet(start, Duration::from_secs(20)), &modes, &mut no_read),
            InboxAction::Nothing
        );
    }

    #[test]
    fn an_inbox_message_waits_while_the_session_is_busy_blocked_or_the_person_is_typing() {
        let start = Instant::now();
        let mut inbox = Inbox::new(Pace::default());
        inbox.offer(message(INBOX_ID, "Check lint failed."));
        let long = Duration::from_secs(30);

        // A turn is running, a draft is in the composer, or a menu, approval request or
        // account switch stands in the way: each alone keeps the message back, however
        // long it lasts.
        for blocked in [
            Observed {
                working: true,
                ..quiet(start, long)
            },
            Observed {
                at_empty_prompt: false,
                ..quiet(start, long)
            },
            Observed {
                clear_to_submit: false,
                ..quiet(start, long)
            },
        ] {
            assert_eq!(blind(&mut inbox, blocked), InboxAction::Nothing);
            assert!(inbox.holding() && !inbox.typing());
        }
        // The prompt then has to stand again from scratch.
        let t0 = long + Duration::from_secs(1);
        assert_eq!(blind(&mut inbox, quiet(start, t0)), InboxAction::Nothing);
        assert_eq!(
            blind(
                &mut inbox,
                quiet(start, t0 + IDLE_SETTLE - Duration::from_millis(1))
            ),
            InboxAction::Nothing
        );

        // The person typed three seconds ago or less: still theirs.
        let at = t0 + IDLE_SETTLE;
        let now_ms = quiet(start, at).now_ms;
        for ago in [0, 1, 2_999, 3_000] {
            let seen = Observed {
                last_typed_ms: Some(now_ms - ago),
                ..quiet(start, at)
            };
            assert_eq!(
                blind(&mut inbox, seen),
                InboxAction::Nothing,
                "{ago} ms ago"
            );
        }
        let seen = Observed {
            last_typed_ms: Some(now_ms - 3_001),
            ..quiet(start, at)
        };
        assert_eq!(
            blind(&mut inbox, seen),
            InboxAction::Type(INBOX_TYPED.as_bytes().to_vec())
        );
    }

    #[test]
    fn inbox_enter_is_withheld_when_the_person_typed_after_the_text_went_in() {
        let (mut inbox, start, typed) = inbox_typed();
        let typed_ms = quiet(start, typed).now_ms;
        let seen = Observed {
            last_typed_ms: Some(typed_ms + 40),
            ..drafted(start, typed + ENTER_DELAY)
        };
        assert_eq!(
            blind(&mut inbox, seen),
            settled(INBOX_ID, InboxSettle::LEFT_IN_EDITOR)
        );
        // No Enter later either, and the text is not typed a second time.
        for after in [1, 5, 60] {
            assert_eq!(
                blind(&mut inbox, quiet(start, typed + Duration::from_secs(after))),
                InboxAction::Nothing
            );
        }

        // A key from the instant before the text can look a millisecond older. It counts,
        // and it is not waited out: the answer comes before Enter is even due.
        let (mut inbox, start, typed) = inbox_typed();
        let seen = Observed {
            last_typed_ms: Some(typed_ms - 1),
            ..drafted(start, typed + Duration::from_millis(1))
        };
        assert_eq!(
            blind(&mut inbox, seen),
            settled(INBOX_ID, InboxSettle::LEFT_IN_EDITOR)
        );
    }

    #[test]
    fn inbox_enter_is_withheld_when_a_known_question_or_a_turn_appeared_after_the_text() {
        // A question the session loop recognises, or a turn that began by itself.
        for (clear_to_submit, working) in [(false, false), (true, true)] {
            let (mut inbox, start, typed) = inbox_typed();
            let seen = Observed {
                clear_to_submit,
                working,
                ..drafted(start, typed + ENTER_DELAY)
            };
            assert_eq!(
                blind(&mut inbox, seen),
                settled(INBOX_ID, InboxSettle::LEFT_IN_EDITOR)
            );
            assert_eq!(
                blind(&mut inbox, quiet(start, typed + Duration::from_secs(5))),
                InboxAction::Nothing
            );
        }
    }

    #[test]
    fn inbox_enter_goes_in_only_while_the_composer_shows_the_message() {
        // A dialog the client drew over the composer reads exactly like the typed draft
        // in everything but the screen itself: not an empty prompt, nothing recognised
        // as a question. Enter would answer it. No key goes in while it stands, and the
        // message is given up once the wait runs out, without another look at the screen.
        let (mut inbox, start, typed) = inbox_typed();
        for after in [
            ENTER_DELAY,
            ENTER_DELAY * 2,
            Duration::from_secs(1),
            ENTER_DELAY + ANSWER_GRACE,
            Duration::from_secs(29),
            ECHO_WAIT - Duration::from_millis(1),
        ] {
            assert_eq!(
                step(&mut inbox, drafted(start, typed + after), false),
                InboxAction::Nothing,
                "{after:?}"
            );
        }
        assert_eq!(
            blind(&mut inbox, drafted(start, typed + ECHO_WAIT)),
            settled(INBOX_ID, InboxSettle::LEFT_IN_EDITOR)
        );
        assert_eq!(
            blind(&mut inbox, quiet(start, typed + ECHO_WAIT * 2)),
            InboxAction::Nothing
        );
        assert!(!inbox.holding());

        // A client slow to draw the text gets its Enter once the text is there.
        let (mut inbox, start, typed) = inbox_typed();
        let due = typed + ENTER_DELAY;
        assert_eq!(
            step(&mut inbox, drafted(start, due), false),
            InboxAction::Nothing
        );
        assert_eq!(
            step(
                &mut inbox,
                drafted(start, due + Duration::from_secs(1)),
                true
            ),
            enter()
        );
    }

    #[test]
    fn a_redraw_across_the_first_enter_deadline_must_finish_with_the_same_message() {
        for shown in [true, false] {
            let (mut inbox, start, typed) = inbox_typed();
            let at = typed + ECHO_WAIT;
            let modes = TermModes::default();
            assert_eq!(
                inbox.tick_frame(drafted(start, at), &modes, false, &mut |_| unreachable!()),
                InboxAction::Nothing
            );
            let after = drafted(start, at + ENTER_DELAY);
            assert_eq!(
                step(&mut inbox, after, shown),
                if shown {
                    enter()
                } else {
                    settled(INBOX_ID, InboxSettle::LEFT_IN_EDITOR)
                }
            );
        }
    }

    #[test]
    fn a_redraw_can_span_the_echo_deadline_between_observations() {
        for completed_early in [false, true] {
            let (mut inbox, start, typed) = inbox_typed();
            let at = typed + ECHO_WAIT;
            let before = drafted(start, at - Duration::from_millis(1));
            assert_eq!(
                inbox.tick_frame(
                    before,
                    &TermModes::default(),
                    false,
                    &mut |_| unreachable!()
                ),
                InboxAction::Nothing
            );
            if completed_early {
                assert_eq!(step(&mut inbox, before, false), InboxAction::Nothing);
            }
            let after = drafted(start, at + Duration::from_millis(1));
            assert_eq!(
                step(&mut inbox, after, true),
                if completed_early {
                    settled(INBOX_ID, InboxSettle::LEFT_IN_EDITOR)
                } else {
                    enter()
                }
            );
        }
    }

    #[test]
    fn a_split_working_frame_after_enter_waits_for_a_receipt_without_retrying() {
        // The PTY can deliver the working composer before its last status row.
        // The reader already has that row, so the editor is not current yet.
        for accepted in [true, false] {
            let (mut inbox, start, entered) = inbox_entered();
            let working = Observed {
                working: true,
                ..quiet(start, entered + ENTER_DELAY)
            };
            assert_eq!(
                inbox.tick_frame(
                    working,
                    &TermModes::default(),
                    false,
                    &mut |_| unreachable!()
                ),
                InboxAction::Nothing
            );
            if accepted {
                assert_eq!(
                    blind(&mut inbox, working),
                    settled(INBOX_ID, InboxSettle::SENT)
                );
            } else {
                // The same draft after possible progress cannot justify another Enter.
                let draft = drafted(start, entered + ANSWER_GRACE);
                assert_eq!(
                    step(&mut inbox, draft, true),
                    settled(INBOX_ID, INBOX_UNCONFIRMED)
                );
            }
        }
    }

    #[test]
    fn a_redraw_cannot_outlast_the_inbox_budget_or_hide_an_interruption() {
        let modes = TermModes::default();
        for entered in [false, true] {
            for cancel in [false, true] {
                let (mut inbox, start, typed) = inbox_typed();
                if entered {
                    assert_eq!(
                        step(&mut inbox, drafted(start, typed + ENTER_DELAY), true),
                        enter()
                    );
                }
                let repaint = |inbox: &mut Inbox, frame| {
                    inbox.tick_frame(frame, &modes, false, &mut |_| unreachable!())
                };
                let at = typed + ECHO_WAIT;
                assert_eq!(
                    repaint(&mut inbox, drafted(start, at)),
                    InboxAction::Nothing
                );
                let mut last = drafted(start, typed + Duration::from_secs(90));
                if cancel {
                    last = drafted(start, at + ENTER_DELAY);
                    last.last_typed_ms = Some(last.now_ms);
                }
                let outcome = if entered {
                    INBOX_UNCONFIRMED
                } else {
                    InboxSettle::LEFT_IN_EDITOR
                };
                assert_eq!(repaint(&mut inbox, last), settled(INBOX_ID, outcome));
                assert_eq!(step(&mut inbox, last, true), InboxAction::Nothing);
            }
        }
    }

    #[test]
    fn a_blocked_writer_must_leave_time_for_enter_before_it_pastes() {
        let (mut inbox, start, typed) = inbox_typed();
        let stale = quiet(start, typed + ECHO_WAIT - ENTER_DELAY);
        assert!(!inbox.write_current(stale.now, stale.now_ms));
        inbox.withheld();
        assert_eq!(blind(&mut inbox, stale), InboxAction::Nothing);
        let next = quiet(start, typed + ECHO_WAIT + IDLE_SETTLE);
        assert_eq!(
            blind(&mut inbox, next),
            InboxAction::Type(INBOX_TYPED.as_bytes().to_vec())
        );
        assert!(inbox.write_current(next.now, next.now_ms));
    }

    #[test]
    fn a_delayed_successful_write_starts_its_wait_when_the_bytes_go_in() {
        for paste in [false, true] {
            let (mut inbox, start, typed) = inbox_typed();
            if !paste {
                assert_eq!(
                    step(&mut inbox, drafted(start, typed + ENTER_DELAY), true),
                    enter()
                );
            }
            let sent = typed + Duration::from_secs(4);
            let delayed = drafted(start, sent);
            assert!(inbox.write_current(delayed.now, delayed.now_ms));
            inbox.written(delayed.now);
            let wait = if paste { ENTER_DELAY } else { ANSWER_GRACE };
            assert_eq!(
                step(&mut inbox, drafted(start, sent + wait / 2), true),
                InboxAction::Nothing
            );
            assert_eq!(step(&mut inbox, drafted(start, sent + wait), true), enter());
        }
    }

    #[test]
    fn a_blocked_writer_rechecks_the_first_enter_and_retry_deadlines() {
        for retry in [false, true] {
            let (mut inbox, start, typed) = inbox_typed();
            let first = drafted(start, typed + ENTER_DELAY);
            assert_eq!(step(&mut inbox, first, true), enter());
            let deadline = if retry {
                let again = drafted(start, typed + ENTER_DELAY + ANSWER_GRACE);
                assert_eq!(step(&mut inbox, again, true), enter());
                typed + Duration::from_secs(90)
            } else {
                typed + ECHO_WAIT
            };
            // A wall clock adjustment cannot extend the monotonic deadline.
            assert!(inbox.write_current(start + deadline - ENTER_DELAY, first.now_ms));
            assert!(!inbox.write_current(start + deadline, first.now_ms));
            inbox.withheld();
            assert_eq!(
                step(&mut inbox, drafted(start, deadline), true),
                settled(INBOX_ID, InboxSettle::LEFT_IN_EDITOR)
            );
        }
    }

    #[test]
    fn inbox_enter_goes_in_when_the_client_draws_the_typed_text_seconds_late() {
        // A client busy with something else when the text went in draws it nine
        // seconds later. Nothing else changed, so the message is submitted then.
        let (mut inbox, start, typed) = inbox_typed();
        let due = typed + ENTER_DELAY;
        for after in [
            Duration::ZERO,
            ANSWER_GRACE,
            ANSWER_GRACE + Duration::from_secs(1),
            Duration::from_secs(8),
        ] {
            assert_eq!(
                step(&mut inbox, drafted(start, due + after), false),
                InboxAction::Nothing,
                "{after:?}"
            );
            assert!(inbox.typing());
        }
        let shown = due + Duration::from_secs(9);
        assert_eq!(step(&mut inbox, drafted(start, shown), true), enter());
        assert_eq!(
            blind(&mut inbox, turn(start, shown + ENTER_DELAY)),
            settled(INBOX_ID, InboxSettle::SENT)
        );
        assert!(!inbox.holding());
    }

    #[test]
    fn the_wait_for_a_late_drawn_inbox_message_ends_on_a_key_a_turn_or_a_question() {
        let typed_ms = quiet(Instant::now(), IDLE_SETTLE).now_ms;
        let changes: [fn(Observed, u64) -> Observed; 3] = [
            |seen, typed_ms| Observed {
                last_typed_ms: Some(typed_ms + 6_000),
                ..seen
            },
            |seen, _| Observed {
                working: true,
                ..seen
            },
            |seen, _| Observed {
                clear_to_submit: false,
                ..seen
            },
        ];
        for (case, change) in changes.into_iter().enumerate() {
            let (mut inbox, start, typed) = inbox_typed();
            let due = typed + ENTER_DELAY;
            assert_eq!(
                step(
                    &mut inbox,
                    drafted(start, due + Duration::from_secs(5)),
                    false
                ),
                InboxAction::Nothing,
                "case {case}"
            );
            // The screen is not read: what changed settles it, as it does before
            // the first Enter is due.
            let seen = change(drafted(start, due + Duration::from_secs(10)), typed_ms);
            assert_eq!(
                blind(&mut inbox, seen),
                settled(INBOX_ID, InboxSettle::LEFT_IN_EDITOR),
                "case {case}"
            );
            // No Enter later, even once the composer shows the text.
            assert_eq!(
                blind(&mut inbox, drafted(start, due + Duration::from_secs(12))),
                InboxAction::Nothing,
                "case {case}"
            );
            assert!(!inbox.holding());
        }
    }

    #[test]
    fn a_late_drawn_inbox_message_gets_as_long_after_enter_as_it_took_to_show() {
        // The client took twelve seconds to draw the text. It takes Enter as slowly:
        // the draft stands for seconds more, with no second Enter and no verdict.
        let late = Duration::from_secs(12);
        let entered_late = |late: Duration| {
            let (mut inbox, start, typed) = inbox_typed();
            assert_eq!(
                step(&mut inbox, drafted(start, typed + ENTER_DELAY), false),
                InboxAction::Nothing
            );
            assert_eq!(
                step(&mut inbox, drafted(start, typed + late), true),
                enter()
            );
            (inbox, start, typed + late)
        };
        let (mut inbox, start, entered) = entered_late(late);
        for after in [ANSWER_GRACE, ANSWER_GRACE * 3] {
            assert_eq!(
                step(&mut inbox, drafted(start, entered + after), true),
                InboxAction::Nothing,
                "{after:?}"
            );
        }
        assert_eq!(
            blind(
                &mut inbox,
                turn(start, entered + ANSWER_GRACE * 3 + ENTER_DELAY)
            ),
            settled(INBOX_ID, InboxSettle::SENT)
        );

        // No turn: each Enter gets the same wait, and the verdict comes after the third.
        let (mut inbox, start, entered) = entered_late(late);
        for nth in 1..INBOX_ENTER_ATTEMPTS {
            assert_eq!(
                step(
                    &mut inbox,
                    drafted(start, entered + late * nth - Duration::from_millis(1)),
                    true
                ),
                InboxAction::Nothing
            );
            assert_eq!(
                step(&mut inbox, drafted(start, entered + late * nth), true),
                enter()
            );
        }
        assert_eq!(
            step(
                &mut inbox,
                drafted(start, entered + late * INBOX_ENTER_ATTEMPTS),
                true
            ),
            settled(INBOX_ID, InboxSettle::LEFT_IN_EDITOR)
        );

        // The wait is capped, so a message is settled before a live one would expire.
        let (mut inbox, start, entered) = entered_late(Duration::from_secs(29));
        let cap = Duration::from_secs(20);
        assert_eq!(
            step(
                &mut inbox,
                drafted(start, entered + cap - Duration::from_millis(1)),
                true
            ),
            InboxAction::Nothing
        );
        assert_eq!(
            step(&mut inbox, drafted(start, entered + cap), true),
            enter()
        );
    }

    #[test]
    fn a_message_bound_to_one_recipient_keeps_the_short_wait_for_its_echo() {
        let start = Instant::now();
        let mut inbox = Inbox::new(Pace::default());
        let mut bound = message("selection/receipt", "one passage");
        bound.selection_binding = reply().selection_binding;
        inbox.offer(bound);
        assert_eq!(
            blind(&mut inbox, quiet(start, Duration::ZERO)),
            InboxAction::Nothing
        );
        assert!(matches!(
            blind(&mut inbox, quiet(start, IDLE_SETTLE)),
            InboxAction::Type(_)
        ));
        let due = IDLE_SETTLE + ENTER_DELAY;
        assert_eq!(
            inbox.tick(drafted(start, due), &TermModes::default(), &mut |_| false),
            InboxAction::Nothing
        );
        assert_eq!(
            blind(&mut inbox, drafted(start, due + ANSWER_GRACE)),
            settled("selection/receipt", InboxSettle::LEFT_IN_EDITOR)
        );
    }

    #[test]
    fn only_an_untyped_mission_prompt_can_be_refused_on_exit() {
        let mut inbox = Inbox::new(Pace::default());
        inbox.offer(message("mission/one#fx=1:1.0", "Check lint failed."));
        inbox.offer(message("mission/one#fx=1:2.0", "Check docs."));
        let start = Instant::now();
        assert_eq!(
            blind(&mut inbox, quiet(start, Duration::ZERO)),
            InboxAction::Nothing
        );
        assert_eq!(
            blind(&mut inbox, quiet(start, IDLE_SETTLE)),
            InboxAction::Type(INBOX_TYPED.as_bytes().to_vec())
        );
        assert_eq!(
            inbox.session_ended(),
            [
                ("mission/one#fx=1:1.0".into(), INBOX_UNCONFIRMED),
                ("mission/one#fx=1:2.0".into(), INBOX_REFUSED)
            ]
        );
    }

    #[test]
    fn a_mission_prompt_gets_one_enter_even_if_the_receiver_has_not_redrawn() {
        check_one_enter("mission/child#fx=1:1.0");
    }

    // [missions.turn] A wrapper can see the old draft after the worker accepts Enter.
    #[test]
    fn a_worker_instruction_gets_one_enter_even_if_the_receiver_has_not_redrawn() {
        let id = "mission/m-12345678/1";
        check_one_enter(id);
        assert_eq!(untyped_on_exit(id), INBOX_SESSION_ENDED);
        assert!(!single_enter("mission/m-12345678/weaker"));
        assert!(!single_enter("mission//1"));
        assert!(!single_enter("mission/m-12345678/1/2"));
        assert!(!single_enter("mission/m-12345678/+2"));
    }

    #[test]
    fn a_monitor_wake_gets_one_enter_even_if_the_receiver_has_not_redrawn() {
        check_one_enter("monitor/timer/1");
    }

    #[test]
    fn a_worker_replaced_before_enter_was_not_submitted() {
        let id = "mission/m-12345678/1";
        let mut inbox = Inbox::new(Pace::default());
        inbox.offer(message(id, "Check lint failed."));
        let start = Instant::now();
        assert_eq!(
            blind(&mut inbox, quiet(start, Duration::ZERO)),
            InboxAction::Nothing
        );
        assert!(matches!(
            blind(&mut inbox, quiet(start, IDLE_SETTLE)),
            InboxAction::Type(_)
        ));
        inbox.client_replaced();
        assert_eq!(inbox.session_ended(), [(id.into(), INBOX_SESSION_ENDED)]);
    }

    #[test]
    fn a_worker_interrupted_during_enter_has_an_uncertain_receipt() {
        for interrupt in [Inbox::write_failed, Inbox::conversation_reset] {
            let id = "mission/m-12345678/1";
            let mut inbox = Inbox::new(Pace::default());
            inbox.offer(message(id, "Check lint failed."));
            let start = Instant::now();
            assert_eq!(
                blind(&mut inbox, quiet(start, Duration::ZERO)),
                InboxAction::Nothing
            );
            assert!(matches!(
                blind(&mut inbox, quiet(start, IDLE_SETTLE)),
                InboxAction::Type(_)
            ));
            assert_eq!(
                step(&mut inbox, drafted(start, IDLE_SETTLE + ENTER_DELAY), true),
                enter()
            );
            interrupt(&mut inbox);
            assert_eq!(inbox.session_ended(), [(id.into(), INBOX_UNCONFIRMED)]);
        }
    }

    fn check_one_enter(id: &str) {
        for replace in [false, true] {
            let start = Instant::now();
            let mut inbox = Inbox::new(Pace::default());
            let offer = || message(id, "Check lint failed.");
            inbox.offer(offer());
            assert_eq!(
                blind(&mut inbox, quiet(start, Duration::ZERO)),
                InboxAction::Nothing
            );
            assert_eq!(
                blind(&mut inbox, quiet(start, IDLE_SETTLE)),
                InboxAction::Type(INBOX_TYPED.as_bytes().to_vec())
            );
            let entered = IDLE_SETTLE + ENTER_DELAY;
            let send = || drafted(start, entered);
            assert_eq!(step(&mut inbox, send(), true), enter());
            // The writer refused this Enter before sending any bytes.
            inbox.withheld();
            assert_eq!(step(&mut inbox, send(), true), enter());

            // The terminal received Enter. Its last frame still shows the draft.
            if replace {
                inbox.client_replaced();
            }
            let last = entered + ANSWER_GRACE;
            assert_eq!(
                step(&mut inbox, drafted(start, last), true),
                settled(id, INBOX_UNCONFIRMED),
                "client replaced: {replace}"
            );
            inbox.offer(offer());
            assert_eq!(inbox.session_ended(), [(id.into(), INBOX_UNCONFIRMED)]);
        }
    }

    #[test]
    fn an_inbox_enter_the_client_swallowed_is_pressed_again_a_few_times_at_most() {
        // No turn, and the message still in the composer: Enter again, three in all.
        let (mut inbox, start, entered) = inbox_entered();
        assert_eq!(
            blind(
                &mut inbox,
                drafted(start, entered + ANSWER_GRACE - Duration::from_millis(1))
            ),
            InboxAction::Nothing
        );
        let second = entered + ANSWER_GRACE;
        assert_eq!(step(&mut inbox, drafted(start, second), true), enter());
        let third = second + ANSWER_GRACE;
        assert_eq!(step(&mut inbox, drafted(start, third), true), enter());
        assert_eq!(
            step(&mut inbox, drafted(start, third + ANSWER_GRACE), true),
            settled(INBOX_ID, InboxSettle::LEFT_IN_EDITOR)
        );
        assert_eq!(
            blind(&mut inbox, drafted(start, third + ANSWER_GRACE * 4)),
            InboxAction::Nothing
        );

        // The second one starts the turn.
        let (mut inbox, start, entered) = inbox_entered();
        let second = entered + ANSWER_GRACE;
        assert_eq!(step(&mut inbox, drafted(start, second), true), enter());
        assert_eq!(
            blind(&mut inbox, turn(start, second + ENTER_DELAY)),
            settled(INBOX_ID, InboxSettle::SENT)
        );

        // It is not pressed again once the person has typed, or a question stands.
        let typed_ms = quiet(start, IDLE_SETTLE).now_ms;
        for seen in [
            Observed {
                last_typed_ms: Some(typed_ms + 900),
                ..drafted(start, entered + ANSWER_GRACE)
            },
            Observed {
                clear_to_submit: false,
                ..drafted(start, entered + ANSWER_GRACE)
            },
        ] {
            let (mut inbox, _, _) = inbox_entered();
            let seen = Observed {
                now: seen.now + Duration::from_secs(1),
                ..seen
            };
            assert_eq!(
                step(&mut inbox, seen, true),
                settled(INBOX_ID, InboxSettle::LEFT_IN_EDITOR)
            );
        }
    }

    // [queue.answer-once] The reader can already have the next part of a
    // working redraw when the wrapper checks the first part after Enter.
    #[test]
    fn an_inbox_turn_with_unread_output_needs_a_current_receipt() {
        let modes = TermModes::default();
        for end in [
            "working",
            "idle",
            "draft",
            "busy draft",
            "key",
            "dialog",
            "deadline",
        ] {
            let (mut inbox, start, entered) = inbox_entered();
            let busy = Observed {
                working: true,
                ..quiet(start, entered + ENTER_DELAY)
            };
            let pending = |inbox: &mut Inbox, frame| {
                inbox.tick_frame(frame, &modes, false, &mut |_| unreachable!())
            };
            assert_eq!(pending(&mut inbox, busy), InboxAction::Nothing);
            let at = entered + ANSWER_GRACE;
            assert_eq!(
                pending(&mut inbox, drafted(start, at)),
                InboxAction::Nothing
            );
            let mut last = quiet(start, at + ENTER_DELAY);
            match end {
                "working" => last.working = true,
                "idle" => {}
                "draft" => last.at_empty_prompt = false,
                "busy draft" => {
                    last.working = true;
                    last.at_empty_prompt = false;
                }
                "key" => last.last_typed_ms = Some(last.now_ms),
                "dialog" => last.clear_to_submit = false,
                "deadline" => last = quiet(start, Duration::from_secs(100)),
                _ => unreachable!(),
            }
            let expected = if matches!(end, "working" | "idle") {
                InboxSettle::SENT
            } else {
                INBOX_UNCONFIRMED
            };
            // Even the original draft must not get a second Enter.
            assert_eq!(
                blind(&mut inbox, last),
                settled(INBOX_ID, expected),
                "{end}"
            );
            inbox.offer(message(INBOX_ID, "Check lint failed."));
            assert_eq!(blind(&mut inbox, last), settled(INBOX_ID, expected));
        }
    }

    // [queue.answer-once] Unread output cannot confirm delivery or allow another Enter.
    #[test]
    fn an_unread_working_frame_waits_for_a_receipt_without_a_second_enter() {
        for next in [
            "working",
            "busy draft",
            "idle",
            "draft",
            "dialog",
            "typing",
            "typed during work",
            "late",
            "expired",
        ] {
            let (mut inbox, start, entered) = inbox_entered();
            let at = entered + Duration::from_millis(5);
            let working = Observed {
                working: true,
                ..quiet(start, at)
            };
            let modes = TermModes::default();
            assert_eq!(
                inbox.tick_frame(working, &modes, false, &mut |_| unreachable!()),
                InboxAction::Nothing
            );
            assert_eq!(
                inbox.tick_frame(
                    drafted(start, at + ENTER_DELAY),
                    &modes,
                    false,
                    &mut |_| unreachable!()
                ),
                InboxAction::Nothing
            );
            let later = entered + ANSWER_GRACE;
            let frame = match next {
                "working" => Observed {
                    working: true,
                    ..quiet(start, later)
                },
                "busy draft" => turn(start, later),
                "idle" => quiet(start, later),
                "draft" => drafted(start, later),
                "dialog" => Observed {
                    clear_to_submit: false,
                    ..quiet(start, later)
                },
                "typing" => Observed {
                    last_typed_ms: Some(working.now_ms),
                    ..quiet(start, later)
                },
                "typed during work" => Observed {
                    working: true,
                    last_typed_ms: Some(working.now_ms),
                    ..quiet(start, later)
                },
                _ => quiet(start, entered + Duration::from_secs(90)),
            };
            let expected = match next {
                "working" | "idle" => InboxSettle::SENT,
                _ => INBOX_UNCONFIRMED,
            };
            assert_eq!(
                inbox.tick_frame(frame, &modes, next != "expired", &mut |_| unreachable!()),
                settled(INBOX_ID, expected),
                "{next}"
            );
        }
    }

    #[test]
    fn an_entered_inbox_message_that_shows_no_turn_is_settled_by_what_the_screen_shows() {
        // An empty prompt again: the client took it, and the turn was over unseen.
        let (mut inbox, start, entered) = inbox_entered();
        assert_eq!(
            step(&mut inbox, quiet(start, entered + ANSWER_GRACE), false),
            settled(INBOX_ID, InboxSettle::SENT)
        );

        // An empty prompt the person typed at: they may have cleared it themselves.
        let (mut inbox, start, entered) = inbox_entered();
        let seen = Observed {
            last_typed_ms: Some(quiet(start, entered).now_ms + 500),
            ..quiet(start, entered + ANSWER_GRACE)
        };
        assert_eq!(
            step(&mut inbox, seen, false),
            settled(INBOX_ID, INBOX_UNCONFIRMED)
        );

        // Something else on screen: not known to have gone anywhere.
        let (mut inbox, start, entered) = inbox_entered();
        assert_eq!(
            step(&mut inbox, drafted(start, entered + ANSWER_GRACE), false),
            settled(INBOX_ID, INBOX_UNCONFIRMED)
        );
    }

    #[test]
    fn an_inbox_id_is_typed_once_however_often_it_is_offered() {
        let (mut inbox, start, typed) = inbox_typed();
        // Offered again while it is being typed (the daemon's claim ran out): ignored.
        inbox.offer(message(INBOX_ID, "Check lint failed."));
        assert_eq!(
            step(&mut inbox, drafted(start, typed + ENTER_DELAY), true),
            enter()
        );
        assert_eq!(
            blind(&mut inbox, turn(start, typed + ENTER_DELAY * 2)),
            settled(INBOX_ID, InboxSettle::SENT)
        );
        assert!(!inbox.holding());

        // Offered again after it settled (the daemon never heard): the outcome is
        // reported again, and nothing is typed, even with different text under the id.
        inbox.offer(message(INBOX_ID, "Different text."));
        assert!(inbox.holding() && !inbox.typing());
        let much_later = Duration::from_secs(600);
        assert_eq!(
            blind(&mut inbox, quiet(start, much_later)),
            settled(INBOX_ID, InboxSettle::SENT)
        );
        for after in [1, 2, 10] {
            assert_eq!(
                blind(
                    &mut inbox,
                    quiet(start, much_later + Duration::from_secs(after))
                ),
                InboxAction::Nothing
            );
        }

        // Offered twice before it is typed: one copy waits.
        let mut inbox = Inbox::new(Pace::default());
        inbox.offer(message("a", "first"));
        inbox.offer(message("a", "first"));
        inbox.offer(message("b", "second"));
        assert_eq!(inbox.waiting.len(), 2);
    }

    fn peer_batch() -> InboxMessage {
        InboxMessage {
            from_session: Some("sender".into()),
            peer_ids: vec!["reply/b/2".into(), "msg/c/3".into()],
            ..message("msg/a/1", "Check lint failed.")
        }
    }

    // [sessions.open] A lost acknowledgement can bring each message back on its own.
    #[test]
    fn a_peer_batch_is_typed_once_across_retries_and_an_update() {
        let start = Instant::now();
        let mut inbox = Inbox::new(Pace::default());
        let mut batch = peer_batch();
        for n in 4..=vapor_proto::MAX_PEER_BATCH {
            batch.peer_ids.push(format!("msg/m/{n}"));
        }
        inbox.offer(batch.clone());
        inbox.offer(message(&batch.peer_ids[0], "Already in the batch."));
        assert_eq!(
            blind(&mut inbox, quiet(start, Duration::ZERO)),
            InboxAction::Nothing
        );
        assert_eq!(
            blind(&mut inbox, quiet(start, IDLE_SETTLE)),
            InboxAction::Type(INBOX_TYPED.as_bytes().to_vec())
        );
        let entered = IDLE_SETTLE + ENTER_DELAY;
        assert_eq!(step(&mut inbox, drafted(start, entered), true), enter());
        let frame = turn(start, entered + ENTER_DELAY);
        assert_eq!(
            blind(&mut inbox, frame),
            settled(&batch.id, InboxSettle::SENT)
        );
        assert!(inbox.is_quiet());

        let mut next = Inbox::new(Pace::default());
        next.goes_on(Some(&inbox.outcomes()));
        for receiver in [&mut inbox, &mut next] {
            for id in std::iter::once(&batch.id).chain(&batch.peer_ids) {
                receiver.offer(InboxMessage {
                    offered_before: true,
                    ..message(id, "Again.")
                });
                assert_eq!(blind(receiver, frame), settled(id, InboxSettle::SENT));
                assert!(receiver.is_quiet());
            }
        }
    }

    // [sessions.open] A reset retires all the messages in one prompt together.
    #[test]
    fn a_peer_batch_reset_reports_only_the_carrier() {
        let mut inbox = Inbox::new(Pace::default());
        let batch = peer_batch();
        inbox.offer(batch.clone());
        inbox.conversation_reset();
        assert_eq!(inbox.session_ended(), [(batch.id, INBOX_STALE)]);
        inbox.offer(message(&batch.peer_ids[0], "Again."));
        assert_eq!(
            inbox.session_ended(),
            [(batch.peer_ids[0].clone(), INBOX_STALE)]
        );
    }

    // [sessions.open] Replaying a lost receipt for a pointer is different
    // from typing the full text on a retry after losing the claim response.
    #[test]
    fn a_peer_batch_notice_remains_a_notice_across_an_update() {
        let mut inbox = Inbox::new(Pace::default());
        let mut batch = peer_batch();
        batch.read_batch = true;
        for n in 4..=vapor_proto::MAX_PEER_BACKLOG {
            batch.peer_ids.push(format!("msg/m/{n}"));
        }
        inbox.offer(batch.clone());
        inbox.settle(batch.id.clone(), InboxSettle::SENT);
        let mut after = Inbox::new(Pace::default());
        let outcomes = inbox.outcomes();
        assert_eq!(outcomes.len(), vapor_proto::MAX_PEER_BACKLOG);
        after.goes_on(Some(&outcomes));
        for id in std::iter::once(&batch.id).chain(&batch.peer_ids) {
            after.offer(message(id, "Again."));
            assert_eq!(
                after.settled.pop_front(),
                Some((id.clone(), InboxSettle::NOTIFIED))
            );
        }
    }

    // [sessions.open]
    #[test]
    fn a_peer_batch_cannot_settle_an_unrelated_message() {
        let invalid: &[fn(&mut InboxMessage)] = &[
            |m| m.id = "landing/l7/merged".into(),
            |m| m.from_session = None,
            |m| m.offered_before = true,
            |m| m.delivery_mode = vapor_proto::MessageDeliveryMode::UrgentInterrupt,
            |m| m.expires_at_secs = Some(1),
            |m| m.peer_ids[1] = "monitor/7".into(),
            |m| m.peer_ids[1] = "reply/no-number".into(),
            |m| m.peer_ids[1] = m.id.clone(),
            |m| m.peer_ids[1] = m.peer_ids[0].clone(),
            |m| m.peer_ids[1] = "msg/held/4".into(),
            |m| {
                m.read_batch = true;
                m.peer_ids = (0..vapor_proto::MAX_PEER_BACKLOG)
                    .map(|n| format!("msg/d/{n}"))
                    .collect()
            },
            |m| {
                m.peer_ids = (0..vapor_proto::MAX_PEER_BATCH)
                    .map(|n| format!("msg/d/{n}"))
                    .collect()
            },
        ];
        for change in invalid {
            let mut inbox = Inbox::new(Pace::default());
            inbox.offer(message("msg/held/4", "Waiting."));
            let mut batch = peer_batch();
            change(&mut batch);
            let carrier = batch.id.clone();
            inbox.offer(batch);
            assert_eq!(inbox.settled.pop_front(), Some((carrier, INBOX_REFUSED)));
            assert_eq!(inbox.known.get("msg/held/4"), Some(&None));
            assert_eq!(inbox.known.len(), 2);
            assert_eq!(inbox.waiting.len(), 1);
        }
    }

    /// The daemon can be away when a message has gone in. By the time it offers the message
    /// again, a newer Vapor can have taken over the session.
    #[test]
    fn a_message_is_typed_once_across_an_update() {
        let again = InboxMessage {
            offered_before: true,
            ..message(INBOX_ID, "Check lint failed.")
        };
        let mut before = Inbox::new(Pace::default());
        before.offer(message("empty", ""));
        before.remember(INBOX_ID);
        before.settle(INBOX_ID.into(), InboxSettle::SENT);
        before.offer(message("waits", "Not typed yet."));
        let said = before.outcomes();
        let one = |id: &str, outcome: &str| (id.to_owned(), outcome.to_owned());
        assert_eq!(said, [one("empty", INBOX_EMPTY), one(INBOX_ID, "sent")]);

        let next = |outcomes: Option<&[(String, String)]>, offered: InboxMessage| {
            let mut inbox = Inbox::new(Pace::default());
            inbox.goes_on(outcomes);
            inbox.offer(offered);
            (inbox.waiting.len(), inbox.settled.pop_front())
        };
        let told = |outcome: &'static str| (0, Some((INBOX_ID.to_owned(), outcome)));
        assert_eq!(next(Some(&said), again.clone()), told(InboxSettle::SENT));
        let later = [one(INBOX_ID, "a word of a later release")];
        assert_eq!(next(Some(&later), again.clone()), told(INBOX_UNCONFIRMED));
        assert_eq!(next(None, again.clone()), told(INBOX_UNCONFIRMED));
        // The session never had these.
        assert_eq!(next(Some(&[]), again), (1, None));
        assert_eq!(next(None, message(INBOX_ID, "New.")), (1, None));
    }

    #[test]
    fn the_inbox_remembers_a_bounded_number_of_ids_and_never_forgets_one_in_hand() {
        let mut inbox = Inbox::new(Pace::default());
        inbox.offer(message("held", "waits to be typed"));
        // Each of these settles at once: there is nothing in it to type.
        for n in 0..1_000 {
            inbox.offer(message(&format!("empty/{n}"), ""));
        }
        assert_eq!(inbox.known.len(), INBOX_REMEMBERED);
        assert_eq!(inbox.remembered.len(), INBOX_REMEMBERED);
        assert_eq!(inbox.known.get("held"), Some(&None));
        assert_eq!(inbox.known.get("empty/999"), Some(&Some(INBOX_EMPTY)));
        assert!(!inbox.known.contains_key("empty/0"));
        // The one in hand is offered again: still one copy.
        inbox.offer(message("held", "waits to be typed"));
        assert_eq!(inbox.waiting.len(), 1);
    }

    #[test]
    fn inbox_messages_go_one_at_a_time_each_at_a_prompt_that_has_settled_again() {
        let start = Instant::now();
        let modes = TermModes::default();
        let mut shown = |_: &str| true;
        let mut inbox = Inbox::new(Pace::default());
        inbox.offer(message("a", "first"));
        inbox.offer(message("b", "second"));
        assert_eq!(
            inbox.tick(quiet(start, Duration::ZERO), &modes, &mut shown),
            InboxAction::Nothing
        );
        assert_eq!(
            inbox.tick(quiet(start, IDLE_SETTLE), &modes, &mut shown),
            InboxAction::Type(b"Vapor: first".to_vec())
        );
        let entered = IDLE_SETTLE + ENTER_DELAY;
        assert_eq!(
            inbox.tick(drafted(start, entered), &modes, &mut shown),
            enter()
        );
        let working = turn(start, entered + ENTER_DELAY);
        assert_eq!(
            inbox.tick(working, &modes, &mut shown),
            settled("a", InboxSettle::SENT)
        );
        assert_eq!(
            inbox.tick(working, &modes, &mut shown),
            InboxAction::Nothing
        );
        // Back at the prompt: the second waits for it to stand, as the first did.
        let back = Duration::from_secs(40);
        assert_eq!(
            inbox.tick(quiet(start, back), &modes, &mut shown),
            InboxAction::Nothing
        );
        assert_eq!(
            inbox.tick(quiet(start, back + IDLE_SETTLE), &modes, &mut shown),
            InboxAction::Type(b"Vapor: second".to_vec())
        );
    }

    #[test]
    fn refused_inbox_text_is_typed_later_and_a_refused_enter_is_tried_again_for_a_while() {
        // The text was refused (a frame part-way drawn, or a paid-usage choice on
        // screen): nothing went in, so it is typed once the prompt has stood again.
        let (mut inbox, start, typed) = inbox_typed();
        inbox.withheld();
        assert!(inbox.holding() && !inbox.typing());
        assert_eq!(
            blind(&mut inbox, quiet(start, typed + Duration::from_millis(1))),
            InboxAction::Nothing
        );
        let again = typed + Duration::from_millis(1) + IDLE_SETTLE;
        assert_eq!(
            blind(&mut inbox, quiet(start, again)),
            InboxAction::Type(INBOX_TYPED.as_bytes().to_vec())
        );
        // Enter refused: it is tried again while every rule still holds, for as long as
        // a message drawn late is waited for. The text then stays in the composer.
        let due = again + ENTER_DELAY;
        for after in [
            Duration::ZERO,
            ENTER_DELAY,
            ANSWER_GRACE,
            Duration::from_secs(20),
        ] {
            assert_eq!(step(&mut inbox, drafted(start, due + after), true), enter());
            inbox.withheld();
        }
        assert_eq!(
            blind(&mut inbox, drafted(start, again + ECHO_WAIT)),
            settled(INBOX_ID, InboxSettle::LEFT_IN_EDITOR)
        );
        assert_eq!(
            blind(&mut inbox, quiet(start, again + ECHO_WAIT * 2)),
            InboxAction::Nothing
        );

        // A refused Enter that is tried again is withheld like the first one if the
        // person typed meanwhile, or the composer shows something else by then.
        let (mut inbox, start, typed) = inbox_typed();
        let due = typed + ENTER_DELAY;
        assert_eq!(step(&mut inbox, drafted(start, due), true), enter());
        inbox.withheld();
        assert_eq!(
            step(&mut inbox, drafted(start, due + ENTER_DELAY), false),
            InboxAction::Nothing
        );
        let seen = Observed {
            last_typed_ms: Some(quiet(start, due).now_ms + 10),
            ..drafted(start, due + ENTER_DELAY * 2)
        };
        assert_eq!(
            blind(&mut inbox, seen),
            settled(INBOX_ID, InboxSettle::LEFT_IN_EDITOR)
        );

        // Nothing reached the client on either refused retry. It should
        // get both remaining keys if the same draft stays on screen.
        let (mut inbox, start, entered) = inbox_entered();
        let second = entered + ANSWER_GRACE;
        assert_eq!(step(&mut inbox, drafted(start, second), true), enter());
        inbox.withheld();
        assert_eq!(step(&mut inbox, drafted(start, second), true), enter());
        inbox.withheld();
        assert_eq!(step(&mut inbox, drafted(start, second), true), enter());
        assert_eq!(
            blind(&mut inbox, drafted(start, second + ENTER_DELAY)),
            InboxAction::Nothing
        );
        let third = second + ANSWER_GRACE;
        assert_eq!(step(&mut inbox, drafted(start, third), true), enter());
        assert_eq!(
            step(&mut inbox, drafted(start, third + ANSWER_GRACE), true),
            settled(INBOX_ID, InboxSettle::LEFT_IN_EDITOR)
        );

        // A refusal reported when nothing was asked for changes nothing.
        let (mut inbox, start, typed) = inbox_typed();
        assert_eq!(
            blind(&mut inbox, drafted(start, typed + Duration::from_millis(1))),
            InboxAction::Nothing
        );
        inbox.withheld();
        inbox.write_failed();
        assert!(inbox.typing());

        // A write that failed part-way is given up, not retried.
        let (mut inbox, start, typed) = inbox_typed();
        inbox.write_failed();
        assert_eq!(
            blind(&mut inbox, quiet(start, typed + Duration::from_millis(1))),
            settled(INBOX_ID, INBOX_WRITE_FAILED)
        );
        assert_eq!(
            blind(&mut inbox, quiet(start, typed + Duration::from_secs(30))),
            InboxAction::Nothing
        );
    }

    #[test]
    fn a_question_during_the_wait_for_enter_cancels_any_retry() {
        let (mut inbox, start, entered) = inbox_entered();
        let blocked = Observed {
            clear_to_submit: false,
            ..drafted(start, entered + ENTER_DELAY)
        };
        assert_eq!(
            step(&mut inbox, blocked, false),
            settled(INBOX_ID, INBOX_UNCONFIRMED)
        );
        assert_eq!(
            blind(&mut inbox, drafted(start, entered + ANSWER_GRACE)),
            InboxAction::Nothing
        );
    }

    // The reader queued another chunk between the Working observation and
    // the inbox check. The message has already had one Enter.
    fn pending_working_receipt() -> (Inbox, Instant, Duration) {
        let (mut inbox, start, entered) = inbox_entered();
        let working = Observed {
            working: true,
            ..quiet(start, entered + ENTER_DELAY)
        };
        let pending = inbox.tick_frame(
            working,
            &TermModes::default(),
            false,
            &mut |_| unreachable!(),
        );
        assert_eq!(pending, InboxAction::Nothing);
        (inbox, start, entered + ANSWER_GRACE)
    }

    #[test]
    fn an_inbox_working_frame_with_unread_output_needs_a_current_receipt() {
        for working in [true, false] {
            let (mut inbox, start, after) = pending_working_receipt();
            let seen = Observed {
                working,
                ..quiet(start, after)
            };
            let sent = settled(INBOX_ID, InboxSettle::SENT);
            assert_eq!(blind(&mut inbox, seen), sent);
            inbox.offer(message(INBOX_ID, "Check lint failed."));
            assert_eq!(blind(&mut inbox, seen), sent);
        }
    }

    #[test]
    fn a_pending_working_receipt_cannot_authorize_another_enter() {
        let unsure = settled(INBOX_ID, INBOX_UNCONFIRMED);
        // An unrecognized draft can leave the previous Working status in place.
        for working in [false, true] {
            let (mut inbox, start, after) = pending_working_receipt();
            let draft = Observed {
                working,
                ..drafted(start, after)
            };
            assert_eq!(step(&mut inbox, draft, true), unsure);
            inbox.offer(message(INBOX_ID, "Check lint failed."));
            assert_eq!(blind(&mut inbox, quiet(start, after)), unsure);
        }

        let (mut inbox, start, after) = pending_working_receipt();
        let mut interrupted = quiet(start, after);
        interrupted.last_typed_ms = Some(interrupted.now_ms);
        assert_eq!(blind(&mut inbox, interrupted), unsure);

        let (mut inbox, start, after) = pending_working_receipt();
        let question = Observed {
            clear_to_submit: false,
            ..quiet(start, after)
        };
        assert_eq!(blind(&mut inbox, question), unsure);

        for current in [false, true] {
            let (mut inbox, start, _) = pending_working_receipt();
            let late = quiet(start, Duration::from_secs(120));
            assert_eq!(
                inbox.tick_frame(
                    late,
                    &TermModes::default(),
                    current,
                    &mut |_| unreachable!()
                ),
                unsure
            );
        }
    }

    #[test]
    fn an_early_receipt_cannot_turn_into_an_enter_on_a_later_matching_line() {
        let (mut inbox, start, entered) = inbox_entered();
        assert_eq!(
            step(&mut inbox, quiet(start, entered + ENTER_DELAY), false),
            settled(INBOX_ID, InboxSettle::SENT)
        );
        assert_eq!(
            blind(&mut inbox, drafted(start, entered + ANSWER_GRACE)),
            InboxAction::Nothing
        );
    }

    #[test]
    fn an_inbox_message_in_hand_is_given_up_when_the_client_is_replaced_or_the_session_ends() {
        // Typed into a client that an account switch then replaced: given up, whether
        // Enter had gone in or not, and never typed into the new client.
        for entered in [false, true] {
            let (mut inbox, start, at) = if entered {
                inbox_entered()
            } else {
                inbox_typed()
            };
            inbox.offer(message("next", "still to come"));
            inbox.client_replaced();
            assert!(!inbox.typing());
            assert_eq!(
                blind(&mut inbox, quiet(start, at + ENTER_DELAY)),
                settled(INBOX_ID, INBOX_SESSION_ENDED)
            );
            // A message not yet typed waits for the new client's prompt to stand.
            let back = at + Duration::from_secs(20);
            assert_eq!(blind(&mut inbox, quiet(start, back)), InboxAction::Nothing);
            assert_eq!(
                blind(&mut inbox, quiet(start, back + IDLE_SETTLE)),
                InboxAction::Type(b"Vapor: still to come".to_vec())
            );
            // Offered again, the first is answered and not typed.
            inbox.offer(message(INBOX_ID, "Check lint failed."));
            assert_eq!(
                blind(&mut inbox, drafted(start, back + IDLE_SETTLE)),
                settled(INBOX_ID, INBOX_SESSION_ENDED)
            );
        }

        // The session ends: every message in hand is reported, each once, with the
        // outcome it had or `session_ended`.
        let (mut inbox, start, entered) = inbox_entered();
        inbox.offer(message("waiting", "never typed"));
        inbox.offer(message("nothing", " "));
        assert_eq!(
            inbox.session_ended(),
            [
                ("nothing".to_string(), INBOX_EMPTY),
                (INBOX_ID.to_string(), INBOX_SESSION_ENDED),
                ("waiting".to_string(), INBOX_SESSION_ENDED),
            ]
        );
        assert!(!inbox.holding());
        assert_eq!(inbox.session_ended(), []);
        assert_eq!(
            blind(&mut inbox, quiet(start, entered + Duration::from_secs(60))),
            InboxAction::Nothing
        );

        // Starting a fresh conversation (`/new` or `/clear`) retires every waiting and
        // in-flight message from the previous conversation as stale.
        let (mut inbox, start, at) = inbox_typed();
        inbox.offer(message("queued-before-new", "Pull request o/r#81 merged."));
        inbox.conversation_reset();
        assert!(!inbox.typing());
        assert_eq!(
            blind(&mut inbox, quiet(start, at + ENTER_DELAY)),
            settled(INBOX_ID, INBOX_STALE)
        );
        assert_eq!(
            blind(&mut inbox, quiet(start, at + ENTER_DELAY)),
            settled("queued-before-new", INBOX_STALE)
        );
        assert!(!inbox.holding());
        assert_eq!(
            blind(&mut inbox, quiet(start, at + Duration::from_secs(60))),
            InboxAction::Nothing
        );
    }

    #[test]
    fn an_inbox_paste_leaves_time_for_enter_and_rechecks_after_a_suspension() {
        let start = Instant::now();
        let mut msg = message("msg/live", "Status?");
        msg.delivery_mode = vapor_proto::MessageDeliveryMode::UrgentInterrupt;
        msg.expires_at_secs = Some(INBOX_AT_MS / 1000 + 1);
        let mut inbox = Inbox::new(Pace::default());
        inbox.offer(msg);
        let early = quiet(start, Duration::ZERO);
        assert!(matches!(blind(&mut inbox, early), InboxAction::Type(_)));
        assert!(inbox.write_current(early.now, early.now_ms));
        let late = quiet(start, Duration::from_millis(999));
        assert!(!inbox.write_current(late.now, late.now_ms));
        inbox.withheld();
        assert_eq!(
            blind(&mut inbox, late),
            settled("msg/live", InboxSettle::EXPIRED)
        );
    }

    #[test]
    fn live_messages_take_the_first_safe_frame_between_redraws() {
        use vapor_proto::MessageDeliveryMode::{BtwSideChat, UrgentInterrupt};
        for mode in [BtwSideChat, UrgentInterrupt] {
            let start = Instant::now();
            let mut inbox = Inbox::new(Pace::default());
            let mut msg = message("msg/live", "Status?");
            msg.delivery_mode = mode;
            inbox.offer(msg);
            let mut frame = turn(start, Duration::ZERO);
            assert_eq!(blind(&mut inbox, frame), InboxAction::Nothing);
            frame.clear_to_submit = true;
            assert_eq!(blind(&mut inbox, frame), InboxAction::Nothing);
            frame.at_empty_prompt = true;
            frame.last_typed_ms = Some(frame.now_ms);
            assert_eq!(blind(&mut inbox, frame), InboxAction::Nothing);
            frame.last_typed_ms = None;
            assert!(matches!(blind(&mut inbox, frame), InboxAction::Type(_)));
            inbox.withheld();
            assert!(matches!(blind(&mut inbox, frame), InboxAction::Type(_)));
            assert_eq!(blind(&mut inbox, frame), InboxAction::Nothing);
        }
    }

    #[test]
    fn an_expired_claim_cannot_type_enter_or_retry_in_a_later_frame() {
        let start = Instant::now();
        for pasted in 0..=2 {
            let mut inbox = Inbox::new(Pace::default());
            let msg: InboxMessage = serde_json::from_value(serde_json::json!({
                "id": "msg/live", "text": "Status?", "delivery_mode": "urgent_interrupt",
                "expires_at_secs": INBOX_AT_MS / 1000 + 2,
            }))
            .unwrap();
            inbox.offer(msg.clone());
            let mut after = Duration::ZERO;
            if pasted > 0 {
                assert!(matches!(
                    blind(&mut inbox, quiet(start, after)),
                    InboxAction::Type(_)
                ));
                after += ENTER_DELAY;
            }
            if pasted == 2 {
                assert_eq!(
                    inbox.tick(drafted(start, after), &TermModes::default(), &mut |_| true),
                    enter()
                );
            }
            inbox.offer(msg);
            after += Duration::from_secs(10_000);
            let frame = if pasted == 0 {
                quiet(start, after)
            } else {
                drafted(start, after)
            };
            assert_eq!(
                inbox.tick(frame, &TermModes::default(), &mut |_| true),
                settled(
                    "msg/live",
                    if pasted == 0 {
                        "expired"
                    } else {
                        InboxSettle::LEFT_IN_EDITOR
                    }
                )
            );
            assert!(!inbox.holding());
        }
    }

    #[test]
    fn working_delivery_needs_an_empty_composer_to_confirm_the_message() {
        use vapor_proto::MessageDeliveryMode::{BtwSideChat, UrgentInterrupt};
        for mode in [BtwSideChat, UrgentInterrupt] {
            for bracketed_paste in [false, true] {
                for empty in [false, true] {
                    let start = Instant::now();
                    let mut inbox = Inbox::new(Pace::default());
                    let mut msg = message(INBOX_ID, "Progress?");
                    msg.delivery_mode = mode;
                    inbox.offer(msg);
                    let modes = TermModes {
                        bracketed_paste,
                        ..TermModes::default()
                    };
                    let working = |after, at_empty_prompt| Observed {
                        working: true,
                        at_empty_prompt,
                        ..quiet(start, after)
                    };
                    assert_eq!(
                        blind(&mut inbox, working(Duration::ZERO, true)),
                        InboxAction::Nothing
                    );
                    assert!(matches!(
                        inbox.tick(working(IDLE_SETTLE, true), &modes, &mut |_| unreachable!()),
                        InboxAction::Type(_)
                    ));
                    let entered = IDLE_SETTLE + ENTER_DELAY;

                    assert_eq!(
                        inbox.tick(working(entered, false), &modes, &mut |_| true),
                        enter()
                    );
                    // An incomplete frame can show neither the draft nor an empty composer.
                    let after = working(entered + ANSWER_GRACE, empty);
                    assert_eq!(
                        inbox.tick(after, &modes, &mut |_| false),
                        settled(
                            INBOX_ID,
                            if empty {
                                InboxSettle::SENT
                            } else {
                                INBOX_UNCONFIRMED
                            }
                        ),
                        "{mode:?}, paste={bracketed_paste}, empty={empty}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_turn_of_claude_code_gets_one_enter_for_a_message() {
        use vapor_proto::ProviderKind::{Claude, Codex};
        let start = Instant::now();
        let seen = |after, working, at_empty_prompt| Observed {
            working,
            at_empty_prompt,
            ..quiet(start, after)
        };
        let tick = |inbox: &mut Inbox, seen: Observed| {
            let draft = !seen.at_empty_prompt;
            inbox.tick(seen, &TermModes::default(), &mut |_| draft)
        };
        let entered = |client| {
            let mut inbox = Inbox::new(Pace::default());
            let mut msg = message("msg/live", "Status?");
            msg.delivery_mode = vapor_proto::MessageDeliveryMode::UrgentInterrupt;
            inbox.offer(msg);
            inbox.suit(client);
            let typed = tick(&mut inbox, seen(Duration::ZERO, true, true));
            assert!(matches!(typed, InboxAction::Type(_)));
            assert_eq!(tick(&mut inbox, seen(ENTER_DELAY, true, false)), enter());
            inbox
        };
        // The draft is still there when the client had time to take it.
        let late = ENTER_DELAY + ANSWER_GRACE;
        assert_eq!(tick(&mut entered(Codex), seen(late, true, false)), enter());
        let settle_by = ENTER_DELAY + Pace::default().echo_grace() + Duration::from_secs(60);
        for (after, working, empty, then) in [
            // A client that stalled takes it at last.
            (late * 4, true, true, settled("msg/live", InboxSettle::SENT)),
            // The turn ends first, and so does the reason to wait.
            (late * 4, false, false, enter()),
            (
                settle_by,
                true,
                false,
                settled("msg/live", InboxSettle::LEFT_IN_EDITOR),
            ),
        ] {
            let mut inbox = entered(Claude);
            for wait in [late, late * 3] {
                assert_eq!(
                    tick(&mut inbox, seen(wait, true, false)),
                    InboxAction::Nothing
                );
            }
            assert_eq!(tick(&mut inbox, seen(after, working, empty)), then);
        }
    }

    #[test]
    fn btw_side_chat_is_prefixed_with_slash_btw_and_delivers_while_working() {
        let start = Instant::now();
        let mut inbox = Inbox::new(Pace::default());
        let mut msg = InboxMessage::simple("msg/btw-1", "Quick status check?");
        msg.delivery_mode = vapor_proto::MessageDeliveryMode::BtwSideChat;
        inbox.offer(msg);

        // A free working editor can take a side question on its first frame.
        let working_empty = |after: Duration| Observed {
            now: start + after,
            now_ms: INBOX_AT_MS + u64::try_from(after.as_millis()).unwrap(),
            at_empty_prompt: true,
            working: true,
            last_typed_ms: None,
            clear_to_submit: true,
        };
        let expected = "/btw Vapor: Quick status check?";
        assert_eq!(
            blind(&mut inbox, working_empty(Duration::ZERO)),
            InboxAction::Type(expected.as_bytes().to_vec())
        );

        let working_draft = Observed {
            at_empty_prompt: false,
            ..working_empty(ENTER_DELAY)
        };
        assert_eq!(
            inbox.tick(working_draft, &TermModes::default(), &mut |text| {
                assert_eq!(text, expected);
                true
            }),
            enter()
        );
        // After answer_grace, when the draft is gone, /btw settles SENT.
        assert_eq!(
            inbox.tick(
                working_empty(ENTER_DELAY + ANSWER_GRACE),
                &TermModes::default(),
                &mut |_| false
            ),
            settled("msg/btw-1", InboxSettle::SENT)
        );
    }

    /// An inbox that pressed Enter on a side question at `ENTER_DELAY`.
    fn asked_aside(client: vapor_proto::ProviderKind, start: Instant) -> Inbox {
        let mut inbox = Inbox::new(Pace::default());
        let mut msg = message("msg/btw", "Status?");
        msg.delivery_mode = vapor_proto::MessageDeliveryMode::BtwSideChat;
        inbox.offer(msg);
        inbox.suit(client);
        let mut step = |after, seen: fn(Instant, Duration) -> Observed| {
            let action = inbox.tick(seen(start, after), &TermModes::default(), &mut |_| true);
            assert!(matches!(action, InboxAction::Type(_)), "{action:?}");
            assert!(!inbox.owes_keyboard(drafted(start, after)));
            inbox.written(start + after);
        };
        step(Duration::ZERO, quiet);
        step(ENTER_DELAY, drafted);
        inbox
    }

    /// The same once the question shows in the side tab.
    fn answered_aside(client: vapor_proto::ProviderKind, start: Instant) -> Inbox {
        let mut inbox = asked_aside(client, start);
        assert!(!inbox.owes_keyboard(drafted(start, ENTER_DELAY)));
        inbox.confirm_btw(|_| true);
        assert!(!inbox.typing());
        inbox
    }

    // [sessions.open]
    #[test]
    fn codex_owes_main_the_keyboard_once_after_a_side_question() {
        use vapor_proto::ProviderKind::{Antigravity, Claude, Codex};
        let start = Instant::now();
        let soon = ENTER_DELAY + QUIET;
        let mut inbox = answered_aside(Codex, start);
        for _ in 0..2 {
            // Nothing was written yet, so the next frame asks again.
            assert!(inbox.owes_keyboard(drafted(start, soon)));
        }
        inbox.keyboard_settled();
        assert!(!inbox.owes_keyboard(drafted(start, soon)));
        for other in [Claude, Antigravity] {
            let mut inbox = asked_aside(other, start);
            let taken = blind(&mut inbox, quiet(start, soon));
            assert_eq!(taken, settled("msg/btw", InboxSettle::SENT));
            assert!(!inbox.owes_keyboard(drafted(start, soon)), "{other:?}");
        }
        // The question can scroll out of a small tab before Vapor reads it there.
        let mut inbox = asked_aside(Codex, start);
        let late = ENTER_DELAY + ANSWER_GRACE;
        let gave_up = inbox.tick(drafted(start, late), &TermModes::default(), &mut |_| false);
        assert_eq!(gave_up, settled("msg/btw", INBOX_UNCONFIRMED));
        assert!(inbox.owes_keyboard(drafted(start, late)));
    }

    // [sessions.open]
    #[test]
    fn a_side_tab_keeps_the_keyboard_when_the_person_or_the_session_moved_on() {
        let start = Instant::now();
        let ask = || answered_aside(vapor_proto::ProviderKind::Codex, start);
        let at = |after| drafted(start, ENTER_DELAY + after);
        let typed = |ms: u64| Observed {
            last_typed_ms: Some(INBOX_AT_MS + ms),
            ..at(QUIET)
        };
        // A key before the question is an older one. Any later one can belong to the tab.
        let mut inbox = answered_aside(vapor_proto::ProviderKind::Codex, start);
        let before = Observed {
            last_typed_ms: Some(INBOX_AT_MS - 100),
            ..at(QUIET)
        };
        assert!(inbox.owes_keyboard(before));
        assert!(!inbox.owes_keyboard(typed(20)));
        assert!(!inbox.owes_keyboard(at(QUIET)), "for good");
        for forget in [Inbox::client_replaced, Inbox::conversation_reset] {
            let mut inbox = ask();
            forget(&mut inbox);
            assert!(!inbox.owes_keyboard(at(QUIET)));
        }
        // Later on, a side tab with the keyboard is one the person opened.
        let mut inbox = ask();
        assert!(inbox.owes_keyboard(at(Duration::from_secs(29))));
        assert!(!inbox.owes_keyboard(at(Duration::from_secs(30))));
    }

    // [sessions.open]
    #[test]
    fn a_side_question_codex_refused_owes_nothing_once_main_stays_free() {
        let start = Instant::now();
        let ask = || answered_aside(vapor_proto::ProviderKind::Codex, start);
        let free = |after| quiet(start, ENTER_DELAY + after);
        let hidden = |after| drafted(start, ENTER_DELAY + after);
        // One free frame can come before the tab opens.
        let mut inbox = ask();
        assert!(!inbox.owes_keyboard(free(Duration::ZERO)));
        assert!(inbox.owes_keyboard(hidden(IDLE_SETTLE / 2)));
        assert!(!inbox.owes_keyboard(free(IDLE_SETTLE)));
        assert!(inbox.owes_keyboard(hidden(IDLE_SETTLE * 2)));
        // A question over Main's editor starts the wait again.
        let mut inbox = ask();
        let covered = Observed {
            clear_to_submit: false,
            ..free(IDLE_SETTLE / 2)
        };
        assert!(!inbox.owes_keyboard(free(Duration::ZERO)));
        assert!(inbox.owes_keyboard(covered));
        assert!(!inbox.owes_keyboard(free(IDLE_SETTLE)));
        assert!(inbox.owes_keyboard(hidden(IDLE_SETTLE * 2)));
    }
}

#[cfg(test)]
mod reviewed_selection_tests {
    use super::*;
    use vapor_proto::{ProviderKind, selection_effects::SelectionBinding};
    #[test]
    fn a_new_child_or_payer_cannot_inherit_a_reviewed_passage_while_ordinary_mail_remains_queued() {
        let binding = SelectionBinding {
            pid: std::process::id(),
            child_pid: 100,
            provider: ProviderKind::Codex,
            payer: "demo".into(),
        };
        for (child, payer) in [(101, "demo"), (100, "other")] {
            let mut inbox = Inbox::new(Pace::default());
            let mut selected = InboxMessage::simple("selection/receipt", "one passage");
            selected.selection_binding = Some(binding.clone());
            inbox.offer(selected);
            inbox.offer(InboxMessage::simple("ordinary", "another message"));
            inbox.verify_selection_recipient(100, ProviderKind::Codex, "demo");
            assert_eq!(inbox.waiting.len(), 2);
            inbox.verify_selection_recipient(child, ProviderKind::Codex, payer);
            assert_eq!(inbox.waiting.len(), 1);
            assert_eq!(inbox.waiting.front().unwrap().id, "ordinary");
            assert_eq!(
                inbox.settled.pop_front(),
                Some(("selection/receipt".into(), INBOX_REFUSED))
            );
        }
    }
}
