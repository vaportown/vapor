//! Supervision that keeps a wrapped agent moving and says when it cannot.
//!
//! Three small state machines, each a pure function of what the session loop observed and
//! the time it observed it, so every rule is unit-tested without a terminal:
//!
//! - [`FolderAnswerer`] answers the folder question a client asks at launch.
//! - [`StatusTracker`] turns the client's own status reports (or, without them, the screen)
//!   into `SessionStatus` events, so "needs you" means a person really is being waited on.
//! - [`Continuation`] retypes a turn that died of a transient failure.
//!
//! All three act on structure the session loop has already read. None of them matches
//! phrases, and each stops for good once a person types.
//!
//! A fourth, [`Inbox`], types the one-line messages the daemon holds for the session,
//! under the same rules as [`Continuation`].

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use vapor_proto::{
    AttentionKind, InboxMessage, InboxSettle, PoolEvent, SessionActivity, SessionId, TaskAttention,
};
use vapor_providers::interrupted::{
    CONTINUE_PROMPT, ContinuationDecision, ContinuationPolicy, TOO_MANY, TurnFailure,
};
use vapor_vt::{BlockedKind, FolderQuestion, FolderStep, ProgramStatus, StatusReport};

// ---------------------------------------------------------------------------
// Pace
// ---------------------------------------------------------------------------

/// How long supervision waits at each step. The defaults are the values to run with; a
/// test or a simulation that drives a mock client can shorten them all in proportion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pace {
    /// The client must have been silent this long, so a question is not still being drawn.
    pub output_quiet: Duration,
    /// A reading of the folder question must have stood this long before it is acted on.
    pub settle: Duration,
    /// Extra patience per arrow key already sent, for a client that redraws slowly.
    pub settle_per_move: Duration,
    pub settle_cap: Duration,
    /// An arrow key that changed nothing is sent again after this long.
    pub resend_after: Duration,
    /// Time from first seeing the folder question to giving up on answering it.
    pub deadline: Duration,
    /// After Enter, how long the answered question may stay on screen before it counts as
    /// waiting on the person after all.
    pub answer_grace: Duration,
    /// A request must stand this long before it is reported as needing a person, so a
    /// prompt that is answered or redrawn within a moment never raises a badge.
    pub needs_you_hold: Duration,
    /// The session must have sat at an empty prompt this long before its conversation is
    /// read for a failed turn.
    pub idle_settle: Duration,
    /// While idle the conversation is read again this often, in case the client did not
    /// report the turn that failed.
    pub idle_recheck: Duration,
    /// Pause between typing the continue sentence and pressing Enter.
    pub enter_delay: Duration,
    /// The least time between two reports of the client's window title to the daemon.
    pub title_report_pause: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            output_quiet: Duration::from_millis(200),
            settle: Duration::from_millis(250),
            settle_per_move: Duration::from_millis(300),
            settle_cap: Duration::from_millis(1200),
            resend_after: Duration::from_millis(1500),
            deadline: Duration::from_secs(8),
            answer_grace: Duration::from_secs(3),
            needs_you_hold: Duration::from_millis(600),
            idle_settle: Duration::from_millis(1500),
            idle_recheck: Duration::from_secs(20),
            enter_delay: Duration::from_millis(150),
            title_report_pause: Duration::from_secs(2),
        }
    }
}

impl Pace {
    /// Every wait divided by `factor`.
    #[must_use]
    pub fn faster(self, factor: u32) -> Self {
        let factor = factor.max(1);
        Self {
            output_quiet: self.output_quiet / factor,
            settle: self.settle / factor,
            settle_per_move: self.settle_per_move / factor,
            settle_cap: self.settle_cap / factor,
            resend_after: self.resend_after / factor,
            deadline: self.deadline / factor,
            answer_grace: self.answer_grace / factor,
            needs_you_hold: self.needs_you_hold / factor,
            idle_settle: self.idle_settle / factor,
            idle_recheck: self.idle_recheck / factor,
            enter_delay: self.enter_delay / factor,
            title_report_pause: self.title_report_pause / factor,
        }
    }
}

// ---------------------------------------------------------------------------
// Terminal modes the child has switched on
// ---------------------------------------------------------------------------

const BRACKETED_PASTE_START: &[u8] = b"\x1b[200~";
const BRACKETED_PASTE_END: &[u8] = b"\x1b[201~";

/// The two private modes that change how typed input must be encoded: application cursor
/// keys (`DECCKM`, mode 1) and bracketed paste (mode 2004).
#[derive(Debug, Default)]
pub struct TermModes {
    pub app_cursor: bool,
    pub bracketed_paste: bool,
    /// An unfinished `CSI ? …` sequence from the end of the previous chunk.
    carry: Vec<u8>,
}

