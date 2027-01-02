// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What the person's terminal sends on its way to the client, and which of it is typing.
//!
//! The mouse, the wheel, the window's focus, and the terminal's answers to the client come
//! the same way as the keys. A look at the pane must not call off a move or a wait, so
//! each check says whether it asks for keys alone, or also for the pointer.

mod classic;

use super::*;
use vapor_vt::{InputJoiner, TerminalInput, terminal_inputs};

/// How long the rest of a split sequence may take, also over a slow connection. A person
/// can't press Escape and the next key within it.
const SPLIT: Duration = Duration::from_millis(50);
/// The same for what no person types, while the client hasn't got the first part. The rest must
/// not end up in somebody's answer.
const LATE: Duration = Duration::from_secs(1);

/// What has come in, and how much of it the client has got. A read counts before its bytes
/// go anywhere, so a check under the writer lock can't miss a key, even while an earlier
/// write stalls. A failed write stays unsettled until another client takes over.
#[derive(Default)]
pub(super) struct InputProgress {
    counts: Mutex<InputCounts>,
    /// Told about each read.
    arrived: Condvar,
}

#[derive(Default)]
struct InputCounts {
    /// Reads that hold this kind of input or a stronger one, by [`TerminalInput`].
    read: [u64; 3],
    /// Reads assigned to a client, including a write in progress.
    sent: [u64; 3],
    /// Writes that succeeded on this client, plus every read assigned to an earlier one.
    flushed: [u64; 3],
    /// When the last of them came, in milliseconds since the router started, or zero.
    last_ms: [u64; 3],
    // Compare keys with the client's wall-clock transcript timestamps.
    // Elapsed time since a key can exclude a laptop's time asleep.
    last_key_ms: Option<u64>,
    joiner: InputJoiner,
    /// When the sequence came whose rest is missing.
    split_at: Option<Instant>,
    /// The client draws for another size than the person's terminal has. A click would land
    /// on something that they don't see, so nothing of the pointer goes to the client.
    pointer_held: bool,
    panel: classic::Draft,
    /// What the session asks below its client. Keys and clicks for it stop here. They aren't
    /// typing in the client, so nothing counts them.
    below: Option<crate::below::Rows>,
    /// A panel, a question, or a held pointer needs the whole sequence before routing it.
    kept: Vec<u8>,
    /// The client got the first half of a sequence, so the rest goes there too.
    passed_half: bool,
    /// The read of keys that last submitted a draft. That starts a new turn even if the
    /// client refuses it without showing a spinner.
    submitted: u64,
}

/// One read. Its bytes go to the client at once. Only what they mean waits for the rest of
/// a split sequence, so that half a mouse report doesn't pass for a key.
pub(super) struct HostInput {
    bytes: Vec<u8>,
    /// All parts that are whole with this read, and the strongest kind among them.
    whole: Vec<u8>,
    kind: TerminalInput,
}

impl HostInput {
    fn new(bytes: Vec<u8>, whole: Vec<u8>) -> Self {
        let kind = terminal_inputs(&whole).map(|(kind, _)| kind).max();
        Self {
            bytes,
            whole,
            kind: kind.unwrap_or(TerminalInput::Report),
        }
    }

    fn count(&self, reads: &mut [u64; 3]) {
        if !self.bytes.is_empty() || !self.whole.is_empty() || self.kind == TerminalInput::Keys {
            reads[..=self.kind as usize]
                .iter_mut()
                .for_each(|n| *n += 1);
        }
    }
}

impl InputCounts {
    fn take(&mut self, read: &[u8]) -> HostInput {
        let mut bytes = std::mem::take(&mut self.kept);
        bytes.extend_from_slice(read);
        let mut whole = self.joiner.push(read);
        self.split_at = self.joiner.waits().then(Instant::now);
        let below = self.below.as_ref();
        let sorts = below.is_some_and(crate::below::Rows::listens);
        if (self.pointer_held || sorts || self.panel.watches()) && !self.passed_half {
            self.kept = bytes.split_off(whole.len());
            if let Some(below) = below {
                whole = below.sort(&whole, false);
            }
            if self.pointer_held {
                whole = terminal_inputs(&whole)
                    .filter(|(kind, _)| *kind != TerminalInput::Pointer)
                    .flat_map(|(_, part)| part.iter().copied())
                    .collect();
            }
            bytes.clone_from(&whole);
        } else {
            if let Some(below) = below {
                below.passes(&whole);
            }
            self.passed_half = self.joiner.waits();
        }
        self.filter(bytes, whole)
    }

    fn filter(&mut self, bytes: Vec<u8>, whole: Vec<u8>) -> HostInput {
        let mut input = HostInput::new(bytes, whole);
        if self.panel.watches() && input.bytes == input.whole {
            input.whole = self.panel.pass(&input.whole);
            input.bytes.clone_from(&input.whole);
        }
        input.count(&mut self.read);
        input
    }

    /// When a sequence came whose rest is missing, and how long that may take. Escape and one
    /// letter are a key with Alt. What is longer comes from the terminal itself.
    fn split(&self) -> Option<(Instant, Duration)> {
        let wait = if self.kept.len() > 2 { LATE } else { SPLIT };
        self.split_at.map(|at| (at, wait))
    }

    /// What waited for its rest was a key, such as Escape. The client has got that already,
    /// unless it was kept.
    fn give_up(&mut self) -> HostInput {
        let mut bytes = std::mem::take(&mut self.kept);
        let mut whole = self.joiner.give_up();
        if let Some(below) = self.below.as_ref().filter(|_| !self.passed_half) {
            whole = below.sort(&whole, true);
            bytes.clone_from(&whole);
        }
        self.passed_half = false;
        self.filter(bytes, whole)
    }
}

impl InputProgress {
    fn counts(&self) -> std::sync::MutexGuard<'_, InputCounts> {
        self.counts.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// From here on, what the session asks gets its keys and clicks before the client does.
    pub(super) fn share(&self, below: crate::below::Rows) {
        self.counts().below = Some(below);
    }

    /// Counts a read and queues it in one step, so that the worker can't give up on half a
    /// sequence before it has that half. False once nobody takes reads any more.
    fn queue(&self, bytes: &[u8], queue: &mpsc::Sender<HostInput>) -> bool {
        let mut counts = self.counts();
        let key = (!counts.joiner.goes_on(bytes)).then(|| counts.give_up());
        let mut inputs = key.into_iter().chain([counts.take(bytes)]);
        let queued = inputs.all(|input| queue.send(input).is_ok());
        self.arrived.notify_all();
        queued
    }

