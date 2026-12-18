// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Voice in the terminal composer.
//!
//! `/voice [hold|tap|off]` chooses how Space talks, and F2 always toggles listening. Words
//! from the recorder go into the prompt when listening pauses, as one edit that one undo
//! removes. No gesture sends the prompt: only Enter does, and Enter while listening sends
//! after the words are in. Typing, Escape, and Ctrl-C pause and keep the words. A person's
//! typed characters are never lost: spaces a Space hold took come back when it hears
//! nothing. Everything here is pure: keys, recorder events, and the clock arrive as values,
//! and requests for the recorder leave as [`VoiceOut`]. The run loop owns the helper.

use crate::{TuiAction, TuiState, dictation::SpeechEvent};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use vapor_app_core::InputMode;

/// Without key-release events, a hold is a run of this many Space presses at a steady rate.
pub const HOLD_RUN: usize = 4;
/// The fastest key repeat a hold is read from; gaps below it are a burst, not a key repeat.
pub const REPEAT_MIN: Duration = Duration::from_millis(20);
/// The slowest key repeat a hold is read from.
pub const REPEAT_MAX: Duration = Duration::from_millis(600);
/// Gaps of a key repeat agree within this share of the longest gap; typing does not.
pub const REPEAT_SPREAD_PERCENT: u32 = 20;
/// The longest system delay before the first repeat, so the press that began a hold counts.
pub const FIRST_REPEAT_WAIT: Duration = Duration::from_millis(2_000);
/// A key repeat begins with the system's delay, which even, quick tapping never has: the gap
/// before the steady run must be at least this, and at least
/// [`LEAD_RATIO_PERCENT`] of the repeat interval.
pub const LEAD_MIN: Duration = Duration::from_millis(150);
pub const LEAD_RATIO_PERCENT: u32 = 150;
/// The most that time the loop spent blocked can extend one Space hold.
pub const STALL_CREDIT: Duration = Duration::from_secs(1);
/// Without key-release events, a hold ends after no repeat for this long, or for twice the
/// key-repeat interval if that is longer.
pub const HOLD_END_GAP: Duration = Duration::from_millis(250);
/// After this many Space presses in a row with no steady rate, Space says once that F2 works.
pub const HINT_RUN: usize = 8;
/// Where the terminal reports releases, F2 held this long or longer is push-to-talk.
pub const F2_HOLD: Duration = Duration::from_millis(350);
/// Without release events, F2 presses this close together are the key's own repeat.
pub const F2_REPEAT_GAP: Duration = Duration::from_millis(150);
/// A recorder that has not started listening this long after it was asked is given up. The
/// first time, macOS asks whether the terminal may use the microphone, and the helper says
/// nothing while that dialog is up, so the wait leaves time to answer it.
pub const ARMING_WAIT: Duration = Duration::from_secs(60);
/// After this long in Starting…, the row says it is probably waiting for that dialog.
pub const PERMISSION_HINT_AFTER: Duration = Duration::from_secs(10);
/// The recorder stops each piece after two minutes.
pub const PIECE_CAP: Duration = Duration::from_secs(120);
/// A recorder that has not returned its words this long after a pause is given up.
pub const FINISH_WAIT: Duration = Duration::from_secs(10);
/// After this much speech in one piece, the newest words show as a one-line caption.
pub const CAPTION_AFTER: Duration = Duration::from_secs(60);
/// The most dictated text one prompt holds, the same as one paste.
pub const DICTATION_CAP: usize = 64 * 1024;
const UNDO_DEPTH: usize = 32;

pub const USAGE: &str = "Usage: /voice [hold|tap|off]";
pub const FIRST_USE: &str = "Speech becomes text on this Mac through the Vapor app. Escape pauses and keeps your words. A dictated draft stays when the prompt closes. Ctrl-U clears it. Enter sends. /voice lasts until you quit.";
pub const OVER_SSH: &str =
    "Voice is not available over SSH: the microphone is on the other computer.";
pub const NOT_MAC: &str = "Voice needs Vapor for Mac. This computer has no speech recognition yet.";
pub const NO_APP: &str = "Voice needs Vapor for Mac. Install it to dictate here.";
pub const OLD_APP: &str = "Update Vapor for Mac to dictate here.";
pub const NO_HOLD: &str =
    "Holding Space is not recognized in this terminal: press F2, or type /voice tap.";
pub const CUT: &str = "Dictation stops at 64 KiB in one prompt; the rest was not inserted.";
pub const CLEARED: &str = "Cleared the prompt.";
pub const LATE_KEYS: &str = "Here is what you typed after the last Enter.";
const NO_START: &str = "The recorder did not start listening within a minute.";
const NO_FINISH: &str = "The recorder did not return its words in time.";
const CAP_FIRST: &str =
    "Paused at 2:00: the recorder takes two minutes at a time. F2 continues with a new piece.";

/// The line for a recorder that has no microphone access. On this path macOS asks about the
/// terminal application, so it is named when the environment says which one it is.
pub fn mic_off(terminal: Option<&str>) -> String {
    format!(
        "Microphone access is off. Turn it on for {} in System Settings, Privacy & Security, Microphone.",
        terminal.unwrap_or("your terminal app")
    )
}

/// The terminal application's name from `TERM_PROGRAM`, for the ones known by name.
pub fn terminal_app(term_program: &str) -> Option<&'static str> {
    Some(match term_program {
        "Apple_Terminal" => "Terminal",
        "iTerm.app" => "iTerm2",
        "WezTerm" => "WezTerm",
        "ghostty" => "Ghostty",
        "vscode" => "Visual Studio Code",
        "WarpTerminal" => "Warp",
        "Hyper" => "Hyper",
        "Tabby" => "Tabby",
        _ => return None,
    })
}

/// The recorder's text is untrusted: escape sequences and control characters never reach
/// the prompt or the screen. Line breaks and tabs become spaces.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI: parameters and intermediates, then one final byte.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC, DCS, SOS, PM, APC: up to BEL or ST.
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\n' | '\r' | '\t' => out.push(' '),
            c if c.is_control() => {}
            // Bidirectional embedding, override, and isolate controls could reorder what the
            // screen shows; ordinary right-to-left text and the plain marks stay.
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            c => out.push(c),
        }
    }
    out
}

/// What the host offers. The run loop reads these; tests inject them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostFacts {
    pub app: bool,
    pub protocol_ok: bool,
    pub ssh: bool,
    pub macos: bool,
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
    Failed(String),
    Idle,
    Paused,
    Arming,
    Finishing,
    Listening,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    SpaceHold,
    F2Hold,
    SpaceTap,
    Toggle,
}

/// A request for the recorder, or an action for the run loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceOut {
    Finish,
    Start,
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

/// Consecutive Space presses with nothing typed between them, on a terminal without
/// release events. `base` is the draft's length before the first of them.
#[derive(Debug, Clone)]
struct Run {
    times: Vec<Instant>,
    base: usize,
}

const RUN_KEEP: usize = 16;

/// Whether these gaps are a key repeat: each within the repeat range, and all within
/// [`REPEAT_SPREAD_PERCENT`] of the longest.
fn steady(gaps: &[Duration]) -> bool {
    let (Some(min), Some(max)) = (gaps.iter().min(), gaps.iter().max()) else {
        return false;
    };
    *min >= REPEAT_MIN
        && *max <= REPEAT_MAX
        && (max.as_micros() - min.as_micros()) * 100
            <= u128::from(REPEAT_SPREAD_PERCENT) * max.as_micros()
}

/// Whether `gap` is a system first-repeat delay before steady repeats at these gaps.
fn lead(gap: Duration, repeats: &[Duration]) -> bool {
    let interval = repeats.iter().max().copied().unwrap_or_default();
    gap >= LEAD_MIN.max(interval * LEAD_RATIO_PERCENT / 100) && gap <= FIRST_REPEAT_WAIT
}