impl TermModes {
    /// Follows mode changes in a chunk of the child's output; chunk boundaries may fall
    /// anywhere.
    pub fn feed(&mut self, chunk: &[u8]) {
        let mut data = std::mem::take(&mut self.carry);
        data.extend_from_slice(chunk);
        let mut i = 0;
        while i < data.len() {
            if data[i] != 0x1B {
                i += 1;
                continue;
            }
            // `ESC [ ? params h|l`
            let rest = &data[i..];
            if rest.len() < 3 && b"\x1b[?".starts_with(rest) {
                self.carry = rest.to_vec();
                return;
            }
            if !rest.starts_with(b"\x1b[?") {
                i += 1;
                continue;
            }
            let params_len = rest[3..]
                .iter()
                .take_while(|b| b.is_ascii_digit() || **b == b';')
                .count();
            let Some(&final_byte) = rest.get(3 + params_len) else {
                // Still arriving. Anything longer than a real mode list is not one.
                if params_len <= 32 {
                    self.carry = rest.to_vec();
                }
                return;
            };
            if matches!(final_byte, b'h' | b'l') {
                let on = final_byte == b'h';
                for param in rest[3..3 + params_len].split(|b| *b == b';') {
                    match param {
                        b"1" => self.app_cursor = on,
                        b"2004" => self.bracketed_paste = on,
                        _ => {}
                    }
                }
            }
            i += 3 + params_len + 1;
        }
    }

    /// The bytes of `step` in the cursor-key mode the child is in.
    #[must_use]
    pub fn key_for(&self, step: FolderStep) -> &'static [u8] {
        match (step, self.app_cursor) {
            (FolderStep::MoveDown, true) => b"\x1bOB",
            (FolderStep::MoveUp, true) => b"\x1bOA",
            _ => step.key_bytes(),
        }
    }

    /// `text` as the child expects typed-in text: one bracketed paste when it asked for
    /// those, so a long sentence arrives whole rather than as keystrokes.
    #[must_use]
    pub fn typed_text(&self, text: &str) -> Vec<u8> {
        if self.bracketed_paste {
            let mut bytes = BRACKETED_PASTE_START.to_vec();
            bytes.extend_from_slice(text.as_bytes());
            bytes.extend_from_slice(BRACKETED_PASTE_END);
            bytes
        } else {
            text.as_bytes().to_vec()
        }
    }
}

// ---------------------------------------------------------------------------
// The folder question at launch
// ---------------------------------------------------------------------------

/// How long after a client starts its folder question is still a launch question.
const STARTUP_WINDOW: Duration = Duration::from_secs(300);
/// Arrow keys sent in total before giving up.
const MAX_MOVES: u32 = 4;

/// Why a folder question was left for the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftToPerson {
    /// A person typed in this terminal: the session is theirs.
    Typed,
    /// The question names a folder other than the one the session was started in.
    OtherFolder,
    /// The pointer never reached the accepting choice.
    Stuck,
}

/// Answers one folder question, one key at a time.
///
/// Enter is sent exactly once, only while the pointer is drawn on the accepting choice,
/// only for the folder the session was started in, and never after a person has typed.
#[derive(Debug)]
pub struct FolderAnswerer {
    enabled: bool,
    pace: Pace,
    allowed_folders: Vec<String>,
    started: Instant,
    first_seen: Option<Instant>,
    reading: Option<FolderQuestion>,
    reading_since: Instant,
    acted_on: Option<FolderQuestion>,
    last_sent: Option<Instant>,
    moves: u32,
    answered: bool,
    left: Option<LeftToPerson>,
}

impl FolderAnswerer {
    /// `allowed_folders` is the session's folder in every spelling the client may print.
    #[must_use]
    pub fn new(enabled: bool, allowed_folders: Vec<String>, started: Instant, pace: Pace) -> Self {
        Self {
            enabled,
            pace,
            allowed_folders,
            started,
            first_seen: None,
            reading: None,
            reading_since: started,
            acted_on: None,
            last_sent: None,
            moves: 0,
            answered: false,
            left: None,
        }
    }

    /// An answerer that never answers: for a child that is past its launch.
    #[must_use]
    pub fn finished(now: Instant) -> Self {
        let mut answerer = Self::new(false, Vec::new(), now, Pace::default());
        answerer.answered = true;
        answerer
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

    /// The key to send now, if any. Call whenever the screen was read and on every idle
    /// tick; `question` is the current reading and `quiet_for` the time since the child
    /// last wrote anything.
    pub fn observe(
        &mut self,
        now: Instant,
        question: Option<&FolderQuestion>,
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
        if question.names_only(&self.allowed_folders) != Some(true) {
            self.left = Some(LeftToPerson::OtherFolder);
            return None;
        }
        let first_seen = *self.first_seen.get_or_insert(now);
        if now.duration_since(first_seen) > self.pace.deadline {
            self.left = Some(LeftToPerson::Stuck);
            return None;
        }
        let pace = self.pace;
        let settle = (pace.settle + pace.settle_per_move * self.moves).min(pace.settle_cap);
        if quiet_for < pace.output_quiet || now.duration_since(self.reading_since) < settle {
            return None;
        }

        let step = question.next_step();
        if self.acted_on.as_ref() == Some(question) {
            // The key already sent for this exact screen changed nothing yet.
            let waited = self
                .last_sent
                .is_some_and(|sent| now.duration_since(sent) >= pace.resend_after);
            if step == FolderStep::Confirm || !waited {
                return None;
            }
        }
        if step == FolderStep::Confirm {
            self.answered = true;
        } else {
            if self.moves >= MAX_MOVES {
                self.left = Some(LeftToPerson::Stuck);
                return None;
            }
            self.moves += 1;
        }
        self.acted_on = Some(question.clone());
        self.last_sent = Some(now);
        Some(modes.key_for(step))
    }
}

// ---------------------------------------------------------------------------
// Session status
// ---------------------------------------------------------------------------

/// What a session is doing, as reported to the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub activity: SessionActivity,
    /// Present exactly when `activity` is `NeedsYou`.
    pub attention: Option<(AttentionKind, String)>,
}