    #[cfg(test)]
    pub(super) fn observe(&self, bytes: &[u8]) -> HostInput {
        let input = self.counts().take(bytes);
        self.arrived.notify_all();
        input
    }

    /// As if the last key had come long ago.
    #[cfg(test)]
    pub(super) fn typed_long_ago(&self) {
        let mut counts = self.counts();
        counts.last_ms = [0; 3];
        counts.last_key_ms = None;
    }

    /// The rest of the sequence that came at `split` never arrived.
    fn give_up(&self, split: Instant) -> Option<HostInput> {
        let mut counts = self.counts();
        counts.split_at.take_if(|at| *at == split)?;
        let input = counts.give_up();
        self.arrived.notify_all();
        Some(input)
    }

    /// Whether nothing of this kind came after the reads that `generation` counts. Half a
    /// sequence can be a key or a look at the pane, so this waits until that is known.
    pub(super) fn current(&self, kind: TerminalInput, generation: u64) -> bool {
        let mut counts = self.counts();
        while counts.read[kind as usize] == generation {
            let Some(split) = counts.split_at else {
                return true;
            };
            let left = SPLIT.saturating_sub(split.elapsed());
            if left.is_zero() {
                return false;
            }
            let waited = self.arrived.wait_timeout(counts, left);
            counts = waited.unwrap_or_else(|e| e.into_inner()).0;
        }
        false
    }

    pub(super) fn submitted(&self) -> u64 {
        self.counts().submitted
    }

    /// From here on, nothing of the pointer goes to the client. False, and nothing changes, if
    /// keys or the pointer came after the reads that `generation` counts, or half of either.
    pub(super) fn hold_pointer(&self, generation: u64) -> bool {
        let mut counts = self.counts();
        counts.pointer_held =
            counts.read[TerminalInput::Pointer as usize] == generation && !counts.joiner.waits();
        counts.pointer_held
    }

    /// The person sees what the client draws.
    pub(super) fn pass_pointer(&self) {
        self.counts().pointer_held = false;
    }
}

/// Only the reader publishes input. One worker drains the queue in order.
pub(super) struct HostInputQueue {
    pub(super) progress: Arc<InputProgress>,
    pub(super) receiver: mpsc::Receiver<HostInput>,
}

impl HostInputQueue {
    /// Runs `source` on a thread of its own. It passes on each read, until that returns false.
    pub(super) fn read_from(
        below: crate::below::Rows,
        source: impl FnOnce(&dyn Fn(&[u8]) -> bool) + Send + 'static,
    ) -> Self {
        let (sender, receiver) = mpsc::channel();
        let progress = Arc::<InputProgress>::default();
        // A paste can start before the client or its first question appears.
        // The rows need to see the opening marker to leave the rest with the client.
        progress.share(below);
        let reads = Arc::clone(&progress);
        std::thread::spawn(move || source(&|bytes| reads.queue(bytes, &sender)));
        Self { progress, receiver }
    }

    /// A client with its own event loop waits for neither a key nor
    /// the rest of an escape sequence while it has output to draw.
    pub(super) fn try_bytes(&self) -> Result<Option<Vec<u8>>, mpsc::TryRecvError> {
        match self.receiver.try_recv() {
            Ok(input) => Ok(Some(input.bytes)),
            Err(mpsc::TryRecvError::Empty) => {
                let split = self.progress.counts().split();
                Ok(split
                    .filter(|(at, wait)| at.elapsed() >= *wait)
                    .and_then(|(at, _)| self.progress.give_up(at))
                    .map(|input| input.bytes))
            }
            Err(error) => Err(error),
        }
    }

    /// The next read, or the key that half a sequence turned out to be.
    pub(super) fn next(&self) -> Option<HostInput> {
        loop {
            let split = self.progress.counts().split();
            let Some((split, wait)) = split else {
                return self.receiver.recv().ok();
            };
            let left = wait.saturating_sub(split.elapsed());
            let next = self.receiver.recv_timeout(left).ok();
            if let Some(input) = next.or_else(|| self.progress.give_up(split)) {
                return Some(input);
            }
        }
    }
}

/// Routes host keystrokes straight to whichever child PTY is active, so typing never waits
/// on the session loop's output poll, and remembers when a person last typed.
#[derive(Clone)]
pub(super) struct InputRouter {
    pub(super) target: Arc<Mutex<SharedPtyWriter>>,
    started: Instant,
    pub(super) input: Arc<InputProgress>,
    /// Enters by which the person submitted a new turn ([`TurnKeys`]).
    enters: Arc<AtomicU64>,
    pressed: Arc<AtomicU64>,
    /// Submitted `/new` slash commands from the person.
    new_resets: Arc<AtomicU64>,
    /// Submitted `/clear` slash commands from the person.
    clear_resets: Arc<AtomicU64>,
    /// Grok has both aliases, a session picker, and keys for new tabs.
    grok_resets: Arc<AtomicU64>,
    grok_reset_ms: Arc<AtomicU64>,
    /// What the person's keys have drafted since the last submit.
    pub(super) keys: Arc<Mutex<TurnKeys>>,
    /// Whether the screen last read is a limit screen or a limit picker, set by the loop.
    at_limit: Arc<AtomicBool>,
    /// Whether the client shows a question in place of its editor, set by the loop.
    pub(super) asks: Arc<AtomicBool>,
}

/// Result of scanning a chunk of host keystrokes.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct TurnKeysRead {
    /// Every Enter, also one that answers a menu or a limit, and every digit that does.
    pub(super) enters: u64,
    pub(super) submits: u64,
    new_resets: u64,
    clear_resets: u64,
    grok_resets: u64,
}

/// Claude Code's `/btw` panel. It stands in place of the editor and takes single keys, such as
/// `c` to copy the answer, and no text.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum SideQuestion {
    #[default]
    None,
    Open,
    /// A key has closed it. Frames that the client drew before it got to that key still show it.
    Closed,
}