impl Run {
    fn gaps(&self) -> Vec<Duration> {
        self.times
            .windows(2)
            .map(|w| w[1].saturating_duration_since(w[0]))
            .collect()
    }

    /// Two steady gaps in a row, the last one recent: a repeat has begun, so "keep
    /// holding…" may show.
    fn warming(&self, now: Instant) -> bool {
        let gaps = self.gaps();
        gaps.len() >= 3
            && steady(&gaps[gaps.len() - 2..])
            && lead(gaps[gaps.len() - 3], &gaps[gaps.len() - 2..])
            && self
                .times
                .last()
                .is_some_and(|t| now.saturating_duration_since(*t) <= REPEAT_MAX)
    }

    /// When the last [`HOLD_RUN`] presses are a key repeat that began with the system's
    /// first-repeat delay, the index of the press that began the hold (the one before the
    /// delay) and the repeat interval. Earlier presses were typing. Evenly spaced taps and
    /// macros have no such delay and stay typing.
    fn hold_start(&self) -> Option<(usize, Duration)> {
        let gaps = self.gaps();
        let need = HOLD_RUN - 1;
        if gaps.len() <= need || !steady(&gaps[gaps.len() - need..]) {
            return None;
        }
        let window = &gaps[gaps.len() - need..];
        let first = gaps.len() - need;
        lead(gaps[first - 1], window)
            .then(|| (first - 1, window.iter().max().copied().unwrap_or_default()))
    }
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
    run: Option<Run>,
    /// Release terminals: the Space press that may become a hold.
    pressed: bool,
    held: Option<Instant>,
    interval: Duration,
    removed: usize,
    stall_credit: Duration,
    since: Option<Instant>,
    armed_at: Option<Instant>,
    spoken: Duration,
    finishing: Option<Instant>,
    capped: bool,
    send_at: Option<usize>,
    queued: VecDeque<Queued>,
    /// Words heard since the last insertion; drawn dimmed, never part of the draft.
    pub live: String,
    undo: Vec<(usize, String)>,
    dictated: bool,
    /// Bytes of dictated text in the draft, held to [`DICTATION_CAP`].
    dictated_bytes: usize,
    cut: bool,
    /// A draft the composer closed with, restored when it opens again.
    kept: Option<(String, bool)>,
    pub now: Instant,
    told_first: bool,
    told_cap: bool,
    told_hold: bool,
    /// One line for the composer's status row.
    pub notice: Option<String>,
    /// Whether voice can work here, refreshed by the run loop before `/voice` is read.
    pub host: Result<(), String>,
    /// The terminal application, named in the microphone line when known.
    pub terminal_app: Option<String>,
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
            run: None,
            pressed: false,
            held: None,
            interval: Duration::ZERO,
            removed: 0,
            stall_credit: Duration::ZERO,
            since: None,
            armed_at: None,
            spoken: Duration::ZERO,
            finishing: None,
            capped: false,
            send_at: None,
            queued: VecDeque::new(),
            live: String::new(),
            undo: Vec::new(),
            dictated: false,
            dictated_bytes: 0,
            cut: false,
            kept: None,
            now: Instant::now(),
            told_first: false,
            told_cap: false,
            told_hold: false,
            notice: None,
            host: Ok(()),
            terminal_app: None,
        }
    }
}

impl Voice {
    pub(crate) fn has_kept_draft(&self) -> bool {
        self.kept.is_some()
    }

    pub fn recording(&self) -> bool {
        matches!(
            self.phase,
            VoicePhase::Arming | VoicePhase::Listening | VoicePhase::Finishing
        )
    }

    /// "keep holding…": a steady run of Space repeats has begun but is not yet a hold.
    pub fn warming(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.warming(self.now))
            || (self.phase == VoicePhase::Arming && self.gesture == Gesture::SpaceHold)
    }

    /// Starting… has lasted long enough that it is probably waiting for the system's
    /// microphone permission dialog.
    pub fn arming_long(&self) -> bool {
        self.phase == VoicePhase::Arming
            && self
                .armed_at
                .is_some_and(|a| self.now.saturating_duration_since(a) >= PERMISSION_HINT_AFTER)
    }

    /// Forgets an Enter that waited for the words: at shutdown they go in, never out.
    pub fn unarm_send(&mut self) {
        self.send_at = None;
    }

    /// Whether Enter was pressed while the words were finishing, so they send on arrival.
    pub fn send_armed(&self) -> bool {
        self.send_at.is_some()
    }

    /// Speech time: it runs while listening and stops while paused.
    pub fn elapsed(&self) -> Duration {
        self.spoken + self.piece()
    }

    /// Speech in the current piece, which decides when live words become a caption.
    pub fn piece(&self) -> Duration {
        self.since
            .map_or(Duration::ZERO, |s| self.now.saturating_duration_since(s))
    }

    fn hold_gap(&self) -> Duration {
        HOLD_END_GAP.max(self.interval * 2)
    }

    fn hold_watched(&self) -> bool {
        self.gesture == Gesture::SpaceHold
            && !self.releases
            && matches!(self.phase, VoicePhase::Arming | VoicePhase::Listening)
    }

    /// The next moment a tick has work to do, so the loop can wake for it.
    pub fn deadline(&self) -> Option<Instant> {
        let warm = self
            .run
            .as_ref()
            .and_then(|r| r.times.last())
            .map(|t| *t + REPEAT_MAX);
        let hold = self
            .hold_watched()
            .then_some(self.held)
            .flatten()
            .map(|h| h + self.hold_gap());
        let arming = (self.phase == VoicePhase::Arming)
            .then_some(self.armed_at)
            .flatten()
            .map(|a| {
                if self.now.saturating_duration_since(a) < PERMISSION_HINT_AFTER {
                    a + PERMISSION_HINT_AFTER
                } else {
                    a + ARMING_WAIT
                }
            });
        let cap = (self.phase == VoicePhase::Listening)
            .then_some(self.since)
            .flatten()
            .map(|s| s + PIECE_CAP);
        let finish = (self.phase == VoicePhase::Finishing)
            .then_some(self.finishing)
            .flatten()
            .map(|f| f + FINISH_WAIT);
        [warm, hold, arming, cap, finish]
            .into_iter()
            .flatten()
            .min()
    }
}

/// Scripts written without spaces between words.
fn spaceless(c: char) -> bool {
    matches!(c as u32,
        0x0E00..=0x0EFF | 0x1000..=0x109F | 0x1780..=0x17FF | 0x3000..=0x30FF | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF)
}