impl Status {
    #[must_use]
    pub const fn working() -> Self {
        Self {
            activity: SessionActivity::Working,
            attention: None,
        }
    }

    #[must_use]
    pub const fn idle() -> Self {
        Self {
            activity: SessionActivity::Idle,
            attention: None,
        }
    }

    #[must_use]
    pub fn needs_you(kind: AttentionKind, message: impl Into<String>) -> Self {
        Self {
            activity: SessionActivity::NeedsYou,
            attention: Some((kind, message.into())),
        }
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
                    Some(BlockedKind::Question) | None => {
                        (AttentionKind::Question, "Waiting for your answer")
                    }
                };
                let said = report
                    .message
                    .as_deref()
                    .or(report.title.as_deref())
                    .map(str::trim)
                    .filter(|text| !text.is_empty());
                Self::needs_you(kind, said.unwrap_or(fallback))
            }
        }
    }
}

/// Decides when a change of status is worth telling the daemon.
#[derive(Debug)]
pub struct StatusTracker {
    session_id: SessionId,
    needs_you_hold: Duration,
    /// What the client last reported, or what the screen last showed.
    base: Option<Status>,
    /// Something only the wrapper knows that outranks `base`: no account left to switch
    /// to, a question it declined to answer, a failure it stopped retrying.
    hold: Option<Status>,
    desired: Option<Status>,
    desired_since: Instant,
    desired_since_secs: u64,
    sent: Option<Status>,
}

impl StatusTracker {
    #[must_use]
    pub fn new(session_id: SessionId, now: Instant, pace: Pace) -> Self {
        Self {
            session_id,
            needs_you_hold: pace.needs_you_hold,
            base: None,
            hold: None,
            desired: None,
            desired_since: now,
            desired_since_secs: 0,
            sent: None,
        }
    }

    pub fn set_base(&mut self, status: Status) {
        self.base = Some(status);
    }

    pub fn set_hold(&mut self, status: Option<Status>) {
        self.hold = status;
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
        self.hold.is_none()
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
        let desired = self.hold.clone().or_else(|| self.base.clone());
        if desired != self.desired {
            self.desired = desired;
            self.desired_since = now;
            self.desired_since_secs = now_secs;
        }
        let desired = self.desired.clone()?;
        if self.sent.as_ref() == Some(&desired) {
            return None;
        }
        if desired.activity == SessionActivity::NeedsYou {
            if answering {
                self.desired_since = now;
                return None;
            }
            if now.duration_since(self.desired_since) < self.needs_you_hold {
                return None;
            }
        }
        self.sent = Some(desired.clone());
        Some(PoolEvent::SessionStatus {
            session_id: self.session_id.clone(),
            activity: desired.activity,
            attention: desired.attention.map(|(kind, message)| TaskAttention {
                kind,
                message,
                since_secs: self.desired_since_secs,
            }),
            detail: None,
        })
    }
}

// ---------------------------------------------------------------------------
// Continuing a turn that failed transiently
// ---------------------------------------------------------------------------

/// How far before the typed sentence a keystroke still counts as typed after it.
const TYPED_SLACK_MS: u64 = 5;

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
    /// Write these bytes to the client.
    Type(Vec<u8>),
    /// Retrying stopped; tell the person, with this summary of the last failure.
    GaveUp(String),
}

/// Retypes a turn that ended in a transient failure (an overloaded or unreachable API),
/// with a growing wait between attempts and a cap, and never once a person has typed.
#[derive(Debug)]
pub struct Continuation {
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
    /// went in (Unix milliseconds).
    pending_enter: Option<(Instant, u64)>,
    gave_up_on: Option<String>,
    /// This client was seen running a turn. Until it has, it has written no conversation
    /// of its own, and one found on disk would be somebody else's.
    turn_seen: bool,
}