/// Whether Claude Code closes its `/btw` panel on this key: Escape, Enter, Space, Ctrl-C, or
/// Ctrl-D, some of which a newer terminal sends in a longer form. `f` closes it only once there is
/// an answer, so the next frame has to tell.
fn closes_side_question(key: &[u8]) -> bool {
    matches!(
        key,
        b"\x1b" | b"\r" | b" " | b"\x03" | b"\x04" | b"\x1b[27u" | b"\x1b[99;5u" | b"\x1b[100;5u"
    )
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
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct TurnKeys {
    pub(super) drafted: bool,
    // A second field can retain the text even after Ctrl+U on the
    // current line. Count draft starts without retaining the text.
    drafts: u64,
    in_paste: bool,
    /// Keep the prefix and length of a single-line ASCII draft. A command
    /// such as /resume can have a UUID longer than the prefix.
    line: [u8; 16],
    line_len: usize,
    line_dirty: bool,
    /// A single printable key can answer a menu without Enter. Only a key
    /// read alone at an empty editor can qualify.
    pub(super) lone_letter: Option<u8>,
    pub(super) lone_enter: bool,
    side_question: SideQuestion,
}

impl TurnKeys {
    fn start_draft(&mut self) {
        if !self.drafted {
            self.drafts += 1;
            self.drafted = true;
        }
    }

    fn clear_line(&mut self) {
        self.line_len = 0;
        self.line_dirty = false;
        self.lone_letter = None;
    }

    fn push_line_byte(&mut self, b: u8) {
        if self.in_paste {
            self.line_dirty = true;
            return;
        }
        if self.line_dirty {
            return;
        }
        if let Some(slot) = self.line.get_mut(self.line_len) {
            *slot = b;
        }
        self.line_len = self.line_len.saturating_add(1);
    }

    fn classify_reset(&self) -> (u64, u64, u64) {
        if self.line_dirty {
            return (0, 0, 0);
        }
        let complete = self.line_len <= self.line.len();
        let raw = &self.line[..self.line_len.min(self.line.len())];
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
            b"/new" if complete => (1, 0, 1),
            b"/clear" if complete => (0, 1, 1),
            _ if matches!(
                trimmed.split(u8::is_ascii_whitespace).next(),
                Some(
                    b"/resume"
                        | b"/sessions"
                        | b"/fork"
                        | b"/home"
                        | b"/welcome"
                        | b"/dashboard"
                        | b"/delete"
                )
            ) =>
            {
                (0, 0, 1)
            }
            _ => (0, 0, 0),
        }
    }

    /// Reads whole parts of input and returns how many Enters among the keys submitted a
    /// turn or an in-place conversation reset (`/new` or `/clear`). A digit that answers a
    /// question of the client never reaches the editor, so it drafts nothing.
    pub(super) fn read(&mut self, input: &[u8], at_limit: bool, asks: bool) -> TurnKeysRead {
        let mut keys = terminal_inputs(input)
            .filter_map(|(kind, part)| (kind == TerminalInput::Keys).then_some(part));
        let mut out = TurnKeysRead::default();
        let side_question = self.side_question == SideQuestion::Open;
        if side_question {
            // The client drops what comes in one read with the key that closes its panel.
            if !self.in_paste && keys.next().is_some_and(closes_side_question) {
                self.side_question = SideQuestion::Closed;
            }
        } else if let Some(key) = keys.next() {
            // The mouse alone doesn't take back the key before it.
            let alone = keys.next().is_none() && !self.drafted && !self.in_paste;
            self.lone_enter = alone && matches!(key, b"\r" | b"\n");
            self.lone_letter = match key {
                [key @ b'a'..=b'z'] if alone && !self.line_dirty => Some(*key),
                _ => None,
            };
            if asks && alone && matches!(key, [b'0'..=b'9']) {
                out.enters += 1;
                return out;
            }
        }
        for (kind, part) in terminal_inputs(input) {
            match part {
                // Even when a side question takes the keys, the client gets
                // both paste markers. A redraw cannot take the bytes between.
                b"\x1b[200~" => {
                    self.in_paste = true;
                    self.line_dirty |= !side_question;
                }
                b"\x1b[201~" => self.in_paste = false,
                _ if side_question || kind == TerminalInput::Report => {}
                // Moving the mouse or its wheel leaves the cursor where it is in the draft.
                // A click can move it.
                [0x1b, b'[', b'<', b'3'..=b'9', b'0'..=b'9', ..] => {}
                // Escape to interrupt a turn, and then `/new` or `/clear`, can arrive
                // together.
                [0x1b, b'/'] => {
                    self.start_draft();
                    self.push_line_byte(b'/');
                }
                [0x1b, ..] => self.line_dirty |= self.line_len > 0,
                text => {
                    for &b in text {
                        self.read_text(b, at_limit, &mut out);
                    }
                }
            }
        }
        out
    }

    fn read_text(&mut self, b: u8, at_limit: bool, out: &mut TurnKeysRead) {
        match b {
            b'\r' | b'\n' if self.in_paste => {
                self.start_draft();
                self.line_dirty = true;
            }
            b'\r' | b'\n' => {
                out.enters += 1;
                if self.drafted {
                    let (new_reset, clear_reset, grok_reset) = self.classify_reset();
                    out.grok_resets += grok_reset;
                    if !at_limit {
                        out.submits += 1;
                        out.new_resets += new_reset;
                        out.clear_resets += clear_reset;
                    }
                }
                self.drafted = false;
                self.clear_line();
            }
            // Grok can fork, open a new tab, choose a conversation, or
            // show the dashboard with Ctrl+F, Ctrl+N, Ctrl+R, or Ctrl+\.
            0x06 | 0x0e | 0x12 | 0x1c if !self.in_paste => {
                out.grok_resets += 1;
                self.line_dirty |= self.line_len > 0;
            }
            0x03 | 0x15 if !self.in_paste => {
                self.drafted = false;
                self.clear_line();
            }
            0x7f | 0x08 if !self.in_paste => {
                if !self.line_dirty && self.line_len > 0 {
                    self.line_len -= 1;
                    self.drafted = self.line_len != 0;
                }
            }
            0x20..=0x7e => {
                self.start_draft();
                self.push_line_byte(b);
            }
            0x80..=0xff | b'\t' => {
                self.start_draft();
                self.line_dirty = true;
            }
            _ => self.line_dirty |= self.line_len > 0,
        }
    }
}