fn is_clear(code: KeyCode, mods: KeyModifiers) -> bool {
    code == KeyCode::Char('u') && mods.contains(KeyModifiers::CONTROL)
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
        if self.editor != InputMode::Composer || self.reviewing_mission() {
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
                        v.stall_credit = Duration::ZERO;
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
                v.run = None;
                match key.kind {
                    KeyEventKind::Press => {
                        v.notice = None;
                        v.pressed = true;
                        return VoiceStep::Pass;
                    }
                    KeyEventKind::Repeat => {
                        return if std::mem::take(&mut v.pressed) {
                            VoiceStep::Took(self.voice_hold(1, 0, Duration::ZERO, now))
                        } else {
                            VoiceStep::Pass
                        };
                    }
                    KeyEventKind::Release => {
                        v.pressed = false;
                        return VoiceStep::Pass;
                    }
                }
            } else if press {
                // The first repeat can itself be evidence of release support.
                v.pressed = true;
                return self.voice_space_press(now);
            }
        }
        if space && v.mode == VoiceMode::Tap && press && self.draft.is_empty() {
            return VoiceStep::Took(self.voice_start(Gesture::SpaceTap));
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
        if press && is_clear(key.code, key.modifiers) {
            self.voice_clear();
            return VoiceStep::Took(vec![]);
        }
        if press {
            if !space {
                v.run = None;
                v.pressed = false;
            }
            v.notice = None;
        }
        VoiceStep::Pass
    }

    /// A Space press where the terminal reports no releases. A steady run of presses is the
    /// key's own repeat, so a hold; anything irregular is typing and types.
    fn voice_space_press(&mut self, now: Instant) -> VoiceStep {
        self.composer.sync(&self.draft);
        let len = self.composer.cursor();
        let v = &mut self.voice;
        let run = match v.run.take() {
            Some(mut run)
                if run.base + run.times.len() == len
                    && run.times.last().is_some_and(|t| {
                        now.saturating_duration_since(*t) <= FIRST_REPEAT_WAIT
                    }) =>
            {
                run.times.push(now);
                run
            }
            _ => Run {
                times: vec![now],
                base: len,
            },
        };
        let all_spaces = self
            .draft
            .get(run.base..len)
            .is_some_and(|tail| tail.bytes().all(|b| b == b' '));
        if all_spaces && let Some((first, interval)) = run.hold_start() {
            // Presses before `first` were typing; this press is consumed.
            let typed = run.times.len() - 1 - first;
            // The press that completed the run typed nothing, but it is the gesture's too.
            return VoiceStep::Took(self.voice_hold(typed, 1, interval, now));
        }
        let v = &mut self.voice;
        if run.times.len() >= HINT_RUN && !v.told_hold {
            v.told_hold = true;
            v.notice = Some(NO_HOLD.to_owned());
        } else {
            v.notice = None;
        }
        let mut run = run;
        if run.times.len() > RUN_KEEP {
            // Keep the base pointing at the first kept press's space.
            let drop = run.times.len() - RUN_KEEP;
            run.times.drain(..drop);
            run.base += drop;
        }
        v.run = Some(run);
        VoiceStep::Pass
    }

    fn voice_f2(&mut self, kind: KeyEventKind, now: Instant, releases: bool) -> Vec<VoiceOut> {
        let v = &mut self.voice;
        v.run = None;
        v.pressed = false;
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
                        .is_some_and(|t| now.saturating_duration_since(t) < F2_REPEAT_GAP);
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

    /// A detected Space hold: the spaces this gesture typed come out, and listening starts.
    /// `consumed` counts presses of this gesture that never typed; a hold that hears nothing
    /// puts back a space for each of them as well.
    fn voice_hold(
        &mut self,
        typed: usize,
        consumed: usize,
        interval: Duration,
        now: Instant,
    ) -> Vec<VoiceOut> {
        let mut removed = 0;
        self.composer.sync(&self.draft);
        let end = self.composer.cursor();
        while removed < typed && removed < end && self.draft.as_bytes()[end - removed - 1] == b' ' {
            removed += 1;
        }
        if removed > 0 {
            self.composer
                .remove_range(&mut self.draft, end - removed..end);
        }
        let out = self.voice_start(Gesture::SpaceHold);
        let v = &mut self.voice;
        v.removed = removed + consumed;
        v.held = Some(now);
        v.stall_credit = Duration::ZERO;
        v.interval = interval;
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
        v.run = None;
        v.pressed = false;
        v.live.clear();
        v.since = None;
        v.armed_at = Some(v.now);
        v.finishing = None;
        v.capped = false;
        v.send_at = None;
        v.queued.clear();
        v.removed = 0;
        v.interval = Duration::ZERO;
        v.notice = (!v.told_first).then(|| FIRST_USE.to_owned());
        v.told_first = true;
        vec![VoiceOut::Start]
    }

    /// Puts back the spaces a Space hold took when the hold heard nothing.
    fn voice_restore_spaces(&mut self, words: usize) {
        let removed = std::mem::take(&mut self.voice.removed);
        if words == 0 && removed != 0 {
            self.composer.insert(
                &mut self.draft,
                &" ".repeat(removed.min(crate::compose::MAX_BODY_BYTES)),
            );
        }
    }

    /// The recorder could not start: say why, put back any spaces the hold took, and let
    /// Space type again.
    pub fn voice_start_failed(&mut self, line: String) {
        let v = &mut self.voice;
        v.phase = v.back.clone();
        self.voice_restore_spaces(0);
        let v = &mut self.voice;
        v.mode = VoiceMode::Off;
        if v.notice.as_deref() == Some(FIRST_USE) {
            v.told_first = false;
        }
        v.notice = Some(line);
    }

    fn voice_cancel(&mut self) -> Vec<VoiceOut> {
        let kept = std::mem::take(&mut self.voice.live);
        let words = self.voice_insert(&kept);
        self.voice_restore_spaces(words);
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

    /// A paste while listening pauses first and is applied after the words. A paste never
    /// counts toward a Space hold.
    pub fn voice_paste(&mut self, text: &str) -> Option<Vec<VoiceOut>> {
        let v = &mut self.voice;
        v.run = None;
        v.pressed = false;
        if !v.recording() {
            return None;
        }
        v.queued.push_back(Queued::Paste(text.to_owned()));
        Some(match v.phase {
            VoicePhase::Finishing => vec![],
            _ => self.voice_finish(),
        })
    }

    /// The loop was blocked for `stalled`: a Space hold's end is measured in time the loop
    /// could read input, so a busy loop never reads as a released key. The credit is
    /// bounded by [`STALL_CREDIT`] after the last repeat, so a stall never keeps the
    /// microphone open long after the key was let go.
    pub fn voice_stall(&mut self, stalled: Duration) {
        let v = &mut self.voice;
        if v.hold_watched()
            && let Some(held) = v.held.as_mut()
        {
            let credit = stalled.min(STALL_CREDIT.saturating_sub(v.stall_credit));
            *held += credit;
            v.stall_credit += credit;
        }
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
                v.live = clean(&text).trim().to_owned();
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
                let words = self.voice_insert(&clean(&text));
                let cut = std::mem::take(&mut self.voice.cut);
                self.voice_restore_spaces(words);
                if words > 0 && self.editor != InputMode::Composer {
                    // The composer closed while the words were finishing: bring it back
                    // with them rather than lose them.
                    self.editor = InputMode::Composer;
                    self.clear_session_summaries();
                }
                let send_at = self.voice.send_at.take();
                let out = self.voice_drain(send_at);
                let v = &mut self.voice;
                if out.iter().any(is_dispatch) {
                    v.phase = VoicePhase::Idle;
                    v.notice = None;
                } else {
                    v.phase = VoicePhase::Paused;
                    v.notice = Some(if cut {
                        CUT.to_owned()
                    } else if v.capped && !v.told_cap {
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
            SpeechEvent::Confirmed { .. } | SpeechEvent::Finished(_) => Vec::new(),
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
        let words = self.voice_insert(&kept);
        self.voice_restore_spaces(words);
        let message = clean(message);
        let (line, short) = if message.contains("Microphone access") {
            (
                mic_off(self.voice.terminal_app.as_deref()),
                "Microphone access is off".to_owned(),
            )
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
            format!("{line} Voice is off. F2 tries again.")
        });
        if self.editor != InputMode::Composer && words > 0 {
            self.editor = InputMode::Composer;
            self.clear_session_summaries();
        }
        out
    }

    /// Applies the keys that arrived while the words were finishing, in order. When Enter
    /// was among them, the prompt is sent with the keys typed before it, and the keys typed
    /// after it are kept for the next prompt.
    fn voice_drain(&mut self, send_at: Option<usize>) -> Vec<VoiceOut> {
        let mut out = Vec::new();
        let queued: Vec<_> = self.voice.queued.drain(..).collect();
        let split = send_at.map_or(queued.len(), |at| at.min(queued.len()));
        let (before, after) = queued.split_at(split);
        for item in before {
            self.voice_apply(item, &mut out);
        }
        if send_at.is_some() {
            self.voice_send(&mut out);
        }
        if after.is_empty() {
            return out;
        }
        if out.iter().any(is_dispatch) {
            let mut next = self.clone();
            next.draft.clear();
            next.voice.undo.clear();
            let mut ignored = Vec::new();
            for item in after {
                next.voice_apply(item, &mut ignored);
            }
            if !next.draft.is_empty() {
                self.voice.kept = Some((next.draft, false));
            }
        } else {
            for item in after {
                self.voice_apply(item, &mut out);
            }
        }
        out
    }

    fn voice_apply(&mut self, item: &Queued, out: &mut Vec<VoiceOut>) {
        match item {
            Queued::Paste(text) => self.paste_draft(text),
            Queued::Key(KeyCode::Char('z'), m)
                if m.contains(KeyModifiers::CONTROL) && !self.voice.undo.is_empty() =>
            {
                self.voice_undo()
            }
            Queued::Key(code, m) if is_clear(*code, *m) => self.voice_clear(),
            Queued::Key(code, m) => {
                if let Some(action) = self.handle_modified_key(*code, *m)
                    && !matches!(action, TuiAction::Dispatch(_))
                {
                    out.push(VoiceOut::Action(Box::new(action)));
                }
            }
        }
    }

    fn voice_send(&mut self, out: &mut Vec<VoiceOut>) {
        if out.iter().any(is_dispatch) {
            return;
        }
        if !self.draft.trim().is_empty()
            && parse_command(&self.draft).is_none()
            && let Some(action) = self.dispatch_draft()
        {
            out.push(VoiceOut::Action(Box::new(action)));
            self.voice.undo.clear();
            self.voice.dictated = false;
            self.voice.dictated_bytes = 0;
        }
    }

    pub fn voice_tick(&mut self, now: Instant) -> Vec<VoiceOut> {
        self.voice.now = now;
        let mut out = Vec::new();
        if self.editor != InputMode::Composer {
            let v = &mut self.voice;
            v.notice = None;
            v.run = None;
            v.pressed = false;
            v.undo.clear();
            match v.phase {
                VoicePhase::Paused | VoicePhase::Failed(_) => v.phase = VoicePhase::Idle,
                VoicePhase::Arming | VoicePhase::Listening => out.extend(self.voice_finish()),
                _ => {}
            }
        }
        let v = &mut self.voice;
        if v.run
            .as_ref()
            .and_then(|r| r.times.last())
            .is_some_and(|t| now.saturating_duration_since(*t) > FIRST_REPEAT_WAIT)
        {
            v.run = None;
        }
        let past = |t: Option<Instant>, d: Duration| {
            t.is_some_and(|t| now.saturating_duration_since(t) >= d)
        };
        let gap = v.hold_gap();
        match v.phase {
            VoicePhase::Arming | VoicePhase::Listening if v.hold_watched() && past(v.held, gap) => {
                out.extend(self.voice_finish())
            }
            VoicePhase::Arming if past(v.armed_at, ARMING_WAIT) => {
                out.push(VoiceOut::Cancel);
                out.extend(self.voice_fail(NO_START));
            }
            VoicePhase::Listening if past(v.since, PIECE_CAP) => {
                v.capped = true;
                out.extend(self.voice_finish())
            }
            VoicePhase::Finishing if past(v.finishing, FINISH_WAIT) => {
                out.push(VoiceOut::Cancel);
                out.extend(self.voice_fail(NO_FINISH));
            }
            _ => {}
        }
        out
    }

    /// Enter sent the draft: the recording, if one was paused, is over, and its undo
    /// history does not carry into the next prompt.
    pub fn voice_sent(&mut self) {
        let v = &mut self.voice;
        if matches!(v.phase, VoicePhase::Paused | VoicePhase::Failed(_)) {
            v.phase = VoicePhase::Idle;
        }
        v.notice = None;
        v.undo.clear();
        v.dictated = false;
        v.dictated_bytes = 0;
    }

    /// The composer is closing with Escape. A draft that holds dictated words is kept and
    /// comes back when the composer opens again.
    pub(crate) fn voice_closing(&mut self) {
        if self.voice.dictated && !self.draft.trim().is_empty() {
            self.voice.kept = Some((std::mem::take(&mut self.draft), true));
        }
        self.voice.undo.clear();
        self.voice.dictated = false;
        self.voice.dictated_bytes = 0;
    }

    /// Ctrl-U discards the open draft, including dictated words. Keys typed after
    /// Enter belong to the next prompt and wait in `kept` until it opens.
    fn voice_clear(&mut self) {
        self.discard_prompt();
        let v = &mut self.voice;
        v.undo.clear();
        v.dictated = false;
        v.dictated_bytes = 0;
        v.notice = Some(CLEARED.to_owned());
    }

    /// The draft for a composer that is opening: one kept from before, or empty.
    pub(crate) fn voice_reopen(&mut self) -> String {
        match self.voice.kept.take() {
            Some((draft, dictated)) => {
                self.voice.dictated = dictated;
                self.voice.dictated_bytes = if dictated { draft.len() } else { 0 };
                if !dictated {
                    self.voice.notice = Some(LATE_KEYS.to_owned());
                }
                draft
            }
            None => {
                self.voice.dictated_bytes = 0;
                String::new()
            }
        }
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
        self.composer.reset(&self.draft);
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
                "Voice on (hold). Hold Space to talk. F2 toggles."
            }
            VoiceMode::Tap => {
                v.last_mode = target;
                "Voice on (tap). Tap Space on an empty prompt to talk. F2 toggles."
            }
        };
        v.notice = Some(if target != VoiceMode::Off && !v.told_first {
            v.told_first = true;
            format!("{line} {FIRST_USE}")
        } else {
            line.to_owned()
        });
    }

    /// Inserts the words at the composer cursor as
    /// one edit, with one space between words except in scripts written without spaces.
    fn voice_insert(&mut self, text: &str) -> usize {
        let words = text.trim();
        let Some(first) = words.chars().next() else {
            return 0;
        };
        let mut edit = String::new();
        self.composer.sync(&self.draft);
        let start = self.composer.cursor();
        if let Some(last) = self.draft[..start].chars().last()
            && !last.is_whitespace()
            && !(spaceless(last) && spaceless(first))
            && !matches!(first, ',' | '.' | ';' | ':' | '!' | '?' | ')' | ']' | '}')
        {
            edit.push(' ');
        }
        edit.push_str(words);
        if let (Some(last), Some(next)) = (
            words.chars().next_back(),
            self.draft[start..].chars().next(),
        ) && next.is_alphanumeric()
            && !(spaceless(last) && spaceless(next))
        {
            edit.push(' ');
        }
        let room = DICTATION_CAP
            .saturating_sub(self.voice.dictated_bytes)
            .min(crate::compose::MAX_BODY_BYTES.saturating_sub(self.draft.len()));
        if edit.len() > room {
            self.voice.cut = true;
            let mut end = room;
            while !edit.is_char_boundary(end) {
                end -= 1;
            }
            edit.truncate(end);
            if edit.trim().is_empty() {
                return 0;
            }
        }
        let words = edit.trim().to_owned();
        if !self.composer.insert(&mut self.draft, &edit) {
            return 0;
        }
        let v = &mut self.voice;
        v.dictated = true;
        v.dictated_bytes += edit.len();
        v.undo.push((start, edit));
        if v.undo.len() > UNDO_DEPTH {
            v.undo.remove(0);
        }
        words.split_whitespace().count()
    }

    fn voice_undo(&mut self) {
        let Some((start, edit)) = self.voice.undo.pop() else {
            return;
        };
        let end = start + edit.len();
        self.voice.notice = Some(
            if self.draft.get(start..end) == Some(edit.as_str())
                && self.composer.remove_range(&mut self.draft, start..end)
            {
                self.voice.dictated_bytes = self.voice.dictated_bytes.saturating_sub(edit.len());
                "Removed the dictated words.".to_owned()
            } else {
                "The dictated words were edited, so undo left them.".to_owned()
            },
        );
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

    /// What the caller does with a sent prompt: the composer closes and the draft goes.
    fn accept(state: &mut TuiState) {
        state.editor = InputMode::Normal;
        state.draft.clear();
    }

    /// Opens the composer as the `composer.open` key does.
    fn reopen(state: &mut TuiState) {
        state.editor = InputMode::Composer;
        state.draft = state.voice_reopen();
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

    /// Space presses at these offsets in milliseconds on a terminal without releases.
    /// Returns whether listening started, and at which press.
    fn spaces(state: &mut TuiState, t0: Instant, at: &[u64]) -> Option<usize> {
        let mut started = None;
        for (i, t) in at.iter().enumerate() {
            let (outs, _) = tap(state, KeyCode::Char(' '), ms(t0, *t));
            if outs.contains(&VoiceOut::Start) {
                started.get_or_insert(i);
            }
        }
        started
    }

    #[test]
    fn inserting_speech_at_the_caret_separates_existing_words_and_preserves_dispatch_bytes() {
        let mut state = composer(VoiceMode::Off);
        state.paste_draft("  left right\n");
        state
            .composer
            .key(&mut state.draft, KeyCode::Home, KeyModifiers::CONTROL, 72);
        for _ in 0..7 {
            state.handle_key(KeyCode::Right);
        }
        assert_eq!(state.voice_insert("middle"), 1);
        assert_eq!(state.draft, "  left middle right\n");
        let mut out = Vec::new();
        state.voice_send(&mut out);
        assert!(
            matches!(&out[..], [VoiceOut::Action(a)] if **a==TuiAction::Dispatch(state.draft.clone()))
        );
        state.voice_undo();
        assert_eq!(state.draft, "  left middle right\n"); // Sending clears the voice undo history.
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
        assert!(first.contains("stays when the prompt closes"));
        assert!(first.contains("Enter sends") && first.contains("until you quit"));
        state.draft = "/voice tap".into();
        state.handle_key(KeyCode::Enter);
        let tap_line = state.voice.notice.clone().unwrap();
        assert!(!tap_line.contains(FIRST_USE));
        assert!(tap_line.contains("on an empty prompt"));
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
    fn first_repeat_can_reveal_release_support_during_the_hold() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Hold);
        let space = |kind| ev(KeyCode::Char(' '), kind);
        feed(&mut state, space(KeyEventKind::Press), t0, false);
        assert_eq!(state.draft, " ");
        let (out, _) = feed(&mut state, space(KeyEventKind::Repeat), ms(t0, 500), true);
        assert_eq!(out, vec![VoiceOut::Start]);
        assert!(state.draft.is_empty());
        state.voice_event(SpeechEvent::Recording(String::new()), ms(t0, 550));
        let (out, _) = feed(&mut state, space(KeyEventKind::Release), ms(t0, 600), true);
        assert_eq!(out, vec![VoiceOut::Finish]);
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
        assert_eq!(
            state.draft, "fix ",
            "only this hold's space is removed, not the earlier one"
        );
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
    fn a_held_space_without_release_events_is_a_steady_run_of_repeats() {
        let t0 = Instant::now();
        // Typing: irregular gaps, however many spaces, type and never listen.
        let mut state = composer(VoiceMode::Hold);
        type_text(&mut state, "go", t0);
        assert_eq!(spaces(&mut state, t0, &[0, 120, 300, 390, 560, 800]), None);
        assert_eq!(state.draft, "go      ");
        // A press, the first-repeat delay, and three repeats are not yet a hold: four
        // repeats with three agreeing gaps are.
        let mut state = composer(VoiceMode::Hold);
        type_text(&mut state, "go ", t0);
        assert_eq!(spaces(&mut state, t0, &[5_000, 5_400, 5_430, 5_460]), None);
        assert_eq!(state.draft, "go     ");
        assert_eq!(spaces(&mut state, t0, &[5_490]), Some(0));
        assert_eq!(
            state.draft, "go ",
            "the hold's own spaces come out; the one typed before stays"
        );
        // Repeats while listening type nothing; the hold ends after the gap.
        state.voice_event(SpeechEvent::Recording(String::new()), ms(t0, 5_470));
        let mut last = 5_490;
        for _ in 0..20 {
            last += 30;
            tap(&mut state, KeyCode::Char(' '), ms(t0, last));
        }
        assert_eq!(state.draft, "go ");
        let end = HOLD_END_GAP.as_millis() as u64;
        assert!(state.voice_tick(ms(t0, last + end - 1)).is_empty());
        assert_eq!(state.voice.deadline(), Some(ms(t0, last + end)));
        assert_eq!(state.voice_tick(ms(t0, last + end)), vec![VoiceOut::Finish]);
        // Nothing heard: every space the gesture took comes back, the last press's too.
        state.voice_event(SpeechEvent::Final(String::new()), ms(t0, last + end + 50));
        assert_eq!(state.draft, format!("go {}", " ".repeat(5)));
        // Every rate in range reads as a hold: slow repeats too, with a longer end gap.
        for interval in [20, 83, 300, 600] {
            let mut state = composer(VoiceMode::Hold);
            let delay = (interval * 2).max(300);
            let at: Vec<u64> = std::iter::once(0)
                .chain((0..HOLD_RUN as u64).map(|i| delay + i * interval))
                .collect();
            assert_eq!(spaces(&mut state, t0, &at), Some(4), "{interval} ms");
            assert_eq!(state.draft, "");
            let last = *at.last().unwrap();
            assert!(state.voice_tick(ms(t0, last + interval * 2 - 1)).is_empty());
        }
        // Gaps faster than any key repeat (a burst) or slower are typing.
        for gap in [5, 700] {
            let mut state = composer(VoiceMode::Hold);
            let at: Vec<u64> = (0..6).map(|i| i * gap).collect();
            assert_eq!(spaces(&mut state, t0, &at), None, "{gap} ms");
        }
    }

    #[test]
    fn even_taps_and_a_keyboard_macro_type_and_never_listen() {
        let t0 = Instant::now();
        // The reviewer's sequences: four taps 100 ms apart, four 300 ms apart, and a macro
        // typing spaces 30 ms apart. None begins with a key repeat's first delay.
        for at in [
            vec![0, 100, 200, 300, 400, 500],
            vec![0, 300, 600, 900, 1_200],
            (0..12).map(|i| i * 30).collect::<Vec<u64>>(),
        ] {
            let mut state = composer(VoiceMode::Hold);
            type_text(&mut state, "x", t0);
            assert_eq!(spaces(&mut state, t0, &at), None, "{at:?}");
            assert_eq!(state.draft, format!("x{}", " ".repeat(at.len())));
            assert!(!state.voice.warming());
        }
    }

    #[test]
    fn keep_holding_shows_only_once_the_run_is_steady() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Hold);
        for (i, t) in [0u64, 180, 260, 470, 540, 800, 850, 1_100]
            .iter()
            .enumerate()
        {
            tap(&mut state, KeyCode::Char(' '), ms(t0, *t));
            state.voice.now = ms(t0, *t);
            assert!(!state.voice.warming(), "typing flickered at press {i}");
        }
        let mut state = composer(VoiceMode::Hold);
        spaces(&mut state, t0, &[0, 400, 450]);
        state.voice.now = ms(t0, 450);
        assert!(!state.voice.warming(), "one gap is not a rate");
        spaces(&mut state, t0, &[500]);
        state.voice.now = ms(t0, 500);
        assert!(state.voice.warming(), "two steady gaps: keep holding…");
        state.voice_tick(ms(t0, 500 + REPEAT_MAX.as_millis() as u64 + 1));
        assert!(!state.voice.warming(), "and it goes when the repeats stop");
    }

    #[test]
    fn a_paste_never_counts_toward_a_hold() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Hold);
        spaces(&mut state, t0, &[0, 400, 430, 460]);
        assert!(state.voice_paste("   ").is_none());
        state.paste_draft("   ");
        assert_eq!(spaces(&mut state, t0, &[490, 520]), None);
        assert_eq!(state.draft, "         ", "every space stays typed");
    }

    #[test]
    fn a_terminal_that_never_shows_a_hold_says_once_that_f2_works() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Hold);
        let at: Vec<u64> = (0..HINT_RUN as u64)
            .map(|i| i * i * 37 % 701 + i * 800)
            .collect();
        assert_eq!(spaces(&mut state, t0, &at), None);
        assert_eq!(state.voice.notice.as_deref(), Some(NO_HOLD));
        type_text(&mut state, "x", ms(t0, 20_000));
        let more: Vec<u64> = (0..HINT_RUN as u64).map(|i| 30_000 + i * 900).collect();
        spaces(&mut state, t0, &more);
        assert_eq!(state.voice.notice, None, "said once");
    }

    #[test]
    fn a_busy_loop_never_reads_as_a_released_space() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Hold);
        assert_eq!(spaces(&mut state, t0, &[0, 400, 430, 460, 490]), Some(4));
        state.voice_event(SpeechEvent::Recording(String::new()), ms(t0, 495));
        // The loop is blocked for three seconds; the held key's repeats wait in the terminal.
        state.voice_stall(Duration::from_secs(3));
        // The run loop reads every pending repeat before it lets time end the hold.
        for t in [3_461, 3_462, 3_463] {
            tap(&mut state, KeyCode::Char(' '), ms(t0, t));
        }
        assert!(state.voice_tick(ms(t0, 3_470)).is_empty());
        assert_eq!(state.voice.phase, VoicePhase::Listening);
        assert_eq!(state.draft, "");
        let end = 3_463 + HOLD_END_GAP.as_millis() as u64;
        assert_eq!(state.voice_tick(ms(t0, end)), vec![VoiceOut::Finish]);
    }

    #[test]
    fn a_stall_extends_a_hold_by_at_most_a_second() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Hold);
        assert_eq!(spaces(&mut state, t0, &[0, 400, 430, 460, 490]), Some(4));
        state.voice_event(SpeechEvent::Recording(String::new()), ms(t0, 495));
        // The key was let go at 490; then the loop is busy again and again.
        for _ in 0..50 {
            state.voice_stall(Duration::from_millis(50));
        }
        let end = 490 + STALL_CREDIT.as_millis() as u64 + HOLD_END_GAP.as_millis() as u64;
        assert!(state.voice_tick(ms(t0, end - 1)).is_empty());
        assert_eq!(state.voice_tick(ms(t0, end)), vec![VoiceOut::Finish]);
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
    fn tap_mode_starts_only_on_an_empty_prompt_and_f2_resumes_mid_draft() {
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
        // With words in the prompt Space types, even right after them.
        assert!(
            tap(&mut state, KeyCode::Char(' '), ms(t0, 4_000))
                .0
                .is_empty()
        );
        assert_eq!(state.draft, "hello ");
        assert_eq!(state.voice.phase, VoicePhase::Paused);
        // F2 resumes mid-draft.
        assert_eq!(
            tap(&mut state, KeyCode::F(2), ms(t0, 5_000)).0,
            vec![VoiceOut::Start]
        );
        state.voice_event(SpeechEvent::Recording(String::new()), ms(t0, 5_000));
        assert_eq!(
            tap(&mut state, KeyCode::Char(' '), ms(t0, 6_000)).0,
            vec![VoiceOut::Finish],
            "Space pauses a listening tap mode wherever the prompt is"
        );
        state.voice_event(SpeechEvent::Final("world".into()), ms(t0, 6_100));
        type_text(&mut state, "!", ms(t0, 7_000));
        assert_eq!(state.draft, "hello world!");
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
                "Escape while listening pauses; it does not close the composer"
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
    fn escape_on_a_dictated_draft_closes_the_composer_and_keeps_the_draft() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Off);
        type_text(&mut state, "Check", t0);
        listen(&mut state, t0);
        tap(&mut state, KeyCode::Esc, ms(t0, 500));
        state.voice_event(SpeechEvent::Final("the logs".into()), ms(t0, 600));
        assert_eq!(state.editor, InputMode::Composer, "the first Escape paused");
        tap(&mut state, KeyCode::Esc, ms(t0, 700));
        assert_eq!(
            state.editor,
            InputMode::Normal,
            "the second closes as before"
        );
        assert!(state.voice_tick(ms(t0, 800)).is_empty());
        reopen(&mut state);
        assert_eq!(state.draft, "Check the logs");
        // Dictated or typed, Escape leaves the draft available to reopen.
        tap(&mut state, KeyCode::Esc, ms(t0, 900));
        reopen(&mut state);
        assert_eq!(
            state.draft, "Check the logs",
            "still dictated after reopening"
        );
        let mut typed = composer(VoiceMode::Off);
        typed.draft = "typed only".into();
        tap(&mut typed, KeyCode::Esc, t0);
        typed.handle_key(KeyCode::Char('n'));
        assert_eq!(typed.draft, "typed only");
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
        assert!(state.voice.send_armed());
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

    // spec[verify ui.action.check-before-repeat]
    #[test]
    fn keys_typed_after_enter_wait_for_the_next_prompt_in_order() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Off);
        type_text(&mut state, "Deploy", t0);
        listen(&mut state, t0);
        tap(&mut state, KeyCode::Enter, ms(t0, 20));
        type_text(&mut state, "and", ms(t0, 30));
        state.voice_paste(" then");
        type_text(&mut state, " test", ms(t0, 35));
        let outs = state.voice_event(SpeechEvent::Final("it".into()), ms(t0, 40));
        assert_eq!(sent(&outs), vec!["Deploy it".to_owned()]);
        state.start_dispatch();
        tap(&mut state, KeyCode::Esc, ms(t0, 42));
        state.dispatch_unconfirmed("Deploy it");
        state.handle_key(KeyCode::Char('n'));
        assert_eq!(state.draft, "Deploy it");
        // Discarding this submission must leave the next prompt alone.
        let mut discarded = state.clone();
        let clear = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        discarded.voice_key(clear, ms(t0, 43), false);
        assert!(discarded.draft.is_empty());
        tap(&mut discarded, KeyCode::Esc, ms(t0, 44));
        discarded.handle_key(KeyCode::Char('n'));
        assert_eq!(discarded.draft, "and then test");
        assert_eq!(discarded.voice.notice.as_deref(), Some(LATE_KEYS));

        let (outs, action) = tap(&mut state, KeyCode::Enter, ms(t0, 44));
        assert!(sent(&outs).is_empty() && action.is_none());
        assert_eq!(
            state.handle_modified_key(KeyCode::Char('r'), KeyModifiers::CONTROL),
            Some(TuiAction::Dispatch("Deploy it".into()))
        );
        accept(&mut state);
        state.voice_tick(ms(t0, 50));
        reopen(&mut state);
        assert_eq!(state.draft, "and then test");
        assert_eq!(state.voice.notice.as_deref(), Some(LATE_KEYS));
        let undo = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL);
        assert_eq!(
            state.voice_key(undo, ms(t0, 60), false),
            VoiceStep::Pass,
            "the sent prompt's undo history is gone"
        );
        assert_eq!(state.draft, "and then test");
    }

    #[test]
    fn undo_history_ends_with_the_prompt_it_belongs_to() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Off);
        listen(&mut state, t0);
        tap(&mut state, KeyCode::F(2), ms(t0, 500));
        state.voice_event(SpeechEvent::Final("first prompt".into()), ms(t0, 600));
        let (_, action) = tap(&mut state, KeyCode::Enter, ms(t0, 700));
        assert_eq!(action, Some(TuiAction::Dispatch("first prompt".into())));
        accept(&mut state);
        reopen(&mut state);
        type_text(&mut state, "first prompt", ms(t0, 800));
        let undo = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL);
        assert_eq!(state.voice_key(undo, ms(t0, 900), false), VoiceStep::Pass);
        assert_eq!(
            state.draft, "first prompt",
            "nothing of the new prompt is undone"
        );
    }

    #[test]
    fn helper_text_is_cleaned_and_capped_before_the_prompt_or_the_screen() {
        assert_eq!(clean("a\u{1b}[31mred\u{1b}[0m b"), "ared b");
        assert_eq!(
            clean("x\u{1b}]8;;https://e.test\u{7}link\u{1b}]8;;\u{1b}\\y"),
            "xlinky"
        );
        assert_eq!(clean("one\ntwo\r\tthree\u{7}\u{0}\u{9b}"), "one two  three");
        assert_eq!(clean("看\u{200b}这个"), "看\u{200b}这个");
        // Override and isolate controls go; right-to-left text and its marks stay.
        assert_eq!(
            clean("a\u{202e}b\u{2067}c\u{2069}\u{202a}d\u{200f}שלום\u{061c}"),
            "abcd\u{200f}שלום\u{061c}"
        );
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Off);
        listen(&mut state, t0);
        state.voice_event(SpeechEvent::Preview("\u{1b}[2Jwiped".into()), t0);
        assert_eq!(state.voice.live, "wiped");
        tap(&mut state, KeyCode::F(2), ms(t0, 100));
        let long = format!("{}é", "w".repeat(DICTATION_CAP - 1));
        state.voice_event(SpeechEvent::Final(format!("\u{1b}[1m{long}")), ms(t0, 200));
        assert_eq!(
            state.draft.len(),
            DICTATION_CAP - 1,
            "cut at a character boundary"
        );
        assert!(!state.draft.contains('\u{1b}'));
        assert_eq!(state.voice.notice.as_deref(), Some(CUT));
        let mut failed = composer(VoiceMode::Off);
        listen(&mut failed, t0);
        failed.voice_event(SpeechEvent::Error("Bad\u{1b}[5m news.".into()), t0);
        assert_eq!(failed.voice.phase, VoicePhase::Failed("Bad news".into()));
    }

    #[test]
    fn the_dictation_cap_holds_for_the_whole_draft_and_says_when_it_stops() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Off);
        let piece = "word ".repeat(8 * 1024);
        for i in 0..3u64 {
            listen(&mut state, ms(t0, i * 1_000));
            tap(&mut state, KeyCode::F(2), ms(t0, i * 1_000 + 500));
            state.voice_event(SpeechEvent::Final(piece.clone()), ms(t0, i * 1_000 + 600));
        }
        assert!(state.draft.len() <= DICTATION_CAP, "{}", state.draft.len());
        assert_eq!(state.voice.notice.as_deref(), Some(CUT));
        listen(&mut state, ms(t0, 5_000));
        tap(&mut state, KeyCode::F(2), ms(t0, 5_500));
        let before = state.draft.clone();
        state.voice_event(SpeechEvent::Final("more".into()), ms(t0, 5_600));
        assert_eq!(state.draft, before, "it stops accepting dictated words");
        assert_eq!(state.voice.notice.as_deref(), Some(CUT));
        // Typed text is not dictation and is not held to the cap.
        type_text(&mut state, "!", ms(t0, 6_000));
        assert!(state.draft.ends_with('!'));
        // After the prompt is sent, the next prompt has the whole cap again.
        let (_, action) = tap(&mut state, KeyCode::Enter, ms(t0, 7_000));
        assert!(matches!(action, Some(TuiAction::Dispatch(_))));
        accept(&mut state);
        reopen(&mut state);
        listen(&mut state, ms(t0, 8_000));
        tap(&mut state, KeyCode::F(2), ms(t0, 8_500));
        state.voice_event(SpeechEvent::Final("fresh".into()), ms(t0, 8_600));
        assert_eq!(state.draft, "fresh");
    }

    #[test]
    fn ctrl_u_discards_a_draft_that_escape_keeps() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Off);
        listen(&mut state, t0);
        tap(&mut state, KeyCode::F(2), ms(t0, 500));
        state.voice_event(SpeechEvent::Final("never mind".into()), ms(t0, 600));
        tap(&mut state, KeyCode::Esc, ms(t0, 700));
        reopen(&mut state);
        assert_eq!(state.draft, "never mind", "Escape kept it");
        let ctrl_u = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(
            state.voice_key(ctrl_u, ms(t0, 800), false),
            VoiceStep::Took(vec![])
        );
        assert_eq!(state.draft, "");
        assert_eq!(state.voice.notice.as_deref(), Some(CLEARED));
        tap(&mut state, KeyCode::Esc, ms(t0, 900));
        reopen(&mut state);
        assert_eq!(state.draft, "", "nothing comes back");
        // Ctrl-U typed while the words finish clears in order, before what follows it.
        type_text(&mut state, "old", ms(t0, 1_000));
        listen(&mut state, ms(t0, 1_100));
        tap(&mut state, KeyCode::F(2), ms(t0, 1_200));
        state.voice_key(ctrl_u, ms(t0, 1_300), false);
        type_text(&mut state, "new", ms(t0, 1_400));
        state.voice_event(SpeechEvent::Final("words".into()), ms(t0, 1_500));
        assert_eq!(state.draft, "new");
    }

    #[test]
    fn starting_waits_a_minute_for_the_permission_dialog_and_says_so() {
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Hold);
        assert_eq!(tap(&mut state, KeyCode::F(2), t0).0, vec![VoiceOut::Start]);
        let hint = PERMISSION_HINT_AFTER.as_millis() as u64;
        let wait = ARMING_WAIT.as_millis() as u64;
        assert_eq!(wait, 60_000);
        assert_eq!(
            state.voice.deadline(),
            Some(ms(t0, hint)),
            "wakes to show the hint"
        );
        assert!(state.voice_tick(ms(t0, hint - 1)).is_empty());
        assert!(!state.voice.arming_long());
        assert!(
            state.voice_tick(ms(t0, hint)).is_empty(),
            "the dialog may still be up"
        );
        assert!(state.voice.arming_long());
        let row = crate::workspace::voice_row(&state, 80).unwrap().to_string();
        assert!(row.contains("allow the microphone if macOS asks"), "{row}");
        assert_eq!(state.voice.deadline(), Some(ms(t0, wait)));
        assert!(state.voice_tick(ms(t0, wait - 1)).is_empty());
        assert_eq!(state.voice_tick(ms(t0, wait)), vec![VoiceOut::Cancel]);
        assert_eq!(
            state.voice.phase,
            VoicePhase::Failed("The recorder did not start listening within a minute".into())
        );
    }

    #[test]
    fn the_microphone_line_names_the_terminal_when_it_is_known() {
        assert_eq!(terminal_app("iTerm.app"), Some("iTerm2"));
        assert_eq!(terminal_app("Apple_Terminal"), Some("Terminal"));
        assert_eq!(terminal_app("something-new"), None);
        assert!(mic_off(Some("iTerm2")).contains("Turn it on for iTerm2 in System Settings"));
        assert!(mic_off(None).contains("for your terminal app"));
        let t0 = Instant::now();
        let mut state = composer(VoiceMode::Off);
        state.voice.terminal_app = Some("Terminal".into());
        listen(&mut state, t0);
        state.voice_event(
            SpeechEvent::Error("Microphone access is required for dictation.".into()),
            t0,
        );
        assert!(
            state
                .voice
                .notice
                .as_deref()
                .unwrap()
                .contains("Turn it on for Terminal")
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
        /// The next start of the recorder fails, as a missing app would.
        StartFails,
        Paste,
        /// The composer closes and opens again.
        Reopen,
    }

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            8 => (0u8..10, 0u8..3, any::<bool>()).prop_map(|(k, kind, r)| Step::Key(k, kind, r)),
            3 => (0u8..5).prop_map(Step::Heard),
            2 => (0u16..3_000).prop_map(Step::Wait),
            1 => Just(Step::StartFails),
            1 => Just(Step::Paste),
            1 => Just(Step::Reopen),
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

    /// A gap between Space presses: steady key-repeat rates, typing, and bursts.
    fn gap() -> impl Strategy<Value = (u64, u8)> {
        prop_oneof![
            (20u64..=600, 0u8..=4),
            (1u64..2_500, Just(0u8)),
            (0u64..20, Just(0u8)),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(192))]

        /// spec: no voice gesture sends a prompt; only Enter does, at the Enter itself or
        /// when the words it waited for arrive. Each run sends at most what it typed.
        #[test]
        fn no_input_sequence_sends_the_prompt_without_enter(
            mode in prop_oneof![Just(VoiceMode::Off), Just(VoiceMode::Hold), Just(VoiceMode::Tap)],
            steps in prop::collection::vec(step(), 0..80),
            gaps in prop::collection::vec(1u64..400, 80),
        ) {
            let t0 = Instant::now();
            let mut now = t0;
            let mut state = composer(mode);
            let mut running = false;
            let mut fail_next = false;
            let mut heard = 0u32;
            for (i, step) in steps.into_iter().enumerate() {
                let mut outs = Vec::new();
                let mut action = None;
                let armed = state.voice.send_armed();
                let mut enter = false;
                match step {
                    Step::Key(k, kind, releases) => {
                        let mut key = key_of(k);
                        key.kind = [KeyEventKind::Press, KeyEventKind::Repeat, KeyEventKind::Release][kind as usize];
                        enter = key.code == KeyCode::Enter && key.kind == KeyEventKind::Press;
                        now += Duration::from_millis(gaps[i]);
                        (outs, action) = feed(&mut state, key, now, releases);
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
                    Step::StartFails => fail_next = true,
                    Step::Paste => {
                        if let Some(o) = state.voice_paste("pasted ") {
                            outs = o;
                        } else {
                            state.paste_draft("pasted ");
                        }
                    }
                    Step::Reopen => {
                        if state.editor == InputMode::Composer {
                            tap(&mut state, KeyCode::Esc, now);
                        }
                        outs.extend(state.voice_tick(now));
                        if state.editor != InputMode::Composer {
                            reopen(&mut state);
                        }
                    }
                }
                for out in &outs {
                    match out {
                        VoiceOut::Start if fail_next => {
                            fail_next = false;
                            running = false;
                            state.voice_start_failed(NO_APP.into());
                            prop_assert!(!state.voice.recording());
                            prop_assert_eq!(state.voice.mode, VoiceMode::Off);
                        }
                        VoiceOut::Start => running = true,
                        VoiceOut::Cancel => running = false,
                        _ => {}
                    }
                }
                let texts: Vec<String> = sent(&outs)
                    .into_iter()
                    .chain(match &action {
                        Some(TuiAction::Dispatch(text)) => Some(text.clone()),
                        _ => None,
                    })
                    .collect();
                prop_assert!(texts.len() <= 1);
                if let Some(text) = texts.first() {
                    prop_assert!(
                        enter || armed,
                        "sent {:?} without Enter at step {}", text, i
                    );
                    prop_assert!(!text.trim().is_empty());
                    accept(&mut state);
                    outs = state.voice_tick(now);
                    if outs.contains(&VoiceOut::Finish) {
                        running = true;
                    }
                    reopen(&mut state);
                }
                if state.editor != InputMode::Composer {
                    reopen(&mut state);
                }
                prop_assert!(!state.draft.contains('\x1b'), "an escape reached the draft");
            }
        }

        /// spec: on a terminal without release events, a timed run of Space presses either
        /// typed every space, or was a hold that removed exactly its own spaces (never one
        /// typed before it) and added the words; a hold that heard nothing puts them back.
        #[test]
        fn a_space_run_types_its_spaces_or_trades_only_its_own_for_words(
            prefix in "[ab ]{0,6}",
            typed in prop::collection::vec(700u64..1_500, 0..4),
            hold in prop::option::of((21u64..=570, 1u64..2_000, 3usize..12, 0u8..=5)),
            noise in prop::collection::vec(gap(), 0..12),
            words in prop_oneof![Just(String::new()), "zq[0-9]{1,3}( zq[0-9])?"],
        ) {
            let t0 = Instant::now();
            let mut state = composer(VoiceMode::Off);
            state.draft = prefix.clone();
            state.voice.mode = VoiceMode::Hold;
            // Typed spaces far apart, then perhaps a held Space: a press, the system's
            // first-repeat delay (longer than the repeat), and repeats with jitter.
            let mut at = vec![];
            let mut t = 0;
            for g in &typed {
                at.push(t);
                t += g;
            }
            let held_from = at.len();
            let mut expect_hold = false;
            if let Some((interval, extra, repeats, jitter)) = hold {
                // At least 1.5 times the longest repeat gap, jitter included.
                let longest = interval + interval * u64::from(jitter) / 100;
                let lead = (longest * 3).div_ceil(2).max(LEAD_MIN.as_millis() as u64);
                let delay = lead + extra;
                // A delay longer than any system's first-repeat delay is not a key repeat.
                expect_hold = repeats >= HOLD_RUN && delay <= FIRST_REPEAT_WAIT.as_millis() as u64;
                at.push(t);
                t += delay;
                for r in 0..repeats {
                    at.push(t);
                    let wobble = interval * u64::from(jitter) / 100;
                    t += if r % 2 == 0 { interval + wobble } else { interval - wobble };
                }
            } else {
                for (g, _) in &noise {
                    at.push(t);
                    t += g;
                }
            }
            let started = spaces(&mut state, t0, &at);
            let n = at.len();
            if started.is_some() {
                state.voice_event(SpeechEvent::Recording(String::new()), ms(t0, t));
                state.voice_tick(ms(t0, t + 2_000));
                prop_assert_eq!(&state.voice.phase, &VoicePhase::Finishing);
                state.voice_event(SpeechEvent::Final(words.clone()), ms(t0, t + 2_100));
            }
            match started {
                None => {
                    prop_assert!(!expect_hold, "a steady hold was missed");
                    prop_assert_eq!(&state.draft, &format!("{prefix}{}", " ".repeat(n)));
                }
                Some(at_press) => {
                    // The draft is the prefix, the spaces typed before the hold, and the
                    // words with the one space the insertion adds after a word.
                    let draft_for = |j: usize| {
                        let base = format!("{prefix}{}", " ".repeat(j));
                        let sep = if !words.is_empty() && base.chars().last().is_some_and(|c| !c.is_whitespace()) { " " } else { "" };
                        format!("{base}{sep}{words}")
                    };
                    if words.is_empty() {
                        // Every press up to the one that started listening typed a space or
                        // was consumed, and every one comes back: as many restored as typed.
                        // Repeats after that are the hold itself and typed nothing.
                        prop_assert_eq!(&state.draft, &format!("{prefix}{}", " ".repeat(at_press + 1)), "restored as many as typed");
                    } else {
                        prop_assert!(
                            (0..=at_press).any(|j| state.draft == draft_for(j)),
                            "an earlier character went: {:?}", state.draft
                        );
                        if hold.is_some() {
                            prop_assert_eq!(&state.draft, &draft_for(held_from), "exactly the hold's own spaces went");
                        }
                    }
                }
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
