// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! In-place PTY swap engine (`PtySessionRunner`) driving `portable-pty`,
//! `vapor-vt`, `vapor-core::InPlaceRotation`, and `vapor-providers`.

mod admission;
use admission::{AdmissionResult, StartQuestion, StartupRetry, wait_for_replacement_admission};
mod agy_opus;
mod answered;
mod at_limit;
mod availability;
mod codex_start;
mod context;
pub(crate) mod handover;
use context::ConversationContext;
mod inbox_recipient;
#[cfg(test)]
use inbox_recipient::InboxRecipient;
pub(crate) use inbox_recipient::InboxWatch;
mod input;
use input::{HostInputQueue, InputProgress, InputRouter, MenuSelection};
mod limit;
mod limit_record;
use limit::{CodexLimit, LimitHold, LimitLatch};
mod limit_input;
use limit_input::LimitTurns;
mod delivery;
mod doubt;
mod look;
use delivery::{RolloutValidation, TranscriptWatch};
mod keeper;
mod mode;
mod own_login;
mod paid;
mod program_status;
mod prompt;
mod readings;
mod recap;
mod renderer;
mod renewal;
pub(crate) mod running;
mod selection;
pub(crate) mod settings;
mod sight;
mod turn;
mod wish;
use program_status::ReportedStatuses;
use settings::Allowed;
pub use settings::Permissions;
pub(crate) use wish::Runs;

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vapor_core::approval::{OversightLevel, oversight_for_model};
use vapor_core::contracts::{
    OscStatus, PoolTransport, RotationEffect, RotationInput, RotationPhase, SpawnSpec,
};
use vapor_core::rotation::InPlaceRotation;
use vapor_core::typed_input::{self, TypedTextRefused};
use vapor_core::{order, ranking};
use vapor_os::process::{WriterScan, client_writer_scan, tree_writer_scan};
use vapor_os::terminal::continuous_millis;
use vapor_proto::home::Room;
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, AcquireLeaseRequest, ApprovalState, AttentionKind,
    ClaimResetResponse, ClaimResetStatus, HandoffBundle, HandoffReceipt, HostId, InboxMessage,
    LeaseToken, ModelTier, NativeSessionCopy, NativeSessionCopyOutcome, PoolEvent, ProviderKind,
    QueuedPrompt, SessionActivity, SessionDeliveryState, SessionId, SwapEpoch, SwitchMissed,
    SwitchMissedWhy,
};
use vapor_providers::claude_auth::StatusLogin;
use vapor_providers::completed_turn::{
    AntigravityLimitSnapshot, CompletedTurn, codex_completed_turn, poll_completed_turn,
    read_limit_tail, read_turn_tail,
};
use vapor_providers::conversation::is_primary_codex_rollout;
use vapor_providers::interrupted::CONTINUE_PROMPT;
use vapor_providers::interrupted::{
    ContinuationPolicy, DEFAULT_TAIL_BYTES, FailureKind, TurnFailure,
    antigravity_limit_still_current, codex_limit_still_current, codex_turn_failure, read_tail,
    session_failure,
};
use vapor_providers::judge::{FollowupReviewResult, ReviewFailure, ReviewResult};
use vapor_providers::mode::Mode;
use vapor_providers::{adapter_for, antigravity, claude, codex, model_cache, stage};
use vapor_vt::screen::TerminalStatusEvent;
use vapor_vt::{
    AccountCopyQuestion, AntigravityState, ApprovalRequest, CAPABILITY_REPLY, ClaudeCodeState,
    CodexState, FolderQuestion, LimitedModel, ProgramStatus, ScreenClassification, StatusFrame,
    VtScreen, classify, classify_lines, claude_limited_model, encode_osc_7501, offers_paid_usage,
    read_account_copy_question_lines, read_approval_request_lines, read_folder_question_lines,
    shows_draft,
};

use crate::approvals::{
    APPROVAL_REDRAW_SETTLE, ApprovalFrame, ApprovalMode, ApprovalNotice, ApprovalSettings,
    Approver, LastScreen, MenuInput, SessionFacts, checked_out_branch,
};
use crate::autopilot::{
    AccountCopier, AddedAnswerer, Continuation, ContinueAction, FailureRead, FolderAnswerer,
    INBOX_PERSON_QUIET_MS, Inbox, InboxAction, Observed, Pace, ScreenQuestion, Status,
    StatusTracker, TermModes,
};
use crate::followup::{AutoFollowup, FollowupAction, FollowupFrame, TurnRead, TurnSnapshot};
use crate::host_tty::{self, RawModeGuard, TermSize};
use crate::session_approval::{Policy as SessionPolicy, ReviewRoute, SessionApproval};
use crate::shared::label;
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
/// to be drawn.
const PROMPT_DRAWN_STEPS: u32 = 20;

/// How a prompt typed into a client fared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptDelivery {
    /// The editor emptied after this many presses of Enter.
    Sent {
        enters: u32,
    },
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
    /// A limit stopped this turn while automatic continuation was off.
    Paused {
        typed: bool,
    },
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
            Self::Paused { typed } => {
                let next = if typed {
                    "Check the draft before you send it."
                } else {
                    "You can continue here."
                };
                return Some(BlockedHandoff {
                    since: Instant::now(),
                    kind: AttentionKind::Limit,
                    message: format!("A usage limit interrupted the turn. {next}"),
                });
            }
            Self::PersonTook { typed: false } => (
                AttentionKind::Question,
                "you took over before Vapor typed its message. Continue in the terminal",
            ),
            Self::PersonTook { typed: true } => (
                AttentionKind::Question,
                "you took over the editor. Check the draft before you send it",
            ),
            Self::Refused(refused) => {
                return Some(BlockedHandoff {
                    since: Instant::now(),
                    kind: AttentionKind::Error,
                    message: format!("Continued on {label}: {refused}. Continue in the terminal"),
                });
            }
            Self::Limited { reason, .. } => {
                return Some(BlockedHandoff {
                    since: Instant::now(),
                    kind: AttentionKind::Limit,
                    message: format!(
                        "{reason} on {label}. Vapor will try again when a login has room."
                    ),
                });
            }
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
            Self::Withheld { .. } | Self::EditorChanged { .. } | Self::Unconfirmed => return None,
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
/// How often the wrapper clears away the programs that a client left behind and that have ended.
const ORPHANS_EVERY: Duration = Duration::from_secs(60);

/// How long an attached replacement stays one row short before its size is put back.
/// Claude Code repaints its whole screen on each size it reads, but two resizes that land
/// together reach it as no change at all.
const REDRAW_NUDGE_GAP: Duration = Duration::from_millis(100);

/// How long the old client has to end after a move. Claude Code gives the shells that it
/// started a second and a half. Stopped before that, it leaves them running without an owner.
const END_GRACE: Duration = Duration::from_secs(2);

/// Writer half of a child PTY, shared between the session loop and the host-input thread.
type SharedPtyWriter = Arc<Mutex<Box<dyn Write + Send>>>;

/// Reports the current host terminal size, or `None` when it is unknown.
pub type SizeSource = Arc<dyn Fn() -> Option<TermSize> + Send + Sync>;

/// Whether `bytes` Vapor sends to submit a turn hold its Enter.
fn submits(bytes: &[u8]) -> bool {
    bytes.iter().any(|&b| b == b'\r' || b == b'\n')
}

/// Optional hook to customize a `SpawnSpec` before launching a child process
/// (e.g., for deterministic test harnesses overriding the binary per account).
pub type SpawnCustomizer = Arc<dyn Fn(&AccountRecord, SpawnSpec) -> SpawnSpec + Send + Sync>;

/// Optional callback invoked whenever an in-place swap commits a `HandoffReceipt`.
pub type HandoffCallback = Arc<dyn Fn(&HandoffReceipt) + Send + Sync>;

/// Optional callback invoked whenever the session emits a lifecycle `PoolEvent`.
pub type EventCallback = Arc<dyn Fn(PoolEvent) + Send + Sync>;
type ReportCallback = Arc<dyn Fn(PoolEvent, Option<vapor_proto::LimitProgress>) + Send + Sync>;

/// Has the daemon claim the free reset of a login.
pub type ClaimResetCallback =
    Arc<dyn Fn(&AccountRecord) -> Option<ClaimResetResponse> + Send + Sync>;

/// Optional callback invoked when launch-time verification observes a signed-out Claude harness.
pub type ClaudeSignedOutCallback = Arc<dyn Fn(&AccountId) + Send + Sync>;

/// The title of the running session that has the conversation with this ID open.
type OpenIn = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

#[cfg(test)]
type ClaudeAuthCheck = Arc<dyn Fn(&AccountRecord) -> Option<bool> + Send + Sync>;

/// Optional callback invoked right after the initial child PTY spawns (`pid`, `session_id`, `account_id`).
/// Told the wrapper's pid, its session, the leased account and, when known, the client's
/// own conversation id, at the first launch and after every account switch.
pub type SpawnCallback = Arc<dyn Fn(u32, &SessionId, &AccountId, Option<&str>) + Send + Sync>;

type ActiveSpawnCallback =
    Arc<dyn Fn(u32, &SessionId, &AccountId, ProviderKind, Option<&str>, Runs) + Send + Sync>;

/// A conversation to resume on the first launch, last written under `account`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ResumeConversation {
    pub id: String,
    pub account: AccountId,
}

/// The conversation that the next client opens.
#[derive(Debug, Default, PartialEq, Eq)]
enum NextConversation {
    /// The one that the session's command line names, if it names one.
    #[default]
    AsNamed,
    /// The one that runs now. It counts more than what the person typed at the start:
    /// `--continue` or a list would open another, and `/clear` leaves the named one.
    Running(ResumeConversation),
    /// A new one, because the running one didn't open on another login.
    New,
}

/// The words that make a client open a conversation.
fn open_command(client: ProviderKind, id: &str) -> Vec<String> {
    let [option, folder] = codex::STAYS_IN_ITS_FOLDER;
    let words = match client {
        ProviderKind::Claude => vec!["--resume", id],
        ProviderKind::Codex => vec![option, folder, "resume", id],
        ProviderKind::Antigravity => vec!["--conversation", id],
    };
    words.into_iter().map(str::to_owned).collect()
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
    pub extra_args: Vec<String>,
    /// The prefix of extra_args supplied by Vapor when reopening a task.
    saved_args: usize,
    pub initial_prompt: Option<String>,
    /// Resume this conversation at the first launch.
    pub resume: Option<ResumeConversation>,
    /// The model the session was started with, and the home folder that lists what
    /// each login offers. Each launch names it for the login it got.
    pub started: Option<(PathBuf, vapor_proto::dispatch::Started)>,
    pub handoff_dir: PathBuf,
    pub rows: u16,
    pub cols: u16,
    pub admission_timeout: Duration,
    pub lease_ttl_secs: u64,
    pub allow_model_fallback: bool,
    pub allow_cross_provider: bool,
    /// Start on the explicitly selected provider. Later swaps follow rotation policy.
    pub pin_initial_provider: bool,
    /// Start on this login. With `pin_initial_provider` the person chose it, and no other one
    /// takes its place. Later swaps follow the usual policy.
    pub first_login: Option<AccountId>,
    /// A worker of a mission. It leaves a login that is billed per token to the person.
    pub worker: bool,
    /// The chat or a worker of a mission. Its reports and messages say what comes next.
    pub mission: bool,
    /// The mission's own folder when Vapor started this worker in a worktree of it.
    pub mission_folder: Option<String>,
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
    /// Inspect finished turns and follow up when reasonable
    /// requested work remains.
    pub auto_followup: bool,
    /// Give each client the primer, the short note on working in a Vapor session.
    pub primer: bool,
    /// How the client's requests for permission are handled, and who judges them.
    pub approvals: ApprovalSettings,
    /// Standalone runners use only their explicit configuration.
    pub(crate) settings: Option<(settings::Reader, settings::SessionSettings)>,
    /// Request the provider reviewer for launches authorized to use native Auto Review.
    pub native_auto_review: bool,
    /// The saved options that this release can't use, by name. The session's record lists them.
    pub(crate) left_out: Vec<String>,
    /// `started` has every change that the person made since. What the last client ran, or was
    /// started with, is only what its login made of that.
    pub(crate) knows_the_choice: bool,
    /// How long a failed turn waits before it is retried, and how often.
    pub continue_policy: ContinuationPolicy,
    /// How long supervision waits at each step. Shorten only for mock clients.
    pub pace: Pace,
}

impl RunnerConfig {
    pub(crate) fn use_saved_args(&mut self, mut saved: Vec<String>) {
        let mut typed = Vec::new();
        if self.resume.is_some() {
            typed = running::choice_args(self.provider, &self.extra_args);
            running::omit_set_choices(self.provider, &mut saved, &typed);
            let mode = vapor_providers::mode::places(self.provider, &self.extra_args);
            if !mode.is_empty() {
                vapor_providers::mode::without(self.provider, &mut saved);
            }
            typed.extend(mode.into_iter().flat_map(|at| self.extra_args[at].to_vec()));
        }
        self.saved_args = saved.len();
        saved.extend(typed);
        self.extra_args = saved;
    }

    fn defaults_to_auto_review(&self) -> bool {
        self.native_auto_review && self.approvals.mode == crate::approvals::ApprovalMode::Auto
    }

    pub(crate) fn wants_approval_hook(&self) -> bool {
        self.defaults_to_auto_review()
            && self.provider != ProviderKind::Codex
            && vapor_providers::mode::left_open(self.provider, &self.extra_args)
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
            session_id: SessionId::new(pid, now),
            host_id: HostId(host),
            cwd: cwd.into(),
            model: None,
            extra_args: Vec::new(),
            saved_args: 0,
            initial_prompt: None,
            resume: None,
            started: None,
            handoff_dir,
            rows: 24,
            cols: 80,
            admission_timeout: Duration::from_secs(15),
            lease_ttl_secs: 300,
            allow_model_fallback: true,
            allow_cross_provider: true,
            pin_initial_provider: false,
            first_login: None,
            worker: false,
            mission: false,
            mission_folder: None,
            initial_queued_prompts: Vec::new(),
            answer_status_query: false,
            auto_approve_folder: true,
            auto_continue: true,
            auto_followup: true,
            primer: true,
            approvals: ApprovalSettings::default(),
            settings: None,
            native_auto_review: false,
            left_out: Vec::new(),
            knows_the_choice: false,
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

/// What became of a key for a question at a client's start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchKey {
    Sent,
    /// The client had written something that nobody has read yet.
    Deferred,
    Withheld,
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
    /// The client's program and the `HOME` it was given, for a later copy of this program.
    cwd_program: (String, Option<String>),
    /// How the client was launched, for a later copy of this program.
    launch: Launch,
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
    codex_start: codex_start::Startup,
    /// Set once the PTY reader thread has delivered `PtyEvent::Eof` (for instance inside
    /// `pump()` or `CheckOriginalBeforeStop`), because `wake_tx` keeps the channel
    /// connected after the reader thread exits.
    eof_seen: bool,
    screen: VtScreen,
    readings: readings::Readings,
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
    /// The person put a draft aside in Claude, and hasn't sent it since. It is lost with the client.
    draft_aside: bool,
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
    /// Since when the client's refusal stands on its screen, with no other complete frame
    /// between.
    stop_screen: Cell<Option<Instant>>,
    /// The client refused a turn, and no complete frame has shown another at work since.
    refused: Cell<bool>,
    /// Whether the client began with a question about trust that a person can decline and go
    /// on. `None` until it shows that question, or its editor, a turn, or a limit.
    declinable: Cell<Option<bool>>,
    /// How long a refusal must stand beside reported work before it is taken for the limit.
    limit_background_grace: Duration,
    reported: Option<ReportedStatuses>,
    /// Set from Vapor's own answer to a question until the client's report of it is over.
    answered: Cell<Option<answered::Answered>>,
    /// A full reset withdrew screen-based questions since the last supervision pass.
    screen_reset: bool,
    /// Set while nobody has asked this client for anything since it opened a conversation:
    /// the number of the person's Enters when it came on the screen, and of Vapor's. Until
    /// then a refusal in the conversation is an old one.
    opening_history: Option<(u64, u64)>,
    /// A failed handoff remains actionable across idle reports and partial redraws.
    blocked_handoff: Option<BlockedHandoff>,
    keeper: Option<Box<keeper::Keeper>>,
    /// Visible screen at the last text write, until the keeper takes it.
    paste_screen: Option<Instant>,
    settings: Option<settings::Reader>,
    /// Re-enabling continuation must not revive a turn skipped during a limit wait.
    skip_handoff: bool,
    /// Only the active client follows renewals. A replacement starts on its own grant.
    heartbeat: Option<Arc<renewal::Shared>>,
    /// Enters Vapor has written to this client.
    enters_written: std::cell::Cell<u64>,
    /// Answers Claude Code's questions about a conversation another account started.
    copier: AccountCopier,
    /// What answers for the folders that the person added in this session.
    adds: Vec<AddedAnswerer>,
    /// Looks for the conversation the client made when it copied one to this account.
    copy_watch: Option<CopyWatch>,
    /// The conversations the profile held for this folder at launch, for a launch that
    /// resumes one: the copy is the one that was not there.
    known_conversations: Option<std::collections::BTreeSet<String>>,
    /// Finds the login the copier may answer for, once the client asks about a copy.
    login_lookup: Option<LoginLookup>,
    /// Finds what the person said about external `CLAUDE.md` imports on another Claude login.
    imports_lookup: Option<mpsc::Receiver<Option<bool>>>,
    /// Cached answer from `imports_lookup` or `leaves` for this client's project.
    imports_answer: Option<Option<bool>>,
    /// The login that the session leaves for this one, if Vapor may answer here as the person
    /// did there.
    leaves: Option<AccountRecord>,
    /// The conversation Vapor placed in this harness's profile for this launch to resume,
    /// so a launch the switch passes over can take it back.
    placement: Vec<claude::Placement>,
    /// The Claude conversation this launch's command line resumes or forks: the one the
    /// client's copy question is about.
    resumed: Option<String>,
    /// This launch forks `resumed` under its own id (`native_id`).
    forks: bool,
    /// When a client shrunk by [`LivePty::force_redraw`] gets its size back.
    redraw_restore: Option<Instant>,
    doubts: doubt::Doubts,
    looks: look::Looks,
    paid: paid::Paid,
    /// When the client's copy question was first on screen.
    copy_asked_at: Option<Instant>,
    choice_audit: crate::launch_choice::Tracker,
    /// How this child handles permission prompts, fixed at launch.
    review_route: ReviewRoute,
    /// Show a missing primer only when this client takes the terminal.
    launch_notice: Option<&'static str>,
}

/// Whether a person typed while the client's copy question was on screen: since `asked`,
/// given that they last typed `typed_ago` before `now`.
fn copy_typed_over(asked: Option<Instant>, typed_ago: Option<Duration>, now: Instant) -> bool {
    match (asked, typed_ago) {
        (Some(asked), Some(ago)) => ago < now.saturating_duration_since(asked),
        _ => false,
    }
}

/// Ends what was begun under the person's `earlier` setting, once they changed it. While the
/// service is away no key goes out, and what waits goes on when it is back.
fn end_if_person_changed(
    policy: SessionPolicy,
    earlier: SessionPolicy,
    now_ms: u64,
    continuation: &mut Continuation,
    answerer: &mut FolderAnswerer,
    copier: &mut AccountCopier,
) {
    if policy.changed_by_person(earlier) {
        continuation.client_replaced(now_ms);
        answerer.yield_current();
        copier.yield_current();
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
        open: impl FnOnce() -> Option<String>,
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
        // The client says which conversation it has open. Its files can't tell the copies of
        // two sessions apart that were made in the same moment.
        let said = open().filter(|open| *open != self.original);
        let copy = said.or_else(|| {
            claude::find_copied_conversation(
                &self.profile,
                cwd,
                &self.original,
                &self.known,
                self.since,
            )
        })?;
        self.found = true;
        Some((self.original.clone(), Some(copy)))
    }
}

/// The parts of a client's launch the PTY keeps reading after it starts.
#[derive(Debug, Clone)]
struct Launch {
    /// The model this child received, even if the login's catalog changes later.
    model: Option<String>,
    explicit_id: Option<String>,
    named: Option<String>,
    started_at: SystemTime,
    collect: bool,
    index_metadata: bool,
}

const MISSING_FOLDER: &str = "The session folder is unavailable. Restore it and try again.";
const HOLDS_A_MESSAGE: &str = "Codex holds a message that it hasn't sent. Take it back, then \
                               send or delete it. Vapor goes on after that.";
const NEW_CONVERSATION: &str =
    "Codex refused the conversation of another login. The work goes on in a new one.";

// A drag install has no shell links. The client must be able to run the
// commands in its primer, even when Rex started the wrapper by absolute path.
fn bundled_cli_on_path(cmd: &mut CommandBuilder, program: &Path) {
    let Some(helpers) = vapor_os::paths::app_helpers(program) else {
        return;
    };
    let inherited = cmd
        .get_env("PATH")
        .into_iter()
        .flat_map(std::env::split_paths);
    let dirs = std::iter::once(helpers.to_path_buf()).chain(inherited.filter(|dir| dir != helpers));
    if let Ok(path) = std::env::join_paths(dirs) {
        cmd.env("PATH", path);
    }
}

impl LivePty {
    fn spawn(
        spec: &SpawnSpec,
        account: AccountRecord,
        provider: ProviderKind,
        size: TermSize,
        identity: ClientIdentity<'_>,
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
        // On Windows the builder replaces PATH, TEMP, and other variables with the
        // registry's values. Put the wrapper's own values back, so a private
        // profile's values apply and the program is found on its PATH. A name
        // that only the registry sets still reaches the client.
        for (key, value) in std::env::vars_os() {
            cmd.env(key, value);
        }
        let index_metadata = vapor_providers::trail::executable_path().is_ok();
        let collect = index_metadata && crate::trail::local_subscription(spec, provider);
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
        if provider == ProviderKind::Claude {
            // The shell, or the session that this one starts in, can name another login's folder.
            cmd.env_remove("CLAUDE_CONFIG_DIR");
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        if let Ok(program) = std::env::current_exe() {
            bundled_cli_on_path(&mut cmd, &program);
        }
        renderer::only_one(&mut cmd, spec);
        cmd.env("VAPOR_ACCOUNT_ID", &account.id.0);
        let notice = wish::nothing_else_decides(&mut cmd, spec, provider);
        identity.apply(&mut cmd);
        // Only Vapor speaks for this pane. The clients and the programs they
        // launch run inside its PTY and must not be able to replace its record.
        cmd.env_remove("OSC7577_TOKEN");
        cmd.env_remove(handover::HANDOVER_ENV);

        // portable-pty substitutes the home folder if the requested directory is gone.
        if !Path::new(&spec.cwd).is_dir() {
            return Err(MISSING_FOLDER.into());
        }
        // The first refusal can already be on disk when spawn returns.
        let started_at = SystemTime::now();
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("failed to spawn `{}`: {e}", spec.program))?;

        // Drop the slave handle in the parent so master reads receive EOF when child exits.
        drop(pair.slave);

        let mut pty = Self::assemble(
            spec,
            account,
            provider,
            size,
            pair.master,
            child,
            Launch {
                model: model_argument(&spec.argv).map(str::to_owned),
                explicit_id,
                named,
                started_at,
                collect,
                index_metadata,
            },
        )?;
        let opens = match provider {
            ProviderKind::Claude => claude::opens_conversation(&spec.argv),
            ProviderKind::Codex => codex::only_opens(&spec.argv),
            ProviderKind::Antigravity => false,
        };
        pty.opening_history = opens.then_some((0, 0));
        pty.launch_notice = notice;
        Ok(pty)
    }

    /// Takes over the client a previous copy of this program in this process started, as
    /// `carry` describes it, on the terminal `master` with the child `child`.
    fn adopt(
        carry: &handover::ClientCarry,
        account: AccountRecord,
        size: TermSize,
        master: Box<dyn MasterPty + Send>,
        child: Box<dyn Child + Send + Sync>,
    ) -> Result<Self, String> {
        let spec = carry.spec();
        let started_at = UNIX_EPOCH + Duration::from_millis(carry.started_at_ms);
        let mut pty = Self::assemble(
            &spec,
            account,
            carry.provider,
            size,
            master,
            child,
            Launch {
                model: carry.model.clone(),
                explicit_id: carry.explicit_id.clone(),
                named: carry.native_id.clone(),
                started_at,
                collect: carry.collect,
                index_metadata: carry.index_metadata,
            },
        )?;
        pty.modes.feed(&carry.modes);
        pty.review_route = reviewer(carry.provider, carry.review_route.into());
        pty.resumed = carry.resumed.clone();
        pty.forks = carry.forks;
        pty.opening_history = carry.only_opened.then_some((0, 0));
        Ok(pty)
    }

    /// What [`Self::adopt`] needs in the next copy of this program.
    fn client_carry(&self) -> handover::ClientCarry {
        handover::ClientCarry {
            provider: self.provider,
            program: self.cwd_program.0.clone(),
            cwd: self.cwd.clone(),
            home: self.cwd_program.1.clone(),
            config_dir: self.account.config_dir.clone(),
            started_at_ms: unix_ms(self.started_at),
            model: self.launch.model.clone(),
            explicit_id: self.launch.explicit_id.clone(),
            native_id: self.native_id.clone(),
            collect: self.launch.collect,
            index_metadata: self.launch.index_metadata,
            modes: self.modes.restore_bytes(),
            review_route: self.review_route.into(),
            resumed: self.resumed.clone(),
            forks: self.forks,
            only_opened: self.only_opened(),
        }
    }

    /// Whether this client opened a conversation, and nobody has asked it for anything yet.
    fn only_opened(&self) -> bool {
        let since = self.opening_history.map(|(_, written)| written);
        since == Some(self.enters_written.get())
    }

    fn assemble(
        spec: &SpawnSpec,
        account: AccountRecord,
        provider: ProviderKind,
        size: TermSize,
        master: Box<dyn MasterPty + Send>,
        child: Box<dyn Child + Send + Sync>,
        launch: Launch,
    ) -> Result<Self, String> {
        let TermSize { rows, cols } = size;
        let Launch {
            explicit_id,
            named,
            started_at,
            collect,
            index_metadata,
            ..
        } = launch.clone();
        let mut reader = master
            .try_clone_reader()
            .map_err(|e| format!("failed to clone PTY reader: {e}"))?;
        let writer = master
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

        // A client that was taken over may have left the conversation it was started with.
        let native_id = named.or(explicit_id);
        let trail_source = if collect {
            child
                .process_id()
                .zip(account.config_dir.as_ref())
                .and_then(|(pid, profile)| {
                    Some(crate::trail::NativeSource {
                        bin: spec.program.clone(),
                        profile_key: vapor_providers::trail::profile_key(Path::new(profile))?,
                        kind: provider,
                        profile: PathBuf::from(profile),
                        cwd: spec.cwd.clone(),
                        explicit_id: native_id.clone(),
                        pid,
                    })
                })
        } else {
            None
        };
        let conversation_source = (provider != ProviderKind::Claude || index_metadata)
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
            cwd_program: (
                spec.program.clone(),
                spec.env
                    .iter()
                    .rev()
                    .find(|(k, _)| k == "HOME")
                    .map(|(_, v)| v.clone()),
            ),
            launch,
            agy: (provider == ProviderKind::Antigravity).then(|| agy_opus::Client::new(spec)),
            session_access: None,
            native_id,
            trail_source,
            conversation_source,
            master,
            writer: Arc::new(Mutex::new(writer)),
            child,
            rx,
            wake_tx,
            reads,
            absorbed_reads: 0,
            codex_start: codex_start::Startup::default(),
            eof_seen: false,
            readings: readings::Readings::default(),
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
            draft_aside: false,
            native_status: false,
            report_epoch: 0,
            progress_seq: 0,
            native_progress: None,
            native_dialog_progress: None,
            stop_screen: Cell::new(None),
            refused: Cell::new(false),
            declinable: Cell::new(None),
            limit_background_grace: Pace::default().limit_background_grace,
            reported: None,
            answered: Cell::new(None),
            screen_reset: false,
            opening_history: None,
            blocked_handoff: None,
            keeper: None,
            paste_screen: None,
            skip_handoff: false,
            settings: None,
            heartbeat: None,
            enters_written: std::cell::Cell::new(0),
            copier: AccountCopier::new(false, None, Instant::now(), Pace::default()),
            copy_watch: None,
            known_conversations: None,
            login_lookup: None,
            leaves: None,
            placement: Vec::new(),
            redraw_restore: None,
            doubts: Default::default(),
            looks: Default::default(),
            paid: Default::default(),
            resumed: None,
            forks: false,
            copy_asked_at: None,
            choice_audit: Default::default(),
            review_route: ReviewRoute::Terminal,
            launch_notice: None,
            adds: Vec::new(),
            imports_lookup: None,
            imports_answer: None,
        })
    }

    fn show_launch_notice(&mut self, out: &mut impl Write) {
        if let Some(message) = self.launch_notice.take() {
            let _ = write!(out, "[vapor] {message}\r\n");
        }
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
            || self.looks.awaited()
        {
            // During a synchronized update the terminal keeps showing the
            // previous frame. Preserve its age only if that grid was on
            // screen at the start. On close, compare the full menu or the
            // client's work state again. A split cursor control can also
            // leave a grid unchanged outside synchronized updates.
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
        audited: bool,
    ) -> LaunchKey {
        let mut unread = false;
        let current = || selection.is_none_or(MenuSelection::current);
        let result = self.send_keys_or_defer(key, current, || unread = true);
        if unread {
            return LaunchKey::Deferred;
        }
        if key == b"\r" {
            if matches!(result, Ok(true)) {
                self.pressed_enter();
            }
            if audited {
                self.choice_audit
                    .entered(&result, selection.map_or(0, |seen| seen.generation));
            }
        }
        if matches!(result, Ok(true)) {
            LaunchKey::Sent
        } else {
            LaunchKey::Withheld
        }
    }

    /// Both the visible client and a hidden replacement can ask these questions.
    /// Read before each arrow and Enter, outside the session policy lock.
    fn check_launch_settings(
        &mut self,
        view: &ScreenView,
        answerer: &mut FolderAnswerer,
        pending: &mut Option<PtyEvent>,
    ) -> bool {
        let folder = view.folder_question.is_some()
            && !answerer.answered()
            && answerer.left_to_person().is_none();
        let copy = view.account_copy.as_ref().filter(|_| {
            self.copier.enabled()
                && self.copier.copied_at().is_none()
                && self.copier.left_to_person().is_none()
        });
        let added = !self.adds.is_empty() && vapor_vt::read_added_folder(&self.screen).is_some();
        if self.settings.is_none() || (!folder && !added && copy.is_none()) {
            return true;
        }
        let latest = match self.read_settings(pending) {
            Ok(settings) => Some(settings),
            // The question still shows on the next pass, and nobody has said no.
            Err(settings::Unread::Later) => return false,
            Err(settings::Unread::Gone) => None,
        };
        if !latest.as_ref().is_some_and(|s| s.approve_folder) {
            if folder {
                answerer.key_withheld();
            }
            if added {
                self.adds.iter_mut().for_each(AddedAnswerer::key_withheld);
            }
        }
        if let Some(question) = copy
            && !latest.is_some_and(|s| s.copy_conversation)
        {
            self.login_lookup = None;
            self.copier.yield_current();
            self.copier.key_withheld(question.stage);
        }
        true
    }

    fn answer_launch_question<Q: crate::autopilot::LaunchQuestion>(
        &mut self,
        now: Instant,
        answerer: &mut crate::autopilot::LaunchAnswerer<Q>,
        question: Option<&Q>,
        selection: Option<MenuSelection<'_>>,
        audited: bool,
    ) {
        if let Some(key) = answerer.observe(
            now,
            question,
            now.duration_since(self.last_output),
            selection.is_some_and(|seen| seen.generation != 0 || !seen.current()),
            &self.modes,
        ) {
            match self.send_launch_key(key, selection, audited) {
                LaunchKey::Sent => {}
                LaunchKey::Deferred => answerer.key_deferred_for_output(),
                LaunchKey::Withheld => answerer.key_withheld(),
            }
        }
    }

    fn answer_folder(
        &mut self,
        now: Instant,
        answerer: &mut FolderAnswerer,
        question: Option<&FolderQuestion>,
        selection: Option<MenuSelection<'_>>,
    ) {
        self.answer_launch_question(now, answerer, question, selection, true);
    }

    /// Closes Codex's startup recap overlay in a visible session with a single Escape via
    /// `send_keys_or_defer`, so human input or a newer frame cancels the write under the lock.
    fn dismiss_recap_card(
        &mut self,
        now: Instant,
        pace: Pace,
        selection: MenuSelection<'_>,
        typing: MenuSelection<'_>,
        escapes: &mut u8,
        last_escape: &mut Option<Instant>,
    ) -> bool {
        if *escapes >= admission::MAX_RECAP_ESCAPES
            || !self.output_current()
            || now.duration_since(self.last_output) < pace.output_quiet
            || last_escape.is_some_and(|at| now.duration_since(at) < admission::RECAP_ESCAPE_GAP)
        {
            return false;
        }
        let mut unread = false;
        let current = || selection.current() && typing.current();
        let sent = self.send_keys_or_defer(b"\x1b", current, || unread = true);
        if !unread && matches!(sent, Ok(true)) {
            *escapes += 1;
            *last_escape = Some(now);
            true
        } else {
            false
        }
    }

    /// The person has said yes to these folders in this session. Says whether the question
    /// about one of them needs nobody else.
    fn answer_added(&mut self, now: Instant, selection: Option<MenuSelection<'_>>) -> bool {
        if self.adds.is_empty() {
            return false;
        }
        let Some(question) = vapor_vt::read_added_folder(&self.screen) else {
            return false;
        };
        let Some(at) = self.adds.iter().position(|adds| adds.is_for(&question)) else {
            return false;
        };
        let mut answerer = self.adds.swap_remove(at);
        let quiet = now.duration_since(self.last_output);
        let typed = selection.is_some_and(|seen| seen.generation != 0 || !seen.current());
        if let Some(key) = answerer.observe(now, Some(&question), quiet, typed, &self.modes) {
            match self.send_launch_key(key, selection, false) {
                LaunchKey::Sent => {}
                LaunchKey::Deferred => answerer.key_deferred_for_output(),
                LaunchKey::Withheld => answerer.key_withheld(),
            }
        }
        let answering = answerer.answering(now);
        self.adds.push(answerer);
        answering
    }

    /// Takes what the lookup of the login found, or gives it up after its time. This asks
    /// neither the service nor the settings, so nobody waits longer for a login than that.
    fn end_login_lookup(&mut self, now: Instant) {
        if let Some(login) = self.login_lookup.as_mut().and_then(|l| l.poll(now)) {
            self.copier.learn_login(login);
            self.login_lookup = None;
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
        if self.copier.left_to_person().is_some() {
            return;
        }
        if question.is_some() && self.copy_asked_at.is_none() {
            self.copy_asked_at = Some(now);
        }
        let typed_ago = selection.and_then(MenuSelection::since_last);
        let person_typed = copy_typed_over(self.copy_asked_at, typed_ago, now)
            || question.is_some() && selection.is_some_and(|seen| !seen.current());
        // The login is looked up once the client asks, so a launch the client never asks
        // about costs nothing. Until the lookup ends the copier waits.
        if question.is_some()
            && let Some(lookup) = self.login_lookup.as_mut()
            && !lookup.started()
        {
            lookup.start(now);
            self.copier.await_login();
        }
        self.end_login_lookup(now);
        if let Some(key) = self.copier.observe(
            now,
            question,
            now.duration_since(self.last_output),
            person_typed,
            &self.modes,
        ) && let Some(question) = question
        {
            match self.send_launch_key(key, selection, true) {
                LaunchKey::Sent => {}
                LaunchKey::Deferred => self.copier.key_deferred_for_output(question.stage),
                LaunchKey::Withheld => self.copier.key_withheld(question.stage),
            }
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
        let (pid, started) = (self.child.process_id(), self.started_at);
        let watch = self.copy_watch.as_mut()?;
        let profile = watch.profile.clone();
        let open = || Some(ClaudeSession::of(&profile, pid?, started)?.id);
        let (original, copy) = watch.poll(now, &self.cwd, every, open)?;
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
        self.absorb_observing(chunk, answer_query, &mut |_| {})
    }

    /// PTY read boundaries are arbitrary. Check synchronized redraws that
    /// would otherwise be overwritten before the end of a read. As usual,
    /// finish consuming the bytes even when a redraw withdraws permission.
    fn absorb_observing(
        &mut self,
        chunk: &[u8],
        answer_query: bool,
        observe: &mut dyn FnMut(&Self),
    ) -> bool {
        self.absorb_before(chunk, answer_query, limit_input::Boundary::Frame, observe)
    }

    /// Observe a complete grid before the next terminal control can
    /// replace it. The caller selects which controls matter for its check.
    fn absorb_before(
        &mut self,
        chunk: &[u8],
        answer_query: bool,
        boundary: limit_input::Boundary,
        observe: &mut dyn FnMut(&Self),
    ) -> bool {
        self.absorbed_reads = self.absorbed_reads.wrapping_add(1);
        self.codex_start.feed(chunk);
        self.last_output = Instant::now();
        self.modes.feed(chunk);
        let mut reported = false;
        let watching = self.agy.as_ref().is_some_and(agy_opus::Client::watching);
        let mut remaining = chunk;
        while let Some(&byte) = remaining.first() {
            // One PTY read can include the working frame and the subsequent
            // clear. Observe it before a cursor move can erase the evidence.
            if watching
                && matches!(byte, 0x1b | b'\r' | 8)
                && let Some(client) = &mut self.agy
            {
                client.observe(&self.screen);
            }
            let synchronized = self.screen.synchronized_since().is_some();
            // Inspect the outgoing grid before an escape starts, even if
            // the rest of the cursor move or clear is in another read.
            if matches!(byte, 0x1b | 8..=13)
                && remaining.len() != chunk.len()
                && self.screen.frame_complete()
                && boundary.reached(&self.screen, remaining)
            {
                observe(self);
            }
            let event = self.screen.feed_next(&mut remaining);
            if synchronized && self.screen.frame_complete() && !remaining.is_empty() {
                self.note_draft_aside();
                observe(self);
            }
            let Some(event) = event else {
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
                    )
                        // The turn is over, and its record said so first.
                        && !(self.reported.as_ref()).is_some_and(|r| r.lost_sign_in(&report))
                    {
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
                    if matches!(event, TerminalStatusEvent::FullReset) {
                        self.stop_screen.set(None);
                    }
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
            self.note_draft_aside();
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

    /// The menu of a limit hides the editor and the words above it, so each frame counts.
    fn note_draft_aside(&mut self) {
        if self.provider == ProviderKind::Claude
            && let Some(aside) = self.screen.claude_draft_put_aside()
        {
            self.draft_aside = aside;
        }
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
                "This model is unavailable. Review the change in the Codex terminal.".into(),
            ))
        } else if let Some(question) = &view.folder_question {
            Some(ScreenQuestion::Permission(folder_request(question).into()))
        } else if view.account_copy.is_some() {
            Some(ScreenQuestion::Permission(
                "Asking whether to copy this conversation from another account".into(),
            ))
        } else if view.menu
            // A report that names the wait says more. Claude Code's "dialog open" doesn't.
            && (self.reported.as_ref())
                .is_none_or(ReportedStatuses::allows_limit_dialog_beside_work)
        {
            Some(ScreenQuestion::Permission("Waiting for your answer".into()))
        } else {
            None
        }
    }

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
        tracker.sync_permission(question.clone(), approval, drawn);
        if self.native_status {
            return Ok(());
        }
        if let Some(question) = question
            && approval.is_none()
        {
            let notice = TerminalNotice::Question(question.message().to_owned());
            if last.as_ref() != Some(&notice) && tracker.hold_kind() == Some(question.kind()) {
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
            || (bytes != b"\x1b" && self.codex_model_offer())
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
        // Leave can arrive after a paste, before the writer accepts Enter.
        let sent = self.send_keys_if(bytes, || !self.reserved() && allowed())?;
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
        input: MenuSelection<'_>,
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
        let sent = self.write_bytes_if(self.modes.key_for(step), || {
            self.output_current() && input.current()
        })?;
        if sent && step == vapor_vt::FolderStep::Confirm {
            self.pressed_enter();
        }
        Ok(sent.then_some(step))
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

    /// [`ReportedStatuses::turn_over`], and nothing is known of a client that doesn't report.
    fn turn_over(&self) -> bool {
        (self.reported.as_ref()).is_none_or(ReportedStatuses::turn_over)
    }

    /// What the client reports about its turn. Background agents, shells, and workflows
    /// report work too. Once the client refused a turn, only its screen shows that another
    /// one runs.
    fn turn_activity(&self) -> SessionActivity {
        match self.native_activity() {
            SessionActivity::Working if self.refused.get() => SessionActivity::Idle,
            SessionActivity::NeedsYou if self.turn_over() => SessionActivity::Idle,
            activity => activity,
        }
    }

    /// Changes when the client reports that a turn works or asks something, also if it is
    /// over by the next look.
    fn turn_progress(&self) -> Option<u64> {
        (!self.refused.get()).then_some(self.progress_seq)
    }

    /// Whether the client's refusal outlasts the work that it still reports. A report beside
    /// a new refusal can mean a turn that began after it and isn't painted yet.
    fn limit_grace_elapsed(&self) -> bool {
        self.stop_screen
            .get()
            .is_some_and(|at| self.refused.get() || at.elapsed() >= self.limit_background_grace)
    }

    /// Background agents, shells, and workflows go on reporting work after the refusal, and
    /// that doesn't change it.
    fn limit_menu_outlasted_background(&self, cls: ScreenClassification) -> bool {
        is_stop_screen(cls) && self.limit_grace_elapsed()
    }

    /// Takes in what a complete frame shows of a refusal, or of a turn after it.
    fn note_limit_menu(&self, cls: ScreenClassification) {
        if at_work(cls) {
            self.refused.set(false);
        }
        if !is_stop_screen(cls) {
            self.stop_screen.set(None);
        } else if self.stop_screen.get().is_none() {
            self.stop_screen.set(Some(Instant::now()));
        }
    }

    /// Whether `limit`, once read from the screen, stands however the client reports its
    /// background work. Half a frame doesn't tell.
    fn limit_stands(&self, limit: ScreenClassification) -> bool {
        !self.screen.frame_complete()
            || (is_limit_state(limit).is_some() && ScreenView::read(self).classification == limit)
    }

    fn limit_activity_allows(&self, cls: ScreenClassification) -> bool {
        if self.provider == ProviderKind::Claude
            && matches!(
                cls,
                ScreenClassification::ClaudeCode(ClaudeCodeState::LimitDialog)
            )
        {
            let outlasted = self.limit_menu_outlasted_background(cls);
            self.reported.as_ref().is_none_or(|reports| {
                if outlasted {
                    reports.allows_limit_dialog_beside_work()
                } else {
                    reports.allows_limit_dialog()
                }
            })
        } else if self.limit_menu_outlasted_background(cls) {
            // Non-modal limit notices (`ClientResetWait` or Codex's usage-limit notice)
            // outlast background work after the grace period, but any `NeedsYou` block
            // (including Claude's `"dialog open"` modal report) still holds the session.
            self.reported
                .as_ref()
                .is_none_or(|reports| reports.allows_limit_notice_beside_work())
        } else {
            self.native_activity() == SessionActivity::Idle
        }
    }

    fn limit_frame_current(&self, cls: ScreenClassification) -> bool {
        let epoch = self.screen.screen_epoch();
        let work_stale = !self.limit_menu_outlasted_background(cls)
            && self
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

    // At detection and again before stopping the original, a logged
    // refusal may fall between erase and repaint. Wait for visible text
    // because the next rows may ask the person a question.
    fn transcript_limit_frame(&self) -> bool {
        self.turn_over() && self.has_text()
    }

    fn has_text(&self) -> bool {
        (self.screen.grid().iter().flatten()).any(|c| !c.is_whitespace())
    }

    fn transcript_limit_current(&self, at_ms: u64) -> bool {
        self.transcript_limit_frame()
            && self.native_progress.is_none_or(|p| at_ms > unix_ms(p.at))
            && self
                .native_dialog_progress
                .is_none_or(|p| at_ms > unix_ms(p.at))
    }

    fn editor_state(&self) -> ScreenClassification {
        let state = classify(to_vt_provider(self.provider), &self.screen);
        if !self.only_opened() {
            return self.paid.at_limit(state, &self.screen);
        }
        match state {
            ScreenClassification::ClaudeCode(ClaudeCodeState::ClientResetWait)
                if vapor_vt::claude_limit_in_history(&self.screen.visible_lines()) =>
            {
                ScreenClassification::ClaudeCode(ClaudeCodeState::EmptyInputBox)
            }
            ScreenClassification::Codex(CodexState::UsageLimitRefusal)
                if vapor_vt::codex_limit_in_history(&self.screen.visible_lines()) =>
            {
                ScreenClassification::Codex(CodexState::EmptyInputBox)
            }
            _ => state,
        }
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
        if let Some(reason) = is_limit_state(self.editor_state()) {
            return Some(PromptDelivery::Limited { reason, entered });
        }
        let view = ScreenView::read(self);
        let native = self.turn_activity();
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
        let mut frames = 128;
        for _ in 0..128 {
            if !accept(self) {
                return Ok(false);
            }
            match self.rx.try_recv() {
                Ok(PtyEvent::Output(chunk)) => {
                    self.show(host, &chunk)
                        .map_err(|e| format!("failed to write host output: {e}"))?;
                    let mut valid = true;
                    self.absorb_observing(&chunk, answer_query, &mut |pty| {
                        valid = valid && frames > 0 && accept(pty);
                        if valid {
                            frames -= 1;
                        }
                    });
                    if !valid {
                        return Ok(false);
                    }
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
        let ready = |pty: &Self| {
            ScreenView::read(pty).at_empty_prompt && pty.delivery_refusal(false, false).is_none()
        };
        // A native question or activity followed by idle in the same
        // read is still a change since admission.
        let progress = self.progress_seq;
        Ok(self.drain_while(&mut io::sink(), true, |pty| {
            // Codex can split a full erase and its repaint across reads.
            // Only an entirely blank intermediate grid may bridge the two.
            let erased = || {
                pty.provider == ProviderKind::Codex
                    && pty.screen.drawn_since_resize()
                    && pty.native_activity() == SessionActivity::Idle
                    && pty.screen.grid().iter().flatten().all(|c| *c == ' ')
            };
            pty.progress_seq == progress && (!pty.screen.frame_complete() || ready(pty) || erased())
        })? && self.screen.frame_complete()
            && ready(self))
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
        renderer::hang_up(&mut *self.child);
        renderer::wait_for_end(&mut *self.child, Instant::now() + END_GRACE);
    }

    /// Ends the client out of sight. What it prints then, and how it ends, is no part of the
    /// session.
    fn end(self) {
        let until = renderer::patience(self.provider, self.started, Instant::now(), END_GRACE);
        let Self {
            mut child,
            rx,
            writer,
            master,
            ..
        } = self;
        renderer::hang_up(&mut *child);
        std::thread::spawn(move || {
            renderer::wait_for_end(&mut *child, until);
            // Its output needs a reader until here, or it could wait forever to print. And a
            // terminal that closes sends an Enter, which a client could still take.
            drop((rx, writer, master));
        });
    }

    /// Takes back what Vapor left in this harness's profile for a launch the switch passed
    /// over, once its client is gone: the copy the client made when Vapor answered its copy
    /// question, and the conversation Vapor placed for it to resume. Each goes only while
    /// nothing used it; otherwise it stays. Returns the copy's record, when Vapor had the
    /// client make one.
    fn take_back(&mut self, ended: SystemTime) -> Vec<CopyTakenBack> {
        let mut left = Vec::new();
        left.extend(self.take_back_copy(ended));
        // A placement the client changed stays; so does the copy it moved aside.
        for placement in std::mem::take(&mut self.placement).iter().rev() {
            left.extend(placement_kept(placement, self.started_at));
        }
        left
    }

    fn take_back_copy(&self, ended: SystemTime) -> Option<CopyTakenBack> {
        let (at, cwd) = (self.copier.copied_at()?, &self.cwd);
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

/// The conversation that a file of Claude Code or Codex belongs to, by the file's name.
fn conversation_in(file: &Path) -> Option<&str> {
    let name = file.file_stem()?.to_str()?;
    codex::conversation_of(file).or(claude::is_conversation_id(name).then_some(name))
}

/// Takes back `placement`, made at `at`, and returns its record when it stays.
fn placement_kept(placement: &claude::Placement, at: SystemTime) -> Option<CopyTakenBack> {
    let claude::Undone::Kept(_) = claude::undo_placement(placement) else {
        return None;
    };
    let id = conversation_in(&placement.path)?;
    Some(CopyTakenBack {
        from_id: id.to_owned(),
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
    on_event: Option<ReportCallback>,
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
    fn emit(&self, record: vapor_proto::ApprovalRecord) {
        if let Some(cb) = &self.on_event {
            cb(PoolEvent::ApprovalUpdated(record), None);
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

/// A login's default can change without the wrapper knowing which model it runs.
fn model_oversight(model: Option<&str>) -> OversightLevel {
    match model {
        Some(id) if !id.trim().is_empty() => oversight_for_model(Some(id)),
        _ => OversightLevel::Elevated,
    }
}

/// Read the final command line. The last model option wins, but a local provider
/// can use the name of a hosted model, so its name cannot establish the review level.
fn model_argument(argv: &[String]) -> Option<&str> {
    let mut options = argv
        .iter()
        .map(String::as_str)
        .take_while(|arg| *arg != "--");
    let mut model = None;
    while let Some(arg) = options.next() {
        if matches!(arg, "--oss" | "--local-provider") || arg.starts_with("--local-provider=") {
            return None;
        }
        if matches!(arg, "--model" | "-m") {
            model = Some(options.next()?);
        } else if let Some(value) = arg
            .strip_prefix("--model=")
            .or_else(|| arg.strip_prefix("-m="))
            .or_else(|| arg.strip_prefix("-m"))
        {
            model = Some(value);
        } else if matches!(
            arg,
            "--prompt-interactive" | "-i" | "--append-system-prompt" | "--system-prompt"
        ) {
            options.next()?;
        } else {
            let setting = match arg {
                "-c" | "--config" => options.next()?,
                _ => match arg
                    .strip_prefix("--config=")
                    .or_else(|| arg.strip_prefix("-c="))
                    .or_else(|| arg.strip_prefix("-c"))
                {
                    Some(value) => value,
                    None => continue,
                },
            };
            let (key, value) = setting.split_once('=')?;
            let value = unquote_toml_str(value);
            match unquote_toml_str(key) {
                "model" => model = Some(value),
                "model_provider"
                    if !matches!(
                        value.to_ascii_lowercase().as_str(),
                        "openai" | "anthropic" | "google"
                    ) =>
                {
                    return None;
                }
                _ => {}
            }
        }
    }
    model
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
            &claude::project_of(&self.source, &self.source_id, cwd),
            &self.source_id,
            &self.target_id,
        )
        .ok()
    }
}

/// Runs a provider CLI inside a `portable-pty` pair and performs seamless in-place
/// account rotations whenever the VT screen classifier detects a usage limit.
pub struct PtySessionRunner<T: PoolTransport> {
    config: RunnerConfig,
    /// Why the switch under way began, for its receipt.
    switch_reason: RefCell<Option<String>>,
    /// The harnesses the current rotation tried that did not take over, and why.
    switch_misses: RefCell<Vec<(String, SwitchMiss)>>,
    /// The login the current rotation tried last.
    tried: RefCell<Option<AccountId>>,
    /// The Claude conversation a launch that resumes one continues, once the client copied
    /// it to another account under a new id, and the harness that holds the copy.
    copied: RefCell<Option<ResumeConversation>>,
    /// The id the session's `--fork-session` launch gave its fork, which later launches
    /// resume.
    fork: RefCell<Option<String>>,
    /// Taken by the next launch.
    next_conversation: RefCell<NextConversation>,
    /// Where the session works. `/cd` and a worktree change it.
    folder: RefCell<String>,
    /// The conversation the last spawn spec placed for its launch to resume.
    placed: RefCell<Vec<claude::Placement>>,
    /// The conversation that the person named by its ID, and the login with its newest copy.
    named: RefCell<Option<ResumeConversation>>,
    pending_carries: RefCell<Vec<claude::StagedTreeCopy>>,
    /// A client of this session asked about trust in a way that a person can decline and go
    /// on. Only they know what they said, so the next client's question is theirs too.
    declinable: Cell<bool>,
    transport: Arc<T>,
    releases: RefCell<Vec<JoinHandle<()>>>,
    // The login list read after acquiring a replacement also locates Claude's copies.
    launch_accounts: RefCell<Option<Vec<AccountRecord>>>,
    replacement_settings: Cell<Option<tokio::sync::oneshot::Receiver<settings::Reply>>>,
    spawn_customizer: Option<SpawnCustomizer>,
    on_handoff: Option<HandoffCallback>,
    on_retry_wait: Option<Box<dyn Fn() + Send + Sync>>,
    on_event: Option<ReportCallback>,
    limit_record: RefCell<Option<limit_record::Current>>,
    sight: sight::Teller,
    /// Decides approval requests in place of the configured judges. For tests.
    judge: Option<JudgeFn>,
    /// Decides post-turn follow-ups in place of the configured judges. For tests.
    followup_judge: Option<FollowupJudgeFn>,
    on_claim_reset: Option<ClaimResetCallback>,
    on_claude_signed_out: Option<ClaudeSignedOutCallback>,
    open_in: Option<OpenIn>,
    #[cfg(test)]
    claude_auth_check: Option<ClaudeAuthCheck>,
    #[cfg(test)]
    heartbeat_ticks: Cell<Option<mpsc::Receiver<u64>>>,
    inbox: Option<InboxLink>,
    on_spawn: Option<ActiveSpawnCallback>,
    /// What the last registration said about them.
    registered: RefCell<Runs>,
    session_token: Option<SessionTokenSource>,
    local_access: Option<crate::client::DaemonEndpoint>,
    approval_control: SessionApproval,
    rex_recovery: bool,
    restore: Option<Box<vapor_providers::rex_recovery::Checkpoint>>,
    own_wait: RefCell<Option<own_login::OwnWait>>,
    continuation: Option<mpsc::Receiver<SessionPolicy>>,
    size_source: Option<SizeSource>,
    /// Size every child PTY is created with and kept at; follows the host terminal.
    size: Cell<TermSize>,
    /// A refusal outranks room in the old window, even when the daemon missed the limit.
    limited: RefCell<BTreeMap<AccountId, availability::Refusal>>,
    /// The model and effort that each client last ran with in this session.
    kept: RefCell<BTreeMap<ProviderKind, running::Kept>>,
    /// The client of the model that the person picked last, once that isn't the client that
    /// the session was started with.
    home: Cell<Option<ProviderKind>>,
    /// The running client began a new conversation, and its record hasn't been read yet.
    anew: Cell<bool>,
    /// The running client hasn't named its level since the start.
    unheard: Cell<bool>,
    follower: RefCell<Option<running::Follower>>,
    /// The model and effort that the running client was started with.
    chosen: RefCell<running::Kept>,
    /// The permission mode of the session.
    held: RefCell<mode::Held>,
    /// Whether the session's last Claude Code drew in fullscreen.
    fullscreen: Cell<Option<bool>>,
    /// Whether work that was cut off goes on by itself, as the settings last said.
    goes_on: Cell<bool>,
    /// What a session of this computer locks while it starts its next client.
    turns: Option<PathBuf>,
    /// Claude harnesses observed signed out before launch so errors summarize them accurately.
    signed_out_claude: RefCell<Vec<AccountId>>,
    /// The session an earlier copy of Vapor in this process handed over across `exec`.
    handover: Option<handover::Handover>,
    /// Reads the report roles this wrapper holds, for handing the session to a newer
    /// release. `None` keeps the session on this release.
    report_carry: Option<ReportCarrySource>,
}

/// Reads the daemon roles a wrapper holds, for the release it hands its session to.
pub(crate) type ReportCarrySource =
    Box<dyn Fn() -> (crate::client::ReportCarry, Option<handover::Opening>) + Send + Sync>;

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    pub fn new(config: RunnerConfig, transport: T) -> Self {
        Self::from_shared(config, Arc::new(transport))
    }

    /// For a pool that others change too.
    pub fn from_shared(config: RunnerConfig, transport: Arc<T>) -> Self {
        let size = TermSize {
            rows: config.rows.max(1),
            cols: config.cols.max(1),
        };
        let settings = config.settings.as_ref().map(|(_, initial)| initial);
        let goes_on = config.turns(settings, false).handoff;
        Self {
            folder: RefCell::new(config.cwd.clone()),
            config,
            declinable: Cell::new(false),
            switch_reason: RefCell::new(None),
            switch_misses: RefCell::new(Vec::new()),
            tried: RefCell::new(None),
            copied: RefCell::new(None),
            fork: RefCell::new(None),
            next_conversation: RefCell::default(),
            placed: RefCell::default(),
            named: RefCell::default(),
            pending_carries: RefCell::new(Vec::new()),
            transport,
            releases: RefCell::default(),
            launch_accounts: RefCell::default(),
            replacement_settings: Cell::default(),
            spawn_customizer: None,
            on_handoff: None,
            on_event: None,
            limit_record: RefCell::default(),
            sight: Default::default(),
            on_retry_wait: None,
            judge: None,
            followup_judge: None,
            on_claim_reset: None,
            on_claude_signed_out: None,
            open_in: None,
            #[cfg(test)]
            claude_auth_check: None,
            #[cfg(test)]
            heartbeat_ticks: Cell::new(None),
            inbox: None,
            on_spawn: None,
            registered: RefCell::default(),
            session_token: None,
            local_access: None,
            approval_control: SessionApproval::new(true),
            rex_recovery: false,
            restore: None,
            own_wait: RefCell::default(),
            continuation: None,
            size_source: None,
            size: Cell::new(size),
            kept: RefCell::default(),
            home: Cell::default(),
            anew: Cell::default(),
            unheard: Cell::default(),
            follower: RefCell::default(),
            chosen: RefCell::default(),
            held: RefCell::default(),
            fullscreen: Cell::default(),
            goes_on: Cell::new(goes_on),
            turns: None,
            limited: RefCell::new(BTreeMap::new()),
            signed_out_claude: RefCell::new(Vec::new()),
            handover: None,
            report_carry: None,
        }
    }

    /// Takes over the session an earlier copy of Vapor in this process handed over,
    /// instead of leasing a harness and starting a client.
    pub(crate) fn with_handover(mut self, handover: Option<handover::Handover>) -> Self {
        self.handover = handover;
        self
    }

    /// Lets an idle session move to a newer installed release, handing over the daemon
    /// roles `carry` reads.
    pub(crate) fn with_release_handover(mut self, carry: ReportCarrySource) -> Self {
        self.report_carry = Some(carry);
        self
    }

    /// Remembers that the client refused a turn. One model's own limit leaves the login open
    /// for the others, and that model's meter keeps the session away from it.
    fn note_refusal(&self, active: &LivePty, now: u64) {
        let of_a_model = active.provider == ProviderKind::Claude
            && matches!(
                claude_limited_model(&active.screen),
                Some(LimitedModel::Named(_))
            );
        if !of_a_model {
            self.note_limited(&active.account, now);
        }
    }

    /// Remembers that `account` showed a usage limit, until the reset its meters name, or
    /// for [`Pace::rewalk_unknown`] when they name none.
    fn note_limited(&self, account: &AccountRecord, now: u64) {
        let until = ranking::limit_lifts_at(account, now).unwrap_or_else(|| {
            now.saturating_add(self.config.pace.rewalk_unknown.as_secs().max(1))
        });
        let mut limited = self.limited.borrow_mut();
        let until = limited
            .get(&account.id)
            .map_or(until, |old| old.until.max(until));
        limited.insert(
            account.id.clone(),
            availability::Refusal {
                at: now,
                until,
                usage: account.usage.clone(),
            },
        );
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

    /// The local host controls automatic answers for this wrapper through this handle.
    #[must_use]
    pub fn with_session_approval(mut self, control: SessionApproval) -> Self {
        self.approval_control = control;
        self
    }

    /// At a limit, sessions that name the same `file` start their next clients one after
    /// the other.
    #[must_use]
    pub fn with_turns(mut self, file: PathBuf) -> Self {
        self.turns = Some(file);
        self
    }

    /// Attaches a callback invoked for session lifecycle `PoolEvent`s.
    pub fn with_event_callback<F>(mut self, f: F) -> Self
    where
        F: Fn(PoolEvent) + Send + Sync + 'static,
    {
        self.on_event = Some(Arc::new(move |event, _| f(event)));
        self
    }

    /// Observe the start of a retry wait without sending input to the client.
    pub fn with_retry_wait_callback(mut self, f: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_retry_wait = Some(Box::new(f));
        self
    }

    /// Lets a session at its limit claim the free resets of its logins.
    pub fn with_claim_reset_callback<F>(mut self, f: F) -> Self
    where
        F: Fn(&AccountRecord) -> Option<ClaimResetResponse> + Send + Sync + 'static,
    {
        self.on_claim_reset = Some(Arc::new(f));
        self
    }

    /// Attaches the question which running session has a conversation open.
    pub fn with_open_conversations(
        mut self,
        f: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        self.open_in = Some(Box::new(f));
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
    /// in hand, which is the only time the caller should ask the daemon for one.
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
    pub fn with_active_spawn_callback<F>(self, f: F) -> Self
    where
        F: Fn(u32, &SessionId, &AccountId, ProviderKind, Option<&str>) + Send + Sync + 'static,
    {
        self.with_launch_callback(move |pid, session, account, provider, native, _| {
            f(pid, session, account, provider, native)
        })
    }

    /// Like [`Self::with_active_spawn_callback`], with what the client runs and what the person
    /// chose. It is called again whenever one of these changes.
    pub(crate) fn with_launch_callback<F>(mut self, f: F) -> Self
    where
        F: Fn(u32, &SessionId, &AccountId, ProviderKind, Option<&str>, Runs)
            + Send
            + Sync
            + 'static,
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

    fn session_oversight(&self, active: &LivePty) -> OversightLevel {
        model_oversight(active.launch.model.as_deref())
    }

    /// A new client is there. A verdict for the old PTY cannot answer a prompt in it.
    fn reviews(&self, active: &LivePty, approver: &mut ApproverAtExit) -> OversightLevel {
        if let Some(record) = approver.client_switched(now_secs()) {
            approver.emit(record);
        }
        let oversight = self.session_oversight(active);
        approver.set_oversight(oversight);
        let judges = self.config.approvals.judges.effective_for(oversight);
        approver.set_judge_deadline(judges.review_deadline());
        approver.set_review_route(active.review_route);
        oversight
    }

    fn guard_approver(&self, approver: Approver) -> ApproverAtExit {
        ApproverAtExit {
            approver,
            on_event: self.on_event.clone(),
            activation: JudgeActivation::default(),
            standby: vapor_providers::judge::JudgeStandby::default(),
        }
    }

    fn emit_event(&self, event: PoolEvent) {
        if let Some(cb) = &self.on_event {
            let facts = self.limit_progress(&event);
            cb(event, facts);
        }
    }

    /// Runs interactively attached to the current process's stdin and stdout.
    ///
    /// The host terminal is switched to raw mode for the lifetime of the session (and
    /// restored on return, panic, or a terminating signal) so keys and the terminal's replies
    /// to capability queries reach the child untouched, and the child PTY tracks the real
    /// terminal size.
    pub fn run_interactive(mut self) -> Result<SessionOutcome, String> {
        // The daemon tells a session's programs from the person's by what they run under.
        vapor_os::process::adopt_orphans();
        let mut host_out = host_tty::output()
            .map_err(|err| format!("could not prepare terminal output ({err})"))?;
        let raw_guard = match RawModeGuard::enter() {
            Ok(guard) => guard,
            Err(err) => {
                eprintln!("vapor: warning: could not switch the terminal to raw mode: {err}");
                None
            }
        };
        // The terminal is already raw and in the client's modes. Restore what the
        // earlier copy found when this session ends.
        if let Some(handover) = &self.handover {
            host_tty::adopt_host(&handover.host);
        }
        if self.size_source.is_none() {
            self.size_source = Some(Arc::new(host_tty::current_size));
        }

        let host_in = HostInputQueue::read_from(|pass_on| {
            let mut stdin = io::stdin();
            let mut buf = [0u8; 1024];
            while let Ok(n @ 1..) = stdin.read(&mut buf)
                && pass_on(&buf[..n])
            {}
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
            HostInputQueue::read_from(move |pass_on| {
                while let Ok(bytes) = rx.recv()
                    && pass_on(&bytes)
                {}
            })
        });
        self.run_with_input(host_out, host_in)
    }

    fn run_with_input<W: Write>(
        mut self,
        host_out: W,
        host_in: Option<HostInputQueue>,
    ) -> Result<SessionOutcome, String> {
        let handover = self.handover.take();
        let (initial_lease, active) = match &handover {
            Some(handed) => self.adopt_handed(handed)?,
            None => {
                let notice = self.name_what_continues()?;
                self.opens_it_alone()?;
                let (lease, mut active) = self.lease_and_spawn()?;
                active.launch_notice = active.launch_notice.or(notice);
                (lease, active)
            }
        };
        self.run_active(host_out, host_in, handover, initial_lease, active)
    }

    /// Takes over the client an earlier copy of Vapor in this process handed over.
    fn adopt_handed(
        &self,
        handed: &handover::Handover,
    ) -> Result<(vapor_proto::Lease, LivePty), String> {
        // The client runs whether or not Vapor can say which login it has.
        let account = self
            .find_account(&handed.account_id)
            .unwrap_or_else(|_| handed.login());
        // Only the deadlines come along, without the readings behind them, and 0.7.85 took the
        // end of one model's week for that of the login. The next reading of a login that is
        // still full says so within this time.
        let at = now_secs();
        let soon = at.saturating_add(self.config.pace.rewalk_unknown.as_secs());
        let refusal = |until: u64| availability::Refusal::after_upgrade(at, until.min(soon));
        let limited = handed.limited.iter();
        self.limited.replace(
            limited
                .map(|(id, &until)| (id.clone(), refusal(until)))
                .collect(),
        );
        self.kept.replace(handed.kept.clone());
        self.home.set(handed.home);
        self.chosen.replace(handed.chosen.clone());
        self.held.replace(handed.held.clone());
        self.declinable.set(handed.declinable);
        let (master, child) = vapor_os::pty_handover::adopt(handed.master_fd, handed.child_pid)
            .map_err(|e| format!("could not take over the session's terminal: {e}"))?;
        if let Some(size) = self.size_source.as_ref().and_then(|source| source()) {
            self.size.set(size);
        }
        let mut pty = LivePty::adopt(&handed.client, account, self.size.get(), master, child)?;
        pty.copier = AccountCopier::new(false, None, pty.started, self.config.pace);
        pty.settings = self
            .config
            .settings
            .as_ref()
            .map(|(reader, _)| reader.clone());
        pty.limit_background_grace = self.config.pace.limit_background_grace;
        if let (Some(ep), Some(key), Some(pid), Some(source)) = (
            &self.local_access,
            &handed.access_key,
            pty.child.process_id(),
            &self.session_token,
        ) {
            pty.session_access =
                crate::client::session_access::Prepared::resume(&self.config.session_id.0, ep, key)
                    .and_then(|prepared| prepared.serve(pid, Arc::clone(source)));
        }
        // The new screen model starts blank. A size change makes the client draw it all.
        pty.force_redraw(self.size.get());
        Ok((handed.lease.clone(), pty))
    }

    /// This program itself, once Vapor lists the login that it didn't know when it took the
    /// session over. As it takes the session over again, it finds the client's records.
    fn login_is_back(&self, login: &AccountRecord) -> Option<PathBuf> {
        if login.config_dir.as_deref() != Some(handover::UNKNOWN_FOLDER) {
            return None;
        }
        self.find_account(&login.id).ok()?;
        std::env::current_exe().ok()
    }

    fn lease_and_spawn(&self) -> Result<(vapor_proto::Lease, LivePty), String> {
        let initial_req = AcquireLeaseRequest {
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

        self.remember_what_it_resumes();
        let mut req = initial_req;
        let mut stays = None;
        loop {
            let Some(lease) = self.acquire(req.clone(), None)? else {
                return Err(stays.unwrap_or_else(|| self.no_login_to_start()));
            };
            let error = match self.spawn_for_lease(&lease, true) {
                Ok(pty) => return Ok((lease, pty)),
                Err(error) => error,
            };
            let _ = self.transport.release_lease(lease.token);
            // Not every conversation can go to another login. Such a one opens on its own,
            // even at its limit.
            let own = |from: ResumeConversation| from.account == lease.account_id;
            if self.starts_from().is_none_or(own)
                || req.exclude_accounts.contains(&lease.account_id)
            {
                return Err(error);
            }
            stays.get_or_insert(error);
            req.exclude_accounts.push(lease.account_id);
        }
    }

    /// The login on which this session starts. A conversation that opens again goes to its own
    /// login instead.
    fn first_login(&self) -> Option<AccountId> {
        let first = self.config.first_login.clone();
        first.filter(|_| self.opens().is_none())
    }

    /// The same, if the person chose it. Otherwise it stands in for the session's own client
    /// while that has no room, and any other login that has some does so too.
    fn only_login(&self) -> Option<AccountId> {
        let first = self.first_login();
        first.filter(|_| self.config.pin_initial_provider)
    }

    /// The login that this session starts from: the one that the person chose, or the one with
    /// the conversation that it opens or copies.
    fn comes_from(&self) -> Option<AccountId> {
        let copies = || {
            let (_, id) = claude::forked_conversation(&self.config.extra_args)?;
            self.holder_of(ProviderKind::Claude, &id)
        };
        self.only_login().or_else(|| {
            let from = self.starts_from().or_else(copies)?;
            Some(from.account)
        })
    }

    fn no_login_to_start(&self) -> String {
        let mut accounts = self.transport.list_accounts().unwrap_or_default();
        let signed_out = self.signed_out_claude.borrow();
        for account in &mut accounts {
            if signed_out.contains(&account.id)
                && !vapor_core::ranking::operator_hold(&account.readiness)
            {
                account.readiness = AccountReadiness::SignedOut;
            }
        }
        let now = now_secs();
        let offset = vapor_os::terminal::utc_offset(now).unwrap_or(0);
        let mut chosen = String::new();
        if let Some(only) = self.only_login() {
            accounts.retain(|login| login.id == only);
            let name = accounts
                .first()
                .map_or(&*only.0, |login| login.display_name());
            chosen = format!("You chose {name} for this session. ");
        }
        let from = self.comes_from();
        let from = accounts
            .iter()
            .find(|login| Some(&login.id) == from.as_ref());
        let apart: Vec<_> = availability::apart(&accounts, from, &self.config)
            .cloned()
            .collect();
        let why = no_eligible_harness_error(self.config.provider, &accounts, &apart, now, offset);
        let paid = accounts.iter().find(|login| {
            chosen.is_empty()
                && !apart.contains(&login.id)
                && ranking::per_token(login)
                && login.readiness == AccountReadiness::Ready
                && (login.provider == self.config.provider || !self.config.pin_initial_provider)
        });
        let paid = paid.map(|login| {
            let paid = availability::left_to_the_person(login);
            format!(" {paid} To use it, choose this login for a new session on the Vapor screen.")
        });
        chosen + &why + &paid.unwrap_or_default()
    }

    /// Reads up to `budget` new bytes of a conversation's record, and notes what it runs
    /// with for every later launch of its client.
    fn follow(&self, login: &AccountRecord, id: &str, budget: u64) {
        let Some(home) = vapor_os::paths::local_client_home() else {
            return;
        };
        let mut follower = self.follower.borrow_mut();
        let follower = match &mut *follower {
            Some(own) if own.follows(&login.id, id) => own,
            other => other.insert(running::Follower::new(&login.id, id)),
        };
        let mut read = || follower.read(login, &home, &self.folder.borrow(), budget);
        let settings = match login.provider {
            ProviderKind::Codex => vapor_providers::codex_running::with_thread(id, read),
            _ => read(),
        };
        if let Some((old, new)) = settings {
            self.heard(login, &old, &new);
        }
    }

    /// What the client of `provider` runs with, for a restore after Rex restarts.
    fn used(&self, provider: ProviderKind) -> running::Kept {
        let mut used = self.chosen.borrow().clone();
        if let Some(kept) = self.kept.borrow().get(&provider) {
            used.over(kept);
        }
        used
    }

    /// Before a move, takes what the client's screen says and its record may not.
    fn note_the_screen(&self, active: &LivePty) {
        let lines = active.screen.visible_lines();
        if let Some(mode) = mode::on_screen(active.provider, &lines) {
            self.held.borrow_mut().shown(mode);
        }
        if active.provider != ProviderKind::Claude {
            return;
        }
        self.fullscreen.set(Some(active.modes.alt_screen));
        if running::border_says_ultracode(&lines) {
            self.shows_ultracode(&active.account);
        }
    }

    /// Keeps up with the record of the running client, so that a move never waits for it.
    fn follow_running(&self, active: &LivePty, now: Instant) {
        let due = self.follower.borrow().as_ref().is_none_or(|f| f.due(now));
        if let Some(id) = active.native_id.as_deref()
            && due
        {
            self.follow(&active.account, id, running::STEP);
            if self.runs(&active.account) != *self.registered.borrow() {
                self.registers(&active.account, Some(id));
            }
        }
    }

    /// The conversation that this session's first client opens again, and the login that
    /// has it.
    fn opens(&self) -> Option<ResumeConversation> {
        match &self.restore {
            Some(item) => Some(ResumeConversation {
                id: item.conversation.clone(),
                account: item.account.clone(),
            }),
            None => self.config.resume.clone(),
        }
    }

    /// Two clients never write to one conversation. A copy that the person asks for with
    /// `--fork-session` has a file of its own, and a script means what it says.
    fn opens_it_alone(&self) -> Result<(), String> {
        let args = &self.config.extra_args;
        if self.config.provider == ProviderKind::Claude
            && self.opens().is_none()
            && !claude::prints(args)
            && let Some((_, id)) = claude::resumed_conversation(args)
            && let Some(title) = self.open_in.as_ref().and_then(|open_in| open_in(&id))
        {
            return Err(format!(
                "A running session has this conversation open: {title}. Go to it in Sessions on \
                 the Vapor screen, or close it first."
            ));
        }
        Ok(())
    }

    /// The conversation that this session starts from, also one that the person named.
    fn starts_from(&self) -> Option<ResumeConversation> {
        self.opens().or_else(|| self.named.borrow().clone())
    }

    /// Says at the start when the login has less than the person chose.
    fn report_first(&self, login: &AccountRecord, out: &mut impl Write) {
        let launch = self.runs(login).launch;
        if let Some(launch) = launch.filter(|launch| launch.changed) {
            let _ = write!(
                out,
                "{} on {}.\r\n",
                label(&launch.line()),
                label(&login.label)
            );
            let _ = out.flush();
        }
    }

    fn continued_on(&self, previous: ProviderKind, login: &AccountRecord) -> String {
        let mut banner = if previous == login.provider {
            login_banner("Continued on", login)
        } else {
            let client = crate::onboarding::logins::name(login.provider);
            login_banner(&format!("Continued in {client},"), login)
        };
        if let Some(less) = self
            .kept
            .borrow()
            .get(&login.provider)
            .and_then(running::Kept::fallback)
        {
            banner.push_str(&format!("Using {} on this login.\r\n", label(&less)));
        }
        banner
    }

    /// The home folder that holds what each login offers.
    fn lists_folder(&self) -> Option<PathBuf> {
        let own = self.config.started.as_ref().map(|(home, _)| home.clone());
        // Unit tests supply a folder when they need offers. Otherwise even an
        // unrelated login in the developer's cache changes the newest model.
        if cfg!(test) {
            return own;
        }
        own.or_else(vapor_os::paths::local_client_home)
    }

    /// What each login offers, as the daemon last heard it.
    fn lists(&self) -> model_cache::Lists {
        self.lists_folder()
            .map(|home| model_cache::Lists::read(&home))
            .unwrap_or_default()
    }

    fn run_active<W: Write>(
        self,
        mut host_out: W,
        host_in: Option<HostInputQueue>,
        handover: Option<handover::Handover>,
        initial_lease: vapor_proto::Lease,
        mut active: LivePty,
    ) -> Result<SessionOutcome, String> {
        self.keep_conversation_files();

        // [missions.recover] A replacement or a restored wrapper may already
        // have done work in this turn. Only watch the original client.
        if self.config.mission
            && handover.is_none()
            && self.restore.is_none()
            && active.provider == ProviderKind::Codex
        {
            active.codex_start = codex_start::Startup::watch();
        }
        active.show_launch_notice(&mut host_out);
        let mut recovery = self
            .rex_recovery
            .then(|| crate::rex::recovery::Recorder::start(&self.config, self.restore.as_deref()))
            .flatten();
        if let Some(recorder) = &mut recovery {
            recorder.follow(
                &self.config,
                &active.account,
                Some(&self.used(active.account.provider)),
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
                while let Some(read) = queue.next() {
                    input.forward_observed(read);
                }
            });
        }

        if handover.is_none() {
            self.report_first(&active.account, &mut host_out);
        }
        // Codex and Antigravity show later which conversation they opened. The daemon has to know
        // from the start which login goes on with it.
        let opened = self.opens().filter(|_| handover.is_none());
        let opened = opened.as_ref().map(|resume| resume.id.as_str());
        self.registers(&active.account, active.native_id.as_deref().or(opened));

        let started_instant = Instant::now();

        // A lease expires unless renewed; a session can outlive its first lease by days.
        let heartbeat = LeaseHeartbeat::start(
            Arc::clone(&self.transport),
            self.config.lease_ttl_secs,
            &initial_lease,
            &active.account,
            (
                active.trail_source.clone(),
                active.conversation_source.clone(),
            ),
            #[cfg(test)]
            self.heartbeat_ticks.take(),
        );

        let mut rotation = match &handover {
            // The prompts the session was opened with went to the first client.
            Some(handed) => InPlaceRotation::resumed(initial_lease, SwapEpoch(handed.swap_epoch)),
            None => InPlaceRotation::new(Some(initial_lease)),
        };
        if handover.is_none() {
            for prompt in &self.config.initial_queued_prompts {
                let _ = rotation.step(RotationInput::UserQueuedPrompt {
                    prompt: prompt.clone(),
                });
            }
        }
        // Turns before a handover belong to the copy that supervised them: its
        // continuations and follow-ups are not repeated here.
        let history_ms = if handover.is_some() {
            unix_ms(SystemTime::now())
        } else {
            unix_ms(active.started_at)
        };
        let adopted = handover.is_some();
        let messages = handover.map(|mut handed| handed.messages.take());

        active.heartbeat = Some(Arc::clone(&heartbeat.shared));
        let mut reserve_notice = renewal::ReserveNotice::default();
        let mut pending_pty: Option<LivePty> = None;
        let mut handoff_receipts: Vec<HandoffReceipt> = Vec::new();
        let mut last_osc_status = None;
        let mut suppressed_limit_epoch: Option<u64> = None;
        let mut parked_transcript_failure: Option<String> = None;
        // Whether this client runs a new conversation because the last one was refused.
        let mut began_anew = false;
        let mut consumed_transcript_failures: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut limit = LimitLatch::default();
        // When no harness could take over, how long the session waits at its limit.
        let mut park: Option<Park> = None;
        let mut attempts = own_login::Attempts::default();
        // Human input from the first display of a limit owns its menu until the limit ends.
        let mut limit_input: Option<LimitInput> = None;
        let mut limit_turns = LimitTurns::default();
        let mut warning_selection = None;
        let mut writer_recheck: Option<WriterRecheck> = None;
        let mut agy_limit = AntigravityLimit::default();
        let mut pending_handoff: Option<PendingHandoff> = None;
        let mut last_work_input = router.input_generation();
        let mut grace_reread_at: Option<(u64, u64)> = None;
        let mut seen_conversation_resets = router.conversation_resets(active.provider);
        let mut warned_reset = None;
        let mut seen_conversation_enters = router.enters();
        let mut look_at = active.started;
        // A client from Home has its prompt from the start, so nobody presses Enter there.
        let mut check_conversation_at = Some(active.started + Duration::from_secs(2));
        let mut check_conversation_retry_at = Some(active.started + Duration::from_secs(6));
        let mut reset_from_native_id: Option<String> = None;
        let mut pending_output = None;
        let mut last_resize_check = Instant::now();
        let mut orphans_cleared = Instant::now();

        // Supervision: answer the launch folder question, tell the daemon what the session
        // is doing, and continue a turn that failed transiently.
        let asks = self.config.auto_approve_folder && !adopted;
        if asks && self.config.approvals.mode == ApprovalMode::Auto {
            active.imports_lookup = self.imports_answer(&active);
        }
        let mut answerer = self.folder_answerer(asks, &active, active.started, false);
        let mut resumes = crate::autopilot::LaunchAnswerer::<vapor_vt::ResumeQuestion>::new(
            asks,
            Vec::new(),
            active.started,
            self.config.pace,
        );
        let mut imports = crate::autopilot::LaunchAnswerer::<vapor_vt::ImportsQuestion>::new(
            asks,
            Vec::new(),
            active.started,
            self.config.pace,
        );
        let mut recap_escapes = 0u8;
        let mut last_recap_escape: Option<Instant> = None;
        let mut recap_seen = false;
        let first_start = active.started;
        // Before the first request, a conversation from the client's own list can stand there
        // with less than it ran with.
        let mut listed = !adopted && self.config.picks_in_a_list();
        let mut less = false;
        // Codex draws an idle editor before it has configured the session.
        // Enter on that screen queues even a /btw command as a follow-up.
        // A prompt supplied at launch owns the first turn.
        let mut awaiting_codex_launch = !adopted
            && active.provider == ProviderKind::Codex
            && self
                .config
                .initial_prompt
                .as_deref()
                .is_some_and(|p| !p.trim().is_empty());
        let mut tracker = StatusTracker::new(
            self.config.session_id.clone(),
            Instant::now(),
            self.config.pace,
        );
        let mut continuation = Continuation::new(self.config.auto_continue, history_ms)
            .with_timing(self.config.continue_policy, self.config.pace);
        let allow_live_followup = self.followup_judge.is_some() || self.spawn_customizer.is_none();
        let mut settings_watch = settings::Watch::default();
        let mut turns = self.config.turns(
            self.config.settings.as_ref().map(|(_, initial)| initial),
            allow_live_followup,
        );
        let mut followup = AutoFollowup::new(true, turns.followups, history_ms, self.config.pace);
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
        let mut failures = FailureReader::new(&active, &active.cwd);
        let mut idle_transcript = TranscriptWatch::default();
        let inbox_link = self.inbox.as_ref();
        // Dropped when the session is over, however this function is left.
        let mut inbox = InboxAtExit {
            inbox: Inbox::new(self.config.pace),
            link: inbox_link,
        };
        if let Some(messages) = &messages {
            inbox.goes_on(messages.as_deref());
        }
        let mut view = ScreenView::default();
        let mut judged_progress = active.native_progress;
        let mut context = ConversationContext::new(&self.config);
        // Requests for permission: judged off this thread, answered here.
        let mut oversight = self.session_oversight(&active);
        let judge_deadline = self
            .config
            .approvals
            .judges
            .effective_for(oversight)
            .review_deadline();
        let mut last_policy = self.approval_control.current();
        let mut late_word: Option<SessionPolicy> = None;
        let may_prewarm = self.judge.is_none() && self.spawn_customizer.is_none();
        // Dropped when the session is over, however this function is left.
        let mut approver = self.guard_approver(
            Approver::new(
                self.config.approvals.mode,
                self.config.session_id.clone(),
                self.config.pace,
            )
            .with_judge_deadline(judge_deadline)
            .with_fast_allow(self.config.approvals.fast_allow && self.judge.is_none())
            .with_oversight(oversight)
            .with_answers(self.approval_control.answers.clone()),
        );
        approver.apply_session_policy(last_policy.setting(), false, now_secs());
        approver.set_review_route(active.review_route);
        let (judged_tx, judged_rx) = mpsc::channel::<(SessionPolicy, String, ReviewResult)>();

        // A session that changes to a new release rests, and its client starts nothing.
        if !adopted {
            emit_osc(
                &mut host_out,
                ProgramStatus::Working,
                &format!("Running on {}", active.account.label),
                &mut last_osc_status,
            )?;
        }

        // When an idle session next looks for a newer installed release.
        let handover_timing = handover::timing();
        let mut handover_at = Instant::now() + handover_timing.check_every;
        // Whether the client's output reached its end after the client exited.
        let mut output_ended = true;
        let exit_code = loop {
            self.observe_limit(&active, &mut failures, park.is_some());
            let mut client_reported = false;
            if active.regains(self.size.get()) {
                approver.withdraw_offer();
                view = ScreenView::read(&active);
            }
            active.end_answered_question(Instant::now());
            let draws_again = self.look_again(&mut active, &view, Some(&router), |client| {
                let parked = parked_transcript_failure.as_ref();
                (client.provider == ProviderKind::Claude && failures.child_pid.is_some())
                    .then(|| failures.read_fresh_usage_limit(client.last_change))
                    .flatten()
                    .filter(|limit| {
                        parked != Some(&limit.id)
                            && !consumed_transcript_failures.contains(&limit.id)
                    })
                    .map(|limit| limit.at_ms)
            });
            if draws_again {
                approver.withdraw_offer();
            }
            self.stop_paid_turn(&mut active, &view, &router, &mut failures);
            if last_resize_check.elapsed() >= RESIZE_POLL_INTERVAL {
                last_resize_check = Instant::now();
                if let Some(size) = self.size_source.as_ref().and_then(|source| source())
                    && size != self.size.get()
                {
                    self.size.set(size);
                    // The host's own resize makes the client redraw; no nudge is owed.
                    active.redraw_restore = None;
                    approver.withdraw_offer();
                    active.look_ends(last_resize_check);
                    active.resize(size);
                    if let Some(rep) = pending_pty.as_mut() {
                        rep.resize(size);
                    }
                    // A new size invalidates even an identical-looking menu.
                    view = ScreenView::read(&active);
                }
            }
            if orphans_cleared.elapsed() >= ORPHANS_EVERY {
                orphans_cleared = Instant::now();
                let clients = std::iter::once(&active).chain(&pending_pty);
                let clients: Vec<_> = clients.filter_map(|pty| pty.child.process_id()).collect();
                vapor_os::process::clear_orphans(&clients);
            }

            // Half a frame doesn't tell whether the question is gone.
            if active.screen.frame_complete() && active.screen.drawn_since_resize() {
                router.asks.store(view.asks(), Ordering::Relaxed);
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
            // A look at the pane matters only to a menu. In this order a key between the
            // two reads can't pass for one from before the menu.
            let before_typing = router.typing();
            let before_selection = router.selection();
            match output {
                Ok(PtyEvent::Output(chunk)) => {
                    if limit_turns.observe_screen(
                        before_typing,
                        &view,
                        &active,
                        approver.written_answer().is_some(),
                    ) {
                        // A fresh request can be refused without a working
                        // frame. Release ownership of the dismissed menu.
                        limit_input = None;
                        warning_selection = None;
                    }
                    active
                        .show(&mut host_out, &chunk)
                        .map_err(|e| format!("failed to write host output: {e}"))?;
                    client_reported = limit_turns.absorb_output(
                        &mut active,
                        &chunk,
                        self.config.answer_status_query,
                        &mut approver,
                    );
                    context.titles.feed(&chunk);
                    // The person has asked for something, so a refusal counts from here on.
                    active
                        .opening_history
                        .take_if(|(enters, _)| *enters != router.enters());

                    view = ScreenView::read(&active);
                    grace_reread_at = None;
                    let cls = view.classification;
                    view.track_menu_input(&mut approver, before_selection.generation);
                    if active.native_progress != judged_progress
                        && active.screen.frame_complete()
                        && active.screen.drawn_since_resize()
                    {
                        judged_progress = active.native_progress;
                        // Background work reports on after a refusal, and that ends no wait.
                        if is_limit_state(cls).is_none() && !active.refused.get() {
                            self.own_wait.take();
                            writer_recheck = None;
                            park = None;
                            parked_transcript_failure = None;
                            limit = LimitLatch::default();
                            if matches!(
                                tracker.hold_kind(),
                                Some(AttentionKind::Limit | AttentionKind::Auth)
                            ) {
                                tracker.set_hold(None);
                            }
                        }
                    }
                    if at_work(cls)
                        && active.screen.frame_complete()
                        && active.screen.drawn_since_resize()
                    {
                        active.skip_handoff = false;
                        active.opening_history = None;
                        last_work_input = before_typing.generation;
                        if let Some(pending) = &mut pending_handoff {
                            pending.submission = Submission::Submitted;
                        }
                        limit_input = None;
                        self.own_wait.take();
                        park = None;
                        parked_transcript_failure = None;
                        // A working editor accepts the person's next draft.
                        // Redraws can split both its echo and a reset command.
                        // Retire a menu shortcut only after a confirmed reread.
                    }
                    let limit_reason = is_limit_state(cls);
                    if limit_reason.is_some() {
                        // The first part of a split menu may already accept input before
                        // it is recognized. Fence from the last complete working frame.
                        limit_input.get_or_insert(LimitInput {
                            keys: last_work_input,
                            selection: limit_turns
                                .first(before_typing, approver.menu_input_start()),
                            drafted: router.has_draft(),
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
                            if matches!(
                                tracker.hold_kind(),
                                Some(AttentionKind::Limit | AttentionKind::Auth)
                            ) {
                                tracker.set_hold(None);
                            }
                        }
                        LimitHold::Keep(reason) => {
                            if tracker.hold_kind().is_none()
                                && let Some(park) = &park
                            {
                                tracker.set_hold(Some(self.hold(reason, &active, &park.waits)));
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
                            let _ = active.show(&mut host_out, &chunk);
                            active.absorb(&chunk, false);
                            context.titles.feed(&chunk);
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
                    // When a limit dialog or notice first arrived alongside background
                    // work, `ScreenView::read` noted it and returned
                    // `Unknown`. Re-read once per `(screen_epoch, report_epoch)` after
                    // the grace period elapses so quiet clients still rotate without
                    // spinning on non-grace blocks.
                    let epochs = (active.screen.screen_epoch(), active.report_epoch);
                    if is_limit_state(view.classification).is_none()
                        && (active.limit_grace_elapsed() || active.paid.waits())
                        && grace_reread_at != Some(epochs)
                    {
                        grace_reread_at = Some(epochs);
                        view = ScreenView::read(&active);
                        let cls = view.classification;
                        let limit_reason = is_limit_state(cls);
                        if limit_reason.is_some() {
                            limit_input.get_or_insert(LimitInput {
                                keys: last_work_input,
                                selection: limit_turns
                                    .first(before_typing, approver.menu_input_start()),
                                drafted: router.has_draft(),
                            });
                            if active.screen.frame_complete()
                                && active.screen.drawn_since_resize()
                                && let Some(record) = approver.displaced(now_secs())
                            {
                                approver.emit(record);
                            }
                            router.set_at_limit(true);
                            match limit.read(cls, router.enters() + active.enters_written.get()) {
                                LimitHold::Release => {
                                    park = None;
                                    parked_transcript_failure = None;
                                    suppressed_limit_epoch = None;
                                    if matches!(
                                        tracker.hold_kind(),
                                        Some(AttentionKind::Limit | AttentionKind::Auth)
                                    ) {
                                        tracker.set_hold(None);
                                    }
                                }
                                LimitHold::Keep(reason) => {
                                    if tracker.hold_kind().is_none()
                                        && let Some(park) = &park
                                    {
                                        let hold = self.hold(reason, &active, &park.waits);
                                        tracker.set_hold(Some(hold));
                                    }
                                }
                                LimitHold::Leave => {}
                            }
                        }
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

            // A request that the pane has no room for is read on a larger screen.
            let at = Instant::now();
            let occasion = look::Occasion {
                at,
                size: self.size.get(),
                answering: approver.answering(at),
                keys: router.input_generation(),
                input: router.selection().generation,
                typing: router
                    .typing()
                    .since_last()
                    .is_some_and(|ago| ago < look::APART),
                pointing: router
                    .selection()
                    .since_last()
                    .is_some_and(|ago| ago < look::APART),
                person: &router.input,
            };
            if active
                .look(&mut host_out, &view, occasion)
                .map_err(|e| format!("failed to write host output: {e}"))?
            {
                view = ScreenView::read(&active);
            }

            let latest = active
                .settings
                .as_ref()
                .and_then(|reader| settings_watch.poll(reader, Instant::now()));
            if let Some(latest) = &latest
                && turns.update(
                    self.config.turns(Some(latest), allow_live_followup),
                    &mut continuation,
                    &mut followup,
                    unix_ms(SystemTime::now()),
                )
            {
                followup_cancel.cancel();
                if let Some(pending) = &mut pending_handoff {
                    pending.completed = None;
                }
            }
            self.goes_on.set(turns.handoff);

            if park.is_some() && !turns.handoff {
                active.skip_handoff = true;
            }

            let input = router.typing();
            match attempts.observe(&active, &view, input, &mut failures, &mut tracker) {
                own_login::Response::Worked => {
                    if active
                        .keeper
                        .as_ref()
                        .is_some_and(|k| k.kind == keeper::Kind::Own)
                        && let Some(done) = active.keeper.take()
                    {
                        done.advance(&mut active, Instant::now());
                    }
                    limit = LimitLatch::default();
                    suppressed_limit_epoch = Some(active.screen.screen_epoch());
                }
                own_login::Response::Refused => {
                    if active
                        .keeper
                        .as_ref()
                        .is_some_and(|k| k.kind == keeper::Kind::Own && k.rest.is_empty())
                    {
                        active.keeper = None;
                    }
                    limit = LimitLatch::default();
                    suppressed_limit_epoch = None;
                }
                own_login::Response::Waiting => {}
            }

            // A single Enter can retry a parked refusal. All other input
            // leaves the original client in charge until the person has left.
            if let Some(waiting) = &mut park
                && input.current()
            {
                let now = Instant::now();
                if let Some(settings) = &latest {
                    waiting.watch.switching(settings.switch_logins, now);
                }
                let reserve = waiting.reserve_enter(&view, &active, input);
                let changed = waiting.watch.changed(now, &self, &active.account);
                if !reserve && waiting.generation != input.generation {
                    limit.walked = false;
                    attempts = Default::default();
                    park = None;
                } else if !reserve && self.own_ready(now) {
                    // The menu handler below can still move to the free wait choice.
                    let (turn, since, claimed) = {
                        let mut wait = self.own_wait.borrow_mut();
                        let wait = wait.as_mut().unwrap();
                        let since = *wait.ready_since.get_or_insert(now);
                        (wait.turn, since, wait.claimed())
                    };
                    // A client can draw its refusal again when its login comes back.
                    let settled = now.duration_since(active.last_change.max(since))
                        >= self.config.pace.output_quiet;
                    // Without a turn to go on with, the session just stops waiting.
                    if !turn
                        || settled && (active.can_continue(&view) || active.codex_model_offer())
                    {
                        if claimed {
                            let banner = login_banner("Free reset claimed on", &active.account);
                            host_out
                                .write_all(banner.as_bytes())
                                .and_then(|()| host_out.flush())
                                .map_err(|e| format!("failed to write a banner: {e}"))?;
                        }
                        let sent =
                            turn && active.continue_the_turn(&mut host_out, input, &self.config)?;
                        view = ScreenView::read(&active);
                        self.own_wait.take();
                        park = None;
                        if let Some(id) = parked_transcript_failure.take() {
                            consumed_transcript_failures.insert(id);
                        }
                        limit = LimitLatch::default();
                        limit.set_redeemed(router.enters() + active.enters_written.get());
                        suppressed_limit_epoch = Some(active.screen.screen_epoch());
                        if sent || !turn {
                            self.limited.borrow_mut().remove(&active.account.id);
                            router.set_at_limit(false);
                        }
                        if sent {
                            attempts.submitted(&active, input.generation);
                        } else if let Some(blocked) = &active.blocked_handoff {
                            tracker.set_hold(None);
                            emit_osc_force(
                                &mut host_out,
                                ProgramStatus::Blocked,
                                &blocked.message,
                                &mut last_osc_status,
                            )?;
                        } else {
                            tracker.set_hold(None);
                            if !turn {
                                // Nothing has run in this client since its refusal.
                                tracker.set_base(Status::idle());
                            }
                        }
                    } else if now.duration_since(since) >= keeper::DEADLINE {
                        own_login::report(&mut tracker, own_login::UNSENT);
                    }
                } else if reserve
                    || ((now >= waiting.rewalk_at || changed)
                        && (is_limit_state(view.classification).is_some()
                            || parked_transcript_failure.is_some()))
                {
                    if reserve {
                        limit.reserve_at = Some((input.generation, view.classification));
                        limit::set_aside_keys(
                            input.generation,
                            active.provider,
                            &mut limit_input,
                            &mut limit,
                            &mut agy_limit,
                        );
                    }
                    park = None;
                    limit.walked = false;
                    suppressed_limit_epoch = None;
                    parked_transcript_failure = None;
                }
            }
            // Walks the pool when the screen shows a limit, or when the client's own
            // structured rollout/transcript recorded an unresolved usage limit after settling
            // on a screen layout the VT classifier did not recognize.
            let selection = router.typing();
            let input_at_detection = selection.generation;
            if active.provider == ProviderKind::Antigravity
                && agy_limit.observe(
                    &active.screen,
                    view.classification,
                    before_typing.generation,
                )
            {
                limit = LimitLatch::default();
                failures.agy_pending_full.take();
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
                    generation: before_typing.generation,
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
                ProviderKind::Antigravity => agy_limit.generation,
            };
            let untouched = router.can_leave_limit(active.provider)
                && !active.draft_aside
                && first_choice.is_none_or(|first| {
                    first == selection.generation && selection.current() && !router.has_draft()
                });
            // If newer work invalidated a refusal, a fresh structured
            // failure can still confirm another limit on the same screen.
            let screen_limit = is_limit_state(view.classification).filter(|_| {
                !view.person_question()
                    && !(codex_limit
                        && suppressed_limit_epoch == Some(active.screen.screen_epoch()))
                    // Another conversation came on the screen. Its refusal can be an old one.
                    && !(active.provider == ProviderKind::Claude
                        && active.native_id.is_some()
                        && failures.claude_session().is_some_and(|session| {
                            active.native_id.as_ref() != Some(&session.id)
                        }))
            });
            let now_for_limit = Instant::now();
            // The suggestion appears after completed turns too. Wait for the
            // whole picker to settle and yield if the person took it over.
            writer_recheck = writer_recheck.filter(|retry| {
                retry.applies(now_for_limit, selection.generation, view.classification)
            });
            if pending_handoff
                .as_ref()
                .is_some_and(|p| p.generation != selection.generation)
            {
                pending_handoff = None;
            }
            failures.watch_first_writer(
                pending_handoff
                    .as_ref()
                    .is_some_and(|p| p.submission == Submission::Submitted)
                    || followup.submitted(),
                active.last_change,
                now_for_limit,
            );
            // Track input from the first partial menu through clears, not
            // just from the frame that finally shows all choices.
            let first = limit_turns.first(before_typing, approver.menu_input_start());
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
                || (view.at_empty_prompt && failures.child_pid.is_some());
            let transcript_failure = if can_confirm_log
                && untouched
                && screen_limit.is_none()
                && active.turn_over()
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
                    .read_fresh_failure(active.last_change)
                    .filter(|failure| {
                        active.transcript_limit_current(failure.at_ms)
                            && !consumed_transcript_failures.contains(&failure.id)
                            && parked_transcript_failure.as_deref() != Some(failure.id.as_str())
                    })
            } else {
                None
            };
            // Codex reads its limits again after a refusal, which can take 15 seconds. Then it
            // sends the person's next message. Until then only the client has that one, and it
            // would be gone with the client.
            let holds = transcript_failure.is_some()
                && active.provider == ProviderKind::Codex
                && vapor_vt::codex_holds_messages(&active.screen.visible_lines());
            if holds
                && now_for_limit.duration_since(active.last_change) >= self.config.pace.person_left
            {
                let why = Status::needs_you(AttentionKind::Error, HOLDS_A_MESSAGE);
                tracker.set_hold(Some(why));
            }
            let transcript_failure = transcript_failure.filter(|_| !holds);
            let refused = |f: &TurnFailure| f.kind == FailureKind::ConversationRefused;
            let anew = transcript_failure.as_ref().is_some_and(refused) && !began_anew;
            let (transcript_limit, transcript_error) =
                split_failure(transcript_failure.map(|mut failure| {
                    // The new conversation is refused too. One more wouldn't help.
                    if refused(&failure) && began_anew {
                        failure.kind = FailureKind::Unrecognized;
                    }
                    failure
                }));
            let login_blocked = transcript_limit
                .as_ref()
                .is_some_and(|failure| failure.kind.login_blocked());
            let detected_limit: Option<(String, Option<String>)> = match screen_limit {
                Some(reason)
                    if suppressed_limit_epoch != Some(active.screen.screen_epoch())
                        && untouched
                        && (active.provider != ProviderKind::Antigravity
                            || agy_limit.generation.is_some())
                        && warning_settled
                        && writer_recheck.is_none_or(|retry| now_for_limit >= retry.next)
                        && !limit.walked =>
                {
                    Some((reason.to_string(), None))
                }
                None => transcript_limit.map(|failure| (failure.summary, Some(failure.id))),
                Some(_) => None,
            };
            // Vapor leaves a limit to the person who types at it. When they have left and the
            // editor is empty, the session goes on by itself again.
            if let Some(quiet) = router.since_last_typed()
                && !warning
                && park.is_none()
                && rotation.phase() == RotationPhase::Running
                && (!untouched
                    || parked_transcript_failure.is_some()
                    || active.paid.waits() && router.has_draft())
                && active.screen.frame_complete()
                && active.screen.drawn_since_resize()
                && active.output_current()
            {
                let free = limit::nothing_typed(&active, &view, &router, limit_input);
                if free && quiet >= self.config.pace.person_left {
                    limit::set_aside_keys(
                        input_at_detection,
                        active.provider,
                        &mut limit_input,
                        &mut limit,
                        &mut agy_limit,
                    );
                    router.forget_draft_at(input_at_detection);
                    parked_transcript_failure = None;
                    suppressed_limit_epoch = None;
                } else if (screen_limit.is_some()
                    || !free && (limit.reported || active.paid.waits()))
                    && quiet >= self.config.pace.idle_settle
                    && !limit.walked
                    && !limit.redeemed
                    && tracker
                        .hold_kind()
                        .is_none_or(|kind| kind == AttentionKind::Limit)
                {
                    // Text in the editor hides the limit from the reading of the screen.
                    let reason = screen_limit.unwrap_or("Usage limit reached");
                    let next = if free {
                        "Vapor goes on by itself a minute after your last key."
                    } else {
                        self.switch_missed(&active, &mut limit, SwitchMissedWhy::Person);
                        vapor_proto::KEPT_BY_TEXT
                    };
                    tracker.set_hold(Some(Status::needs_you(
                        AttentionKind::Limit,
                        format!("{reason}. {next}"),
                    )));
                }
            }
            if rotation.phase() == RotationPhase::Running
                && !limit.redeemed
                && let Some((reason_owned, transcript_failure_id)) = detected_limit
            {
                active.skip_handoff |= !turns.handoff;
                let reason = reason_owned.as_str();
                let screen_epoch = active.screen.screen_epoch();
                if transcript_failure_id.is_none() && active.provider == ProviderKind::Codex {
                    failures.refresh_for_screen(active.last_change);
                }
                let misses = writer_recheck.take().map_or(0, |retry| retry.misses);
                let look_again = || {
                    let quiet = self.config.pace.output_quiet;
                    let (typed, screen) = (selection.generation, view.classification);
                    Some(WriterRecheck::incomplete(misses, quiet, typed, screen))
                };
                // Says why a limit of Antigravity waits, once the quick looks are over.
                let mut waits_for = |what: &str, tracker: &mut StatusTracker| {
                    if misses == 3 {
                        let what = format!("Waiting for the Antigravity {what} before switching");
                        let blocked = ProgramStatus::Blocked;
                        emit_osc_force(&mut host_out, blocked, &what, &mut last_osc_status)?;
                    }
                    if misses >= 6 && tracker.hold_kind().is_none() {
                        let what = format!(
                            "Vapor can’t switch without the Antigravity {what}. It tries again every 30 seconds."
                        );
                        tracker.set_hold(Some(Status::needs_you(AttentionKind::Limit, what)));
                    }
                    Ok::<_, String>(())
                };
                let active_conversation = match active.provider {
                    ProviderKind::Claude => failures.resolve_path(active.last_change),
                    ProviderKind::Codex => failures.active_path(),
                    ProviderKind::Antigravity => match failures.antigravity_conversation() {
                        Ok(path) if path.is_some() || !agy_limit.writer_seen => path,
                        Err(AntigravityWriterError::WaitingForPreview) => {
                            agy_limit.writer_seen = true;
                            waits_for("preview", &mut tracker)?;
                            writer_recheck = look_again();
                            continue;
                        }
                        // A busy computer can take too long to name the files, and a file can
                        // be out of reach for a moment. The client draws nothing for that.
                        _ => {
                            waits_for("conversation file", &mut tracker)?;
                            writer_recheck = look_again();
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
                let source_revision = active_conversation
                    .as_deref()
                    .and_then(|path| stage::TranscriptRevision::read(path).ok());
                let source_watermark = source_revision.as_ref().map(|r| r.watermark.clone());
                if active.provider == ProviderKind::Antigravity
                    && active_conversation.is_some()
                    && source_watermark.is_none()
                {
                    // A session with no log can switch from the screen. Once
                    // a log is known, losing its snapshot cannot prove idle.
                    waits_for("conversation file", &mut tracker)?;
                    writer_recheck = look_again();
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
                // answer from one snapshot. An end without its start confirms
                // a limit too. The handoff finds the start in the whole file.
                let window = active_conversation
                    .as_deref()
                    .filter(|_| {
                        active.provider != ProviderKind::Antigravity || pending_handoff.is_some()
                    })
                    .map(|path| read_limit_tail(active.provider, path));
                // The client is writing, a long file is read for the first time, or the Mac had
                // no file handle left for a moment. A client that ended in the middle of a row
                // never finishes it, so this has an end, and a file that nobody can open has an
                // early one. A limit found in the file itself has none: finding it again needs
                // a whole file.
                let looks = match &window {
                    Some(Err(error)) if error.kind() == io::ErrorKind::UnexpectedEof => 7,
                    Some(Err(error)) if needs_another_look(error) => 7,
                    Some(Err(_)) => 4,
                    _ => 0,
                };
                if active.provider != ProviderKind::Codex
                    && looks > 0
                    && (misses < looks || transcript_failure_id.is_some())
                {
                    writer_recheck = look_again();
                    continue;
                }
                let window = window.and_then(Result::ok);
                if window.as_ref().is_some_and(|w| w.rejects_refusal()) {
                    suppressed_limit_epoch = Some(screen_epoch);
                    continue;
                }
                // The seal belongs to what the window has read. From an earlier look, a message
                // that came between the two would wait twice.
                let source_revision = (window.as_ref())
                    .map(|w| w.revision().clone())
                    .or(source_revision);
                let source_watermark = source_revision.as_ref().map(|r| r.watermark.clone());
                let turn = window.as_ref().and_then(|w| w.for_automation());
                let unknown_start = active.provider != ProviderKind::Antigravity
                    && active_conversation.is_some()
                    && turn.is_none();
                let codex_tail = window
                    .as_ref()
                    .filter(|_| active.provider == ProviderKind::Codex)
                    .map(|w| turn.unwrap_or_else(|| w.records()));
                // Either Antigravity file may flush first. If a newer
                // request is visible only in the private file, wait for
                // the preview. A silent append needs no terminal redraw.
                let agy_snapshot = match (active.provider, &source_revision) {
                    (ProviderKind::Antigravity, Some(revision)) => {
                        let Some(snapshot) = AntigravityLimitSnapshot::read(revision)
                            .filter(|_| !agy_limit.writer_seen || revision.watermark.byte_len > 0)
                        else {
                            // When a partial preview catches up, agreement on a
                            // newer edit is evidence the original resumed work.
                            agy_limit.writer_seen = true;
                            waits_for("logs", &mut tracker)?;
                            writer_recheck = look_again();
                            continue;
                        };
                        Some(snapshot)
                    }
                    _ => None,
                };
                if active.provider == ProviderKind::Antigravity
                    && !login_blocked
                    && agy_limit.writer_seen
                {
                    let tail = (active_conversation.as_deref())
                        .map(|path| read_tail(path, DEFAULT_TAIL_BYTES));
                    if matches!(tail, Some(Err(_))) {
                        waits_for("conversation file", &mut tracker)?;
                        writer_recheck = look_again();
                        continue;
                    }
                    let tail = tail.and_then(Result::ok);
                    let current = tail.is_some_and(|tail| {
                        antigravity_limit_still_current(&tail, agy_limit.seen_ms)
                    });
                    if !current {
                        // After a late writer or a missing preview, a step that is newer
                        // than the refusal shows that the original went on by itself.
                        agy_limit.generation = None;
                        continue;
                    }
                }
                let agy_answer = agy_snapshot
                    .as_ref()
                    .and_then(|s| s.answer_ms)
                    .is_some_and(|at| at >= unix_ms(active.started_at));
                let answered = match active.provider {
                    ProviderKind::Codex => codex_tail.and_then(codex_completed_turn),
                    ProviderKind::Claude => {
                        turn.and_then(vapor_providers::completed_turn::claude_completed_turn)
                    }
                    ProviderKind::Antigravity => None,
                };
                let was_answered = answered.is_some();
                let mut completed =
                    answered.filter(|turn| turn.at_ms >= unix_ms(active.started_at));
                // Only the first client received the launch arguments. A later
                // submission or a completed answer ends that request.
                let launch_request = context.initial_goal.filter(|_| {
                    !adopted
                        && self.restore.is_none()
                        && rotation.swap_epoch() == SwapEpoch(0)
                        && router.enters() + active.enters_written.get() == 0
                        && !warning
                        && completed.is_none()
                        && !agy_answer
                });
                // Nothing was cut off after an answer, even one from before this client. Only
                // the request that this client was started with can still be missing in its file,
                // and the agents that the answer waits for end with their client.
                let finished = (completed.is_some() || (was_answered && launch_request.is_none()))
                    && !window.as_ref().is_some_and(|w| w.waits_for_agents());
                if finished && active.paid.waits() {
                    active.paid.forget_stop();
                    view = ScreenView::read(&active);
                    continue;
                }
                // Claude Code can draw a refusal before it saves the request. The file ends with an
                // older answer then, and a move from there would have to start again.
                if active.provider == ProviderKind::Claude
                    && transcript_failure_id.is_none()
                    && was_answered
                    && misses < 4
                {
                    writer_recheck = look_again();
                    continue;
                }
                if codex_limit
                    && transcript_failure_id.is_none()
                    && let Some(observed) = &mut limit.codex_limit
                {
                    observed.writer_seen |= active_conversation.is_some();
                    if observed.writer_seen
                        && (source_watermark.is_none()
                            || codex_tail.is_none_or(|s| !s.is_empty() && !s.ends_with('\n')))
                    {
                        writer_recheck = look_again();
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
                // Each walk decides on the conversation as it is now.
                let checkpoint = source_revision
                    .as_ref()
                    .map(stage::TranscriptRevision::for_switch);
                if unknown_start {
                    completed = None;
                }
                // A fresh Codex completion comes from a bounded tail. Check it
                // against the full conversation staged below. A decision carried
                // through a second limit has its own, previously checked source.
                let fresh_codex = active.provider == ProviderKind::Codex && completed.is_some();
                let pending = pending_handoff
                    .as_ref()
                    .filter(|_| selection.current() && !agy_answer && completed.is_none());
                // Going on is the rule. A recap is right only for an answer that is complete,
                // a question to the person, and a recap that was itself cut off.
                let asks_person = window.as_ref().is_some_and(|w| w.asks_person());
                let mut prior = None;
                let action = if asks_person {
                    stage::HandoffAction::Recap
                } else if let Some(pending) = pending
                    && let Some((action, source)) = pending.carry(
                        &failures,
                        active_conversation.is_some(),
                        codex_tail.or(turn),
                    )
                {
                    prior = Some(pending.bundle.as_ref());
                    completed = source;
                    action
                } else if active.provider == ProviderKind::Codex
                    && pending.is_some_and(|p| p.action == stage::HandoffAction::Recap)
                    && self.approval_control.current() == last_policy
                    && let Some(source) = turn.and_then(|tail| followup.interrupted_recap(tail))
                {
                    // Stage this writer's progress as well as the previous answer.
                    // Only the original, still pending decision goes to the reviewer.
                    completed = Some(source);
                    stage::HandoffAction::Recap
                } else if advisory_only || agy_answer || finished || !self.config.auto_continue {
                    stage::HandoffAction::Recap
                } else {
                    stage::HandoffAction::Resume
                };

                if active.provider == ProviderKind::Antigravity
                    && !login_blocked
                    && action == stage::HandoffAction::Resume
                    && turns.retry
                    && !active.skip_handoff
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
                            snapshot: agy_snapshot.as_ref(),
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

                // The login has room. Only this conversation is of no use there.
                let no_limit = advisory_only || anew;
                if !no_limit && !limit.reported && !login_blocked {
                    self.start_limit(&active, selection);
                }
                if !no_limit && !limit.reported {
                    let refused_at = match active.provider {
                        ProviderKind::Codex => limit
                            .codex_limit
                            .map(|c| c.seen_ms / 1000)
                            .unwrap_or_else(now_secs),
                        ProviderKind::Antigravity if !login_blocked && agy_limit.seen_ms > 0 => {
                            agy_limit.seen_ms / 1000
                        }
                        _ => now_secs(),
                    };
                    // Credits hide the refusal, and an older one can stand there.
                    let shown = screen_limit.filter(|_| !active.paid.waits());
                    let mut wait = own_login::OwnWait::new(
                        &active.account,
                        refused_at,
                        shown.and_then(|_| own_login::reset_time(&active.screen, refused_at)),
                        attempts.refusals.max(active.paid.again()),
                    );
                    if login_blocked {
                        wait.require_recovery();
                    }
                    wait.turn = self.config.auto_continue && action == stage::HandoffAction::Resume;
                    wait.limit = shown.and_then(|_| own_login::named_limit(&active));
                    self.own_wait.replace(Some(wait));
                    limit.reported = true;
                    limit.enters_at = router.enters() + active.enters_written.get();
                    self.emit_event(PoolEvent::LimitHit {
                        session_id: self.config.session_id.clone(),
                        account_id: active.account.id.clone(),
                        provider: active.provider,
                        reason: if active.provider == ProviderKind::Claude
                            && !login_blocked
                            && let Some(LimitedModel::Named(name)) =
                                claude_limited_model(&active.screen)
                            && let Some(named) =
                                vapor_providers::claude_usage::model_limit_reason(&name)
                        {
                            named.to_owned()
                        } else if active.provider == ProviderKind::Antigravity
                            && !login_blocked
                            && active
                                .screen
                                .antigravity_limit()
                                .is_some_and(|limit| limit.third_party_only())
                        {
                            "Antigravity third-party usage limit reached".into()
                        } else {
                            reason.to_owned()
                        },
                        resolved_by_reset: false,
                    });
                    let pool = Arc::clone(&self.transport);
                    let accounts = active.ask_at_limit(
                        &mut host_out,
                        self.config.answer_status_query,
                        &router,
                        input_at_detection,
                        move |reply| reply.send(pool.list_accounts()),
                    )?;
                    view = ScreenView::read(&active);
                    let answered = accounts.is_some();
                    if let Some(Ok(rows)) = accounts {
                        self.own_login_returned(&rows, now_secs());
                        if let Some(fresh) = rows.into_iter().find(|a| a.id == active.account.id) {
                            active.account.usage = fresh.usage;
                        }
                    }
                    // The login refused the turn, whatever ended the question about the others.
                    self.note_refusal(&active, refused_at);
                    if !answered {
                        let why = if !selection.current() {
                            SwitchMissedWhy::Person
                        } else if is_limit_state(view.classification).is_some() {
                            SwitchMissedWhy::NoAnswer
                        } else {
                            SwitchMissedWhy::Client
                        };
                        self.switch_missed(&active, &mut limit, why);
                        limit.read(
                            view.classification,
                            router.enters() + active.enters_written.get(),
                        );
                        router.set_at_limit(is_limit_state(view.classification).is_some());
                        continue;
                    }
                }

                // A limit callback can itself give the person time to respond.
                if !selection.current() {
                    self.switch_missed(&active, &mut limit, SwitchMissedWhy::Person);
                    continue;
                }

                // Ensure OSC 7501 blocked is emitted before transitioning to rotation.
                emit_osc_force(
                    &mut host_out,
                    ProgramStatus::Blocked,
                    reason,
                    &mut last_osc_status,
                )?;

                let enters_before = router.enters() + active.enters_written.get();
                let input_before_walk = selection.generation;
                let evidence = WalkEvidence {
                    launch_request,
                    waiting: &window.as_ref().map(|w| w.waiting()).unwrap_or_default(),
                    agy_snapshot: agy_snapshot.as_ref(),
                    forward: prior,
                    checkpoint: checkpoint.as_ref(),
                    source: stage::HandoffSource {
                        path: active_conversation.as_deref(),
                        action,
                        previous: pending.map(|p| p.bundle.as_ref()),
                    },
                    warning,
                    anew,
                    failure_id: transcript_failure_id.as_deref(),
                    reader: &failures,
                    use_reserve: limit.reserve_at.take()
                        == Some((selection.generation, view.classification)),
                    input_at_detection,
                };
                self.switch_misses.borrow_mut().clear();
                self.tried.take();
                let (outcome, delivery, before_lease) = if self.own_ready(Instant::now()) {
                    (
                        WalkOutcome::Exhausted,
                        SwitchDelivery::Other,
                        availability::Snapshot::default(),
                    )
                } else {
                    let (effects, _trace) = rotation.step(RotationInput::LimitDetected {
                        now_secs: now_secs(),
                        watermark: source_watermark,
                        reason: reason.to_string(),
                    });

                    self.switch_reason.replace(Some(reason.to_string()));
                    // An Enter sent while the walk ran begins a new turn.
                    if transcript_failure_id.is_none()
                        && active.provider != ProviderKind::Antigravity
                    {
                        router.forget_draft_at(input_at_detection);
                    }
                    self.drive_rotation_effects(
                        effects,
                        &heartbeat,
                        &mut rotation,
                        &mut active,
                        &mut pending_pty,
                        &mut host_out,
                        &mut last_osc_status,
                        &mut handoff_receipts,
                        &router,
                        evidence,
                    )?
                };

                heartbeat.follow(
                    rotation.active_lease(),
                    &active.account,
                    active.trail_source.clone(),
                    active.conversation_source.clone(),
                );
                if outcome == WalkOutcome::Withdrawn {
                    let why = match delivery {
                        SwitchDelivery::Stopped(MISSING_FOLDER) => SwitchMissedWhy::Folder,
                        _ if !selection.current() => SwitchMissedWhy::Person,
                        SwitchDelivery::Stopped(_) | SwitchDelivery::RecheckLog => {
                            SwitchMissedWhy::Record
                        }
                        _ => SwitchMissedWhy::Client,
                    };
                    self.switch_missed(&active, &mut limit, why);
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
                        } else if selection.current() {
                            // An identical redraw, even split by a resize,
                            // cannot undo recorded progress.
                            agy_limit.generation = None;
                        }
                    }
                    view = ScreenView::read(&active);
                    if let SwitchDelivery::Stopped(notice) = delivery {
                        // Retire this refusal until a new turn releases the hold.
                        limit.stop_switch(
                            notice,
                            enters_before,
                            advisory_only,
                            &mut tracker,
                            &mut host_out,
                        )?;
                    }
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
                    began_anew = anew;
                    attempts = Default::default();
                    self.own_wait.take();
                    active.heartbeat = Some(Arc::clone(&heartbeat.shared));
                    reserve_notice = renewal::ReserveNotice::default();
                    agy_limit = AntigravityLimit::default();
                    if let Some(recorder) = &mut recovery {
                        recorder.follow(
                            &self.config,
                            &active.account,
                            Some(&self.used(active.account.provider)),
                            active.child.process_id(),
                            active.native_id.as_deref(),
                            &mut host_out,
                        );
                    }
                    if let Some(fid) = transcript_failure_id {
                        consumed_transcript_failures.insert(fid);
                    }
                    oversight = self.reviews(&active, &mut approver);
                    park = None;
                    limit_input = None;
                    warning_selection = None;
                    limit_turns.client_switched(router.typing());
                    last_work_input = input_before_walk;
                    suppressed_limit_epoch = None;
                    parked_transcript_failure = None;
                    limit = LimitLatch::default();
                    // A new client is on screen; it was admitted before the swap.
                    answerer = FolderAnswerer::finished(Instant::now());
                    resumes = crate::autopilot::LaunchAnswerer::finished(Instant::now());
                    imports = crate::autopilot::LaunchAnswerer::finished(Instant::now());
                    recap_escapes = admission::MAX_RECAP_ESCAPES;
                    last_recap_escape = None;
                    recap_seen = false;
                    continuation.client_replaced(unix_ms(active.started_at));
                    followup.client_replaced(unix_ms(active.started_at), selection.generation);
                    pending_handoff = None;
                    let mut notice = tracker.notice().take();
                    if matches!(&delivery, SwitchDelivery::Handoff { bundle, .. }
                        if stage::left_unread(bundle))
                    {
                        notice = Some(Status::needs_you(
                            AttentionKind::Error,
                            "Vapor could not read the conversation that the limit stopped. Tell the new client what to do next.",
                        ));
                    }
                    if let SwitchDelivery::Handoff { bundle, submission } = delivery
                        && selection.current()
                    {
                        // A partial recap stays a recap across a second limit.
                        let action = if stage::is_recap_prompt(&bundle.continuation_prompt) {
                            stage::HandoffAction::Recap
                        } else {
                            action
                        };
                        let completed = recap::source(completed, fresh_codex, &bundle);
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
                    failures = FailureReader::new(&active, &active.cwd);
                    idle_transcript = TranscriptWatch::default();
                    tracker = StatusTracker::new(
                        self.config.session_id.clone(),
                        Instant::now(),
                        self.config.pace,
                    );
                    *tracker.notice() = notice;
                    view = ScreenView::read(&active);
                    judged_progress = active.native_progress;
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
                        self.switch_missed(&active, &mut limit, SwitchMissedWhy::Client);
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
                        let mut waiting = self.park_at_limit(
                            &active.account,
                            images,
                            selection.generation,
                            &before_lease,
                        );
                        let misses = self.switch_misses.borrow();
                        let retry = limit.startup_retry.after(&misses, self.config.pace);
                        if let Some(retry) = retry {
                            waiting.rewalk_at = waiting.rewalk_at.min(Instant::now() + retry);
                        }
                        let own_ready = self.own_ready(Instant::now());
                        // A session that keeps its login by the rules has missed nothing.
                        if !own_ready
                            && before_lease.allows_switch(&self.config, false)
                            && (waiting.waits.anywhere || !misses.is_empty())
                        {
                            let why = if matches!(delivery, SwitchDelivery::NoAnswer) {
                                SwitchMissedWhy::NoAnswer
                            } else if matches!(delivery, SwitchDelivery::Changed) {
                                SwitchMissedWhy::Record
                            } else if misses.iter().any(|(_, miss)| *miss != SwitchMiss::Limited) {
                                SwitchMissedWhy::NotStarted
                            } else {
                                SwitchMissedWhy::NoRoom
                            };
                            self.switch_missed(&active, &mut limit, why);
                        }
                        let mut notice =
                            rotation_wait_notice(&waiting.waits, &misses, own_ready, retry);
                        if active.paid.waits() && !notice.is_empty() {
                            notice.truncate(notice.trim_end().len());
                            notice.push_str(" Your next message uses paid credits.\r\n");
                        }
                        // The line stays among the client's rows. One for each try would push
                        // its menu out of the pane.
                        if limit.said != notice {
                            host_out
                                .write_all(notice.as_bytes())
                                .and_then(|()| host_out.flush())
                                .map_err(|e| format!("failed to write wait notice: {e}"))?;
                            limit.said = notice;
                        }
                        if vapor_providers::interrupted::provider_hold(active.provider, reason) {
                            // The daemon already opened the one appeal item for this login.
                            tracker.set_hold(None);
                            // The client asks for a sign-in, which doesn't help here.
                            active.end_question();
                        } else if login_blocked {
                            tracker.set_hold(Some(Status::needs_you(AttentionKind::Auth, reason)));
                        } else if attempts.refusals < 3 {
                            tracker.set_hold(Some(self.hold(reason, &active, &waiting.waits)));
                        }
                        park = Some(waiting);
                    }
                }
            }

            // ---- Supervision, on every pass: after output and on every quiet tick. ----
            let now = Instant::now();
            let typed_ago = router.since_last_typed();
            if let Some(carry) = &self.report_carry
                && handover_at <= now
                && !awaiting_codex_launch
                && !active.reserved()
                && rotation.phase() == RotationPhase::Running
                && pending_pty.is_none()
                && pending_handoff.is_none()
                && active.keeper.is_none()
                && park.is_none()
                && limit == LimitLatch::default()
                && limit_input.is_none()
                && active.blocked_handoff.is_none()
                && active.redraw_restore.is_none()
                && view.at_empty_prompt
                && view.accepts_request(&active)
                && active.native_activity() == SessionActivity::Idle
                && tracker.is_idle()
                && !router.has_draft()
                && typed_ago.is_none_or(|ago| ago >= handover_timing.person_quiet)
                && now.duration_since(active.last_output) >= handover_timing.output_quiet
                && active.output_current()
                && approver.is_quiet()
                && inbox.inbox.is_quiet()
                && continuation.is_quiet()
                && followup.is_quiet()
            {
                handover_at = now + handover_timing.check_every;
                // The release check can take long enough for a key or a new question.
                let input = router.arrived();
                if let (Some(lease), Some(master_fd), Some(child_pid)) = (
                    heartbeat.current(),
                    vapor_os::pty_handover::master_fd(active.master.as_ref()),
                    active.child.process_id(),
                ) && let Some(program) = handover::target(env!("CARGO_PKG_VERSION"))
                    .or_else(|| self.login_is_back(&active.account))
                    && active.output_current()
                {
                    let (reports, mut opening) = carry();
                    if let Some(resume) = opening.as_mut().and_then(|o| o.resume.as_mut())
                        && let Some(copy) = self.copied.borrow().as_ref()
                    {
                        resume.clone_from(copy);
                    }
                    let mut handed = handover::Handover {
                        protocol: handover::PROTOCOL,
                        from_version: env!("CARGO_PKG_VERSION").to_owned(),
                        session_id: self.config.session_id.clone(),
                        master_fd,
                        child_pid,
                        lease,
                        account_id: active.account.id.clone(),
                        swap_epoch: rotation.swap_epoch().0,
                        client: active.client_carry(),
                        host: host_tty::host_carry(),
                        reports,
                        opening,
                        chosen: self.chosen.borrow().clone(),
                        held: self.held.borrow().clone(),
                        access_key: active
                            .session_access
                            .as_ref()
                            .map(|access| access.carry().to_string()),
                        limited: self
                            .limited
                            .borrow()
                            .iter()
                            .map(|(id, refusal)| (id.clone(), refusal.until))
                            .collect(),
                        kept: self.kept.borrow().clone(),
                        home: self.home.get(),
                        declinable: self.declinable.get() || active.declinable.get() == Some(true),
                        messages: Some(inbox.outcomes()),
                    };
                    let agreed = handover::confirms(&program, &handed);
                    // The daemon can have renewed these two during the check.
                    handed.reports = carry().0;
                    let renewed = heartbeat.current();
                    let _ = host_out.flush();
                    if agreed
                        && let Some(lease) = renewed
                        && input.current()
                        && active.output_current()
                    {
                        handed.lease = lease;
                        // Returns only when the new release did not start.
                        let _failed = handover::exec(&program, &handed);
                        handover_at = now + handover_timing.check_every * 60;
                    }
                }
            }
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
                end_if_person_changed(
                    policy,
                    last_policy,
                    now_ms,
                    &mut continuation,
                    &mut answerer,
                    &mut active.copier,
                );
                if policy.changed_by_person(last_policy) {
                    resumes.yield_current();
                    imports.yield_current();
                    if recap_seen {
                        recap_escapes = admission::MAX_RECAP_ESCAPES;
                    }
                }
                if let Some(record) =
                    approver.apply_session_policy(policy.setting(), interrupted, now_secs())
                {
                    approver.report_approval(
                        record,
                        &active,
                        &mut host_out,
                        &mut last_osc_status,
                    )?;
                }
                last_policy = policy;
            }
            // Activate the judge under the mode for this request. A later
            // activation retires all tickets from the previous one.
            let mode = if active.settings.is_some()
                && view
                    .approval
                    .as_ref()
                    .is_some_and(|request| approver.needs_mode(request))
                && active.output_current()
            {
                settings_watch.approval_mode(&active, &mut pending_output)
            } else {
                latest.map(|s| s.approvals.mode)
            };
            if let Some(mode) = mode
                && let Some(record) = approver.set_mode(mode, now_secs())
            {
                approver.report_approval(record, &active, &mut host_out, &mut last_osc_status)?;
            }
            if may_prewarm {
                let terminal = approver.handles_requests();
                if approver
                    .activation
                    .changed(policy, &active.account.id, oversight, !terminal)
                {
                    if policy.enabled && terminal {
                        let control = self.approval_control.clone();
                        approver.standby.enable(move || control.current() == policy);
                    } else {
                        approver.standby.disable();
                    }
                }
                if policy.enabled && terminal {
                    let activity = if active.native_status {
                        Some(active.native_activity())
                    } else {
                        screen_status(view.classification).map(|status| status.activity)
                    };
                    if approver.standby.begin_turn(activity, now, |reap| {
                        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                            runtime.spawn_blocking(reap);
                        } else {
                            reap();
                        }
                    }) {
                        let transport = Arc::clone(&self.transport);
                        approver.standby.prewarm(
                            self.config.approvals.judges.effective_for(oversight),
                            active.account.id.clone(),
                            move || transport.list_accounts().ok(),
                        );
                    }
                }
            }
            active.observe_launch_choice(&self.approval_control, &view, router.selection().read);
            if view.recap_card {
                recap_seen = true;
            }
            let resume_q = (active.provider == ProviderKind::Claude)
                .then(|| vapor_vt::read_resume_question(&active.screen))
                .flatten();
            let imports_on_screen = (active.provider == ProviderKind::Claude)
                .then(|| vapor_vt::read_imports_question(&active.screen))
                .flatten();
            let imports_q = imports_on_screen.and_then(|asked| {
                active
                    .said_about_imports()
                    .map(|allow| asked.answered(allow))
            });
            if active.check_launch_settings(&view, &mut answerer, &mut pending_output) {
                self.approval_control.if_current(policy, || {
                    active.answer_folder(
                        now,
                        &mut answerer,
                        view.folder_question.as_ref(),
                        Some(selection),
                    );
                    active.answer_copy(now, view.account_copy.as_ref(), Some(selection));
                    active.answer_added(now, Some(selection));
                });
            }
            let typing = router.typing();
            let wants_resume = resume_q.is_some()
                && resumes.enabled()
                && !resumes.answered()
                && resumes.left_to_person().is_none()
                && selection.generation == 0;
            let wants_imports = imports_q.is_some()
                && imports.enabled()
                && !imports.answered()
                && imports.left_to_person().is_none()
                && selection.generation == 0;
            let wants_recap = self.config.auto_approve_folder
                && !adopted
                && view.recap_card
                && recap_escapes < admission::MAX_RECAP_ESCAPES
                && now.duration_since(active.started) <= crate::autopilot::STARTUP_WINDOW
                && selection.generation == 0
                && selection.current()
                && typing.generation == 0
                && typing.current()
                && router.enters() == 0
                && active.enters_written.get() == 0;
            if wants_resume || wants_imports || wants_recap {
                let allowed = match active.allows(&mut pending_output, |s| s.approve_folder) {
                    Allowed::Yes => true,
                    Allowed::No => {
                        if wants_resume {
                            resumes.yield_current();
                            resumes.key_withheld();
                        }
                        if wants_imports {
                            imports.yield_current();
                            imports.key_withheld();
                        }
                        if wants_recap {
                            recap_escapes = admission::MAX_RECAP_ESCAPES;
                        }
                        false
                    }
                    Allowed::Unknown => false,
                };
                if allowed {
                    self.approval_control.if_current(policy, || {
                        if wants_resume {
                            active.answer_launch_question(
                                now,
                                &mut resumes,
                                resume_q.as_ref(),
                                Some(selection),
                                false,
                            );
                        }
                        if wants_imports {
                            active.answer_launch_question(
                                now,
                                &mut imports,
                                imports_q.as_ref(),
                                Some(selection),
                                false,
                            );
                        }
                        if wants_recap {
                            active.dismiss_recap_card(
                                now,
                                self.config.pace,
                                selection,
                                typing,
                                &mut recap_escapes,
                                &mut last_recap_escape,
                            );
                        }
                    });
                }
            }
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
                && let Some(first) = limit_input
            {
                let menu = router.selection();
                let typed = router.typing();
                let pace = self.config.pace;
                if !turns.handoff
                    || active.skip_handoff
                    || first.keys != typed.generation
                    || !typed.current()
                    || p.keys >= PARK_KEYS
                {
                    p.answered = true;
                } else if pending_output.is_none()
                    && now.duration_since(active.last_output)
                        >= pace.output_quiet.max(pace.menu_ready)
                    // The client must have redrawn since the last key, so the pointer read
                    // next is where that key put it.
                    && p.last_key.is_none_or(|at| {
                        active.last_change > at
                            && now.duration_since(at) >= pace.settle + pace.output_quiet
                    })
                    // The mouse can change the choice too, and the client owes no redraw.
                    && menu
                        .since_last()
                        .is_none_or(|ago| ago >= pace.settle + pace.output_quiet)
                    && p.late
                        .is_none_or(|at| now.duration_since(at) >= pace.output_quiet)
                {
                    match active.rx.try_recv() {
                        Ok(event) => pending_output = Some(event),
                        Err(mpsc::TryRecvError::Empty) => {
                            match active.allows(&mut pending_output, |s| s.handoff) {
                                Allowed::Yes => {
                                    if let Ok(Some(step)) = active.step_to_limit_wait(menu) {
                                        p.keys += 1;
                                        p.last_key = Some(now);
                                        p.answered = step == vapor_vt::FolderStep::Confirm;
                                    }
                                }
                                Allowed::No => p.answered = true,
                                // Claude Code reports its menu half a second after it opened,
                                // often in this very moment.
                                Allowed::Unknown => p.late = Some(now),
                            }
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {}
                    }
                }
            }
            self.follow_running(&active, now);
            if let Some(mode) = view.mode {
                self.held.borrow_mut().shown(mode);
            }
            approver.set_only_person(self.held.borrow().only_person(active.provider));
            let current_resets = router.conversation_resets(active.provider);
            if current_resets != seen_conversation_resets {
                seen_conversation_resets = current_resets;
                reset_from_native_id = matches!(
                    active.provider,
                    ProviderKind::Codex | ProviderKind::Antigravity
                )
                .then(|| active.native_id.clone())
                .flatten();
                followup_cancel.cancel();
                context.reset(
                    &mut inbox,
                    &mut continuation,
                    &mut followup,
                    &mut pending_handoff,
                );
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
            let mut copied = self.record_native_copy(&mut active, now);
            // Claude Code says which conversation it has open. The person's options can keep
            // Vapor from naming the first one, and `/clear` and `/resume` open others.
            if active.provider == ProviderKind::Claude && now >= look_at {
                look_at = now + self.config.pace.copy_watch_every;
                if let Some(session) = failures.claude_session()
                    && active.native_id.as_ref() != Some(&session.id)
                {
                    self.copied.replace(Some(ResumeConversation {
                        id: session.id.clone(),
                        account: active.account.id.clone(),
                    }));
                    // `/resume` can open one that stopped at a limit, a minute ago in another
                    // pane. Nobody has asked this login for anything there.
                    if active.native_id.replace(session.id).is_some() {
                        failures.opened_at = Some(SystemTime::now());
                        let written = active.enters_written.get();
                        active.opening_history = Some((router.enters(), written));
                        view = ScreenView::read(&active);
                    }
                    copied = true;
                }
            }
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
                        followup_cancel.cancel();
                        context.reset(
                            &mut inbox,
                            &mut continuation,
                            &mut followup,
                            &mut pending_handoff,
                        );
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
                        Some(&self.used(active.account.provider)),
                        active.child.process_id(),
                        active.native_id.as_deref(),
                        &mut host_out,
                    );
                }
                failures.set_native_id(active.native_id.as_deref());
                less = listed && self.lost_in_the_list(&active);
                self.registers(&active.account, active.native_id.as_deref());
            } else if less
                && view.at_empty_prompt
                && !router.has_draft()
                && active.output_current()
                && let Some(lease) = rotation.active_lease().cloned()
            {
                (listed, less) = (false, false);
                if self.opens_once_more(&mut active, &lease, &router, &mut host_out)? {
                    pending_output = None;
                    heartbeat.follow(
                        Some(&lease),
                        &active.account,
                        active.trail_source.clone(),
                        active.conversation_source.clone(),
                    );
                    active.heartbeat = Some(Arc::clone(&heartbeat.shared));
                    if let Some(recorder) = &mut recovery {
                        recorder.follow(
                            &self.config,
                            &active.account,
                            Some(&self.used(active.account.provider)),
                            active.child.process_id(),
                            active.native_id.as_deref(),
                            &mut host_out,
                        );
                    }
                    oversight = self.reviews(&active, &mut approver);
                    limit_turns.client_switched(router.typing());
                    answerer = FolderAnswerer::finished(Instant::now());
                    resumes = crate::autopilot::LaunchAnswerer::finished(Instant::now());
                    imports = crate::autopilot::LaunchAnswerer::finished(Instant::now());
                    recap_escapes = admission::MAX_RECAP_ESCAPES;
                    last_recap_escape = None;
                    recap_seen = false;
                    let since = unix_ms(active.started_at);
                    continuation.client_replaced(since);
                    followup.client_replaced(since, router.typing().generation);
                    inbox.client_replaced();
                    failures = FailureReader::new(&active, &active.cwd);
                    idle_transcript = TranscriptWatch::default();
                    self.registers(&active.account, active.native_id.as_deref());
                    view = ScreenView::read(&active);
                    judged_progress = active.native_progress;
                    continue;
                }
            }
            if at_work(view.classification) {
                (listed, less) = (false, false);
            }
            // Verdicts that came back, then the request on screen. A frame part-way drawn
            // is not read: a request does not leave the screen while it is redrawn.
            while let Ok((judged_policy, approval_id, result)) = judged_rx.try_recv() {
                if judged_policy != policy || !approver.awaiting_verdict(&approval_id) {
                    continue;
                }
                let decision = approver.judged_for_session(
                    &self.approval_control,
                    policy,
                    &approval_id,
                    result,
                    now_secs(),
                );
                if let Some(record) = decision {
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
                limit_turns.finish_approval(frame, &view, &router, &active, now);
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
                    &context.facts,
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
                        &context.facts,
                        || active.screen.tail_text(40),
                        move || {
                            let _ = wake.send(PtyEvent::Wake);
                        },
                        &mut step,
                    );
                }
                if view.remembered || active.looks.on() {
                    approver.leave_long_edit(&mut step, stamp);
                }
                // A key needs the whole menu on the client's screen.
                let ready = approver.menu_takes_keys(now) && !view.remembered;
                let again = || approver.press_again(now, frame, active.last_output, &active.modes);
                if let Some(key) = step.keys.or_else(again) {
                    let mode = if !ready {
                        None
                    } else if active.settings.is_some() {
                        settings_watch.approval_mode(&active, &mut pending_output)
                    } else {
                        Some(approver.mode())
                    };
                    match mode {
                        Some(ApprovalMode::Auto) => {
                            self.approval_control.if_current(policy, || {
                                active.send_approval_key(
                                    key,
                                    || selection.current(),
                                    &mut approver,
                                );
                            });
                            if approver.written_answer().is_some() {
                                active.looks.answered();
                            }
                        }
                        Some(mode) => step.records.extend(approver.set_mode(mode, stamp)),
                        None => approver.key_deferred_for_output(),
                    }
                }
                // The person can answer from Vapor's own screen, also while automatic
                // approvals are off.
                let untouched = approver.waiting_message().is_some() && selection.current();
                if let Some(key) =
                    approver.person_key(continuous_millis, frame, untouched, &active.modes)
                {
                    let written = active.send_keys_if(key, || {
                        ready
                            && selection.current()
                            && approver.person_key_current(continuous_millis)
                    });
                    if approver.person_key_written(written) {
                        active.looks.answered();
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
                    let standby = approver.standby.ticket().with_deadline(deadline);
                    let done = judged_tx.clone();
                    let wake = active.wake_tx.clone();
                    let gate = self.approval_control.clone();
                    std::thread::spawn(move || {
                        let result = judge_with_accounts(
                            &gate,
                            policy,
                            pending,
                            || {
                                if judge.is_some() {
                                    Ok(Vec::new())
                                } else {
                                    transport.list_accounts()
                                }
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
                        let _ = done.send((policy, approval_id, result));
                        let _ = wake.send(PtyEvent::Wake);
                    });
                }
                for record in step.records {
                    approver.report_approval(
                        record,
                        &active,
                        &mut host_out,
                        &mut last_osc_status,
                    )?;
                }
            }
            let answering = policy.enabled
                && (answerer.answering(now)
                    || approver.engaged()
                    || active.copier.answering(now)
                    || active.adds.iter().any(|adds| adds.answering(now))
                    || resumes.answering(now)
                    || imports.answering(now)
                    || (imports_on_screen.is_some() && active.imports_pending())
                    || wants_recap
                    || last_recap_escape
                        .is_some_and(|at| now.duration_since(at) < self.config.pace.answer_grace));

            // The daemon can confirm an interrupted turn after its client opened. The turn goes
            // on all the same, unless somebody typed or the session moved meanwhile.
            if let Some(ready) = &self.continuation
                && let Ok(policy) = ready.try_recv()
            {
                late_word = Some(policy);
            }
            if let Some(policy) = late_word
                && park.is_none()
            {
                let typed = router.typing();
                let entered = router.enters() + active.enters_written.get();
                let untouched = typed.generation == 0 && entered == 0;
                let here = handoff_receipts.is_empty() && active.keeper.is_none();
                let allowed = if self.config.auto_continue && untouched && here {
                    active.allows(&mut pending_output, |s| s.continue_turns)
                } else {
                    Allowed::No
                };
                if allowed != Allowed::Unknown {
                    late_word = None;
                }
                if allowed == Allowed::Yes {
                    let quiet = self.config.pace.output_quiet;
                    self.approval_control
                        .if_current(policy, || active.queue_continuation(typed, quiet));
                }
            }

            let had_blocked_handoff = active.blocked_handoff.is_some();
            if active.keeper.is_some() && park.is_none() {
                let editor_input = router.typing();
                let update = active.keep_prompt(
                    &mut host_out,
                    editor_input,
                    &self.config,
                    &mut failures,
                    &view,
                    now,
                )?;
                if update != keeper::Update::Waiting || active.last_change > now {
                    view = ScreenView::read(&active);
                }
                match update {
                    keeper::Update::Enter(keeper::Kind::Own) => {
                        attempts.submitted(&active, editor_input.generation);
                        self.limited.borrow_mut().remove(&active.account.id);
                        router.set_at_limit(false);
                        limit.set_redeemed(router.enters() + active.enters_written.get());
                    }
                    keeper::Update::Accepted(keeper::Kind::Own) => {
                        // A logged request can still be followed by a fresh refusal.
                        tracker.set_hold(None);
                    }
                    keeper::Update::Enter(keeper::Kind::Handoff)
                    | keeper::Update::Accepted(keeper::Kind::Handoff) => {
                        if let Some(pending) = &mut pending_handoff
                            && pending.submission == Submission::BeforeEnter
                        {
                            pending.submission = Submission::Submitted;
                            if pending.action == stage::HandoffAction::Recap {
                                followup.expect_recap(
                                    typed_input::join_lines(&pending.bundle.continuation_prompt),
                                    pending.completed.clone(),
                                );
                            }
                        }
                    }
                    keeper::Update::Notice => {
                        attempts = Default::default();
                        tracker.set_hold(None);
                        if let Some(blocked) = &active.blocked_handoff {
                            if let Some(pending) = &pending_handoff {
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
                            }
                            emit_osc_force(
                                &mut host_out,
                                ProgramStatus::Blocked,
                                &blocked.message,
                                &mut last_osc_status,
                            )?;
                        }
                    }
                    _ => {}
                }
            }
            let verifying_handoff = active
                .keeper
                .as_ref()
                .is_some_and(|keep| !keep.unsent() || !router.has_draft());
            if std::mem::take(&mut active.screen_reset) {
                tracker.forget_base();
            }
            // A startup Idle or a stale editor repaint is not a delivery
            // receipt. Never publish it between the switch and the first
            // confirmation, question or request to check the saved handoff.
            let supervision = match active.supervision_status(&view) {
                Some(status) if status.activity != SessionActivity::Idle => Some(status),
                _ if verifying_handoff => None,
                // The next successful turn clears the error even if the
                // terminal never drew a Working frame in between.
                idle => transcript_error.or(idle),
            };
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
            if active.screen.frame_complete() && active.screen.drawn_since_resize() {
                tracker.working_question(view.working_question);
            }
            active.sync_permission(
                &mut tracker,
                active.pending_question(&view, answering),
                approver.notice(),
                &mut host_out,
                &mut last_osc_status,
            )?;
            // A person who is typing, or a turn that is running, has taken it from here.
            let person_types = typed_ago.is_some_and(|ago| ago < Duration::from_secs(2));
            if (tracker.hold_kind() == Some(AttentionKind::Error) || tracker.wrapper_question())
                && (tracker.is_working() || person_types)
            {
                tracker.set_hold(None);
            }
            if person_types {
                *tracker.notice() = None;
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
            // Keep watching the current turn and its questions. Only the next
            // automatic turn needs room, including a side message while busy.
            let reserved = active.reserved();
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
            let offered = park
                .as_mut()
                .is_some_and(|waiting| waiting.offer_reserve(&view, &active, router.typing()));
            reserve_notice
                .update(
                    if park.is_some() { offered } else { reserved },
                    offered || (seen.clear_to_submit && active.output_current()),
                    &active.screen,
                    &mut host_out,
                )
                .map_err(|e| format!("failed to show the mission reserve: {e}"))?;
            // An idle screen can outlive the write that proves the last
            // turn finished or failed. Share one sample across both readers.
            if at_empty_prompt
                && seen.clear_to_submit
                && active.output_current()
                && (followup.waiting_for_transcript() || continuation.waiting_for_transcript())
                && idle_transcript.changed(&mut failures, active.last_change, now, self.config.pace)
            {
                followup.transcript_changed(now);
                continuation.transcript_changed();
            }
            // Both automatic paths need the complete sentence in the focused
            // editor. A different draft, a dialog or a clipped echo cannot submit.
            let draft_shown = |text: &str| {
                view.approval.is_none()
                    && vapor_vt::prompt_echo(to_vt_provider(active.provider), &active.screen, text)
                        == Some(vapor_vt::PromptEcho::Complete)
            };
            if let Some(link) = inbox_link {
                if let Some(epoch) = link
                    .inbox_recipient
                    .as_ref()
                    .and_then(|w| w.unsupported_reset())
                    && warned_reset != Some(epoch)
                {
                    warned_reset = Some(epoch);
                    let _ = host_out.write_all(
                        b"\r\n[vapor] This host cannot separate conversations. Session messages and PR notices are paused here. Run `vapor land --list` to check pull requests.\r\n",
                    ).and_then(|()| host_out.flush());
                }
                link.receive(&mut inbox);
            }
            let was_quiet = continuation.is_quiet();
            let next_action = if !policy.enabled || !turns.retry {
                ContinueAction::Nothing
            } else {
                // A message being typed owns the composer until it is settled.
                let seen = Observed {
                    at_empty_prompt: seen.at_empty_prompt && !inbox.holding(),
                    clear_to_submit: seen.clear_to_submit
                        && !reserved
                        && !inbox.typing()
                        && !approver.engaged()
                        && view.approval.is_none()
                        && !view.model_change
                        && view.dialog.is_none()
                        && active.blocked_handoff.is_none()
                        && !router.has_draft()
                        && !active.readings.offers_paid_usage(&active.screen),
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
                    let allows = active.allows(&mut pending_output, |s| s.continue_turns);
                    let sent = if allows == Allowed::Yes {
                        self.approval_control.if_current(policy, || {
                            active.send_turn(&bytes, &router, input_at_detection)
                        })
                    } else {
                        None
                    };
                    match sent {
                        Some(Ok(true)) if bytes == b"\r" => continuation.submitted(seen),
                        Some(Ok(true)) => {
                            followup.watch(CONTINUE_PROMPT, router.typing().generation);
                        }
                        Some(Ok(false)) | None => continuation.refused(),
                        // Part of the text can be in the editor.
                        Some(Err(_)) => continuation.withheld(),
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
                ContinueAction::Nothing => {
                    if was_quiet
                        && !continuation.is_quiet()
                        && let Some(waiting) = &self.on_retry_wait
                    {
                        waiting();
                    }
                }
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
            awaiting_codex_launch &= active.started == first_start
                && active.native_id.is_none()
                && !at_work(view.classification)
                && !tracker.is_working()
                && typed_ago.is_none();
            let inbox_no_dialogs_base = !reserved
                && !verifying_handoff
                && !router.has_draft()
                && !answering
                && view.inbox_open(&tracker, &approver)
                && rotation.phase() == RotationPhase::Running
                && !continuation.typing();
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
                // Poll normally while Codex starts. Only a side question
                // needs to wait for the first turn to leave the main queue.
                if awaiting_codex_launch && inbox.next_is_btw() {
                    inbox_seen.at_empty_prompt = false;
                }
                if inbox.confirming_reply() {
                    inbox_seen.at_empty_prompt &= active.output_current();
                }
                if inbox_child != 0
                    && active.provider == ProviderKind::Codex
                    && active.output_current()
                {
                    inbox.confirm_btw(|text| {
                        vapor_vt::classify::codex_btw_received(&active.screen, text)
                    });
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
                        match active.send_turn_while(&bytes, &router, input_at_detection, || {
                            inbox.write_current(unix_ms(SystemTime::now()))
                        }) {
                            Ok(true) => {
                                if let Some(text) = inbox.needs_enter() {
                                    followup.watch(text, router.typing().generation);
                                }
                                self.note_reply(&inbox);
                            }
                            Ok(false) => inbox.withheld(),
                            Err(_) => inbox.write_failed(),
                        }
                    }
                    InboxAction::Settled { id, outcome } => {
                        if outcome == vapor_proto::InboxSettle::SENT
                            && id.starts_with(vapor_proto::session_input::INBOX_REF)
                        {
                            *tracker.notice() = None;
                        }
                        (link.settle)(id, outcome);
                    }
                    InboxAction::Nothing => {}
                }
            }

            // Automatic follow-up on finished turns with reasonable remaining work.
            {
                let followup_blocked = verifying_handoff
                    || tracker.hold_kind().is_some()
                    || rotation.phase() != RotationPhase::Running
                    || view.approval.is_some()
                    || view.account_copy.is_some()
                    || view.folder_question.is_some()
                    || view.model_change
                    || view.dialog.is_some()
                    || active.blocked_handoff.is_some()
                    || active.readings.offers_paid_usage(&active.screen)
                    || router.has_draft()
                    || approver.engaged()
                    || answerer.answering(now)
                    || active.copier.answering(now)
                    || continuation.typing()
                    || inbox.typing()
                    || (!followup.typing() && inbox.holding());
                let idle_non_modal = view.approval.is_none()
                    && view.folder_question.is_none()
                    && view.account_copy.is_none()
                    && !view.model_change
                    && view.dialog.is_none()
                    && is_limit_state(view.classification).is_none()
                    && !active.readings.offers_paid_usage(&active.screen);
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
                                followup_cancel.cancel();
                                context.reset(
                                    &mut inbox,
                                    &mut continuation,
                                    &mut followup,
                                    &mut pending_handoff,
                                );
                            }
                        }
                        self.registers(&active.account, Some(&id));
                    }
                }
                let screen_settled = active.screen.drawn_since_resize()
                    && active.screen.frame_complete()
                    && active.output_current();
                let followup_typing = router.typing();
                let mut read_turn = || match failures.read_completed_turn(active.last_change) {
                    CompletedTurnRead::Found(turn) => TurnRead::Ready(TurnSnapshot {
                        id: turn.id,
                        at_ms: turn.at_ms,
                        earlier_requests: turn.earlier_requests,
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
                        let clean =
                            vapor_providers::antigravity::sanitize_public_screen_tail(&raw_tail);
                        let trimmed = clean.trim();
                        if trimmed.is_empty() {
                            return TurnRead::None;
                        }
                        TurnRead::Ready(TurnSnapshot {
                            id: screen_turn_id(trimmed),
                            at_ms: 0,
                            earlier_requests: Vec::new(),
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
                    let branch = checked_out_branch(Path::new(&context.facts.cwd));
                    let floor_facts = vapor_core::approval::FloorFacts {
                        cwd: &context.facts.cwd,
                        home: context.facts.home.as_deref(),
                        branch: branch.as_deref(),
                        links: None,
                    };
                    vapor_core::followup::followup_floor(prompt, &floor_facts)
                };
                let mut followup_draft_shown = |text: &str| draft_shown(text);
                let action = followup.tick(
                    FollowupFrame {
                        seen,
                        policy,
                        selection_generation: followup_typing.generation,
                        blocked: reserved || followup_blocked,
                        idle_non_modal,
                        screen_settled,
                        screen_epoch: active.screen.screen_epoch(),
                    },
                    active.provider,
                    &context.facts.cwd,
                    context.followup_goal(),
                    &active.modes,
                    &mut read_turn,
                    &mut check_floor,
                    &mut followup_draft_shown,
                );
                if !followup.judging() {
                    followup_cancel.cancel();
                }
                tracker.text_waits(followup.text_waits(now));
                let allowed = match action {
                    FollowupAction::Nothing => Allowed::Yes,
                    _ => active.allows(&mut pending_output, |s| {
                        s.followup_turns && s.approvals.max_auto_followups == turns.followups
                    }),
                };
                match action {
                    FollowupAction::Nothing => {}
                    _ if allowed == Allowed::No => {
                        followup.policy_changed(now_ms);
                        followup_cancel.cancel();
                    }
                    FollowupAction::Paste { .. } | FollowupAction::Enter
                        if allowed == Allowed::Unknown =>
                    {
                        followup.written(Some(Ok(false)));
                    }
                    // The settings are read once more before anything it says is typed.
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
                        let session_account = active.account.id.clone();
                        let gate = self.approval_control.clone();
                        let wake = active.wake_tx.clone();
                        let current = followup_typing.while_current(move || {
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
                                        vapor_providers::judge::run_followup_judge(
                                            &judges,
                                            &accounts,
                                            Some(&session_account),
                                            &prompt,
                                            Some(deadline),
                                            current,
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
                        if inbox.holding() {
                            followup.withheld();
                        } else {
                            followup.written(self.approval_control.if_current(policy, || {
                                active.send_turn_if(&bytes, || {
                                    !router.has_draft() && followup_typing.current()
                                })
                            }));
                        }
                    }
                    FollowupAction::Enter => {
                        followup.written(self.approval_control.if_current(policy, || {
                            active.send_turn_if(b"\r", || {
                                !router.has_draft() && followup_typing.current()
                            })
                        }));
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
                let previous = link.readiness.as_ref().map(|readiness| {
                    let previous = readiness.load(Ordering::Relaxed);
                    if previous != delivery_state.to_u8() {
                        readiness.store(delivery_state.to_u8(), Ordering::Relaxed);
                    }
                    SessionDeliveryState::from_u8(previous)
                });
                // A busy wrapper can advertise queueing. Only an idle one can claim a reply.
                let poll_ready = !reserved
                    && (poll_ready
                        || (link.inbox_recipient.is_some()
                            && !inbox.holding()
                            && !followup.typing()));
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
                    let clear = if view.working_session.is_some() {
                        compute_inbox_readiness(
                            seen,
                            false,
                            true,
                            active.screen.frame_complete(),
                            no_dialogs_or_block,
                            false,
                            tracker.is_working(),
                            inbox.holding(),
                            true,
                        )
                        .1
                    } else {
                        delivery_state
                    };
                    let can_steer = clear == SessionDeliveryState::ActivelyWorking
                        && tracker.is_working()
                        && !view.model_change
                        && !router.has_draft()
                        && !approver.engaged()
                        && !answerer.answering(now)
                        && router.input_current(input_at_detection)
                        && active.output_current();
                    let changed = slot.observe_frame(
                        &active,
                        &view,
                        &router,
                        input_at_detection,
                        inbox_child,
                        idle,
                        can_steer,
                    );
                    let opened =
                        previous.is_some_and(|old| slot.retry_on_open(old, delivery_state));
                    if (changed || opened) && poll_ready && inbox_child != 0 {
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
            tracker.turn_end(followup.turn_end(now));
            if let Some(event) = tracker.poll(
                now,
                now_secs(),
                checking_limit || (answering && active.blocked_handoff.is_none()),
            ) {
                if matches!(
                    &event,
                    PoolEvent::SessionStatus {
                        activity: vapor_proto::SessionActivity::Idle,
                        ..
                    }
                ) {
                    heartbeat.turn_completed();
                }
                self.emit_event(event);
            }
            self.tell_sight(&active, now);
            if let Some(title) = context.take_title(Some(now)) {
                context.facts.task = Some(title.clone());
                self.emit_event(PoolEvent::SessionTitle {
                    session_id: self.config.session_id.clone(),
                    title,
                });
            }
        };
        // The client has exited, and Vapor has seen it exit: no key is written from here
        // on. The request on its last screen is settled by what that screen shows, when all
        // of the client's output arrived and the screen is whole.
        host_tty::wait_if_ending();
        active.look_over(&mut host_out);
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
        if let Some(title) = context.take_title(None) {
            self.emit_event(PoolEvent::SessionTitle {
                session_id: self.config.session_id.clone(),
                title,
            });
        }
        drop(inbox);
        let retiring = rotation
            .active_lease()
            .map(|lease| heartbeat.retire(lease.token));
        drop(heartbeat);

        if let Some(mut rep) = pending_pty.take() {
            rep.kill_and_reap();
            self.take_back_passed_over(&mut rep);
        }

        self.finish_releases();
        if let Some(token) = retiring {
            let _ = self.transport.release_lease(token);
        }

        if exit_code == 1
            && output_ended
            && active.codex_start.timed_out()
            && router.input_current(0)
            && active.enters_written.get() == 0
            && let Some(home) = self.lists_folder()
        {
            // The daemon can act on SessionEnded as soon as we report it.
            let _ = vapor_providers::mission_receipts::record_workspace_timeout(
                &home,
                &self.config.session_id,
                std::process::id(),
            );
        }
        let final_status = if exit_code == 0 {
            ProgramStatus::Done
        } else {
            ProgramStatus::Error
        };
        let _ = emit_osc_force(
            &mut host_out,
            final_status,
            vapor_proto::dispatch::exit_message(exit_code),
            &mut last_osc_status,
        );

        let duration_secs = started_instant.elapsed().as_secs();
        let transcript_path = if active.provider == ProviderKind::Codex {
            failures
                .active_path()
                // A final repaint invalidates the live probe. The client can
                // exit before its next probe sees the open file.
                .or_else(|| failures.closed_codex_path())
                .map(|path| path.to_string_lossy().into_owned())
        } else {
            discover_latest_transcript(&active.account, active.provider, &active.cwd)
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

    /// A walk can try a login twice. The second try counts.
    fn note_miss(&self, label: String, miss: SwitchMiss) {
        let mut misses = self.switch_misses.borrow_mut();
        misses.retain(|(tried, _)| *tried != label);
        misses.push((label, miss));
    }

    /// What answers the folder question of `client`, which started at `started`, if `asks`.
    /// `moves` when the session already worked there in the client before it.
    fn folder_answerer(
        &self,
        asks: bool,
        client: &LivePty,
        started: Instant,
        moves: bool,
    ) -> FolderAnswerer {
        let own = session_folders(
            &self.config.cwd,
            &client.cwd,
            self.config.mission_folder.as_deref(),
        );
        let trusted = asks.then(|| self.trusted_elsewhere(client.provider, &own, moves));
        FolderAnswerer::new(asks, own.folders, started, self.config.pace)
            .for_repositories(own.roots)
            .for_trusted(trusted.flatten())
    }

    /// Which of the repositories around the session's folder the person trusts on a login of
    /// this client, as the client itself keeps it. When a session `moves`, their yes to another
    /// client counts too, because it asked about the same files. Nothing comes if they said no
    /// to this client, about one of them or about the folder, or if nobody can tell. Nothing
    /// comes either if the session went to a folder that they trust nowhere. The logins and
    /// their records are read on a thread of their own. `None` when there is nothing to look up.
    fn trusted_elsewhere(
        &self,
        provider: ProviderKind,
        own: &SessionFolders,
        moves: bool,
    ) -> Option<mpsc::Receiver<Vec<String>>> {
        let looks = match provider {
            // It keeps no no, so its own folder needs no look.
            ProviderKind::Claude => !own.other_roots.is_empty(),
            ProviderKind::Codex => true,
            // Moving from Claude Code or Codex can reuse the repository trust they recorded.
            ProviderKind::Antigravity => moves && !own.other_roots.is_empty(),
        };
        if !looks && !own.moved {
            return None;
        }
        let transport = Arc::clone(&self.transport);
        let needs_one = own.moved && own.roots.is_empty();
        // Codex can record a refusal on either checkout or on their shared repository.
        let mut checked = own.folders.clone();
        for root in own.roots.iter().chain(&own.mission_folders) {
            if !checked.contains(root) {
                checked.push(root.clone());
            }
        }
        let roots = own.other_roots.clone();
        let (found, trusted) = mpsc::channel();
        std::thread::spawn(move || {
            let logins = match transport.list_accounts() {
                Ok(logins) => logins,
                // One that nobody can list can hold a no.
                Err(_) if provider == ProviderKind::Codex => return,
                Err(_) => Vec::new(),
            };
            let home = vapor_os::paths::local_client_home();
            let on_logins_of = |client| {
                // `None` is the folder that the client finds by itself.
                let mut folders: Vec<Option<PathBuf>> = logins
                    .iter()
                    .filter(|login| login.provider == client)
                    .map(|login| login.config_dir.as_deref().filter(|dir| !dir.is_empty()))
                    .map(|dir| dir.map(PathBuf::from))
                    .collect();
                folders.push(None);
                folders.sort();
                folders.dedup();
                let home = home.as_deref();
                vapor_providers::folder_trust::trusted(client, &folders, home, &checked, &roots)
            };
            let Some(mut trusted) = on_logins_of(provider) else {
                return;
            };
            for other in [ProviderKind::Claude, ProviderKind::Codex] {
                if moves && other != provider {
                    trusted.extend(on_logins_of(other).into_iter().flatten());
                }
            }
            if !(needs_one && trusted.is_empty()) {
                let _ = found.send(trusted);
            }
        });
        Some(trusted)
    }

    /// What the person said about external `CLAUDE.md` imports for this project, first on
    /// the login the session left (if any) and otherwise across all Claude logins on this
    /// machine. Runs off the PTY loop so disk reads never block input, and fails closed if
    /// the account list cannot be read.
    fn imports_answer(&self, client: &LivePty) -> Option<mpsc::Receiver<Option<bool>>> {
        if client.provider != ProviderKind::Claude {
            return None;
        }
        let leaves = client
            .leaves
            .as_ref()
            .and_then(|acc| provider_config_dir(acc, ProviderKind::Claude));
        let cwd = PathBuf::from(&client.cwd);
        let transport = Arc::clone(&self.transport);
        let wake = client.wake_tx.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let said = if let Some(dir) = leaves
                && let Some(said) = vapor_providers::folder_trust::imports(&dir, &cwd)
            {
                Some(said)
            } else if let Ok(logins) = transport.list_accounts() {
                let mut folders: Vec<Option<PathBuf>> = logins
                    .iter()
                    .filter(|login| login.provider == ProviderKind::Claude)
                    .map(|login| login.config_dir.as_deref().filter(|d| !d.is_empty()))
                    .map(|d| d.map(PathBuf::from))
                    .collect();
                folders.push(None);
                folders.sort();
                folders.dedup();
                let home = vapor_os::paths::local_client_home();
                vapor_providers::folder_trust::imports_on_logins(&folders, home.as_deref(), &cwd)
            } else {
                // Fail closed: an unreachable daemon may hide a login that refused imports.
                None
            };
            let _ = tx.send(said);
            let _ = wake.send(PtyEvent::Wake);
        });
        Some(rx)
    }

    fn admit_replacement(
        &self,
        rep: &mut LivePty,
        mut wanted: impl FnMut() -> bool,
    ) -> AdmissionResult {
        let asks = self.config.auto_approve_folder && !self.declinable.get();
        if asks && self.config.approvals.mode == ApprovalMode::Auto {
            rep.imports_lookup = self.imports_answer(rep);
        }
        let answerer = self.folder_answerer(asks, rep, Instant::now(), true);
        wait_for_replacement_admission(
            rep,
            self.config.admission_timeout,
            &self.approval_control,
            answerer,
            |rep, view| {
                rep.regains(self.size.get());
                self.look_again(rep, view, None, |_| None);
                wanted()
            },
        )
    }

    fn attach_replacement(
        &self,
        active: &mut LivePty,
        replacement: LivePty,
        attached_at: Instant,
        host_out: &mut impl Write,
    ) -> Result<(), String> {
        // Stop Child A and reset any private/keyboard modes that it set, print
        // the swap banner on the primary screen so it lands in host scrollback,
        // then restore the exact modes Child B enabled before painting Child
        // B's screen.
        let old = std::mem::replace(active, replacement);
        active.skip_handoff = old.skip_handoff;
        let (previous, modes) = (old.provider, old.modes.reset_bytes());
        old.end();
        host_out
            .write_all(&modes)
            .map_err(|e| format!("failed to reset host terminal modes: {e}"))?;
        self.keep_conversation_files();
        // The conversation is written here from now on, so a later launch takes it from here.
        if let Some(id) = active.resumed.clone().filter(|_| !active.forks) {
            self.copied.replace(Some(ResumeConversation {
                id,
                account: active.account.id.clone(),
            }));
        }
        self.record_native_copy(active, attached_at);

        // The banner goes onto the primary screen so it lands in host scrollback;
        // restoring Child B's modes afterward re-enters alternate screen (if Child
        // B uses it) before painting Child B's frame.
        let banner_line = self.continued_on(previous, &active.account);
        host_out
            .write_all(banner_line.as_bytes())
            .map_err(|e| format!("failed to write swap banner: {e}"))?;
        active.show_launch_notice(host_out);
        host_out
            .write_all(&active.modes.restore_bytes())
            .and_then(|()| host_out.flush())
            .map_err(|e| format!("failed to write swap banner: {e}"))?;
        active
            .paint_screen(host_out)
            .map_err(|e| format!("failed to draw replacement screen: {e}"))?;

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn drive_rotation_effects<W: Write>(
        &self,
        initial_effects: Vec<RotationEffect>,
        heartbeat: &LeaseHeartbeat,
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
        let mut launch_only = false;
        let mut queue: VecDeque<RotationEffect> = initial_effects.into();
        let mut outcome = WalkOutcome::Exhausted;
        let mut retargeted_at = None;
        let mut looks_again = 0;
        let mut turn = None;
        let mut walk_signed_out: Vec<AccountId> = Vec::new();
        // The next login goes on with the conversation that runs now, however the person
        // opened it.
        let running = evidence
            .source
            .path
            .and_then(conversation_in)
            // The client has not written its copy yet. It opened this one.
            .or(active.resumed.as_deref().filter(|_| !active.forks))
            .map(|id| ResumeConversation {
                id: id.to_string(),
                account: active.account.id.clone(),
            });
        let folder = works_in(active, running.as_ref(), evidence.source.path);
        self.folder
            .replace(folder.unwrap_or_else(|| self.config.cwd.clone()));
        // Work that was cut off never waits for that. When the conversation opened neither
        // on the first login nor on the next one, these get a new one with the handoff.
        let mut unopened: Vec<AccountId> = Vec::new();
        let mut anew = evidence.anew;
        if anew {
            unopened.push(active.account.id.clone());
        }
        // Whether the replacement opens the same conversation, which needs no file to read. One
        // that never worked on the handoff it got has to hear of it again.
        let mut goes_on = false;
        let input = evidence.input_at_detection;
        let withdraw = |rotation: &mut InPlaceRotation| {
            // No pending lease belongs to the reducer while selection is in flight.
            // Discard its exhaustion notices when the original session moved on.
            let _ = rotation.step(RotationInput::NoAccountAvailable {
                now_secs: now_secs(),
                reason: "Switch canceled".into(),
            });
            WalkOutcome::Withdrawn
        };
        let before = BeforeSwap::new(active);
        // A limit on one Claude model stays with the session: a harness whose meter for
        // that model is full would stop it again at once.
        // Only a model limit restricts the replacement. Claude's all-model menu names no
        // model, and the source's meters may lag, so they never stand in for one.
        let limited_models = match (active.provider, claude_limited_model(&active.screen)) {
            (ProviderKind::Claude, Some(limit)) => {
                let named = match limit {
                    LimitedModel::Named(name) => Some(name),
                    LimitedModel::Unnamed => None,
                };
                vapor_providers::claude_usage::limited_models(
                    &active.account,
                    named.as_deref(),
                    now_secs(),
                )
            }
            _ => Vec::new(),
        };

        while let Some(effect) = queue.pop_front() {
            match effect {
                // A canceled switch can reflect another write to the log, a
                // key, or even EOF. Keep cleanup, but don't announce recovery
                // over the same refusal or after the terminal closed.
                RotationEffect::EmitOsc7501 { .. } | RotationEffect::ShowInlineNotice { .. }
                    if outcome == WalkOutcome::Withdrawn
                        && (active.eof_seen
                            || matches!(delivered, SwitchDelivery::Changed)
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
                    let notice = format!("\r\n[vapor] {}\r\n", label(&text));
                    host_out
                        .write_all(notice.as_bytes())
                        .and_then(|()| host_out.flush())
                        .map_err(|e| format!("failed to write inline notice: {e}"))?;
                }

                RotationEffect::ReleaseLease { lease_token } => {
                    self.release_after_switch(heartbeat.retire(lease_token));
                }

                RotationEffect::RequestReplacementLease { mut exclude } => {
                    if outcome == WalkOutcome::Withdrawn {
                        outcome = withdraw(rotation);
                        continue;
                    }
                    if !Path::new(&*self.folder.borrow()).is_dir() {
                        // All logins need the same folder. End the search and replace
                        // the generic capacity notices with one explanation.
                        let _ = rotation.step(RotationInput::NoAccountAvailable {
                            now_secs: now_secs(),
                            reason: MISSING_FOLDER.into(),
                        });
                        outcome = WalkOutcome::Withdrawn;
                        delivered = SwitchDelivery::Stopped(MISSING_FOLDER);
                        continue;
                    }
                    // Other sessions can have reached a limit at the same time. A person who
                    // typed a moment ago waits for none of them.
                    if turn.is_none()
                        && let Some(file) = self.turns.clone()
                        && router
                            .since_last_typed()
                            .is_none_or(|ago| ago >= self.config.pace.person_left)
                    {
                        let pause = turn::pause(router.since_last_typed());
                        turn = active.ask_at_limit(
                            host_out,
                            self.config.answer_status_query,
                            router,
                            input,
                            move |reply| {
                                let turn = turn::Turn::wait(&file, pause, || reply.wanted());
                                reply.send(turn);
                            },
                        )?;
                        if turn.is_none() {
                            outcome = withdraw(rotation);
                            continue;
                        }
                    }
                    anew |= unopened.len() > 1;
                    if anew {
                        exclude.retain(|id| !unopened.contains(id));
                    }
                    let tried = exclude.clone();
                    for id in &walk_signed_out {
                        if !exclude.contains(id) {
                            exclude.push(id.clone());
                        }
                    }
                    if !limited_models.is_empty() {
                        let pool = Arc::clone(&self.transport);
                        let Some(accounts) = active.ask_at_limit(
                            host_out,
                            self.config.answer_status_query,
                            router,
                            input,
                            move |reply| reply.send(pool.list_accounts().unwrap_or_default()),
                        )?
                        else {
                            outcome = withdraw(rotation);
                            continue;
                        };
                        let capped = vapor_providers::claude_usage::model_capped(
                            &accounts,
                            &limited_models,
                            now_secs(),
                        );
                        let mut misses = self.switch_misses.borrow_mut();
                        for account in accounts.iter().filter(|a| capped.contains(&a.id)) {
                            if account.id != active.account.id
                                && !exclude.contains(&account.id)
                                && !misses.iter().any(|(label, _)| *label == account.label)
                            {
                                misses.push((account.label.clone(), SwitchMiss::Limited));
                            }
                        }
                    }
                    if let Some(id) = active.native_id.as_deref() {
                        self.follow(&active.account, id, u64::MAX);
                    }
                    self.note_the_screen(active);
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

                    before_lease.limited_models.clone_from(&limited_models);
                    let select = self.select_replacement(
                        active.account.id.clone(),
                        req,
                        evidence.use_reserve,
                        std::mem::take(&mut before_lease),
                    );
                    let Some(selection) = active.ask_at_limit(
                        host_out,
                        self.config.answer_status_query,
                        router,
                        input,
                        select,
                    )?
                    else {
                        outcome = withdraw(rotation);
                        continue;
                    };
                    before_lease = selection.before;
                    self.limited.replace(selection.limited);
                    for id in selection.signed_out {
                        if !walk_signed_out.contains(&id) {
                            walk_signed_out.push(id);
                        }
                    }
                    // Each login is tried once per walk, even if the pool offers it again.
                    match selection
                        .result
                        .map(|offer| offer.filter(|o| !tried.contains(&o.lease.account_id)))
                    {
                        Ok(Some(offer)) => {
                            let target_account = &offer.account;
                            self.tried.replace(Some(target_account.id.clone()));
                            let screen_tail =
                                vapor_core::secrets::redact_secrets(&active.screen.tail_text(80));
                            let built_handoff = if let Some(prior) = evidence.forward {
                                evidence.source.action.forward(
                                    prior,
                                    target_account,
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
                                    &self.folder.borrow(),
                                    &active.account,
                                    target_account,
                                    &screen_tail,
                                    &self.config.handoff_dir,
                                    evidence.source,
                                )
                            };
                            match built_handoff.and_then(|mut bundle| {
                                launch_only = recap::keep_launch_request(
                                    &mut bundle,
                                    evidence.launch_request,
                                    &self.config.handoff_dir,
                                )?;
                                Ok(bundle)
                            }) {
                                Ok(handoff) => {
                                    let (next, _) =
                                        rotation.step(RotationInput::ReplacementLeased {
                                            now_secs: now_secs(),
                                            lease: offer.accept(),
                                            handoff,
                                        });
                                    queue.extend(next);
                                }
                                Err(err) => {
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
                        Ok(None) if !anew && !unopened.is_empty() => {
                            anew = true;
                            queue.push_front(RotationEffect::RequestReplacementLease {
                                exclude: tried,
                            });
                        }
                        Ok(None) => {
                            let (next, _) = rotation.step(RotationInput::NoAccountAvailable {
                                now_secs: now_secs(),
                                reason: "No login has room.".into(),
                            });
                            // The pane gets one notice with the retry time when we park.
                            queue.extend(next.into_iter().filter(|effect| {
                                !matches!(effect, RotationEffect::ShowInlineNotice { .. })
                            }));
                        }
                        Err(err) => {
                            delivered = SwitchDelivery::NoAnswer;
                            self.note_miss(String::new(), SwitchMiss::NoAnswer);
                            let (next, _) = rotation.step(RotationInput::NoAccountAvailable {
                                now_secs: now_secs(),
                                reason: err,
                            });
                            queue.extend(next);
                        }
                    }
                }

                RotationEffect::StageAndSpawnReplacement { lease, handoff } => {
                    looks_again = 0;
                    let same = running
                        .as_ref()
                        .filter(|_| lease.provider == active.provider && !launch_only);
                    let next = match same {
                        Some(_) if anew => NextConversation::New,
                        Some(running) => NextConversation::Running(running.clone()),
                        None => NextConversation::AsNamed,
                    };
                    // A handoff leaves to the person what nobody could read. A client that opens
                    // the conversation itself knows it, and goes on.
                    let unread = evidence.source.action == stage::HandoffAction::Resume
                        && stage::left_unread(&handoff);
                    // A session that has nothing to do stays with its conversation.
                    let work = unread
                        || !stage::is_recap_prompt(&handoff.continuation_prompt)
                        || !rotation.queued_prompts().is_empty()
                        || !evidence.waiting.is_empty()
                        || active.keeper.as_ref().is_some_and(|k| k.waits());
                    let same = matches!(next, NextConversation::Running(_));
                    goes_on = same && (unread || evidence.source.previous.is_none());
                    let falls_back = work && same;
                    unopened.retain(|id| *id != lease.account_id);
                    self.next_conversation.replace(next);
                    staged = Some(handoff);
                    self.check_replacement_settings();
                    // Recheck enrollment after staging. Use this same snapshot for any
                    // conversation copies the new client needs.
                    let pool = Arc::clone(&self.transport);
                    let listed = active.ask_at_limit(
                        host_out,
                        self.config.answer_status_query,
                        router,
                        input,
                        move |reply| reply.send(pool.list_accounts()),
                    );
                    let Some(accounts) =
                        listed.inspect_err(|_| self.release_after_switch(lease.token))?
                    else {
                        outcome = WalkOutcome::Withdrawn;
                        let (next, _) = rotation.step(RotationInput::ReplacementLimited {
                            now_secs: now_secs(),
                            reason: "Switch canceled".into(),
                        });
                        queue.extend(next);
                        continue;
                    };
                    let spawned = accounts.and_then(|accounts| {
                        self.launch_accounts.replace(Some(accounts));
                        self.spawn_for_lease(&lease, false)
                    });
                    let accounts = self.launch_accounts.take().unwrap_or_default();
                    let mut rep = match spawned {
                        Ok(pty) => pty,
                        Err(reason) => {
                            let label = accounts
                                .into_iter()
                                .find(|a| a.id == lease.account_id)
                                .map_or_else(|| lease.account_id.0.clone(), |a| a.label);
                            if falls_back {
                                unopened.push(lease.account_id.clone());
                            }
                            self.note_miss(label, SwitchMiss::launch_failure(&reason));
                            let (next, _) = rotation.step(RotationInput::ReplacementLimited {
                                now_secs: now_secs(),
                                reason,
                            });
                            queue.extend(next);
                            continue;
                        }
                    };

                    if active.declinable.get() == Some(true) {
                        self.declinable.set(true);
                    }
                    if self.config.auto_approve_folder {
                        rep.leaves = Some(active.account.clone());
                    }
                    // The old client goes on in the pane meanwhile. Typing there ends the start.
                    let admission = self.admit_replacement(&mut rep, || {
                        active
                            .drain_before_key(host_out, self.config.answer_status_query)
                            .is_ok()
                            && router.input_current(input)
                    });
                    if matches!(admission, AdmissionResult::Limited(_)) {
                        self.note_limited(&rep.account, now_secs());
                    }
                    let miss = match admission {
                        AdmissionResult::Admitted | AdmissionResult::Unwanted => None,
                        AdmissionResult::Limited(_) => Some(SwitchMiss::Limited),
                        AdmissionResult::Exited => Some(SwitchMiss::StartupFailed),
                        AdmissionResult::TimedOut => Some(SwitchMiss::DidNotStart),
                        AdmissionResult::Asks(question) => {
                            Some(SwitchMiss::Asks(question, command_to_open(&rep.account)))
                        }
                    };
                    if let Some(miss) = miss {
                        // Claude Code can also ask something about the conversation itself.
                        if falls_back
                            && matches!(
                                miss,
                                SwitchMiss::StartupFailed
                                    | SwitchMiss::DidNotStart
                                    | SwitchMiss::Asks(StartQuestion::Other, _)
                            )
                        {
                            unopened.push(rep.account.id.clone());
                        }
                        self.note_miss(rep.account.label.clone(), miss);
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
                        AdmissionResult::Exited
                        | AdmissionResult::Unwanted
                        | AdmissionResult::TimedOut
                        | AdmissionResult::Asks(_) => RotationInput::ReplacementTimedOut {
                            now_secs: now_secs(),
                        },
                    };
                    let (next, _) = rotation.step(input);
                    queue.extend(next);
                }

                RotationEffect::CheckOriginalBeforeStop => {
                    let SwapCheck {
                        mut destination,
                        switching,
                        replacement_ready,
                        replacement_current,
                        original_current,
                        still_limited,
                        transcript_advanced,
                        rewritten,
                        agy_changed,
                    } = before.check(
                        active,
                        pending_pty.as_mut(),
                        host_out,
                        router,
                        &evidence,
                        rotation.watermark(),
                        staged.as_ref().filter(|_| !launch_only),
                    )?;
                    // Recovery or a person's input takes priority over trying another
                    // harness. Otherwise retire only this unavailable replacement.
                    let replacement_missing = still_limited
                        && !transcript_advanced
                        && !(switching && replacement_ready && replacement_current);
                    // Either client can print while Vapor looks at it, for example a title or
                    // a line about a helper. Then the look proves nothing, so look again
                    // outside the lock. A client that prints without end gets eight looks.
                    if switching
                        && (!original_current || replacement_missing && replacement_ready)
                        && looks_again < 8
                    {
                        drop(destination);
                        looks_again += 1;
                        let delay = Duration::from_millis(5 * looks_again);
                        if original_current {
                            std::thread::sleep(delay);
                        } else {
                            // A workflow can report again while we draw its last update.
                            // Drain the burst between looks without holding the input lock.
                            active.pump(host_out, false, delay, |_| false)?;
                        }
                        queue.push_front(RotationEffect::CheckOriginalBeforeStop);
                        continue;
                    }
                    if replacement_missing {
                        drop(destination);
                        if switching && let Some(rep) = pending_pty.as_ref() {
                            self.note_miss(rep.account.label.clone(), SwitchMiss::DidNotStart);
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
                        if rewritten && still_limited {
                            self.note_miss(String::new(), SwitchMiss::Changed);
                            delivered = SwitchDelivery::Changed;
                        } else if (transcript_advanced
                            && active.provider != ProviderKind::Antigravity)
                            || (still_limited && agy_changed)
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
                    self.release_after_switch(lease_token);
                }

                RotationEffect::ReleaseTypedReplacement { lease_token } => {
                    // KeepTypedReplacement: do not kill a replacement the user typed into.
                    if pending_pty.take().is_some() {
                        self.keep_conversation_files();
                    }
                    self.release_after_switch(lease_token);
                }

                RotationEffect::CommitInPlaceSwap {
                    new_epoch,
                    new_lease,
                    mut deliver_prompts,
                    banner: _,
                } => {
                    let from_account = active.account.id.clone();
                    if let Some(bundle) = staged.take_if(|_| goes_on) {
                        let dir = &self.config.handoff_dir;
                        let _ =
                            std::fs::remove_file(stage::handoff_json_path(dir, &bundle.handoff_id));
                        let text = recap::go_on(&bundle, evidence.source.action);
                        deliver_prompts.retain_mut(|prompt| {
                            let word_to_go_on = prompt.id.starts_with("continuation:");
                            if word_to_go_on && let Some(text) = &text {
                                prompt.text.clone_from(text);
                            }
                            !word_to_go_on || text.is_some()
                        });
                    }
                    // Keep a second refusal from bouncing back to the picker.
                    // This exclusion belongs to this wrapper only, after commit.
                    if evidence.warning {
                        self.note_limited(&active.account, now_secs());
                    }

                    let mut replacement = pending_pty
                        .take()
                        .ok_or_else(|| "missing replacement PTY during commit".to_string())?;
                    if evidence.anew {
                        replacement.launch_notice = Some(NEW_CONVERSATION);
                    }
                    let waiting = active
                        .keeper
                        .take()
                        .map(|k| k.waiting())
                        .unwrap_or_default();
                    self.attach_replacement(
                        active,
                        replacement,
                        retargeted_at.unwrap_or_else(Instant::now),
                        host_out,
                    )?;
                    if let Some((enters, _)) = &mut active.opening_history {
                        *enters = router.enters();
                    }
                    turn = None;

                    // The previous client gets no more messages. What reached it after the copy
                    // was made is only in its own file.
                    let copy = provider_config_dir(&active.account, ProviderKind::Claude)
                        .zip(evidence.source.path)
                        .and_then(|(profile, own)| {
                            let project = own.parent()?.file_name()?;
                            Some(
                                profile
                                    .join("projects")
                                    .join(project)
                                    .join(own.file_name()?),
                            )
                        });
                    let messages = match evidence.checkpoint {
                        Some(seal) => seal.waiting(evidence.waiting, copy.as_deref()),
                        None => evidence.waiting.to_vec(),
                    };
                    let in_the_handoff: &[_] = if goes_on { &[] } else { evidence.waiting };
                    deliver_prompts.extend(recap::waiting(&messages, in_the_handoff));

                    let mut prompts = deliver_prompts.into_iter().chain(waiting).peekable();
                    // Only a finished turn leaves nothing to type, unless the person wants that.
                    let had_finished = prompts.peek().is_none() && self.config.auto_continue;
                    // The client's own report came while it was hidden, so it won't repeat it.
                    let status = match prompts.peek() {
                        Some(_) => ProgramStatus::Working,
                        None => ProgramStatus::Idle,
                    };
                    emit_osc_force(
                        host_out,
                        status,
                        &format!("Continued on {}", active.account.label),
                        last_osc_status,
                    )?;

                    if let Some(prompt) = prompts.next() {
                        let (typed_at, now) = (evidence.input_at_detection, Instant::now());
                        let mut keep = if prompt.id.starts_with("continuation:") {
                            let kind = keeper::Kind::Handoff;
                            keeper::Keeper::new(kind, &prompt.text, typed_at, now)
                        } else {
                            keeper::Keeper::message(prompt.clone(), typed_at, now)
                        };
                        keep.rest = prompts.collect();
                        let enters = active.enters_written.get();
                        let delivery = active.deliver_prompt(
                            &prompt.text,
                            host_out,
                            &self.config.pace,
                            self.config.answer_status_query,
                            || !router.input_current(evidence.input_at_detection),
                        )?;
                        let entered = active.enters_written.get() != enters;
                        keep.wrote(active.paste_screen.take(), entered, Instant::now());
                        let paid =
                            active.screen.frame_complete() && offers_paid_usage(&active.screen);
                        let limited = matches!(
                            delivery,
                            PromptDelivery::Limited { .. } | PromptDelivery::PaidAfterEnter
                        ) || paid;
                        let stopped = matches!(
                            delivery,
                            PromptDelivery::PersonTook { .. }
                                | PromptDelivery::Paused { .. }
                                | PromptDelivery::Refused(_)
                        );
                        if !stopped && let Some(bundle) = staged.take() {
                            let submission = if limited || !entered {
                                Submission::limited(entered)
                            } else {
                                Submission::Submitted
                            };
                            delivered = SwitchDelivery::Handoff {
                                bundle: Box::new(bundle),
                                submission,
                            };
                        }
                        if stopped {
                            if keep.stopped(delivery, active, Instant::now())
                                == keeper::Update::Notice
                            {
                                active.reported = None;
                            }
                        } else {
                            if limited
                                && let Some(blocked) = delivery.blocked(&active.account.label, paid)
                            {
                                active.reported = None;
                                active.blocked_handoff = Some(blocked);
                            }
                            active.keeper = Some(Box::new(keep));
                        }
                        if stopped && let Some(bundle) = &staged {
                            let dir = &self.config.handoff_dir;
                            let path = stage::handoff_json_path(dir, &bundle.handoff_id);
                            writeln!(
                                host_out,
                                "\r\n[vapor] Resume from the handoff file at {}\r",
                                path.to_string_lossy().escape_debug()
                            )
                            .and_then(|()| active.paint_screen(host_out))
                            .map_err(|e| format!("failed to show the saved handoff: {e}"))?;
                        }
                    }

                    // The painted screen has no colours, and the host may have been
                    // resized while the replacement started. Take the host's size as it
                    // is now and have the client draw every row over it itself.
                    let previous_size = self.size.get();
                    if let Some(size) = self.size_source.as_ref().and_then(|source| source()) {
                        self.size.set(size);
                    }
                    // A synthetic resize invalidates the only visible echo
                    // on a client that won't repaint until the next key.
                    if self.size.get() != previous_size
                        || (active.keeper.is_none()
                            && !matches!(
                                delivered,
                                SwitchDelivery::Handoff {
                                    submission: Submission::BeforeEnter
                                        | Submission::LimitedAfterEnter,
                                    ..
                                }
                            ))
                    {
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
                    if had_finished {
                        self.nothing_was_cut_off();
                    }
                    // After the handoff, never before: the daemon hears of the switch, and
                    // then which conversation the next client runs.
                    self.registers(&active.account, active.native_id.as_deref());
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
        before_lease.limited_models = limited_models;
        // The limit stands, so the session waits for its next try as after any other walk.
        if matches!(delivered, SwitchDelivery::Changed) {
            outcome = WalkOutcome::Exhausted;
        }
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
        let profile = claude::login_folder(account);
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
        req: AcquireLeaseRequest,
        replacement: Option<(&AccountId, &mut availability::Snapshot, bool)>,
    ) -> Result<Option<vapor_proto::Lease>, String> {
        self.acquire_while(req, replacement, || true)
    }

    /// `replacement` names the login that the session leaves, and says whether it may use what
    /// is kept for missions.
    fn acquire_while(
        &self,
        mut req: AcquireLeaseRequest,
        replacement: Option<(&AccountId, &mut availability::Snapshot, bool)>,
        current: impl Fn() -> bool,
    ) -> Result<Option<vapor_proto::Lease>, String> {
        // The pool keeps the requested tier across clients. A switch can also
        // bring us back to the client that will run the picked model.
        let picked = self.picked();
        if let Some(started) = &picked {
            use vapor_proto::home::Family;
            req.tier = match started.family {
                Family::Fable | Family::Astra | Family::Carbon => ModelTier::Frontier,
                Family::Opus | Family::Sol | Family::Neon | Family::AntigravityOpus => {
                    ModelTier::Standard
                }
                Family::Sonnet | Family::Terra | Family::Helium | Family::AntigravitySonnet => {
                    ModelTier::Hydrogen
                }
                // OpenCode runs outside the pool.
                Family::Kimi
                | Family::DeepSeek
                | Family::Glm
                | Family::Mistral
                | Family::OpenRouter
                | Family::Local => {
                    return Ok(None);
                }
            };
            req.allow_model_fallback = false;
        }
        let mut launch = availability::Snapshot::default();
        let (leaves, before, use_reserve) = match replacement {
            Some((own, before, use_reserve)) => (Some(own), before, use_reserve),
            None => (None, &mut launch, false),
        };
        let initial = leaves.is_none();
        // A session that opens again starts on its own login while that has room, else on
        // another one of its client. When none has room, it opens at the limit, again on its
        // own login first, and goes on as every session does at one. All Antigravity
        // sessions of a Mac share one login.
        let opens = self.starts_from().filter(|_| initial);
        // The person chose the login for this start, so it starts there or not at all.
        let only = self.only_login().filter(|_| initial);
        req.allow_cross_provider &= opens.is_none() && only.is_none();
        let own_login = only.clone().or_else(|| {
            let opens = opens.as_ref().map(|resume| resume.account.clone());
            let opens = opens.filter(|_| self.config.provider != ProviderKind::Antigravity);
            opens.or_else(|| self.first_login().filter(|_| initial))
        });
        let comes_from = if initial { self.comes_from() } else { None };
        let (mut own, mut at_limit) = (own_login.clone(), false);
        // How many sessions worked on the login that a move goes to when it looked, and the
        // login that the pool refused last.
        let (mut at_work, mut refused) = (0, None);
        // Before a session leaves its client, the daemon reads the full logins of that client
        // once more. One of them can have got room early.
        let mut reads_again = !initial;
        let mut checked: Vec<AccountId> = Vec::new();
        let lists = self.lists();
        let tried = req.exclude_accounts.clone();
        // A login billed per token takes a session only when somebody named it: the person, the
        // mission of a worker, or the conversation that opens again.
        let named = opens.is_some() || only.is_some() || self.config.worker;
        let crosses = req.allow_cross_provider || self.config.worker;
        // Who starts a session has no other login where only that one is signed in, or where the
        // others are of a client that the start can't use.
        let count = |other: &AccountRecord| {
            (crosses || other.provider == self.config.provider)
                && (named || !initial || other.readiness != AccountReadiness::SignedOut)
        };
        let not_for_it = |now: &availability::Snapshot, login: &AccountRecord| {
            let own = own_login.as_ref() == Some(&login.id);
            if own && named {
                return opens.is_some() && self.leaves_paid(now, login, &tried, &lists);
            }
            let less = || {
                self.runs_less_on(login, &lists)
                    || opens.is_some() && self.opens_with_less_on(login, &lists, now)
            };
            now.person_only(&self.config, login, count) || !own && less()
        };
        loop {
            if !current() {
                return Ok(None);
            }
            self.sample_for_lease(&req, initial, before)?;
            if !current() {
                return Ok(None);
            }
            let mut request = req.clone();
            if let Some(leaves) = leaves {
                let mut question =
                    self.question(leaves, req.provider, before, req.has_queued_images);
                let tried = &req.exclude_accounts;
                // The switch leaves its own login in only for a new conversation.
                let anew = !tried.contains(leaves);
                if anew {
                    question = question.anew();
                }
                let answer = question.answer(|id| tried.contains(id), use_reserve);
                before.out.clone_from(tried);
                let waits = question.waits_for_claim(&answer).is_some();
                let to = match answer.step {
                    order::Step::Move(to) => to,
                    order::Step::Stay if anew => leaves.clone(),
                    order::Step::Claim(login)
                        if !waits && self.claim_free_reset(&login, before) =>
                    {
                        continue;
                    }
                    _ => return Ok(None),
                };
                let row = before.accounts.iter().find(|login| login.id == to);
                request.allow_cross_provider = row.is_some_and(|l| l.provider != req.provider);
                at_work = row.map_or(0, |l| vapor_providers::at_limit::Notes::of(l).at_work);
                // Another session can have been faster. When none was, the pool knows more about
                // this login, and the list goes on without it.
                if refused == Some((to.clone(), at_work)) {
                    req.exclude_accounts.push(to);
                    continue;
                }
                before.out.push(to.clone());
                own = Some(to);
            } else {
                let unfit = before.accounts.iter().filter(|l| not_for_it(before, l));
                let unfit = unfit.map(|login| login.id.clone());
                request.exclude_accounts.extend(unfit);
                let mut logins = before.accounts.iter();
                let from = logins.find(|login| Some(&login.id) == comes_from.as_ref());
                let apart = availability::apart(&before.accounts, from, &self.config).cloned();
                request.exclude_accounts.extend(apart);
            }
            // The lease has to be for this login.
            if let Some(own) = &own {
                let reads = request.allow_cross_provider && std::mem::take(&mut reads_again);
                let host = &self.config.host_id;
                let others = before.accounts.iter().filter(|login| {
                    let full = !ranking::is_account_eligible(login, host, &[], false, before.at);
                    login.id != *own && !(reads && full && login.provider == req.provider)
                });
                let others = others.map(|login| login.id.clone());
                let others = others.filter(|id| !req.exclude_accounts.contains(id));
                request.exclude_accounts.extend(others);
            }
            let excluded = request.exclude_accounts.clone();
            let lease = if at_limit {
                self.acquire_at_limit(request, &before.accounts)?
            } else if initial {
                self.acquire_provider_default(request, &before.accounts, &current)?
            } else {
                (self.transport).acquire_next(request, use_reserve, at_work)?
            };
            let Some(lease) = lease else {
                if only.is_some() {
                    return Ok(None);
                }
                if !initial {
                    refused = own.take().map(|login| (login, at_work));
                    continue;
                }
                if own.take().is_some() && before.allows_switch(&self.config, false) {
                    continue;
                }
                if at_limit || opens.is_none() {
                    return Ok(None);
                }
                (own, at_limit) = (own_login.clone(), true);
                continue;
            };
            if !current() {
                self.transport.release_lease(lease.token)?;
                return Ok(None);
            }
            // A login can join after the list was read, and the daemon has just read one that
            // nobody had read before. That of a worker is looked at again in any case.
            let unfit = || {
                let is_it = |login: &&AccountRecord| login.id == lease.account_id;
                let row = before.accounts.iter().find(is_it);
                let joined = !before.accounts.is_empty() && row.is_none();
                if !(joined || self.config.worker || row.is_some_and(ranking::unread)) {
                    return false;
                }
                before.again(self.transport.as_ref()).map_or(true, |now| {
                    let login = now.accounts.iter().find(is_it);
                    login.is_some_and(|login| not_for_it(&now, login))
                })
            };
            // A new login can win between listing accounts and taking the lease.
            // Exclude it and try again, unless the pool ignored an exclusion.
            let another = own.as_ref().is_some_and(|own| own != &lease.account_id);
            if another || unfit() {
                self.transport.release_lease(lease.token)?;
                if excluded.contains(&lease.account_id) {
                    return Ok(None);
                }
                // A move looks at one that has just joined when it asks again.
                if initial || !another {
                    req.exclude_accounts.push(lease.account_id);
                }
                continue;
            }
            // An older daemon can return a smaller lease. Do not stage a
            // handoff or start the picked model against the wrong count.
            if picked.is_some() && lease.provider == self.config.provider && lease.tier != req.tier
            {
                self.transport.release_lease(lease.token)?;
                return Ok(None);
            }
            if lease.provider != ProviderKind::Claude {
                return Ok(Some(lease));
            }
            if checked.contains(&lease.account_id) {
                let _ = self.transport.release_lease(lease.token);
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

    /// A login without room, for a session that opens again. It has to come back one day, and
    /// it has to offer the session's model.
    fn acquire_at_limit(
        &self,
        mut req: AcquireLeaseRequest,
        accounts: &[AccountRecord],
    ) -> Result<Option<vapor_proto::Lease>, String> {
        let (picked, lists) = (self.picked(), self.lists());
        let useless = accounts.iter().filter(|login| {
            vapor_providers::interrupted::account_held(login)
                || (picked.as_ref())
                    .is_some_and(|started| lists.offer(&login.id, started.family).is_none())
        });
        let useless = useless.map(|login| login.id.clone());
        req.exclude_accounts.extend(useless);
        self.transport.acquire_at_limit(req)
    }

    /// For a start. Try the chosen release and level first, then the logins that offer less.
    fn acquire_provider_default(
        &self,
        req: AcquireLeaseRequest,
        accounts: &[AccountRecord],
        current: &impl Fn() -> bool,
    ) -> Result<Option<vapor_proto::Lease>, String> {
        let acquire = |request| {
            if current() {
                self.transport.acquire_lease(request)
            } else {
                Ok(None)
            }
        };
        let Some(started) = self.picked() else {
            return self.acquire_with_room(req, accounts, acquire);
        };
        // Use the same family meters as the picker. A limit on another family
        // leaves this model available. A different client picks its own model.
        let logins = accounts.iter().filter(|a| {
            a.provider == self.config.provider && !req.exclude_accounts.contains(&a.id)
        });
        let lists = self.lists();
        let mut groups = lists.takes(logins.clone(), &started, now_secs());
        if let Some(kept) = self.kept.borrow().get(&self.config.provider) {
            groups.sort_by_key(|group| !kept.fits(&group[0], &lists, &started));
        }
        if req.allow_cross_provider {
            groups.push(Vec::new());
        }
        for group in groups {
            let mut only = req.clone();
            only.allow_cross_provider &= group.is_empty();
            let others = logins.clone().filter(|a| !group.contains(&a.id));
            only.exclude_accounts.extend(others.map(|a| a.id.clone()));
            let lease = match self.acquire_with_room(only.clone(), accounts, acquire)? {
                Some(lease) => Some(lease),
                // Antigravity's third-party Claude models use an independent `3p` quota pool.
                // When Gemini is meter-limited (`METER_LIMIT`), `lists.takes` has already
                // verified that the logins in `group` have `3p` room and are not held or signed
                // out, so fall back to `acquire_at_limit` for those logins.
                None if started.family.is_antigravity_third_party()
                    && !group.is_empty()
                    && current() =>
                {
                    self.transport.acquire_at_limit(only)?
                }
                None => None,
            };
            if let Some(lease) = lease {
                // A stale pool can offer a login we have already left.
                if req.exclude_accounts.contains(&lease.account_id)
                    || (lease.provider == self.config.provider
                        && !group.contains(&lease.account_id))
                {
                    self.transport.release_lease(lease.token)?;
                    return Ok(None);
                }
                return Ok(Some(lease));
            }
        }
        Ok(None)
    }

    fn acquire_with_room(
        &self,
        mut req: AcquireLeaseRequest,
        accounts: &[AccountRecord],
        acquire: impl Fn(AcquireLeaseRequest) -> Result<Option<vapor_proto::Lease>, String>,
    ) -> Result<Option<vapor_proto::Lease>, String> {
        use vapor_providers::claude_usage::{account_limit, model_limit};

        // The logins of a picked Claude model were chosen by its own meters.
        if self.config.provider == ProviderKind::Claude && self.picked().is_some() {
            return acquire(req);
        }

        let now = now_secs();
        // A Claude login whose all-model meter is full cannot take the session, whatever
        // the command line says. When the session leaves the choice of model to the client
        // (resuming a conversation by id, or falling back cross-provider to Claude), a login
        // whose model meter is full is tried only after the others.
        if req.provider == ProviderKind::Claude || req.allow_cross_provider {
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
                if let Some(lease) = acquire(preferred)? {
                    return Ok(Some(lease));
                }
            }
        }
        acquire(req)
    }

    fn spawn_for_lease(
        &self,
        lease: &vapor_proto::Lease,
        initial: bool,
    ) -> Result<LivePty, String> {
        let account = self.find_account(&lease.account_id)?;
        if initial && let Some(item) = &self.restore {
            crate::rex::recovery::verify_account(item, &self.find_account(&item.account)?)?;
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
                for placement in placement.iter().rev() {
                    if let Some(kept) = placement_kept(placement, SystemTime::now()) {
                        self.record_left(&lease.account_id, lease.provider, kept);
                    }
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
        let (mut spec, review_route, launch_notice) =
            self.build_spawn_spec_with_hook(&account, initial)?;
        mark_session_lines(&mut spec, self.inbox.is_some());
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
            .map(|profile| claude::conversation_ids(&profile, &spec.cwd));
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
                && let Ok(policy) = ready.recv_timeout(self.config.pace.launch_word)
                && self.config.auto_continue
                // Still on the launch worker, before the first terminal exists.
                && self.config.settings.as_ref().is_none_or(|(reader, _)| {
                    reader.request().blocking_recv().is_ok_and(|(current, _)| current.continue_turns)
                })
            {
                self.approval_control.if_current(policy, || {
                    let prompt = CONTINUE_PROMPT;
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
        let mut pty = LivePty::spawn(&spec, account, lease.provider, self.size.get(), identity)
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
        pty.settings = self
            .config
            .settings
            .as_ref()
            .map(|(reader, _)| reader.clone());
        pty.limit_background_grace = self.config.pace.limit_background_grace;
        pty.known_conversations = known;
        pty.resumed = resumed;
        pty.forks = forks;
        pty.review_route = review_route;
        pty.launch_notice = launch_notice.or(pty.launch_notice.filter(|_| initial));
        pty.adds = self.launched(pty.provider, &spec.argv);
        // The client's own answer for who is signed in, beside the profile's record. A
        // profile named by no folder is the client's default, which `CLAUDE_CONFIG_DIR`
        // would move, so the client is not asked about it.
        pty.login_lookup = (resumes && pty.copier.enabled()).then(|| LoginLookup {
            file: file_login,
            client: claude::login_folder(&pty.account).map(|profile| {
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
        Ok(pty)
    }

    /// Takes back what a stopped launch the session passed over was left, and records the
    /// copy Vapor had its client make, if any.
    fn take_back_passed_over(&self, rep: &mut LivePty) {
        for left in rep.take_back(SystemTime::now()) {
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

    fn accounts_for_launch(&self) -> Result<Vec<AccountRecord>, String> {
        match self.launch_accounts.borrow().as_ref() {
            Some(accounts) => Ok(accounts.clone()),
            None => self.transport.list_accounts(),
        }
    }

    fn find_account(&self, id: &AccountId) -> Result<AccountRecord, String> {
        let accounts = self.accounts_for_launch()?;
        accounts
            .into_iter()
            .find(|a| &a.id == id)
            .ok_or_else(|| format!("harness `{}` not found in the pool", id.0))
    }

    /// Puts the conversation to resume where the leased login's client looks for it. It
    /// was last written under the login it ran on, which may not be the one leased now.
    fn place_resumed_conversation(
        &self,
        resume: &ResumeConversation,
        leased: &AccountRecord,
    ) -> Result<(), String> {
        let client = leased.provider;
        // All Antigravity logins of a Mac use one folder.
        if client == ProviderKind::Antigravity {
            return Ok(());
        }
        let had = self.find_account(&resume.account).ok();
        if had.as_ref().is_some_and(|had| had.provider != client) {
            return Err("Only the client that held a conversation can resume it.".into());
        }
        let profile = |account: &AccountRecord| {
            provider_config_dir(account, client)
                .ok_or_else(|| format!("Cannot locate the profile of `{}`", account.id.0))
        };
        let target = profile(leased)?;
        // A login removed from the pool since leaves its copy, if any, where it was.
        let source = had.map_or_else(|| Ok(target.clone()), |had| profile(&had))?;
        let (id, now) = (&resume.id, now_secs());
        let folder = self.folder.borrow();
        let project = claude::project_of(&source, id, &folder);
        let mut placed = if client == ProviderKind::Codex {
            codex::place_conversation(&source, &target, id, now)?
        } else {
            vec![claude::place_conversation(
                &source, &target, &project, id, now,
            )?]
        };
        placed.retain(|placement| placement.wrote.is_some());
        self.placed.borrow_mut().append(&mut placed);
        if client == ProviderKind::Codex {
            return Ok(());
        }
        let carry = ConversationCarry {
            source,
            target,
            source_id: resume.id.clone(),
            target_id: resume.id.clone(),
        };
        self.pending_carries
            .borrow_mut()
            .extend(carry.stage(&folder));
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
            active.find_copy(now, self.config.pace.copy_watch_every)
        else {
            return false;
        };
        if follows && let Some(copy) = &copy {
            let own = ResumeConversation {
                id: original.clone(),
                account: active.account.id.clone(),
            };
            let remote = self
                .holder_of(ProviderKind::Claude, &original)
                .filter(|holder| holder.account != active.account.id);
            for resume in std::iter::once(own).chain(remote) {
                if let Some(carry) = self
                    .conversation_carry(&resume, &active.account, copy)
                    .and_then(|carry| carry.stage(&active.cwd))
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

    /// The login of `client` with the newest copy of conversation `id`, if any has one.
    fn holder_of(&self, client: ProviderKind, id: &str) -> Option<ResumeConversation> {
        self.accounts_for_launch()
            .ok()?
            .into_iter()
            .filter(|account| account.provider == client)
            .filter_map(|account| {
                let profile = provider_config_dir(&account, client)?;
                let written = if client == ProviderKind::Codex {
                    codex::last_written(&profile, id)?
                } else {
                    let found = claude::find_conversation_anywhere(&[profile], id)?;
                    (String::new(), found.modified)
                };
                Some((written, account.id))
            })
            .max_by(|(a, _), (b, _)| a.cmp(b))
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

    /// Read alongside the login lookup. A client can keep its own reviewer
    /// until it exits. When the reply is late, keep review in the terminal.
    fn check_replacement_settings(&self) {
        self.replacement_settings.set(
            self.config
                .settings
                .as_ref()
                .map(|(reader, _)| reader.request()),
        );
    }

    fn native_review_for_launch(&self, initial: bool) -> bool {
        if initial || self.config.settings.is_none() {
            return self.config.defaults_to_auto_review();
        }
        self.replacement_settings.take().is_some_and(|mut reply| {
            self.config.native_auto_review
                && self.approval_control.current().enabled
                && reply
                    .try_recv()
                    .is_ok_and(|(current, _)| current.approvals.mode == ApprovalMode::Auto)
        })
    }

    fn build_spawn_spec_with_hook(
        &self,
        account: &AccountRecord,
        include_initial_prompt: bool,
    ) -> Result<(SpawnSpec, ReviewRoute, Option<&'static str>), String> {
        let adapter = adapter_for(account.provider);
        // The session's own options are for the client it was opened with. Another
        // provider's client takes the conversation from the handoff, not from them.
        let foreign = account.provider != self.config.provider;
        let mut extra = if foreign {
            Vec::new()
        } else if !include_initial_prompt {
            replacement_cli_args(account.provider, &self.config.extra_args)
                .ok_or("Cannot separate Codex options from the prompt. Use -- before the prompt.")?
        } else {
            self.config.extra_args.clone()
        };
        let owned_auto_review = self.native_review_for_launch(include_initial_prompt)
            && vapor_providers::mode::left_open(account.provider, &extra);
        self.placed.borrow_mut().clear();
        self.pending_carries.borrow_mut().clear();
        // A later launch gets the conversation from the switch. What Claude resumes without
        // a restore is placed below, where its options are complete.
        let restoring = include_initial_prompt && self.restore.is_some();
        if include_initial_prompt
            && (restoring || account.provider != ProviderKind::Claude)
            && let Some(mut resume) = self.opens()
        {
            let had = self.find_account(&resume.account);
            let had = had.unwrap_or_else(|_| account.clone());
            // Up to 0.7.85 Vapor saved the ID that the conversation had before Claude Code
            // copied it for this login. Of several copies, another pane can have one, and two
            // clients never write to one conversation.
            if had.provider == ProviderKind::Claude
                && let Some(profile) = provider_config_dir(&had, had.provider)
                && let [copy] = &claude::copied_for_login(&profile, &resume.id)[..]
            {
                resume.id = copy.clone();
            }
            // Say so here: a client given an unknown id can start a new conversation.
            if !restoring && verified_conversation(&self.config, &had, &resume).is_none() {
                return Err(format!(
                    "This harness has no saved conversation {}, so nothing was started.",
                    resume.id
                ));
            }
            if had.id != account.id {
                self.place_resumed_conversation(&resume, account)?;
            }
            extra.extend(open_command(account.provider, &resume.id));
        }
        // Codex looks for the conversation that the person named only in its own login.
        if include_initial_prompt
            && account.provider == ProviderKind::Codex
            && let Some(named) = self.named.borrow().as_ref()
        {
            self.place_resumed_conversation(named, account)?;
        }
        // A restore or task reopen carries saved arguments. Only a fresh command
        // can override a choice made later inside the conversation.
        let typed = if include_initial_prompt && self.restore.is_none() && !foreign {
            &self.config.extra_args[self.config.saved_args..]
        } else {
            &[]
        };
        let lists = self.lists();
        self.take_along(account, &lists);
        let kept = self.kept.borrow().get(&account.provider).cloned();
        let kept = kept.map(|kept| kept.unless_set_by(account.provider, typed));
        // At home the login has to have the model that the person chose. Elsewhere the strongest
        // one stands in for it.
        let picked = self.picked().filter(|_| self.home() == account.provider);
        if !foreign && let Some(started) = &picked {
            // The meters and offers can change after the lease. A session that opens again
            // opens at a limit too.
            let opens_again = include_initial_prompt && self.starts_from().is_some();
            if !opens_again && model_cache::room(account, started.family, now_secs()) != Room::Ready
            {
                return Err(format!(
                    "This login has no room for {}. Try another login.",
                    started.family.name()
                ));
            }
            if lists.offer(&account.id, started.family).is_none() {
                return Err("This harness doesn't offer the session's model.".into());
            }
        }
        if let Some(kept) = &kept {
            kept.apply(account.provider, &mut extra);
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
        let next = self.next_conversation.take();
        let as_typed = next == NextConversation::AsNamed && !foreign;
        match account.provider {
            _ if as_typed => {}
            ProviderKind::Claude => claude::without_conversation(&mut extra),
            ProviderKind::Codex => codex::without_folder(&mut extra),
            ProviderKind::Antigravity => {}
        }
        if let NextConversation::Running(running) = &next {
            if account.provider == ProviderKind::Codex {
                self.place_resumed_conversation(running, account)?;
            }
            extra.extend(open_command(account.provider, &running.id));
        }
        // A session opened to resume a conversation resumes it on every launch of its own
        // client, as one whose command line names it does.
        if let Some(resume) = &self.config.resume
            && next != NextConversation::New
            && !foreign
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
                self.copied.borrow().is_some()
                    || self.holder_of(ProviderKind::Claude, fork).is_some()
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
                    if let Some(resume) = self.holder_of(ProviderKind::Claude, &source) {
                        self.place_resumed_conversation(&resume, account)?;
                        // The fork, under its new id, gets the source's agents and kept
                        // tool outputs.
                        if let Some(carry) = self.conversation_carry(&resume, account, &id) {
                            self.pending_carries
                                .borrow_mut()
                                .extend(carry.stage(&self.folder.borrow()));
                        }
                    }
                }
            }
        }
        if !restoring
            && (account.provider == ProviderKind::Claude || self.config.resume.is_some())
            && let Some((_, named)) = claude::resumed_conversation(&extra)
        {
            // A conversation resumed by id resumes on whichever harness is leased, and
            // after the client copied it to another account, resumes the copy. The first
            // launch of a session opened to resume one takes it from the harness it names.
            let copied = match next {
                NextConversation::Running(running) => Some(running),
                _ => self.copied.borrow().clone(),
            };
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
                None => self.holder_of(ProviderKind::Claude, &named).or(opened),
            };
            if let Some(resume) = resume {
                self.place_resumed_conversation(&resume, account)?;
            }
        }
        let start = mode::Start {
            kind: account.provider,
            own: !foreign,
            typed,
            named: Mode::of(self.config.provider, &self.config.extra_args),
            reviewed: owned_auto_review,
        };
        let mut held = self.held.borrow_mut();
        let permissions = held.settle(&start, &mut extra);
        let (cwd, answers) = (&self.config.cwd, self.config.auto_approve_folder);
        held.open_folders(account.provider, cwd, &mut extra);
        // The person sees what a client asks that they start themself.
        let left_out = account.provider == ProviderKind::Claude
            && typed.is_empty()
            && held.only_agreed(account, cwd, answers, &mut extra);
        drop(held);
        let model = self
            .config
            .model
            .as_deref()
            .filter(|_| !foreign && kept.as_ref().is_none_or(|kept| kept.model().is_none()));
        // Nobody sees what a later client asks at its start, or one that opens by itself.
        if account.provider == ProviderKind::Codex
            && (!include_initial_prompt || self.opens().is_some())
            && let Some(profile) = provider_config_dir(account, account.provider)
            && let Some(setting) = codex::declines_newer_models(&profile)
        {
            extra.splice(0..0, setting);
        }
        let typed_in = &self.config.cwd;
        let mut folder = self.folder.borrow().clone();
        if as_typed {
            folder.clone_from(typed_in);
        }
        // Claude Code finds a conversation only from the folder to which it belongs.
        if account.provider == ProviderKind::Claude
            && let Some((_, id)) = claude::resumed_conversation(&extra)
            && let Some(profile) = provider_config_dir(account, account.provider)
        {
            folder = claude::folder_of(&profile, &id, &folder).unwrap_or(folder);
        }
        if folder != *typed_in {
            whole_paths(&mut extra, typed_in, &folder);
        }
        let mut spec = adapter.build_spawn_spec(account, &folder, model, &extra)?;
        if self.config.mission && account.provider == ProviderKind::Claude {
            // After a turn Claude Code asks its model what the person could type next. In a mission
            // that only costs. The person's own setting stays as it is.
            let off = ("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION", "false");
            spec.env.push((off.0.into(), off.1.into()));
        }
        self.folder.replace(folder);
        // Every client of the session gets it, the first and each one after a switch.
        let home = spec
            .env
            .iter()
            .rev()
            .find(|(k, _)| k == "HOME")
            .map(|(_, v)| std::ffi::OsString::from(v))
            .or_else(|| std::env::var_os("HOME"))
            .filter(|h| !h.is_empty());
        renderer::keep(&mut spec, account.provider, self.fullscreen.get());
        wish::asks_first(&mut spec, account.provider, self.goes_on.get());
        // The primer looks at the settings that this brings up to date.
        vapor_providers::sharing::apply(account, &mut spec);
        if self.config.primer {
            vapor_providers::primer::apply(
                account.provider,
                &mut spec,
                home.as_deref().map(Path::new),
            );
        }
        // Choose one reviewer for this child. A reconnect can affect the next
        // launch, but a prompt the installed hook deferred stays with the person.
        let mut review_route = if owned_auto_review
            && account.provider != ProviderKind::Codex
            && self.judge.is_none()
            && self.spawn_customizer.is_none()
        {
            reviewer(account.provider, self.approval_control.hook_route())
        } else {
            ReviewRoute::Terminal
        };
        // The daemon's hook sees the task record, which can omit the picked
        // model or name a previous client. Keep stricter reviews in this wrapper.
        if review_route == ReviewRoute::Native
            && (model_oversight(model_argument(&spec.argv)) == OversightLevel::Elevated
                || !std::env::current_exe().is_ok_and(|vapor_exe| {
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
                }))
        {
            review_route = ReviewRoute::Terminal;
        }
        let mut spec = match &self.spawn_customizer {
            Some(customizer) => customizer(account, spec),
            None => spec,
        };
        let launch_notice = if account.provider == ProviderKind::Codex {
            // The provider is a dependency here, so its own cfg(test) doesn't apply.
            // Exercise the missing-client fallback unless the test supplied a stand-in.
            #[cfg(test)]
            if spec.program == "codex" {
                spec.program = "/dev/null/codex".into();
            }
            vapor_providers::codex_options::session(&mut spec, &extra, permissions)?
        } else {
            left_out.then_some(mode::LEFT_OUT)
        };
        Ok((spec, review_route, launch_notice))
    }
}

/// Who reviews what a client asks when its connection offers `route`. Antigravity draws its menu
/// also after a yes of a hook, so its wrapper reviews that menu, as it does for Codex.
fn reviewer(kind: ProviderKind, route: ReviewRoute) -> ReviewRoute {
    match (kind, route) {
        (ProviderKind::Antigravity, ReviewRoute::Native) => ReviewRoute::Terminal,
        (_, route) => route,
    }
}

/// The folder in which a session goes on. `/cd` and a worktree change it while a client runs.
fn works_in(
    active: &LivePty,
    running: Option<&ResumeConversation>,
    file: Option<&Path>,
) -> Option<String> {
    let its_own = || match active.provider {
        ProviderKind::Claude => {
            let profile = provider_config_dir(&active.account, active.provider)?;
            let pid = active.child.process_id();
            let client = pid.and_then(|pid| ClaudeSession::of(&profile, pid, active.started_at));
            let at = client.map(|client| client.folder);
            let at = at.filter(|at| !at.is_empty());
            claude::folder_of(&profile, &running?.id, at.as_ref().unwrap_or(&active.cwd))
        }
        ProviderKind::Codex => codex::folder_of(file?),
        ProviderKind::Antigravity => None,
    };
    let folders = [its_own(), Some(active.cwd.clone())];
    let mut folders = folders.into_iter().flatten();
    folders.find(|folder| Path::new(folder).is_dir())
}

/// Gives the paths in `args` that somebody typed in `from` in full, for a client that starts in
/// `to`.
fn whole_paths(args: &mut [String], from: &str, to: &str) {
    for arg in args {
        let value = arg.find('=').filter(|_| arg.starts_with("--"));
        let (option, path) = arg.split_at(value.map_or(0, |at| at + 1));
        let there = Path::new(from).join(path);
        // The name of a model or a session can be the name of a folder too.
        if path.contains(['/', '.']) && there.exists() && !Path::new(to).join(path).exists() {
            *arg = format!("{option}{}", there.display());
        }
    }
}

/// Drops one-shot CLI initial prompts, Codex `resume`/`fork` subcommand targets, and what
/// makes Claude Code look for a conversation from `extra_args` on replacement launches so a
/// rotated client opens at an empty prompt and takes Vapor's staged handoff instead of
/// replaying the first turn's prompt, asking which conversation to open, or failing to
/// resume another profile's conversation ID.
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
        if provider == ProviderKind::Claude {
            i += 1;
            // Any other word is the first prompt, which would start the task again.
            if !arg.starts_with('-') {
                continue;
            }
            let words = args[i..].iter().take_while(|a| !a.starts_with('-')).count();
            // Each would open another conversation on the next login, or stop there. Only
            // an ID names the same one everywhere.
            let (name, value) = match arg.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (arg.as_str(), args[i..i + words].first().map(String::as_str)),
            };
            if matches!(name, "-c" | "--continue") {
                continue;
            }
            if matches!(name, "--from-pr" | "--teleport")
                || matches!(name, "-r" | "--resume")
                    && !value.is_some_and(claude::is_conversation_id)
            {
                i += if arg.contains('=') { 0 } else { words.min(1) };
                continue;
            }
            out.push(arg.clone());
            let taken = match arg.as_str() {
                "--add-dir" | "--allowedTools" | "--allowed-tools" | "--betas"
                | "--disallowedTools" | "--disallowed-tools" | "--file" | "--mcp-config"
                | "--tools" => words,
                "--allow-account-switch"
                | "--allow-dangerously-skip-permissions"
                | "--ax-screen-reader"
                | "--bare"
                | "--brief"
                | "--chrome"
                | "--dangerously-skip-permissions"
                | "--disable-slash-commands"
                | "--exclude-dynamic-system-prompt-sections"
                | "--fork-session"
                | "--ide"
                | "--no-chrome"
                | "--restricted"
                | "--safe-mode"
                | "--strict-mcp-config"
                | "--verbose" => 0,
                // `--option=value` already holds its value. An option this list
                // does not know keeps one word, so its value is never lost.
                name if name.contains('=') => 0,
                _ => words.min(1),
            };
            out.extend_from_slice(&args[i..i + taken]);
            i += taken;
            continue;
        }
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
            if codex::takes_value(arg) {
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
    // Without a named conversation there is nothing to fork.
    if provider == ProviderKind::Claude && claude::forked_conversation(&out).is_none() {
        out.retain(|arg| arg != "--fork-session");
    }
    Some(out)
}

/// What the session loop reads off a client's screen each time it changes.
#[derive(Clone)]
struct ScreenView {
    classification: ScreenClassification,
    /// The folder question the client is waiting on, read structurally.
    folder_question: Option<FolderQuestion>,
    /// A choice panel can leave an editor visible beneath it or in another pane.
    dialog: Option<vapor_vt::ClientDialog>,
    working_question: bool,
    /// Only the person can accept the proposed model.
    model_change: bool,
    /// Codex's yearly recap card. Escape closes it and changes nothing else.
    recap_card: bool,
    /// The request for permission the client is waiting on, read structurally.
    approval: Option<ApprovalRequest>,
    /// The screen shows only a part of that request. The rest is from a look at all of it.
    remembered: bool,
    /// Claude Code's question about a conversation another account started.
    account_copy: Option<AccountCopyQuestion>,
    /// The client waits at a menu or a form that no reader above can name.
    menu: bool,
    at_empty_prompt: bool,
    /// Active turn in progress with an empty focused composer (for `/btw` / urgent delivery).
    at_empty_working_composer: bool,
    working_session: Option<String>,
    /// The permission mode that the client names below its prompt.
    mode: Option<Mode>,
}

impl Default for ScreenView {
    fn default() -> Self {
        Self {
            classification: ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown),
            folder_question: None,
            dialog: None,
            working_question: false,
            model_change: false,
            recap_card: false,
            approval: None,
            remembered: false,
            account_copy: None,
            menu: false,
            at_empty_prompt: false,
            working_session: None,
            at_empty_working_composer: false,
            mode: None,
        }
    }
}

impl ScreenView {
    // A permission review can keep the session working while the menu
    // disappears for one frame. Wait until the client confirms progress.
    fn inbox_open(&self, tracker: &StatusTracker, approver: &Approver) -> bool {
        !approver.menu_pending()
            && self.dialog.is_none()
            && self.folder_question.is_none()
            && self.account_copy.is_none()
            && self.approval.is_none()
            && osc_status_for_screen(self.classification) != Some(ProgramStatus::Blocked)
            && tracker.hold_kind().is_none()
    }

    fn person_question(&self) -> bool {
        self.dialog == Some(vapor_vt::ClientDialog::Question)
    }

    /// Whether the client asks something in place of its editor. Codex can also keep a question
    /// above its editor, and then a digit is text.
    fn asks(&self) -> bool {
        let claude = matches!(self.classification, ScreenClassification::ClaudeCode(_));
        let menu = self.approval.as_ref();
        menu.is_some_and(|menu| menu.shortcut.is_none())
            || self.folder_question.is_some()
            || self.account_copy.is_some()
            || self.model_change
            || self.menu
            || (claude && self.person_question())
    }

    /// Even a queued frame can contain the first bytes of a question.
    /// Start tracking before supervision. Only confirmed progress or
    /// leaving this client clears the input boundary.
    fn track_menu_input(&self, approver: &mut Approver, generation: u64) {
        if self.folder_question.is_some()
            || self.account_copy.is_some()
            || self.approval.is_some()
            || !(self.at_empty_prompt || at_work(self.classification))
        {
            // A queued read can defer judging this frame. Preserve the
            // recognized menu without starting a review or its deadlines.
            approver.begin_menu_input(generation, self.approval.is_some().then(Instant::now));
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
                working_question: false,
                model_change: false,
                recap_card: false,
                approval: None,
                remembered: false,
                account_copy: None,
                menu: false,
                at_empty_prompt: false,
                working_session: None,
                at_empty_working_composer: false,
                mode: None,
            }
        };
        if !pty.screen.frame_complete() || !pty.screen.drawn_since_resize() {
            return unknown();
        }
        let lines = vapor_vt::client_rows(provider, &pty.screen);
        let cols = pty.screen.cols();
        let cursor = Some(pty.screen.cursor());
        let classification = if pty.opening_history.is_some() {
            pty.editor_state()
        } else {
            let state = classify_lines(provider, &lines, Some(cols), cursor);
            pty.paid.at_limit(state, &pty.screen)
        };
        pty.note_limit_menu(classification);
        if is_limit_state(classification).is_some() && !pty.limit_frame_current(classification) {
            return unknown();
        }
        if is_stop_screen(classification) {
            pty.refused.set(true);
        }
        let editor = pty.readings.editor(provider, &pty.screen, &lines);
        let vapor_vt::ClientPrompts {
            dialog,
            working_question,
        } = editor.prompts;
        let approval = vapor_vt::approval::read_visible_approval(provider, &pty.screen, &lines);
        let whole = approval.as_ref().and_then(|menu| pty.looks.whole(menu));
        let view = Self {
            classification,
            dialog,
            working_question,
            folder_question: read_folder_question_lines(provider, &lines, cols),
            model_change: pty.provider == ProviderKind::Codex
                && vapor_vt::codex_model_change_lines(&lines),
            recap_card: editor.recap_card,
            remembered: whole.is_some(),
            approval: whole.or(approval),
            account_copy: (pty.provider == ProviderKind::Claude)
                .then(|| read_account_copy_question_lines(&lines, cols))
                .flatten(),
            at_empty_prompt: dialog.is_none() && is_admitted_state(classification),
            working_session: (dialog.is_none() && pty.provider == ProviderKind::Codex)
                .then(|| vapor_vt::codex_working_session(&lines).map(str::to_owned))
                .flatten(),
            menu: false,
            at_empty_working_composer: editor.empty_while_working,
            mode: mode::on_screen(pty.provider, &lines),
        };
        if pty.declinable.get().is_none() {
            let declinable = vapor_vt::trust_can_be_declined(provider, &lines);
            if declinable
                || screen_status(classification).is_some()
                || is_limit_state(classification).is_some()
            {
                pty.declinable.set(Some(declinable));
            }
        }
        let known = view.approval.is_some()
            || view.folder_question.is_some()
            || view.account_copy.is_some()
            || view.model_change
            || view.person_question()
            || is_limit_state(classification).is_some()
            || at_work(classification);
        Self {
            menu: !known && vapor_vt::menu_waits(provider, &lines, cols),
            ..view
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

/// What Claude Code says under the folder it asks about. It is as true of the other clients.
const RUNS_CODE: &str = "Files here can run code without asking.";

/// A launch question as the person reads it away from the terminal: what an answer covers,
/// where the session works, and what the answer allows.
fn folder_request(question: &FolderQuestion) -> String {
    let asks = match (&question.repository, &question.folder) {
        (Some(root), Some(folder)) => {
            format!("Trust the repository {root}? This session works in {folder}.")
        }
        (Some(root), None) => format!("Trust the repository {root}?"),
        (None, Some(folder)) => format!("Trust the folder {folder}?"),
        (None, None) => "Trust this folder?".to_owned(),
    };
    format!("{asks} {RUNS_CODE}")
}

/// What a launch question about a session's folder may name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SessionFolders {
    /// The folder in every spelling a client may print: as given and resolved.
    folders: Vec<String>,
    /// The roots a launch question may cover, including the folder itself.
    roots: Vec<String>,
    /// A refusal on the mission checkout counts even when the worker uses another
    /// worktree. The client may name only the worker and their shared repository.
    mission_folders: Vec<String>,
    /// Repositories around it. An answer needs a login that trusts the root, see
    /// `trusted_elsewhere`. Work in the folder is no reason: a client also works after a
    /// person's no.
    other_roots: Vec<String>,
    /// `/cd`, a worktree, or a conversation from elsewhere took the session here. An answer
    /// needs a login that trusts the folder too, unless the first one is the repository around
    /// it.
    moved: bool,
}

impl SessionFolders {
    fn has_root(&self, candidate: &str) -> bool {
        self.roots
            .iter()
            .any(|root| Path::new(root) == Path::new(candidate))
    }

    fn same_folder(&self, other: &Self) -> bool {
        self.folders.iter().any(|folder| {
            other
                .folders
                .iter()
                .any(|known| Path::new(known) == Path::new(folder))
        })
    }

    /// The same for a session that the person started in the folder of `first`.
    fn since(self, first: &Self) -> Self {
        if self.same_folder(first) {
            let mut out = self;
            for folder in &first.folders {
                if !out.folders.contains(folder) {
                    out.folders.push(folder.clone());
                }
            }
            for root in &first.roots {
                if !out.roots.contains(root) {
                    out.roots.push(root.clone());
                }
            }
            out.other_roots.retain(|root| {
                !out.roots
                    .iter()
                    .any(|known| Path::new(known) == Path::new(root))
            });
            return out;
        }
        let around = self.roots.into_iter().chain(self.other_roots);
        let (mut roots, other_roots): (Vec<_>, Vec<_>) =
            around.partition(|root| first.has_root(root));
        // Carry every spelling (such as a symlink path) that `first` knew for each matched
        // root, without pulling in unrelated roots from `first`.
        let matched = roots.clone();
        for known in &first.roots {
            if matched.iter().any(|root| same_directory(known, root)) && !roots.contains(known) {
                roots.push(known.clone());
            }
        }
        Self {
            roots,
            other_roots,
            moved: true,
            ..self
        }
    }
}

fn same_directory(a: &str, b: &str) -> bool {
    Path::new(a) == Path::new(b)
        || std::fs::canonicalize(a)
            .ok()
            .zip(std::fs::canonicalize(b).ok())
            .is_some_and(|(left, right)| left == right)
}

/// What a launch question may name when a session that the person started in `first` (or in a
/// worktree Vapor made from `mission_folder`) works in `cwd`; see [`session_folders_in`].
fn session_folders(first: &str, cwd: &str, mission_folder: Option<&str>) -> SessionFolders {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    session_folders_for(first, cwd, mission_folder, home.as_deref())
}

fn session_folders_for(
    first: &str,
    cwd: &str,
    mission_folder: Option<&str>,
    home: Option<&Path>,
) -> SessionFolders {
    let mut origin = session_folders_in(first, home);
    let mut current = session_folders_in(cwd, home);
    if let Some(folder) = mission_folder
        && let Some(repo) = vapor_providers::folder_trust::mission_worktree_repository(
            Path::new(first),
            Path::new(folder),
        )
        // Only promote a root that passed the home and filesystem checks.
        && let Some(index) = origin.other_roots.iter().position(|r| Path::new(r) == repo)
        && !origin.roots.is_empty()
    {
        let mission = session_folders_in(folder, home);
        if !mission.roots.is_empty() {
            let root = origin.other_roots.remove(index);
            if mission.has_root(&root) {
                origin.roots.extend(mission.roots);
            } else if current.has_root(&root) || current.other_roots.contains(&root) {
                // A sibling worktree is a separate checkout. Only the shared root
                // belongs on the worker's list of repositories.
                origin.roots.push(root);
                current.mission_folders = mission.folders;
            }
        }
    }
    current.since(&origin)
}

/// The session's folder, and the repositories it belongs to. In a subfolder and in a
/// worktree, Claude Code and Codex save their answer for the repository's root. The home
/// folder, a folder above it, and the filesystem root are never such a root: a home folder
/// kept in git is not a project, and answering for it would answer for everything.
fn session_folders_in(cwd: &str, home: Option<&Path>) -> SessionFolders {
    let add = |list: &mut Vec<String>, path: &Path| {
        let text = path.to_string_lossy().into_owned();
        if !list.contains(&text) {
            list.push(text);
        }
    };
    let home = home.map(|home| std::fs::canonicalize(home).unwrap_or_else(|_| home.into()));
    // The home folder, anything above it, and the filesystem root.
    let too_wide = |root: &Path| {
        let real = std::fs::canonicalize(root).ok();
        root.parent().is_none()
            || real.as_deref().is_some_and(|real| real.parent().is_none())
            || home.as_deref().is_some_and(|home| {
                home.starts_with(root) || real.as_deref().is_some_and(|real| home.starts_with(real))
            })
    };
    let given = PathBuf::from(cwd);
    let normalized: PathBuf = given.components().collect();
    let resolved = std::fs::canonicalize(&given).ok();
    let mut own = SessionFolders {
        folders: vec![cwd.to_string()],
        ..SessionFolders::default()
    };
    add(&mut own.folders, &normalized);
    if let Some(resolved) = &resolved {
        add(&mut own.folders, resolved);
    }
    // It can become a repository while the session runs.
    if !too_wide(&given) {
        own.roots.clone_from(&own.folders);
    }
    // Only keep repository roots that actually contain the resolved directory, so a symlink
    // inside a repository pointing out to an unrelated directory cannot borrow the
    // repository's trust.
    let real_roots: Option<Vec<PathBuf>> = resolved.as_deref().map(|real| {
        vapor_providers::folder_trust::repository_roots(real)
            .into_iter()
            .map(|root| std::fs::canonicalize(&root).unwrap_or(root))
            .collect()
    });
    for base in std::iter::once(&given).chain(&resolved) {
        for root in vapor_providers::folder_trust::repository_roots(base) {
            if too_wide(&root) {
                continue;
            }
            let canonical = std::fs::canonicalize(&root).ok();
            if let Some(real_roots) = &real_roots {
                let target = canonical.as_ref().unwrap_or(&root);
                if !real_roots.iter().any(|known| known == target) {
                    continue;
                }
            }
            for root in std::iter::once(root).chain(canonical) {
                if !own.folders.iter().any(|folder| Path::new(folder) == root) {
                    add(&mut own.other_roots, &root);
                }
            }
        }
    }
    own
}

/// Finds the unique root conversation file that Codex holds open for writing. `pid` is the
/// client, or a launcher that started it.
fn child_open_conversation(pid: u32, profile: Option<&Path>) -> Option<PathBuf> {
    // A retry shares the first query's budget on the terminal thread.
    let deadline = Instant::now() + Duration::from_millis(250);
    let look = || client_files(pid, profile, deadline);
    conversation_from_scan(profile, look(), || look().into_files())
}

/// What the client writes, whose login has its data in `folder`.
fn client_files(pid: u32, folder: Option<&Path>, deadline: Instant) -> WriterScan {
    match folder.and_then(|folder| folder.canonicalize().ok()) {
        Some(folder) => client_writer_scan(pid, &folder, deadline),
        None => tree_writer_scan(pid, deadline),
    }
}

fn conversation_from_scan(
    profile: Option<&Path>,
    files: WriterScan,
    retry: impl FnOnce() -> Option<Vec<PathBuf>>,
) -> Option<PathBuf> {
    // A helper can exit between enumerating descendants and reading their
    // descriptors. Retry that incomplete sample once. Never retry conflicting
    // observations or a complete sample, even if a later scan would differ.
    let files = match files {
        WriterScan::Complete(files) => files,
        WriterScan::Incomplete => retry()?,
        WriterScan::Changed => return None,
    };
    let path = owned_conversation(files)?;
    if let Some(profile) = profile
        && !path.starts_with(profile.join("sessions").canonicalize().ok()?)
    {
        return None;
    }
    Some(path)
}

fn owned_conversation(files: Vec<PathBuf>) -> Option<PathBuf> {
    let mut own = std::collections::BTreeSet::new();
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
        let stem = path.file_stem().and_then(|s| s.to_str());
        if stem.is_some_and(|stem| stem.starts_with("rollout-"))
            && path
                .ancestors()
                .any(|dir| dir.file_name().and_then(|n| n.to_str()) == Some("sessions"))
            && is_primary_codex_rollout(&path)
        {
            own.insert(path);
        }
    }
    // One process may serve two primary conversations, and the one behind can
    // write last. So the time of a file doesn't tell which one the person sees.
    codex::on_the_screen(own)
}

fn split_failure(failure: Option<TurnFailure>) -> (Option<TurnFailure>, Option<Status>) {
    match failure {
        Some(f) if f.kind.can_move() => (Some(f), None),
        Some(f) if f.kind == FailureKind::Unrecognized => (
            None,
            Some(Status::needs_you(AttentionKind::Error, f.summary)),
        ),
        _ => (None, None),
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
        submission: Submission,
    },
    /// The original log changed while the replacement was starting.
    RecheckLog,
    /// It was edited, and the limit still stands.
    Changed,
    /// No other login can fix this refusal. Leave the original client in charge.
    Stopped(&'static str),
    /// The pool did not say which login has room.
    NoAnswer,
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

struct PendingHandoff {
    bundle: Box<HandoffBundle>,
    action: stage::HandoffAction,
    completed: Option<CompletedTurn>,
    generation: u64,
    submission: Submission,
}

/// Progress on the original client before any replacement starts.
struct BeforeSwap {
    reads_at_refusal: u64,
    progress: Option<NativeProgress>,
    dialog_progress: Option<NativeProgress>,
    agy_id: Option<String>,
}

/// Keep the keys locked from the last input check until the caller commits or withdraws.
struct SwapCheck<'a> {
    destination: std::sync::MutexGuard<'a, SharedPtyWriter>,
    switching: bool,
    replacement_ready: bool,
    replacement_current: bool,
    /// The original printed nothing during this look, and its last frame is whole.
    original_current: bool,
    still_limited: bool,
    transcript_advanced: bool,
    rewritten: bool,
    agy_changed: bool,
}

impl BeforeSwap {
    fn new(active: &LivePty) -> Self {
        Self {
            reads_at_refusal: active.absorbed_reads,
            progress: active.native_progress,
            dialog_progress: active.native_dialog_progress,
            agy_id: (active.provider == ProviderKind::Antigravity)
                .then(|| vapor_vt::antigravity_limit_id(&active.screen))
                .flatten(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check<'a>(
        &self,
        active: &mut LivePty,
        mut pending_pty: Option<&mut LivePty>,
        host_out: &mut impl Write,
        router: &'a InputRouter,
        evidence: &WalkEvidence<'_>,
        watermark: Option<&vapor_proto::TranscriptWatermark>,
        staged: Option<&HandoffBundle>,
    ) -> Result<SwapCheck<'a>, String> {
        // The private client can ask about terminal capabilities.
        // Finish that exchange before sampling the original's
        // transcript, pending screen output and watermark.
        let replacement_ready = match pending_pty.as_deref_mut() {
            Some(rep) => rep.ready_for_swap()?,
            None => false,
        };
        // The choice can change while the hidden client starts. Read it after
        // its last exchange, before checking the original and locking input.
        let switching = active.switching_allowed(host_out)?;

        // A rollout can reopen while the replacement starts, or another
        // conversation can be the one on the screen by now. Withdraw
        // that attempt and stage from the live writer on the next
        // observation, before sending the replacement any text.
        let writer_changed = active.provider == ProviderKind::Codex
            && (evidence.reader.current_writer())
                .is_some_and(|now| evidence.source.path != Some(now.as_path()));
        let transcript_confirmed = evidence
            .failure_id
            .is_some_and(|id| evidence.reader.verifies(evidence.source.path, id));
        // A noisy client may keep its queue nonempty indefinitely.
        // Withdraw the walk if a bounded pass cannot reach the last frame.
        let mut caught_up = active.drain_before_key(host_out, false)?;
        // A client that failed can have ended before the end of its output is in.
        let until = Instant::now() + Duration::from_millis(250);
        while caught_up && Instant::now() < until && !matches!(active.child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(5));
            caught_up = active.drain_before_key(host_out, false)?;
        }

        let check_view = ScreenView::read(active);
        let is_dialog = matches!(
            check_view.classification,
            ScreenClassification::ClaudeCode(ClaudeCodeState::LimitDialog)
        );
        let failed_exit = !caught_up
            && replacement_ready
            // A launch argument cannot prove the client recorded the request.
            && staged.is_some()
            && evidence.failed_at_refusal(active, self.reads_at_refusal, staged);
        let still_limited = (caught_up || failed_exit)
            && active.screen.frame_complete()
            && (active.native_progress == self.progress
                || active.limit_menu_outlasted_background(check_view.classification))
            && match evidence.failure_id {
                // On a busy computer Claude's menu can come seconds after its refusal, when the
                // record has named that and the next client starts. It is the same limit.
                Some(_) if !is_dialog => {
                    active.native_dialog_progress == self.dialog_progress
                        && active.transcript_limit_frame()
                        && transcript_confirmed
                        && (active.provider == ProviderKind::Codex || check_view.at_empty_prompt)
                        && check_view.dialog.is_none()
                        && active.screen.drawn_since_resize()
                        && !at_work(check_view.classification)
                        && check_view.folder_question.is_none()
                        && check_view.account_copy.is_none()
                        && check_view.approval.is_none()
                        && !shows_draft(to_vt_provider(active.provider), &active.screen)
                        && !router.has_draft()
                }
                _ => {
                    is_limit_state(check_view.classification).is_some()
                        && router.can_leave_limit(active.provider)
                        && (active.provider != ProviderKind::Antigravity
                            || (self.agy_id.is_some()
                                && vapor_vt::antigravity_limit_id(&active.screen) == self.agy_id))
                        && is_codex_warning(check_view.classification) == evidence.warning
                        && active.limit_activity_allows(check_view.classification)
                        && (is_dialog || active.native_dialog_progress == self.dialog_progress)
                }
            };
        let mut agy_writer_appeared = false;
        let conversation_changed = match active.provider {
            ProviderKind::Claude => {
                evidence.reader.named_claude_path().as_deref() != evidence.source.path
            }
            ProviderKind::Antigravity => match evidence.reader.antigravity_conversation() {
                Ok(current) => {
                    agy_writer_appeared = current.is_some() && evidence.source.path.is_none();
                    current.as_deref() != evidence.source.path
                }
                Err(AntigravityWriterError::WaitingForPreview) => {
                    agy_writer_appeared = evidence.source.path.is_none();
                    true
                }
                Err(AntigravityWriterError::Unverified) => true,
            },
            ProviderKind::Codex => false,
        };
        let change = evidence
            .checkpoint
            .map(|before| before.change(active.provider));
        let rewritten = change == Some(stage::TranscriptChange::Rewritten);
        let agy_changed = evidence.agy_snapshot.is_some_and(|logs| !logs.unchanged());
        let transcript_advanced = conversation_changed
            || agy_changed
            || writer_changed
            || match change {
                Some(change) => change != stage::TranscriptChange::Unchanged,
                None => {
                    watermark.is_some_and(|wm| !stage::watermark_unchanged(wm).unwrap_or(false))
                }
            };

        // Serialize the last input check and the target change. A key
        // racing this transition stays on A and cancels the walk, or
        // reaches B before automated prompt delivery. Never send it to
        // a child being reaped while the old lease is released.
        let destination = router
            .target
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        // No further PTY I/O between these observations and the
        // routing decision. A read may have finished before its
        // bytes are available in either client's event channel.
        let replacement_current = pending_pty
            .as_mut()
            .is_some_and(|rep| matches!(rep.child.try_wait(), Ok(None)) && rep.output_current());
        // The launcher can exit before the reader publishes EOF.
        // Only a confirmed failure at this refusal may outlive it.
        let still_limited = still_limited
            && pending_pty.is_some()
            && (failed_exit
                || (matches!(active.child.try_wait(), Ok(None)) && active.output_current()))
            && router.input_current(evidence.input_at_detection);
        let original_current = active.eof_seen
            || (caught_up && active.screen.frame_complete() && active.output_current());
        Ok(SwapCheck {
            destination,
            switching,
            replacement_ready,
            replacement_current,
            original_current,
            still_limited,
            transcript_advanced,
            rewritten,
            agy_changed: agy_writer_appeared || agy_changed,
        })
    }
}

struct WalkEvidence<'a> {
    use_reserve: bool,
    launch_request: Option<&'a str>,
    /// The messages that the client had not given to its agent.
    waiting: &'a [claude::Waiting],
    agy_snapshot: Option<&'a AntigravityLimitSnapshot>,
    forward: Option<&'a HandoffBundle>,
    checkpoint: Option<&'a stage::SwitchCheckpoint>,
    source: stage::HandoffSource<'a>,
    warning: bool,
    /// The running conversation is of no use on its login. A new one is, there too.
    anew: bool,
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
enum AntigravityWriterError {
    Unverified,
    WaitingForPreview,
}

/// What a running Claude Code says about itself.
#[derive(Debug, PartialEq, Eq)]
struct ClaudeSession {
    /// The conversation that it has open. `/clear`, `/resume`, a branch, and a copy for
    /// another login change it.
    id: String,
    idle: bool,
    /// Where it works. `/cd` and a worktree change it.
    folder: String,
}

impl ClaudeSession {
    /// What the process `pid`, which started at `started_at`, says in the profile `root`.
    fn of(root: &Path, pid: u32, started_at: SystemTime) -> Option<Self> {
        let path = safe_no_symlink_file(root, &["sessions", &format!("{pid}.json")])?;
        let file = std::fs::File::open(path).ok()?;
        // Ignore a receipt left behind by a previous holder of this PID.
        // Allow for file timestamps recorded only to the nearest second.
        if started_at
            .duration_since(file.metadata().ok()?.modified().ok()?)
            .is_ok_and(|age| age >= Duration::from_secs(1))
        {
            return None;
        }
        // Probe one extra byte so a clipped JSON prefix cannot name the next session.
        let mut input = std::io::BufReader::new(file.take(64 * 1024 + 1));
        let record: serde_json::Value = serde_json::from_reader(&mut input).ok()?;
        if input.get_ref().limit() == 0 {
            return None;
        }
        let id = record["sessionId"].as_str()?;
        (record["pid"] == pid && vapor_providers::trail::uuid(id)).then(|| Self {
            id: id.to_owned(),
            idle: record["status"] == "idle",
            folder: record["cwd"].as_str().unwrap_or_default().to_owned(),
        })
    }
}

/// Reads the latest failed or completed turn from the conversation the active client is writing.
struct FailureReader {
    provider: ProviderKind,
    child_pid: Option<u32>,
    config_dir: Option<PathBuf>,
    agy_brain: Option<PathBuf>,
    agy_pending_full: RefCell<Option<stage::TranscriptRevision>>,
    agy_scan_blocked: bool,
    native_id: Option<String>,
    wake_tx: mpsc::Sender<PtyEvent>,
    cwd: String,
    started_at: SystemTime,
    /// When this client opened the conversation that it has open now, if that isn't its first.
    opened_at: Option<SystemTime>,
    probed_output: Option<Instant>,
    probe: Option<ConversationProbe>,
    probe_finished: Option<Instant>,
    waiting_for_writer: Option<Instant>,
    tree_path: Option<PathBuf>,
    last_verified_codex: Option<PathBuf>,
    validation: RolloutValidation,
    /// The checked revision and the failure, if any, at its end.
    last: Option<(stage::TranscriptRevision, Option<TurnFailure>)>,
    /// The last look came while a long file was read or the client was writing.
    reading: bool,
}

fn needs_another_look(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::WouldBlock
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
            agy_pending_full: RefCell::default(),
            agy_scan_blocked: false,
            native_id: pty.native_id.clone(),
            wake_tx: pty.wake_tx.clone(),
            cwd: cwd.to_string(),
            started_at: pty.started_at,
            opened_at: None,
            probed_output: None,
            probe: None,
            probe_finished: None,
            waiting_for_writer: None,
            tree_path: None,
            last_verified_codex: None,
            validation: RolloutValidation::default(),
            last: None,
            reading: false,
        }
    }

    fn set_native_id(&mut self, native_id: Option<&str>) {
        if self.native_id.as_deref() != native_id {
            // An unchanged screen is possible after /new. A scan finishing
            // for the previous conversation has no authority on this one.
            self.probed_output = None;
            self.probe_finished = None;
            self.probe = None;
            self.waiting_for_writer = None;
            self.tree_path = None;
            self.last_verified_codex = None;
            self.agy_pending_full.take();
            self.agy_scan_blocked = false;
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
            self.tree_path.as_deref()
        } else {
            self.last
                .as_ref()
                .map(|(revision, _)| revision.path())
                .or(self.tree_path.as_deref())
        }?;
        std::fs::symlink_metadata(path)
            .ok()?
            .file_type()
            .is_file()
            .then(|| path.to_path_buf())
    }

    fn current_writer(&self) -> Option<PathBuf> {
        child_open_conversation(self.child_pid?, self.config_dir.as_deref())
    }

    // An earned reset can finish the session before another idle probe. Keep
    // the same ownership evidence for the outcome and for the limit decision.
    // A pending sample of an older frame must never overwrite this result.
    fn refresh_for_screen(&mut self, output: Instant) {
        self.probe = None;
        self.last = None;
        self.probed_output = Some(output);
        self.tree_path = self.current_writer();
        if let Some(path) = &self.tree_path {
            self.last_verified_codex = Some(path.clone());
        }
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
            // A client can open its log after drawing its final frame.
            let now = Instant::now();
            if self
                .probe_finished
                .is_some_and(|at| now.saturating_duration_since(at) < self.writer_retry_after(now))
            {
                return None;
            }
        }
        self.tree_path = None;
        self.last = None;
        self.probed_output = Some(output);
        self.probe_finished = Some(Instant::now());
        let (tx, result) = mpsc::sync_channel(1);
        let profile = self.config_dir.clone();
        let wake = self.wake_tx.clone();
        std::thread::Builder::new()
            .name("vapor-rollout".into())
            .spawn(move || {
                let _ = tx.send(child_open_conversation(pid, profile.as_deref()));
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
        // The first Antigravity scan can predate the log. A quiet
        // terminal must not make that negative result permanent.
        let cached = self.tree_path.as_ref().filter(|path| {
            path.symlink_metadata()
                .is_ok_and(|metadata| metadata.is_file())
        });
        if self.probed_output == Some(last_output) {
            if let Some(path) = cached {
                return Some(path.clone());
            }
            if self
                .probe_finished
                .is_some_and(|at| at.elapsed() < Duration::from_secs(5))
            {
                return None;
            }
        }
        self.probed_output = Some(last_output);
        let scan = self.antigravity_conversation();
        self.agy_scan_blocked = scan.is_err();
        self.tree_path = scan.ok().flatten();
        self.probe_finished = Some(Instant::now());
        self.tree_path.clone()
    }

    fn read(&mut self, last_output: Instant) -> Option<TurnFailure> {
        self.read_with_len(last_output).map(|(failure, _)| failure)
    }

    // Antigravity can resume in the full log before its preview changes.
    fn preview_is_stale(&self) -> bool {
        self.provider == ProviderKind::Antigravity
            && !self.last.as_ref().is_some_and(|(revision, _)| {
                vapor_providers::completed_turn::antigravity_retry_current(revision)
            })
    }

    fn continuation_failure(&mut self, output: Instant) -> FailureRead {
        // A renewed decision must read the actual bytes even on filesystems
        // whose modification timestamps cannot distinguish rapid rewrites.
        self.last = None;
        let failure = self.read(output);
        if failure
            .as_ref()
            .is_some_and(|f| f.kind == FailureKind::Transient)
            && self.preview_is_stale()
        {
            return FailureRead::Ready(None);
        }
        if self.probe.is_some() || self.reading {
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
                self.closed_codex_path()
            }
        }
    }

    fn closed_codex_path(&self) -> Option<PathBuf> {
        self.last_verified_codex
            .as_ref()
            .filter(|path| path.symlink_metadata().is_ok_and(|m| m.is_file()))
            .cloned()
    }

    /// The active writer can move before the native ID changes. Only a
    /// complete scan without a writer permits falling back to the named log
    /// or to a screen-only switch.
    fn antigravity_conversation(&self) -> Result<Option<PathBuf>, AntigravityWriterError> {
        let Some(pid) = self.child_pid else {
            return self.antigravity_writer(Vec::new());
        };
        let deadline = Instant::now() + Duration::from_millis(250);
        let folder = self.agy_brain.as_deref().and_then(Path::parent);
        let look = || client_files(pid, folder, deadline);
        let scan = match look() {
            WriterScan::Incomplete => look(),
            scan => scan,
        };
        self.antigravity_writer(
            scan.into_files()
                .ok_or(AntigravityWriterError::Unverified)?,
        )
    }

    fn antigravity_writer(
        &self,
        files: Vec<PathBuf>,
    ) -> Result<Option<PathBuf>, AntigravityWriterError> {
        // A verified full writer can close before the public preview is
        // created. Pin its identity for this refusal. Never substitute a
        // stale native ID, a different writer or a screen-only decision.
        let mut prior = self.agy_pending_full.borrow_mut();
        let mut active = None;
        let mut full = None;
        for file in files
            .into_iter()
            .chain(prior.as_ref().map(|r| r.path().to_owned()))
        {
            if !file.ends_with(".system_generated/logs/transcript.jsonl")
                && !file.ends_with(".system_generated/logs/transcript_full.jsonl")
            {
                continue;
            }
            let brain = self
                .agy_brain
                .as_ref()
                .and_then(|root| root.canonicalize().ok())
                .ok_or(AntigravityWriterError::Unverified)?;
            // A client can keep only the full log open. Resolve both
            // descriptors to one public log, never to the previous native
            // ID while the new preview is missing or unverified.
            let writer = file
                .canonicalize()
                .map_err(|_| AntigravityWriterError::Unverified)?;
            let path = writer.with_file_name("transcript.jsonl");
            if !file.symlink_metadata().is_ok_and(|m| m.is_file())
                || crate::trail::antigravity_transcript_id(&brain, &path).is_none()
                || active.as_ref().is_some_and(|held| held != &path)
            {
                return Err(AntigravityWriterError::Unverified);
            }
            if writer != path {
                let revision = stage::TranscriptRevision::read(&writer)
                    .map_err(|_| AntigravityWriterError::Unverified)?;
                if prior.as_ref().is_some_and(|held| {
                    held.path() != revision.path()
                        || held.watermark.inode != revision.watermark.inode
                        || held.watermark.byte_len > revision.watermark.byte_len
                }) {
                    return Err(AntigravityWriterError::Unverified);
                }
                full = Some(revision);
            }
            active = Some(path);
        }
        let Some(path) = active else {
            let preview = self.named_antigravity_file("transcript.jsonl");
            if preview.is_none()
                && let Some(full) = self.named_antigravity_file("transcript_full.jsonl")
            {
                *prior = Some(
                    stage::TranscriptRevision::read(&full)
                        .map_err(|_| AntigravityWriterError::Unverified)?,
                );
                return Err(AntigravityWriterError::WaitingForPreview);
            }
            return Ok(preview);
        };
        if full.is_some() {
            *prior = full;
        }
        match path.symlink_metadata() {
            Ok(meta) if meta.is_file() => Ok(Some(path)),
            Err(error) if error.kind() == io::ErrorKind::NotFound && prior.is_some() => {
                Err(AntigravityWriterError::WaitingForPreview)
            }
            _ => Err(AntigravityWriterError::Unverified),
        }
    }

    fn named_antigravity_file(&self, name: &str) -> Option<PathBuf> {
        let id = self
            .native_id
            .as_deref()
            .filter(|id| vapor_providers::trail::uuid(id))?;
        safe_no_symlink_file(
            self.agy_brain.as_deref()?,
            &[id, ".system_generated", "logs", name],
        )
    }

    fn named_claude_path(&self) -> Option<PathBuf> {
        let session = self.claude_session()?;
        if !vapor_providers::trail::uuid(&session.id) {
            return None;
        }
        let root = self.config_dir.as_deref()?;
        let file = format!("{}.jsonl", session.id);
        // `/cd` and a worktree move the record to their own project. The client can work in a
        // folder below the one that names the project.
        let folders = Path::new(&session.folder).ancestors();
        let folders = folders.chain([Path::new(&self.cwd)]);
        folders.filter_map(Path::to_str).find_map(|folder| {
            safe_no_symlink_file(root, &["projects", &claude::slug_for_cwd(folder), &file])
        })
    }

    // The live child can change conversations after launch. Only fall
    // back to the launch ID if the child has no session file at all.
    // An unrelated writer in the same folder is never evidence of ownership.
    fn claude_session(&self) -> Option<ClaudeSession> {
        let launch = || {
            Some(ClaudeSession {
                id: self.native_id.clone()?,
                idle: false,
                folder: self.cwd.clone(),
            })
        };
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
        ClaudeSession::of(root, pid, self.started_at)
    }

    fn read_completed_turn(&mut self, last_output: Instant) -> CompletedTurnRead {
        if self.read(last_output).is_some() {
            return CompletedTurnRead::NotCompleted;
        }
        if self.probe.is_some() || self.reading {
            return CompletedTurnRead::Pending;
        }
        let Some(path) = self.conversation_for_completed_turn(last_output) else {
            return if self.probe.is_some() {
                CompletedTurnRead::Pending
            } else if self.provider == ProviderKind::Antigravity
                && (self.agy_scan_blocked || self.agy_pending_full.borrow().is_some())
            {
                // A pending preview or failed writer scan is not permission
                // to review an older screen during the negative cache window.
                CompletedTurnRead::NotCompleted
            } else {
                CompletedTurnRead::NoTranscript
            };
        };
        if self.provider == ProviderKind::Codex {
            return self.validation.completed(&path, &self.wake_tx);
        }
        match poll_completed_turn(self.provider, &path) {
            Ok(Some(turn)) => CompletedTurnRead::Found(turn),
            Err(error) if needs_another_look(&error) => CompletedTurnRead::Pending,
            _ => CompletedTurnRead::NotCompleted,
        }
    }

    /// Reads an unresolved login or usage refusal produced during this launch, excluding
    /// any failure already present in a resumed or copied conversation before this launch.
    fn read_fresh_usage_limit(&mut self, last_output: Instant) -> Option<TurnFailure> {
        self.read_fresh_failure(last_output)
            .filter(|f| f.kind.can_move())
    }

    fn read_fresh_failure(&mut self, last_output: Instant) -> Option<TurnFailure> {
        let (failure, len) = self.read_with_len(last_output)?;
        if failure.kind == FailureKind::Unrecognized && self.preview_is_stale() {
            return None;
        }
        self.fresh_failure(failure, len)
    }

    fn fresh_limit(&self, failure: TurnFailure, len: u64) -> Option<TurnFailure> {
        self.fresh_failure(failure, len)
            .filter(|f| f.kind.can_move())
    }

    fn fresh_failure(&self, failure: TurnFailure, len: u64) -> Option<TurnFailure> {
        if failure.kind == FailureKind::Transient {
            return None;
        }
        // File modification time can change when a conversation is copied.
        // Require the failure itself to be stamped after this client started.
        let since = self.opened_at.unwrap_or(self.started_at);
        if len == 0 || failure.at_ms <= unix_ms(since) {
            return None;
        }
        match self.provider {
            ProviderKind::Claude => {
                let session = self.claude_session()?;
                let named = self.native_id.as_ref();
                if !session.idle || named.is_some_and(|named| *named != session.id) {
                    return None;
                }
            }
            ProviderKind::Codex => {}
            // Quota still requires the visible notice and its error ID.
            ProviderKind::Antigravity if failure.kind == FailureKind::UsageLimit => return None,
            ProviderKind::Antigravity => {}
        }
        Some(failure)
    }

    /// At both decision points, re-read the exact held file. An asynchronous
    /// result, a cached parse, or an equal failure in a different file cannot
    /// authorize stopping the active client.
    fn verifies(&self, path: Option<&Path>, expected_id: &str) -> bool {
        let Some(path) = path else { return false };
        // Both callers check the Antigravity writer. A newer step may
        // already be in its full log while the preview still ends in an error.
        if self.provider == ProviderKind::Antigravity
            && !stage::TranscriptRevision::read(path).is_ok_and(|revision| {
                vapor_providers::completed_turn::antigravity_retry_current(&revision)
            })
        {
            return false;
        }
        if self.provider == ProviderKind::Claude
            && self.named_claude_path().as_deref() != Some(path)
        {
            return false;
        }
        if self.provider == ProviderKind::Codex
            && self
                .child_pid
                .and_then(|pid| child_open_conversation(pid, self.config_dir.as_deref()))
                .as_deref()
                != Some(path)
        {
            return false;
        }
        read_turn_tail(self.provider, path)
            .ok()
            .and_then(|tail| {
                let records = tail.for_failure()?;
                self.fresh_limit(self.parse_failure(records)?, records.len() as u64)
            })
            .is_some_and(|failure| failure.id == expected_id)
    }
}

/// Renews the session's lease off the terminal thread while its last grant holds.
#[derive(Default)]
struct LeaseHeartbeat {
    shared: Arc<renewal::Shared>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct HeartbeatState {
    source: Option<crate::trail::NativeSource>,
    conversation_source: Option<crate::trail::NativeSource>,
    conversation: Option<(LeaseToken, u32, String)>,
    delivered: Option<(LeaseToken, u32, String)>,
    sync_seq: u64,
    turn_completed: bool,
    check_conversation: bool,
    token: Option<LeaseToken>,
    renewal: Option<renewal::Renewal>,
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
            let sources = [&mut self.source, &mut self.conversation_source];
            for source in sources.into_iter().flatten() {
                if source.pid == pid && source.kind == ProviderKind::Claude {
                    source.explicit_id = Some(id.to_owned());
                }
            }
            self.sync_seq = self.sync_seq.wrapping_add(1);
        }
    }
}

impl LeaseHeartbeat {
    fn start<T: PoolTransport + 'static>(
        transport: Arc<T>,
        ttl_secs: u64,
        lease: &vapor_proto::Lease,
        account: &AccountRecord,
        (source, conversation_source): (
            Option<crate::trail::NativeSource>,
            Option<crate::trail::NativeSource>,
        ),
        #[cfg(test)] ticks: Option<mpsc::Receiver<u64>>,
    ) -> Self {
        let session = lease.session_id.clone();
        let shared = Arc::new((
            Mutex::new(HeartbeatState {
                token: Some(lease.token),
                renewal: Some(renewal::Renewal::new(lease, account)),
                source,
                conversation_source,
                ..Default::default()
            }),
            Condvar::new(),
        ));
        let mut tracker = crate::trail::Tracker::new();
        // Spawn unconditionally so a rotation from Claude or Antigravity onto Codex
        // activates rollout watching even when Trail was inactive at start.
        // While nothing needs sampling, the thread blocks on the condvar with zero work.
        {
            let trail_state = Arc::clone(&shared);
            let trail_client = Arc::clone(&transport);
            // SQLite, transcript scans, and external processes must never delay renewal
            // of a routing lease or the user's terminal.
            std::thread::spawn(move || {
                let (lock, wake) = &*trail_state;
                let mut metadata = crate::trail::MetadataIndex::default();
                let Ok(mut state) = lock.lock() else { return };
                loop {
                    let has_work = |s: &HeartbeatState, has_tracker: bool| {
                        s.conversation_source.is_some() || (has_tracker && s.source.is_some())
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
                    let lease_token = state.renewal.as_ref().map(|r| r.lease.token);
                    let sync_seq = state.sync_seq;
                    let source = state.source.clone();
                    let conv_source = state.conversation_source.clone();
                    drop(state);
                    let direct_conv = token.zip(conv_source).and_then(|(token, conv)| {
                        Some((token, conv.pid, metadata.observe(&conv)?))
                    });
                    let trail_conv = token.zip(source).and_then(|(token, source)| {
                        let tracker = tracker.as_mut()?;
                        tracker.sample(trail_client.as_ref(), lease_token?, &session, &source);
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
                        let conv_source = next.conversation_source.clone();
                        drop(next);
                        let refreshed = token.zip(conv_source).and_then(|(token, conv)| {
                            let id = if run_turn {
                                metadata.observe(&conv)?
                            } else if run_conv {
                                conv.conversation_id()?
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
            #[cfg(test)]
            if let Some(ticks) = ticks {
                for now in ticks {
                    renewal::tick(&worker, transport.as_ref(), ttl_secs, now);
                }
                return;
            }
            renewal::run(&worker, transport.as_ref(), ttl_secs);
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

    /// A withdrawn switch keeps the latest renewal of the original lease.
    fn follow(
        &self,
        lease: Option<&vapor_proto::Lease>,
        account: &AccountRecord,
        source: Option<crate::trail::NativeSource>,
        conversation_source: Option<crate::trail::NativeSource>,
    ) {
        if let Ok(mut state) = self.shared.0.lock() {
            let token = lease.map(|lease| lease.token);
            if state.token != token {
                state.token = token;
                state.renewal = lease.map(|lease| renewal::Renewal::new(lease, account));
            }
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

/// The client refused the turn and says so in place of its answer: Claude's menu and its
/// notice that it waits, or the notice of Codex and Antigravity.
fn is_stop_screen(cls: ScreenClassification) -> bool {
    matches!(
        cls,
        ScreenClassification::ClaudeCode(
            ClaudeCodeState::LimitDialog | ClaudeCodeState::ClientResetWait
        ) | ScreenClassification::Codex(CodexState::UsageLimitRefusal)
            | ScreenClassification::Antigravity(AntigravityState::UsageLimitRefusal)
    )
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

/// The last working frame and the first menu frame fence off human input.
/// A look at the pane counts for neither.
#[derive(Clone, Copy)]
struct LimitInput {
    keys: u64,
    selection: u64,
    /// Whether text of the person stood in the editor before the limit covered it.
    drafted: bool,
}

/// A session that found no harness to take over at its limit, waiting to walk the pool
/// again.
struct Park {
    waits: at_limit::Waits,
    generation: u64,
    offered: Option<ScreenClassification>,
    watch: availability::Watch,
    /// When the pool is walked again even without a new snapshot.
    rewalk_at: Instant,
    /// Claude's limit menu was answered with its choice to wait here, or left alone.
    answered: bool,
    /// Keys sent toward that choice, and when the last one went.
    keys: u32,
    last_key: Option<Instant>,
    /// When nobody could say in time whether the next key may go.
    late: Option<Instant>,
}

/// The most keys sent to bring the pointer to the choice to wait here: the menu has at
/// most five choices.
const PARK_KEYS: u32 = 6;

impl Park {
    fn new(waits: at_limit::Waits, generation: u64, watch: availability::Watch) -> Self {
        Self {
            rewalk_at: Instant::now() + waits.at_most,
            waits,
            generation,
            offered: None,
            watch,
            answered: false,
            keys: 0,
            last_key: None,
            late: None,
        }
    }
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

/// A line of Vapor's own between the client's screens.
fn login_banner(says: &str, account: &AccountRecord) -> String {
    format!("\r\n── {says} {} ──\r\n", label(&account.label))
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
#[derive(Debug, Clone, PartialEq, Eq)]
enum SwitchMiss {
    /// Its client showed a usage limit too.
    Limited,
    /// The client failed to launch or exited before reaching its prompt.
    StartupFailed,
    /// Vapor refused to start Codex without a required setting.
    CodexRefused(String),
    /// A prompt did not become available. The client may need the person.
    DidNotStart,
    /// It waits for an answer that only the person gives. The command opens this login.
    Asks(StartQuestion, String),
    /// The pool did not say which login has room, so this names none.
    NoAnswer,
    /// The conversation was edited while the client started. It names no login either.
    Changed,
}

impl SwitchMiss {
    fn launch_failure(reason: &str) -> Self {
        if reason.starts_with(vapor_providers::codex_options::REFUSED) {
            Self::CodexRefused(label(reason))
        } else {
            Self::StartupFailed
        }
    }
}

fn codex_refusal(misses: &[(String, SwitchMiss)]) -> Option<&str> {
    misses.iter().find_map(|(_, miss)| match miss {
        SwitchMiss::CodexRefused(reason) => Some(reason.as_str()),
        _ => None,
    })
}

/// Which logins had room and a client that came to no prompt, in words.
fn without_prompt(misses: &[(String, SwitchMiss)]) -> Option<String> {
    let of = |miss| misses.iter().filter(move |(_, m)| *m == miss);
    let stuck = of(SwitchMiss::DidNotStart).chain(of(SwitchMiss::StartupFailed));
    let stuck: Vec<&str> = stuck.map(|(login, _)| login.as_str()).collect();
    match stuck.as_slice() {
        [] => None,
        [one] => Some(format!("{one} did not reach its prompt")),
        many => Some(format!("{} did not reach their prompts", series(many))),
    }
}

/// Why no login took over, when none of them says more. By the rules, a session can also keep
/// its own login while another one has room.
fn nobody(waits: &at_limit::Waits, misses: &[(String, SwitchMiss)]) -> Option<&'static str> {
    if misses.iter().any(|(_, miss)| *miss == SwitchMiss::NoAnswer) {
        Some("Vapor could not ask for another login.")
    } else {
        waits.anywhere.then_some("No login has room.")
    }
}

fn rotation_wait_notice(
    waits: &at_limit::Waits,
    misses: &[(String, SwitchMiss)],
    own_ready: bool,
    retry: Option<Duration>,
) -> String {
    let mut sentences = Vec::new();
    if let Some(reason) = codex_refusal(misses) {
        sentences.push(reason.to_owned());
    }
    if !own_ready {
        let changed = misses.iter().any(|(_, m)| *m == SwitchMiss::Changed);
        let at_once = retry == Some(StartupRetry::QUICK) && !changed;
        let failed = misses.iter().any(|(_, m)| *m == SwitchMiss::StartupFailed);
        let asks = misses.iter().find_map(|(login, miss)| match miss {
            SwitchMiss::Asks(question, _) => {
                Some(format!("{} {}.", label(login), question.words()))
            }
            _ => None,
        });
        if changed {
            sentences.push("The conversation changed during the switch.".into());
        } else if at_once && failed {
            sentences.push("A replacement failed to start.".into());
        } else if let Some(question) = asks {
            sentences.push(question);
        } else if let Some(stuck) = without_prompt(misses) {
            sentences.push(format!("{}.", label(&stuck)));
        } else if sentences.is_empty() {
            sentences.extend(nobody(waits, misses).map(str::to_owned));
        }
        sentences.push(if at_once {
            "Vapor will check again in a few seconds.".into()
        } else if retry.is_some() {
            // Without a time, it stays true from one try to the next.
            "Vapor keeps trying.".into()
        } else if let Some(says) = &waits.says {
            if waits.anywhere {
                format!("Vapor will try again when space opens. {says}")
            } else {
                format!("{says} The session goes on after that.")
            }
        } else {
            format!(
                "Vapor will try again when space opens or in {}.",
                wait_words(waits.at_most)
            )
        });
    }
    if sentences.is_empty() {
        return String::new();
    }
    format!("\r\n[vapor] {}\r\n", sentences.join(" "))
}

/// The command that opens a login by itself, for the questions that it asks at its start.
fn command_to_open(account: &AccountRecord) -> String {
    let own = account.config_dir.as_deref().filter(|dir| !dir.is_empty());
    let (variable, program, folder) = match account.provider {
        ProviderKind::Claude => {
            let folder = claude::login_folder(account);
            ("CLAUDE_CONFIG_DIR", "claude", folder)
        }
        ProviderKind::Codex => ("CODEX_HOME", "codex", own.map(PathBuf::from)),
        ProviderKind::Antigravity => return "agy".into(),
    };
    folder.map_or_else(
        || program.into(),
        |dir| {
            let dir = vapor_providers::approval_hook::shell_quote(&dir.to_string_lossy());
            label(&format!("{variable}={dir} {program}"))
        },
    )
}

/// What a session that stays at its limit tells the person: the limit, what became of each
/// login that it tried, and, for a limit on one model, that another model still works on this
/// login.
fn rotation_failed_headline(
    reason: &str,
    model: Option<&LimitedModel>,
    misses: &[(String, SwitchMiss)],
    waits: &at_limit::Waits,
) -> String {
    let refusal = codex_refusal(misses);
    let mut text = match model {
        Some(LimitedModel::Named(name)) => format!("Claude {name} limit reached."),
        Some(LimitedModel::Unnamed) => "Claude model limit reached.".to_string(),
        None => format!("{reason}."),
    };
    let limited: Vec<&str> = misses
        .iter()
        .filter(|(_, miss)| *miss == SwitchMiss::Limited)
        .map(|(label, _)| label.as_str())
        .collect();
    let mut outcomes = Vec::new();
    match limited.as_slice() {
        [] => {}
        [one] => outcomes.push(format!("{one} is at its limit too")),
        many => outcomes.push(format!("{} are at their limits too", series(many))),
    }
    outcomes.extend(without_prompt(misses));
    if misses.iter().any(|(_, miss)| *miss == SwitchMiss::Changed) {
        outcomes.push("the conversation changed during the switch".into());
    }
    let mut commands = Vec::new();
    for (login, miss) in misses {
        if let SwitchMiss::Asks(question, command) = miss {
            outcomes.push(format!("{login} {}", question.words()));
            commands.push(format!("`{command}`"));
        }
    }
    if !outcomes.is_empty() {
        text.push_str(" No other login took over: ");
        text.push_str(&outcomes.join(", and "));
        text.push('.');
    } else if refusal.is_none()
        && let Some(nobody) = nobody(waits, misses)
    {
        text.push(' ');
        text.push_str(nobody);
    }
    if let Some(says) = &waits.says {
        text.push(' ');
        text.push_str(says);
    }
    if !commands.is_empty() {
        let commands: Vec<&str> = commands.iter().map(String::as_str).collect();
        text.push_str(&format!(
            " To answer, run {} in this session's folder.",
            series(&commands)
        ));
    }
    if let Some(reason) = refusal {
        text.push(' ');
        text.push_str(reason);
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
#[derive(Clone, Debug, PartialEq, Eq)]
enum TerminalNotice {
    Status(ProgramStatus),
    Question(String),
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
    let dir = claude::login_folder(account);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    claude::signed_in_email(dir.as_deref(), home.as_deref())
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

fn verified_conversation(
    config: &RunnerConfig,
    account: &AccountRecord,
    resume: &ResumeConversation,
) -> Option<()> {
    // Antigravity inherits HOME. Its adapter never passes the login's config_dir.
    let profile = match account.provider {
        ProviderKind::Antigravity => {
            vapor_os::paths::local_client_home()?.join(".gemini/antigravity-cli")
        }
        ProviderKind::Codex => provider_config_dir(account, account.provider)?,
        ProviderKind::Claude => return None,
    };
    if !profile.is_absolute() {
        return None;
    }
    let profile_key = vapor_providers::trail::profile_key(&profile)?;
    let relative_file = match account.provider {
        ProviderKind::Antigravity => Path::new("conversations").join(format!("{}.db", resume.id)),
        ProviderKind::Codex => vapor_providers::codex::saved_rollout(&profile, &resume.id)?,
        ProviderKind::Claude => return None,
    };
    // Recovery takes a checkpoint to verify the login, profile, and file together.
    // This one never leaves the call. There is no Rex pane or child to restore.
    let item = vapor_providers::rex_recovery::Checkpoint {
        host: config.host_id.clone(),
        session: config.session_id.clone(),
        cwd: config.cwd.clone(),
        account: account.id.clone(),
        provider: config.provider,
        profile_key,
        conversation: resume.id.clone(),
        relative_file,
        generation: String::new(),
        block: String::new(),
        server: None,
        replacement: None,
        wrapper: 0,
        wrapper_birth: String::new(),
        child: 0,
        child_birth: String::new(),
        saved: 0,
        cwd_key: String::new(),
        working: false,
        earlier_terminal: None,
        options: Default::default(),
    };
    crate::rex::recovery::verify_account(&item, account).ok()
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
        ProviderKind::Claude => {
            claude::login_folder(account).or_else(|| home.map(|h| h.join(".claude")))
        }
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
    apart: &[AccountId],
    now_secs: u64,
    utc_offset: i32,
) -> String {
    let (separate, matching): (Vec<_>, Vec<_>) = accounts
        .iter()
        .filter(|a| a.provider == provider)
        .partition(|a| apart.contains(&a.id));
    if matching.is_empty() {
        return format!(
            "Vapor has no {} login. Run `vapor harness login {}` to add one.",
            crate::onboarding::logins::name(provider),
            provider.as_str()
        );
    }
    let mut held = 0usize;
    let mut at_limit = 0usize;
    let mut signed_out = 0usize;
    for a in &matching {
        if ranking::operator_hold(&a.readiness) {
            held += 1;
            continue;
        }
        match &a.readiness {
            vapor_proto::AccountReadiness::Held { .. } => held += 1,
            vapor_proto::AccountReadiness::Limited { .. } => at_limit += 1,
            vapor_proto::AccountReadiness::SignedOut => signed_out += 1,
            vapor_proto::AccountReadiness::Ready => {
                if ranking::account_limit(a, now_secs) {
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
    if !separate.is_empty() {
        parts.push(format!("{} separate", separate.len()));
    }
    let mut says = format!("No eligible harness for `{}`", provider.as_str());
    if !parts.is_empty() {
        says.push_str(&format!(" ({})", parts.join(", ")));
    }
    says.push('.');
    // One that needs the person doesn't come back by itself.
    let returns = matching.iter().filter_map(|login| {
        let limit = ranking::account_limit_until(login, now_secs);
        let at = match &login.readiness {
            AccountReadiness::Ready => limit,
            other => Some(ranking::lifts_at(other)?).max(limit),
        }?;
        (at > now_secs).then(|| (at, ranking::limit_is_a_guess(login, now_secs)))
    });
    // An earlier retry makes the first return uncertain. A known reset wins a tie.
    if let Some((at, false)) = returns.min() {
        let back = vapor_core::usage_outlook::back(at, now_secs, utc_offset);
        says.push_str(&format!(" The first one is {back}."));
    }
    says + " Run `vapor harness ls` to check availability."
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
    use super::input::{HostInput, TurnKeys};
    use super::*;

    mod answered;
    mod approval_input;
    mod continuity;
    mod free_resets;
    mod inbox;
    mod limit_record;
    mod look;
    mod matrix;
    mod renderer;
    mod reopen;
    mod replies;
    mod second_look;
    mod second_reading;
    mod wish;
    mod worker;

    #[test]
    fn a_session_from_the_app_can_find_its_own_cli() {
        let mut cmd = CommandBuilder::new("claude");
        cmd.env("PATH", "/usr/bin:/bin");
        bundled_cli_on_path(&mut cmd, Path::new("/usr/local/bin/vapor"));
        assert_eq!(cmd.get_env("PATH").unwrap(), "/usr/bin:/bin");
        let program = Path::new("/Applications/Vapor.app/Contents/Helpers/vapor");
        bundled_cli_on_path(&mut cmd, program);
        bundled_cli_on_path(&mut cmd, program);
        let paths: Vec<_> = std::env::split_paths(cmd.get_env("PATH").unwrap()).collect();
        assert_eq!(
            paths,
            [
                program.parent().unwrap(),
                Path::new("/usr/bin"),
                Path::new("/bin")
            ]
        );
    }

    #[test]
    fn a_policy_change_during_account_lookup_retires_the_queued_judge() {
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
    fn approvals_that_are_off_start_no_judge() {
        use crate::approvals::ApprovalMode;
        let mut approver = Approver::new(
            ApprovalMode::Off,
            SessionId("fixture".into()),
            Pace::default(),
        );
        for mode in [
            ApprovalMode::Off,
            ApprovalMode::Auto,
            ApprovalMode::Review,
            ApprovalMode::Off,
        ] {
            approver.set_mode(mode, 1000);
            assert_eq!(approver.handles_requests(), mode != ApprovalMode::Off);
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
        // The decision is made with the writer held. Its predicate takes only the
        // lock of the counts, and nobody writes to the client while holding that one.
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

    // [missions.reserve]
    #[test]
    fn a_lost_renewal_reply_cannot_spend_the_mission_reserve() {
        use vapor_core::Renewal as Answer;
        use vapor_proto::Lease;

        struct Reply(Option<Answer>);
        impl PoolTransport for Reply {
            fn renew_or_leave(&self, token: LeaseToken, ttl: u64) -> Result<Answer, String> {
                assert_eq!((token, ttl), (LeaseToken(7), 300));
                self.0.ok_or_else(|| "no reply".into())
            }
            fn renew_lease(&self, token: LeaseToken, ttl: u64) -> Result<bool, String> {
                Ok(self.renew_or_leave(token, ttl)? != Answer::Lost)
            }
            fn acquire_lease(&self, _: AcquireLeaseRequest) -> Result<Option<Lease>, String> {
                panic!("the client must keep its lease")
            }
            fn list_accounts(&self) -> Result<Vec<AccountRecord>, String> {
                assert_eq!(self.0, Some(Answer::Lost));
                Ok(vec![])
            }
            fn release_lease(&self, _: LeaseToken) -> Result<(), String> {
                panic!("the client must keep its lease")
            }
        }

        let (mut pty, _reader, written, _) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&pty.writer));
        let heartbeat = LeaseHeartbeat::default();
        heartbeat.shared.0.lock().unwrap().renewal = Some(renewal::test_renewal(None));
        pty.heartbeat = Some(Arc::clone(&heartbeat.shared));
        let renew = |now, reply| {
            renewal::tick(&heartbeat.shared, &Reply(reply), 300, now);
            let lease = heartbeat.current().unwrap();
            assert_eq!(lease.token, LeaseToken(7));
            lease.expires_at_secs
        };
        let send = |bytes: &[u8]| {
            pty.send_turn(bytes, &router, router.input_generation())
                .unwrap()
        };

        assert!(send(b"Next"));
        assert_eq!(renew(100, Some(Answer::Leave)), 400);
        assert!(!send(b"\r"));
        // Neither a lost reply nor the passage of the lease deadline grants permission.
        for at in [200, 203, 401] {
            assert_eq!(renew(at, None), 400);
            assert!(!send(b"\r"));
        }
        assert_eq!(written.text(), "Next");
        router.forward(b"\r");
        assert_eq!(written.text(), "Next\r");
        assert_eq!(renew(403, Some(Answer::Kept)), 400);
        assert!(!send(b"Again"));
        assert_eq!(renew(404, Some(Answer::Kept)), 704);
        assert!(send(b"Again"));
        assert_eq!(written.text(), "Next\rAgain");

        // An expired lease with no replacement gives no permission either.
        assert_eq!(renew(504, Some(Answer::Leave)), 804);
        assert_eq!(renew(805, Some(Answer::Lost)), 804);
        assert!(!send(b"\r"));
    }

    #[test]
    fn sleep_past_expiry_recounts_the_same_login_and_keeps_the_queue() {
        use vapor_proto::QueuedPrompt;

        let store = LocalPoolStore::in_memory();
        let home = tempfile::tempdir().unwrap();
        let login = codex_account("codex:b", "B", home.path(), false);
        store.upsert_account(login.clone()).unwrap();
        let mut old = store
            .acquire_lease(AcquireLeaseRequest {
                session_id: SessionId("session".into()),
                host_id: HostId("local".into()),
                provider: login.provider,
                tier: ModelTier::Frontier,
                exclude_accounts: vec![],
                allow_model_fallback: false,
                allow_cross_provider: false,
                has_queued_images: false,
                ttl_secs: 0,
            })
            .unwrap()
            .unwrap();
        // The store has already expired the lease. Start the wrapper's clock
        // before sleep, when its copy still has the full five minutes left.
        old.expires_at_secs = old.acquired_at_secs + 300;
        let mut rotation = InPlaceRotation::resumed(old.clone(), SwapEpoch(3));
        let prompt = QueuedPrompt {
            id: "next".into(),
            text: "Next".into(),
            has_images: true,
            queued_at_secs: 1,
        };
        let _ = rotation.step(RotationInput::UserQueuedPrompt {
            prompt: prompt.clone(),
        });
        let _ = rotation.step(RotationInput::LimitDetected {
            now_secs: old.expires_at_secs,
            watermark: None,
            reason: "limit".into(),
        });
        let heartbeat = LeaseHeartbeat::default();
        heartbeat.follow(Some(&old), &login, None, None);

        // Wake after a long sleep. The other login must never pay for this client.
        store
            .upsert_account(codex_account("codex:a", "A", home.path(), false))
            .unwrap();
        let wake = old.expires_at_secs + 1200;
        let tick = |at| renewal::tick(&heartbeat.shared, &store, 300, at);
        tick(old.acquired_at_secs);
        assert_eq!(heartbeat.current().unwrap(), old);
        tick(wake);
        let new = heartbeat.current().unwrap();
        assert_eq!(rotation.phase(), RotationPhase::LookingForAccount);
        assert_ne!(new.token, old.token);
        assert_eq!(new.account_id, login.id);
        assert_eq!(new.tier, old.tier);
        assert_eq!(rotation.swap_epoch(), SwapEpoch(3));
        assert_eq!(rotation.queued_prompts(), &[prompt]);
        assert_eq!(store.snapshot().unwrap().leases, std::slice::from_ref(&new));
        let active = store
            .list_accounts()
            .unwrap()
            .into_iter()
            .find(|a| a.id == login.id)
            .unwrap();
        assert_eq!(
            (active.active_sessions, active.active_frontier_sessions),
            (1, 1)
        );
        // A withdrawn switch must keep the new token. While the login is held
        // a second expiry leaves the client alone. Retry once the hold is gone.
        heartbeat.follow(rotation.active_lease(), &login, None, None);
        assert_eq!(heartbeat.current().unwrap().token, new.token);
        store.release_lease(new.token).unwrap();
        let mut held = login.clone();
        held.readiness = AccountReadiness::Held {
            reason: "later".into(),
        };
        store.upsert_account(held).unwrap();
        tick(wake + 600);
        assert!(store.snapshot().unwrap().leases.is_empty());
        store.upsert_account(login).unwrap();
        tick(wake + 601);
        assert!(store.snapshot().unwrap().leases.is_empty());
        tick(wake + 603);
        let latest = heartbeat.current().unwrap();
        assert_ne!(latest.token, new.token);
        assert_eq!(latest.account_id, old.account_id);
        assert_eq!(heartbeat.retire(old.token), latest.token);
        store.release_lease(latest.token).unwrap();
        tick(wake + 1200);
        assert!(store.snapshot().unwrap().leases.is_empty());
    }

    #[test]
    fn a_twenty_minute_daemon_outage_keeps_the_pty_reading_and_printing() {
        // Every three simulated seconds the worker tries again. At minute
        // twenty the daemon returns, but the person has held this login.
        struct Offline {
            store: LocalPoolStore,
            attempts: AtomicU64,
            replies: mpsc::Sender<std::thread::ThreadId>,
        }

        impl PoolTransport for Offline {
            fn acquire_lease(
                &self,
                req: AcquireLeaseRequest,
            ) -> Result<Option<vapor_proto::Lease>, String> {
                let result = self.store.acquire_lease(req)?;
                if self.attempts.load(Ordering::SeqCst) != 0 {
                    assert!(result.is_none());
                    self.replies.send(std::thread::current().id()).unwrap();
                }
                Ok(result)
            }
            fn renew_lease(&self, _: LeaseToken, _: u64) -> Result<bool, String> {
                if self.attempts.fetch_add(1, Ordering::SeqCst) == 400 {
                    return Ok(false);
                }
                self.replies.send(std::thread::current().id()).unwrap();
                Err("daemon offline".into())
            }
            fn release_lease(&self, token: LeaseToken) -> Result<(), String> {
                self.store.release_lease(token)
            }
            fn list_accounts(&self) -> Result<Vec<AccountRecord>, String> {
                self.store.list_accounts()
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let store = LocalPoolStore::in_memory();
        store
            .upsert_account(codex_account("codex:b", "B", dir.path(), false))
            .unwrap();
        let (replies, renewal) = mpsc::channel();
        let (clock, ticks) = mpsc::channel();
        let pool = Offline {
            store,
            replies,
            attempts: AtomicU64::new(0),
        };
        let config = RunnerConfig::new(ProviderKind::Codex, dir.path().to_string_lossy());
        let runner = PtySessionRunner::new(config, pool).with_spawn_customizer(|_, mut spec| {
            spec.program = "/bin/sh".into();
            spec.argv = vec![
                "-c".into(),
                r#"i=0; printf '@'; while [ "$i" -lt 21 ]; do
                    read -r key && [ "$key" = x ] || exit 1
                    i=$((i+1)); printf '@'
                done"#
                    .into(),
            ];
            spec
        });
        runner.heartbeat_ticks.set(Some(ticks));
        let (lease, active) = runner.lease_and_spawn().unwrap();
        let pool = Arc::clone(&runner.transport);
        pool.store.release_lease(lease.token).unwrap();
        let mut held = active.account.clone();
        held.readiness = AccountReadiness::Held {
            reason: "later".into(),
        };
        pool.store.upsert_account(held).unwrap();
        let (keys, receiver) = mpsc::channel();
        let input = HostInputQueue {
            progress: Arc::default(),
            receiver,
        };
        let progress = Arc::clone(&input.progress);
        let mut now = lease.expires_at_secs;
        let mut prompts = 0;
        let host = FailingHost(|bytes| {
            if bytes.contains(&b'@') {
                if prompts < 21 {
                    for _ in 0..20 {
                        clock.send(now).unwrap();
                        now += 3;
                        let worker = renewal.recv_timeout(Duration::from_secs(5)).unwrap();
                        assert_ne!(worker, std::thread::current().id());
                    }
                    keys.send(progress.observe(b"x\r")).unwrap();
                }
                prompts += 1;
            }
            false
        });
        let result = runner
            .run_active(host, Some(input), None, lease, active)
            .unwrap();
        assert_eq!(result.exit_code, 0);
        assert_eq!(prompts, 22);
        assert_eq!(pool.attempts.load(Ordering::SeqCst), 401);
        assert!(pool.store.snapshot().unwrap().leases.is_empty());
    }

    #[test]
    fn chapter_observation_belongs_to_the_current_lease_and_child() {
        let mut state = HeartbeatState {
            source: None,
            conversation_source: None,
            token: Some(LeaseToken(1)),
            renewal: None,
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
    fn usage_and_chapters_come_from_the_conversation_that_is_open() {
        let started = || {
            Some(crate::trail::NativeSource {
                pid: 23,
                profile: "/profile".into(),
                bin: "claude".into(),
                cwd: "/work".into(),
                profile_key: String::new(),
                kind: ProviderKind::Claude,
                explicit_id: Some("first".into()),
            })
        };
        let mut state = HeartbeatState {
            source: started(),
            conversation_source: started(),
            token: Some(LeaseToken(1)),
            ..Default::default()
        };
        state.sync_conversation(LeaseToken(1), 23, "second");
        for source in [state.source, state.conversation_source] {
            assert_eq!(source.unwrap().explicit_id.as_deref(), Some("second"));
        }
    }

    /// The new release registers the session with this ID before it reads anything.
    #[test]
    fn a_client_that_is_taken_over_stays_in_the_conversation_it_has_open() {
        let (mut old, _tx, _, _) = idle_handoff_client();
        old.launch.explicit_id = old.native_id.replace("second".into());
        let size = TermSize {
            rows: 24,
            cols: 100,
        };
        let pair = native_pty_system().openpty(PtySize::default()).unwrap();
        let child = Box::new(FakeChild::default());
        let account = old.account.clone();
        let new = LivePty::adopt(&old.client_carry(), account, size, pair.master, child).unwrap();
        assert_eq!(new.native_id.as_deref(), Some("second"));
    }

    // [approvals.judge]
    #[test]
    fn a_client_that_is_taken_over_gets_a_reviewer_that_can_answer_it() {
        for (kind, expected) in [
            (ProviderKind::Claude, ReviewRoute::Native),
            (ProviderKind::Antigravity, ReviewRoute::Terminal),
        ] {
            let (mut old, _tx, _, _) = idle_handoff_client();
            old.provider = kind;
            old.review_route = ReviewRoute::Native;
            let mut account = old.account.clone();
            account.provider = kind;
            let size = TermSize {
                rows: 24,
                cols: 100,
            };
            let pair = native_pty_system().openpty(PtySize::default()).unwrap();
            let child = Box::new(FakeChild::default());
            let new =
                LivePty::adopt(&old.client_carry(), account, size, pair.master, child).unwrap();
            assert_eq!(new.review_route, expected, "{kind:?}");
        }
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
    fn a_logins_name_is_text_in_vapors_own_lines() {
        let name = "A\u{1b}[2J\u{202e}\r\nB";
        let account = codex_account("codex:a\u{7}", name, Path::new("/tmp"), true);
        assert_eq!(
            login_banner("Continued on", &account),
            "\r\n── Continued on A [2J   B ──\r\n"
        );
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
        reserve_at: None,
        startup_retry: StartupRetry::NONE,
        said: String::new(),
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
        missed: Vec::new(),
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
                let mut after = latch.clone();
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

    /// Room on a login doesn't end this wait. The daemon hides a session at its limit from the
    /// queue while no login has room.
    #[test]
    fn a_stopped_switch_waits_for_the_person_and_not_for_usage() {
        let id = SessionId("stopped".into());
        let mut tracker = StatusTracker::new(id, Instant::now(), Pace::default());
        LimitLatch::default()
            .stop_switch(MISSING_FOLDER, 0, false, &mut tracker, &mut io::sink())
            .unwrap();
        assert_eq!(tracker.hold_kind(), Some(AttentionKind::Error));
    }

    /// The menu takes every key, so a letter there leaves no text behind.
    #[test]
    fn a_letter_at_the_limit_menu_is_no_draft() {
        let (mut pty, _tx, _, _) = idle_handoff_client();
        pty.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
        let view = ScreenView::read(&pty);
        let router = InputRouter::new(Arc::clone(&pty.writer));
        router.forward(b"x");
        for drafted in [false, true] {
            let first = LimitInput {
                keys: 0,
                selection: 0,
                drafted,
            };
            let nothing = limit::nothing_typed(&pty, &view, &router, Some(first));
            assert_eq!(nothing, !drafted);
        }
    }

    /// Ctrl+S puts a draft aside in Claude Code, and the next prompt brings it back into the
    /// editor. A move would lose it both times.
    #[test]
    fn a_draft_that_was_put_aside_is_still_there() {
        macro_rules! recorded {
            ($name:literal) => {
                &include_bytes!(concat!(
                    "../../vapor-vt/tests/fixtures/limits/",
                    $name,
                    ".raw"
                ))[..]
            };
        }
        let menu = recorded!("claude-put-aside");
        let turn = recorded!("claude-put-aside-in-a-turn");
        let none = recorded!("claude-week-claimed");
        for (bytes, at, nothing) in [
            // The editor is empty at the limit, and "draft stashed" stands above it.
            (turn, 9_154, false),
            // The menu hides the editor with the draft in it.
            (menu, 5_040, false),
            (none, 5_689, true),
            (none, 7_404, true),
        ] {
            // One read can hold several frames.
            for read in [64, 4_096] {
                let (mut pty, _tx, _, _) = idle_handoff_client();
                pty.screen = VtScreen::new(40, 120, SCREEN_SCROLLBACK);
                bytes[..at].chunks(read).for_each(|read| pty.draw(read));
                let view = ScreenView::read(&pty);
                assert!(is_limit_state(view.classification).is_some(), "{at}");
                let router = InputRouter::new(Arc::clone(&pty.writer));
                let free = limit::nothing_typed(&pty, &view, &router, None);
                assert_eq!(free, nothing, "{at}, {read} bytes at a time");
                // An empty editor without these words: the draft is gone.
                pty.draw(vapor_vt::samples::CLAUDE_LIMIT_WAIT.as_bytes());
                let view = ScreenView::read(&pty);
                assert!(limit::nothing_typed(&pty, &view, &router, None), "{at}");
            }
        }
    }

    #[test]
    fn only_an_enter_that_submits_a_drafted_turn_away_from_a_limit_counts() {
        let submits = |chunks: &[&[u8]], at_limit: bool| {
            let mut keys = TurnKeys::default();
            chunks
                .iter()
                .map(|c| keys.read(c, at_limit, false).submits)
                .sum::<u64>()
        };
        assert_eq!(submits(&[b"go\r"], false), 1);
        assert_eq!(submits(&[b"g", b"o", b"\r"], false), 1);
        // An empty editor, arrows, and function keys draft nothing.
        assert_eq!(submits(&[b"\r"], false), 0);
        assert_eq!(submits(&[b"\x1b[A\x1b[B\x1bOP\x1b[15~\r"], false), 0);
        // Newlines inside a bracketed paste, even split across reads, are the draft.
        assert_eq!(submits(&[b"\x1b[200~one\rtwo\n", b"\x1b[201~"], false), 0);
        assert_eq!(submits(&[b"\x1b[200~one\rtwo\n\x1b[201~", b"\r"], false), 1);
        // On a limit screen or picker, an Enter answers it.
        for (keys, menu) in [("go\r", false), ("\x1b[B\r", true), ("3", true)] {
            assert_eq!(submits(&[keys.as_bytes()], true), 0);
            let read = TurnKeys::default().read(keys.as_bytes(), true, menu);
            assert_eq!(read.enters, 1);
        }
        // One Enter submits once; the next needs a new draft.
        assert_eq!(submits(&[b"go\r\r\r"], false), 1);
    }

    #[test]
    fn a_digit_that_answers_a_question_is_no_draft() {
        let drafts = |chunks: &[&[u8]], asks| {
            let mut keys = TurnKeys::default();
            for chunk in chunks {
                keys.read(chunk, false, asks);
            }
            keys.drafted
        };
        assert!(!drafts(&[b"1"], true));
        assert!(!drafts(&[b"2", b"1"], true));
        assert!(drafts(&[b"1"], false));
        // Words, a paste, and a digit behind either of them are for the editor.
        for chunks in [
            [b"1".as_slice(), b"x"],
            [b"fix", b"1"],
            [b"12", b""],
            [b"\x1b[200~", b"1"],
        ] {
            assert!(drafts(&chunks, true), "{chunks:?}");
        }
    }

    #[test]
    fn codex_animation_forwards_every_read_without_rescanning_the_editor() {
        use vapor_vt::samples::CODEX_WORKING;
        let (mut pty, _, _, _) = idle_handoff_client();
        pty.provider = ProviderKind::Codex;
        pty.draw(CODEX_WORKING.as_bytes());
        let mut out = Vec::new();
        let mut expected = Vec::new();
        for _ in 0..8 {
            for chunk in [
                "\x1b]0;⠧ task\x07",
                "\x1b[?2026h\x1b[39m\x1b[49m\x1b[0m\x1b[3;3H\x1b[?25h",
                "\x1b[?2026l",
            ] {
                pty.show(&mut out, chunk.as_bytes()).unwrap();
                expected.extend_from_slice(chunk.as_bytes());
                pty.draw(chunk.as_bytes());
                let view = ScreenView::read(&pty);
                assert_eq!(at_work(view.classification), pty.screen.frame_complete());
                assert_eq!(view.at_empty_working_composer, pty.screen.frame_complete());
                assert!(pty.output_current());
            }
        }
        assert_eq!(out, expected);
        assert_eq!(pty.readings.scans.get(), 1);

        // [queue.first] Title changes leave a queued question in place until Codex removes it.
        let asking = CODEX_WORKING.replace(
            "\r\n\r\n›",
            "\r\n• Queued follow-up inputs\r\n  ? 1 question\r\n    ⇧← to answer\r\n\r\n›",
        );
        pty.draw(asking.as_bytes());
        assert!(ScreenView::read(&pty).working_question);
        pty.draw(b"\x1b]0;working\x07");
        assert!(ScreenView::read(&pty).working_question);
        assert_eq!(pty.readings.scans.get(), 2);
        pty.draw(CODEX_WORKING.as_bytes());
        assert!(!ScreenView::read(&pty).working_question);

        // A key changes the editor. A partial redraw cannot confirm another empty one.
        pty.draw(b"\x1b[3;3H\x1b[Kdraft");
        assert!(!ScreenView::read(&pty).at_empty_working_composer);
        pty.draw(b"\x1b[?2026h\x1b[2J\x1b[H");
        assert!(!ScreenView::read(&pty).at_empty_working_composer);
        pty.draw(approval_screens()[1].1.as_bytes());
        pty.draw(b"\x1b[?2026l");
        let view = ScreenView::read(&pty);
        assert!(view.approval.is_some());
        assert!(!view.at_empty_working_composer);
    }

    #[test]
    fn a_question_above_the_editor_leaves_the_editor_its_keys() {
        use vapor_vt::samples::*;
        let (mut pty, _reader, _written, _) = idle_handoff_client();
        let mut asks = |provider, screen: &str| {
            pty.provider = provider;
            pty.draw(screen.as_bytes());
            ScreenView::read(&pty).asks()
        };
        for (provider, menu, work, idle) in approval_screens() {
            assert!(asks(provider, menu), "{provider:?}");
            assert!(
                !asks(provider, work) && !asks(provider, idle),
                "{provider:?}"
            );
        }
        let question = "\x1b[2J\x1b[H  Ask · Drink\r\n  Which drink?\r\n  ❯ 1. Tea\r\n    2. Coffee\r\n  ↑/↓ to navigate · Enter to select · Esc to cancel";
        assert!(asks(ProviderKind::Claude, question));
        assert!(asks(ProviderKind::Claude, CLAUDE_ACCOUNT_COPY_QUESTION));
        let queued =
            "\x1b[H• Queued follow-up inputs\r\n  ? 1 question\r\n    ⇧← to answer\r\n\r\n";
        let queued = CODEX_IDLE.replacen("\x1b[H", queued, 1);
        assert!(!asks(ProviderKind::Codex, &queued));
        assert!(!asks(ProviderKind::Claude, CLAUDE_LIMIT_MENU));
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
        let read = TurnKeys::default().read(keys, at_limit, false);
        let enters = SET.enters_at + read.submits;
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
        assert!(shown.contains(&encode_osc_7501(
            ProgramStatus::Error,
            "Ended with an error"
        )));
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
        let result = PtySessionRunner::new(config, store)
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
        let (states, result) = run_approval_with(label, body, judge, BufWriter::default());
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
        let states = run_approval_session(
            "approved-at-exit",
            "#!/bin/sh\nstty -icanon -echo min 1 time 0\ncat '$QUESTION'\n\
             dd bs=1 count=1 >/dev/null 2>&1\ncat '$IDLE'\nexit 0\n",
            approves,
        );
        assert_eq!(states, [ApprovalState::Reviewing, ApprovalState::Approved]);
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
        let dir = tempfile::tempdir().unwrap();
        let failed = dir.path().join("failed");
        super::key_hooks::KEYS_FAIL.with(|path| *path.borrow_mut() = Some(failed.clone()));
        let states = run_approval_session(
            "key-write-failed-run",
            &format!(
                "#!/bin/sh\nstty -icanon -echo\ncat '$QUESTION'\n{}{CLEAR}exit 0\n",
                wait_for(&failed.to_string_lossy())
            ),
            approves,
        );
        super::key_hooks::KEYS_FAIL.with(|path| *path.borrow_mut() = None);
        assert!(failed.is_file());
        // The client can take longer than the grace period to see the marker. The request
        // then goes to the person first.
        use ApprovalState::{Escalated, Reviewing, Withdrawn};
        assert!(
            matches!(
                states[..],
                [Reviewing, Withdrawn] | [Reviewing, Escalated, Withdrawn]
            ),
            "{states:?}"
        );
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
    fn a_launch_question_tells_the_person_what_an_answer_covers() {
        let ask = |repository: Option<&str>, folder: Option<&str>| {
            folder_request(&FolderQuestion {
                provider: vapor_vt::ProviderKind::ClaudeCode,
                folder: folder.map(str::to_owned),
                repository: repository.map(str::to_owned),
                selected: 0,
                accept: 1,
                choice_count: 2,
            })
        };
        assert_eq!(
            ask(Some("/src/app"), Some("/trees/one")),
            "Trust the repository /src/app? This session works in /trees/one. Files here can run \
             code without asking."
        );
        assert_eq!(
            ask(Some("/src/app"), None),
            "Trust the repository /src/app? Files here can run code without asking."
        );
        assert_eq!(
            ask(None, Some("/src/app")),
            "Trust the folder /src/app? Files here can run code without asking."
        );
        assert_eq!(
            ask(None, None),
            "Trust this folder? Files here can run code without asking."
        );
    }

    /// Both clients can go on after a no: Claude Code without the repository, Codex with the
    /// folder's settings off. The editor that follows says nothing about the answer.
    #[test]
    fn a_client_that_began_with_a_question_to_decline_is_remembered() {
        use vapor_vt::samples::{
            CLAUDE_FOLDER_QUESTION, CLAUDE_IDLE, CLAUDE_LIMIT_MENU, CLAUDE_REPOSITORY_QUESTION,
            CODEX_FOLDER_QUESTION, CODEX_WORKING,
        };
        const BLANK: &str = "\x1b[2J\x1b[H";
        let again = CLAUDE_REPOSITORY_QUESTION
            .replace("No, exit", "No, continue without trusting the repository");
        let restricted = CODEX_FOLDER_QUESTION.replace("Trust and continue", "Open restricted");
        assert_ne!(restricted, CODEX_FOLDER_QUESTION);
        for (provider, first, declinable) in [
            (ProviderKind::Claude, BLANK, false),
            (ProviderKind::Claude, CLAUDE_FOLDER_QUESTION, false),
            (ProviderKind::Claude, CLAUDE_REPOSITORY_QUESTION, false),
            (ProviderKind::Claude, again.as_str(), true),
            (ProviderKind::Codex, BLANK, false),
            (ProviderKind::Codex, CODEX_FOLDER_QUESTION, false),
            (ProviderKind::Codex, restricted.as_str(), true),
        ] {
            let later = match provider {
                ProviderKind::Codex => [CODEX_WORKING, restricted.as_str()],
                _ => [CLAUDE_IDLE, CLAUDE_LIMIT_MENU],
            };
            let (mut pty, _reader, _, _) = idle_handoff_client();
            pty.provider = provider;
            pty.declinable.set(None);
            pty.draw(first.as_bytes());
            let view = ScreenView::read(&pty);
            assert_eq!(
                view.folder_question.is_some(),
                !declinable && first != BLANK,
                "{first}"
            );
            assert_eq!(pty.declinable.get(), declinable.then_some(true), "{first}");
            // What comes later changes nothing, whatever a conversation says.
            for frame in later {
                pty.draw(frame.as_bytes());
                let _ = ScreenView::read(&pty);
                assert_eq!(pty.declinable.get(), Some(declinable), "{first}");
            }
        }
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
        let folders = |cwd: &Path| session_folders_in(&text(cwd), Some(&home));
        // Its own folder may be called a repository, which it can also become later.
        let only = |cwd: &Path| SessionFolders {
            folders: vec![text(cwd)],
            roots: vec![text(cwd)],
            ..SessionFolders::default()
        };
        let with = |cwd: &Path, roots: &[&Path]| SessionFolders {
            other_roots: roots.iter().map(|root| text(root)).collect(),
            ..only(cwd)
        };

        // The folder alone is no reason to answer for the repository around it.
        assert_eq!(folders(&below), with(&below, &[&repo]));
        // The root of a repository is the session's own folder.
        assert_eq!(folders(&repo), only(&repo));

        // A worktree beside the repository belongs to the repository's root too.
        let entry = repo.join(".git").join("worktrees").join("tree");
        let tree = top.join("trees").join("tree");
        fs::create_dir_all(&entry).unwrap();
        fs::create_dir_all(tree.join("crates")).unwrap();
        fs::write(entry.join("commondir"), "../..\n").unwrap();
        fs::write(entry.join("gitdir"), text(&tree.join(".git"))).unwrap();
        fs::write(tree.join(".git"), format!("gitdir: {}\n", text(&entry))).unwrap();
        let inside = tree.join("crates");
        assert_eq!(folders(&inside), with(&inside, &[&tree, &repo]));
        assert_eq!(folders(&tree), with(&tree, &[&repo]));

        // A home folder kept in git is not a project: a session started somewhere inside
        // it never answers for all of it.
        fs::create_dir_all(home.join(".git")).unwrap();
        let downloads = home.join("Downloads").join("unpacked");
        fs::create_dir_all(&downloads).unwrap();
        assert_eq!(folders(&downloads), only(&downloads));
        // Nor is anything above the home folder, however it came to hold a `.git`.
        fs::remove_dir_all(home.join(".git")).unwrap();
        fs::create_dir_all(top.join(".git")).unwrap();
        assert_eq!(folders(&downloads), only(&downloads));
        // Started in the home folder itself, that is the session's own folder, but no
        // repository to answer for.
        let at_home = SessionFolders {
            roots: Vec::new(),
            ..only(&home)
        };
        assert_eq!(folders(&home), at_home);
        let _ = fs::remove_dir_all(&top);
    }

    /// A repository, a worktree of it, a folder below its root, and a folder of its own.
    fn places(name: &str) -> (PathBuf, [PathBuf; 4]) {
        let top = fs::canonicalize(unique_temp_dir(name)).unwrap();
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let places = ["repo", "tree", "repo/crates", "other"].map(|name| top.join(name));
        let [repo, tree, ..] = &places;
        let entry = repo.join(".git/worktrees/tree");
        for folder in std::iter::once(&entry).chain(&places) {
            fs::create_dir_all(folder).unwrap();
        }
        fs::write(entry.join("commondir"), "../..\n").unwrap();
        fs::write(entry.join("gitdir"), text(&tree.join(".git"))).unwrap();
        fs::write(tree.join(".git"), format!("gitdir: {}\n", text(&entry))).unwrap();
        (top, places)
    }

    /// Whether Vapor answers when `client` asks in `works_in` about it, or about `root` around
    /// it, at a launch or when the session `moves`. The person started the session in `first`,
    /// and told a client before what `said` has: about which folder, and whether they trust it.
    fn answers_for(
        moves: bool,
        client: ProviderKind,
        [first, works_in]: [&Path; 2],
        root: Option<&Path>,
        said: &[(ProviderKind, &Path, bool)],
    ) -> (bool, Option<crate::autopilot::LeftToPerson>) {
        answers_for_with_mission(moves, client, [first, works_in], None, root, said)
    }

    fn answers_for_with_mission(
        moves: bool,
        client: ProviderKind,
        [first, works_in]: [&Path; 2],
        mission_folder: Option<&Path>,
        root: Option<&Path>,
        said: &[(ProviderKind, &Path, bool)],
    ) -> (bool, Option<crate::autopilot::LeftToPerson>) {
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let logins = tempfile::tempdir().unwrap();
        let store = LocalPoolStore::in_memory();
        for provider in [ProviderKind::Claude, ProviderKind::Codex] {
            let profile = logins.path().join(format!("{provider:?}"));
            fs::create_dir_all(&profile).unwrap();
            let entries: Vec<_> = said
                .iter()
                .filter(|(said_to, ..)| *said_to == provider)
                .collect();
            if !entries.is_empty() {
                let (file, says) = match provider {
                    ProviderKind::Codex => {
                        let mut toml = String::new();
                        for (_, folder, trusts) in &entries {
                            let level = if *trusts { "trusted" } else { "untrusted" };
                            toml.push_str(&format!(
                                "[projects.\"{}\"]\ntrust_level = \"{level}\"\n",
                                text(folder)
                            ));
                        }
                        ("config.toml", toml)
                    }
                    _ => {
                        let mut projects = serde_json::Map::new();
                        for (_, folder, trusts) in &entries {
                            projects.insert(
                                text(folder),
                                serde_json::json!({"hasTrustDialogAccepted": trusts}),
                            );
                        }
                        (
                            ".claude.json",
                            serde_json::json!({"projects": projects}).to_string(),
                        )
                    }
                };
                fs::write(profile.join(file), says).unwrap();
            }
            let name = format!("{provider:?}");
            let mut login = claude_account(&name, &profile, AccountReadiness::Ready);
            login.provider = provider;
            store.upsert_account(login).unwrap();
        }
        let mut config = RunnerConfig::new(client, text(first));
        config.mission_folder = mission_folder.map(text);
        let runner = PtySessionRunner::new(config, store);
        let (mut next, _reader, _, _) = idle_handoff_client();
        (next.provider, next.cwd) = (client, text(works_in));
        let question = FolderQuestion {
            provider: match client {
                ProviderKind::Claude => vapor_vt::ProviderKind::ClaudeCode,
                ProviderKind::Codex => vapor_vt::ProviderKind::Codex,
                ProviderKind::Antigravity => vapor_vt::ProviderKind::Antigravity,
            },
            folder: Some(text(works_in)),
            repository: root.map(text),
            selected: 0,
            accept: 0,
            choice_count: 2,
        };
        let (now, quiet) = (Instant::now(), Duration::from_secs(1));
        let mut answerer = runner.folder_answerer(true, &next, now, moves);
        let mut look = |at| {
            answerer.observe(at, Some(&question), quiet, false, &TermModes::default());
            (answerer.answered(), answerer.left_to_person())
        };
        // The logins are read on a thread of their own.
        let mut found = look(now);
        while found == (false, None) {
            std::thread::yield_now();
            found = look(now + quiet);
        }
        found
    }

    // [approvals.judge]
    /// `/cd`, a worktree, and a conversation from elsewhere take a session to a folder where
    /// nobody started it. That one needs a yes on a login, as a repository around the first
    /// folder does.
    #[test]
    fn a_folder_to_which_the_session_moved_needs_a_login_that_trusts_it() {
        use ProviderKind::{Antigravity, Claude, Codex};
        let (top, [start, tree, _, other]) = places("moved-folder");
        let (repo, below) = (top.join("around"), top.join("around/crates"));
        for folder in [&repo.join(".git"), &below] {
            fs::create_dir_all(folder).unwrap();
        }
        let mut wrong = Vec::new();
        for (provider, works_in, root, trusted, answers) in [
            (Claude, &start, None, None, true),
            (Claude, &tree, Some(&start), None, true),
            (Claude, &other, None, None, false),
            (Claude, &other, None, Some(&other), true),
            (Claude, &below, Some(&repo), None, false),
            (Claude, &below, Some(&repo), Some(&repo), true),
            (Codex, &tree, Some(&start), None, true),
            (Codex, &other, None, None, false),
            (Codex, &other, None, Some(&other), true),
            // Its record of folders isn't read.
            (Antigravity, &other, None, None, false),
        ] {
            let said: Vec<_> = trusted
                .map(|folder| (provider, folder.as_path(), true))
                .into_iter()
                .collect();
            let root = root.map(PathBuf::as_path);
            for moves in [false, true] {
                let found = answers_for(moves, provider, [&start, works_in], root, &said);
                if found.0 != answers {
                    wrong.push((moves, provider, works_in, trusted, found));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        let _ = fs::remove_dir_all(&top);
    }

    /// A session that moves can come to a client that nobody told anything about the folder.
    /// The one before it asked about the same files, so a yes to that one counts. At a launch it
    /// doesn't.
    #[test]
    fn a_yes_to_one_client_counts_when_the_session_moves_to_another() {
        use ProviderKind::{Antigravity, Claude, Codex};
        let (top, [repo, tree, below, other]) = places("other-client");
        let [yes, no] = [true, false];
        let [repo, tree, below, other] = [&repo, &tree, &below, &other].map(PathBuf::as_path);
        let mut wrong = Vec::new();
        for (client, [first, works_in], said, answers) in [
            // The person started it here, so nobody has to look.
            (Codex, [repo, repo], vec![], true),
            (Codex, [repo, tree], vec![], true),
            // The first client asked about the repository around it.
            (Codex, [tree, tree], vec![(Claude, repo, yes)], true),
            (Codex, [below, below], vec![(Claude, repo, yes)], true),
            (Claude, [tree, tree], vec![(Codex, repo, yes)], true),
            // The session moved there in the first client.
            (Codex, [repo, other], vec![(Claude, other, yes)], true),
            (Antigravity, [repo, other], vec![(Claude, other, yes)], true),
            (Antigravity, [below, below], vec![(Claude, repo, yes)], true),
            (Antigravity, [tree, tree], vec![(Codex, repo, yes)], true),
            // Nobody said yes about it.
            (Codex, [tree, tree], vec![], false),
            (Codex, [tree, tree], vec![(Claude, tree, yes)], false),
            (Claude, [tree, tree], vec![(Codex, repo, no)], false),
            // A no to the client that asks counts more than a yes to the other one.
            (
                Codex,
                [repo, repo],
                vec![(Claude, repo, yes), (Codex, repo, no)],
                false,
            ),
            (
                Codex,
                [tree, tree],
                vec![(Claude, repo, yes), (Codex, repo, no)],
                false,
            ),
        ] {
            let around = [tree, below].contains(&works_in).then_some(repo);
            // At a launch, another client's yes doesn't count.
            for (moves, answers) in [(true, answers), (false, answers && said.is_empty())] {
                let found = answers_for(moves, client, [first, works_in], around, &said);
                if found.0 != answers {
                    wrong.push((moves, client, first, works_in, said.clone(), found));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        let _ = fs::remove_dir_all(&top);
    }

    #[test]
    fn imports_lookup_reuses_recorded_answer_across_claude_logins_and_caches_it() {
        let _root = unique_temp_dir("imports-cross-login");
        let top = fs::canonicalize(&_root).unwrap();
        let repo = top.join("repo");
        let profile_a = top.join("claude-a");
        let profile_b = top.join("claude-b");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(&profile_a).unwrap();
        fs::create_dir_all(&profile_b).unwrap();
        let record = serde_json::json!({
            "projects": {
                repo.to_string_lossy().as_ref(): {
                    "hasClaudeMdExternalIncludesApproved": true,
                    "hasClaudeMdExternalIncludesWarningShown": true,
                }
            }
        });
        fs::write(profile_a.join(".claude.json"), record.to_string()).unwrap();
        let store = LocalPoolStore::in_memory();
        store
            .upsert_account(claude_account("a", &profile_a, AccountReadiness::Ready))
            .unwrap();
        store
            .upsert_account(claude_account("b", &profile_b, AccountReadiness::Ready))
            .unwrap();
        let config = RunnerConfig::new(ProviderKind::Claude, repo.to_string_lossy());
        let runner = PtySessionRunner::new(config, store);
        let (mut pty, _tx, _, _) = idle_handoff_client();
        pty.provider = ProviderKind::Claude;
        pty.cwd = repo.to_string_lossy().into_owned();
        pty.imports_lookup = runner.imports_answer(&pty);
        assert!(pty.imports_pending());
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut resolved = None;
        while Instant::now() < deadline {
            if let Some(ans) = pty.said_about_imports() {
                resolved = Some(ans);
                break;
            }
            if !pty.imports_pending() {
                break;
            }
            std::thread::yield_now();
        }
        assert_eq!(resolved, Some(true));
        assert!(!pty.imports_pending());
        // Cached result survives subsequent reads.
        assert_eq!(pty.said_about_imports(), Some(true));
        let _ = fs::remove_dir_all(&top);
    }

    #[test]
    fn imports_answer_fails_closed_when_list_accounts_errors() {
        struct BrokenList(LocalPoolStore);
        impl PoolTransport for BrokenList {
            fn acquire_lease(
                &self,
                req: AcquireLeaseRequest,
            ) -> Result<Option<vapor_proto::Lease>, String> {
                self.0.acquire_lease(req)
            }
            fn renew_lease(&self, token: LeaseToken, ttl_secs: u64) -> Result<bool, String> {
                self.0.renew_lease(token, ttl_secs)
            }
            fn release_lease(&self, token: LeaseToken) -> Result<(), String> {
                self.0.release_lease(token)
            }
            fn list_accounts(&self) -> Result<Vec<AccountRecord>, String> {
                Err("daemon offline".into())
            }
        }
        let _root = unique_temp_dir("imports-broken-list");
        let top = fs::canonicalize(&_root).unwrap();
        let repo = top.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        let config = RunnerConfig::new(ProviderKind::Claude, repo.to_string_lossy());
        let runner = PtySessionRunner::new(config, BrokenList(LocalPoolStore::in_memory()));
        let (mut pty, _tx, _, _) = idle_handoff_client();
        pty.provider = ProviderKind::Claude;
        pty.cwd = repo.to_string_lossy().into_owned();
        pty.imports_lookup = runner.imports_answer(&pty);
        let deadline = Instant::now() + Duration::from_secs(2);
        while pty.imports_pending() && Instant::now() < deadline {
            let _ = pty.said_about_imports();
            std::thread::yield_now();
        }
        assert!(!pty.imports_pending());
        assert_eq!(pty.said_about_imports(), None);
        let _ = fs::remove_dir_all(&top);
    }

    #[test]
    fn replacement_admission_respects_disabled_policy_for_cross_login_imports() {
        let imports_screen = [
            "────────────────────────────────────────",
            "  Allow external CLAUDE.md file imports?",
            "",
            "  ❯ No, disable external imports",
            "    Yes, allow external imports",
            "",
            "  enter to confirm · esc to disable",
        ]
        .join("\r\n");
        let (mut rep, tx, written, _) = idle_handoff_client();
        rep.provider = ProviderKind::Claude;
        let (ans_tx, ans_rx) = mpsc::channel();
        ans_tx.send(Some(true)).unwrap();
        rep.imports_lookup = Some(ans_rx);
        tx.send(PtyEvent::Output(imports_screen.as_bytes().to_vec()))
            .unwrap();
        // With session approval policy turned off, cross-login imports must NOT be auto-answered.
        let result = wait_for_replacement_admission(
            &mut rep,
            Duration::from_millis(200),
            &SessionApproval::new(false),
            FolderAnswerer::finished(Instant::now()),
            |_, _| true,
        );
        assert!(matches!(
            result,
            AdmissionResult::Asks(StartQuestion::Imports)
        ));
        assert!(written.text().is_empty(), "wrote {:?}", written.text());
    }

    #[test]
    fn foreground_launch_question_does_not_corrupt_choice_audit_and_yields_on_typing() {
        let resume_screen = [
            "────────────────────────────────",
            " Resume this conversation?",
            "",
            " ❯ 1. Resume",
            "   2. Start a new conversation",
            "",
            " Enter to confirm · Esc to cancel",
        ]
        .join("\r\n");
        let (mut pty, _tx, written, pace) = idle_handoff_client();
        pty.provider = ProviderKind::Claude;
        pty.draw(resume_screen.as_bytes());
        let question = vapor_vt::read_resume_question(&pty.screen).unwrap();
        let now = pty.last_output + pace.output_quiet + pace.menu_ready + Duration::from_secs(1);
        // Simulate an open FolderTrust observation in choice_audit with no write yet.
        let folder = FolderQuestion {
            provider: vapor_vt::ProviderKind::ClaudeCode,
            folder: Some("/repo".into()),
            repository: None,
            selected: 0,
            accept: 0,
            choice_count: 2,
        };
        let (audit, mut audit_rx) = crate::launch_choice::Audit::new();
        audit.confirm(Some(1));
        pty.choice_audit
            .observe(Some(&audit), Some(&folder), None, false, pty.last_change, 0);

        let router = InputRouter::new(pty.writer.clone());
        let mut resumes = crate::autopilot::LaunchAnswerer::<vapor_vt::ResumeQuestion>::new(
            true,
            Vec::new(),
            pty.started,
            pace,
        );
        // First observe arms the settle timer; second observe sends Enter.
        pty.answer_launch_question(
            now,
            &mut resumes,
            Some(&question),
            Some(router.selection()),
            false,
        );
        let later = now + pace.menu_ready + pace.settle + Duration::from_millis(50);
        pty.answer_launch_question(
            later,
            &mut resumes,
            Some(&question),
            Some(router.selection()),
            false,
        );
        assert_eq!(written.text(), "\r");
        assert!(resumes.answered());
        // Unrelated FolderTrust audit must NOT have recorded InputWritten from ResumeQuestion.
        let mut phases = Vec::new();
        while let Ok(obs) = audit_rx.try_recv() {
            phases.push(obs.phase);
        }
        assert!(
            !phases.contains(&vapor_proto::session_approval::LaunchChoicePhase::InputWritten),
            "unexpected audit phases: {phases:?}"
        );

        // When the person has typed (generation > 0), foreground launch questions yield.
        let (mut pty2, _tx2, written2, pace2) = idle_handoff_client();
        pty2.provider = ProviderKind::Claude;
        pty2.draw(resume_screen.as_bytes());
        let router2 = InputRouter::new(pty2.writer.clone());
        router2.forward(b"x");
        let mut resumes2 = crate::autopilot::LaunchAnswerer::<vapor_vt::ResumeQuestion>::new(
            true,
            Vec::new(),
            pty2.started,
            pace2,
        );
        pty2.answer_launch_question(
            now,
            &mut resumes2,
            Some(&question),
            Some(router2.selection()),
            false,
        );
        assert_eq!(
            resumes2.left_to_person(),
            Some(crate::autopilot::LeftToPerson::Typed)
        );
        assert_eq!(written2.text(), "x");
    }

    #[test]
    fn foreground_recap_card_uses_send_keys_or_defer_and_respects_quiet_and_typing() {
        let (mut pty, _tx, written, pace) = idle_handoff_client();
        pty.provider = ProviderKind::Codex;
        pty.draw(vapor_vt::samples::CODEX_RECAP_CARD.as_bytes());
        let router = InputRouter::new(pty.writer.clone());
        let mut escapes = 0u8;
        let mut last_escape = None;

        // Before output_quiet elapses, no Escape is sent.
        assert!(!pty.dismiss_recap_card(
            pty.last_output,
            pace,
            router.selection(),
            router.typing(),
            &mut escapes,
            &mut last_escape,
        ));
        assert_eq!(escapes, 0);
        assert!(written.text().is_empty());

        // After output_quiet elapses with no user input, one Escape is sent.
        let quiet_now = pty.last_output + pace.output_quiet + Duration::from_millis(10);
        assert!(pty.dismiss_recap_card(
            quiet_now,
            pace,
            router.selection(),
            router.typing(),
            &mut escapes,
            &mut last_escape,
        ));
        assert_eq!(escapes, 1);
        assert_eq!(written.text(), "\x1b");

        // Within RECAP_ESCAPE_GAP, no second Escape is sent.
        assert!(!pty.dismiss_recap_card(
            quiet_now + Duration::from_millis(100),
            pace,
            router.selection(),
            router.typing(),
            &mut escapes,
            &mut last_escape,
        ));
        assert_eq!(escapes, 1);

        // If user input arrives after taking `selection`, `send_keys_or_defer` cancels the write.
        let stale_sel = router.selection();
        let stale_typing = router.typing();
        router.forward(b"a");
        assert!(!pty.dismiss_recap_card(
            quiet_now + admission::RECAP_ESCAPE_GAP + Duration::from_millis(10),
            pace,
            stale_sel,
            stale_typing,
            &mut escapes,
            &mut last_escape,
        ));
        assert_eq!(escapes, 1);
        assert_eq!(written.text(), "\x1ba");
    }

    // [approvals.judge]
    /// A mission worker starts in a worktree Vapor made from the mission's folder. The
    /// mission's own repository counts as the starting folder, unless a Codex login marked it
    /// untrusted, the mission lives in a subfolder below the repository root, or the folder is
    /// the home directory itself.
    #[test]
    fn a_mission_worker_in_a_worktree_answers_for_the_missions_repository() {
        use ProviderKind::{Antigravity, Claude, Codex};
        let (top, [repo, tree, below, other]) = places("mission-worktree");
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let tree_below = tree.join("crates");
        fs::create_dir_all(&tree_below).unwrap();
        // A second sibling worktree of the same repository.
        let sibling = top.join("sibling");
        let sibling_below = sibling.join("crates");
        let sibling_entry = repo.join(".git/worktrees/sibling");
        fs::create_dir_all(&sibling_below).unwrap();
        fs::create_dir_all(&sibling_entry).unwrap();
        fs::write(sibling_entry.join("commondir"), "../..\n").unwrap();
        fs::write(sibling_entry.join("gitdir"), text(&sibling.join(".git"))).unwrap();
        fs::write(
            sibling.join(".git"),
            format!("gitdir: {}\n", text(&sibling_entry)),
        )
        .unwrap();
        // An unrelated repository that a tampered worktree might point at.
        let alien = top.join("alien");
        fs::create_dir_all(alien.join(".git")).unwrap();

        let [yes, no] = [true, false];
        let mut wrong = Vec::new();
        type Case<'a> = (
            ProviderKind,
            [&'a Path; 2],
            Option<&'a Path>,
            Option<&'a Path>,
            Vec<(ProviderKind, &'a Path, bool)>,
            bool,
        );
        let cases: &[Case<'_>] = &[
            // Mission at repo root, worker in its worktree, no prior trust on any login.
            (
                Codex,
                [&tree, &tree],
                Some(&repo),
                Some(&repo),
                vec![],
                true,
            ),
            (
                Claude,
                [&tree, &tree],
                Some(&repo),
                Some(&repo),
                vec![],
                true,
            ),
            (Antigravity, [&tree, &tree], Some(&repo), None, vec![], true),
            // A Codex no on the mission's repository or the worktree still stops auto-approval.
            (
                Codex,
                [&tree, &tree],
                Some(&repo),
                Some(&repo),
                vec![(Codex, repo.as_path(), no)],
                false,
            ),
            (
                Codex,
                [&tree, &tree],
                Some(&repo),
                Some(&repo),
                vec![(Codex, tree.as_path(), no)],
                false,
            ),
            // A regular moved session from `repo` into `tree` also honors a Codex no on `repo`.
            (
                Codex,
                [&repo, &tree],
                None,
                Some(&repo),
                vec![(Codex, repo.as_path(), no)],
                false,
            ),
            // Mission in a subfolder below the repo root: do not escalate trust to the whole repo.
            (
                Codex,
                [&tree_below, &tree_below],
                Some(&below),
                Some(&repo),
                vec![],
                false,
            ),
            (
                Claude,
                [&tree_below, &tree_below],
                Some(&below),
                Some(&repo),
                vec![],
                false,
            ),
            // If a login already trusts the wider repo, the subfolder mission can still use it.
            (
                Codex,
                [&tree_below, &tree_below],
                Some(&below),
                Some(&repo),
                vec![(Codex, repo.as_path(), yes)],
                true,
            ),
            // Antigravity asks only about the subfolder checkout itself.
            (
                Antigravity,
                [&tree_below, &tree_below],
                Some(&below),
                None,
                vec![],
                true,
            ),
            // Moving to a sibling worktree of the mission's repo keeps that repo authorized.
            (
                Codex,
                [&tree, &sibling],
                Some(&repo),
                Some(&repo),
                vec![],
                true,
            ),
            // Moving to an unrelated folder still needs a login that trusts it.
            (Codex, [&tree, &other], Some(&repo), None, vec![], false),
            // A mission pointing at a different repo does not authorize `repo`.
            (
                Codex,
                [&tree, &tree],
                Some(&alien),
                Some(&repo),
                vec![],
                false,
            ),
        ];
        for (client, places, mission_folder, root, said, expected) in cases {
            for moves in [false, true] {
                let found =
                    answers_for_with_mission(moves, *client, *places, *mission_folder, *root, said);
                if found.0 != *expected {
                    wrong.push((
                        *client,
                        *places,
                        *mission_folder,
                        *root,
                        said.clone(),
                        found,
                    ));
                }
            }
        }
        // The mission itself starts at the root of another linked worktree.
        for moves in [false, true] {
            let answers =
                |client, mission: &Path, root: &Path, said: &[(ProviderKind, &Path, bool)]| {
                    answers_for_with_mission(
                        moves,
                        client,
                        [&tree, &tree],
                        Some(mission),
                        Some(root),
                        said,
                    )
                    .0
                };
            for client in [Codex, Claude] {
                assert!(answers(client, &sibling, &repo, &[]));
                assert!(!answers(client, &sibling_below, &repo, &[]));
                assert!(!answers(client, &sibling, &sibling, &[]));
            }
            for refused in [&repo, &sibling, &tree] {
                assert!(!answers(Codex, &sibling, &repo, &[(Codex, refused, no)]));
            }
            // A move outside this repository uses the new folder's own trust record.
            let outside = answers_for_with_mission(
                moves,
                Codex,
                [&tree, &other],
                Some(&sibling),
                None,
                &[(Codex, &sibling, no), (Codex, &other, yes)],
            );
            assert!(outside.0);
        }
        // On rotation from Claude to Codex, a Codex `untrusted` beats a Claude `trusted`.
        let rotated_declined = answers_for_with_mission(
            true,
            Codex,
            [&tree, &tree],
            Some(&repo),
            Some(&repo),
            &[(Claude, repo.as_path(), yes), (Codex, repo.as_path(), no)],
        );
        assert!(
            !rotated_declined.0,
            "Codex untrusted must beat Claude trusted on rotation: {rotated_declined:?}"
        );
        assert!(wrong.is_empty(), "{wrong:#?}");

        // A symlinked mission folder (with or without trailing slash) authorizes the canonical
        // repo root, and catches an `untrusted` entry saved under the symlink spelling on both
        // launch and rotation.
        let link = top.join("repo-link");
        let link_slashed = PathBuf::from(format!("{}/", text(&link)));
        vapor_os::update::symlink(&repo, &link).unwrap();
        let tree_link = top.join("tree-link");
        vapor_os::update::symlink(&tree, &tree_link).unwrap();
        for moves in [false, true] {
            for mission_path in [&link, &link_slashed] {
                let allowed = answers_for_with_mission(
                    moves,
                    Codex,
                    [&tree, &tree],
                    Some(mission_path),
                    Some(&repo),
                    &[],
                );
                assert!(
                    allowed.0,
                    "symlinked mission folder ({mission_path:?}, moves={moves}) should answer: \
                     {allowed:?}"
                );
                let declined = answers_for_with_mission(
                    moves,
                    Codex,
                    [&tree, &tree],
                    Some(mission_path),
                    Some(&repo),
                    &[(Claude, repo.as_path(), yes), (Codex, link.as_path(), no)],
                );
                assert!(
                    !declined.0,
                    "untrusted under symlink spelling ({mission_path:?}, moves={moves}) must \
                     wait: {declined:?}"
                );
            }
            // Moved or canonicalized sessions preserve `origin`'s symlink spellings for Codex
            // `untrusted` checks.
            for (places, mission, root, declined_key, label) in [
                (
                    [link.as_path(), tree.as_path()],
                    None,
                    Some(repo.as_path()),
                    link.as_path(),
                    "moved symlinked repo to worktree",
                ),
                (
                    [link.as_path(), below.as_path()],
                    None,
                    Some(repo.as_path()),
                    link.as_path(),
                    "moved symlinked repo to subfolder",
                ),
                (
                    [link.as_path(), repo.as_path()],
                    None,
                    Some(repo.as_path()),
                    link.as_path(),
                    "canonicalized same folder on rotation",
                ),
                (
                    [tree_link.as_path(), tree_below.as_path()],
                    Some(repo.as_path()),
                    Some(repo.as_path()),
                    tree_link.as_path(),
                    "moved symlinked mission worktree to subfolder",
                ),
            ] {
                let declined = answers_for_with_mission(
                    moves,
                    Codex,
                    places,
                    mission,
                    root,
                    &[(Codex, declined_key, no)],
                );
                assert!(
                    !declined.0,
                    "{label} (moves={moves}) must honor Codex untrusted: {declined:?}"
                );
            }
        }

        // A symlink inside a repository pointing out to an unrelated non-git directory (or
        // HOME) cannot borrow the repository's trust.
        let escape = repo.join("escape");
        vapor_os::update::symlink(&other, &escape).unwrap();
        for client in [Codex, Claude, Antigravity] {
            for moves in [false, true] {
                let escaped = answers_for_with_mission(
                    moves,
                    client,
                    [&tree, &escape],
                    Some(&repo),
                    None,
                    &[],
                );
                assert!(
                    !escaped.0,
                    "symlink escape out of mission repo ({client:?}, moves={moves}) must wait: \
                     {escaped:?}"
                );
            }
        }

        // A home directory kept in git is never promoted into `roots` even for a mission.
        let home_repo = top.join("fake-home");
        let home_tree = top.join("fake-home-tree");
        let home_entry = home_repo.join(".git/worktrees/home-tree");
        for folder in [&home_repo, &home_tree, &home_entry] {
            fs::create_dir_all(folder).unwrap();
        }
        fs::write(home_entry.join("commondir"), "../..\n").unwrap();
        fs::write(home_entry.join("gitdir"), text(&home_tree.join(".git"))).unwrap();
        fs::write(
            home_tree.join(".git"),
            format!("gitdir: {}\n", text(&home_entry)),
        )
        .unwrap();
        let home_folders = session_folders_for(
            &text(&home_tree),
            &text(&home_tree),
            Some(&text(&home_repo)),
            Some(&home_repo),
        );
        assert!(
            !home_folders
                .roots
                .iter()
                .any(|root| Path::new(root) == home_repo),
            "home repo must never be auto-trusted: {home_folders:?}"
        );
        // A symlink inside a repo pointing to a non-git HOME also leaves `other_roots` empty.
        let non_git_home = top.join("plain-home");
        fs::create_dir_all(&non_git_home).unwrap();
        let escape_home = repo.join("escape-home");
        vapor_os::update::symlink(&non_git_home, &escape_home).unwrap();
        let escaped_home = session_folders_for(
            &text(&tree),
            &text(&escape_home),
            Some(&text(&repo)),
            Some(&non_git_home),
        );
        assert!(
            escaped_home.roots.is_empty() && escaped_home.other_roots.is_empty(),
            "symlink escape to HOME must have no authorized roots: {escaped_home:?}"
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
        let poll = |watch: &mut CopyWatch, now| watch.poll(now, &cwd, every, || None);

        // Nothing turns up: it looks every `every`, then gives up once, without an id.
        let mut empty = watch(Some(dir.join("profile")));
        assert_eq!(poll(&mut empty, start), None);
        assert_eq!(poll(&mut empty, start + every / 2), None);
        assert_eq!(poll(&mut empty, start + COPY_WATCH_FOR - every), None);
        assert_eq!(
            poll(&mut empty, start + COPY_WATCH_FOR),
            Some((original.into(), None))
        );
        assert_eq!(poll(&mut empty, start + COPY_WATCH_FOR * 2), None);

        // With nothing to look in, it gives up at once.
        let mut blind = watch(None);
        assert_eq!(poll(&mut blind, start), Some((original.into(), None)));
        assert_eq!(poll(&mut blind, start + every), None);

        // The copy turns up: it is named once.
        let profile = dir.join("profile");
        let projects = profile.join("projects").join(claude::slug_for_cwd(&cwd));
        std::fs::create_dir_all(&projects).unwrap();
        let mut found = watch(Some(profile.clone()));
        assert_eq!(poll(&mut found, start), None);
        std::fs::write(
            projects.join(format!("{copy}.jsonl")),
            format!("{{\"type\":\"session-owner\",\"via\":\"login\",\"sessionId\":\"{copy}\"}}\n"),
        )
        .unwrap();
        assert_eq!(poll(&mut found, start + every / 2), None, "not yet due");
        assert_eq!(
            poll(&mut found, start + every),
            Some((original.into(), Some(copy.into())))
        );
        assert_eq!(poll(&mut found, start + COPY_WATCH_FOR), None);

        // Another session made a copy in the same moment. The client knows which one is its own.
        let other = "0f8e6c1a-cccc-4bbb-8ccc-0123456789ab";
        std::fs::write(
            projects.join(format!("{other}.jsonl")),
            format!("{{\"type\":\"session-owner\",\"via\":\"login\",\"sessionId\":\"{other}\"}}\n"),
        )
        .unwrap();
        let mut told = watch(Some(profile));
        assert_eq!(poll(&mut told, start), None);
        let mut ask = |now, open: &str| told.poll(now, &cwd, every, || Some(open.into()));
        assert_eq!(ask(start + every, original), None, "it waits for an answer");
        assert_eq!(
            ask(start + every * 2, copy),
            Some((original.into(), Some(copy.into())))
        );
    }

    #[test]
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

    #[derive(Clone, Default)]
    struct FakeChild {
        killed: Arc<AtomicBool>,
        exited: Arc<AtomicBool>,
        pid: Option<u32>,
        on_poll: Option<Arc<dyn Fn() + Send + Sync>>,
    }

    impl std::fmt::Debug for FakeChild {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("FakeChild")
                .field("pid", &self.pid)
                .finish_non_exhaustive()
        }
    }

    impl portable_pty::ChildKiller for FakeChild {
        fn kill(&mut self) -> io::Result<()> {
            self.killed.store(true, Ordering::Relaxed);
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            Box::new(self.clone())
        }
    }

    impl Child for FakeChild {
        fn try_wait(&mut self) -> io::Result<Option<portable_pty::ExitStatus>> {
            if let Some(poll) = self.on_poll.take() {
                poll();
            }
            Ok(
                (self.exited.load(Ordering::Relaxed) || self.killed.load(Ordering::Relaxed))
                    .then(|| portable_pty::ExitStatus::with_exit_code(0)),
            )
        }

        fn wait(&mut self) -> io::Result<portable_pty::ExitStatus> {
            Ok(portable_pty::ExitStatus::with_exit_code(0))
        }

        fn process_id(&self) -> Option<u32> {
            self.pid
        }
    }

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
        // An extra byte rules out the receipt even when it is valid JSON
        // whitespace. A second record can start beyond the byte cap.
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.resize(64 * 1024, b' ');
        std::fs::write(&path, &bytes).unwrap();
        let said = ClaudeSession {
            id: current.into(),
            idle: true,
            folder: cwd.into(),
        };
        assert_eq!(reader.claude_session(), Some(said));
        bytes.push(b' ');
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(reader.claude_session(), None);
        bytes.push(b'{');
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(reader.claude_session(), None);
        // A worktree has a project of its own. A folder below the session's has none.
        for (works_in, files_in) in [
            ("/tmp/example/.claude/worktrees/export", None),
            ("/tmp/example/src", Some(cwd)),
        ] {
            let filed = claude::slug_for_cwd(files_in.unwrap_or(works_in));
            let log = dir.path().join("projects").join(filed);
            std::fs::create_dir_all(&log).unwrap();
            let log = log.join(format!("{current}.jsonl"));
            std::fs::write(&log, "{}\n").unwrap();
            let receipt = serde_json::json!({
                "pid": 12345, "cwd": works_in, "sessionId": current, "status": "busy",
            });
            std::fs::write(&path, receipt.to_string()).unwrap();
            let log = log.canonicalize().unwrap();
            assert_eq!(reader.resolve_path(Instant::now()), Some(log), "{works_in}");
        }
        receipt(98765, other);
        assert_eq!(reader.resolve_path(Instant::now()), None);
        receipt(12345, other);
        reader.started_at = SystemTime::now() + Duration::from_secs(60);
        assert_eq!(reader.resolve_path(Instant::now()), None);
    }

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
        reader.last = Some((stage::TranscriptRevision::read(&stale).unwrap(), None));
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
        let full = live.with_file_name("transcript_full.jsonl");
        fs::write(&full, "{}\n").unwrap();
        let observed = reader.antigravity_writer(vec![live.clone()]).unwrap();
        assert_eq!(
            reader.antigravity_writer(vec![full.clone()]).unwrap(),
            observed
        );
        assert_eq!(
            reader
                .antigravity_writer(vec![full.clone(), live.clone()])
                .unwrap(),
            observed
        );
        assert!(
            reader
                .antigravity_writer(vec![path.clone(), full.clone()])
                .is_err()
        );
        fs::remove_file(&live).unwrap();
        assert!(reader.antigravity_writer(vec![full.clone()]).is_err());
        match vapor_os::update::symlink(&path, &live) {
            Ok(()) => {
                assert!(reader.antigravity_writer(vec![full]).is_err());
                fs::remove_file(&live).unwrap();
            }
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::Unsupported),
        }
        fs::write(&live, "{}\n").unwrap();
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
        assert_eq!(reader.antigravity_writer(Vec::new()).unwrap(), observed);
        // A different file at the old path cannot stand in for the closed writer.
        let full = live.with_file_name("transcript_full.jsonl");
        fs::rename(&full, live.with_file_name("closed.jsonl")).unwrap();
        fs::write(&full, "{}\n").unwrap();
        assert!(reader.antigravity_writer(Vec::new()).is_err());
        // A different conversation releases the old refusal and its writer.
        reader.set_native_id(None);
        reader.set_native_id(Some(current));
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
            action,
            completed: None,
            generation: 0,
            submission: Submission::Submitted,
        };
        let carry = || {
            let path = reader.active_path().unwrap();
            // The first read of a long file happens on a thread, unless somebody waits for it.
            let _ = vapor_providers::completed_turn::read_completed_turn(reader.provider, &path);
            let window = read_limit_tail(reader.provider, &path).unwrap();
            pending.carry(&reader, true, window.for_automation())
        };
        // The client refused before it wrote the handoff down. The work still goes on.
        assert!(matches!(
            carry(),
            Some((stage::HandoffAction::Resume, None))
        ));
        fs::write(&path, concat!(
            r#"{"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","created_at":"2026-01-01T00:00:00Z","tool_calls":[{"name":"edit"}]}"#, "\n"
        )).unwrap();
        assert!(
            carry().is_none(),
            "do not replay the previous client's work"
        );
        let row = |mut step: serde_json::Value| {
            step["status"] = "DONE".into();
            step["created_at"] = "2026-01-01T00:00:00Z".into();
            format!("{step}\n")
        };
        // The client puts a frame around what was typed.
        let handoff = row(serde_json::json!({
            "type": "USER_INPUT", "source": "USER_EXPLICIT",
            "content": format!(
                "<USER_REQUEST>\n{}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe time.\n</ADDITIONAL_METADATA>",
                typed_input::join_lines(&pending.bundle.continuation_prompt),
            ),
        }));
        let refused = row(serde_json::json!({
            "type": "ERROR_MESSAGE", "source": "SYSTEM", "error": "quota exceeded",
        }));
        fs::write(&path, format!("{handoff}{refused}")).unwrap();
        assert!(
            matches!(carry(), Some((stage::HandoffAction::Resume, None))),
            "the client did none of the work"
        );
        // Work that is longer than the part that was read is still work.
        let step = row(serde_json::json!({
            "type": "GENERIC", "source": "MODEL", "content": "made-up output ".repeat(400),
        }));
        let work = step.repeat(5 * 1024 * 1024 / step.len());
        fs::write(&path, format!("{handoff}{work}{refused}")).unwrap();
        assert!(carry().is_none(), "do not start the long work again");
        // Only a client without a file did nothing.
        assert!(pending.carry(&reader, true, None).is_none());
        assert!(matches!(
            pending.carry(&reader, false, None),
            Some((stage::HandoffAction::Resume, None))
        ));
    }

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
            cwd_program: ("claude".into(), None),
            launch: Launch {
                model: None,
                explicit_id: None,
                named: None,
                started_at: SystemTime::now(),
                collect: false,
                index_metadata: false,
            },
            agy: None,
            session_access: None,
            native_id: vapor_providers::trail::new_claude_id(&[]),
            trail_source: None,
            conversation_source: None,
            master: pair.master,
            writer: Arc::new(Mutex::new(Box::new(written.clone()))),
            child: Box::new(FakeChild::default()),
            rx,
            wake_tx,
            reads: Arc::clone(&reads),
            absorbed_reads: 0,
            codex_start: codex_start::Startup::default(),
            eof_seen: false,
            readings: readings::Readings::default(),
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
            draft_aside: false,
            native_status: false,
            report_epoch: 0,
            progress_seq: 0,
            native_progress: None,
            native_dialog_progress: None,
            stop_screen: Cell::new(None),
            refused: Cell::new(false),
            declinable: Cell::new(None),
            limit_background_grace: Pace::default().limit_background_grace,
            reported: None,
            answered: Cell::new(None),
            screen_reset: false,
            opening_history: None,
            blocked_handoff: None,
            keeper: None,
            paste_screen: None,
            skip_handoff: false,
            settings: None,
            heartbeat: None,
            enters_written: Cell::new(0),
            copier: AccountCopier::new(false, None, now, Pace::default()),
            copy_watch: None,
            known_conversations: None,
            login_lookup: None,
            leaves: None,
            placement: Vec::new(),
            redraw_restore: None,
            doubts: Default::default(),
            looks: Default::default(),
            paid: Default::default(),
            resumed: None,
            forks: false,
            copy_asked_at: None,
            choice_audit: Default::default(),
            review_route: ReviewRoute::Terminal,
            launch_notice: None,
            adds: Vec::new(),
            imports_lookup: None,
            imports_answer: None,
        };
        let tx = ScriptedReader { reads, tx };
        pty.draw(vapor_vt::samples::CLAUDE_IDLE.as_bytes());
        let pace = Pace {
            enter_delay: Duration::from_millis(1),
            ..Pace::default()
        };
        (pty, tx, written, pace)
    }

    #[test]
    fn a_recovered_question_counts_before_the_original_size_returns() {
        let (mut client, _reader, written, _) = idle_handoff_client();
        let mut config = RunnerConfig::new(ProviderKind::Claude, "/");
        config.pace.idle_settle = Duration::ZERO;
        let (tx, rx) = mpsc::channel();
        let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory())
            .with_event_callback(move |event| {
                if let PoolEvent::ScreenRedrawn(redraw) = event {
                    tx.send((redraw.why, redraw.helped)).unwrap();
                }
            });
        let observe = |client: &mut LivePty| {
            let view = ScreenView::read(client);
            runner.look_again(client, &view, None, |_| None)
        };
        client
            .draw(b"\x1b[2J\x1b[H\x1b]7501;state=blocked:app=claude-code:msg=ZGlhbG9nIG9wZW4=\x07");
        assert!(observe(&mut client));
        assert!(client.redraw_restore.is_some());

        // Neither a blank screen nor an incomplete frame proves recovery.
        client.draw(b"\x1b[2J\x1b[H");
        assert!(!observe(&mut client));
        assert!(rx.try_recv().is_err());
        client.draw(b"\x1b[?2026h");
        client.draw(vapor_vt::samples::CLAUDE_ACCOUNT_COPY_CONFIRM.as_bytes());
        assert!(!observe(&mut client));
        assert!(rx.try_recv().is_err());
        client.draw(b"\x1b[?2026l");
        assert!(ScreenView::read(&client).account_copy.is_some());
        assert!(!observe(&mut client));
        assert_eq!(rx.try_recv(), Ok((vapor_proto::ScreenDoubt::Dialog, true)));
        assert!(client.redraw_restore.is_some());
        client.redraw_restore = Some(Instant::now());
        assert!(client.regains(runner.size.get()));
        client.draw(vapor_vt::samples::CLAUDE_ACCOUNT_COPY_CONFIRM.as_bytes());
        assert!(!observe(&mut client));
        assert!(rx.try_recv().is_err());
        assert_eq!(written.text(), "");
    }

    #[test]
    fn resets_and_switches_check_continue_turns_before_paste_and_enter() {
        use vapor_proto::settings::Saved;
        struct StopAfterPaste(BufWriter, PathBuf);
        impl Write for StopAfterPaste {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                let count = self.0.write(bytes)?;
                std::fs::write(&self.1, r#"{"continue-turns":false}"#)?;
                Ok(count)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        for (switched, stop_first) in [(false, true), (false, false), (true, true), (true, false)] {
            let home = tempfile::tempdir().unwrap();
            let path = home.path().join(Saved::FILE);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            if stop_first {
                std::fs::write(&path, r#"{"continue-turns":false}"#).unwrap();
            }
            let (mut pty, _output, written, _) = idle_handoff_client();
            let mut config = RunnerConfig::new(ProviderKind::Claude, "/work");
            config.pace.enter_delay = Duration::ZERO;
            pty.settings = Some(
                settings::Reader::start(
                    &config,
                    settings::Permissions::default(),
                    false,
                    Some(home.path().to_owned()),
                    |_| None,
                )
                .unwrap(),
            );
            pty.writer = Arc::new(Mutex::new(Box::new(StopAfterPaste(written.clone(), path))));
            if switched {
                let delivery = pty
                    .deliver_prompt_with_timing(
                        CONTINUE_PROMPT,
                        &mut Vec::new(),
                        Duration::ZERO,
                        Duration::ZERO,
                        false,
                        || false,
                    )
                    .unwrap();
                assert_eq!(delivery, PromptDelivery::Paused { typed: !stop_first });
                assert_eq!(
                    delivery.blocked("login", false).unwrap().kind,
                    AttentionKind::Limit
                );
            } else {
                let router = InputRouter::new(Arc::clone(&pty.writer));
                assert!(
                    !pty.continue_the_turn(&mut Vec::new(), router.typing(), &config)
                        .unwrap()
                );
                assert_eq!(
                    pty.blocked_handoff.as_ref().unwrap().kind,
                    AttentionKind::Limit
                );
            }
            assert_eq!(
                written.text(),
                if stop_first { "" } else { CONTINUE_PROMPT }
            );
            assert_eq!(pty.enters_written.get(), 0);
        }
    }

    /// What Claude writes beside its limit menu when a helper ends, up to the next frame.
    const HELPER_ENDED: &str = "\x1b]7501;state=clear:id=a1\x07\
        \x1b]7501;state=blocked:app=claude-code:msg=ZGlhbG9nIG9wZW4=\x07\x1b[?2026h";

    #[test]
    fn what_a_client_draws_while_its_settings_are_read_is_not_the_persons_no() {
        let home = tempfile::tempdir().unwrap();
        let (mut pty, output, ..) = idle_handoff_client();
        let config = RunnerConfig::new(ProviderKind::Claude, "/work");
        let permissions = settings::Permissions::default();
        let folder = Some(home.path().to_owned());
        let reader = settings::Reader::start(&config, permissions, false, folder, |_| None);
        pty.settings = Some(reader.unwrap());
        for row in 1..20 {
            // Claude reports the end of a helper and draws its screen again, all in one read.
            let ended = format!("{HELPER_ENDED}\x1b[{row};1HA helper ended\x1b[?2026l\x1b[0m");
            let ended = || PtyEvent::Output(ended.clone().into_bytes());
            output.send(ended()).unwrap();
            // The answer can come before the frame is read.
            let handoff = pty.handoff_allowed(&mut io::sink(), false).unwrap();
            assert_ne!(handoff, Allowed::No, "{row}");
            output.send(ended()).unwrap();
            assert!(pty.switching_allowed(&mut io::sink()).unwrap(), "{row}");
        }
        pty.skip_handoff = true;
        let handoff = pty.handoff_allowed(&mut io::sink(), false).unwrap();
        assert_eq!(handoff, Allowed::No);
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
    fn leaving_the_loop_withdraws_a_request_whose_answer_expired() {
        let (mut pty, _reader, written, _) = idle_handoff_client();
        let start = Instant::now() - Duration::from_secs(10);
        let approver = approved_sample(&mut pty, start, Pace::default());
        let told = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&told);
        let runner = PtySessionRunner::new(
            RunnerConfig::new(ProviderKind::Claude, "/"),
            LocalPoolStore::in_memory(),
        )
        .with_event_callback(move |event| {
            if let PoolEvent::ApprovalUpdated(record) = event {
                seen.lock()
                    .unwrap()
                    .push((record.state, record.withdrawn_on));
            }
        });
        let mut approver = runner.guard_approver(approver);
        let step = sample_step(&mut approver, &pty, start + Duration::from_millis(400));
        pty.send_approval_key(step.keys.unwrap(), || true, &mut approver);
        assert!(written.text().is_empty());
        let mut expired = sample_step(&mut approver, &pty, Instant::now());
        approver
            .report_approval(
                expired.records.pop().unwrap(),
                &pty,
                &mut io::sink(),
                &mut None,
            )
            .unwrap();
        // Leave the loop before a final screen can be read.
        drop(approver);
        assert_eq!(
            *told.lock().unwrap(),
            [
                (ApprovalState::Escalated, None),
                (
                    ApprovalState::Withdrawn,
                    Some(vapor_proto::WithdrawalEvent::Interrupted)
                ),
            ]
        );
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

    #[test]
    fn a_request_that_changes_while_it_is_drawn_opens_one_review_when_it_settles() {
        use crate::approvals::ApprovalMode;
        let (mut pty, _reader, _written, pace) = idle_handoff_client();
        let mut approver = Approver::new(ApprovalMode::Auto, SessionId("s".into()), pace);
        let start = Instant::now() - Duration::from_secs(1);
        let at = |ms| start + Duration::from_millis(ms);
        let (provider, menu, _, _) = approval_screens()[1];
        pty.provider = provider;
        pty.draw(menu.as_bytes());
        assert!(
            terminal_step(&mut approver, &mut pty, start)
                .judge
                .is_some()
        );
        // A different command appears before the intermediate one settles.
        for (ms, command) in [(2, "cargo check"), (8, "cargo fmt")] {
            pty.draw(menu.replace("cargo test", command).as_bytes());
            let step = terminal_step(&mut approver, &mut pty, at(ms));
            assert!(step.records.is_empty() && step.judge.is_none());
        }
        let step = terminal_step(&mut approver, &mut pty, at(26));
        assert!(step.judge.unwrap().1.contains("cargo fmt"));
    }

    // [queue.unsure] A status update cannot turn the surviving prefix into a new request.
    #[test]
    fn a_resized_menu_waits_for_the_whole_command() {
        use crate::approvals::ApprovalMode;
        let (mut pty, _reader, _written, pace) = idle_handoff_client();
        pty.provider = ProviderKind::Codex;
        let mut approver = Approver::new(ApprovalMode::Auto, SessionId("resize".into()), pace);
        let start = Instant::now();
        let menu = approval_screens()[1].1;
        let long = menu
            .replace("\x1b[H", "\x1b[H.\r\n")
            .replace("cargo test", &format!("ls{}&& echo more", " ".repeat(68)));
        pty.draw(long.as_bytes());
        assert!(
            ScreenView::read(&pty)
                .approval
                .unwrap()
                .summary
                .ends_with("echo more")
        );
        pty.resize(TermSize { rows: 24, cols: 70 });
        pty.draw(b"\x1b[1;1H*");
        let prefix = read_approval_request_lines(
            vapor_vt::ProviderKind::Codex,
            &pty.screen.visible_lines(),
            70,
        );
        assert_eq!(prefix.unwrap().summary, "ls");
        let view = ScreenView::read(&pty);
        assert!(view.approval.is_none());
        for ms in [0, 100] {
            let step = terminal_step(&mut approver, &mut pty, start + Duration::from_millis(ms));
            assert!(step.keys.is_none() && step.judge.is_none() && step.records.is_empty());
        }
        pty.draw(menu.as_bytes());
        assert_eq!(
            ScreenView::read(&pty).approval.unwrap().summary,
            "cargo test"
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

    #[test]
    fn synchronized_redraws_cannot_starve_an_unchanged_menu_or_its_confirmation() {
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

    #[test]
    fn a_menu_replaced_and_restored_in_one_read_needs_another_answer() {
        use crate::approvals::{ApprovalMode, answers::Answers};
        use vapor_notify::menu::Answer;
        use vapor_vt::samples::{CLAUDE_COMMAND_APPROVAL as MENU, CLAUDE_WORKING};

        for (chunk, replaced) in [
            (format!("{CLAUDE_WORKING}{MENU}"), true),
            (format!("{}{MENU}", different_menu(MENU)), true),
            (
                format!("\x1b[?2026h{CLAUDE_WORKING}\x1b[?2026l{MENU}"),
                true,
            ),
            ("\x1b[5;2Htest\x1b[5;2Hecho".to_owned(), true),
            // The terminal never displayed this work frame.
            (
                format!("\x1b[?2026h{CLAUDE_WORKING}{MENU}\x1b[?2026l"),
                false,
            ),
        ] {
            let (mut pty, _reader, written, pace) = idle_handoff_client();
            let answers = Answers::default();
            let reports = answers.subscribe();
            let mut approver = Approver::new(ApprovalMode::Off, SessionId("s".into()), pace)
                .with_answers(answers.clone());
            let start = Instant::now();
            pty.draw(MENU.as_bytes());
            let pass = |pty: &mut LivePty, approver: &mut Approver, ms| {
                let at = start + Duration::from_millis(ms);
                terminal_step(approver, pty, at);
                let view = ScreenView::read(pty);
                let frame = pty.approval_frame(&view, at);
                if let Some(key) = approver.person_key(|| Some(ms), frame, true, &pty.modes) {
                    let sent = pty.send_keys_if(key, || {
                        assert!(pty.writer.try_lock().is_err());
                        approver.person_key_current(|| Some(ms))
                    });
                    approver.person_key_written(sent);
                }
            };
            pass(&mut pty, &mut approver, 0);
            pass(&mut pty, &mut approver, 50);
            let first = reports.borrow().menu.as_ref().unwrap().id;
            answers.give(Answer::new(first, true, 50));
            pty.reads.fetch_add(1, Ordering::Release);
            LimitTurns::default().absorb_output(&mut pty, chunk.as_bytes(), false, &mut approver);
            pass(&mut pty, &mut approver, 60);
            pass(&mut pty, &mut approver, 110);
            let report = reports.borrow();
            assert_eq!(
                report.took.map(|t| (t.id, t.pressed)),
                Some((first, !replaced))
            );
            if replaced {
                assert_eq!(written.text(), "");
                assert!(report.menu.as_ref().unwrap().id > first);
            } else {
                assert_eq!(written.text(), "\r");
                assert!(report.menu.is_none());
            }
        }
    }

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

    // [settings.now]
    #[test]
    fn a_launch_question_checks_its_own_setting_again_before_enter() {
        use vapor_proto::settings::Saved;
        use vapor_vt::samples::{CODEX_FOLDER_QUESTION, FOLDER};

        for folder in [true, false] {
            for stop in [true, false] {
                let home = tempfile::tempdir().unwrap();
                let approvals = ApprovalSettings::path(home.path());
                std::fs::create_dir_all(approvals.parent().unwrap()).unwrap();
                let (mut pty, _reader, written, pace) = idle_handoff_client();
                let config = RunnerConfig::new(pty.provider, FOLDER);
                pty.settings = Some(
                    settings::Reader::start(
                        &config,
                        settings::Permissions::default(),
                        false,
                        Some(home.path().to_owned()),
                        |_| None,
                    )
                    .unwrap(),
                );
                let mut view = ScreenView::default();
                if folder {
                    pty.provider = ProviderKind::Codex;
                    pty.draw(CODEX_FOLDER_QUESTION.as_bytes());
                    view = ScreenView::read(&pty);
                    assert!(view.folder_question.is_some());
                } else {
                    view.account_copy = Some(AccountCopyQuestion {
                        stage: vapor_vt::AccountCopyStage::OtherAccount,
                        login: "user@example.com".into(),
                        selected: 2,
                        accept: 2,
                        choice_count: 3,
                    });
                }
                let now = Instant::now();
                let mut answerer = FolderAnswerer::new(true, vec![FOLDER.into()], now, pace);
                pty.copier = AccountCopier::new(true, Some("user@example.com".into()), now, pace);
                let mut read = |at| {
                    while !pty.check_launch_settings(&view, &mut answerer, &mut None) {}
                    pty.answer_folder(at, &mut answerer, view.folder_question.as_ref(), None);
                    pty.answer_copy(at, view.account_copy.as_ref(), None);
                };
                read(now);
                assert_eq!(written.text(), "");
                let saved = home.path().join(Saved::FILE);
                if folder == stop {
                    std::fs::write(&approvals, r#"{"mode":"off"}"#).unwrap();
                } else {
                    std::fs::write(&saved, r#"{"switch-logins":false}"#).unwrap();
                }
                read(now + Duration::from_secs(1));
                assert_eq!(written.text(), if stop { "" } else { "\r" });
                std::fs::write(&approvals, "{}").unwrap();
                std::fs::write(&saved, "{}").unwrap();
                read(now + Duration::from_secs(2));
                assert_eq!(written.text(), if stop { "" } else { "\r" });
            }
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

    /// Reports of background work once ended the question to the pool, and a session stood at
    /// its weekly menu for hours while a workflow ran on.
    #[test]
    fn an_answer_survives_reports_beside_the_refusal_but_not_a_turn_or_a_question() {
        let limits = [
            (
                ProviderKind::Claude,
                vapor_vt::samples::CLAUDE_LIMIT_MENU,
                vapor_vt::samples::CLAUDE_WORKING,
            ),
            (
                ProviderKind::Claude,
                vapor_vt::samples::CLAUDE_LIMIT_WAIT,
                vapor_vt::samples::CLAUDE_WORKING,
            ),
            (
                ProviderKind::Codex,
                vapor_vt::samples::CODEX_USAGE_LIMIT,
                vapor_vt::samples::CODEX_WORKING,
            ),
            (
                ProviderKind::Antigravity,
                vapor_vt::samples::ANTIGRAVITY_USAGE_LIMIT,
                vapor_vt::samples::ANTIGRAVITY_WORKING,
            ),
        ];
        for (provider, limit, working) in limits {
            let finished = format!("{working}{limit}");
            for (output, expected) in [
                ("\x1b]0;title\x07", Some(42)),
                ("\x1b]7501;state=working:id=workflow\x07", Some(42)),
                (
                    "\x1b]7501;state=working\x07\x1b]7501;state=idle\x07",
                    Some(42),
                ),
                (finished.as_str(), None),
                ("\x1b]7501;state=blocked:kind=question\x07", None),
            ] {
                let (mut active, reader, ..) = idle_handoff_client();
                active.provider = provider;
                active.draw(limit.as_bytes());
                let router = InputRouter::new(Arc::clone(&active.writer));
                // A read already completed when the reply arrives must be drawn first.
                let bytes = output.as_bytes().to_vec();
                reader.send(PtyEvent::Output(bytes.clone())).unwrap();
                let mut host = Vec::new();
                let result = active
                    .ask_at_limit(&mut host, false, &router, 0, |reply| reply.send(42))
                    .unwrap();
                assert_eq!(result, expected, "{provider:?} {output:?}");
                assert_eq!(host, bytes);
            }
        }
    }

    // [limit.switch] The reader can publish a frame as the terminal takes the pool's answer.
    #[test]
    fn an_answer_racing_a_workflow_report_is_judged_after_the_report() {
        use vapor_vt::samples::{CLAUDE_LIMIT_HISTORY, CLAUDE_LIMIT_MENU, CLAUDE_WORKING};
        let report = "\x1b]7501;state=working:id=workflow:app=claude-code:progress=1\x07";
        for limit in [CLAUDE_LIMIT_MENU, CLAUDE_LIMIT_HISTORY] {
            let another_turn = format!("{CLAUDE_WORKING}{limit}");
            for (output, next, expected) in [
                (report, None, Some(42)),
                (CLAUDE_WORKING, None, None),
                (another_turn.as_str(), None, None),
                (CLAUDE_WORKING, Some(limit), None),
                ("\x1b]7501;state=blocked:kind=question\x07", None, None),
            ] {
                let (mut active, reader, ..) = idle_handoff_client();
                active.draw(limit.as_bytes());
                let original = ScreenView::read(&active).classification;
                assert!(is_stop_screen(original));
                let router = InputRouter::new(Arc::clone(&active.writer));
                let mut host = Vec::new();
                let mut answer = Some(42);
                let result = active
                    .wait_at_limit(&mut host, false, &router, 0, original, || {
                        let value = answer.take().expect("the pool answered only once");
                        for chunk in [Some(output), next].into_iter().flatten() {
                            reader
                                .send(PtyEvent::Output(chunk.as_bytes().to_vec()))
                                .unwrap();
                        }
                        Ok(value)
                    })
                    .unwrap();
                assert_eq!(result, expected, "{original:?} {output:?} {next:?}");
                // A new turn ends the wait. The next read belongs to the session loop.
                assert_eq!(host, output.as_bytes());
            }
        }
    }

    #[test]
    fn a_key_or_exit_during_a_split_report_cancels_an_answer_in_hand() {
        for exit in [false, true] {
            let (mut active, reader, ..) = idle_handoff_client();
            active.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
            let original = ScreenView::read(&active).classification;
            let router = InputRouter::new(Arc::clone(&active.writer));
            let mut host = FailingHost(|_| {
                if !exit {
                    router.forward(b"x");
                }
                false
            });
            let result = active
                .wait_at_limit(&mut host, false, &router, 0, original, || {
                    reader
                        .send(PtyEvent::Output(b"\x1b]7501;state=".to_vec()))
                        .unwrap();
                    reader.send(PtyEvent::Eof).unwrap();
                    Ok(42)
                })
                .unwrap();
            assert_eq!(result, None);
            assert_eq!(active.eof_seen, exit);
        }
    }

    #[test]
    fn an_answer_waits_for_the_rest_of_a_frame() {
        let (mut active, reader, ..) = idle_handoff_client();
        active.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
        let router = InputRouter::new(Arc::clone(&active.writer));
        let start = b"\x1b[?2026h\x1b[2J\x1b[H";
        let middle = b"\x1b]7501;state=working:id=workflow\x07";
        let rest = format!("{}\x1b[?2026l", vapor_vt::samples::CLAUDE_LIMIT_MENU);
        reader.send(PtyEvent::Output(start.to_vec())).unwrap();
        // Counted as a read only once it is drawn, so the terminal looks for the answer
        // while half of the frame is on the screen.
        reader.tx.send(PtyEvent::Output(middle.to_vec())).unwrap();
        let (sent, answer) = mpsc::channel();
        let mut host = FailingHost(|bytes| {
            if bytes == start {
                answer.recv().unwrap();
            } else if bytes == middle {
                reader.reads.fetch_add(1, Ordering::Release);
                let rest = PtyEvent::Output(rest.clone().into_bytes());
                reader.send(rest).unwrap();
            }
            false
        });
        let result = active
            .ask_at_limit(&mut host, false, &router, 0, move |reply| {
                reply.send(42);
                sent.send(()).unwrap();
            })
            .unwrap();
        assert_eq!(result, Some(42));
    }

    #[test]
    fn a_late_lease_goes_back_while_keys_and_output_stay_with_the_original() {
        struct Delayed {
            store: LocalPoolStore,
            reader: ScriptedReader,
            resume: Mutex<mpsc::Receiver<()>>,
            released: mpsc::Sender<LeaseToken>,
            terminal: std::thread::ThreadId,
        }

        impl PoolTransport for Delayed {
            fn list_accounts(&self) -> Result<Vec<AccountRecord>, String> {
                assert_ne!(self.terminal, std::thread::current().id());
                self.store.list_accounts()
            }
            fn acquire_lease(
                &self,
                req: AcquireLeaseRequest,
            ) -> Result<Option<vapor_proto::Lease>, String> {
                assert_ne!(self.terminal, std::thread::current().id());
                let lease = self.store.acquire_lease(req)?;
                self.reader
                    .send(PtyEvent::Output(b"\x1b]0;still drawing\x07".to_vec()))
                    .unwrap();
                self.resume
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
                Ok(lease)
            }
            fn renew_lease(&self, _: LeaseToken, _: u64) -> Result<bool, String> {
                unreachable!()
            }
            fn release_lease(&self, token: LeaseToken) -> Result<(), String> {
                self.store.release_lease(token)?;
                self.released.send(token).unwrap();
                Ok(())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let (mut active, reader, written, _) = idle_handoff_client();
        active.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
        let config = RunnerConfig::new(active.provider, dir.path().to_string_lossy());
        let store = LocalPoolStore::in_memory();
        store
            .upsert_account(claude_account(
                "claude:next",
                dir.path(),
                AccountReadiness::Ready,
            ))
            .unwrap();
        let (resume, wait) = mpsc::channel();
        let (released, returned) = mpsc::channel();
        let pool = Delayed {
            store,
            reader,
            resume: Mutex::new(wait),
            released,
            terminal: std::thread::current().id(),
        };
        let runner = PtySessionRunner::new(config, pool)
            .with_spawn_customizer(|_, _| panic!("the person canceled the switch"));
        let router = InputRouter::new(Arc::clone(&active.writer));
        let mut host = FailingHost(|bytes| {
            if bytes == b"\x1b]0;still drawing\x07" {
                router.forward(b"first");
                router.forward(b" second");
            }
            false
        });
        let mut rotation = InPlaceRotation::new(None);
        let (effects, _) = rotation.step(RotationInput::LimitDetected {
            now_secs: 1,
            watermark: None,
            reason: "limit".into(),
        });
        let failures = FailureReader::new(&active, &runner.config.cwd);
        let (outcome, ..) = runner
            .drive_rotation_effects(
                effects,
                &LeaseHeartbeat::default(),
                &mut rotation,
                &mut active,
                &mut None,
                &mut host,
                &mut None,
                &mut Vec::new(),
                &router,
                WalkEvidence {
                    launch_request: None,
                    waiting: &[],
                    agy_snapshot: None,
                    forward: None,
                    checkpoint: None,
                    source: stage::HandoffSource {
                        path: None,
                        action: stage::HandoffAction::Resume,
                        previous: None,
                    },
                    warning: false,
                    failure_id: None,
                    reader: &failures,
                    use_reserve: false,
                    anew: false,
                    input_at_detection: 0,
                },
            )
            .unwrap();
        assert!(outcome == WalkOutcome::Withdrawn);
        assert_eq!(rotation.phase(), RotationPhase::Running);
        assert_eq!(written.text(), "first second");
        assert!(router.has_draft());
        resume.send(()).unwrap();
        assert_eq!(
            returned.recv_timeout(Duration::from_secs(5)).unwrap(),
            LeaseToken(1)
        );
        assert!(runner.transport.store.snapshot().unwrap().leases.is_empty());
    }

    #[test]
    fn progress_while_the_replacement_asks_for_capabilities_keeps_the_original() {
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
            "switching off",
            "before enqueue",
            "clean exit before EOF",
            "end of output",
            "host input",
            "host input before detection",
            "screen",
            "typed replacement",
            "transcript",
            "Antigravity transcript",
            "native working",
            "native question",
            "native cycle",
            "title during the look",
            "workflow burst during the look",
            "half a frame",
            "helper ended",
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
            // The session takes the menu for the limit before it asks for a replacement.
            assert!(is_limit_state(ScreenView::read(&active).classification).is_some());
            // Background work reports on beside that menu, and the session still moves. So it
            // does when the client prints while Vapor looks at it, and the menu stands.
            let moves = matches!(
                progress,
                "none"
                    | "native working"
                    | "native cycle"
                    | "title during the look"
                    | "workflow burst during the look"
                    | "half a frame"
                    | "helper ended"
            );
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
            let mut current = FakeChild::default();
            let exited = Arc::clone(&current.exited);
            let later = original.clone();
            current.on_poll = match progress {
                "title during the look" => Some(&b"\x1b]0;still here\x07"[..]),
                "workflow burst during the look" => {
                    Some(&b"\x1b]7501;state=working:id=workflow\x07"[..])
                }
                "half a frame" => Some(&b"\x1b[?2026l"[..]),
                _ => None,
            }
            .map(|rest| -> Arc<dyn Fn() + Send + Sync> {
                let later = Mutex::new(later);
                Arc::new(move || {
                    // One more than eight passes of 128 reads. The terminal needs to keep
                    // reading between looks to reach the end of the reports.
                    let count = if progress == "workflow burst during the look" {
                        8 * 128 + 1
                    } else {
                        1
                    };
                    let reader = later.lock().unwrap();
                    for _ in 0..count {
                        reader.send(PtyEvent::Output(rest.to_vec())).unwrap();
                    }
                })
            });
            active.child = Box::new(current.clone());
            let candidate = FakeChild::default();
            rep.child = Box::new(candidate.clone());
            let typed = progress == "typed replacement";
            let replied = Arc::new(AtomicBool::new(false));
            let seen = Arc::clone(&replied);
            let redraw = original.clone();
            let router = InputRouter::new(Arc::clone(&active.writer));
            let input = Arc::clone(&router.input);
            // Hold the reader's completed chunk until after the routing decision.
            let (keys, queued) = mpsc::channel();
            if progress == "host input before detection" {
                keys.send(input.observe(b"draft")).unwrap();
            }
            let saved = dir.path().join(vapor_proto::settings::Saved::FILE);
            rep.writer = Arc::new(Mutex::new(Box::new(Reply(Some(Box::new(move || {
                seen.store(true, Ordering::Relaxed);
                if progress == "switching off" {
                    fs::write(saved, r#"{"switch-logins":false}"#).unwrap();
                }
                if progress == "host input" {
                    keys.send(input.observe(b"draft")).unwrap();
                }
                if progress == "before enqueue" {
                    redraw.reads.fetch_add(1, Ordering::Release);
                }
                // The child exited while the reader still holds the PTY open.
                if progress == "clean exit before EOF" {
                    exited.store(true, Ordering::Relaxed);
                }
                if progress == "end of output" {
                    redraw.send(PtyEvent::Eof).unwrap();
                } else if progress == "half a frame" {
                    redraw
                        .send(PtyEvent::Output(b"\x1b[?2026h".to_vec()))
                        .unwrap();
                } else if progress == "helper ended" {
                    let ended = format!("{HELPER_ENDED}\x1b[?2026l");
                    redraw.send(PtyEvent::Output(ended.into_bytes())).unwrap();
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
                } else if progress == "screen" || typed {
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
            // Every session reads its settings again at the last moment, and the client can
            // draw or end meanwhile.
            fs::create_dir_all(dir.path().join(".config/vapor")).unwrap();
            let reader = settings::Reader::start(
                &config,
                Permissions::default(),
                false,
                Some(dir.path().to_owned()),
                |_| None,
            )
            .unwrap();
            let initial = reader.request().blocking_recv().unwrap().0;
            // No settings worker to drain output on the session's behalf in this case.
            if progress != "workflow burst during the look" {
                active.settings = Some(reader.clone());
            }
            config.use_settings(reader, initial);
            let store = LocalPoolStore::in_memory();
            let lease = |account: &AccountRecord, exclude_accounts| {
                store.upsert_account(account.clone()).unwrap();
                store
                    .acquire_lease(AcquireLeaseRequest {
                        session_id: config.session_id.clone(),
                        host_id: config.host_id.clone(),
                        provider: account.provider,
                        tier: config.tier,
                        exclude_accounts,
                        allow_model_fallback: true,
                        allow_cross_provider: false,
                        has_queued_images: false,
                        ttl_secs: config.lease_ttl_secs,
                    })
                    .unwrap()
                    .unwrap()
            };
            let original_lease = lease(&active.account, vec![]);
            let candidate_lease = lease(&rep.account, vec![active.account.id.clone()]);
            let mut rotation = InPlaceRotation::new(Some(original_lease.clone()));
            let _ = rotation.step(RotationInput::LimitDetected {
                now_secs: 2,
                watermark: mark.clone(),
                reason: "limit".into(),
            });
            let (staged, _) = rotation.step(RotationInput::ReplacementLeased {
                now_secs: 3,
                lease: candidate_lease.clone(),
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
            // The live input router writes to the original until commit. Inject
            // the reducer's independent-session case at the driver boundary.
            if typed {
                let _ = rotation.step(RotationInput::ReplacementUserTyped { now_secs: 3 });
            }
            let [RotationEffect::StageAndSpawnReplacement { handoff, .. }] = staged.as_slice()
            else {
                panic!("expected one staged handoff")
            };
            let handoff = stage::write_handoff_json(&config.handoff_dir, handoff).unwrap();
            let (effects, _) = rotation.step(RotationInput::ReplacementAdmitted { now_secs: 4 });
            let runner = PtySessionRunner::new(config, store);
            let mut receipts = Vec::new();
            let before = active.account.id.clone();
            let mut host = Vec::new();
            let mut last_status = None;
            let (outcome, ..) = runner
                .drive_rotation_effects(
                    effects,
                    &LeaseHeartbeat::default(),
                    &mut rotation,
                    &mut active,
                    &mut Some(rep),
                    &mut host,
                    &mut last_status,
                    &mut receipts,
                    &router,
                    WalkEvidence {
                        launch_request: None,
                        waiting: &[],
                        agy_snapshot: None,
                        forward: None,
                        checkpoint: None,
                        source: stage::HandoffSource {
                            path: source_path.as_deref(),
                            action: stage::HandoffAction::Resume,
                            previous: None,
                        },
                        warning: false,
                        failure_id: None,
                        reader: &failures,
                        use_reserve: false,
                        anew: false,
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
            runner.finish_releases();
            let leases = runner.transport.snapshot().unwrap().leases;
            assert_eq!(current.killed.load(Ordering::Relaxed), moves, "{progress}");
            assert_eq!(
                candidate.killed.load(Ordering::Relaxed),
                !moves && !typed,
                "{progress}"
            );
            if moves {
                assert!(outcome == WalkOutcome::Committed);
                assert_eq!(rotation.swap_epoch(), SwapEpoch(1));
                assert_eq!(receipts.len(), 1);
                assert_eq!(leases, [candidate_lease]);
                continue;
            }
            assert_eq!(leases, [original_lease], "{progress}");
            assert_eq!(handoff.exists(), typed, "{progress}");
            assert_eq!(active.account.id, before);
            assert!(receipts.is_empty());
            assert_eq!(rotation.swap_epoch(), SwapEpoch(0));
            assert!(Arc::ptr_eq(&router.target.lock().unwrap(), &active.writer));
            if progress == "switching off" {
                assert!(outcome == WalkOutcome::Exhausted);
                assert!(runner.switch_misses.borrow().is_empty());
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
                    | "clean exit before EOF"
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
            if progress == "native question" {
                assert!(is_limit_state(ScreenView::read(&active).classification).is_none());
                assert!(
                    active
                        .step_to_limit_wait(router.selection())
                        .unwrap()
                        .is_none()
                );
                active.draw(b"\x1b]7501;state=idle\x07");
                assert!(is_limit_state(ScreenView::read(&active).classification).is_some());
            }
        }
    }

    #[test]
    fn claude_limit_dialog_with_native_dialog_open_rotates_and_steps_to_wait() {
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
                pty.step_to_limit_wait(router.selection()).unwrap(),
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
                    &LeaseHeartbeat::default(),
                    &mut rotation,
                    &mut active,
                    &mut Some(rep),
                    &mut host,
                    &mut last_status,
                    &mut receipts,
                    &router,
                    WalkEvidence {
                        launch_request: None,
                        waiting: &[],
                        agy_snapshot: None,
                        forward: None,
                        checkpoint: None,
                        source: stage::HandoffSource {
                            path: None,
                            action: stage::HandoffAction::Resume,
                            previous: None,
                        },
                        warning: false,
                        failure_id: None,
                        reader: &failures,
                        use_reserve: false,
                        anew: false,
                        input_at_detection: router.input_generation(),
                    },
                )
                .unwrap();
            assert!(outcome == WalkOutcome::Committed, "mode={mode}");
            assert_eq!(rotation.swap_epoch(), SwapEpoch(1));
        }
    }

    /// Lets the refusal on the screen stand for the whole grace period.
    fn outlast(pty: &LivePty) {
        let since = Instant::now().checked_sub(pty.limit_background_grace);
        pty.stop_screen.set(since);
    }

    #[test]
    fn a_limit_once_taken_stands_beside_background_work() {
        use vapor_vt::samples::{
            ANTIGRAVITY_IDLE, ANTIGRAVITY_USAGE_LIMIT, ANTIGRAVITY_WORKING, CLAUDE_IDLE,
            CLAUDE_LIMIT_MENU, CLAUDE_LIMIT_WAIT, CLAUDE_WORKING, CODEX_IDLE, CODEX_USAGE_LIMIT,
            CODEX_WORKING,
        };
        let claude = [CLAUDE_IDLE, CLAUDE_WORKING];
        for (provider, limit, [idle, at_work]) in [
            (ProviderKind::Claude, CLAUDE_LIMIT_MENU, claude),
            (ProviderKind::Claude, CLAUDE_LIMIT_WAIT, claude),
            (
                ProviderKind::Codex,
                CODEX_USAGE_LIMIT,
                [CODEX_IDLE, CODEX_WORKING],
            ),
            (
                ProviderKind::Antigravity,
                ANTIGRAVITY_USAGE_LIMIT,
                [ANTIGRAVITY_IDLE, ANTIGRAVITY_WORKING],
            ),
        ] {
            let limited = |pty: &LivePty| is_limit_state(ScreenView::read(pty).classification);
            let (mut pty, ..) = idle_handoff_client();
            pty.provider = provider;
            pty.draw(limit.as_bytes());
            assert!(limited(&pty).is_some());
            for working in [
                b"\x1b]7501;state=working:id=workflow\x07".as_slice(),
                b"\x1b]7501;state=working\x07",
            ] {
                pty.draw(working);
                assert!(limited(&pty).is_some(), "{provider:?} {working:?}");
            }
            // The person is asked beside it, by the client or one of its helpers.
            pty.draw(b"\x1b]7501;state=blocked:id=worker/1:kind=permission\x07");
            assert!(limited(&pty).is_none(), "{provider:?}");
            pty.draw(b"\x1b]7501;state=clear:id=worker/1\x07");
            assert!(limited(&pty).is_some(), "{provider:?}");
            // The results of that work can push the refusal off the screen.
            pty.draw(idle.as_bytes());
            pty.draw(b"\x1b]7501;state=working\x07");
            assert!(limited(&pty).is_none(), "{provider:?}");
            assert_eq!(pty.turn_activity(), SessionActivity::Idle, "{provider:?}");
            pty.draw(limit.as_bytes());
            assert!(limited(&pty).is_some(), "{provider:?}");
            // After a turn the same refusal is new, and a report can mean another turn.
            for frame in [at_work, limit] {
                pty.draw(frame.as_bytes());
                pty.draw(b"\x1b]7501;state=working\x07");
                assert!(limited(&pty).is_none(), "{provider:?} {frame:?}");
                assert_eq!(pty.turn_activity(), SessionActivity::Working);
            }
        }
    }

    #[test]
    fn claude_limit_menu_outlasts_background_work_after_the_grace_period() {
        // Regression: a Claude session stopped at its model limit while background agents
        // and shells kept reporting work. Every agent had stopped at the same limit, yet the
        // working report held the session on the menu with a harness free to take over.
        const DIALOG_OPEN: &[u8] =
            b"\x1b]7501;state=blocked:app=claude-code:msg=ZGlhbG9nIG9wZW4=\x07";
        const WORKING_BG: &[u8] = b"\x1b]7501;state=working:id=bg\x07";
        const WORKING_TOP: &[u8] = b"\x1b]7501;state=working:app=claude-code\x07";
        let menu = || ScreenClassification::ClaudeCode(ClaudeCodeState::LimitDialog);
        for working in [WORKING_BG, WORKING_TOP] {
            let (mut pty, _tx, _, _) = idle_handoff_client();
            pty.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
            pty.draw(working);
            if working == WORKING_BG {
                pty.draw(DIALOG_OPEN);
            }
            // Within the grace period the work holds the session.
            assert!(is_limit_state(ScreenView::read(&pty).classification).is_none());
            assert!(pty.stop_screen.get().is_some());
            // Once the menu has stood for the grace period, it is the limit to act on.
            outlast(&pty);
            assert_eq!(ScreenView::read(&pty).classification, menu());
            assert!(pty.limit_activity_allows(menu()));
        }

        // A permission, question, or sign-in request still holds the session after the
        // grace period: the person is needed.
        for blocked in [
            b"\x1b]7501;state=blocked:app=claude-code:kind=permission\x07".as_slice(),
            b"\x1b]7501;state=blocked:app=claude-code:kind=question\x07".as_slice(),
            b"\x1b]7501;state=blocked:app=claude-code:kind=auth\x07".as_slice(),
            b"\x1b]7501;state=blocked:app=claude-code:id=worker/1:msg=ZGlhbG9nIG9wZW4=\x07"
                .as_slice(),
        ] {
            let (mut pty, _tx, _, _) = idle_handoff_client();
            pty.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
            pty.draw(blocked);
            let _ = ScreenView::read(&pty);
            outlast(&pty);
            assert!(
                is_limit_state(ScreenView::read(&pty).classification).is_none(),
                "{blocked:?}"
            );
        }

        // A screen without the menu restarts the grace period.
        let (mut pty, _tx, _, _) = idle_handoff_client();
        pty.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
        pty.draw(WORKING_BG);
        let _ = ScreenView::read(&pty);
        outlast(&pty);
        pty.draw(b"\x1b[2J\x1b[H");
        pty.draw(vapor_vt::samples::CLAUDE_IDLE.as_bytes());
        let _ = ScreenView::read(&pty);
        assert!(pty.stop_screen.get().is_none());
        pty.draw(b"\x1b[2J\x1b[H");
        pty.draw(vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes());
        pty.draw(WORKING_BG);
        assert!(is_limit_state(ScreenView::read(&pty).classification).is_none());

        // So does a full reset, even with no frame read in between.
        outlast(&pty);
        pty.draw(b"\x1bc");
        assert!(pty.stop_screen.get().is_none());
    }

    #[test]
    fn codex_limit_notice_outlasts_background_work_after_the_grace_period() {
        // Regression: two Codex sessions stopped at a weekly limit mid-turn while sub-agents
        // and a background terminal kept sending `state=working`. The screen read as the
        // usage-limit notice, yet each report marked the frame stale and the session waited
        // at the notice for over half an hour with four Codex harnesses free.
        const WORKING_BG: &[u8] = b"\x1b]7501;state=working:id=agents\x07";
        const WORKING_TOP: &[u8] = b"\x1b]7501;state=working:app=codex\x07";
        let notice = || ScreenClassification::Codex(CodexState::UsageLimitRefusal);
        let codex = || {
            let (mut pty, tx, out, pace) = idle_handoff_client();
            pty.provider = ProviderKind::Codex;
            (pty, tx, out, pace)
        };
        for working in [WORKING_BG, WORKING_TOP] {
            let (mut pty, _tx, _, _) = codex();
            pty.draw(vapor_vt::samples::CODEX_USAGE_LIMIT.as_bytes());
            pty.draw(working);
            // Within the grace period the work holds the session.
            assert!(is_limit_state(ScreenView::read(&pty).classification).is_none());
            assert!(pty.stop_screen.get().is_some());
            // Once the notice has stood for the grace period, it is the limit to act on.
            outlast(&pty);
            assert_eq!(ScreenView::read(&pty).classification, notice());
            assert!(pty.limit_activity_allows(notice()));
        }

        // A question or permission request still holds the session: the person is needed.
        for blocked in [
            b"\x1b]7501;state=blocked:app=codex:kind=permission\x07".as_slice(),
            b"\x1b]7501;state=blocked:app=codex:kind=question\x07".as_slice(),
        ] {
            let (mut pty, _tx, _, _) = codex();
            pty.draw(vapor_vt::samples::CODEX_USAGE_LIMIT.as_bytes());
            pty.draw(blocked);
            let _ = ScreenView::read(&pty);
            outlast(&pty);
            assert!(
                is_limit_state(ScreenView::read(&pty).classification).is_none(),
                "{blocked:?}"
            );
        }

        // A working screen restarts the grace period.
        let (mut pty, _tx, _, _) = codex();
        pty.draw(vapor_vt::samples::CODEX_USAGE_LIMIT.as_bytes());
        pty.draw(WORKING_BG);
        let _ = ScreenView::read(&pty);
        outlast(&pty);
        pty.draw(vapor_vt::samples::CODEX_WORKING.as_bytes());
        let _ = ScreenView::read(&pty);
        assert!(pty.stop_screen.get().is_none());
    }

    #[test]
    fn claude_client_reset_wait_outlasts_background_work_after_the_grace_period() {
        // Regression: Claude Code 2.1.332+ draws `ClientResetWait` instead of `LimitDialog`
        // at a usage limit, so background workflows/agents sending `state=working` held the
        // session indefinitely because only `LimitDialog` had the grace override.
        const WORKING_BG: &[u8] = b"\x1b]7501;state=working:id=workflows\x07";
        let wait = ScreenClassification::ClaudeCode(ClaudeCodeState::ClientResetWait);
        let (mut pty, _tx, _, _) = idle_handoff_client();
        pty.draw(vapor_vt::samples::CLAUDE_LIMIT_WAIT.as_bytes());
        pty.draw(WORKING_BG);
        assert!(is_limit_state(ScreenView::read(&pty).classification).is_none());
        assert!(pty.stop_screen.get().is_some());

        outlast(&pty);
        assert_eq!(ScreenView::read(&pty).classification, wait);
        assert!(pty.limit_activity_allows(wait));

        // A permission, question, or generic modal `"dialog open"` report still holds
        // `ClientResetWait` even after the grace period and even after a frame redraw
        // advances `screen_epoch` past `native_dialog_progress`.
        for blocked in [
            b"\x1b]7501;state=blocked:app=claude-code:kind=permission\x07".as_slice(),
            b"\x1b]7501;state=blocked:app=claude-code:msg=ZGlhbG9nIG9wZW4=\x07".as_slice(),
        ] {
            let (mut pty, _tx, _, _) = idle_handoff_client();
            pty.draw(blocked);
            pty.draw(vapor_vt::samples::CLAUDE_LIMIT_WAIT.as_bytes());
            let _ = ScreenView::read(&pty);
            outlast(&pty);
            assert!(
                is_limit_state(ScreenView::read(&pty).classification).is_none(),
                "{blocked:?}"
            );
        }
    }

    #[test]
    fn claude_dialog_open_still_blocks_idle_composer_limits_and_non_dialog_blocks() {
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
        // receives a question or a permission request during admission. Background work
        // that reports beside the menu doesn't withdraw the walk.
        for (initial_frame, late_output) in [
            (vapor_vt::samples::CLAUDE_LIMIT_WAIT.as_bytes(), DIALOG_OPEN),
            (
                vapor_vt::samples::CLAUDE_LIMIT_WAIT.as_bytes(),
                b"\x1b]7501;state=blocked:app=claude-code:msg=ZGlhbG9nIG9wZW4=\x07\x1b]7501;state=idle:app=claude-code\x07"
                    .as_slice(),
            ),
            (vapor_vt::samples::CLAUDE_LIMIT_WAIT.as_bytes(), WORKING_BG),
            (vapor_vt::samples::CLAUDE_LIMIT_MENU.as_bytes(), WORKING_BG),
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
                    &LeaseHeartbeat::default(),
                    &mut rotation,
                    &mut active,
                    &mut Some(rep),
                    &mut host,
                    &mut last_status,
                    &mut receipts,
                    &router,
                    WalkEvidence {
                        launch_request: None,
                        waiting: &[],
                        agy_snapshot: None,
                        forward: None,
                        checkpoint: None,
                        source: stage::HandoffSource {
                            path: None, action: stage::HandoffAction::Resume, previous: None,
                        },
                        warning: false,
                        failure_id: None,
                        reader: &failures,
                        use_reserve: false,
                        anew: false,
                        input_at_detection: router.input_generation(),
                    },
                )
                .unwrap();
            let commits = late_output == WORKING_BG;
            let expected = if commits {
                WalkOutcome::Committed
            } else {
                WalkOutcome::Withdrawn
            };
            assert!(outcome == expected, "{late_output:?}");
            assert_eq!(
                rotation.swap_epoch(),
                SwapEpoch(u64::from(commits)),
                "{late_output:?}"
            );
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
            |_, _| true,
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
            |_, _| true,
        );
        assert!(matches!(result, AdmissionResult::TimedOut));
    }

    #[test]
    #[ignore = "waits for the recap card to time out (scripts/long-tests.sh)"]
    fn replacement_admission_closes_a_codex_recap_card_before_admitting() {
        // Regression: a replacement Codex client on a fresh login opened its yearly recap
        // over the editor. Admission read the editor as ready, the handoff was typed, and
        // Enter went to the card, so the handoff never sent.
        let card = || vapor_vt::samples::CODEX_RECAP_CARD.as_bytes().to_vec();
        let (mut rep, tx, written, _) = idle_handoff_client();
        rep.provider = ProviderKind::Codex;
        tx.send(PtyEvent::Output(card())).unwrap();
        // The client closes the card once Escape arrives.
        let seen = written.clone();
        let client = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(1);
            while seen.text().is_empty() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
            }
            tx.send(PtyEvent::Output(
                vapor_vt::samples::CODEX_IDLE.as_bytes().to_vec(),
            ))
            .unwrap();
        });
        let result = wait_for_replacement_admission(
            &mut rep,
            Duration::from_secs(1),
            &SessionApproval::new(true),
            FolderAnswerer::finished(Instant::now()),
            |_, _| true,
        );
        client.join().unwrap();
        assert!(matches!(result, AdmissionResult::Admitted));
        assert_eq!(written.text(), "\x1b");

        // While the card stays, the editor beneath it is never admitted.
        let (mut rep, tx, written, _) = idle_handoff_client();
        rep.provider = ProviderKind::Codex;
        tx.send(PtyEvent::Output(card())).unwrap();
        let result = wait_for_replacement_admission(
            &mut rep,
            Duration::from_millis(200),
            &SessionApproval::new(true),
            FolderAnswerer::finished(Instant::now()),
            |_, _| true,
        );
        assert!(matches!(result, AdmissionResult::TimedOut));
        assert_eq!(written.text(), "\x1b");
        assert!(!ScreenView::read(&rep).at_empty_prompt);
    }

    #[test]
    fn a_new_transcript_limit_after_native_progress_needs_no_redraw() {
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
    fn the_last_codex_check_distinguishes_a_split_logo_frame_from_a_missing_editor() {
        let idle = vapor_vt::samples::CODEX_IDLE;
        let (_, editor) = idle.split_once("• Done.").unwrap();
        for (begin, end, ready) in [("", "", false), ("\x1b[?2026h", "\x1b[?2026l", true)] {
            let (mut pty, tx, output, _) = idle_handoff_client();
            pty.provider = ProviderKind::Codex;
            pty.draw(idle.as_bytes());
            assert!(pty.ready_for_swap().unwrap());

            // After admission an unsynchronized heading is a complete screen
            // without an editor, even when the next read restores the editor.
            let heading = "\x1b[2J\x1b[H>_ OpenAI Codex (v0.178.0)\r\n  ⣀⣤⣶⣿";
            for chunk in [format!("{begin}{heading}"), format!("{editor}{end}")] {
                tx.send(PtyEvent::Output(chunk.into_bytes())).unwrap();
            }
            assert_eq!(pty.ready_for_swap().unwrap(), ready);
            assert!(output.text().is_empty());
        }
    }

    #[test]
    fn the_last_replacement_check_consumes_output_queued_while_reading_the_original() {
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
            tx.send(PtyEvent::Output(b"\x1b]0;waiting 1\x07".to_vec()))
                .unwrap();
            assert!(!pty.output_current());
            assert!(pty.ready_for_swap().unwrap() && pty.output_current());
            tx.send(late).unwrap();
            tx.send(PtyEvent::Output(
                vapor_vt::samples::CLAUDE_IDLE.as_bytes().to_vec(),
            ))
            .unwrap();
            assert!(!pty.ready_for_swap().unwrap());
            assert!(output.0.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn replacement_admission_waits_for_the_clients_busy_or_blocked_report_to_clear() {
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
                    |_, _| true,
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
                pty.deliver_prompt(line, &mut host, &slow, false, || {
                    panic!("a refused prompt asks nothing of the person")
                })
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
                && blocked.message.contains("Continue in the terminal"),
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

    // [limit.wait] The handoff tests need a refusal without a reset time. The
    // sample's 3:13 PM would make Vapor wait on the original login from 3:03.
    fn handoff_limit_file(dir: &Path) -> String {
        let (refusal, editor) = vapor_vt::samples::CODEX_USAGE_LIMIT
            .split_once(" Try again at 3:13 PM.")
            .expect("the Codex sample names its reset time");
        frame_file(dir, "limit", &format!("{refusal}{editor}"))
    }

    // Both halves of these exchanges read until the other client wins
    // or exits. A missed handoff must fail the test with the terminal
    // evidence instead of leaving the entire workspace waiting on read.
    const MOCK_CLIENT_TIMEOUT: &str = "( sleep 20; kill -KILL $$ ) </dev/null >/dev/null 2>&1 &\n\
        watchdog=$!\n\
        trap 'kill $watchdog 2>/dev/null' EXIT";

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
    fn a_claude_session_uses_its_logins_folder_and_never_an_inherited_one() {
        const TEST: &str =
            "swap::tests::a_claude_session_uses_its_logins_folder_and_never_an_inherited_one";
        const CHILD: &str = "VAPOR_TEST_CLAUDE_FOLDER_CHILD";
        if std::env::var_os(CHILD).is_none() {
            // A person's shell can name their own folder. In a session, the variable names the
            // folder of that session's login.
            for session in [None, Some("claude:outer")] {
                let home = tempfile::tempdir().unwrap();
                let path = format!("{}:/usr/bin:/bin", home.path().display());
                let mut child = std::process::Command::new(std::env::current_exe().unwrap());
                child
                    .args(["--exact", TEST, "--nocapture"])
                    .env_clear()
                    .envs([(CHILD, "1"), ("PATH", path.as_str())])
                    .env("HOME", home.path())
                    .env("CLAUDE_CONFIG_DIR", home.path().join("inherited"));
                if let Some(id) = session {
                    child.env("VAPOR_ACCOUNT_ID", id);
                }
                let ended = child.output().unwrap();
                let said = String::from_utf8_lossy(&ended.stdout);
                let failed = String::from_utf8_lossy(&ended.stderr);
                assert!(
                    ended.status.success() && said.contains("1 passed"),
                    "{session:?}\n{said}\n{failed}"
                );
            }
            return;
        }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let [own, work, inherited] = [".claude", "work", "inherited"].map(|name| home.join(name));
        for folder in [&own, &work, &inherited] {
            fs::create_dir_all(folder).unwrap();
        }
        // On a Mac, the login that `claude` makes in `~/.claude` is there only while no folder
        // is named.
        write_script(
            &home.join("claude"),
            r#"#!/bin/sh
if [ "$1 $2" = "auth status" ]; then
    [ "$CLAUDE_CONFIG_DIR" != "$HOME/.claude" ] || { echo '{"loggedIn":false}'; exit 1; }
    echo '{"loggedIn":true,"authMethod":"claude.ai","email":"ann@example.com"}'
    exit 0
fi
printf 'FOLDER:%s:\r\n' "${CLAUDE_CONFIG_DIR-none}"
"#,
        );
        let login = |folder: Option<&Path>| {
            let mut account = claude_account("claude:a", &home, AccountReadiness::Ready);
            account.config_dir = folder.map(|folder| folder.to_string_lossy().into_owned());
            account
        };
        let used = |folder: Option<&Path>| {
            let store = LocalPoolStore::in_memory();
            store.upsert_account(login(folder)).unwrap();
            let out = BufWriter::default();
            let config = RunnerConfig::new(ProviderKind::Claude, home.to_string_lossy());
            PtySessionRunner::new(config, store)
                .run_with_writer(out.clone(), None)
                .expect("session runs");
            let text = out.text();
            let folder = text.split("FOLDER:").nth(1).expect("the client started");
            folder.split(':').next().unwrap().to_owned()
        };
        assert_eq!(used(Some(&work)), work.to_string_lossy());
        assert_eq!(used(Some(&own)), "none");
        // Vapor 0.7 could save a login without its folder. Its sessions use the shell's.
        let in_a_session = std::env::var_os("VAPOR_ACCOUNT_ID").is_some();
        let (expected, conversations) = match in_a_session {
            true => ("none".to_owned(), &own),
            false => (inherited.to_string_lossy().into_owned(), &inherited),
        };
        assert_eq!(used(None), expected);
        assert_eq!(
            provider_config_dir(&login(None), ProviderKind::Claude).as_ref(),
            Some(conversations)
        );
    }

    #[test]
    fn a_claude_session_on_a_login_gets_no_key_from_the_shell() {
        // Claude Code prefers each of these to the login in its folder.
        const TEST: &str = "swap::tests::a_claude_session_on_a_login_gets_no_key_from_the_shell";
        const CHILD: &str = "VAPOR_TEST_CLAUDE_KEY_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let path = format!("{}:/usr/bin:/bin", home.path().display());
            let ended = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env_clear()
                .env(CHILD, "1")
                .env("PATH", path)
                .env("HOME", home.path())
                .env("ANTHROPIC_API_KEY", "made-up-key")
                .env("ANTHROPIC_AUTH_TOKEN", "made-up-token")
                .env("CLAUDE_CODE_OAUTH_TOKEN", "made-up-login")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&ended.stdout);
            let failed = String::from_utf8_lossy(&ended.stderr);
            assert!(
                ended.status.success() && said.contains("1 passed"),
                "{said}\n{failed}"
            );
            return;
        }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let work = home.join("work");
        fs::create_dir_all(&work).unwrap();
        write_script(
            &home.join("claude"),
            r#"#!/bin/sh
if [ "$1 $2" = "auth status" ]; then
    echo '{"loggedIn":true,"authMethod":"claude.ai","email":"ann@example.com"}'
    exit 0
fi
printf 'KEYS:%s,%s,%s:\r\n' "${ANTHROPIC_API_KEY-none}" "${ANTHROPIC_AUTH_TOKEN-none}" "${CLAUDE_CODE_OAUTH_TOKEN-none}"
"#,
        );
        let store = LocalPoolStore::in_memory();
        store
            .upsert_account(claude_account("claude:a", &work, AccountReadiness::Ready))
            .unwrap();
        let out = BufWriter::default();
        let config = RunnerConfig::new(ProviderKind::Claude, home.to_string_lossy());
        PtySessionRunner::new(config, store)
            .run_with_writer(out.clone(), None)
            .expect("session runs");
        let text = out.text();
        let keys = text.split("KEYS:").nth(1).expect("the client started");
        assert_eq!(keys.split(':').next(), Some("none,none,none"));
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
        assert!(printed.contains(&encode_osc_7501(ProgramStatus::Done, "")));
        let id = told.expect("the wrapper knows the conversation it started");
        assert!(vapor_providers::claude::is_conversation_id(&id));
        assert!(
            printed.contains(&format!("--session-id {id}")),
            "the client is started on that conversation: {printed}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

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

    /// The next login opens what runs now, whatever the person typed to open the session. It
    /// opens a new conversation when that one didn't open.
    #[test]
    fn a_replacement_opens_the_conversation_that_runs_whatever_opened_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg_a, cfg_b) = (dir.path().join("a"), dir.path().join("b"));
        let cwd = dir.path().to_str().unwrap();
        let (runs, named) = (
            "0f8e6c1a-1111-4222-8333-444455556666",
            "0f8e6c1a-9999-4222-8333-444455556666",
        );
        for id in [runs, named] {
            let path = claude::conversation_path(&cfg_a, cwd, id);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("{{\"sessionId\":\"{id}\"}}\n")).unwrap();
        }
        let on_a = |id: &str| ResumeConversation {
            id: id.into(),
            account: AccountId("claude:a".into()),
        };
        let next = claude_account("claude:b", &cfg_b, AccountReadiness::Ready);
        for opened in [
            &[][..],
            &["--continue"],
            &["--resume"],
            &["--resume", named],
            &["--resume", named, "--fork-session"],
            &["--session-id", named],
            &["--worktree"],
        ] {
            for resume in [None, Some(on_a(named))] {
                let store = LocalPoolStore::in_memory();
                let first = claude_account("claude:a", &cfg_a, AccountReadiness::Ready);
                store.upsert_account(first).unwrap();
                store.upsert_account(next.clone()).unwrap();
                let mut config = RunnerConfig::new(ProviderKind::Claude, cwd);
                config.extra_args = opened.iter().map(|word| (*word).into()).collect();
                config.primer = false;
                config.resume = resume;
                let runner = PtySessionRunner::new(config, store);
                let launch = |what| {
                    runner.next_conversation.replace(what);
                    runner.build_spawn_spec(&next, false).unwrap().argv
                };
                let argv = launch(NextConversation::Running(on_a(runs)));
                assert_eq!(
                    claude::resumed_conversation(&argv).map(|(_, id)| id),
                    Some(runs.into()),
                    "{argv:?}"
                );
                assert!(!argv.iter().any(|word| word.contains(named)), "{argv:?}");
                let placed = claude::conversation_path(&cfg_b, cwd, runs);
                assert!(fs::read_to_string(&placed).unwrap().contains(runs));
                fs::remove_file(placed).unwrap();

                let argv = launch(NextConversation::New);
                for option in [
                    "--continue",
                    "--resume",
                    "--fork-session",
                    "--session-id",
                    "--worktree",
                ] {
                    assert!(!argv.iter().any(|word| word == option), "{argv:?}");
                }
            }
        }
    }

    #[test]
    fn the_picked_model_decides_whether_cargo_test_needs_a_judge_on_each_launch() {
        use vapor_core::approval::{FloorFacts, fast_allow_for_oversight};
        use vapor_proto::{ApprovalActionKind::Command, dispatch::Started, home::Family};

        let dir = tempfile::tempdir().unwrap();
        let client = dir.path().join("client");
        write_script(&client, "#!/bin/sh\nexit 0\n");
        let codex = codex_account("codex:a", "A", dir.path(), false);
        let claude = claude_account("claude:b", dir.path(), AccountReadiness::Ready);
        for (family, fast) in [(Family::Terra, false), (Family::Astra, true)] {
            let mut config = RunnerConfig::new(ProviderKind::Codex, dir.path().to_string_lossy());
            config.primer = false;
            config.started = Some((dir.path().to_owned(), Started::new(family, None)));
            config.initial_prompt = Some("--model=astra".into());
            let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
            for (login, first, allowed) in [
                (&codex, true, fast),
                // Every session is Opus in Claude Code, unless the person picks another there.
                (&claude, false, true),
                (&codex, false, fast),
            ] {
                let mut spec = runner.build_spawn_spec(login, first).unwrap();
                spec.program = client.to_string_lossy().into_owned();
                let mut active = LivePty::spawn(
                    &spec,
                    login.clone(),
                    login.provider,
                    runner.size.get(),
                    ClientIdentity::default(),
                )
                .unwrap();
                active.child.wait().unwrap();
                let facts = FloorFacts {
                    cwd: &spec.cwd,
                    ..Default::default()
                };
                let decision = fast_allow_for_oversight(
                    Command,
                    "cargo test",
                    &facts,
                    runner.session_oversight(&active),
                );
                assert_eq!(
                    decision.is_some(),
                    allowed,
                    "{family:?} {:?} {first}",
                    login.provider
                );
                assert_eq!(active.client_carry().model, active.launch.model);
            }
        }
    }

    #[test]
    fn a_hook_without_the_picked_model_cannot_weaken_terminal_checks() {
        use vapor_proto::{dispatch::Started, home::Family};
        let dir = tempfile::tempdir().unwrap();
        let claude = claude_account("claude:a", dir.path(), AccountReadiness::Ready);
        for (family, expected) in [
            (Some(Family::Opus), ReviewRoute::Native),
            (Some(Family::Sonnet), ReviewRoute::Terminal),
            (None, ReviewRoute::Terminal),
        ] {
            let mut config = RunnerConfig::new(ProviderKind::Claude, "/fixture");
            config.approvals.mode = crate::approvals::ApprovalMode::Auto;
            config.native_auto_review = true;
            config.started =
                family.map(|family| (dir.path().to_owned(), Started::new(family, None)));
            let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
            for first in [true, false] {
                let (_, route, _) = runner.build_spawn_spec_with_hook(&claude, first).unwrap();
                assert_eq!(route, expected);
            }
        }
    }

    // [sessions.options]
    #[test]
    fn a_claude_record_with_just_the_model_keeps_the_starting_effort() {
        use vapor_proto::{
            dispatch::Started,
            home::{Effort, Family},
        };
        let dir = tempfile::tempdir().unwrap();
        let login = claude_account("claude:a", dir.path(), AccountReadiness::Ready);
        for (family, level) in [(Family::Opus, Effort::Xhigh), (Family::Fable, Effort::Max)] {
            let mut config = RunnerConfig::new(ProviderKind::Claude, "/work");
            config.started = Some((dir.path().into(), Started::new(family, Some(level))));
            let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
            let model = format!("claude-{}-5-6", family.name().to_lowercase());
            let record = running::Kept::of(login.provider, &["--model".into(), model.clone()]);
            runner.kept.borrow_mut().insert(login.provider, record);
            let args = runner.build_spawn_spec(&login, true).unwrap().argv;
            assert!(
                args.windows(2)
                    .any(|pair| pair == ["--model", model.as_str()]),
                "{args:?}"
            );
            assert!(
                args.windows(2)
                    .any(|pair| pair == ["--effort", level.name()]),
                "{args:?}"
            );
        }
    }

    // [sessions.options]
    #[test]
    fn a_reopen_fills_missing_choices_once_and_honors_a_typed_model() {
        use vapor_proto::{
            dispatch::Started,
            home::{Effort, Family},
        };
        use vapor_providers::rex_recovery::Options;
        let dir = tempfile::tempdir().unwrap();
        let login = claude_account("claude:a", dir.path(), AccountReadiness::Ready);
        let id = "0f8e6c1a-1111-4222-8333-444455556666";
        let path = vapor_providers::claude::conversation_path(dir.path(), "/work", id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "{\"type\":\"user\"}\n").unwrap();
        let saved = Options {
            model: Some("claude-opus-5-2".into()),
            effort: Some("high".into()),
            permissions: "off".into(),
            ..Default::default()
        };
        for (typed, recorded, expected) in [
            (false, false, "claude-opus-5-2"),
            (false, true, "claude-opus-5-6"),
            (true, true, "opus"),
        ] {
            let mut config = RunnerConfig::new(login.provider, "/work");
            config.started = Some((
                dir.path().into(),
                Started::new(Family::Opus, Some(Effort::Max)),
            ));
            config.resume = Some(ResumeConversation {
                id: id.into(),
                account: login.id.clone(),
            });
            if typed {
                config.extra_args = vec!["--model".into(), "opus".into()];
            }
            crate::rex::recovery::apply(&mut config, &saved);
            let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
            if recorded {
                let record = running::Kept::of(
                    login.provider,
                    &["--model".into(), "claude-opus-5-6".into()],
                );
                runner.kept.borrow_mut().insert(login.provider, record);
            }
            let args = runner.build_spawn_spec(&login, true).unwrap().argv;
            for (flag, want) in [("--model", expected), ("--effort", "high")] {
                let values: Vec<_> = args
                    .windows(2)
                    .filter(|pair| pair[0] == flag)
                    .map(|pair| pair[1].as_str())
                    .collect();
                assert_eq!(values, [want], "{args:?}");
            }
        }
    }

    #[test]
    fn every_launch_names_the_model_the_session_was_started_with() {
        use vapor_proto::{dispatch::Started, home::Family};
        let dir = tempfile::tempdir().unwrap();
        let account = codex_account("codex:a", "A", dir.path(), false);
        let started = |family| {
            let mut config = RunnerConfig::new(ProviderKind::Codex, "/fixture");
            config.started = Some((dir.path().to_path_buf(), Started::new(family, None)));
            PtySessionRunner::new(config, LocalPoolStore::in_memory())
        };
        for initial in [true, false] {
            let argv = started(Family::Terra)
                .build_spawn_spec(&account, initial)
                .unwrap()
                .argv;
            assert!(argv.iter().any(|a| a == "--model"), "{argv:?}");
        }
        // Another client after a switch gets its strongest one.
        let mut claude = codex_account("claude:b", "B", dir.path(), false);
        claude.provider = ProviderKind::Claude;
        let argv = started(Family::Terra)
            .build_spawn_spec(&claude, false)
            .unwrap()
            .argv;
        assert!(argv.iter().any(|a| a == "opus"), "{argv:?}");
        // So does a session that opens again in the client that it moved to last.
        let argv = started(Family::Opus)
            .build_spawn_spec(&account, true)
            .unwrap()
            .argv;
        assert!(argv.iter().any(|a| a.contains("astra")), "{argv:?}");
    }

    #[test]
    fn claude_suggests_no_next_prompt_in_a_mission() {
        let dir = tempfile::tempdir().unwrap();
        let codex = codex_account("codex:a", "A", dir.path(), false);
        let mut claude = codex_account("claude:b", "B", dir.path(), false);
        claude.provider = ProviderKind::Claude;
        for (login, mission, off) in [
            (&claude, true, true),
            (&claude, false, false),
            (&codex, true, false),
        ] {
            let mut config = RunnerConfig::new(ProviderKind::Claude, "/fixture");
            config.mission = mission;
            let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
            // A mission's session that moves to another login stays one.
            for initial in [true, false] {
                let env = runner.build_spawn_spec(login, initial).unwrap().env;
                let switch = (
                    "CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION".into(),
                    "false".into(),
                );
                assert_eq!(env.contains(&switch), off, "{env:?}");
            }
        }
    }

    // [sessions.reopen]
    #[test]
    fn a_resume_requires_the_saved_conversation_in_the_clients_profile() {
        // Give Antigravity its own home without changing the other tests' environment.
        const TEST: &str =
            "swap::tests::a_resume_requires_the_saved_conversation_in_the_clients_profile";
        const CHILD: &str = "VAPOR_TEST_REOPEN_HOME";
        let Some(home) = std::env::var_os(CHILD) else {
            let dir = tempfile::tempdir().unwrap();
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env_clear()
                .env("HOME", dir.path())
                .env(CHILD, dir.path())
                .output()
                .unwrap();
            let out = String::from_utf8_lossy(&child.stdout);
            assert!(
                child.status.success() && out.contains("1 passed"),
                "{out}\n{}",
                String::from_utf8_lossy(&child.stderr)
            );
            return;
        };
        let home = PathBuf::from(home);
        let id = "0198f0aa-1111-7222-8333-444455556666";
        let cwd = home.to_str().unwrap();
        for (provider, profile, file, command) in [
            (
                ProviderKind::Codex,
                home.join("codex"),
                format!("sessions/2026/12/22/rollout-2026-12-22T00-00-00-{id}.jsonl"),
                "resume",
            ),
            (
                ProviderKind::Antigravity,
                home.join(".gemini/antigravity-cli"),
                format!("conversations/{id}.db"),
                "--conversation",
            ),
        ] {
            let saved = profile.join(&file);
            fs::create_dir_all(saved.parent().unwrap()).unwrap();
            let mut account = codex_account("login:a", "A", &profile, false);
            account.provider = provider;
            let mut config = RunnerConfig::new(provider, cwd);
            config.primer = false;
            config.resume = Some(ResumeConversation {
                id: id.into(),
                account: account.id.clone(),
            });
            let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
            let refused = |login: &AccountRecord| {
                let error = runner.build_spawn_spec(login, true).unwrap_err();
                assert!(error.contains("no saved conversation"), "{error}");
            };
            refused(&account);
            fs::write(&saved, "").unwrap();
            refused(&account);
            if provider == ProviderKind::Codex {
                // The client worked in another folder than the one Vapor started it in.
                let header = |thread: &str| {
                    serde_json::json!({
                        "type": "session_meta",
                        "payload": {"id": thread, "cwd": "/another", "model_provider": "openai"}
                    })
                    .to_string()
                };
                fs::write(&saved, header("unrelated")).unwrap();
                refused(&account);
                let other = saved.with_file_name(format!("notes-{id}.jsonl"));
                fs::rename(&saved, &other).unwrap();
                fs::write(&other, header(id)).unwrap();
                refused(&account);
                fs::rename(&other, &saved).unwrap();
                let duplicate =
                    saved.with_file_name(format!("rollout-2026-12-22T00-01-00-{id}.jsonl"));
                fs::write(&duplicate, fs::read(&saved).unwrap()).unwrap();
                refused(&account);
                fs::remove_file(duplicate).unwrap();
            } else {
                fs::write(&saved, "conversation").unwrap();
                let other = home.join("other");
                fs::create_dir_all(other.join("conversations")).unwrap();
                fs::write(other.join(&file), fs::read(&saved).unwrap()).unwrap();
                let mut mismatched = account.clone();
                mismatched.config_dir = Some(other.to_string_lossy().into_owned());
                refused(&mismatched);
                let mut implicit = account.clone();
                implicit.config_dir = None;
                assert!(runner.build_spawn_spec(&implicit, true).is_ok());
            }

            let first = runner.build_spawn_spec(&account, true).unwrap().argv;
            assert!(first.windows(2).any(|w| w == [command, id]), "{first:?}");
            let later = runner.build_spawn_spec(&account, false).unwrap().argv;
            assert!(!later.iter().any(|a| a == id), "{later:?}");

            // Another login of the client opens it, too. Antigravity's logins share a folder.
            runner.transport.upsert_account(account.clone()).unwrap();
            let mut next = account.clone();
            next.id = AccountId("login:b".into());
            if provider == ProviderKind::Codex {
                next.config_dir = Some(home.join("next").to_string_lossy().into_owned());
            }
            let other = runner.build_spawn_spec(&next, true).unwrap().argv;
            assert!(other.windows(2).any(|w| w == [command, id]), "{other:?}");

            let moved = saved.with_extension("moved");
            fs::rename(&saved, &moved).unwrap();
            match vapor_os::update::symlink(&moved, &saved) {
                Ok(()) => refused(&account),
                Err(error) => assert_eq!(error.kind(), io::ErrorKind::Unsupported),
            }
        }
    }

    /// What Vapor itself puts before the options of every Codex launch.
    fn own_codex_options() -> Vec<String> {
        let mut own = vec!["-c".to_string(), vapor_providers::primer::codex_setting()];
        own.extend(vapor_providers::codex::NO_UPDATE_QUESTION.map(String::from));
        own.extend(vapor_providers::codex::NO_MODEL_NUDGE.map(String::from));
        own
    }

    #[test]
    fn codex_option_checks_in_unit_tests_only_run_an_explicit_stand_in() {
        crate::onboarding::stand_in::alone(|home| async move {
            let program = home.0.join("bin/codex");
            let calls = program.with_extension("calls");
            vapor_test_support::write_executable(
                &program,
                "#!/bin/sh\necho \"$*\" >> \"$0.calls\"\n",
                0o755,
            );
            let account = codex_account("codex:local", "Local", &home.0, false);
            let config = RunnerConfig::new(ProviderKind::Codex, "/fixture/project");
            let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
            for initial in [true, false] {
                runner.build_spawn_spec(&account, initial).unwrap();
                assert!(!calls.exists(), "asked the Codex on PATH");
            }

            let runner = runner.with_spawn_customizer(move |_, mut spec| {
                spec.program = program.to_string_lossy().into_owned();
                spec
            });
            runner.build_spawn_spec(&account, true).unwrap();
            assert!(fs::read_to_string(calls).unwrap().contains("features list"));
        });
    }

    #[test]
    fn codex_launch_defaults_to_native_auto_review_and_preserves_explicit_permissions() {
        use crate::approvals::ApprovalMode;

        let account = codex_account("codex:local", "Local", Path::new("/fixture/local"), false);
        let model_args = ["-c", "model_reasoning_effort=ultra"];
        let permissions = [
            "-c",
            r#"sandbox_mode="workspace-write""#,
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
            // Codex would ask about updates at a move, too.
            let options = |initial| {
                let argv = runner.build_spawn_spec(&account, initial)?.argv;
                assert_eq!(argv[..2], vapor_providers::codex::NO_UPDATE_QUESTION);
                assert_eq!(argv[2..4], vapor_providers::codex::NO_MODEL_NUDGE);
                Ok::<_, String>(argv[4..].to_vec())
            };
            (options(true).unwrap(), options(false))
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
        // Codex brings the permissions of the conversation back.
        assert_eq!(initial, ["resume", "conversation-id"]);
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
    fn a_replacement_uses_a_new_permission_read_before_enabling_native_review() {
        let home = tempfile::tempdir().unwrap();
        let path = ApprovalSettings::path(home.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut config = RunnerConfig::new(ProviderKind::Claude, "/work");
        config.native_auto_review = true;
        let reader = settings::Reader::start(
            &config,
            settings::Permissions::default(),
            false,
            Some(home.path().to_owned()),
            |_| None,
        )
        .unwrap();
        let initial = reader.request().blocking_recv().unwrap().0;
        config.use_settings(reader.clone(), initial);
        let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
        assert!(runner.native_review_for_launch(true));
        assert!(!runner.native_review_for_launch(false));
        for (file, enabled, auto) in [
            (r#"{"mode":"off"}"#, true, false),
            ("{}", false, false),
            ("{}", true, true),
        ] {
            runner.approval_control.set_enabled(enabled);
            std::fs::write(&path, file).unwrap();
            runner.check_replacement_settings();
            // The worker handles requests in order. No sleep or live client.
            reader.request().blocking_recv().unwrap();
            assert_eq!(runner.native_review_for_launch(false), auto);
            assert!(!runner.native_review_for_launch(false));
        }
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
            config.native_auto_review = false;
            assert!(!config.wants_approval_hook());
        }
    }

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
            config
                .extra_args
                .push(if account.provider == ProviderKind::Claude {
                    "--model=opus".into()
                } else {
                    "--model=gemini-4-neon".into()
                });
            let control = SessionApproval::watched("wrapper", Arc::default());
            control.set_enabled(true);
            let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory())
                .with_session_approval(control.clone());
            for initial in [true, false] {
                let (spec, route, _) = runner.build_spawn_spec_with_hook(account, initial).unwrap();
                assert_eq!(route, ReviewRoute::Terminal);
                assert_eq!(&spec.argv[..2], [mode, "auto"]);
            }
            control.offer_hook(0, true);
            let (spec, installed, _) = runner.build_spawn_spec_with_hook(account, false).unwrap();
            control.offer_hook(0, false);
            let hooked = spec.argv.iter().any(|arg| {
                arg.contains("approve-hook") || arg.contains("/.local/state/vapor/hooks/agy/")
            });
            let native = account.provider == ProviderKind::Claude;
            assert_eq!(installed == ReviewRoute::Native, native);
            assert_eq!(hooked, native, "{:?}", spec.argv);
            assert_eq!(
                runner.build_spawn_spec_with_hook(account, false).unwrap().1,
                ReviewRoute::Terminal
            );
            for enabled in [false, true] {
                let runner =
                    PtySessionRunner::new(runner.config.clone(), LocalPoolStore::in_memory())
                        .with_session_approval(SessionApproval::unavailable(enabled));
                for initial in [true, false] {
                    let (spec, route, _) =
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

        let own = r#"{"fastModePerSessionOptIn":true,"skipWorkflowUsageWarning":true}"#;
        let claude_settings = ["--settings", own];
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
        // Its menu comes whatever a hook says, so it gets none.
        assert_eq!(agy_auto, ["--mode", "auto", "--model", "gemini-4-neon"]);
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

    /// Vapor's own flags don't hide that a subscription pays for the session, and don't keep
    /// Claude from getting the conversation ID that Vapor chose.
    #[test]
    fn native_auto_review_keeps_the_metering_and_the_conversation_id() {
        use crate::approvals::ApprovalMode;
        use crate::trail::{launch_options_without_vapor_flags, local_subscription};

        let codex = codex_account("codex:local", "Local", Path::new("/fixture/codex"), false);
        let claude = claude_account(
            "claude:local",
            Path::new("/fixture/claude"),
            AccountReadiness::Ready,
        );
        let codex_effort = ["-c", r#"model_reasoning_effort="persistent""#];
        for (account, model, effort) in [
            (&codex, "gpt-6.3-astra", codex_effort),
            (&claude, "claude-fable-20-1", ["--effort", "high"]),
        ] {
            let provider = account.provider;
            for (primer, initial) in [(false, true), (false, false), (true, true)] {
                let build = |review| {
                    let mut config = RunnerConfig::new(provider, "/fixture/project");
                    config.approvals.mode = ApprovalMode::Auto;
                    config.native_auto_review = review;
                    config.primer = primer;
                    config.initial_prompt = Some("Write the report".into());
                    config.model = Some(model.into());
                    config.extra_args = effort.map(str::to_owned).to_vec();
                    let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
                    runner.build_spawn_spec(account, initial).unwrap()
                };
                let (plain, reviewed) = (build(false), build(true));
                assert_ne!(reviewed.argv, plain.argv);
                assert_eq!(
                    local_subscription(&reviewed, provider),
                    local_subscription(&plain, provider),
                );
                if provider == ProviderKind::Claude {
                    let options = launch_options_without_vapor_flags(provider, &reviewed.argv);
                    let options: Vec<_> = options.into_iter().map(str::to_owned).collect();
                    let id = vapor_providers::trail::new_claude_id(&options);
                    assert!(id.is_some(), "{options:?}");
                }
            }
        }
    }

    #[test]
    fn what_a_login_shares_keeps_the_metering_and_the_conversation_id() {
        use crate::trail::{launch_options_without_vapor_flags, local_subscription};
        use vapor_proto::Sharing;
        let dir = tempfile::tempdir().unwrap();
        let [first, second, project] =
            ["first", "second", "project"].map(|name| dir.path().join(name));
        for folder in [&first, &second, &project] {
            std::fs::create_dir(folder).unwrap();
        }
        let hook = format!("{}/hooks.json:stop:0:0", first.display());
        let settings = format!("[hooks.state.{hook:?}]\ntrusted_hash = \"sha256:a\"\n");
        let servers = r#"{"mcpServers": {"notes": {"command": "notes"}}}"#;
        std::fs::write(first.join("config.toml"), settings).unwrap();
        std::fs::write(first.join(".claude.json"), servers).unwrap();
        for mut login in [
            claude_account("claude:b", &second, AccountReadiness::Ready),
            codex_account("codex:b", "B", &second, false),
        ] {
            let client = login.provider;
            let start = |login: &AccountRecord| {
                let config = RunnerConfig::new(client, project.to_string_lossy());
                let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
                runner.build_spawn_spec(login, true).unwrap()
            };
            let alone = start(&login);
            vapor_providers::sharing::share(client, &second, &first).unwrap();
            login.set_sharing(Sharing::With(first.to_str().unwrap()));
            let shared = start(&login);
            assert!(shared.argv.len() > alone.argv.len(), "{client:?}");
            assert_eq!(
                local_subscription(&shared, client),
                local_subscription(&alone, client)
            );
            if client == ProviderKind::Claude {
                let memory = |word: &String| word.contains("autoMemoryDirectory");
                assert!(shared.argv.iter().any(memory));
                let options = launch_options_without_vapor_flags(client, &shared.argv);
                let options: Vec<_> = options.into_iter().map(str::to_owned).collect();
                assert!(vapor_providers::trail::new_claude_id(&options).is_some());
            }
        }
    }

    /// A picked model and effort stand before Vapor's own options. A Claude session without its
    /// conversation ID could not be opened again.
    #[test]
    fn a_session_started_with_a_picked_model_gets_its_conversation_id() {
        use crate::trail::launch_options_without_vapor_flags;
        use vapor_proto::dispatch::Started;
        use vapor_proto::home::{Client, Effort, Family};

        let home = tempfile::tempdir().unwrap();
        let codex = codex_account("codex:local", "Local", home.path(), false);
        let claude = claude_account("claude:local", home.path(), AccountReadiness::Ready);
        for family in Family::ALL {
            let account = match family.client() {
                Client::Claude => &claude,
                Client::Codex => &codex,
                _ => continue,
            };
            for effort in std::iter::once(None).chain(Effort::ALL.map(Some)) {
                let options = |review| {
                    let mut config = RunnerConfig::new(account.provider, "/fixture/project");
                    config.approvals.mode = crate::approvals::ApprovalMode::Auto;
                    config.native_auto_review = review;
                    config.started = Some((home.path().into(), Started::new(family, effort)));
                    config.initial_prompt = Some("Write the report".into());
                    let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
                    let argv = runner.build_spawn_spec(account, true).unwrap().argv;
                    launch_options_without_vapor_flags(account.provider, &argv)
                        .into_iter()
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                };
                let (reviewed, plain) = (options(true), options(false));
                if account.provider == ProviderKind::Claude {
                    for options in [reviewed, plain] {
                        let id = vapor_providers::trail::new_claude_id(&options);
                        assert!(id.is_some(), "{options:?}");
                    }
                } else {
                    assert_eq!(reviewed, plain);
                }
            }
        }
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
            Some("Vapor has no Claude Code login. Run `vapor harness login claude` to add one."),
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
        // Its limit ends first, and that brings nothing back.
        signed_out.usage.clone_from(&at_limit.usage);
        let weekly = signed_out.usage.as_mut().unwrap().weekly.as_mut().unwrap();
        weekly.resets_at_secs = Some(now + 60);
        // The person keeps it apart from this session, whatever room it has.
        let mut separate = limited.clone();
        separate.id = AccountId("claude:s".into());
        separate.readiness = AccountReadiness::Limited {
            resets_at_secs: Some(now + 1),
            reason: "rate limit".into(),
        };
        let apart = [separate.id.clone()];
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
                    separate,
                    other_provider.clone()
                ],
                &apart,
                now,
                3_600,
            ),
            "No eligible harness for `claude` (2 held, 2 at limit, 1 signed out, 1 separate). \
             The first one is back at 1:42am. Run `vapor harness ls` to check availability."
        );
        assert_eq!(
            no_eligible_harness_error(ProviderKind::Antigravity, &[other_provider], &[], now, 0),
            "Vapor has no Antigravity login. Run `vapor harness login antigravity` to add one."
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
            no_eligible_harness_error(ProviderKind::Claude, &[expired], &[], now, 0),
            "No eligible harness for `claude`. Run `vapor harness ls` to check availability."
        );
    }

    #[test]
    fn the_first_login_return_needs_a_known_time() {
        let now = 23 * 3_600 + 55 * 60; // Thursday, five minutes before midnight UTC.
        let reset = now + 20 * 60;
        let mut known = codex_account("codex:a", "a", Path::new("/fixture/a"), false);
        known.readiness = vapor_core::ranking::hold_readiness("maintenance".into(), Some(reset));
        let paused = codex_account("codex:b", "b", Path::new("/fixture/b"), false);
        let mut logins = [paused, known];
        let tomorrow = " The first one is back Fri 12:15am.";
        for (retry, expected) in [(reset - 60, ""), (reset, tomorrow), (reset + 60, tomorrow)] {
            logins[0].readiness = AccountReadiness::Limited {
                reason: vapor_core::ranking::LIMIT_SEEN.into(),
                resets_at_secs: Some(retry),
            };
            assert_eq!(
                no_eligible_harness_error(ProviderKind::Codex, &logins, &[], now, 0),
                format!(
                    "No eligible harness for `codex` (1 held, 1 at limit).{expected} \
                     Run `vapor harness ls` to check availability."
                )
            );
        }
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
        let mut codex = codex_account("codex:backup", "backup", Path::new("/fixture/codex"), false);
        codex.usage.as_mut().unwrap().weekly = Some(window(0, None));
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

        let own = AccountId("claude:own".into());
        let lease = runner
            .acquire(req, Some((&own, &mut Default::default(), false)))
            .unwrap()
            .unwrap();
        assert_eq!(lease.account_id, AccountId("codex:backup".into()));
        assert_eq!(lease.provider, ProviderKind::Codex);
        assert_eq!(runner.transport.snapshot().unwrap().leases.len(), 1);
    }

    // A pool that returns the same login and tier regardless of the request.
    struct StickyTransport {
        account: AccountRecord,
        other: Option<AccountRecord>,
        tier: ModelTier,
        requests: Mutex<Vec<AcquireLeaseRequest>>,
        released: Mutex<Vec<LeaseToken>>,
    }
    impl PoolTransport for StickyTransport {
        fn acquire_lease(
            &self,
            req: AcquireLeaseRequest,
        ) -> Result<Option<vapor_proto::Lease>, String> {
            self.requests.lock().unwrap().push(req.clone());
            Ok(Some(vapor_proto::Lease {
                token: LeaseToken(7),
                session_id: req.session_id,
                host_id: req.host_id,
                account_id: self.account.id.clone(),
                provider: self.account.provider,
                tier: self.tier,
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
            let logins = std::iter::once(&self.account).chain(&self.other);
            Ok(logins.cloned().collect())
        }
    }

    #[test]
    fn claude_launch_guard_terminates_if_transport_ignores_exclusions() {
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
            other: None,
            tier: config.tier,
            requests: Mutex::default(),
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
    fn a_missing_session_folder_refuses_the_first_launch_and_returns_the_lease() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project");
        for file in [false, true] {
            if file {
                fs::write(&project, "").unwrap();
            }
            let store = LocalPoolStore::in_memory();
            store
                .upsert_account(codex_account("codex:a", "A", home.path(), false))
                .unwrap();
            let config = RunnerConfig::new(ProviderKind::Codex, project.to_string_lossy());
            let private_home = home.path().to_string_lossy().into_owned();
            let runner =
                PtySessionRunner::new(config, store).with_spawn_customizer(move |_, mut spec| {
                    spec.program = "/usr/bin/true".into();
                    spec.env.push(("HOME".into(), private_home.clone()));
                    spec
                });
            let pool = Arc::clone(&runner.transport);
            let error = runner.run_with_writer(Vec::new(), None).unwrap_err();
            assert!(error.contains("session folder"), "{error}");
            assert_eq!(error.lines().count(), 1);
            assert!(pool.snapshot().unwrap().leases.is_empty());
        }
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

    fn picked_codex(home: &Path, family: vapor_proto::home::Family) -> RunnerConfig {
        let mut config = RunnerConfig::new(ProviderKind::Codex, home.to_string_lossy());
        config.pin_initial_provider = true;
        config.primer = false;
        config.started = Some((
            home.to_owned(),
            vapor_proto::dispatch::Started::new(family, None),
        ));
        config
    }

    #[test]
    fn a_pinned_codex_launch_skips_the_first_login_when_only_the_second_offers_terra() {
        use vapor_proto::home::Family;
        let home = tempfile::tempdir().unwrap();
        offers(
            home.path(),
            &[
                ("codex:a", "sol", "gpt-6.2-sol", &[]),
                ("codex:b", "terra", "gpt-6.1-terra", &[]),
            ],
        );
        let store = LocalPoolStore::in_memory();
        for id in ["codex:a", "codex:b"] {
            store
                .upsert_account(codex_account(id, id, home.path(), false))
                .unwrap();
        }
        let client = home.path().join("client");
        write_script(&client, "#!/bin/sh\nexit 0\n");
        let config = picked_codex(home.path(), Family::Terra);
        let runner =
            PtySessionRunner::new(config, store).with_spawn_customizer(move |_, mut spec| {
                spec.program = client.to_string_lossy().into_owned();
                spec
            });
        let (lease, mut active) = runner.lease_and_spawn().unwrap();
        active.child.wait().unwrap();
        runner.transport.release_lease(lease.token).unwrap();
        assert_eq!(lease.account_id.0, "codex:b");
        assert_eq!(active.launch.model.as_deref(), Some("gpt-6.1-terra"));
        assert!(runner.transport.snapshot().unwrap().leases.is_empty());
    }

    #[test]
    fn a_session_starts_on_the_chosen_login_or_not_at_all() {
        use vapor_proto::home::Family;
        let home = tempfile::tempdir().unwrap();
        let sol = |id| (id, "sol", "gpt-6.2-sol", &[][..]);
        offers(home.path(), &["codex:a", "codex:b", "codex:c"].map(sol));
        let session = |first: &str| {
            let store = LocalPoolStore::in_memory();
            for id in ["codex:a", "codex:b", "codex:c"] {
                let mut login = codex_account(id, id, home.path(), false);
                if id == "codex:c" {
                    login.set_sharing(vapor_proto::Sharing::Separate);
                }
                store.upsert_account(login).unwrap();
            }
            let mut config = picked_codex(home.path(), Family::Sol);
            config.first_login = Some(AccountId(first.into()));
            PtySessionRunner::new(config, store)
        };
        for id in ["codex:a", "codex:b", "codex:c"] {
            let runner = session(id);
            let lease = runner.acquire(asks(&runner.config), None).unwrap().unwrap();
            assert_eq!(lease.account_id.0, id);
        }
        let runner = session("codex:b");
        let held = AccountId("codex:b".into());
        runner.transport.hold_account(&held, "x".into()).unwrap();
        assert_eq!(runner.acquire(asks(&runner.config), None).unwrap(), None);
        let why = runner.lease_and_spawn().err().unwrap();
        assert!(
            why.starts_with("You chose codex:b for this session. ") && why.contains("(1 held)"),
            "{why}"
        );
    }

    /// Saves what these logins of one client answered: the family, the release, and the levels.
    fn offers(home: &Path, answers: &[(&str, &str, &str, &[&str])]) {
        let mut lists = serde_json::json!({});
        for (login, family, release, efforts) in answers {
            lists[login] = serde_json::json!({
                "folder": "", "program": "", "asked": 1, "read": 1, "offers": [{
                    "login": login, "family": family, "release": release, "efforts": efforts,
                }]
            });
        }
        let cache = home.join(".cache/vapor");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("models.json"), lists.to_string()).unwrap();
    }

    /// What a session with these settings asks the pool for.
    fn asks(config: &RunnerConfig) -> AcquireLeaseRequest {
        AcquireLeaseRequest {
            session_id: config.session_id.clone(),
            host_id: config.host_id.clone(),
            provider: config.provider,
            tier: config.tier,
            exclude_accounts: vec![],
            allow_model_fallback: false,
            allow_cross_provider: true,
            has_queued_images: false,
            ttl_secs: 60,
        }
    }

    // [prompt.newest]
    #[test]
    fn the_first_launch_reports_the_level_the_login_could_run() {
        use vapor_proto::home::{Client, Effort, Family};
        let home = tempfile::tempdir().unwrap();
        offers(home.path(), &[("codex:a", "sol", "gpt-6.2-sol", &["high"])]);
        let login = codex_account("codex:a", "A", home.path(), false);
        let mut config = picked_codex(home.path(), Family::Sol);
        config.started.as_mut().unwrap().1 =
            vapor_proto::dispatch::Started::new(Family::Sol, Some(Effort::Ultra));
        let (send, receive) = std::sync::mpsc::channel();
        let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory())
            .with_launch_callback(move |_, _, id, _, _, runs| {
                send.send((id.clone(), runs)).unwrap();
            });
        let argv = runner.build_spawn_spec(&login, true).unwrap().argv;
        runner
            .chosen
            .replace(running::Kept::of(login.provider, &argv));
        let mut tab = Vec::new();
        runner.report_first(&login, &mut tab);
        runner.registers(&login, None);
        let (id, runs) = receive.try_recv().unwrap();
        assert_eq!(id, login.id);
        let ran = runs.launch.unwrap();
        assert_eq!(ran.client, Client::Codex);
        assert_eq!(ran.model, "gpt-6.2-sol");
        assert_eq!(ran.effort, Some(Effort::High));
        assert!(ran.changed);
        assert!(String::from_utf8(tab).unwrap().contains("gpt-6.2-sol high"));
    }

    // [prompt.newest] [limit.switch]
    #[test]
    fn a_login_with_an_older_release_or_without_the_level_comes_after_the_others() {
        use vapor_proto::home::{Effort, Family};
        let home = tempfile::tempdir().unwrap();
        // The pool takes equal logins in the order of their names.
        offers(
            home.path(),
            &[
                ("codex:a", "sol", "gpt-6.1-sol", &["high", "ultra"]),
                ("codex:b", "sol", "gpt-6.2-sol", &["high"]),
                ("codex:c", "sol", "gpt-6.2-sol", &["high", "ultra"]),
            ],
        );
        let store = LocalPoolStore::in_memory();
        for id in ["codex:a", "codex:b", "codex:c"] {
            let mut login = codex_account(id, id, home.path(), false);
            login.usage.as_mut().unwrap().weekly = Some(window(0, None));
            store.upsert_account(login).unwrap();
        }
        store
            .upsert_account(claude_account(
                "claude:d",
                home.path(),
                AccountReadiness::Ready,
            ))
            .unwrap();
        let mut config = picked_codex(home.path(), Family::Sol);
        config.started.as_mut().unwrap().1 =
            vapor_proto::dispatch::Started::new(Family::Sol, Some(Effort::Ultra));
        let mut request = asks(&config);
        let runner = PtySessionRunner::new(config, store).with_claude_auth_check(|_| Some(true));
        let mut took = Vec::new();
        while let Some(lease) = runner.acquire(request.clone(), None).unwrap() {
            let login = runner.find_account(&lease.account_id).unwrap();
            let argv = runner.build_spawn_spec(&login, true).unwrap().argv;
            let runs = running::Kept::of(login.provider, &argv);
            let runs = [runs.model(), runs.effort()].map(|word| word.unwrap_or("its own"));
            took.push(format!("{}: {}", login.id.0, runs.join(" ")));
            request.exclude_accounts.push(login.id);
            runner.transport.release_lease(lease.token).unwrap();
        }
        assert_eq!(
            took,
            [
                "codex:c: gpt-6.2-sol ultra",
                "codex:b: gpt-6.2-sol high",
                "codex:a: gpt-6.1-sol ultra",
                "claude:d: opus max",
            ]
        );
    }

    #[test]
    fn a_move_returns_a_lease_for_a_login_it_already_left() {
        let home = tempfile::tempdir().unwrap();
        let config = picked_codex(home.path(), vapor_proto::home::Family::Sol);
        let mut request = asks(&config);
        let pool = StickyTransport {
            account: codex_account("codex:a", "A", home.path(), false),
            other: Some(codex_account("codex:b", "B", home.path(), false)),
            tier: ModelTier::Standard,
            requests: Mutex::default(),
            released: Mutex::default(),
        };
        let own = pool.account.id.clone();
        request.exclude_accounts.push(own.clone());
        let runner = PtySessionRunner::new(config, pool);
        let lease = runner
            .acquire(request, Some((&own, &mut Default::default(), false)))
            .unwrap();
        assert!(lease.is_none());
        assert_eq!(runner.transport.requests.lock().unwrap().len(), 1);
        assert_eq!(*runner.transport.released.lock().unwrap(), [LeaseToken(7)]);
    }

    // [limit.switch] A reset can arrive during selection, before the session parks.
    #[test]
    fn a_replacement_request_rechecks_the_window_that_was_full() {
        let home = tempfile::tempdir().unwrap();
        let config = RunnerConfig::new(ProviderKind::Codex, home.path().to_string_lossy());
        let request = asks(&config);
        let now = now_secs();
        let mut refused = codex_account("codex:b", "B", home.path(), false);
        let original = now + 86_400;
        let moved = now + 604_800;
        refused.usage = Some(UsageSnapshot {
            observed_at_secs: now - 60,
            weekly: Some(window(10_000, Some(original))),
            ..Default::default()
        });
        let (mut active, ..) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&active.writer));
        // Codex can restore the week without moving its end. A new date
        // alone cannot replace a reading that shows the drop.
        for (weekly, eligible) in [
            (None, false),
            (Some(window(9_501, Some(moved))), false),
            (Some(window(9_500, Some(original))), true),
            (Some(window(800, Some(original))), true),
            (Some(window(800, Some(moved))), true),
            (Some(window(0, None)), true),
        ] {
            let runner = PtySessionRunner::new(config.clone(), LocalPoolStore::in_memory());
            runner.note_limited(&refused, now - 30);
            let mut other = refused.clone();
            other.usage = Some(UsageSnapshot {
                observed_at_secs: now,
                weekly: weekly.clone(),
                ..Default::default()
            });
            runner.transport.upsert_account(other).unwrap();
            let own = AccountId("codex:a".into());
            let select = runner.select_replacement(own, request.clone(), false, Default::default());
            let selection = active
                .ask_at_limit(&mut Vec::new(), false, &router, 0, select)
                .unwrap()
                .unwrap();
            assert_eq!(
                selection.limited.contains_key(&refused.id),
                !eligible,
                "{weekly:?}"
            );
            assert_eq!(selection.result.unwrap().is_some(), eligible, "{weekly:?}");
        }
    }

    #[test]
    fn a_move_asks_for_one_login_after_the_other_until_it_is_interrupted() {
        struct Busy {
            accounts: Vec<AccountRecord>,
            requests: Mutex<Vec<AcquireLeaseRequest>>,
        }
        impl PoolTransport for Busy {
            fn list_accounts(&self) -> Result<Vec<AccountRecord>, String> {
                Ok(self.accounts.clone())
            }
            fn acquire_lease(
                &self,
                req: AcquireLeaseRequest,
            ) -> Result<Option<vapor_proto::Lease>, String> {
                self.requests.lock().unwrap().push(req);
                Ok(None)
            }
            fn renew_lease(&self, _: LeaseToken, _: u64) -> Result<bool, String> {
                unreachable!()
            }
            fn release_lease(&self, _: LeaseToken) -> Result<(), String> {
                unreachable!()
            }
        }
        let home = tempfile::tempdir().unwrap();
        let pool = Busy {
            accounts: ["codex:a", "codex:b", "codex:c"]
                .into_iter()
                .map(|id| codex_account(id, id, home.path(), false))
                .collect(),
            requests: Mutex::default(),
        };
        let config = picked_codex(home.path(), vapor_proto::home::Family::Sol);
        let mut request = asks(&config);
        let own = pool.accounts[0].id.clone();
        request.exclude_accounts.push(own.clone());
        let runner = PtySessionRunner::new(config, pool);
        let asked_for = |current: &dyn Fn(usize) -> bool| {
            let sent = &runner.transport.requests;
            let current = || current(sent.lock().unwrap().len());
            let mut before = availability::Snapshot::default();
            let replacement = Some((&own, &mut before, false));
            let result = runner.acquire_while(request.clone(), replacement, current);
            assert!(result.unwrap().is_none());
            let sent = std::mem::take(&mut *sent.lock().unwrap());
            let wants = |id: &str, req: &AcquireLeaseRequest| {
                !req.exclude_accounts.contains(&AccountId(id.into()))
            };
            let wanted = sent.iter().map(|req| {
                let mut ids = ["codex:a", "codex:b", "codex:c"].into_iter();
                let id = ids.find(|id| wants(id, req)).unwrap();
                assert!(!ids.any(|id| wants(id, req)), "the pool must not choose");
                id
            });
            wanted.collect::<Vec<_>>()
        };
        assert_eq!(asked_for(&|_| true), ["codex:b", "codex:c"]);
        assert_eq!(asked_for(&|sent| sent == 0), ["codex:b"]);
    }

    #[test]
    fn a_move_looks_for_room_for_the_model_that_the_person_switched_to() {
        use vapor_proto::home::Family;
        let home = tempfile::tempdir().unwrap();
        // The pool takes equal logins in the order of their names.
        offers(
            home.path(),
            &[
                ("codex:a", "sol", "gpt-6.2-sol", &[]),
                ("codex:b", "terra", "gpt-6.1-terra", &["high", "ultra"]),
                // The newer release would lower the effort on the chosen model.
                ("codex:c", "terra", "gpt-6.2-terra", &["high"]),
            ],
        );
        let store = LocalPoolStore::in_memory();
        for id in ["codex:a", "codex:b", "codex:c"] {
            store
                .upsert_account(codex_account(id, id, home.path(), false))
                .unwrap();
        }
        let config = picked_codex(home.path(), Family::Sol);
        let request = asks(&config);
        let runner = PtySessionRunner::new(config, store);
        let switched = [
            "--model",
            "gpt-6.1-terra",
            "-c",
            "model_reasoning_effort=ultra",
        ]
        .map(String::from);
        runner.kept.borrow_mut().insert(
            ProviderKind::Codex,
            running::Kept::of(ProviderKind::Codex, &switched),
        );
        let (mut active, ..) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&active.writer));
        let own = AccountId("codex:own".into());
        let select = runner.select_replacement(own, request, false, Default::default());
        let found = active
            .ask_at_limit(&mut Vec::new(), false, &router, 0, select)
            .unwrap()
            .unwrap();
        let offer = found.result.unwrap().unwrap();
        assert_eq!(offer.account.id.0, "codex:b");
        assert_eq!(offer.lease.tier, ModelTier::Hydrogen);
        // A lost cache must not send the next request back to Sol.
        offers(home.path(), &[]);
        assert_eq!(runner.picked().unwrap().family, Family::Terra);
    }

    /// Second look at start-fixes. The saved options say how a session began. Its record says
    /// what the person switched to since, with /model and /effort.
    #[test]
    fn second_look_a_reopened_session_keeps_the_model_that_the_person_switched_to() {
        use vapor_providers::rex_recovery::Options;
        let dir = tempfile::tempdir().unwrap();
        let id = "0f8e6c1a-1111-4222-8333-444455556666";
        let cwd = dir.path().to_str().unwrap();
        let login = claude_account("claude:a", dir.path(), AccountReadiness::Ready);
        let record = vapor_providers::claude::conversation_path(dir.path(), cwd, id);
        fs::create_dir_all(record.parent().unwrap()).unwrap();
        let said = |model: &str, effort: &str| serde_json::json!({"type": "assistant", "effort": effort, "message": {"model": model}});
        let rows = [
            said("claude-fable-5-2", "high"),
            said("claude-opus-5-6", "xhigh"),
            serde_json::json!({"type": "attachment", "attachment": {"type": "ultra_effort_enter"}}),
        ];
        fs::write(&record, rows.map(|row| format!("{row}\n")).concat()).unwrap();
        let saved = Options {
            model: Some("claude-fable-5-2".into()),
            effort: Some("high".into()),
            permissions: "auto".into(),
            ..Default::default()
        };
        // Without saved options, as before the fix, the record alone decides.
        for options in [None, Some(saved)] {
            let mut config = RunnerConfig::new(ProviderKind::Claude, cwd);
            config.resume = Some(ResumeConversation {
                id: id.into(),
                account: login.id.clone(),
            });
            if let Some(options) = &options {
                crate::rex::recovery::apply(&mut config, options);
            }
            config.primer = false;
            let store = LocalPoolStore::in_memory();
            store.upsert_account(login.clone()).unwrap();
            let runner = PtySessionRunner::new(config, store);
            runner.remember_what_it_resumes();
            let argv = runner.build_spawn_spec(&login, true).unwrap().argv;
            let runs = running::Kept::of(login.provider, &argv);
            assert_eq!(
                (runs.model(), runs.effort(), runs.has_ultracode()),
                (Some("claude-opus-5-6"), Some("xhigh"), true),
                "with {options:?} the client starts with {argv:?}"
            );
        }
    }

    /// Closes and reopens a session that began on the first of these releases, at high, and whose
    /// record has `rows`. Says what its client starts with: model, level, and ultracode.
    fn reopened(
        provider: ProviderKind,
        releases: &[(&str, &str)],
        rows: &[serde_json::Value],
    ) -> (Option<String>, Option<String>, bool) {
        use vapor_proto::home::{Effort, Family};
        let id = "0198f0aa-1111-7222-8333-444455556666";
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let mut login = codex_account("login:a", "A", dir.path(), false);
        login.provider = provider;
        let claude = provider == ProviderKind::Claude;
        let record = if claude {
            vapor_providers::claude::conversation_path(dir.path(), cwd, id)
        } else {
            // The day on which this ID began.
            let day = dir.path().join("sessions/2025/08/28");
            day.join(format!("rollout-2025-08-28T12-32-14-{id}.jsonl"))
        };
        let header = serde_json::json!({
            "type": "session_meta", "payload": {"id": id, "cwd": cwd, "model_provider": "openai"}
        });
        let rows = std::iter::once(&header).chain(rows);
        let rows: String = rows.map(|row| format!("{row}\n")).collect();
        fs::create_dir_all(record.parent().unwrap()).unwrap();
        fs::write(&record, rows).unwrap();
        let offers: Vec<_> = releases
            .iter()
            .map(|(family, release)| {
                serde_json::json!({
                    "login": "login:a", "family": family, "release": release,
                    "efforts": ["high", "xhigh", "max"],
                })
            })
            .collect();
        let lists = serde_json::json!({"login:a": {
            "folder": "", "program": "", "asked": 1, "read": 1, "offers": offers,
        }});
        let cache = dir.path().join(".cache/vapor");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("models.json"), lists.to_string()).unwrap();
        let mut config = RunnerConfig::new(provider, cwd);
        config.primer = false;
        config.started = Some((
            dir.path().to_owned(),
            vapor_proto::dispatch::Started::new(
                if claude { Family::Opus } else { Family::Sol },
                Some(Effort::High),
            ),
        ));
        config.resume = Some(ResumeConversation {
            id: id.into(),
            account: login.id.clone(),
        });
        // What Vapor saved when the session began.
        let saved = vapor_providers::rex_recovery::Options {
            model: Some(releases[0].1.into()),
            effort: Some("high".into()),
            permissions: "auto".into(),
            ..Default::default()
        };
        crate::rex::recovery::apply(&mut config, &saved);
        let store = LocalPoolStore::in_memory();
        store.upsert_account(login.clone()).unwrap();
        let runner = PtySessionRunner::new(config, store);
        runner.remember_what_it_resumes();
        let argv = runner.build_spawn_spec(&login, true).unwrap().argv;
        let runs = running::Kept::of(provider, &argv);
        let [model, effort] = [runs.model(), runs.effort()].map(|word| word.map(String::from));
        (model, effort, runs.has_ultracode())
    }

    /// What Claude Code leaves in its record when the person typed a command.
    fn claude_answered(words: &str) -> serde_json::Value {
        let content = format!("<local-command-stdout>{words}</local-command-stdout>");
        serde_json::json!({"type": "user", "message": {"role": "user", "content": content}})
    }

    const OPUS: (&str, &str) = ("opus", "claude-opus-5-6");

    /// Second look at start-fixes. A session began at high, and the person raised it to max
    /// with ultracode. It comes back that way, whether or not a turn ran since.
    #[test]
    fn second_look_a_reopened_session_keeps_max_with_ultracode() {
        let reply = |effort: &str| {
            let message = serde_json::json!({"model": OPUS.1});
            serde_json::json!({"type": "assistant", "effort": effort, "message": message})
        };
        let said = "Ultracode on (this session only): dynamic workflows. Effort stays max";
        let mut rows = vec![
            reply("high"),
            claude_answered("Set effort level to max (this session only): Maximum capability"),
            claude_answered(said),
        ];
        let kept = (Some(OPUS.1.into()), Some("max".into()), true);
        assert_eq!(reopened(ProviderKind::Claude, &[OPUS], &rows), kept);
        let turn = serde_json::json!({"type": "ultra_effort_enter"});
        rows.push(serde_json::json!({"type": "attachment", "attachment": turn}));
        rows.push(reply("max"));
        assert_eq!(reopened(ProviderKind::Claude, &[OPUS], &rows), kept);
    }

    // [sessions.options]
    /// Codex records what the person picks with /model at once, in a row of its own. The next
    /// `turn_context` comes with the next prompt. A plain `codex resume` takes that row.
    #[test]
    fn second_look_a_reopened_codex_session_keeps_what_was_picked_while_idle() {
        let sol = ("sol", "gpt-6.2-sol");
        let mut rows = vec![
            serde_json::json!({
                "type": "turn_context", "payload": {"model": sol.1, "effort": "high"},
            }),
            serde_json::json!({"type": "event_msg", "payload": {
                "type": "thread_settings_applied",
                "thread_id": "0198f0aa-1111-7222-8333-444455556666",
                "thread_settings": {"model": sol.1, "reasoning_effort": "max"},
            }}),
        ];
        assert_eq!(
            reopened(ProviderKind::Codex, &[sol], &rows),
            (Some(sol.1.into()), Some("max".into()), false)
        );
        // A copy can include settings from the original conversation.
        rows.push(serde_json::json!({"type": "event_msg", "payload": {
            "type": "thread_settings_applied",
            "thread_id": "0198f0aa-1111-7222-8333-444455557777",
            "thread_settings": {"model": sol.1, "reasoning_effort": "high"},
        }}));
        assert_eq!(
            reopened(ProviderKind::Codex, &[sol], &rows).1.as_deref(),
            Some("max")
        );
        // Without a level Codex chooses its own, even when Vapor saved "high".
        let terra = ("terra", "gpt-6.1-terra");
        rows.push(serde_json::json!({"type": "event_msg", "payload": {
            "type": "thread_settings_applied", "thread_settings": {"model": terra.1},
        }}));
        assert_eq!(
            reopened(ProviderKind::Codex, &[sol, terra], &rows),
            (Some(terra.1.into()), None, false)
        );
        rows.push(serde_json::json!({
            "type": "turn_context", "payload": {"model": sol.1, "effort": "xhigh"},
        }));
        assert_eq!(
            reopened(ProviderKind::Codex, &[sol, terra], &rows),
            (Some(sol.1.into()), Some("xhigh".into()), false)
        );
    }

    // [sessions.options]
    /// The same in Claude Code, whose answer to /model names the model as the person reads it.
    #[test]
    fn second_look_a_reopened_claude_session_keeps_the_model_picked_while_idle() {
        let fable = ("fable", "claude-fable-5-2");
        let rows = [
            serde_json::json!({
                "type": "assistant", "effort": "high", "message": {"model": OPUS.1},
            }),
            claude_answered("Set model to `Fable 5.2` and saved as your default for new sessions"),
        ];
        let (model, ..) = reopened(ProviderKind::Claude, &[OPUS, fable], &rows);
        assert_eq!(model.as_deref(), Some(fable.1));
    }

    // [prompt.newest] [limit.switch]
    #[test]
    fn a_session_has_its_own_release_again_after_a_login_without_it() {
        let dir = tempfile::tempdir().unwrap();
        let id = "0f8e6c1a-1111-4222-8333-444455556666";
        let cwd = dir.path().to_str().unwrap();
        offers(
            dir.path(),
            &[
                ("claude:a", "opus", "claude-opus-5-5", &["high"]),
                ("claude:b", "opus", "claude-opus-5-6", &["high", "max"]),
            ],
        );
        let login = |name: &str| {
            let profile = dir.path().join(name);
            let record = vapor_providers::claude::conversation_path(&profile, cwd, id);
            fs::create_dir_all(record.parent().unwrap()).unwrap();
            fs::write(&record, "{}\n").unwrap();
            let id = format!("claude:{name}");
            (
                claude_account(&id, &profile, AccountReadiness::Ready),
                record,
            )
        };
        let mut config = RunnerConfig::new(ProviderKind::Claude, cwd);
        config.primer = false;
        config.started = Some((
            dir.path().to_owned(),
            vapor_proto::dispatch::Started::new(vapor_proto::home::Family::Opus, None),
        ));
        let replied = |runner: &PtySessionRunner<LocalPoolStore>,
                       (login, record): &(AccountRecord, PathBuf),
                       model: &str,
                       effort: &str| {
            runner.follow(login, id, u64::MAX);
            let mut file = fs::OpenOptions::new().append(true).open(record).unwrap();
            let row = serde_json::json!({
                "type": "assistant", "effort": effort, "message": {"model": model},
            });
            writeln!(file, "{row}").unwrap();
            runner.follow(login, id, u64::MAX);
        };
        let (a, b) = (login("a"), login("b"));
        // Even the first launch can land on the older release.
        let mut start = config.clone();
        start.started.as_mut().unwrap().1.effort = Some(vapor_proto::home::Effort::Max);
        let first = PtySessionRunner::new(start, LocalPoolStore::in_memory());
        first.build_spawn_spec(&a.0, true).unwrap();
        replied(&first, &a, "claude-opus-5-5", "high");
        let argv = first.build_spawn_spec(&b.0, false).unwrap().argv;
        let restored = running::Kept::of(b.0.provider, &argv);
        assert_eq!(restored.model(), Some("claude-opus-5-6"));
        assert_eq!(restored.effort(), Some("max"));

        let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
        let launch = |(login, _): &(AccountRecord, PathBuf)| {
            let argv = runner.build_spawn_spec(login, false).unwrap().argv;
            let runs = running::Kept::of(login.provider, &argv);
            [runs.model(), runs.effort()].map(|word| word.unwrap_or_default().to_owned())
        };
        replied(&runner, &b, "claude-opus-5-6", "max");
        assert_eq!(launch(&a), ["claude-opus-5-5", "high"]);
        let notice = runner.continued_on(b.0.provider, &a.0);
        assert!(notice.contains("claude-opus-5-5") && notice.contains("high"));
        replied(&runner, &a, "claude-opus-5-5", "high");
        assert_eq!(launch(&b), ["claude-opus-5-6", "max"]);
        assert_eq!(
            runner.continued_on(a.0.provider, &b.0),
            login_banner("Continued on", &b.0)
        );
    }

    #[test]
    fn the_picked_model_gets_its_own_tier_even_after_a_switch() {
        use vapor_proto::home::Family;
        let home = tempfile::tempdir().unwrap();
        for (family, tier) in [
            (Family::Astra, ModelTier::Frontier),
            (Family::Sol, ModelTier::Standard),
            (Family::Terra, ModelTier::Hydrogen),
        ] {
            let store = LocalPoolStore::in_memory();
            let mut codex = codex_account("codex:a", "A", home.path(), false);
            codex.usage.as_mut().unwrap().weekly = Some(window(0, None));
            let claude = claude_account("claude:b", home.path(), AccountReadiness::Ready);
            store.upsert_account(codex.clone()).unwrap();
            store.upsert_account(claude.clone()).unwrap();
            let config = picked_codex(home.path(), family);
            let mut req = AcquireLeaseRequest {
                session_id: config.session_id.clone(),
                host_id: config.host_id.clone(),
                provider: config.provider,
                tier: config.tier,
                exclude_accounts: vec![],
                allow_model_fallback: true,
                allow_cross_provider: false,
                has_queued_images: false,
                ttl_secs: 60,
            };
            let runner =
                PtySessionRunner::new(config, store).with_claude_auth_check(|_| Some(true));
            let first = runner.acquire(req.clone(), None).unwrap().unwrap();
            assert_eq!(first.tier, tier);
            let login = runner.find_account(&codex.id).unwrap();
            assert_eq!(
                login.active_frontier_sessions,
                u32::from(tier == ModelTier::Frontier)
            );
            runner.transport.release_lease(first.token).unwrap();

            req.allow_cross_provider = true;
            req.exclude_accounts.push(codex.id.clone());
            let mut before = availability::Snapshot::default();
            let away = runner
                .acquire(req.clone(), Some((&codex.id, &mut before, false)))
                .unwrap()
                .unwrap();
            assert_eq!(away.account_id, claude.id);
            runner.transport.release_lease(away.token).unwrap();
            req.provider = ProviderKind::Claude;
            req.exclude_accounts = vec![claude.id.clone()];
            let back = runner
                .acquire(req, Some((&claude.id, &mut before, false)))
                .unwrap()
                .unwrap();
            assert_eq!(back.account_id, codex.id);
            assert_eq!(back.tier, tier);
            runner.transport.release_lease(back.token).unwrap();
        }
    }

    #[test]
    fn a_smaller_lease_is_returned_before_astra_starts() {
        let home = tempfile::tempdir().unwrap();
        let config = picked_codex(home.path(), vapor_proto::home::Family::Astra);
        let transport = StickyTransport {
            account: codex_account("codex:a", "A", home.path(), false),
            other: None,
            tier: ModelTier::Standard,
            requests: Mutex::default(),
            released: Mutex::default(),
        };
        let runner = PtySessionRunner::new(config, transport)
            .with_spawn_customizer(|_, _| panic!("Astra cannot use a Standard lease"));
        assert!(runner.lease_and_spawn().is_err());
        let requests = runner.transport.requests.lock().unwrap();
        assert_eq!(requests[0].tier, ModelTier::Frontier);
        assert!(!requests[0].allow_model_fallback);
        assert_eq!(*runner.transport.released.lock().unwrap(), [LeaseToken(7)]);
    }

    // [sessions.reopen]
    #[test]
    fn a_resume_retries_the_original_login_after_a_new_login_wins_the_lease() {
        struct LateLogin {
            store: LocalPoolStore,
            arriving: Mutex<Option<AccountRecord>>,
        }
        impl PoolTransport for LateLogin {
            fn acquire_lease(
                &self,
                req: AcquireLeaseRequest,
            ) -> Result<Option<vapor_proto::Lease>, String> {
                let arriving = self.arriving.lock().unwrap().take();
                if let Some(account) = &arriving {
                    self.store.upsert_account(account.clone())?;
                } else {
                    assert!(self.store.snapshot()?.leases.is_empty());
                    assert!(req.exclude_accounts.contains(&AccountId("codex:a".into())));
                }
                let lease = self.store.acquire_lease(req)?;
                if let Some(account) = arriving {
                    assert_eq!(lease.as_ref().unwrap().account_id, account.id);
                }
                Ok(lease)
            }
            fn list_accounts(&self) -> Result<Vec<AccountRecord>, String> {
                self.store.list_accounts()
            }
            fn release_lease(&self, token: LeaseToken) -> Result<(), String> {
                self.store.release_lease(token)
            }
            fn renew_lease(&self, token: LeaseToken, ttl_secs: u64) -> Result<bool, String> {
                self.store.renew_lease(token, ttl_secs)
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let id = "0198f0aa-1111-7222-8333-444455556666";
        // Both logins have a copy. A file lookup alone would accept the wrong one.
        let login = |name: &str| {
            let profile = dir.path().join(name);
            let day = profile.join("sessions/2026/12/22");
            fs::create_dir_all(&day).unwrap();
            let header = serde_json::json!({
                "type": "session_meta", "payload": {"id": id, "cwd": cwd, "model_provider": "openai"}
            });
            fs::write(
                day.join(format!("rollout-2026-12-22T00-00-00-{id}.jsonl")),
                header.to_string(),
            )
            .unwrap();
            codex_account(&format!("codex:{name}"), name, &profile, false)
        };
        let store = LocalPoolStore::in_memory();
        let original = login("b");
        let mut config = RunnerConfig::new(ProviderKind::Codex, cwd);
        config.primer = false;
        config.resume = Some(ResumeConversation {
            id: id.into(),
            account: original.id.clone(),
        });
        store.upsert_account(original).unwrap();
        let transport = LateLogin {
            store,
            arriving: Mutex::new(Some(login("a"))),
        };
        let client = dir.path().join("client");
        write_script(&client, "#!/bin/sh\nexit 0\n");
        let runner = PtySessionRunner::new(config, transport).with_spawn_customizer(
            move |account, mut spec| {
                assert_eq!(account.id.0, "codex:b");
                assert!(spec.argv.windows(2).any(|w| w == ["resume", id]));
                spec.program = client.to_string_lossy().into_owned();
                spec
            },
        );
        let (lease, mut active) = runner.lease_and_spawn().unwrap();
        active.child.wait().unwrap();
        runner.transport.release_lease(lease.token).unwrap();
        assert!(runner.transport.store.snapshot().unwrap().leases.is_empty());
    }

    #[test]
    fn a_resume_stops_if_the_pool_ignores_the_excluded_login() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = RunnerConfig::new(ProviderKind::Codex, dir.path().to_string_lossy());
        config.resume = Some(ResumeConversation {
            id: "0198f0aa-1111-7222-8333-444455556666".into(),
            account: AccountId("codex:b".into()),
        });
        let transport = StickyTransport {
            account: codex_account("codex:a", "A", dir.path(), false),
            other: None,
            tier: config.tier,
            requests: Mutex::default(),
            released: Mutex::default(),
        };
        let runner = PtySessionRunner::new(config, transport)
            .with_spawn_customizer(|_, _| panic!("wrong login"));
        let err = runner.lease_and_spawn().err().unwrap();
        assert!(err.contains("No eligible harness"), "{err}");
        assert_eq!(*runner.transport.released.lock().unwrap(), [LeaseToken(7)]);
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

    // [prompt.models]
    #[test]
    fn opus_skips_a_login_out_of_opus_but_can_use_one_out_of_sonnet() {
        use vapor_proto::{QuotaGroup, dispatch::Started, home::Family};

        let home = tempfile::tempdir().unwrap();
        let now = now_secs();
        let login = |id: &str, full: &str, reset| {
            metered(
                id,
                home.path(),
                UsageSnapshot {
                    observed_at_secs: now,
                    weekly: Some(window(5_000, Some(reset))),
                    groups: vec![QuotaGroup {
                        name: full.into(),
                        models: vec![full.into()],
                        weekly: Some(window(10_000, Some(reset))),
                        five_hour: None,
                    }],
                    ..UsageSnapshot::default()
                },
            )
        };
        let store = LocalPoolStore::in_memory();
        store
            .upsert_account(login("claude:a", "opus", now + 3_600))
            .unwrap();
        store
            .upsert_account(login("claude:b", "sonnet", now + 7_200))
            .unwrap();
        let mut config = RunnerConfig::new(ProviderKind::Claude, home.path().to_string_lossy());
        config.started = Some((home.path().to_owned(), Started::new(Family::Opus, None)));
        let request = AcquireLeaseRequest {
            session_id: config.session_id.clone(),
            host_id: config.host_id.clone(),
            provider: config.provider,
            tier: config.tier,
            exclude_accounts: vec![],
            has_queued_images: false,
            allow_model_fallback: false,
            allow_cross_provider: false,
            ttl_secs: 300,
        };
        let runner = PtySessionRunner::new(config, store)
            .with_spawn_customizer(|_, _| panic!("Opus has no room left"));
        let lease = runner.acquire(request.clone(), None).unwrap().unwrap();
        assert_eq!(lease.account_id.0, "claude:b");

        // The second login can also reach its limit between the lease and the launch.
        runner
            .transport
            .upsert_account(login("claude:b", "opus", now + 7_200))
            .unwrap();
        assert!(runner.spawn_for_lease(&lease, true).is_err());
        runner.transport.release_lease(lease.token).unwrap();
        assert!(runner.acquire(request.clone(), None).unwrap().is_none());

        // A full Sonnet meter must not move the earliest Opus reset to the back.
        runner
            .transport
            .upsert_account(login("claude:a", "sonnet", now + 3_600))
            .unwrap();
        runner
            .transport
            .upsert_account(claude_account(
                "claude:b",
                home.path(),
                AccountReadiness::Ready,
            ))
            .unwrap();
        let lease = runner.acquire(request, None).unwrap().unwrap();
        assert_eq!(lease.account_id.0, "claude:a");
        runner.transport.release_lease(lease.token).unwrap();
        assert!(runner.transport.snapshot().unwrap().leases.is_empty());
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
        available.usage.as_mut().unwrap().groups.clear();
        store.upsert_account(available.clone()).unwrap();
        let mut other = codex_account("codex:c", "C", Path::new("/fixture/c"), false);
        other.usage.as_mut().unwrap().weekly = Some(window(0, None));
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

    #[test]
    fn codex_writer_rechecks_an_interrupted_tree_once_and_respects_a_complete_scan() {
        let dir = unique_temp_dir("codex-writer");
        let sessions = dir.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let first = sessions.join("rollout-1.jsonl");
        let second = sessions.join("rollout-2.jsonl");
        for (file, id) in [(&first, "client"), (&second, "sibling")] {
            let meta = serde_json::json!({"type":"session_meta","payload":{
                "id":id, "cwd":"/elsewhere", "source":"cli", "thread_source":"user"
            }});
            fs::write(file, format!("{meta}\n")).unwrap();
        }
        let owned = Some(vec![first.clone()]);
        let both = Some(vec![first.clone(), second]);
        // A second stable read of one writer cannot settle a conflict
        // between two observations of the original tree.
        assert_eq!(
            conversation_from_scan(Some(&dir), WriterScan::Changed, || {
                panic!("conflicting observations must end this probe")
            }),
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
            let result = conversation_from_scan(Some(&dir), first, || {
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

        let typed = dir.join("typed");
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
                 stty -echo\n\
                 printf '%s' \"$(< '{limit}')\"\n\
                 read -r -t 8 line || exit 8\n\
                 printf '%s' \"$line\" > '{typed}'\n\
                 printf \"\\033[2J\\033[HContinuing after reset\\r\\n\"\n\
                 exit 0\n",
                limit = frame_file(&dir, "limit", vapor_vt::samples::CODEX_USAGE_LIMIT),
                typed = typed.display(),
            ),
        );

        let store = Arc::new(LocalPoolStore::in_memory());
        // What the daemon knows about the login before and at the limit, and after the claim.
        let a_with = {
            let (pool, folder) = (Arc::clone(&store), cfg_a.to_string_lossy().into_owned());
            move |percent, free: bool| {
                let reset = free.then(|| free_resets::free(None)).flatten();
                let login = AccountRecord {
                    label: "Codex A".into(),
                    config_dir: Some(folder.clone()),
                    ..free_resets::login("codex:a", percent, reset)
                };
                pool.upsert_account(login).unwrap();
            }
        };
        a_with(60, true);
        let refused = a_with.clone();
        store
            .upsert_account(codex_account("codex:b", "Codex B", &cfg_b, false))
            .unwrap();

        let mut config = RunnerConfig::new(ProviderKind::Codex, dir.to_string_lossy().as_ref());
        config.session_id = SessionId("codex-reset-sess".to_string());
        config.pace = Pace::default().faster(10);
        config.handoff_dir = dir.join("handoffs");

        let events: Arc<Mutex<Vec<PoolEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);
        let claim_calls = Arc::new(AtomicUsize::new(0));
        let claim_calls_cb = Arc::clone(&claim_calls);
        let script_str = script.to_string_lossy().into_owned();

        let out = BufWriter::default();
        let terminal = std::thread::current().id();
        let outcome = PtySessionRunner::from_shared(config, store)
            .with_spawn_customizer(move |_acc, mut spec| {
                spec.program = script_str.clone();
                spec.argv.clear();
                spec
            })
            .with_event_callback(move |ev| {
                if matches!(ev, PoolEvent::LimitHit { .. }) {
                    refused(100, true);
                }
                events_cb.lock().unwrap().push(ev);
            })
            .with_claim_reset_callback(move |acc| {
                assert_ne!(terminal, std::thread::current().id());
                claim_calls_cb.fetch_add(1, Ordering::SeqCst);
                a_with(0, false);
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
        // The client waits at its limit until somebody types.
        assert_eq!(fs::read_to_string(&typed).unwrap(), CONTINUE_PROMPT);
        assert!(
            captured.contains("── Free reset claimed on Codex A ──"),
            "expected the claim's banner in:\n{captured}"
        );
        assert!(!captured.contains("No login has room"), "{captured}");

        let recorded = events.lock().unwrap();
        assert!(
            recorded
                .iter()
                .any(|e| matches!(e, PoolEvent::SessionStarted { .. })),
            "expected SessionStarted event: {recorded:?}"
        );
        let limits = recorded
            .iter()
            .filter(|e| matches!(e, PoolEvent::LimitHit { .. }));
        assert_eq!(limits.count(), 1, "{recorded:?}");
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

    // [limit.wait] The person switched from Sonnet to Opus before reaching the limit.
    #[test]
    fn a_waiting_session_uses_the_running_models_week_and_the_shared_meters() {
        use vapor_proto::home::Family;
        let dir = tempfile::tempdir().unwrap();
        let mut config = RunnerConfig::new(ProviderKind::Claude, dir.path().to_string_lossy());
        config.started = Some((
            dir.path().to_owned(),
            vapor_proto::dispatch::Started::new(Family::Sonnet, None),
        ));
        let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
        let switched = ["--model", "claude-opus-5-6"].map(String::from);
        runner.kept.borrow_mut().insert(
            ProviderKind::Claude,
            running::Kept::of(ProviderKind::Claude, &switched),
        );
        let full = || Some(window(10_000, Some(u64::MAX)));
        let group = |name: &str| vapor_proto::QuotaGroup {
            name: name.into(),
            models: vec![name.into()],
            five_hour: None,
            weekly: full(),
        };
        let mut usage = UsageSnapshot {
            observed_at_secs: 100,
            five_hour: None,
            weekly: None,
            groups: vec![group("sonnet")],
            earned_reset_available: false,
        };
        let login = |usage| metered("claude:a", dir.path(), usage);
        let current = login(usage.clone());
        runner
            .own_wait
            .replace(Some(own_login::OwnWait::new(&current, 99, None, 0)));
        let returned = |usage: &UsageSnapshot, now| {
            let mut usage = usage.clone();
            usage.observed_at_secs = now;
            runner.own_login_returned(&[login(usage)], now)
        };
        assert!(returned(&usage, 100));
        usage.groups = vec![group("sonnet"), group("opus")];
        usage.groups[1].weekly = Some(window(10_000, Some(200)));
        assert!(!returned(&usage, 102));
        usage.five_hour = full();
        assert!(!returned(&usage, 103));
        usage.five_hour = None;
        assert!(!returned(&usage, 199));
        usage.five_hour = full();
        assert!(!returned(&usage, 200));
        usage.weekly = usage.five_hour.take();
        assert!(!returned(&usage, 201));
        usage.weekly = None;
        assert!(returned(&usage, 202));
    }

    // [limit.wait] The original must take the sentence and Enter after a focus report.
    #[test]
    #[ignore = "waits for the next login poll in a real PTY (scripts/long-tests.sh)"]
    fn a_waiting_codex_session_goes_on_when_its_own_login_has_room_again() {
        second_look::assert_goes_on(
            ProviderKind::Codex,
            vapor_vt::samples::CODEX_USAGE_LIMIT,
            false,
        );
    }

    // [limit.wait] The spare is available throughout the wait, including before the reset.
    #[test]
    #[ignore = "waits for the next login poll in a real PTY (scripts/long-tests.sh)"]
    fn switching_off_keeps_the_original_codex_until_its_own_reset() {
        second_look::assert_goes_on(
            ProviderKind::Codex,
            vapor_vt::samples::CODEX_USAGE_LIMIT,
            true,
        );
    }

    #[test]
    #[ignore = "waits for the next login poll in a real PTY (scripts/long-tests.sh)"]
    fn a_waiting_claude_session_goes_on_when_its_own_login_has_room_again() {
        second_look::assert_goes_on(
            ProviderKind::Claude,
            vapor_vt::samples::CLAUDE_LIMIT_WAIT,
            false,
        );
    }

    #[test]
    #[ignore = "waits for the next login poll in a real PTY (scripts/long-tests.sh)"]
    fn an_old_limit_in_the_history_does_not_keep_a_session_at_its_limit() {
        second_look::assert_goes_on(
            ProviderKind::Claude,
            vapor_vt::samples::CLAUDE_LIMIT_HISTORY,
            false,
        );
    }

    // [limit.safe] A resumed conversation can end in the previous login's refusal.
    #[test]
    fn admission_distinguishes_the_history_from_a_live_limit() {
        use vapor_vt::samples::{CLAUDE_LIMIT_HISTORY, CLAUDE_LIMIT_WAIT};
        for (frame, opened, admitted) in [
            (CLAUDE_LIMIT_HISTORY, true, true),
            (CLAUDE_LIMIT_HISTORY, false, false),
            (CLAUDE_LIMIT_WAIT, true, false),
        ] {
            let (mut client, tx, _, _) = idle_handoff_client();
            client.opening_history = opened.then_some((0, 0));
            tx.send(PtyEvent::Output(frame.as_bytes().to_vec()))
                .unwrap();
            let result = wait_for_replacement_admission(
                &mut client,
                Duration::from_secs(1),
                &SessionApproval::new(true),
                FolderAnswerer::finished(Instant::now()),
                |_, _| true,
            );
            assert_eq!(matches!(result, AdmissionResult::Admitted), admitted);
            assert_eq!(client.ready_for_swap().unwrap(), admitted);
        }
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
    #[ignore = "waits for a real PTY handoff and the first client to exit (scripts/long-tests.sh)"]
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
                "#!/bin/sh\n{MOCK_CLIENT_TIMEOUT}\n\
                 cat '{limit}'\n\
                 while IFS= read -r line; do :; done\n",
                limit = handoff_limit_file(&dir)
            ),
        );

        // Admission precedes retiring A; B must stay alive until it receives
        // the handoff instead of racing the runner with a fixed exit timer.
        let script_b = dir.join("mock_b.sh");
        write_script(
            &script_b,
            &format!(
                "#!/bin/sh\n{MOCK_CLIENT_TIMEOUT}\n\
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
            "-c",
            r#"sandbox_mode="workspace-write""#,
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

        assert_eq!(outcome.exit_code, 0, "terminal output: {}", out.text());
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
        // The original options and Vapor's own follow the user to the replacement account.
        let mut options = own_codex_options();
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
    fn the_next_launch_runs_what_the_person_switched_to_in_the_client() {
        let dir = unique_temp_dir("kept-model");
        let id = "0f8e6c1a-1111-4222-8333-444455556666";
        let cwd = dir.to_string_lossy().into_owned();
        let path = vapor_providers::claude::conversation_path(&dir, &cwd, id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            "{\"type\":\"assistant\",\"message\":{\"model\":\"claude-fable-5-5\"}}\n",
        )
        .unwrap();
        let mut account = codex_account("claude:a", "a", &dir, false);
        account.provider = ProviderKind::Claude;
        let mut config = RunnerConfig::new(ProviderKind::Claude, cwd);
        config.primer = false;
        config.extra_args = vec!["--model".into(), "opus".into()];
        let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
        runner.follow(&account, id, u64::MAX);
        for (initial, model) in [(true, "opus"), (false, "claude-fable-5-5")] {
            let argv = runner.build_spawn_spec(&account, initial).unwrap().argv;
            let named: Vec<_> = argv.windows(2).filter(|w| w[0] == "--model").collect();
            assert_eq!(named.len(), 1, "{argv:?}");
            assert_eq!(named[0][1], model, "{argv:?}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    // At a limit Codex goes on by itself with its reserve model, at that model's own level.
    // It saves the way back in that login alone, and the person chose neither.
    #[test]
    fn the_next_login_gets_the_persons_model_after_codex_stepped_down_by_itself() {
        use vapor_proto::home::{Effort, Family};
        let dir = tempfile::tempdir().unwrap();
        // The record is in the folder of the day that its ID begins with.
        let id = "01a29d9f-6a00-7222-8333-444455556666";
        let day = dir.path().join("a/sessions/2026/12/22");
        fs::create_dir_all(&day).unwrap();
        let record = day.join(format!("rollout-2026-12-22T12-00-00-{id}.jsonl"));
        let full = codex_account("codex:a", "A", &dir.path().join("a"), false);
        let next = codex_account("codex:b", "B", &dir.path().join("b"), false);
        let turn = |(model, level): (&str, &str)| {
            let row = serde_json::json!({
                "type": "turn_context", "payload": {"model": model, "effort": level},
            });
            format!("{row}\n")
        };
        let astra = ("gpt-6.3-astra", "max");
        // The person started with Astra, and can have picked another model in Codex since.
        for chosen in [astra, ("gpt-6.2-sol", "xhigh")] {
            for reopened in [false, true] {
                let mut config = picked_codex(dir.path(), Family::Astra);
                config.started.as_mut().unwrap().1.effort = Some(Effort::Max);
                let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
                fs::write(&record, "").unwrap();
                if !reopened {
                    // Vapor follows a running client from its first turn.
                    runner.follow(&full, id, u64::MAX);
                }
                let turns = [astra, chosen, ("gpt-reserve", "medium")].map(turn);
                fs::write(&record, turns.concat()).unwrap();
                runner.follow(&full, id, u64::MAX);
                let argv = runner.build_spawn_spec(&next, false).unwrap().argv;
                let runs = running::Kept::of(ProviderKind::Codex, &argv);
                let want = (Some(chosen.0), Some(chosen.1));
                assert_eq!((runs.model(), runs.effort()), want, "{argv:?}");
            }
        }
    }

    #[test]
    fn strip_cli_initial_prompt_keeps_flags_and_drops_one_shot_prompts() {
        let s = |xs: &[&str]| xs.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
        let saved = "0f8e6c1a-1111-4222-8333-444455556666";
        let strip_cli_initial_prompt =
            |provider, args: &[String]| replacement_cli_args(provider, args).unwrap();
        // Claude takes the prompt as a bare word, before or after its options.
        assert_eq!(
            strip_cli_initial_prompt(
                ProviderKind::Claude,
                &s(&[
                    "do it",
                    "--verbose",
                    "again",
                    "--model",
                    "opus",
                    "--effort=high",
                    "and again",
                    "--add-dir",
                    "a",
                    "b",
                    "--permission-mode",
                    "plan",
                    "last",
                ])
            ),
            s(&[
                "--verbose",
                "--model",
                "opus",
                "--effort=high",
                "--add-dir",
                "a",
                "b",
                "--permission-mode",
                "plan",
            ])
        );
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
                &s(&["--model", "opus", "--resume", saved, "--", "continue"])
            ),
            s(&["--model", "opus", "--resume", saved])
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
    fn a_client_in_another_folder_gets_the_whole_path_of_what_was_typed() {
        let dir = tempfile::tempdir().unwrap();
        let [first, moved] = ["first", "moved"].map(|name| dir.path().join(name));
        for folder in ["first/lib", "first/opus", "first/own", "moved/own"] {
            fs::create_dir_all(dir.path().join(folder)).unwrap();
        }
        fs::write(first.join("tools.json"), "{}").unwrap();
        let [first, moved] = [&first, &moved].map(|folder| folder.to_str().unwrap());
        let words = |tools: &str, lib: &str| {
            let (own, json) = ("./own", r#"{"a.b": 1}"#);
            let line = ["--model", "opus", "--mcp-config", tools, lib, own, json];
            line.map(str::to_owned)
        };
        let mut line = words("tools.json", "--add-dir=./lib");
        whole_paths(&mut line, first, moved);
        let (tools, lib) = (
            format!("{first}/tools.json"),
            format!("--add-dir={first}/./lib"),
        );
        assert_eq!(line, words(&tools, &lib));
    }

    /// `--continue`, a list, or a search opens what another login has there, or stops the
    /// client.
    #[test]
    fn a_replacement_keeps_only_a_conversation_that_is_named_by_its_id() {
        let id = "0f8e6c1a-1111-4222-8333-444455556666";
        let (named, listed) = (format!("--resume={id}"), "--resume=the export".to_string());
        for (opened, kept) in [
            (&["-c"][..], &[][..]),
            (&["--continue"], &[]),
            (&["--continue", "--fork-session"], &[]),
            (&["-r"], &[]),
            (&["--resume"], &[]),
            (&["--resume", "the export"], &[]),
            (&[&listed], &[]),
            (&["--from-pr"], &[]),
            (&["--from-pr", "12"], &[]),
            (&["--from-pr=12"], &[]),
            (&["--teleport"], &[]),
            (&["-r", id], &["-r", id]),
            (&[&named], &[&named]),
            (
                &["--resume", id, "--fork-session"],
                &["--resume", id, "--fork-session"],
            ),
        ] {
            // The prompt is the word after the last option, so it goes as well.
            let line = [&["--verbose"], opened, &["--model", "opus", "go on"]].concat();
            let line: Vec<String> = line.into_iter().map(String::from).collect();
            assert_eq!(
                replacement_cli_args(ProviderKind::Claude, &line).unwrap(),
                [&["--verbose"], kept, &["--model", "opus"]].concat(),
                "{opened:?}"
            );
        }
    }

    #[test]
    #[ignore = "waits for a real PTY handoff and the first client to exit (scripts/long-tests.sh)"]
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
                "#!/bin/sh\n{MOCK_CLIENT_TIMEOUT}\n\
                 printf '\\033[?1049h\\033[?1000h'\n\
                 cat '{limit}'\n\
                 while IFS= read -r line; do :; done\n",
                limit = handoff_limit_file(&dir)
            ),
        );
        let script_b = dir.join("mock_b.sh");
        write_script(
            &script_b,
            &format!(
                "#!/bin/sh\n{MOCK_CLIENT_TIMEOUT}\n\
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

        assert_eq!(outcome.exit_code, 0, "terminal output: {}", out.text());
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
        let mut expected_replacement = own_codex_options();
        expected_replacement.extend(flags);
        let mut expected_initial = expected_replacement.clone();
        expected_initial.extend(["--".to_string(), "Read /tmp/old-handoff.md".to_string()]);
        assert_eq!(argvs[0].1, expected_initial);
        assert_eq!(argvs[1].1, expected_replacement);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_resume_and_fork_args_are_dropped_on_replacement_spawn() {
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
    #[ignore = "waits for a real PTY handoff and the first client to exit (scripts/long-tests.sh)"]
    fn codex_resume_session_rotates_to_alternate_codex_harness_without_resume_args() {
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
                "#!/bin/sh\n{MOCK_CLIENT_TIMEOUT}\n\
                 cat '{limit}'\n\
                 while IFS= read -r line; do :; done\n",
                limit = handoff_limit_file(&dir)
            ),
        );
        let script_b = dir.join("mock_b.sh");
        write_script(
            &script_b,
            &format!(
                "#!/bin/sh\n{MOCK_CLIENT_TIMEOUT}\n\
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
                "#!/bin/sh\n{MOCK_CLIENT_TIMEOUT}\n\
                 stty -echo\n\
                 cat '{idle}'\n\
                 IFS= read -r line || exit 1\n\
                 printf \"\\033[2J\\033[HRECEIVED_CLAUDE: %s\\r\\n\" \"$line\"\n\
                 exit 0\n",
                idle = frame_file(&dir, "claude-idle", vapor_vt::samples::CLAUDE_IDLE)
            ),
        );

        let store = LocalPoolStore::in_memory();
        for (id, label, folder) in [
            ("codex:a", "Codex A", &cfg_a),
            ("codex:b", "Codex B", &cfg_b),
        ] {
            let mut login = codex_account(id, label, folder, false);
            login.usage.as_mut().unwrap().weekly = Some(window(0, None));
            store.upsert_account(login).unwrap();
        }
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

        assert_eq!(outcome.exit_code, 0, "terminal output: {}", out.text());
        assert_eq!(outcome.swap_epoch, SwapEpoch(1));
        assert_eq!(
            outcome.active_provider,
            ProviderKind::Codex,
            "terminal output: {}",
            out.text()
        );
        assert_eq!(outcome.active_account_id, AccountId("codex:b".into()));
        assert!(out.text().contains("RECEIVED_HANDOFF: "));

        let argvs = observed_argvs.lock().unwrap();
        assert_eq!(argvs.len(), 2);
        assert_eq!(argvs[0].0, "codex:a");
        assert_eq!(argvs[1].0, "codex:b");
        let mut options = own_codex_options();
        options.extend(["-m".to_string(), "gpt-6.3-astra".to_string()]);
        assert_eq!(argvs[1].1, options);
        options.extend([
            "resume".to_string(),
            "01a279d3-f01c-70c3-b379-18f73d546c51".to_string(),
        ]);
        assert_eq!(argvs[0].1, options);
    }

    #[test]
    fn a_refused_codex_setting_keeps_the_limit_and_the_way_to_continue() {
        let reason = "Vapor can't set `sandbox_mode` with Codex 0.181.0, so run `vapor update` or install an older Codex.";
        let mut misses = vec![("work".into(), SwitchMiss::launch_failure(reason))];
        let wait = &waits(None);
        assert_eq!(
            rotation_wait_notice(wait, &misses, false, None),
            format!(
                "\r\n[vapor] {reason} Vapor will try again when space opens or in 2 minutes.\r\n"
            )
        );
        assert_eq!(
            rotation_wait_notice(wait, &misses, true, None),
            format!("\r\n[vapor] {reason}\r\n")
        );
        let model = LimitedModel::Named("Fable".into());
        let headline = |misses: &[_]| {
            rotation_failed_headline("Claude usage limit reached", Some(&model), misses, wait)
        };
        let hint = "To keep working, press Esc and switch models with /model.";
        assert_eq!(
            headline(&misses),
            format!("Claude Fable limit reached. {reason} {hint}")
        );
        misses.push(("home".into(), SwitchMiss::Limited));
        let mixed = headline(&misses);
        for part in [
            "Claude Fable limit reached.",
            "home is at its limit too",
            reason,
            hint,
        ] {
            assert!(mixed.contains(part), "{mixed}");
        }
        misses.push(("other".into(), SwitchMiss::StartupFailed));
        let retry = rotation_wait_notice(wait, &misses, false, Some(StartupRetry::QUICK));
        assert!(
            retry.contains(reason) && retry.contains("check again in a few seconds"),
            "{retry}"
        );
        assert_eq!(
            SwitchMiss::launch_failure("unrelated failure"),
            SwitchMiss::StartupFailed
        );
    }

    fn waits(says: Option<&str>) -> at_limit::Waits {
        at_limit::Waits {
            at_most: Duration::from_secs(120),
            anywhere: true,
            says: says.map(str::to_owned),
        }
    }

    // [limit.wait] The person reads which login is back first, and when.
    #[test]
    fn a_waiting_session_says_what_it_waits_for() {
        let known = waits(Some("Work is back at 7:30pm."));
        assert_eq!(
            rotation_wait_notice(&known, &[], false, None),
            "\r\n[vapor] No login has room. Vapor will try again when space opens. Work is back \
             at 7:30pm.\r\n"
        );
        let headline =
            |waits| rotation_failed_headline("Codex usage limit reached", None, &[], waits);
        assert_eq!(
            headline(&known),
            "Codex usage limit reached. No login has room. Work is back at 7:30pm."
        );
        // It stays with its own login, whether or not another one has room.
        let mut claims = waits(Some("Vapor is claiming the free reset of Work."));
        claims.anywhere = false;
        assert_eq!(
            rotation_wait_notice(&claims, &[], false, None),
            "\r\n[vapor] Vapor is claiming the free reset of Work. The session goes on after \
             that.\r\n"
        );
        assert_eq!(
            headline(&claims),
            "Codex usage limit reached. Vapor is claiming the free reset of Work."
        );
    }

    /// What a session that could not move off a limit says to the person: the limit, what
    /// became of each harness tried, and the way out a model limit leaves open.
    #[test]
    fn a_failed_rotation_says_what_each_harness_did_and_how_to_keep_working() {
        let fable = LimitedModel::Named("Fable".into());
        let tried = |pairs: &[(&str, SwitchMiss)]| -> Vec<(String, SwitchMiss)> {
            pairs
                .iter()
                .map(|(l, m)| ((*l).to_string(), m.clone()))
                .collect()
        };
        let mut home = claude_account(
            "home",
            Path::new("/logins/my home"),
            AccountReadiness::Ready,
        );
        home.provider = ProviderKind::Codex;
        let asks = |question| SwitchMiss::Asks(question, command_to_open(&home));
        let mixed = tried(&[
            ("work", SwitchMiss::Limited),
            ("home", asks(StartQuestion::Hooks)),
        ]);
        let wait = &waits(None);
        assert_eq!(
            rotation_wait_notice(wait, &mixed, false, Some(wait.at_most)),
            "\r\n[vapor] home asks whether to trust its hooks. Vapor keeps trying.\r\n"
        );
        assert!(rotation_wait_notice(wait, &mixed[..1], false, None).contains("No login has room"));
        let late = tried(&[
            ("work", SwitchMiss::Limited),
            ("home", SwitchMiss::DidNotStart),
        ]);
        assert_eq!(
            rotation_wait_notice(wait, &late, false, Some(wait.at_most)),
            "\r\n[vapor] home did not reach its prompt. Vapor keeps trying.\r\n"
        );
        let refused = tried(&[("", SwitchMiss::NoAnswer)]);
        assert_eq!(
            rotation_wait_notice(wait, &refused, false, Some(StartupRetry::QUICK)),
            "\r\n[vapor] Vapor could not ask for another login. Vapor will check again in a few \
             seconds.\r\n"
        );
        assert_eq!(
            rotation_failed_headline("Codex usage limit reached", None, &refused, wait),
            "Codex usage limit reached. Vapor could not ask for another login."
        );
        // The first retry is soon and the others are late. The line is the same, so it is
        // written once.
        let changed = tried(&[("work", SwitchMiss::Limited), ("", SwitchMiss::Changed)]);
        for retry in [StartupRetry::QUICK, wait.at_most] {
            assert_eq!(
                rotation_wait_notice(wait, &changed, false, Some(retry)),
                "\r\n[vapor] The conversation changed during the switch. Vapor keeps trying.\r\n"
            );
        }
        assert_eq!(
            rotation_failed_headline("Codex usage limit reached", None, &changed, wait),
            "Codex usage limit reached. No other login took over: work is at its limit too, \
             and the conversation changed during the switch."
        );
        assert_eq!(
            rotation_failed_headline("Codex usage limit reached", None, &mixed, wait),
            "Codex usage limit reached. No other login took over: work is at its limit too, \
             and home asks whether to trust its hooks. To answer, run \
             `CODEX_HOME='/logins/my home' codex` in this session's folder."
        );
        home.config_dir = None;
        assert_eq!(command_to_open(&home), "codex");
        assert_eq!(
            rotation_failed_headline("Claude usage limit reached", None, &[], wait),
            "Claude usage limit reached. No login has room."
        );
        assert_eq!(
            rotation_failed_headline("Claude usage limit reached", Some(&fable), &[], wait),
            "Claude Fable limit reached. No login has room. \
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
                wait,
            ),
            "Claude Fable limit reached. No other login took over: personal is at its limit \
             too, and work did not reach its prompt. \
             To keep working, press Esc and switch models with /model."
        );
        assert_eq!(
            rotation_failed_headline(
                "Claude usage limit reached",
                Some(&LimitedModel::Unnamed),
                &tried(&[("personal", SwitchMiss::Limited)]),
                wait,
            ),
            "Claude model limit reached. No other login took over: personal is at its limit \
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
                wait,
            ),
            "Codex usage limit reached. No other login took over: a and b are at their limits \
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
                wait,
            ),
            "Claude usage limit reached. No other login took over: a, b, and c did not reach \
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

    // [limit.wait] The other models can go on with a login whose client names the one that is
    // used up.
    #[test]
    fn a_refusal_that_names_a_model_keeps_no_login_out() {
        for (limit, listed) in [("Fable", false), ("weekly", true)] {
            let (mut active, ..) = idle_handoff_client();
            let rule = "─".repeat(56);
            active.draw(
                format!(
                    "\x1b[2J\x1b[H  ⎿  You've hit your {limit} limit · resets Dec 21 at 11pm\r\n\
                     {rule}\r\n What do you want to do?\r\n\r\n \
                     ❯ 1. Stop and wait for limit to reset\r\n   \
                     2. Wait here, then continue automatically at Dec 21 at 11pm\r\n   \
                     3. Add funds to continue with usage credits\r\n\r\n \
                     enter to confirm · esc to cancel"
                )
                .as_bytes(),
            );
            let runner = PtySessionRunner::new(
                RunnerConfig::new(ProviderKind::Claude, "/work"),
                LocalPoolStore::in_memory(),
            );
            runner.note_refusal(&active, now_secs());
            let limited = runner.limited.borrow();
            assert_eq!(limited.contains_key(&active.account.id), listed, "{limit}");
        }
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

    #[test]
    fn oversight_follows_the_last_model_option_and_fails_closed() {
        use vapor_core::approval::OversightLevel::{Elevated, Fast};
        let level = |args: &[&str]| {
            let argv = args.iter().map(ToString::to_string).collect::<Vec<_>>();
            model_oversight(model_argument(&argv))
        };
        assert_eq!(level(&["--model", "opus", "-m", "sonnet"]), Elevated);
        assert_eq!(
            level(&["--model=opus", "--", "--model", "sonnet", "--oss"]),
            Fast
        );
        assert_eq!(level(&["-m=sonnet"]), Elevated);
        assert_eq!(
            level(&["--model=terra", "--prompt-interactive", "--model=astra"]),
            Elevated
        );
        assert_eq!(level(&["-mgpt-6.2-sol"]), Fast);
        assert_eq!(
            level(&["-m", "sol", "-c", r#"model="gpt-6.1-terra""#]),
            Elevated
        );
        assert_eq!(level(&["-m", "terra", "--config=model='sol'"]), Fast);
        assert_eq!(level(&["-m", "sol", "-cmodel=terra"]), Elevated);
        assert_eq!(
            level(&["-m", "sol", "-c", "model_provider=ollama"]),
            Elevated
        );
        assert_eq!(level(&["--oss", "-m", "sol"]), Elevated);
        assert_eq!(level(&["--model=gemini-4-neon-high"]), Fast);
        assert_eq!(level(&["--model=gemini-helium-high"]), Elevated);
        for tail in [
            "--model=",
            "--model",
            "--config=model=''",
            "--model=unknown",
        ] {
            assert_eq!(level(&["--model=opus", tail]), Elevated, "{tail}");
        }
        assert_eq!(level(&[]), Elevated);
    }
}