/// What had come from the terminal when a screen was read. A key or click after that can
/// change the client's choice before the client draws it.
#[derive(Clone, Copy)]
pub(super) struct MenuSelection<'a> {
    pub(super) router: &'a InputRouter,
    /// The weakest kind of input that counts.
    kind: TerminalInput,
    /// Input that reached the child before this frame.
    pub(super) generation: u64,
    /// Keys already read before display cannot answer a new request.
    pub(super) read: u64,
}

impl MenuSelection<'_> {
    pub(super) fn current(self) -> bool {
        self.router.input.current(self.kind, self.generation)
    }

    /// The worker may outlive the child. Keep only its input counters.
    pub(super) fn while_current<P: Fn() -> bool>(self, pending: P) -> impl Fn() -> bool + use<P> {
        let input = Arc::clone(&self.router.input);
        let (kind, generation) = (self.kind, self.generation);
        move || pending() && input.current(kind, generation)
    }

    /// Time since the last input that counts here, or `None` if there was none.
    pub(super) fn since_last(self) -> Option<Duration> {
        let at = self.router.input.counts().last_ms[self.kind as usize];
        (at != 0).then(|| Duration::from_millis(self.router.now_ms().saturating_sub(at)))
    }
}

impl InputRouter {
    #[cfg(test)]
    pub(super) fn new(target: SharedPtyWriter) -> Self {
        Self::with_input(target, Arc::default())
    }

    pub(super) fn with_input(target: SharedPtyWriter, input: Arc<InputProgress>) -> Self {
        Self {
            target: Arc::new(Mutex::new(target)),
            started: Instant::now(),
            input,
            enters: Arc::default(),
            pressed: Arc::default(),
            new_resets: Arc::default(),
            clear_resets: Arc::default(),
            grok_resets: Arc::default(),
            grok_reset_ms: Arc::default(),
            keys: Arc::default(),
            at_limit: Arc::default(),
            asks: Arc::default(),
        }
    }

    /// Number of conversation-reset commands submitted by the person for `provider`.
    pub(super) fn conversation_resets(&self, provider: ProviderKind) -> u64 {
        match provider {
            ProviderKind::Claude => self.clear_resets.load(Ordering::Relaxed),
            ProviderKind::Grok => self.grok_resets.load(Ordering::Acquire),
            ProviderKind::Codex | ProviderKind::Antigravity => {
                self.new_resets.load(Ordering::Relaxed)
            }
        }
    }

    pub(super) fn grok_reset_ms(&self) -> u64 {
        self.grok_reset_ms.load(Ordering::Relaxed)
    }

    /// Records whether the screen just read is a limit screen or a limit picker.
    pub(super) fn set_at_limit(&self, at_limit: bool) {
        self.at_limit.store(at_limit, Ordering::Relaxed);
    }

    /// Records whether the whole frame just read shows a side question of Claude Code.
    pub(super) fn set_side_question(&self, open: bool) {
        if let Ok(mut keys) = self.keys.lock() {
            keys.side_question = match keys.side_question {
                _ if !open => SideQuestion::None,
                SideQuestion::None => SideQuestion::Open,
                known => known,
            };
        }
    }

    /// A frame or automated send can retire only the draft it observed. A
    /// keystroke arriving after that observation belongs to the next draft.
    pub(super) fn forget_draft_at(&self, generation: u64) {
        if let Ok(mut keys) = self.keys.lock()
            && self.input_current(generation)
        {
            keys.drafted = false;
            keys.clear_line();
        }
    }

    /// A bracketed paste belongs to the person from the first marker. The body
    /// can arrive after any quiet interval, while the editor looks empty.
    fn input_free(&self, check_text: bool) -> Option<u64> {
        let drafts = {
            let keys = self.keys.lock().ok()?;
            if keys.in_paste || check_text && keys.drafted {
                return None;
            }
            keys.drafts
        };
        (!self.input.counts().panel.holding()).then_some(drafts)
    }

    /// Two empty lines can have a whole edit between them, even in one read.
    pub(super) fn empty_draft_generation(&self) -> Option<u64> {
        self.input_free(true)
    }

    pub(super) fn has_draft(&self) -> bool {
        self.empty_draft_generation().is_none()
    }

    /// A paste owns the input until its closing marker. Opening the Codex
    /// queue also uses the main prompt, where a draft can take the shortcut.
    pub(super) fn can_answer_question(&self, from_prompt: bool) -> bool {
        self.input_free(from_prompt).is_some()
    }

    /// Antigravity and Grok leave a live editor under the refusal. It can take
    /// text before painting it. Other clients can take keys for the picker.
    pub(super) fn can_leave_limit(&self, provider: ProviderKind) -> bool {
        self.input_free(matches!(
            provider,
            ProviderKind::Antigravity | ProviderKind::Grok
        ))
        .is_some()
    }

    /// A read after which nothing else comes for a while.
    #[cfg(test)]
    pub(super) fn forward(&self, bytes: &[u8]) {
        self.forward_observed(self.input.observe(bytes));
        let split = self.input.counts().split_at;
        if let Some(key) = split.and_then(|at| self.input.give_up(at)) {
            self.forward_observed(key);
        }
    }

    pub(super) fn forward_observed(&self, input: HostInput) {
        self.forward_at(input, unix_ms(SystemTime::now()));
    }

