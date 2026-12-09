//! Voice in the terminal composer.
//!
//! `/voice [hold|tap|off]` chooses how Space talks, as in Claude Code, and F2 always toggles
//! listening. Words from the recorder go into the prompt when listening pauses, as one edit
//! that one undo removes. No gesture sends the prompt: only Enter does, and Enter while
//! listening sends after the words are in. Typing, Escape, and Ctrl-C pause and keep the
//! words. Everything here is pure: keys, recorder events, and the clock arrive as values,
//! and requests for the recorder leave as [`VoiceOut`]. The run loop owns the helper.

use crate::{TuiAction, TuiState, dictation::SpeechEvent};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use vapor_app_core::InputMode;

/// Without key-release events, two Space repeats this close together mark a hold.
pub const REPEAT_GAP: Duration = Duration::from_millis(150);
/// The longest wait for the first key repeat after a Space press (the slowest system setting).
pub const FIRST_REPEAT_WAIT: Duration = Duration::from_millis(2_000);
/// Without key-release events, a hold ends when no repeat has arrived for this long.
pub const HOLD_END_GAP: Duration = Duration::from_millis(250);
/// Where the terminal reports releases, F2 held this long or longer is push-to-talk.
pub const F2_HOLD: Duration = Duration::from_millis(350);
/// The recorder stops each piece after two minutes.
pub const PIECE_CAP: Duration = Duration::from_secs(120);
/// A recorder that has not returned its words this long after a pause is given up.
pub const FINISH_WAIT: Duration = Duration::from_secs(10);
/// After this much speech in one piece, the newest words show as a one-line caption.
pub const CAPTION_AFTER: Duration = Duration::from_secs(60);
const UNDO_DEPTH: usize = 32;

pub const USAGE: &str = "Usage: /voice [hold|tap|off]";
pub const FIRST_USE: &str = "Speech becomes text on this Mac through the Vapor app. Escape pauses and keeps your words (Claude Code's Escape discards them); Enter sends. /voice lasts until you quit.";
pub const OVER_SSH: &str =
    "Voice is not available over SSH: the microphone is on the other computer.";
pub const NOT_MAC: &str = "Voice needs Vapor for Mac. This computer has no speech recognition yet.";
pub const NO_APP: &str = "Voice needs Vapor for Mac. Install it to dictate here.";
pub const OLD_APP: &str = "Update Vapor for Mac to dictate here.";
pub const MIC_OFF: &str =
    "Microphone access is off. Turn it on in System Settings, Privacy & Security, Microphone.";
const CAP_FIRST: &str =
    "Paused at 2:00: the recorder takes two minutes at a time. F2 continues with a new piece.";

/// What the host offers. The run loop reads these; tests inject them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostFacts {
    pub ssh: bool,
    pub macos: bool,
    pub app: bool,
    pub protocol_ok: bool,
}