impl Continuation {
    #[must_use]
    pub fn new(enabled: bool, client_started_ms: u64) -> Self {
        Self {
            enabled,
            policy: ContinuationPolicy::default(),
            pace: Pace::default(),
            client_started_ms,
            attempts_ms: Vec::new(),
            idle_since: None,
            next_read: None,
            waiting: None,
            pending_enter: None,
            gave_up_on: None,
            turn_seen: false,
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
        self.client_started_ms = client_started_ms;
        self.idle_since = None;
        self.next_read = None;
        self.waiting = None;
        self.pending_enter = None;
        self.turn_seen = false;
    }

    /// The continue sentence is in the composer and its Enter is still to come.
    #[must_use]
    pub fn typing(&self) -> bool {
        self.pending_enter.is_some()
    }

    /// One supervision step.
    ///
    /// `read_failure` reads the latest failure from the session's own conversation.
    pub fn tick(
        &mut self,
        seen: Observed,
        modes: &TermModes,
        read_failure: &mut dyn FnMut() -> Option<TurnFailure>,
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
        if let Some((due, typed_ms)) = self.pending_enter {
            // Enter submits whatever the composer holds and answers whatever has focus. It
            // is sent only if the sentence is still all there is: a person who typed since,
            // or a question or menu that appeared since, keeps it. The sentence then stays
            // in the composer for the person, and this failure is not tried again.
            // With a few milliseconds to spare: the two times come from clocks read at
            // different instants, and a key from just before the sentence would have
            // stopped the sentence itself.
            let person_typed_since =
                last_typed_ms.is_some_and(|at| at.saturating_add(TYPED_SLACK_MS) >= typed_ms);
            let withheld = person_typed_since || !clear_to_submit || working;
            if !withheld && now < due {
                return ContinueAction::Nothing;
            }
            self.pending_enter = None;
            // Read again from scratch once the retried turn has had time to start.
            self.idle_since = None;
            self.next_read = None;
            if withheld {
                return ContinueAction::Nothing;
            }
            return ContinueAction::Type(b"\r".to_vec());
        }
        if !at_empty_prompt || !self.turn_seen {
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
        self.next_read = Some(now + self.pace.idle_recheck);

        // Always a fresh read: a wait that has run out is acted on only if the same
        // failure is still the last thing in the conversation.
        let waited_for = self.waiting.take().map(|(id, _)| id);
        let Some(failure) = read_failure() else {
            return ContinueAction::Nothing;
        };
        match self.policy.decide(
            &failure,
            self.client_started_ms,
            &self.attempts_ms,
            last_typed_ms,
            now_ms,
        ) {
            ContinuationDecision::WaitUntil(due_ms) => {
                self.waiting = Some((failure.id, due_ms));
                ContinueAction::Nothing
            }
            ContinuationDecision::Continue => {
                if waited_for.is_some_and(|id| id != failure.id) {
                    // A different failure than the one waited for: give it its own look.
                    self.next_read = None;
                    return ContinueAction::Nothing;
                }
                self.attempts_ms.push(now_ms);
                self.pending_enter = Some((now + self.pace.enter_delay, now_ms));
                ContinueAction::Type(modes.typed_text(CONTINUE_PROMPT))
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
const INBOX_PERSON_QUIET_MS: u64 = 3_000;
/// The longest message typed, in characters. The daemon cuts at the same length.
const INBOX_MAX_TEXT: usize = 1_000;
/// Outcome of a message with nothing in it to type.
pub const INBOX_EMPTY: &str = "empty";
/// Outcome of a message whose bytes the client's terminal refused.
pub const INBOX_WRITE_FAILED: &str = "write_failed";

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
    Enter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InboxStep {
    /// The text is in the composer and Enter is still to go in.
    Enter,
    /// Enter went in; the session has until this instant to start working.
    Started { until: Instant },
}

#[derive(Debug)]
struct InboxTyping {
    message: InboxMessage,
    /// When the text went in, in Unix milliseconds.
    typed_ms: u64,
    /// Enter is due at this instant.
    enter_due: Instant,
    /// An Enter the client's terminal keeps refusing is given up at this instant.
    enter_by: Instant,
    step: InboxStep,
}

/// Types the messages the daemon holds for this session, one at a time: the text at an
/// empty prompt the person has left alone, then Enter, unless the person typed or a
/// question appeared in between. Each message id is typed at most once, however often
/// the daemon offers it again.
#[derive(Debug)]
pub struct Inbox {
    pace: Pace,
    waiting: VecDeque<InboxMessage>,
    /// Every id ever offered, with its outcome once it has one. The daemon offers a
    /// message again when it has not heard what became of it.
    known: HashMap<String, Option<&'static str>>,
    /// Outcomes still to be reported.
    settled: VecDeque<(String, &'static str)>,
    idle_since: Option<Instant>,
    typing: Option<InboxTyping>,
    unconfirmed: Option<InboxWrite>,
}

/// `text` as one line that is safe to type: control characters and line separators
/// become spaces, runs of spaces collapse, and the rest is cut at [`INBOX_MAX_TEXT`]
/// characters. The daemon does the same; an escape sequence must never reach the
/// client from here whatever the daemon sent.
fn inbox_line(text: &str) -> String {
    let mut out = String::new();
    let mut count = 0;
    let words = text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty());
    for word in words {
        if !out.is_empty() {
            out.push(' ');
            count += 1;
        }
        for ch in word.chars() {
            if count >= INBOX_MAX_TEXT {
                return out.trim_end().to_owned();
            }
            out.push(ch);
            count += 1;
        }
    }
    out
}

impl Inbox {
    #[must_use]
    pub fn new(pace: Pace) -> Self {
        Self {
            pace,
            waiting: VecDeque::new(),
            known: HashMap::new(),
            settled: VecDeque::new(),
            idle_since: None,
            typing: None,
            unconfirmed: None,
        }
    }

    /// Takes a message the daemon handed over. One whose id was offered before is not
    /// typed again: if its outcome is known, the outcome is reported once more.
    pub fn offer(&mut self, message: InboxMessage) {
        match self.known.get(&message.id) {
            Some(Some(outcome)) => self.settled.push_back((message.id, outcome)),
            Some(None) => {}
            None => {
                let text = inbox_line(&message.text);
                if text.is_empty() {
                    self.settle(message.id, INBOX_EMPTY);
                } else {
                    self.known.insert(message.id.clone(), None);
                    self.waiting.push_back(InboxMessage {
                        id: message.id,
                        text,
                    });
                }
            }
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

    /// The bytes [`InboxAction::Type`] asked for were refused and none were written: a
    /// frame was part-way drawn, or the screen offered paid usage. Text that never went
    /// in is typed later, from the start. An Enter that never went in is tried again on
    /// a later step, under every rule it was first sent under, for a few seconds.
    pub fn withheld(&mut self) {
        match (self.unconfirmed.take(), self.typing.take()) {
            (Some(InboxWrite::Text), Some(typing)) => {
                self.waiting.push_front(typing.message);
                self.idle_since = None;
            }
            (Some(InboxWrite::Enter), Some(mut typing)) => {
                typing.step = InboxStep::Enter;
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
            self.settle(typing.message.id, INBOX_WRITE_FAILED);
        }
    }

    fn settle(&mut self, id: String, outcome: &'static str) {
        self.known.insert(id.clone(), Some(outcome));
        self.settled.push_back((id, outcome));
        self.idle_since = None;
    }

    /// One supervision step.
    pub fn tick(&mut self, seen: Observed, modes: &TermModes) -> InboxAction {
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
            let outcome = match typing.step {
                InboxStep::Enter => {
                    // The same rule as the continue sentence: Enter goes in only if the
                    // message is still all the composer holds and nothing else has focus.
                    let person_typed_since = last_typed_ms
                        .is_some_and(|at| at.saturating_add(TYPED_SLACK_MS) >= typing.typed_ms);
                    if !person_typed_since && clear_to_submit && !working && now < typing.enter_by {
                        if now < typing.enter_due {
                            return InboxAction::Nothing;
                        }
                        typing.step = InboxStep::Started {
                            until: now + self.pace.answer_grace,
                        };
                        self.unconfirmed = Some(InboxWrite::Enter);
                        return InboxAction::Type(b"\r".to_vec());
                    }
                    InboxSettle::LEFT_IN_EDITOR
                }
                InboxStep::Started { .. } if working => InboxSettle::SENT,
                InboxStep::Started { until } if now < until => return InboxAction::Nothing,
                InboxStep::Started { .. } => InboxSettle::LEFT_IN_EDITOR,
            };
            if let Some(typing) = self.typing.take() {
                self.settle(typing.message.id, outcome);
            }
            return match self.settled.pop_front() {
                Some((id, outcome)) => InboxAction::Settled { id, outcome },
                None => InboxAction::Nothing,
            };
        }
        if !at_empty_prompt || !clear_to_submit || working {
            self.idle_since = None;
            return InboxAction::Nothing;
        }
        let idle_since = *self.idle_since.get_or_insert(now);
        if self.waiting.is_empty() || now.duration_since(idle_since) < self.pace.idle_settle {
            return InboxAction::Nothing;
        }
        if last_typed_ms.is_some_and(|at| now_ms.saturating_sub(at) <= INBOX_PERSON_QUIET_MS) {
            return InboxAction::Nothing;
        }
        let Some(message) = self.waiting.pop_front() else {
            return InboxAction::Nothing;
        };
        let bytes = modes.typed_text(&message.text);
        self.typing = Some(InboxTyping {
            message,
            typed_ms: now_ms,
            enter_due: now + self.pace.enter_delay,
            enter_by: now + self.pace.enter_delay + self.pace.answer_grace,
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
            folders: vec!["/work/app".to_string()],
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
        let fast = pace.faster(10);
        assert_eq!(fast.settle, Duration::from_millis(25));
        assert_eq!(fast.deadline, Duration::from_millis(800));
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
        assert_eq!(modes.typed_text("go"), b"\x1b[200~go\x1b[201~".to_vec());
        modes.feed(b"[?1l\x1b[?2004l\x1b[2J");
        assert!(!modes.bracketed_paste && !modes.app_cursor);
        assert_eq!(modes.key_for(FolderStep::MoveUp), b"\x1b[A");
        assert_eq!(modes.typed_text("go"), b"go".to_vec());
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

    #[test]
    fn an_unanswered_arrow_is_resent_and_then_given_up_on() {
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
        assert!((2..=MAX_MOVES).contains(&sent), "sent {sent} arrow keys");
        assert_eq!(a.left_to_person(), Some(LeftToPerson::Stuck));
        assert!(!a.engaged());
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
        other.folders = vec!["/work/other".to_string()];
        assert_eq!(
            elsewhere.observe(later, Some(&other), QUIET, false, &modes),
            None
        );
        assert_eq!(elsewhere.left_to_person(), Some(LeftToPerson::OtherFolder));

        let mut unnamed = answerer(start);
        let mut nameless = question(0, 0);
        nameless.folders.clear();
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
    }

    #[test]
    fn client_reports_map_to_statuses() {
        let mut report = StatusReport::from_vapor(ProgramStatus::Blocked, "");
        assert_eq!(
            Status::from_report(&report),
            Status::needs_you(AttentionKind::Question, "Waiting for your answer")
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
    const INBOX_AT_MS: u64 = 5_000_000;

    fn message(id: &str, text: &str) -> InboxMessage {
        InboxMessage {
            id: id.to_string(),
            text: text.to_string(),
        }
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

    fn settled(id: &str, outcome: &'static str) -> InboxAction {
        InboxAction::Settled {
            id: id.to_string(),
            outcome,
        }
    }

    /// An inbox whose message `landing/7/failed/abc/1` has been typed and awaits Enter.
    /// Returns it with the instant the session went idle and the delay to the typing.
    fn inbox_typed() -> (Inbox, Instant, Duration) {
        let start = Instant::now();
        let modes = TermModes::default();
        let mut inbox = Inbox::new(Pace::default());
        inbox.offer(message("landing/7/failed/abc/1", "Check lint failed."));
        assert!(inbox.holding() && !inbox.typing());
        assert_eq!(
            inbox.tick(quiet(start, Duration::ZERO), &modes),
            InboxAction::Nothing,
            "the prompt has to stand a moment first"
        );
        assert_eq!(
            inbox.tick(quiet(start, IDLE_SETTLE), &modes),
            InboxAction::Type(b"Check lint failed.".to_vec())
        );
        assert!(inbox.typing());
        (inbox, start, IDLE_SETTLE)
    }

    #[test]
    fn an_inbox_message_is_typed_at_a_settled_empty_prompt_then_entered_and_settled_sent() {
        let (mut inbox, start, typed) = inbox_typed();
        let modes = TermModes::default();
        assert_eq!(
            inbox.tick(quiet(start, typed + ENTER_DELAY / 2), &modes),
            InboxAction::Nothing,
            "Enter waits for the client to draw the text"
        );
        assert_eq!(
            inbox.tick(quiet(start, typed + ENTER_DELAY), &modes),
            InboxAction::Type(b"\r".to_vec())
        );
        // Not settled until the session is seen working, and Enter is not repeated.
        assert_eq!(
            inbox.tick(quiet(start, typed + ENTER_DELAY * 2), &modes),
            InboxAction::Nothing
        );
        let working = Observed {
            at_empty_prompt: false,
            working: true,
            clear_to_submit: false,
            ..quiet(start, typed + ENTER_DELAY * 3)
        };
        assert_eq!(
            inbox.tick(working, &modes),
            settled("landing/7/failed/abc/1", InboxSettle::SENT)
        );
        assert!(!inbox.holding());
        assert_eq!(inbox.tick(working, &modes), InboxAction::Nothing);
        assert_eq!(
            inbox.tick(quiet(start, Duration::from_secs(60)), &modes),
            InboxAction::Nothing
        );
    }

    #[test]
    fn an_inbox_message_goes_in_as_one_bracketed_paste_without_control_characters() {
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
        assert_eq!(
            inbox.tick(quiet(start, Duration::ZERO), &modes),
            InboxAction::Nothing
        );
        assert_eq!(
            inbox.tick(quiet(start, IDLE_SETTLE), &modes),
            InboxAction::Type(b"\x1b[200~one two [201~ three four\x1b[201~".to_vec())
        );

        assert_eq!(inbox_line(&"x".repeat(2_000)).chars().count(), 1_000);
        assert_eq!(inbox_line("é ".repeat(700).as_str()).chars().count(), 999);

        // Nothing to type: reported, and never typed.
        let mut inbox = Inbox::new(Pace::default());
        inbox.offer(message("m2", " \x1b\r\n "));
        assert_eq!(
            inbox.tick(quiet(start, Duration::from_secs(10)), &modes),
            settled("m2", INBOX_EMPTY)
        );
        assert_eq!(
            inbox.tick(quiet(start, Duration::from_secs(20)), &modes),
            InboxAction::Nothing
        );
    }

    #[test]
    fn an_inbox_message_waits_while_the_session_is_busy_blocked_or_the_person_is_typing() {
        let start = Instant::now();
        let modes = TermModes::default();
        let mut inbox = Inbox::new(Pace::default());
        inbox.offer(message("m1", "hello"));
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
            assert_eq!(inbox.tick(blocked, &modes), InboxAction::Nothing);
            assert!(inbox.holding() && !inbox.typing());
        }
        // The prompt then has to stand again from scratch.
        let t0 = long + Duration::from_secs(1);
        assert_eq!(inbox.tick(quiet(start, t0), &modes), InboxAction::Nothing);
        assert_eq!(
            inbox.tick(
                quiet(start, t0 + IDLE_SETTLE - Duration::from_millis(1)),
                &modes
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
                inbox.tick(seen, &modes),
                InboxAction::Nothing,
                "{ago} ms ago"
            );
        }
        let seen = Observed {
            last_typed_ms: Some(now_ms - 3_001),
            ..quiet(start, at)
        };
        assert_eq!(
            inbox.tick(seen, &modes),
            InboxAction::Type(b"hello".to_vec())
        );
    }

    #[test]
    fn inbox_enter_is_withheld_when_the_person_typed_after_the_text_went_in() {
        let modes = TermModes::default();
        let id = "landing/7/failed/abc/1";
        let (mut inbox, start, typed) = inbox_typed();
        let typed_ms = quiet(start, typed).now_ms;
        let seen = Observed {
            at_empty_prompt: false,
            last_typed_ms: Some(typed_ms + 40),
            ..quiet(start, typed + ENTER_DELAY)
        };
        assert_eq!(
            inbox.tick(seen, &modes),
            settled(id, InboxSettle::LEFT_IN_EDITOR)
        );
        // No Enter later either, and the text is not typed a second time.
        for after in [1, 5, 60] {
            assert_eq!(
                inbox.tick(quiet(start, typed + Duration::from_secs(after)), &modes),
                InboxAction::Nothing
            );
        }

        // A key from the instant before the text can look a millisecond older. It counts,
        // and it is not waited out: the answer comes before Enter is even due.
        let (mut inbox, start, typed) = inbox_typed();
        let seen = Observed {
            last_typed_ms: Some(typed_ms - 1),
            ..quiet(start, typed + Duration::from_millis(1))
        };
        assert_eq!(
            inbox.tick(seen, &modes),
            settled(id, InboxSettle::LEFT_IN_EDITOR)
        );
    }

    #[test]
    fn inbox_enter_is_withheld_when_a_menu_appeared_or_a_turn_began_after_the_text_went_in() {
        let modes = TermModes::default();
        let id = "landing/7/failed/abc/1";
        for (clear_to_submit, working) in [(false, false), (true, true)] {
            let (mut inbox, start, typed) = inbox_typed();
            let seen = Observed {
                at_empty_prompt: false,
                clear_to_submit,
                working,
                ..quiet(start, typed + ENTER_DELAY)
            };
            assert_eq!(
                inbox.tick(seen, &modes),
                settled(id, InboxSettle::LEFT_IN_EDITOR)
            );
            assert_eq!(
                inbox.tick(quiet(start, typed + Duration::from_secs(5)), &modes),
                InboxAction::Nothing
            );
        }
    }

    #[test]
    fn an_inbox_message_that_starts_no_turn_is_settled_as_left_in_the_editor() {
        let modes = TermModes::default();
        let (mut inbox, start, typed) = inbox_typed();
        let entered = typed + ENTER_DELAY;
        assert_eq!(
            inbox.tick(quiet(start, entered), &modes),
            InboxAction::Type(b"\r".to_vec())
        );
        assert_eq!(
            inbox.tick(
                quiet(start, entered + ANSWER_GRACE - Duration::from_millis(1)),
                &modes
            ),
            InboxAction::Nothing
        );
        assert_eq!(
            inbox.tick(quiet(start, entered + ANSWER_GRACE), &modes),
            settled("landing/7/failed/abc/1", InboxSettle::LEFT_IN_EDITOR)
        );
    }

    #[test]
    fn an_inbox_id_is_typed_once_however_often_it_is_offered() {
        let modes = TermModes::default();
        let id = "landing/7/failed/abc/1";
        let (mut inbox, start, typed) = inbox_typed();
        // Offered again while it is being typed (the daemon's claim ran out): ignored.
        inbox.offer(message(id, "Check lint failed."));
        assert_eq!(
            inbox.tick(quiet(start, typed + ENTER_DELAY), &modes),
            InboxAction::Type(b"\r".to_vec())
        );
        let working = Observed {
            at_empty_prompt: false,
            working: true,
            clear_to_submit: false,
            ..quiet(start, typed + ENTER_DELAY * 2)
        };
        assert_eq!(inbox.tick(working, &modes), settled(id, InboxSettle::SENT));
        assert!(!inbox.holding());

        // Offered again after it settled (the daemon never heard): the outcome is
        // reported again, and nothing is typed, even with different text under the id.
        inbox.offer(message(id, "Different text."));
        assert!(inbox.holding() && !inbox.typing());
        let much_later = Duration::from_secs(600);
        assert_eq!(
            inbox.tick(quiet(start, much_later), &modes),
            settled(id, InboxSettle::SENT)
        );
        for after in [1, 2, 10] {
            assert_eq!(
                inbox.tick(
                    quiet(start, much_later + Duration::from_secs(after)),
                    &modes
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

    #[test]
    fn inbox_messages_go_one_at_a_time_each_at_a_prompt_that_has_settled_again() {
        let start = Instant::now();
        let modes = TermModes::default();
        let mut inbox = Inbox::new(Pace::default());
        inbox.offer(message("a", "first"));
        inbox.offer(message("b", "second"));
        assert_eq!(
            inbox.tick(quiet(start, Duration::ZERO), &modes),
            InboxAction::Nothing
        );
        assert_eq!(
            inbox.tick(quiet(start, IDLE_SETTLE), &modes),
            InboxAction::Type(b"first".to_vec())
        );
        let entered = IDLE_SETTLE + ENTER_DELAY;
        assert_eq!(
            inbox.tick(quiet(start, entered), &modes),
            InboxAction::Type(b"\r".to_vec())
        );
        let working = Observed {
            at_empty_prompt: false,
            working: true,
            clear_to_submit: false,
            ..quiet(start, entered + ENTER_DELAY)
        };
        assert_eq!(inbox.tick(working, &modes), settled("a", InboxSettle::SENT));
        assert_eq!(inbox.tick(working, &modes), InboxAction::Nothing);
        // Back at the prompt: the second waits for it to stand, as the first did.
        let back = Duration::from_secs(40);
        assert_eq!(inbox.tick(quiet(start, back), &modes), InboxAction::Nothing);
        assert_eq!(
            inbox.tick(quiet(start, back + IDLE_SETTLE), &modes),
            InboxAction::Type(b"second".to_vec())
        );
    }

    #[test]
    fn refused_inbox_text_is_typed_later_and_a_refused_enter_leaves_it_in_the_editor() {
        let modes = TermModes::default();
        let id = "landing/7/failed/abc/1";
        // The text was refused (a frame part-way drawn, or a paid-usage choice on
        // screen): nothing went in, so it is typed once the prompt has stood again.
        let (mut inbox, start, typed) = inbox_typed();
        inbox.withheld();
        assert!(inbox.holding() && !inbox.typing());
        assert_eq!(
            inbox.tick(quiet(start, typed + Duration::from_millis(1)), &modes),
            InboxAction::Nothing
        );
        let again = typed + Duration::from_millis(1) + IDLE_SETTLE;
        assert_eq!(
            inbox.tick(quiet(start, again), &modes),
            InboxAction::Type(b"Check lint failed.".to_vec())
        );
        // Enter refused: it is tried again while every rule still holds, and no longer
        // than a few seconds. The text then stays in the composer.
        let enter = again + ENTER_DELAY;
        for after in [
            Duration::ZERO,
            ENTER_DELAY,
            ANSWER_GRACE - Duration::from_millis(1),
        ] {
            assert_eq!(
                inbox.tick(quiet(start, enter + after), &modes),
                InboxAction::Type(b"\r".to_vec())
            );
            inbox.withheld();
        }
        assert_eq!(
            inbox.tick(quiet(start, enter + ANSWER_GRACE), &modes),
            settled(id, InboxSettle::LEFT_IN_EDITOR)
        );
        assert_eq!(
            inbox.tick(quiet(start, again + Duration::from_secs(30)), &modes),
            InboxAction::Nothing
        );

        // A refused Enter that is tried again is withheld like the first one if the
        // person typed meanwhile.
        let (mut inbox, start, typed) = inbox_typed();
        assert_eq!(
            inbox.tick(quiet(start, typed + ENTER_DELAY), &modes),
            InboxAction::Type(b"\r".to_vec())
        );
        inbox.withheld();
        let seen = Observed {
            last_typed_ms: Some(quiet(start, typed + ENTER_DELAY).now_ms + 10),
            ..quiet(start, typed + ENTER_DELAY * 2)
        };
        assert_eq!(
            inbox.tick(seen, &modes),
            settled(id, InboxSettle::LEFT_IN_EDITOR)
        );

        // A refusal reported when nothing was asked for changes nothing.
        let (mut inbox, start, typed) = inbox_typed();
        assert_eq!(
            inbox.tick(quiet(start, typed + Duration::from_millis(1)), &modes),
            InboxAction::Nothing
        );
        inbox.withheld();
        inbox.write_failed();
        assert!(inbox.typing());

        // A write that failed part-way is given up, not retried.
        let (mut inbox, start, typed) = inbox_typed();
        inbox.write_failed();
        assert_eq!(
            inbox.tick(quiet(start, typed + Duration::from_millis(1)), &modes),
            settled(id, INBOX_WRITE_FAILED)
        );
        assert_eq!(
            inbox.tick(quiet(start, typed + Duration::from_secs(30)), &modes),
            InboxAction::Nothing
        );
    }
}