    fn forward_at(&self, input: HostInput, wall_ms: u64) {
        let mut submitted = false;
        if let Ok(mut keys) = self.keys.lock() {
            let at_limit = self.at_limit.load(Ordering::Relaxed);
            let read = keys.read(&input.whole, at_limit, self.asks.load(Ordering::Relaxed));
            // A focus or pointer report can share the read with Enter.
            submitted = read.submits > 0
                && !keys.in_paste
                && terminal_inputs(&input.whole)
                    .filter_map(|(kind, part)| (kind == TerminalInput::Keys).then_some(part))
                    .last()
                    .is_some_and(|part| matches!(part.last(), Some(b'\r' | b'\n')));
            self.enters.fetch_add(read.submits, Ordering::Relaxed);
            self.pressed.fetch_add(read.enters, Ordering::Relaxed);
            self.new_resets
                .fetch_add(read.new_resets, Ordering::Relaxed);
            self.clear_resets
                .fetch_add(read.clear_resets, Ordering::Relaxed);
            if read.grok_resets != 0 {
                self.grok_reset_ms.store(wall_ms, Ordering::Relaxed);
                self.grok_resets
                    .fetch_add(read.grok_resets, Ordering::Release);
            }
        }
        let now = self.now_ms().max(1);
        {
            let mut counts = self.input.counts();
            counts.last_ms[..=input.kind as usize].fill(now);
            if input.kind == TerminalInput::Keys {
                counts.last_key_ms = Some(wall_ms);
            }
        }
        let Ok(target) = self.target.lock().map(|target| {
            input.count(&mut self.input.counts().sent);
            Arc::clone(&target)
        }) else {
            return;
        };
        if let Ok(mut writer) = target.lock()
            && writer.write_all(&input.bytes).is_ok()
            && writer.flush().is_ok()
        {
            // The PTY reader verifies delivery and the previous screen.
            let mut counts = self.input.counts();
            // One thread forwards reads in order. Equality means a handover already
            // settled this write, or there was nothing to count. A later success on
            // the same client must leave any earlier failed write outstanding.
            if counts.flushed != counts.sent {
                input.count(&mut counts.flushed);
                let key = TerminalInput::Keys as usize;
                if submitted && counts.flushed[key] == counts.sent[key] {
                    counts.submitted = counts.flushed[key];
                }
            }
        }
    }

    /// A write to the old client can't change the next client's selection. Hold the target
    /// lock through both changes so a queued read for the next client stays outstanding.
    pub(super) fn hand_over(&self, target: &mut SharedPtyWriter, next: &SharedPtyWriter) {
        *target = Arc::clone(next);
        let mut counts = self.input.counts();
        counts.flushed = counts.sent;
        counts.submitted = 0;
    }