/// The one line that says why voice cannot work here. A remote shell is checked first,
/// because a Mac reached over SSH would listen in the wrong room.
pub fn availability(facts: &HostFacts) -> Result<(), &'static str> {
    if facts.ssh {
        Err(OVER_SSH)
    } else if !facts.macos {
        Err(NOT_MAC)
    } else if !facts.app {
        Err(NO_APP)
    } else if !facts.protocol_ok {
        Err(OLD_APP)
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VoiceMode {
    #[default]
    Off,
    Hold,
    Tap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceCommand {
    /// `/voice` alone: on in the last mode, or off.
    Toggle,
    Set(VoiceMode),
}

/// `None` when the text is not a `/voice` line and goes to the session as typed;
/// `Some(Err(()))` for `/voice` with an argument it does not know.
pub fn parse_command(text: &str) -> Option<Result<VoiceCommand, ()>> {
    let text = text.trim();
    if text.contains('\n') {
        return None;
    }
    let mut words = text.split_whitespace();
    if words.next() != Some("/voice") {
        return None;
    }
    Some(match (words.next(), words.next()) {
        (None, _) => Ok(VoiceCommand::Toggle),
        (Some("hold"), None) => Ok(VoiceCommand::Set(VoiceMode::Hold)),
        (Some("tap"), None) => Ok(VoiceCommand::Set(VoiceMode::Tap)),
        (Some("off"), None) => Ok(VoiceCommand::Set(VoiceMode::Off)),
        _ => Err(()),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoicePhase {
    Idle,
    Arming,
    Listening,
    Finishing,
    Paused,
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    Toggle,
    F2Hold,
    SpaceHold,
    SpaceTap,
}

/// A request for the recorder, or an action for the run loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceOut {
    Start,
    Finish,
    Cancel,
    Action(Box<TuiAction>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceStep {
    /// The key is not voice's: the composer handles it as before.
    Pass,
    Took(Vec<VoiceOut>),
}

#[derive(Debug, Clone)]
enum Queued {
    Key(KeyCode, KeyModifiers),
    Paste(String),
}

#[derive(Debug, Clone, Copy)]
struct Warmup {
    count: u8,
    typed: usize,
    last: Instant,
}

/// The run's voice setting and the open recording, if any.
#[derive(Debug, Clone)]
pub struct Voice {
    pub mode: VoiceMode,
    last_mode: VoiceMode,
    pub phase: VoicePhase,
    pub gesture: Gesture,
    back: VoicePhase,
    releases: bool,
    f2_down: Option<Instant>,
    last_f2: Option<Instant>,
    warmup: Option<Warmup>,
    held: Option<Instant>,
    removed: usize,
    since: Option<Instant>,
    spoken: Duration,
    finishing: Option<Instant>,
    capped: bool,
    send_at: Option<usize>,
    queued: VecDeque<Queued>,
    /// Words heard since the last insertion; drawn dimmed, never part of the draft.
    pub live: String,
    undo: Vec<(usize, String)>,
    pub now: Instant,
    told_first: bool,
    told_cap: bool,
    /// One line for the composer's status row.
    pub notice: Option<String>,
    /// Whether voice can work here, refreshed by the run loop before `/voice` is read.
    pub host: Result<(), String>,
    pub no_color: bool,
}

impl Default for Voice {
    fn default() -> Self {
        Self {
            mode: VoiceMode::Off,
            last_mode: VoiceMode::Hold,
            phase: VoicePhase::Idle,
            gesture: Gesture::Toggle,
            back: VoicePhase::Idle,
            releases: false,
            f2_down: None,
            last_f2: None,
            warmup: None,
            held: None,
            removed: 0,
            since: None,
            spoken: Duration::ZERO,
            finishing: None,
            capped: false,
            send_at: None,
            queued: VecDeque::new(),
            live: String::new(),
            undo: Vec::new(),
            now: Instant::now(),
            told_first: false,
            told_cap: false,
            notice: None,
            host: Ok(()),
            no_color: false,
        }
    }
}

impl Voice {
    pub fn recording(&self) -> bool {
        matches!(
            self.phase,
            VoicePhase::Arming | VoicePhase::Listening | VoicePhase::Finishing
        )
    }

    /// "keep holding…": Space repeats have started but are not yet a hold.
    pub fn warming(&self) -> bool {
        self.warmup.is_some_and(|w| w.count >= 2)
            || (self.phase == VoicePhase::Arming && self.gesture == Gesture::SpaceHold)
    }

    /// Speech time: it runs while listening and stops while paused.
    pub fn elapsed(&self) -> Duration {
        self.spoken
            + self
                .since
                .map_or(Duration::ZERO, |s| self.now.saturating_duration_since(s))
    }

    /// Speech in the current piece, which decides when live words become a caption.
    pub fn piece(&self) -> Duration {
        self.since
            .map_or(Duration::ZERO, |s| self.now.saturating_duration_since(s))
    }

    /// The next moment a tick has work to do, so the loop can wake for it.
    pub fn deadline(&self) -> Option<Instant> {
        let warm = self.warmup.map(|w| {
            w.last
                + if w.count >= 2 {
                    REPEAT_GAP
                } else {
                    FIRST_REPEAT_WAIT
                }
        });
        let hold = (self.gesture == Gesture::SpaceHold
            && !self.releases
            && matches!(self.phase, VoicePhase::Arming | VoicePhase::Listening))
        .then_some(self.held)
        .flatten()
        .map(|h| h + HOLD_END_GAP);
        let cap = (self.phase == VoicePhase::Listening)
            .then_some(self.since)
            .flatten()
            .map(|s| s + PIECE_CAP);
        let finish = (self.phase == VoicePhase::Finishing)
            .then_some(self.finishing)
            .flatten()
            .map(|f| f + FINISH_WAIT);
        [warm, hold, cap, finish].into_iter().flatten().min()
    }
}

/// Scripts written without spaces between words.
fn spaceless(c: char) -> bool {
    matches!(c as u32,
        0x0E00..=0x0EFF | 0x1000..=0x109F | 0x1780..=0x17FF | 0x3000..=0x30FF | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF)
}

fn is_dispatch(out: &VoiceOut) -> bool {
    matches!(out, VoiceOut::Action(action) if matches!(**action, TuiAction::Dispatch(_)))
}

pub fn clock(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

impl TuiState {
    /// First look at a composer key. [`VoiceStep::Pass`] leaves it to the composer.
    pub fn voice_key(&mut self, key: KeyEvent, now: Instant, releases: bool) -> VoiceStep {
        if self.editor != InputMode::Composer {
            return VoiceStep::Pass;
        }
        self.voice.now = now;
        self.voice.releases = releases;
        if key.code == KeyCode::F(2) {
            return VoiceStep::Took(self.voice_f2(key.kind, now, releases));
        }
        let press = key.kind == KeyEventKind::Press;
        let mods = key.modifiers;
        let space = key.code == KeyCode::Char(' ')
            && !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
        let stop = key.code == KeyCode::Esc
            || (mods.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c'));
        let v = &mut self.voice;
        match v.phase {
            VoicePhase::Arming | VoicePhase::Listening => {
                let out = if space && v.gesture == Gesture::SpaceHold {
                    if key.kind == KeyEventKind::Release {
                        if releases {
                            self.voice_finish()
                        } else {
                            vec![]
                        }
                    } else {
                        v.held = Some(now);
                        vec![]
                    }
                } else if !press {
                    vec![]
                } else if space && v.mode == VoiceMode::Tap {
                    self.voice_finish()
                } else if key.code == KeyCode::Enter {
                    v.send_at = Some(v.queued.len());
                    self.voice_finish()
                } else if stop {
                    self.voice_finish()
                } else {
                    v.queued.push_back(Queued::Key(key.code, mods));
                    self.voice_finish()
                };
                VoiceStep::Took(out)
            }
            VoicePhase::Finishing => {
                if press {
                    if key.code == KeyCode::Enter {
                        v.send_at.get_or_insert(v.queued.len());
                    } else if !stop
                        && !(space && (v.gesture == Gesture::SpaceHold || v.mode == VoiceMode::Tap))
                    {
                        v.queued.push_back(Queued::Key(key.code, mods));
                    }
                }
                VoiceStep::Took(vec![])
            }
            VoicePhase::Idle | VoicePhase::Paused | VoicePhase::Failed(_) => {
                self.voice_idle_key(key, now, releases, space)
            }
        }
    }

    fn voice_idle_key(
        &mut self,
        key: KeyEvent,
        now: Instant,
        releases: bool,
        space: bool,
    ) -> VoiceStep {
        let press = key.kind == KeyEventKind::Press;
        let v = &mut self.voice;
        if space && v.mode == VoiceMode::Hold {
            if releases {
                match key.kind {
                    KeyEventKind::Press => {
                        v.notice = None;
                        v.warmup = Some(Warmup {
                            count: 1,
                            typed: 1,
                            last: now,
                        });
                        return VoiceStep::Pass;
                    }
                    KeyEventKind::Repeat => {
                        return match v.warmup.take() {
                            Some(w) => VoiceStep::Took(self.voice_hold(w.typed, now)),
                            None => VoiceStep::Pass,
                        };
                    }
                    KeyEventKind::Release => {
                        v.warmup = None;
                        return VoiceStep::Pass;
                    }
                }
            } else if press {
                let since = |w: &Warmup| now.saturating_duration_since(w.last);
                v.warmup = match v.warmup {
                    Some(w) if w.count >= 2 && since(&w) <= REPEAT_GAP => {
                        v.warmup = None;
                        return VoiceStep::Took(self.voice_hold(w.typed, now));
                    }
                    Some(w) if w.count == 1 && since(&w) <= FIRST_REPEAT_WAIT => Some(Warmup {
                        count: 2,
                        typed: w.typed + 1,
                        last: now,
                    }),
                    _ => Some(Warmup {
                        count: 1,
                        typed: 1,
                        last: now,
                    }),
                };
                v.notice = None;
                return VoiceStep::Pass;
            }
        }
        if space && v.mode == VoiceMode::Tap && press {
            let ready = match v.phase {
                VoicePhase::Paused => self.cursor_after_words(),
                _ => self.draft.is_empty(),
            };
            if ready {
                return VoiceStep::Took(self.voice_start(Gesture::SpaceTap));
            }
        }
        let v = &mut self.voice;
        if press
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && key.code == KeyCode::Char('z')
            && !v.undo.is_empty()
        {
            self.voice_undo();
            return VoiceStep::Took(vec![]);
        }
        if press {
            if !space {
                v.warmup = None;
            }
            v.notice = None;
        }
        VoiceStep::Pass
    }

    fn voice_f2(&mut self, kind: KeyEventKind, now: Instant, releases: bool) -> Vec<VoiceOut> {
        let v = &mut self.voice;
        v.warmup = None;
        match kind {
            KeyEventKind::Repeat => vec![],
            KeyEventKind::Release => {
                let held = v
                    .f2_down
                    .take()
                    .is_some_and(|t| now.saturating_duration_since(t) >= F2_HOLD);
                if releases
                    && held
                    && v.gesture == Gesture::Toggle
                    && matches!(v.phase, VoicePhase::Arming | VoicePhase::Listening)
                {
                    v.gesture = Gesture::F2Hold;
                    self.voice_finish()
                } else {
                    vec![]
                }
            }
            KeyEventKind::Press => {
                // Without release events a held F2 arrives as fast presses: not new taps.
                let repeat = !releases
                    && v.last_f2
                        .is_some_and(|t| now.saturating_duration_since(t) < REPEAT_GAP);
                v.last_f2 = Some(now);
                if repeat {
                    return vec![];
                }
                match v.phase {
                    VoicePhase::Idle | VoicePhase::Paused | VoicePhase::Failed(_) => {
                        let out = self.voice_start(Gesture::Toggle);
                        self.voice.f2_down = Some(now);
                        out
                    }
                    VoicePhase::Arming => self.voice_cancel(),
                    VoicePhase::Listening => {
                        v.f2_down = None;
                        self.voice_finish()
                    }
                    VoicePhase::Finishing => vec![],
                }
            }
        }
    }

    /// A detected Space hold: the spaces typed during warmup come out, and listening starts.
    fn voice_hold(&mut self, typed: usize, now: Instant) -> Vec<VoiceOut> {
        let mut removed = 0;
        while removed < typed && self.draft.ends_with(' ') {
            self.draft.pop();
            removed += 1;
        }
        let out = self.voice_start(Gesture::SpaceHold);
        self.voice.removed = removed;
        self.voice.held = Some(now);
        out
    }

    fn voice_start(&mut self, gesture: Gesture) -> Vec<VoiceOut> {
        let v = &mut self.voice;
        v.back = if v.phase == VoicePhase::Paused {
            VoicePhase::Paused
        } else {
            v.spoken = Duration::ZERO;
            VoicePhase::Idle
        };
        v.phase = VoicePhase::Arming;
        v.gesture = gesture;
        v.live.clear();
        v.since = None;
        v.finishing = None;
        v.capped = false;
        v.send_at = None;
        v.queued.clear();
        v.removed = 0;
        v.notice = (!v.told_first).then(|| FIRST_USE.to_owned());
        v.told_first = true;
        vec![VoiceOut::Start]
    }

    /// The recorder could not start: say why, put back any spaces the hold took, and let
    /// Space type again.
    pub fn voice_start_failed(&mut self, line: String) {
        let v = &mut self.voice;
        v.phase = v.back.clone();
        for _ in 0..std::mem::take(&mut v.removed) {
            self.draft.push(' ');
        }
        let v = &mut self.voice;
        v.mode = VoiceMode::Off;
        if v.notice.as_deref() == Some(FIRST_USE) {
            v.told_first = false;
        }
        v.notice = Some(line);
    }

    fn voice_cancel(&mut self) -> Vec<VoiceOut> {
        let kept = std::mem::take(&mut self.voice.live);
        self.voice_insert(&kept);
        let v = &mut self.voice;
        v.phase = v.back.clone();
        v.since = None;
        v.notice = None;
        vec![VoiceOut::Cancel]
    }

    fn voice_finish(&mut self) -> Vec<VoiceOut> {
        let v = &mut self.voice;
        if let Some(s) = v.since.take() {
            v.spoken += v.now.saturating_duration_since(s);
        }
        v.phase = VoicePhase::Finishing;
        v.finishing = Some(v.now);
        vec![VoiceOut::Finish]
    }

    /// Typing or a paste while listening pauses first and is applied after the words.
    pub fn voice_paste(&mut self, text: &str) -> Option<Vec<VoiceOut>> {
        let v = &mut self.voice;
        if !v.recording() {
            return None;
        }
        v.queued.push_back(Queued::Paste(text.to_owned()));
        Some(match v.phase {
            VoicePhase::Finishing => vec![],
            _ => self.voice_finish(),
        })
    }

    pub fn voice_event(&mut self, event: SpeechEvent, now: Instant) -> Vec<VoiceOut> {
        self.voice.now = now;
        let v = &mut self.voice;
        if !v.recording() {
            return vec![];
        }
        match event {
            SpeechEvent::Recording(_) => {
                if v.phase == VoicePhase::Arming {
                    v.phase = VoicePhase::Listening;
                    v.since = Some(now);
                }
                vec![]
            }
            SpeechEvent::Preview(text) => {
                v.live = text.trim().to_owned();
                vec![]
            }
            SpeechEvent::Final(text) => {
                let unasked = v.phase != VoicePhase::Finishing;
                if unasked && v.piece() + Duration::from_secs(2) >= PIECE_CAP {
                    v.capped = true;
                }
                if let Some(s) = v.since.take() {
                    v.spoken += now.saturating_duration_since(s);
                }
                v.live.clear();
                let words = self.voice_insert(&text);
                if words > 0 && self.editor != InputMode::Composer {
                    // The composer closed while the words were finishing: bring it back
                    // with them rather than lose them.
                    self.editor = InputMode::Composer;
                }
                let send_at = self.voice.send_at.take();
                let out = self.voice_drain(send_at);
                let v = &mut self.voice;
                if out.iter().any(is_dispatch) {
                    v.phase = VoicePhase::Idle;
                    v.notice = None;
                } else {
                    v.phase = VoicePhase::Paused;
                    v.notice = Some(if v.capped && !v.told_cap {
                        v.told_cap = true;
                        CAP_FIRST.to_owned()
                    } else if v.capped {
                        "Paused at 2:00. F2 continues.".to_owned()
                    } else if unasked {
                        "The recorder stopped listening. F2 continues.".to_owned()
                    } else {
                        format!("Paused, {words} words inserted")
                    });
                }
                out
            }
            SpeechEvent::Error(message) => self.voice_fail(&message),
        }
    }

    /// The recorder failed or went away. The words heard so far stay; nothing is sent.
    pub fn voice_fail(&mut self, message: &str) -> Vec<VoiceOut> {
        if !self.voice.recording() {
            return vec![];
        }
        let v = &mut self.voice;
        if let Some(s) = v.since.take() {
            v.spoken += v.now.saturating_duration_since(s);
        }
        let kept = std::mem::take(&mut v.live);
        self.voice_insert(&kept);
        let (line, short) = if message.contains("Microphone access") {
            (MIC_OFF.to_owned(), "Microphone access is off".to_owned())
        } else {
            let line = message.trim().to_owned();
            let short = line.trim_end_matches('.').to_owned();
            (line, short)
        };
        self.voice.send_at = None;
        let out = self.voice_drain(None);
        let v = &mut self.voice;
        v.phase = VoicePhase::Failed(short);
        v.notice = Some(if v.mode == VoiceMode::Off {
            line
        } else {
            v.mode = VoiceMode::Off;
            format!("{line} Voice is off; F2 tries again.")
        });
        if self.editor != InputMode::Composer && !kept.trim().is_empty() {
            self.editor = InputMode::Composer;
        }
        out
    }

    /// Applies the keys that arrived while the words were finishing, in order. When Enter
    /// was among them, the prompt is sent after the keys typed before it.
    fn voice_drain(&mut self, send_at: Option<usize>) -> Vec<VoiceOut> {
        let mut out = Vec::new();
        let queued: Vec<_> = self.voice.queued.drain(..).collect();
        let count = queued.len();
        for (i, item) in queued.into_iter().enumerate() {
            if send_at == Some(i) {
                self.voice_send(&mut out);
            }
            match item {
                Queued::Paste(text) => self.paste_draft(&text),
                Queued::Key(KeyCode::Char('z'), m)
                    if m.contains(KeyModifiers::CONTROL) && !self.voice.undo.is_empty() =>
                {
                    self.voice_undo()
                }
                Queued::Key(code, m) => {
                    if let Some(action) = self.handle_modified_key(code, m)
                        && !matches!(action, TuiAction::Dispatch(_))
                    {
                        out.push(VoiceOut::Action(Box::new(action)));
                    }
                }
            }
        }
        if send_at.is_some_and(|at| at >= count) {
            self.voice_send(&mut out);
        }
        out
    }

    fn voice_send(&mut self, out: &mut Vec<VoiceOut>) {
        if out.iter().any(is_dispatch) {
            return;
        }
        let text = self.draft.trim();
        if !text.is_empty() && parse_command(text).is_none() {
            out.push(VoiceOut::Action(Box::new(TuiAction::Dispatch(
                text.to_owned(),
            ))));
        }
    }

    pub fn voice_tick(&mut self, now: Instant) -> Vec<VoiceOut> {
        self.voice.now = now;
        let mut out = Vec::new();
        if self.editor != InputMode::Composer {
            let v = &mut self.voice;
            v.notice = None;
            v.warmup = None;
            match v.phase {
                VoicePhase::Paused | VoicePhase::Failed(_) => v.phase = VoicePhase::Idle,
                VoicePhase::Arming | VoicePhase::Listening => out.extend(self.voice_finish()),
                _ => {}
            }
        }
        let v = &mut self.voice;
        if let Some(w) = v.warmup {
            let limit = if w.count >= 2 {
                REPEAT_GAP
            } else {
                FIRST_REPEAT_WAIT
            };
            if now.saturating_duration_since(w.last) > limit {
                v.warmup = None;
            }
        }
        let past = |t: Option<Instant>, d: Duration| {
            t.is_some_and(|t| now.saturating_duration_since(t) >= d)
        };
        match v.phase {
            VoicePhase::Arming | VoicePhase::Listening
                if v.gesture == Gesture::SpaceHold && !v.releases && past(v.held, HOLD_END_GAP) =>
            {
                out.extend(self.voice_finish())
            }
            VoicePhase::Listening if past(v.since, PIECE_CAP) => {
                v.capped = true;
                out.extend(self.voice_finish())
            }
            VoicePhase::Finishing if past(v.finishing, FINISH_WAIT) => {
                out.push(VoiceOut::Cancel);
                out.extend(self.voice_fail("The recorder did not return its words in time."));
            }
            _ => {}
        }
        out
    }

    /// Enter sent the draft: the recording, if one was paused, is over.
    pub fn voice_sent(&mut self) {
        let v = &mut self.voice;
        if matches!(v.phase, VoicePhase::Paused | VoicePhase::Failed(_)) {
            v.phase = VoicePhase::Idle;
        }
        v.notice = None;
    }

    pub(crate) fn voice_command(&mut self, command: Result<VoiceCommand, ()>) {
        let v = &mut self.voice;
        let Ok(command) = command else {
            v.notice = Some(USAGE.to_owned());
            return;
        };
        let target = match command {
            VoiceCommand::Toggle if v.mode == VoiceMode::Off => v.last_mode,
            VoiceCommand::Toggle => VoiceMode::Off,
            VoiceCommand::Set(mode) => mode,
        };
        self.draft.clear();
        if target != VoiceMode::Off
            && let Err(line) = &v.host
        {
            v.notice = Some(line.clone());
            v.mode = VoiceMode::Off;
            return;
        }
        v.mode = target;
        let line = match target {
            VoiceMode::Off => "Voice off. F2 dictates.",
            VoiceMode::Hold => {
                v.last_mode = target;
                "Voice on (hold). Hold Space to talk; F2 toggles."
            }
            VoiceMode::Tap => {
                v.last_mode = target;
                "Voice on (tap). Tap Space on an empty prompt to talk; F2 toggles."
            }
        };
        v.notice = Some(if target != VoiceMode::Off && !v.told_first {
            v.told_first = true;
            format!("{line} {FIRST_USE}")
        } else {
            line.to_owned()
        });
    }

    /// Inserts the words at the cursor (the end of the draft, which has no cursor yet) as
    /// one edit, with one space between words except in scripts written without spaces.
    fn voice_insert(&mut self, text: &str) -> usize {
        let words = text.trim();
        let Some(first) = words.chars().next() else {
            return 0;
        };
        let mut edit = String::new();
        if let Some(last) = self.draft.chars().last()
            && !last.is_whitespace()
            && !(spaceless(last) && spaceless(first))
            && !matches!(first, ',' | '.' | ';' | ':' | '!' | '?' | ')' | ']' | '}')
        {
            edit.push(' ');
        }
        edit.push_str(words);
        let start = self.draft.len();
        self.draft.push_str(&edit);
        let undo = &mut self.voice.undo;
        undo.push((start, edit));
        if undo.len() > UNDO_DEPTH {
            undo.remove(0);
        }
        words.split_whitespace().count()
    }

    fn voice_undo(&mut self) {
        let Some((start, edit)) = self.voice.undo.pop() else {
            return;
        };
        let end = start + edit.len();
        self.voice.notice = Some(if self.draft.get(start..end) == Some(edit.as_str()) {
            self.draft.replace_range(start..end, "");
            "Removed the dictated words.".to_owned()
        } else {
            "The dictated words were edited, so undo left them.".to_owned()
        });
    }

    fn cursor_after_words(&self) -> bool {
        self.voice.undo.last().is_some_and(|(start, edit)| {
            start + edit.len() == self.draft.len()
                && self.draft.get(*start..) == Some(edit.as_str())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GraphicsMode;
    use proptest::prelude::*;

    fn composer(mode: VoiceMode) -> TuiState {
        let mut state = TuiState::new(
            Default::default(),
            GraphicsMode::UnicodeTruecolor,
            String::new(),
            String::new(),
        );
        state.editor = InputMode::Composer;
        state.voice.mode = mode;
        state
    }

    fn ms(t0: Instant, ms: u64) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    fn ev(code: KeyCode, kind: KeyEventKind) -> KeyEvent {
        KeyEvent::new_with_kind(code, KeyModifiers::empty(), kind)
    }

    /// Feeds one key the way the run loop does and returns what was sent, if anything.
    fn feed(
        state: &mut TuiState,
        key: KeyEvent,
        now: Instant,
        releases: bool,
    ) -> (Vec<VoiceOut>, Option<TuiAction>) {
        match state.voice_key(key, now, releases) {
            VoiceStep::Took(outs) => (outs, None),
            VoiceStep::Pass if key.kind != KeyEventKind::Press => (vec![], None),
            VoiceStep::Pass
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && key.code == KeyCode::Char('c') =>
            {
                (vec![], None)
            }
            VoiceStep::Pass => {
                let action = state.handle_modified_key(key.code, key.modifiers);
                if matches!(action, Some(TuiAction::Dispatch(_))) {
                    state.voice_sent();
                }
                (vec![], action)
            }
        }
    }

    fn tap(
        state: &mut TuiState,
        code: KeyCode,
        now: Instant,
    ) -> (Vec<VoiceOut>, Option<TuiAction>) {
        feed(state, ev(code, KeyEventKind::Press), now, false)
    }

    fn type_text(state: &mut TuiState, text: &str, now: Instant) {
        for c in text.chars() {
            tap(state, KeyCode::Char(c), now);
        }
    }

    fn listen(state: &mut TuiState, now: Instant) {
        assert_eq!(tap(state, KeyCode::F(2), now).0, vec![VoiceOut::Start]);
        state.voice_event(SpeechEvent::Recording(String::new()), now);
        assert_eq!(state.voice.phase, VoicePhase::Listening);
    }

    fn sent(outs: &[VoiceOut]) -> Vec<String> {
        outs.iter()
            .filter_map(|o| match o {
                VoiceOut::Action(a) => match &**a {
                    TuiAction::Dispatch(text) => Some(text.clone()),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_command_takes_exactly_four_lines() {
        use VoiceCommand::*;
        assert_eq!(parse_command("/voice"), Some(Ok(Toggle)));
        assert_eq!(
            parse_command("  /voice   hold "),
            Some(Ok(Set(VoiceMode::Hold)))
        );
        assert_eq!(parse_command("/voice tap"), Some(Ok(Set(VoiceMode::Tap))));
        assert_eq!(parse_command("/voice off"), Some(Ok(Set(VoiceMode::Off))));
        assert_eq!(parse_command("/voice loud"), Some(Err(())));
        assert_eq!(parse_command("/voice hold now"), Some(Err(())));
        for other in ["/voices", "/compact", "voice", "/voice\nhold", "say /voice"] {
            assert_eq!(parse_command(other), None, "{other}");
        }
    }

    #[test]
    fn voice_text_never_reaches_a_session_and_other_slash_text_does() {
        let mut state = composer(VoiceMode::Off);
        for (line, mode) in [
            ("/voice", VoiceMode::Hold),
            ("/voice tap", VoiceMode::Tap),
            ("/voice", VoiceMode::Off),
            ("/voice hold", VoiceMode::Hold),
            ("/voice off", VoiceMode::Off),
            ("/voice", VoiceMode::Hold),
        ] {
            state.draft = line.into();
            assert_eq!(state.handle_key(KeyCode::Enter), None, "{line}");
            assert_eq!(state.voice.mode, mode, "{line}");
            assert!(state.draft.is_empty());
        }
        assert!(
            state
                .voice
                .notice
                .as_deref()
                .unwrap()
                .starts_with("Voice on (hold).")
        );
        state.draft = "/voice loud".into();
        assert_eq!(state.handle_key(KeyCode::Enter), None);
        assert_eq!(state.voice.notice.as_deref(), Some(USAGE));
        assert_eq!(state.draft, "/voice loud", "the person can fix the line");
        for line in ["/compact", "/voices", "/voice\nplease"] {
            state.draft = line.into();
            assert_eq!(
                state.handle_key(KeyCode::Enter),
                Some(TuiAction::Dispatch(line.into()))
            );
        }
    }

    #[test]
    fn the_first_use_line_comes_once_and_says_what_differs() {
        let mut state = composer(VoiceMode::Off);
        state.draft = "/voice".into();
        state.handle_key(KeyCode::Enter);
        let first = state.voice.notice.clone().unwrap();
        assert!(first.contains("on this Mac through the Vapor app"));
        assert!(first.contains("Escape pauses and keeps your words"));
        assert!(first.contains("Enter sends") && first.contains("until you quit"));
        state.draft = "/voice tap".into();
        state.handle_key(KeyCode::Enter);
        assert!(!state.voice.notice.clone().unwrap().contains(FIRST_USE));
        let mut f2 = composer(VoiceMode::Off);
        tap(&mut f2, KeyCode::F(2), Instant::now());
        assert_eq!(f2.voice.notice.as_deref(), Some(FIRST_USE));
    }

    #[test]
    fn hosts_without_the_app_get_one_line_and_voice_stays_off() {
        let all = HostFacts {
            ssh: false,
            macos: true,
            app: true,
            protocol_ok: true,
        };
        assert_eq!(availability(&all), Ok(()));
        assert_eq!(availability(&HostFacts { ssh: true, ..all }), Err(OVER_SSH));
        let linux_ssh = HostFacts {
            ssh: true,
            macos: false,
            app: false,
            protocol_ok: false,
        };
        assert_eq!(
            availability(&linux_ssh),
            Err(OVER_SSH),
            "SSH is checked first"
        );
        assert_eq!(
            availability(&HostFacts {
                macos: false,
                ..all
            }),
            Err(NOT_MAC)
        );
        assert_eq!(availability(&HostFacts { app: false, ..all }), Err(NO_APP));
        assert_eq!(
            availability(&HostFacts {
                protocol_ok: false,
                ..all
            }),
            Err(OLD_APP)
        );
        let mut state = composer(VoiceMode::Off);
        state.voice.host = Err(OVER_SSH.into());
        state.draft = "/voice hold".into();
        assert_eq!(state.handle_key(KeyCode::Enter), None);
        assert_eq!(state.voice.mode, VoiceMode::Off);
        assert_eq!(state.voice.notice.as_deref(), Some(OVER_SSH));
        tap(&mut state, KeyCode::Char(' '), Instant::now());
        assert_eq!(state.draft, " ");
        // A start that fails puts back the spaces a hold took.
        let t0 = Instant::now();
        let mut held = composer(VoiceMode::Hold);
        type_text(&mut held, "a", t0);
        feed(
            &mut held,
            ev(KeyCode::Char(' '), KeyEventKind::Press),
            t0,
            true,
        );
        let (outs, _) = feed(
            &mut held,
            ev(KeyCode::Char(' '), KeyEventKind::Repeat),
            ms(t0, 500),
            true,
        );
        assert_eq!(outs, vec![VoiceOut::Start]);
        assert_eq!(held.draft, "a");
        held.voice_start_failed(NO_APP.into());
        assert_eq!(held.draft, "a ");
        assert_eq!(held.voice.mode, VoiceMode::Off);
        assert_eq!(held.voice.phase, VoicePhase::Idle);
    }

    #[test]
    fn a_held_space_with_release_events_talks_and_a_tap_types() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Hold);
        type_text(&mut state, "fix", t0);
        let space = |kind| ev(KeyCode::Char(' '), kind);
        feed(&mut state, space(KeyEventKind::Press), t0, true);
        assert_eq!(state.draft, "fix ", "the first Space types a space");
        feed(&mut state, space(KeyEventKind::Release), ms(t0, 80), true);
        assert_eq!(state.draft, "fix ");
        assert_eq!(state.voice.phase, VoicePhase::Idle);
        feed(&mut state, space(KeyEventKind::Press), ms(t0, 500), true);
        assert_eq!(state.draft, "fix  ");
        let (outs, _) = feed(&mut state, space(KeyEventKind::Repeat), ms(t0, 900), true);
        assert_eq!(outs, vec![VoiceOut::Start]);
        assert_eq!(state.draft, "fix ", "the hold's space is removed");
        assert!(state.voice.warming());
        state.voice_event(SpeechEvent::Recording(String::new()), ms(t0, 950));
        feed(&mut state, space(KeyEventKind::Repeat), ms(t0, 990), true);
        assert!(
            state.voice_tick(ms(t0, 5_000)).is_empty(),
            "releases end a hold, not gaps"
        );
        let (outs, _) = feed(
            &mut state,
            space(KeyEventKind::Release),
            ms(t0, 5_000),
            true,
        );
        assert_eq!(outs, vec![VoiceOut::Finish]);
        assert!(
            state
                .voice_event(SpeechEvent::Final("the bug".into()), ms(t0, 5_100))
                .is_empty()
        );
        assert_eq!(state.draft, "fix the bug");
        assert_eq!(state.voice.phase, VoicePhase::Paused);
    }

    #[test]
    fn a_held_space_without_release_events_is_read_from_repeat_timing() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Hold);
        tap(&mut state, KeyCode::Char(' '), t0);
        assert_eq!(state.draft, " ", "a single tap types a space");
        assert!(state.voice_tick(ms(t0, 10_000)).is_empty());
        // Two repeats further apart than REPEAT_GAP are typing, not a hold.
        let t1 = ms(t0, 20_000);
        tap(&mut state, KeyCode::Char(' '), t1);
        tap(&mut state, KeyCode::Char(' '), ms(t1, 400));
        assert!(
            state.voice.warming(),
            "keep holding… after the first repeat"
        );
        let gap = REPEAT_GAP.as_millis() as u64;
        tap(&mut state, KeyCode::Char(' '), ms(t1, 400 + gap + 1));
        assert_eq!(state.draft, "    ");
        assert_eq!(state.voice.phase, VoicePhase::Idle);
        // System delay, then repeats within REPEAT_GAP: the typed spaces come out.
        let t2 = ms(t0, 40_000);
        state.draft = "go".into();
        tap(&mut state, KeyCode::Char(' '), t2);
        tap(&mut state, KeyCode::Char(' '), ms(t2, 500));
        assert_eq!(state.draft, "go  ");
        let (outs, _) = tap(&mut state, KeyCode::Char(' '), ms(t2, 500 + gap));
        assert_eq!(outs, vec![VoiceOut::Start]);
        assert_eq!(state.draft, "go");
        state.voice_event(SpeechEvent::Recording(String::new()), ms(t2, 600));
        for i in 1..=20 {
            tap(&mut state, KeyCode::Char(' '), ms(t2, 500 + gap + 30 * i));
        }
        assert_eq!(state.draft, "go", "repeats while holding type nothing");
        let last = 500 + gap + 600;
        let end = HOLD_END_GAP.as_millis() as u64;
        assert!(state.voice_tick(ms(t2, last + end - 1)).is_empty());
        assert_eq!(state.voice.deadline(), Some(ms(t2, last + end)));
        assert_eq!(state.voice_tick(ms(t2, last + end)), vec![VoiceOut::Finish]);
    }

    #[test]
    fn f2_taps_toggle_and_a_long_press_is_push_to_talk() {
        let t0 = Instant::now();
        let f2 = |kind| ev(KeyCode::F(2), kind);
        let mut state = composer(VoiceMode::Off);
        // Arming: a second press cancels the start.
        assert_eq!(
            feed(&mut state, f2(KeyEventKind::Press), t0, false).0,
            vec![VoiceOut::Start]
        );
        assert_eq!(state.voice.phase, VoicePhase::Arming);
        assert_eq!(
            feed(&mut state, f2(KeyEventKind::Press), ms(t0, 500), false).0,
            vec![VoiceOut::Cancel]
        );
        assert_eq!(state.voice.phase, VoicePhase::Idle);
        // A fast press after a press is the terminal's key repeat, not a tap.
        let t1 = ms(t0, 2_000);
        listen(&mut state, t1);
        assert!(
            feed(&mut state, f2(KeyEventKind::Press), ms(t1, 30), false)
                .0
                .is_empty()
        );
        assert_eq!(
            feed(&mut state, f2(KeyEventKind::Press), ms(t1, 900), false).0,
            vec![VoiceOut::Finish]
        );
        state.voice_event(SpeechEvent::Final("one".into()), ms(t1, 950));
        assert_eq!(state.voice.phase, VoicePhase::Paused);
        // Paused: a press resumes with a new piece; elapsed time carries on.
        assert_eq!(
            feed(&mut state, f2(KeyEventKind::Press), ms(t1, 2_000), false).0,
            vec![VoiceOut::Start]
        );
        assert_eq!(state.voice.elapsed(), Duration::from_millis(900));
        state.voice_event(SpeechEvent::Final("two".into()), ms(t1, 2_100));
        assert_eq!(state.draft, "one two");
        // With releases: a release before F2_HOLD keeps listening; at F2_HOLD it pauses.
        let hold = F2_HOLD.as_millis() as u64;
        for (held, outs) in [(hold - 1, vec![]), (hold, vec![VoiceOut::Finish])] {
            let mut state = composer(VoiceMode::Off);
            let t = ms(t0, 10_000);
            assert_eq!(
                feed(&mut state, f2(KeyEventKind::Press), t, true).0,
                vec![VoiceOut::Start]
            );
            state.voice_event(SpeechEvent::Recording(String::new()), ms(t, 100));
            assert_eq!(
                feed(&mut state, f2(KeyEventKind::Release), ms(t, held), true).0,
                outs
            );
        }
    }

    #[test]
    fn tap_mode_starts_on_an_empty_prompt_and_the_next_tap_pauses() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Tap);
        assert_eq!(
            tap(&mut state, KeyCode::Char(' '), t0).0,
            vec![VoiceOut::Start]
        );
        state.voice_event(SpeechEvent::Recording(String::new()), t0);
        assert_eq!(
            tap(&mut state, KeyCode::Char(' '), ms(t0, 3_000)).0,
            vec![VoiceOut::Finish]
        );
        state.voice_event(SpeechEvent::Final("hello".into()), ms(t0, 3_100));
        assert_eq!(state.draft, "hello", "Space never typed while it talked");
        // Right after the inserted words, Space talks again; elsewhere it types.
        assert_eq!(
            tap(&mut state, KeyCode::Char(' '), ms(t0, 4_000)).0,
            vec![VoiceOut::Start]
        );
        state.voice_event(SpeechEvent::Recording(String::new()), ms(t0, 4_000));
        tap(&mut state, KeyCode::Char(' '), ms(t0, 5_000));
        state.voice_event(SpeechEvent::Final("world".into()), ms(t0, 5_100));
        type_text(&mut state, "!", ms(t0, 6_000));
        tap(&mut state, KeyCode::Char(' '), ms(t0, 6_100));
        assert_eq!(state.draft, "hello world! ");
        assert_eq!(state.voice.phase, VoicePhase::Paused);
    }

    #[test]
    fn typing_escape_and_ctrl_c_pause_and_keep_the_words_in_order() {
        let t0 = Instant::now();
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        for stop in [
            ev(KeyCode::Esc, KeyEventKind::Press),
            ctrl_c,
            ev(KeyCode::Char('x'), KeyEventKind::Press),
        ] {
            let mut state = composer(VoiceMode::Hold);
            type_text(&mut state, "Run", t0);
            listen(&mut state, t0);
            state.voice_event(SpeechEvent::Preview("the tes".into()), t0);
            assert_eq!(
                feed(&mut state, stop, ms(t0, 100), false).0,
                vec![VoiceOut::Finish]
            );
            // Keys while the words finish are kept and applied after them.
            type_text(&mut state, "ok", ms(t0, 150));
            feed(
                &mut state,
                ev(KeyCode::Esc, KeyEventKind::Press),
                ms(t0, 160),
                false,
            );
            assert_eq!(state.draft, "Run");
            assert_eq!(
                state.editor,
                InputMode::Composer,
                "Escape does not close the composer"
            );
            assert!(!state.should_quit);
            state.voice_event(SpeechEvent::Final("the tests".into()), ms(t0, 200));
            let typed = if stop.code == KeyCode::Char('x') {
                "x"
            } else {
                ""
            };
            assert_eq!(state.draft, format!("Run the tests{typed}ok"));
        }
    }

    #[test]
    fn enter_while_listening_sends_once_the_words_are_in() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Off);
        type_text(&mut state, "Please", t0);
        listen(&mut state, t0);
        type_text(&mut state, ",", ms(t0, 10));
        let (outs, action) = tap(&mut state, KeyCode::Enter, ms(t0, 20));
        assert!(sent(&outs).is_empty() && action.is_none());
        assert_eq!(state.voice.phase, VoicePhase::Finishing);
        type_text(&mut state, "late", ms(t0, 30));
        let outs = state.voice_event(SpeechEvent::Final("ship it".into()), ms(t0, 40));
        assert_eq!(sent(&outs), vec!["Please ship it,".to_owned()]);
        // A recorder that fails after Enter sends nothing.
        let mut state = composer(VoiceMode::Off);
        listen(&mut state, t0);
        state.voice_event(SpeechEvent::Preview("half".into()), t0);
        tap(&mut state, KeyCode::Enter, ms(t0, 20));
        let outs = state.voice_event(SpeechEvent::Error("Recognition failed.".into()), ms(t0, 40));
        assert!(sent(&outs).is_empty());
        assert_eq!(state.draft, "half");
        assert_eq!(
            state.voice.phase,
            VoicePhase::Failed("Recognition failed".into())
        );
    }

    #[test]
    fn one_undo_removes_one_insertion_and_spacing_follows_the_script() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Off);
        type_text(&mut state, "看", t0);
        listen(&mut state, t0);
        tap(&mut state, KeyCode::F(2), ms(t0, 500));
        state.voice_event(SpeechEvent::Final("这个".into()), ms(t0, 600));
        assert_eq!(
            state.draft, "看这个",
            "no space in a script written without spaces"
        );
        listen(&mut state, ms(t0, 1_000));
        tap(&mut state, KeyCode::F(2), ms(t0, 1_500));
        state.voice_event(SpeechEvent::Final(" please ".into()), ms(t0, 1_600));
        assert_eq!(state.draft, "看这个 please");
        type_text(&mut state, "!", ms(t0, 1_700));
        let undo = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL);
        feed(&mut state, undo, ms(t0, 1_800), false);
        assert_eq!(
            state.draft, "看这个!",
            "only the words go; later typing stays"
        );
        feed(&mut state, undo, ms(t0, 1_900), false);
        assert_eq!(state.draft, "看!");
        assert_eq!(
            state.voice_key(undo, ms(t0, 2_000), false),
            VoiceStep::Pass,
            "with nothing to undo Ctrl-Z is the composer's as before"
        );
    }

    #[test]
    fn the_recorder_cap_pauses_inserts_and_says_why_once() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Off);
        listen(&mut state, t0);
        let cap = PIECE_CAP.as_millis() as u64;
        assert!(state.voice_tick(ms(t0, cap - 1)).is_empty());
        assert_eq!(state.voice_tick(ms(t0, cap)), vec![VoiceOut::Finish]);
        state.voice_event(SpeechEvent::Final("long".into()), ms(t0, cap + 100));
        assert_eq!(state.voice.notice.as_deref(), Some(CAP_FIRST));
        assert_eq!(state.voice.phase, VoicePhase::Paused);
        // The helper's own stop at two minutes reads the same, said briefly the second time.
        let t1 = ms(t0, cap + 1_000);
        listen(&mut state, t1);
        state.voice_event(SpeechEvent::Final("more".into()), ms(t1, cap - 500));
        assert_eq!(
            state.voice.notice.as_deref(),
            Some("Paused at 2:00. F2 continues.")
        );
        assert_eq!(state.draft, "long more");
    }

    #[test]
    fn with_voice_off_space_and_typing_pass_through_unchanged() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Off);
        for (i, code) in [
            KeyCode::Char(' '),
            KeyCode::Char(' '),
            KeyCode::Char(' '),
            KeyCode::Char('a'),
            KeyCode::Backspace,
            KeyCode::Enter,
            KeyCode::Esc,
        ]
        .into_iter()
        .enumerate()
        {
            for kind in [
                KeyEventKind::Press,
                KeyEventKind::Repeat,
                KeyEventKind::Release,
            ] {
                for releases in [false, true] {
                    let before = state.clone();
                    assert_eq!(
                        state.voice_key(ev(code, kind), ms(t0, 10 * i as u64), releases),
                        VoiceStep::Pass
                    );
                    assert_eq!(state.draft, before.draft);
                    assert_eq!(state.voice.phase, VoicePhase::Idle);
                }
            }
        }
        assert_eq!(crate::workspace::voice_row(&state, 72), None);
        // Outside the composer no key is voice's, so nothing reaches a session's own voice.
        let mut outside = composer(VoiceMode::Hold);
        outside.editor = InputMode::Normal;
        for code in [KeyCode::F(2), KeyCode::Char(' '), KeyCode::Esc] {
            for kind in [
                KeyEventKind::Press,
                KeyEventKind::Repeat,
                KeyEventKind::Release,
            ] {
                assert_eq!(outside.voice_key(ev(code, kind), t0, true), VoiceStep::Pass);
            }
        }
    }

    #[derive(Debug, Clone)]
    enum Step {
        Key(u8, u8, bool),
        Heard(u8),
        Wait(u16),
        StartFails,
    }

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            6 => (0u8..10, 0u8..3, any::<bool>()).prop_map(|(k, kind, r)| Step::Key(k, kind, r)),
            3 => (0u8..5).prop_map(Step::Heard),
            2 => (0u16..3_000).prop_map(Step::Wait),
            1 => Just(Step::StartFails),
        ]
    }

    fn key_of(k: u8) -> KeyEvent {
        let (code, mods) = match k {
            0 | 1 => (KeyCode::Char(' '), KeyModifiers::empty()),
            2 => (KeyCode::Char('a'), KeyModifiers::empty()),
            3 => (KeyCode::Backspace, KeyModifiers::empty()),
            4 => (KeyCode::Enter, KeyModifiers::empty()),
            5 => (KeyCode::Esc, KeyModifiers::empty()),
            6 => (KeyCode::Char('c'), KeyModifiers::CONTROL),
            7 => (KeyCode::Char('z'), KeyModifiers::CONTROL),
            _ => (KeyCode::F(2), KeyModifiers::empty()),
        };
        KeyEvent::new(code, mods)
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(192))]

        /// spec: no voice gesture sends a prompt; only Enter does.
        #[test]
        fn no_input_sequence_sends_the_prompt_without_enter(
            mode in prop_oneof![Just(VoiceMode::Off), Just(VoiceMode::Hold), Just(VoiceMode::Tap)],
            steps in prop::collection::vec(step(), 0..60),
        ) {
            let t0 = Instant::now();
            let mut now = t0;
            let mut state = composer(mode);
            let mut running = false;
            let mut heard = 0u32;
            let mut enters = 0usize;
            for step in steps {
                let mut outs = Vec::new();
                let mut action = None;
                match step {
                    Step::Key(k, kind, releases) => {
                        let mut key = key_of(k);
                        key.kind = [KeyEventKind::Press, KeyEventKind::Repeat, KeyEventKind::Release][kind as usize];
                        if key.code == KeyCode::Enter && key.kind == KeyEventKind::Press {
                            enters += 1;
                        }
                        now += Duration::from_millis(40);
                        (outs, action) = feed(&mut state, key, now, releases);
                        if state.editor != InputMode::Composer {
                            state.editor = InputMode::Composer;
                        }
                    }
                    Step::Heard(kind) if running => {
                        heard += 1;
                        let event = match kind {
                            0 => SpeechEvent::Recording(String::new()),
                            1 | 2 => SpeechEvent::Preview(format!("p{heard}")),
                            3 => SpeechEvent::Final(format!("w{heard}")),
                            _ => SpeechEvent::Error("Recognition failed.".into()),
                        };
                        if matches!(event, SpeechEvent::Final(_) | SpeechEvent::Error(_)) {
                            running = false;
                        }
                        outs = state.voice_event(event, now);
                    }
                    Step::Heard(_) => {}
                    Step::Wait(gap) => {
                        now += Duration::from_millis(u64::from(gap));
                        outs = state.voice_tick(now);
                    }
                    Step::StartFails => {}
                }
                for out in &outs {
                    match out {
                        VoiceOut::Start if matches!(step, Step::StartFails) => {}
                        VoiceOut::Start => running = true,
                        VoiceOut::Cancel => running = false,
                        _ => {}
                    }
                }
                if outs.contains(&VoiceOut::Start) && heard % 5 == 4 {
                    running = false;
                    state.voice_start_failed(NO_APP.into());
                }
                let sends = sent(&outs).len() + usize::from(matches!(action, Some(TuiAction::Dispatch(_))));
                if sends > 0 {
                    prop_assert!(enters > 0, "sent without Enter: {:?}", state.voice.phase);
                    enters = 0;
                }
                prop_assert!(sends <= 1);
            }
        }

        /// spec: a pause inserts exactly the helper's words, once, as one undo step, and keys
        /// that arrived while they finished follow them in order.
        #[test]
        fn pause_inserts_the_helpers_words_once_as_one_undo_step(
            prefix in "[abc ]{0,12}",
            words in prop::collection::vec("zq[0-9]{1,3}", 1..6),
            mode in prop_oneof![Just(VoiceMode::Off), Just(VoiceMode::Hold), Just(VoiceMode::Tap)],
            pause in 0u8..4,
            typed in "[abc]{0,4}",
        ) {
            let t0 = Instant::now();
            let mut state = composer(VoiceMode::Off);
            type_text(&mut state, &prefix, t0);
            state.voice.mode = mode;
            let before = state.draft.clone();
            listen(&mut state, ms(t0, 5_000));
            state.voice_event(SpeechEvent::Preview("zqpartial".into()), ms(t0, 5_100));
            let stop = match pause {
                0 => ev(KeyCode::F(2), KeyEventKind::Press),
                1 => ev(KeyCode::Esc, KeyEventKind::Press),
                2 => KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                _ => ev(KeyCode::Char('b'), KeyEventKind::Press),
            };
            feed(&mut state, stop, ms(t0, 6_000), false);
            type_text(&mut state, &typed, ms(t0, 6_100));
            prop_assert_eq!(&state.draft, &before);
            let spoken = words.join(" ");
            state.voice_event(SpeechEvent::Final(spoken.clone()), ms(t0, 6_200));
            let gap = if before.is_empty() || before.ends_with(' ') { "" } else { " " };
            let after = if pause == 3 { format!("b{typed}") } else { typed.clone() };
            prop_assert_eq!(&state.draft, &format!("{before}{gap}{spoken}{after}"));
            prop_assert_eq!(state.draft.matches(&spoken).count(), 1);
            prop_assert!(!state.draft.contains("zqpartial"));
            feed(&mut state, KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL), ms(t0, 7_000), false);
            prop_assert_eq!(state.draft, format!("{before}{after}"));
        }
    }
}
