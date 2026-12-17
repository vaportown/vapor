// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! In-place PTY swap engine (`PtySessionRunner`) driving `portable-pty`,
//! `vapor-vt`, `vapor-core::InPlaceRotation`, and `vapor-providers`.

mod agy_opus;
mod availability;
mod limit_input;
use limit_input::LimitTurns;
mod delivery;
pub(crate) mod health;
use delivery::{DeliveryCheck, Notice as HandoffNotice};
mod program_status;
use program_status::ReportedStatuses;

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vapor_core::contracts::{
    OscStatus, PoolTransport, RotationEffect, RotationInput, RotationPhase, SpawnSpec,
};
use vapor_core::rotation::InPlaceRotation;
use vapor_core::typed_input::{self, TypedTextRefused};
use vapor_os::process::{WriterScan, tree_writer_scan};
use vapor_proto::missions::WorkClass;
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, AcquireLeaseRequest, ApprovalState, AttentionKind,
    ClaimResetResponse, ClaimResetStatus, HandoffBundle, HandoffReceipt, HostId, InboxMessage,
    LeaseToken, ModelTier, NativeSessionCopy, NativeSessionCopyOutcome, PoolEvent, ProviderKind,
    QueuedPrompt, SessionActivity, SessionDeliveryState, SessionId, SwapEpoch,
};
use vapor_providers::claude_auth::StatusLogin;
use vapor_providers::completed_turn::{
    CompletedTurn, codex_completed_turn, read_completed_turn, read_turn_tail,
};
use vapor_providers::conversation::is_root_codex_rollout_for_cwd;
use vapor_providers::interrupted::{
    ContinuationPolicy, DEFAULT_TAIL_BYTES, FailureKind, TurnFailure,
    antigravity_limit_still_current, antigravity_turn_failure, claude_session_failure,
    claude_turn_failure, codex_limit_still_current, codex_turn_failure, read_tail,
};
use vapor_providers::judge::{FollowupReviewResult, ReviewFailure, ReviewResult};
use vapor_providers::mission_routing::{self, ModelRoute};
use vapor_providers::{adapter_for, antigravity, claude, codex, stage};
use vapor_store::local_health::{LimitSignal, RecoveryKind, RecoveryOutcome};
use vapor_vt::screen::TerminalStatusEvent;
use vapor_vt::{
    AccountCopyQuestion, AntigravityState, ApprovalRequest, CAPABILITY_REPLY, ClaudeCodeState,
    CodexState, FolderQuestion, LimitedModel, ProgramStatus, ScreenClassification, StatusFrame,
    VtScreen, classify, classify_lines, claude_limited_model, encode_osc_7501, offers_paid_usage,
    read_account_copy_question_lines, read_approval_request_lines, read_folder_question_lines,
    shows_draft,
};

use crate::approvals::{
    APPROVAL_REDRAW_SETTLE, ApprovalFrame, ApprovalNotice, ApprovalSettings, Approver, LastScreen,
    MenuInput, SessionFacts, checked_out_branch,
};
use crate::autopilot::{
    AccountCopier, Continuation, ContinueAction, FailureRead, FolderAnswerer,
    INBOX_PERSON_QUIET_MS, Inbox, InboxAction, Observed, Pace, ScreenQuestion, Status,
    StatusTracker, TermModes,
};
use crate::followup::{AutoFollowup, FollowupAction, FollowupFrame, TurnRead, TurnSnapshot};
use crate::host_tty::{self, RawModeGuard, TermSize};
use crate::session_approval::{Policy as SessionPolicy, ReviewRoute, SessionApproval};
use crate::title::TitleWatch;

/// A judge's verdict and who gave it, or why nobody could.
/// What a judge decided about an approval request, and who decided it.
pub type JudgeResult = Result<(vapor_core::approval::Verdict, vapor_proto::ApprovalJudge), String>;
type JudgeFn = Arc<dyn Fn(&str) -> JudgeResult + Send + Sync>;

/// What a judge decided about following up after a completed turn, and who decided it.
pub type FollowupJudgeResult = Result<
    (
        vapor_core::followup::FollowupVerdict,
        vapor_proto::ApprovalJudge,
    ),
    String,
>;
type FollowupJudgeFn = Arc<dyn Fn(&str) -> FollowupJudgeResult + Send + Sync>;

const SCREEN_SCROLLBACK: usize = 256;
/// Prompt delivery waits, in steps of [`Pace::enter_delay`]: at most this long for typed text
/// to be drawn,
const PROMPT_DRAWN_STEPS: u32 = 20;
/// this long quiet before the text goes in,
const PROMPT_SETTLE_STEPS: u32 = 3;
/// this long when the client draws nothing at all in answer,
const PROMPT_NO_ECHO_STEPS: u32 = 7;
/// and this long after each Enter for the editor to empty.
const PROMPT_SENT_STEPS: u32 = 14;
/// A single extra Enter is possible only for a first, delayed Claude echo.
const PROMPT_ENTER_ATTEMPTS: u32 = 2;

/// How a prompt typed into a client fared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptDelivery {
    /// The editor emptied after this many presses of Enter.
    Sent {
        enters: u32,
    },
    /// The text is still in the editor after every press of Enter.
    LeftInEditor,
    /// No reliable redraw or recognized draft confirmed what Enter did.
    Unconfirmed,
    /// The person typed into the client while the prompt was going in; Enter was left to
    /// them.
    PersonTook {
        typed: bool,
    },
    Limited {
        reason: &'static str,
        entered: bool,
    },
    EditorChanged {
        typed: bool,
    },
    /// A menu or unfinished frame prevented typing the prompt or sending its Enter.
    Withheld {
        typed: bool,
    },
    /// The client answered Enter with a paid-usage choice.
    PaidAfterEnter,
    /// The typing rules refused the prompt, and nothing of it was typed.
    Refused(TypedTextRefused),
}

struct BlockedHandoff {
    since: Instant,
    kind: AttentionKind,
    message: String,
}

impl BlockedHandoff {
    fn note_skipped_prompts(&mut self, prompts: &[QueuedPrompt], first: usize) {
        if prompts.is_empty() {
            return;
        }
        let mut names = Vec::new();
        for (offset, prompt) in prompts.iter().take(4).enumerate() {
            let id = &prompt.id;
            let printable = !id.is_empty()
                && id.len() <= 40
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
            names.push(if printable {
                id.clone()
            } else {
                format!("#{}", first + offset)
            });
        }
        if prompts.len() > names.len() {
            names.push(format!("{} more", prompts.len() - names.len()));
        }
        self.message
            .push_str(&format!(". Skipped queued prompts {}", names.join(", ")));
    }
}

impl PromptDelivery {
    fn blocked(self, label: &str, paid_menu: bool) -> Option<BlockedHandoff> {
        let (kind, message) = match self {
            Self::Sent { .. } => return None,
            Self::PersonTook { typed: false } => (
                AttentionKind::Question,
                "you took over before the handoff was typed. Resume from its file in the terminal scrollback",
            ),
            Self::PersonTook { typed: true } => (
                AttentionKind::Question,
                "you took over the editor. Review the handoff in the terminal",
            ),
            Self::Refused(refused) => {
                return Some(BlockedHandoff {
                    since: Instant::now(),
                    kind: AttentionKind::Error,
                    message: format!(
                        "Continued on {label}: {refused}. Resume from the handoff file in the terminal scrollback"
                    ),
                });
            }
            Self::Limited { reason, .. } => {
                return Some(BlockedHandoff {
                    since: Instant::now(),
                    kind: AttentionKind::Limit,
                    message: format!(
                        "{reason} on {label}. Resume from the handoff file in the terminal scrollback when capacity is available"
                    ),
                });
            }
            Self::EditorChanged { typed: false } => (
                AttentionKind::Question,
                "the terminal is no longer at an empty prompt. Resume from the handoff file in its scrollback",
            ),
            Self::EditorChanged { typed: true } => (
                AttentionKind::Question,
                "the editor changed after the handoff was typed. Review the terminal before submitting",
            ),
            Self::Unconfirmed => (
                AttentionKind::Error,
                "open the terminal to check whether the handoff was submitted",
            ),
            Self::LeftInEditor => (AttentionKind::Error, "press Enter to send the handoff"),
            Self::Withheld { typed: false } if paid_menu => (
                AttentionKind::Permission,
                "review the paid usage choices in the terminal. The handoff has not been typed",
            ),
            Self::Withheld { typed: true } if paid_menu => (
                AttentionKind::Permission,
                "review the paid usage choices in the terminal. The handoff is typed and Enter was held back",
            ),
            Self::PaidAfterEnter => (
                AttentionKind::Permission,
                "the provider returned a paid usage choice. Review it in the terminal",
            ),
            Self::Withheld { typed: false } => (
                AttentionKind::Error,
                "the screen is still redrawing. Open the terminal to continue the handoff",
            ),
            Self::Withheld { typed: true } => (
                AttentionKind::Error,
                "the screen is still redrawing. Check the handoff in the terminal before submitting",
            ),
        };
        Some(BlockedHandoff {
            since: Instant::now(),
            kind,
            message: format!("Continued on {label}: {message}"),
        })
    }
}

const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Codex can close its rollout while drawing any limit, including the first
/// refusal. Keep the retry count across pieces of that redraw. A retry only
/// permits another observation, never a switch on a previous frame.
#[derive(Clone, Copy)]
struct WriterRecheck {
    next: Instant,
    misses: usize,
    generation: u64,
    screen: ScreenClassification,
}

impl WriterRecheck {
    const LAST_DELAY: Duration = Duration::from_millis(320);

    fn after_miss(
        misses: usize,
        quiet: Duration,
        generation: u64,
        screen: ScreenClassification,
    ) -> Option<Self> {
        let floor = match misses {
            0 => POLL_INTERVAL,
            1 => Duration::from_millis(160),
            2 => Self::LAST_DELAY,
            _ => return None,
        };
        Some(Self {
            next: Instant::now() + quiet.max(floor),
            misses: misses + 1,
            generation,
            screen,
        })
    }

    /// Once we have seen this writer, a partial record can neither prove
    /// progress nor justify discarding the log. Keep checking the same panel
    /// without requiring another terminal redraw. Back off while it is quiet.
    fn incomplete(
        misses: usize,
        quiet: Duration,
        generation: u64,
        screen: ScreenClassification,
    ) -> Self {
        Self::after_miss(misses, quiet, generation, screen).unwrap_or_else(|| Self {
            next: Instant::now()
                + Duration::from_secs(match misses {
                    3 => 1,
                    4 => 2,
                    5 => 5,
                    _ => 30,
                }),
            misses: misses.saturating_add(1),
            generation,
            screen,
        })
    }

    fn applies(self, now: Instant, generation: u64, screen: ScreenClassification) -> bool {
        self.generation == generation
            && (self.screen == screen
                || (screen == ScreenClassification::Codex(CodexState::Unknown)
                    && now.saturating_duration_since(self.next) < Self::LAST_DELAY))
    }
}

/// How long to wait, once the client has exited, for the reader to deliver the rest of
/// its output. The reader reaches the end of the output within milliseconds of the exit;
/// half a second leaves room for a loaded machine. The wait is bounded so that a session
/// ends even when its reader falls behind.
const EXIT_OUTPUT_WAIT: Duration = Duration::from_millis(500);

/// The bound on [`output_after_exit`] for this session. Tests shorten it.
fn exit_output_wait() -> Duration {
    #[cfg(all(test, unix))]
    if let Some(wait) = tests::EXIT_WAIT.with(std::cell::Cell::get) {
        return wait;
    }
    EXIT_OUTPUT_WAIT
}

/// Collects the output a client wrote before it exited that the reader has yet to
/// deliver. Returns the chunks, and whether the reader reached the end of the output
/// (`false` when the wait ran out first).
fn output_after_exit(rx: &mpsc::Receiver<PtyEvent>, wait: Duration) -> (Vec<Vec<u8>>, bool) {
    #[cfg(all(test, unix))]
    tests::WAITING_FOR_REST.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    let deadline = Instant::now() + wait;
    let mut chunks = Vec::new();
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(PtyEvent::Output(chunk)) => chunks.push(chunk),
            Ok(PtyEvent::Wake) => {}
            Ok(PtyEvent::Eof) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                return (chunks, true);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => return (chunks, false),
        }
    }
}
/// How often the interactive loop checks whether the host terminal was resized.
const RESIZE_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How long an attached replacement stays one row short before its size is put back.
/// Claude Code repaints its whole screen on each size it reads, but two resizes that land
/// together reach it as no change at all.
const REDRAW_NUDGE_GAP: Duration = Duration::from_millis(100);

/// Writer half of a child PTY, shared between the session loop and the host-input thread.
type SharedPtyWriter = Arc<Mutex<Box<dyn Write + Send>>>;

/// Reports the current host terminal size, or `None` when it is unknown.
pub type SizeSource = Arc<dyn Fn() -> Option<TermSize> + Send + Sync>;

/// Each observation belongs to the last input flushed to the child. A read
/// invalidates it before the bytes enter the queue, even if an earlier write
/// has stalled. A partial or failed write cannot make the counters equal.
#[derive(Default)]
struct InputProgress {
    read: AtomicU64,
    flushed: AtomicU64,
    /// Replies from the terminal cannot change the person's menu selection.
    selections_read: AtomicU64,
    selections_flushed: AtomicU64,
    /// An actual submitted draft starts a new turn even if the client
    /// refuses it without showing a spinner.
    submitted_selection: AtomicU64,
}

struct HostInput {
    bytes: Vec<u8>,
    from_person: bool,
}

impl InputProgress {
    fn observe(&self, bytes: impl AsRef<[u8]> + Into<Vec<u8>>) -> HostInput {
        let chunk = bytes.as_ref();
        let mut from_person = false;
        if !chunk.is_empty() {
            self.read.fetch_add(1, Ordering::SeqCst);
            from_person = !is_terminal_report(chunk);
            if from_person {
                self.selections_read.fetch_add(1, Ordering::SeqCst);
            }
        }
        HostInput {
            bytes: bytes.into(),
            from_person,
        }
    }
}

/// Only the reader publishes input. One worker drains the queue in order.
struct HostInputQueue {
    progress: Arc<InputProgress>,
    receiver: mpsc::Receiver<HostInput>,
}

impl HostInputQueue {
    fn read_from(
        source: impl FnOnce(&InputProgress, mpsc::Sender<HostInput>) + Send + 'static,
    ) -> Self {
        let (sender, receiver) = mpsc::channel();
        let progress = Arc::<InputProgress>::default();
        let reads = Arc::clone(&progress);
        std::thread::spawn(move || source(&reads, sender));
        Self { progress, receiver }
    }
}

/// Routes host keystrokes straight to whichever child PTY is active, so typing never waits
/// on the session loop's output poll, and remembers when a person last typed.
#[derive(Clone)]
struct InputRouter {
    target: Arc<Mutex<SharedPtyWriter>>,
    started: Instant,
    last_typed_ms: Arc<AtomicU64>,
    input: Arc<InputProgress>,
    /// Enters by which the person submitted a new turn ([`TurnKeys`]).
    enters: Arc<AtomicU64>,
    /// Submitted `/new` slash commands from the person.
    new_resets: Arc<AtomicU64>,
    /// Submitted `/clear` slash commands from the person.
    clear_resets: Arc<AtomicU64>,
    /// What the person's keys have drafted since the last submit.
    keys: Arc<Mutex<TurnKeys>>,
    /// Whether the screen last read is a limit screen or a limit picker, set by the loop.
    at_limit: Arc<std::sync::atomic::AtomicBool>,
}

/// Result of scanning a chunk of host keystrokes.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct TurnKeysRead {
    submits: u64,
    new_resets: u64,
    clear_resets: u64,
}

/// Reads the person's keys for the one thing the limit latch needs: whether an Enter
/// submits a new turn.
///
/// An Enter submits a new turn only when all three hold:
/// - the screen is not a limit screen or limit picker of either client (an Enter there
///   answers the picker, or does nothing);
/// - something was typed or pasted since the latch was set or the last submit, so a draft
///   exists (an Enter on an empty editor sends nothing);
/// - the Enter is not inside a bracketed paste (a newline in pasted text is part of the
///   draft).
///
/// Arrow keys, function keys, and other escape sequences draft nothing.
/// [`TurnKeys::escape`] after `ESC O`: one more byte ends the sequence.
const SS3: u8 = u8::MAX;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct TurnKeys {
    drafted: bool,
    in_paste: bool,
    /// Button and coordinates following the original X10 mouse prefix.
    mouse_bytes: u8,
    /// Bytes of an escape sequence read so far: 0 outside one.
    escape: u8,
    /// The CSI parameters read so far, to find the paste markers `200~` and `201~`.
    csi: [u8; 4],
    /// Single-line ASCII draft buffer for recognizing `/new` and `/clear` submits.
    line: [u8; 16],
    line_len: u8,
    line_dirty: bool,
}

impl TurnKeys {
    fn clear_line(&mut self) {
        self.line_len = 0;
        self.line_dirty = false;
    }

    fn push_line_byte(&mut self, b: u8) {
        if self.in_paste {
            self.line_dirty = true;
            return;
        }
        if self.line_dirty {
            return;
        }
        let len = usize::from(self.line_len);
        if len < self.line.len() {
            self.line[len] = b;
            self.line_len += 1;
        } else {
            self.line_dirty = true;
        }
    }

    fn classify_reset(&self) -> (u64, u64) {
        if self.line_dirty {
            return (0, 0);
        }
        let raw = &self.line[..usize::from(self.line_len)];
        let trimmed = raw
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .and_then(|start| {
                raw.iter()
                    .rposition(|b| !b.is_ascii_whitespace())
                    .map(|end| &raw[start..=end])
            })
            .unwrap_or(&[]);
        match trimmed {
            b"/new" => (1, 0),
            b"/clear" => (0, 1),
            _ => (0, 0),
        }
    }

    /// Reads `bytes` from the person and returns how many Enters submitted a turn
    /// or an in-place conversation reset (`/new` or `/clear`).
    fn read(&mut self, bytes: &[u8], at_limit: bool) -> TurnKeysRead {
        let mut out = TurnKeysRead::default();
        for &b in bytes {
            if self.mouse_bytes > 0 {
                self.mouse_bytes -= 1;
                continue;
            }
            match self.escape {
                0 => match b {
                    0x1b => self.escape = 1,
                    b'\r' | b'\n' if self.in_paste => {
                        self.drafted = true;
                        self.line_dirty = true;
                    }
                    b'\r' | b'\n' => {
                        if self.drafted && !at_limit {
                            out.submits += 1;
                            let (new_reset, clear_reset) = self.classify_reset();
                            out.new_resets += new_reset;
                            out.clear_resets += clear_reset;
                        }
                        self.drafted = false;
                        self.clear_line();
                    }
                    0x03 | 0x15 if !self.in_paste => {
                        self.drafted = false;
                        self.clear_line();
                    }
                    0x7f | 0x08 if !self.in_paste => {
                        if !self.line_dirty && self.line_len > 0 {
                            self.line_len -= 1;
                        }
                    }
                    0x20..=0x7e => {
                        self.drafted = true;
                        self.push_line_byte(b);
                    }
                    0x80..=0xff | b'\t' => {
                        self.drafted = true;
                        self.line_dirty = true;
                    }
                    _ => {
                        if self.line_len > 0 {
                            self.line_dirty = true;
                        }
                    }
                },
                1 => {
                    match b {
                        b'[' => self.escape = 2,
                        b'O' => self.escape = SS3,
                        // Pressing Esc to interrupt a turn and then typing `/new` or `/clear`
                        // arrives as `0x1b` followed by `/`: no CSI/SS3 sequence starts with `/`.
                        b'/' => {
                            self.escape = 0;
                            self.drafted = true;
                            self.push_line_byte(b);
                        }
                        _ => {
                            if self.line_len > 0 {
                                self.line_dirty = true;
                            }
                            self.escape = 0;
                        }
                    }
                    self.csi = [0; 4];
                }
                SS3 => {
                    if self.line_len > 0 {
                        self.line_dirty = true;
                    }
                    self.escape = 0;
                }
                _ => {
                    if (0x40..=0x7e).contains(&b) {
                        let params = &self.csi[..usize::from(self.escape - 2).min(4)];
                        if b == b'~' && params == b"200" {
                            self.in_paste = true;
                            self.line_dirty = true;
                        } else if b == b'~' && params == b"201" {
                            self.in_paste = false;
                        } else if b == b'M' && params.is_empty() && !self.in_paste {
                            self.mouse_bytes = 3;
                        } else if self.line_len > 0 {
                            self.line_dirty = true;
                        }
                        self.escape = 0;
                    } else {
                        let at = usize::from(self.escape - 2);
                        if at < self.csi.len() {
                            self.csi[at] = b;
                        }
                        self.escape = self.escape.saturating_add(1).min(SS3 - 1);
                    }
                }
            }
        }
        out
    }
}

/// Input before the first part of a question reached the terminal. A late
/// click can change the client's choice before the client redraws it.
#[derive(Clone, Copy)]
struct MenuSelection<'a> {
    router: &'a InputRouter,
    /// Input that reached the child before this frame.
    generation: u64,
    /// Keys already read before display cannot answer a new request.
    read: u64,
}

impl MenuSelection<'_> {
    fn current(self) -> bool {
        self.router.input.selections_read.load(Ordering::SeqCst) == self.generation
    }

    /// The worker may outlive the child. Keep only its input counters.
    fn while_current<P: Fn() -> bool>(self, pending: P) -> impl Fn() -> bool + use<P> {
        let input = Arc::clone(&self.router.input);
        let generation = self.generation;
        move || pending() && input.selections_read.load(Ordering::SeqCst) == generation
    }
}

impl InputRouter {
    #[cfg(test)]
    fn new(target: SharedPtyWriter) -> Self {
        Self::with_input(target, Arc::default())
    }

    fn with_input(target: SharedPtyWriter, input: Arc<InputProgress>) -> Self {
        Self {
            target: Arc::new(Mutex::new(target)),
            started: Instant::now(),
            last_typed_ms: Arc::new(AtomicU64::new(0)),
            input,
            enters: Arc::new(AtomicU64::new(0)),
            new_resets: Arc::new(AtomicU64::new(0)),
            clear_resets: Arc::new(AtomicU64::new(0)),
            keys: Arc::new(Mutex::new(TurnKeys::default())),
            at_limit: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Number of conversation-reset commands submitted by the person for `provider`.
    fn conversation_resets(&self, provider: ProviderKind) -> u64 {
        match provider {
            ProviderKind::Claude => self.clear_resets.load(Ordering::Relaxed),
            ProviderKind::Codex | ProviderKind::Antigravity => {
                self.new_resets.load(Ordering::Relaxed)
            }
        }
    }

    /// Records whether the screen just read is a limit screen or a limit picker.
    fn set_at_limit(&self, at_limit: bool) {
        self.at_limit.store(at_limit, Ordering::Relaxed);
    }

    /// A frame or automated send can retire only the draft it observed. A
    /// keystroke arriving after that observation belongs to the next draft.
    fn forget_draft_at(&self, generation: u64) {
        if let Ok(mut keys) = self.keys.lock()
            && self.input_current(generation)
        {
            keys.drafted = false;
            keys.clear_line();
        }
    }

    /// A return to the editor confirms that the preceding Escape dismissed
    /// the menu. Do not consume the first byte of the next draft as Alt.
    fn menu_dismissed(&self, generation: u64) {
        if let Ok(mut keys) = self.keys.lock()
            && self.input_current(generation)
            && keys.escape == 1
            && !keys.in_paste
        {
            keys.escape = 0;
        }
    }

    /// Whether the person has typed text or pasted lines since the last submitted turn.
    fn has_draft(&self) -> bool {
        self.keys.lock().is_ok_and(|keys| keys.drafted)
    }

    /// Antigravity leaves its live editor under the refusal. The client can
    /// read keys before painting them, even a paste marker without its body.
    fn can_leave_limit(&self, provider: ProviderKind) -> bool {
        provider != ProviderKind::Antigravity
            || self
                .keys
                .lock()
                .is_ok_and(|keys| !keys.drafted && !keys.in_paste)
    }

    #[cfg(test)]
    fn forward(&self, bytes: &[u8]) {
        self.forward_observed(self.input.observe(bytes));
    }

    fn forward_observed(&self, input: HostInput) {
        let bytes = input.bytes.as_slice();
        if bytes.is_empty() {
            return;
        }
        let mut submitted = false;
        if input.from_person {
            let elapsed = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
            self.last_typed_ms.store(elapsed.max(1), Ordering::Relaxed);
            if let Ok(mut keys) = self.keys.lock() {
                let read = keys.read(bytes, self.at_limit.load(Ordering::Relaxed));
                submitted = read.submits > 0 && matches!(bytes.last(), Some(b'\r' | b'\n'));
                self.enters.fetch_add(read.submits, Ordering::Relaxed);
                if read.new_resets > 0 {
                    self.new_resets
                        .fetch_add(read.new_resets, Ordering::Relaxed);
                }
                if read.clear_resets > 0 {
                    self.clear_resets
                        .fetch_add(read.clear_resets, Ordering::Relaxed);
                }
            }
        }
        let Ok(target) = self.target.lock().map(|t| Arc::clone(&t)) else {
            return;
        };
        if let Ok(mut writer) = target.lock()
            && writer.write_all(bytes).is_ok()
            && writer.flush().is_ok()
        {
            if input.from_person {
                // The single input writer publishes the submission first.
                // The PTY reader verifies delivery and the previous screen.
                if submitted {
                    let next = self.input.selections_flushed.load(Ordering::SeqCst) + 1;
                    self.input.submitted_selection.store(next, Ordering::SeqCst);
                }
                self.input.selections_flushed.fetch_add(1, Ordering::SeqCst);
            }
            self.input.flushed.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn input_generation(&self) -> u64 {
        self.input.flushed.load(Ordering::SeqCst)
    }

    fn input_current(&self, observed: u64) -> bool {
        self.input.read.load(Ordering::SeqCst) == observed
    }

    fn selection(&self) -> MenuSelection<'_> {
        MenuSelection {
            router: self,
            generation: self.input.selections_flushed.load(Ordering::SeqCst),
            read: self.input.selections_read.load(Ordering::SeqCst),
        }
    }

    /// How many times a person has pressed Enter in the session.
    fn enters(&self) -> u64 {
        self.enters.load(Ordering::Relaxed)
    }

    /// Time since a person last typed into the session, or `None` if they never have.
    fn since_last_typed(&self) -> Option<Duration> {
        let at = self.last_typed_ms.load(Ordering::Relaxed);
        if at == 0 {
            return None;
        }
        let now = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Some(Duration::from_millis(now.saturating_sub(at)))
    }
}

/// Whether `bytes` Vapor sends to submit a turn hold its Enter.
fn submits(bytes: &[u8]) -> bool {
    bytes.iter().any(|&b| b == b'\r' || b == b'\n')
}

/// Returns `true` when `bytes` holds only replies a terminal generates by itself: answers
/// to capability queries (`DA`, `XTVERSION`, kitty keyboard, `DECRPM`, cursor position,
/// colour and `OSC 7501` replies) and focus events. A mouse report in the same read
/// belongs to the person and can move the selected choice without drafting text.
fn is_terminal_report(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != 0x1B || i + 1 >= bytes.len() {
            return false;
        }
        match bytes[i + 1] {
            b'[' => {
                let params_start = i + 2;
                let mut j = params_start;
                while j < bytes.len() && (0x20..=0x3F).contains(&bytes[j]) {
                    j += 1;
                }
                let Some(&final_byte) = bytes.get(j) else {
                    return false;
                };
                let params = &bytes[params_start..j];
                let is_report = match final_byte {
                    // Focus in/out carry no parameters.
                    b'I' | b'O' => params.is_empty(),
                    // Device attributes, cursor position, mode reports, window reports.
                    b'c' | b'R' | b'y' | b't' | b'n' => true,
                    // Kitty keyboard flags reply.
                    b'u' => params.first() == Some(&b'?'),
                    _ => false,
                };
                if !is_report {
                    return false;
                }
                i = j + 1;
            }
            b']' | b'P' | b'_' => {
                // String sequences end with BEL or ST (`ESC \`).
                let mut j = i + 2;
                let mut end = None;
                while j < bytes.len() {
                    if bytes[j] == 0x07 {
                        end = Some(j + 1);
                        break;
                    }
                    if bytes[j] == 0x1B && bytes.get(j + 1) == Some(&b'\\') {
                        end = Some(j + 2);
                        break;
                    }
                    j += 1;
                }
                let Some(end) = end else {
                    return false;
                };
                i = end;
            }
            _ => return false,
        }
    }
    true
}

/// Optional hook to customize a `SpawnSpec` before launching a child process
/// (e.g., for deterministic test harnesses overriding the binary per account).
pub type SpawnCustomizer = Arc<dyn Fn(&AccountRecord, SpawnSpec) -> SpawnSpec + Send + Sync>;

/// Optional callback invoked whenever an in-place swap commits a `HandoffReceipt`.
pub type HandoffCallback = Arc<dyn Fn(&HandoffReceipt) + Send + Sync>;

/// Optional callback invoked whenever the session emits a lifecycle `PoolEvent`.
pub type EventCallback = Arc<dyn Fn(PoolEvent) + Send + Sync>;

/// Optional callback invoked to attempt inline earned-reset redemption on a limited account.
pub type ClaimResetCallback =
    Arc<dyn Fn(&AccountRecord) -> Option<ClaimResetResponse> + Send + Sync>;

/// Optional callback invoked when launch-time verification observes a signed-out Claude harness.
pub type ClaudeSignedOutCallback = Arc<dyn Fn(&AccountId) + Send + Sync>;

#[cfg(test)]
type ClaudeAuthCheck = Arc<dyn Fn(&AccountRecord) -> Option<bool> + Send + Sync>;

/// Optional callback invoked right after the initial child PTY spawns (`pid`, `session_id`, `account_id`).
/// Told the wrapper's pid, its session, the leased account and, when known, the client's
/// own conversation id, at the first launch and after every account switch.
pub type SpawnCallback = Arc<dyn Fn(u32, &SessionId, &AccountId, Option<&str>) + Send + Sync>;

type ActiveSpawnCallback =
    Arc<dyn Fn(u32, &SessionId, &AccountId, ProviderKind, Option<&str>) + Send + Sync>;

/// A Claude conversation the first launch resumes instead of typing a prompt, last written
/// under `account`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeConversation {
    pub id: String,
    pub account: AccountId,
}

/// Keep credentials out of the serializable SpawnSpec. Only the client
/// process receives them. A new client must never inherit a parent link.
#[derive(Default)]
struct ClientIdentity<'a> {
    session: &'a str,
    token: Option<vapor_os::secrets::Zeroizing<String>>,
    link: Option<vapor_os::secrets::Zeroizing<String>>,
}

impl ClientIdentity<'_> {
    fn apply(self, cmd: &mut CommandBuilder) {
        cmd.env(SESSION_ID_ENV, self.session);
        cmd.env_remove(crate::client::session_access::LINK_ENV);
        if let Some(link) = self.link {
            cmd.env(crate::client::session_access::LINK_ENV, link.as_str());
        }
        if let Some(token) = self.token {
            // Clients that filter *TOKEN* names can pass the alias instead.
            for name in crate::client::SESSION_CREDENTIAL_ENVS {
                cmd.env(name, token.as_str());
            }
        }
    }
}

/// Tells a client whether its wrapper types the lines the daemon holds for the
/// session. `vapor land` reads it: a wrapper from before the session inbox sets
/// nothing, and a landing registered under one would message nobody. A wrapper
/// that types none sets it empty, in place of any it inherited.
pub const SESSION_LINES_ENV: &str = "VAPOR_SESSION_LINES";

fn mark_session_lines(spec: &mut SpawnSpec, types: bool) {
    spec.env.retain(|(k, _)| k != SESSION_LINES_ENV);
    let value = if types { "1" } else { "" };
    spec.env.push((SESSION_LINES_ENV.into(), value.into()));
}

/// The session token the daemon issued for this session, once the wrapper holds one.
pub type SessionTokenSource = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Configuration for a `PtySessionRunner` invocation.
#[derive(Debug, Clone)]
pub struct RunnerConfig {
    pub provider: ProviderKind,
    pub tier: ModelTier,
    pub session_id: SessionId,
    pub host_id: HostId,
    pub cwd: String,
    pub model: Option<String>,
    pub mission_class: Option<WorkClass>,
    pub launch_orders: Option<vapor_core::mission_routing::MissionRoutingPreferences>,
    pub mission_run_id: Option<String>,
    /// Only the authenticated host context can mark this pass private.
    pub private_mailbox: bool,
    pub spare_capacity: bool,
    pub extra_args: Vec<String>,
    pub initial_prompt: Option<String>,
    /// Resume this conversation at the first launch (Claude only).
    pub resume: Option<ResumeConversation>,
    pub handoff_dir: PathBuf,
    pub rows: u16,
    pub cols: u16,
    pub admission_timeout: Duration,
    pub lease_ttl_secs: u64,
    pub allow_model_fallback: bool,
    pub allow_cross_provider: bool,
    /// Start on the explicitly selected provider. Later swaps follow rotation policy.
    pub pin_initial_provider: bool,
    pub initial_queued_prompts: Vec<QueuedPrompt>,
    /// Answer the child's `OSC 7501 ; ?` capability query on the terminal's behalf. Set when
    /// the host terminal is not Rex, so provider CLIs still report blocked/working/idle and
    /// Vapor can supervise them without guessing from the screen.
    pub answer_status_query: bool,
    /// Answer the question a client asks at launch about working in the session's own
    /// folder. Never answers for another folder, or once a person has typed.
    pub auto_approve_folder: bool,
    /// Retype a turn that ended in a transient failure (an overloaded or unreachable API).
    pub auto_continue: bool,
    /// Inspect finished turns under `--approvals auto` and follow up when reasonable
    /// requested work remains.
    pub auto_followup: bool,
    /// Give each client the primer, the short note on working in a Vapor session.
    pub primer: bool,
    /// How the client's requests for permission are handled, and who judges them.
    pub approvals: ApprovalSettings,
    /// Request the provider reviewer for launches authorized to use native Auto Review.
    pub native_auto_review: bool,
    /// How long a failed turn waits before it is retried, and how often.
    pub continue_policy: ContinuationPolicy,
    /// How long supervision waits at each step. Shorten only for mock clients.
    pub pace: Pace,
}

impl RunnerConfig {
    fn defaults_to_auto_review(&self) -> bool {
        !self.private_mailbox
            && self.native_auto_review
            && self.approvals.mode == crate::approvals::ApprovalMode::Auto
    }

    pub(crate) fn wants_approval_hook(&self) -> bool {
        self.defaults_to_auto_review()
            && (crate::approvals::hook_defaults(self.provider, &self.extra_args).is_some()
                || self.mission_run_id.is_some())
    }

    fn permits_judge_prewarm(&self) -> bool {
        !self.private_mailbox && self.approvals.mode != crate::approvals::ApprovalMode::Off
    }

    /// Creates a sensible default configuration for `provider` in `cwd`.
    pub fn new(provider: ProviderKind, cwd: impl Into<String>) -> Self {
        let pid = std::process::id();
        let now = now_secs();
        let host = std::env::var("HOSTNAME")
            .or_else(|_| std::env::var("HOST"))
            .unwrap_or_else(|_| "local".to_string());
        let handoff_dir = default_handoff_dir();

        Self {
            provider,
            tier: ModelTier::Frontier,
            session_id: SessionId(format!("vapor-{pid}-{now}")),
            host_id: HostId(host),
            cwd: cwd.into(),
            model: None,
            mission_class: None,
            launch_orders: None,
            mission_run_id: None,
            private_mailbox: false,
            spare_capacity: false,
            extra_args: Vec::new(),
            initial_prompt: None,
            resume: None,
            handoff_dir,
            rows: 24,
            cols: 80,
            admission_timeout: Duration::from_secs(15),
            lease_ttl_secs: 300,
            allow_model_fallback: true,
            allow_cross_provider: true,
            pin_initial_provider: false,
            initial_queued_prompts: Vec::new(),
            answer_status_query: false,
            auto_approve_folder: true,
            auto_continue: true,
            auto_followup: true,
            primer: true,
            approvals: ApprovalSettings::default(),
            native_auto_review: false,
            continue_policy: ContinuationPolicy::default(),
            pace: Pace::default(),
        }
    }
}

/// Summary returned when a `PtySessionRunner` finishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionOutcome {
    pub active_provider: ProviderKind,
    pub swap_epoch: SwapEpoch,
    pub active_account_id: AccountId,
    pub exit_code: i32,
    pub handoff_receipts: Vec<HandoffReceipt>,
}

enum PtyEvent {
    Output(Vec<u8>),
    /// Wakes the session loop immediately when an off-thread approval verdict arrives.
    Wake,
    Eof,
}

/// The last complete screen that could prove that the client moved on.
/// Compare the parsed menu across complete observations. A digest can
/// only invalidate an interrupted observation, never establish a match.
struct ApprovalProgress {
    class: ScreenClassification,
    menu: Option<ApprovalRequest>,
    since: Instant,
    reread: bool,
    epoch: u64,
    digest: u64,
}

/// Snapshot of a native `OSC 7501` progress event: screen epoch, monotonic sequence number,
/// and wall-clock time. Including `seq` ensures change detection across `CheckOriginalBeforeStop`
/// cannot collide within a single wall-clock tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NativeProgress {
    screen_epoch: u64,
    seq: u64,
    at: SystemTime,
}

struct LivePty {
    cwd: String,
    agy: Option<agy_opus::Client>,
    session_access: Option<crate::client::session_access::Active>,
    trail_source: Option<crate::trail::NativeSource>,
    /// Native conversation tracking and metadata indexing do not require a billing identity.
    conversation_source: Option<crate::trail::NativeSource>,
    /// The client's own conversation id, when it is known at launch.
    native_id: Option<String>,
    master: Box<dyn MasterPty + Send>,
    writer: SharedPtyWriter,
    child: Box<dyn Child + Send + Sync>,
    rx: mpsc::Receiver<PtyEvent>,
    wake_tx: mpsc::Sender<PtyEvent>,
    /// The reader counts each completed read before publishing its bytes.
    /// A read held between the OS and the channel also invalidates a swap.
    reads: Arc<AtomicU64>,
    absorbed_reads: u64,
    /// Set once the PTY reader thread has delivered `PtyEvent::Eof` (for instance inside
    /// `pump()` or `CheckOriginalBeforeStop`), because `wake_tx` keeps the channel
    /// connected after the reader thread exits.
    eof_seen: bool,
    screen: VtScreen,
    account: AccountRecord,
    provider: ProviderKind,
    /// Input modes the client has switched on, which decide how keys must be encoded.
    modes: TermModes,
    started: Instant,
    started_at: SystemTime,
    last_output: Instant,
    /// When the visible text last changed. A client may write frames that change nothing
    /// many times a second, as Codex does under an MCP tool approval: its output never
    /// goes quiet, but its screen does.
    last_change: Instant,
    approval_progress: Option<ApprovalProgress>,
    /// A digest of the visible text, to tell when it changed.
    screen_digest: u64,
    /// The screen epoch at which `screen_digest` was last computed.
    digest_epoch: u64,
    /// Whether this client has started reporting native status.
    native_status: bool,
    /// Status frames can arrive without changing a terminal cell.
    report_epoch: u64,
    /// Monotonic counter for individual native status reports.
    progress_seq: u64,
    /// Screen epoch, sequence, and time of the last native turn or non-modal-dialog block.
    /// A redraw can renew screen evidence, and a later failure can renew a transcript.
    native_progress: Option<NativeProgress>,
    /// Screen epoch, sequence, and time of Claude Code's top-level untyped modal-dialog
    /// `blocked` (`dialog open`) report, which accompanies Claude's own limit menu without
    /// invalidating `LimitDialog`.
    native_dialog_progress: Option<NativeProgress>,
    reported: Option<ReportedStatuses>,
    /// A full reset withdrew screen-based questions since the last supervision pass.
    screen_reset: bool,
    /// A failed handoff remains actionable across idle reports and partial redraws.
    blocked_handoff: Option<BlockedHandoff>,
    /// Enters Vapor has written to this client.
    enters_written: std::cell::Cell<u64>,
    /// Answers Claude Code's questions about a conversation another account started.
    copier: AccountCopier,
    /// Looks for the conversation the client made when it copied one to this account.
    copy_watch: Option<CopyWatch>,
    /// The conversations the profile held for this folder at launch, for a launch that
    /// resumes one: the copy is the one that was not there.
    known_conversations: Option<std::collections::BTreeSet<String>>,
    /// Finds the login the copier may answer for, once the client asks about a copy.
    login_lookup: Option<LoginLookup>,
    /// The conversation Vapor placed in this harness's profile for this launch to resume,
    /// so a launch the switch passes over can take it back.
    placement: Option<claude::Placement>,
    /// The Claude conversation this launch's command line resumes or forks: the one the
    /// client's copy question is about.
    resumed: Option<String>,
    /// This launch forks `resumed` under its own id (`native_id`).
    forks: bool,
    /// When a client shrunk by [`LivePty::force_redraw`] gets its size back.
    redraw_restore: Option<Instant>,
    /// When the client's copy question was first on screen.
    copy_asked_at: Option<Instant>,
    choice_audit: crate::launch_choice::Tracker,
    /// How this child handles permission prompts, fixed at launch.
    review_route: ReviewRoute,
}

/// Whether a person typed while the client's copy question was on screen: since `asked`,
/// given that they last typed `typed_ago` before `now`.
fn copy_typed_over(asked: Option<Instant>, typed_ago: Option<Duration>, now: Instant) -> bool {
    match (asked, typed_ago) {
        (Some(asked), Some(ago)) => ago < now.saturating_duration_since(asked),
        _ => false,
    }
}

/// How long after the copy its new conversation is looked for ([`Pace::copy_watch_every`]
/// says how often).
const COPY_WATCH_FOR: Duration = Duration::from_secs(600);

/// The search for the conversation Claude Code made when it copied `original` to this
/// account's profile.
struct CopyWatch {
    found: bool,
    since: SystemTime,
    next: Instant,
    original: String,
    known: std::collections::BTreeSet<String>,
    profile: PathBuf,
    until: Instant,
}

impl CopyWatch {
    /// Starts looking for the copy of `original` the client was asked at `at` to make in
    /// `profile`, which held `known` before it started. With nothing to look in, the copy
    /// is recorded at once without its id.
    fn new(
        original: String,
        profile: Option<PathBuf>,
        known: Option<std::collections::BTreeSet<String>>,
        at: SystemTime,
        now: Instant,
    ) -> Self {
        let (profile, known, until) = match (profile, known) {
            (Some(profile), Some(known)) => (profile, known, now + COPY_WATCH_FOR),
            _ => (PathBuf::new(), Default::default(), now),
        };
        Self {
            profile,
            original,
            known,
            // A file system that keeps whole seconds can date the copy before Enter.
            since: at.checked_sub(Duration::from_secs(2)).unwrap_or(at),
            until,
            next: now,
            found: false,
        }
    }

    /// Looks for the copy, at most once every `every`. Answers once: the original and the
    /// copy's id when it is found, or the original alone when the watch gives up.
    fn poll(
        &mut self,
        now: Instant,
        cwd: &str,
        every: Duration,
    ) -> Option<(String, Option<String>)> {
        if self.found {
            return None;
        }
        if now >= self.until {
            self.found = true;
            return Some((self.original.clone(), None));
        }
        if now < self.next {
            return None;
        }
        self.next = now + every;
        let copy = claude::find_copied_conversation(
            &self.profile,
            cwd,
            &self.original,
            &self.known,
            self.since,
        )?;
        self.found = true;
        Some((self.original.clone(), Some(copy)))
    }
}

impl LivePty {
    fn spawn(
        spec: &SpawnSpec,
        account: AccountRecord,
        provider: ProviderKind,
        size: TermSize,
        identity: ClientIdentity<'_>,
        mission_run_id: Option<&str>,
        observe_native: bool,
    ) -> Result<Self, String> {
        let TermSize { rows, cols } = size;
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: rows.max(1),
                cols: cols.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("failed to open PTY pair: {e}"))?;

        let mut cmd = CommandBuilder::new(&spec.program);
        let index_metadata = vapor_providers::trail::executable_path().is_ok();
        let collect = (index_metadata
            || mission_run_id.is_some()
            || (observe_native && provider == ProviderKind::Codex))
            && (crate::trail::local_subscription(spec, provider)
                || (mission_run_id.is_some() && provider == ProviderKind::Antigravity));
        // Every Claude launch gets a conversation id it can be resumed by, unless its
        // command line already names one.
        let named = (provider == ProviderKind::Claude)
            .then(|| vapor_providers::claude::named_conversation(&spec.argv))
            .flatten();
        let explicit_id = if provider == ProviderKind::Claude && named.is_none() {
            let options: Vec<_> =
                crate::trail::launch_options_without_vapor_flags(provider, &spec.argv)
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
            vapor_providers::trail::new_claude_id(&options)
        } else {
            None
        };
        if let Some(id) = &explicit_id {
            cmd.args(["--session-id", id]);
        }
        cmd.args(&spec.argv);
        cmd.cwd(&spec.cwd);
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        cmd.env("VAPOR_ACCOUNT_ID", &account.id.0);
        identity.apply(&mut cmd);
        // Only Vapor speaks for this pane. The clients and the programs they
        // launch run inside its PTY and must not be able to replace its record.
        cmd.env_remove("OSC7577_TOKEN");

        // The first refusal can already be on disk when spawn returns.
        let started_at = SystemTime::now();
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("failed to spawn `{}`: {e}", spec.program))?;

        // Drop the slave handle in the parent so master reads receive EOF when child exits.
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("failed to clone PTY reader: {e}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("failed to take PTY writer: {e}"))?;

        let (tx, rx) = mpsc::channel();
        let wake_tx = tx.clone();
        let reads = Arc::new(AtomicU64::new(0));
        let reader_progress = Arc::clone(&reads);
        #[cfg(all(test, unix))]
        let gate = tests::READER_GATE.with(|gate| gate.borrow_mut().take());
        std::thread::spawn(move || {
            struct EofOnDrop(Option<mpsc::Sender<PtyEvent>>);
            impl Drop for EofOnDrop {
                fn drop(&mut self) {
                    if let Some(tx) = self.0.take() {
                        let _ = tx.send(PtyEvent::Eof);
                    }
                }
            }
            let _eof_guard = EofOnDrop(Some(tx.clone()));
            let mut buf = [0u8; 4096];
            loop {
                let read = reader.read(&mut buf);
                // Count EOF and errors too. The consumer cannot acknowledge either
                // as a complete screen, even before the EOF event reaches it.
                reader_progress.fetch_add(1, Ordering::Release);
                // A test holds what the reader read until the session waits for it.
                #[cfg(all(test, unix))]
                if let Some(gate) = &gate {
                    let _ = gate.recv();
                }
                match read {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send(PtyEvent::Output(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        let native_id = explicit_id.clone().or(named);
        let trail_source = if collect {
            child
                .process_id()
                .zip(account.config_dir.as_ref())
                .and_then(|(pid, profile)| {
                    Some(crate::trail::NativeSource {
                        harness: account.id.0.clone(),
                        mission_run_id: mission_run_id.map(str::to_owned),
                        bin: spec.program.clone(),
                        profile_key: vapor_providers::trail::profile_key(Path::new(profile))?,
                        kind: provider,
                        profile: PathBuf::from(profile),
                        cwd: spec.cwd.clone(),
                        explicit_id,
                        pid,
                    })
                })
        } else {
            None
        };
        let conversation_source = (provider == ProviderKind::Codex || index_metadata)
            .then(|| {
                let profile = match provider {
                    ProviderKind::Antigravity => agy_brain_dir(&account)
                        .and_then(|brain| brain.parent().map(Path::to_path_buf)),
                    _ => provider_config_dir(&account, provider),
                };
                child
                    .process_id()
                    .zip(profile)
                    .map(|(pid, profile)| crate::trail::NativeSource {
                        harness: account.id.0.clone(),
                        mission_run_id: mission_run_id.map(str::to_owned),
                        bin: spec.program.clone(),
                        profile_key: vapor_providers::trail::profile_key(&profile)
                            .unwrap_or_default(),
                        kind: provider,
                        profile,
                        cwd: spec.cwd.clone(),
                        explicit_id: native_id.clone(),
                        pid,
                    })
            })
            .flatten();
        Ok(Self {
            cwd: spec.cwd.clone(),
            agy: (provider == ProviderKind::Antigravity).then(|| agy_opus::Client::new(spec)),
            session_access: None,
            native_id,
            trail_source,
            conversation_source,
            master: pair.master,
            writer: Arc::new(Mutex::new(writer)),
            child,
            rx,
            wake_tx,
            reads,
            absorbed_reads: 0,
            eof_seen: false,
            screen: VtScreen::new(
                usize::from(rows.max(1)),
                usize::from(cols.max(1)),
                SCREEN_SCROLLBACK,
            ),
            account,
            provider,
            modes: TermModes::default(),
            started: Instant::now(),
            started_at,
            last_output: Instant::now(),
            last_change: Instant::now(),
            approval_progress: None,
            screen_digest: 0,
            digest_epoch: 0,
            native_status: false,
            report_epoch: 0,
            progress_seq: 0,
            native_progress: None,
            native_dialog_progress: None,
            reported: None,
            screen_reset: false,
            blocked_handoff: None,
            enters_written: std::cell::Cell::new(0),
            copier: AccountCopier::new(false, None, Instant::now(), Pace::default()),
            copy_watch: None,
            known_conversations: None,
            login_lookup: None,
            placement: None,
            redraw_restore: None,
            resumed: None,
            forks: false,
            copy_asked_at: None,
            choice_audit: Default::default(),
            review_route: ReviewRoute::Terminal,
        })
    }

    fn approval_wait(&mut self, approver: &mut Approver, now: Instant) -> Duration {
        let normal = approver.poll_timeout(now, POLL_INTERVAL);
        // A new menu can arrive between the settle time and the next
        // regular poll. Wake once to reread the work or idle screen.
        // Only a fresh, complete observation can confirm progress.
        if approver.tracks_menu_input()
            && let Some(progress) = self.approval_progress.as_mut()
            && std::mem::take(&mut progress.reread)
        {
            let elapsed = now.saturating_duration_since(progress.since);
            return normal.min(APPROVAL_REDRAW_SETTLE.saturating_sub(elapsed));
        }
        normal
    }

    /// Count progress only while it is visible. A synchronized
    /// redraw can leave the grid unchanged for a long time before showing it.
    fn approval_frame<'a>(&mut self, view: &'a ScreenView, now: Instant) -> ApprovalFrame<'a> {
        if !self.screen.frame_complete()
            || !self.screen.drawn_since_resize()
            || !self.output_current()
        {
            // During a synchronized update the terminal keeps showing the
            // previous frame. Preserve its age only if that grid was on
            // screen at the start. On close, compare the full menu or the
            // client's work state again. A split cursor control can also
            // leave a grid unchanged outside synchronized updates.
            // spec[impl approval-request.reread]
            if self.approval_progress.as_ref().is_some_and(|frame| {
                match self.screen.synchronized_since() {
                    Some(epoch) => frame.epoch != epoch,
                    None => frame.digest != self.screen_digest,
                }
            }) {
                self.approval_progress = None;
            }
            return ApprovalFrame::Incomplete;
        }
        let previous = self.approval_progress.take();
        if view.folder_question.is_some()
            || view.model_change
            || view.person_question()
            || view.account_copy.is_some()
            || is_limit_state(view.classification).is_some()
        {
            return ApprovalFrame::OtherDialog;
        }
        let menu = view.approval.is_some();
        if !menu && !view.at_empty_prompt && !at_work(view.classification) {
            // Measure absence from the first visible clear, even when a
            // synchronized redraw changed the grid much earlier.
            return ApprovalFrame::Missing(Duration::ZERO);
        }
        // A status counter outside the menu must not restart the
        // timer. A changed action, selection, or choice must restart it.
        let mut progress = previous
            .filter(|frame| {
                frame.menu == view.approval && (menu || frame.class == view.classification)
            })
            .unwrap_or_else(|| ApprovalProgress {
                class: view.classification,
                menu: view.approval.clone(),
                since: now,
                reread: false,
                epoch: self.screen.screen_epoch(),
                digest: self.screen_digest,
            });
        let visible_for = now.saturating_duration_since(progress.since);
        progress.reread = !menu && visible_for < APPROVAL_REDRAW_SETTLE;
        progress.epoch = self.screen.screen_epoch();
        progress.digest = self.screen_digest;
        self.approval_progress = Some(progress);
        if let Some(request) = &view.approval {
            ApprovalFrame::Visible(request, visible_for)
        } else if visible_for >= APPROVAL_REDRAW_SETTLE {
            ApprovalFrame::Progress
        } else {
            ApprovalFrame::SettlingProgress(visible_for)
        }
    }

    // spec[impl health.review.outcomes]
    fn start_review_clock(
        &self,
        health: &health::Health,
        approver: &Approver,
        records: &[vapor_proto::ApprovalRecord],
    ) {
        // Count the time a replacement spent settling, but only if that
        // exact menu opened a review. Keep the judge's deadline separate.
        if health.enabled()
            && let Some(frame) = &self.approval_progress
            && frame.menu.is_some()
        {
            for record in records {
                if record.state == ApprovalState::Reviewing {
                    health.review_started(
                        &record.approval_id,
                        approver.effective_mode(),
                        frame.since,
                    );
                }
            }
        }
    }

    fn observe_launch_choice(&mut self, gate: &SessionApproval, view: &ScreenView, input: u64) {
        if self.screen.frame_complete() && self.screen.drawn_since_resize() {
            self.choice_audit.observe(
                gate.audit.as_ref(),
                view.folder_question.as_ref(),
                view.account_copy.as_ref(),
                view.at_empty_prompt || at_work(view.classification),
                self.last_change,
                input,
            );
        }
    }

    fn send_launch_key(
        &mut self,
        key: &[u8],
        selection: Option<MenuSelection<'_>>,
    ) -> io::Result<bool> {
        let result = self.send_keys_if(key, || selection.is_none_or(MenuSelection::current));
        if key == b"\r" {
            self.choice_audit
                .entered(&result, selection.map_or(0, |seen| seen.generation));
        }
        result
    }

    fn answer_folder(
        &mut self,
        now: Instant,
        answerer: &mut FolderAnswerer,
        question: Option<&FolderQuestion>,
        selection: Option<MenuSelection<'_>>,
    ) {
        if let Some(key) = answerer.observe(
            now,
            question,
            now.duration_since(self.last_output),
            selection.is_some_and(|seen| seen.generation != 0 || !seen.current()),
            &self.modes,
        ) && !matches!(self.send_launch_key(key, selection), Ok(true))
        {
            answerer.key_withheld();
        }
    }

    /// A person may have typed into an earlier client. Only input while the
    /// copy question is on screen leaves it to them.
    fn answer_copy(
        &mut self,
        now: Instant,
        question: Option<&AccountCopyQuestion>,
        selection: Option<MenuSelection<'_>>,
    ) {
        if question.is_some() && self.copy_asked_at.is_none() {
            self.copy_asked_at = Some(now);
        }
        let typed_ago = selection.and_then(|seen| seen.router.since_last_typed());
        let person_typed = selection.is_some_and(|seen| !seen.current())
            || copy_typed_over(self.copy_asked_at, typed_ago, now);
        // The login is looked up once the client asks, so a launch the client never asks
        // about costs nothing. Until the lookup ends the copier waits.
        if let Some(lookup) = self.login_lookup.as_mut() {
            if question.is_some() && !lookup.started() {
                lookup.start(now);
                self.copier.await_login();
            }
            if let Some(login) = lookup.poll(now) {
                self.copier.learn_login(login);
                self.login_lookup = None;
            }
        }
        if let Some(key) = self.copier.observe(
            now,
            question,
            now.duration_since(self.last_output),
            person_typed,
            &self.modes,
        ) && let Some(question) = question
            && !matches!(self.send_launch_key(key, selection), Ok(true))
        {
            self.copier.key_withheld(question.stage);
        }
    }

    /// Once the client copied a conversation to this account, looks for the copy's id.
    /// Returns the copied conversation's id and the copy's when the copy is found: from
    /// then on the copy is the conversation this client continues. Returns the copied
    /// conversation's id alone, once, when the copy cannot be looked for or was not found
    /// in time.
    /// Answers once, when the copy is found or the watch gives up: the original, the
    /// copy's id, and whether the session continues on the copy. A fork continues on the
    /// fork Vapor named, so a copy under another id is recorded and not followed.
    fn find_copy(
        &mut self,
        now: Instant,
        cwd: &str,
        every: Duration,
    ) -> Option<(String, Option<String>, bool)> {
        if self.copy_watch.is_none()
            && let Some(at) = self.copier.copied_at()
            && let Some(original) = self.resumed.clone()
        {
            self.copy_watch = Some(CopyWatch::new(
                original,
                provider_config_dir(&self.account, ProviderKind::Claude),
                self.known_conversations.take(),
                at,
                now,
            ));
        }
        let (original, copy) = self.copy_watch.as_mut()?.poll(now, cwd, every)?;
        let follows = copy
            .as_ref()
            .is_some_and(|copy| !self.forks || self.native_id.as_ref() == Some(copy));
        if follows {
            self.native_id.clone_from(&copy);
        }
        Some((original, copy, follows))
    }

    /// Takes in a chunk of the client's output: the screen model, its input modes, and its
    /// status reports. With `answer_query` the status-protocol capability query is answered
    /// on the terminal's behalf. Returns whether the chunk reported or cleared a status.
    fn absorb(&mut self, chunk: &[u8], answer_query: bool) -> bool {
        self.absorbed_reads = self.absorbed_reads.wrapping_add(1);
        self.last_output = Instant::now();
        self.modes.feed(chunk);
        let mut reported = false;
        let watching = self.agy.as_ref().is_some_and(agy_opus::Client::watching);
        for &byte in chunk {
            // One PTY read can include the working frame and the subsequent
            // clear. Observe it before a cursor move can erase the evidence.
            if watching
                && matches!(byte, 0x1b | b'\r' | 8)
                && let Some(client) = &mut self.agy
            {
                client.observe(&self.screen);
            }
            let Some(event) = self.screen.feed_byte_with_status(byte) else {
                continue;
            };
            match event {
                TerminalStatusEvent::Frame(StatusFrame::Query) => {
                    if answer_query {
                        let _ = self.write_bytes(CAPABILITY_REPLY.as_bytes());
                    }
                }
                TerminalStatusEvent::Frame(StatusFrame::Report(report)) => {
                    reported = true;
                    self.native_status = true;
                    if self.provider == ProviderKind::Claude
                        && program_status::is_modal_dialog_report(&report)
                    {
                        self.progress_seq = self.progress_seq.wrapping_add(1);
                        self.native_dialog_progress = Some(NativeProgress {
                            screen_epoch: self.screen.screen_epoch(),
                            seq: self.progress_seq,
                            at: SystemTime::now(),
                        });
                    } else if matches!(
                        report.state,
                        ProgramStatus::Working | ProgramStatus::Blocked
                    ) {
                        self.progress_seq = self.progress_seq.wrapping_add(1);
                        self.native_progress = Some(NativeProgress {
                            screen_epoch: self.screen.screen_epoch(),
                            seq: self.progress_seq,
                            at: SystemTime::now(),
                        });
                    }
                    self.reported.get_or_insert_default().update(report);
                }
                TerminalStatusEvent::Frame(StatusFrame::Clear { id }) => {
                    reported = true;
                    self.native_status = true;
                    self.reported.get_or_insert_default().clear(id.as_deref());
                }
                TerminalStatusEvent::ShellPrompt | TerminalStatusEvent::FullReset => {
                    // This forwarded marker also cleared any status the wrapper wrote for a
                    // blocked handoff. Its caller can reassert that independently owned hold.
                    reported |= self.blocked_handoff.is_some();
                    self.screen_reset |= matches!(event, TerminalStatusEvent::FullReset);
                    if let Some(records) = &mut self.reported {
                        if matches!(event, TerminalStatusEvent::FullReset) {
                            records.clear(None);
                        } else {
                            records.shell_prompt();
                        }
                        reported = true;
                    }
                }
            }
        }
        if watching && let Some(client) = &mut self.agy {
            client.observe(&self.screen);
        }
        if reported {
            self.report_epoch = self.report_epoch.wrapping_add(1);
        }
        let epoch = self.screen.screen_epoch();
        if epoch != self.digest_epoch {
            self.digest_epoch = epoch;
            let digest = {
                use std::hash::{Hash as _, Hasher as _};
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                self.screen.grid().hash(&mut hasher);
                hasher.finish()
            };
            if digest != self.screen_digest {
                self.screen_digest = digest;
                self.last_change = self.last_output;
            }
        }
        reported
    }

    fn supervision_status(&mut self, view: &ScreenView) -> Option<Status> {
        let reported = self.reported.as_ref().map(ReportedStatuses::current);
        if let Some(blocked) = &self.blocked_handoff {
            let screen_status = screen_status(view.classification);
            let working = reported
                .as_ref()
                .or(screen_status.as_ref())
                .is_some_and(|s| s.activity == SessionActivity::Working);
            if self.last_output > blocked.since
                && self.screen.frame_complete()
                && self.screen.drawn_since_resize()
                && working
                && view.dialog.is_none()
                && is_limit_state(view.classification).is_none()
                && !offers_paid_usage(&self.screen)
                && !shows_draft(to_vt_provider(self.provider), &self.screen)
            {
                self.blocked_handoff = None;
                return reported.or(screen_status);
            }
            return Some(Status::needs_you(blocked.kind, blocked.message.clone()));
        }
        reported.or_else(|| {
            if self.native_status {
                None
            } else {
                screen_status(view.classification)
            }
        })
    }

    fn pending_question(&self, view: &ScreenView, answering: bool) -> Option<ScreenQuestion> {
        // A live answer panel takes priority over a delivery warning.
        // Keep the saved handoff available after the question clears.
        if view.person_question() {
            Some(ScreenQuestion::Answer)
        } else if self.blocked_handoff.is_some() || answering {
            None
        } else if view.model_change {
            Some(ScreenQuestion::Permission(
                "This model is unavailable. Review the change in the Codex terminal.",
            ))
        } else if view.folder_question.is_some() {
            Some(ScreenQuestion::Permission(
                "Asking whether to work in this folder",
            ))
        } else if view.account_copy.is_some() {
            Some(ScreenQuestion::Permission(
                "Asking whether to copy this conversation from another account",
            ))
        } else if !self.native_status && view.command_prompt() && view.approval.is_none() {
            // A clipped menu can identify the question without establishing
            // the action. Keep its wait out of the client's cached activity.
            Some(ScreenQuestion::Permission("Waiting to approve a command"))
        } else {
            None
        }
    }

    // spec[impl notification.needs-you.withdrawn]
    // spec[impl approval-request.review-not-needs-you]
    fn sync_permission<W: Write>(
        &self,
        tracker: &mut StatusTracker,
        question: Option<ScreenQuestion>,
        approval: Option<ApprovalNotice>,
        host_out: &mut W,
        last: &mut Option<TerminalNotice>,
    ) -> Result<(), String> {
        let drawn = self.screen.frame_complete() && self.screen.drawn_since_resize();
        if let Some(blocked) = &self.blocked_handoff
            && question != Some(ScreenQuestion::Answer)
        {
            // A live question temporarily outranks the unsent handoff. A
            // permission menu cannot resolve it, nor can a partial redraw.
            tracker.sync_permission(None, None, drawn);
            if drawn && matches!(last, Some(TerminalNotice::Question(_))) {
                emit_osc_force(host_out, ProgramStatus::Blocked, &blocked.message, last)?;
            }
            return Ok(());
        }
        let approval = if question == Some(ScreenQuestion::Answer) {
            None
        } else {
            approval
        };
        tracker.sync_permission(question, approval, drawn);
        if self.native_status {
            return Ok(());
        }
        if let Some(question) = question
            && approval.is_none()
        {
            let notice = TerminalNotice::Question(question.message());
            if *last != Some(notice) && tracker.hold_kind() == Some(question.kind()) {
                emit_osc_force(host_out, ProgramStatus::Blocked, question.message(), last)?;
                *last = Some(notice);
            }
        } else if matches!(
            last,
            Some(TerminalNotice::Approval | TerminalNotice::Question(_))
        ) && tracker.hold_kind().is_none()
            && (drawn || approval == Some(ApprovalNotice::Reviewing))
        {
            // A replacement can be under review before the client draws any
            // activity. Close our old notice once on the terminal as well.
            emit_osc(host_out, ProgramStatus::Working, "", last)?;
        }
        Ok(())
    }

    /// Sends keys on the person's behalf, unless the client's screen offers a choice that
    /// would move the account onto paid usage ([`offers_paid_usage`]): then nothing is sent
    /// and the answer is `false`. Every automated key goes through here.
    ///
    /// A frame part-way drawn is not read, so nothing is sent then either.
    ///
    /// Keys sent here never count as submitting a turn: answers to a folder question or an
    /// approval prompt are not turns. A turn Vapor submits goes through [`Self::send_turn`].
    fn send_keys_if(&self, bytes: &[u8], allowed: impl FnOnce() -> bool) -> io::Result<bool> {
        self.send_keys_or_defer(bytes, allowed, || {})
    }

    fn send_approval_key(
        &self,
        key: &[u8],
        allowed: impl FnOnce() -> bool,
        approver: &mut Approver,
    ) {
        // Retry only a key withheld for unread output. A failed write may
        // already have sent Enter to the client.
        let Some(deadline) = approver.key_deadline() else {
            return;
        };
        if let Ok(true) = self.send_keys_or_defer(
            key,
            || allowed() && Instant::now() < deadline,
            || approver.key_deferred_for_output(),
        ) {
            approver.key_written(Instant::now());
        }
    }

    fn send_keys_or_defer(
        &self,
        bytes: &[u8],
        allowed: impl FnOnce() -> bool,
        unread_output: impl FnOnce(),
    ) -> io::Result<bool> {
        #[cfg(test)]
        if let Some(failed) = key_hooks::KEYS_FAIL.with(|path| path.borrow().clone()) {
            let _ = std::fs::write(failed, b"");
            return Err(io::Error::other("the test fails every key write"));
        }
        if !self.screen.frame_complete()
            || !self.screen.drawn_since_resize()
            || offers_paid_usage(&self.screen)
            || vapor_vt::client_dialog_lines(
                to_vt_provider(self.provider),
                &self.screen.visible_lines(),
            ) == Some(vapor_vt::ClientDialog::Question)
        {
            return Ok(false);
        }
        // A completed read can precede its channel notification. Check it
        // under the writer lock, after the caller's input and policy guards.
        if !self.write_bytes_if(bytes, || {
            if !allowed() || self.eof_seen {
                return false;
            }
            if !self.output_current() {
                unread_output();
                return false;
            }
            true
        })? {
            return Ok(false);
        }
        #[cfg(test)]
        if let Some(written) = key_hooks::KEYS_WRITTEN.with(|path| path.borrow().clone()) {
            let _ = std::fs::write(written, b"");
        }
        Ok(true)
    }

    /// Sends keys that type and submit a turn on the person's behalf (a handoff, a
    /// continue sentence, a queued message), as [`Self::send_keys_if`] does. An Enter among
    /// them that is written counts as a submitted turn for the limit latch.
    fn send_turn(&self, bytes: &[u8], router: &InputRouter, observed: u64) -> io::Result<bool> {
        self.send_turn_while(bytes, router, observed, || true)
    }

    fn send_turn_while(
        &self,
        bytes: &[u8],
        router: &InputRouter,
        observed: u64,
        current: impl FnOnce() -> bool,
    ) -> io::Result<bool> {
        let sent = self.send_turn_if(bytes, || {
            !router.has_draft() && current() && router.input_current(observed)
        })?;
        if sent {
            router.forget_draft_at(observed);
        }
        Ok(sent)
    }

    fn send_turn_if(&self, bytes: &[u8], allowed: impl FnOnce() -> bool) -> io::Result<bool> {
        let sent = self.send_keys_if(bytes, allowed)?;
        if sent && submits(bytes) {
            self.enters_written.set(self.enters_written.get() + 1);
        }
        Ok(sent)
    }

    /// Sends the one key that brings Claude's limit menu closer to its choice to wait
    /// here, read from the screen as it stands, and returns the key's step. This is the one
    /// key Vapor sends while a paid choice is on screen: the menu is read first, the key
    /// only moves the pointer toward the wait choice, and Enter goes only when the pointer
    /// is on it.
    fn step_to_limit_wait(
        &self,
        router: &InputRouter,
        input_generation: u64,
    ) -> io::Result<Option<vapor_vt::FolderStep>> {
        if self.provider != ProviderKind::Claude
            || !self.limit_frame_current(ScreenClassification::ClaudeCode(
                ClaudeCodeState::LimitDialog,
            ))
        {
            return Ok(None);
        }
        let Some(menu) = vapor_vt::read_claude_limit_menu(&self.screen) else {
            return Ok(None);
        };
        let step = menu.step_to_wait();
        self.write_bytes_if(self.modes.key_for(step), || {
            self.output_current() && router.input_current(input_generation)
        })
        .map(|sent| sent.then_some(step))
    }

    fn write_bytes(&self, bytes: &[u8]) -> io::Result<()> {
        self.write_bytes_if(bytes, || true).map(|_| ())
    }

    fn write_bytes_if(&self, bytes: &[u8], allowed: impl FnOnce() -> bool) -> io::Result<bool> {
        let mut writer = self
            .writer
            .lock()
            .map_err(|_| io::Error::other("PTY writer lock poisoned"))?;
        // The input forwarder takes the same writer lock. Recheck reads
        // after acquiring it, including input waiting in the host queue.
        if !allowed() {
            return Ok(false);
        }
        writer.write_all(bytes)?;
        writer.flush()?;
        Ok(true)
    }

    /// A retry belongs only to the draft we just typed. Clients wrap or clip long
    /// pastes, so compare the visible text of the recognized composer.
    fn shows_prompt(&self, prompt: &str) -> bool {
        vapor_vt::prompt_echo(to_vt_provider(self.provider), &self.screen, prompt).is_some()
    }

    fn native_activity(&self) -> SessionActivity {
        self.reported
            .as_ref()
            .map_or(SessionActivity::Idle, |reports| reports.current().activity)
    }

    // spec[impl session.rotation.at-limit]
    fn limit_activity_allows(&self, cls: ScreenClassification) -> bool {
        if self.provider == ProviderKind::Claude
            && matches!(
                cls,
                ScreenClassification::ClaudeCode(ClaudeCodeState::LimitDialog)
            )
        {
            self.reported
                .as_ref()
                .is_none_or(ReportedStatuses::allows_limit_dialog)
        } else {
            self.native_activity() == SessionActivity::Idle
        }
    }

    fn limit_frame_current(&self, cls: ScreenClassification) -> bool {
        let epoch = self.screen.screen_epoch();
        let work_stale = self
            .native_progress
            .is_some_and(|p| p.screen_epoch == epoch);
        let is_claude_limit_dialog = self.provider == ProviderKind::Claude
            && matches!(
                cls,
                ScreenClassification::ClaudeCode(ClaudeCodeState::LimitDialog)
            );
        let dialog_stale = !is_claude_limit_dialog
            && self
                .native_dialog_progress
                .is_some_and(|p| p.screen_epoch == epoch);
        !work_stale && !dialog_stale && self.limit_activity_allows(cls)
    }

    fn transcript_limit_current(&self, at_ms: u64) -> bool {
        self.native_activity() == SessionActivity::Idle
            && self.native_progress.is_none_or(|p| at_ms > unix_ms(p.at))
            && self
                .native_dialog_progress
                .is_none_or(|p| at_ms > unix_ms(p.at))
    }

    fn delivery_refusal(&self, typed: bool, entered: bool) -> Option<PromptDelivery> {
        if !self.screen.drawn_since_resize() || !self.screen.frame_complete() {
            return None;
        }
        if offers_paid_usage(&self.screen) {
            return Some(if entered {
                PromptDelivery::PaidAfterEnter
            } else {
                PromptDelivery::Withheld { typed }
            });
        }
        if let Some(reason) = is_limit_state(classify(to_vt_provider(self.provider), &self.screen))
        {
            return Some(PromptDelivery::Limited { reason, entered });
        }
        let view = ScreenView::read(self);
        let native = self.native_activity();
        (native == SessionActivity::NeedsYou
            || (!entered && (native == SessionActivity::Working || at_work(view.classification)))
            || (!typed && shows_draft(to_vt_provider(self.provider), &self.screen))
            || view.approval.is_some()
            || view.folder_question.is_some()
            || view.account_copy.is_some()
            || view.dialog.is_some())
        .then_some(if entered {
            PromptDelivery::Unconfirmed
        } else {
            PromptDelivery::EditorChanged { typed }
        })
    }

    /// Consume frames the PTY reader queued while this thread was descheduled.
    /// Returning to an empty queue is part of deciding it is safe to type. Bound
    /// this pass so a client flooding the terminal cannot stall the input guard.
    fn drain_before_key<W: Write>(
        &mut self,
        host: &mut W,
        answer_query: bool,
    ) -> Result<bool, String> {
        self.drain_while(host, answer_query, |_| true)
    }

    /// Stop at the first conflicting complete frame. An empty editor
    /// queued behind a question cannot authorize the old handoff.
    fn drain_while<W: Write>(
        &mut self,
        host: &mut W,
        answer_query: bool,
        accept: impl Fn(&Self) -> bool,
    ) -> Result<bool, String> {
        for _ in 0..128 {
            if !accept(self) {
                return Ok(false);
            }
            match self.rx.try_recv() {
                Ok(PtyEvent::Output(chunk)) => {
                    host.write_all(&chunk)
                        .and_then(|()| host.flush())
                        .map_err(|e| format!("failed to write host output: {e}"))?;
                    self.absorb(&chunk, answer_query);
                }
                Ok(PtyEvent::Wake) => {}
                Ok(PtyEvent::Eof) | Err(mpsc::TryRecvError::Disconnected) => {
                    self.eof_seen = true;
                    return Ok(false);
                }
                Err(mpsc::TryRecvError::Empty) => return Ok(!self.eof_seen),
            }
        }
        Ok(false)
    }

    fn output_current(&self) -> bool {
        !self.eof_seen && self.reads.load(Ordering::Acquire) == self.absorbed_reads
    }

    /// Recheck the private replacement before the last look at the original.
    /// A busy report, a later dialog or an exit can invalidate an empty frame.
    fn ready_for_swap(&mut self) -> Result<bool, String> {
        Ok(self.drain_before_key(&mut io::sink(), true)?
            && ScreenView::read(self).at_empty_prompt
            && self.delivery_refusal(false, false).is_none())
    }

    /// Types `line` into the client and sends it.
    ///
    /// The text goes in first, as the client expects typed-in text (one bracketed paste when
    /// it asked for those), and Enter only once the client has drawn it. Text and Enter in
    /// one burst read as a paste to Claude Code, which keeps the Enter as part of the text:
    /// the prompt then sits in the editor, unsent. A late first echo can require a
    /// separate Enter. A repaint of a draft that was already visible cannot.
    ///
    /// Everything the client draws meanwhile goes to `host_out`.
    ///
    /// The typing rules are applied before anything else happens: a prompt they refuse is
    /// answered [`PromptDelivery::Refused`] with nothing written to the client.
    fn deliver_prompt<W: Write>(
        &mut self,
        line: &str,
        host_out: &mut W,
        pace: &Pace,
        answer_query: bool,
        watch: &mut health::RecoveryWatch,
        person_typed: impl Fn() -> bool,
    ) -> Result<PromptDelivery, String> {
        let collapsed = match typed_input::typed_line(line, self.modes.bracketed_paste) {
            Ok(checked) => checked,
            Err(refused) => return Ok(PromptDelivery::Refused(refused)),
        };
        let step = pace.enter_delay.max(Duration::from_millis(1));
        let provider = to_vt_provider(self.provider);
        // A client can open a dialog just after its first empty prompt. Let it settle, so
        // the text goes to the editor and not to a menu drawn a moment later. Codex can
        // draw the welcome screen in between two complete editor frames. Wait through
        // an unknown frame within the same deadline, without typing into it.
        let settle_from = Instant::now();
        let ready = |pty: &LivePty| {
            if pty.delivery_refusal(false, false).is_some() {
                return true;
            }
            if !pty.screen.frame_complete()
                || !pty.screen.drawn_since_resize()
                || !pty.output_current()
            {
                return false;
            }
            let state = classify(provider, &pty.screen);
            let now = Instant::now();
            now.duration_since(settle_from) >= step * PROMPT_SETTLE_STEPS
                && now.duration_since(pty.last_change) >= step * PROMPT_SETTLE_STEPS
                && (is_admitted_state(state) || person_typed())
        };
        let draw_window = step * PROMPT_DRAWN_STEPS;
        let mut settled = self.pump(host_out, answer_query, draw_window, ready)?;
        if !settled && !self.eof_seen && !person_typed() {
            // The first welcome redraw can outlast the ordinary draw window.
            // No bytes have been written. Allow one longer wait, yielding
            // immediately to input. There is never a second paste.
            watch.note(RecoveryOutcome::Retrying, Instant::now());
            settled = self.pump(host_out, answer_query, draw_window * 2, |pty| {
                person_typed() || ready(pty)
            })?;
        }
        if person_typed() {
            return Ok(PromptDelivery::PersonTook { typed: false });
        }
        let caught_up = self.drain_while(host_out, answer_query, |pty| {
            pty.delivery_refusal(false, false).is_none()
        })?;
        if let Some(refusal) = self.delivery_refusal(false, false) {
            return Ok(refusal);
        }
        if !settled || !caught_up {
            return Ok(PromptDelivery::Withheld { typed: false });
        }
        let typed_at = Instant::now();
        // Title and focus traffic can continue indefinitely on a settled
        // editor. A redraw, changed status or different input mode invalidates
        // the no-echo exception even if the editor appears empty again.
        let status_before = self.report_epoch;
        let paste_before = self.modes.bracketed_paste;
        if !is_admitted_state(classify(provider, &self.screen)) {
            return Ok(PromptDelivery::EditorChanged { typed: false });
        }
        // A welcome redraw can change bracketed paste after admission.
        let typed = match self.modes.typed_text(&collapsed) {
            Ok(bytes) => bytes,
            Err(refused) => return Ok(PromptDelivery::Refused(refused)),
        };
        let empty_epoch = self.screen.screen_epoch();
        let unchanged = |pty: &LivePty| {
            pty.screen.screen_epoch() == empty_epoch
                && pty.report_epoch == status_before
                && pty.modes.bracketed_paste == paste_before
        };
        if !self
            .send_keys_if(&typed, || !person_typed())
            .map_err(|e| format!("failed to write prompt to PTY: {e}"))?
        {
            if person_typed() {
                return Ok(PromptDelivery::PersonTook { typed: false });
            }
            return Ok(PromptDelivery::Withheld { typed: false });
        }

        // Wait for the text to be drawn: some output since typing, then a quiet moment.
        let drawn = self.pump(host_out, answer_query, step * PROMPT_DRAWN_STEPS, |pty| {
            if pty.delivery_refusal(true, false).is_some() {
                return true;
            }
            let now = Instant::now();
            let quiet = now.duration_since(pty.last_change) >= step;
            if !quiet
                || !pty.output_current()
                || !pty.screen.frame_complete()
                || !pty.screen.drawn_since_resize()
                || now.duration_since(typed_at) < step
            {
                return false;
            }
            if unchanged(pty) {
                return now.duration_since(typed_at) >= step * PROMPT_NO_ECHO_STEPS;
            }
            // Codex can paint its logo and an empty editor after taking
            // the paste. Neither is an echo. Wait for the draft within this
            // deadline, without pasting twice or submitting a blank editor.
            pty.provider != ProviderKind::Codex
                || person_typed()
                || shows_draft(provider, &pty.screen)
        })?;

        let mut status_at_enter = self.report_epoch;
        for attempt in 1..=PROMPT_ENTER_ATTEMPTS {
            if person_typed() {
                return Ok(PromptDelivery::PersonTook { typed: true });
            }
            let caught_up = self.drain_while(host_out, answer_query, |pty| {
                pty.delivery_refusal(true, attempt > 1).is_none()
            })?;
            if let Some(refusal) = self.delivery_refusal(true, attempt > 1) {
                return Ok(refusal);
            }
            if attempt > 1 && self.report_epoch != status_at_enter {
                return Ok(PromptDelivery::Unconfirmed);
            }
            status_at_enter = self.report_epoch;
            if !drawn
                || !caught_up
                || !self.screen.frame_complete()
                || !self.screen.drawn_since_resize()
            {
                return Ok(PromptDelivery::Withheld { typed: true });
            }
            // A client can defer echoing until its first read. Only its original,
            // unchanged empty editor can take that first Enter without showing the draft.
            let unchanged_editor = attempt == 1
                && unchanged(self)
                && is_admitted_state(classify(provider, &self.screen));
            if !unchanged_editor && !self.shows_prompt(&collapsed) {
                return Ok(PromptDelivery::EditorChanged { typed: true });
            }
            if !self
                .send_turn_if(b"\r", || {
                    (attempt == 1 || self.may_retry_first_echo()) && !person_typed()
                })
                .map_err(|e| format!("failed to send prompt to PTY: {e}"))?
            {
                if person_typed() {
                    return Ok(PromptDelivery::PersonTook { typed: true });
                }
                return Ok(if attempt == 1 {
                    PromptDelivery::Withheld { typed: true }
                } else {
                    PromptDelivery::Unconfirmed
                });
            }
            let before_enter = self.screen.screen_epoch();
            let mut saw_our_draft = self.shows_prompt(&collapsed);
            let mut accepted = false;
            self.pump(host_out, answer_query, step * PROMPT_SENT_STEPS, |pty| {
                if (pty.screen.screen_epoch() == before_enter
                    && pty.report_epoch == status_at_enter)
                    || !pty.screen.frame_complete()
                    || !pty.screen.drawn_since_resize()
                {
                    return false;
                }
                if pty.delivery_refusal(true, true).is_some() {
                    return true;
                }
                let state = classify(provider, &pty.screen);
                // The native reporter can acknowledge a submission while the
                // old editor is visible. It had to be idle before that Enter.
                accepted = pty.native_activity() == SessionActivity::Working
                    || osc_status_for_screen(state) == Some(ProgramStatus::Working)
                    || (saw_our_draft && is_admitted_state(state));
                saw_our_draft |= pty.shows_prompt(&collapsed);
                accepted
            })?;
            if let Some(refusal) = self.delivery_refusal(true, true) {
                return Ok(refusal);
            }
            if accepted {
                return Ok(PromptDelivery::Sent { enters: attempt });
            }
            // A repaint, including a full clear, can arrive after an accepted
            // request. Only a previously empty editor's first echo can justify
            // retrying, and any new log or status vetoes that key.
            if self.report_epoch != status_at_enter
                || self.screen.screen_epoch() == before_enter
                || !self.shows_prompt(&collapsed)
                || !self.may_retry_first_echo()
                || (attempt == 1 && !unchanged_editor)
            {
                return Ok(PromptDelivery::Unconfirmed);
            }
        }
        if person_typed() {
            return Ok(PromptDelivery::PersonTook { typed: true });
        }
        Ok(PromptDelivery::LeftInEditor)
    }

    /// Passes the client's output to `host_out` until `done` holds or `limit` passes.
    /// Returns whether `done` held.
    fn pump<W: Write>(
        &mut self,
        host_out: &mut W,
        answer_query: bool,
        limit: Duration,
        mut done: impl FnMut(&Self) -> bool,
    ) -> Result<bool, String> {
        let deadline = Instant::now() + limit;
        loop {
            if done(self) {
                return Ok(true);
            }
            if self.eof_seen {
                return Ok(false);
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(false);
            }
            match self
                .rx
                .recv_timeout(deadline.saturating_duration_since(now).min(POLL_INTERVAL))
            {
                Ok(PtyEvent::Output(chunk)) => {
                    host_out
                        .write_all(&chunk)
                        .and_then(|()| host_out.flush())
                        .map_err(|e| format!("failed to write host output: {e}"))?;
                    self.absorb(&chunk, answer_query);
                }
                Ok(PtyEvent::Wake) => {}
                Ok(PtyEvent::Eof) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.eof_seen = true;
                    return Ok(done(self));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }

    /// Draws the client's screen, as the session has read it (characters only, without
    /// colours, until the client redraws them), over whatever the host
    /// terminal shows. A replacement is started detached and draws its first frames before
    /// it is attached; without this the host keeps the old client's screen, and the
    /// replacement's later updates, drawn as changes to a screen the host never showed,
    /// land among the old client's rows.
    fn paint_screen<W: Write>(&self, host_out: &mut W) -> io::Result<()> {
        let lines = self.screen.visible_lines();
        // Scroll the old client's rows up into the host's scrollback first: not every
        // terminal keeps what an erase of the screen removes.
        let mut frame = format!(
            "\x1b[0m\x1b[{rows};1H{scroll}\x1b[2J\x1b[?7l",
            rows = lines.len().max(1),
            scroll = "\n".repeat(lines.len()),
        );
        // Each row at its own position with wrapping off, so a row wider on the host than
        // in the screen model (a wide character) cannot push the rows under it down.
        for (row, line) in lines.iter().enumerate() {
            frame.push_str(&format!("\x1b[{};1H{line}\x1b[K", row + 1));
        }
        let (row, col) = self.screen.cursor();
        frame.push_str(&format!("\x1b[?7h\x1b[{};{}H", row + 1, col + 1));
        host_out.write_all(frame.as_bytes())?;
        host_out.flush()
    }

    /// Resizes the child's PTY (delivering `SIGWINCH`) and the mirrored screen model.
    fn resize(&mut self, size: TermSize) {
        self.approval_progress = None;
        let _ = self.master.resize(PtySize {
            rows: size.rows.max(1),
            cols: size.cols.max(1),
            pixel_width: 0,
            pixel_height: 0,
        });
        self.screen
            .resize(usize::from(size.rows.max(1)), usize::from(size.cols.max(1)));
    }

    /// Makes the client repaint its whole screen, in colour, over whatever the host shows:
    /// it shrinks the PTY by one row now, and the session loop puts the size back after
    /// [`REDRAW_NUDGE_GAP`]. A client redraws in full on each size it reads (Claude Code
    /// clears the screen and draws every row), and between resizes it draws only what
    /// changed, against the screen it believes the host shows.
    fn force_redraw(&mut self, size: TermSize) {
        if size.rows < 2 {
            return;
        }
        self.resize(TermSize {
            rows: size.rows - 1,
            cols: size.cols,
        });
        self.redraw_restore = Some(Instant::now() + REDRAW_NUDGE_GAP);
    }

    fn kill_and_reap(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Takes back what Vapor left in this harness's profile for a launch the switch passed
    /// over, once its client is gone: the copy the client made when Vapor answered its copy
    /// question, and the conversation Vapor placed for it to resume. Each goes only while
    /// nothing used it; otherwise it stays. Returns the copy's record, when Vapor had the
    /// client make one.
    fn take_back(&mut self, cwd: &str, ended: SystemTime) -> Vec<CopyTakenBack> {
        let mut left = Vec::new();
        left.extend(self.take_back_copy(cwd, ended));
        if let Some(placement) = self.placement.take() {
            // A placement the client changed stays; so does the copy it moved aside.
            left.extend(placement_kept(&placement, self.started_at));
        }
        left
    }

    fn take_back_copy(&self, cwd: &str, ended: SystemTime) -> Option<CopyTakenBack> {
        let at = self.copier.copied_at()?;
        let original = self.resumed.clone()?;
        let profile = provider_config_dir(&self.account, ProviderKind::Claude);
        let copy = profile
            .as_ref()
            .zip(self.known_conversations.as_ref())
            .and_then(|(profile, known)| {
                // A file system that keeps whole seconds can date the copy before Enter.
                let since = at.checked_sub(Duration::from_secs(2)).unwrap_or(at);
                claude::find_copied_conversation(profile, cwd, &original, known, since)
            });
        let removed = profile
            .as_ref()
            .zip(copy.as_ref())
            .is_some_and(|(profile, id)| {
                claude::remove_unused_copy(profile, cwd, &original, id, ended).is_ok()
            });
        Some(CopyTakenBack {
            from_id: original,
            to_id: copy,
            copied_at: at,
            outcome: if removed {
                NativeSessionCopyOutcome::Removed
            } else {
                NativeSessionCopyOutcome::Kept
            },
        })
    }
}

/// Takes back `placement`, made at `at`, and returns its record when it stays.
fn placement_kept(placement: &claude::Placement, at: SystemTime) -> Option<CopyTakenBack> {
    let claude::Undone::Kept(_) = claude::undo_placement(placement) else {
        return None;
    };
    let id = placement
        .path
        .file_name()?
        .to_str()?
        .strip_suffix(".jsonl")?
        .to_owned();
    Some(CopyTakenBack {
        from_id: id,
        to_id: None,
        copied_at: at,
        outcome: NativeSessionCopyOutcome::PlacementKept,
    })
}

/// A copy Vapor made, or had the client of a passed-over launch make, and what became
/// of it.
struct CopyTakenBack {
    copied_at: SystemTime,
    outcome: NativeSessionCopyOutcome,
    from_id: String,
    to_id: Option<String>,
}

#[derive(Default)]
pub(crate) struct InboxWatch {
    recipient: Mutex<InboxRecipient>,
    pub(crate) wake: Arc<tokio::sync::Notify>,
    reset_epoch: AtomicU64,
    synced_reset: AtomicU64,
}

impl InboxWatch {
    pub(crate) fn request_reset(&self) {
        if let Ok(mut current) = self.recipient.lock() {
            current.claim = None;
            current.revision = current.revision.wrapping_add(1);
        }
        self.reset_epoch.fetch_add(1, Ordering::Release);
        self.wake.notify_one();
    }

    pub(crate) fn current_reset_epoch(&self) -> u64 {
        self.reset_epoch.load(Ordering::Acquire)
    }

    pub(crate) fn pending_reset(&self) -> Option<u64> {
        let desired = self.reset_epoch.load(Ordering::Acquire);
        (desired > self.synced_reset.load(Ordering::Acquire)).then_some(desired)
    }

    pub(crate) fn complete_reset(&self, epoch: u64) {
        self.synced_reset.fetch_max(epoch, Ordering::Release);
    }

    pub(crate) fn accept_claim(&self, seen: &InboxRecipient, id: &str) -> bool {
        let mut current = self.recipient.lock().unwrap_or_else(|e| e.into_inner());
        if !current.idle || *current != *seen || current.claim.is_some() {
            return false;
        }
        current.claim = Some(id.to_owned());
        true
    }

    fn take_claim(&self, id: &str) -> bool {
        let mut current = self.recipient.lock().unwrap_or_else(|e| e.into_inner());
        current
            .claim
            .take_if(|claim| claim.as_str() == id)
            .is_some()
    }

    pub(crate) fn snapshot(&self) -> InboxRecipient {
        self.recipient
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// A claim can spend only the uninterrupted idle opportunity that requested it.
/// A busy frame followed by the same empty prompt invalidates a late response.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct InboxRecipient {
    pub(crate) binding: Option<vapor_proto::selection_effects::SelectionBinding>,
    pub(crate) idle: bool,
    pub(crate) revision: u64,
    // The serial poller may have one reply in transit to the terminal.
    claim: Option<String>,
}

impl InboxRecipient {
    fn observe(&mut self, child: u32, provider: ProviderKind, payer: &str, idle: bool) -> bool {
        let idle = idle && child != 0;
        let changed = self.binding.as_ref().map_or(child != 0, |b| {
            b.child_pid != child || b.provider != provider || b.payer != payer
        });
        if changed {
            self.binding = (child != 0).then(|| vapor_proto::selection_effects::SelectionBinding {
                pid: std::process::id(),
                child_pid: child,
                provider,
                payer: payer.to_owned(),
            });
        }
        if changed || idle != self.idle {
            self.claim = None;
            self.revision = self.revision.wrapping_add(1);
            self.idle = idle;
            return true;
        }
        false
    }
}

enum InboxReceiver {
    Plain(mpsc::Receiver<InboxMessage>),
    Stamped(mpsc::Receiver<(u64, InboxMessage)>),
}

impl InboxReceiver {
    fn try_recv(&self) -> Result<(Option<u64>, InboxMessage), mpsc::TryRecvError> {
        match self {
            Self::Plain(rx) => rx.try_recv().map(|m| (None, m)),
            Self::Stamped(rx) => rx.try_recv().map(|(epoch, m)| (Some(epoch), m)),
        }
    }
}

/// Where the session gets the daemon's messages for it, and reports what became of them.
struct InboxLink {
    inbox_recipient: Option<Arc<InboxWatch>>,
    messages: InboxReceiver,
    settle: Box<dyn Fn(String, &'static str) + Send + Sync>,
    /// Set while the session would take a message.
    idle: Arc<AtomicBool>,
    /// Four-state delivery readiness for courteous `/btw` vs main-turn claims.
    readiness: Option<Arc<AtomicU8>>,
    /// Whether the currently active provider harness supports `/btw` side-chat.
    supports_btw: Option<Arc<AtomicBool>>,
}

impl InboxLink {
    fn request_reset(&self) {
        if let Some(watch) = &self.inbox_recipient {
            watch.request_reset();
        }
    }

    fn receive(&self, inbox: &mut Inbox) {
        while let Ok((claim_epoch, message)) = self.messages.try_recv() {
            // A conversation reset supersedes any queued message claimed before the
            // reset (even if `DELETE /v1/sessions/{id}/inbox` already completed).
            let reset_stale = self.inbox_recipient.as_ref().is_some_and(|watch| {
                watch.pending_reset().is_some()
                    || claim_epoch.is_some_and(|epoch| epoch < watch.current_reset_epoch())
            });
            if reset_stale {
                let is_person = message
                    .id
                    .starts_with(vapor_proto::session_input::INBOX_REF);
                if is_person && let Some(watch) = &self.inbox_recipient {
                    let _ = watch.take_claim(&message.id);
                }
                let outcome = if is_person
                    || message
                        .id
                        .starts_with(vapor_proto::selection_effects::INBOX_REF)
                    || message.selection_binding.is_some()
                {
                    crate::autopilot::INBOX_REFUSED
                } else {
                    crate::autopilot::INBOX_STALE
                };
                (self.settle)(message.id, outcome);
                continue;
            }
            // A busy frame can retire the prompt after the poller hands off a reply.
            if message
                .id
                .starts_with(vapor_proto::session_input::INBOX_REF)
                && (!self
                    .inbox_recipient
                    .as_ref()
                    .is_some_and(|watch| watch.take_claim(&message.id))
                    || inbox.holding())
            {
                (self.settle)(message.id, crate::autopilot::INBOX_REFUSED);
                continue;
            }
            inbox.offer(message);
        }
    }
}

/// Computes the inbox observation and courteous delivery state from the wrapper's
/// current screen and status tracker so `/btw` side-chat can poll and deliver while
/// the agent is working at a free composer without disturbing an active human draft
/// or dialog.
#[allow(clippy::too_many_arguments)]
fn compute_inbox_readiness(
    seen: Observed,
    view_at_empty_prompt: bool,
    view_at_empty_working_composer: bool,
    frame_complete: bool,
    no_dialogs_or_block: bool,
    tracker_idle: bool,
    tracker_working: bool,
    inbox_holding: bool,
    has_readiness_channel: bool,
) -> (Observed, SessionDeliveryState, bool) {
    let inbox_seen = Observed {
        at_empty_prompt: (view_at_empty_prompt || view_at_empty_working_composer)
            && frame_complete
            && (tracker_idle || tracker_working),
        working: seen.working || view_at_empty_working_composer,
        clear_to_submit: no_dialogs_or_block && (tracker_idle || tracker_working),
        ..seen
    };
    let person_quiet = inbox_seen
        .last_typed_ms
        .is_none_or(|at| inbox_seen.now_ms.saturating_sub(at) > INBOX_PERSON_QUIET_MS);
    let delivery_state = if !inbox_seen.at_empty_prompt
        || !inbox_seen.clear_to_submit
        || !person_quiet
        || inbox_holding
    {
        SessionDeliveryState::HumanActive
    } else if inbox_seen.working {
        SessionDeliveryState::ActivelyWorking
    } else {
        SessionDeliveryState::IdlePrompt
    };
    let poll_ready = if has_readiness_channel {
        delivery_state != SessionDeliveryState::HumanActive
    } else {
        seen.at_empty_prompt && seen.clear_to_submit && !inbox_holding
    };
    (inbox_seen, delivery_state, poll_ready)
}

/// The session's inbox for as long as its loop runs. When the loop is left, by the
/// client exiting or by an error such as the person's terminal closing, the daemon
/// hears what became of every message still in hand, so none it counts as handed
/// over is left without an outcome.
/// The session's approver, which settles the request on screen when the session is over,
/// however the run is left: an early error return or a panic reports it withdrawn, since
/// the last screen was never read. The normal end settles it first, from the last screen.
struct ApproverAtExit {
    approver: Approver,
    health: health::Health,
    on_event: Option<EventCallback>,
    activation: JudgeActivation,
    standby: vapor_providers::judge::JudgeStandby,
}

impl std::ops::Deref for ApproverAtExit {
    type Target = Approver;

    fn deref(&self) -> &Approver {
        &self.approver
    }
}

impl std::ops::DerefMut for ApproverAtExit {
    fn deref_mut(&mut self) -> &mut Approver {
        &mut self.approver
    }
}

impl ApproverAtExit {
    // The last event can arrive on any exit path, before a switch, or
    // alongside the next request. Attach its observation before the callback.
    fn emit(&self, record: vapor_proto::ApprovalRecord) {
        if let Some(cb) = &self.on_event {
            self.health.approval_context(&record, &self.approver);
            cb(PoolEvent::ApprovalUpdated(record));
        }
    }

    /// Reports a change to an approval request: the event for the daemon, and for a client
    /// that does not report its own status, the status line the terminal shows.
    fn report_approval<W: Write>(
        &self,
        record: vapor_proto::ApprovalRecord,
        active: &LivePty,
        host_out: &mut W,
        last_osc_status: &mut Option<TerminalNotice>,
    ) -> Result<(), String> {
        // The daemon is told first: a host terminal that is gone must not keep the record
        // from it.
        self.emit(record.clone());
        if !active.native_status && active.blocked_handoff.is_none() {
            match record.state {
                ApprovalState::Approved => {
                    let summary: String = record.summary.chars().take(120).collect();
                    emit_osc_force(
                        host_out,
                        ProgramStatus::Working,
                        &format!("Vapor approved: {summary}"),
                        last_osc_status,
                    )?;
                }
                ApprovalState::Escalated => {
                    let notice = self
                        .current_record()
                        .filter(|current| current.approval_id == record.approval_id)
                        .and_then(|_| self.waiting_message());
                    emit_osc_force(
                        host_out,
                        ProgramStatus::Blocked,
                        notice.unwrap_or("Review the request in the session."),
                        last_osc_status,
                    )?;
                    *last_osc_status = Some(TerminalNotice::Approval);
                }
                _ => {}
            }
        }
        Ok(())
    }
}

impl Drop for ApproverAtExit {
    fn drop(&mut self) {
        if let Some(record) = self.approver.client_exited(now_secs(), LastScreen::Unread) {
            self.emit(record);
        }
    }
}

#[derive(Default)]
struct JudgeActivation(
    Option<(
        SessionPolicy,
        AccountId,
        vapor_core::approval::OversightLevel,
    )>,
);

impl JudgeActivation {
    fn changed(
        &mut self,
        policy: SessionPolicy,
        account: &AccountId,
        oversight: vapor_core::approval::OversightLevel,
        skip_terminal: bool,
    ) -> bool {
        if !policy.enabled || skip_terminal {
            return self.0.take().is_some();
        }
        if let Some((previous, session, level)) = &self.0
            && *previous == policy
            && session == account
            && *level == oversight
        {
            return false;
        }
        self.0 = Some((policy, account.clone(), oversight));
        true
    }
}

/// Check the request and the session policy again after account lookup.
fn judge_with_accounts(
    gate: &SessionApproval,
    policy: SessionPolicy,
    pending: impl Fn() -> bool,
    lookup: impl FnOnce() -> Result<Vec<AccountRecord>, String>,
    judge: impl FnOnce(&[AccountRecord], &dyn Fn() -> bool) -> ReviewResult,
) -> Option<ReviewResult> {
    // Admit the call under the policy lock. A running judge must never delay
    // the switch, and the reader checks the revision again on its verdict.
    let current = || gate.if_current(policy, &pending) == Some(true);
    if !current() {
        return None;
    }
    let accounts = lookup();
    if !current() {
        return None;
    }
    let answer = match accounts {
        Ok(accounts) => judge(&accounts, &current),
        Err(err) => judge(&[], &current).map_err(|_| ReviewFailure::Unavailable(err)),
    };
    current().then_some(answer)
}

fn unquote_toml_str(value: &str) -> &str {
    let trimmed = value.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

/// Resolves auto-approval oversight from the effective model and provider flags that will
/// actually be passed to the active client (matching `build_spawn_spec` precedence).
fn resolve_session_oversight(
    configured_provider: ProviderKind,
    active_provider: ProviderKind,
    routed_model: Option<&str>,
    config_model: Option<&str>,
    config_tier: ModelTier,
    extra_args: &[String],
) -> vapor_core::approval::OversightLevel {
    if let Some(model) = routed_model {
        return vapor_core::approval::oversight_for_model(Some(model));
    }
    if active_provider != configured_provider {
        return if config_tier == ModelTier::Hydrogen {
            vapor_core::approval::OversightLevel::Elevated
        } else {
            vapor_core::approval::OversightLevel::Fast
        };
    }
    let Ok(last_arg_model) = model_argument(extra_args) else {
        return vapor_core::approval::OversightLevel::Elevated;
    };
    // `extra_args` appear after `--model <config_model>` on the spawned command line, so
    // an explicit model in `extra_args` overrides `config_model`.
    let active_model = last_arg_model.or(config_model);
    if active_model.is_none() && config_tier == ModelTier::Hydrogen {
        return vapor_core::approval::OversightLevel::Elevated;
    }
    vapor_core::approval::oversight_for_model(active_model)
}

/// An unknown local model provider must keep the elevated oversight floor.
/// Share argument precedence with the model dimension in Health.
fn model_argument(extra_args: &[String]) -> Result<Option<&str>, ()> {
    let mut last_arg_model: Option<&str> = None;
    let mut i = 0;
    while let Some(arg) = extra_args.get(i) {
        if arg == "--" {
            break;
        }
        if arg == "--oss" || arg == "--local-provider" || arg.starts_with("--local-provider=") {
            return Err(());
        }
        if matches!(arg.as_str(), "--model" | "-m") {
            if let Some(val) = extra_args.get(i + 1) {
                last_arg_model = Some(val.as_str());
                i += 2;
                continue;
            }
        } else if let Some(val) = arg
            .strip_prefix("--model=")
            .or_else(|| arg.strip_prefix("-m="))
        {
            last_arg_model = Some(val);
        } else if matches!(arg.as_str(), "-c" | "--config") {
            if let Some(kv) = extra_args.get(i + 1) {
                if let Some((k, v)) = kv.split_once('=') {
                    let key = k.trim();
                    let val = unquote_toml_str(v);
                    if key == "model_provider" {
                        let provider = val.to_ascii_lowercase();
                        if !matches!(provider.as_str(), "openai" | "anthropic" | "google") {
                            return Err(());
                        }
                    } else if key == "model" && !val.is_empty() {
                        last_arg_model = Some(val);
                    }
                }
                i += 2;
                continue;
            }
        } else if let Some(kv) = arg.strip_prefix("--config=")
            && let Some((k, v)) = kv.split_once('=')
        {
            let key = k.trim();
            let val = unquote_toml_str(v);
            if key == "model_provider" {
                let provider = val.to_ascii_lowercase();
                if !matches!(provider.as_str(), "openai" | "anthropic" | "google") {
                    return Err(());
                }
            } else if key == "model" && !val.is_empty() {
                last_arg_model = Some(val);
            }
        }
        i += 1;
    }
    Ok(last_arg_model)
}

struct InboxAtExit<'a> {
    inbox: Inbox,
    link: Option<&'a InboxLink>,
}

impl std::ops::Deref for InboxAtExit<'_> {
    type Target = Inbox;

    fn deref(&self) -> &Inbox {
        &self.inbox
    }
}

impl std::ops::DerefMut for InboxAtExit<'_> {
    fn deref_mut(&mut self) -> &mut Inbox {
        &mut self.inbox
    }
}

impl Drop for InboxAtExit<'_> {
    fn drop(&mut self) {
        let Some(link) = self.link else {
            return;
        };
        link.idle.store(false, Ordering::Relaxed);
        if let Some(readiness) = &link.readiness {
            readiness.store(SessionDeliveryState::HumanActive.to_u8(), Ordering::Relaxed);
        }
        while let Ok((_, message)) = link.messages.try_recv() {
            self.inbox.offer(message);
        }
        for (id, outcome) in self.inbox.session_ended() {
            (link.settle)(id, outcome);
        }
    }
}

/// Supplemental files that belong to a conversation once its launch is accepted.
struct ConversationCarry {
    source: PathBuf,
    target: PathBuf,
    source_id: String,
    target_id: String,
}

impl ConversationCarry {
    fn stage(self, cwd: &str) -> Option<claude::StagedTreeCopy> {
        claude::stage_conversation_files(
            &self.source,
            &self.target,
            cwd,
            &self.source_id,
            &self.target_id,
        )
        .ok()
    }
}

/// Runs a provider CLI inside a `portable-pty` pair and performs seamless in-place
/// account rotations whenever the VT screen classifier detects a usage limit.
pub struct PtySessionRunner<T: PoolTransport> {
    health: health::Health,
    config: RunnerConfig,
    mission_route: RefCell<Option<ModelRoute>>,
    /// Why the switch under way began, for its receipt.
    switch_reason: RefCell<Option<String>>,
    /// The harnesses the current rotation tried that did not take over, and why.
    switch_misses: RefCell<Vec<(String, SwitchMiss)>>,
    /// The Claude conversation a launch that resumes one continues, once the client copied
    /// it to another account under a new id, and the harness that holds the copy.
    copied: RefCell<Option<ResumeConversation>>,
    /// The id the session's `--fork-session` launch gave its fork, which later launches
    /// resume.
    fork: RefCell<Option<String>>,
    /// The conversation the last spawn spec placed for its launch to resume.
    placed: RefCell<Option<claude::Placement>>,
    pending_carries: RefCell<Vec<claude::StagedTreeCopy>>,
    transport: Arc<T>,
    spawn_customizer: Option<SpawnCustomizer>,
    on_handoff: Option<HandoffCallback>,
    on_event: Option<EventCallback>,
    /// Decides approval requests in place of the configured judges. For tests.
    judge: Option<JudgeFn>,
    /// Decides post-turn follow-ups in place of the configured judges. For tests.
    followup_judge: Option<FollowupJudgeFn>,
    on_claim_reset: Option<ClaimResetCallback>,
    on_claude_signed_out: Option<ClaudeSignedOutCallback>,
    #[cfg(test)]
    claude_auth_check: Option<ClaudeAuthCheck>,
    inbox: Option<InboxLink>,
    on_spawn: Option<ActiveSpawnCallback>,
    session_token: Option<SessionTokenSource>,
    local_access: Option<crate::client::DaemonEndpoint>,
    approval_control: SessionApproval,
    checkpoint_reminder: Option<crate::checkpoint_reminder::Reminder>,
    rex_recovery: bool,
    restore: Option<Box<vapor_providers::rex_recovery::Checkpoint>>,
    continuation: Option<mpsc::Receiver<SessionPolicy>>,
    size_source: Option<SizeSource>,
    /// Size every child PTY is created with and kept at; follows the host terminal.
    size: Cell<TermSize>,
    /// Harnesses this session saw at a usage limit, and when Vapor expects each limit to
    /// lift (Unix seconds). A limit the client showed outranks a meter that says there is
    /// room: until then the harness is not offered the session again.
    limited: RefCell<BTreeMap<AccountId, u64>>,
    /// Claude harnesses observed signed out before launch so errors summarize them accurately.
    signed_out_claude: RefCell<Vec<AccountId>>,
}

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    pub fn new(config: RunnerConfig, transport: T) -> Self {
        let size = TermSize {
            rows: config.rows.max(1),
            cols: config.cols.max(1),
        };
        Self {
            config,
            health: health::Health::default(),
            mission_route: RefCell::new(None),
            switch_reason: RefCell::new(None),
            switch_misses: RefCell::new(Vec::new()),
            copied: RefCell::new(None),
            fork: RefCell::new(None),
            placed: RefCell::new(None),
            pending_carries: RefCell::new(Vec::new()),
            transport: Arc::new(transport),
            spawn_customizer: None,
            on_handoff: None,
            on_event: None,
            judge: None,
            followup_judge: None,
            on_claim_reset: None,
            on_claude_signed_out: None,
            #[cfg(test)]
            claude_auth_check: None,
            inbox: None,
            on_spawn: None,
            session_token: None,
            local_access: None,
            approval_control: SessionApproval::new(true),
            checkpoint_reminder: None,
            rex_recovery: false,
            restore: None,
            continuation: None,
            size_source: None,
            size: Cell::new(size),
            limited: RefCell::new(BTreeMap::new()),
            signed_out_claude: RefCell::new(Vec::new()),
        }
    }

    /// Remembers that `account` showed a usage limit, until the reset its meters name, or
    /// for [`Pace::rewalk_unknown`] when they name none.
    fn note_limited(&self, account: &AccountRecord) {
        let now = now_secs();
        let fresh = self.find_account(&account.id).ok();
        let until = limit_lifts_at(fresh.as_ref().unwrap_or(account), now).unwrap_or_else(|| {
            now.saturating_add(self.config.pace.rewalk_unknown.as_secs().max(1))
        });
        let mut limited = self.limited.borrow_mut();
        let entry = limited.entry(account.id.clone()).or_insert(until);
        *entry = (*entry).max(until);
    }

    /// The harnesses this session saw at a limit that has not lifted yet.
    fn still_limited(&self, now: u64) -> Vec<AccountId> {
        self.limited
            .borrow()
            .iter()
            .filter(|(_, until)| **until > now)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Attaches a source the session polls to follow host terminal resizes.
    pub fn with_size_source<F>(mut self, f: F) -> Self
    where
        F: Fn() -> Option<TermSize> + Send + Sync + 'static,
    {
        self.size_source = Some(Arc::new(f));
        self
    }

    /// Attaches a customizer applied to every `SpawnSpec` before spawning.
    pub fn with_spawn_customizer<F>(mut self, f: F) -> Self
    where
        F: Fn(&AccountRecord, SpawnSpec) -> SpawnSpec + Send + Sync + 'static,
    {
        self.spawn_customizer = Some(Arc::new(f));
        self
    }

    /// Attaches a callback invoked when an in-place swap commits a `HandoffReceipt`.
    pub fn with_handoff_callback<F>(mut self, f: F) -> Self
    where
        F: Fn(&HandoffReceipt) + Send + Sync + 'static,
    {
        self.on_handoff = Some(Arc::new(f));
        self
    }

    /// Decides approval requests with `f`, given the judge's prompt, instead of running the
    /// configured judges on pooled harnesses.
    pub fn with_judge<F>(mut self, f: F) -> Self
    where
        F: Fn(&str) -> JudgeResult + Send + Sync + 'static,
    {
        self.judge = Some(Arc::new(f));
        self
    }

    /// Decides post-turn follow-ups with `f`, given the follow-up judge's prompt, instead
    /// of running the configured judges on pooled harnesses.
    pub fn with_followup_judge<F>(mut self, f: F) -> Self
    where
        F: Fn(&str) -> FollowupJudgeResult + Send + Sync + 'static,
    {
        self.followup_judge = Some(Arc::new(f));
        self
    }

    /// Attach the checkpoint reminder for this Mission pass.
    #[must_use]
    pub(crate) fn with_checkpoint_reminder(
        mut self,
        reminder: Option<crate::checkpoint_reminder::Reminder>,
    ) -> Self {
        self.checkpoint_reminder = reminder;
        self
    }

    /// The local host controls automatic answers for this wrapper through this handle.
    #[must_use]
    pub fn with_session_approval(mut self, control: SessionApproval) -> Self {
        self.approval_control = control;
        self
    }

    /// Attaches a callback invoked for session lifecycle `PoolEvent`s.
    pub fn with_event_callback<F>(mut self, f: F) -> Self
    where
        F: Fn(PoolEvent) + Send + Sync + 'static,
    {
        let health = self.health.clone();
        self.on_event = Some(Arc::new(move |event| {
            health.event(&event);
            f(event);
        }));
        self
    }

    pub(crate) fn with_development_health(mut self, task: Option<&str>) -> Self {
        self.health = health::Health::start(&self.config, task);
        self
    }

    /// Attaches a callback used to attempt inline earned-reset redemption (e.g., Codex).
    pub fn with_claim_reset_callback<F>(mut self, f: F) -> Self
    where
        F: Fn(&AccountRecord) -> Option<ClaimResetResponse> + Send + Sync + 'static,
    {
        self.on_claim_reset = Some(Arc::new(f));
        self
    }

    /// Attaches a callback invoked when a leased Claude harness reports `loggedIn: false`.
    pub fn with_claude_signed_out_callback<F>(mut self, f: F) -> Self
    where
        F: Fn(&AccountId) + Send + Sync + 'static,
    {
        self.on_claude_signed_out = Some(Arc::new(f));
        self
    }

    #[cfg(test)]
    fn with_claude_auth_check<F>(mut self, f: F) -> Self
    where
        F: Fn(&AccountRecord) -> Option<bool> + Send + Sync + 'static,
    {
        self.claude_auth_check = Some(Arc::new(f));
        self
    }

    /// Types the messages the daemon holds for this session.
    ///
    /// Messages arrive on `messages`, and `settle` is told what became of each one, by
    /// id. The session keeps `idle` set while it sits at an empty prompt with no message
    /// in hand, which is the only time the caller should ask the daemon for one. A
    /// Mission pass types none.
    pub fn with_inbox<F>(
        mut self,
        messages: mpsc::Receiver<InboxMessage>,
        settle: F,
        idle: Arc<AtomicBool>,
    ) -> Self
    where
        F: Fn(String, &'static str) + Send + Sync + 'static,
    {
        self.inbox = Some(InboxLink {
            inbox_recipient: None,
            messages: InboxReceiver::Plain(messages),
            settle: Box::new(settle),
            idle,
            readiness: None,
            supports_btw: None,
        });
        self
    }

    /// Like [`Self::with_inbox`], and also publishes 4-state delivery readiness and
    /// active-provider `/btw` capability so the daemon can deliver `/btw` side-chat
    /// messages while a turn is active without interrupting main-turn work.
    pub fn with_inbox_readiness<F>(
        mut self,
        messages: mpsc::Receiver<(u64, InboxMessage)>,
        settle: F,
        idle: Arc<AtomicBool>,
        readiness: Arc<AtomicU8>,
        supports_btw: Arc<AtomicBool>,
    ) -> Self
    where
        F: Fn(String, &'static str) + Send + Sync + 'static,
    {
        self.inbox = Some(InboxLink {
            inbox_recipient: None,
            messages: InboxReceiver::Stamped(messages),
            settle: Box::new(settle),
            idle,
            readiness: Some(readiness),
            supports_btw: Some(supports_btw),
        });
        self
    }

    pub(crate) fn with_inbox_recipient(mut self, recipient: Arc<InboxWatch>) -> Self {
        if let Some(link) = &mut self.inbox {
            link.inbox_recipient = Some(recipient)
        }
        self
    }

    /// Attaches a callback invoked right after the initial child PTY spawns, and again after
    /// each account switch, with the wrapper's pid, the session and the active account.
    ///
    /// After a switch it runs once [`PoolEvent::HandoffCommitted`] has been handed to the
    /// event callback. A caller that forwards both to the daemon must keep that order.
    pub fn with_spawn_callback<F>(self, f: F) -> Self
    where
        F: Fn(u32, &SessionId, &AccountId, Option<&str>) + Send + Sync + 'static,
    {
        self.with_active_spawn_callback(move |pid, session, account, _, native| {
            f(pid, session, account, native)
        })
    }

    /// Like [`Self::with_spawn_callback`], including the provider of the
    /// active client. A replacement can use a different provider.
    pub fn with_active_spawn_callback<F>(mut self, f: F) -> Self
    where
        F: Fn(u32, &SessionId, &AccountId, ProviderKind, Option<&str>) + Send + Sync + 'static,
    {
        self.on_spawn = Some(Arc::new(f));
        self
    }

    /// Where each client this session starts gets the session's token from. A client
    /// started while the wrapper holds one sees it as `VAPOR_SESSION_TOKEN` and
    /// `VAPOR_SESSION_CREDENTIAL`.
    pub fn with_session_token_source<F>(mut self, f: F) -> Self
    where
        F: Fn() -> Option<String> + Send + Sync + 'static,
    {
        self.session_token = Some(Arc::new(f));
        self
    }

    pub(crate) fn with_local_session_access(
        mut self,
        endpoint: Option<crate::client::DaemonEndpoint>,
    ) -> Self {
        self.local_access = endpoint;
        self
    }

    fn guard_approver(&self, approver: Approver) -> ApproverAtExit {
        ApproverAtExit {
            approver,
            health: self.health.clone(),
            on_event: self.on_event.clone(),
            activation: JudgeActivation::default(),
            standby: vapor_providers::judge::JudgeStandby::default(),
        }
    }

    fn emit_event(&self, event: PoolEvent) {
        if let Some(cb) = &self.on_event {
            cb(event);
        }
    }

    /// Runs interactively attached to the current process's stdin and stdout.
    ///
    /// The host terminal is switched to raw mode for the lifetime of the session (and
    /// restored on return, panic, or a terminating signal) so keys and the terminal's replies
    /// to capability queries reach the child untouched, and the child PTY tracks the real
    /// terminal size.
    pub fn run_interactive(mut self) -> Result<SessionOutcome, String> {
        let mut host_out = host_tty::output()
            .map_err(|err| format!("could not prepare terminal output ({err})"))?;
        let raw_guard = match RawModeGuard::enter() {
            Ok(guard) => guard,
            Err(err) => {
                eprintln!("vapor: warning: could not switch the terminal to raw mode: {err}");
                None
            }
        };
        if self.size_source.is_none() {
            self.size_source = Some(Arc::new(host_tty::current_size));
        }

        let host_in = HostInputQueue::read_from(|input, in_tx| {
            let mut stdin = io::stdin();
            let mut buf = [0u8; 1024];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if in_tx.send(input.observe(&buf[..n])).is_err() {
                            break;
                        }
                    }
                }
            }
        });

        let outcome = self.run_with_input(&mut host_out, Some(host_in));
        drop(raw_guard);
        outcome
    }

    pub(crate) fn with_rex_recovery(
        mut self,
        enabled: bool,
        restore: Option<Box<vapor_providers::rex_recovery::Checkpoint>>,
        continuation: Option<mpsc::Receiver<SessionPolicy>>,
    ) -> Self {
        self.rex_recovery = enabled;
        self.restore = restore;
        self.continuation = continuation;
        self
    }

    /// Runs the PTY session forwarding all host terminal output (including OSC 7501
    /// and swap banners) into `host_out`.
    pub fn run_with_writer<W: Write>(
        self,
        host_out: W,
        host_in: Option<mpsc::Receiver<Vec<u8>>>,
    ) -> Result<SessionOutcome, String> {
        let host_in = host_in.map(|rx| {
            HostInputQueue::read_from(move |input, tx| {
                for bytes in rx {
                    if tx.send(input.observe(bytes)).is_err() {
                        break;
                    }
                }
            })
        });
        self.run_with_input(host_out, host_in)
    }

    fn run_with_input<W: Write>(
        mut self,
        mut host_out: W,
        host_in: Option<HostInputQueue>,
    ) -> Result<SessionOutcome, String> {
        let mut initial_req = AcquireLeaseRequest {
            session_id: self.config.session_id.clone(),
            host_id: self.config.host_id.clone(),
            provider: self.config.provider,
            tier: self.config.tier,
            exclude_accounts: Vec::new(),
            allow_model_fallback: self.config.allow_model_fallback,
            allow_cross_provider: self.config.allow_cross_provider
                && !self.config.pin_initial_provider,
            has_queued_images: self
                .config
                .initial_queued_prompts
                .iter()
                .any(|p| p.has_images),
            ttl_secs: self.config.lease_ttl_secs,
        };

        if let Some(item) = &self.restore {
            initial_req.allow_cross_provider = false;
            initial_req.exclude_accounts = self
                .transport
                .list_accounts()?
                .into_iter()
                .map(|a| a.id)
                .filter(|id| id != &item.account)
                .collect();
        }
        let initial_lease = self.acquire(initial_req, None)?.ok_or_else(|| {
            let mut accounts = self.transport.list_accounts().unwrap_or_default();
            let signed_out = self.signed_out_claude.borrow();
            for account in &mut accounts {
                if signed_out.contains(&account.id)
                    && !vapor_core::ranking::operator_hold(&account.readiness)
                {
                    account.readiness = AccountReadiness::SignedOut;
                }
            }
            no_eligible_harness_error(self.config.provider, &accounts, now_secs())
        })?;

        let mut active = match self.spawn_for_lease(&initial_lease, true) {
            Ok(pty) => pty,
            Err(e) => {
                let _ = self.transport.release_lease(initial_lease.token);
                return Err(e);
            }
        };

        self.keep_conversation_files();

        let mut recovery = self
            .rex_recovery
            .then(|| crate::rex::recovery::Recorder::start(&self.config, self.restore.as_deref()))
            .flatten();
        if let Some(recorder) = &mut recovery {
            recorder.follow(
                &self.config,
                &active.account,
                self.mission_route.borrow().as_ref(),
                active.child.process_id(),
                active.native_id.as_deref(),
                &mut host_out,
            );
        }

        // Keystrokes go straight from the host to the active child on their own thread.
        let progress = host_in
            .as_ref()
            .map(|input| Arc::clone(&input.progress))
            .unwrap_or_default();
        let router = InputRouter::with_input(Arc::clone(&active.writer), progress);
        if let Some(queue) = host_in {
            let input = router.clone();
            std::thread::spawn(move || {
                for chunk in queue.receiver {
                    input.forward_observed(chunk);
                }
            });
        }

        // Report the wrapper's own pid: it lives for the whole session, while the provider
        // child is replaced on every account switch.
        if let Some(cb) = &self.on_spawn {
            cb(
                std::process::id(),
                &self.config.session_id,
                &active.account.id,
                active.account.provider,
                active.native_id.as_deref(),
            );
        }

        let started_instant = Instant::now();

        // A lease expires unless renewed; a session can outlive its first lease by days.
        let heartbeat = LeaseHeartbeat::start(
            Arc::clone(&self.transport),
            Duration::from_secs((self.config.lease_ttl_secs / 3).max(1)),
            self.config.lease_ttl_secs,
            initial_lease.token,
            self.config.session_id.clone(),
            (
                active.trail_source.clone(),
                active.conversation_source.clone(),
            ),
            self.health.native(initial_lease.token),
        );

        let mut rotation = InPlaceRotation::new(Some(initial_lease));
        for prompt in &self.config.initial_queued_prompts {
            let _ = rotation.step(RotationInput::UserQueuedPrompt {
                prompt: prompt.clone(),
            });
        }

        let mut pending_pty: Option<LivePty> = None;
        let mut handoff_receipts: Vec<HandoffReceipt> = Vec::new();
        let mut last_osc_status = None;
        let mut suppressed_limit_epoch: Option<u64> = None;
        let mut parked_transcript_failure: Option<String> = None;
        let mut consumed_transcript_failures: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut reset_tried_epoch: Option<u64> = None;
        let mut reset_tried_transcript_id: Option<String> = None;
        let mut limit = LimitLatch::default();
        // When no harness could take over, how long the session waits at its limit.
        let mut park: Option<Park> = None;
        // Human input from the first display of a limit owns its menu until the limit ends.
        let mut limit_input: Option<LimitInput> = None;
        let mut limit_turns = LimitTurns::default();
        let mut warning_selection = None;
        let mut writer_recheck: Option<WriterRecheck> = None;
        let mut limit_check = self.health.watch();
        let mut agy_limit = AntigravityLimit::default();
        let mut pending_handoff: Option<PendingHandoff> = None;
        let mut last_work_input = router.input_generation();
        let mut seen_conversation_resets = router.conversation_resets(active.provider);
        let mut seen_conversation_enters = router.enters();
        let mut check_conversation_at: Option<Instant> = None;
        let mut check_conversation_retry_at: Option<Instant> = None;
        let mut reset_from_native_id: Option<String> = None;
        let mut pending_output = None;
        let mut last_resize_check = Instant::now();

        // Supervision: answer the launch folder question, tell the daemon what the session
        // is doing, and continue a turn that failed transiently.
        let allowed_folders = allowed_folders(active.provider, &self.config.cwd);
        let mut answerer = FolderAnswerer::new(
            self.config.auto_approve_folder,
            allowed_folders.clone(),
            active.started,
            self.config.pace,
        );
        let mut refresh_work = false;
        let mut tracker = StatusTracker::new(
            self.config.session_id.clone(),
            Instant::now(),
            self.config.pace,
        );
        let mut continuation =
            Continuation::new(self.config.auto_continue, unix_ms(active.started_at))
                .with_timing(self.config.continue_policy, self.config.pace);
        let allow_live_followup = self.followup_judge.is_some() || self.spawn_customizer.is_none();
        let followup_enabled = self.config.mission_run_id.is_none()
            && !self.config.private_mailbox
            && self.config.auto_continue
            && self.config.auto_followup
            && self.config.approvals.mode == crate::approvals::ApprovalMode::Auto
            && self.config.approvals.auto_followup
            && self.config.approvals.max_auto_followups > 0
            && allow_live_followup;
        let mut followup = AutoFollowup::new(
            followup_enabled,
            self.config.approvals.max_auto_followups,
            unix_ms(active.started_at),
            self.config.pace,
        );
        followup.watch = self.health.watch();
        continuation.watch = self.health.watch();
        let mut question_watch = self.health.watch();
        struct CancelOnDrop(Option<Arc<AtomicBool>>);
        impl CancelOnDrop {
            fn cancel(&mut self) {
                if let Some(flag) = self.0.take() {
                    flag.store(true, Ordering::Release);
                }
            }
            fn replace(&mut self, flag: Arc<AtomicBool>) {
                self.cancel();
                self.0 = Some(flag);
            }
        }
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                self.cancel();
            }
        }
        let mut followup_cancel = CancelOnDrop(None);
        let mut failures = FailureReader::new(&active, &self.config.cwd);
        let inbox_link = self
            .inbox
            .as_ref()
            .filter(|_| self.config.mission_run_id.is_none());
        // Dropped when the session is over, however this function is left.
        let mut inbox = InboxAtExit {
            inbox: Inbox::new(self.config.pace),
            link: inbox_link,
        };
        let mut view = ScreenView::default();
        // The client's window title names what the session is working on.
        let mut titles = TitleWatch::new(self.config.pace.title_report_pause);
        // Requests for permission: judged off this thread, answered here.
        let session_oversight =
            |active_provider: ProviderKind| -> vapor_core::approval::OversightLevel {
                let routed = self
                    .mission_route
                    .borrow()
                    .as_ref()
                    .map(|r| r.model.clone());
                self.health.model(routed.as_deref().or_else(|| {
                    if active_provider != self.config.provider {
                        return None;
                    }
                    model_argument(&self.config.extra_args)
                        .ok()?
                        .or(self.config.model.as_deref())
                }));
                resolve_session_oversight(
                    self.config.provider,
                    active_provider,
                    routed.as_deref(),
                    self.config.model.as_deref(),
                    self.config.tier,
                    &self.config.extra_args,
                )
            };
        let mut oversight = session_oversight(active.provider);
        let judge_deadline = self
            .config
            .approvals
            .judges
            .effective_for(oversight)
            .review_deadline();
        let mut last_policy = self.approval_control.current();
        let may_prewarm = self.config.permits_judge_prewarm()
            && self.judge.is_none()
            && self.spawn_customizer.is_none();
        // Dropped when the session is over, however this function is left.
        let mut approver = self.guard_approver(
            Approver::new(
                self.config.approvals.mode,
                self.config.session_id.clone(),
                self.config.pace,
            )
            .with_judge_deadline(judge_deadline)
            .with_fast_allow(self.config.approvals.fast_allow && self.judge.is_none())
            .with_oversight(oversight),
        );
        approver.apply_session_policy(last_policy.enabled, false, now_secs());
        approver.set_review_route(active.review_route);
        let (judged_tx, judged_rx) = mpsc::channel::<(SessionPolicy, String, ReviewResult)>();
        let mut facts = SessionFacts {
            private_mailbox: self.config.private_mailbox,
            cwd: self.config.cwd.clone(),
            home: std::env::var("HOME").ok(),
            task: self
                .config
                .initial_prompt
                .as_deref()
                .filter(|_| !self.config.private_mailbox)
                .map(|p| p.chars().take(2_000).collect()),
        };

        emit_osc(
            &mut host_out,
            ProgramStatus::Working,
            &format!("Running on {}", active.account.label),
            &mut last_osc_status,
        )?;

        let mut checkpoint_check = Instant::now();
        let mut exit_requested = false;
        // Whether the client's output reached its end after the client exited.
        let mut output_ended = true;
        let exit_code = loop {
            let mut client_reported = false;
            if active.redraw_restore.is_some_and(|at| Instant::now() >= at) {
                active.redraw_restore = None;
                active.resize(self.size.get());
                view = ScreenView::read(&active);
            }
            if last_resize_check.elapsed() >= RESIZE_POLL_INTERVAL {
                last_resize_check = Instant::now();
                if let Some(size) = self.size_source.as_ref().and_then(|source| source())
                    && size != self.size.get()
                {
                    self.size.set(size);
                    // The host's own resize makes the client redraw; no nudge is owed.
                    active.redraw_restore = None;
                    active.resize(size);
                    if let Some(rep) = pending_pty.as_mut() {
                        rep.resize(size);
                    }
                    // Rows cut or padded to the new width are not something the client
                    // drew. Read the screen as it now stands (nothing, until the client
                    // redraws) instead of acting on what was read at the old width.
                    view = ScreenView::read(&active);
                }
            }

            let output = pending_output.take().map_or_else(
                || {
                    if active.eof_seen {
                        Ok(PtyEvent::Eof)
                    } else {
                        let wait = active.approval_wait(&mut approver, Instant::now());
                        active.rx.recv_timeout(wait)
                    }
                },
                Ok,
            );
            let before_selection = router.selection();
            match output {
                Ok(PtyEvent::Output(chunk)) => {
                    let before_display = router.input_generation();
                    if limit_turns.observe(before_selection, || view.accepts_request(&active)) {
                        // A fresh request can be refused without a working
                        // frame. Release ownership of the dismissed menu.
                        limit_input = None;
                        warning_selection = None;
                    }
                    host_out
                        .write_all(&chunk)
                        .and_then(|()| host_out.flush())
                        .map_err(|e| format!("failed to write host output: {e}"))?;
                    let progress = active.native_progress;
                    client_reported = active.absorb(&chunk, self.config.answer_status_query);
                    titles.feed(&chunk);

                    view = ScreenView::read(&active);
                    let cls = view.classification;
                    view.track_menu_input(&mut approver, before_selection.generation);
                    if let Some(first) = limit_input.as_mut()
                        && !first.editor_returned
                        && view.at_empty_prompt
                        && view.accepts_request(&active)
                    {
                        first.editor_returned = true;
                        router.menu_dismissed(before_display);
                    }
                    if active.native_progress != progress {
                        writer_recheck = None;
                        park = None;
                        parked_transcript_failure = None;
                        limit = LimitLatch::default();
                        if tracker.hold_kind() == Some(AttentionKind::Limit) {
                            tracker.set_hold(None);
                        }
                    }
                    if at_work(cls)
                        && active.screen.frame_complete()
                        && active.screen.drawn_since_resize()
                    {
                        last_work_input = before_display;
                        if let Some(pending) = &mut pending_handoff {
                            pending.submission = Submission::Submitted;
                        }
                        limit_input = None;
                        park = None;
                        parked_transcript_failure = None;
                        // A working Antigravity client also accepts a draft for
                        // the next turn. Only the person's submit or clear ends it.
                        if active.provider != ProviderKind::Antigravity {
                            router.forget_draft_at(before_display);
                        }
                    }
                    let limit_reason = is_limit_state(cls);
                    if limit_reason.is_some() {
                        // The first part of a split menu may already accept input before
                        // it is recognized. Fence from the last complete working frame.
                        limit_input.get_or_insert(LimitInput {
                            editor_returned: false,
                            keys: last_work_input,
                            selection: limit_turns
                                .first(before_selection, approver.menu_input_start()),
                        });
                    }
                    // A complete quota screen replaces any permission request, even
                    // when Vapor cannot switch to another client.
                    if limit_reason.is_some()
                        && active.screen.frame_complete()
                        && active.screen.drawn_since_resize()
                        && let Some(record) = approver.displaced(now_secs())
                    {
                        approver.emit(record);
                    }
                    router.set_at_limit(
                        limit_reason.is_some()
                            || (limit.walked && parked_transcript_failure.is_some()),
                    );
                    match limit.read(cls, router.enters() + active.enters_written.get()) {
                        LimitHold::Release => {
                            park = None;
                            parked_transcript_failure = None;
                            suppressed_limit_epoch = None;
                            if tracker.hold_kind() == Some(AttentionKind::Limit) {
                                tracker.set_hold(None);
                            }
                        }
                        LimitHold::Keep(reason) => {
                            if tracker.hold_kind().is_none() {
                                tracker.set_hold(Some(Status::needs_you(
                                    AttentionKind::Limit,
                                    rotation_failed_headline(
                                        reason,
                                        claude_limited_model(&active.screen).as_ref(),
                                        &self.switch_misses.borrow(),
                                    ),
                                )));
                            }
                        }
                        LimitHold::Leave => {}
                    }
                    // Once the child reports its own status (`OSC 7501`), it is the
                    // authority for working/idle/blocked; Vapor then only reports what the
                    // child cannot know.
                    // A launch question is not reported here: the wrapper may be about to
                    // answer it, and a host told "blocked" would announce a session that
                    // needs nobody. Supervision reports it once it is left to the person.
                    if !active.native_status
                        && active.blocked_handoff.is_none()
                        && let Some(status) = view.terminal_status(approver.handles_requests())
                        && last_osc_status != Some(TerminalNotice::Status(status))
                        && !(limit.redeemed && status == ProgramStatus::Blocked)
                    {
                        let msg = if status == ProgramStatus::Blocked {
                            limit_reason.unwrap_or("Blocked")
                        } else {
                            ""
                        };
                        emit_osc(&mut host_out, status, msg, &mut last_osc_status)?;
                    }
                }
                Ok(PtyEvent::Wake) => {}
                Ok(PtyEvent::Eof) => {
                    let code = active
                        .child
                        .wait()
                        .map(|status| i32::try_from(status.exit_code()).unwrap_or(1))
                        .unwrap_or(1);
                    break code;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // Check if the child exited without closing yet.
                    if let Ok(Some(status)) = active.child.try_wait() {
                        // The reader may not have read the client's last output yet, so
                        // wait for it to reach the end of the terminal's output. What it
                        // delivers goes where the live output goes, in the same order.
                        let wait = exit_output_wait();
                        let (rest, ended) = output_after_exit(&active.rx, wait);
                        output_ended = ended;
                        for chunk in rest {
                            let _ = host_out.write_all(&chunk);
                            let _ = host_out.flush();
                            active.absorb(&chunk, false);
                            titles.feed(&chunk);
                        }
                        if !ended {
                            let _ = write!(
                                host_out,
                                "\r\n[vapor] The client exited, but its last output did not \
                                 arrive within {} ms and may be missing.\r\n",
                                wait.as_millis()
                            );
                            let _ = host_out.flush();
                        }
                        break i32::try_from(status.exit_code()).unwrap_or(1);
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let code = active
                        .child
                        .wait()
                        .map(|status| i32::try_from(status.exit_code()).unwrap_or(1))
                        .unwrap_or(1);
                    break code;
                }
            }

            // Only an unchanged, parked refusal can wake early. Leave the
            // original input boundary, report and earned reset claim intact.
            if let Some(waiting) = &mut park {
                let input = router.selection();
                let now = Instant::now();
                if waiting.generation != input.generation || !input.current() {
                    park = None;
                } else if now >= waiting.rewalk_at
                    || waiting.watch.changed(now, &self, &active.account)
                {
                    park = None;
                    limit.walked = false;
                    suppressed_limit_epoch = None;
                    parked_transcript_failure = None;
                }
            }
            // Walks the pool when the screen shows a limit, or when the client's own
            // structured rollout/transcript recorded an unresolved usage limit after settling
            // on a screen layout the VT classifier did not recognize.
            let input_at_detection = router.input_generation();
            let selection = router.selection();
            if active.provider == ProviderKind::Antigravity
                && agy_limit.observe(
                    &active.screen,
                    view.classification,
                    before_selection.generation,
                )
            {
                limit = LimitLatch::default();
                writer_recheck = None;
                park = None;
                suppressed_limit_epoch = None;
            }
            // Keep the first input boundary across writer retries and a
            // second walk of the pool. A later key belongs to this client.
            let warning = is_codex_warning(view.classification);
            let codex_limit = warning
                || view.classification
                    == ScreenClassification::Codex(CodexState::UsageLimitRefusal);
            if codex_limit && limit.codex_limit.is_none() {
                limit.codex_limit = Some(CodexLimit {
                    generation: before_selection.generation,
                    seen_ms: unix_ms(SystemTime::now()),
                    writer_seen: false,
                });
                limit.enters_at = router.enters() + active.enters_written.get();
            }
            // A person may already have pressed Down on a split Claude
            // menu. Its first selection predates both the lease and the
            // final redraw. Preserve it even if the choice is repainted.
            let first_choice = match active.provider {
                ProviderKind::Claude => limit_input.map(|first| first.selection),
                ProviderKind::Codex => limit.codex_limit.map(|first| first.generation),
                ProviderKind::Antigravity => None,
            };
            let untouched = first_choice.is_none_or(|first| {
                first == selection.generation && selection.current() && !router.has_draft()
            });
            // If newer work invalidated a refusal, a fresh structured
            // failure can still confirm another limit on the same screen.
            let screen_limit = is_limit_state(view.classification).filter(|_| {
                !view.person_question()
                    && !(codex_limit
                        && suppressed_limit_epoch == Some(active.screen.screen_epoch()))
            });
            let now_for_limit = Instant::now();
            // The suggestion appears after completed turns too. Wait for the
            // whole picker to settle and yield if the person took it over.
            writer_recheck = writer_recheck.filter(|retry| {
                retry.applies(now_for_limit, selection.generation, view.classification)
            });
            // A writer recheck is the only path that can carry an open
            // observation across frames. Input or new work cancels it.
            if writer_recheck.is_none() {
                limit_check.note(RecoveryOutcome::Withdrawn, now_for_limit);
            }
            if pending_handoff
                .as_ref()
                .is_some_and(|p| p.generation != selection.generation)
                && let Some(mut pending) = pending_handoff.take()
            {
                pending.finish_check(RecoveryOutcome::Withdrawn);
            }
            // Track input from the first partial menu through clears, not
            // just from the frame that finally shows all choices.
            let first = limit_turns.first(before_selection, approver.menu_input_start());
            let warning_settled = match WarningSelection::observe(
                &mut warning_selection,
                &view,
                first,
                now_for_limit,
            ) {
                Some((generation, visible)) => {
                    generation == selection.generation
                        && selection.current()
                        && visible >= self.config.pace.idle_settle
                        && active.output_current()
                        && !router.has_draft()
                }
                None => !warning,
            };
            let can_confirm_log = active.provider == ProviderKind::Codex
                || (active.provider == ProviderKind::Claude
                    && view.at_empty_prompt
                    && failures.child_pid.is_some());
            let transcript_limit = if can_confirm_log
                && untouched
                && screen_limit.is_none()
                && active.native_activity() == SessionActivity::Idle
                && rotation.phase() == RotationPhase::Running
                && !limit.redeemed
                && !limit.walked
                && active.screen.frame_complete()
                && active.screen.drawn_since_resize()
                && active.output_current()
                && now_for_limit.duration_since(active.last_change) >= self.config.pace.idle_settle
                && !at_work(view.classification)
                && !(active.native_status && tracker.is_working())
                && view.dialog.is_none()
                && view.folder_question.is_none()
                && view.account_copy.is_none()
                && view.approval.is_none()
                && !shows_draft(to_vt_provider(active.provider), &active.screen)
                && !router.has_draft()
                && router
                    .since_last_typed()
                    .is_none_or(|ago| ago >= self.config.pace.idle_settle)
            {
                failures
                    .read_fresh_usage_limit(active.last_change)
                    .filter(|failure| {
                        active.transcript_limit_current(failure.at_ms)
                            && !consumed_transcript_failures.contains(&failure.id)
                            && parked_transcript_failure.as_deref() != Some(failure.id.as_str())
                    })
            } else {
                None
            };
            let detected_limit: Option<(String, Option<String>)> = match screen_limit {
                Some(reason)
                    if suppressed_limit_epoch != Some(active.screen.screen_epoch())
                        && untouched
                        && router.can_leave_limit(active.provider)
                        && (active.provider != ProviderKind::Antigravity
                            || (agy_limit.generation == Some(selection.generation)
                                && selection.current()))
                        && warning_settled
                        && writer_recheck.is_none_or(|retry| now_for_limit >= retry.next)
                        && !limit.walked =>
                {
                    Some((reason.to_string(), None))
                }
                None => transcript_limit.map(|failure| (failure.summary, Some(failure.id))),
                Some(_) => None,
            };
            if rotation.phase() == RotationPhase::Running
                && !limit.redeemed
                && let Some((reason_owned, transcript_failure_id)) = detected_limit
            {
                let signal = if transcript_failure_id.is_some() {
                    LimitSignal::Transcript
                } else if warning {
                    LimitSignal::Picker
                } else {
                    LimitSignal::Screen
                };
                limit_check.checking_limit(now_for_limit, signal);
                let reason = reason_owned.as_str();
                let screen_epoch = active.screen.screen_epoch();
                if transcript_failure_id.is_none() && active.provider == ProviderKind::Codex {
                    failures.refresh_for_screen(active.last_change);
                }
                let misses = writer_recheck.take().map_or(0, |retry| retry.misses);
                let active_conversation = match active.provider {
                    ProviderKind::Claude => failures.resolve_path(active.last_change),
                    ProviderKind::Codex => failures.active_path(),
                    ProviderKind::Antigravity => match failures.antigravity_conversation() {
                        Ok(path) if path.is_some() || !agy_limit.writer_seen => path,
                        _ => {
                            writer_recheck = WriterRecheck::after_miss(
                                misses,
                                self.config.pace.output_quiet,
                                selection.generation,
                                view.classification,
                            );
                            if writer_recheck.is_none() {
                                limit_check.note(RecoveryOutcome::Unavailable, Instant::now());
                                suppressed_limit_epoch = Some(screen_epoch);
                            }
                            continue;
                        }
                    },
                };
                // Before Enter the request cannot have run. After Enter a late
                // writer distinguishes a refusal from partial or completed work.
                // Recheck both the screen and the owner on each observation.
                if transcript_failure_id.is_none()
                    && active_conversation.is_none()
                    && active.provider == ProviderKind::Codex
                    && !pending_handoff
                        .as_ref()
                        .is_some_and(|p| p.submission == Submission::BeforeEnter)
                    && let Some(retry) = WriterRecheck::after_miss(
                        misses,
                        self.config.pace.output_quiet,
                        selection.generation,
                        view.classification,
                    )
                {
                    writer_recheck = Some(retry);
                    continue;
                }
                let source_watermark = active_conversation
                    .as_deref()
                    .and_then(|path| stage::capture_watermark(path).ok());
                if active.provider == ProviderKind::Antigravity
                    && active_conversation.is_some()
                    && source_watermark.is_none()
                {
                    // A session with no log can switch from the screen. Once
                    // a log is known, losing its snapshot cannot prove idle.
                    limit_check.note(RecoveryOutcome::Unavailable, Instant::now());
                    suppressed_limit_epoch = Some(screen_epoch);
                    continue;
                }
                if active.provider == ProviderKind::Antigravity
                    && agy_limit.writer_seen
                    && !active_conversation
                        .as_deref()
                        .and_then(|path| read_tail(path, DEFAULT_TAIL_BYTES).ok())
                        .is_some_and(|tail| {
                            antigravity_limit_still_current(&tail, agy_limit.seen_ms)
                        })
                {
                    // The first walk had no watermark. A late writer must
                    // show that its last work predates the original notice.
                    agy_limit.generation = None;
                    continue;
                }
                if let Some(fid) = &transcript_failure_id
                    && (source_watermark.is_none()
                        || !failures.verifies(active_conversation.as_deref(), fid))
                {
                    // An old probe no longer names the active file. Re-probe after
                    // a pause, even if the client never redraws this screen.
                    failures.tree_path = None;
                    failures.last = None;
                    failures.probe_finished = Some(Instant::now());
                    continue;
                }
                if !router.input_current(input_at_detection) {
                    continue;
                }

                // Decide whether to switch, claim a reset and recap an
                // answer from one snapshot. A visible end without its start
                // can confirm a limit, but cannot authorize further work.
                let window = active_conversation
                    .as_deref()
                    .filter(|_| active.provider != ProviderKind::Antigravity)
                    .and_then(|path| read_turn_tail(active.provider, path).ok());
                let turn = window.as_ref().and_then(|w| w.for_automation());
                let unknown_start = active.provider != ProviderKind::Antigravity
                    && active_conversation.is_some()
                    && turn.is_none();
                let codex_tail = window
                    .as_ref()
                    .filter(|_| active.provider == ProviderKind::Codex)
                    .map(|w| w.records());
                let mut completed = match active.provider {
                    ProviderKind::Codex => codex_tail.and_then(codex_completed_turn),
                    ProviderKind::Claude => {
                        turn.and_then(vapor_providers::completed_turn::claude_completed_turn)
                    }
                    ProviderKind::Antigravity => active_conversation
                        .as_deref()
                        .and_then(|path| read_completed_turn(active.provider, path)),
                }
                .filter(|turn| turn.at_ms >= unix_ms(active.started_at));
                if codex_limit
                    && transcript_failure_id.is_none()
                    && let Some(observed) = &mut limit.codex_limit
                {
                    observed.writer_seen |= active_conversation.is_some();
                    if observed.writer_seen
                        && (source_watermark.is_none()
                            || codex_tail.is_none_or(|s| !s.is_empty() && !s.ends_with('\n')))
                    {
                        writer_recheck = Some(WriterRecheck::incomplete(
                            misses,
                            self.config.pace.output_quiet,
                            selection.generation,
                            view.classification,
                        ));
                        if misses >= 6 && tracker.hold_kind().is_none() {
                            tracker.set_hold(Some(Status::needs_you(AttentionKind::Limit,
                                "Vapor is waiting for the conversation log to finish. Check the terminal or wait for the next retry.")));
                        }
                        continue;
                    }
                    // A picker can arrive before the answer is logged.
                    // Use that answer for the recap, but leave any work
                    // after it in the original client.
                    let recap_ms = completed
                        .as_ref()
                        .filter(|_| warning)
                        .map(|turn| turn.at_ms);
                    if observed.writer_seen
                        && !codex_tail.is_some_and(|tail| {
                            codex_limit_still_current(tail, observed.seen_ms, recap_ms)
                        })
                    {
                        suppressed_limit_epoch = Some(screen_epoch);
                        continue;
                    }
                }
                // A picker alone moves this session without exhausting the login.
                let advisory_only = warning
                    && codex_tail
                        .and_then(|raw| {
                            failures.fresh_limit(codex_turn_failure(raw)?, raw.len() as u64)
                        })
                        .is_none();
                if !router.input_current(input_at_detection) {
                    continue;
                }
                limit_check.note(RecoveryOutcome::Verified, Instant::now());
                if unknown_start {
                    completed = None;
                }
                // A fresh Codex completion comes from a bounded tail. Check it
                // against the full conversation staged below. A decision carried
                // through a second limit has its own, previously checked source.
                let fresh_codex = active.provider == ProviderKind::Codex && completed.is_some();
                let pending = pending_handoff
                    .as_ref()
                    .filter(|_| selection.current() && completed.is_none());
                let mut prior = None;
                let action = if unknown_start {
                    stage::HandoffAction::Recap
                } else if let Some(pending) = pending
                    && let Some((action, source)) =
                        pending.carry(&failures, active_conversation.as_deref())
                {
                    prior = Some(pending.bundle.as_ref());
                    completed = source;
                    action
                } else if pending.is_some_and(|p| p.action == stage::HandoffAction::Recap)
                    && self.approval_control.current() == last_policy
                    && let Some(source) =
                        codex_tail.and_then(|tail| followup.interrupted_recap(tail))
                {
                    // Stage this writer's progress as well as the previous answer.
                    // Only the original, still pending decision goes to the reviewer.
                    completed = Some(source);
                    stage::HandoffAction::Recap
                } else if advisory_only
                    || codex_tail
                        .is_some_and(|tail| vapor_providers::codex::turn_status(tail).waiting())
                    || completed.is_some()
                    || !self.config.auto_continue
                    || (active.provider == ProviderKind::Antigravity
                        && pending.is_some_and(|p| p.action == stage::HandoffAction::Recap))
                {
                    stage::HandoffAction::Recap
                } else {
                    stage::HandoffAction::Resume
                };
                if active.provider == ProviderKind::Antigravity && prior.is_none() {
                    // Use completion to choose a recap locally. Never forward
                    // private Antigravity log text to a follow-up reviewer.
                    completed = None;
                }

                if active.provider == ProviderKind::Antigravity
                    && action == stage::HandoffAction::Resume
                    && self.config.auto_continue
                    && prior.is_none()
                    && pending_handoff.is_none()
                    && active.blocked_handoff.is_none()
                {
                    let result = self.retry_with_opus(
                        &mut active,
                        &mut host_out,
                        agy_opus::Refusal {
                            router: &router,
                            input: input_at_detection,
                            reader: &failures,
                            source: active_conversation.as_deref(),
                            watermark: source_watermark.as_ref(),
                        },
                    )?;
                    if !matches!(result, agy_opus::Outcome::Rotate) {
                        // A redraw of this refusal must never authorize a second paste.
                        agy_limit.generation = None;
                        view = ScreenView::read(&active);
                        suppressed_limit_epoch = Some(screen_epoch);
                        match result {
                            agy_opus::Outcome::Submitted => emit_osc_force(
                                &mut host_out, ProgramStatus::Working,
                                "Retrying the interrupted turn with Claude Opus in Antigravity",
                                &mut last_osc_status,
                            )?,
                            agy_opus::Outcome::Withheld => tracker.set_hold(Some(Status::needs_you(
                                AttentionKind::Question,
                                "Check the Antigravity draft. Vapor withheld Enter for the Opus retry.",
                            ))),
                            _ => {}
                        }
                        continue;
                    }
                }

                // Inline Codex earned-reset redemption: try claiming before rotating.
                let earned_reset_hint = active
                    .account
                    .usage
                    .as_ref()
                    .is_some_and(|u| u.earned_reset_available);
                let claim_untried = match &transcript_failure_id {
                    Some(fid) => reset_tried_transcript_id.as_deref() != Some(fid.as_str()),
                    None => reset_tried_epoch != Some(screen_epoch),
                };
                if active.provider == ProviderKind::Codex
                    && !advisory_only
                    && !limit.reported
                    && (earned_reset_hint || self.on_claim_reset.is_some())
                    && claim_untried
                    && let Some(cb) = &self.on_claim_reset
                {
                    if let Some(fid) = &transcript_failure_id {
                        reset_tried_transcript_id = Some(fid.clone());
                    } else {
                        reset_tried_epoch = Some(screen_epoch);
                    }
                    let resp = cb(&active.account);
                    if let Some(notice) = resp
                        .as_ref()
                        .and_then(|resp| reset_not_redeemed_notice(resp, &active.account))
                    {
                        host_out
                            .write_all(notice.as_bytes())
                            .and_then(|()| host_out.flush())
                            .map_err(|e| format!("failed to write earned-reset notice: {e}"))?;
                    }
                    if let Some(resp) = resp
                        && resp.status == ClaimResetStatus::Restored
                    {
                        let banner = format!(
                            "\r\n── Earned reset redeemed on {} ──\r\n",
                            active.account.label
                        );
                        host_out
                            .write_all(banner.as_bytes())
                            .and_then(|()| host_out.flush())
                            .map_err(|e| format!("failed to write earned-reset banner: {e}"))?;
                        emit_osc_force(
                            &mut host_out,
                            ProgramStatus::Working,
                            &format!("Earned reset redeemed on {}", active.account.label),
                            &mut last_osc_status,
                        )?;
                        self.emit_event(PoolEvent::LimitHit {
                            session_id: self.config.session_id.clone(),
                            account_id: active.account.id.clone(),
                            provider: active.provider,
                            reason: reason.to_string(),
                            resolved_by_reset: true,
                        });
                        suppressed_limit_epoch = Some(screen_epoch);
                        if let Some(fid) = transcript_failure_id {
                            consumed_transcript_failures.insert(fid);
                        }
                        router.forget_draft_at(input_at_detection);
                        limit.set_redeemed(router.enters() + active.enters_written.get());
                        continue;
                    }
                }

                if !advisory_only && !limit.reported {
                    limit.reported = true;
                    limit.enters_at = router.enters() + active.enters_written.get();
                    self.emit_event(PoolEvent::LimitHit {
                        session_id: self.config.session_id.clone(),
                        account_id: active.account.id.clone(),
                        provider: active.provider,
                        reason: reason.to_string(),
                        resolved_by_reset: false,
                    });
                    self.note_limited(&active.account);
                }

                // A limit callback can itself give the person time to respond.
                if !selection.current() {
                    continue;
                }

                // Ensure OSC 7501 blocked is emitted before transitioning to rotation.
                emit_osc_force(
                    &mut host_out,
                    ProgramStatus::Blocked,
                    reason,
                    &mut last_osc_status,
                )?;

                let (effects, _trace) = rotation.step(RotationInput::LimitDetected {
                    now_secs: now_secs(),
                    watermark: source_watermark,
                    reason: reason.to_string(),
                });

                self.switch_reason.replace(Some(reason.to_string()));
                self.switch_misses.borrow_mut().clear();
                // An Enter sent while the walk ran begins a new turn.
                if transcript_failure_id.is_none() && active.provider != ProviderKind::Antigravity {
                    router.forget_draft_at(input_at_detection);
                }
                let enters_before = router.enters() + active.enters_written.get();
                let input_before_walk = input_at_detection;
                let (outcome, delivery, before_lease) = self.drive_rotation_effects(
                    effects,
                    &mut rotation,
                    &mut active,
                    &mut pending_pty,
                    &mut host_out,
                    &mut last_osc_status,
                    &mut handoff_receipts,
                    &router,
                    WalkEvidence {
                        forward: prior,
                        source: stage::HandoffSource {
                            path: active_conversation.as_deref(),
                            action,
                            previous: pending.map(|p| p.bundle.as_ref()),
                        },
                        warning,
                        failure_id: transcript_failure_id.as_deref(),
                        reader: &failures,
                        input_at_detection,
                    },
                )?;

                heartbeat.follow(
                    rotation.active_lease().map(|lease| lease.token),
                    active.trail_source.clone(),
                    active.conversation_source.clone(),
                );
                if outcome == WalkOutcome::Withdrawn {
                    // The last check can consume EOF. Let the normal exit path
                    // settle the last frame before supervising another request.
                    if active.eof_seen {
                        continue;
                    }
                    // Progress is different from exhaustion. Never park a
                    // recovered client at a limit that it already left.
                    park = None;
                    parked_transcript_failure = None;
                    suppressed_limit_epoch = None;
                    if active.provider == ProviderKind::Antigravity {
                        if matches!(delivery, SwitchDelivery::RecheckLog) {
                            agy_limit.writer_seen = true;
                        } else {
                            // An identical redraw, even split by a resize,
                            // cannot undo input or recorded progress.
                            agy_limit.generation = None;
                        }
                    }
                    view = ScreenView::read(&active);
                    if matches!(delivery, SwitchDelivery::RecheckLog)
                        && let Some(observed) = &mut limit.codex_limit
                    {
                        observed.writer_seen = true;
                    }
                    limit.read(
                        view.classification,
                        router.enters() + active.enters_written.get(),
                    );
                    router.set_at_limit(is_limit_state(view.classification).is_some());
                } else if outcome == WalkOutcome::Committed {
                    agy_limit = AntigravityLimit::default();
                    if let Some(recorder) = &mut recovery {
                        recorder.follow(
                            &self.config,
                            &active.account,
                            self.mission_route.borrow().as_ref(),
                            active.child.process_id(),
                            active.native_id.as_deref(),
                            &mut host_out,
                        );
                    }
                    if let Some(fid) = transcript_failure_id {
                        consumed_transcript_failures.insert(fid);
                    }
                    // A verdict for the old PTY cannot answer a prompt in its replacement.
                    if let Some(record) = approver.client_switched(now_secs()) {
                        approver.emit(record);
                    }
                    oversight = session_oversight(active.provider);
                    approver.set_oversight(oversight);
                    let updated_judges = self.config.approvals.judges.effective_for(oversight);
                    approver.set_judge_deadline(updated_judges.review_deadline());
                    approver.set_review_route(active.review_route);
                    park = None;
                    limit_input = None;
                    warning_selection = None;
                    last_work_input = input_before_walk;
                    suppressed_limit_epoch = None;
                    parked_transcript_failure = None;
                    reset_tried_epoch = None;
                    reset_tried_transcript_id = None;
                    limit = LimitLatch::default();
                    // A new client is on screen; it was admitted before the swap.
                    answerer = FolderAnswerer::finished(Instant::now());
                    question_watch.note(RecoveryOutcome::Withdrawn, Instant::now());
                    continuation.client_replaced(unix_ms(active.started_at));
                    followup.client_replaced(unix_ms(active.started_at), selection.generation);
                    if let Some(mut old) = pending_handoff.take() {
                        old.finish_check(RecoveryOutcome::Limited);
                    }
                    if let SwitchDelivery::Handoff {
                        bundle,
                        submission,
                        check,
                    } = delivery
                        && selection.current()
                    {
                        // A partial recap stays a recap across a second limit.
                        let action = if stage::is_recap_prompt(&bundle.continuation_prompt) {
                            stage::HandoffAction::Recap
                        } else {
                            action
                        };
                        let completed = completed
                            .filter(|turn| !fresh_codex || matches_codex_answer(turn, &bundle))
                            .map(|turn| recap_source(turn, &bundle));
                        if submission != Submission::BeforeEnter
                            && action == stage::HandoffAction::Recap
                        {
                            followup.expect_recap(
                                typed_input::join_lines(&bundle.continuation_prompt),
                                completed.clone(),
                            );
                        }
                        pending_handoff = Some(PendingHandoff {
                            bundle,
                            check,
                            action,
                            completed,
                            generation: selection.generation,
                            submission,
                        });
                    }
                    followup_cancel.cancel();
                    inbox.client_replaced();
                    seen_conversation_resets = router.conversation_resets(active.provider);
                    seen_conversation_enters = router.enters();
                    check_conversation_at = None;
                    check_conversation_retry_at = None;
                    reset_from_native_id = None;
                    failures = FailureReader::new(&active, &self.config.cwd);
                    tracker = StatusTracker::new(
                        self.config.session_id.clone(),
                        Instant::now(),
                        self.config.pace,
                    );
                    view = ScreenView::read(&active);
                } else {
                    suppressed_limit_epoch = Some(active.screen.screen_epoch());
                    if let Some(fid) = &transcript_failure_id {
                        parked_transcript_failure = Some(fid.clone());
                    }
                    limit.set_walked(enters_before, advisory_only);
                    // The rotation may have taken in more of the client's output
                    // while it waited: a turn that began meanwhile ends the latch.
                    view = ScreenView::read(&active);
                    if at_work(view.classification) {
                        parked_transcript_failure = None;
                    }
                    let still_at_limit = is_limit_state(view.classification).is_some()
                        || parked_transcript_failure.is_some();
                    router.set_at_limit(still_at_limit);
                    let held = limit.read(
                        view.classification,
                        router.enters() + active.enters_written.get(),
                    );
                    // With no replacement, keep the original visible and
                    // choose only the client's option to wait here.
                    if held == LimitHold::Release {
                        suppressed_limit_epoch = None;
                    } else if still_at_limit {
                        let images = rotation.queued_prompts().iter().any(|p| p.has_images);
                        let (waiting, wait) = self.park_at_limit(
                            &active.account,
                            images,
                            selection.generation,
                            &before_lease,
                        );
                        park = Some(waiting);
                        let notice = rotation_wait_notice(wait, &self.switch_misses.borrow());
                        host_out
                            .write_all(notice.as_bytes())
                            .and_then(|()| host_out.flush())
                            .map_err(|e| format!("failed to write wait notice: {e}"))?;
                        tracker.set_hold(Some(Status::needs_you(
                            AttentionKind::Limit,
                            rotation_failed_headline(
                                reason,
                                claude_limited_model(&active.screen).as_ref(),
                                &self.switch_misses.borrow(),
                            ),
                        )));
                    }
                }
            }

            // ---- Supervision, on every pass: after output and on every quiet tick. ----
            let now = Instant::now();
            let typed_ago = router.since_last_typed();
            let mut selection = router.selection();
            if let Some(first) = approver.menu_input_start() {
                selection.generation = first;
            }
            let policy = self.approval_control.current();
            if policy != last_policy {
                // A disable and re-enable can occur between two frames. Nothing queued
                // by the earlier policy is an answer under the new one.
                let interrupted =
                    last_policy.enabled || policy.revision > last_policy.revision.saturating_add(1);
                let now_ms = unix_ms(SystemTime::now());
                followup.policy_changed(now_ms);
                if let Some(pending) = &mut pending_handoff {
                    pending.completed = None;
                }
                followup_cancel.cancel();
                if interrupted {
                    continuation.client_replaced(now_ms);
                    answerer.yield_current();
                    active.copier.yield_current();
                }
                if let Some(record) =
                    approver.apply_session_policy(policy.enabled, interrupted, now_secs())
                {
                    refresh_work |= record.state.is_final();
                    approver.report_approval(
                        record,
                        &active,
                        &mut host_out,
                        &mut last_osc_status,
                    )?;
                }
                last_policy = policy;
            }
            if may_prewarm
                && approver.activation.changed(
                    policy,
                    &active.account.id,
                    oversight,
                    active.review_route != ReviewRoute::Terminal,
                )
            {
                if policy.enabled && active.review_route == ReviewRoute::Terminal {
                    let transport = Arc::clone(&self.transport);
                    let control = self.approval_control.clone();
                    approver.standby.activate(
                        self.config.approvals.judges.effective_for(oversight),
                        active.account.id.clone(),
                        move || control.current() == policy,
                        move || transport.list_accounts().ok(),
                    );
                } else {
                    approver.standby.disable();
                }
            }
            active.observe_launch_choice(
                &self.approval_control,
                &view,
                router.input.selections_read.load(Ordering::SeqCst),
            );
            self.approval_control.if_current(policy, || {
                active.answer_folder(
                    now,
                    &mut answerer,
                    view.folder_question.as_ref(),
                    Some(selection),
                );
                active.answer_copy(now, view.account_copy.as_ref(), Some(selection));
            });
            if (!policy.enabled && (view.folder_question.is_some() || view.account_copy.is_some()))
                || (view.folder_question.is_some()
                    && (!self.config.auto_approve_folder || answerer.left_to_person().is_some()))
                || (view.account_copy.is_some()
                    && (!active.copier.enabled() || active.copier.left_to_person().is_some()))
            {
                active.choice_audit.waiting();
            }
            // A session parked at its limit answers Claude's limit menu with the choice to
            // wait here, so the client continues on its own at its reset. One key at a time,
            // each read back before the next, and Enter only on that choice. Never a paid
            // choice, and nothing once a person typed while the session waited.
            if let Some(p) = park.as_mut()
                && !p.answered
                && active.provider == ProviderKind::Claude
                && let Some(LimitInput {
                    keys: input_generation,
                    ..
                }) = limit_input
            {
                let pace = self.config.pace;
                if !router.input_current(input_generation) || p.keys >= PARK_KEYS {
                    p.answered = true;
                } else if now.duration_since(active.last_output) >= pace.output_quiet
                    // The client must have redrawn since the last key, so the pointer read
                    // next is where that key put it.
                    && p.last_key.is_none_or(|at| {
                        active.last_change > at
                            && now.duration_since(at) >= pace.settle + pace.output_quiet
                    })
                {
                    match active.rx.try_recv() {
                        Ok(event) => pending_output = Some(event),
                        Err(mpsc::TryRecvError::Empty) => {
                            if let Ok(Some(step)) =
                                active.step_to_limit_wait(&router, input_generation)
                            {
                                p.keys += 1;
                                p.last_key = Some(now);
                                p.answered = step == vapor_vt::FolderStep::Confirm;
                            }
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {}
                    }
                }
            }
            let current_resets = router.conversation_resets(active.provider);
            if current_resets != seen_conversation_resets {
                seen_conversation_resets = current_resets;
                reset_from_native_id = matches!(
                    active.provider,
                    ProviderKind::Codex | ProviderKind::Antigravity
                )
                .then(|| active.native_id.clone())
                .flatten();
                inbox.conversation_reset();
                if let Some(link) = inbox_link {
                    link.request_reset();
                }
                if active.provider == ProviderKind::Codex && active.conversation_source.is_some() {
                    check_conversation_at = Some(now + Duration::from_millis(300));
                    check_conversation_retry_at = Some(now + Duration::from_millis(1200));
                }
            }
            let current_conv_enters = router.enters();
            if current_conv_enters != seen_conversation_enters {
                seen_conversation_enters = current_conv_enters;
                if active.provider == ProviderKind::Codex && active.conversation_source.is_some() {
                    check_conversation_at = Some(now + Duration::from_millis(300));
                    check_conversation_retry_at = Some(now + Duration::from_millis(1200));
                }
            }
            if check_conversation_at.is_some_and(|at| now >= at) {
                check_conversation_at = None;
                heartbeat.check_conversation();
            } else if check_conversation_retry_at.is_some_and(|at| now >= at) {
                check_conversation_retry_at = None;
                // If a typed `/new` did not switch conversations (for example inside a
                // modal), do not suppress a later picker-based switch from the same id.
                if reset_from_native_id.as_deref() == active.native_id.as_deref() {
                    reset_from_native_id = None;
                }
                heartbeat.check_conversation();
            }
            let copied = self.record_native_copy(&mut active, now);
            if copied
                && let (Some(lease), Some(pid), Some(id)) = (
                    rotation.active_lease(),
                    active.child.process_id(),
                    active.native_id.as_deref(),
                )
            {
                heartbeat.sync_conversation(lease.token, pid, id);
            }
            let observed_conv = rotation
                .active_lease()
                .zip(
                    active
                        .conversation_source
                        .as_ref()
                        .or(active.trail_source.as_ref())
                        .map(|source| source.pid),
                )
                .and_then(|(lease, pid)| heartbeat.take_conversation_change(lease.token, pid));
            let discovered = if let Some(id) = observed_conv
                && active.native_id.as_deref() != Some(id.as_str())
            {
                let prior = active.native_id.replace(id);
                if let Some(old) = prior
                    && matches!(
                        active.provider,
                        ProviderKind::Codex | ProviderKind::Antigravity
                    )
                {
                    check_conversation_at = None;
                    check_conversation_retry_at = None;
                    if reset_from_native_id.take().as_deref() != Some(old.as_str()) {
                        inbox.conversation_reset();
                        if let Some(link) = inbox_link {
                            link.request_reset();
                        }
                    }
                }
                true
            } else {
                false
            };
            if copied || discovered {
                if copied && let Some(recorder) = &mut recovery {
                    recorder.follow(
                        &self.config,
                        &active.account,
                        self.mission_route.borrow().as_ref(),
                        active.child.process_id(),
                        active.native_id.as_deref(),
                        &mut host_out,
                    );
                }
                failures.set_native_id(active.native_id.as_deref());
                if let Some(cb) = &self.on_spawn {
                    cb(
                        std::process::id(),
                        &self.config.session_id,
                        &active.account.id,
                        active.account.provider,
                        active.native_id.as_deref(),
                    );
                }
            }
            // Verdicts that came back, then the request on screen. A frame part-way drawn
            // is not read: a request does not leave the screen while it is redrawn.
            while let Ok((judged_policy, approval_id, result)) = judged_rx.try_recv() {
                if judged_policy != policy || !approver.awaiting_verdict(&approval_id) {
                    continue;
                }
                let received = Instant::now();
                let decision = approver.judged_for_session(
                    &self.approval_control,
                    policy,
                    &approval_id,
                    result,
                    now_secs(),
                );
                // A policy change during delivery leaves the result unused.
                if !approver.awaiting_verdict(&approval_id) {
                    self.health.review_stage(
                        &approval_id,
                        health::ReviewStage::VerdictReceived,
                        received,
                    );
                }
                if let Some(record) = decision {
                    refresh_work |= record.state.is_final();
                    approver.report_approval(
                        record,
                        &active,
                        &mut host_out,
                        &mut last_osc_status,
                    )?;
                }
            }
            if self.approval_control.current() == policy {
                let stamp = now_secs();
                let frame = active.approval_frame(&view, now);
                // Input before this frame belongs to the request being replaced.
                // During an unfinished redraw input immediately stops the review.
                let before = if matches!(
                    frame,
                    ApprovalFrame::Incomplete | ApprovalFrame::SettlingProgress(_)
                ) {
                    router.selection().generation
                } else {
                    before_selection.generation
                };
                approver.input_before_display(now, before);
                let mut step = approver.observe_before_input(
                    now,
                    stamp,
                    frame,
                    None,
                    active.provider,
                    &active.account.id,
                    &facts,
                    || active.screen.tail_text(40),
                    &active.modes,
                );
                let visible = matches!(frame, ApprovalFrame::Visible(..));
                if visible {
                    approver.keep_selection(
                        now,
                        stamp,
                        MenuInput {
                            menu_start: selection.generation,
                            before_display: before_selection.read,
                            current: router.selection().generation,
                        },
                        &mut step,
                    );
                }
                if visible
                    && selection.current()
                    && active.output_current()
                    && self.approval_control.current() == policy
                {
                    let wake = active.wake_tx.clone();
                    approver.advance_checks(
                        Instant::now(),
                        stamp,
                        &facts,
                        || active.screen.tail_text(40),
                        move || {
                            let _ = wake.send(PtyEvent::Wake);
                        },
                        &mut step,
                    );
                }
                // A judge may finish before the first event is delivered.
                active.start_review_clock(&self.health, &approver, &step.records);
                if let Some(key) = step.keys {
                    self.approval_control.if_current(policy, || {
                        active.send_approval_key(key, || selection.current(), &mut approver);
                    });
                    if let Some((id, written)) = approver.written_answer() {
                        self.health
                            .review_stage(id, health::ReviewStage::AnswerWritten, written);
                    }
                }
                if let Some((approval_id, prompt)) =
                    approver.dispatch_review(step.judge, visible && active.output_current())
                    && selection.current()
                    && let Some((deadline, pending)) = approver.watch_judgment(&approval_id)
                {
                    let pending = selection.while_current(pending);
                    let transport = Arc::clone(&self.transport);
                    let judges = self.config.approvals.judges.effective_for(oversight);
                    let judge = self.judge.clone();
                    let session_account = active.account.id.clone();
                    let standby = approver
                        .standby
                        .ticket()
                        .with_deadline(deadline)
                        .with_clock(self.health.reviewer_clock(&approval_id));
                    let done = judged_tx.clone();
                    let wake = active.wake_tx.clone();
                    let gate = self.approval_control.clone();
                    let health = self.health.clone();
                    std::thread::spawn(move || {
                        let mark = |stage| health.review_stage(&approval_id, stage, Instant::now());
                        let result = judge_with_accounts(
                            &gate,
                            policy,
                            pending,
                            || {
                                mark(health::ReviewStage::LookupStarted);
                                let accounts = if judge.is_some() {
                                    Ok(Vec::new())
                                } else {
                                    transport.list_accounts()
                                };
                                mark(health::ReviewStage::LookupFinished);
                                accounts
                            },
                            |accounts, current| match &judge {
                                Some(judge) => judge(&prompt).map_err(ReviewFailure::Unavailable),
                                None => standby.review_while(
                                    &judges,
                                    accounts,
                                    Some(&session_account),
                                    &prompt,
                                    current,
                                ),
                            },
                        );
                        let Some(result) = result else {
                            return;
                        };
                        mark(health::ReviewStage::VerdictReady);
                        drop(health);
                        let _ = done.send((policy, approval_id, result));
                        let _ = wake.send(PtyEvent::Wake);
                    });
                }
                for record in step.records {
                    refresh_work |= record.state.is_final();
                    approver.report_approval(
                        record,
                        &active,
                        &mut host_out,
                        &mut last_osc_status,
                    )?;
                }
            }
            let answering = policy.enabled
                && (answerer.answering(now) || approver.engaged() || active.copier.answering(now));

            // Count a continuous client question once, including split repaints.
            // A panel leaving the screen proves only that it cleared.
            if active.output_current()
                && active.screen.frame_complete()
                && active.screen.drawn_since_resize()
            {
                if view.person_question() {
                    if question_watch.last().is_none() {
                        question_watch.begin(RecoveryKind::Question, now);
                    }
                } else if view.at_empty_prompt
                    || at_work(view.classification)
                    || is_limit_state(view.classification).is_some()
                {
                    question_watch.note(RecoveryOutcome::Cleared, now);
                }
            }
            let had_blocked_handoff = active.blocked_handoff.is_some();
            if let Some(pending) = &mut pending_handoff
                && selection.current()
                && !exit_requested
            {
                match pending.verify(&active, &view, &mut failures, now, self.config.pace) {
                    HandoffNotice::Unchanged => {}
                    HandoffNotice::Clear => active.blocked_handoff = None,
                    HandoffNotice::Show => {
                        let blocked = PromptDelivery::Unconfirmed
                            .blocked(&active.account.label, false)
                            .expect("an unconfirmed handoff needs attention");
                        let path = stage::handoff_json_path(
                            &self.config.handoff_dir,
                            &pending.bundle.handoff_id,
                        );
                        writeln!(
                            &mut host_out,
                            "\r\n[vapor] Resume from the handoff file at {}\r",
                            path.to_string_lossy().escape_debug()
                        )
                        .and_then(|()| active.paint_screen(&mut host_out))
                        .map_err(|e| format!("failed to show the saved handoff: {e}"))?;
                        emit_osc_force(
                            &mut host_out,
                            ProgramStatus::Blocked,
                            &blocked.message,
                            &mut last_osc_status,
                        )?;
                        active.blocked_handoff = Some(blocked);
                    }
                }
            }
            let verifying_handoff = pending_handoff.as_ref().is_some_and(|p| p.check.is_some());
            if std::mem::take(&mut active.screen_reset) {
                tracker.forget_base();
                self.health.refresh_activity(&tracker);
                refresh_work = true;
            }
            // A startup Idle or a stale editor repaint is not a delivery
            // receipt. Never publish it between the switch and the first
            // confirmation, question or request to check the saved handoff.
            let supervision = active
                .supervision_status(&view)
                .filter(|status| !verifying_handoff || status.activity != SessionActivity::Idle);
            let fresh_status = supervision.is_some();
            if let Some(status) = supervision {
                if had_blocked_handoff {
                    if let Some(blocked) = &active.blocked_handoff {
                        // The forwarded bytes can contain a native Idle status even while the
                        // paid choice or unsent draft is still on screen.
                        if client_reported {
                            emit_osc_force(
                                &mut host_out,
                                ProgramStatus::Blocked,
                                &blocked.message,
                                &mut last_osc_status,
                            )?;
                        }
                    } else if !client_reported {
                        let state = match status.activity {
                            SessionActivity::Working => ProgramStatus::Working,
                            SessionActivity::Idle => ProgramStatus::Idle,
                            SessionActivity::NeedsYou => ProgramStatus::Blocked,
                        };
                        let message = status.attention.as_ref().map_or("", |(_, detail)| detail);
                        emit_osc_force(&mut host_out, state, message, &mut last_osc_status)?;
                    }
                }
                let status = if active.screen.frame_complete() && active.screen.drawn_since_resize()
                {
                    status.with_working_frame(active.provider, active.screen.grid())
                } else {
                    status
                };
                tracker.set_base(status);
            }
            active.sync_permission(
                &mut tracker,
                active.pending_question(&view, answering),
                approver.notice(),
                &mut host_out,
                &mut last_osc_status,
            )?;
            // A person who is typing, or a turn that is running, has taken it from here.
            if (tracker.hold_kind() == Some(AttentionKind::Error) || tracker.wrapper_question())
                && (tracker.is_working()
                    || typed_ago.is_some_and(|ago| ago < Duration::from_secs(2)))
            {
                tracker.set_hold(None);
            }

            let at_empty_prompt = view.at_empty_prompt
                && !verifying_handoff
                && tracker.is_idle()
                && active.screen.frame_complete()
                && rotation.phase() == RotationPhase::Running;
            let now_ms = unix_ms(SystemTime::now());
            let last_typed_ms = typed_ago.map(|ago| {
                now_ms.saturating_sub(u64::try_from(ago.as_millis()).unwrap_or(u64::MAX))
            });
            let seen = Observed {
                now,
                now_ms,
                at_empty_prompt,
                working: tracker.is_working(),
                last_typed_ms,
                clear_to_submit: !verifying_handoff
                    && view.dialog.is_none()
                    && view.folder_question.is_none()
                    && view.account_copy.is_none()
                    && osc_status_for_screen(view.classification) != Some(ProgramStatus::Blocked)
                    && tracker.is_idle()
                    && tracker.hold_kind().is_none()
                    && rotation.phase() == RotationPhase::Running,
            };
            if !exit_requested
                && at_empty_prompt
                && tracker.hold_kind().is_none()
                && checkpoint_check.elapsed() >= Duration::from_millis(400)
                && let Some(run) = self.config.mission_run_id.as_deref()
            {
                checkpoint_check = Instant::now();
                if crate::trail::mission_checkpointed(run)
                    && active
                        .send_turn(b"\x04", &router, input_at_detection)
                        .unwrap_or(false)
                {
                    exit_requested = true;
                }
            }
            // Both automatic paths need the complete sentence in the focused
            // editor. A different draft, a dialog or a clipped echo cannot submit.
            let draft_shown = |text: &str| {
                view.approval.is_none()
                    && vapor_vt::prompt_echo(to_vt_provider(active.provider), &active.screen, text)
                        == Some(vapor_vt::PromptEcho::Complete)
            };
            // A message accepted for this wrapper always takes priority over a checkpoint reminder.
            if let Some(link) = inbox_link {
                link.receive(&mut inbox);
            }
            let mut reminder_owns_frame = false;
            if let Some(reminder) = self.checkpoint_reminder.as_mut() {
                use crate::checkpoint_reminder::{Action, Frame, MESSAGE};
                let input = input_at_detection;
                let blocked = exit_requested
                    || tracker.hold_kind().is_some()
                    || rotation.phase() != RotationPhase::Running
                    || view.approval.is_some()
                    || view.account_copy.is_some()
                    || view.folder_question.is_some()
                    || inbox.holding()
                    || continuation.typing()
                    || followup.typing()
                    || active.blocked_handoff.is_some()
                    || offers_paid_usage(&active.screen);
                let complete = active.screen.drawn_since_resize() && active.screen.frame_complete();
                let action = reminder.tick(Frame {
                    seen,
                    policy,
                    input,
                    blocked,
                    epoch: active.screen.screen_epoch(),
                    exact_draft: complete && reminder.holds_composer() && draft_shown(MESSAGE),
                });
                reminder_owns_frame = reminder.holds_composer() || action != Action::None;
                if action != Action::None {
                    let bytes = match action {
                        Action::Paste => active.modes.typed_text(MESSAGE).ok(),
                        Action::Enter => Some(vec![b'\r']),
                        Action::None => None,
                    };
                    let wrote = complete
                        && bytes.is_some_and(|bytes| {
                            matches!(
                                self.approval_control.if_current(policy, || {
                                    active.send_turn_while(&bytes, &router, input, || {
                                        reminder.request_current(
                                            Instant::now(),
                                            unix_ms(SystemTime::now()),
                                        )
                                    })
                                }),
                                Some(Ok(true))
                            )
                        });
                    if !wrote {
                        reminder.retire();
                    }
                    if wrote
                        && action == Action::Enter
                        && let Some(run) = self.config.mission_run_id.as_deref()
                    {
                        let _ = crate::mission_checkpoint::reminder_submitted(run);
                    }
                }
            }
            let next_action = if exit_requested || !policy.enabled || reminder_owns_frame {
                ContinueAction::Nothing
            } else {
                // A message being typed owns the composer until it is settled.
                let seen = Observed {
                    at_empty_prompt: seen.at_empty_prompt && !inbox.holding(),
                    clear_to_submit: seen.clear_to_submit
                        && !inbox.typing()
                        && !approver.engaged()
                        && view.approval.is_none()
                        && !view.model_change
                        && view.dialog.is_none()
                        && active.blocked_handoff.is_none()
                        && !router.has_draft()
                        && !offers_paid_usage(&active.screen),
                    ..seen
                };
                if followup.typing() {
                    ContinueAction::Nothing
                } else {
                    continuation.tick_in_editor(
                        seen,
                        &active.modes,
                        &mut || failures.continuation_failure(active.last_change),
                        draft_shown,
                    )
                }
            };
            match next_action {
                ContinueAction::Type(bytes) => {
                    if !matches!(
                        self.approval_control
                            .if_current(policy, || active.send_turn(
                                &bytes,
                                &router,
                                input_at_detection
                            )),
                        Some(Ok(true))
                    ) {
                        continuation.withheld();
                    } else if bytes == b"\r" {
                        continuation.submitted(seen);
                    }
                }
                ContinueAction::GaveUp(summary) => tracker.set_hold(Some(Status::needs_you(
                    AttentionKind::Error,
                    format!("Stopped retrying after repeated errors: {summary}"),
                ))),
                ContinueAction::Refused(refused) => tracker.set_hold(Some(Status::needs_you(
                    AttentionKind::Error,
                    format!("Vapor did not continue the turn: {refused}"),
                ))),
                ContinueAction::Nothing => {}
            }

            // Messages the daemon holds for this session, typed under the same rules.
            let inbox_child = {
                let child = active.child.process_id().unwrap_or(0);
                if rotation.active_lease().is_some_and(|lease| {
                    lease.session_id == self.config.session_id
                        && lease.provider == active.provider
                        && lease.account_id == active.account.id
                }) {
                    child
                } else {
                    0
                }
            };
            let inbox_no_dialogs_base = !verifying_handoff
                && view.dialog.is_none()
                && view.folder_question.is_none()
                && view.account_copy.is_none()
                && view.approval.is_none()
                && osc_status_for_screen(view.classification) != Some(ProgramStatus::Blocked)
                && tracker.hold_kind().is_none()
                && rotation.phase() == RotationPhase::Running
                && !continuation.typing()
                && !reminder_owns_frame
                && !exit_requested;
            if let Some(link) = inbox_link {
                if let Some(supports_btw) = &link.supports_btw {
                    let cap = active.provider.supports_btw();
                    if supports_btw.load(Ordering::Relaxed) != cap {
                        supports_btw.store(cap, Ordering::Relaxed);
                    }
                }
                let no_dialogs_or_block = inbox_no_dialogs_base && !followup.typing();
                let (mut inbox_seen, _, _) = compute_inbox_readiness(
                    seen,
                    view.at_empty_prompt,
                    view.at_empty_working_composer,
                    active.screen.frame_complete() && rotation.phase() == RotationPhase::Running,
                    no_dialogs_or_block,
                    tracker.is_idle(),
                    tracker.is_working(),
                    inbox.holding(),
                    link.readiness.is_some(),
                );
                inbox.verify_selection_recipient(
                    inbox_child,
                    active.provider,
                    &active.account.id.0,
                );
                if inbox.confirming_reply() {
                    inbox_seen.at_empty_prompt &= active.output_current();
                }
                let allow_working_draft = inbox.typing_allows_working();
                let mut inbox_draft_shown = |text: &str| {
                    let echo = if allow_working_draft {
                        vapor_vt::prompt_echo_while_working(
                            to_vt_provider(active.provider),
                            &active.screen,
                            text,
                        )
                    } else {
                        vapor_vt::prompt_echo(to_vt_provider(active.provider), &active.screen, text)
                    };
                    view.approval.is_none() && matches!(echo, Some(vapor_vt::PromptEcho::Complete))
                };
                match inbox.tick(inbox_seen, &active.modes, &mut inbox_draft_shown) {
                    InboxAction::Type(bytes) => {
                        match active.send_turn(&bytes, &router, input_at_detection) {
                            Ok(true) => {}
                            Ok(false) => inbox.withheld(),
                            Err(_) => inbox.write_failed(),
                        }
                    }
                    InboxAction::Settled { id, outcome } => (link.settle)(id, outcome),
                    InboxAction::Nothing => {}
                }
            }

            // Automatic follow-up on finished turns with reasonable remaining work.
            {
                let followup_blocked = exit_requested
                    || verifying_handoff
                    || tracker.hold_kind().is_some()
                    || rotation.phase() != RotationPhase::Running
                    || view.approval.is_some()
                    || view.account_copy.is_some()
                    || view.folder_question.is_some()
                    || view.model_change
                    || view.dialog.is_some()
                    || active.blocked_handoff.is_some()
                    || offers_paid_usage(&active.screen)
                    || router.has_draft()
                    || approver.engaged()
                    || answerer.answering(now)
                    || active.copier.answering(now)
                    || reminder_owns_frame
                    || continuation.typing()
                    || inbox.typing()
                    || (!followup.typing() && inbox.holding());
                let idle_non_modal = view.approval.is_none()
                    && view.folder_question.is_none()
                    && view.account_copy.is_none()
                    && !view.model_change
                    && view.dialog.is_none()
                    && is_limit_state(view.classification).is_none()
                    && !offers_paid_usage(&active.screen);
                if let Some(recorder) = &mut recovery {
                    let working = tracker.is_working()
                        && !followup_blocked
                        && idle_non_modal
                        && !followup.typing()
                        && !view.at_empty_prompt
                        && (at_work(view.classification)
                            || active.native_activity() == SessionActivity::Working);
                    if let Some(id) = recorder.observe(
                        &self.config.session_id,
                        working,
                        policy.enabled,
                        self.approval_control.earlier_terminal.get(),
                        &mut host_out,
                    ) && active.native_id.as_ref() != Some(&id)
                    {
                        let prior = active.native_id.replace(id.clone());
                        failures.set_native_id(active.native_id.as_deref());
                        if let (Some(lease), Some(pid)) =
                            (rotation.active_lease(), active.child.process_id())
                        {
                            heartbeat.sync_conversation(lease.token, pid, &id);
                        }
                        if let Some(old) = prior
                            && matches!(
                                active.provider,
                                ProviderKind::Codex | ProviderKind::Antigravity
                            )
                        {
                            check_conversation_at = None;
                            check_conversation_retry_at = None;
                            if reset_from_native_id.take().as_deref() != Some(old.as_str()) {
                                inbox.conversation_reset();
                                if let Some(link) = inbox_link {
                                    link.request_reset();
                                }
                            }
                        }
                        if let Some(cb) = &self.on_spawn {
                            cb(
                                std::process::id(),
                                &self.config.session_id,
                                &active.account.id,
                                active.provider,
                                Some(&id),
                            );
                        }
                    }
                }
                let screen_settled = active.screen.drawn_since_resize()
                    && active.screen.frame_complete()
                    && active.output_current();
                let followup_selection = router.selection();
                let mut read_turn = || match failures.read_completed_turn(active.last_change) {
                    CompletedTurnRead::Found(turn) => TurnRead::Ready(TurnSnapshot {
                        id: turn.id,
                        at_ms: turn.at_ms,
                        user_prompt: turn.user_prompt,
                        assistant_response: turn.assistant_response,
                        recent_turns: turn.recent_turns,
                        from_screen_tail: false,
                        has_active_background: turn.has_active_background,
                        has_pending_question: turn.has_pending_question,
                    }),
                    CompletedTurnRead::Pending => TurnRead::Pending,
                    CompletedTurnRead::NotCompleted => TurnRead::None,
                    CompletedTurnRead::NoTranscript => {
                        let raw_tail = active.screen.tail_text(100);
                        let clean = vapor_core::approval::redact_secrets(
                            &vapor_providers::antigravity::sanitize_public_screen_tail(&raw_tail),
                        );
                        let trimmed = clean.trim();
                        if trimmed.is_empty() {
                            return TurnRead::None;
                        }
                        TurnRead::Ready(TurnSnapshot {
                            id: screen_turn_id(trimmed),
                            at_ms: 0,
                            user_prompt: None,
                            assistant_response: trimmed.to_owned(),
                            recent_turns: Vec::new(),
                            from_screen_tail: true,
                            has_active_background: false,
                            has_pending_question: false,
                        })
                    }
                };
                let mut check_floor = |prompt: &str| {
                    let branch = checked_out_branch(Path::new(&facts.cwd));
                    let floor_facts = vapor_core::approval::FloorFacts {
                        cwd: &facts.cwd,
                        home: facts.home.as_deref(),
                        branch: branch.as_deref(),
                    };
                    vapor_core::followup::followup_floor(prompt, &floor_facts)
                };
                let mut followup_draft_shown = |text: &str| draft_shown(text);
                let action = followup.tick(
                    FollowupFrame {
                        seen,
                        policy,
                        selection_generation: followup_selection.generation,
                        blocked: followup_blocked,
                        idle_non_modal,
                        screen_settled,
                        screen_epoch: active.screen.screen_epoch(),
                    },
                    active.provider,
                    &facts.cwd,
                    facts.task.as_deref(),
                    &active.modes,
                    &mut read_turn,
                    &mut check_floor,
                    &mut followup_draft_shown,
                );
                if !followup.judging() {
                    followup_cancel.cancel();
                }
                match action {
                    FollowupAction::Nothing => {}
                    FollowupAction::StartJudge {
                        turn_id,
                        prompt,
                        selection_generation,
                        policy: judged_policy,
                    } => {
                        let (tx, rx) = mpsc::channel::<FollowupReviewResult>();
                        followup.set_pending_judge(
                            turn_id,
                            selection_generation,
                            judged_policy,
                            rx,
                        );
                        let cancel = Arc::new(AtomicBool::new(false));
                        followup_cancel.replace(Arc::clone(&cancel));
                        let transport = Arc::clone(&self.transport);
                        let judges = self.config.approvals.judges.effective_for(oversight);
                        let custom_judge = self.followup_judge.clone();
                        let attempts = followup.watch.judge_attempts();
                        let session_account = active.account.id.clone();
                        let gate = self.approval_control.clone();
                        let wake = active.wake_tx.clone();
                        let current = followup_selection.while_current(move || {
                            !cancel.load(Ordering::Acquire) && gate.current() == judged_policy
                        });
                        std::thread::spawn(move || {
                            let result = if !current() {
                                Err(ReviewFailure::Unavailable(
                                    "The follow-up check was cancelled.".into(),
                                ))
                            } else if let Some(judge) = custom_judge {
                                judge(&prompt).map_err(ReviewFailure::Unavailable)
                            } else {
                                match transport.list_accounts() {
                                    Ok(accounts) if current() => {
                                        let deadline = Instant::now() + judges.review_deadline();
                                        vapor_providers::judge::run_followup_judge_observed(
                                            &judges,
                                            &accounts,
                                            Some(&session_account),
                                            &prompt,
                                            Some(deadline),
                                            current,
                                            attempts,
                                        )
                                    }
                                    Ok(_) => Err(ReviewFailure::Unavailable(
                                        "The follow-up check was cancelled.".into(),
                                    )),
                                    Err(err) => Err(ReviewFailure::Unavailable(err)),
                                }
                            };
                            let _ = tx.send(result);
                            let _ = wake.send(PtyEvent::Wake);
                        });
                    }
                    FollowupAction::Paste { bytes, .. } => {
                        // Drain any already-claimed person reply before revoking `InboxWatch`
                        // so a reply sitting in `link.messages` still passes `take_claim` and
                        // preempts the automated follow-up; then revoke idle claims and drain
                        // once more to catch any message queued in the gap before pasting.
                        if let Some(link) = inbox_link {
                            link.receive(&mut inbox);
                            if !inbox.holding() {
                                if let Some(slot) = &link.inbox_recipient {
                                    slot.recipient
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .observe(
                                            inbox_child,
                                            active.provider,
                                            &active.account.id.0,
                                            false,
                                        );
                                }
                                if let Some(readiness) = &link.readiness {
                                    readiness.store(
                                        SessionDeliveryState::HumanActive.to_u8(),
                                        Ordering::Relaxed,
                                    );
                                }
                                link.idle.store(false, Ordering::Relaxed);
                                link.receive(&mut inbox);
                            }
                        }
                        if inbox.holding()
                            || !matches!(
                                self.approval_control.if_current(policy, || {
                                    active.send_turn_if(&bytes, || {
                                        !router.has_draft() && followup_selection.current()
                                    })
                                }),
                                Some(Ok(true))
                            )
                        {
                            followup.withheld();
                        }
                    }
                    FollowupAction::Enter => {
                        if !matches!(
                            self.approval_control.if_current(policy, || {
                                active.send_turn_if(b"\r", || {
                                    !router.has_draft() && followup_selection.current()
                                })
                            }),
                            Some(Ok(true))
                        ) {
                            followup.withheld();
                        } else {
                            followup.watch.note(RecoveryOutcome::Submitted, now);
                        }
                    }
                }
            }

            // Publish inbox readiness and claim eligibility AFTER `followup.tick()` so a
            // newly started follow-up paste cannot advertise `IdlePrompt` to the daemon poller.
            if let Some(link) = inbox_link {
                let no_dialogs_or_block = inbox_no_dialogs_base && !followup.typing();
                let (_, delivery_state, poll_ready) = compute_inbox_readiness(
                    seen,
                    view.at_empty_prompt,
                    view.at_empty_working_composer,
                    active.screen.frame_complete() && rotation.phase() == RotationPhase::Running,
                    no_dialogs_or_block,
                    tracker.is_idle(),
                    tracker.is_working(),
                    inbox.holding(),
                    link.readiness.is_some(),
                );
                if let Some(readiness) = &link.readiness {
                    let encoded = delivery_state.to_u8();
                    if readiness.load(Ordering::Relaxed) != encoded {
                        readiness.store(encoded, Ordering::Relaxed);
                    }
                }
                // A busy wrapper can advertise queueing. Only an idle one can claim a reply.
                let poll_ready = poll_ready
                    || (link.inbox_recipient.is_some() && !inbox.holding() && !followup.typing());
                if link.idle.load(Ordering::Relaxed) != poll_ready {
                    link.idle.store(poll_ready, Ordering::Relaxed);
                }
                if let Some(slot) = &link.inbox_recipient {
                    let idle = delivery_state == SessionDeliveryState::IdlePrompt
                        && tracker.is_idle()
                        && !followup.typing()
                        && !router.has_draft()
                        && router.input_current(input_at_detection)
                        && active.output_current();
                    let changed = slot
                        .recipient
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .observe(inbox_child, active.provider, &active.account.id.0, idle);
                    if changed && poll_ready && inbox_child != 0 {
                        slot.wake.notify_one();
                    }
                }
            }

            // A handoff refusal can arrive before the client opens its log.
            // Give the writer its bounded window before reporting
            // that the person needs to act on a limit we can handle.
            let checking_limit = screen_limit.is_some()
                && writer_recheck
                    .is_some_and(|retry| retry.misses <= 6 && now_for_limit < retry.next);
            if let Some(event) = tracker.poll(
                now,
                now_secs(),
                checking_limit || (answering && active.blocked_handoff.is_none()),
            ) {
                refresh_work = false;
                if matches!(
                    &event,
                    PoolEvent::SessionStatus {
                        activity: vapor_proto::SessionActivity::Idle,
                        ..
                    }
                ) {
                    heartbeat.turn_completed();
                }
                self.health
                    .before_status(router.input.read.load(Ordering::SeqCst));
                self.emit_event(event);
            } else if refresh_work && fresh_status {
                refresh_work = false;
                self.health.refresh_activity(&tracker);
            }
            if let Some(title) = titles
                .take_due(now)
                .filter(|_| !self.config.private_mailbox)
            {
                facts.task = Some(title.clone());
                self.emit_event(PoolEvent::SessionTitle {
                    session_id: self.config.session_id.clone(),
                    title,
                });
            }
        };
        // The client has exited, and Vapor has seen it exit: no key is written from here
        // on. The request on its last screen is settled by what that screen shows, when all
        // of the client's output arrived and the screen is whole.
        if let Some(recorder) = recovery {
            recorder.finish(&mut host_out);
        }
        let last = ScreenView::read(&active);
        let last_screen = LastScreen::of(
            output_ended && active.screen.frame_complete() && active.screen.drawn_since_resize(),
            last.approval.as_ref(),
            last.at_empty_prompt,
        );
        if let Some(record) = approver.client_exited(now_secs(), last_screen) {
            // The daemon hears of it even if the host terminal is gone.
            let _ = approver.report_approval(record, &active, &mut host_out, &mut last_osc_status);
        }
        // A title the client set shortly before it exited is its last name.
        if let Some(title) = titles.take_last().filter(|_| !self.config.private_mailbox) {
            self.emit_event(PoolEvent::SessionTitle {
                session_id: self.config.session_id.clone(),
                title,
            });
        }
        drop(inbox);
        drop(heartbeat);

        if let Some(mut rep) = pending_pty.take() {
            rep.kill_and_reap();
            self.take_back_passed_over(&mut rep);
        }

        if let Some(active_lease) = rotation.active_lease() {
            let _ = self.transport.release_lease(active_lease.token);
        }

        let final_status = if exit_code == 0 {
            ProgramStatus::Done
        } else {
            ProgramStatus::Error
        };
        let _ = emit_osc_force(
            &mut host_out,
            final_status,
            &format!("Exited with status {exit_code}"),
            &mut last_osc_status,
        );

        let duration_secs = started_instant.elapsed().as_secs();
        let transcript_path = if active.provider == ProviderKind::Codex {
            failures
                .active_path()
                .filter(|path| is_root_codex_rollout_for_cwd(path, &self.config.cwd))
                .map(|path| path.to_string_lossy().into_owned())
        } else {
            discover_latest_transcript(&active.account, active.provider, &self.config.cwd)
        };
        self.emit_event(PoolEvent::SessionEnded {
            session_id: self.config.session_id.clone(),
            account_id: active.account.id.clone(),
            provider: active.provider,
            cwd: self.config.cwd.clone(),
            exit_code,
            transcript_path,
            duration_secs,
        });

        Ok(SessionOutcome {
            exit_code,
            swap_epoch: rotation.swap_epoch(),
            active_account_id: active.account.id.clone(),
            active_provider: active.provider,
            handoff_receipts,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn drive_rotation_effects<W: Write>(
        &self,
        initial_effects: Vec<RotationEffect>,
        rotation: &mut InPlaceRotation,
        active: &mut LivePty,
        pending_pty: &mut Option<LivePty>,
        host_out: &mut W,
        last_osc_status: &mut Option<TerminalNotice>,
        handoff_receipts: &mut Vec<HandoffReceipt>,
        router: &InputRouter,
        evidence: WalkEvidence<'_>,
    ) -> Result<(WalkOutcome, SwitchDelivery, availability::Snapshot), String> {
        let mut before_lease = availability::Snapshot::default();
        let mut delivered = SwitchDelivery::Other;
        let mut staged = None;
        let mut timing = self.health.switching(evidence.input_at_detection);
        let mut queue: VecDeque<RotationEffect> = initial_effects.into();
        let mut outcome = WalkOutcome::Exhausted;
        let mut retargeted_at = None;
        let mut walk_signed_out: Vec<AccountId> = Vec::new();
        let progress = active.native_progress;
        let dialog_progress = active.native_dialog_progress;
        let agy_id = (active.provider == ProviderKind::Antigravity)
            .then(|| vapor_vt::antigravity_limit_id(&active.screen))
            .flatten();

        while let Some(effect) = queue.pop_front() {
            match effect {
                // A canceled switch can reflect another write to the log, a
                // key, or even EOF. Keep cleanup, but don't announce recovery
                // over the same refusal or after the terminal closed.
                // spec[impl session.rotation.at-limit]
                RotationEffect::EmitOsc7501 { .. } | RotationEffect::ShowInlineNotice { .. }
                    if outcome == WalkOutcome::Withdrawn
                        && (active.eof_seen
                            || is_limit_state(ScreenView::read(active).classification)
                                .is_some()) => {}
                RotationEffect::EmitOsc7501 { status, message } => {
                    emit_osc_force(
                        host_out,
                        map_osc_status(status),
                        message.as_deref().unwrap_or(""),
                        last_osc_status,
                    )?;
                }

                RotationEffect::ShowInlineNotice { text } => {
                    let notice = format!("\r\n[vapor] {text}\r\n");
                    host_out
                        .write_all(notice.as_bytes())
                        .and_then(|()| host_out.flush())
                        .map_err(|e| format!("failed to write inline notice: {e}"))?;
                }

                RotationEffect::ReleaseLease { lease_token } => {
                    let _ = self.transport.release_lease(lease_token);
                }

                RotationEffect::RequestReplacementLease { mut exclude } => {
                    timing.selecting();
                    let tried = exclude.clone();
                    for id in self.still_limited(now_secs()) {
                        if !exclude.contains(&id) {
                            exclude.push(id);
                        }
                    }
                    for id in &walk_signed_out {
                        if !exclude.contains(id) {
                            exclude.push(id.clone());
                        }
                    }
                    let req = AcquireLeaseRequest {
                        session_id: self.config.session_id.clone(),
                        host_id: self.config.host_id.clone(),
                        provider: active.provider,
                        tier: self.config.tier,
                        exclude_accounts: exclude,
                        allow_model_fallback: self.config.allow_model_fallback,
                        allow_cross_provider: self.config.allow_cross_provider,
                        has_queued_images: rotation.queued_prompts().iter().any(|p| p.has_images),
                        ttl_secs: self.config.lease_ttl_secs,
                    };

                    self.signed_out_claude.borrow_mut().clear();
                    let leased = self.acquire(req, Some(&mut before_lease));
                    for id in self.signed_out_claude.borrow_mut().drain(..) {
                        if !walk_signed_out.contains(&id) {
                            walk_signed_out.push(id);
                        }
                    }
                    match leased {
                        // Each harness is tried once per walk. A pool that offers a tried
                        // one again would start the walk over without end.
                        Ok(Some(new_lease)) if tried.contains(&new_lease.account_id) => {
                            let _ = self.transport.release_lease(new_lease.token);
                            let (next, _) = rotation.step(RotationInput::NoAccountAvailable {
                                now_secs: now_secs(),
                                reason: "all eligible harnesses exhausted".to_string(),
                            });
                            queue.extend(next);
                        }
                        Ok(Some(new_lease)) => {
                            timing.preparing();
                            let target_account = match self.find_account(&new_lease.account_id) {
                                Ok(acc) => acc,
                                Err(err) => {
                                    timing.failed();
                                    let _ = self.transport.release_lease(new_lease.token);
                                    let (next, _) =
                                        rotation.step(RotationInput::NoAccountAvailable {
                                            now_secs: now_secs(),
                                            reason: err,
                                        });
                                    queue.extend(next);
                                    continue;
                                }
                            };

                            let screen_tail = active.screen.tail_text(80);
                            let built_handoff = if let Some(prior) = evidence.forward {
                                evidence.source.action.forward(
                                    prior,
                                    &target_account,
                                    &self.config.handoff_dir,
                                )
                            } else {
                                let build = match active.provider {
                                    ProviderKind::Codex => codex::build_session_handoff,
                                    ProviderKind::Claude => {
                                        claude::ClaudeAdapter::build_session_handoff
                                    }
                                    ProviderKind::Antigravity => {
                                        antigravity::AntigravityAdapter::build_session_handoff
                                    }
                                };
                                build(
                                    &self.config.session_id,
                                    &self.config.cwd,
                                    &active.account,
                                    &target_account,
                                    &screen_tail,
                                    &self.config.handoff_dir,
                                    evidence.source,
                                )
                            };
                            match built_handoff {
                                Ok(handoff) => {
                                    let (next, _) =
                                        rotation.step(RotationInput::ReplacementLeased {
                                            now_secs: now_secs(),
                                            lease: new_lease,
                                            handoff,
                                        });
                                    queue.extend(next);
                                }
                                Err(err) => {
                                    let _ = self.transport.release_lease(new_lease.token);
                                    self.switch_misses.borrow_mut().push((
                                        target_account.label.clone(),
                                        SwitchMiss::DidNotStart,
                                    ));
                                    let (next, _) =
                                        rotation.step(RotationInput::NoAccountAvailable {
                                            now_secs: now_secs(),
                                            reason: format!("handoff staging failed: {err}"),
                                        });
                                    queue.extend(next);
                                }
                            }
                        }
                        Ok(None) => {
                            let (next, _) = rotation.step(RotationInput::NoAccountAvailable {
                                now_secs: now_secs(),
                                reason: "all eligible harnesses exhausted".to_string(),
                            });
                            queue.extend(next);
                        }
                        Err(err) => {
                            timing.failed();
                            let (next, _) = rotation.step(RotationInput::NoAccountAvailable {
                                now_secs: now_secs(),
                                reason: err,
                            });
                            queue.extend(next);
                        }
                    }
                }

                RotationEffect::StageAndSpawnReplacement { lease, handoff } => {
                    staged = Some(handoff);
                    let mut rep = match self.spawn_for_lease(&lease, false) {
                        Ok(pty) => pty,
                        Err(reason) => {
                            let label = self
                                .find_account(&lease.account_id)
                                .map_or_else(|_| lease.account_id.0.clone(), |a| a.label);
                            self.switch_misses
                                .borrow_mut()
                                .push((label, SwitchMiss::DidNotStart));
                            let (next, _) = rotation.step(RotationInput::ReplacementLimited {
                                now_secs: now_secs(),
                                reason,
                            });
                            queue.extend(next);
                            continue;
                        }
                    };

                    let replacement_folders = allowed_folders(rep.provider, &self.config.cwd);
                    timing.admitting();
                    let admission = wait_for_replacement_admission(
                        &mut rep,
                        self.config.admission_timeout,
                        &self.approval_control,
                        FolderAnswerer::new(
                            self.config.auto_approve_folder,
                            replacement_folders,
                            Instant::now(),
                            self.config.pace,
                        ),
                    );
                    timing.admitted_or_declined();
                    if matches!(admission, AdmissionResult::Limited(_)) {
                        self.note_limited(&rep.account);
                    }
                    let miss = match admission {
                        AdmissionResult::Admitted => None,
                        AdmissionResult::Limited(_) => Some(SwitchMiss::Limited),
                        AdmissionResult::TimedOut => Some(SwitchMiss::DidNotStart),
                        AdmissionResult::ModelChange => Some(SwitchMiss::ModelChange),
                    };
                    if let Some(miss) = miss {
                        self.switch_misses
                            .borrow_mut()
                            .push((rep.account.label.clone(), miss));
                    }
                    *pending_pty = Some(rep);

                    let input = match admission {
                        AdmissionResult::Admitted => RotationInput::ReplacementAdmitted {
                            now_secs: now_secs(),
                        },
                        AdmissionResult::Limited(reason) => RotationInput::ReplacementLimited {
                            now_secs: now_secs(),
                            reason,
                        },
                        AdmissionResult::TimedOut | AdmissionResult::ModelChange => {
                            RotationInput::ReplacementTimedOut {
                                now_secs: now_secs(),
                            }
                        }
                    };
                    let (next, _) = rotation.step(input);
                    queue.extend(next);
                }

                RotationEffect::CheckOriginalBeforeStop => {
                    // The private client can ask about terminal capabilities.
                    // Finish that exchange before sampling the original's
                    // transcript, pending screen output and watermark.
                    let replacement_ready = match pending_pty.as_mut() {
                        Some(rep) => rep.ready_for_swap()?,
                        None => false,
                    };

                    // A rollout can reopen while the replacement starts. A
                    // handoff prepared without it has no watermark. Withdraw
                    // that attempt and stage from the live writer on the next
                    // observation, before sending the replacement any text.
                    let writer_appeared = active.provider == ProviderKind::Codex
                        && evidence.source.path.is_none()
                        && evidence.reader.current_writer().is_some();
                    let transcript_confirmed = evidence
                        .failure_id
                        .is_some_and(|id| evidence.reader.verifies(evidence.source.path, id));
                    // A noisy client may keep its queue nonempty indefinitely.
                    // Withdraw the walk if a bounded pass cannot reach the last frame.
                    let caught_up = active.drain_before_key(host_out, false)?;

                    let check_view = ScreenView::read(active);
                    let still_limited = caught_up
                        && active.screen.frame_complete()
                        && active.native_progress == progress
                        && match evidence.failure_id {
                            None => {
                                let is_dialog = matches!(
                                    check_view.classification,
                                    ScreenClassification::ClaudeCode(ClaudeCodeState::LimitDialog)
                                );
                                is_limit_state(check_view.classification).is_some()
                                    && router.can_leave_limit(active.provider)
                                    && (active.provider != ProviderKind::Antigravity
                                        || (agy_id.is_some()
                                            && vapor_vt::antigravity_limit_id(&active.screen)
                                                == agy_id))
                                    && is_codex_warning(check_view.classification)
                                        == evidence.warning
                                    && active.limit_activity_allows(check_view.classification)
                                    && (is_dialog
                                        || active.native_dialog_progress == dialog_progress)
                            }
                            Some(_) => {
                                active.native_dialog_progress == dialog_progress
                                    && active.native_activity() == SessionActivity::Idle
                                    && transcript_confirmed
                                    && (active.provider != ProviderKind::Claude
                                        || check_view.at_empty_prompt)
                                    && check_view.dialog.is_none()
                                    && active.screen.drawn_since_resize()
                                    && !at_work(check_view.classification)
                                    && check_view.folder_question.is_none()
                                    && check_view.account_copy.is_none()
                                    && check_view.approval.is_none()
                                    && !shows_draft(to_vt_provider(active.provider), &active.screen)
                                    && !router.has_draft()
                            }
                        };
                    let mut agy_writer_appeared = false;
                    let conversation_changed = match active.provider {
                        ProviderKind::Claude => {
                            evidence.reader.named_claude_path().as_deref() != evidence.source.path
                        }
                        ProviderKind::Antigravity => {
                            match evidence.reader.antigravity_conversation() {
                                Ok(current) => {
                                    agy_writer_appeared =
                                        current.is_some() && evidence.source.path.is_none();
                                    current.as_deref() != evidence.source.path
                                }
                                Err(_) => true,
                            }
                        }
                        ProviderKind::Codex => false,
                    };
                    let transcript_advanced = conversation_changed
                        || writer_appeared
                        || rotation
                            .watermark()
                            .is_some_and(|wm| !stage::watermark_unchanged(wm).unwrap_or(false));

                    // Serialize the last input check and the target change. A key
                    // racing this transition stays on A and cancels the walk, or
                    // reaches B before automated prompt delivery. Never send it to
                    // a child being reaped while the old lease is released.
                    let mut destination = router
                        .target
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    // No further PTY I/O between these observations and the
                    // routing decision. A read may have finished before its
                    // bytes are available in either client's event channel.
                    let replacement_ready = replacement_ready
                        && pending_pty.as_ref().is_some_and(LivePty::output_current);
                    let still_limited = still_limited
                        && pending_pty.is_some()
                        && router.input_current(evidence.input_at_detection)
                        && active.output_current();
                    // Recovery or a person's input takes priority over trying another
                    // harness. Otherwise retire only this unavailable replacement.
                    if still_limited && !transcript_advanced && !replacement_ready {
                        drop(destination);
                        if let Some(rep) = pending_pty.as_ref() {
                            self.switch_misses
                                .borrow_mut()
                                .push((rep.account.label.clone(), SwitchMiss::DidNotStart));
                        }
                        let (next, _) = rotation.step(RotationInput::ReplacementTimedOut {
                            now_secs: now_secs(),
                        });
                        queue.extend(next);
                        continue;
                    }
                    let (next, _) = rotation.step(RotationInput::OriginalCheckResult {
                        now_secs: now_secs(),
                        still_limited,
                        transcript_advanced,
                        quota_renewed: false,
                    });
                    if next
                        .iter()
                        .any(|effect| matches!(effect, RotationEffect::CommitInPlaceSwap { .. }))
                    {
                        retargeted_at = Some(Instant::now());
                        if let Some(replacement) = pending_pty.as_ref() {
                            *destination = Arc::clone(&replacement.writer);
                        }
                    } else {
                        outcome = WalkOutcome::Withdrawn;
                        if (transcript_advanced && active.provider == ProviderKind::Codex)
                            || (still_limited && agy_writer_appeared)
                        {
                            delivered = SwitchDelivery::RecheckLog;
                        }
                    }
                    drop(destination);
                    queue.extend(next);
                }

                RotationEffect::RetireUntypedReplacement {
                    lease_token,
                    discard_handoff_id,
                } => {
                    if let Some(mut rep) = pending_pty.take() {
                        rep.kill_and_reap();
                        self.take_back_passed_over(&mut rep);
                    }
                    self.pending_carries.borrow_mut().clear();
                    if !discard_handoff_id.is_empty() {
                        let path =
                            stage::handoff_json_path(&self.config.handoff_dir, &discard_handoff_id);
                        let _ = std::fs::remove_file(path);
                    }
                    let _ = self.transport.release_lease(lease_token);
                }

                RotationEffect::ReleaseTypedReplacement { lease_token } => {
                    // KeepTypedReplacement: do not kill a replacement the user typed into.
                    if pending_pty.take().is_some() {
                        self.keep_conversation_files();
                    }
                    let _ = self.transport.release_lease(lease_token);
                }

                RotationEffect::CommitInPlaceSwap {
                    new_epoch,
                    new_lease,
                    deliver_prompts,
                    banner: _,
                } => {
                    let from_account = active.account.id.clone();
                    // Keep a second refusal from bouncing back to the picker.
                    // This exclusion belongs to this wrapper only, after commit.
                    if evidence.warning {
                        self.note_limited(&active.account);
                    }

                    // Stop Child A and reset any private/keyboard modes it could not tear
                    // down after SIGKILL, print the swap banner on the primary screen so it
                    // lands in host scrollback, then restore the exact modes Child B enabled
                    // before painting Child B's screen.
                    active.kill_and_reap();
                    host_out
                        .write_all(&active.modes.reset_bytes())
                        .map_err(|e| format!("failed to reset host terminal modes: {e}"))?;
                    let replacement = pending_pty
                        .take()
                        .ok_or_else(|| "missing replacement PTY during commit".to_string())?;
                    *active = replacement;
                    self.keep_conversation_files();
                    let attached_at = retargeted_at.unwrap_or_else(Instant::now);
                    self.record_native_copy(active, attached_at);

                    // The banner goes onto the primary screen so it lands in host scrollback;
                    // restoring Child B's modes afterward re-enters alternate screen (if Child
                    // B uses it) before painting Child B's frame.
                    let banner_line =
                        format!("\r\n── Continued on {} ──\r\n", active.account.label);
                    host_out
                        .write_all(banner_line.as_bytes())
                        .and_then(|()| host_out.write_all(&active.modes.restore_bytes()))
                        .and_then(|()| host_out.flush())
                        .map_err(|e| format!("failed to write swap banner: {e}"))?;
                    active
                        .paint_screen(host_out)
                        .map_err(|e| format!("failed to draw replacement screen: {e}"))?;

                    emit_osc_force(
                        host_out,
                        ProgramStatus::Working,
                        &format!("Continued on {}", active.account.label),
                        last_osc_status,
                    )?;

                    for (index, prompt) in deliver_prompts.iter().enumerate() {
                        let mut watch = self.health.watch();
                        if index == 0
                            && let Some(bundle) = &staged
                        {
                            let kind = if stage::is_recap_prompt(&prompt.text) {
                                RecoveryKind::Recap
                            } else {
                                RecoveryKind::Resume
                            };
                            // A working client does not prove that the original
                            // request or the previous final answer was available.
                            let request = bundle
                                .active_prompt
                                .as_ref()
                                .is_some_and(|s| !s.trim().is_empty());
                            let answer = bundle
                                .last_final_answer_index
                                .and_then(|i| bundle.recent_turns.get(i))
                                .is_some_and(|t| {
                                    t.role == "assistant" && !t.text.trim().is_empty()
                                });
                            watch.handoff(kind, Instant::now(), request, answer);
                        }
                        let delivery = active.deliver_prompt(
                            &prompt.text,
                            host_out,
                            &self.config.pace,
                            self.config.answer_status_query,
                            &mut watch,
                            || !router.input_current(evidence.input_at_detection),
                        )?;
                        let check = DeliveryCheck::after(
                            watch,
                            &mut timing,
                            delivery,
                            active,
                            self.config.pace,
                            index == 0 && staged.is_some() && deliver_prompts.len() == 1,
                        );
                        let verifying = check.is_some();
                        let paid =
                            active.screen.frame_complete() && offers_paid_usage(&active.screen);
                        // Claude's limit dialog can also offer paid usage.
                        // Keep the paid-menu input guard and retain the
                        // conversation independently of the blocked notice.
                        let submission = match delivery {
                            PromptDelivery::Limited { entered, .. } => {
                                Some(Submission::limited(entered))
                            }
                            PromptDelivery::PaidAfterEnter | PromptDelivery::Withheld { .. }
                                if paid
                                    && is_limit_state(ScreenView::read(active).classification)
                                        .is_some() =>
                            {
                                Some(Submission::limited(matches!(
                                    delivery,
                                    PromptDelivery::PaidAfterEnter
                                )))
                            }
                            PromptDelivery::Sent { .. } | PromptDelivery::Unconfirmed
                                if deliver_prompts.len() == 1 =>
                            {
                                Some(Submission::Submitted)
                            }
                            _ => None,
                        };
                        if index == 0
                            && let Some(submission) = submission
                            && let Some(bundle) = staged.take()
                        {
                            delivered = SwitchDelivery::Handoff {
                                bundle: Box::new(bundle),
                                check,
                                submission,
                            };
                        }
                        if !verifying
                            && let Some(mut blocked) = delivery.blocked(&active.account.label, paid)
                        {
                            blocked.note_skipped_prompts(&deliver_prompts[index + 1..], index + 2);
                            // A native status from admission predates the failed delivery.
                            active.reported = None;
                            active.blocked_handoff = Some(blocked);
                            if let Some(id) = deliver_prompts
                                .first()
                                .and_then(|p| p.id.strip_prefix("continuation:"))
                            {
                                let path = stage::handoff_json_path(&self.config.handoff_dir, id);
                                writeln!(
                                    host_out,
                                    "\r\n[vapor] Resume from the handoff file at {}\r",
                                    path.to_string_lossy().escape_debug()
                                )
                                .and_then(|()| active.paint_screen(host_out))
                                .map_err(|e| format!("failed to show the saved handoff: {e}"))?;
                            }
                            break;
                        }
                    }

                    // The painted screen has no colours, and the host may have been
                    // resized while the replacement started. Take the host's size as it
                    // is now and have the client draw every row over it itself.
                    if let Some(size) = self.size_source.as_ref().and_then(|source| source()) {
                        self.size.set(size);
                    }
                    if !matches!(
                        delivered,
                        SwitchDelivery::Handoff {
                            submission: Submission::BeforeEnter | Submission::LimitedAfterEnter,
                            ..
                        }
                    ) {
                        active.force_redraw(self.size.get());
                    }

                    let receipt = HandoffReceipt {
                        session_id: self.config.session_id.clone(),
                        swap_epoch: new_epoch,
                        from_account,
                        to_account: new_lease.account_id.clone(),
                        to_provider: new_lease.provider,
                        committed_at_secs: now_secs(),
                        reason: self.switch_reason.borrow().clone(),
                    };
                    self.emit_event(PoolEvent::HandoffCommitted(receipt.clone()));
                    // After the handoff, never before: the daemon forgets a task's process
                    // when it hears of a switch, and has to be told again whose it is.
                    if let Some(cb) = &self.on_spawn {
                        cb(
                            std::process::id(),
                            &self.config.session_id,
                            &active.account.id,
                            active.account.provider,
                            active.native_id.as_deref(),
                        );
                    }
                    if let Some(cb) = &self.on_handoff {
                        cb(&receipt);
                    }
                    handoff_receipts.push(receipt);
                    outcome = WalkOutcome::Committed;
                }
            }
        }

        if outcome == WalkOutcome::Committed
            && let Some(blocked) = &active.blocked_handoff
        {
            emit_osc_force(
                host_out,
                ProgramStatus::Blocked,
                &blocked.message,
                last_osc_status,
            )?;
        }
        if self
            .switch_misses
            .borrow()
            .iter()
            .any(|(_, miss)| matches!(miss, SwitchMiss::DidNotStart | SwitchMiss::ModelChange))
        {
            timing.failed();
        }
        timing.finish(&outcome);
        Ok((outcome, delivered, before_lease))
    }

    fn is_claude_signed_out(&self, account: &AccountRecord, initial: bool) -> bool {
        if account.provider != ProviderKind::Claude {
            return false;
        }
        if initial
            && self.config.provider == ProviderKind::Claude
            && claude_launch_skips_auth_check(&self.config.extra_args)
        {
            return false;
        }
        #[cfg(test)]
        if let Some(check) = &self.claude_auth_check {
            return check(account) == Some(false);
        }
        if self.spawn_customizer.is_some() {
            return false;
        }
        let install = std::env::var_os("HOME")
            .and_then(|home| vapor_providers::host_identity::load_host_id(Path::new(&home)));
        let hostname = vapor_providers::host_identity::local_hostname();
        if !vapor_providers::host_identity::local_enrollment(account, install.as_ref(), &hostname) {
            return false;
        }
        let profile = claude_profile_dir(account);
        if let Some(dir) = profile.as_deref() {
            if !dir.is_dir() {
                return false;
            }
        } else {
            let default_present = std::env::var_os("HOME").is_some_and(|h| {
                let h = Path::new(&h);
                h.join(".claude").is_dir() || h.join(".claude.json").is_file()
            });
            if !default_present {
                return false;
            }
        }
        let bin = vapor_providers::claude_auth::bin();
        let status = vapor_providers::claude_auth::status_for_profile(
            &bin,
            profile.as_deref(),
            Duration::from_secs(3),
        );
        matches!(
            vapor_providers::claude_auth::status_login(status.as_ref()),
            StatusLogin::SignedOut
        )
    }

    fn acquire(
        &self,
        mut req: AcquireLeaseRequest,
        replacement: Option<&mut availability::Snapshot>,
    ) -> Result<Option<vapor_proto::Lease>, String> {
        let initial = replacement.is_none();
        let mut launch = availability::Snapshot::default();
        let before = replacement.unwrap_or(&mut launch);
        let mut checked: Vec<AccountId> = Vec::new();
        loop {
            self.sample_for_lease(&req, initial, before)?;
            let prior_route = self.mission_route.borrow().clone();
            let Some(lease) = self.acquire_once(req.clone(), &before.accounts)? else {
                return Ok(None);
            };
            if lease.provider != ProviderKind::Claude {
                return Ok(Some(lease));
            }
            if checked.contains(&lease.account_id) {
                let _ = self.transport.release_lease(lease.token);
                self.mission_route.replace(prior_route);
                return Ok(None);
            }
            checked.push(lease.account_id.clone());
            let signed_out = self
                .find_account(&lease.account_id)
                .is_ok_and(|account| self.is_claude_signed_out(&account, initial));
            if !signed_out {
                return Ok(Some(lease));
            }
            let _ = self.transport.release_lease(lease.token);
            self.mission_route.replace(prior_route);
            {
                let mut observed = self.signed_out_claude.borrow_mut();
                if !observed.contains(&lease.account_id) {
                    observed.push(lease.account_id.clone());
                }
            }
            if !req.exclude_accounts.contains(&lease.account_id) {
                req.exclude_accounts.push(lease.account_id.clone());
            }
            if let Some(cb) = &self.on_claude_signed_out {
                cb(&lease.account_id);
            }
        }
    }

    fn acquire_once(
        &self,
        req: AcquireLeaseRequest,
        accounts: &[AccountRecord],
    ) -> Result<Option<vapor_proto::Lease>, String> {
        let Some(class) = self.config.mission_class else {
            return self.acquire_provider_default(req, accounts);
        };
        if !self.config.extra_args.is_empty() {
            return Err(
                "Routed launches take provider options from the routing preferences".into(),
            );
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or("Cannot locate Mission routing preferences")?;
        let install = vapor_providers::host_identity::load_host_id(&home);
        let hostname = vapor_providers::host_identity::local_hostname();
        let now = now_secs();
        let eligible = accounts
            .iter()
            .filter(|a| {
                vapor_providers::host_identity::local_enrollment(a, install.as_ref(), &hostname)
                    && vapor_core::ranking::is_account_eligible(
                        a,
                        a.pinned_host.as_ref().unwrap_or(&req.host_id),
                        &req.exclude_accounts,
                        req.has_queued_images,
                        now,
                    )
            })
            .cloned()
            .collect::<Vec<_>>();
        let routes = mission_routing::resolve_ordered(
            &home,
            Path::new(&self.config.cwd),
            class,
            &eligible,
            true,
            self.config.launch_orders.as_ref(),
        )?;
        let former = self.mission_route.borrow().clone();
        for route in routes {
            if let Some(former) = &former
                && ((!req.allow_cross_provider && route.provider != former.provider)
                    || (!req.allow_model_fallback && route.family != former.family))
            {
                continue;
            }
            let mut target = req.clone();
            let Some(candidate) = eligible.iter().find(|a| a.id == route.account_id) else {
                continue;
            };
            target.host_id = candidate
                .pinned_host
                .as_ref()
                .or(install.as_ref())
                .cloned()
                .unwrap_or_else(|| req.host_id.clone());
            target.provider = route.provider;
            target.tier = route.family.tier();
            target.allow_cross_provider = false;
            target.allow_model_fallback = false;
            target.exclude_accounts = accounts
                .iter()
                .filter(|a| a.id != route.account_id)
                .map(|a| a.id.clone())
                .collect();
            let placement = target.host_id.clone();
            if let Some(lease) = self.transport.acquire_lease(target)? {
                // An account added between the snapshot and the lease can also have qualified.
                if lease.host_id == placement
                    && lease.session_id == req.session_id
                    && lease.account_id == route.account_id
                    && lease.provider == route.provider
                    && lease.tier == route.family.tier()
                {
                    if self.config.spare_capacity {
                        let permitted = self
                            .config
                            .mission_run_id
                            .as_deref()
                            .ok_or("Missing Mission pass")
                            .map_err(str::to_owned)
                            .and_then(|run| {
                                self.transport.permits_spare_capacity(
                                    run,
                                    lease.token,
                                    &route.model,
                                )
                            });
                        if !matches!(permitted, Ok(true)) {
                            self.transport.release_lease(lease.token)?;
                            permitted?;
                            continue;
                        }
                    }
                    self.mission_route.replace(Some(route));
                    return Ok(Some(lease));
                }
                self.transport.release_lease(lease.token)?;
            }
        }
        Ok(None)
    }

    fn acquire_provider_default(
        &self,
        mut req: AcquireLeaseRequest,
        accounts: &[AccountRecord],
    ) -> Result<Option<vapor_proto::Lease>, String> {
        use vapor_providers::claude_usage::{account_limit, model_limit};

        // A Claude login whose all-model meter is full cannot take the session, whatever
        // the command line says. When the session leaves the choice of model to the client
        // (resuming a conversation by id, or falling back cross-provider to Claude), a login
        // whose model meter is full is tried only after the others.
        if req.provider == ProviderKind::Claude || req.allow_cross_provider {
            let now = now_secs();
            // Cross-provider handoffs do not pass another provider's model or args to Claude.
            let client_picks_model = req.provider != ProviderKind::Claude
                || (self.config.model.is_none() && !claude::picks_model(&self.config.extra_args));
            let mut capped_family = Vec::new();
            for account in accounts {
                if account.provider != ProviderKind::Claude
                    || req.exclude_accounts.contains(&account.id)
                {
                    continue;
                }
                if account_limit(account, now) {
                    req.exclude_accounts.push(account.id.clone());
                } else if client_picks_model && model_limit(account, None, now) {
                    capped_family.push(account.id.clone());
                }
            }
            if !capped_family.is_empty() {
                // A full family meter cannot tell us whether this profile's default
                // model is exhausted. When staying on Claude, try the other Claude profiles
                // first; when falling back cross-provider, try harnesses without a capped
                // model meter first, then let the usual routing policy choose among the rest.
                let mut preferred = req.clone();
                if req.provider == ProviderKind::Claude {
                    preferred.allow_cross_provider = false;
                }
                preferred.exclude_accounts.extend(capped_family);
                if let Some(lease) = self.transport.acquire_lease(preferred)? {
                    return Ok(Some(lease));
                }
            }
        }
        self.transport.acquire_lease(req)
    }

    fn spawn_for_lease(
        &self,
        lease: &vapor_proto::Lease,
        initial: bool,
    ) -> Result<LivePty, String> {
        let account = self.find_account(&lease.account_id)?;
        if initial && let Some(item) = &self.restore {
            crate::rex::recovery::verify_account(item, &account)?;
        }
        if account.provider != lease.provider
            || (initial
                && self.config.pin_initial_provider
                && lease.provider != self.config.provider)
        {
            return Err("The harness does not match the selected provider. Run `vapor harness ls` and retry.".into());
        }
        // A conversation placed for a launch that never started is taken back.
        let spawned = self.spawn_placed(lease, account, initial);
        let placement = self.placed.take();
        match spawned {
            Ok(mut pty) => {
                pty.placement = placement;
                Ok(pty)
            }
            Err(err) => {
                self.pending_carries.borrow_mut().clear();
                if let Some(kept) =
                    placement.and_then(|placement| placement_kept(&placement, SystemTime::now()))
                {
                    self.record_left(&lease.account_id, lease.provider, kept);
                }
                Err(err)
            }
        }
    }

    fn spawn_placed(
        &self,
        lease: &vapor_proto::Lease,
        account: AccountRecord,
        initial: bool,
    ) -> Result<LivePty, String> {
        let (mut spec, review_route) = self.build_spawn_spec_with_hook(&account, initial)?;
        mark_session_lines(&mut spec, self.inbox.is_some());
        if let Some(run) = self.config.mission_run_id.as_deref() {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .ok_or("Missing Mission home directory")?;
            let route = self.mission_route.borrow();
            let route = route.as_ref().ok_or("Missing Mission launch route")?;
            mission_routing::record_route(&home, run, lease.token, route)
                .map_err(|e| e.to_string())?;
            crate::trail::mission_segment_started(run, lease.token).map_err(|e| e.to_string())?;
        }
        // Only a launch that resumes a conversation is asked about copying one. The
        // profile's record of its login can be large, so it is read for those alone.
        // A fork is asked about a copy as a resume is, should the client ask.
        let resumed = (lease.provider == ProviderKind::Claude)
            .then(|| {
                claude::resumed_conversation(&spec.argv)
                    .or_else(|| claude::forked_conversation(&spec.argv))
            })
            .flatten()
            .map(|(_, id)| id);
        let resumes = resumed.is_some();
        let forks = claude::forked_conversation(&spec.argv).is_some();
        let file_login = resumes.then(|| claude_login(&account)).flatten();
        // Taken before the client starts, so a copy made by this launch is the one id the
        // profile did not hold.
        let known = resumes
            .then(|| provider_config_dir(&account, ProviderKind::Claude))
            .flatten()
            .map(|profile| claude::conversation_ids(&profile, &self.config.cwd));
        // spec[impl files.agents.scoped-access]
        // The first report enrolls the wrapper. Finish launch checks first, then
        // give the initial client the same session identity as a replacement.
        // A child cannot inherit an environment change after spawn.
        if initial {
            self.emit_event(PoolEvent::SessionStarted {
                session_id: self.config.session_id.clone(),
                account_id: lease.account_id.clone(),
                provider: lease.provider,
                cwd: self.config.cwd.clone(),
                started_at_secs: now_secs(),
            });
            // The first report enrolls this wrapper. Even an earlier service
            // can confirm the person's setting after enrollment. Missing or
            // stale permission leaves the conversation at its prompt.
            if let Some(ready) = &self.continuation
                && let Ok(policy) = ready.recv_timeout(Duration::from_secs(3))
            {
                self.approval_control.if_current(policy, || {
                    let prompt = vapor_providers::interrupted::CONTINUE_PROMPT;
                    spec.argv
                        .extend(adapter_for(lease.provider).first_prompt_args(prompt));
                });
            }
        }
        // A host can change size during lease selection. Start at the
        // current width so the first size poll can't invalidate a limit
        // the client drew once, before it began waiting for input.
        if initial && let Some(size) = self.size_source.as_ref().and_then(|source| source()) {
            self.size.set(size);
        }
        let token = self.session_token.as_ref().and_then(|token| token());
        let waiting = initial && self.local_access.is_some() && token.is_none();
        let (access, link) = self
            .local_access
            .as_ref()
            .and_then(|ep| {
                crate::client::session_access::Prepared::prepare(&self.config.session_id.0, ep)
            })
            .unzip();
        let identity = ClientIdentity {
            session: &self.config.session_id.0,
            token: token.map(vapor_os::secrets::Zeroizing::new),
            link,
        };
        let mut pty = LivePty::spawn(
            &spec,
            account,
            lease.provider,
            self.size.get(),
            identity,
            self.config.mission_run_id.as_deref(),
            self.health.enabled(),
        )
        .inspect_err(|_| {
            // A resumed conversation is already claimed under the wrapper
            // PID. No child exited. Let host liveness mark the claim lost so
            // a retry can recover the conversation after this wrapper exits.
            if initial && self.config.resume.is_none() {
                self.emit_event(PoolEvent::SessionEnded {
                    session_id: self.config.session_id.clone(),
                    account_id: lease.account_id.clone(),
                    provider: lease.provider,
                    cwd: self.config.cwd.clone(),
                    exit_code: 1,
                    transcript_path: None,
                    duration_secs: 0,
                });
            }
        })?;
        if let (Some(access), Some(pid), Some(source)) =
            (access, pty.child.process_id(), self.session_token.as_ref())
        {
            pty.session_access = access.serve(pid, Arc::clone(source));
        }
        if waiting {
            let message = if pty.session_access.is_some() {
                crate::client::session_access::PENDING
            } else {
                crate::client::session_access::MISSING
            };
            eprint!("vapor: {message}\r\n");
        }
        // Copying a conversation from another account is part of resuming it here, and is
        // answered with the client's other launch questions.
        pty.copier = AccountCopier::new(
            self.config.auto_approve_folder && lease.provider == ProviderKind::Claude,
            None,
            pty.started,
            self.config.pace,
        );
        pty.known_conversations = known;
        pty.resumed = resumed;
        pty.forks = forks;
        pty.review_route = review_route;
        // The client's own answer for who is signed in, beside the profile's record. A
        // profile named by no folder is the client's default, which `CLAUDE_CONFIG_DIR`
        // would move, so the client is not asked about it.
        pty.login_lookup = (resumes && pty.copier.enabled()).then(|| LoginLookup {
            file: file_login,
            client: claude_profile_dir(&pty.account).map(|profile| {
                (
                    LoginKey {
                        account: pty.account.id.clone(),
                        profile,
                        program: spec.program.clone(),
                    },
                    LOGIN_STATUS_TIMEOUT,
                )
            }),
            rx: None,
            deadline: None,
        });
        // The lease heartbeat's sampler also records the source, but on its own thread,
        // which a pass that ends within a moment can outrun. A segment left without a
        // source cannot be measured, and the daemon then waits minutes to try again.
        if let (Some(source), Some(home)) = (&pty.trail_source, std::env::var_os("HOME")) {
            source.record_mission_source(Path::new(&home), lease.token);
        }
        Ok(pty)
    }

    /// Takes back what a stopped launch the session passed over was left, and records the
    /// copy Vapor had its client make, if any.
    fn take_back_passed_over(&self, rep: &mut LivePty) {
        for left in rep.take_back(&self.config.cwd, SystemTime::now()) {
            self.record_left(&rep.account.id, rep.provider, left);
        }
    }

    /// Records what Vapor copied to harness `account`, or left there, and what became of it.
    fn record_left(&self, account: &AccountId, provider: ProviderKind, left: CopyTakenBack) {
        self.emit_event(PoolEvent::NativeSessionCopied(NativeSessionCopy {
            session_id: self.config.session_id.clone(),
            account_id: account.clone(),
            provider,
            from_id: left.from_id,
            to_id: left.to_id,
            copied_at_secs: unix_secs(left.copied_at),
            outcome: left.outcome,
        }));
    }

    fn find_account(&self, id: &AccountId) -> Result<AccountRecord, String> {
        let accounts = self.transport.list_accounts()?;
        accounts
            .into_iter()
            .find(|a| &a.id == id)
            .ok_or_else(|| format!("harness `{}` not found in the pool", id.0))
    }

    /// Puts the conversation to resume where the leased account's Claude looks for it. It
    /// was last written under the account it ran on, which may not be the one leased now.
    fn place_resumed_conversation(
        &self,
        resume: &ResumeConversation,
        leased: &AccountRecord,
    ) -> Result<(), String> {
        if leased.provider != ProviderKind::Claude {
            return Err("A Claude conversation resumes only on a Claude harness".into());
        }
        let profile = |account: &AccountRecord| {
            provider_config_dir(account, ProviderKind::Claude)
                .ok_or_else(|| format!("Cannot locate the profile of `{}`", account.id.0))
        };
        let target = profile(leased)?;
        // A harness removed from the pool since leaves its copy, if any, where it was.
        let source = match self.find_account(&resume.account) {
            Ok(account) => profile(&account)?,
            Err(_) => target.clone(),
        };
        let placement = vapor_providers::claude::place_conversation(
            &source,
            &target,
            &self.config.cwd,
            &resume.id,
            now_secs(),
        )?;
        if placement.wrote.is_some() {
            self.placed.replace(Some(placement));
        }
        let carry = ConversationCarry {
            source,
            target,
            source_id: resume.id.clone(),
            target_id: resume.id.clone(),
        };
        self.pending_carries
            .borrow_mut()
            .extend(carry.stage(&self.config.cwd));
        Ok(())
    }

    fn keep_conversation_files(&self) {
        for carry in self.pending_carries.take() {
            carry.keep();
        }
    }

    /// Carry an account copy's files before handing the replacement its first prompt.
    /// If Claude has not written the copy yet, the ordinary session poll tries again.
    fn record_native_copy(&self, active: &mut LivePty, now: Instant) -> bool {
        let Some((original, copy, follows)) =
            active.find_copy(now, &self.config.cwd, self.config.pace.copy_watch_every)
        else {
            return false;
        };
        if follows && let Some(copy) = &copy {
            let own = ResumeConversation {
                id: original.clone(),
                account: active.account.id.clone(),
            };
            let remote = self
                .holder_of(&original)
                .filter(|holder| holder.account != active.account.id);
            for resume in std::iter::once(own).chain(remote) {
                if let Some(carry) = self
                    .conversation_carry(&resume, &active.account, copy)
                    .and_then(|carry| carry.stage(&self.config.cwd))
                {
                    carry.keep();
                }
            }
            self.copied.replace(Some(ResumeConversation {
                id: copy.clone(),
                account: active.account.id.clone(),
            }));
        }
        self.emit_event(PoolEvent::NativeSessionCopied(NativeSessionCopy {
            session_id: self.config.session_id.clone(),
            account_id: active.account.id.clone(),
            provider: active.provider,
            from_id: original,
            to_id: copy.clone(),
            copied_at_secs: active.copier.copied_at().map_or_else(now_secs, unix_secs),
            outcome: if follows || copy.is_none() {
                NativeSessionCopyOutcome::Continued
            } else {
                NativeSessionCopyOutcome::Kept
            },
        }));
        follows
    }

    fn conversation_carry(
        &self,
        from: &ResumeConversation,
        to: &AccountRecord,
        id: &str,
    ) -> Option<ConversationCarry> {
        let target = provider_config_dir(to, ProviderKind::Claude)?;
        let source = if from.account == to.id {
            target.clone()
        } else {
            let account = self.find_account(&from.account).ok()?;
            provider_config_dir(&account, ProviderKind::Claude)?
        };
        Some(ConversationCarry {
            source,
            target,
            source_id: from.id.clone(),
            target_id: id.to_string(),
        })
    }

    /// The harness whose profile holds the newest copy of Claude conversation `id` of this
    /// session's folder, if any does.
    fn holder_of(&self, id: &str) -> Option<ResumeConversation> {
        self.transport
            .list_accounts()
            .ok()?
            .into_iter()
            .filter(|account| account.provider == ProviderKind::Claude)
            .filter_map(|account| {
                let profile = provider_config_dir(&account, ProviderKind::Claude)?;
                let path = claude::conversation_path(&profile, &self.config.cwd, id);
                let meta = std::fs::symlink_metadata(path).ok()?;
                meta.file_type().is_file().then(|| {
                    (
                        meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                        account.id,
                    )
                })
            })
            .max_by_key(|(modified, _)| *modified)
            .map(|(_, account)| ResumeConversation {
                id: id.to_string(),
                account,
            })
    }

    #[cfg(test)]
    fn build_spawn_spec(
        &self,
        account: &AccountRecord,
        include_initial_prompt: bool,
    ) -> Result<SpawnSpec, String> {
        Ok(self
            .build_spawn_spec_with_hook(account, include_initial_prompt)?
            .0)
    }

    fn build_spawn_spec_with_hook(
        &self,
        account: &AccountRecord,
        include_initial_prompt: bool,
    ) -> Result<(SpawnSpec, ReviewRoute), String> {
        let adapter = adapter_for(account.provider);
        let route = self.mission_route.borrow();
        if self.config.mission_class.is_some()
            && !route.as_ref().is_some_and(|r| r.matches_account(account))
        {
            return Err("Cannot confirm the Mission route for the leased harness".into());
        }
        // The session's own options are for the client it was opened with. Another
        // provider's client takes the conversation from the handoff, not from them.
        let foreign = account.provider != self.config.provider;
        let mut extra = match route.as_ref() {
            Some(route) => route.extra_args(),
            None if foreign => Vec::new(),
            None if !include_initial_prompt => {
                replacement_cli_args(account.provider, &self.config.extra_args).ok_or(
                    "Cannot separate Codex options from the prompt. Use -- before the prompt.",
                )?
            }
            None => self.config.extra_args.clone(),
        };
        let owned_auto_review = self.config.defaults_to_auto_review()
            && crate::approvals::default_native_permissions(account.provider, &mut extra);
        let restoring = self.restore.as_deref().filter(|_| include_initial_prompt);
        if let Some(item) = restoring {
            let command = match account.provider {
                ProviderKind::Claude => "--resume",
                ProviderKind::Codex => "resume",
                ProviderKind::Antigravity => "--conversation",
            };
            extra.extend([command.into(), item.conversation.clone()]);
        }
        if include_initial_prompt
            && let Some(prompt) = self
                .config
                .initial_prompt
                .as_deref()
                .filter(|p| !p.trim().is_empty())
        {
            vapor_core::dispatch::check_direct_prompt(prompt)?;
            extra.extend(adapter.first_prompt_args(prompt));
        }
        self.placed.replace(None);
        self.pending_carries.borrow_mut().clear();
        // A session opened to resume a conversation resumes it on every launch, as one
        // whose command line names it does.
        if let Some(resume) = &self.config.resume
            && account.provider == ProviderKind::Claude
            && claude::resumed_conversation(&extra).is_none()
            && claude::forked_conversation(&extra).is_none()
        {
            let end = extra.iter().position(|a| a == "--").unwrap_or(extra.len());
            extra.splice(end..end, ["--resume".to_string(), resume.id.clone()]);
        }
        if (account.provider == ProviderKind::Claude || self.config.resume.is_some())
            && let Some((_, source)) = claude::forked_conversation(&extra)
        {
            // A fork is made once, under an id Vapor gives it, and later launches resume
            // that fork, unless it was never written.
            let fork = self.fork.borrow().clone();
            let made = fork.as_ref().is_some_and(|fork| {
                self.copied.borrow().is_some() || self.holder_of(fork).is_some()
            });
            match fork {
                Some(fork) if made => {
                    claude::continue_fork(&mut extra, &fork);
                }
                fork => {
                    let id = fork.unwrap_or_else(vapor_providers::trail::random_conversation_id);
                    let Some(id) = claude::pin_fork(&mut extra, &id) else {
                        return Err("`--session-id` with `--fork-session` names the fork, and \
                                    must be a session id (a UUID)"
                            .into());
                    };
                    self.fork.replace(Some(id.clone()));
                    if let Some(resume) = self.holder_of(&source) {
                        self.place_resumed_conversation(&resume, account)?;
                        // The fork, under its new id, gets the source's agents and kept
                        // tool outputs.
                        if let Some(carry) = self.conversation_carry(&resume, account, &id) {
                            self.pending_carries
                                .borrow_mut()
                                .extend(carry.stage(&self.config.cwd));
                        }
                    }
                }
            }
        }
        if restoring.is_none()
            && (account.provider == ProviderKind::Claude || self.config.resume.is_some())
            && let Some((_, named)) = claude::resumed_conversation(&extra)
        {
            // A conversation resumed by id resumes on whichever harness is leased, and
            // after the client copied it to another account, resumes the copy. The first
            // launch of a session opened to resume one takes it from the harness it names.
            let copied = self.copied.borrow().clone();
            let opened = self
                .config
                .resume
                .clone()
                .filter(|resume| resume.id == named);
            let resume = match copied {
                Some(copy) => {
                    claude::resume_instead(&mut extra, &copy.id);
                    Some(copy)
                }
                None if include_initial_prompt && opened.is_some() => opened,
                None => self.holder_of(&named).or(opened),
            };
            if let Some(resume) = resume {
                self.place_resumed_conversation(&resume, account)?;
            }
        }
        let mut spec = adapter.build_spawn_spec(
            account,
            &self.config.cwd,
            route.as_ref().map(|r| r.model.as_str()).or(self
                .config
                .model
                .as_deref()
                .filter(|_| !foreign)),
            &extra,
        )?;
        if let Some(r) = route.as_ref() {
            r.bind_spawn(&mut spec)?;
        }
        // Every client of the session gets it, the first and each one after a switch.
        let home = spec
            .env
            .iter()
            .rev()
            .find(|(k, _)| k == "HOME")
            .map(|(_, v)| std::ffi::OsString::from(v))
            .or_else(|| std::env::var_os("HOME"))
            .filter(|h| !h.is_empty());
        if self.config.primer {
            vapor_providers::primer::apply(
                account.provider,
                &mut spec,
                home.as_deref().map(Path::new),
            );
        }
        // spec[impl naming.compat.features]
        // Choose one reviewer for this child. A reconnect can affect the next
        // launch, but a prompt the installed hook deferred stays with the person.
        let mut review_route = if owned_auto_review
            && account.provider != ProviderKind::Codex
            && self.judge.is_none()
            && self.spawn_customizer.is_none()
        {
            self.approval_control.hook_route()
        } else {
            ReviewRoute::Terminal
        };
        if review_route == ReviewRoute::Native
            && !std::env::current_exe().is_ok_and(|vapor_exe| {
                matches!(
                    vapor_providers::approval_hook::apply(
                        account.provider,
                        &mut spec,
                        &vapor_exe,
                        home.as_deref().map(Path::new),
                    ),
                    vapor_providers::approval_hook::Applied::Added
                        | vapor_providers::approval_hook::Applied::Merged
                )
            })
        {
            review_route = ReviewRoute::Terminal;
        }
        let spec = match &self.spawn_customizer {
            Some(customizer) => customizer(account, spec),
            None => spec,
        };
        Ok((spec, review_route))
    }
}

enum AdmissionResult {
    Admitted,
    ModelChange,
    Limited(String),
    TimedOut,
}

/// Drops one-shot CLI initial prompts and Codex `resume`/`fork` subcommand targets from
/// `extra_args` on replacement launches so a rotated client opens at an empty prompt and
/// takes Vapor's staged handoff instead of replaying the first turn's prompt or failing to
/// resume another profile's conversation ID.
// spec[impl session.rotation.at-limit]
fn replacement_cli_args(provider: ProviderKind, args: &[String]) -> Option<Vec<String>> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum CodexSubcommand {
        Resume,
        Fork,
    }

    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let delimited_prompt = end + 1 < args.len();
    let args = &args[..end];
    let mut out = Vec::with_capacity(args.len());
    let mut i = 0;
    let mut removed_positionals: usize = 0;
    let mut codex_subcommand: Option<CodexSubcommand> = None;
    while i < args.len() {
        let arg = &args[i];
        if provider == ProviderKind::Antigravity {
            if arg == "--prompt-interactive" || arg == "-i" {
                i += 2;
                continue;
            }
            if arg.starts_with("--prompt-interactive=") || (arg.starts_with("-i") && arg.len() > 2)
            {
                i += 1;
                continue;
            }
        }
        if provider == ProviderKind::Codex {
            if matches!(
                arg.as_str(),
                "-m" | "--model"
                    | "-c"
                    | "--config"
                    | "-s"
                    | "--sandbox"
                    | "-a"
                    | "--ask-for-approval"
                    | "-p"
                    | "--profile"
                    | "-C"
                    | "--cd"
                    | "-i"
                    | "--image"
                    | "--add-dir"
                    | "--enable"
                    | "--disable"
                    | "--local-provider"
                    | "--remote"
                    | "--remote-auth-token-env"
                    | "--env"
                    | "--color"
            ) {
                out.extend_from_slice(args.get(i..i + 2)?);
                i += 2;
                continue;
            }
            if let Some(subcommand) = codex_subcommand {
                let subcommand_only = matches!(arg.as_str(), "--last" | "--all")
                    || arg.starts_with("--last=")
                    || arg.starts_with("--all=")
                    || (subcommand == CodexSubcommand::Resume
                        && (arg == "--include-non-interactive"
                            || arg.starts_with("--include-non-interactive=")));
                if subcommand_only {
                    i += 1;
                    continue;
                }
            }
            if (arg.starts_with("--") && arg.contains('='))
                || (arg.len() > 2
                    && matches!(
                        &arg.as_bytes()[..2],
                        b"-m" | b"-c" | b"-s" | b"-a" | b"-p" | b"-C" | b"-i"
                    ))
                || matches!(
                    arg.as_str(),
                    "--no-alt-screen"
                        | "--full-auto"
                        | "--dangerously-bypass-approvals-and-sandbox"
                        | "--dangerously-bypass-hook-trust"
                        | "--approve-for-me"
                        | "--yolo"
                        | "--not-so-yolo"
                        | "--search"
                        | "--oss"
                        | "--cloud"
                        | "--strict-config"
                        | "--no-daemon"
                        | "--worktree"
                )
            {
                out.push(arg.clone());
                i += 1;
                continue;
            }
            // Codex accepts a single positional prompt before or after options, or an
            // interactive `resume`/`fork` subcommand with optional session ID and prompt.
            if !arg.starts_with('-') {
                if codex_subcommand.is_none() && removed_positionals == 0 {
                    match arg.as_str() {
                        "resume" => {
                            codex_subcommand = Some(CodexSubcommand::Resume);
                            i += 1;
                            continue;
                        }
                        "fork" => {
                            codex_subcommand = Some(CodexSubcommand::Fork);
                            i += 1;
                            continue;
                        }
                        _ => {}
                    }
                }
                let max_positionals = if codex_subcommand.is_some() { 2 } else { 1 };
                if removed_positionals >= max_positionals {
                    return None;
                }
                removed_positionals += 1;
                i += 1;
                continue;
            }
            // A word after an unfamiliar switch may be its value, a subcommand, or a positional.
            // Copy the switch and its value only when all possible positionals are accounted for
            // and no later `resume`/`fork` subcommand could own the `--` delimiter.
            if args.get(i + 1).is_some_and(|v| !v.starts_with('-')) {
                let positionals_known = if codex_subcommand.is_some() {
                    removed_positionals >= 2 || (delimited_prompt && removed_positionals >= 1)
                } else {
                    !args[i + 1..]
                        .iter()
                        .any(|w| matches!(w.as_str(), "resume" | "fork"))
                        && (removed_positionals >= 1 || delimited_prompt)
                };
                if !positionals_known {
                    return None;
                }
                out.extend_from_slice(&args[i..i + 2]);
                i += 2;
                continue;
            }
        }
        out.push(arg.clone());
        i += 1;
    }
    Some(out)
}

/// Waits for a replacement client to reach an empty prompt. It is not attached to the host
/// terminal yet, so nothing but this loop can answer its capability query or the folder
/// question it asks at launch.
fn wait_for_replacement_admission(
    rep: &mut LivePty,
    timeout: Duration,
    gate: &SessionApproval,
    mut answerer: FolderAnswerer,
) -> AdmissionResult {
    let mut deadline = Instant::now() + timeout;
    let mut view = ScreenView::default();
    let mut last = Instant::now();
    let admitted_policy = gate.current();

    loop {
        let now = Instant::now();
        // The time spent looking up the login the copy question may be answered for is
        // not the client's: the deadline moves by it. The lookup ends on its own timeout.
        if rep.copier.awaits_login() {
            deadline += now.saturating_duration_since(last);
        }
        last = now;
        if now >= deadline {
            return AdmissionResult::TimedOut;
        }
        let remaining = deadline.saturating_duration_since(now).min(POLL_INTERVAL);

        match rep.rx.recv_timeout(remaining) {
            Ok(PtyEvent::Output(chunk)) => {
                rep.absorb(&chunk, true);
                view = ScreenView::read(rep);
            }
            Ok(PtyEvent::Wake) => {}
            Ok(PtyEvent::Eof) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                return AdmissionResult::TimedOut;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        let now = Instant::now();
        rep.observe_launch_choice(gate, &view, 0);
        let permitted = gate.if_current(admitted_policy, || {
            rep.answer_folder(now, &mut answerer, view.folder_question.as_ref(), None);
            rep.answer_copy(now, view.account_copy.as_ref(), None);
        });
        // No person can answer on the hidden terminal. Wait for a redraw
        // after Enter and consume any newer output before giving up.
        let cannot_answer_folder = view.folder_question.is_some()
            && !answerer.engaged()
            && !answerer.answered()
            && rep.output_current();
        if (permitted.is_none() && (view.folder_question.is_some() || view.account_copy.is_some()))
            || cannot_answer_folder
            || (view.account_copy.is_some() && rep.copier.left_to_person().is_some())
        {
            rep.choice_audit.waiting();
            return AdmissionResult::TimedOut;
        }
        // This client has no attached terminal for the person to decide in.
        // Decline the handoff without approving a switch or charging a limit.
        if view.person_question() && rep.output_current() {
            return AdmissionResult::TimedOut;
        }
        if view.model_change || is_codex_warning(view.classification) {
            if rep.output_current() {
                return AdmissionResult::ModelChange;
            }
            continue;
        }
        if view.account_copy.is_some() {
            // Nobody else will answer it: a replacement left to wait cannot take over.
            if !rep.copier.enabled() {
                return AdmissionResult::TimedOut;
            }
            continue;
        }
        if view.folder_question.is_some() {
            continue;
        }
        if let Some(reason) = is_limit_state(view.classification) {
            return AdmissionResult::Limited(reason.to_string());
        }
        if view.at_empty_prompt && rep.delivery_refusal(false, false).is_none() {
            return AdmissionResult::Admitted;
        }
    }
}

/// What the session loop reads off a client's screen each time it changes.
#[derive(Clone)]
struct ScreenView {
    classification: ScreenClassification,
    /// The folder question the client is waiting on, read structurally.
    folder_question: Option<FolderQuestion>,
    /// A choice panel can leave an editor visible beneath it or in another pane.
    dialog: Option<vapor_vt::ClientDialog>,
    /// Only the person can accept the proposed model.
    model_change: bool,
    /// The request for permission the client is waiting on, read structurally.
    approval: Option<ApprovalRequest>,
    /// Claude Code's question about a conversation another account started.
    account_copy: Option<AccountCopyQuestion>,
    at_empty_prompt: bool,
    /// Active turn in progress with an empty focused composer (for `/btw` / urgent delivery).
    at_empty_working_composer: bool,
}

impl Default for ScreenView {
    fn default() -> Self {
        Self {
            classification: ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown),
            folder_question: None,
            dialog: None,
            model_change: false,
            approval: None,
            account_copy: None,
            at_empty_prompt: false,
            at_empty_working_composer: false,
        }
    }
}

impl ScreenView {
    fn person_question(&self) -> bool {
        self.dialog == Some(vapor_vt::ClientDialog::Question)
    }

    // spec[impl approval-request.reread]
    /// Even a queued frame can contain the first bytes of a question.
    /// Start tracking before supervision. Only confirmed progress or
    /// leaving this client clears the input boundary.
    fn track_menu_input(&self, approver: &mut Approver, generation: u64) {
        if self.folder_question.is_some()
            || self.account_copy.is_some()
            || self.approval.is_some()
            || !(self.at_empty_prompt || at_work(self.classification))
        {
            approver.begin_menu_input(generation);
        }
    }

    fn command_prompt(&self) -> bool {
        matches!(
            self.classification,
            ScreenClassification::Antigravity(AntigravityState::CommandApprovalPrompt)
        )
    }

    fn terminal_status(&self, handles_requests: bool) -> Option<ProgramStatus> {
        let status = osc_status_for_screen(self.classification)?;
        let permission = self.folder_question.is_some()
            || self.command_prompt()
            || (self.approval.is_some() && handles_requests);
        (!(permission && status == ProgramStatus::Blocked)).then_some(status)
    }

    fn read(pty: &LivePty) -> Self {
        let provider = to_vt_provider(pty.provider);
        let unknown = || {
            let classification = match provider {
                vapor_vt::ProviderKind::ClaudeCode => {
                    ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown)
                }
                vapor_vt::ProviderKind::Codex => ScreenClassification::Codex(CodexState::Unknown),
                vapor_vt::ProviderKind::Antigravity => {
                    ScreenClassification::Antigravity(AntigravityState::Unknown)
                }
            };
            Self {
                classification,
                folder_question: None,
                dialog: None,
                model_change: false,
                approval: None,
                account_copy: None,
                at_empty_prompt: false,
                at_empty_working_composer: false,
            }
        };
        if !pty.screen.frame_complete() || !pty.screen.drawn_since_resize() {
            return unknown();
        }
        let lines = pty.screen.visible_lines();
        let cols = pty.screen.cols();
        let cursor = Some(pty.screen.cursor());
        let classification = classify_lines(provider, &lines, Some(cols), cursor);
        if is_limit_state(classification).is_some() && !pty.limit_frame_current(classification) {
            return unknown();
        }
        let dialog = vapor_vt::client_dialog_lines(provider, &lines);
        Self {
            classification,
            dialog,
            folder_question: read_folder_question_lines(provider, &lines, cols),
            model_change: pty.provider == ProviderKind::Codex
                && vapor_vt::codex_model_change_lines(&lines),
            approval: read_approval_request_lines(provider, &lines, cols),
            account_copy: (pty.provider == ProviderKind::Claude)
                .then(|| read_account_copy_question_lines(&lines, cols))
                .flatten(),
            at_empty_prompt: dialog.is_none() && is_admitted_state(classification),
            at_empty_working_composer: dialog.is_none()
                && vapor_vt::has_empty_working_composer_lines(provider, &lines, Some(cols), cursor),
        }
    }
}

/// The status a screen shows, for a client that does not report its own.
fn screen_status(cls: ScreenClassification) -> Option<Status> {
    match cls {
        ScreenClassification::ClaudeCode(ClaudeCodeState::Working)
        | ScreenClassification::Codex(CodexState::Working)
        | ScreenClassification::Antigravity(AntigravityState::Working) => Some(Status::working()),
        ScreenClassification::ClaudeCode(ClaudeCodeState::EmptyInputBox)
        | ScreenClassification::Codex(CodexState::EmptyInputBox)
        | ScreenClassification::Antigravity(AntigravityState::EmptyInputBox) => {
            Some(Status::idle())
        }
        _ => None,
    }
}

/// The folders a launch question may be answered for; see [`allowed_folders_in`].
fn allowed_folders(provider: ProviderKind, cwd: &str) -> Vec<String> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    allowed_folders_in(provider, cwd, home.as_deref())
}

/// The session's folder in every spelling a client may print: as given and resolved. For
/// Codex, which saves its answer for the repository the folder belongs to, also that
/// repository's root, unless the root is the home folder, a folder above it or the
/// filesystem root: a home folder kept in git is not a project, and answering for it would
/// answer for everything.
fn allowed_folders_in(provider: ProviderKind, cwd: &str, home: Option<&Path>) -> Vec<String> {
    let mut folders = vec![cwd.to_string()];
    let mut add = |path: &Path| {
        let text = path.to_string_lossy().into_owned();
        if !folders.contains(&text) {
            folders.push(text);
        }
    };
    let given = PathBuf::from(cwd);
    let resolved = std::fs::canonicalize(&given).ok();
    if let Some(resolved) = &resolved {
        add(resolved);
    }
    if provider == ProviderKind::Codex {
        let home = home.map(|home| std::fs::canonicalize(home).unwrap_or_else(|_| home.into()));
        // The home folder, anything above it, and the filesystem root.
        let too_wide = |root: &Path| {
            root.parent().is_none()
                || home.as_deref().is_some_and(|home| {
                    home.starts_with(root)
                        || std::fs::canonicalize(root).is_ok_and(|real| home.starts_with(real))
                })
        };
        for base in std::iter::once(&given).chain(resolved.as_ref()) {
            if let Some(root) = base.ancestors().find(|dir| dir.join(".git").exists())
                && !too_wide(root)
            {
                add(root);
            }
        }
    }
    folders
}

/// Finds the unique root conversation file held open for writing by `pid` or its descendants.
fn child_open_conversation(
    pid: u32,
    provider: ProviderKind,
    cwd: &str,
    profile: Option<&Path>,
) -> Option<PathBuf> {
    // A retry shares the first query's budget on the terminal thread.
    let deadline = Instant::now() + Duration::from_millis(250);
    let files = tree_writer_scan(pid, deadline);
    conversation_from_scan(provider, cwd, profile, files, || {
        tree_writer_scan(pid, deadline).into_files()
    })
}

fn conversation_from_scan(
    provider: ProviderKind,
    cwd: &str,
    profile: Option<&Path>,
    files: WriterScan,
    retry: impl FnOnce() -> Option<Vec<PathBuf>>,
) -> Option<PathBuf> {
    // A helper can exit between enumerating descendants and reading their
    // descriptors. Retry that incomplete sample once. Never retry conflicting
    // observations or a complete sample, even if a later scan would differ.
    let files = match files {
        WriterScan::Complete(files) => files,
        WriterScan::Incomplete if provider == ProviderKind::Codex => retry()?,
        WriterScan::Incomplete | WriterScan::Changed => return None,
    };
    let path = owned_conversation(files, provider, cwd)?;
    if provider == ProviderKind::Codex
        && let Some(profile) = profile
        && !path.starts_with(profile.join("sessions").canonicalize().ok()?)
    {
        return None;
    }
    Some(path)
}

fn owned_conversation(files: Vec<PathBuf>, provider: ProviderKind, cwd: &str) -> Option<PathBuf> {
    let expected_claude_slug =
        (provider == ProviderKind::Claude).then(|| claude::slug_for_cwd(cwd));
    let mut selected = None;
    let mut seen = std::collections::BTreeSet::new();

    for raw in files {
        // The client may also have terminals, pipes, logs, and sockets open.
        // Do not follow links or ever open a FIFO to parse metadata.
        if raw.extension().and_then(|ext| ext.to_str()) != Some("jsonl")
            || !std::fs::symlink_metadata(&raw).is_ok_and(|meta| meta.file_type().is_file())
        {
            continue;
        }
        let Ok(path) = raw.canonicalize() else {
            continue;
        };
        if !seen.insert(path.clone()) {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let keep = match provider {
            ProviderKind::Codex => {
                stem.starts_with("rollout-")
                    && path
                        .ancestors()
                        .any(|dir| dir.file_name().and_then(|n| n.to_str()) == Some("sessions"))
                    && is_root_codex_rollout_for_cwd(&path, cwd)
            }
            ProviderKind::Claude => {
                let slug = expected_claude_slug.as_deref().unwrap_or_default();
                path.parent()
                    .and_then(|dir| {
                        let project = dir.file_name()?.to_str()?;
                        let parent = dir.parent()?.file_name()?.to_str()?;
                        Some(parent == "projects" && project == slug)
                    })
                    .unwrap_or(false)
            }
            // Antigravity also needs the account's brain directory and
            // distinguishes a missing log from conflicting observations.
            ProviderKind::Antigravity => false,
        };
        // One process may serve two primary conversations. Neither the latest
        // write nor the name of the file proves which owns the visible editor.
        if keep && selected.replace(path).is_some() {
            return None;
        }
    }
    selected
}

fn parse_provider_failure(provider: ProviderKind, tail: &str) -> Option<TurnFailure> {
    match provider {
        ProviderKind::Claude => claude_turn_failure(tail),
        ProviderKind::Codex => codex_turn_failure(tail),
        ProviderKind::Antigravity => antigravity_turn_failure(tail),
    }
}

#[derive(PartialEq, Eq)]
enum WalkOutcome {
    Committed,
    Withdrawn,
    Exhausted,
}

enum SwitchDelivery {
    Handoff {
        bundle: Box<HandoffBundle>,
        check: Option<Box<DeliveryCheck>>,
        submission: Submission,
    },
    /// The original log changed while the replacement was starting.
    RecheckLog,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Submission {
    BeforeEnter,
    LimitedAfterEnter,
    Submitted,
}

impl Submission {
    fn limited(entered: bool) -> Self {
        if entered {
            Self::LimitedAfterEnter
        } else {
            Self::BeforeEnter
        }
    }
}

/// A late replay can have a plausible start and end in the short tail,
/// while the full history places that answer *before* the new request.
/// Check the order as well as the text. Two builds can say the same thing.
fn matches_codex_answer(turn: &CompletedTurn, bundle: &HandoffBundle) -> bool {
    let (Some(request), Some(answer)) = (&turn.user_prompt, bundle.last_final_answer_index) else {
        return false;
    };
    bundle.active_prompt.as_ref() == Some(request)
        && bundle
            .recent_turns
            .get(answer)
            .is_some_and(|t| t.role == "assistant" && t.text == turn.assistant_response)
        && bundle
            .recent_turns
            .iter()
            .enumerate()
            .rev()
            .find(|(_, t)| t.role == "user" && !vapor_core::followup::is_question_reply(&t.text))
            .is_some_and(|(i, t)| i < answer && t.text == *request)
}

/// A long tool result can push the request outside the tail read for
/// completion. Use the staged request only for the same, last answer.
fn recap_source(mut turn: CompletedTurn, bundle: &HandoffBundle) -> CompletedTurn {
    if turn.user_prompt.is_none()
        && let Some(i) = bundle.last_final_answer_index
        && Some(i) == bundle.recent_turns.len().checked_sub(1)
        && bundle.recent_turns[i].role == "assistant"
        && bundle.recent_turns[i].text == turn.assistant_response
    {
        turn.user_prompt.clone_from(&bundle.active_prompt);
    }
    turn
}

struct PendingHandoff {
    bundle: Box<HandoffBundle>,
    check: Option<Box<DeliveryCheck>>,
    action: stage::HandoffAction,
    completed: Option<CompletedTurn>,
    generation: u64,
    submission: Submission,
}

impl PendingHandoff {
    /// A fresh refusal of exactly the handoff can carry its original
    /// action. Ambiguous delivery can only carry the answer for a recap.
    /// Once the transcript shows new work, stage that conversation instead.
    fn carry(
        &self,
        reader: &FailureReader,
        path: Option<&Path>,
    ) -> Option<(stage::HandoffAction, Option<CompletedTurn>)> {
        use vapor_providers::interrupted::{HandoffProgress, handoff_progress};
        let original = || Some((self.action, self.completed.clone()));
        if self.submission == Submission::BeforeEnter {
            return original();
        }
        if let Some(window) = path.and_then(|path| read_turn_tail(reader.provider, path).ok())
            && let Some(tail) = window.for_automation()
        {
            let start = unix_ms(reader.started_at);
            let prompt = typed_input::join_lines(&self.bundle.continuation_prompt);
            match handoff_progress(reader.provider, tail, &prompt, start) {
                HandoffProgress::Advanced => return None,
                HandoffProgress::PromptOnly
                    if reader.parse_failure(tail).is_some_and(|failure| {
                        failure.kind == FailureKind::UsageLimit && failure.at_ms > start
                    }) =>
                {
                    return original();
                }
                _ => {}
            }
        }
        Some((stage::HandoffAction::Recap, None))
    }
}

struct WalkEvidence<'a> {
    forward: Option<&'a HandoffBundle>,
    source: stage::HandoffSource<'a>,
    warning: bool,
    failure_id: Option<&'a str>,
    reader: &'a FailureReader,
    input_at_detection: u64,
}

/// At most one process-tree query per active client. A result belongs only to
/// the output generation it sampled. A pending probe never delays PTY reads.
struct ConversationProbe {
    output: Instant,
    result: mpsc::Receiver<Option<PathBuf>>,
}

enum CompletedTurnRead {
    Found(CompletedTurn),
    Pending,
    NotCompleted,
    NoTranscript,
}

/// Only one scan at a time. Keep reads of a long rollout off the PTY
/// input loop. Recheck the active file and its current revision on wake,
/// even if the client has not drawn another frame.
#[derive(Default)]
struct RolloutValidation {
    checked: codex::RolloutCheck,
    pending: Option<mpsc::Receiver<std::io::Result<codex::RolloutCheck>>>,
}

impl RolloutValidation {
    fn completed(&mut self, path: &Path, wake: &mpsc::Sender<PtyEvent>) -> CompletedTurnRead {
        use std::task::Poll;
        let Ok(window) = read_turn_tail(ProviderKind::Codex, path) else {
            return CompletedTurnRead::NotCompleted;
        };
        if !window.records().ends_with('\n') {
            return CompletedTurnRead::NotCompleted;
        }
        if let Some(scan) = &self.pending {
            match scan.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return CompletedTurnRead::Pending,
                Ok(Ok(checked)) => self.checked = checked,
                _ => {
                    self.pending = None;
                    return CompletedTurnRead::NotCompleted;
                }
            }
            self.pending = None;
        }
        match window.checked(&self.checked) {
            Poll::Ready(tail) => match tail.and_then(codex_completed_turn) {
                Some(turn) => CompletedTurnRead::Found(turn),
                None => CompletedTurnRead::NotCompleted,
            },
            Poll::Pending => {
                let (tx, rx) = mpsc::sync_channel(1);
                let path = path.to_owned();
                let wake = wake.clone();
                let mut checked = std::mem::take(&mut self.checked);
                let scan = std::thread::Builder::new()
                    .name("vapor-turn-history".into())
                    .spawn(move || {
                        let result = checked.refresh(&path).map(|()| checked);
                        if tx.send(result).is_ok() {
                            let _ = wake.send(PtyEvent::Wake);
                        }
                    });
                if scan.is_err() {
                    return CompletedTurnRead::NotCompleted;
                }
                self.pending = Some(rx);
                CompletedTurnRead::Pending
            }
        }
    }
}

fn screen_turn_id(screen_tail: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(b"screen\0");
    digest.update(screen_tail.as_bytes());
    let mut id = String::from("screen:");
    for byte in digest.finalize() {
        use std::fmt::Write as _;
        let _ = write!(&mut id, "{byte:02x}");
    }
    id
}

fn agy_brain_dir(account: &AccountRecord) -> Option<PathBuf> {
    if let Some(raw) = account
        .config_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let path = Path::new(raw);
        return path
            .ends_with(".gemini/antigravity-cli")
            .then(|| path.join("brain"));
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".gemini/antigravity-cli/brain"))
}

fn safe_no_symlink_file(root: &Path, components: &[&str]) -> Option<PathBuf> {
    let mut path = root.canonicalize().ok()?;
    for component in components {
        path.push(component);
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if meta.is_symlink() {
            return None;
        }
    }
    std::fs::symlink_metadata(&path)
        .ok()
        .filter(|m| m.file_type().is_file())
        .map(|_| path)
}

#[derive(Debug)]
struct UnverifiedWriter;

/// Reads the latest failed or completed turn from the conversation the active client is writing.
struct FailureReader {
    provider: ProviderKind,
    child_pid: Option<u32>,
    config_dir: Option<PathBuf>,
    agy_brain: Option<PathBuf>,
    native_id: Option<String>,
    wake_tx: mpsc::Sender<PtyEvent>,
    cwd: String,
    started_at: SystemTime,
    probed_output: Option<Instant>,
    probe: Option<ConversationProbe>,
    probe_finished: Option<Instant>,
    tree_path: Option<PathBuf>,
    last_verified_codex: Option<PathBuf>,
    validation: RolloutValidation,
    /// The file last parsed, its size and time, and what it held.
    last: Option<(PathBuf, u64, SystemTime, Option<TurnFailure>)>,
}

impl FailureReader {
    fn new(pty: &LivePty, cwd: &str) -> Self {
        let config_dir = provider_config_dir(&pty.account, pty.provider);
        let agy_brain = (pty.provider == ProviderKind::Antigravity)
            .then(|| agy_brain_dir(&pty.account))
            .flatten();
        Self {
            provider: pty.provider,
            child_pid: pty.child.process_id(),
            config_dir,
            agy_brain,
            native_id: pty.native_id.clone(),
            wake_tx: pty.wake_tx.clone(),
            cwd: cwd.to_string(),
            started_at: pty.started_at,
            probed_output: None,
            probe: None,
            probe_finished: None,
            tree_path: None,
            last_verified_codex: None,
            validation: RolloutValidation::default(),
            last: None,
        }
    }

    fn set_native_id(&mut self, native_id: Option<&str>) {
        if self.native_id.as_deref() != native_id {
            // An unchanged screen is possible after /new. A scan finishing
            // for the previous conversation has no authority on this one.
            self.probed_output = None;
            self.probe_finished = None;
            self.probe = None;
            self.tree_path = None;
            self.last_verified_codex = None;
            self.validation = RolloutValidation::default();
            self.last = None;
        }
        self.native_id = native_id.map(str::to_owned);
    }

    fn active_path(&self) -> Option<PathBuf> {
        if self.provider == ProviderKind::Antigravity {
            return self.antigravity_conversation().ok().flatten();
        }
        let path = if self.provider == ProviderKind::Codex {
            self.tree_path.as_ref()
        } else {
            self.last
                .as_ref()
                .map(|(path, _, _, _)| path)
                .or(self.tree_path.as_ref())
        }?;
        std::fs::symlink_metadata(path)
            .ok()?
            .file_type()
            .is_file()
            .then(|| path.clone())
    }

    fn current_writer(&self) -> Option<PathBuf> {
        child_open_conversation(
            self.child_pid?,
            self.provider,
            &self.cwd,
            self.config_dir.as_deref(),
        )
    }

    // An earned reset can finish the session before another idle probe. Keep
    // the same ownership evidence for the outcome and for the limit decision.
    // A pending sample of an older frame must never overwrite this result.
    fn refresh_for_screen(&mut self, output: Instant) {
        self.probe = None;
        self.last = None;
        self.probed_output = Some(output);
        self.tree_path = self.current_writer();
        self.probe_finished = Some(Instant::now());
    }

    fn codex_path(&mut self, output: Instant) -> Option<PathBuf> {
        let pid = self.child_pid?;
        if self.probed_output != Some(output) {
            self.tree_path = None;
            self.last = None;
        }
        if let Some(probe) = &self.probe {
            match probe.result.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return None,
                result => {
                    if probe.output == output {
                        self.probed_output = Some(output);
                        self.probe_finished = Some(Instant::now());
                        self.tree_path = result.ok().flatten();
                        if let Some(path) = &self.tree_path {
                            self.last_verified_codex = Some(path.clone());
                        }
                        self.last = None;
                    }
                    self.probe = None;
                }
            }
        }
        if self.probed_output == Some(output) {
            if let Some(path) = self.active_path() {
                return Some(path);
            }
            // A client can open its log after drawing its final frame. Retry a
            // missed probe at low frequency, without spawning a process per tick.
            if self
                .probe_finished
                .is_some_and(|at| at.elapsed() < Duration::from_secs(5))
            {
                return None;
            }
        }
        self.tree_path = None;
        self.last = None;
        self.probed_output = Some(output);
        self.probe_finished = Some(Instant::now());
        let (tx, result) = mpsc::sync_channel(1);
        let cwd = self.cwd.clone();
        let profile = self.config_dir.clone();
        let wake = self.wake_tx.clone();
        std::thread::Builder::new()
            .name("vapor-rollout".into())
            .spawn(move || {
                let _ = tx.send(child_open_conversation(
                    pid,
                    ProviderKind::Codex,
                    &cwd,
                    profile.as_deref(),
                ));
                let _ = wake.send(PtyEvent::Wake);
            })
            .ok()?;
        self.probe = Some(ConversationProbe { output, result });
        None
    }

    fn resolve_path(&mut self, last_output: Instant) -> Option<PathBuf> {
        if self.provider == ProviderKind::Codex {
            return self.codex_path(last_output);
        }
        if self.provider == ProviderKind::Claude {
            return self.named_claude_path();
        }
        if self.probed_output != Some(last_output) {
            self.probed_output = Some(last_output);
            self.tree_path = self.active_path();
        }
        self.tree_path.clone().filter(|path| path.is_file())
    }

    fn read_with_len(&mut self, last_output: Instant) -> Option<(TurnFailure, u64)> {
        let path = self.resolve_path(last_output)?;
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if !meta.file_type().is_file() {
            return None;
        }
        let len = meta.len();
        let modified = meta.modified().ok()?;
        if let Some((last_path, last_len, at, failure)) = &self.last
            && *last_path == path
            && *last_len == len
            && *at == modified
        {
            return failure.clone().map(|f| (f, len));
        }
        let tail = read_turn_tail(self.provider, &path).ok()?;
        let failure = self.parse_failure(tail.records()).filter(|failure| {
            failure.kind == FailureKind::UsageLimit || tail.for_automation().is_some()
        });
        self.last = Some((path, len, modified, failure.clone()));
        failure.map(|f| (f, len))
    }

    fn parse_failure(&self, tail: &str) -> Option<TurnFailure> {
        if self.provider == ProviderKind::Claude {
            let (id, _) = self.claude_session()?;
            return claude_session_failure(tail, &id);
        }
        let failure = parse_provider_failure(self.provider, tail)?;
        if self.provider == ProviderKind::Codex
            && failure.kind == FailureKind::Transient
            && vapor_providers::codex::turn_status(tail).waiting()
        {
            return None;
        }
        Some(failure)
    }

    fn read(&mut self, last_output: Instant) -> Option<TurnFailure> {
        self.read_with_len(last_output).map(|(failure, _)| failure)
    }

    fn continuation_failure(&mut self, output: Instant) -> FailureRead {
        // A renewed decision must read the actual bytes even on filesystems
        // whose modification timestamps cannot distinguish rapid rewrites.
        self.last = None;
        let failure = self.read(output);
        if self.probe.is_some() {
            FailureRead::Pending
        } else {
            FailureRead::Ready(failure)
        }
    }

    fn conversation_for_completed_turn(&mut self, last_output: Instant) -> Option<PathBuf> {
        match self.provider {
            ProviderKind::Claude | ProviderKind::Antigravity => self.resolve_path(last_output),
            ProviderKind::Codex => {
                if let Some(path) = self.resolve_path(last_output) {
                    self.last_verified_codex = Some(path.clone());
                    return Some(path);
                }
                if self.probe.is_some() {
                    return None;
                }
                self.last_verified_codex.as_ref().and_then(|path| {
                    std::fs::symlink_metadata(path)
                        .ok()
                        .filter(|m| m.file_type().is_file())
                        .map(|_| path.clone())
                })
            }
        }
    }

    /// The active writer can move before the native ID changes. Only a
    /// complete scan without a writer permits falling back to the named log
    /// or to a screen-only switch.
    fn antigravity_conversation(&self) -> Result<Option<PathBuf>, UnverifiedWriter> {
        let Some(pid) = self.child_pid else {
            return Ok(self.named_antigravity_path());
        };
        let deadline = Instant::now() + Duration::from_millis(250);
        let scan = match tree_writer_scan(pid, deadline) {
            WriterScan::Incomplete => tree_writer_scan(pid, deadline),
            scan => scan,
        };
        self.antigravity_writer(scan.into_files().ok_or(UnverifiedWriter)?)
    }

    fn antigravity_writer(&self, files: Vec<PathBuf>) -> Result<Option<PathBuf>, UnverifiedWriter> {
        let mut active = None;
        for file in files {
            if !file.ends_with(".system_generated/logs/transcript.jsonl") {
                continue;
            }
            let brain = self
                .agy_brain
                .as_ref()
                .and_then(|root| root.canonicalize().ok())
                .ok_or(UnverifiedWriter)?;
            let path = file.canonicalize().map_err(|_| UnverifiedWriter)?;
            if !file.symlink_metadata().is_ok_and(|m| m.is_file())
                || crate::trail::antigravity_transcript_id(&brain, &path).is_none()
                || active.as_ref().is_some_and(|held| held != &path)
            {
                return Err(UnverifiedWriter);
            }
            active = Some(path);
        }
        Ok(active.or_else(|| self.named_antigravity_path()))
    }

    fn named_antigravity_path(&self) -> Option<PathBuf> {
        let id = self
            .native_id
            .as_deref()
            .filter(|id| vapor_providers::trail::uuid(id))?;
        safe_no_symlink_file(
            self.agy_brain.as_deref()?,
            &[id, ".system_generated", "logs", "transcript.jsonl"],
        )
    }

    fn named_claude_path(&self) -> Option<PathBuf> {
        let (id, _) = self.claude_session()?;
        if !vapor_providers::trail::uuid(&id) {
            return None;
        }
        let slug = claude::slug_for_cwd(&self.cwd);
        safe_no_symlink_file(
            self.config_dir.as_deref()?,
            &["projects", &slug, &format!("{id}.jsonl")],
        )
    }

    // The live child can change conversations after launch. Only fall
    // back to the launch ID if the child has no session file at all.
    // An unrelated writer in the same folder is never evidence of ownership.
    // The second value means that the child itself reported idle.
    fn claude_session(&self) -> Option<(String, bool)> {
        let launch = || self.native_id.clone().map(|id| (id, false));
        let Some(pid) = self.child_pid else {
            return launch();
        };
        let root = self.config_dir.as_deref()?;
        let name = format!("{pid}.json");
        if std::fs::symlink_metadata(root.join("sessions").join(&name))
            .is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
        {
            return launch();
        }
        let path = safe_no_symlink_file(root, &["sessions", &name])?;
        let file = std::fs::File::open(path).ok()?;
        // Ignore a receipt left behind by a previous holder of this PID.
        // Allow for file timestamps recorded only to the nearest second.
        if self
            .started_at
            .duration_since(file.metadata().ok()?.modified().ok()?)
            .is_ok_and(|age| age >= Duration::from_secs(1))
        {
            return None;
        }
        let record: serde_json::Value = serde_json::from_reader(file.take(64 * 1024)).ok()?;
        let id = record["sessionId"].as_str()?;
        (record["pid"] == pid && record["cwd"] == self.cwd && vapor_providers::trail::uuid(id))
            .then(|| (id.to_owned(), record["status"] == "idle"))
    }

    fn read_completed_turn(&mut self, last_output: Instant) -> CompletedTurnRead {
        if self.read(last_output).is_some() {
            return CompletedTurnRead::NotCompleted;
        }
        if self.probe.is_some() {
            return CompletedTurnRead::Pending;
        }
        let Some(path) = self.conversation_for_completed_turn(last_output) else {
            return if self.probe.is_some() {
                CompletedTurnRead::Pending
            } else {
                CompletedTurnRead::NoTranscript
            };
        };
        if self.provider == ProviderKind::Codex {
            return self.validation.completed(&path, &self.wake_tx);
        }
        match read_completed_turn(self.provider, &path) {
            Some(turn) => CompletedTurnRead::Found(turn),
            None => CompletedTurnRead::NotCompleted,
        }
    }

    /// Reads an unresolved [`FailureKind::UsageLimit`] produced during this launch, excluding
    /// any failure already present in a resumed or copied conversation before this launch.
    fn read_fresh_usage_limit(&mut self, last_output: Instant) -> Option<TurnFailure> {
        let (failure, len) = self.read_with_len(last_output)?;
        self.fresh_limit(failure, len)
    }

    fn fresh_limit(&self, failure: TurnFailure, len: u64) -> Option<TurnFailure> {
        if failure.kind != FailureKind::UsageLimit {
            return None;
        }
        // File modification time can change when a conversation is copied.
        // Require the failure itself to be stamped after this client started.
        if len == 0 || failure.at_ms <= unix_ms(self.started_at) {
            return None;
        }
        match self.provider {
            ProviderKind::Claude => {
                let (id, idle) = self.claude_session()?;
                if !idle || self.native_id.as_deref().is_some_and(|named| named != id) {
                    return None;
                }
            }
            ProviderKind::Codex => {}
            ProviderKind::Antigravity => return None,
        }
        Some(failure)
    }

    /// At both decision points, re-read the exact held file. An asynchronous
    /// result, a cached parse, or an equal failure in a different file cannot
    /// authorize stopping the active client.
    fn verifies(&self, path: Option<&Path>, expected_id: &str) -> bool {
        let Some(path) = path else { return false };
        if self.provider == ProviderKind::Claude
            && self.named_claude_path().as_deref() != Some(path)
        {
            return false;
        }
        if self.provider == ProviderKind::Codex
            && self
                .child_pid
                .and_then(|pid| {
                    child_open_conversation(
                        pid,
                        self.provider,
                        &self.cwd,
                        self.config_dir.as_deref(),
                    )
                })
                .as_deref()
                != Some(path)
        {
            return false;
        }
        read_turn_tail(self.provider, path)
            .ok()
            .and_then(|tail| {
                let raw = tail.records();
                self.fresh_limit(self.parse_failure(raw)?, raw.len() as u64)
            })
            .is_some_and(|failure| failure.id == expected_id)
    }
}

/// Renews the session's lease in the background, so a slow or absent daemon never stalls
/// terminal output.
struct LeaseHeartbeat {
    shared: Arc<(Mutex<HeartbeatState>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

struct HeartbeatState {
    source: Option<crate::trail::NativeSource>,
    conversation_source: Option<crate::trail::NativeSource>,
    conversation: Option<(LeaseToken, u32, String)>,
    delivered: Option<(LeaseToken, u32, String)>,
    sync_seq: u64,
    turn_completed: bool,
    check_conversation: bool,
    token: Option<LeaseToken>,
    stop: bool,
}

impl HeartbeatState {
    #[cfg(test)]
    fn conversation_for(&self, active: LeaseToken, pid: u32) -> Option<String> {
        let (token, observed_pid, id) = self.conversation.as_ref()?;
        (self.token == Some(active) && *token == active && *observed_pid == pid).then(|| id.clone())
    }

    /// Returns the observed conversation id only when it belongs to `(active, pid)` and
    /// differs from the last value delivered or synced, preventing competing writers
    /// (`recorder.observe`, `record_native_copy`) from ping-ponging back to a cached id.
    fn take_conversation_change(&mut self, active: LeaseToken, pid: u32) -> Option<String> {
        let (token, observed_pid, id) = self.conversation.as_ref()?;
        if self.token != Some(active) || *token != active || *observed_pid != pid {
            return None;
        }
        if self.delivered.as_ref() == self.conversation.as_ref() {
            return None;
        }
        let id = id.clone();
        self.delivered = self.conversation.clone();
        Some(id)
    }

    fn sync_conversation(&mut self, active: LeaseToken, pid: u32, id: &str) {
        if self.token == Some(active) {
            let entry = Some((active, pid, id.to_owned()));
            self.conversation = entry.clone();
            self.delivered = entry;
            if let Some(source) = self
                .conversation_source
                .as_mut()
                .filter(|s| s.pid == pid && s.kind == ProviderKind::Claude)
            {
                source.explicit_id = Some(id.to_owned());
            }
            self.sync_seq = self.sync_seq.wrapping_add(1);
        }
    }
}

/// A short pass can open and close its transcript entirely between normal
/// samples. Retry source discovery on the sampler thread at the start of each
/// lease. This does not poll a provider, renew a lease, or block the PTY.
fn discover_mission_source(
    first_sample: bool,
    mut observe: impl FnMut() -> bool,
    mut wait_current: impl FnMut(Duration) -> bool,
) -> bool {
    if observe() || !first_sample {
        return true;
    }
    for delay in [50, 100, 200, 400, 800, 1600] {
        if !wait_current(Duration::from_millis(delay)) {
            return false;
        }
        if observe() {
            break;
        }
    }
    // Without an attributable source the daemon can only estimate this segment.
    true
}

impl LeaseHeartbeat {
    fn start<T: PoolTransport + 'static>(
        transport: Arc<T>,
        every: Duration,
        ttl_secs: u64,
        token: LeaseToken,
        session: SessionId,
        (source, conversation_source): (
            Option<crate::trail::NativeSource>,
            Option<crate::trail::NativeSource>,
        ),
        health: Option<crate::health::NativeTiming>,
    ) -> Self {
        let shared = Arc::new((
            Mutex::new(HeartbeatState {
                token: Some(token),
                source,
                conversation_source,
                conversation: None,
                delivered: None,
                sync_seq: 0,
                turn_completed: false,
                check_conversation: false,
                stop: false,
            }),
            Condvar::new(),
        ));
        let mut tracker = crate::trail::Tracker::new(health);
        // Spawn unconditionally so a rotation from Claude or Antigravity onto Codex
        // activates rollout watching even when Trail and Health were inactive at start.
        // While nothing needs sampling, the thread blocks on the condvar with zero work.
        {
            let trail_state = Arc::clone(&shared);
            let trail_client = Arc::clone(&transport);
            // SQLite, transcript scans, and external processes must never delay renewal
            // of a routing lease or the user's terminal.
            std::thread::spawn(move || {
                let (lock, wake) = &*trail_state;
                let mut sampled = None;
                let mut metadata = crate::trail::MetadataIndex::default();
                let Ok(mut state) = lock.lock() else { return };
                loop {
                    let has_work = |s: &HeartbeatState, has_tracker: bool| {
                        s.conversation_source.is_some()
                            || s.source
                                .as_ref()
                                .is_some_and(|src| has_tracker || src.mission_run_id.is_some())
                    };
                    let has_tracker = tracker.is_some();
                    let Ok(ready) =
                        wake.wait_while(state, |s| !s.stop && !has_work(s, has_tracker))
                    else {
                        return;
                    };
                    state = ready;
                    if state.stop {
                        return;
                    }
                    state.turn_completed = false;
                    state.check_conversation = false;
                    let token = state.token;
                    let sync_seq = state.sync_seq;
                    let source = state.source.clone();
                    let conv_source = state.conversation_source.clone();
                    drop(state);
                    let direct_conv = token.zip(conv_source).and_then(|(token, conv)| {
                        Some((token, conv.pid, metadata.observe(&conv)?))
                    });
                    let trail_conv = token.zip(source).and_then(|(token, source)| {
                        let first = sampled.replace(token) != Some(token);
                        if source.mission_run_id.is_some()
                            && let Some(home) = std::env::var_os("HOME")
                            && !discover_mission_source(
                                first,
                                || source.record_mission_source(Path::new(&home), token),
                                |delay| {
                                    let active = |s: &HeartbeatState| {
                                        !s.stop
                                            && s.token == Some(token)
                                            && s.source
                                                .as_ref()
                                                .is_some_and(|owner| owner.pid == source.pid)
                                    };
                                    let Ok(guard) = lock.lock() else { return false };
                                    wake.wait_timeout_while(guard, delay, |s| active(s))
                                        .is_ok_and(|(s, _)| active(&s))
                                },
                            )
                        {
                            return None;
                        }
                        let tracker = tracker.as_mut()?;
                        tracker.sample(trail_client.as_ref(), token, &session, &source);
                        Some((token, source.pid, tracker.take_native_conversation()?))
                    });
                    let conversation = direct_conv.or(trail_conv);
                    let Ok(mut relocked) = lock.lock() else {
                        return;
                    };
                    if relocked.token == token
                        && relocked.sync_seq == sync_seq
                        && conversation.is_some()
                    {
                        relocked.conversation = conversation;
                    }
                    // Short turns and `/new` checks request one extra read between
                    // the same periodic endpoints. Neither wake nor its I/O restarts
                    // the 15 s interval or the renewal clock.
                    let deadline = Instant::now() + Duration::from_secs(15);
                    loop {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        let Ok((mut next, _)) = wake.wait_timeout_while(relocked, remaining, |s| {
                            !s.stop
                                && s.token == token
                                && !s.turn_completed
                                && !s.check_conversation
                        }) else {
                            return;
                        };
                        if next.stop || next.token != token || Instant::now() >= deadline {
                            state = next;
                            break;
                        }
                        let run_turn = std::mem::take(&mut next.turn_completed);
                        let run_conv = std::mem::take(&mut next.check_conversation);
                        let inner_sync = next.sync_seq;
                        let source = next.source.clone();
                        let conv_source = next.conversation_source.clone();
                        drop(next);
                        if run_turn
                            && let (Some(tracker), Some(token), Some(source)) =
                                (tracker.as_mut(), token, source)
                        {
                            tracker.sample_completed_turn(
                                trail_client.as_ref(),
                                token,
                                &session,
                                &source,
                            );
                        }
                        let refreshed = token.zip(conv_source).and_then(|(token, conv)| {
                            let id = if run_turn {
                                metadata.observe(&conv)?
                            } else if run_conv {
                                conv.codex_conversation_id()?
                            } else {
                                return None;
                            };
                            Some((token, conv.pid, id))
                        });
                        let Ok(mut current) = lock.lock() else { return };
                        if current.token == token
                            && current.sync_seq == inner_sync
                            && refreshed.is_some()
                        {
                            current.conversation = refreshed;
                        }
                        relocked = current;
                    }
                }
            });
        }
        let worker = Arc::clone(&shared);
        let thread = std::thread::spawn(move || {
            let (lock, wake) = &*worker;
            let Ok(mut state) = lock.lock() else { return };
            loop {
                let Ok((next, timeout)) = wake.wait_timeout_while(state, every, |s| !s.stop) else {
                    return;
                };
                state = next;
                if state.stop {
                    return;
                }
                if timeout.timed_out()
                    && let Some(token) = state.token
                {
                    drop(state);
                    let _ = transport.renew_lease(token, ttl_secs);
                    let Ok(relocked) = lock.lock() else { return };
                    state = relocked;
                }
            }
        });
        Self {
            shared,
            thread: Some(thread),
        }
    }

    fn take_conversation_change(&self, active: LeaseToken, pid: u32) -> Option<String> {
        self.shared
            .0
            .lock()
            .ok()?
            .take_conversation_change(active, pid)
    }

    fn sync_conversation(&self, active: LeaseToken, pid: u32, id: &str) {
        if let Ok(mut state) = self.shared.0.lock() {
            state.sync_conversation(active, pid, id);
        }
    }

    /// Coalesce idle notifications, leaving all provider I/O on the sampler.
    fn turn_completed(&self) {
        if let Ok(mut state) = self.shared.0.lock()
            && !state.stop
            && !state.turn_completed
            && state.token.is_some()
            && (state.source.is_some() || state.conversation_source.is_some())
        {
            state.turn_completed = true;
            self.shared.1.notify_all();
        }
    }

    /// Coalesce conversation-change checks off the PTY loop.
    fn check_conversation(&self) {
        if let Ok(mut state) = self.shared.0.lock()
            && !state.stop
            && !state.check_conversation
            && state.token.is_some()
            && state.conversation_source.is_some()
        {
            state.check_conversation = true;
            self.shared.1.notify_all();
        }
    }

    /// Renew `token` from now on (the lease changes on every account switch).
    fn follow(
        &self,
        token: Option<LeaseToken>,
        source: Option<crate::trail::NativeSource>,
        conversation_source: Option<crate::trail::NativeSource>,
    ) {
        if let Ok(mut state) = self.shared.0.lock() {
            state.token = token;
            state.source = source;
            state.conversation_source = conversation_source;
            state.conversation = None;
            state.delivered = None;
            state.sync_seq = state.sync_seq.wrapping_add(1);
            state.turn_completed = false;
            state.check_conversation = false;
            self.shared.1.notify_all();
        }
    }
}

impl Drop for LeaseHeartbeat {
    fn drop(&mut self) {
        if let Ok(mut state) = self.shared.0.lock() {
            state.stop = true;
        }
        self.shared.1.notify_all();
        // Not joined: a renewal in flight to a daemon that has stopped answering would
        // hold up the session's exit for as long as that request takes to give up. The
        // thread ends on its own once it sees `stop`.
        drop(self.thread.take());
    }
}

fn unix_ms(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn to_vt_provider(provider: ProviderKind) -> vapor_vt::ProviderKind {
    match provider {
        ProviderKind::Claude => vapor_vt::ProviderKind::ClaudeCode,
        ProviderKind::Codex => vapor_vt::ProviderKind::Codex,
        ProviderKind::Antigravity => vapor_vt::ProviderKind::Antigravity,
    }
}

fn map_osc_status(status: OscStatus) -> ProgramStatus {
    match status {
        OscStatus::Idle => ProgramStatus::Idle,
        OscStatus::Working => ProgramStatus::Working,
        OscStatus::Blocked => ProgramStatus::Blocked,
        OscStatus::Done => ProgramStatus::Done,
        OscStatus::Error => ProgramStatus::Error,
    }
}

fn is_codex_warning(cls: ScreenClassification) -> bool {
    matches!(
        cls,
        ScreenClassification::Codex(CodexState::RateLimitWarning)
    )
}

/// Count time with a complete picker. Pause through short split redraws,
/// preserving the original input boundary. A different menu or a longer
/// disappearance must earn the full settle time again.
// spec[impl session.rotation.at-limit]
struct WarningSelection {
    generation: u64,
    since: Instant,
    interrupted: Option<Instant>,
}

impl WarningSelection {
    const REDRAW: Duration = Duration::from_millis(320);

    fn observe(
        held: &mut Option<Self>,
        view: &ScreenView,
        first: u64,
        now: Instant,
    ) -> Option<(u64, Duration)> {
        if held
            .as_ref()
            .and_then(|s| s.interrupted)
            .is_some_and(|at| now.saturating_duration_since(at) > Self::REDRAW)
        {
            *held = None;
        }
        if !is_codex_warning(view.classification) {
            if view.classification == ScreenClassification::Codex(CodexState::Unknown)
                && !view.person_question()
                && !view.model_change
                && view.folder_question.is_none()
                && view.approval.is_none()
            {
                if let Some(s) = held {
                    s.interrupted.get_or_insert(now);
                }
            } else {
                *held = None;
            }
            return None;
        }
        let s = held.get_or_insert(Self {
            generation: first,
            since: now,
            interrupted: None,
        });
        if let Some(at) = s.interrupted.take() {
            s.since += now.saturating_duration_since(at);
        }
        Some((s.generation, now.saturating_duration_since(s.since)))
    }
}

/// A partial notice already gives the person a chance to type. Keep that
/// first input boundary until a different refusal arrives. Neither a clear
/// nor a rewrap makes an interrupted switch eligible again.
#[derive(Default)]
struct AntigravityLimit {
    drawing: Option<(u64, u64)>,
    id: Option<String>,
    generation: Option<u64>,
    seen_ms: u64,
    writer_seen: bool,
}

impl AntigravityLimit {
    fn observe(&mut self, screen: &VtScreen, cls: ScreenClassification, input: u64) -> bool {
        let boundary = || (input, unix_ms(SystemTime::now()));
        if cls != ScreenClassification::Antigravity(AntigravityState::UsageLimitRefusal) {
            if vapor_vt::antigravity_limit_started(screen, self.id.as_deref()) {
                self.drawing.get_or_insert_with(boundary);
            } else if at_work(cls)
                || cls == ScreenClassification::Antigravity(AntigravityState::EmptyInputBox)
            {
                self.drawing = None;
            }
            return false;
        }
        let Some(id) = vapor_vt::antigravity_limit_id(screen) else {
            return false;
        };
        let drawing = self.drawing.take();
        if self.id.as_ref() == Some(&id) {
            return false;
        }
        let (first, seen_ms) = drawing.unwrap_or_else(boundary);
        self.id = Some(id);
        self.generation = Some(first);
        self.seen_ms = seen_ms;
        self.writer_seen = false;
        true
    }
}

fn is_limit_state(cls: ScreenClassification) -> Option<&'static str> {
    match cls {
        ScreenClassification::ClaudeCode(ClaudeCodeState::LimitDialog) => {
            Some("Claude usage limit reached")
        }
        ScreenClassification::ClaudeCode(ClaudeCodeState::ClientResetWait) => {
            Some("Claude waiting for usage reset")
        }
        ScreenClassification::Codex(CodexState::UsageLimitRefusal) => {
            Some("Codex usage limit reached")
        }
        ScreenClassification::Codex(CodexState::RateLimitWarning) => {
            Some("Codex is approaching its rate limit")
        }
        ScreenClassification::Antigravity(AntigravityState::UsageLimitRefusal) => {
            Some("Antigravity usage limit reached")
        }
        _ => None,
    }
}

/// The pre-menu input fences have different units. Terminal reports
/// invalidate an automatic keystroke but cannot change a menu choice.
#[derive(Clone, Copy)]
struct LimitInput {
    keys: u64,
    selection: u64,
    editor_returned: bool,
}

/// Remember when the refusal or picker first appeared across writer
/// retries and redraws. Later input and work belong to the original.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CodexLimit {
    generation: u64,
    seen_ms: u64,
    writer_seen: bool,
}

/// What a session remembers about the limit on its screen until a new turn begins. A
/// redraw of the same limit (the client's own repaint, a resize) is not a new limit, and a
/// redraw can pass through screens that read as no state or even as a prompt.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct LimitLatch {
    /// A person who takes over a limit screen keeps the original editor.
    codex_limit: Option<CodexLimit>,
    /// Staging again for the same refusal must not report or claim twice.
    reported: bool,
    /// A walk of the pool found no harness to take over. Another walk would retry every
    /// harness and hold the terminal again.
    walked: bool,
    /// An advisory can be dismissed without starting another turn.
    warning_only: bool,
    /// An earned reset was redeemed for this limit. Another claim could spend another.
    redeemed: bool,
    /// The Enters sent to the client when the latch was set.
    enters_at: u64,
}

/// A session that found no harness to take over at its limit, waiting to walk the pool
/// again.
struct Park {
    generation: u64,
    watch: availability::Watch,
    /// When the pool is walked again even without a new snapshot.
    rewalk_at: Instant,
    /// Claude's limit menu was answered with its choice to wait here, or left alone.
    answered: bool,
    /// Keys sent toward that choice, and when the last one went.
    keys: u32,
    last_key: Option<Instant>,
}

/// The most keys sent to bring the pointer to the choice to wait here: the menu has at
/// most five choices.
const PARK_KEYS: u32 = 6;

impl Park {
    fn new(rewalk_at: Instant, generation: u64, watch: availability::Watch) -> Self {
        Self {
            generation,
            watch,
            rewalk_at,
            answered: false,
            keys: 0,
            last_key: None,
        }
    }
}

/// When a harness's usage limit lifts, by its meters: the latest reset among its full
/// windows, all-model or per model. `None` when no meter is full or none names a reset.
fn limit_lifts_at(account: &AccountRecord, now: u64) -> Option<u64> {
    let usage = account.usage.as_ref()?;
    usage
        .five_hour
        .iter()
        .chain(&usage.weekly)
        .chain(
            usage
                .groups
                .iter()
                .flat_map(|group| group.five_hour.iter().chain(&group.weekly)),
        )
        .filter(|window| window.used >= vapor_proto::BasisPoints::FULL)
        .filter_map(|window| window.resets_at_secs)
        .filter(|at| *at > now)
        .max()
}

/// How long to wait before walking the pool again, given the time until the earliest known
/// reset, if any.
fn rewalk_delay(until_reset: Option<Duration>, pace: Pace) -> Duration {
    until_reset.unwrap_or(pace.rewalk_unknown).clamp(
        pace.rewalk_floor,
        pace.rewalk_ceiling.max(pace.rewalk_floor),
    )
}

/// A wait in words, rounded: `2 minutes`, `5 hours`, `3 days`.
fn wait_words(wait: Duration) -> String {
    let secs = wait.as_secs();
    let (n, unit) = match secs {
        0..90 => (1, "minute"),
        90..5_400 => (secs.div_ceil(60), "minute"),
        5_400..172_800 => ((secs + 1_800) / 3_600, "hour"),
        _ => ((secs + 43_200) / 86_400, "day"),
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// The environment variable that names the session to the client Vapor starts in it.
pub(crate) const SESSION_ID_ENV: &str = "VAPOR_SESSION_ID";

/// What the session tells the person when the daemon redeemed no earned reset because one
/// was redeemed for this limit window already: why, and how to redeem another by hand.
fn reset_not_redeemed_notice(resp: &ClaimResetResponse, account: &AccountRecord) -> Option<String> {
    (resp.status == ClaimResetStatus::NotClaimed
        && resp.reason_code == Some(vapor_proto::ClaimResetReason::SpentOnThisWindow))
    .then(|| {
        format!(
            "\r\n[vapor] No earned reset was redeemed on {}: one was redeemed for this limit \
             window already. To redeem another, run `vapor harness claim-reset {}` in your own \
             terminal, outside this session.\r\n",
            account.label, account.id.0
        )
    })
}

/// What a read of the screen does to the hold that tells the person a walk found no
/// harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LimitHold {
    /// No walk is remembered: a Limit hold ends.
    Release,
    /// The limit a walk was made for is on screen: the hold stands, or is set again.
    Keep(&'static str),
    /// Nothing to change.
    Leave,
}

impl LimitLatch {
    fn set_walked(&mut self, enters: u64, warning_only: bool) {
        self.walked = true;
        self.warning_only = warning_only;
        self.enters_at = enters;
    }

    fn set_redeemed(&mut self, enters: u64) {
        self.redeemed = true;
        self.enters_at = enters;
    }

    /// Takes in one read of the screen and the count of Enters sent to the client so far.
    /// A refusal lasts until a new turn. An advisory also ends at an empty
    /// composer or a hard refusal. A partial redraw ends neither.
    fn read(&mut self, cls: ScreenClassification, enters: u64) -> LimitHold {
        if self.warning_only
            && matches!(
                cls,
                ScreenClassification::Codex(
                    CodexState::EmptyInputBox | CodexState::UsageLimitRefusal
                )
            )
        {
            *self = Self::default();
            return LimitHold::Release;
        }
        if at_work(cls) || enters != self.enters_at {
            *self = Self::default();
        }
        match is_limit_state(cls) {
            Some(reason) if self.walked => LimitHold::Keep(reason),
            _ if self.walked => LimitHold::Leave,
            Some(_) => LimitHold::Leave,
            None => LimitHold::Release,
        }
    }
}

/// Whether the screen shows a turn at work. No part of a limit screen reads as one.
fn at_work(cls: ScreenClassification) -> bool {
    matches!(
        cls,
        ScreenClassification::ClaudeCode(ClaudeCodeState::Working)
            | ScreenClassification::Codex(CodexState::Working)
            | ScreenClassification::Antigravity(AntigravityState::Working)
    )
}

/// Why a harness that a rotation tried did not take over the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwitchMiss {
    /// Its client showed a usage limit too.
    Limited,
    /// Its client did not start, or did not reach an empty prompt in time.
    DidNotStart,
    /// Codex asked the person to change models.
    ModelChange,
}

// spec[impl session.rotation.none-left]
fn rotation_wait_notice(wait: Duration, misses: &[(String, SwitchMiss)]) -> String {
    let why = if misses
        .iter()
        .any(|(_, miss)| *miss == SwitchMiss::ModelChange)
    {
        "Another login needs a model change in Codex. Retrying in"
    } else {
        "No harness has capacity. Vapor will try again when space opens or in"
    };
    format!("\r\n[vapor] {why} {}.\r\n", wait_words(wait))
}

// spec[impl session.rotation.none-left]
/// What a session that stays at its limit tells the person: the limit, what became of each
/// harness the rotation tried, and, for a limit on one model, that another model still
/// works on this harness.
fn rotation_failed_headline(
    reason: &str,
    model: Option<&LimitedModel>,
    misses: &[(String, SwitchMiss)],
) -> String {
    let mut text = match model {
        Some(LimitedModel::Named(name)) => format!("Claude {name} limit reached."),
        Some(LimitedModel::Unnamed) => "Claude model limit reached.".to_string(),
        None => format!("{reason}."),
    };
    let named = |miss: SwitchMiss| -> Vec<&str> {
        misses
            .iter()
            .filter(|(_, m)| *m == miss)
            .map(|(label, _)| label.as_str())
            .collect()
    };
    let limited = named(SwitchMiss::Limited);
    let stuck = named(SwitchMiss::DidNotStart);
    let mut outcomes = Vec::new();
    match limited.as_slice() {
        [] => {}
        [one] => outcomes.push(format!("{one} is at its limit too")),
        many => outcomes.push(format!("{} are at their limits too", series(many))),
    }
    match stuck.as_slice() {
        [] => {}
        [one] => outcomes.push(format!("{one} did not reach its prompt")),
        many => outcomes.push(format!("{} did not reach their prompts", series(many))),
    }
    let changed = named(SwitchMiss::ModelChange);
    if !changed.is_empty() {
        outcomes.push(format!(
            "Codex requires a model change on {}",
            series(&changed)
        ));
    }
    if outcomes.is_empty() {
        text.push_str(" No other harness is available.");
    } else {
        text.push_str(" No other harness took over: ");
        text.push_str(&outcomes.join(", and "));
        text.push('.');
    }
    if model.is_some() {
        text.push_str(" To keep working, press Esc and switch models with /model.");
    }
    text
}

/// `a`, `a and b`, or `a, b, and c`.
fn series(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_string(),
        [first, second] => format!("{first} and {second}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

fn is_admitted_state(cls: ScreenClassification) -> bool {
    matches!(
        cls,
        ScreenClassification::ClaudeCode(ClaudeCodeState::EmptyInputBox)
            | ScreenClassification::Codex(CodexState::EmptyInputBox)
            | ScreenClassification::Antigravity(AntigravityState::EmptyInputBox)
    )
}

fn osc_status_for_screen(cls: ScreenClassification) -> Option<ProgramStatus> {
    match cls {
        ScreenClassification::ClaudeCode(ClaudeCodeState::Working)
        | ScreenClassification::Codex(CodexState::Working)
        | ScreenClassification::Antigravity(AntigravityState::Working) => {
            Some(ProgramStatus::Working)
        }
        ScreenClassification::ClaudeCode(ClaudeCodeState::EmptyInputBox)
        | ScreenClassification::Codex(CodexState::EmptyInputBox)
        | ScreenClassification::Antigravity(AntigravityState::EmptyInputBox) => {
            Some(ProgramStatus::Idle)
        }
        ScreenClassification::ClaudeCode(
            ClaudeCodeState::LimitDialog
            | ClaudeCodeState::ClientResetWait
            | ClaudeCodeState::FolderTrustDialog,
        )
        | ScreenClassification::Codex(
            CodexState::UsageLimitRefusal | CodexState::RateLimitWarning,
        )
        | ScreenClassification::Antigravity(
            AntigravityState::WorkspaceTrustDialog
            | AntigravityState::CommandApprovalPrompt
            | AntigravityState::UsageLimitRefusal,
        ) => Some(ProgramStatus::Blocked),
        ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown)
        | ScreenClassification::Codex(CodexState::Unknown)
        | ScreenClassification::Antigravity(AntigravityState::Unknown) => None,
    }
}

/// The terminal also uses Blocked for limits and handoffs. Only withdraw
/// permission notices when a menu leaves the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TerminalNotice {
    Status(ProgramStatus),
    Question(&'static str),
    Approval,
}

fn emit_osc<W: Write>(
    out: &mut W,
    status: ProgramStatus,
    message: &str,
    last: &mut Option<TerminalNotice>,
) -> Result<(), String> {
    if *last == Some(TerminalNotice::Status(status)) {
        return Ok(());
    }
    emit_osc_force(out, status, message, last)
}

fn emit_osc_force<W: Write>(
    out: &mut W,
    status: ProgramStatus,
    message: &str,
    last: &mut Option<TerminalNotice>,
) -> Result<(), String> {
    let seq = encode_osc_7501(status, message);
    out.write_all(seq.as_bytes())
        .and_then(|()| out.flush())
        .map_err(|e| format!("failed to write OSC 7501 sequence: {e}"))?;
    *last = Some(TerminalNotice::Status(status));
    Ok(())
}

fn default_handoff_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    home.join(".local")
        .join("state")
        .join("vapor")
        .join("handoffs")
}

/// The email address a Claude harness's profile is signed in to, when it can be read.
fn claude_login(account: &AccountRecord) -> Option<String> {
    let dir = claude_profile_dir(account);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    claude::signed_in_email(dir.as_deref(), home.as_deref())
}

/// The folder a Claude harness's profile is named by: its own, or `CLAUDE_CONFIG_DIR`.
/// `None` for the client's default profile.
fn claude_profile_dir(account: &AccountRecord) -> Option<PathBuf> {
    account
        .config_dir
        .as_deref()
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|d| !d.is_empty())
                .map(PathBuf::from)
        })
}

fn claude_launch_skips_auth_check(extra_args: &[String]) -> bool {
    let options = match extra_args.iter().position(|a| a == "--") {
        Some(end) => &extra_args[..end],
        None => extra_args,
    };
    let mut i = 0;
    while i < options.len() {
        let arg = options[i].as_str();
        if matches!(arg, "-h" | "--help" | "-v" | "--version") {
            return true;
        }
        if matches!(
            arg,
            "-p" | "--print"
                | "--model"
                | "--fallback-model"
                | "--resume"
                | "-r"
                | "--session-id"
                | "--permission-mode"
                | "--output-format"
                | "--input-format"
                | "--max-turns"
                | "--max-budget-usd"
                | "--system-prompt"
                | "--append-system-prompt"
                | "--settings"
                | "--setting-sources"
                | "--mcp-config"
                | "--add-dir"
                | "--allowedTools"
                | "--allowed-tools"
                | "--disallowedTools"
                | "--disallowed-tools"
                | "--tools"
                | "--agent"
                | "--agents"
                | "--effort"
        ) {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        return matches!(arg, "auth" | "setup-token" | "doctor" | "update");
    }
    false
}

/// How long `claude auth status` may take to name the signed-in login.
const LOGIN_STATUS_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the login the client reported for a harness is used before it is asked again.
const LOGIN_STATUS_KEPT: Duration = Duration::from_secs(300);

/// One harness, as the client is asked about it: the pool's id, the profile, and the
/// client program.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct LoginKey {
    account: AccountId,
    profile: PathBuf,
    program: String,
}

type LoginCache = Mutex<std::collections::HashMap<LoginKey, (Instant, StatusLogin)>>;

/// The login the client reported for each harness lately. Only an answer that names a
/// login is kept: a sign-out or a lookup that failed is asked again.
fn login_cache() -> &'static LoginCache {
    static CACHE: std::sync::OnceLock<LoginCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Finds the login Claude Code's copy question may be answered for, from two sources: the
/// profile's `.claude.json` (`file`) and `claude auth status --json` (`client`). The
/// client is asked on its own thread, at most once per harness every
/// [`LOGIN_STATUS_KEPT`], and given up on after its timeout.
struct LoginLookup {
    deadline: Option<Instant>,
    rx: Option<mpsc::Receiver<StatusLogin>>,
    file: Option<String>,
    client: Option<(LoginKey, Duration)>,
}

impl LoginLookup {
    fn started(&self) -> bool {
        self.deadline.is_some()
    }

    fn start(&mut self, now: Instant) {
        let Some((key, timeout)) = self.client.clone() else {
            self.deadline = Some(now);
            return;
        };
        // A little past the command's own timeout, which kills it.
        self.deadline = Some(now + timeout + Duration::from_secs(1));
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let kept = login_cache()
            .lock()
            .ok()
            .and_then(|cache| cache.get(&key).cloned())
            .filter(|(at, _)| at.elapsed() < LOGIN_STATUS_KEPT)
            .map(|(_, login)| login);
        if let Some(login) = kept {
            let _ = tx.send(login);
            return;
        }
        std::thread::spawn(move || {
            let status = vapor_providers::claude_auth::status(&key.program, &key.profile, timeout);
            let login = vapor_providers::claude_auth::status_login(status.as_ref());
            // A sign-out is not kept: a person may sign in again any moment.
            if matches!(login, StatusLogin::SignedIn(_))
                && let Ok(mut cache) = login_cache().lock()
            {
                cache.insert(key, (Instant::now(), login.clone()));
            }
            let _ = tx.send(login);
        });
    }

    /// The login to answer for once the lookup has ended, `Some(None)` when there is none
    /// to trust; `None` while it runs.
    fn poll(&mut self, now: Instant) -> Option<Option<String>> {
        let deadline = self.deadline?;
        let client = match self.rx.as_ref().map(mpsc::Receiver::try_recv) {
            None => StatusLogin::Unknown,
            Some(Ok(login)) => login,
            Some(Err(mpsc::TryRecvError::Disconnected)) => StatusLogin::Unknown,
            Some(Err(mpsc::TryRecvError::Empty)) if now >= deadline => StatusLogin::Unknown,
            Some(Err(mpsc::TryRecvError::Empty)) => return None,
        };
        Some(agreed_login(self.file.take(), &client))
    }
}

/// The login both sources agree on. The client's answer stands in when the profile's
/// record names none, and the record stands alone when the client gave no usable answer.
/// When they disagree, or the client says no one is signed in, there is none to trust.
fn agreed_login(file: Option<String>, client: &StatusLogin) -> Option<String> {
    match (file, client) {
        (Some(file), StatusLogin::SignedIn(client)) => {
            file.eq_ignore_ascii_case(client).then_some(file)
        }
        (Some(_), StatusLogin::SignedOut) => None,
        (Some(file), StatusLogin::Unknown) => Some(file),
        (None, StatusLogin::SignedIn(client)) => Some(client.clone()),
        (None, _) => None,
    }
}

/// The directory a client keeps its conversations under for `account`.
pub(crate) fn provider_config_dir(
    account: &AccountRecord,
    provider: ProviderKind,
) -> Option<PathBuf> {
    if vapor_providers::onboarding::is_retired_managed_codex(account) {
        return None;
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let own = account
        .config_dir
        .as_deref()
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from);
    match provider {
        ProviderKind::Claude => own
            .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from))
            .or_else(|| home.map(|h| h.join(".claude"))),
        ProviderKind::Codex => own
            .or_else(|| std::env::var_os("CODEX_HOME").map(PathBuf::from))
            .or_else(|| home.map(|h| h.join(".codex"))),
        ProviderKind::Antigravity => None,
    }
}

fn discover_latest_transcript(
    account: &AccountRecord,
    provider: ProviderKind,
    cwd: &str,
) -> Option<String> {
    let dir = provider_config_dir(account, provider)?;
    match provider {
        ProviderKind::Claude => {
            claude::find_latest_transcript(&dir, cwd).map(|p| p.to_string_lossy().into_owned())
        }
        ProviderKind::Codex | ProviderKind::Antigravity => None,
    }
}

fn now_secs() -> u64 {
    unix_secs(SystemTime::now())
}

fn unix_secs(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn no_eligible_harness_error(
    provider: ProviderKind,
    accounts: &[vapor_proto::AccountRecord],
    now_secs: u64,
) -> String {
    let matching: Vec<_> = accounts.iter().filter(|a| a.provider == provider).collect();
    if matching.is_empty() {
        return format!(
            "No eligible harness for `{}`. Run `vapor harness ls` to check availability.",
            provider.as_str()
        );
    }
    let mut held = 0usize;
    let mut at_limit = 0usize;
    let mut signed_out = 0usize;
    for a in &matching {
        if vapor_core::ranking::operator_hold(&a.readiness) {
            held += 1;
            continue;
        }
        match &a.readiness {
            vapor_proto::AccountReadiness::Held { .. } => held += 1,
            vapor_proto::AccountReadiness::Limited { .. } => at_limit += 1,
            vapor_proto::AccountReadiness::SignedOut => signed_out += 1,
            vapor_proto::AccountReadiness::Ready => {
                if vapor_core::ranking::account_limit(a, now_secs) {
                    at_limit += 1;
                }
            }
        }
    }
    let mut parts = Vec::new();
    if held > 0 {
        parts.push(format!("{held} held"));
    }
    if at_limit > 0 {
        parts.push(format!("{at_limit} at limit"));
    }
    if signed_out > 0 {
        parts.push(format!("{signed_out} signed out"));
    }
    if parts.is_empty() {
        format!(
            "No eligible harness for `{}`. Run `vapor harness ls` to check availability.",
            provider.as_str()
        )
    } else {
        format!(
            "No eligible harness for `{}` ({}). Run `vapor harness ls` to check availability.",
            provider.as_str(),
            parts.join(", ")
        )
    }
}

/// Test hooks on a session's key writes, kept out of the platform's test module so
/// [`LivePty::send_keys`] reads them on every platform.
#[cfg(test)]
mod key_hooks {
    use std::path::PathBuf;

    thread_local! {
        /// When set, each key a session on this thread writes whole creates this file.
        pub(super) static KEYS_WRITTEN: std::cell::RefCell<Option<PathBuf>> =
            const { std::cell::RefCell::new(None) };
        /// When set, every key write of a session on this thread fails, after creating
        /// this file.
        pub(super) static KEYS_FAIL: std::cell::RefCell<Option<PathBuf>> =
            const { std::cell::RefCell::new(None) };
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    mod continuity;

    #[test]
    fn a_policy_change_during_account_lookup_retires_the_queued_judge() {
        // spec[verify approval-request.reread]
        for lookup_failed in [false, true] {
            for updates in [&[][..], &[false], &[false, true]] {
                let gate = SessionApproval::new(true);
                let mut lookups = 0;
                let mut starts = 0;
                let result = judge_with_accounts(
                    &gate,
                    gate.current(),
                    || true,
                    || {
                        lookups += 1;
                        for &enabled in updates {
                            gate.set_enabled(enabled);
                        }
                        if lookup_failed {
                            Err("lookup".into())
                        } else {
                            Ok(Vec::new())
                        }
                    },
                    |_, _| {
                        starts += 1;
                        Err(ReviewFailure::Unavailable("judge".into()))
                    },
                );
                assert_eq!(lookups, 1);
                assert_eq!(starts, usize::from(updates.is_empty()));
                let error = if lookup_failed { "lookup" } else { "judge" };
                assert_eq!(
                    result,
                    updates
                        .is_empty()
                        .then(|| Err(ReviewFailure::Unavailable(error.into())))
                );
            }
        }
    }

    // spec[verify approval-request.reread]
    #[test]
    fn retired_review_does_not_queue_a_late_result() {
        for change_policy in [false, true] {
            for failed_lookup in [false, true] {
                let gate = SessionApproval::new(true);
                let pending = std::cell::Cell::new(true);
                let mut ran = false;
                let result = judge_with_accounts(
                    &gate,
                    gate.current(),
                    || pending.get(),
                    || {
                        if failed_lookup {
                            Err("lookup".into())
                        } else {
                            Ok(Vec::new())
                        }
                    },
                    |_, current| {
                        ran = true;
                        assert!(current());
                        if change_policy {
                            gate.set_enabled(false);
                            gate.set_enabled(true);
                        } else {
                            pending.set(false);
                        }
                        assert!(!current());
                        Err(ReviewFailure::Unavailable("late".into()))
                    },
                );
                assert!(ran);
                assert!(result.is_none());
            }
        }
    }

    #[test]
    fn only_a_pending_request_can_start_a_judge_after_lookup() {
        // spec[verify approval-request.reread]
        let gate = SessionApproval::new(true);
        let pending = std::cell::Cell::new(true);
        let result = judge_with_accounts(
            &gate,
            gate.current(),
            || pending.get(),
            || {
                pending.set(false);
                Ok(Vec::new())
            },
            |_, _| panic!("the request left while lookup was running"),
        );
        assert!(result.is_none());
    }

    #[test]
    fn prewarm_follows_account_oversight_and_each_policy_activation_once() {
        use vapor_core::approval::OversightLevel::{Elevated, Fast};
        let mut activation = JudgeActivation::default();
        let control = SessionApproval::new(false);
        let first = AccountId("first".into());
        let second = AccountId("second".into());
        assert!(!activation.changed(control.current(), &first, Fast, false));
        control.set_enabled(true);
        assert!(activation.changed(control.current(), &first, Elevated, false));
        assert!(!activation.changed(control.current(), &first, Elevated, false));
        assert!(activation.changed(control.current(), &second, Elevated, false));
        assert!(activation.changed(control.current(), &second, Fast, false));
        // Native hook ownership disables wrapper-side standby once and stays quiet.
        assert!(activation.changed(control.current(), &second, Fast, true));
        assert!(!activation.changed(control.current(), &second, Fast, true));
        // Leaving a hook-owned client (e.g. rotating to Codex) re-arms standby.
        assert!(activation.changed(control.current(), &second, Fast, false));
        control.set_enabled(false);
        control.set_enabled(true);
        assert!(activation.changed(control.current(), &second, Fast, false));
        control.set_enabled(false);
        assert!(activation.changed(control.current(), &second, Fast, false));
        assert!(!activation.changed(control.current(), &second, Fast, false));
    }

    #[test]
    fn private_mailbox_passes_cannot_prewarm_an_approval_judge() {
        use crate::approvals::ApprovalMode;
        let mut config = RunnerConfig::new(ProviderKind::Claude, ".");
        for mode in [ApprovalMode::Auto, ApprovalMode::Review, ApprovalMode::Off] {
            config.approvals.mode = mode;
            config.private_mailbox = false;
            assert_eq!(config.permits_judge_prewarm(), mode != ApprovalMode::Off);
            config.private_mailbox = true;
            assert!(!config.permits_judge_prewarm());
        }
    }

    #[test]
    fn a_person_changing_the_selection_owns_the_next_key() {
        // The script owns the output stream. EOF from a stand-in process
        // must never race the synthetic menu's final write.
        let (mut pty, _reader, written, _) = idle_handoff_client();
        pty.provider = ProviderKind::Codex;
        let router = InputRouter::new(Arc::clone(&pty.writer));
        pty.draw(vapor_vt::samples::CODEX_FOLDER_QUESTION.as_bytes());
        let selected = router.selection();
        assert!(ScreenView::read(&pty).folder_question.is_some());
        router.forward(b"\x1b[B");
        let sent = pty.send_keys_if(b"\r", || selected.current()).unwrap();
        assert_eq!(written.text(), "\x1b[B");
        assert!(!sent);
        // The decision is made with the writer held. Its predicate only reads
        // an atomic counter, so it does not take the input or routing locks.
        assert!(
            !pty.send_keys_if(b"\r", || {
                assert!(matches!(
                    pty.writer.try_lock(),
                    Err(std::sync::TryLockError::WouldBlock)
                ));
                false
            })
            .unwrap()
        );
        let updated = router.selection();
        assert!(pty.send_keys_if(b"\r", || updated.current()).unwrap());
        assert_eq!(written.text(), "\x1b[B\r");
    }

    #[test]
    fn chapter_observation_belongs_to_the_current_lease_and_child() {
        let mut state = HeartbeatState {
            source: None,
            conversation_source: None,
            token: Some(LeaseToken(1)),
            conversation: Some((LeaseToken(1), 23, "verified".into())),
            delivered: None,
            sync_seq: 0,
            turn_completed: false,
            check_conversation: false,
            stop: false,
        };
        assert_eq!(
            state.conversation_for(LeaseToken(1), 23).as_deref(),
            Some("verified")
        );
        // `take_conversation_change` delivers a fresh id once and does not ping-pong after sync.
        assert_eq!(
            state.take_conversation_change(LeaseToken(1), 23).as_deref(),
            Some("verified")
        );
        assert_eq!(state.take_conversation_change(LeaseToken(1), 23), None);
        let before = state.sync_seq;
        state.sync_conversation(LeaseToken(1), 23, "next-conv");
        assert_ne!(state.sync_seq, before);
        assert_eq!(state.take_conversation_change(LeaseToken(1), 23), None);
        assert!(state.conversation_for(LeaseToken(1), 24).is_none());
        state.token = Some(LeaseToken(2));
        assert!(state.conversation_for(LeaseToken(1), 23).is_none());
        assert!(state.conversation_for(LeaseToken(2), 23).is_none());
    }

    #[test]
    fn inbox_reset_clears_recipient_claim_and_retires_pre_reset_stamped_messages() {
        let watch = Arc::new(InboxWatch::default());
        {
            let mut rec = watch.recipient.lock().unwrap();
            rec.observe(42, ProviderKind::Codex, "codex:a", true);
        }
        let seen = watch.snapshot();
        assert!(watch.accept_claim(&seen, "person/req-1"));

        let (tx, rx) = mpsc::channel();
        let settled = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&settled);
        let link = InboxLink {
            inbox_recipient: Some(Arc::clone(&watch)),
            messages: InboxReceiver::Stamped(rx),
            settle: Box::new(move |id, outcome| sink.lock().unwrap().push((id, outcome))),
            idle: Arc::new(AtomicBool::new(true)),
            readiness: None,
            supports_btw: None,
        };

        // Queue three pre-reset messages stamped at epoch 0: person input, selection, and landing.
        let epoch0 = watch.current_reset_epoch();
        tx.send((epoch0, InboxMessage::simple("person/req-1", "hi")))
            .unwrap();
        tx.send((epoch0, InboxMessage::simple("selection/req-2", "choose")))
            .unwrap();
        tx.send((epoch0, InboxMessage::simple("landing/l-1/merged", "merged")))
            .unwrap();

        // Request reset AND complete the daemon DELETE before `receive` runs.
        link.request_reset();
        let epoch1 = watch.pending_reset().unwrap();
        watch.complete_reset(epoch1);
        assert_eq!(watch.pending_reset(), None);
        // Recipient claim must be cleared and revision bumped so new person input is accepted.
        let after = watch.snapshot();
        assert_ne!(after.revision, seen.revision);
        assert!(watch.accept_claim(&after, "person/req-new"));

        // Drain pre-reset messages: person/selection settle as `refused` (Untyped), landing as `stale`.
        let mut inbox = Inbox::new(Pace::default());
        link.receive(&mut inbox);
        assert!(!inbox.holding());
        assert_eq!(
            *settled.lock().unwrap(),
            vec![
                ("person/req-1".to_owned(), crate::autopilot::INBOX_REFUSED),
                (
                    "selection/req-2".to_owned(),
                    crate::autopilot::INBOX_REFUSED
                ),
                (
                    "landing/l-1/merged".to_owned(),
                    crate::autopilot::INBOX_STALE
                ),
            ]
        );
    }

    #[test]
    fn the_login_to_answer_for_is_the_one_both_sources_agree_on() {
        let file = || Some("User@Example.com".to_string());
        let client = |email: &str| StatusLogin::SignedIn(email.into());
        assert_eq!(
            agreed_login(file(), &client("user@example.com")),
            file(),
            "the same login, in another case"
        );
        assert_eq!(agreed_login(file(), &client("other@example.com")), None);
        assert_eq!(agreed_login(file(), &StatusLogin::SignedOut), None);
        assert_eq!(agreed_login(file(), &StatusLogin::Unknown), file());
        assert_eq!(
            agreed_login(None, &client("user@example.com")),
            Some("user@example.com".into())
        );
        assert_eq!(agreed_login(None, &StatusLogin::SignedOut), None);
        assert_eq!(agreed_login(None, &StatusLogin::Unknown), None);
    }

    #[test]
    fn a_login_lookup_ends_with_the_client_or_its_deadline() {
        // No client to ask: the profile's record at once.
        let mut lookup = LoginLookup {
            file: Some("user@example.com".into()),
            client: None,
            rx: None,
            deadline: None,
        };
        let now = Instant::now();
        assert_eq!(lookup.poll(now), None, "not started");
        lookup.start(now);
        assert_eq!(lookup.poll(now), Some(Some("user@example.com".into())));

        // A client that never answers is given up on at the deadline, and the record
        // stands alone.
        let (_tx, rx) = mpsc::channel();
        let mut slow = LoginLookup {
            file: Some("user@example.com".into()),
            client: None,
            rx: Some(rx),
            deadline: Some(now + Duration::from_secs(1)),
        };
        assert_eq!(slow.poll(now), None);
        assert_eq!(
            slow.poll(now + Duration::from_secs(2)),
            Some(Some("user@example.com".into()))
        );

        // A kept answer for the harness is used without asking the client again.
        let key = LoginKey {
            account: AccountId("claude:kept".into()),
            profile: PathBuf::from("/nonexistent/vapor-login-kept"),
            program: "/nonexistent/claude".into(),
        };
        login_cache().lock().unwrap().insert(
            key.clone(),
            (
                Instant::now(),
                StatusLogin::SignedIn("other@example.com".into()),
            ),
        );
        let mut kept = LoginLookup {
            file: Some("user@example.com".into()),
            client: Some((key, Duration::from_secs(5))),
            rx: None,
            deadline: None,
        };
        kept.start(now);
        assert_eq!(kept.poll(now), Some(None), "the sources disagree");
    }
    use crate::client::LocalPoolStore;
    use std::fs;
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use vapor_proto::{AccountReadiness, UsageSnapshot};

    static SWAP_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn a_claim_refused_for_its_window_tells_the_person_why_and_how_to_claim() {
        let dir = unique_temp_dir("reset-refused");
        let account = codex_account("codex:a", "Codex A", &dir, true);
        let mut resp = ClaimResetResponse {
            account_id: account.id.clone(),
            provider: ProviderKind::Codex,
            status: ClaimResetStatus::NotClaimed,
            reason: Some("worded by the daemon".into()),
            reason_code: Some(vapor_proto::ClaimResetReason::SpentOnThisWindow),
            claim_url: None,
            source: "native:codex".into(),
        };
        let notice = reset_not_redeemed_notice(&resp, &account).unwrap();
        assert!(
            notice.contains("No earned reset was redeemed on Codex A"),
            "{notice}"
        );
        assert!(
            notice.contains("`vapor harness claim-reset codex:a`"),
            "{notice}"
        );
        // Any other answer is not this notice.
        // The code decides, not the wording; any other code is not this notice.
        resp.reason = Some(vapor_providers::codex_rpc::already_spent_on_this_window(
            "codex:a",
        ));
        resp.reason_code = Some(vapor_proto::ClaimResetReason::Other);
        assert_eq!(reset_not_redeemed_notice(&resp, &account), None);
        resp.reason_code = None;
        assert_eq!(reset_not_redeemed_notice(&resp, &account), None);
        resp.status = ClaimResetStatus::Restored;
        assert_eq!(reset_not_redeemed_notice(&resp, &account), None);
    }

    /// Every state a screen can read as, but a turn at work.
    const NOT_AT_WORK: [ScreenClassification; 14] = [
        ScreenClassification::ClaudeCode(ClaudeCodeState::LimitDialog),
        ScreenClassification::ClaudeCode(ClaudeCodeState::ClientResetWait),
        ScreenClassification::ClaudeCode(ClaudeCodeState::FolderTrustDialog),
        ScreenClassification::ClaudeCode(ClaudeCodeState::EmptyInputBox),
        ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown),
        ScreenClassification::Codex(CodexState::UsageLimitRefusal),
        ScreenClassification::Codex(CodexState::RateLimitWarning),
        ScreenClassification::Codex(CodexState::EmptyInputBox),
        ScreenClassification::Codex(CodexState::Unknown),
        ScreenClassification::Antigravity(AntigravityState::WorkspaceTrustDialog),
        ScreenClassification::Antigravity(AntigravityState::CommandApprovalPrompt),
        ScreenClassification::Antigravity(AntigravityState::UsageLimitRefusal),
        ScreenClassification::Antigravity(AntigravityState::EmptyInputBox),
        ScreenClassification::Antigravity(AntigravityState::Unknown),
    ];

    const AT_WORK: [ScreenClassification; 3] = [
        ScreenClassification::ClaudeCode(ClaudeCodeState::Working),
        ScreenClassification::Codex(CodexState::Working),
        ScreenClassification::Antigravity(AntigravityState::Working),
    ];

    const SET: LimitLatch = LimitLatch {
        codex_limit: Some(CodexLimit {
            generation: 1,
            seen_ms: 1,
            writer_seen: true,
        }),
        reported: true,
        walked: true,
        warning_only: false,
        redeemed: true,
        enters_at: 3,
    };

    #[test]
    fn a_limit_is_kept_until_a_turn_is_at_work_or_an_enter_is_sent() {
        // Any run of up to four reads that show no work, with no Enter sent, keeps it.
        let mut runs: Vec<Vec<ScreenClassification>> = vec![Vec::new()];
        for len in 0..4 {
            let longer: Vec<_> = runs
                .iter()
                .filter(|run| run.len() == len)
                .flat_map(|run| {
                    NOT_AT_WORK.iter().map(move |cls| {
                        let mut next = run.clone();
                        next.push(*cls);
                        next
                    })
                })
                .collect();
            runs.extend(longer);
        }
        for run in &runs {
            let mut latch = SET;
            for cls in run {
                latch.read(*cls, 3);
                assert_eq!(latch, SET, "{run:?}");
            }
            // A turn at work ends it.
            for work in AT_WORK {
                let mut after = latch;
                after.read(work, 3);
                assert_eq!(after, LimitLatch::default(), "{run:?} then {work:?}");
            }
            // So does an Enter, even when no screen at work is ever read: the next limit
            // is a new one, and is walked and claimed for.
            let mut after = latch;
            let limit = ScreenClassification::Codex(CodexState::UsageLimitRefusal);
            assert_eq!(after.read(limit, 4), LimitHold::Leave);
            assert_eq!(after, LimitLatch::default(), "{run:?} then an Enter");
        }
    }

    #[test]
    fn codex_writer_retries_survive_only_a_split_redraw_of_the_same_limit() {
        // spec[verify session.rotation.at-limit]
        let screen = ScreenClassification::Codex;
        let refusal = screen(CodexState::UsageLimitRefusal);
        let partial = screen(CodexState::Unknown);
        let quiet = Pace::default().output_quiet;
        let mut misses = 0;
        for _ in 0..3 {
            let retry = WriterRecheck::after_miss(misses, quiet, 1, refusal).unwrap();
            assert!(retry.applies(retry.next, 1, partial));
            assert!(retry.applies(retry.next, 1, refusal));
            assert!(!retry.applies(retry.next + WriterRecheck::LAST_DELAY, 1, partial));
            assert!(!retry.applies(retry.next, 2, refusal));
            for state in [
                CodexState::Working,
                CodexState::EmptyInputBox,
                CodexState::RateLimitWarning,
            ] {
                assert!(!retry.applies(retry.next, 1, screen(state)));
            }
            misses = retry.misses;
        }
        assert!(WriterRecheck::after_miss(misses, quiet, 1, refusal).is_none());
    }

    #[test]
    fn parked_picker_does_not_hide_a_later_refusal_or_an_escape() {
        for end in [CodexState::UsageLimitRefusal, CodexState::EmptyInputBox] {
            let mut latch = LimitLatch::default();
            latch.set_walked(0, true);
            for cls in [CodexState::Unknown, CodexState::RateLimitWarning] {
                latch.read(ScreenClassification::Codex(cls), 0);
                assert!(latch.walked);
            }
            assert_eq!(
                latch.read(ScreenClassification::Codex(end), 0),
                LimitHold::Release
            );
            assert_eq!(latch, LimitLatch::default());
        }
    }

    #[test]
    fn the_limit_hold_stands_while_a_walk_is_remembered_whatever_the_screen_reads() {
        let limit = ScreenClassification::ClaudeCode(ClaudeCodeState::LimitDialog);
        let mut latch = LimitLatch {
            walked: true,
            warning_only: false,
            redeemed: false,
            enters_at: 0,
            ..LimitLatch::default()
        };
        for cls in NOT_AT_WORK {
            let expected = match is_limit_state(cls) {
                Some(reason) => LimitHold::Keep(reason),
                None => LimitHold::Leave,
            };
            assert_eq!(latch.read(cls, 0), expected, "{cls:?}");
        }
        assert_eq!(
            latch.read(limit, 0),
            LimitHold::Keep("Claude usage limit reached")
        );
        // Once a turn begins, the hold ends at the first screen that is not a limit.
        latch.read(AT_WORK[0], 0);
        assert_eq!(
            latch.read(
                ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown),
                0
            ),
            LimitHold::Release
        );
        // A limit no walk was made for is left to the walk.
        assert_eq!(LimitLatch::default().read(limit, 0), LimitHold::Leave);
    }

    #[test]
    fn only_an_enter_that_submits_a_drafted_turn_away_from_a_limit_counts() {
        let submits = |chunks: &[&[u8]], at_limit: bool| {
            let mut keys = TurnKeys::default();
            chunks
                .iter()
                .map(|c| keys.read(c, at_limit).submits)
                .sum::<u64>()
        };
        assert_eq!(submits(&[b"go\r"], false), 1);
        assert_eq!(submits(&[b"g", b"o", b"\r"], false), 1);
        // An empty editor, arrows, and function keys draft nothing.
        assert_eq!(submits(&[b"\r"], false), 0);
        assert_eq!(submits(&[b"\x1b[A\x1b[B\x1bOP\x1b[15~\r"], false), 0);
        // Newlines inside a bracketed paste, even split across reads, are the draft.
        assert_eq!(submits(&[b"\x1b[200~one\rtwo\n\x1b[2", b"01~"], false), 0);
        assert_eq!(submits(&[b"\x1b[200~one\rtwo\n\x1b[201~", b"\r"], false), 1);
        // On a limit screen or picker, an Enter answers it.
        assert_eq!(submits(&[b"go\r"], true), 0);
        assert_eq!(submits(&[b"\x1b[B\r"], true), 0);
        // One Enter submits once; the next needs a new draft.
        assert_eq!(submits(&[b"go\r\r\r"], false), 1);
    }

    /// The latch after the person's `keys` on the screen `before`, then a redraw of
    /// `limit` in two reads split at every byte, as the read handler takes them.
    fn after_keys_and_a_redraw(
        provider: vapor_vt::ProviderKind,
        before: &str,
        keys: &[u8],
        limit: &str,
    ) -> Vec<LimitLatch> {
        let mut drawn = VtScreen::new(24, 80, SCREEN_SCROLLBACK);
        drawn.feed(before.as_bytes());
        let at_limit = is_limit_state(classify(provider, &drawn)).is_some();
        let enters = SET.enters_at + TurnKeys::default().read(keys, at_limit).submits;
        let bytes = limit.as_bytes();
        (0..=bytes.len())
            .map(|split| {
                let mut screen = drawn.clone();
                let mut latch = SET;
                for part in [&bytes[..split], &bytes[split..]] {
                    screen.feed(part);
                    latch.read(classify(provider, &screen), enters);
                }
                latch
            })
            .collect()
    }

    #[test]
    fn keys_that_submit_no_turn_leave_one_walk_and_one_claim_for_a_redrawn_limit() {
        use vapor_vt::samples::{ANTIGRAVITY_IDLE, CLAUDE_IDLE, CODEX_IDLE};
        let paste: &[u8] = b"\x1b[200~first line\rsecond line\n\x1b[201~";
        let no_turn: [&[u8]; 5] = [b"\r", paste, b"2\r", b"\x1b[B\r", b"\x1b[B\x1b[B\r"];
        for (provider, first, redraw) in limit_redraws() {
            let idle = match provider {
                vapor_vt::ProviderKind::Codex => CODEX_IDLE,
                vapor_vt::ProviderKind::ClaudeCode => CLAUDE_IDLE,
                vapor_vt::ProviderKind::Antigravity => ANTIGRAVITY_IDLE,
            };
            // On the limit screen or its picker, any keys; at the prompt, an Enter on an
            // empty editor, a paste with newlines, or arrows.
            let at_prompt = [no_turn[0], no_turn[1], no_turn[3]];
            let cases = no_turn
                .iter()
                .map(|k| (first, *k))
                .chain(at_prompt.map(|k| (idle, k)));
            for (before, keys) in cases {
                for latch in after_keys_and_a_redraw(provider, before, keys, &redraw) {
                    assert_eq!(latch, SET, "{provider:?} {keys:?} on {before:?}");
                }
            }
            // A drafted turn submitted away from the limit makes the next limit a new one.
            for latch in after_keys_and_a_redraw(provider, idle, b"go\r", &redraw) {
                assert_eq!(latch, LimitLatch::default(), "{provider:?}");
            }
        }
    }

    /// A limit screen, and redraws of it in the orders a client may paint it.
    fn limit_redraws() -> Vec<(vapor_vt::ProviderKind, &'static str, String)> {
        use vapor_vt::samples::{
            ANTIGRAVITY_USAGE_LIMIT, CLAUDE_LIMIT_MENU, CLAUDE_LIMIT_WAIT, CODEX_USAGE_LIMIT,
        };
        let claude = vapor_vt::ProviderKind::ClaudeCode;
        let codex = vapor_vt::ProviderKind::Codex;
        // The editor and its footer first, then the notice above them.
        let (notice, editor) = CODEX_USAGE_LIMIT
            .strip_prefix("\x1b[2J\x1b[H")
            .unwrap()
            .split_once("\r\n\r\n")
            .unwrap();
        let editor_first = format!("\x1b[2J\x1b[3;1H{editor}\x1b[1;1H{notice}");
        // Over the old frame without clearing it, top to bottom.
        let menu_over = CLAUDE_LIMIT_MENU.replacen("\x1b[2J", "", 1);
        let wait_over = CLAUDE_LIMIT_WAIT.replacen("\x1b[2J", "", 1);
        vec![
            (claude, CLAUDE_LIMIT_MENU, CLAUDE_LIMIT_MENU.to_string()),
            (claude, CLAUDE_LIMIT_MENU, menu_over),
            (claude, CLAUDE_LIMIT_WAIT, CLAUDE_LIMIT_WAIT.to_string()),
            (claude, CLAUDE_LIMIT_WAIT, wait_over),
            (codex, CODEX_USAGE_LIMIT, CODEX_USAGE_LIMIT.to_string()),
            (codex, CODEX_USAGE_LIMIT, editor_first),
            (
                vapor_vt::ProviderKind::Antigravity,
                ANTIGRAVITY_USAGE_LIMIT,
                ANTIGRAVITY_USAGE_LIMIT.to_string(),
            ),
        ]
    }

    // spec[verify session.rotation.at-limit]
    #[test]
    fn an_antigravity_quota_refusal_starts_rotation() {
        let mut screen = VtScreen::new(12, 54, SCREEN_SCROLLBACK);
        screen.feed(vapor_vt::samples::ANTIGRAVITY_USAGE_LIMIT.as_bytes());
        let state = classify(vapor_vt::ProviderKind::Antigravity, &screen);
        assert_eq!(
            is_limit_state(state),
            Some("Antigravity usage limit reached")
        );
        assert_eq!(osc_status_for_screen(state), Some(ProgramStatus::Blocked));
        assert!(!is_admitted_state(state));
    }

    #[test]
    fn a_limit_redraw_split_at_any_byte_starts_no_second_walk_or_claim() {
        // The read handler: the screen model, its classification, then the latch, once
        // per read. The redraw arrives as two reads split at every byte.
        let mut seen = std::collections::HashSet::new();
        for (provider, first, redraw) in limit_redraws() {
            let mut drawn = VtScreen::new(24, 80, SCREEN_SCROLLBACK);
            drawn.feed(first.as_bytes());
            assert!(is_limit_state(classify(provider, &drawn)).is_some());
            let bytes = redraw.as_bytes();
            for split in 0..=bytes.len() {
                let mut screen = drawn.clone();
                let mut latch = SET;
                for part in [&bytes[..split], &bytes[split..]] {
                    screen.feed(part);
                    let cls = classify(provider, &screen);
                    seen.insert(cls);
                    assert!(!at_work(cls), "{provider:?} split at {split}: {cls:?}");
                    latch.read(cls, 3);
                    assert_eq!(
                        latch, SET,
                        "{provider:?} {redraw:?} split at {split}: {cls:?}"
                    );
                }
                // The whole redraw is the limit again, which the latch keeps from a walk
                // or a claim.
                assert!(
                    is_limit_state(classify(provider, &screen)).is_some(),
                    "{redraw:?}"
                );
            }
        }
        // Half-drawn limit screens that read as a prompt are among them.
        assert!(seen.contains(&ScreenClassification::ClaudeCode(
            ClaudeCodeState::EmptyInputBox
        )));
        assert!(seen.contains(&ScreenClassification::Codex(CodexState::EmptyInputBox)));
    }

    thread_local! {
        /// Runs once when the session loop, having seen the client exit, starts waiting
        /// for the rest of its output.
        pub(super) static WAITING_FOR_REST: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::RefCell::new(None) };
        /// Taken by the next client started on this thread: its reader holds each read
        /// until the gate lets it through.
        pub(super) static READER_GATE: std::cell::RefCell<Option<mpsc::Receiver<()>>> =
            const { std::cell::RefCell::new(None) };
        /// Replaces [`EXIT_OUTPUT_WAIT`] for sessions run on this thread.
        pub(super) static EXIT_WAIT: std::cell::Cell<Option<Duration>> =
            const { std::cell::Cell::new(None) };
    }

    #[test]
    fn output_the_reader_delivers_after_the_exit_is_seen_reaches_the_screen() {
        // The reader holds the client's last output until the loop has seen the exit:
        // the order a loaded machine produces.
        let (tx, rx) = mpsc::channel();
        let (seen_tx, seen_rx) = mpsc::channel::<()>();
        WAITING_FOR_REST.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || seen_tx.send(()).unwrap()));
        });
        let reader = std::thread::spawn(move || {
            seen_rx.recv().unwrap();
            tx.send(PtyEvent::Output(b"last line\r\n".to_vec()))
                .unwrap();
            tx.send(PtyEvent::Eof).unwrap();
        });
        let (chunks, ended) = output_after_exit(&rx, Duration::from_secs(10));
        reader.join().unwrap();
        assert_eq!(chunks, [b"last line\r\n".to_vec()]);
        assert!(ended);
    }

    #[test]
    fn output_after_exit_stops_waiting_when_the_reader_never_ends() {
        let (tx, rx) = mpsc::channel();
        tx.send(PtyEvent::Output(b"before".to_vec())).unwrap();
        let (chunks, ended) = output_after_exit(&rx, Duration::from_millis(1));
        assert_eq!(chunks, [b"before".to_vec()]);
        assert!(!ended);
        drop(tx);
    }

    /// Runs a session whose client is `body`, with its reader holding every read until
    /// the session waits for the rest of the output after the exit (`release`), or until
    /// the session has ended. Returns the outcome, what reached the terminal, and the
    /// titles the session reported.
    fn run_with_held_reader(
        label: &str,
        body: &str,
        release: bool,
    ) -> (SessionOutcome, String, Vec<String>) {
        let dir = unique_temp_dir(label);
        let store = LocalPoolStore::in_memory();
        store
            .upsert_account(claude_account(
                "claude:a",
                &dir.join("a"),
                AccountReadiness::Ready,
            ))
            .unwrap();
        let script = dir.join("client.sh");
        write_script(&script, body);
        let program = script.to_string_lossy().into_owned();
        let (open, gate) = mpsc::channel::<()>();
        READER_GATE.with(|slot| *slot.borrow_mut() = Some(gate));
        // Dropping the last sender opens the gate for every read after it.
        let mut open = Some(open);
        if release {
            let opener = open.take();
            WAITING_FOR_REST.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || drop(opener)));
            });
        }
        let titles: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = Arc::clone(&titles);
        let out = BufWriter::default();
        let mut config = RunnerConfig::new(ProviderKind::Claude, dir.to_string_lossy().as_ref());
        config.pace = Pace::default().faster(10);
        let outcome = PtySessionRunner::new(config, store)
            .with_spawn_customizer(move |_, mut spec| {
                spec.program = program.clone();
                spec.argv.clear();
                spec.env.clear();
                spec
            })
            .with_event_callback(move |event| {
                if let PoolEvent::SessionTitle { title, .. } = event {
                    seen.lock().unwrap().push(title);
                }
            })
            .run_with_writer(out.clone(), None)
            .expect("session runs");
        // Lets a reader that was never released finish.
        drop(open);
        WAITING_FOR_REST.with(|hook| hook.borrow_mut().take());
        let _ = fs::remove_dir_all(&dir);
        let titles = titles.lock().unwrap().clone();
        (outcome, out.text(), titles)
    }

    #[test]
    fn a_clients_last_output_reaches_the_screen_when_its_exit_is_seen_first() {
        // The reader delivers nothing until the session has seen the exit and waits for
        // the rest: the order a loaded machine can produce.
        let (outcome, shown, titles) = run_with_held_reader(
            "exit-before-output",
            "#!/bin/sh\nprintf '\\033]0;Last topic\\007last line\\r\\n'\nexit 7\n",
            true,
        );
        assert_eq!(outcome.exit_code, 7);
        assert!(shown.contains("last line"), "{shown}");
        assert!(!shown.contains("may be missing"), "{shown}");
        assert_eq!(titles, ["Last topic"]);
    }

    /// The sh lines that wait for a file to exist.
    fn wait_for(file: &str) -> String {
        format!("while [ ! -f '{file}' ]; do sleep 0.01; done\n")
    }

    /// Clears the screen, as a client does when it takes an answer and moves on.
    const CLEAR: &str = "printf '\\033[H\\033[2J> '\n";

    /// A session in automatic approval mode whose client runs `body`, with `judge`
    /// deciding and `host` as the host terminal. In `body`, `$QUESTION` is a file holding a
    /// command approval, `$IDLE` one holding the client's empty prompt, `$JUDGED` a file
    /// created when the judge is called, `$WRITTEN` one created when Vapor has written a
    /// key whole, and `$DIR` a folder for the test's own files. Returns the approval states the session reported,
    /// in order, and how the run ended.
    fn run_approval_with<F>(
        health: health::Health,
        label: &str,
        body: &str,
        judge: F,
        host: impl Write,
    ) -> (Vec<ApprovalState>, Result<SessionOutcome, String>)
    where
        F: Fn(&str) -> JudgeResult + Send + Sync + 'static,
    {
        let dir = unique_temp_dir(label);
        let store = LocalPoolStore::in_memory();
        store
            .upsert_account(claude_account(
                "claude:a",
                &dir.join("a"),
                AccountReadiness::Ready,
            ))
            .unwrap();
        let question = frame_file(&dir, "question", vapor_vt::samples::CLAUDE_COMMAND_APPROVAL);
        let judged = dir.join("judged");
        let written = dir.join("written");
        super::key_hooks::KEYS_WRITTEN.with(|path| *path.borrow_mut() = Some(written.clone()));
        let idle = frame_file(&dir, "idle", vapor_vt::samples::CLAUDE_IDLE);
        let script = dir.join("client.sh");
        write_script(
            &script,
            &body
                .replace("$QUESTION", &question)
                .replace("$JUDGED", &judged.to_string_lossy())
                .replace("$WRITTEN", &written.to_string_lossy())
                .replace("$IDLE", &idle)
                .replace("$DIR", &dir.to_string_lossy()),
        );
        let program = script.to_string_lossy().into_owned();
        let states: Arc<Mutex<Vec<ApprovalState>>> = Arc::default();
        let seen = Arc::clone(&states);
        let mut config = RunnerConfig::new(ProviderKind::Claude, dir.to_string_lossy().as_ref());
        config.cols = 200;
        // Shorten the pauses before input. The client confirms or exits on
        // a pipe or PTY signal. Scheduling a subprocess to handle that signal
        // must not itself turn a withdrawal into a review timeout.
        let pace = Pace::default();
        config.pace = Pace {
            answer_grace: pace.answer_grace,
            ..pace.faster(10)
        };
        config.approvals.mode = crate::approvals::ApprovalMode::Auto;
        let mut runner = PtySessionRunner::new(config, store);
        runner.health = health;
        let result = runner
            .with_spawn_customizer(move |_, mut spec| {
                spec.program = program.clone();
                spec.argv.clear();
                spec.env.clear();
                spec
            })
            .with_judge(move |prompt| {
                fs::write(&judged, b"").unwrap();
                judge(prompt)
            })
            .with_event_callback(move |event| {
                if let PoolEvent::ApprovalUpdated(record) = event {
                    seen.lock().unwrap().push(record.state);
                }
            })
            .run_with_writer(host, None);
        super::key_hooks::KEYS_WRITTEN.with(|path| *path.borrow_mut() = None);
        let _ = fs::remove_dir_all(&dir);
        let states = states.lock().unwrap().clone();
        (states, result)
    }

    /// [`run_approval_with`] with a host terminal that takes everything, for a run that
    /// ends with the client.
    fn run_approval_session<F>(label: &str, body: &str, judge: F) -> Vec<ApprovalState>
    where
        F: Fn(&str) -> JudgeResult + Send + Sync + 'static,
    {
        let (states, result) = run_approval_with(
            health::Health::default(),
            label,
            body,
            judge,
            BufWriter::default(),
        );
        assert_eq!(result.expect("session runs").exit_code, 0);
        states
    }

    fn approves(_: &str) -> JudgeResult {
        Ok((
            vapor_core::approval::Verdict::Approve {
                rationale: "Writes a marker file.".into(),
            },
            vapor_proto::ApprovalJudge {
                provider: ProviderKind::Claude,
                model: "opus".into(),
                account_id: AccountId("claude:judge".into()),
            },
        ))
    }

    /// A host terminal whose writes fail once `fails` says so for the bytes written.
    struct FailingHost<F: FnMut(&[u8]) -> bool>(F);

    impl<F: FnMut(&[u8]) -> bool> Write for FailingHost<F> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if (self.0)(buf) {
                return Err(io::Error::other("the host terminal is gone"));
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_request_answered_just_before_the_client_exits_is_reported_approved() {
        // The client takes Vapor's Enter, shows its prompt, and exits at once.
        // spec[verify health.review.outcomes]
        let dir = tempfile::tempdir().unwrap();
        let store = vapor_store::local_health::Development::in_state(dir.path());
        store.configure(true).unwrap();
        let (states, result) = run_approval_with(
            health::Health::fixture(&store),
            "approved-at-exit",
            "#!/bin/sh\nstty -icanon -echo min 1 time 0\ncat '$QUESTION'\n\
             dd bs=1 count=1 >/dev/null 2>&1\ncat '$IDLE'\nexit 0\n",
            approves,
            BufWriter::default(),
        );
        assert_eq!(result.unwrap().exit_code, 0);
        assert_eq!(states, [ApprovalState::Reviewing, ApprovalState::Approved]);
        let observed = store
            .report(vapor_store::local_health::Scope::default())
            .unwrap()
            .current
            .approvals;
        assert_eq!(observed.approved, 1);
        assert_eq!(observed.answer_expired, 0);
        for (stage, count) in [
            ("queue", observed.queue_ms.count),
            ("lookup", observed.lookup_ms.count),
            ("judge", observed.judge_ms.count),
            ("delivery", observed.verdict_delivery_ms.count),
            ("write", observed.verdict_to_write_ms.count),
            ("request", observed.request_to_write_ms.count),
            ("acceptance", observed.acceptance_ms.count),
        ] {
            assert_eq!(count, 1, "{stage}");
        }
    }

    #[test]
    fn a_request_still_on_the_last_screen_is_withdrawn_though_its_enter_was_written() {
        // The client reads Vapor's Enter, then exits without showing it took it.
        let states = run_approval_session(
            "shown-at-exit",
            "#!/bin/sh\nstty -icanon -echo min 1 time 0\ncat '$QUESTION'\n\
             dd bs=1 count=1 >/dev/null 2>&1\nexit 0\n",
            approves,
        );
        assert_eq!(states, [ApprovalState::Reviewing, ApprovalState::Withdrawn]);
    }

    #[test]
    fn a_client_that_never_reads_its_input_is_not_reported_approved() {
        // The client never reads, so the Enter Vapor writes sits unread in the terminal.
        // It exits once Vapor has written it.
        let states = run_approval_session(
            "never-reads",
            &format!(
                "#!/bin/sh\nstty -icanon -echo\ncat '$QUESTION'\n{}exit 0\n",
                wait_for("$WRITTEN")
            ),
            approves,
        );
        assert_eq!(states, [ApprovalState::Reviewing, ApprovalState::Withdrawn]);
    }

    #[test]
    fn a_client_that_clears_its_screen_at_exit_is_not_reported_approved() {
        // The client never reads the Enter; it clears its screen as it exits.
        let states = run_approval_session(
            "clears-at-exit",
            &format!(
                "#!/bin/sh\nstty -icanon -echo\ncat '$QUESTION'\n{}\
                 printf '\\033[H\\033[2J'\nexit 0\n",
                wait_for("$WRITTEN")
            ),
            approves,
        );
        assert_eq!(states, [ApprovalState::Reviewing, ApprovalState::Withdrawn]);
    }

    #[test]
    fn a_client_whose_last_output_scrolls_the_request_away_is_not_reported_approved() {
        // The client never reads the Enter; it prints a long trace as it exits.
        let states = run_approval_session(
            "scrolls-at-exit",
            &format!(
                "#!/bin/sh\nstty -icanon -echo\ncat '$QUESTION'\n{}\
                 i=0; while [ $i -lt 80 ]; do printf 'trace line %s\\r\\n' $i; i=$((i+1)); done\n\
                 exit 0\n",
                wait_for("$WRITTEN")
            ),
            approves,
        );
        assert_eq!(states, [ApprovalState::Reviewing, ApprovalState::Withdrawn]);
    }

    #[test]
    fn an_enter_whose_write_failed_is_not_reported_approved() {
        // spec[verify health.review.outcomes]
        use vapor_store::local_health::{Development, ReviewCause, Scope};
        let dir = tempfile::tempdir().unwrap();
        let store = Development::in_state(dir.path());
        store.configure(true).unwrap();
        let failed = dir.path().join("failed");
        super::key_hooks::KEYS_FAIL.with(|path| *path.borrow_mut() = Some(failed.clone()));
        let (states, result) = run_approval_with(
            health::Health::fixture(&store),
            "key-write-failed-run",
            &format!(
                "#!/bin/sh\nstty -icanon -echo\ncat '$QUESTION'\n{}{CLEAR}exit 0\n",
                wait_for(&failed.to_string_lossy())
            ),
            approves,
            BufWriter::default(),
        );
        super::key_hooks::KEYS_FAIL.with(|path| *path.borrow_mut() = None);
        assert_eq!(result.unwrap().exit_code, 0);
        assert!(failed.is_file());
        let a = store.report(Scope::default()).unwrap().current.approvals;
        assert_eq!((a.auto, a.withdrawn, a.approved), (1, 1, 0));
        assert_eq!((a.request_to_write_ms.count, a.acceptance_ms.count), (0, 0));

        // The client can take longer than the grace period to see the marker.
        // Only an expired write can put a handoff before the withdrawal.
        if a.answer_expired == 0 {
            assert_eq!((a.reached_person, a.failed), (0, 0));
            assert_eq!(states, [ApprovalState::Reviewing, ApprovalState::Withdrawn]);
        } else {
            assert_eq!((a.answer_expired, a.reached_person, a.failed), (1, 1, 1));
            assert_eq!(a.causes.get(&ReviewCause::DeliveryFailed), Some(&1));
            assert!(
                Duration::from_millis(a.review_ms.p50.unwrap()) >= Pace::default().answer_grace
            );
            assert_eq!(
                states,
                [
                    ApprovalState::Reviewing,
                    ApprovalState::Escalated,
                    ApprovalState::Withdrawn,
                ]
            );
        }
    }

    #[test]
    fn a_request_still_with_the_judge_at_the_exit_is_withdrawn() {
        // The judge answers only after the session has ended; the client exits once the
        // judge has been called.
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let done_rx = Mutex::new(done_rx);
        let states = run_approval_session(
            "withdrawn-at-exit",
            &format!(
                "#!/bin/sh\nstty -icanon -echo\ncat '$QUESTION'\n{}exit 0\n",
                wait_for("$JUDGED")
            ),
            move |prompt| {
                let _ = done_rx.lock().unwrap().recv();
                approves(prompt)
            },
        );
        drop(done_tx);
        assert_eq!(states, [ApprovalState::Reviewing, ApprovalState::Withdrawn]);
    }

    #[test]
    fn a_request_open_when_the_session_ends_on_an_error_is_withdrawn() {
        // Once the judge is called the host terminal fails, so the session ends on the
        // error from forwarding the client's next output, with the request open.
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let done_rx = Mutex::new(done_rx);
        let gone = Arc::new(AtomicBool::new(false));
        let judge_gone = Arc::clone(&gone);
        // Created once the host terminal has failed: the client prints only after that.
        let dir = unique_temp_dir("error-return-gate");
        let failed = dir.join("host-failed");
        let failed_at = failed.clone();
        let (states, result) = run_approval_with(
            health::Health::default(),
            "error-return",
            &format!(
                "#!/bin/sh\nstty -icanon -echo\ncat '$QUESTION'\n{}printf more\nsleep 1\n",
                wait_for(&failed.to_string_lossy())
            ),
            move |prompt| {
                judge_gone.store(true, Ordering::SeqCst);
                fs::write(&failed_at, b"").unwrap();
                let _ = done_rx.lock().unwrap().recv();
                approves(prompt)
            },
            FailingHost(move |_: &[u8]| gone.load(Ordering::SeqCst)),
        );
        drop(done_tx);
        let _ = fs::remove_dir_all(&dir);
        assert!(result.is_err(), "{result:?}");
        assert_eq!(states, [ApprovalState::Reviewing, ApprovalState::Withdrawn]);
    }

    #[test]
    fn a_settled_request_reaches_the_daemon_though_its_status_line_cannot_be_written() {
        // The client takes Vapor's Enter and shows its prompt while it runs on; the
        // status line "Vapor approved" fails to reach the host terminal.
        let (states, result) = run_approval_with(
            health::Health::default(),
            "status-line-fails",
            "#!/bin/sh\nstty -icanon -echo min 1 time 0\ncat '$QUESTION'\n\
             dd bs=1 count=1 >/dev/null 2>&1\ncat '$IDLE'\nsleep 1\n",
            approves,
            // The status line's message is base64: this is "Vapor approved:".
            FailingHost(|buf: &[u8]| {
                String::from_utf8_lossy(buf).contains(":msg=VmFwb3IgYXBwcm92ZWQ6")
            }),
        );
        assert!(result.is_err(), "{result:?}");
        assert_eq!(states, [ApprovalState::Reviewing, ApprovalState::Approved]);
    }

    #[test]
    fn a_session_ends_at_the_bound_when_the_rest_of_the_output_never_arrives() {
        EXIT_WAIT.with(|wait| wait.set(Some(Duration::from_millis(2))));
        let (outcome, shown, _) = run_with_held_reader(
            "exit-output-bound",
            "#!/bin/sh\nprintf 'last line\\r\\n'\nexit 3\n",
            false,
        );
        EXIT_WAIT.with(|wait| wait.set(None));
        assert_eq!(outcome.exit_code, 3);
        assert!(!shown.contains("last line"), "{shown}");
        assert_eq!(
            shown.matches("[vapor] The client exited, but its last output did not arrive within 2 ms and may be missing.").count(),
            1,
            "{shown}"
        );
    }

    #[test]
    fn the_launch_question_is_answered_for_the_sessions_folder_and_little_else() {
        // The home folder sits one level down, so the test owns the folder above it too.
        let _root = unique_temp_dir("allowed-folders");
        let top = fs::canonicalize(&_root).unwrap();
        let home = top.join("home");
        let repo = home.join("src").join("app");
        let below = repo.join("crates").join("core");
        fs::create_dir_all(&below).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let cwd = text(&below);

        // Claude Code and Antigravity ask about the folder itself, never about a parent.
        for provider in [ProviderKind::Claude, ProviderKind::Antigravity] {
            assert_eq!(
                allowed_folders_in(provider, &cwd, Some(&home)),
                vec![cwd.clone()],
                "{provider:?}"
            );
        }
        // Codex saves its answer for the repository the folder belongs to.
        assert_eq!(
            allowed_folders_in(ProviderKind::Codex, &cwd, Some(&home)),
            vec![cwd.clone(), text(&repo)]
        );

        // A home folder kept in git is not a project: a session started somewhere inside
        // it never answers for all of it.
        fs::create_dir_all(home.join(".git")).unwrap();
        let downloads = home.join("Downloads").join("unpacked");
        fs::create_dir_all(&downloads).unwrap();
        assert_eq!(
            allowed_folders_in(ProviderKind::Codex, &text(&downloads), Some(&home)),
            vec![text(&downloads)]
        );
        // Nor is anything above the home folder, however it came to hold a `.git`.
        fs::remove_dir_all(home.join(".git")).unwrap();
        fs::create_dir_all(top.join(".git")).unwrap();
        assert_eq!(
            allowed_folders_in(ProviderKind::Codex, &text(&downloads), Some(&home)),
            vec![text(&downloads)]
        );
        // Started in the home folder itself, that is the session's own folder.
        assert_eq!(
            allowed_folders_in(ProviderKind::Codex, &text(&home), Some(&home)),
            vec![text(&home)]
        );
        let _ = fs::remove_dir_all(&top);
    }

    #[test]
    fn a_copy_watch_answers_once_with_the_copy_or_gives_up() {
        let dir = unique_temp_dir("copy-watch");
        let cwd = dir.to_string_lossy().into_owned();
        let (original, copy) = (
            "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab",
            "0f8e6c1a-bbbb-4bbb-8ccc-0123456789ab",
        );
        let every = Duration::from_secs(1);
        let start = Instant::now();
        let at = SystemTime::now();
        let watch = |profile: Option<PathBuf>| {
            CopyWatch::new(
                original.into(),
                profile,
                Some(Default::default()),
                at,
                start,
            )
        };

        // Nothing turns up: it looks every `every`, then gives up once, without an id.
        let mut empty = watch(Some(dir.join("profile")));
        assert_eq!(empty.poll(start, &cwd, every), None);
        assert_eq!(empty.poll(start + every / 2, &cwd, every), None);
        assert_eq!(
            empty.poll(start + COPY_WATCH_FOR - every, &cwd, every),
            None
        );
        assert_eq!(
            empty.poll(start + COPY_WATCH_FOR, &cwd, every),
            Some((original.into(), None))
        );
        assert_eq!(empty.poll(start + COPY_WATCH_FOR * 2, &cwd, every), None);

        // With nothing to look in, it gives up at once.
        let mut blind = watch(None);
        assert_eq!(
            blind.poll(start, &cwd, every),
            Some((original.into(), None))
        );
        assert_eq!(blind.poll(start + every, &cwd, every), None);

        // The copy turns up: it is named once.
        let profile = dir.join("profile");
        let projects = profile.join("projects").join(claude::slug_for_cwd(&cwd));
        std::fs::create_dir_all(&projects).unwrap();
        let mut found = watch(Some(profile));
        assert_eq!(found.poll(start, &cwd, every), None);
        std::fs::write(
            projects.join(format!("{copy}.jsonl")),
            format!("{{\"type\":\"session-owner\",\"via\":\"login\",\"sessionId\":\"{copy}\"}}\n"),
        )
        .unwrap();
        assert_eq!(
            found.poll(start + every / 2, &cwd, every),
            None,
            "not yet due"
        );
        assert_eq!(
            found.poll(start + every, &cwd, every),
            Some((original.into(), Some(copy.into())))
        );
        assert_eq!(found.poll(start + COPY_WATCH_FOR, &cwd, every), None);
    }

    #[test]
    // spec[verify notification.needs-you.detected]
    fn named_status_clear_preserves_an_unrelated_question() {
        let dir = tempfile::tempdir().unwrap();
        let question = "\x1b]7501;state=blocked:kind=question:id=checks/ask:msg=Q29uZmlybT8=\x07";
        let busy = "\x1b]7501;state=working:id=jobs\x07";
        let burst = format!("{question}{}", busy.repeat(24));
        let waiting = Status::needs_you(AttentionKind::Question, "Confirm?");
        let steps = [
            (burst.as_str(), waiting.clone()),
            ("\x1b]7501;state=clear:id=check\x07", waiting.clone()),
            ("\x1b]7501;state=clear:id=jobs\x07", waiting.clone()),
            (question, waiting.clone()),
            ("\x1b]7501;state=working\x07", waiting.clone()),
            ("\x1b]7501;state=clear:id=checks\x07", Status::working()),
            ("\x1b]7501;state=clear\x07", Status::idle()),
            (question, waiting.clone()),
            ("\x1b[!p\x1b]133;B\x07", waiting.clone()),
            ("\x1b]133;A;aid=fixture\x07", Status::idle()),
            (question, waiting),
            ("\x1bc", Status::idle()),
        ];
        let file = dir.path().join("reports");
        let wire = steps
            .iter()
            .map(|(frame, _)| *frame)
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&file, wire).unwrap();
        let account = codex_account("codex:fixture", "codex:fixture", dir.path(), false);
        let spec = SpawnSpec {
            program: "/bin/cat".into(),
            argv: vec![file.to_string_lossy().into_owned()],
            env: vec![],
            cwd: dir.path().to_string_lossy().into_owned(),
            initial_prompt_via_queue: false,
        };
        let mut pty = LivePty::spawn(
            &spec,
            account,
            ProviderKind::Codex,
            TermSize { rows: 24, cols: 80 },
            ClientIdentity {
                session: "scoped-status",
                ..Default::default()
            },
            None,
            false,
        )
        .unwrap();
        let mut wire = Vec::new();
        while let PtyEvent::Output(chunk) = pty.rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            wire.extend(chunk);
        }
        pty.kill_and_reap();
        assert!(!pty.absorb(b"\x1b]133;A\x07\x1bc", false));
        assert!(!pty.native_status);
        assert!(pty.reported.is_none());
        pty.absorb(vapor_vt::samples::CODEX_FOLDER_QUESTION.as_bytes(), false);
        assert!(ScreenView::read(&pty).folder_question.is_some());
        pty.absorb(b"\x1bc", false);
        let reset_view = ScreenView::read(&pty);
        assert!(reset_view.folder_question.is_none());
        assert!(pty.supervision_status(&reset_view).is_none());
        pty.absorb(vapor_vt::samples::CODEX_WORKING.as_bytes(), false);
        let repainted = ScreenView::read(&pty);
        assert_eq!(pty.supervision_status(&repainted), Some(Status::working()));
        let actual: Vec<_> = wire
            .split(|byte| *byte == b'\n')
            .map(|chunk| {
                pty.absorb(chunk, false);
                pty.supervision_status(&ScreenView::default()).unwrap()
            })
            .collect();
        assert_eq!(actual, steps.map(|(_, expected)| expected));
    }

    #[derive(Clone)]
    struct ScriptedReader {
        reads: Arc<AtomicU64>,
        tx: mpsc::Sender<PtyEvent>,
    }

    impl ScriptedReader {
        fn send(&self, event: PtyEvent) -> Result<(), mpsc::SendError<PtyEvent>> {
            if !matches!(event, PtyEvent::Wake) {
                self.reads.fetch_add(1, Ordering::Release);
            }
            self.tx.send(event)
        }
    }

    impl LivePty {
        fn draw(&mut self, bytes: &[u8]) {
            self.reads.fetch_add(1, Ordering::Release);
            self.absorb(bytes, false);
        }
    }

    #[derive(Debug)]
    struct FakeChild;

    impl portable_pty::ChildKiller for FakeChild {
        fn kill(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            Box::new(FakeChild)
        }
    }

    impl Child for FakeChild {
        fn try_wait(&mut self) -> io::Result<Option<portable_pty::ExitStatus>> {
            Ok(Some(portable_pty::ExitStatus::with_exit_code(0)))
        }

        fn wait(&mut self) -> io::Result<portable_pty::ExitStatus> {
            Ok(portable_pty::ExitStatus::with_exit_code(0))
        }

        fn process_id(&self) -> Option<u32> {
            None
        }
    }

    // spec[verify session.rotation.at-limit]
    #[test]
    fn claude_handoff_never_uses_a_neighbours_only_recent_log() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = "/tmp/example";
        let project = dir.path().join("projects").join(claude::slug_for_cwd(cwd));
        let sessions = dir.path().join("sessions");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&sessions).unwrap();
        let other = "11111111-2222-4333-8444-000000000001";
        let current = "11111111-2222-4333-8444-000000000002";
        let other_log = project.join(format!("{other}.jsonl"));
        let current_log = project.join(format!("{current}.jsonl"));
        std::fs::write(&other_log, "{}\n").unwrap();
        let (pty, _tx, _, _) = idle_handoff_client();
        let mut reader = FailureReader::new(&pty, cwd);
        reader.config_dir = Some(dir.path().to_path_buf());
        reader.native_id = None;
        reader.child_pid = Some(12345);
        assert_eq!(reader.resolve_path(Instant::now()), None);

        let path = sessions.join("12345.json");
        let receipt = |pid, id| {
            std::fs::write(
                &path,
                serde_json::json!({
                    "pid":pid, "cwd":cwd, "sessionId":id, "status":"idle"
                })
                .to_string(),
            )
            .unwrap();
        };
        receipt(12345, current);
        assert_eq!(reader.resolve_path(Instant::now()), None);
        std::fs::write(&current_log, "{}\n").unwrap();
        let current_log = current_log.canonicalize().unwrap();
        assert_eq!(
            reader.resolve_path(Instant::now()),
            Some(current_log.clone())
        );
        reader.set_native_id(Some(other));
        assert_eq!(reader.resolve_path(Instant::now()), Some(current_log));
        receipt(98765, other);
        assert_eq!(reader.resolve_path(Instant::now()), None);
        receipt(12345, other);
        reader.started_at = SystemTime::now() + Duration::from_secs(60);
        assert_eq!(reader.resolve_path(Instant::now()), None);
    }

    // spec[verify session.rotation.at-limit]
    #[test]
    fn an_antigravity_replacement_keeps_the_current_conversations_work() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let (mut pty, _tx, _, _) = idle_handoff_client();
        let source = pty.account.clone();
        let profile = dir.path().join(".gemini/antigravity-cli");
        pty.account.config_dir = Some(profile.to_string_lossy().into_owned());
        pty.provider = ProviderKind::Antigravity;
        pty.account.provider = pty.provider;
        pty.account.id = AccountId("agy:fixture".into());
        pty.started_at = UNIX_EPOCH;
        let mut reader = FailureReader::new(&pty, cwd);
        let current = "11111111-2222-4333-8444-000000000002";
        let logs = profile
            .join("brain")
            .join(current)
            .join(".system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        let path = logs.join("transcript.jsonl");
        fs::write(&path, "{}\n").unwrap();
        let path = path.canonicalize().unwrap();
        let stale = dir.path().join("old.jsonl");
        fs::write(&stale, "{}\n").unwrap();
        reader.tree_path = Some(stale.clone());
        reader.last = Some((stale, 3, UNIX_EPOCH, None));
        reader.set_native_id(None);
        assert!(reader.active_path().is_none());
        reader.set_native_id(Some(current));
        assert_eq!(reader.active_path().as_deref(), Some(path.as_path()));

        // The old ID can survive /new and switching sessions. A complete
        // writer scan names the live conversation even while both files exist.
        let live =
            profile.join("brain/11111111-2222-4333-8444-000000000003/.system_generated/logs");
        fs::create_dir_all(&live).unwrap();
        let live = live.join("transcript.jsonl");
        fs::write(&live, "{}\n").unwrap();
        let observed = reader.antigravity_writer(vec![live.clone()]).unwrap();
        assert_eq!(observed, Some(live.canonicalize().unwrap()));
        assert!(
            reader
                .antigravity_writer(vec![path.clone(), live.clone()])
                .is_err()
        );
        assert_eq!(
            reader
                .antigravity_writer(vec![live.clone(), live.clone()])
                .unwrap(),
            observed
        );
        assert_eq!(
            reader.antigravity_writer(Vec::new()).unwrap(),
            Some(path.clone())
        );

        let action = stage::HandoffAction::Resume;
        let bundle = claude::ClaudeAdapter::build_session_handoff(
            &SessionId("fixture".into()),
            cwd,
            &source,
            &pty.account,
            "Earlier edit",
            dir.path(),
            stage::HandoffSource {
                path: None,
                action,
                previous: None,
            },
        )
        .unwrap();
        let pending = PendingHandoff {
            bundle: Box::new(bundle),
            check: None,
            action,
            completed: None,
            generation: 0,
            submission: Submission::Submitted,
        };
        let carry = || pending.carry(&reader, reader.active_path().as_deref());
        assert!(matches!(carry(), Some((stage::HandoffAction::Recap, None))));
        fs::write(&path, concat!(
            r#"{"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","created_at":"2026-01-01T00:00:00Z","tool_calls":[{"name":"edit"}]}"#, "\n"
        )).unwrap();
        assert!(
            carry().is_none(),
            "do not replay the previous client's work"
        );
    }

    // spec[verify session.rotation.at-limit]
    #[test]
    fn an_interrupted_antigravity_switch_waits_for_a_different_refusal() {
        let mut limit = AntigravityLimit::default();
        let mut screen = VtScreen::new(16, 54, 0);
        let mut draw = |state: &mut AntigravityLimit, bytes: &[u8], input| {
            screen.feed(bytes);
            state.observe(
                &screen,
                classify(vapor_vt::ProviderKind::Antigravity, &screen),
                input,
            )
        };
        let notice = vapor_vt::samples::ANTIGRAVITY_USAGE_LIMIT;
        assert!(draw(&mut limit, notice.as_bytes(), 1));
        limit.generation = None; // The original recorded progress.
        assert!(!draw(&mut limit, b"\x1b[2J\x1b[H", 2));
        let wrapped = notice.replace("555555555555", "555555\r\n555555");
        let (start, end) = wrapped.split_at(wrapped.find("Error ID:").unwrap());
        assert!(!draw(&mut limit, start.as_bytes(), 2));
        assert!(!draw(&mut limit, end.as_bytes(), 3));
        assert_eq!(limit.generation, None);
        let draft = notice.replace("\r\n>\r\n", "\r\n> a\r\n");
        let running = notice.replace("? for shortcuts", "esc to cancel");
        assert!(!draw(&mut limit, draft.as_bytes(), 3));
        assert!(!draw(&mut limit, running.as_bytes(), 4));
        assert!(draw(
            &mut limit,
            notice.replace("-1234", "-1235").as_bytes(),
            5
        ));
        assert_eq!(limit.generation, Some(5));
    }

    fn idle_handoff_client() -> (LivePty, ScriptedReader, BufWriter, Pace) {
        let account = claude_account(
            "claude:fixture",
            Path::new("/nonexistent/vapor-idle-handoff-fixture"),
            AccountReadiness::Ready,
        );
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 100,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        drop(pair.slave);
        let (tx, rx) = mpsc::channel();
        let wake_tx = tx.clone();
        let reads = Arc::new(AtomicU64::new(0));
        let written = BufWriter::default();
        let now = Instant::now();
        let mut pty = LivePty {
            cwd: "/tmp/example".into(),
            agy: None,
            session_access: None,
            native_id: vapor_providers::trail::new_claude_id(&[]),
            trail_source: None,
            conversation_source: None,
            master: pair.master,
            writer: Arc::new(Mutex::new(Box::new(written.clone()))),
            child: Box::new(FakeChild),
            rx,
            wake_tx,
            reads: Arc::clone(&reads),
            absorbed_reads: 0,
            eof_seen: false,
            screen: VtScreen::new(24, 100, SCREEN_SCROLLBACK),
            account,
            provider: ProviderKind::Claude,
            modes: TermModes::default(),
            started: now,
            started_at: SystemTime::now(),
            last_output: now,
            last_change: now,
            approval_progress: None,
            screen_digest: 0,
            digest_epoch: 0,
            native_status: false,
            report_epoch: 0,
            progress_seq: 0,
            native_progress: None,
            native_dialog_progress: None,
            reported: None,
            screen_reset: false,
            blocked_handoff: None,
            enters_written: Cell::new(0),
            copier: AccountCopier::new(false, None, now, Pace::default()),
            copy_watch: None,
            known_conversations: None,
            login_lookup: None,
            placement: None,
            redraw_restore: None,
            resumed: None,
            forks: false,
            copy_asked_at: None,
            choice_audit: Default::default(),
            review_route: ReviewRoute::Terminal,
        };
        let tx = ScriptedReader { reads, tx };
        pty.draw(vapor_vt::samples::CLAUDE_IDLE.as_bytes());
        let pace = Pace {
            enter_delay: Duration::from_millis(1),
            ..Pace::default()
        };
        (pty, tx, written, pace)
    }

    const MODEL_CHANGE: &str = "\x1b[2J\x1b[H\r\n  GPT-5.4 is no longer available\r\n\r\n  Codex now uses GPT-6 Sol in place of GPT-5.4. Switch to GPT-6 Sol to continue.\r\n  enter/esc continue · ⌃c quit";

    // spec[verify session.rotation.at-limit]
    #[test]
    fn a_hidden_replacement_cannot_wait_for_a_person_to_answer_its_folder_question() {
        for (enabled, allowed) in [(true, "/other"), (false, "/tmp/vapor-fixture/project")] {
            let (mut pty, reader, written, pace) = idle_handoff_client();
            reader
                .send(PtyEvent::Output(
                    vapor_vt::samples::CLAUDE_FOLDER_QUESTION
                        .as_bytes()
                        .to_vec(),
                ))
                .unwrap();
            // A wake marks the next loop iteration without changing the screen.
            // Leave it unread when the displayed question cannot be answered.
            reader.send(PtyEvent::Wake).unwrap();
            drop(reader);
            let result = wait_for_replacement_admission(
                &mut pty,
                Duration::from_secs(1),
                &SessionApproval::new(true),
                FolderAnswerer::new(enabled, vec![allowed.into()], Instant::now(), pace),
            );
            assert!(matches!(result, AdmissionResult::TimedOut));
            assert!(written.0.lock().unwrap().is_empty());
            assert!(matches!(pty.rx.try_recv(), Ok(PtyEvent::Wake)));
        }
    }

    // spec[verify session.rotation.at-limit]
    #[test]
    fn a_newer_frame_can_clear_a_hidden_replacements_folder_question() {
        let (mut pty, reader, written, pace) = idle_handoff_client();
        for frame in [
            vapor_vt::samples::CLAUDE_FOLDER_QUESTION,
            vapor_vt::samples::CLAUDE_IDLE,
        ] {
            reader
                .send(PtyEvent::Output(frame.as_bytes().to_vec()))
                .unwrap();
        }
        drop(reader);
        let result = wait_for_replacement_admission(
            &mut pty,
            Duration::from_secs(1),
            &SessionApproval::new(true),
            FolderAnswerer::new(true, vec!["/other".into()], Instant::now(), pace),
        );
        assert!(matches!(result, AdmissionResult::Admitted));
        assert!(written.0.lock().unwrap().is_empty());
    }

    // spec[verify session.rotation.at-limit]
    #[test]
    fn a_queued_redraw_cannot_turn_a_hidden_advisory_into_a_quota_refusal() {
        use vapor_vt::samples::{CODEX_IDLE, CODEX_RATE_WARNING};
        for redraw in [false, true] {
            let (mut pty, reader, written, _) = idle_handoff_client();
            pty.provider = ProviderKind::Codex;
            reader
                .send(PtyEvent::Output(CODEX_RATE_WARNING.as_bytes().to_vec()))
                .unwrap();
            if redraw {
                reader
                    .send(PtyEvent::Output(CODEX_IDLE.as_bytes().to_vec()))
                    .unwrap();
            }
            drop(reader);
            let admission = wait_for_replacement_admission(
                &mut pty,
                Duration::from_secs(1),
                &SessionApproval::new(true),
                FolderAnswerer::finished(Instant::now()),
            );
            assert!(written.text().is_empty());
            assert!(matches!(
                (redraw, admission),
                (true, AdmissionResult::Admitted) | (false, AdmissionResult::ModelChange)
            ));
        }
    }

    // spec[verify session.rotation.at-limit]
    #[test]
    fn codex_model_change_on_the_hidden_replacement_cannot_be_answered() {
        let (mut pty, reader, written, _) = idle_handoff_client();
        pty.provider = ProviderKind::Codex;
        reader
            .send(PtyEvent::Output(MODEL_CHANGE.as_bytes().to_vec()))
            .unwrap();
        drop(reader);
        let admission = wait_for_replacement_admission(
            &mut pty,
            Duration::from_secs(1),
            &SessionApproval::new(true),
            FolderAnswerer::finished(Instant::now()),
        );
        assert!(written.text().is_empty());
        assert!(
            matches!(admission, AdmissionResult::ModelChange),
            "identify the model prompt before waiting for more output"
        );
    }

    // spec[verify notification.needs-you.withdrawn]
    // spec[verify session.commands.durable+2]
    #[test]
    fn codex_model_change_waits_for_the_person_and_clears_at_the_editor() {
        let (mut pty, _reader, written, pace) = idle_handoff_client();
        pty.provider = ProviderKind::Codex;

        pty.draw(MODEL_CHANGE.as_bytes());
        let start = Instant::now();
        let view = ScreenView::read(&pty);
        assert!(matches!(
            pty.approval_frame(&view, start),
            ApprovalFrame::OtherDialog
        ));
        let mut tracker = StatusTracker::new(SessionId("fixture".into()), start, pace);
        let mut last = None;
        let mut out = Vec::new();
        let mut poll = |pty: &mut LivePty, seconds| {
            let view = ScreenView::read(pty);
            assert!(view.approval.is_none() && view.folder_question.is_none());
            assert!(is_limit_state(view.classification).is_none());
            if let Some(base) = pty.supervision_status(&view) {
                tracker.set_base(base);
            }
            pty.sync_permission(
                &mut tracker,
                pty.pending_question(&view, false),
                None,
                &mut out,
                &mut last,
            )
            .unwrap();
            tracker.poll(start + Duration::from_secs(seconds), seconds, false)
        };
        assert!(!pty.ready_for_swap().unwrap());
        assert!(poll(&mut pty, 0).is_none());
        let Some(PoolEvent::SessionStatus {
            activity: SessionActivity::NeedsYou,
            attention: Some(why),
            ..
        }) = poll(&mut pty, 1)
        else {
            panic!("Codex is waiting for a model decision");
        };
        assert!(why.message.contains("model") && why.message.contains("terminal"));
        assert!(poll(&mut pty, 2).is_none());
        pty.draw(vapor_vt::samples::CODEX_IDLE.as_bytes());
        assert!(matches!(
            poll(&mut pty, 3),
            Some(PoolEvent::SessionStatus {
                activity: SessionActivity::Idle,
                attention: None,
                ..
            })
        ));
        assert!(pty.ready_for_swap().unwrap());
        assert!(written.text().is_empty());
    }

    #[test]
    fn a_completed_read_before_enqueue_withholds_a_paste_or_enter() {
        // spec[verify session.rotation.at-limit]
        for typed in [false, true] {
            let (mut pty, reader, written, pace) = idle_handoff_client();
            let target = Arc::clone(&pty.writer);
            let injected = std::cell::Cell::new(false);
            let outcome = pty
                .deliver_prompt(
                    "Resume the guide check",
                    &mut Vec::new(),
                    &pace,
                    false,
                    &mut health::RecoveryWatch::default(),
                    || {
                        // The writer has the lock and the reader just returned a
                        // new frame. It has not sent that frame to the channel.
                        if written.text().is_empty() != typed
                            && target.try_lock().is_err()
                            && !injected.replace(true)
                        {
                            reader.reads.fetch_add(1, Ordering::Release);
                        }
                        false
                    },
                )
                .unwrap();
            assert!(injected.get());
            assert_eq!(pty.enters_written.get(), 0, "{outcome:?}");
            assert_eq!(written.text().is_empty(), !typed);
            assert_eq!(outcome, PromptDelivery::Withheld { typed });
        }
    }

    fn reviewing_second_choice(pty: &mut LivePty, start: Instant) -> Approver {
        use crate::approvals::ApprovalMode;
        let menu = vapor_vt::samples::CLAUDE_COMMAND_APPROVAL
            .replace("❯ 1.", "  1.")
            .replace("  2.", "❯ 2.");
        pty.draw(menu.as_bytes());
        let mut approver = Approver::new(
            ApprovalMode::Auto,
            SessionId("fixture".into()),
            Pace::default(),
        );
        let (id, prompt) = sample_step(&mut approver, pty, start).judge.unwrap();
        assert!(approver.judged(&id, approves(&prompt), 1_000).is_none());
        approver
    }

    #[test]
    fn approval_arrow_withheld_for_output_does_not_spend_a_move() {
        // spec[verify approval-request.reread]
        let (mut pty, reader, written, _) = idle_handoff_client();
        let start = Instant::now() + Duration::from_secs(60);
        let mut approver = reviewing_second_choice(&mut pty, start);
        let at = |ms| start + Duration::from_millis(ms);
        // More redraws than the move limit. None reached the writer.
        for frame in 0..=5 {
            let step = sample_step(&mut approver, &pty, at(400 + frame * 20));
            assert_eq!(step.keys, Some(&b"\x1b[A"[..]), "frame {frame}");
            pty.send_approval_key(
                step.keys.unwrap(),
                || {
                    if frame < 5 {
                        reader
                            .send(PtyEvent::Output(b"\x1b[?2026h\x1b[?2026l".to_vec()))
                            .unwrap();
                    }
                    true
                },
                &mut approver,
            );
            assert!(pty.drain_before_key(&mut io::sink(), false).unwrap());
        }
        assert_eq!(written.text(), "\x1b[A");
        assert!(approver.written_answer().is_none());
        pty.draw(vapor_vt::samples::CLAUDE_COMMAND_APPROVAL.as_bytes());
        assert!(sample_step(&mut approver, &pty, at(520)).keys.is_none());
        let key = sample_step(&mut approver, &pty, at(540)).keys.unwrap();
        assert_eq!(key, b"\r");
        pty.send_approval_key(key, || true, &mut approver);
        assert_eq!(written.text(), "\x1b[A\r");
        assert!(approver.written_answer().is_some());
    }

    #[test]
    fn approval_arrow_failed_flush_cannot_lead_to_enter() {
        // spec[verify approval-request.reread]
        let (mut pty, _, written, _) = idle_handoff_client();
        pty.writer = Arc::new(Mutex::new(Box::new(FlushFails(written.clone()))));
        let start = Instant::now() + Duration::from_secs(60);
        let mut approver = reviewing_second_choice(&mut pty, start);
        let at = |ms| start + Duration::from_millis(ms);
        let arrow = sample_step(&mut approver, &pty, at(400)).keys.unwrap();
        assert_eq!(arrow, b"\x1b[A");
        pty.send_approval_key(arrow, || true, &mut approver);
        // The pointer moves despite the failed flush. Delivery is uncertain.
        pty.draw(vapor_vt::samples::CLAUDE_COMMAND_APPROVAL.as_bytes());
        for ms in [420, 440, 1_900, 3_400] {
            assert!(sample_step(&mut approver, &pty, at(ms)).keys.is_none());
        }
        assert_eq!(written.text(), "\x1b[A");
        assert!(approver.waiting_on_person().is_some());
        assert!(approver.written_answer().is_none());
    }

    struct FlushFails(BufWriter);

    impl Write for FlushFails {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("fixture failed to flush"))
        }
    }

    #[test]
    fn failed_approval_write_before_and_at_the_answer_deadline() {
        // spec[verify approval-request.reread]
        for still_open in [false, true] {
            let (mut pty, _reader, attempts, pace) = idle_handoff_client();
            // Fail inside the writer, after checking the screen under the lock.
            let mut tried = attempts.clone();
            pty.writer = Arc::new(Mutex::new(Box::new(FailingHost(move |bytes: &[u8]| {
                tried.write_all(bytes).unwrap();
                true
            }))));
            // Keep the writer's clock behind both synthetic observations.
            let start = Instant::now() + Duration::from_secs(60);
            let mut approver = approved_sample(&mut pty, start, pace);
            let offered = start + Duration::from_millis(400);
            let key = sample_step(&mut approver, &pty, offered).keys.unwrap();
            assert_eq!(key, b"\r");
            pty.send_approval_key(key, || true, &mut approver);
            assert!(approver.written_answer().is_none());

            // The client either clears the menu before expiry or leaves
            // it on screen for the first observation at the deadline.
            let deadline = offered + pace.answer_grace;
            assert_eq!(approver.key_deadline(), Some(deadline));
            let before = deadline - Duration::from_nanos(1);
            let waiting = sample_step(&mut approver, &pty, before);
            assert!(waiting.records.is_empty() && waiting.keys.is_none());
            assert_eq!(
                approver.current_record().unwrap().state,
                ApprovalState::Reviewing
            );
            if still_open {
                let expired = sample_step(&mut approver, &pty, deadline);
                assert!(expired.keys.is_none());
                let [record] = expired.records.as_slice() else {
                    panic!("expected one handoff");
                };
                assert_eq!(record.state, ApprovalState::Escalated);
            }
            let id = &approver.current_record().unwrap().approval_id;
            assert_eq!(approver.answer_expired(id), still_open);
            assert_eq!(
                approver.review_cause(id),
                still_open.then_some(vapor_store::local_health::ReviewCause::DeliveryFailed)
            );
            pty.draw(vapor_vt::samples::CLAUDE_IDLE.as_bytes());
            let clear = sample_step(
                &mut approver,
                &pty,
                if still_open { deadline } else { before },
            );
            assert!(clear.keys.is_none());
            assert_eq!(clear.records.len(), 1);
            assert_eq!(clear.records[0].state, ApprovalState::Withdrawn);
            assert!(approver.current_record().is_none());
            assert_eq!(attempts.text(), "\r");
        }
    }

    #[test]
    fn a_failed_approval_flush_never_writes_again_on_a_redrawn_menu() {
        // spec[verify approval-request.reread]
        use crate::approvals::ApprovalMode;
        let (mut pty, _reader, written, _) = idle_handoff_client();
        pty.writer = Arc::new(Mutex::new(Box::new(FlushFails(written.clone()))));
        let mut approver = Approver::new(
            ApprovalMode::Auto,
            SessionId("fixture".into()),
            Pace::default(),
        );
        let first = vapor_vt::samples::CLAUDE_COMMAND_APPROVAL;
        let moved = first.replace("❯ 1.", "  1.").replace("  2.", "❯ 2.");
        let start = Instant::now();
        for (ms, frame, selected) in [
            (0, first, 0),
            (400, first, 0),
            (420, moved.as_str(), 1),
            (440, moved.as_str(), 1),
            (460, first, 0),
            (480, first, 0),
            (3_400, first, 0),
        ] {
            pty.draw(frame.as_bytes());
            let view = ScreenView::read(&pty);
            let request = view.approval.as_ref().unwrap();
            assert_eq!(request.selected, selected);
            let now = start + Duration::from_millis(ms);
            let step = sample_step(&mut approver, &pty, now);
            if let Some((id, prompt)) = step.judge {
                assert_eq!(ms, 0);
                assert!(approver.judged(&id, approves(&prompt), 1_000).is_none());
            }
            if let Some(key) = step.keys {
                pty.send_approval_key(key, || true, &mut approver);
            }
        }
        assert_eq!(written.text(), "\r");
        assert!(approver.waiting_on_person().is_some());
        let done = approver.client_exited(1_005, LastScreen::Prompt).unwrap();
        assert_eq!(done.state, ApprovalState::Withdrawn);
    }

    #[test]
    fn only_unread_output_can_defer_an_approval_key_before_the_write() {
        // spec[verify approval-request.reread]
        let (mut pty, reader, written, _) = idle_handoff_client();
        pty.draw(vapor_vt::samples::CLAUDE_COMMAND_APPROVAL.as_bytes());
        let do_not_retry = || panic!("only a read before any write can defer the key");
        pty.writer = Arc::new(Mutex::new(Box::new(FlushFails(written.clone()))));
        assert!(
            pty.send_keys_or_defer(b"\r", || true, do_not_retry)
                .is_err()
        );
        assert_eq!(written.text(), "\r");
        reader.reads.fetch_add(1, Ordering::Release);
        assert!(
            !pty.send_keys_or_defer(b"\r", || false, do_not_retry)
                .unwrap()
        );
        let mut deferred = false;
        assert!(
            !pty.send_keys_or_defer(b"\r", || true, || deferred = true)
                .unwrap()
        );
        assert!(deferred);
        pty.eof_seen = true;
        assert!(
            !pty.send_keys_or_defer(b"\r", || true, do_not_retry)
                .unwrap()
        );
        assert_eq!(written.text(), "\r");
    }

    #[test]
    fn a_delayed_writer_rechecks_the_reminder_before_both_paste_and_enter() {
        let (pty, _reader, written, _) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&pty.writer));
        let input = router.input_generation();
        for bytes in [crate::checkpoint_reminder::MESSAGE.as_bytes(), b"\r"] {
            let checked = std::cell::Cell::new(false);
            let sent = pty
                .send_turn_while(bytes, &router, input, || {
                    assert!(matches!(
                        pty.writer.try_lock(),
                        Err(std::sync::TryLockError::WouldBlock)
                    ));
                    checked.set(true);
                    false
                })
                .unwrap();
            assert!(checked.get());
            assert!(!sent);
            assert!(written.text().is_empty());
            assert_eq!(pty.enters_written.get(), 0);
        }
        assert!(pty.send_turn_while(b"\r", &router, input, || true).unwrap());
        assert_eq!(written.text(), "\r");
        assert_eq!(pty.enters_written.get(), 1);
    }

    #[test]
    fn snapshots_during_queued_input_stay_stale_after_the_writer_catches_up() {
        // spec[verify approval-request.reread]
        let out = BufWriter::default();
        let router = InputRouter::new(Arc::new(Mutex::new(Box::new(out.clone()))));
        router.forward(b"");
        let before = router.selection();
        let report = router.input.observe(b"\x1b[15;6R".as_slice());
        assert!(before.current());
        assert!(!router.input_current(router.input_generation()));
        let arrow = router.input.observe(b"\x1b[B".as_slice());
        let click = router.input.observe(b"\x1b[<0;9;8M".as_slice());
        let during = router.selection();
        let input = router.input_generation();
        assert!(!before.current() && !during.current());
        router.forward_observed(report);
        router.forward_observed(arrow);
        assert!(!router.input_current(router.input_generation()));
        assert!(!router.selection().current());
        router.forward_observed(click);
        assert!(!router.input_current(input));
        assert!(!before.current() && !during.current());
        assert!(router.selection().current());
        assert!(router.input_current(router.input_generation()));
        assert_eq!(out.text(), "\x1b[15;6R\x1b[B\x1b[<0;9;8M");
        assert!(!router.has_draft());
    }

    #[test]
    fn failed_input_flush_cannot_confirm_a_choice_or_release_an_automated_enter() {
        // spec[verify approval-request.reread]
        let (mut pty, _reader, out, _) = idle_handoff_client();
        pty.writer = Arc::new(Mutex::new(Box::new(FlushFails(out.clone()))));
        let router = InputRouter::new(Arc::clone(&pty.writer));
        router.forward(b"\x1b[B");
        assert!(!router.selection().current());
        assert!(!router.input_current(router.input_generation()));
        assert!(
            !pty.send_turn(b"\r", &router, router.input_generation())
                .unwrap()
        );
        assert_eq!(out.text(), "\x1b[B");
    }

    #[test]
    fn a_checkpoint_cannot_exit_over_buffered_input() {
        let (pty, _reader, written, _) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&pty.writer));
        let queued = router.input.observe(b"draft".as_slice());
        assert!(
            !pty.send_turn(b"\x04", &router, router.input_generation())
                .unwrap()
        );
        router.forward_observed(queued);
        assert!(
            !pty.send_turn(b"\x04", &router, router.input_generation())
                .unwrap()
        );
        assert_eq!(written.text(), "draft");
    }

    #[test]
    fn a_selection_change_during_lookup_withholds_the_judge() {
        // spec[verify approval-request.reread]
        use crate::approvals::ApprovalMode;
        let (mut pty, _reader, _, pace) = idle_handoff_client();
        pty.draw(vapor_vt::samples::CLAUDE_COMMAND_APPROVAL.as_bytes());
        let mut approver = Approver::new(ApprovalMode::Auto, SessionId("fixture".into()), pace);
        let (id, _) = sample_step(&mut approver, &pty, Instant::now())
            .judge
            .unwrap();
        let gate = SessionApproval::new(true);
        let router = InputRouter::new(Arc::clone(&pty.writer));
        let selection = router.selection();
        let (_, pending) = approver.watch_judgment(&id).unwrap();
        let mut queued = None;
        let result = judge_with_accounts(
            &gate,
            gate.current(),
            selection.while_current(pending),
            || {
                queued = Some(router.input.observe(b"\x1b[B".as_slice()));
                Ok(Vec::new())
            },
            |_, _| panic!("a key arrived before judging"),
        );
        assert!(result.is_none());
        assert!(!selection.current());
        router.forward_observed(queued.unwrap());
    }

    #[test]
    fn a_completed_read_before_enqueue_withholds_an_inbox_turn() {
        let (pty, reader, written, _) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&pty.writer));
        reader.reads.fetch_add(1, Ordering::Release);
        assert!(
            !pty.send_turn(b"Check the guide\r", &router, router.input_generation())
                .unwrap()
        );
        assert!(written.text().is_empty());
    }

    #[test]
    fn a_completed_read_before_enqueue_withholds_a_limit_menu_enter() {
        // spec[verify session.rotation.at-limit]
        let (mut pty, reader, written, _) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&pty.writer));
        let wait = vapor_vt::samples::CLAUDE_LIMIT_MENU
            .replace("❯ 1.", "  1.")
            .replace("  2.", "❯ 2.");
        pty.draw(wait.as_bytes());
        assert_eq!(
            vapor_vt::read_claude_limit_menu(&pty.screen)
                .unwrap()
                .step_to_wait(),
            vapor_vt::FolderStep::Confirm
        );
        reader.reads.fetch_add(1, Ordering::Release);
        assert_eq!(
            pty.step_to_limit_wait(&router, router.input_generation())
                .unwrap(),
            None
        );
        assert!(written.text().is_empty());
    }

    #[test]
    fn menu_input_between_quiet_ticks_leaves_the_choice_with_the_person() {
        // spec[verify approval-request.reread]
        let mut screen = VtScreen::new(24, 80, 0);
        screen.feed(vapor_vt::samples::CODEX_FOLDER_QUESTION.as_bytes());
        let question =
            vapor_vt::read_folder_question(vapor_vt::ProviderKind::Codex, &screen).unwrap();
        let modes = TermModes::default();
        let now = Instant::now();
        let quiet = Duration::from_secs(1);
        for (input, person) in [
            (&b"\x1b[15;6R"[..], false),
            (b"\x1b[?25;1$y", false),
            (b"\x1b[?1;2c\x1b[I\x1b[?3u", false),
            (b"\x1b[B", true),
            (b"\x1bOB", true),
            (b"\x1b[M\x20\x29\x28", true),
            (b"\x1b[M\x61\x29\x28", true),
            (b"\x1b[32;9;8M", true),
            (b"\x1b[<0;9;8M", true),
            (b"\x1b[<0;9;8m", true),
            (b"\x1b[<32;9;8M", true),
            (b"\x1b[<65;9;8M", true),
            (b"\x1b[I\x1b[<0;9;8M\x1b[?1;2c", true),
        ] {
            let sink: SharedPtyWriter = Arc::new(Mutex::new(Box::new(std::io::sink())));
            let router = InputRouter::new(sink);
            let mut answerer = FolderAnswerer::new(
                true,
                vec!["/tmp/vapor-fixture/project".into()],
                now,
                Pace::default(),
            );
            assert!(
                answerer
                    .observe(now, Some(&question), Duration::ZERO, false, &modes)
                    .is_none()
            );
            router.forward(input);
            let key = answerer.observe(
                now + quiet,
                Some(&question),
                quiet,
                router.since_last_typed().is_some(),
                &modes,
            );
            let expected = if person { None } else { Some(&b"\r"[..]) };
            assert_eq!(key, expected, "input {input:?}");
        }
    }

    #[test]
    fn menu_input_does_not_create_a_draft() {
        for input in [
            &b"\x1b[M\x20\x29\x28"[..],
            b"\x1b[32;9;8M",
            b"\x1b[<0;9;8M",
            b"\x1b[I\x1b[<65;9;8M\x1b[?1;2c",
        ] {
            for split in 0..=input.len() {
                let sink: SharedPtyWriter = Arc::new(Mutex::new(Box::new(std::io::sink())));
                let router = InputRouter::new(sink);
                router.forward(&input[..split]);
                router.forward(&input[split..]);
                assert!(!router.has_draft(), "split {split} of {input:?}");
                assert!(router.since_last_typed().is_some());
                router.forward(b"\r");
                assert_eq!(router.enters(), 0);
            }
        }
    }

    #[test]
    fn input_router_detects_new_and_clear_conversation_reset_commands() {
        let sink: SharedPtyWriter = Arc::new(Mutex::new(Box::new(std::io::sink())));
        let router = InputRouter::new(sink);

        // Plain `/new` and padded `/new`, plus Backspace correction and standalone Esc before `/new`.
        router.forward(b"/new\r");
        assert_eq!(router.conversation_resets(ProviderKind::Codex), 1);
        assert_eq!(router.conversation_resets(ProviderKind::Antigravity), 1);
        assert_eq!(router.conversation_resets(ProviderKind::Claude), 0);

        router.forward(b"  /nex\x7fw  \r");
        assert_eq!(router.conversation_resets(ProviderKind::Codex), 2);

        // Pressing Esc to interrupt a turn and then typing `/new` still counts.
        router.forward(b"\x1b");
        router.forward(b"/new\r");
        assert_eq!(router.conversation_resets(ProviderKind::Codex), 3);

        // Claude uses `/clear`.
        router.forward(b"/clear\r");
        assert_eq!(router.conversation_resets(ProviderKind::Claude), 1);
        assert_eq!(router.conversation_resets(ProviderKind::Codex), 3);

        // Longer prompts, cancelled drafts, editing controls, bracketed paste, and limit pickers do not trigger resets.
        router.forward(b"/new feature\r");
        router.forward(b"/new\x03\r");
        router.forward(b"/new\x15hello\r");
        router.forward(b"/new\x17\r");
        router.forward(b"/new\x1b\x7f\r");
        router.forward(b"\x1b[200~/new\x1b[201~\r");
        router.set_at_limit(true);
        router.forward(b"/new\r");
        router.forward(b"/clear\r");
        router.set_at_limit(false);
        assert_eq!(router.conversation_resets(ProviderKind::Codex), 3);
        assert_eq!(router.conversation_resets(ProviderKind::Claude), 1);
    }

    fn sample_step(
        approver: &mut Approver,
        pty: &LivePty,
        when: Instant,
    ) -> crate::approvals::ApproverStep {
        let view = ScreenView::read(pty);
        approver.observe(
            when,
            1_000,
            view.approval.as_ref(),
            view.at_empty_prompt,
            Duration::from_millis(50),
            None,
            pty.provider,
            &pty.account.id,
            &SessionFacts::default(),
            || pty.screen.tail_text(40),
            &pty.modes,
        )
    }

    fn approved_sample(pty: &mut LivePty, start: Instant, pace: Pace) -> Approver {
        use crate::approvals::ApprovalMode;
        pty.draw(vapor_vt::samples::CLAUDE_COMMAND_APPROVAL.as_bytes());
        let mut approver = Approver::new(ApprovalMode::Auto, SessionId("fixture".into()), pace);
        let (id, prompt) = terminal_step(&mut approver, pty, start).judge.unwrap();
        assert!(approver.judged(&id, approves(&prompt), 1_000).is_none());
        approver
    }

    #[test]
    fn an_expired_confirmation_never_reaches_the_writer() {
        // spec[verify approval-request.reread]
        for deferred in [false, true] {
            let (mut pty, _reader, written, _) = idle_handoff_client();
            let start = Instant::now() - Duration::from_secs(10);
            let mut approver = approved_sample(&mut pty, start, Pace::default());
            let offered = start + Duration::from_millis(400);
            let first = sample_step(&mut approver, &pty, offered).keys.unwrap();
            assert_eq!(first, b"\r");
            let key = if deferred {
                approver.key_deferred_for_output();
                let selected = start + Duration::from_millis(3_399);
                sample_step(&mut approver, &pty, selected).keys.unwrap()
            } else {
                first
            };
            // The frame was on time. The writer became available too late.
            pty.send_approval_key(key, || true, &mut approver);
            assert!(written.text().is_empty());
            let expired = sample_step(&mut approver, &pty, Instant::now());
            assert_eq!(expired.records[0].state, ApprovalState::Escalated);
            assert!(expired.keys.is_none());
        }
    }

    // spec[verify approval-request.left-needs-you]
    #[test]
    fn approval_notice_in_the_terminal_carries_only_the_fixed_reason() {
        use crate::approvals::ApprovalMode;
        let (mut pty, _reader, written, _) = idle_handoff_client();
        let start = Instant::now();
        pty.draw(vapor_vt::samples::CLAUDE_COMMAND_APPROVAL.as_bytes());
        let mut approver = Approver::new(
            ApprovalMode::Auto,
            SessionId("fixture".into()),
            Pace::default(),
        )
        .with_judge_deadline(Duration::from_secs(5));
        let first = sample_step(&mut approver, &pty, start);
        assert!(first.judge.is_some());
        let mut end = sample_step(&mut approver, &pty, start + Duration::from_secs(5));
        assert!(end.keys.is_none());
        let record = end.records.pop().unwrap();
        assert_eq!(record.state, ApprovalState::Escalated);
        let config = RunnerConfig::new(ProviderKind::Claude, "/work");
        let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
        let guard = runner.guard_approver(approver);
        let mut notice = Vec::new();
        guard
            .report_approval(record, &pty, &mut notice, &mut None)
            .unwrap();
        assert_eq!(
            String::from_utf8(notice).unwrap(),
            encode_osc_7501(
                ProgramStatus::Blocked,
                "Review timed out. Decide in the session."
            )
        );
        assert!(written.text().is_empty());
    }

    // spec[verify approval-request.review-not-needs-you]
    // spec[verify notification.needs-you.withdrawn]
    #[test]
    fn approval_notice_tracks_the_terminal_across_a_replacement() {
        approval_redraw(true);
    }

    #[test]
    fn approval_notice_cannot_return_after_the_menu_was_erased() {
        approval_redraw(false);
    }

    fn approval_redraw(replace: bool) {
        use crate::approvals::ApprovalMode;
        use vapor_vt::samples::ANTIGRAVITY_COMMAND_APPROVAL as MENU;
        let (mut pty, _reader, written, _) = idle_handoff_client();
        pty.provider = ProviderKind::Antigravity;
        let start = Instant::now();
        let session = SessionId("fixture".into());
        let mut tracker = StatusTracker::new(session.clone(), start, Pace::default());
        let runner = PtySessionRunner::new(
            RunnerConfig::new(pty.provider, "/work"),
            LocalPoolStore::in_memory(),
        );
        let mut guard = runner.guard_approver(
            Approver::new(ApprovalMode::Auto, session, Pace::default())
                .with_judge_deadline(Duration::from_secs(5)),
        );
        let mut output = Vec::new();
        let mut last = None;
        let mut poll = |pty: &mut LivePty, seconds, output: &mut Vec<u8>| {
            let now = start + Duration::from_secs(seconds);
            let step = sample_step(&mut guard, pty, now);
            assert!(step.keys.is_none());
            for record in step.records {
                guard
                    .report_approval(record, pty, output, &mut last)
                    .unwrap();
            }
            if let Some(base) = pty.supervision_status(&ScreenView::read(pty)) {
                tracker.set_base(base);
            }
            pty.sync_permission(&mut tracker, None, guard.notice(), output, &mut last)
                .unwrap();
            tracker.poll(now, seconds, guard.engaged())
        };
        pty.draw(MENU.as_bytes());
        let _ = poll(&mut pty, 0, &mut output);
        assert!(matches!(
            poll(&mut pty, 5, &mut output),
            Some(PoolEvent::SessionStatus {
                activity: SessionActivity::NeedsYou,
                ..
            })
        ));
        assert!(
            String::from_utf8(std::mem::take(&mut output))
                .unwrap()
                .contains(&encode_osc_7501(
                    ProgramStatus::Blocked,
                    "Review timed out. Decide in the session."
                ))
        );
        let next = if replace {
            MENU.replace("ls", "pwd")
        } else {
            "\x1b[2J\x1b[HWaiting for next turn".into()
        };
        pty.draw(next.as_bytes());
        let events = [6, 7, 8].map(|at| poll(&mut pty, at, &mut output));
        let statuses: Vec<_> = events
            .iter()
            .flatten()
            .filter_map(|e| match e {
                PoolEvent::SessionStatus { activity, .. } => Some(*activity),
                _ => None,
            })
            .collect();
        assert_eq!(statuses, [SessionActivity::Working]);
        assert_eq!(
            String::from_utf8(output).unwrap(),
            encode_osc_7501(ProgramStatus::Working, "")
        );
        assert!(written.text().is_empty());
    }

    // spec[verify notification.needs-you.withdrawn]
    #[test]
    fn approval_notice_does_not_clear_another_wait_or_an_incomplete_redraw() {
        let (mut pty, _reader, written, _) = idle_handoff_client();
        let start = Instant::now();
        let mut tracker = StatusTracker::new(SessionId("s".into()), start, Pace::default());
        let mut output = Vec::new();
        let mut last = Some(TerminalNotice::Approval);
        let review = Some(ApprovalNotice::Reviewing);

        pty.draw(b"\x1b[?2026h\x1b[2J");
        pty.sync_permission(&mut tracker, None, None, &mut output, &mut last)
            .unwrap();
        assert!(output.is_empty());
        pty.draw(b"\x1b[?2026l");

        tracker.set_hold(Some(Status::needs_you(AttentionKind::Limit, "Limit")));
        pty.sync_permission(&mut tracker, None, review, &mut output, &mut last)
            .unwrap();
        assert_eq!(tracker.hold_kind(), Some(AttentionKind::Limit));
        assert!(output.is_empty());
        tracker.set_hold(None);
        pty.sync_permission(
            &mut tracker,
            Some(ScreenQuestion::Permission("Folder")),
            None,
            &mut output,
            &mut last,
        )
        .unwrap();
        assert_eq!(
            std::mem::take(&mut output),
            encode_osc_7501(ProgramStatus::Blocked, "Folder").as_bytes()
        );
        pty.sync_permission(&mut tracker, None, review, &mut output, &mut last)
            .unwrap();
        assert_eq!(
            std::mem::take(&mut output),
            encode_osc_7501(ProgramStatus::Working, "").as_bytes()
        );

        last = Some(TerminalNotice::Status(ProgramStatus::Blocked));
        pty.sync_permission(&mut tracker, None, review, &mut output, &mut last)
            .unwrap();
        assert!(output.is_empty());
        last = Some(TerminalNotice::Approval);
        pty.native_status = true;
        pty.sync_permission(&mut tracker, None, review, &mut output, &mut last)
            .unwrap();
        assert!(output.is_empty());
        assert!(written.text().is_empty());
    }

    // spec[verify approval-request.review-not-needs-you]
    // spec[verify notification.needs-you.withdrawn]
    #[test]
    fn approval_notice_for_a_clipped_menu_ends_with_the_menu() {
        use vapor_vt::samples::ANTIGRAVITY_COMMAND_APPROVAL as MENU;
        let (mut pty, _reader, written, _) = idle_handoff_client();
        pty.provider = ProviderKind::Antigravity;
        let incomplete = MENU.replace(
            "Requesting permission for:",
            "────────────────────────────────────────\r\nRequesting permission for:",
        );
        for replace in [false, true] {
            let start = Instant::now();
            let mut tracker = StatusTracker::new(SessionId("s".into()), start, Pace::default());
            let mut last = None;
            let mut output = Vec::new();
            let mut poll = |pty: &mut LivePty, seconds, output: &mut Vec<u8>| {
                let view = ScreenView::read(pty);
                let reviewing = view.approval.is_some();
                if let Some(status) = view.terminal_status(true) {
                    emit_osc(output, status, "Blocked", &mut last).unwrap();
                }
                if let Some(base) = pty.supervision_status(&view) {
                    tracker.set_base(base);
                }
                pty.sync_permission(
                    &mut tracker,
                    pty.pending_question(&view, reviewing),
                    reviewing.then_some(ApprovalNotice::Reviewing),
                    output,
                    &mut last,
                )
                .unwrap();
                tracker
                    .poll(start + Duration::from_secs(seconds), seconds, reviewing)
                    .map(|event| match event {
                        PoolEvent::SessionStatus { activity, .. } => activity,
                        _ => panic!("expected session status"),
                    })
            };
            pty.draw(incomplete.as_bytes());
            assert!(ScreenView::read(&pty).approval.is_none());
            assert_eq!(poll(&mut pty, 0, &mut output), None);
            assert_eq!(
                poll(&mut pty, 1, &mut output),
                Some(SessionActivity::NeedsYou)
            );
            assert!(
                String::from_utf8(std::mem::take(&mut output))
                    .unwrap()
                    .contains("state=blocked")
            );
            pty.draw(b"\x1b[?2026h\x1b[2J");
            assert_eq!(poll(&mut pty, 2, &mut output), None);
            assert!(output.is_empty());
            if replace {
                pty.draw(MENU.as_bytes());
            }
            pty.draw(b"\x1b[?2026l");
            assert_eq!(
                poll(&mut pty, 3, &mut output),
                Some(SessionActivity::Working)
            );
            assert_eq!(
                std::mem::take(&mut output),
                encode_osc_7501(ProgramStatus::Working, "").as_bytes()
            );
            pty.draw(b"\x1b[2J\x1b[H");
            assert_eq!(poll(&mut pty, 4, &mut output), None);
            assert_eq!(poll(&mut pty, 5, &mut output), None);
            assert!(output.is_empty());
        }
        assert!(written.text().is_empty());
    }

    // spec[verify notification.needs-you.withdrawn]
    #[test]
    fn approval_notice_cannot_replace_an_unresolved_handoff() {
        let (mut pty, _reader, written, _) = idle_handoff_client();
        let start = Instant::now();
        pty.blocked_handoff = Some(BlockedHandoff {
            since: start,
            kind: AttentionKind::Question,
            message: "Review the handoff".into(),
        });
        let mut tracker = StatusTracker::new(SessionId("s".into()), start, Pace::default());
        let mut last = Some(TerminalNotice::Status(ProgramStatus::Blocked));
        let mut output = Vec::new();
        for (second, notice) in [
            (0, None),
            (1, None),
            (2, Some(ApprovalNotice::Reviewing)),
            (
                3,
                Some(ApprovalNotice::Waiting {
                    sequence: 1,
                    message: "Review this request",
                }),
            ),
            (4, None),
        ] {
            let view = ScreenView::read(&pty);
            tracker.set_base(pty.supervision_status(&view).unwrap());
            pty.sync_permission(&mut tracker, None, notice, &mut output, &mut last)
                .unwrap();
            let update = tracker.poll(
                start + Duration::from_secs(second),
                second,
                notice == Some(ApprovalNotice::Reviewing),
            );
            if second == 1 {
                assert!(matches!(update,Some(PoolEvent::SessionStatus{
                    activity:SessionActivity::NeedsYou,attention:Some(a),..
                }) if a.kind==AttentionKind::Question&&a.message=="Review the handoff"));
            } else {
                assert!(update.is_none(), "{notice:?} hid the unresolved handoff");
            }
        }
        assert!(output.is_empty());
        assert!(written.text().is_empty());
    }

    #[test]
    fn health_reports_an_expired_answer_without_a_write_latency() {
        // spec[verify health.review.outcomes]
        let dir = tempfile::tempdir().unwrap();
        let store = vapor_store::local_health::Development::in_state(dir.path());
        store.configure(true).unwrap();
        let (mut pty, _reader, written, _) = idle_handoff_client();
        let start = Instant::now() - Duration::from_secs(10);
        let approver = approved_sample(&mut pty, start, Pace::default());
        let config = RunnerConfig::new(ProviderKind::Claude, dir.path().to_string_lossy().as_ref());
        let mut runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
        runner.health = health::Health::fixture(&store);
        let runner = runner.with_event_callback(|_| {});
        let mut approver = runner.guard_approver(approver);
        let report = |record, current: &ApproverAtExit| {
            current
                .report_approval(record, &pty, &mut io::sink(), &mut None)
                .unwrap();
        };
        report(approver.current_record().unwrap().clone(), &approver);
        let step = sample_step(&mut approver, &pty, start + Duration::from_millis(400));
        pty.send_approval_key(step.keys.unwrap(), || true, &mut approver);
        assert!(written.text().is_empty());
        let mut expired = sample_step(&mut approver, &pty, Instant::now());
        report(expired.records.pop().unwrap(), &approver);
        // Leave the loop before a final screen can be read. The guard
        // must publish the withdrawal with the earlier handoff intact.
        drop(approver);
        drop(runner);
        let a = store
            .report(vapor_store::local_health::Scope::default())
            .unwrap()
            .current
            .approvals;
        assert_eq!((a.withdrawn, a.failed, a.answer_expired), (1, 1, 1));
        assert_eq!((a.request_to_write_ms.count, a.acceptance_ms.count), (0, 0));
        let data = serde_json::to_value(a).unwrap();
        assert_eq!(
            data["withdrawn_at"],
            serde_json::json!({"after_handoff": 1})
        );
        assert_eq!(data["withdrawn_on"], serde_json::json!({"interrupted": 1}));
    }

    fn terminal_step(
        approver: &mut Approver,
        pty: &mut LivePty,
        at: Instant,
    ) -> crate::approvals::ApproverStep {
        let view = ScreenView::read(pty);
        let frame = pty.approval_frame(&view, at);
        approver.observe_before_input(
            at,
            1_000,
            frame,
            None,
            pty.provider,
            &pty.account.id,
            &SessionFacts::default(),
            || pty.screen.tail_text(40),
            &pty.modes,
        )
    }

    // spec[verify health.review.outcomes]
    #[test]
    fn health_times_the_next_request_from_its_first_complete_frame() {
        use crate::approvals::ApprovalMode;
        use health::ReviewStage;
        let dir = tempfile::tempdir().unwrap();
        let store = vapor_store::local_health::Development::in_state(dir.path());
        store.configure(true).unwrap();
        let health = health::Health::fixture(&store);
        let (mut pty, _reader, _written, pace) = idle_handoff_client();
        let mut approver = Approver::new(ApprovalMode::Auto, SessionId("s".into()), pace);
        let start = Instant::now() - Duration::from_secs(1);
        let at = |ms| start + Duration::from_millis(ms);
        let (provider, menu, _, _) = approval_screens()[1];
        pty.provider = provider;
        pty.draw(menu.as_bytes());
        let first = terminal_step(&mut approver, &mut pty, start);
        assert!(first.judge.is_some());
        pty.start_review_clock(&health, &approver, &first.records);
        health.event(&PoolEvent::ApprovalUpdated(first.records[0].clone()));
        pty.draw(menu.replace("cargo test", "cargo check").as_bytes());
        assert!(
            terminal_step(&mut approver, &mut pty, at(2))
                .records
                .is_empty()
        );
        // A different command appears before the intermediate one settles.
        pty.draw(menu.replace("cargo test", "cargo fmt").as_bytes());
        assert!(
            terminal_step(&mut approver, &mut pty, at(8))
                .records
                .is_empty()
        );
        let step = terminal_step(&mut approver, &mut pty, at(26));
        let (id, _) = step.judge.unwrap();
        pty.start_review_clock(&health, &approver, &step.records);
        health.review_stage(&id, ReviewStage::LookupStarted, at(30));
        for record in step.records {
            health.approval_context(&record, &approver);
            health.event(&PoolEvent::ApprovalUpdated(record));
        }
        health.review_stage(&id, ReviewStage::AnswerWritten, at(48));
        let mut final_record = approver.current_record().unwrap().clone();
        final_record.state = ApprovalState::Approved;
        health.event(&PoolEvent::ApprovalUpdated(final_record));
        drop(health);
        let a = store
            .report(vapor_store::local_health::Scope::default())
            .unwrap()
            .current
            .approvals;
        assert_eq!((a.auto, a.approved, a.withdrawn), (2, 1, 1));
        assert_eq!((a.queue_ms.count, a.queue_ms.p50), (1, Some(22)));
        assert_eq!(
            (a.request_to_write_ms.count, a.request_to_write_ms.p50),
            (1, Some(40))
        );
    }

    fn approval_screens() -> [(ProviderKind, &'static str, &'static str, &'static str); 3] {
        use vapor_vt::samples::*;
        let codex = "\x1b[2J\x1b[H  Would you like to run the following command?\r\n\r\n  Thread: /root/check\r\n\r\n  Environment: local\r\n\r\n  Reason: Run the test suite.\r\n\r\n  $ cargo test\r\n\r\n› 1. Yes, proceed (y)\r\n  2. No, and tell Codex what to do differently (esc)\r\n\r\n  Press enter to confirm or esc to cancel or o to open thread";
        [
            (
                ProviderKind::Claude,
                CLAUDE_COMMAND_APPROVAL,
                CLAUDE_WORKING,
                CLAUDE_IDLE,
            ),
            (ProviderKind::Codex, codex, CODEX_WORKING, CODEX_IDLE),
            (
                ProviderKind::Antigravity,
                ANTIGRAVITY_COMMAND_APPROVAL,
                ANTIGRAVITY_WORKING,
                ANTIGRAVITY_IDLE,
            ),
        ]
    }

    // spec[verify approval-request.reread]
    #[test]
    fn reread_progress_before_a_quick_follow_up_after_input() {
        use crate::approvals::{ApprovalMode, ApproverStep};
        let (mut pty, _reader, _written, pace) = idle_handoff_client();
        for (provider, menu, work, idle) in approval_screens() {
            pty.provider = provider;
            for status in [work, idle] {
                let start = Instant::now();
                let at = |ms| start + Duration::from_millis(ms);
                let mut approver =
                    Approver::new(ApprovalMode::Auto, SessionId("follow".into()), pace);
                pty.draw(menu.as_bytes());
                ScreenView::read(&pty).track_menu_input(&mut approver, 0);
                let mut first = terminal_step(&mut approver, &mut pty, start);
                approver.keep_selection(
                    start,
                    1_000,
                    MenuInput {
                        menu_start: 0,
                        before_display: 0,
                        current: 0,
                    },
                    &mut first,
                );
                assert!(first.judge.is_some());
                approver.input_before_display(at(3), 1);
                pty.draw(status.as_bytes());
                assert_eq!(
                    terminal_step(&mut approver, &mut pty, at(5)),
                    ApproverStep::default()
                );
                // Handling input and reporting status took four milliseconds.
                let wait = pty.approval_wait(&mut approver, at(9));
                assert_eq!(wait, Duration::from_millis(11));
                assert_eq!(pty.approval_wait(&mut approver, at(9)), POLL_INTERVAL);
                assert_eq!(approver.menu_input_start(), Some(0));
                let step = terminal_step(&mut approver, &mut pty, at(9) + wait);
                assert_eq!(step.records[0].state, ApprovalState::Answered);
                assert_eq!(approver.menu_input_start(), None);
                assert_eq!(pty.approval_wait(&mut approver, at(20)), POLL_INTERVAL);
                pty.draw(menu.as_bytes());
                ScreenView::read(&pty).track_menu_input(&mut approver, 1);
                assert_eq!(approver.menu_input_start(), Some(1));
                assert!(
                    terminal_step(&mut approver, &mut pty, at(22))
                        .judge
                        .is_some()
                );
            }
        }
    }

    // spec[verify approval-request.reread] spec[verify health.review.outcomes]
    #[test]
    fn confirmed_progress_between_identical_requests_requires_a_fresh_review() {
        use crate::approvals::{ApprovalMode, ApproverStep};
        let (mut pty, _reader, _written, pace) = idle_handoff_client();
        for (provider, menu, work, idle) in approval_screens() {
            pty.provider = provider;
            let mut approver = Approver::new(ApprovalMode::Auto, SessionId("again".into()), pace);
            let start = Instant::now();
            let at = |ms| start + Duration::from_millis(ms);
            pty.draw(idle.as_bytes());
            terminal_step(&mut approver, &mut pty, start);
            // Ordinary status updates do not schedule extra wakeups.
            assert_eq!(pty.approval_wait(&mut approver, start), POLL_INTERVAL);
            pty.draw(menu.as_bytes());
            let (id, prompt) = terminal_step(&mut approver, &mut pty, at(1)).judge.unwrap();
            assert!(approver.judged(&id, approves(&prompt), 1_000).is_none());
            assert!(
                terminal_step(&mut approver, &mut pty, at(21))
                    .keys
                    .is_some()
            );
            approver.key_written(at(21));
            pty.draw(work.as_bytes());
            assert_eq!(
                terminal_step(&mut approver, &mut pty, at(22)),
                ApproverStep::default()
            );
            let wait = pty.approval_wait(&mut approver, at(22));
            assert_eq!(wait, APPROVAL_REDRAW_SETTLE);
            let confirmed = terminal_step(&mut approver, &mut pty, at(22) + wait);
            assert_eq!(confirmed.records[0].state, ApprovalState::Approved);
            assert_eq!(confirmed.records[0].approval_id, id);
            pty.draw(menu.as_bytes());
            let next = terminal_step(&mut approver, &mut pty, at(39));
            assert_ne!(next.judge.unwrap().0, id);
            assert!(next.keys.is_none());
            assert_eq!(
                terminal_step(&mut approver, &mut pty, at(59)),
                ApproverStep::default()
            );
        }
    }

    // spec[verify approval-request.reread] spec[verify health.review.outcomes]
    #[test]
    fn a_complete_reply_seen_before_the_deadline_can_finish_its_reread() {
        use crate::approvals::ApproverStep;
        use vapor_vt::samples::{CLAUDE_IDLE, CLAUDE_WORKING};
        for reply in [CLAUDE_IDLE, CLAUDE_WORKING] {
            let (mut pty, _reader, _written, pace) = idle_handoff_client();
            let start = Instant::now();
            let mut approver = approved_sample(&mut pty, start, pace);
            let pressed = start + Duration::from_millis(20);
            let end = pressed + pace.answer_grace;
            let shown = end - Duration::from_millis(5);
            assert_eq!(
                terminal_step(&mut approver, &mut pty, pressed)
                    .keys
                    .unwrap(),
                b"\r"
            );
            approver.key_written(pressed);
            pty.draw(reply.as_bytes());
            for now in [shown, end] {
                assert_eq!(
                    terminal_step(&mut approver, &mut pty, now),
                    ApproverStep::default()
                );
            }
            let wait = pty.approval_wait(&mut approver, end);
            assert_eq!(end + wait, shown + APPROVAL_REDRAW_SETTLE);
            let done = terminal_step(&mut approver, &mut pty, end + wait);
            assert!(done.keys.is_none() && done.judge.is_none());
            assert_eq!(done.records.len(), 1);
            assert_eq!(done.records[0].state, ApprovalState::Approved);
            assert_eq!(
                terminal_step(&mut approver, &mut pty, end + wait),
                ApproverStep::default()
            );
        }
    }

    // spec[verify approval-request.reread] spec[verify health.review.outcomes]
    #[test]
    fn a_late_or_changing_reply_cannot_extend_the_answer_deadline() {
        use crate::approvals::ApproverStep;
        use vapor_vt::samples::{CLAUDE_COMMAND_APPROVAL, CLAUDE_IDLE, CLAUDE_WORKING};
        for flash in [false, true] {
            let (mut pty, _reader, _written, pace) = idle_handoff_client();
            let start = Instant::now();
            let mut approver = approved_sample(&mut pty, start, pace);
            let pressed = start + Duration::from_millis(20);
            let end = pressed + pace.answer_grace;
            assert_eq!(
                terminal_step(&mut approver, &mut pty, pressed)
                    .keys
                    .unwrap(),
                b"\r"
            );
            approver.key_written(pressed);
            if flash {
                pty.draw(CLAUDE_IDLE.as_bytes());
                assert_eq!(
                    terminal_step(&mut approver, &mut pty, end),
                    ApproverStep::default()
                );
            }
            pty.draw(CLAUDE_WORKING.as_bytes());
            let late = terminal_step(&mut approver, &mut pty, end + Duration::from_millis(1));
            assert!(late.keys.is_none() && late.judge.is_none());
            assert_eq!(late.records[0].state, ApprovalState::Escalated);
            pty.draw(CLAUDE_COMMAND_APPROVAL.as_bytes());
            assert_eq!(
                terminal_step(&mut approver, &mut pty, end + APPROVAL_REDRAW_SETTLE),
                ApproverStep::default()
            );
        }
    }

    // spec[verify approval-request.reread] spec[verify health.review.outcomes]
    #[test]
    fn the_next_command_can_confirm_an_on_time_reply_without_reusing_its_verdict() {
        use crate::approvals::ApproverStep;
        let (mut pty, _reader, _written, pace) = idle_handoff_client();
        let start = Instant::now();
        let mut approver = approved_sample(&mut pty, start, pace);
        let pressed = start + Duration::from_millis(20);
        assert_eq!(
            terminal_step(&mut approver, &mut pty, pressed)
                .keys
                .unwrap(),
            b"\r"
        );
        approver.key_written(pressed);
        let end = pressed + pace.answer_grace;
        let next = vapor_vt::samples::CLAUDE_COMMAND_APPROVAL.replace("vapor-ok", "other");
        pty.draw(next.as_bytes());
        assert_eq!(
            terminal_step(&mut approver, &mut pty, end),
            ApproverStep::default()
        );
        let done = terminal_step(&mut approver, &mut pty, end + APPROVAL_REDRAW_SETTLE);
        assert!(done.keys.is_none());
        assert_eq!(done.records[0].state, ApprovalState::Approved);
        assert_ne!(done.judge.unwrap().0, done.records[0].approval_id);
    }

    // spec[verify approval-request.reread] spec[verify health.review.outcomes]
    #[test]
    fn a_progress_wake_cannot_confirm_a_flash_or_spin_on_queued_output() {
        use crate::approvals::ApproverStep;
        use vapor_vt::samples::{CLAUDE_COMMAND_APPROVAL, CLAUDE_WORKING};
        let (mut pty, _reader, _written, pace) = idle_handoff_client();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut approver = approved_sample(&mut pty, start, pace);
        assert!(
            terminal_step(&mut approver, &mut pty, at(20))
                .keys
                .is_some()
        );
        approver.key_written(at(20));
        pty.draw(CLAUDE_WORKING.as_bytes());
        assert_eq!(
            terminal_step(&mut approver, &mut pty, at(30)),
            ApproverStep::default()
        );
        assert_eq!(
            pty.approval_wait(&mut approver, at(30)),
            APPROVAL_REDRAW_SETTLE
        );
        assert_eq!(
            terminal_step(&mut approver, &mut pty, at(44)),
            ApproverStep::default()
        );
        assert_eq!(pty.approval_wait(&mut approver, at(46)), Duration::ZERO);
        // Another frame is waiting. A due wake grants no credit for unseen time.
        pty.reads.fetch_add(1, Ordering::Release);
        assert_eq!(
            terminal_step(&mut approver, &mut pty, at(46)),
            ApproverStep::default()
        );
        assert_eq!(pty.approval_wait(&mut approver, at(46)), POLL_INTERVAL);
        pty.absorb(CLAUDE_COMMAND_APPROVAL.as_bytes(), false);
        assert_eq!(
            terminal_step(&mut approver, &mut pty, at(47)),
            ApproverStep::default()
        );
        assert_eq!(
            terminal_step(&mut approver, &mut pty, at(70)),
            ApproverStep::default()
        );
        assert!(approver.current_record().is_some());
    }

    // spec[verify approval-request.reread]
    #[test]
    fn synchronized_redraws_cannot_starve_an_unchanged_menu_or_its_confirmation() {
        // spec[verify health.review.outcomes]
        use crate::approvals::{ApprovalMode, ApproverStep};
        let (mut pty, _reader, _written, pace) = idle_handoff_client();
        for (provider, menu, work, idle) in approval_screens() {
            pty.provider = provider;
            for next in [work, idle] {
                let start = Instant::now();
                let at = |ms| start + Duration::from_millis(ms);
                let mut approver =
                    Approver::new(ApprovalMode::Auto, SessionId("busy".into()), pace);
                pty.draw(menu.as_bytes());
                let (id, prompt) = terminal_step(&mut approver, &mut pty, start).judge.unwrap();
                assert!(approver.judged(&id, approves(&prompt), 1_000).is_none());
                // Each frame takes 4 ms to draw. None lasts the entire settle window.
                let mut redraw = |approver: &mut Approver, ms, screen: &str| {
                    pty.draw(b"\x1b[?2026h\x1b[2J\x1b[H");
                    assert_eq!(
                        terminal_step(approver, &mut pty, at(ms)),
                        ApproverStep::default()
                    );
                    pty.draw(screen.as_bytes());
                    assert_eq!(
                        terminal_step(approver, &mut pty, at(ms + 3)),
                        ApproverStep::default()
                    );
                    pty.draw(b"\x1b[?2026l");
                    terminal_step(approver, &mut pty, at(ms + 4))
                };
                assert_eq!(redraw(&mut approver, 4, menu), ApproverStep::default());
                assert_eq!(redraw(&mut approver, 12, menu).keys, Some(&b"\r"[..]));
                approver.key_written(at(16));
                assert_eq!(redraw(&mut approver, 20, menu), ApproverStep::default());
                assert_eq!(redraw(&mut approver, 28, next), ApproverStep::default());
                assert_eq!(redraw(&mut approver, 36, next), ApproverStep::default());
                let step = redraw(&mut approver, 44, next);
                assert_eq!(step.records.len(), 1, "{provider:?}");
                assert_eq!(step.records[0].state, ApprovalState::Approved);
                assert_eq!(step.records[0].approval_id, id);
                assert!(step.keys.is_none() && step.judge.is_none());
            }
        }
    }

    // spec[verify approval-request.reread]
    #[test]
    fn a_redraw_cannot_hide_a_visible_change_before_it_started() {
        use crate::approvals::{ApprovalMode, ApproverStep};
        let (mut pty, _reader, _written, pace) = idle_handoff_client();
        for (provider, menu, _, _) in approval_screens() {
            pty.provider = provider;
            let start = Instant::now();
            let at = |ms| start + Duration::from_millis(ms);
            let mut approver = Approver::new(ApprovalMode::Auto, SessionId("gap".into()), pace);
            pty.draw(menu.as_bytes());
            let (id, prompt) = terminal_step(&mut approver, &mut pty, start).judge.unwrap();
            assert!(approver.judged(&id, approves(&prompt), 1_000).is_none());
            // The clear reached the display before the client began its update.
            pty.draw(b"\x1b[2J\x1b[H\x1b[?2026h");
            assert_eq!(
                terminal_step(&mut approver, &mut pty, at(19)),
                ApproverStep::default()
            );
            pty.draw(menu.as_bytes());
            pty.draw(b"\x1b[?2026l");
            assert_eq!(
                terminal_step(&mut approver, &mut pty, at(20)),
                ApproverStep::default()
            );
            assert_eq!(
                terminal_step(&mut approver, &mut pty, at(40)).keys,
                Some(&b"\r"[..])
            );
        }
    }

    // spec[verify approval-request.reread]
    #[test]
    fn a_hidden_clear_starts_the_gap_only_when_the_clear_is_visible() {
        use crate::approvals::{ApprovalMode, ApproverStep};
        let (mut pty, _reader, _written, pace) = idle_handoff_client();
        for (provider, menu, _, _) in approval_screens() {
            pty.provider = provider;
            let start = Instant::now();
            let at = |ms| start + Duration::from_millis(ms);
            let mut approver = Approver::new(ApprovalMode::Auto, SessionId("blank".into()), pace);
            pty.draw(menu.as_bytes());
            let (id, prompt) = terminal_step(&mut approver, &mut pty, start).judge.unwrap();
            pty.draw(b"\x1b[?2026h\x1b[2J\x1b[H");
            assert_eq!(
                terminal_step(&mut approver, &mut pty, at(10)),
                ApproverStep::default()
            );
            pty.draw(b"\x1b[?2026l");
            assert_eq!(
                terminal_step(&mut approver, &mut pty, at(260)),
                ApproverStep::default()
            );
            assert!(approver.judged(&id, approves(&prompt), 1_000).is_none());
            pty.draw(menu.as_bytes());
            assert_eq!(
                terminal_step(&mut approver, &mut pty, at(261)),
                ApproverStep::default()
            );
            assert_eq!(
                terminal_step(&mut approver, &mut pty, at(281)).keys,
                Some(&b"\r"[..])
            );
        }
    }

    fn different_menu(menu: &str) -> String {
        menu.replace(vapor_vt::samples::APPROVAL_COMMAND, "cargo check")
            .replace("  $ cargo test", "  $ cargo check")
            .replace("   ls\r", "   cargo check\r")
    }

    // spec[verify approval-request.reread] spec[verify health.review.outcomes]
    #[test]
    fn unconfirmed_progress_keeps_input_on_a_settling_menu() {
        use crate::approvals::ApprovalMode;
        use vapor_vt::samples::{
            APPROVAL_COMMAND, CLAUDE_COMMAND_APPROVAL, CLAUDE_IDLE, CLAUDE_WORKING,
        };

        let (mut pty, _reader, _, pace) = idle_handoff_client();
        let prefix = format!("echo {}", "a".repeat(87));
        let first = CLAUDE_COMMAND_APPROVAL.replace(APPROVAL_COMMAND, &format!("{prefix}xx"));
        let wrapped =
            CLAUDE_COMMAND_APPROVAL.replace(APPROVAL_COMMAND, &format!("{prefix}\r\n xx"));
        let different = different_menu(CLAUDE_COMMAND_APPROVAL);
        for status in [CLAUDE_IDLE, CLAUDE_WORKING] {
            for gap in [0, 200] {
                for (last, same) in [(&first, true), (&wrapped, false), (&different, false)] {
                    let mut approver =
                        Approver::new(ApprovalMode::Auto, SessionId("redraw".into()), pace);
                    let start = Instant::now();
                    let at = |ms| start + Duration::from_millis(ms);
                    pty.draw(CLAUDE_COMMAND_APPROVAL.as_bytes());
                    assert!(
                        terminal_step(&mut approver, &mut pty, start)
                            .judge
                            .is_some()
                    );
                    approver.displaced(1_000).unwrap();

                    pty.draw(first.as_bytes());
                    ScreenView::read(&pty).track_menu_input(&mut approver, 0);
                    let mut step = terminal_step(&mut approver, &mut pty, at(30));
                    let input = |menu_start, generation| MenuInput {
                        menu_start,
                        before_display: generation,
                        current: generation,
                    };
                    approver.keep_selection(at(30), 1_000, input(0, 0), &mut step);
                    assert!(step.records.is_empty());

                    // A key reaches the child, then the status flashes for one millisecond.
                    if gap > 0 {
                        pty.draw(b"\x1b[2J\x1b[H");
                        for ms in [31, 31 + gap] {
                            assert!(
                                terminal_step(&mut approver, &mut pty, at(ms))
                                    .records
                                    .is_empty()
                            );
                        }
                    }
                    let at = |ms| at(ms + gap);
                    pty.draw(status.as_bytes());
                    let view = ScreenView::read(&pty);
                    view.track_menu_input(&mut approver, 1);
                    let menu_start = approver.menu_input_start().unwrap_or(1);
                    assert!(matches!(
                        pty.approval_frame(&view, at(32)),
                        ApprovalFrame::SettlingProgress(Duration::ZERO)
                    ));
                    approver.input_before_display(at(32), 1);
                    assert_eq!(
                        terminal_step(&mut approver, &mut pty, at(32)),
                        crate::approvals::ApproverStep::default()
                    );
                    pty.draw(last.as_bytes());
                    for ms in [33, 48, 64] {
                        approver.input_before_display(at(ms), 1);
                        let mut step = terminal_step(&mut approver, &mut pty, at(ms));
                        approver.keep_selection(at(ms), 1_000, input(menu_start, 1), &mut step);
                        assert!(step.judge.is_none() && step.keys.is_none());
                    }
                    pty.draw(status.as_bytes());
                    terminal_step(&mut approver, &mut pty, at(72));
                    let done = terminal_step(&mut approver, &mut pty, at(87));
                    assert_eq!(done.records.len(), 1);
                    assert_eq!(
                        done.records[0].state,
                        if same && gap == 0 {
                            ApprovalState::Answered
                        } else {
                            ApprovalState::Withdrawn
                        }
                    );
                    assert_eq!(approver.menu_input_start(), None);
                }
            }
        }
    }

    // spec[verify approval-request.reread]
    #[test]
    fn a_status_counter_cannot_starve_a_stable_replacement() {
        use crate::approvals::{ApprovalMode, ApproverStep};
        let (mut pty, _reader, _written, pace) = idle_handoff_client();
        for (provider, menu, _, _) in approval_screens() {
            pty.provider = provider;
            let start = Instant::now();
            let at = |ms| start + Duration::from_millis(ms);
            let mut approver = Approver::new(ApprovalMode::Auto, SessionId("counter".into()), pace);
            pty.draw(menu.as_bytes());
            let (id, prompt) = terminal_step(&mut approver, &mut pty, start).judge.unwrap();
            assert!(approver.judged(&id, approves(&prompt), 1_000).is_none());
            assert_eq!(
                terminal_step(&mut approver, &mut pty, at(20)).keys,
                Some(&b"\r"[..])
            );
            approver.key_written(at(20));
            let other = different_menu(menu).replacen("\x1b[H", "\x1b[H\r\n", 1);
            pty.draw(other.as_bytes());
            let shown = ScreenView::read(&pty).approval.unwrap();
            assert_eq!(shown.summary, "cargo check");
            let mut keys = 0;
            for ms in (30..=80).step_by(5) {
                pty.draw(format!("\x1b[1;95H{}", ms / 5 % 10).as_bytes());
                assert_eq!(ScreenView::read(&pty).approval.as_ref(), Some(&shown));
                let step = terminal_step(&mut approver, &mut pty, at(ms));
                if ms < 45 {
                    assert_eq!(step, ApproverStep::default());
                } else if ms == 45 {
                    assert_eq!(step.records[0].state, ApprovalState::Approved);
                    let (next, question) = step.judge.unwrap();
                    assert_ne!(next, id);
                    assert!(approver.judged(&next, approves(&question), 1_000).is_none());
                }
                if let Some(key) = step.keys {
                    assert_eq!(key, b"\r");
                    keys += 1;
                    approver.key_written(at(ms));
                }
            }
            assert_eq!(keys, 1);
        }
    }

    // spec[verify approval-request.once-only]
    #[test]
    fn a_fleeting_second_menu_cannot_confirm_an_answer_or_restore_a_verdict() {
        use crate::approvals::{ApprovalMode, ApproverStep};
        let (mut pty, _reader, _written, pace) = idle_handoff_client();
        for (provider, menu, _, _) in approval_screens() {
            pty.provider = provider;
            let other = different_menu(menu);
            for written in [false, true] {
                let start = Instant::now();
                let at = |ms| start + Duration::from_millis(ms);
                let mut approver =
                    Approver::new(ApprovalMode::Auto, SessionId("competing".into()), pace);
                pty.draw(menu.as_bytes());
                let (id, prompt) = terminal_step(&mut approver, &mut pty, start).judge.unwrap();
                assert!(approver.judged(&id, approves(&prompt), 1000).is_none());
                if written {
                    assert_eq!(
                        terminal_step(&mut approver, &mut pty, at(20)).keys,
                        Some(&b"\r"[..])
                    );
                    approver.key_written(at(20));
                }
                pty.draw(other.as_bytes());
                assert_eq!(
                    terminal_step(&mut approver, &mut pty, at(30)),
                    ApproverStep::default()
                );
                pty.draw(menu.as_bytes());
                for ms in [31, 51, 70] {
                    let step = terminal_step(&mut approver, &mut pty, at(ms));
                    assert!(step.keys.is_none() && step.judge.is_none());
                    assert!(
                        !step
                            .records
                            .iter()
                            .any(|r| r.state == ApprovalState::Approved)
                    );
                }
                assert_eq!(approver.current_record().unwrap().approval_id, id);
                assert_eq!(approver.waiting_on_person().is_some(), !written);
                pty.draw(other.as_bytes());
                assert_eq!(
                    terminal_step(&mut approver, &mut pty, at(80)),
                    ApproverStep::default()
                );
                let next = terminal_step(&mut approver, &mut pty, at(100));
                assert_eq!(
                    next.records[0].state,
                    if written {
                        ApprovalState::Approved
                    } else {
                        ApprovalState::Withdrawn
                    }
                );
                assert_ne!(next.judge.unwrap().0, id);
            }
        }
    }

    // spec[verify approval-request.reread]
    #[test]
    fn a_queued_or_coalesced_clear_cannot_lose_control_of_a_menu() {
        use crate::approvals::{ApprovalMode, ApproverStep};

        let (mut pty, _reader, _written, pace) = idle_handoff_client();
        let (provider, full, work, idle) = approval_screens()[1];
        pty.provider = provider;
        let clipped = full.replace("› 1.", "  [… 3 lines] ⌃g view all\r\n› 1.");
        let clip = format!("\x1b[?2026h{clipped}\x1b[?2026l");
        let clear = "\x1b[?2026h\x1b[2J\x1b[H\x1b[?2026l";
        for joined in [false, true] {
            for status in [idle, work] {
                for key in [true, false] {
                    let mut approver =
                        Approver::new(ApprovalMode::Auto, SessionId("queued".into()), pace);
                    let start = Instant::now();
                    let at = |ms| start + Duration::from_millis(ms);
                    // The client clears the request before supervision can
                    // use it. The reader may deliver both writes together.
                    if joined {
                        pty.draw(format!("{clip}{clear}").as_bytes());
                    } else {
                        pty.reads.fetch_add(2, Ordering::Release);
                        pty.absorb(clip.as_bytes(), false);
                        assert!(!pty.output_current());
                        let view = ScreenView::read(&pty);
                        view.track_menu_input(&mut approver, 0);
                        assert!(view.approval.unwrap().display_limit().is_some());
                        assert_eq!(
                            terminal_step(&mut approver, &mut pty, start),
                            ApproverStep::default()
                        );
                        pty.absorb(clear.as_bytes(), false);
                    }
                    assert!(pty.output_current());
                    ScreenView::read(&pty).track_menu_input(&mut approver, 0);
                    assert_eq!(
                        terminal_step(&mut approver, &mut pty, at(1)),
                        ApproverStep::default()
                    );
                    if !key {
                        approver.apply_session_policy(true, true, 1_000);
                    }
                    terminal_step(&mut approver, &mut pty, at(280));
                    pty.draw(status.as_bytes());
                    let generation = u64::from(key);
                    ScreenView::read(&pty).track_menu_input(&mut approver, generation);
                    let menu_start = approver.menu_input_start().unwrap_or(generation);
                    assert_eq!(
                        terminal_step(&mut approver, &mut pty, at(290)),
                        ApproverStep::default()
                    );
                    pty.draw(full.as_bytes());
                    for ms in [292, 307, 325] {
                        let mut step = terminal_step(&mut approver, &mut pty, at(ms));
                        approver.keep_selection(
                            at(ms),
                            1_000,
                            MenuInput {
                                menu_start,
                                before_display: generation,
                                current: generation,
                            },
                            &mut step,
                        );
                        assert!(
                            step.judge.is_none() && step.keys.is_none(),
                            "joined={joined} key={key}"
                        );
                    }
                    assert!(approver.waiting_on_person().is_some());
                    pty.draw(status.as_bytes());
                    for ms in [340, 355] {
                        terminal_step(&mut approver, &mut pty, at(ms));
                    }
                    assert!(!approver.tracks_menu_input());
                    pty.draw(full.as_bytes());
                    assert!(
                        terminal_step(&mut approver, &mut pty, at(360))
                            .judge
                            .is_some()
                    );
                }
            }
        }
    }

    // spec[verify approval-request.reread]
    #[test]
    fn a_queued_frame_cannot_confirm_enter_by_showing_a_different_menu() {
        use crate::approvals::{ApprovalMode, ApproverStep};
        let (mut pty, _reader, _written, pace) = idle_handoff_client();
        for (provider, menu, _, _) in approval_screens() {
            pty.provider = provider;
            let changed = different_menu(menu);
            assert_ne!(changed, menu);
            let start = Instant::now();
            let at = |ms| start + Duration::from_millis(ms);
            let mut approver = Approver::new(ApprovalMode::Auto, SessionId("queued".into()), pace);
            pty.draw(menu.as_bytes());
            let (id, prompt) = terminal_step(&mut approver, &mut pty, start).judge.unwrap();
            assert!(approver.judged(&id, approves(&prompt), 1_000).is_none());
            assert_eq!(
                terminal_step(&mut approver, &mut pty, at(20)).keys,
                Some(&b"\r"[..])
            );
            approver.key_written(at(20));

            // Two writes have already completed. Only the first is displayed.
            pty.reads.fetch_add(2, Ordering::Release);
            pty.absorb(changed.as_bytes(), false);
            assert!(!pty.output_current());
            assert_eq!(
                ScreenView::read(&pty).approval.unwrap().summary,
                "cargo check"
            );
            assert_eq!(
                terminal_step(&mut approver, &mut pty, at(30)),
                ApproverStep::default()
            );
            pty.absorb(menu.as_bytes(), false);
            assert!(pty.output_current());
            for ms in [31, 51] {
                assert_eq!(
                    terminal_step(&mut approver, &mut pty, at(ms)),
                    ApproverStep::default()
                );
            }
            assert_eq!(approver.current_record().unwrap().approval_id, id);
        }
    }

    // spec[verify health.review.outcomes]
    #[test]
    fn split_controls_do_not_starve_an_unchanged_work_screen() {
        use crate::approvals::ApproverStep;
        use vapor_vt::samples::CLAUDE_WORKING;
        let (mut pty, _reader, _written, pace) = idle_handoff_client();
        for (open, close, queued) in [
            ("\x1b[", "0m", false),
            ("\x1b[?2026h", "\x1b[?2026l", false),
            ("\x1b[0m", "\x1b[0m", true),
        ] {
            let start = Instant::now();
            let at = |ms| start + Duration::from_millis(ms);
            let mut approver = approved_sample(&mut pty, start, pace);
            assert_eq!(
                terminal_step(&mut approver, &mut pty, at(20)).keys,
                Some(&b"\r"[..])
            );
            approver.key_written(at(20));
            pty.draw(CLAUDE_WORKING.as_bytes());
            assert_eq!(
                terminal_step(&mut approver, &mut pty, at(30)),
                ApproverStep::default()
            );
            for ms in [40, 50] {
                if queued {
                    pty.reads.fetch_add(1, Ordering::Release);
                }
                pty.draw(open.as_bytes());
                assert_eq!(
                    terminal_step(&mut approver, &mut pty, at(ms - 1)),
                    ApproverStep::default()
                );
                if queued {
                    pty.absorb(close.as_bytes(), false);
                } else {
                    pty.draw(close.as_bytes());
                }
                let step = terminal_step(&mut approver, &mut pty, at(ms));
                if ms == 40 {
                    assert_eq!(step, ApproverStep::default());
                } else {
                    assert_eq!(step.records.len(), 1);
                    assert_eq!(step.records[0].state, ApprovalState::Approved);
                }
            }
        }
    }

    // spec[verify approval-request.reread]
    #[test]
    fn hidden_work_cannot_confirm_an_answer_or_start_an_identical_review() {
        use crate::approvals::{ApprovalMode, ApproverStep};
        let (mut pty, _reader, _written, pace) = idle_handoff_client();
        for (provider, menu, work, idle) in approval_screens() {
            pty.provider = provider;
            for background in [work, idle] {
                let start = Instant::now();
                let at = |ms| start + Duration::from_millis(ms);
                let mut approver =
                    Approver::new(ApprovalMode::Auto, SessionId("hidden".into()), pace);
                pty.draw(menu.as_bytes());
                let open = terminal_step(&mut approver, &mut pty, start);
                let (id, prompt) = open.judge.unwrap();
                assert!(approver.judged(&id, approves(&prompt), 1_000).is_none());
                assert_eq!(
                    terminal_step(&mut approver, &mut pty, at(20)).keys,
                    Some(&b"\r"[..])
                );
                approver.key_written(at(20));

                // Synchronized output changed the grid at 60 but kept
                // the background hidden until the closing sequence at 90.
                pty.draw(format!("\x1b[?2026h{background}").as_bytes());
                assert!(!pty.screen.frame_complete());
                assert_eq!(
                    terminal_step(&mut approver, &mut pty, at(60)),
                    ApproverStep::default()
                );
                pty.draw(b"\x1b[?2026l");
                assert!(pty.screen.frame_complete());
                assert_eq!(
                    terminal_step(&mut approver, &mut pty, at(90)),
                    ApproverStep::default(),
                    "{provider:?}"
                );
                pty.draw(menu.as_bytes());
                for ms in [91, 111] {
                    assert_eq!(
                        terminal_step(&mut approver, &mut pty, at(ms)),
                        ApproverStep::default()
                    );
                }
                assert_eq!(approver.current_record().unwrap().approval_id, id);
                pty.draw(background.as_bytes());
                assert_eq!(
                    terminal_step(&mut approver, &mut pty, at(120)),
                    ApproverStep::default()
                );
                let moved = terminal_step(&mut approver, &mut pty, at(140));
                assert_eq!(moved.records.len(), 1);
                assert_eq!(moved.records[0].state, ApprovalState::Approved);
            }
        }
    }

    // spec[verify approval-request.reread]
    #[test]
    fn split_menu_redraws_keep_one_review_until_a_settled_work_frame() {
        use crate::approvals::{ApprovalMode, ApproverStep};
        let (mut pty, _reader, written, pace) = idle_handoff_client();
        for (provider, menu, work, _) in approval_screens() {
            pty.provider = provider;
            let mut approver = Approver::new(ApprovalMode::Auto, SessionId("redraw".into()), pace);
            let start = Instant::now();
            let at = |ms| start + Duration::from_millis(ms);
            pty.draw(menu.as_bytes());
            let open = terminal_step(&mut approver, &mut pty, start);
            let (id, prompt) = open.judge.expect("readable permission request");
            let (_, live) = approver.watch_judgment(&id).unwrap();
            for (i, split) in [7, 9, 16, 23].into_iter().enumerate() {
                let ms = 10 * (i as u64 + 1);
                let (left, right) = menu.as_bytes().split_at(split);
                pty.draw(left);
                assert!(ScreenView::read(&pty).approval.is_none());
                assert_eq!(
                    terminal_step(&mut approver, &mut pty, at(ms)),
                    ApproverStep::default()
                );
                assert!(live());
                pty.draw(right);
                assert_eq!(
                    terminal_step(&mut approver, &mut pty, at(ms + 1)),
                    ApproverStep::default()
                );
            }
            assert!(approver.judged(&id, approves(&prompt), 1_000).is_none());
            assert!(!live());
            let answer = terminal_step(&mut approver, &mut pty, at(60));
            assert_eq!(answer.keys, Some(&b"\r"[..]));
            approver.key_written(at(60));
            // A glimpse of the background under the same menu cannot
            // confirm the answer or authorize a second submission.
            pty.draw(work.as_bytes());
            assert_eq!(
                terminal_step(&mut approver, &mut pty, at(61)),
                ApproverStep::default()
            );
            pty.draw(menu.as_bytes());
            assert_eq!(
                terminal_step(&mut approver, &mut pty, at(63)),
                ApproverStep::default()
            );
            pty.draw(work.as_bytes());
            assert_eq!(
                terminal_step(&mut approver, &mut pty, at(75)),
                ApproverStep::default()
            );
            let progress = terminal_step(&mut approver, &mut pty, at(95));
            assert_eq!(progress.records.len(), 1, "{provider:?}");
            assert_eq!(progress.records[0].state, ApprovalState::Approved);
            pty.draw(menu.as_bytes());
            let next = terminal_step(&mut approver, &mut pty, at(100));
            assert_ne!(next.judge.unwrap().0, id);
            assert!(next.keys.is_none());
        }
        assert_eq!(written.text(), "");
    }

    // spec[verify approval-request.reread]
    #[test]
    fn launch_questions_retire_a_review_even_when_the_client_never_redraws_again() {
        use vapor_vt::samples::{CLAUDE_ACCOUNT_COPY_QUESTION, CLAUDE_FOLDER_QUESTION};
        let (mut pty, _reader, written, pace) = idle_handoff_client();
        for dialog in [CLAUDE_ACCOUNT_COPY_QUESTION, CLAUDE_FOLDER_QUESTION] {
            let at = Instant::now();
            let mut approver = approved_sample(&mut pty, at, pace);
            pty.draw(dialog.as_bytes());
            let end = terminal_step(&mut approver, &mut pty, at + Duration::from_millis(10));
            assert!(end.keys.is_none());
            assert_eq!(end.records.len(), 1);
            assert_eq!(end.records[0].state, ApprovalState::Withdrawn);
            assert!(!approver.engaged());
        }
        assert_eq!(written.text(), "");
    }

    #[test]
    fn an_empty_redraw_before_the_approval_write_keeps_one_answer() {
        // spec[verify approval-request.reread]
        let (mut pty, reader, written, _) = idle_handoff_client();
        let start = Instant::now();
        let mut approver = approved_sample(&mut pty, start, Pace::default().faster(5));
        let request = ScreenView::read(&pty).approval.unwrap();
        let router = InputRouter::new(Arc::clone(&pty.writer));
        let selection = router.selection();
        for frame in 1..=3 {
            let when = start + Duration::from_millis(frame * 50);
            assert_eq!(ScreenView::read(&pty).approval.as_ref(), Some(&request));
            let step = sample_step(&mut approver, &pty, when);
            assert!(step.records.is_empty() && step.judge.is_none());
            if frame == 3 {
                assert!(step.keys.is_none());
                break;
            }
            assert_eq!(step.keys, Some(&b"\r"[..]));
            pty.send_approval_key(
                step.keys.unwrap(),
                || {
                    assert!(pty.writer.try_lock().is_err());
                    if frame == 1 {
                        reader
                            .send(PtyEvent::Output(b"\x1b[?2026h\x1b[?2026l".to_vec()))
                            .unwrap();
                    }
                    selection.current()
                },
                &mut approver,
            );
            assert_eq!(written.text(), if frame == 1 { "" } else { "\r" });
            assert!(pty.drain_before_key(&mut io::sink(), false).unwrap());
        }
        let done = approver.client_exited(1_001, LastScreen::Prompt).unwrap();
        assert_eq!(done.state, ApprovalState::Approved);
    }

    #[test]
    fn menu_input_after_reading_the_choice_stops_the_write() {
        // spec[verify approval-request.reread]
        let (pty, _reader, written, _) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&pty.writer));
        for (input, person) in [
            (&b"\x1b[15;6R"[..], false),
            (b"\x1b[?25;1$y\x1b[?1;2c\x1b[I\x1b[?3u", false),
            (b"\x1b[A", true),
            (b"\x1bOB", true),
            (b"\x1b[<0;9;8M", true),
            (b"\x1b[I\x1b[<65;9;8M", true),
        ] {
            let observed = router.selection();
            router.forward(input);
            let sent = pty.send_keys_if(b"\r", || observed.current()).unwrap();
            assert_eq!(sent, !person, "input {input:?}");
            assert_eq!(written.text().ends_with('\r'), sent);
        }
    }

    #[test]
    fn menu_input_during_a_copy_question_takes_precedence_over_the_first_reading() {
        let (mut pty, _reader, written, pace) = idle_handoff_client();
        let now = Instant::now();
        let router = InputRouter::new(Arc::clone(&pty.writer));
        let selection = router.selection();
        pty.copier = AccountCopier::new(true, Some("user@example.com".into()), now, pace);
        pty.login_lookup = None;
        let question = AccountCopyQuestion {
            stage: vapor_vt::AccountCopyStage::OtherAccount,
            login: "user@example.com".into(),
            selected: 2,
            accept: 2,
            choice_count: 3,
        };
        router.forward(b"\x1b[<0;9;8M");
        pty.answer_copy(now, Some(&question), Some(selection));
        pty.answer_copy(
            now + Duration::from_secs(1),
            Some(&question),
            Some(selection),
        );
        assert_eq!(written.text(), "\x1b[<0;9;8M");
        assert!(pty.copier.left_to_person().is_some());
    }

    #[test]
    fn menu_input_withheld_enter_cannot_start_or_confirm_a_copy() {
        use vapor_vt::AccountCopyStage::{ConfirmCopy, OtherAccount};

        for refuse in [OtherAccount, ConfirmCopy] {
            let (mut pty, reader, written, pace) = idle_handoff_client();
            let mut now = Instant::now();
            pty.copier = AccountCopier::new(true, Some("user@example.com".into()), now, pace);
            pty.login_lookup = None;
            for (stage, accept, choice_count) in [(OtherAccount, 2, 3), (ConfirmCopy, 0, 2)] {
                let question = AccountCopyQuestion {
                    stage,
                    login: "user@example.com".into(),
                    selected: accept,
                    accept,
                    choice_count,
                };
                pty.answer_copy(now, Some(&question), None);
                if stage == refuse {
                    reader.reads.fetch_add(1, Ordering::Release);
                }
                now += Duration::from_secs(1);
                pty.answer_copy(now, Some(&question), None);
                if stage == refuse {
                    pty.absorbed_reads += 1;
                }
            }
            assert!(pty.copier.copied_at().is_none(), "refused {refuse:?}");
            assert_eq!(
                written.text(),
                if refuse == OtherAccount { "" } else { "\r" }
            );
        }
    }

    #[test]
    fn a_stale_frame_cannot_clear_a_new_keyboard_draft() {
        let output: SharedPtyWriter = Arc::new(Mutex::new(Box::new(std::io::sink())));
        let router = InputRouter::new(output);
        router.forward(b"previous");
        let seen = router.input_generation();
        router.forward(b"\rnew draft");
        router.forget_draft_at(seen);
        assert!(router.has_draft());
        router.forget_draft_at(router.input_generation());
        assert!(!router.has_draft());
    }

    #[test]
    fn progress_while_the_replacement_asks_for_capabilities_keeps_the_original() {
        // spec[verify session.rotation.at-limit]
        struct Reply(Option<Box<dyn FnOnce() + Send>>);
        impl Write for Reply {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if let Some(progress) = self.0.take() {
                    assert_eq!(bytes, CAPABILITY_REPLY.as_bytes());
                    progress();
                }
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        for progress in [
            "none",
            "before enqueue",
            "end of output",
            "host input",
            "host input before detection",
            "screen",
            "transcript",
            "Antigravity transcript",
            "native working",
            "native question",
            "native cycle",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (mut active, original, written, pace) = idle_handoff_client();
            let agy = progress == "Antigravity transcript";
            let path = if agy {
                let profile = dir.path().join(".gemini/antigravity-cli");
                let id = "11111111-2222-4333-8444-000000000005";
                let logs = profile
                    .join("brain")
                    .join(id)
                    .join(".system_generated/logs");
                fs::create_dir_all(&logs).unwrap();
                active.account.config_dir = Some(profile.to_string_lossy().into_owned());
                active.provider = ProviderKind::Antigravity;
                active.account.provider = active.provider;
                active.native_id = Some(id.into());
                active.draw(vapor_vt::samples::ANTIGRAVITY_USAGE_LIMIT.as_bytes());
                logs.join("transcript.jsonl")
            } else {
                active.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
                dir.path().join("original")
            };
            fs::write(&path, "{}\n").unwrap();
            let failures = FailureReader::new(&active, dir.path().to_str().unwrap());
            let source_path = agy.then(|| failures.active_path()).flatten();
            let mark = if agy {
                source_path
                    .as_deref()
                    .map(|p| stage::capture_watermark(p).unwrap())
            } else {
                Some(stage::capture_watermark(&path).unwrap())
            };
            let (mut rep, next, _, _) = idle_handoff_client();
            rep.account.id = AccountId("claude:next".into());
            let replied = Arc::new(AtomicBool::new(false));
            let seen = Arc::clone(&replied);
            let redraw = original.clone();
            let router = InputRouter::new(Arc::clone(&active.writer));
            let input = Arc::clone(&router.input);
            // Hold the reader's completed chunk until after the routing decision.
            let (keys, queued) = mpsc::channel();
            if progress == "host input before detection" {
                keys.send(input.observe(b"draft".as_slice())).unwrap();
            }
            rep.writer = Arc::new(Mutex::new(Box::new(Reply(Some(Box::new(move || {
                seen.store(true, Ordering::Relaxed);
                if progress == "host input" {
                    keys.send(input.observe(b"draft".as_slice())).unwrap();
                }
                if progress == "before enqueue" {
                    redraw.reads.fetch_add(1, Ordering::Release);
                }
                if progress == "end of output" {
                    redraw.send(PtyEvent::Eof).unwrap();
                } else if progress == "native working" {
                    redraw
                        .send(PtyEvent::Output(b"\x1b]7501;state=working\x07".to_vec()))
                        .unwrap();
                } else if progress == "native question" {
                    redraw
                        .send(PtyEvent::Output(
                            b"\x1b]7501;state=blocked:kind=question\x07".to_vec(),
                        ))
                        .unwrap();
                } else if progress == "native cycle" {
                    redraw
                        .send(PtyEvent::Output(
                            b"\x1b]7501;state=working\x07\x1b]7501;state=idle\x07".to_vec(),
                        ))
                        .unwrap();
                } else if progress == "screen" {
                    redraw
                        .send(PtyEvent::Output(
                            vapor_vt::samples::CLAUDE_WORKING.as_bytes().to_vec(),
                        ))
                        .unwrap();
                } else if progress == "transcript" {
                    fs::write(&path, "recovered").unwrap();
                } else if agy {
                    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
                    writeln!(file, "{}", serde_json::json!({"type":"GENERIC", "source":"MODEL", "status":"DONE", "content":"another edit"})).unwrap();
                }
            }))))));
            next.send(PtyEvent::Output(b"\x1b]7501;?\x07".to_vec()))
                .unwrap();
            let mut config = RunnerConfig::new(active.provider, dir.path().to_str().unwrap());
            config.handoff_dir = dir.path().join("handoffs");
            config.pace = pace;
            let lease = |key, account_id| vapor_proto::Lease {
                token: LeaseToken(key),
                session_id: config.session_id.clone(),
                host_id: vapor_proto::HostId("fixture".into()),
                account_id,
                provider: if key == 1 {
                    active.provider
                } else {
                    rep.provider
                },
                tier: ModelTier::Frontier,
                acquired_at_secs: 1,
                expires_at_secs: 300,
            };
            let mut rotation = InPlaceRotation::new(Some(lease(1, active.account.id.clone())));
            let _ = rotation.step(RotationInput::LimitDetected {
                now_secs: 2,
                watermark: mark.clone(),
                reason: "limit".into(),
            });
            let _ = rotation.step(RotationInput::ReplacementLeased {
                now_secs: 3,
                lease: lease(2, rep.account.id.clone()),
                handoff: vapor_proto::HandoffBundle {
                    handoff_id: "fixture".into(),
                    session_id: config.session_id.clone(),
                    cwd: config.cwd.clone(),
                    source_provider: active.provider,
                    target_provider: rep.provider,
                    source_account: active.account.id.clone(),
                    target_account: rep.account.id.clone(),
                    active_prompt: None,
                    recent_turns: vec![],
                    last_final_answer_index: None,
                    background_note: None,
                    redacted_screen_tail: String::new(),
                    staged_transcript_path: None,
                    watermark: if agy { None } else { mark },
                    continuation_prompt: String::new(),
                },
            });
            let (effects, _) = rotation.step(RotationInput::ReplacementAdmitted { now_secs: 4 });
            let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
            let mut receipts = Vec::new();
            let before = active.account.id.clone();
            let mut host = Vec::new();
            let mut last_status = None;
            let (outcome, ..) = runner
                .drive_rotation_effects(
                    effects,
                    &mut rotation,
                    &mut active,
                    &mut Some(rep),
                    &mut host,
                    &mut last_status,
                    &mut receipts,
                    &router,
                    WalkEvidence {
                        forward: None,
                        source: stage::HandoffSource {
                            path: source_path.as_deref(),
                            action: stage::HandoffAction::Resume,
                            previous: None,
                        },
                        warning: false,
                        failure_id: None,
                        reader: &failures,
                        input_at_detection: router.input_generation(),
                    },
                )
                .unwrap();
            assert!(replied.load(Ordering::Relaxed));
            if progress.starts_with("host input") {
                router.forward_observed(queued.try_recv().unwrap());
                assert_eq!(written.text(), "draft");
                assert!(router.has_draft());
                assert_eq!(router.enters(), 0);
            }
            if progress == "none" {
                assert!(outcome == WalkOutcome::Committed);
                assert_eq!(rotation.swap_epoch(), SwapEpoch(1));
                assert_eq!(receipts.len(), 1);
                continue;
            }
            assert!(outcome == WalkOutcome::Withdrawn, "{progress}");
            // The caller reports the exit code. The switch must not first
            // announce a recovery or a working terminal after output ended.
            if progress == "end of output" {
                assert!(active.eof_seen);
                assert_eq!(last_status, None);
                assert!(host.is_empty());
            } else if matches!(
                progress,
                "transcript"
                    | "Antigravity transcript"
                    | "before enqueue"
                    | "host input"
                    | "host input before detection"
            ) {
                assert!(
                    !String::from_utf8_lossy(&host).contains("recovered"),
                    "{progress}"
                );
                assert_ne!(
                    last_status,
                    Some(TerminalNotice::Status(ProgramStatus::Working)),
                    "{progress}"
                );
            } else {
                assert_eq!(
                    last_status,
                    Some(TerminalNotice::Status(ProgramStatus::Working)),
                    "{progress}"
                );
            }
            if progress.starts_with("native") {
                assert!(is_limit_state(ScreenView::read(&active).classification).is_none());
                assert!(
                    active
                        .step_to_limit_wait(&router, router.input_generation())
                        .unwrap()
                        .is_none()
                );
                active.draw(b"\x1b]7501;state=idle\x07");
                assert!(is_limit_state(ScreenView::read(&active).classification).is_none());
                active.draw(vapor_vt::samples::CLAUDE_WORKING.as_bytes());
                active.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
                assert!(is_limit_state(ScreenView::read(&active).classification).is_some());
            }
            assert_eq!(active.account.id, before);
            assert!(receipts.is_empty());
            assert_eq!(rotation.swap_epoch(), SwapEpoch(0));
            assert!(Arc::ptr_eq(&router.target.lock().unwrap(), &active.writer));
        }
    }

    #[test]
    fn claude_limit_dialog_with_native_dialog_open_rotates_and_steps_to_wait() {
        // spec[verify session.rotation.at-limit]
        // Claude Code emits `OSC 7501 state=blocked:app=claude-code:msg=dialog open`
        // (base64 `ZGlhbG9nIG9wZW4=`) when its modal limit dialog is visible.
        const DIALOG_OPEN: &[u8] =
            b"\x1b]7501;state=blocked:app=claude-code:msg=ZGlhbG9nIG9wZW4=\x07";
        const WORKING: &[u8] = b"\x1b]7501;state=working:app=claude-code\x07";

        for order in ["after_in_same_chunk", "after_in_next_chunk", "before_menu"] {
            let (mut pty, _tx, written, _pace) = idle_handoff_client();
            let router = InputRouter::new(Arc::clone(&pty.writer));
            pty.draw(vapor_vt::samples::CLAUDE_WORKING.as_bytes());
            pty.draw(WORKING);
            match order {
                "after_in_same_chunk" => {
                    let mut chunk = vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes().to_vec();
                    chunk.extend_from_slice(DIALOG_OPEN);
                    pty.draw(&chunk);
                }
                "after_in_next_chunk" => {
                    pty.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
                    pty.draw(DIALOG_OPEN);
                }
                "before_menu" => {
                    pty.draw(DIALOG_OPEN);
                    pty.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
                }
                _ => unreachable!(),
            }
            assert_eq!(
                ScreenView::read(&pty).classification,
                ScreenClassification::ClaudeCode(ClaudeCodeState::LimitDialog),
                "order={order}"
            );
            assert_eq!(
                pty.step_to_limit_wait(&router, router.input_generation())
                    .unwrap(),
                Some(vapor_vt::FolderStep::MoveDown),
                "order={order}"
            );
            assert!(!written.text().is_empty(), "order={order}");
        }

        // Rotation commits through `CheckOriginalBeforeStop` when `dialog open` was
        // reported before detection, arrives after detection during admission, or repeats
        // during admission.
        for mode in [
            "before",
            "late_during_admission",
            "repeated_during_admission",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("original");
            fs::write(&path, "limit").unwrap();
            let mark = stage::capture_watermark(&path).unwrap();
            let (mut active, original, _, pace) = idle_handoff_client();
            active.draw(vapor_vt::samples::CLAUDE_WORKING.as_bytes());
            active.draw(WORKING);
            if mode == "late_during_admission" {
                active.draw(b"\x1b]7501;state=idle:app=claude-code\x07");
            }
            active.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
            if mode != "late_during_admission" {
                active.draw(DIALOG_OPEN);
            }
            assert_eq!(
                ScreenView::read(&active).classification,
                ScreenClassification::ClaudeCode(ClaudeCodeState::LimitDialog),
                "mode={mode}"
            );
            let (mut rep, next, _, _) = idle_handoff_client();
            rep.account.id = AccountId("claude:next".into());
            let router = InputRouter::new(Arc::clone(&active.writer));
            if mode != "before" {
                original
                    .send(PtyEvent::Output(DIALOG_OPEN.to_vec()))
                    .unwrap();
            }
            let _ = next;
            let mut config = RunnerConfig::new(ProviderKind::Claude, dir.path().to_str().unwrap());
            config.handoff_dir = dir.path().join("handoffs");
            config.pace = pace;
            let lease = |key, account_id| vapor_proto::Lease {
                token: LeaseToken(key),
                session_id: config.session_id.clone(),
                host_id: vapor_proto::HostId("fixture".into()),
                account_id,
                provider: ProviderKind::Claude,
                tier: ModelTier::Frontier,
                acquired_at_secs: 1,
                expires_at_secs: 300,
            };
            let mut rotation = InPlaceRotation::new(Some(lease(1, active.account.id.clone())));
            let _ = rotation.step(RotationInput::LimitDetected {
                now_secs: 2,
                watermark: Some(mark.clone()),
                reason: "limit".into(),
            });
            let _ = rotation.step(RotationInput::ReplacementLeased {
                now_secs: 3,
                lease: lease(2, rep.account.id.clone()),
                handoff: vapor_proto::HandoffBundle {
                    handoff_id: "fixture".into(),
                    session_id: config.session_id.clone(),
                    cwd: config.cwd.clone(),
                    source_provider: active.provider,
                    target_provider: rep.provider,
                    source_account: active.account.id.clone(),
                    target_account: rep.account.id.clone(),
                    active_prompt: None,
                    recent_turns: vec![],
                    last_final_answer_index: None,
                    background_note: None,
                    redacted_screen_tail: String::new(),
                    staged_transcript_path: None,
                    watermark: Some(mark),
                    continuation_prompt: String::new(),
                },
            });
            let (effects, _) = rotation.step(RotationInput::ReplacementAdmitted { now_secs: 4 });
            let failures = FailureReader::new(&active, &config.cwd);
            let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
            let mut receipts = Vec::new();
            let mut host = Vec::new();
            let mut last_status = None;
            let (outcome, ..) = runner
                .drive_rotation_effects(
                    effects,
                    &mut rotation,
                    &mut active,
                    &mut Some(rep),
                    &mut host,
                    &mut last_status,
                    &mut receipts,
                    &router,
                    WalkEvidence {
                        forward: None,
                        source: stage::HandoffSource {
                            path: None,
                            action: stage::HandoffAction::Resume,
                            previous: None,
                        },
                        warning: false,
                        failure_id: None,
                        reader: &failures,
                        input_at_detection: router.input_generation(),
                    },
                )
                .unwrap();
            assert!(outcome == WalkOutcome::Committed, "mode={mode}");
            assert_eq!(rotation.swap_epoch(), SwapEpoch(1));
        }
    }

    #[test]
    fn claude_dialog_open_still_blocks_idle_composer_limits_and_non_dialog_blocks() {
        // spec[verify session.rotation.at-limit]
        const DIALOG_OPEN: &[u8] =
            b"\x1b]7501;state=blocked:app=claude-code:msg=ZGlhbG9nIG9wZW4=\x07";
        const WORKING_BG: &[u8] = b"\x1b]7501;state=working:id=bg\x07";
        const CLEAR_BG: &[u8] = b"\x1b]7501;state=clear:id=bg\x07";

        // On an idle composer limit notice (`ClientResetWait`), `dialog open` means a new
        // modal dialog opened without redrawing yet, so the limit notice must not fire.
        let (mut wait_pty, _tx, _, _) = idle_handoff_client();
        wait_pty.draw(vapor_vt::samples::CLAUDE_LIMIT_WAIT.as_bytes());
        assert_eq!(
            ScreenView::read(&wait_pty).classification,
            ScreenClassification::ClaudeCode(ClaudeCodeState::ClientResetWait)
        );
        wait_pty.draw(DIALOG_OPEN);
        assert!(is_limit_state(ScreenView::read(&wait_pty).classification).is_none());

        // A concurrent working record (such as a running background workflow) still blocks
        // `LimitDialog` rotation until it clears and the limit menu redraws.
        let (mut bg_pty, _tx, _, _) = idle_handoff_client();
        bg_pty.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
        bg_pty.draw(WORKING_BG);
        bg_pty.draw(DIALOG_OPEN);
        assert!(is_limit_state(ScreenView::read(&bg_pty).classification).is_none());
        bg_pty.draw(CLEAR_BG);
        // Without a redraw after `state=working`, the frame stays stale.
        assert!(is_limit_state(ScreenView::read(&bg_pty).classification).is_none());
        bg_pty.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
        assert_eq!(
            ScreenView::read(&bg_pty).classification,
            ScreenClassification::ClaudeCode(ClaudeCodeState::LimitDialog)
        );

        // Explicit permission, auth, question, scoped, foreign-app, titled, or other
        // blocked reports still block `LimitDialog`.
        for blocked in [
            b"\x1b]7501;state=blocked:app=claude-code:kind=permission\x07".as_slice(),
            b"\x1b]7501;state=blocked:app=claude-code:kind=auth\x07".as_slice(),
            b"\x1b]7501;state=blocked:app=claude-code:kind=question\x07".as_slice(),
            b"\x1b]7501;state=blocked:app=claude-code:id=worker/1:msg=ZGlhbG9nIG9wZW4=\x07"
                .as_slice(),
            b"\x1b]7501;state=blocked:app=other-tool:msg=ZGlhbG9nIG9wZW4=\x07".as_slice(),
            b"\x1b]7501;state=blocked:msg=ZGlhbG9nIG9wZW4=\x07".as_slice(),
            b"\x1b]7501;state=blocked:app=claude-code:title=Q29uZmlybQ==:msg=ZGlhbG9nIG9wZW4=\x07"
                .as_slice(),
            b"\x1b]7501;state=blocked:app=claude-code:msg=c2FuZGJveCByZXF1ZXN0\x07".as_slice(),
        ] {
            let (mut pty, _tx, _, _) = idle_handoff_client();
            pty.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
            pty.draw(blocked);
            assert!(
                is_limit_state(ScreenView::read(&pty).classification).is_none(),
                "{blocked:?}"
            );
        }

        // Non-Claude providers record `dialog open` as ordinary `native_progress` and keep
        // their limit states blocked.
        for provider in [ProviderKind::Codex, ProviderKind::Antigravity] {
            let (mut pty, _tx, _, _) = idle_handoff_client();
            pty.provider = provider;
            let before = pty.native_progress;
            pty.draw(DIALOG_OPEN);
            assert_ne!(pty.native_progress, before, "{provider:?}");
            assert!(pty.native_dialog_progress.is_none(), "{provider:?}");
        }

        // Repainting a parked `LimitDialog` across split chunks with `dialog open` must not
        // advance `native_progress` (which would wipe `LimitLatch` and `Park`).
        let (mut parked, _tx, _, _) = idle_handoff_client();
        parked.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
        parked.draw(DIALOG_OPEN);
        let progress_before = parked.native_progress;
        parked.draw(b"\x1b[2J\x1b[H");
        parked.draw(DIALOG_OPEN);
        parked.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
        assert_eq!(parked.native_progress, progress_before);
        assert_eq!(
            ScreenView::read(&parked).classification,
            ScreenClassification::ClaudeCode(ClaudeCodeState::LimitDialog)
        );

        // `CheckOriginalBeforeStop` withdraws when `ClientResetWait` receives `dialog open`
        // (even followed immediately by `state=idle` without a redraw), or when `LimitDialog`
        // receives a scoped/background/permission report during admission.
        for (initial_frame, late_output) in [
            (
                vapor_vt::samples::CLAUDE_LIMIT_WAIT.as_bytes(),
                DIALOG_OPEN,
            ),
            (
                vapor_vt::samples::CLAUDE_LIMIT_WAIT.as_bytes(),
                b"\x1b]7501;state=blocked:app=claude-code:msg=ZGlhbG9nIG9wZW4=\x07\x1b]7501;state=idle:app=claude-code\x07"
                    .as_slice(),
            ),
            (
                vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes(),
                WORKING_BG,
            ),
            (
                vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes(),
                b"\x1b]7501;state=blocked:app=claude-code:kind=permission\x07".as_slice(),
            ),
            (
                vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes(),
                b"\x1b]7501;state=blocked:app=claude-code:id=worker/1:msg=ZGlhbG9nIG9wZW4=\x07"
                    .as_slice(),
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("original");
            fs::write(&path, "limit").unwrap();
            let mark = stage::capture_watermark(&path).unwrap();
            let (mut active, original, _, pace) = idle_handoff_client();
            active.draw(initial_frame);
            assert!(is_limit_state(ScreenView::read(&active).classification).is_some());
            let (mut rep, _next, _, _) = idle_handoff_client();
            rep.account.id = AccountId("claude:next".into());
            let router = InputRouter::new(Arc::clone(&active.writer));
            original
                .send(PtyEvent::Output(late_output.to_vec()))
                .unwrap();
            let mut config = RunnerConfig::new(ProviderKind::Claude, dir.path().to_str().unwrap());
            config.handoff_dir = dir.path().join("handoffs");
            config.pace = pace;
            let lease = |key, account_id| vapor_proto::Lease {
                token: LeaseToken(key),
                session_id: config.session_id.clone(),
                host_id: vapor_proto::HostId("fixture".into()),
                account_id,
                provider: ProviderKind::Claude,
                tier: ModelTier::Frontier,
                acquired_at_secs: 1,
                expires_at_secs: 300,
            };
            let mut rotation = InPlaceRotation::new(Some(lease(1, active.account.id.clone())));
            let _ = rotation.step(RotationInput::LimitDetected {
                now_secs: 2,
                watermark: Some(mark.clone()),
                reason: "limit".into(),
            });
            let _ = rotation.step(RotationInput::ReplacementLeased {
                now_secs: 3,
                lease: lease(2, rep.account.id.clone()),
                handoff: vapor_proto::HandoffBundle {
                    handoff_id: "fixture".into(),
                    session_id: config.session_id.clone(),
                    cwd: config.cwd.clone(),
                    source_provider: active.provider,
                    target_provider: rep.provider,
                    source_account: active.account.id.clone(),
                    target_account: rep.account.id.clone(),
                    active_prompt: None,
                    recent_turns: vec![],
                    last_final_answer_index: None,
                    background_note: None,
                    redacted_screen_tail: String::new(),
                    staged_transcript_path: None,
                    watermark: Some(mark),
                    continuation_prompt: String::new(),
                },
            });
            let (effects, _) = rotation.step(RotationInput::ReplacementAdmitted { now_secs: 4 });
            let failures = FailureReader::new(&active, &config.cwd);
            let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
            let mut receipts = Vec::new();
            let mut host = Vec::new();
            let mut last_status = None;
            let (outcome, ..) = runner
                .drive_rotation_effects(
                    effects,
                    &mut rotation,
                    &mut active,
                    &mut Some(rep),
                    &mut host,
                    &mut last_status,
                    &mut receipts,
                    &router,
                    WalkEvidence {
                        forward: None,
                        source: stage::HandoffSource {
                            path: None, action: stage::HandoffAction::Resume, previous: None,
                        },
                        warning: false,
                        failure_id: None,
                        reader: &failures,
                        input_at_detection: router.input_generation(),
                    },
                )
                .unwrap();
            assert!(outcome == WalkOutcome::Withdrawn, "{late_output:?}");
            assert_eq!(rotation.swap_epoch(), SwapEpoch(0));
        }

        // During replacement admission, a replacement at `CLAUDE_LIMIT_MENU` + `dialog open`
        // fails fast as `Limited`, while `CLAUDE_IDLE` + `dialog open` is not admitted.
        let (mut limited_rep, tx, _, _) = idle_handoff_client();
        let mut frame = vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes().to_vec();
        frame.extend_from_slice(DIALOG_OPEN);
        tx.send(PtyEvent::Output(frame)).unwrap();
        tx.send(PtyEvent::Eof).unwrap();
        let result = wait_for_replacement_admission(
            &mut limited_rep,
            Duration::from_secs(1),
            &SessionApproval::new(true),
            FolderAnswerer::finished(Instant::now()),
        );
        assert!(matches!(result, AdmissionResult::Limited(_)));

        let (mut modal_idle_rep, tx, _, _) = idle_handoff_client();
        tx.send(PtyEvent::Output(DIALOG_OPEN.to_vec())).unwrap();
        tx.send(PtyEvent::Eof).unwrap();
        let result = wait_for_replacement_admission(
            &mut modal_idle_rep,
            Duration::from_secs(1),
            &SessionApproval::new(true),
            FolderAnswerer::finished(Instant::now()),
        );
        assert!(matches!(result, AdmissionResult::TimedOut));
    }

    #[test]
    fn a_new_transcript_limit_after_native_progress_needs_no_redraw() {
        // spec[verify session.rotation.at-limit]
        let (mut pty, _tx, _, _) = idle_handoff_client();
        pty.provider = ProviderKind::Codex;
        pty.draw(b"\x1b[2J\x1b[HUnrecognized layout");
        let epoch = pty.screen.screen_epoch();
        let before = unix_ms(SystemTime::now());
        pty.draw(b"\x1b]7501;state=working\x07");
        assert!(!pty.transcript_limit_current(u64::MAX));
        pty.draw(b"\x1b]7501;state=idle\x07");
        assert_eq!(epoch, pty.screen.screen_epoch());
        assert!(!pty.transcript_limit_current(before));
        assert!(pty.transcript_limit_current(unix_ms(SystemTime::now()) + 1));
    }

    #[test]
    fn the_last_replacement_check_consumes_output_queued_while_reading_the_original() {
        // spec[verify session.rotation.at-limit]
        for late in [
            PtyEvent::Output(b"\x1b]7501;state=working\x07".to_vec()),
            PtyEvent::Output(b"\x1b]7501;state=blocked:kind=question\x07".to_vec()),
            PtyEvent::Output(b"\x1b[?2026h".to_vec()),
            PtyEvent::Output(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes().to_vec()),
            PtyEvent::Output(
                vapor_vt::samples::CLAUDE_IDLE
                    .replace("❯ ", "❯ My draft")
                    .into_bytes(),
            ),
            PtyEvent::Eof,
        ] {
            let (mut pty, tx, output, _) = idle_handoff_client();
            assert!(pty.ready_for_swap().unwrap());
            tx.send(late).unwrap();
            assert!(!pty.ready_for_swap().unwrap());
            assert!(output.0.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn replacement_admission_waits_for_the_clients_busy_or_blocked_report_to_clear() {
        // spec[verify session.rotation.at-limit]
        for state in ["working", "blocked:kind=question"] {
            for recovers in [false, true] {
                let (mut pty, tx, output, _) = idle_handoff_client();
                let busy = format!(
                    "{}\x1b]7501;state={state}\x07",
                    vapor_vt::samples::CLAUDE_IDLE
                );
                tx.send(PtyEvent::Output(busy.into_bytes())).unwrap();
                if recovers {
                    tx.send(PtyEvent::Output(b"\x1b]7501;state=idle\x07".to_vec()))
                        .unwrap();
                }
                tx.send(PtyEvent::Eof).unwrap();
                let result = wait_for_replacement_admission(
                    &mut pty,
                    Duration::from_secs(1),
                    &SessionApproval::new(true),
                    FolderAnswerer::finished(Instant::now()),
                );
                assert_eq!(
                    matches!(result, AdmissionResult::Admitted),
                    recovers,
                    "{state}"
                );
                if recovers {
                    assert_eq!(pty.native_activity(), SessionActivity::Idle);
                }
                assert!(output.0.lock().unwrap().is_empty());
            }
        }
    }

    #[test]
    fn native_work_or_a_question_before_the_handoff_gets_no_keys() {
        for report in [
            b"\x1b]7501;state=working\x07".as_slice(),
            b"\x1b]7501;state=blocked:kind=question\x07".as_slice(),
        ] {
            let (mut pty, _tx, written, pace) = idle_handoff_client();
            pty.draw(report);
            let outcome = pty
                .deliver_prompt(
                    "Resume the guide check",
                    &mut Vec::new(),
                    &pace,
                    false,
                    &mut health::RecoveryWatch::default(),
                    || false,
                )
                .unwrap();
            assert!(written.text().is_empty(), "{outcome:?}");
            assert_eq!(outcome, PromptDelivery::EditorChanged { typed: false });
        }
    }

    #[test]
    fn a_queued_paid_menu_cancels_the_handoff_before_the_first_enter() {
        // The reader thread already delivered the frame. Force the scheduler
        // interleaving between the settling predicate and the first key write.
        let (mut pty, tx, written, pace) = idle_handoff_client();
        let mut host = Vec::new();
        let outcome = pty
            .deliver_prompt(
                "Resume the guide check",
                &mut host,
                &pace,
                false,
                &mut health::RecoveryWatch::default(),
                || {
                    if !written.text().is_empty() {
                        tx.send(PtyEvent::Wake).unwrap();
                        tx.send(PtyEvent::Output(
                            vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes().to_vec(),
                        ))
                        .unwrap();
                    }
                    false
                },
            )
            .unwrap();
        assert_eq!(
            pty.enters_written.get(),
            0,
            "Enter reached a menu the reader had already delivered"
        );
        assert_eq!(outcome, PromptDelivery::Withheld { typed: true });
        assert!(offers_paid_usage(&pty.screen));
        assert_eq!(host, vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
    }

    #[test]
    fn a_refused_handoff_prompt_types_nothing_and_is_reported() {
        let dir = unique_temp_dir("refused-prompt");
        let mut account = codex_account("agy:a", "agy:a", &dir, false);
        account.provider = ProviderKind::Antigravity;
        account.config_dir = None;
        let spec = SpawnSpec {
            // A client that stays and draws nothing, so a wait on its screen would last.
            program: "/bin/sleep".into(),
            argv: vec!["30".into()],
            env: Vec::new(),
            cwd: dir.to_string_lossy().into_owned(),
            initial_prompt_via_queue: false,
        };
        let mut pty = LivePty::spawn(
            &spec,
            account,
            ProviderKind::Antigravity,
            TermSize { rows: 24, cols: 80 },
            ClientIdentity {
                session: "refused-prompt",
                ..Default::default()
            },
            None,
            false,
        )
        .expect("spawn the stand-in client");
        // Any key write from here on fails and leaves this file behind.
        let wrote = dir.join("wrote");
        super::key_hooks::KEYS_FAIL.with(|path| *path.borrow_mut() = Some(wrote.clone()));
        let mut host = Vec::new();
        // A control character and a layout control, each between ordinary words.
        let lines = [
            format!("Continue {} here.", char::from_u32(0x1B).unwrap()),
            format!("Continue {} here.", char::from_u32(0x202E).unwrap()),
        ];
        // A pace whose settle wait alone would take many seconds: a refusal must come
        // before any wait on the screen, so it returns at once.
        let slow = Pace {
            enter_delay: Duration::from_secs(5),
            ..Pace::default()
        };
        let started = Instant::now();
        let deliveries: Vec<_> = lines
            .iter()
            .map(|line| {
                pty.deliver_prompt(
                    line,
                    &mut host,
                    &slow,
                    false,
                    &mut health::RecoveryWatch::default(),
                    || panic!("a refused prompt asks nothing of the person"),
                )
            })
            .collect();
        let took = started.elapsed();
        super::key_hooks::KEYS_FAIL.with(|path| *path.borrow_mut() = None);
        // Hang up on the stand-in and reap it, without the grace wait of a full kill.
        let _ = pty.child.clone_killer().kill();
        let _ = pty.child.wait();
        let wrote_any = wrote.exists();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(
            deliveries,
            [
                Ok(PromptDelivery::Refused(TypedTextRefused::Control)),
                Ok(PromptDelivery::Refused(TypedTextRefused::Layout)),
            ]
        );
        assert!(!wrote_any, "no key was written for a refused prompt");
        assert!(took < Duration::from_secs(1), "the refusal waited {took:?}");
        assert!(host.is_empty(), "nothing was waited for or drawn");

        let mut blocked = PromptDelivery::Refused(TypedTextRefused::Control)
            .blocked("Account B", false)
            .expect("a refusal is reported");
        assert_eq!(blocked.kind, AttentionKind::Error);
        let skipped =
            ["next-pass", "bad\nlabel", "third", "fourth", "fifth"].map(|id| QueuedPrompt {
                id: id.to_owned(),
                text: "private prompt body".into(),
                has_images: false,
                queued_at_secs: 0,
            });
        blocked.note_skipped_prompts(&skipped, 2);
        assert!(
            blocked
                .message
                .ends_with("next-pass, #3, third, fourth, 1 more")
        );
        assert!(!blocked.message.contains("private prompt") && !blocked.message.contains('\n'));
        assert!(
            blocked.message.contains(TypedTextRefused::Control.reason())
                && blocked.message.contains("handoff file"),
            "{}",
            blocked.message
        );
    }

    #[must_use]
    struct TempDir(PathBuf);

    impl std::ops::Deref for TempDir {
        type Target = Path;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl AsRef<Path> for TempDir {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    impl AsRef<std::ffi::OsStr> for TempDir {
        fn as_ref(&self) -> &std::ffi::OsStr {
            self.0.as_os_str()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn unique_temp_dir(label: &str) -> TempDir {
        let seq = SWAP_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "vapor-swap-test-{label}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        TempDir(dir)
    }

    /// Writes a whole screen frame to a file a mock CLI can `cat`, and returns its path.
    fn frame_file(dir: &Path, name: &str, frame: &str) -> String {
        let path = dir.join(format!("{name}.frame"));
        fs::write(&path, frame).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn write_script(path: &Path, body: &str) {
        vapor_test_support::write_executable(path, body, 0o755);
    }

    #[derive(Clone, Default)]
    struct BufWriter(Arc<Mutex<Vec<u8>>>);

    impl BufWriter {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    impl Write for BufWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn codex_account(
        id: &str,
        label: &str,
        config_dir: &Path,
        earned_reset: bool,
    ) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.to_string()),
            label: label.to_string(),
            provider: ProviderKind::Codex,
            host_id: None,
            pinned_host: None,
            config_dir: Some(config_dir.to_string_lossy().into_owned()),
            readiness: AccountReadiness::Ready,
            usage: Some(UsageSnapshot {
                observed_at_secs: 100,
                five_hour: None,
                weekly: None,
                groups: vec![],
                earned_reset_available: earned_reset,
            }),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }

    // A client the wrapper starts while it holds the session's token gets it, in
    // place of any it inherited; without one, its environment is left alone.
    #[test]
    fn the_client_gets_the_session_token_the_wrapper_holds() {
        use crate::client::session_access::LINK_ENV;
        use vapor_os::secrets::Zeroizing;
        let mut cmd = CommandBuilder::new("client");
        cmd.env(LINK_ENV, "outer-link");
        for name in crate::client::SESSION_CREDENTIAL_ENVS {
            cmd.env(name, "outer");
        }
        ClientIdentity {
            session: "inner",
            ..Default::default()
        }
        .apply(&mut cmd);
        assert!(cmd.get_env(LINK_ENV).is_none());
        for name in crate::client::SESSION_CREDENTIAL_ENVS {
            assert!(cmd.get_env(name) == Some("outer".as_ref()));
        }
        ClientIdentity {
            session: "inner",
            token: Some(Zeroizing::new("inner-token".into())),
            link: Some(Zeroizing::new("inner-link".into())),
        }
        .apply(&mut cmd);
        assert!(cmd.get_env(SESSION_ID_ENV) == Some("inner".as_ref()));
        assert!(cmd.get_env(LINK_ENV) == Some("inner-link".as_ref()));
        for name in crate::client::SESSION_CREDENTIAL_ENVS {
            assert!(cmd.get_env(name) == Some("inner-token".as_ref()));
        }
    }

    #[test]
    fn the_client_knows_if_its_wrapper_types_session_lines() {
        let mut spec = SpawnSpec {
            program: "client".into(),
            argv: Vec::new(),
            env: vec![(SESSION_LINES_ENV.into(), "1".into())],
            cwd: "/".into(),
            initial_prompt_via_queue: false,
        };
        // A wrapper that types the session's lines says so, and one that types
        // none blanks a marker the client would inherit from an outer session.
        mark_session_lines(&mut spec, false);
        assert_eq!(spec.env, [(SESSION_LINES_ENV.into(), String::new())]);
        mark_session_lines(&mut spec, true);
        assert_eq!(spec.env, [(SESSION_LINES_ENV.into(), "1".into())]);
    }

    fn claude_account(id: &str, config_dir: &Path, readiness: AccountReadiness) -> AccountRecord {
        let mut account = codex_account(id, id, config_dir, false);
        account.provider = ProviderKind::Claude;
        account.readiness = readiness;
        account
    }

    /// Runs one Claude session whose client prints the arguments it was started with,
    /// and returns what it printed and the conversation the spawn callback was told.
    fn run_printing_claude(
        dir: &Path,
        store: LocalPoolStore,
        config: RunnerConfig,
    ) -> (String, Option<String>) {
        let script = dir.join("claude.sh");
        write_script(
            &script,
            "#!/bin/sh\nstty -echo\nprintf 'ARGS:%s\\r\\n' \"$*\"\nexit 0\n",
        );
        let program = script.to_string_lossy().into_owned();
        let told: Arc<Mutex<Option<String>>> = Arc::default();
        let told_cb = Arc::clone(&told);
        let out = BufWriter::default();
        PtySessionRunner::new(config, store)
            .with_spawn_customizer(move |_, mut spec| {
                spec.program = program.clone();
                spec.env.clear();
                spec
            })
            .with_spawn_callback(move |_, _, _, native| {
                *told_cb.lock().unwrap() = native.map(str::to_owned);
            })
            .run_with_writer(out.clone(), None)
            .expect("session runs");
        let told = told.lock().unwrap().clone();
        (out.text(), told)
    }

    #[test]
    fn a_claude_launch_is_given_a_conversation_id_and_reports_it() {
        let dir = unique_temp_dir("claude-conversation-id");
        let store = LocalPoolStore::in_memory();
        store
            .upsert_account(claude_account(
                "claude:a",
                &dir.join("a"),
                AccountReadiness::Ready,
            ))
            .unwrap();
        let config = RunnerConfig::new(ProviderKind::Claude, dir.to_string_lossy().as_ref());
        let (printed, told) = run_printing_claude(&dir, store, config);
        let id = told.expect("the wrapper knows the conversation it started");
        assert!(vapor_providers::claude::is_conversation_id(&id));
        assert!(
            printed.contains(&format!("--session-id {id}")),
            "the client is started on that conversation: {printed}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// spec[verify session.primer.given]
    #[test]
    fn a_wrapped_client_gets_the_primer_unless_it_is_switched_off() {
        let dir = unique_temp_dir("claude-primer");
        let account = || claude_account("claude:a", &dir.join("a"), AccountReadiness::Ready);
        let store = LocalPoolStore::in_memory();
        store.upsert_account(account()).unwrap();
        let config = RunnerConfig::new(ProviderKind::Claude, dir.to_string_lossy().as_ref());
        let (printed, told) = run_printing_claude(&dir, store, config);
        assert!(
            printed.contains("--append-system-prompt Vapor started this session."),
            "the client is given the primer: {printed}"
        );
        // The primer leaves the launch's shape alone: it still gets its conversation id.
        let id = told.expect("the wrapper knows the conversation it started");
        assert!(printed.contains(&format!("--session-id {id}")), "{printed}");

        let store = LocalPoolStore::in_memory();
        store.upsert_account(account()).unwrap();
        let mut config = RunnerConfig::new(ProviderKind::Claude, dir.to_string_lossy().as_ref());
        config.primer = false;
        let (printed, _) = run_printing_claude(&dir, store, config);
        assert!(!printed.contains("--append-system-prompt"), "{printed}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resuming_copies_the_conversation_to_the_leased_account_and_resumes_it() {
        let dir = unique_temp_dir("claude-resume");
        let (cfg_a, cfg_b) = (dir.join("a"), dir.join("b"));
        let cwd = dir.to_string_lossy().into_owned();
        let id = "0f8e6c1a-1111-4222-8333-444455556666";
        let source = vapor_providers::claude::conversation_path(&cfg_a, &cwd, id);
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::write(&source, "{\"type\":\"user\"}\n").unwrap();
        let agent = source.with_file_name(id).join("subagents/agent-a1.jsonl");
        fs::create_dir_all(agent.parent().unwrap()).unwrap();
        fs::write(&agent, "agent\n").unwrap();
        let store = LocalPoolStore::in_memory();
        // The account the conversation ran on is out of quota, so another one leases.
        let limited = AccountReadiness::Limited {
            resets_at_secs: None,
            reason: "weekly".into(),
        };
        store
            .upsert_account(claude_account("claude:a", &cfg_a, limited))
            .unwrap();
        store
            .upsert_account(claude_account("claude:b", &cfg_b, AccountReadiness::Ready))
            .unwrap();
        let mut config = RunnerConfig::new(ProviderKind::Claude, cwd.as_str());
        config.allow_cross_provider = false;
        config.resume = Some(ResumeConversation {
            id: id.into(),
            account: AccountId("claude:a".into()),
        });
        let (printed, told) = run_printing_claude(&dir, store, config);
        assert!(printed.contains(&format!("--resume {id}")), "{printed}");
        assert!(!printed.contains("--session-id"), "{printed}");
        assert_eq!(told.as_deref(), Some(id), "the same conversation goes on");
        let placed = vapor_providers::claude::conversation_path(&cfg_b, &cwd, id);
        assert_eq!(
            fs::read_to_string(&placed).unwrap(),
            "{\"type\":\"user\"}\n"
        );
        // Its background agents come along, so the resumed client can reach them.
        let carried = placed.with_file_name(id).join("subagents/agent-a1.jsonl");
        assert_eq!(fs::read_to_string(carried).unwrap(), "agent\n");
        assert!(source.exists(), "the original stays where it was");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_launch_defaults_to_native_auto_review_and_preserves_explicit_permissions() {
        use crate::approvals::ApprovalMode;

        let account = codex_account("codex:local", "Local", Path::new("/fixture/local"), false);
        let model_args = ["-c", "model_reasoning_effort=ultra"];
        let permissions = [
            "--sandbox",
            "workspace-write",
            "--ask-for-approval",
            "on-request",
            "-c",
            r#"approvals_reviewer="auto_review""#,
        ];
        let build = |args: &[&str], mode, requested| {
            let mut config = RunnerConfig::new(ProviderKind::Codex, "/fixture/project");
            config.approvals.mode = mode;
            config.native_auto_review = requested;
            config.primer = false;
            config.extra_args = args.iter().map(ToString::to_string).collect();
            let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
            (
                runner.build_spawn_spec(&account, true).unwrap().argv,
                runner
                    .build_spawn_spec(&account, false)
                    .map(|spec| spec.argv),
            )
        };
        let launch = |args: &[&str], mode, requested| {
            let (initial, replacement) = build(args, mode, requested);
            assert_eq!(initial, replacement.unwrap());
            initial
        };
        assert_eq!(
            launch(&model_args, ApprovalMode::Auto, true),
            [permissions.as_slice(), &model_args].concat()
        );
        for explicit in [
            &["--sandbox=read-only"][..],
            &["-a", "never"][..],
            &["--approve-for-me"][..],
            &["--not-so-yolo"][..],
            &["-c", "approvals_reviewer=user"][..],
            &["-c", " approval_policy = 'untrusted'"][..],
            &["--config", r#""sandbox_mode" = "read-only""#][..],
            &["--config='approvals_reviewer' = 'user'"][..],
            &["-capproval_policy=on-request"][..],
            &["-c=sandbox_mode=read-only"][..],
        ] {
            assert_eq!(launch(explicit, ApprovalMode::Auto, true), explicit);
        }
        for prompt in [
            &["--", "--not-so-yolo"][..],
            &["--", "review", "--sandbox", "read-only"][..],
            &["--", "sandbox_mode=read-only"][..],
            &["approval_policy=untrusted"][..],
        ] {
            let (initial, replacement) = build(prompt, ApprovalMode::Auto, true);
            assert_eq!(initial, [permissions.as_slice(), prompt].concat());
            assert_eq!(replacement.unwrap(), permissions);
        }
        for (before, after) in [
            (
                &[][..],
                &[
                    "--sandbox",
                    "read-only",
                    "-a",
                    "untrusted",
                    "--model",
                    "astra-v2",
                ][..],
            ),
            (
                &["-m", "astra-v3"],
                &["-c", "sandbox_mode=read-only", "--search"],
            ),
            (&["--profile", "work"], &["--model=astra-v4", "-auntrusted"]),
            (&["--future=value"], &["--sandbox", "read-only"]),
            (&["-s", "read-only"], &["--future", "value", "-mastra-v5"]),
        ] {
            let args = [before, &["Review this"], after].concat();
            let (initial, replacement) = build(&args, ApprovalMode::Auto, true);
            assert_eq!(initial, args);
            assert_eq!(replacement.unwrap(), [before, after].concat());
        }
        for args in [
            ["--future", "value or prompt"],
            ["--sandbox", "--"],
            ["exec", "run tests"],
        ] {
            let (initial, replacement) = build(&args, ApprovalMode::Review, false);
            assert_eq!(initial, args);
            assert!(replacement.is_err());
        }
        let (initial, replacement) =
            build(&["resume", "conversation-id"], ApprovalMode::Review, false);
        assert_eq!(initial, ["resume", "conversation-id"]);
        assert_eq!(replacement.unwrap(), Vec::<String>::new());
        let (initial, replacement) =
            build(&["resume", "conversation-id"], ApprovalMode::Auto, true);
        let expected_initial = [permissions.as_slice(), &["resume", "conversation-id"]].concat();
        assert_eq!(initial, expected_initial);
        assert_eq!(replacement.unwrap(), permissions);
        let (initial, replacement) = build(
            &["resume", "-s", "read-only", "conversation-id"],
            ApprovalMode::Auto,
            true,
        );
        assert_eq!(initial, ["resume", "-s", "read-only", "conversation-id"]);
        assert_eq!(replacement.unwrap(), ["-s", "read-only"]);
        assert_eq!(launch(&model_args, ApprovalMode::Review, true), model_args);
        assert_eq!(launch(&model_args, ApprovalMode::Auto, false), model_args);
    }

    #[test]
    fn only_default_native_clients_wait_for_hook_capability() {
        use crate::approvals::ApprovalMode;
        for (provider, option) in [
            (ProviderKind::Claude, "--permission-mode=plan"),
            (ProviderKind::Antigravity, "--mode=plan"),
            (ProviderKind::Codex, "--profile"),
        ] {
            let mut config = RunnerConfig::new(provider, "/fixture/project");
            config.native_auto_review = true;
            for mode in [ApprovalMode::Off, ApprovalMode::Review, ApprovalMode::Auto] {
                config.approvals.mode = mode;
                assert_eq!(
                    config.wants_approval_hook(),
                    provider != ProviderKind::Codex && mode == ApprovalMode::Auto
                );
            }
            config.extra_args.push(option.into());
            assert!(!config.wants_approval_hook());
            config.extra_args.insert(0, "--".into());
            assert_eq!(
                config.wants_approval_hook(),
                provider != ProviderKind::Codex
            );
            config.private_mailbox = true;
            assert!(!config.wants_approval_hook());
            config.private_mailbox = false;
            config.native_auto_review = false;
            assert!(!config.wants_approval_hook());
        }
    }

    // spec[verify naming.compat.features]
    #[test]
    fn a_session_switch_without_hook_capability_keeps_terminal_review() {
        let claude = claude_account(
            "claude:local",
            Path::new("/fixture/claude"),
            AccountReadiness::Ready,
        );
        let mut agy = codex_account(
            "antigravity:local",
            "Local",
            Path::new("/fixture/agy"),
            false,
        );
        agy.provider = ProviderKind::Antigravity;
        for (account, mode) in [(&claude, "--permission-mode"), (&agy, "--mode")] {
            let mut config = RunnerConfig::new(account.provider, "/fixture/project");
            config.approvals.mode = crate::approvals::ApprovalMode::Auto;
            config.native_auto_review = true;
            config.primer = false;
            let control = SessionApproval::watched("wrapper", Arc::default());
            control.set_enabled(true);
            let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory())
                .with_session_approval(control.clone());
            for initial in [true, false] {
                let (spec, route) = runner.build_spawn_spec_with_hook(account, initial).unwrap();
                assert_eq!(route, ReviewRoute::Terminal);
                assert_eq!(&spec.argv[..2], [mode, "auto"]);
            }
            control.offer_hook(0, true);
            let (_, installed) = runner.build_spawn_spec_with_hook(account, false).unwrap();
            control.offer_hook(0, false);
            assert_eq!(installed, ReviewRoute::Native);
            assert_eq!(
                runner.build_spawn_spec_with_hook(account, false).unwrap().1,
                ReviewRoute::Terminal
            );
            for enabled in [false, true] {
                let runner =
                    PtySessionRunner::new(runner.config.clone(), LocalPoolStore::in_memory())
                        .with_session_approval(SessionApproval::unavailable(enabled));
                for initial in [true, false] {
                    let (spec, route) =
                        runner.build_spawn_spec_with_hook(account, initial).unwrap();
                    assert_eq!(route, ReviewRoute::Person);
                    assert_eq!(&spec.argv[..2], [mode, "auto"]);
                    assert!(!spec.argv.iter().any(|arg| arg.contains("approve-hook")));
                }
            }
        }
    }

    #[test]
    fn claude_and_antigravity_launches_default_to_native_auto_review_and_preserve_explicit_permissions()
     {
        use crate::approvals::ApprovalMode;

        let claude = claude_account(
            "claude:local",
            Path::new("/fixture/claude"),
            AccountReadiness::Ready,
        );
        let mut agy = codex_account(
            "antigravity:local",
            "Local",
            Path::new("/fixture/agy"),
            false,
        );
        agy.provider = ProviderKind::Antigravity;

        let launch = |account: &AccountRecord, args: &[&str], mode, requested| {
            let mut config = RunnerConfig::new(account.provider, "/fixture/project");
            config.approvals.mode = mode;
            config.native_auto_review = requested;
            config.primer = false;
            config.extra_args = args.iter().map(ToString::to_string).collect();
            let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
            let initial = runner.build_spawn_spec(account, true).unwrap();
            assert_eq!(
                initial.argv,
                runner.build_spawn_spec(account, false).unwrap().argv
            );
            initial.argv
        };

        let claude_settings = ["--settings", r#"{"skipWorkflowUsageWarning":true}"#];
        let claude_auto = launch(&claude, &["--model", "opus"], ApprovalMode::Auto, true);
        assert_eq!(
            &claude_auto[..5],
            ["--permission-mode", "auto", "--model", "opus", "--settings"]
        );
        assert!(
            vapor_providers::approval_hook::is_vapor_claude_settings(&claude_auto[5]),
            "{claude_auto:?}"
        );
        for explicit in [
            &["--permission-mode", "plan"][..],
            &["--permission-mode=acceptEdits"][..],
            &["--dangerously-skip-permissions"][..],
            &["--safe-mode"][..],
        ] {
            assert_eq!(
                launch(&claude, explicit, ApprovalMode::Auto, true),
                [explicit, &claude_settings].concat()
            );
        }
        assert_eq!(
            launch(&claude, &["--model", "opus"], ApprovalMode::Review, true),
            [&["--model", "opus"][..], &claude_settings].concat()
        );

        let agy_auto = launch(
            &agy,
            &["--model", "gemini-4-neon"],
            ApprovalMode::Auto,
            true,
        );
        assert_eq!(agy_auto[0], "--add-dir");
        assert!(
            vapor_providers::approval_hook::is_vapor_agy_hook_dir(&agy_auto[1]),
            "{agy_auto:?}"
        );
        assert_eq!(
            &agy_auto[2..],
            ["--mode", "auto", "--model", "gemini-4-neon"]
        );
        for explicit in [
            &["--mode", "plan"][..],
            &["--mode=accept-edits"][..],
            &["--dangerously-skip-permissions"][..],
        ] {
            assert_eq!(launch(&agy, explicit, ApprovalMode::Auto, true), explicit);
        }
        assert_eq!(
            launch(&agy, &["--model", "gemini-4-neon"], ApprovalMode::Off, true),
            vec!["--model", "gemini-4-neon"]
        );
    }

    #[test]
    fn mission_passes_use_native_auto_review_and_preserve_metering_unless_private_mailbox() {
        use crate::approvals::{ApprovalMode, CODEX_AUTO_REVIEW_ARGS};

        let codex = codex_account("codex:local", "Local", Path::new("/fixture/codex"), false);
        let claude = claude_account(
            "claude:local",
            Path::new("/fixture/claude"),
            AccountReadiness::Ready,
        );
        let mut agy = codex_account(
            "antigravity:local",
            "Local",
            Path::new("/fixture/agy"),
            false,
        );
        agy.provider = ProviderKind::Antigravity;

        let build = |account: &AccountRecord,
                     model: &str,
                     extra: &[&str],
                     private_mailbox: bool,
                     native_auto_review: bool,
                     primer: bool,
                     initial: bool| {
            let mut config = RunnerConfig::new(account.provider, "/fixture/project");
            config.mission_run_id = Some("run-1".into());
            config.private_mailbox = private_mailbox;
            config.approvals.mode = ApprovalMode::Auto;
            config.native_auto_review = native_auto_review;
            config.primer = primer;
            config.initial_prompt = Some("Mission: report".into());
            config.model = Some(model.into());
            config.extra_args = extra.iter().map(ToString::to_string).collect();
            let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
            runner.build_spawn_spec_with_hook(account, initial).unwrap()
        };

        let codex_effort = ["-c", r#"model_reasoning_effort="persistent""#];
        for initial in [true, false] {
            let (codex_plain, _) = build(
                &codex,
                "gpt-6.3-astra",
                &codex_effort,
                false,
                false,
                false,
                initial,
            );
            let (codex_auto, _) = build(
                &codex,
                "gpt-6.3-astra",
                &codex_effort,
                false,
                true,
                false,
                initial,
            );
            assert_eq!(&codex_auto.argv[..2], ["--model", "gpt-6.3-astra"]);
            assert_eq!(&codex_auto.argv[2..8], CODEX_AUTO_REVIEW_ARGS);
            assert_eq!(&codex_auto.argv[8..10], codex_effort);
            assert_eq!(
                crate::trail::local_subscription(&codex_auto, ProviderKind::Codex),
                crate::trail::local_subscription(&codex_plain, ProviderKind::Codex),
            );
            let (codex_private, _) = build(
                &codex,
                "gpt-6.3-astra",
                &codex_effort,
                true,
                true,
                false,
                initial,
            );
            assert_eq!(codex_private.argv, codex_plain.argv);
        }
        let (codex_primed, _) = build(
            &codex,
            "gpt-6.3-astra",
            &codex_effort,
            false,
            true,
            true,
            true,
        );
        let (codex_primed_plain, _) = build(
            &codex,
            "gpt-6.3-astra",
            &codex_effort,
            false,
            false,
            true,
            true,
        );
        assert_eq!(
            crate::trail::local_subscription(&codex_primed, ProviderKind::Codex),
            crate::trail::local_subscription(&codex_primed_plain, ProviderKind::Codex),
        );

        let claude_effort = ["--effort", "high"];
        for initial in [true, false] {
            let (claude_plain, _) = build(
                &claude,
                "claude-fable-20-1",
                &claude_effort,
                false,
                false,
                false,
                initial,
            );
            let (claude_auto, claude_route) = build(
                &claude,
                "claude-fable-20-1",
                &claude_effort,
                false,
                true,
                false,
                initial,
            );
            assert_eq!(claude_route, ReviewRoute::Native);
            assert_eq!(
                &claude_auto.argv[..6],
                [
                    "--model",
                    "claude-fable-20-1",
                    "--permission-mode",
                    "auto",
                    "--effort",
                    "high",
                ]
            );
            let settings_idx = claude_auto
                .argv
                .iter()
                .position(|arg| arg == "--settings")
                .expect("merged Vapor settings");
            assert!(
                vapor_providers::approval_hook::is_vapor_claude_settings(
                    &claude_auto.argv[settings_idx + 1]
                ),
                "{:?}",
                claude_auto.argv
            );
            assert_eq!(
                crate::trail::local_subscription(&claude_auto, ProviderKind::Claude),
                crate::trail::local_subscription(&claude_plain, ProviderKind::Claude),
            );
            let claude_opts: Vec<_> = crate::trail::launch_options_without_vapor_flags(
                ProviderKind::Claude,
                &claude_auto.argv,
            )
            .into_iter()
            .map(str::to_owned)
            .collect();
            assert!(
                vapor_providers::trail::new_claude_id(&claude_opts).is_some(),
                "Claude Mission pass with native auto-review must keep --session-id: {claude_opts:?}"
            );
            let (claude_private, claude_private_route) = build(
                &claude,
                "claude-fable-20-1",
                &claude_effort,
                true,
                true,
                false,
                initial,
            );
            assert_eq!(claude_private_route, ReviewRoute::Terminal);
            assert_eq!(claude_private.argv, claude_plain.argv);
        }
        let (claude_primed, _) = build(
            &claude,
            "claude-fable-20-1",
            &claude_effort,
            false,
            true,
            true,
            true,
        );
        let claude_primed_opts: Vec<_> = crate::trail::launch_options_without_vapor_flags(
            ProviderKind::Claude,
            &claude_primed.argv,
        )
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert!(
            vapor_providers::trail::new_claude_id(&claude_primed_opts).is_some(),
            "primed Claude Mission pass with native auto-review must keep --session-id: {claude_primed_opts:?}"
        );

        let agy_effort = ["--effort", "high"];
        let (agy_plain, _) = build(
            &agy,
            "gemini-4-neon",
            &agy_effort,
            false,
            false,
            false,
            false,
        );
        let (agy_auto, agy_route) = build(
            &agy,
            "gemini-4-neon",
            &agy_effort,
            false,
            true,
            false,
            false,
        );
        assert_eq!(agy_route, ReviewRoute::Native);
        assert_eq!(agy_auto.argv[0], "--add-dir");
        assert!(
            vapor_providers::approval_hook::is_vapor_agy_hook_dir(&agy_auto.argv[1]),
            "{:?}",
            agy_auto.argv
        );
        assert_eq!(
            &agy_auto.argv[2..],
            [
                "--model",
                "gemini-4-neon",
                "--mode",
                "auto",
                "--effort",
                "high"
            ]
        );
        let (agy_private, agy_private_route) =
            build(&agy, "gemini-4-neon", &agy_effort, true, true, false, false);
        assert_eq!(agy_private_route, ReviewRoute::Terminal);
        assert_eq!(agy_private.argv, agy_plain.argv);
    }

    #[test]
    fn explicitly_selected_provider_does_not_start_on_another_provider() {
        let store = LocalPoolStore::in_memory();
        store
            .upsert_account(codex_account(
                "codex:other",
                "Other",
                Path::new("/fixture/other"),
                false,
            ))
            .unwrap();

        let mut config = RunnerConfig::new(ProviderKind::Claude, "/fixture/project");
        config.pin_initial_provider = true;
        let runner = PtySessionRunner::new(config, store);

        assert_eq!(
            runner.run_with_writer(Vec::new(), None).err().as_deref(),
            Some("No eligible harness for `claude`. Run `vapor harness ls` to check availability."),
        );
    }

    #[test]
    fn no_eligible_harness_error_summarizes_held_limited_and_signed_out_harnesses() {
        let now = 1_500;
        let mut held = codex_account("claude:a", "a", Path::new("/fixture/a"), false);
        held.provider = ProviderKind::Claude;
        held.readiness = AccountReadiness::Held {
            reason: "weekly limit hit".to_string(),
        };
        let mut timed_held = codex_account("claude:t", "t", Path::new("/fixture/t"), false);
        timed_held.provider = ProviderKind::Claude;
        timed_held.readiness =
            vapor_core::ranking::hold_readiness("operator hold".to_string(), Some(2_500));
        let mut at_limit = codex_account("claude:b", "b", Path::new("/fixture/b"), false);
        at_limit.provider = ProviderKind::Claude;
        at_limit.readiness = AccountReadiness::Ready;
        at_limit.usage = Some(vapor_proto::UsageSnapshot {
            observed_at_secs: now,
            five_hour: None,
            weekly: Some(vapor_proto::QuotaWindow {
                used: vapor_proto::BasisPoints(10_000),
                resets_at_secs: Some(now + 1_000),
                window_secs: 604_800,
            }),
            groups: Vec::new(),
            earned_reset_available: false,
        });
        let mut limited = codex_account("claude:l", "l", Path::new("/fixture/l"), false);
        limited.provider = ProviderKind::Claude;
        limited.readiness = AccountReadiness::Limited {
            resets_at_secs: Some(now + 500),
            reason: "rate limit".to_string(),
        };
        let mut signed_out = codex_account("claude:c", "c", Path::new("/fixture/c"), false);
        signed_out.provider = ProviderKind::Claude;
        signed_out.readiness = AccountReadiness::SignedOut;
        let other_provider = codex_account("codex:other", "other", Path::new("/fixture/o"), false);

        assert_eq!(
            no_eligible_harness_error(
                ProviderKind::Claude,
                &[
                    held,
                    timed_held,
                    at_limit,
                    limited,
                    signed_out,
                    other_provider.clone()
                ],
                now
            ),
            "No eligible harness for `claude` (2 held, 2 at limit, 1 signed out). Run `vapor harness ls` to check availability."
        );
        // Provider with no matching harnesses preserves the generic message.
        assert_eq!(
            no_eligible_harness_error(ProviderKind::Antigravity, &[other_provider], now),
            "No eligible harness for `antigravity`. Run `vapor harness ls` to check availability."
        );
        // Expired 100% window is not counted as at limit and falls back to the generic message.
        let mut expired = codex_account("claude:e", "e", Path::new("/fixture/e"), false);
        expired.provider = ProviderKind::Claude;
        expired.readiness = AccountReadiness::Ready;
        expired.usage = Some(vapor_proto::UsageSnapshot {
            observed_at_secs: 500,
            five_hour: None,
            weekly: Some(vapor_proto::QuotaWindow {
                used: vapor_proto::BasisPoints(10_000),
                resets_at_secs: Some(1_000),
                window_secs: 604_800,
            }),
            groups: Vec::new(),
            earned_reset_available: false,
        });
        assert_eq!(
            no_eligible_harness_error(ProviderKind::Claude, &[expired], now),
            "No eligible harness for `claude`. Run `vapor harness ls` to check availability."
        );
    }

    #[test]
    fn claude_launch_skips_signed_out_harnesses_and_reports_them() {
        let store = LocalPoolStore::in_memory();
        let make_claude = |id: &str, label: &str| {
            let mut acc = codex_account(id, label, Path::new("/fixture/claude"), false);
            acc.provider = ProviderKind::Claude;
            acc
        };
        let mut held = make_claude("claude:held", "held");
        held.readiness = AccountReadiness::Held {
            reason: "assigned elsewhere".into(),
        };
        let first = make_claude("claude:first", "first");
        let second = make_claude("claude:second", "second");
        let third = make_claude("claude:third", "third");
        for acc in [&first, &held, &second, &third] {
            store.upsert_account(acc.clone()).unwrap();
        }

        let observed = Arc::new(Mutex::new(Vec::<AccountId>::new()));
        let observed_cb = Arc::clone(&observed);
        let config = RunnerConfig::new(ProviderKind::Claude, "/fixture/project");
        let req = AcquireLeaseRequest {
            session_id: config.session_id.clone(),
            host_id: config.host_id.clone(),
            provider: ProviderKind::Claude,
            tier: config.tier,
            exclude_accounts: Vec::new(),
            allow_model_fallback: true,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 60,
        };
        let runner = PtySessionRunner::new(config, store)
            .with_claude_auth_check(|acc| Some(acc.id.0 == "claude:third"))
            .with_claude_signed_out_callback(move |id| {
                observed_cb.lock().unwrap().push(id.clone());
            });

        let lease = runner.acquire(req, None).unwrap().unwrap();
        assert_eq!(lease.account_id, AccountId("claude:third".into()));
        let reported = observed.lock().unwrap().clone();
        assert!(reported.contains(&AccountId("claude:first".into())));
        assert!(reported.contains(&AccountId("claude:second".into())));
        assert!(!reported.contains(&AccountId("claude:third".into())));

        // Skipped harnesses must have their temporary leases released.
        let snap = runner.transport.snapshot().unwrap();
        assert_eq!(snap.leases.len(), 1);
        assert_eq!(snap.leases[0].account_id, AccountId("claude:third".into()));
    }

    #[test]
    fn claude_launch_fails_cleanly_when_all_harnesses_are_signed_out() {
        let store = LocalPoolStore::in_memory();
        let make_claude = |id: &str, label: &str| {
            let mut acc = codex_account(id, label, Path::new("/fixture/claude"), false);
            acc.provider = ProviderKind::Claude;
            acc
        };
        let mut held = make_claude("claude:held", "held");
        held.readiness = AccountReadiness::Held {
            reason: "maintenance".into(),
        };
        store.upsert_account(held).unwrap();
        store
            .upsert_account(make_claude("claude:first", "first"))
            .unwrap();
        store
            .upsert_account(make_claude("claude:second", "second"))
            .unwrap();

        let mut config = RunnerConfig::new(ProviderKind::Claude, "/fixture/project");
        config.pin_initial_provider = true;
        let runner = PtySessionRunner::new(config, store)
            .with_claude_auth_check(|_| Some(false))
            .with_spawn_customizer(|_, _| panic!("must not spawn a signed-out Claude harness"));
        let transport = Arc::clone(&runner.transport);

        let err = runner.run_with_writer(Vec::new(), None).unwrap_err();
        assert_eq!(
            err,
            "No eligible harness for `claude` (1 held, 2 signed out). Run `vapor harness ls` to check availability."
        );
        assert!(transport.snapshot().unwrap().leases.is_empty());
    }

    #[test]
    fn claude_launch_auth_check_respects_unknown_status_and_passthrough_args() {
        assert!(claude_launch_skips_auth_check(&[
            "auth".into(),
            "login".into()
        ]));
        assert!(claude_launch_skips_auth_check(&[
            "--debug".into(),
            "auth".into(),
            "login".into()
        ]));
        assert!(claude_launch_skips_auth_check(&["--version".into()]));
        assert!(claude_launch_skips_auth_check(&["-h".into()]));
        assert!(!claude_launch_skips_auth_check(&[]));
        assert!(!claude_launch_skips_auth_check(&["-p".into(), "-h".into()]));
        assert!(!claude_launch_skips_auth_check(&[
            "--model".into(),
            "opus".into()
        ]));
        assert!(!claude_launch_skips_auth_check(&[
            "--".into(),
            "auth".into()
        ]));

        let make_store = || {
            let store = LocalPoolStore::in_memory();
            let mut acc = codex_account("claude:only", "only", Path::new("/fixture/claude"), false);
            acc.provider = ProviderKind::Claude;
            store.upsert_account(acc).unwrap();
            store
        };

        // Unknown / unreadable status fails open so transient CLI errors never block launch.
        let config = RunnerConfig::new(ProviderKind::Claude, "/fixture/project");
        let req = AcquireLeaseRequest {
            session_id: config.session_id.clone(),
            host_id: config.host_id.clone(),
            provider: ProviderKind::Claude,
            tier: config.tier,
            exclude_accounts: Vec::new(),
            allow_model_fallback: true,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 60,
        };
        let runner = PtySessionRunner::new(config, make_store()).with_claude_auth_check(|_| None);
        let lease = runner.acquire(req.clone(), None).unwrap().unwrap();
        assert_eq!(lease.account_id, AccountId("claude:only".into()));
        runner.transport.release_lease(lease.token).unwrap();

        // `vapor claude auth login` bypasses the initial signed-out check.
        let mut auth_cfg = RunnerConfig::new(ProviderKind::Claude, "/fixture/project");
        auth_cfg.extra_args = vec!["auth".into(), "login".into()];
        let auth_runner =
            PtySessionRunner::new(auth_cfg, make_store()).with_claude_auth_check(|_| Some(false));
        let lease = auth_runner.acquire(req, None).unwrap().unwrap();
        assert_eq!(lease.account_id, AccountId("claude:only".into()));
    }

    #[test]
    fn claude_rotation_skips_signed_out_candidate_and_falls_back_cross_provider() {
        let store = LocalPoolStore::in_memory();
        let mut signed_out =
            codex_account("claude:stale", "stale", Path::new("/fixture/claude"), false);
        signed_out.provider = ProviderKind::Claude;
        let codex = codex_account("codex:backup", "backup", Path::new("/fixture/codex"), false);
        store.upsert_account(signed_out).unwrap();
        store.upsert_account(codex).unwrap();

        let config = RunnerConfig::new(ProviderKind::Claude, "/fixture/project");
        let req = AcquireLeaseRequest {
            session_id: config.session_id.clone(),
            host_id: config.host_id.clone(),
            provider: ProviderKind::Claude,
            tier: config.tier,
            exclude_accounts: Vec::new(),
            allow_model_fallback: true,
            allow_cross_provider: true,
            has_queued_images: false,
            ttl_secs: 60,
        };
        let runner = PtySessionRunner::new(config, store).with_claude_auth_check(|_| Some(false));

        let lease = runner
            .acquire(req, Some(&mut Default::default()))
            .unwrap()
            .unwrap();
        assert_eq!(lease.account_id, AccountId("codex:backup".into()));
        assert_eq!(lease.provider, ProviderKind::Codex);
        assert_eq!(runner.transport.snapshot().unwrap().leases.len(), 1);
    }

    #[test]
    fn claude_launch_guard_terminates_if_transport_ignores_exclusions() {
        struct StickyTransport {
            account: AccountRecord,
            released: Mutex<Vec<LeaseToken>>,
        }
        impl PoolTransport for StickyTransport {
            fn acquire_lease(
                &self,
                req: AcquireLeaseRequest,
            ) -> Result<Option<vapor_proto::Lease>, String> {
                Ok(Some(vapor_proto::Lease {
                    token: LeaseToken(7),
                    session_id: req.session_id,
                    host_id: req.host_id,
                    account_id: self.account.id.clone(),
                    provider: ProviderKind::Claude,
                    tier: req.tier,
                    acquired_at_secs: 1,
                    expires_at_secs: 60,
                }))
            }
            fn renew_lease(&self, _token: LeaseToken, _ttl_secs: u64) -> Result<bool, String> {
                Ok(true)
            }
            fn release_lease(&self, token: LeaseToken) -> Result<(), String> {
                self.released.lock().unwrap().push(token);
                Ok(())
            }
            fn list_accounts(&self) -> Result<Vec<AccountRecord>, String> {
                Ok(vec![self.account.clone()])
            }
        }

        let mut account =
            codex_account("claude:stuck", "stuck", Path::new("/fixture/claude"), false);
        account.provider = ProviderKind::Claude;
        let config = RunnerConfig::new(ProviderKind::Claude, "/fixture/project");
        let req = AcquireLeaseRequest {
            session_id: config.session_id.clone(),
            host_id: config.host_id.clone(),
            provider: ProviderKind::Claude,
            tier: config.tier,
            exclude_accounts: Vec::new(),
            allow_model_fallback: true,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 60,
        };
        let transport = StickyTransport {
            account,
            released: Mutex::new(Vec::new()),
        };
        let runner =
            PtySessionRunner::new(config, transport).with_claude_auth_check(|_| Some(false));
        assert!(runner.acquire(req, None).unwrap().is_none());
        assert_eq!(
            runner.transport.released.lock().unwrap().as_slice(),
            &[LeaseToken(7), LeaseToken(7)]
        );
    }

    #[test]
    fn mission_route_is_preserved_when_exhausted_rotation_finds_only_signed_out_claude() {
        const TEST: &str = "swap::tests::mission_route_is_preserved_when_exhausted_rotation_finds_only_signed_out_claude";
        if std::env::var_os("VAPOR_TEST_MISSION_SIGNED_OUT_CHILD").is_none() {
            let home = unique_temp_dir("mission-route-preserved");
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env("VAPOR_TEST_MISSION_SIGNED_OUT_CHILD", "1")
                .env("HOME", &home)
                .env("PATH", format!("{}:/usr/bin:/bin", home.display()))
                .env_remove("VAPOR_CLAUDE_BIN")
                .env_remove("VAPOR_AGY_BIN")
                .env_remove("OH_AGY_BIN")
                .output()
                .unwrap();
            let _ = fs::remove_dir_all(&home);
            assert!(
                result.status.success(),
                "{} {}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let first_dir = home.join("claude-first");
        let second_dir = home.join("claude-second");
        let agy_dir = home.join(".gemini/antigravity-cli");
        fs::create_dir_all(&first_dir).unwrap();
        fs::create_dir_all(&second_dir).unwrap();
        fs::create_dir_all(&agy_dir).unwrap();
        fs::write(
            first_dir.join("status"),
            r#"{"loggedIn":true,"apiProvider":"firstParty","authMethod":"claude.ai","orgId":"test","accountId":"first"}"#,
        )
        .unwrap();
        fs::write(
            second_dir.join("status"),
            r#"{"loggedIn":true,"apiProvider":"firstParty","authMethod":"claude.ai","orgId":"test","accountId":"second"}"#,
        )
        .unwrap();
        write_script(
            &home.join("claude"),
            r#"#!/bin/sh
if [ "$1" = auth ]; then
    cat "$CLAUDE_CONFIG_DIR/status"
    exit 0
fi
read -r request
echo '{"type":"control_response","response":{"request_id":"vapor-models","response":{"models":[{"value":"fable","resolvedModel":"claude-fable-20-1","supportedEffortLevels":["high","max"]}]}}}'
"#,
        );
        write_script(
            &home.join("agy"),
            r#"#!/bin/sh
if [ "$1" = models ]; then
    printf 'gemini-22-neon-xhigh\tNeon\ngemini-22-carbon-high\tCarbon\n'
    exit 0
fi
exit 1
"#,
        );

        let store = LocalPoolStore::in_memory();
        let installation = vapor_providers::host_identity::load_or_create_host_id(&home).unwrap();
        let mut first = codex_account("claude:first", "First", &first_dir, false);
        first.provider = ProviderKind::Claude;
        first.host_id = Some(installation.clone());
        first.pinned_host = Some(HostId("local".into()));
        let mut second = codex_account("claude:second", "Second", &second_dir, false);
        second.provider = ProviderKind::Claude;
        second.host_id = Some(installation);
        second.pinned_host = Some(HostId("local".into()));
        let mut agy = codex_account("agy:other", "Other", &agy_dir, false);
        agy.provider = ProviderKind::Antigravity;
        for acc in [first, second, agy] {
            store.upsert_account(acc).unwrap();
        }

        let mut config = RunnerConfig::new(ProviderKind::Claude, home.to_string_lossy());
        config.mission_class = Some(WorkClass::Taste);
        let recorded = serde_json::json!({"choice":"frontier","family_order":["fable","carbon"]});
        config.launch_orders = Some(
            vapor_core::mission_routing::admitted_choice(&recorded, WorkClass::Taste).unwrap(),
        );
        let initial_req = AcquireLeaseRequest {
            session_id: config.session_id.clone(),
            host_id: config.host_id.clone(),
            provider: ProviderKind::Claude,
            tier: config.tier,
            exclude_accounts: Vec::new(),
            allow_model_fallback: false,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 60,
        };
        let runner = PtySessionRunner::new(config, store);

        // Initial routed acquire selects claude:first and records mission_route.
        let initial = runner.acquire(initial_req.clone(), None).unwrap().unwrap();
        assert_eq!(initial.account_id, AccountId("claude:first".into()));
        let initial_route = runner.mission_route.borrow().clone().unwrap();

        // claude:second signs out while its model offer is cached. Rotation must skip it,
        // return Ok(None), and keep mission_route intact so later rewalks still enforce
        // allow_cross_provider=false instead of switching to agy:other.
        fs::write(
            second_dir.join("status"),
            r#"{"loggedIn":false,"authMethod":"none"}"#,
        )
        .unwrap();
        let mut rotate_req = initial_req;
        rotate_req
            .exclude_accounts
            .push(AccountId("claude:first".into()));
        assert!(
            runner
                .acquire(rotate_req.clone(), Some(&mut Default::default()))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            runner.mission_route.borrow().as_ref(),
            Some(&initial_route),
            "exhausted rotation must not clear mission_route"
        );
        // A follow-up rewalk with allow_cross_provider=false must still stay off agy:other.
        assert!(
            runner
                .acquire(rotate_req, Some(&mut Default::default()))
                .unwrap()
                .is_none()
        );
        assert_eq!(runner.mission_route.borrow().as_ref(), Some(&initial_route));
    }

    #[test]
    fn a_failed_first_client_closes_the_started_session_and_a_replacement_does_not() {
        let store = LocalPoolStore::in_memory();
        let folder = tempfile::tempdir().unwrap();
        let account = codex_account("codex:fixture", "Fixture", folder.path(), false);
        store.upsert_account(account.clone()).unwrap();
        let config = RunnerConfig::new(ProviderKind::Codex, folder.path().to_string_lossy());
        let lease = vapor_proto::Lease {
            token: vapor_proto::LeaseToken(1),
            session_id: config.session_id.clone(),
            host_id: config.host_id.clone(),
            account_id: account.id,
            provider: ProviderKind::Codex,
            tier: config.tier,
            acquired_at_secs: 1,
            expires_at_secs: 120,
        };
        let (send, events) = mpsc::channel();
        let runner = PtySessionRunner::new(config, store)
            .with_spawn_customizer(|_, mut spec| {
                spec.program = Path::new(&spec.cwd)
                    .join("missing-client")
                    .to_string_lossy()
                    .into_owned();
                spec
            })
            .with_event_callback(move |event| send.send(event).unwrap());
        for initial in [true, false] {
            assert!(runner.spawn_for_lease(&lease, initial).is_err());
        }
        let events: Vec<_> = events.try_iter().collect();
        assert!(matches!(
            events.as_slice(),
            [PoolEvent::SessionStarted { session_id, .. },
             PoolEvent::SessionEnded { session_id: ended, exit_code: 1, .. }]
                 if session_id == ended && *ended == lease.session_id
        ));
    }

    #[test]
    fn a_resume_without_a_child_leaves_the_claim_for_liveness_recovery() {
        let store = LocalPoolStore::in_memory();
        let folder = tempfile::tempdir().unwrap();
        let profile = folder.path().join("profile");
        let cwd = folder.path().to_str().unwrap();
        let id = "0f8e6c1a-1111-4222-8333-444455556666";
        let source = vapor_providers::claude::conversation_path(&profile, cwd, id);
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::write(&source, "{\"type\":\"user\"}\n").unwrap();
        let account = claude_account("claude:work", &profile, AccountReadiness::Ready);
        store.upsert_account(account.clone()).unwrap();
        let mut config = RunnerConfig::new(ProviderKind::Claude, cwd);
        config.resume = Some(ResumeConversation {
            id: id.into(),
            account: account.id.clone(),
        });
        let lease = vapor_proto::Lease {
            token: vapor_proto::LeaseToken(1),
            session_id: config.session_id.clone(),
            host_id: config.host_id.clone(),
            account_id: account.id,
            provider: ProviderKind::Claude,
            tier: config.tier,
            acquired_at_secs: 1,
            expires_at_secs: 120,
        };
        let (send, events) = mpsc::channel();
        let runner = PtySessionRunner::new(config, store)
            .with_spawn_customizer(|_, mut spec| {
                spec.program = Path::new(&spec.cwd)
                    .join("missing-client")
                    .to_string_lossy()
                    .into_owned();
                spec
            })
            .with_event_callback(move |event| send.send(event).unwrap());
        assert!(runner.spawn_for_lease(&lease, true).is_err());
        assert!(source.exists());
        let events: Vec<_> = events.try_iter().collect();
        assert!(
            matches!(events.as_slice(), [PoolEvent::SessionStarted { .. }]),
            "{events:?}"
        );
    }

    #[test]
    fn a_pinned_launch_rechecks_the_lease_and_enrollment_before_spawn() {
        let store = LocalPoolStore::in_memory();
        let account = codex_account("codex:other", "Other", Path::new("/fixture/other"), false);
        store.upsert_account(account.clone()).unwrap();
        let mut config = RunnerConfig::new(ProviderKind::Claude, "/fixture/project");
        config.pin_initial_provider = true;
        let mut lease = vapor_proto::Lease {
            token: vapor_proto::LeaseToken(1),
            session_id: config.session_id.clone(),
            host_id: config.host_id.clone(),
            account_id: account.id,
            provider: ProviderKind::Codex,
            tier: config.tier,
            acquired_at_secs: 1,
            expires_at_secs: 120,
        };
        let runner = PtySessionRunner::new(config, store)
            .with_spawn_customizer(|_, _| panic!("built a launch for a different provider"));
        // A different provider in a daemon reply and a changed enrollment
        // after acquisition must both stop before constructing client arguments.
        assert!(runner.spawn_for_lease(&lease, true).is_err());
        lease.provider = ProviderKind::Claude;
        assert!(runner.spawn_for_lease(&lease, true).is_err());
    }

    #[test]
    fn pinned_claude_dispatch_prefers_capacity_without_guessing_the_default_model() {
        use vapor_proto::{BasisPoints, QuotaGroup, QuotaWindow};

        let store = LocalPoolStore::in_memory();
        let now = now_secs();
        let full = QuotaWindow {
            used: BasisPoints::from_percent(100),
            resets_at_secs: Some(now + 3600),
            window_secs: 604800,
        };
        let mut limited = codex_account("claude:a", "A", Path::new("/fixture/a"), false);
        limited.provider = ProviderKind::Claude;
        limited.usage = Some(UsageSnapshot {
            observed_at_secs: now,
            groups: vec![QuotaGroup {
                name: "fable".into(),
                models: vec![], // A daemon predating per-family attribution.
                weekly: Some(full.clone()),
                five_hour: None,
            }],
            ..UsageSnapshot::default()
        });
        store.upsert_account(limited.clone()).unwrap();
        let mut available = limited.clone();
        available.id = AccountId("claude:b".into());
        available.usage = None;
        store.upsert_account(available.clone()).unwrap();
        let other = codex_account("codex:c", "C", Path::new("/fixture/c"), false);
        store.upsert_account(other.clone()).unwrap();

        let config = RunnerConfig::new(ProviderKind::Claude, "/fixture/project");
        let request = AcquireLeaseRequest {
            session_id: config.session_id.clone(),
            host_id: config.host_id.clone(),
            provider: ProviderKind::Claude,
            tier: ModelTier::Standard,
            exclude_accounts: vec![],
            has_queued_images: false,
            allow_model_fallback: false,
            allow_cross_provider: true,
            ttl_secs: 300,
        };
        let runner = PtySessionRunner::new(config, store);
        let acquire = |request| {
            runner.acquire(request, None).unwrap().map(|lease| {
                runner.transport.release_lease(lease.token).unwrap();
                lease.account_id
            })
        };
        assert_eq!(acquire(request.clone()), Some(available.id.clone()));
        let mut retry = request.clone();
        retry.exclude_accounts.push(available.id);
        // A capped family on the only remaining Claude account does not prove its
        // default model is capped, or authorize switching the requested provider.
        assert_eq!(acquire(retry.clone()), Some(limited.id.clone()));

        limited.usage.as_mut().unwrap().weekly = Some(full);
        runner.transport.upsert_account(limited).unwrap();
        assert_eq!(acquire(retry.clone()), Some(other.id));
        retry.allow_cross_provider = false;
        assert_eq!(acquire(retry), None);
    }

    /// Isolate process-wide provider search paths while exercising the production lease,
    /// discovery, PTY, and cross-provider handoff without contacting a subscription.
    #[test]
    fn routed_pty_preserves_the_work_class_across_provider_limits() {
        const TEST: &str =
            "swap::tests::routed_pty_preserves_the_work_class_across_provider_limits";
        if std::env::var_os("VAPOR_TEST_MISSION_ROUTE_CHILD").is_none() {
            let home = unique_temp_dir("routed-pty");
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env("VAPOR_TEST_MISSION_ROUTE_CHILD", "1")
                .env("HOME", &home)
                .env("PATH", format!("{}:/usr/bin:/bin", home.display()))
                .env_remove("VAPOR_CLAUDE_BIN")
                .env_remove("VAPOR_AGY_BIN")
                .env_remove("OH_AGY_BIN")
                .output()
                .unwrap();
            let _ = fs::remove_dir_all(&home);
            assert!(
                result.status.success(),
                "{} {}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let claude = home.join("claude-profile");
        let agy = home.join(".gemini/antigravity-cli");
        fs::create_dir_all(&claude).unwrap();
        fs::create_dir_all(&agy).unwrap();
        frame_file(&home, "limit", vapor_vt::samples::CLAUDE_LIMIT_MENU);
        frame_file(&home, "ready", vapor_vt::samples::ANTIGRAVITY_IDLE);
        write_script(
            &home.join("claude"),
            r#"#!/bin/sh
if [ "$1" = auth ]; then
    echo '{"loggedIn":true,"apiProvider":"firstParty","authMethod":"claude.ai","orgId":"test","accountId":"fixture"}'
elif [ ! -t 0 ]; then
    read -r request
    echo '{"type":"control_response","response":{"request_id":"vapor-models","response":{"models":[{"value":"fable","resolvedModel":"claude-fable-20-1","supportedEffortLevels":["high","max"]}]}}}'
else
    printf '%s\n' "$@" > "$HOME/actual-claude"
    cat "$HOME/limit.frame"
    exec sleep 4
fi
"#,
        );
        write_script(
            &home.join("agy"),
            // A shell script: a Python one cost an interpreter start inside the
            // session's three-second admission wait.
            r#"#!/bin/sh
if [ "$1" = models ]; then
    printf 'gemini-22-neon-xhigh\tNeon\ngemini-22-carbon-high\tCarbon\n'
    exit 0
fi
( sleep 4; kill -KILL $$ ) </dev/null >/dev/null 2>&1 &
watchdog=$!
trap 'kill $watchdog 2>/dev/null' EXIT
stty -echo
printf '%s\n' "$@" > "$HOME/actual-agy"
cat "$HOME/ready.frame"
IFS= read -r line
case "$line" in *json*) exit 0 ;; *) exit 1 ;; esac
"#,
        );
        let store = LocalPoolStore::in_memory();
        let installation = vapor_providers::host_identity::load_or_create_host_id(&home).unwrap();
        let mut first = codex_account("claude:fixture", "Fixture", &claude, false);
        first.provider = ProviderKind::Claude;
        first.host_id = Some(installation);
        first.pinned_host = Some(HostId("local".into()));
        store.upsert_account(first).unwrap();
        let mut second = codex_account("agy:fixture", "Fixture", &agy, false);
        second.provider = ProviderKind::Antigravity;
        store.upsert_account(second).unwrap();
        let mut config = RunnerConfig::new(ProviderKind::Codex, home.to_str().unwrap());
        config.mission_class = Some(WorkClass::Taste);
        let recorded = serde_json::json!({"choice":"frontier","family_order":["fable","carbon"]});
        config.launch_orders = Some(
            vapor_core::mission_routing::admitted_choice(&recorded, WorkClass::Taste).unwrap(),
        );
        // The admitted order still picks Fable, then Carbon on rotation. The file offers neither.
        let preferences = vapor_providers::mission_routing::preference_path(&home);
        fs::create_dir_all(preferences.parent().unwrap()).unwrap();
        fs::write(
            preferences,
            r#"{"version":1,"taste":["opus"],"complex":["opus"],"routine":["opus"]}"#,
        )
        .unwrap();
        let run = "mission-1234567890abcdef1234567890abcdef";
        vapor_providers::mission_receipts::prepare(&home, run).unwrap();
        config.mission_run_id = Some(run.into());
        config.handoff_dir = home.join("handoffs");
        config.admission_timeout = Duration::from_secs(3);
        // The fixture prints one complete frame, then waits for the handoff line.
        config.pace.enter_delay = Duration::from_millis(10);
        // A Mission pass has no inbox: a message handed to it is neither typed nor
        // reported, and the session never says it would take one.
        let (inbox_tx, inbox_rx) = mpsc::channel();
        inbox_tx
            .send(InboxMessage::simple("landing/1/merged", "json"))
            .unwrap();
        let inbox_settled = Arc::new(Mutex::new(Vec::new()));
        let inbox_sink = Arc::clone(&inbox_settled);
        let inbox_idle = Arc::new(AtomicBool::new(false));
        let outcome = PtySessionRunner::new(config, store)
            .with_inbox(
                inbox_rx,
                move |id, outcome| inbox_sink.lock().unwrap().push((id, outcome)),
                Arc::clone(&inbox_idle),
            )
            .run_with_writer(BufWriter::default(), None)
            .unwrap();
        assert_eq!(*inbox_settled.lock().unwrap(), []);
        assert!(!inbox_idle.load(Ordering::Relaxed));
        assert!(inbox_tx.send(InboxMessage::simple("x", "y")).is_err());
        assert_eq!(outcome.swap_epoch, SwapEpoch(1));
        assert_eq!(outcome.exit_code, 0);
        assert_eq!(outcome.active_provider, ProviderKind::Antigravity);
        let first = fs::read_to_string(home.join("actual-claude")).unwrap();
        assert!(first.contains("--model\nclaude-fable-20-1\n--effort\nmax"));
        assert!(first.contains(r#"{"skipWorkflowUsageWarning":true}"#));
        // Both clients get the primer, the one after the switch included.
        assert!(first.contains("--append-system-prompt\nVapor started this session."));
        let second = fs::read_to_string(home.join("actual-agy")).unwrap();
        assert!(second.contains("--add-dir\n"), "{second}");
        assert!(second.contains("--model\ngemini-22-carbon-high"));
        assert!(second.contains("--effort\nhigh"));
        let history = mission_routing::run_routes(&home, run).unwrap();
        assert_eq!(
            history
                .iter()
                .map(|r| r.requested_model.as_str())
                .collect::<Vec<_>>(),
            ["claude-fable-20-1", "gemini-22-carbon-high"]
        );
        assert!(history.iter().all(|r| r.observed_model.is_none()));
    }

    #[test]
    fn mission_source_discovery_stops_on_a_match_lease_change_or_bounded_misses() {
        // A delayed transcript opens after both initial samples. Use a fake
        // wait to avoid depending on the scheduler or the service's clock.
        for (first, found, cancelled, expected, active) in [
            (true, 1, None, 1, true),
            (true, 3, None, 3, true),
            (true, 3, Some(1), 1, false),
            (true, 3, Some(2), 2, false),
            (true, 9, None, 7, true),
            (false, 9, None, 1, true),
        ] {
            let mut probes = 0;
            let mut waits = Vec::new();
            assert_eq!(
                discover_mission_source(
                    first,
                    || {
                        probes += 1;
                        probes == found
                    },
                    |delay| {
                        waits.push(delay.as_millis());
                        cancelled != Some(waits.len())
                    }
                ),
                active
            );
            assert_eq!(probes, expected);
            assert_eq!(waits, [50, 100, 200, 400, 800, 1600][..waits.len()]);
        }
    }

    /// A Mission pass whose client checkpointed and exited within a moment of starting
    /// left `segment-1` without `source-1` when the lease heartbeat's sampler thread had
    /// not run yet. The daemon could not measure the pass and retried five minutes later,
    /// which failed the release smoke test with "second pass did not settle". Check in
    /// the launch callback, before the sampler starts, without a Trail executable.
    #[test]
    fn mission_pass_that_ends_at_once_still_names_its_transcript() {
        const TEST: &str = "swap::tests::mission_pass_that_ends_at_once_still_names_its_transcript";
        if std::env::var_os("VAPOR_TEST_MISSION_SOURCE_CHILD").is_none() {
            let home = unique_temp_dir("mission-source");
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env("VAPOR_TEST_MISSION_SOURCE_CHILD", "1")
                .env("HOME", &home)
                .env("PATH", format!("{}:/usr/bin:/bin", home.display()))
                .env_remove("VAPOR_CLAUDE_BIN")
                .output()
                .unwrap();
            let _ = fs::remove_dir_all(&home);
            assert!(
                result.status.success(),
                "{} {}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        assert!(vapor_providers::trail::executable_path().is_err());
        let claude = home.join("claude-profile");
        fs::create_dir_all(&claude).unwrap();
        write_script(
            &home.join("claude"),
            r#"#!/bin/sh
if [ "$1" = auth ]; then
    echo '{"loggedIn":true,"apiProvider":"firstParty","authMethod":"claude.ai","orgId":"test","accountId":"fixture"}'
elif [ ! -t 0 ]; then
    read -r request
    echo '{"type":"control_response","response":{"request_id":"vapor-models","response":{"models":[{"value":"fable","resolvedModel":"claude-fable-20-1","supportedEffortLevels":["high","max"]}]}}}'
fi
"#,
        );
        let store = LocalPoolStore::in_memory();
        let installation = vapor_providers::host_identity::load_or_create_host_id(&home).unwrap();
        let mut account = codex_account("claude:fixture", "Fixture", &claude, false);
        account.provider = ProviderKind::Claude;
        account.host_id = Some(installation);
        account.pinned_host = Some(HostId("local".into()));
        store.upsert_account(account).unwrap();
        let mut config = RunnerConfig::new(ProviderKind::Claude, home.to_str().unwrap());
        config.mission_class = Some(WorkClass::Taste);
        let run = "mission-0123456789abcdef0123456789abcdef";
        vapor_providers::mission_receipts::prepare(&home, run).unwrap();
        config.mission_run_id = Some(run.into());
        config.admission_timeout = Duration::from_secs(3);
        let launch_home = home.clone();
        let outcome = PtySessionRunner::new(config, store)
            .with_spawn_callback(move |_, _, _, _| {
                assert!(
                    vapor_providers::mission_receipts::sources(&launch_home, run)
                        .unwrap()
                        .is_some_and(|rows| rows.len() == 1)
                );
            })
            .run_with_writer(BufWriter::default(), None)
            .unwrap();
        assert_eq!(outcome.exit_code, 0);
        let sources = vapor_providers::mission_receipts::sources(&home, run)
            .unwrap()
            .expect("every segment of the pass names its transcript");
        let [(_, source)] = sources.as_slice() else {
            panic!("one segment expected: {sources:?}");
        };
        assert_eq!(source.harness, "claude");
        assert_eq!(
            source.path,
            claude
                .canonicalize()
                .unwrap()
                .join("projects")
                .join(vapor_providers::claude::slug_for_cwd(
                    home.to_str().unwrap()
                ))
                .join(format!("{}.jsonl", source.id))
        );
    }

    #[test]
    fn codex_writer_rechecks_an_interrupted_tree_once_and_respects_a_complete_scan() {
        // spec[verify session.rotation.at-limit]
        let dir = unique_temp_dir("codex-writer");
        let sessions = dir.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let cwd = dir.to_str().unwrap();
        let first = sessions.join("rollout-1.jsonl");
        let second = sessions.join("rollout-2.jsonl");
        for (file, id) in [(&first, "client"), (&second, "sibling")] {
            let meta = serde_json::json!({"type":"session_meta","payload":{
                "id":id, "cwd":cwd, "source":"cli", "thread_source":"user"
            }});
            fs::write(file, format!("{meta}\n")).unwrap();
        }
        let owned = Some(vec![first.clone()]);
        let both = Some(vec![first.clone(), second]);
        // A second stable read of one writer cannot settle a conflict
        // between two observations of the original tree.
        assert_eq!(
            conversation_from_scan(
                ProviderKind::Codex,
                cwd,
                Some(&dir),
                WriterScan::Changed,
                || panic!("conflicting observations must end this probe"),
            ),
            None
        );
        for (scans, expected) in [
            (
                vec![None, owned.clone()],
                Some(first.canonicalize().unwrap()),
            ),
            (vec![None, None], None),
            (vec![None, both.clone()], None),
            (vec![both], None),
            (vec![Some(Vec::new())], None),
        ] {
            let mut scans = scans.into_iter();
            let first = scans
                .next()
                .unwrap()
                .map_or(WriterScan::Incomplete, WriterScan::Complete);
            let result =
                conversation_from_scan(ProviderKind::Codex, cwd, Some(&dir), first, || {
                    scans
                        .next()
                        .expect("must accept the result of a complete scan")
                });
            assert_eq!(result, expected);
            assert_eq!(scans.len(), 0);
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn codex_inline_earned_reset_skips_rotation_and_emits_lifecycle_events() {
        assert_codex_inline_earned_reset(true, false);
    }

    #[test]
    fn codex_inline_earned_reset_does_not_claim_another_sessions_rollout() {
        assert_codex_inline_earned_reset(false, false);
    }

    #[test]
    fn codex_inline_earned_reset_refuses_a_writer_in_another_profile() {
        assert_codex_inline_earned_reset(true, true);
    }

    fn assert_codex_inline_earned_reset(open_rollout: bool, foreign: bool) {
        let dir = unique_temp_dir("codex-reset");
        let cfg_a = dir.join("codex-a");
        let cfg_b = dir.join("codex-b");
        let profile = if foreign { &cfg_b } else { &cfg_a };
        let rollout_dir = profile.join("sessions").join("2026");
        fs::create_dir_all(&rollout_dir).unwrap();
        fs::create_dir_all(&cfg_b).unwrap();
        let rollout_file = rollout_dir.join("rollout-1.jsonl");
        for (file, id) in [
            (&rollout_file, "client"),
            (&rollout_dir.join("rollout-2.jsonl"), "other"),
        ] {
            let meta = serde_json::json!({"type":"session_meta","payload":{
                "id":id, "cwd":&*dir, "source":"cli", "thread_source":"user"
            }});
            fs::write(file, format!("{meta}\n")).unwrap();
        }

        // Keep the child and its writable descriptor alive until the reset, even
        // when the process inspection takes longer than a PTY scheduler tick.
        let fifo = dir.join("reset");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let reset = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fifo)
            .unwrap();
        let descriptor = if open_rollout {
            format!("exec 3>>'{}'", rollout_file.display())
        } else {
            String::new()
        };
        // Let the shell display the limit itself. A short-lived helper here
        // would race the ownership check that this test expects to succeed.
        let script = dir.join("mock_codex.sh");
        write_script(
            &script,
            &format!(
                "#!/bin/bash\n\
                 {descriptor}\n\
                 printf '%s' \"$(< '{limit}')\"\n\
                 read -r -t 8 < '{fifo}' || exit 8\n\
                 printf \"\\033[2J\\033[HContinuing after reset\\r\\n\"\n\
                 exit 0\n",
                limit = frame_file(&dir, "limit", vapor_vt::samples::CODEX_USAGE_LIMIT),
                fifo = fifo.display(),
            ),
        );

        let store = LocalPoolStore::in_memory();
        store
            .upsert_account(codex_account("codex:a", "Codex A", &cfg_a, true))
            .unwrap();
        store
            .upsert_account(codex_account("codex:b", "Codex B", &cfg_b, false))
            .unwrap();

        let mut config = RunnerConfig::new(ProviderKind::Codex, dir.to_string_lossy().as_ref());
        config.session_id = SessionId("codex-reset-sess".to_string());
        config.handoff_dir = dir.join("handoffs");

        let events: Arc<Mutex<Vec<PoolEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);
        let claim_calls = Arc::new(AtomicUsize::new(0));
        let claim_calls_cb = Arc::clone(&claim_calls);
        let script_str = script.to_string_lossy().into_owned();

        let out = BufWriter::default();
        let outcome = PtySessionRunner::new(config, store)
            .with_spawn_customizer(move |_acc, mut spec| {
                spec.program = script_str.clone();
                spec.argv.clear();
                spec
            })
            .with_event_callback(move |ev| {
                events_cb.lock().unwrap().push(ev);
            })
            .with_claim_reset_callback(move |acc| {
                claim_calls_cb.fetch_add(1, Ordering::SeqCst);
                writeln!(&reset, "restored").unwrap();
                Some(ClaimResetResponse {
                    account_id: acc.id.clone(),
                    provider: acc.provider,
                    status: ClaimResetStatus::Restored,
                    reason: Some("redeemed".into()),
                    reason_code: None,
                    claim_url: None,
                    source: "native:codex".into(),
                })
            })
            .run_with_writer(out.clone(), None)
            .expect("runner should succeed");

        let captured = out.text();
        assert_eq!(outcome.exit_code, 0, "output:\n{captured}");
        assert_eq!(
            outcome.swap_epoch,
            SwapEpoch(0),
            "rotation should be skipped"
        );
        assert_eq!(outcome.active_account_id, AccountId("codex:a".into()));
        assert_eq!(claim_calls.load(Ordering::SeqCst), 1);
        assert!(
            captured.contains("── Earned reset redeemed on Codex A ──"),
            "expected earned reset banner in:\n{captured}"
        );
        assert!(
            captured.contains(&encode_osc_7501(
                ProgramStatus::Working,
                "Earned reset redeemed on Codex A"
            )),
            "expected OSC 7501 working after reset in:\n{captured}"
        );

        let recorded = events.lock().unwrap();
        assert!(
            recorded
                .iter()
                .any(|e| matches!(e, PoolEvent::SessionStarted { .. })),
            "expected SessionStarted event: {recorded:?}"
        );
        assert!(
            recorded.iter().any(|e| matches!(
                e,
                PoolEvent::LimitHit {
                    resolved_by_reset: true,
                    ..
                }
            )),
            "expected resolved LimitHit event: {recorded:?}"
        );
        let ended = recorded.iter().find_map(|e| match e {
            PoolEvent::SessionEnded {
                exit_code,
                transcript_path,
                ..
            } => Some((*exit_code, transcript_path.clone())),
            _ => None,
        });
        assert_eq!(
            ended,
            Some((
                0,
                (open_rollout && !foreign).then(|| rollout_file
                    .canonicalize()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned())
            ))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_antigravity_session_gets_its_first_prompt_from_the_interactive_option() {
        // `agy` refuses a bare prompt argument and exits with status 2.
        let dir = unique_temp_dir("agy-first-prompt");
        let script = dir.join("agy.sh");
        write_script(
            &script,
            r#"#!/bin/sh
set -eu
for last do :; done
case $last in
    --prompt-interactive=*) printf '%s' "${last#--prompt-interactive=}" > "$TEST_PROMPT_RECEIPT" ;;
    *) exit 2 ;;
esac
"#,
        );
        let program = script.to_string_lossy().into_owned();
        let store = LocalPoolStore::in_memory();
        let mut account = codex_account("agy:a", "Antigravity A", &dir.join("a"), false);
        account.provider = ProviderKind::Antigravity;
        store.upsert_account(account).unwrap();

        let prefix = "    --flag-like prompt\n\nAttached files:\n- /tmp/a b.png \"\\";
        let padding = "x".repeat(vapor_core::dispatch::MAX_DIRECT_PROMPT_BYTES - prefix.len() - 1);
        let prompt = format!("{prefix}{padding}\n");
        let receipt = dir.join("prompt.txt");
        let mut config =
            RunnerConfig::new(ProviderKind::Antigravity, dir.to_string_lossy().as_ref());
        config.initial_prompt = Some(prompt.to_string());
        config.pace = Pace::default().faster(10);
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen_cb = Arc::clone(&seen);
        let receipt_path = receipt.clone();
        let outcome = PtySessionRunner::new(config, store)
            .with_spawn_customizer(move |_, mut spec| {
                seen_cb.lock().unwrap().clone_from(&spec.argv);
                spec.program = program.clone();
                spec.env.push((
                    "TEST_PROMPT_RECEIPT".into(),
                    receipt_path.to_string_lossy().into_owned(),
                ));
                spec
            })
            .run_with_writer(BufWriter::default(), None)
            .expect("session runs");
        assert_eq!(outcome.exit_code, 0);

        let argv = seen.lock().unwrap().clone();
        assert_eq!(
            argv.last().map(String::as_str),
            Some(format!("--prompt-interactive={prompt}").as_str())
        );
        assert!(!argv.iter().any(|a| a == "--" || a == &prompt));
        assert_eq!(fs::read_to_string(receipt).unwrap(), prompt);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn initial_prompt_only_on_first_spawn_and_handoff_emits_pool_event() {
        let dir = unique_temp_dir("initial-prompt-handoff");
        let cfg_a = dir.join("claude-a");
        let cfg_b = dir.join("claude-b");
        fs::create_dir_all(&cfg_a).unwrap();
        fs::create_dir_all(&cfg_b).unwrap();

        let script_a = dir.join("mock_a.sh");
        write_script(
            &script_a,
            &format!(
                "#!/bin/sh\n\
                 cat '{limit}'\n\
                 while IFS= read -r line; do :; done\n",
                limit = frame_file(&dir, "limit", vapor_vt::samples::CODEX_USAGE_LIMIT)
            ),
        );

        // Admission precedes retiring A; B must stay alive until it receives
        // the handoff instead of racing the runner with a fixed exit timer.
        let script_b = dir.join("mock_b.sh");
        write_script(
            &script_b,
            &format!(
                "#!/bin/sh\n\
                 stty -echo\n\
                 printf '\\033[?1049h\\033[?1000h\\033[?1006h\\033[>7u'\n\
                 cat '{idle}'\n\
                 IFS= read -r line || exit 1\n\
                 printf \"\\033[2J\\033[HRECEIVED_HANDOFF: %s\\r\\n\" \"$line\"\n\
                 exit 0\n",
                idle = frame_file(&dir, "idle", vapor_vt::samples::CODEX_IDLE)
            ),
        );

        let store = LocalPoolStore::in_memory();
        store
            .upsert_account(codex_account("codex:a", "Codex A", &cfg_a, false))
            .unwrap();
        store
            .upsert_account(codex_account("codex:b", "Codex B", &cfg_b, false))
            .unwrap();

        let mut config = RunnerConfig::new(ProviderKind::Codex, dir.to_string_lossy().as_ref());
        config.session_id = SessionId("prompt-handoff-sess".to_string());
        let reviewed = [
            "--sandbox",
            "workspace-write",
            "--ask-for-approval",
            "on-request",
            "-c",
            r#"approvals_reviewer="auto_review""#,
        ]
        .map(str::to_string)
        .to_vec();
        config.extra_args = reviewed.clone();
        config.handoff_dir = dir.join("handoffs");
        config.initial_prompt = Some("--flag-like prompt text".to_string());
        config.pace.enter_delay = Duration::from_millis(10);

        type RecordedArgvs = Arc<Mutex<Vec<(String, Vec<String>)>>>;
        let observed_argvs: RecordedArgvs = Arc::new(Mutex::new(Vec::new()));
        let observed_argvs_cb = Arc::clone(&observed_argvs);
        let events: Arc<Mutex<Vec<PoolEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);
        let script_a_str = script_a.to_string_lossy().into_owned();
        let script_b_str = script_b.to_string_lossy().into_owned();

        let out = BufWriter::default();
        let outcome = PtySessionRunner::new(config, store)
            .with_spawn_customizer(move |acc, mut spec| {
                observed_argvs_cb
                    .lock()
                    .unwrap()
                    .push((acc.id.0.clone(), spec.argv.clone()));
                spec.program = if acc.id.0 == "codex:a" {
                    script_a_str.clone()
                } else {
                    script_b_str.clone()
                };
                spec.argv.clear();
                spec
            })
            .with_event_callback(move |ev| {
                events_cb.lock().unwrap().push(ev);
            })
            .run_with_writer(out.clone(), None)
            .expect("runner should complete handoff");

        assert_eq!(outcome.exit_code, 0);
        assert_eq!(outcome.swap_epoch, SwapEpoch(1));
        assert_eq!(outcome.active_account_id, AccountId("codex:b".into()));
        assert!(
            out.text().contains("RECEIVED_HANDOFF: "),
            "replacement must acknowledge the handoff before exiting"
        );
        assert!(
            !out.text().contains("did not arrive within"),
            "EOF seen inside pump() must not stall exit on output_after_exit: {}",
            out.text()
        );

        let argvs = observed_argvs.lock().unwrap();
        assert_eq!(argvs.len(), 2, "expected initial + replacement spawn");
        // The original options and the primer follow the user to the replacement account.
        let mut options = vec!["-c".to_string(), vapor_providers::primer::codex_setting()];
        options.extend(reviewed);
        assert_eq!(
            argvs[0].1,
            [
                options.clone(),
                vec!["--".to_string(), "--flag-like prompt text".to_string()]
            ]
            .concat(),
            "initial spawn must include the selected review options and initial prompt"
        );
        assert_eq!(
            argvs[1].1, options,
            "replacement spawn keeps the review options and omits the initial prompt"
        );

        let recorded = events.lock().unwrap();
        assert!(
            recorded
                .iter()
                .any(|e| matches!(e, PoolEvent::HandoffCommitted(r) if r.to_account == AccountId("codex:b".into()))),
            "expected HandoffCommitted PoolEvent: {recorded:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn strip_cli_initial_prompt_keeps_flags_and_drops_one_shot_prompts() {
        let s = |xs: &[&str]| xs.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
        let strip_cli_initial_prompt =
            |provider, args: &[String]| replacement_cli_args(provider, args).unwrap();
        assert_eq!(
            strip_cli_initial_prompt(
                ProviderKind::Codex,
                &s(&[
                    "-m",
                    "gpt-6.3-astra",
                    "-c",
                    "model_reasoning_effort=persistent",
                    "--",
                    "Read",
                    "/path/to/handoff.md"
                ])
            ),
            s(&[
                "-m",
                "gpt-6.3-astra",
                "-c",
                "model_reasoning_effort=persistent"
            ])
        );
        assert_eq!(
            strip_cli_initial_prompt(
                ProviderKind::Codex,
                &s(&["-m", "gpt-6.3-astra", "--search", "Read handoff.md"])
            ),
            s(&["-m", "gpt-6.3-astra", "--search"])
        );
        assert_eq!(
            strip_cli_initial_prompt(
                ProviderKind::Codex,
                &s(&["--unknown-flag", "value", "--", "initial prompt"])
            ),
            s(&["--unknown-flag", "value"])
        );
        assert_eq!(
            strip_cli_initial_prompt(
                ProviderKind::Codex,
                &s(&[
                    "-c=sandbox_mode=read-only",
                    "--worktree",
                    "-mfoo",
                    "continue"
                ])
            ),
            s(&["-c=sandbox_mode=read-only", "--worktree", "-mfoo"])
        );
        assert_eq!(
            strip_cli_initial_prompt(
                ProviderKind::Claude,
                &s(&["--model", "opus", "--resume", "1111", "--", "continue"])
            ),
            s(&["--model", "opus", "--resume", "1111"])
        );
        assert_eq!(
            strip_cli_initial_prompt(
                ProviderKind::Antigravity,
                &s(&["--model", "gemini", "--prompt-interactive=do it"])
            ),
            s(&["--model", "gemini"])
        );
        assert_eq!(
            strip_cli_initial_prompt(
                ProviderKind::Antigravity,
                &s(&["--model", "gemini", "-i=do it"])
            ),
            s(&["--model", "gemini"])
        );
        assert_eq!(
            strip_cli_initial_prompt(
                ProviderKind::Antigravity,
                &s(&["--model", "gemini", "--", "do it"])
            ),
            s(&["--model", "gemini"])
        );
    }

    #[test]
    fn cli_positional_prompt_in_extra_args_is_omitted_on_replacement_spawn() {
        let dir = unique_temp_dir("cli-extra-args-prompt");
        let cfg_a = dir.join("codex-a");
        let cfg_b = dir.join("codex-b");
        fs::create_dir_all(&cfg_a).unwrap();
        fs::create_dir_all(&cfg_b).unwrap();

        let script_a = dir.join("mock_a.sh");
        write_script(
            &script_a,
            &format!(
                "#!/bin/sh\n\
                 printf '\\033[?1049h\\033[?1000h'\n\
                 cat '{limit}'\n\
                 while IFS= read -r line; do :; done\n",
                limit = frame_file(&dir, "limit", vapor_vt::samples::CODEX_USAGE_LIMIT)
            ),
        );
        let script_b = dir.join("mock_b.sh");
        write_script(
            &script_b,
            &format!(
                "#!/bin/sh\n\
                 stty -echo\n\
                 printf '\\033[>7u\\033[?1049h\\033[?1000h\\033[?1006h\\033[>7u'\n\
                 cat '{idle}'\n\
                 IFS= read -r line || exit 1\n\
                 printf \"\\033[2J\\033[HRECEIVED_HANDOFF: %s\\r\\n\" \"$line\"\n\
                 exit 0\n",
                idle = frame_file(&dir, "idle", vapor_vt::samples::CODEX_IDLE)
            ),
        );

        let store = LocalPoolStore::in_memory();
        store
            .upsert_account(codex_account("codex:a", "Codex A", &cfg_a, false))
            .unwrap();
        store
            .upsert_account(codex_account("codex:b", "Codex B", &cfg_b, false))
            .unwrap();

        let mut config = RunnerConfig::new(ProviderKind::Codex, dir.to_string_lossy().as_ref());
        config.session_id = SessionId("cli-extra-prompt-sess".to_string());
        let flags = [
            "-m",
            "gpt-6.3-astra",
            "-c",
            "model_reasoning_effort=persistent",
        ]
        .map(str::to_string)
        .to_vec();
        config.extra_args = [
            flags.clone(),
            vec!["--".to_string(), "Read /tmp/old-handoff.md".to_string()],
        ]
        .concat();
        config.handoff_dir = dir.join("handoffs");
        config.pace.enter_delay = Duration::from_millis(10);

        type RecordedArgvs = Arc<Mutex<Vec<(String, Vec<String>)>>>;
        let observed_argvs: RecordedArgvs = Arc::new(Mutex::new(Vec::new()));
        let observed_argvs_cb = Arc::clone(&observed_argvs);
        let script_a_str = script_a.to_string_lossy().into_owned();
        let script_b_str = script_b.to_string_lossy().into_owned();

        let out = BufWriter::default();
        let outcome = PtySessionRunner::new(config, store)
            .with_spawn_customizer(move |acc, mut spec| {
                observed_argvs_cb
                    .lock()
                    .unwrap()
                    .push((acc.id.0.clone(), spec.argv.clone()));
                spec.program = if acc.id.0 == "codex:a" {
                    script_a_str.clone()
                } else {
                    script_b_str.clone()
                };
                spec.argv.clear();
                spec
            })
            .run_with_writer(out.clone(), None)
            .expect("runner should complete handoff without replaying CLI prompt");

        assert_eq!(outcome.exit_code, 0);
        assert_eq!(outcome.swap_epoch, SwapEpoch(1));
        assert_eq!(outcome.active_account_id, AccountId("codex:b".into()));
        let output = out.text();
        assert!(output.contains("RECEIVED_HANDOFF: "));
        let reset_at = output
            .find("\x1b[?1049l")
            .expect("swap must reset Child A's private and keyboard modes");
        let banner_at = output
            .find("── Continued on Codex B ──")
            .expect("swap banner must follow mode reset");
        assert!(reset_at < banner_at);
        // Child A did not push keyboard flags. Leave the caller's stack alone.
        assert!(!output[..banner_at].contains("\x1b[<"));
        let restore_at = output[banner_at..]
            .find("\x1b[>7u\x1b[?1049h\x1b[?1000h\x1b[?1006h\x1b[>7u")
            .map(|offset| banner_at + offset)
            .expect("swap must restore Child B's alt-screen, mouse, and Kitty modes after banner");
        assert!(banner_at < restore_at);

        let argvs = observed_argvs.lock().unwrap();
        assert_eq!(argvs.len(), 2);
        let mut expected_replacement =
            vec!["-c".to_string(), vapor_providers::primer::codex_setting()];
        expected_replacement.extend(flags);
        let mut expected_initial = expected_replacement.clone();
        expected_initial.extend(["--".to_string(), "Read /tmp/old-handoff.md".to_string()]);
        assert_eq!(argvs[0].1, expected_initial);
        assert_eq!(argvs[1].1, expected_replacement);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_resume_and_fork_args_are_dropped_on_replacement_spawn() {
        // spec[verify session.rotation.at-limit]
        let s = |xs: &[&str]| xs.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
        let cases: &[(&[&str], Option<&[&str]>)] = &[
            (
                &["resume", "01a279d3-f01c-70c3-b379-18f73d546c51"],
                Some(&[]),
            ),
            (
                &[
                    "-m",
                    "gpt-6.3-astra",
                    "resume",
                    "01a279d3-f01c-70c3-b379-18f73d546c51",
                ],
                Some(&["-m", "gpt-6.3-astra"]),
            ),
            (
                &[
                    "resume",
                    "-m",
                    "gpt-6.3-astra",
                    "01a279d3-f01c-70c3-b379-18f73d546c51",
                    "continue the session",
                ],
                Some(&["-m", "gpt-6.3-astra"]),
            ),
            (
                &[
                    "resume",
                    "--last",
                    "--all",
                    "--include-non-interactive",
                    "-c",
                    "model_reasoning_effort=persistent",
                    "continue",
                ],
                Some(&["-c", "model_reasoning_effort=persistent"]),
            ),
            (
                &[
                    "resume",
                    "--include-non-interactive",
                    "01a279d3-f01c-70c3-b379-18f73d546c51",
                ],
                Some(&[]),
            ),
            (
                &[
                    "resume",
                    "--last=true",
                    "--all=true",
                    "--include-non-interactive=true",
                    "--search",
                ],
                Some(&["--search"]),
            ),
            (
                &[
                    "resume",
                    "--last",
                    "01a279d3-f01c-70c3-b379-18f73d546c51",
                    "continue",
                ],
                Some(&[]),
            ),
            (
                &["--yolo", "resume", "--last", "--", "continue"],
                Some(&["--yolo"]),
            ),
            (
                &["--yolo", "fork", "--last", "--", "continue"],
                Some(&["--yolo"]),
            ),
            (
                &[
                    "fork",
                    "01a279d3-f01c-70c3-b379-18f73d546c51",
                    "--search",
                    "branch off",
                ],
                Some(&["--search"]),
            ),
            (&["fork", "--last", "--search"], Some(&["--search"])),
            (&["resume"], Some(&[])),
            (
                &[
                    "resume",
                    "01a279d3-f01c-70c3-b379-18f73d546c51",
                    "--unknown-flag",
                    "value",
                    "--",
                    "continue",
                ],
                Some(&["--unknown-flag", "value"]),
            ),
            (
                &[
                    "resume",
                    "01a279d3-f01c-70c3-b379-18f73d546c51",
                    "continue",
                    "--unknown-flag",
                    "value",
                    "--all",
                ],
                Some(&["--unknown-flag", "value"]),
            ),
            (
                &[
                    "resume",
                    "--last",
                    "--unknown-flag",
                    "value",
                    "--all",
                    "--",
                    "continue",
                ],
                None,
            ),
            (
                &["resume", "--last", "first", "--future-bool", "second"],
                None,
            ),
            (
                &[
                    "resume",
                    "--unknown-flag",
                    "value",
                    "--last",
                    "--",
                    "continue",
                ],
                None,
            ),
            (
                &[
                    "fork",
                    "--include-non-interactive",
                    "01a279d3-f01c-70c3-b379-18f73d546c51",
                ],
                None,
            ),
            (
                &[
                    "--future-bool",
                    "resume",
                    "--",
                    "01a279d3-f01c-70c3-b379-18f73d546c51",
                ],
                None,
            ),
            (
                &[
                    "--future-bool",
                    "my prompt",
                    "resume",
                    "--",
                    "01a279d3-f01c-70c3-b379-18f73d546c51",
                ],
                None,
            ),
            (&["--future-bool", "fork", "--last", "--", "continue"], None),
            (
                &[
                    "resume",
                    "01a279d3-f01c-70c3-b379-18f73d546c51",
                    "continue",
                    "extra",
                ],
                None,
            ),
            (&["resume", "--unknown-flag", "maybe-session-id"], None),
            (
                &[
                    "resume",
                    "--unknown-flag",
                    "maybe-session-id",
                    "--",
                    "prompt",
                ],
                None,
            ),
            (&["--last", "prompt"], None),
            (&["first", "resume"], None),
        ];

        for (input, expected) in cases {
            let actual = replacement_cli_args(ProviderKind::Codex, &s(input));
            let expected = expected.map(s);
            assert_eq!(actual, expected, "input: {input:?}");
        }
    }

    #[test]
    fn codex_resume_session_rotates_to_alternate_codex_harness_without_resume_args() {
        // spec[verify session.rotation.at-limit]
        let dir = unique_temp_dir("codex-resume-rotation");
        let cfg_a = dir.join("codex-a");
        let cfg_b = dir.join("codex-b");
        let cfg_c = dir.join("claude-c");
        fs::create_dir_all(&cfg_a).unwrap();
        fs::create_dir_all(&cfg_b).unwrap();
        fs::create_dir_all(&cfg_c).unwrap();

        let script_a = dir.join("mock_a.sh");
        write_script(
            &script_a,
            &format!(
                "#!/bin/sh\n\
                 cat '{limit}'\n\
                 while IFS= read -r line; do :; done\n",
                limit = frame_file(&dir, "limit", vapor_vt::samples::CODEX_USAGE_LIMIT)
            ),
        );
        let script_b = dir.join("mock_b.sh");
        write_script(
            &script_b,
            &format!(
                "#!/bin/sh\n\
                 stty -echo\n\
                 cat '{idle}'\n\
                 IFS= read -r line || exit 1\n\
                 printf \"\\033[2J\\033[HRECEIVED_HANDOFF: %s\\r\\n\" \"$line\"\n\
                 exit 0\n",
                idle = frame_file(&dir, "idle", vapor_vt::samples::CODEX_IDLE)
            ),
        );
        let script_c = dir.join("mock_c.sh");
        write_script(
            &script_c,
            &format!(
                "#!/bin/sh\n\
                 stty -echo\n\
                 cat '{idle}'\n\
                 IFS= read -r line || exit 1\n\
                 printf \"\\033[2J\\033[HRECEIVED_CLAUDE: %s\\r\\n\" \"$line\"\n\
                 exit 0\n",
                idle = frame_file(&dir, "claude-idle", vapor_vt::samples::CLAUDE_IDLE)
            ),
        );

        let store = LocalPoolStore::in_memory();
        store
            .upsert_account(codex_account("codex:a", "Codex A", &cfg_a, false))
            .unwrap();
        store
            .upsert_account(codex_account("codex:b", "Codex B", &cfg_b, false))
            .unwrap();
        store
            .upsert_account(claude_account("claude:c", &cfg_c, AccountReadiness::Ready))
            .unwrap();

        let mut config = RunnerConfig::new(ProviderKind::Codex, dir.to_string_lossy().as_ref());
        config.session_id = SessionId("codex-resume-rotate-sess".to_string());
        config.extra_args = [
            "-m",
            "gpt-6.3-astra",
            "resume",
            "01a279d3-f01c-70c3-b379-18f73d546c51",
        ]
        .map(str::to_string)
        .to_vec();
        config.handoff_dir = dir.join("handoffs");
        config.pace.enter_delay = Duration::from_millis(10);

        type RecordedArgvs = Arc<Mutex<Vec<(String, Vec<String>)>>>;
        let observed_argvs: RecordedArgvs = Arc::new(Mutex::new(Vec::new()));
        let observed_argvs_cb = Arc::clone(&observed_argvs);
        let script_a_str = script_a.to_string_lossy().into_owned();
        let script_b_str = script_b.to_string_lossy().into_owned();
        let script_c_str = script_c.to_string_lossy().into_owned();

        let out = BufWriter::default();
        let outcome = PtySessionRunner::new(config, store)
            .with_spawn_customizer(move |acc, mut spec| {
                observed_argvs_cb
                    .lock()
                    .unwrap()
                    .push((acc.id.0.clone(), spec.argv.clone()));
                spec.program = match acc.id.0.as_str() {
                    "codex:a" => script_a_str.clone(),
                    "codex:b" => script_b_str.clone(),
                    _ => script_c_str.clone(),
                };
                spec.argv.clear();
                spec
            })
            .run_with_writer(out.clone(), None)
            .expect("resumed Codex session should rotate to another Codex harness");

        assert_eq!(outcome.exit_code, 0);
        assert_eq!(outcome.swap_epoch, SwapEpoch(1));
        assert_eq!(outcome.active_provider, ProviderKind::Codex);
        assert_eq!(outcome.active_account_id, AccountId("codex:b".into()));
        assert!(out.text().contains("RECEIVED_HANDOFF: "));

        let argvs = observed_argvs.lock().unwrap();
        assert_eq!(argvs.len(), 2);
        assert_eq!(argvs[0].0, "codex:a");
        assert_eq!(argvs[1].0, "codex:b");
        assert_eq!(
            argvs[0].1,
            vec![
                "-c".to_string(),
                vapor_providers::primer::codex_setting(),
                "-m".to_string(),
                "gpt-6.3-astra".to_string(),
                "resume".to_string(),
                "01a279d3-f01c-70c3-b379-18f73d546c51".to_string(),
            ]
        );
        assert_eq!(
            argvs[1].1,
            vec![
                "-c".to_string(),
                vapor_providers::primer::codex_setting(),
                "-m".to_string(),
                "gpt-6.3-astra".to_string(),
            ]
        );
    }

    /// What a session that could not move off a limit says to the person: the limit, what
    /// became of each harness tried, and the way out a model limit leaves open.
    #[test]
    fn a_failed_rotation_says_what_each_harness_did_and_how_to_keep_working() {
        // spec[verify session.rotation.none-left]
        let fable = LimitedModel::Named("Fable".into());
        let tried = |pairs: &[(&str, SwitchMiss)]| -> Vec<(String, SwitchMiss)> {
            pairs.iter().map(|(l, m)| ((*l).to_string(), *m)).collect()
        };
        let mixed = tried(&[
            ("work", SwitchMiss::Limited),
            ("home", SwitchMiss::ModelChange),
        ]);
        let wait = Duration::from_secs(120);
        assert_eq!(
            rotation_wait_notice(wait, &mixed),
            "\r\n[vapor] Another login needs a model change in Codex. Retrying in 2 minutes.\r\n"
        );
        assert!(rotation_wait_notice(wait, &mixed[..1]).contains("No harness has capacity"));
        assert_eq!(
            rotation_failed_headline("Codex usage limit reached", None, &mixed),
            "Codex usage limit reached. No other harness took over: work is at its limit too, \
             and Codex requires a model change on home."
        );
        assert_eq!(
            rotation_failed_headline("Claude usage limit reached", None, &[]),
            "Claude usage limit reached. No other harness is available."
        );
        assert_eq!(
            rotation_failed_headline("Claude usage limit reached", Some(&fable), &[]),
            "Claude Fable limit reached. No other harness is available. \
             To keep working, press Esc and switch models with /model."
        );
        assert_eq!(
            rotation_failed_headline(
                "Claude usage limit reached",
                Some(&fable),
                &tried(&[
                    ("work", SwitchMiss::DidNotStart),
                    ("personal", SwitchMiss::Limited)
                ]),
            ),
            "Claude Fable limit reached. No other harness took over: personal is at its limit \
             too, and work did not reach its prompt. \
             To keep working, press Esc and switch models with /model."
        );
        assert_eq!(
            rotation_failed_headline(
                "Claude usage limit reached",
                Some(&LimitedModel::Unnamed),
                &tried(&[("personal", SwitchMiss::Limited)]),
            ),
            "Claude model limit reached. No other harness took over: personal is at its limit \
             too. To keep working, press Esc and switch models with /model."
        );
        assert_eq!(
            rotation_failed_headline(
                "Codex usage limit reached",
                None,
                &tried(&[
                    ("a", SwitchMiss::Limited),
                    ("b", SwitchMiss::Limited),
                    ("c", SwitchMiss::DidNotStart)
                ]),
            ),
            "Codex usage limit reached. No other harness took over: a and b are at their limits \
             too, and c did not reach its prompt."
        );
        assert_eq!(
            rotation_failed_headline(
                "Claude usage limit reached",
                None,
                &tried(&[
                    ("a", SwitchMiss::DidNotStart),
                    ("b", SwitchMiss::DidNotStart),
                    ("c", SwitchMiss::DidNotStart)
                ]),
            ),
            "Claude usage limit reached. No other harness took over: a, b, and c did not reach \
             their prompts."
        );
    }

    fn window(used: u16, resets_at_secs: Option<u64>) -> vapor_proto::QuotaWindow {
        vapor_proto::QuotaWindow {
            used: vapor_proto::BasisPoints(used),
            resets_at_secs,
            window_secs: 604_800,
        }
    }

    fn metered(id: &str, dir: &Path, usage: UsageSnapshot) -> AccountRecord {
        let mut account = claude_account(id, dir, AccountReadiness::Ready);
        account.usage = Some(usage);
        account
    }

    #[test]
    fn readme_claude_launch_checks_frontier_eligibility_after_ranking() {
        use vapor_core::fuel_governor::{FuelGovernorConfig, evaluate_pool_horizon};
        use vapor_core::{PoolLedger, RoutingPolicy, rank_accounts};
        use vapor_proto::DrainStrategy;
        use vapor_proto::FuelPressureBand::{Abundant, Conserving};
        use vapor_proto::ModelTier::{Frontier, Standard};

        let now = 1_000_000;
        let config = RunnerConfig::new(ProviderKind::Claude, ".");
        let request = AcquireLeaseRequest {
            session_id: config.session_id,
            host_id: config.host_id,
            provider: config.provider,
            tier: config.tier,
            exclude_accounts: Vec::new(),
            allow_model_fallback: config.allow_model_fallback,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: config.lease_ttl_secs,
        };
        assert_eq!(request.tier, ModelTier::Frontier);
        let harness = |id: &str, five_hour, weekly| {
            metered(
                id,
                Path::new(id),
                UsageSnapshot {
                    observed_at_secs: now,
                    five_hour: Some(vapor_proto::QuotaWindow {
                        window_secs: 18_000,
                        ..window(five_hour, Some(now + 9_000))
                    }),
                    weekly: Some(window(weekly, Some(now + 302_400))),
                    ..UsageSnapshot::default()
                },
            )
        };

        // Reduce the reserve in the last two cases to isolate the Frontier cutoff.
        for (a_short, b_week, reserve, pressure, first, chosen, tier) in [
            (9_000, 6_000, None, Abundant, "b", "b", Frontier),
            (8_900, 6_000, None, Abundant, "a", "a", Frontier),
            (9_000, 8_000, None, Conserving, "b", "b", Standard),
            (9_000, 7_900, Some(10), Abundant, "b", "b", Frontier),
            (9_000, 8_000, Some(10), Abundant, "b", "a", Frontier),
        ] {
            let pool = [harness("a", a_short, 1_000), harness("b", 2_000, b_week)];
            assert_eq!(rank_accounts(&pool, now)[0].id.0, first);
            let mut governor = FuelGovernorConfig::default();
            if let Some(fuel) = reserve {
                governor.interactive_reserve_microfuel = fuel * 1_000_000;
            }
            let horizon = evaluate_pool_horizon(&pool, Some(request.provider), &[], &governor, now);
            assert_eq!(horizon.pressure, pressure);
            for strategy in [DrainStrategy::SequentialDrain, DrainStrategy::Spread] {
                let mut ledger = PoolLedger::new();
                for account in &pool {
                    ledger.upsert_account(account.clone());
                }
                let lease = ledger
                    .acquire_with_governor(
                        &request,
                        now,
                        &RoutingPolicy::default(),
                        None,
                        &Default::default(),
                        strategy,
                        horizon.pressure,
                    )
                    .unwrap();
                assert_eq!(lease.tier, tier);
                assert_eq!(
                    lease.account_id.0, chosen,
                    "{a_short}, {b_week}, {strategy:?}"
                );
            }
        }
    }

    #[test]
    fn a_limit_lifts_at_the_latest_reset_among_full_meters_model_meters_included() {
        // Regression: a login whose all-model weekly meter had room but whose Fable meter
        // was full read as having room, so sessions kept moving to it.
        let dir = unique_temp_dir("limit-lifts");
        let now = 1_000;
        let usage = UsageSnapshot {
            observed_at_secs: now,
            five_hour: Some(window(10_000, Some(now + 600))),
            weekly: Some(window(5_100, Some(now + 90_000))),
            groups: vec![vapor_proto::QuotaGroup {
                name: "fable".into(),
                models: vec!["fable".into()],
                five_hour: None,
                weekly: Some(window(10_000, Some(now + 50_000))),
            }],
            earned_reset_available: false,
        };
        let account = metered("claude:a", &dir, usage.clone());
        assert_eq!(limit_lifts_at(&account, now), Some(now + 50_000));
        // A full meter whose reset has passed, or that names none, says nothing.
        let mut passed = usage;
        passed.five_hour = Some(window(10_000, Some(now - 1)));
        passed.groups[0].weekly = Some(window(10_000, None));
        assert_eq!(
            limit_lifts_at(&metered("claude:a", &dir, passed), now),
            None
        );
        assert_eq!(
            limit_lifts_at(
                &claude_account("claude:b", &dir, AccountReadiness::Ready),
                now
            ),
            None
        );
    }

    #[test]
    fn a_session_with_no_harness_waits_until_the_earliest_reset_within_bounds() {
        let pace = Pace::default();
        let hours = |h: u64| Duration::from_secs(h * 3_600);
        // Codex back in five hours: the session walks again then.
        assert_eq!(rewalk_delay(Some(hours(5)), pace), hours(5));
        // Never sooner than the floor, never later than the ceiling.
        assert_eq!(
            rewalk_delay(Some(Duration::from_secs(5)), pace),
            pace.rewalk_floor
        );
        assert_eq!(rewalk_delay(Some(hours(120)), pace), pace.rewalk_ceiling);
        // No reset known: a short wait, then look again.
        assert_eq!(rewalk_delay(None, pace), pace.rewalk_unknown);
        assert_eq!(wait_words(Duration::from_secs(30)), "1 minute");
        assert_eq!(wait_words(Duration::from_secs(25 * 60)), "25 minutes");
        assert_eq!(wait_words(hours(5)), "5 hours");
        assert_eq!(wait_words(hours(72)), "3 days");
    }

    #[test]
    fn only_typing_while_the_copy_question_is_on_screen_leaves_it_to_the_person() {
        // Regression: a person who had typed into the session once, before the client asked
        // to copy the conversation, kept Vapor from ever answering it.
        let now = Instant::now() + Duration::from_secs(60);
        let asked = Some(now - Duration::from_secs(5));
        assert!(!copy_typed_over(asked, Some(Duration::from_secs(30)), now));
        assert!(!copy_typed_over(asked, None, now));
        assert!(!copy_typed_over(None, Some(Duration::from_secs(1)), now));
        assert!(copy_typed_over(asked, Some(Duration::from_secs(1)), now));
    }

    #[test]
    fn a_resumed_session_is_not_routed_to_a_login_whose_meter_is_full() {
        // Regression: `vapor claude --resume <id>` skipped the meter check, because any
        // argument counted as choosing the model, and the launch went to full logins.
        let dir = unique_temp_dir("route-full-meter");
        let now = now_secs();
        let full = |all: u16, fable: u16| UsageSnapshot {
            observed_at_secs: now,
            five_hour: None,
            weekly: Some(window(all, Some(now + 100_000))),
            groups: vec![vapor_proto::QuotaGroup {
                name: "fable".into(),
                models: vec!["fable".into()],
                five_hour: None,
                weekly: Some(window(fable, Some(now + 100_000))),
            }],
            earned_reset_available: false,
        };
        let store = LocalPoolStore::in_memory();
        // `a` and `b` rank first by what is left on their all-model meters.
        store
            .upsert_account(metered("claude:a", &dir.join("a"), full(10_000, 5_000)))
            .unwrap();
        store
            .upsert_account(metered("claude:b", &dir.join("b"), full(5_100, 10_000)))
            .unwrap();
        store
            .upsert_account(metered("claude:c", &dir.join("c"), full(7_600, 6_600)))
            .unwrap();
        let mut config = RunnerConfig::new(ProviderKind::Claude, dir.to_string_lossy().as_ref());
        config.extra_args = vec![
            "--resume".into(),
            "0f8e6c1a-1111-4222-8333-444455556666".into(),
        ];
        let runner = PtySessionRunner::new(config, store);
        let req = AcquireLeaseRequest {
            session_id: SessionId("s".into()),
            host_id: HostId("local".into()),
            provider: ProviderKind::Claude,
            tier: ModelTier::Frontier,
            exclude_accounts: Vec::new(),
            allow_model_fallback: true,
            allow_cross_provider: true,
            has_queued_images: false,
            ttl_secs: 60,
        };
        let lease = runner.acquire(req.clone(), None).unwrap().unwrap();
        assert_eq!(lease.account_id, AccountId("claude:c".into()));
        // A session that picks its model is still kept off the full all-model meter.
        let mut config = RunnerConfig::new(ProviderKind::Claude, dir.to_string_lossy().as_ref());
        config.model = Some("opus".into());
        let store = LocalPoolStore::in_memory();
        store
            .upsert_account(metered("claude:a", &dir.join("a"), full(10_000, 5_000)))
            .unwrap();
        store
            .upsert_account(metered("claude:b", &dir.join("b"), full(5_100, 10_000)))
            .unwrap();
        let runner = PtySessionRunner::new(config, store);
        let lease = runner.acquire(req, None).unwrap().unwrap();
        assert_eq!(lease.account_id, AccountId("claude:b".into()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cross_provider_fallback_to_claude_prefers_login_with_model_meter_room() {
        // Regression: rotating cross-provider from Codex to Claude skipped the
        // model-meter preference check because `req.provider` was Codex, so fallback
        // could pick a Claude login whose default-model meter was full ahead of one
        // with room.
        let dir = unique_temp_dir("route-cross-provider-claude-meter");
        let now = now_secs();
        let claude_usage = |all: u16, opus: u16| UsageSnapshot {
            observed_at_secs: now,
            five_hour: None,
            weekly: Some(window(all, Some(now + 100_000))),
            groups: vec![vapor_proto::QuotaGroup {
                name: "opus".into(),
                models: vec!["opus".into()],
                five_hour: None,
                weekly: Some(window(opus, Some(now + 100_000))),
            }],
            earned_reset_available: false,
        };
        let store = LocalPoolStore::in_memory();
        // `claude:capped` has more all-model headroom than `claude:room`, but its
        // Opus weekly meter is already 100% used.
        store
            .upsert_account(metered(
                "claude:capped",
                &dir.join("capped"),
                claude_usage(5_100, 10_000),
            ))
            .unwrap();
        store
            .upsert_account(metered(
                "claude:room",
                &dir.join("room"),
                claude_usage(7_600, 6_600),
            ))
            .unwrap();
        let mut config = RunnerConfig::new(ProviderKind::Codex, dir.to_string_lossy().as_ref());
        // Even if Codex had an explicit model configured, cross-provider handoff does
        // not pass Codex's model to Claude, so Claude picks its own default model.
        config.model = Some("gpt-5.4".into());
        let runner = PtySessionRunner::new(config, store);
        let req = AcquireLeaseRequest {
            session_id: SessionId("s".into()),
            host_id: HostId("local".into()),
            provider: ProviderKind::Codex,
            tier: ModelTier::Frontier,
            exclude_accounts: Vec::new(),
            allow_model_fallback: true,
            allow_cross_provider: true,
            has_queued_images: false,
            ttl_secs: 60,
        };
        let lease = runner.acquire(req, None).unwrap().unwrap();
        assert_eq!(lease.account_id, AccountId("claude:room".into()));
        let _ = fs::remove_dir_all(&dir);
    }

    // spec[verify session.commands.durable+2]
    #[test]
    fn person_reply_cannot_cross_a_busy_frame_in_the_pty_channel() {
        let watch = Arc::new(InboxWatch::default());
        let (tx, messages) = mpsc::channel();
        let (settle, outcomes) = mpsc::channel();
        let link = InboxLink {
            inbox_recipient: Some(watch.clone()),
            messages: InboxReceiver::Plain(messages),
            settle: Box::new(move |id, outcome| settle.send((id, outcome)).unwrap()),
            idle: Arc::new(AtomicBool::new(false)),
            readiness: None,
            supports_btw: None,
        };
        let observe = |idle| {
            watch
                .recipient
                .lock()
                .unwrap()
                .observe(41, ProviderKind::Claude, "same", idle);
        };
        let mut inbox = Inbox::new(Pace::default());
        observe(true);
        let offer = |id: &str| {
            let previous = watch.snapshot();
            let mut item = InboxMessage::simple(id, "Check the fixtures.");
            item.selection_binding = previous.binding.clone();
            assert!(watch.accept_claim(&previous, id));
            tx.send(item).unwrap();
        };

        // The poll completed after this frame's drain and before its busy observation.
        link.receive(&mut inbox);
        let stale = "person/0123456789abcdef0123456789abcdef";
        offer(stale);
        observe(false);
        observe(true);
        link.receive(&mut inbox);
        assert!(
            !inbox.holding(),
            "the interrupted claim could reach another prompt"
        );
        assert_eq!(
            outcomes.try_recv().unwrap(),
            (stale.to_owned(), crate::autopilot::INBOX_REFUSED)
        );

        // Do not carry a reply past another message that took the same prompt.
        let raced = "person/2123456789abcdef0123456789abcdef";
        tx.send(InboxMessage::simple("agent/1", "Review.")).unwrap();
        offer(raced);
        link.receive(&mut inbox);
        assert_eq!(
            outcomes.try_recv().unwrap(),
            (raced.to_owned(), crate::autopilot::INBOX_REFUSED)
        );
        assert_eq!(
            inbox.session_ended(),
            vec![("agent/1".to_owned(), crate::autopilot::INBOX_SESSION_ENDED)]
        );

        // A new claim for the same child and payer can use the fresh prompt.
        offer("person/1123456789abcdef0123456789abcdef");
        observe(true);
        link.receive(&mut inbox);
        assert!(inbox.holding());
        assert!(outcomes.try_recv().is_err());
    }

    #[test]
    fn person_reply_requires_an_uninterrupted_idle_child_and_payer() {
        let mut recipient = InboxRecipient::default();
        let provider = ProviderKind::Claude;
        recipient.observe(42, provider, "first", true);
        let offered = recipient.clone();
        recipient.observe(42, provider, "first", true);
        assert!(offered == recipient);
        recipient.observe(42, provider, "first", false);
        assert!(!recipient.idle);
        recipient.observe(42, provider, "first", true);
        assert!(
            offered != recipient,
            "a late claim cannot outlive a busy frame"
        );
        recipient.observe(42, provider, "second", false);
        assert_eq!(recipient.binding.as_ref().unwrap().payer, "second");
        assert!(!recipient.idle);
        recipient.observe(43, provider, "second", true);
        assert_eq!(recipient.binding.as_ref().unwrap().child_pid, 43);
        recipient.observe(0, provider, "second", true);
        assert!(recipient.binding.is_none() && !recipient.idle);
    }

    #[test]
    fn actively_working_at_empty_composer_polls_and_types_btw_side_chat() {
        let start = Instant::now();
        let pace = Pace::default();
        let mut inbox = Inbox::new(pace);
        let mut btw = InboxMessage::simple("msg/btw-live", "Status on PR #295?");
        btw.delivery_mode = vapor_proto::MessageDeliveryMode::BtwSideChat;
        inbox.offer(btw);

        // Simulate swap.rs when tracker.is_working() == true (so tracker.is_idle() == false),
        // which makes base `seen.at_empty_prompt` and `seen.clear_to_submit` false, while the
        // composer itself is physically empty and no dialog is open.
        let make_working = |after: Duration| {
            let base_seen = Observed {
                now: start + after,
                now_ms: 10_000 + u64::try_from(after.as_millis()).unwrap(),
                at_empty_prompt: false,
                working: true,
                last_typed_ms: None,
                clear_to_submit: false,
            };
            compute_inbox_readiness(base_seen, false, true, true, true, false, true, false, true)
        };

        let (seen0, state0, poll0) = make_working(Duration::ZERO);
        assert_eq!(state0, SessionDeliveryState::ActivelyWorking);
        assert!(poll0, "wrapper must poll /inbox for /btw while working");
        assert_eq!(
            inbox.tick(seen0, &TermModes::default(), &mut |_| false),
            InboxAction::Nothing
        );

        let (seen1, _, _) = make_working(pace.idle_settle);
        assert_eq!(
            inbox.tick(seen1, &TermModes::default(), &mut |_| false),
            InboxAction::Type(b"/btw Vapor: Status on PR #295?".to_vec())
        );

        // When an approval dialog is open (no_dialogs_or_block = false), readiness drops to
        // HumanActive and polling stops.
        let base_blocked = Observed {
            now: start + Duration::from_secs(5),
            now_ms: 15_000,
            at_empty_prompt: false,
            working: true,
            last_typed_ms: None,
            clear_to_submit: false,
        };
        let (_, blocked_state, blocked_poll) = compute_inbox_readiness(
            base_blocked,
            false,
            true,
            true,
            false,
            false,
            true,
            false,
            true,
        );
        assert_eq!(blocked_state, SessionDeliveryState::HumanActive);
        assert!(!blocked_poll);
    }

    #[test]
    fn antigravity_working_screen_delivers_and_submits_btw_with_real_vt_readback() {
        check_working_side_question(80, "Quick status check on #478?");
        let limit = vapor_core::messaging::max_inbox_text_chars(
            vapor_proto::MessageDeliveryMode::BtwSideChat,
        );
        let body = format!(
            "{}?",
            &"Which checks passed on this build ".repeat(16)[..limit - 1]
        );
        for cols in [40, 64, 120] {
            check_working_side_question(cols, &body);
        }
    }

    fn check_working_side_question(cols: usize, body: &str) {
        let start = Instant::now();
        let pace = Pace::default();
        let mut inbox = Inbox::new(pace);
        let mut btw = InboxMessage::simple("msg/btw-agy", body);
        btw.delivery_mode = vapor_proto::MessageDeliveryMode::BtwSideChat;
        inbox.offer(btw);

        let rule = "─".repeat(cols - 1);
        let working_footer = "esc to cancel · auto · Gemini 4";
        let screen_for = |text: &str| {
            let wrapped = text
                .as_bytes()
                .chunks(cols - 4)
                .map(|part| std::str::from_utf8(part).unwrap())
                .collect::<Vec<_>>()
                .join("\r\n  ");
            let composer = format!("> {wrapped}");
            let mut rows = vec!["● Ran 2 commands", &rule, &composer, &rule];
            rows.push(working_footer);
            let mut screen = VtScreen::new(24, cols, 16);
            screen.feed(rows.join("\r\n").as_bytes());
            screen
        };

        // 1. Working with empty composer -> ActivelyWorking, types /btw.
        let empty_screen = screen_for("");
        assert!(vapor_vt::has_empty_working_composer(
            vapor_vt::ProviderKind::Antigravity,
            &empty_screen
        ));
        let make_seen = |after: Duration, empty_working: bool, holding: bool| {
            let base = Observed {
                now: start + after,
                now_ms: 10_000 + u64::try_from(after.as_millis()).unwrap(),
                at_empty_prompt: false,
                working: true,
                last_typed_ms: None,
                clear_to_submit: false,
            };
            compute_inbox_readiness(
                base,
                false,
                empty_working,
                true,
                true,
                false,
                true,
                holding,
                true,
            )
        };

        let (seen0, _, _) = make_seen(Duration::ZERO, true, inbox.holding());
        assert_eq!(
            inbox.tick(seen0, &TermModes::default(), &mut |_| false),
            InboxAction::Nothing
        );
        let (seen1, _, _) = make_seen(pace.idle_settle, true, inbox.holding());
        let expected = format!("/btw Vapor: {body}");
        assert_eq!(
            inbox.tick(seen1, &TermModes::default(), &mut |_| false),
            InboxAction::Type(expected.as_bytes().to_vec())
        );
        assert!(inbox.typing_allows_working());

        // 2. Client draws the /btw draft while still working -> prompt_echo_while_working
        // confirms it and Inbox presses Enter (previously stuck in LEFT_IN_EDITOR).
        let draft_screen = screen_for(&expected);
        assert!(!vapor_vt::has_empty_working_composer(
            vapor_vt::ProviderKind::Antigravity,
            &draft_screen
        ));
        let (seen2, _, _) = make_seen(pace.idle_settle + pace.enter_delay, false, inbox.holding());
        let draft_shown = |screen: &VtScreen, text: &str| {
            matches!(
                vapor_vt::prompt_echo_while_working(
                    vapor_vt::ProviderKind::Antigravity,
                    screen,
                    text,
                ),
                Some(vapor_vt::PromptEcho::Complete)
            )
        };
        // Withhold Enter until even the last character has been drawn.
        let partial = screen_for(expected.strip_suffix('?').unwrap());
        assert_eq!(
            inbox.tick(seen2, &TermModes::default(), &mut |s| draft_shown(
                &partial, s
            )),
            InboxAction::Nothing
        );
        assert_eq!(
            inbox.tick(seen2, &TermModes::default(), &mut |s| draft_shown(
                &draft_screen,
                s
            )),
            InboxAction::Type(b"\r".to_vec())
        );

        // 3. After Enter, client clears composer while still working -> settles SENT.
        let (seen3, _, _) = make_seen(
            pace.idle_settle + pace.enter_delay + pace.answer_grace,
            true,
            inbox.holding(),
        );
        let mut cleared = |text: &str| {
            matches!(
                vapor_vt::prompt_echo_while_working(
                    vapor_vt::ProviderKind::Antigravity,
                    &empty_screen,
                    text,
                ),
                Some(vapor_vt::PromptEcho::Complete)
            )
        };
        assert_eq!(
            inbox.tick(seen3, &TermModes::default(), &mut cleared),
            InboxAction::Settled {
                id: "msg/btw-agy".to_string(),
                outcome: vapor_proto::InboxSettle::SENT,
            }
        );

        // MainTurn must never slip into a working composer even if seen.working lags false.
        let mut main_inbox = Inbox::new(pace);
        main_inbox.offer(InboxMessage::simple("msg/main-wait", "Wait for idle."));
        let lagging_base = Observed {
            now: start + pace.idle_settle,
            now_ms: 20_000,
            at_empty_prompt: false,
            working: false,
            last_typed_ms: None,
            clear_to_submit: false,
        };
        let (lagging_seen, lagging_state, _) = compute_inbox_readiness(
            lagging_base,
            false,
            true,
            true,
            true,
            true,
            false,
            false,
            true,
        );
        assert_eq!(lagging_state, SessionDeliveryState::ActivelyWorking);
        assert!(lagging_seen.working);
        assert_eq!(
            main_inbox.tick(lagging_seen, &TermModes::default(), &mut |_| false),
            InboxAction::Nothing
        );
    }

    #[test]
    fn resolve_session_oversight_respects_extra_args_precedence_and_local_providers() {
        use vapor_core::approval::OversightLevel::{Elevated, Fast};

        let args = |xs: &[&str]| xs.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();

        // extra_args override config.model, and the LAST --model/-m wins.
        assert_eq!(
            resolve_session_oversight(
                ProviderKind::Claude,
                ProviderKind::Claude,
                None,
                Some("opus"),
                ModelTier::Standard,
                &args(&["--model", "opus", "-m", "sonnet"]),
            ),
            Elevated
        );
        // Flags after `--` are prompt text, not model flags.
        assert_eq!(
            resolve_session_oversight(
                ProviderKind::Claude,
                ProviderKind::Claude,
                None,
                Some("opus"),
                ModelTier::Standard,
                &args(&["--", "--model", "sonnet", "--oss"]),
            ),
            Fast
        );
        // Codex `-c model=...` and `-c model_provider=...` are respected.
        assert_eq!(
            resolve_session_oversight(
                ProviderKind::Codex,
                ProviderKind::Codex,
                None,
                Some("gpt-6.2-sol"),
                ModelTier::Standard,
                &args(&["-c", r#"model="gpt-6.1-terra""#]),
            ),
            Elevated
        );
        assert_eq!(
            resolve_session_oversight(
                ProviderKind::Codex,
                ProviderKind::Codex,
                None,
                Some("gpt-6.2-sol"),
                ModelTier::Standard,
                &args(&["-c", "model_provider=ollama"]),
            ),
            Elevated
        );
        // `-m=sonnet` form is handled.
        assert_eq!(
            resolve_session_oversight(
                ProviderKind::Claude,
                ProviderKind::Claude,
                None,
                Some("opus"),
                ModelTier::Standard,
                &args(&["-m=sonnet"]),
            ),
            Elevated
        );
        // Foreign provider swap does not apply original provider's extra_args.
        assert_eq!(
            resolve_session_oversight(
                ProviderKind::Claude,
                ProviderKind::Antigravity,
                None,
                Some("sonnet"),
                ModelTier::Standard,
                &args(&["--model", "sonnet"]),
            ),
            Fast
        );
    }

    #[test]
    fn two_writable_codex_roots_are_ambiguous_even_when_one_is_newer() {
        let dir = unique_temp_dir("active-roots");
        let sessions = dir.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let make = |name: &str, source: &str, time| {
            let path = sessions.join(format!("rollout-{name}.jsonl"));
            fs::write(&path, format!(r#"{{"type":"session_meta","payload":{{"source":"cli","thread_source":"{source}","cwd":"/app"}}}}"#)).unwrap();
            fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(time))
                .unwrap();
            path.canonicalize().unwrap()
        };
        let primary = make("one", "user", 1);
        let second = make("two", "user", 2);
        let side = make("side", "tui_side_chat", 3);
        let choose = |files| owned_conversation(files, ProviderKind::Codex, "/app");
        assert_eq!(
            choose(vec![primary.clone(), primary.clone(), side.clone()]),
            Some(primary.clone())
        );
        assert_eq!(choose(vec![second, side, primary]), None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn router_tracks_live_drafts_and_ignores_stale_resumed_limit() {
        let dir = unique_temp_dir("router-drafts-and-stale-limit");
        let mut retired = codex_account(
            &format!("codex:managed:{}", "a".repeat(64)),
            "Retired",
            &dir,
            true,
        );
        retired.config_dir = None;
        assert_eq!(provider_config_dir(&retired, ProviderKind::Codex), None);
        let sink: SharedPtyWriter = Arc::new(Mutex::new(Box::new(std::io::sink())));
        let router = InputRouter::new(sink);
        assert!(!router.has_draft());
        router.forward(b"\x1b[A");
        assert!(!router.has_draft(), "navigation keys draft nothing");
        router.forward(b"draft text");
        assert!(router.has_draft(), "printable input sets draft guard");
        router.forward(b"\x03");
        assert!(!router.has_draft(), "Ctrl+C clears draft guard");
        router.forward(b"draft again");
        assert!(router.has_draft());
        router.forward(b"\x15");
        assert!(!router.has_draft(), "Ctrl+U clears draft guard");
        router.forward(b"final draft");
        assert!(router.has_draft());
        router.forward(b"\r");
        assert!(!router.has_draft(), "submitting clears draft guard");

        // Pre-existing UsageLimit at the tail of a resumed conversation is ignored at launch,
        // while a newer UsageLimit written after launch is reported.
        let sessions = dir.join("sessions/2026/12/12");
        fs::create_dir_all(&sessions).unwrap();
        let rollout =
            sessions.join("rollout-2026-12-12T00-00-00-11111111-2222-4333-8444-000000000001.jsonl");
        let cwd_str = dir.to_string_lossy().into_owned();
        fs::write(
            &rollout,
            format!(
                "{{\"timestamp\":\"2026-12-12T01:00:00.000Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"11111111-2222-4333-8444-000000000001\",\"cwd\":\"{cwd_str}\",\"source\":\"cli\"}}}}\n\
                 {{\"timestamp\":\"2026-12-12T01:00:05.000Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\",\"last_agent_message\":null,\"error\":{{\"message\":\"limit\",\"codex_error_info\":\"usage_limit_exceeded\"}}}}}}\n"
            ),
        )
        .unwrap();
        let initial_tail = read_tail(&rollout, DEFAULT_TAIL_BYTES).unwrap();
        let initial_failure = parse_provider_failure(ProviderKind::Codex, &initial_tail).unwrap();
        let started_after = UNIX_EPOCH + Duration::from_millis(initial_failure.at_ms + 1_000);
        let (wake_tx, _wake_rx) = mpsc::channel();
        let mut reader = FailureReader {
            provider: ProviderKind::Codex,
            child_pid: None,
            config_dir: Some(dir.to_path_buf()),
            agy_brain: None,
            native_id: None,
            wake_tx,
            cwd: cwd_str.clone(),
            started_at: started_after,
            probed_output: None,
            probe: None,
            probe_finished: None,
            tree_path: None,
            last_verified_codex: None,
            validation: RolloutValidation::default(),
            last: None,
        };
        // An unnamed Claude log and an Antigravity log cannot start a walk.
        reader.started_at = UNIX_EPOCH;
        for other in [ProviderKind::Claude, ProviderKind::Antigravity] {
            reader.provider = other;
            assert!(reader.fresh_limit(initial_failure.clone(), 1024).is_none());
        }
        reader.provider = ProviderKind::Codex;
        reader.started_at = started_after;
        assert!(reader.fresh_limit(initial_failure.clone(), 1024).is_none());
        let file = fs::File::options().write(true).open(&rollout).unwrap();
        file.set_modified(started_after).unwrap();
        drop(file);
        assert_eq!(
            reader.read_fresh_usage_limit(Instant::now()),
            None,
            "pre-existing UsageLimit from before launch must not trigger rotation"
        );

        // Append a new turn and a new UsageLimit stamped after `started_after`.
        let mut append = fs::OpenOptions::new().append(true).open(&rollout).unwrap();
        writeln!(
            append,
            "{{\"timestamp\":\"2026-12-12T01:00:10.000Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\"}}}}\n\
             {{\"timestamp\":\"2026-12-12T01:00:12.000Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\",\"last_agent_message\":null,\"error\":{{\"message\":\"limit\",\"codex_error_info\":\"usage_limit_exceeded\"}}}}}}"
        )
        .unwrap();
        append
            .set_modified(started_after + Duration::from_secs(5))
            .unwrap();
        drop(append);
        let output = Instant::now();
        // A completed process query is the only source of a Codex path.
        reader.child_pid = Some(42);
        let (tx, result) = mpsc::sync_channel(1);
        tx.send(Some(rollout.clone())).unwrap();
        reader.probe = Some(ConversationProbe { output, result });
        let fresh = reader
            .read_fresh_usage_limit(output)
            .expect("fresh UsageLimit after launch must be reported");
        let mut undated = fresh.clone();
        undated.at_ms = 0;
        assert!(reader.fresh_limit(undated, 1024).is_none());
        assert_eq!(reader.active_path().as_deref(), Some(rollout.as_path()));
        let (tx, result) = mpsc::sync_channel(1);
        tx.send(None).unwrap();
        reader.probe = Some(ConversationProbe { output, result });
        assert!(reader.read_fresh_usage_limit(output).is_none());
        assert!(
            reader.active_path().is_none(),
            "lost ownership invalidates the cached file"
        );
        reader.child_pid = None;
        assert_ne!(fresh.id, initial_failure.id);
        assert_eq!(fresh.kind, FailureKind::UsageLimit);
        assert_eq!(
            reader.resolve_path(Instant::now()),
            None,
            "a profile directory does not prove that this client owns the recording"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn agy_brain_dir_never_falls_through_from_custom_config_dir() {
        let mut custom = claude_account(
            "agy:isolated",
            Path::new("/tmp/vapor-isolated-agy"),
            AccountReadiness::Ready,
        );
        custom.provider = ProviderKind::Antigravity;
        assert_eq!(agy_brain_dir(&custom), None);

        let mut standard = claude_account(
            "agy:standard",
            Path::new("/Users/dev/.gemini/antigravity-cli"),
            AccountReadiness::Ready,
        );
        standard.provider = ProviderKind::Antigravity;
        assert_eq!(
            agy_brain_dir(&standard),
            Some(PathBuf::from("/Users/dev/.gemini/antigravity-cli/brain"))
        );
    }

    // spec[verify session.rotation.at-limit]
    #[test]
    fn a_rollout_check_rejects_an_old_worker_after_changing_files_or_appending() {
        use std::io::Write as _;
        let dir = unique_temp_dir("rollout-validation");
        let a = dir.join("first.jsonl");
        let b = dir.join("second.jsonl");
        let old = r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"old","last_agent_message":"Earlier."}}"#;
        let history = |id: &str| {
            format!(
                "{old}\n{}\n{}\n{}\n{}\n{}\n",
                serde_json::json!({"type":"response_item","payload":{"type":"function_call_output","output":"x".repeat(DEFAULT_TAIL_BYTES)}}),
                serde_json::json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"latest","last_agent_message":"Earlier."}}),
                serde_json::json!({"type":"event_msg","payload":{"type":"task_started","turn_id":id}}),
                serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":"Check it."}}),
                serde_json::json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id,"last_agent_message":"Earlier."}}),
            )
        };
        std::fs::write(&a, history("new")).unwrap();
        std::fs::write(&b, history("old")).unwrap();
        let (wake, receiver) = mpsc::channel();
        let done = || {
            assert!(matches!(
                receiver.recv_timeout(Duration::from_secs(5)),
                Ok(PtyEvent::Wake)
            ))
        };
        let mut validation = RolloutValidation::default();
        assert!(matches!(
            validation.completed(&a, &wake),
            CompletedTurnRead::Pending
        ));
        done();
        // The reader of B must reject an in-flight result from A,
        // including a reply with the same text and timestamp.
        assert!(matches!(
            validation.completed(&b, &wake),
            CompletedTurnRead::Pending
        ));
        done();
        assert!(matches!(
            validation.completed(&b, &wake),
            CompletedTurnRead::NotCompleted
        ));
        assert!(matches!(
            validation.completed(&a, &wake),
            CompletedTurnRead::Pending
        ));
        done();
        assert!(matches!(
            validation.completed(&a, &wake),
            CompletedTurnRead::Found(_)
        ));
        // No second scan for an unchanged file. Discard the previous
        // decision as soon as another write starts, even mid-record.
        let mut file = std::fs::OpenOptions::new().append(true).open(&a).unwrap();
        writeln!(file, "{}", serde_json::json!({"type":"event_msg","payload":{"type":"turn_started","turn_id":"old"}})).unwrap();
        file.write_all(old.as_bytes()).unwrap();
        assert!(matches!(
            validation.completed(&a, &wake),
            CompletedTurnRead::NotCompleted
        ));
        file.write_all(b"\n").unwrap();
        assert!(matches!(
            validation.completed(&a, &wake),
            CompletedTurnRead::Pending
        ));
        done();
        assert!(matches!(
            validation.completed(&a, &wake),
            CompletedTurnRead::NotCompleted
        ));
    }

    #[test]
    fn codex_in_flight_probe_returns_pending_not_no_transcript() {
        let output = Instant::now();
        let (_tx, result) = mpsc::sync_channel::<Option<PathBuf>>(1);
        let (wake_tx, _wake_rx) = mpsc::channel();
        let mut reader = FailureReader {
            provider: ProviderKind::Codex,
            child_pid: Some(42),
            config_dir: None,
            agy_brain: None,
            native_id: None,
            wake_tx,
            cwd: "/Users/dev/src/vapor".into(),
            started_at: UNIX_EPOCH,
            probed_output: Some(output),
            probe: Some(ConversationProbe { output, result }),
            probe_finished: Some(output),
            tree_path: None,
            last_verified_codex: Some(PathBuf::from("/Users/dev/stale-rollout.jsonl")),
            validation: RolloutValidation::default(),
            last: None,
        };
        assert!(matches!(
            reader.read_completed_turn(output),
            CompletedTurnRead::Pending
        ));
    }
}