    fn seen(&self, kind: TerminalInput, counts: &InputCounts) -> MenuSelection<'_> {
        MenuSelection {
            router: self,
            kind,
            generation: counts.flushed[kind as usize],
            read: counts.read[kind as usize],
        }
    }

    /// The person's keys. A look at the pane changes nothing here.
    pub(super) fn typing(&self) -> MenuSelection<'_> {
        self.seen(TerminalInput::Keys, &self.input.counts())
    }

    /// The submit time and the keys it belongs to must come from the same read.
    /// A later key, even one still on its way, can start a different turn.
    pub(super) fn typing_with_submit(&self) -> (MenuSelection<'_>, Option<u64>) {
        let counts = self.input.counts();
        let typing = self.seen(TerminalInput::Keys, &counts);
        let submit = counts.last_key_ms.filter(|_| {
            counts.submitted != 0
                && counts.submitted == typing.generation
                && typing.read == typing.generation
                && counts.split_at.is_none()
        });
        (typing, submit)
    }

    /// All that can change the choice in a menu: the keys and the pointer.
    pub(super) fn selection(&self) -> MenuSelection<'_> {
        self.seen(TerminalInput::Pointer, &self.input.counts())
    }

    /// Every byte, also what the terminal sent by itself.
    pub(super) fn arrived(&self) -> MenuSelection<'_> {
        self.seen(TerminalInput::Report, &self.input.counts())
    }

    pub(super) fn input_generation(&self) -> u64 {
        self.typing().generation
    }

    pub(super) fn input_current(&self, observed: u64) -> bool {
        self.input.current(TerminalInput::Keys, observed)
    }

    /// How many turns a person has sent, away from a limit.
    pub(super) fn enters(&self) -> u64 {
        self.enters.load(Ordering::Relaxed)
    }

    /// How many times a person has pressed Enter, or a digit that answers, also at a limit.
    pub(super) fn pressed(&self) -> u64 {
        self.pressed.load(Ordering::Relaxed)
    }

    /// Time since a person last typed into the session, or `None` if they never have.
    pub(super) fn since_last_typed(&self) -> Option<Duration> {
        self.typing().since_last()
    }

    pub(super) fn last_typed_ms(&self) -> Option<u64> {
        self.input.counts().last_key_ms
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The window's focus, the mouse, the wheel, and the terminal's answers to the client.
    const LOOKS: [&[u8]; 8] = [
        b"\x1b[I",
        b"\x1b[O",
        b"\x1b[24;1R",
        b"\x1b]11;rgb:ffff/ffff/ffff\x07",
        b"\x1b[<35;10;5M",
        b"\x1b[<64;10;5M",
        b"\x1b[<0;9;8M",
        b"\x1b[<0;9;8m",
    ];

    fn router() -> InputRouter {
        InputRouter::new(Arc::new(Mutex::new(Box::new(io::sink()))))
    }

    use crate::below::{Rows, tests as below};
    use proptest::prelude::*;
    use vapor_proto::home::Given;

    /// What the client gets of these reads, which come one by one and then stop.
    fn client_gets(rows: &Rows, reads: &[&[u8]]) -> Vec<u8> {
        let (sender, receiver) = mpsc::channel();
        let progress = InputProgress::default();
        progress.share(rows.clone());
        for read in reads {
            assert!(progress.queue(read, &sender));
        }
        let split = progress.counts().split_at;
        let last = split.and_then(|split| progress.give_up(split));
        let inputs = receiver.try_iter().chain(last);
        inputs.flat_map(|input| input.bytes).collect()
    }

    // [sessions.live] The caller and the reader agree on a whole key,
    // even when the wire splits UTF-8 or a paste across several reads.
    #[test]
    fn split_function_keys_and_pastes_stay_on_their_side() {
        let draft = "café \x1b[200~\x1b[17~\r\x11\x1b[201~";
        let reading = "\x1b[17~\x1b[200~\x1b[17~\r\x11\x1b[201~\r\x1b[6~\x1b[57369u";
        let rest = "done\x1b[17;2~";
        let stream = format!("{draft}{reading}{rest}");
        let expected = format!("{draft}{rest}");
        for split in 0..=stream.len() {
            let rows = below::asking(Vec::new());
            rows.details(Some(below::details()));
            rows.draw();
            let (a, b) = stream.as_bytes().split_at(split);
            assert_eq!(client_gets(&rows, &[a, b]), expected.as_bytes(), "{split}");
            assert!(!rows.here(), "{split}");
        }
    }

    #[test]
    fn an_answer_to_a_question_below_is_no_typing_in_the_client() {
        let rows = below::folders();
        let mut requests = rows.requests().unwrap();
        let router = router();
        router.input.share(rows.clone());
        let (typed, menu) = (router.typing(), router.selection());
        let (col, row) = rows.find("The archive");
        for click in ["M", "m"] {
            router.forward(format!("\x1b[<0;{col};{row}{click}").as_bytes());
        }
        let given = below::answered(requests.try_recv().ok());
        assert_eq!(given, Some(Given::One("1".into())));

        rows.ask(vec![below::question("next", &["Yes", "No"])]);
        router.forward(b"\x11");
        router.forward("both, thanks é".as_bytes());
        rows.wait(below::PAUSE);
        router.forward(b"\r");
        let given = below::answered(requests.try_recv().ok());
        assert_eq!(given, Some(Given::Text("both, thanks é".into())));
        assert!(!rows.here());

        assert!(typed.current() && menu.current());
        assert_eq!(router.input_generation(), typed.generation);
        assert_eq!((router.enters(), router.has_draft()), (0, false));
        assert_eq!(router.last_typed_ms(), None);

        // Back in the client, a key is one again.
        router.forward(b"x");
        assert!(!typed.current() && router.has_draft());
    }

    // [queue.person-answers] The terminal can send the first read while the client starts.
    #[test]
    fn a_question_opened_at_startup_waits_for_a_paste_to_the_client() {
        for delay in [0, 10_001] {
            let rows = below::asking(Vec::new());
            let queue = HostInputQueue::read_from(rows.clone(), |read| assert!(read(b"\x1b[200~")));
            let start = queue.next().unwrap();
            let router = InputRouter {
                input: Arc::clone(&queue.progress),
                ..router()
            };
            router.forward_observed(start);
            assert!(router.has_draft());
            rows.wait(delay);
            rows.set(vapor_proto::below::Asks {
                needs: vec![below::question("q", &["Yes", "No"])],
                opened: Some("q".into()),
                ..Default::default()
            });
            rows.draw();
            rows.wait(below::PAUSE);
            let rest = b"first\rsecond\x1b[201~";
            let input = router.input.observe(rest);
            assert_eq!(input.bytes, rest);
            router.forward_observed(input);
            assert!(rows.here());
            assert_eq!(router.enters(), 0);
            assert!(router.has_draft());

            router.forward(b"\x11");
            rows.wait(below::PAUSE);
            router.forward(b"\x15");
            assert!(!router.has_draft());
        }
    }

    // [queue.person-answers] Ctrl+Q can turn to a question while a paste is
    // stalled. A late end marker belongs to the client that got its start.
    #[test]
    fn a_stalled_client_paste_can_end_while_answering_a_question() {
        let rows = below::folders();
        let written = Arc::new(Mutex::new(Vec::new()));
        let writer = Client(Arc::clone(&written));
        let router = InputRouter::new(Arc::new(Mutex::new(Box::new(writer))));
        router.input.share(rows.clone());
        router.forward(b"\x1b[200~");
        rows.wait(10_001);
        router.forward(b"\x11");
        assert!(rows.here() && router.has_draft());
        router.forward(b"\x1b[200~answer\x1b[201~");
        rows.find("answer");
        assert!(router.has_draft());
        assert_eq!(*written.lock().unwrap(), b"\x1b[200~");

        router.forward_observed(router.input.observe(b"\x1b[20"));
        router.forward_observed(router.input.observe(b"1~"));
        assert!(rows.here() && !router.has_draft());
        assert_eq!(*written.lock().unwrap(), b"\x1b[200~\x1b[201~");
        router.forward(b"\x11");
        rows.wait(below::PAUSE);
        router.forward(b"build\r");
        assert_eq!(router.enters(), 1);
        assert!(router.typing_with_submit().1.is_some());
    }

    #[test]
    fn a_question_that_comes_in_the_middle_of_a_key_leaves_it_whole() {
        let rows = below::asking(Vec::new());
        let progress = InputProgress::default();
        progress.share(rows.clone());
        let mut got = progress.observe(b"\x1b[1;").bytes;
        rows.ask(vec![below::question("q", &["Yes", "No"])]);
        for read in [&b"5"[..], b"C", b"\x1b", b"[A"] {
            got.extend(progress.observe(read).bytes);
        }
        assert_eq!(got, b"\x1b[1;5C\x1b[A");
    }

    #[test]
    fn half_an_answer_of_the_terminal_waits_for_its_rest_while_somebody_answers() {
        let rows = below::asking(Vec::new());
        let progress = InputProgress::default();
        progress.share(rows.clone());
        // Without a question the client gets each half at once.
        assert_eq!(progress.observe(b"\x1b[24;").bytes, b"\x1b[24;");
        assert_eq!(progress.counts().split().unwrap().1, SPLIT);
        rows.ask(vec![below::question("q", &["Yes", "No"])]);
        assert_eq!(progress.observe(b"1R").bytes, b"1R");
        progress.observe(b"\x11both");
        for (half, rest, wait) in [
            (&b"\x1b[24;"[..], &b"1R"[..], LATE),
            (b"\x1b]11;rgb:ff", b"/ff/ff\x07", LATE),
            (b"\x1b[", b"24;1R", SPLIT),
        ] {
            assert_eq!(progress.observe(half).bytes, b"", "{half:?}");
            assert_eq!(progress.counts().split().unwrap().1, wait, "{half:?}");
            assert_eq!(progress.observe(rest).bytes, [half, rest].concat());
        }
        // It never came.
        progress.observe(b"\x1b[24;");
        let split = progress.counts().split().unwrap().0;
        assert_eq!(progress.give_up(split).unwrap().bytes, b"\x1b[24;");
        assert!(rows.here());
        rows.find("both");
    }

    #[test]
    fn a_question_below_takes_clicks_while_the_client_draws_for_another_size() {
        let rows = below::folders();
        let mut requests = rows.requests().unwrap();
        let router = router();
        router.input.share(rows.clone());
        assert!(router.input.hold_pointer(0));
        let (col, row) = rows.find("The archive");
        let click = format!("\x1b[<0;3;4M\x1b[<0;3;4m\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m");
        assert_eq!(router.input.observe(click.as_bytes()).bytes, b"");
        assert!(requests.try_recv().is_ok());
    }

    proptest! {
        #[test]
        fn the_reads_never_change_who_gets_a_key(
            picks in prop::collection::vec(
                prop_oneof![
                    4 => prop::sample::select(below::PARTS),
                    1 => Just(&b"\x11"[..]),
                ],
                0..12,
            ),
            lens in prop::collection::vec(1..9usize, 1..6),
        ) {
            let stream = picks.concat();
            let mut reads = Vec::new();
            let mut rest = &stream[..];
            for &len in lens.iter().cycle() {
                if rest.is_empty() {
                    break;
                }
                let (read, next) = rest.split_at(len.min(rest.len()));
                reads.push(read);
                rest = next;
            }
            let whole = client_gets(&below::folders(), &[&stream]);
            prop_assert_eq!(client_gets(&below::folders(), &reads), whole);
        }
    }

    // [sessions.by-hand] The wall clock can advance during sleep while
    // the elapsed time used for quiet intervals barely changes.
    #[test]
    fn a_key_keeps_its_transcript_time_across_sleep_and_focus_reports() {
        let router = router();
        assert_eq!(router.last_typed_ms(), None);
        let key = 1000;
        router.forward_at(router.input.observe(b"build\r"), key);
        let next_morning = key + 8 * 3_600_000;
        for look in LOOKS {
            router.forward_at(router.input.observe(look), next_morning);
        }
        assert_eq!(router.last_typed_ms(), Some(key));
        router.forward_at(router.input.observe(b"x"), next_morning);
        assert_eq!(router.last_typed_ms(), Some(next_morning));
    }

    // [sessions.by-hand] A fast reply can belong only to the last delivered submit.
    #[test]
    fn only_a_current_flushed_submit_has_a_transcript_time() {
        let router = router();
        assert_eq!(router.typing_with_submit().1, None);
        router.forward_at(router.input.observe(b"build\r"), 1000);
        let (typing, submitted) = router.typing_with_submit();
        assert_eq!((typing.generation, submitted), (1, Some(1000)));
        router.forward_at(router.input.observe(b"\x1b[I"), 2000);
        assert_eq!(router.typing_with_submit().1, Some(1000));

        // Half a sequence can be another key. Only a completed report leaves
        // the earlier submission current.
        router.forward_at(router.input.observe(b"\x1b["), 3000);
        assert_eq!(router.typing_with_submit().1, None);
        router.forward_at(router.input.observe(b"O"), 3100);
        assert_eq!(router.typing_with_submit().1, Some(1000));

        let next = router.input.observe(b"test\r\x1b[I");
        let (typing, submitted) = router.typing_with_submit();
        assert_eq!((typing.generation, typing.read, submitted), (1, 2, None));
        router.forward_at(next, 4000);
        let (typing, submitted) = router.typing_with_submit();
        assert_eq!((typing.generation, submitted), (2, Some(4000)));
        let replacement: SharedPtyWriter = Arc::new(Mutex::new(Box::new(io::sink())));
        router.hand_over(&mut router.target.lock().unwrap(), &replacement);
        assert_eq!(router.typing_with_submit().1, None);
        router.forward_at(router.input.observe(b"another\rnext"), 5000);
        assert_eq!(router.typing_with_submit().1, None);
    }

    #[test]
    fn a_failed_submit_has_no_transcript_time() {
        let (writes, written) = mpsc::channel();
        let (finish, result) = mpsc::channel();
        let writer = WaitingWriter(writes, result);
        let router = InputRouter::new(Arc::new(Mutex::new(Box::new(writer))));
        finish.send(Err(io::ErrorKind::WouldBlock.into())).unwrap();
        router.forward_at(router.input.observe(b"build\r"), 1000);
        assert_eq!(written.try_iter().count(), 1);
        let (typing, submitted) = router.typing_with_submit();
        assert_eq!((typing.generation, typing.read, submitted), (0, 1, None));
    }

    #[test]
    fn a_look_at_the_pane_is_not_typing() {
        for look in LOOKS {
            let router = router();
            router.forward(b"a draft");
            let (typed, menu, all) = (router.typing(), router.selection(), router.arrived());
            router.forward(look);
            assert!(typed.current(), "{look:?}");
            assert_eq!(menu.current(), !look.starts_with(b"\x1b[<"), "{look:?}");
            assert!(!all.current(), "{look:?}");
            assert_eq!(router.input_generation(), typed.generation);

            // A key counts before it is written, and nothing after it hides it.
            let key = router.input.observe(b"x");
            assert!(!typed.current(), "{look:?}");
            router.forward_observed(key);
            router.forward(look);
            assert!(!typed.current() && !menu.current(), "{look:?}");
            router.forward(&[look, &b"\r"[..], look].concat());
            assert_eq!(router.enters(), 1, "{look:?}");
            assert_eq!(
                router.input.submitted(),
                router.input_generation(),
                "{look:?}"
            );
        }
    }

    #[test]
    fn a_report_in_two_reads_is_one_report() {
        for look in LOOKS {
            for split in 1..look.len() {
                let router = router();
                let typed = router.typing();
                for part in [&look[..split], &look[split..]] {
                    router.forward_observed(router.input.observe(part));
                }
                assert!(typed.current(), "{look:?} at {split}");
                assert!(!router.has_draft(), "{look:?} at {split}");
            }
        }
    }

    #[test]
    fn a_client_that_draws_for_another_size_gets_the_keys_but_not_the_pointer() {
        let click = b"\x1b[<0;9;8M";
        let input = [&click[..], b"x\x1b[B\x1b[<64;10;5M\x1b[I"].concat();
        for (split, ends) in (1..input.len()).flat_map(|at| [(at, false), (at, true)]) {
            let written = Arc::new(Mutex::new(Vec::new()));
            let client = Client(Arc::clone(&written));
            let router = InputRouter::new(Arc::new(Mutex::new(Box::new(client))));
            let pointer = router.selection();
            assert!(router.input.hold_pointer(pointer.generation));
            router.forward_observed(router.input.observe(&input[..split]));
            if split == click.len() {
                assert!(pointer.current() && pointer.since_last().is_none());
            }
            if ends {
                router.input.pass_pointer();
            }
            router.forward_observed(router.input.observe(&input[split..]));
            // A report whose rest comes when the look is over arrives whole.
            let arrives = if ends && split < click.len() {
                &input[..]
            } else if ends && split < input.len() - 3 {
                &input[click.len()..]
            } else {
                b"x\x1b[B\x1b[I"
            };
            assert_eq!(*written.lock().unwrap(), arrives, "at {split}, {ends}");
        }
    }

    #[test]
    fn the_pointer_is_held_only_when_nothing_is_on_its_way() {
        let router = router();
        let still = router.selection().generation;
        let click = router.input.observe(b"\x1b[<0;9;8M");
        assert!(!router.input.hold_pointer(still));
        router.forward_observed(click);
        let still = router.selection().generation;
        assert!(router.input.hold_pointer(still));
        router.input.pass_pointer();
        router.forward_observed(router.input.observe(b"\x1b[<0;9"));
        assert!(!router.input.hold_pointer(still));
    }

    #[test]
    fn a_check_waits_until_half_a_sequence_is_whole() {
        for (rest, untouched) in [(&b"[<35;10;5M"[..], true), (b"[B", false), (b"x", false)] {
            let router = router();
            let typed = router.typing();
            router.forward_observed(router.input.observe(b"\x1b"));
            // As if it had only just come, however slow this machine is.
            router.input.counts().split_at = Some(Instant::now() + Duration::from_secs(3600));
            std::thread::scope(|scope| {
                let check = scope.spawn(|| typed.current());
                router.forward_observed(router.input.observe(rest));
                assert_eq!(check.join().unwrap(), untouched, "{rest:?}");
            });
            assert_eq!(typed.current(), untouched, "{rest:?}");
        }
    }

    struct Client(Arc<Mutex<Vec<u8>>>);

    impl Write for Client {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Hold a write until the test decides whether it reaches the client.
    struct WaitingWriter(mpsc::Sender<()>, mpsc::Receiver<io::Result<()>>);

    impl Write for WaitingWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.send(()).unwrap();
            self.1.recv().unwrap()?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    // [approvals.judge]
    #[test]
    fn a_focus_report_cannot_confirm_a_failed_key_on_the_same_client() {
        let (writes, written) = mpsc::channel();
        let (finish, result) = mpsc::channel();
        let writer = WaitingWriter(writes, result);
        let router = InputRouter::new(Arc::new(Mutex::new(Box::new(writer))));
        finish.send(Err(io::ErrorKind::WouldBlock.into())).unwrap();
        router.forward(b"\x1b[B");
        finish.send(Ok(())).unwrap();
        router.forward(b"\x1b[I");
        assert_eq!(written.try_iter().count(), 2);
        assert!(!router.typing().current());
        assert!(!router.selection().current());
        assert!(!router.arrived().current());
    }

    // [limit.switch]
    #[test]
    fn what_an_ended_client_never_got_leaves_the_next_one_alone() {
        for look in LOOKS.iter().copied().chain([b"build\r".as_slice()]) {
            for (during_the_write, succeeds) in [(false, false), (true, false), (true, true)] {
                let (writes, written) = mpsc::channel();
                let (finish, result) = mpsc::channel();
                let writer = WaitingWriter(writes, result);
                let router = InputRouter::new(Arc::new(Mutex::new(Box::new(writer))));
                let next: SharedPtyWriter = Arc::new(Mutex::new(Box::new(io::sink())));
                let hand_over = || router.hand_over(&mut router.target.lock().unwrap(), &next);
                let queued = std::thread::scope(|scope| {
                    let forward = scope.spawn(|| router.forward(look));
                    written.recv().unwrap();
                    // The reader can get ahead of the one thread forwarding input.
                    let queued = router.input.observe(b"\x1b[<35;10;5M");
                    if during_the_write {
                        hand_over();
                    }
                    finish
                        .send(if succeeds {
                            Ok(())
                        } else {
                            Err(io::Error::from_raw_os_error(libc::EIO))
                        })
                        .unwrap();
                    forward.join().unwrap();
                    queued
                });
                if !during_the_write {
                    assert_eq!(router.arrived().generation, 0, "{look:?} never arrived");
                    hand_over();
                }
                assert_eq!(router.arrived().generation, 1, "{look:?} settled once");
                assert_eq!(router.typing_with_submit().1, None);
                assert!(!router.arrived().current() && !router.selection().current());
                router.forward_observed(queued);
                assert!(router.selection().current() && router.arrived().current());
            }
        }
    }

    #[test]
    fn an_escape_that_nothing_follows_is_a_key() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let queue = HostInputQueue::read_from(Rows::default(), |read| assert!(read(b"\x1b")));
        let router = InputRouter::with_input(
            Arc::new(Mutex::new(Box::new(Client(Arc::clone(&written))))),
            Arc::clone(&queue.progress),
        );
        let typed = router.typing();
        let first = queue.next().unwrap();
        router.forward_observed(first);
        assert_eq!(
            *written.lock().unwrap(),
            b"\x1b",
            "it goes to the client at once"
        );
        assert_eq!(
            router.input_generation(),
            0,
            "it can still be half a report"
        );
        while let Some(read) = queue.next() {
            router.forward_observed(read);
        }
        assert!(!typed.current());
        assert_eq!(*written.lock().unwrap(), b"\x1b", "and only once");
        assert!(router.typing().current());
    }

    #[test]
    fn a_key_in_two_reads_is_one_key() {
        for (reads, enters) in [
            (vec![&b"\x1b"[..], b"2\r"], 1),  // Escape, and then a draft
            (vec![&b"\x1b2\r"[..]], 0),       // Alt and a digit
            (vec![&b"\x1b"[..], b"[B\r"], 0), // an arrow
            (vec![&b"\x1b[200~two\r\x1b"[..], b"[201~\r"], 1), // a paste
        ] {
            let sent = reads.clone();
            let queue = HostInputQueue::read_from(Rows::default(), move |read| {
                assert!(sent.iter().all(|bytes| read(bytes)));
            });
            let router = InputRouter {
                input: Arc::clone(&queue.progress),
                ..router()
            };
            while let Some(read) = queue.next() {
                router.forward_observed(read);
            }
            assert_eq!(router.enters(), enters, "{reads:?}");
        }
    }

    #[test]
    fn only_a_click_can_move_the_cursor_in_a_draft() {
        for (pointer, drafted) in [
            (&b"\x1b[<35;10;5M"[..], false),
            (b"\x1b[<64;10;5M", false),
            (b"\x1b[<0;9;8M", true),
            (b"\x1b[M !\xf0", true),
        ] {
            let router = router();
            router.forward(b"x");
            router.forward(pointer);
            router.forward(b"\x7f");
            assert_eq!(router.has_draft(), drafted, "{pointer:?}");
        }
    }
}
