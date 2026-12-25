// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The permission menu that the person can answer from Vapor's own screen.
//!
//! The session loop offers the menu it reads. A task passes the offer to the daemon, and
//! brings back the person's answer. The loop then moves the pointer one key at a time, and
//! presses Enter once.
//!
//! - A menu is offered only while all of it is on screen and nobody has used it there.
//! - Every key needs that same menu on screen, whole, at the time of the key. Enter needs
//!   the pointer on the chosen answer too.
//! - To allow takes one key, so a menu is offered only while its pointer is on that answer.
//! - A rejection can take several keys. Every key must meet the same deadline, even
//!   when the wrapper sleeps between an arrow and Enter.
//! - A menu gets one attempt. When that fails, the request stays in the terminal.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::readings::{self, Decision};
use tokio::sync::watch;
use vapor_core::approval::needs_care;
use vapor_notify::menu::{Answer, MAX_TEXT, Menu, Took};
use vapor_vt::{ApprovalRequest, FolderStep};

/// The longest that the fixed rules keep a menu from the person.
const RULES: Duration = Duration::from_secs(1);
const TOO_LONG: &str = "It is too long for Vapor's fixed rules.";
/// The person sees twelve words. More of a judge's could only make a report too large.
const MAX_WHY: usize = 300;

/// What the session loop and the task that talks to the daemon share.
#[derive(Clone)]
pub(crate) struct Answers(watch::Sender<Exchange>);

#[derive(Default)]
pub(crate) struct Exchange {
    /// The menu on screen, while the person can answer it.
    pub(crate) menu: Option<Arc<Offer>>,
    /// Keep the deadline through redraws and every pointer move.
    answer: Option<Answer>,
    /// What came of the last answer, until the daemon knows.
    pub(crate) took: Option<Took>,
    /// Counts every menu of this process, so that an answer can't meet a later one.
    last_id: u64,
}

/// A menu that the person can answer, and why it is theirs.
pub(crate) struct Offer {
    pub(crate) id: u64,
    pub(super) request: ApprovalRequest,
    cwd: String,
    /// What Vapor's own review said about it.
    why: Option<String>,
}

impl Offer {
    /// The menu as the daemon gets it. The fixed rules read every word of the request, and
    /// look some up on the disk, so they never run on the terminal's thread.
    pub(crate) async fn menu(self: Arc<Self>, answers: Answers, home: Option<String>) -> Menu {
        let offer = Arc::clone(&self);
        let started = Instant::now();
        let rules = tokio::task::spawn_blocking(move || {
            offer.rules(home.as_deref(), || {
                started.elapsed() < RULES && answers.offers(offer.id)
            })
        });
        let decision = tokio::time::timeout(RULES, rules).await;
        self.explained(decision.ok().and_then(Result::ok).flatten())
    }

    fn rules(&self, home: Option<&str>, current: impl Fn() -> bool) -> Option<Decision> {
        let branch = super::checked_out_branch(Path::new(&self.cwd));
        readings::decide(
            &self.request,
            &self.cwd,
            home,
            branch.as_deref(),
            None,
            current,
        )
    }

    fn explained(&self, rules: Option<Decision>) -> Menu {
        let (held, care) = match rules {
            // It names the risk, whoever left the request to the person.
            Some(Decision::Block(reason)) => (Some(reason.to_owned()), needs_care(reason)),
            Some(_) => (self.why.clone(), false),
            None => (Some(TOO_LONG.to_owned()), true),
        };
        let shown = self.request.shown.clone();
        Menu {
            id: self.id,
            detail: shown.as_ref().and_then(|shown| shown.detail.clone()),
            text: shown.map(|shown| shown.text).unwrap_or_default(),
            held,
            care,
        }
    }
}

impl Default for Answers {
    fn default() -> Self {
        Self(watch::Sender::new(Exchange::default()))
    }
}

// Both hold the words of a request.
impl std::fmt::Debug for Answers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Answers").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Offer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Offer")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Answers {
    pub(crate) fn subscribe(&self) -> watch::Receiver<Exchange> {
        self.0.subscribe()
    }

    fn offers(&self, id: u64) -> bool {
        self.0
            .borrow()
            .menu
            .as_ref()
            .is_some_and(|menu| menu.id == id)
    }

    /// The person's answer. One to a menu that has left the screen is refused at once.
    pub(crate) fn give(&self, answer: Answer) {
        self.0.send_if_modified(|now| {
            if now.answer.is_some_and(|pending| pending.id == answer.id)
                || now.took.is_some_and(|took| took.id == answer.id)
            {
                return false;
            }
            // A restarted daemon has no record of sending this answer. Stop
            // listing the menu before the first key, even during a redraw.
            if now.menu.take_if(|menu| menu.id == answer.id).is_some() {
                now.answer = Some(answer);
            } else {
                now.took = Some(Took {
                    id: answer.id,
                    pressed: false,
                });
            }
            true
        });
    }

    /// The daemon knows what came of an answer.
    pub(crate) fn told(&self, took: Took) {
        self.0.send_if_modified(|now| {
            now.took.take_if(|unsent| *unsent == took);
            false
        });
    }
}

/// Where a request runs, and what Vapor's own review said about it.
#[derive(Clone, Copy, Default)]
pub(super) struct Asked<'a> {
    pub(super) cwd: &'a str,
    pub(super) why: Option<&'a str>,
}

/// What the screen shows of a menu on one pass of the session loop.
pub(super) enum Seen<'a> {
    /// This request, whole and settled, and nobody has used its menu.
    Menu(&'a ApprovalRequest, Asked<'a>),
    /// The screen is being drawn. The menu may still be there.
    Unsure,
    /// Nothing that the person can answer from outside the terminal.
    Gone,
}

/// The loop's side: the menu it offers, and how far it got with the answer.
#[derive(Debug, Default)]
pub(super) struct Offers {
    answers: Answers,
    offered: Option<Arc<Offer>>,
    press: Option<Press>,
    /// The menu that had its attempt.
    spent: Option<ApprovalRequest>,
}

#[derive(Debug)]
struct Press {
    answer: Answer,
    /// The key that the caller is writing, and how far the pointer is from the answer.
    key: Option<(FolderStep, usize)>,
    /// How far it was before the last arrow that reached the client. The next key waits
    /// until the pointer is drawn nearer.
    moved_from: Option<usize>,
}

impl Offers {
    pub(super) fn new(answers: Answers) -> Self {
        Self {
            answers,
            ..Self::default()
        }
    }

    /// One pass. It offers the menu on screen, withdraws one that is gone, and returns the
    /// next key of an answer. The caller reports with [`Self::written`] what came of a key.
    pub(super) fn step(
        &mut self,
        now: impl FnOnce() -> Option<u64>,
        seen: Seen<'_>,
    ) -> Option<FolderStep> {
        // Take the answer even during a redraw. A slow client cannot give it more time.
        if self.offered.is_some()
            && self.press.is_none()
            && let Some(answer) = self.answers.0.borrow().answer
        {
            self.press = Some(Press {
                answer,
                key: None,
                moved_from: None,
            });
        }
        if self.press.is_some() && !self.current(now) {
            return None;
        }
        let (menu, asked) = match seen {
            Seen::Menu(menu, asked) => (menu, asked),
            Seen::Unsure => return None,
            Seen::Gone => {
                self.withdraw();
                return None;
            }
        };
        let Some(offered) = &self.offered else {
            self.offer(menu, asked);
            return None;
        };
        if !offered.request.same_menu(menu) {
            self.close(false);
            self.offer(menu, asked);
            return None;
        }
        let press = self.press.as_mut()?;
        let choice = if press.answer.allow {
            menu.once_choice()?
        } else {
            menu.reject()
        };
        let distance = menu.selected.abs_diff(choice);
        if press.answer.allow && distance > 0 {
            self.close(false);
            return None;
        }
        if press.moved_from.is_some_and(|before| distance >= before) {
            return None;
        }
        let key = menu.step_to(choice);
        press.key = Some((key, distance));
        Some(key)
    }

    /// The person has answered, and the keys for it aren't pressed yet.
    pub(super) const fn answering(&self) -> bool {
        self.press.is_some()
    }

    fn current(&mut self, now: impl FnOnce() -> Option<u64>) -> bool {
        let (Some(offered), Some(press)) = (&self.offered, &self.press) else {
            return false;
        };
        let current = {
            let exchange = self.answers.0.borrow();
            press.answer.id == offered.id
                && exchange.last_id == offered.id
                && exchange.answer == Some(press.answer)
                && press.answer.current(now())
        };
        if !current {
            self.close(false);
        }
        current
    }

    /// What came of the key that [`Self::step`] returned. `true` once the answer itself was
    /// pressed.
    pub(super) fn written(&mut self, written: io::Result<bool>) -> bool {
        let Some(press) = &mut self.press else {
            return false;
        };
        let Some((key, distance)) = press.key.take() else {
            return false;
        };
        match written {
            // Nothing was written. The next pass reads the screen again.
            Ok(false) => false,
            Ok(true) if key == FolderStep::Confirm => {
                self.close(true);
                true
            }
            Ok(true) => {
                press.moved_from = Some(distance);
                false
            }
            // The key may have reached the client, so another one could do harm.
            Err(_) => {
                self.close(false);
                false
            }
        }
    }

    /// The menu left the screen. When the client asks again, that is another menu.
    pub(super) fn withdraw(&mut self) {
        self.close(false);
        self.spent = None;
    }

    fn offer(&mut self, menu: &ApprovalRequest, asked: Asked<'_>) {
        if self.spent.as_ref().is_some_and(|had| had.same_menu(menu)) {
            return;
        }
        self.spent = None;
        let fits = menu.shown.as_ref().is_some_and(|shown| {
            let detail = shown.detail.as_deref().map_or(0, str::len);
            shown.text.len() + detail <= MAX_TEXT
        });
        if !fits || menu.choice_count < 2 || menu.once_choice() != Some(menu.selected) {
            return;
        }
        self.answers.0.send_modify(|now| {
            now.last_id += 1;
            let offer = Arc::new(Offer {
                id: now.last_id,
                request: menu.clone(),
                cwd: asked.cwd.to_owned(),
                why: asked.why.map(|why| why.chars().take(MAX_WHY).collect()),
            });
            now.menu = Some(Arc::clone(&offer));
            self.offered = Some(offer);
        });
    }

    fn close(&mut self, pressed: bool) {
        let press = self.press.take();
        let Some(offered) = self.offered.take() else {
            return;
        };
        let id = offered.id;
        self.answers.0.send_modify(|now| {
            now.menu = None;
            if now.answer.take().is_some() {
                now.took = Some(Took { id, pressed });
            }
        });
        if press.is_some() {
            self.spent = Some(offered.request.clone());
        }
    }
}

impl super::Approver {
    pub(crate) fn offered_menu(&self) -> Option<&ApprovalRequest> {
        self.offers.offered.as_ref().map(|offer| &offer.request)
    }

    pub(crate) fn withdraw_offer(&mut self) {
        self.offers.withdraw();
    }

    /// Check again after taking the writer lock, even for a single arrow.
    pub(crate) fn person_key_current(&mut self, now: impl FnOnce() -> Option<u64>) -> bool {
        self.offers.current(now)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ApprovalFrame, ApprovalMode, Approver, MenuInput, SessionFacts};
    use super::*;
    use crate::autopilot::{Pace, TermModes};
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::{Duration, Instant};
    use vapor_core::approval::Verdict;
    use vapor_proto::{AccountId, ApprovalJudge, ApprovalRecord, ApprovalState};
    use vapor_proto::{ProviderKind, SessionId};
    use vapor_vt::ApprovalKind;
    use vapor_vt::approval::Shown;

    const ENTER: &[u8] = b"\r";
    const UP: &[u8] = b"\x1b[A";
    const DOWN: &[u8] = b"\x1b[B";

    fn menu(command: &str, detail: Option<&str>, choice_count: usize) -> ApprovalRequest {
        ApprovalRequest {
            provider: vapor_vt::ProviderKind::ClaudeCode,
            codex_context: None,
            kind: ApprovalKind::Command,
            summary: command.into(),
            reason: None,
            selected: 0,
            approve_once: 0,
            choice_count,
            unclear: None,
            readings: Vec::new(),
            shortcut: None,
            shown: Some(Shown {
                text: format!("Run {command}"),
                detail: detail.map(str::to_owned),
            }),
            part: None,
        }
    }

    /// The same menu, whichever choice its pointer is on.
    fn unpointed(menu: &ApprovalRequest) -> ApprovalRequest {
        ApprovalRequest {
            selected: 0,
            ..menu.clone()
        }
    }

    #[derive(Debug, Clone, PartialEq)]
    enum Screen {
        Menu(Box<ApprovalRequest>),
        OtherDialog,
        Blank,
        Working,
    }

    fn asks(menu: ApprovalRequest) -> Screen {
        Screen::Menu(Box::new(menu))
    }

    /// What goes wrong between reading the screen and writing a key.
    #[derive(Debug, Clone, PartialEq)]
    enum Glitch {
        None,
        /// The loop caught the client half-way through a drawing.
        HalfDrawn,
        /// The person typed in the terminal.
        Typed,
        /// The client drew something else.
        Drew(Screen),
        /// The write failed. The key may have arrived all the same.
        Failed {
            arrived: bool,
        },
    }

    /// A client that asks for leave, a person at its terminal, and a person at Vapor's own
    /// screen. Every key that Vapor sends is judged in [`World::send`].
    struct World {
        seed: u64,
        random: u64,
        start: Instant,
        wall_start: u64,
        // On macOS only the continuous clock advances during sleep.
        asleep_ms: u64,
        ms: u64,
        approver: Approver,
        answers: Answers,
        facts: SessionFacts,
        records: Vec<ApprovalRecord>,
        screen: Screen,
        /// The person used the menu on screen, in the terminal.
        used: bool,
        /// How much they have typed there.
        typed: u64,
        /// The screen that the loop read last, and since when it looks like that.
        read: (Screen, u64),
        /// The key that the client has yet to take.
        sent: Option<&'static [u8]>,
        /// The menu that each ID stood for, the answers to them, and what became of those.
        offered: BTreeMap<u64, ApprovalRequest>,
        given: BTreeMap<u64, bool>,
        entered: BTreeSet<u64>,
        failed: BTreeSet<u64>,
        heard: BTreeMap<u64, bool>,
    }

    impl World {
        fn new(mode: ApprovalMode, seed: u64) -> Self {
            let answers = Answers::default();
            let approver = Approver::new(mode, SessionId("s".into()), Pace::default())
                .with_answers(answers.clone());
            Self {
                seed,
                random: seed,
                start: Instant::now(),
                wall_start: 1_000,
                asleep_ms: 0,
                ms: 0,
                approver,
                answers,
                facts: SessionFacts::default(),
                records: Vec::new(),
                screen: Screen::Working,
                used: false,
                typed: 0,
                read: (Screen::Working, 0),
                sent: None,
                offered: BTreeMap::new(),
                given: BTreeMap::new(),
                entered: BTreeSet::new(),
                failed: BTreeSet::new(),
                heard: BTreeMap::new(),
            }
        }

        /// A world whose client asks for leave, read twice by the loop.
        fn asking(mode: ApprovalMode, menu: ApprovalRequest) -> Self {
            let mut world = Self::new(mode, 0);
            world.draw(asks(menu));
            world.pass(Glitch::None);
            world.pass(Glitch::None);
            world
        }

        fn offer(&self) -> Option<u64> {
            Some(self.answers.0.borrow().menu.as_ref()?.id)
        }

        fn answering(&self) -> u64 {
            self.answers
                .0
                .borrow()
                .answer
                .expect("a key needs a pending answer")
                .id
        }

        /// The client shows something else, after the key that was on its way.
        fn draw(&mut self, screen: Screen) {
            self.take_key(Screen::Working);
            self.screen = screen;
            self.used = false;
        }

        fn take_key(&mut self, next: Screen) {
            let Some(key) = self.sent.take() else { return };
            let Screen::Menu(menu) = &mut self.screen else {
                unreachable!("only a menu gets a key")
            };
            match key {
                UP => menu.selected -= 1,
                DOWN => menu.selected += 1,
                _ => self.draw(next),
            }
        }

        fn type_in_terminal(&mut self) {
            self.take_key(Screen::Working);
            self.typed += 1;
            self.used = true;
            if let Screen::Menu(menu) = &mut self.screen {
                menu.selected = (menu.selected + 1) % menu.choice_count;
            }
        }

        /// The person answers at Vapor's own screen, which may show a menu that is gone.
        fn answer(&mut self, id: u64, allow: bool) {
            assert_eq!(self.given.insert(id, allow), None);
            self.answers
                .give(Answer::new(id, allow, self.ms + self.asleep_ms));
            self.hear();
        }

        /// The daemon hears what came of an answer.
        fn hear(&mut self) {
            let Some(took) = self.answers.0.borrow().took else {
                return;
            };
            let entered = self.entered.contains(&took.id) && !self.failed.contains(&took.id);
            assert_eq!(took.pressed, entered, "seed {}", self.seed);
            assert_eq!(self.heard.insert(took.id, took.pressed), None);
            self.answers.told(took);
            assert_eq!(self.answers.0.borrow().took, None);
        }

        /// The one place where Vapor's keys reach the client.
        fn send(&mut self, key: &'static [u8]) {
            let seed = self.seed;
            let id = self.answering();
            let allow = self.given[&id];
            let Screen::Menu(menu) = &self.screen else {
                panic!("seed {seed}: a key with no menu on screen")
            };
            assert_eq!(unpointed(menu), self.offered[&id], "seed {seed}");
            assert!(!self.used, "seed {seed}: the person used this menu");
            assert_eq!(self.sent, None, "seed {seed}: the last key isn't drawn yet");
            assert!(
                key == ENTER || !allow,
                "seed {seed}: to allow takes one key"
            );
            if key == ENTER {
                let choice = if allow { 0 } else { menu.choice_count - 1 };
                assert_eq!(menu.selected, choice, "seed {seed}");
                assert!(self.entered.insert(id), "seed {seed}: a second Enter");
            }
            self.sent = Some(key);
        }

        /// One pass of the session loop, 20 ms after the last.
        fn pass(&mut self, glitch: Glitch) {
            self.ms += 20;
            let now = self.start + Duration::from_millis(self.ms);
            let continuous = self.ms + self.asleep_ms;
            let secs = self.wall_start + continuous / 1_000;
            let modes = TermModes::default();
            let screen = self.screen.clone();
            if self.read.0 != screen {
                self.read = (screen.clone(), self.ms);
            }
            let age = Duration::from_millis(self.ms - self.read.1);
            let typed = self.typed;
            if screen != Screen::Working {
                let menu = matches!(screen, Screen::Menu(_));
                self.approver.begin_menu_input(typed, menu.then_some(now));
            }
            let menu_start = self.approver.menu_input_start().unwrap_or(typed);
            self.approver.input_before_display(now, typed);
            let frame = match &screen {
                _ if glitch == Glitch::HalfDrawn => ApprovalFrame::Incomplete,
                Screen::Menu(menu) => ApprovalFrame::Visible(menu, age),
                Screen::OtherDialog => ApprovalFrame::OtherDialog,
                Screen::Blank => ApprovalFrame::Missing(Duration::ZERO),
                Screen::Working if age.is_zero() => ApprovalFrame::SettlingProgress(age),
                Screen::Working => ApprovalFrame::Progress,
            };
            let mut step = self.approver.observe_before_input(
                now,
                secs,
                frame,
                None,
                ProviderKind::Claude,
                &AccountId("claude:work".into()),
                &self.facts,
                String::new,
                &modes,
            );
            if matches!(frame, ApprovalFrame::Visible(..)) {
                let input = MenuInput {
                    menu_start,
                    before_display: typed,
                    current: typed,
                };
                self.approver.keep_selection(now, secs, input, &mut step);
            }
            self.records.append(&mut step.records);

            let untouched = menu_start == typed;
            let key = self
                .approver
                .person_key(|| Some(continuous), frame, untouched, &modes);
            if let Some(menu) = self.answers.0.borrow().menu.as_deref()
                && !self.offered.contains_key(&menu.id)
            {
                let Screen::Menu(drawn) = &screen else {
                    panic!("seed {}: an offer with no menu on screen", self.seed)
                };
                assert!(!self.used, "seed {}", self.seed);
                assert_eq!(menu.request.shown, drawn.shown);
                self.offered.insert(menu.id, unpointed(drawn));
            }
            if let Some(key) = key {
                match &glitch {
                    Glitch::Typed => self.type_in_terminal(),
                    Glitch::Drew(other) => self.draw(other.clone()),
                    _ => {}
                }
                // The loop checks both again while it holds the writer.
                let written = if self.typed != menu_start
                    || self.screen != screen
                    || !self.approver.person_key_current(|| Some(continuous))
                {
                    Ok(false)
                } else if let Glitch::Failed { arrived } = glitch {
                    self.failed.insert(self.answering());
                    if arrived {
                        self.send(key);
                    }
                    Err(io::Error::other("the pipe broke"))
                } else {
                    self.send(key);
                    Ok(true)
                };
                self.approver.person_key_written(written);
            }
            self.hear();
        }

        /// Passes until the client is at work again, and the keys that this took.
        fn finish(&mut self) -> Vec<&'static [u8]> {
            let mut keys = Vec::new();
            for _ in 0..12 {
                self.pass(Glitch::None);
                keys.extend(self.sent);
                self.take_key(Screen::Working);
            }
            keys
        }

        /// SplitMix64, so that a failure names the seed that repeats it.
        fn pick(&mut self, below: u64) -> u64 {
            self.random = self.random.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.random;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            (z ^ (z >> 31)) % below
        }

        /// The menus differ a little from each other. Work comes often, because it is what lets
        /// Vapor trust the next menu after the person typed.
        fn any_screen(&mut self) -> Screen {
            let mut menu = match self.pick(12) {
                0 => return Screen::OtherDialog,
                1 => return Screen::Blank,
                2..=5 => return Screen::Working,
                6 => menu("cargo test", Some("Reason: Check the fix"), 3),
                7 => menu("cargo test", Some("Reason: Check the fix."), 3),
                8 => menu("cargo test", None, 2),
                9 => menu("cargo test --release", None, 3),
                _ => menu("cargo test", None, 3),
            };
            if self.pick(4) == 0 {
                menu.selected = menu.choice_count - 1;
            }
            asks(menu)
        }

        fn walk(&mut self) {
            for _ in 0..200 {
                match self.pick(30) {
                    0 | 1 => {
                        let next = self.any_screen();
                        self.draw(next);
                    }
                    2 => self.type_in_terminal(),
                    3 => {
                        let earlier: Vec<u64> = self.offered.keys().copied().collect();
                        if !earlier.is_empty() {
                            let id = earlier[self.pick(earlier.len() as u64) as usize];
                            if !self.given.contains_key(&id) {
                                let allow = self.pick(2) == 0;
                                self.answer(id, allow);
                            }
                        }
                    }
                    4..=11 => {
                        if let Some(id) = self.offer()
                            && !self.given.contains_key(&id)
                        {
                            let allow = self.pick(2) == 0;
                            self.answer(id, allow);
                        }
                    }
                    _ => {}
                }
                match self.pick(8) {
                    // The client is slow, or drops the key.
                    0 | 1 => {}
                    2 => self.sent = None,
                    _ => {
                        let next = self.any_screen();
                        self.take_key(next);
                    }
                }
                let glitch = match self.pick(20) {
                    0 | 1 => Glitch::HalfDrawn,
                    2 => Glitch::Typed,
                    3 => Glitch::Drew(self.any_screen()),
                    4 => Glitch::Failed {
                        arrived: self.pick(2) == 0,
                    },
                    _ => Glitch::None,
                };
                self.pass(glitch);
            }
        }
    }

    /// `send` checks each key: that the menu on screen is the one the person answered, that
    /// nobody typed on it, that Enter falls on their choice, and that it does so once.
    #[test]
    fn no_key_reaches_a_menu_other_than_the_one_the_person_answered() {
        let (mut allowed, mut rejected, mut refused) = (0, 0, 0);
        for seed in 0..80 {
            let mut world = World::new(ApprovalMode::Off, seed);
            world.walk();
            for (id, pressed) in &world.heard {
                match (pressed, world.given[id]) {
                    (true, true) => allowed += 1,
                    (true, false) => rejected += 1,
                    (false, _) => refused += 1,
                }
            }
        }
        // The walk gets far enough to prove something.
        assert!(
            allowed > 20 && rejected > 20 && refused > 20,
            "{allowed} allowed, {rejected} rejected, {refused} refused"
        );
    }

    // [queue.answer-once]
    #[test]
    fn an_answer_is_pressed_once_on_the_choice_it_names() {
        for (allow, keys) in [(true, vec![ENTER]), (false, vec![DOWN, DOWN, ENTER])] {
            let mut world = World::asking(ApprovalMode::Off, menu("cargo test", None, 3));
            let id = world.offer().unwrap();
            assert!(world.finish().is_empty(), "nobody has answered yet");
            world.answer(id, allow);
            assert_eq!(world.finish(), keys);
            assert_eq!(world.heard, BTreeMap::from([(id, true)]));
            assert_eq!(world.offer(), None);
            let last = world.records.last().unwrap();
            assert_eq!(last.state, ApprovalState::Answered);
        }
    }

    // [queue.unsure]
    #[test]
    fn a_menu_is_offered_only_while_the_person_can_answer_all_of_it() {
        let whole = menu("cargo test", None, 3);
        let part = ApprovalRequest {
            shown: None,
            ..whole.clone()
        };
        assert_eq!(World::asking(ApprovalMode::Off, part).offer(), None);
        let long = "x".repeat(MAX_TEXT);
        let long = menu("cat", Some(&long), 3);
        assert_eq!(World::asking(ApprovalMode::Off, long).offer(), None);
        // A single choice can't be both.
        let alone = menu("cargo test", None, 1);
        assert_eq!(World::asking(ApprovalMode::Off, alone).offer(), None);
        // On the way back to the first choice, the pointer would pass one that lasts.
        let moved = ApprovalRequest {
            selected: 2,
            ..whole.clone()
        };
        assert_eq!(World::asking(ApprovalMode::Off, moved).offer(), None);

        let mut world = World::asking(ApprovalMode::Off, whole.clone());
        let first = world.offer();
        assert!(first.is_some());
        world.pass(Glitch::HalfDrawn);
        assert_eq!(world.offer(), first, "a half-drawn screen proves nothing");
        world.type_in_terminal();
        world.pass(Glitch::None);
        assert_eq!(world.offer(), None, "the person is at the terminal");

        let mut world = World::asking(ApprovalMode::Off, whole.clone());
        world.draw(Screen::OtherDialog);
        world.pass(Glitch::None);
        assert_eq!(world.offer(), None);
    }

    #[test]
    fn a_menu_that_vapor_reviews_is_offered_once_vapor_leaves_it_to_the_person() {
        let mut world = World::asking(ApprovalMode::Auto, menu("cargo test", None, 3));
        assert_eq!(world.offer(), None);
        judge_asks(&mut world, "Ask first.");
        assert!(world.offer().is_some());
    }

    fn judge_asks(world: &mut World, rationale: &str) {
        let id = world.approver.current_record().unwrap().approval_id.clone();
        let judge = ApprovalJudge {
            provider: ProviderKind::Claude,
            model: "opus".into(),
            account_id: AccountId("claude:home".into()),
        };
        let verdict = Verdict::Escalate {
            rationale: rationale.into(),
        };
        world
            .approver
            .judged(&id, Ok((verdict, judge)), 1_001)
            .unwrap();
        world.pass(Glitch::None);
    }

    #[test]
    fn a_menu_says_why_it_is_left_to_the_person() {
        let told = |world: &World| {
            let offer = world.answers.0.borrow().menu.clone().unwrap();
            let menu = offer.explained(offer.rules(Some("/Users/me"), || true));
            assert_eq!(
                Some(&menu.text),
                offer.request.shown.as_ref().map(|s| &s.text)
            );
            (menu.held, menu.care)
        };
        // The fixed rules name the risk, also while Vapor approves nothing.
        for (command, says, care) in [
            (
                "rm -rf ~/Documents",
                Some("outside the working folder"),
                true,
            ),
            ("git push --force origin main", Some("remote branch"), false),
            ("cargo test", None, false),
        ] {
            let world = World::asking(ApprovalMode::Off, menu(command, None, 3));
            let (held, needs_care) = told(&world);
            assert_eq!(held.is_some(), says.is_some(), "{command}");
            assert!(
                says.is_none_or(|says| held.unwrap().contains(says)),
                "{command}"
            );
            assert_eq!(needs_care, care, "{command}");
        }

        // Otherwise the judge's own words do.
        let mut world = World::asking(ApprovalMode::Auto, menu("cargo test", None, 3));
        judge_asks(&mut world, "It publishes a package.");
        assert_eq!(
            told(&world),
            (Some("It publishes a package.".into()), false)
        );

        // Rules that never finished prove nothing about a request.
        let offer = world.answers.0.borrow().menu.clone().unwrap();
        assert!(offer.rules(None, || false).is_none());
        let menu = offer.explained(None);
        assert_eq!((menu.held.as_deref(), menu.care), (Some(TOO_LONG), true));
    }

    // [queue.changed]
    #[test]
    fn an_answer_to_an_earlier_menu_presses_nothing() {
        let mut world = World::asking(ApprovalMode::Off, menu("cargo test", None, 3));
        let earlier = world.offer().unwrap();
        // The same command, asked for another reason.
        world.draw(asks(menu("cargo test", Some("Reason: Publish"), 3)));
        world.pass(Glitch::None);
        world.pass(Glitch::None);
        let later = world.offer().unwrap();
        assert_ne!(earlier, later);
        world.answer(earlier, true);
        assert_eq!(world.heard, BTreeMap::from([(earlier, false)]));
        assert!(world.finish().is_empty());
        assert_eq!(world.offer(), Some(later), "it still waits for an answer");
    }

    // [queue.answer-once]
    #[test]
    fn a_pending_answer_withdraws_the_menu_from_new_reports() {
        let mut world = World::asking(ApprovalMode::Off, menu("cargo test", None, 3));
        let id = world.offer().unwrap();
        world.answer(id, false);
        // A new reader has no record of the answer in flight.
        let reports = world.answers.subscribe();
        assert!(reports.borrow().menu.is_none());
        world.pass(Glitch::HalfDrawn);
        assert!(reports.borrow().took.is_none());
        world.pass(Glitch::None);
        assert_eq!(world.sent, Some(DOWN));
        assert!(reports.borrow().menu.is_none());
        world.take_key(Screen::Working);
        assert_eq!(world.finish(), [DOWN, ENTER]);
        assert_eq!(world.heard, BTreeMap::from([(id, true)]));
    }

    #[test]
    fn a_repeated_reply_cannot_overwrite_an_unsent_confirmation() {
        let answers = Answers::default();
        let reports = answers.subscribe();
        let mut offers = Offers::new(answers.clone());
        let request = menu("cargo test", None, 3);
        let at = || Some(100);
        assert_eq!(
            offers.step(at, Seen::Menu(&request, Asked::default())),
            None
        );
        let id = reports.borrow().menu.as_ref().unwrap().id;
        let answer = Answer::new(id, true, 100);
        answers.give(answer);
        assert_eq!(
            offers.step(at, Seen::Menu(&request, Asked::default())),
            Some(FolderStep::Confirm)
        );
        assert!(offers.written(Ok(true)));
        answers.give(answer);
        assert_eq!(reports.borrow().took, Some(Took { id, pressed: true }));
        assert_eq!(
            offers.step(at, Seen::Menu(&request, Asked::default())),
            None
        );
    }

    #[test]
    fn an_unfinished_redraw_cannot_extend_an_answer() {
        let mut world = World::asking(ApprovalMode::Off, menu("cargo test", None, 3));
        let id = world.offer().unwrap();
        world.answer(id, true);
        world.pass(Glitch::HalfDrawn);
        world.ms += 7_000;
        world.pass(Glitch::HalfDrawn);
        assert_eq!(world.heard.get(&id), Some(&false));
        assert!(world.finish().is_empty());
        assert_eq!(world.offer(), None);
    }

    #[test]
    fn an_answer_can_expire_while_waiting_for_the_writer() {
        for allow in [true, false] {
            let mut world = World::asking(ApprovalMode::Off, menu("cargo test", None, 2));
            let id = world.offer().unwrap();
            let issued = world.ms;
            world.answer(id, allow);
            if !allow {
                world.pass(Glitch::None);
                assert_eq!(world.sent, Some(DOWN));
                world.take_key(Screen::Working);
            }
            let Screen::Menu(request) = &world.screen else {
                unreachable!()
            };
            let key = world.approver.person_key(
                || Some(world.ms),
                ApprovalFrame::Visible(request, Duration::from_secs(1)),
                true,
                &TermModes::default(),
            );
            assert_eq!(key, Some(ENTER));
            assert!(
                !world
                    .approver
                    .person_key_current(|| Some(issued + Answer::LIFETIME_MS))
            );
            world.approver.person_key_written(Ok(false));
            world.hear();
            assert_eq!(world.heard.get(&id), Some(&false));
            assert!(world.finish().is_empty());
        }
    }

    // [queue.answer-once] The wrapper was asleep when the daemon sent Allow.
    #[test]
    fn waking_up_on_the_same_menu_cannot_renew_an_answer() {
        let mut world = World::asking(ApprovalMode::Off, menu("cargo test", None, 3));
        let id = world.offer().unwrap();
        let issued = Answer::new(id, true, world.ms);
        let reply = serde_json::to_vec(&issued).unwrap();
        world.asleep_ms += 8_000;
        world.answers.give(serde_json::from_slice(&reply).unwrap());
        assert!(world.finish().is_empty());
        assert_eq!(world.heard.get(&id), Some(&false));
        assert_eq!(world.offer(), None);
    }

    #[test]
    fn a_reject_cannot_resume_after_sleep_between_keys() {
        let mut world = World::asking(ApprovalMode::Off, menu("cargo test", None, 3));
        let id = world.offer().unwrap();
        world.answer(id, false);
        world.pass(Glitch::None);
        assert_eq!(world.sent, Some(DOWN));
        world.take_key(Screen::Working);
        world.asleep_ms += 8_000;
        assert!(world.finish().is_empty());
        assert_eq!(world.heard.get(&id), Some(&false));
    }

    #[test]
    fn setting_the_wall_clock_back_does_not_extend_an_answer() {
        let mut world = World::asking(ApprovalMode::Off, menu("cargo test", None, 3));
        let id = world.offer().unwrap();
        world.answer(id, true);
        world.asleep_ms += 8_000;
        world.wall_start -= 600;
        assert!(world.finish().is_empty());
        assert_eq!(world.heard.get(&id), Some(&false));
    }

    #[test]
    fn an_answer_gets_one_attempt() {
        // The write fails.
        let mut world = World::asking(ApprovalMode::Off, menu("cargo test", None, 3));
        let id = world.offer().unwrap();
        world.answer(id, true);
        world.pass(Glitch::Failed { arrived: false });
        assert_eq!(world.heard, BTreeMap::from([(id, false)]));
        assert!(world.finish().is_empty());
        assert_eq!(world.offer(), None);

        // The client never moves its pointer.
        let mut world = World::asking(ApprovalMode::Off, menu("cargo test", None, 3));
        let id = world.offer().unwrap();
        world.answer(id, false);
        world.pass(Glitch::None);
        assert_eq!(world.sent.take(), Some(DOWN));
        for _ in 0..500 {
            world.pass(Glitch::None);
            assert_eq!(world.sent, None, "a second arrow could overshoot");
        }
        world.type_in_terminal();
        world.pass(Glitch::None);
        assert_eq!(world.heard, BTreeMap::from([(id, false)]));
        assert!(world.finish().is_empty());
        assert_eq!(world.offer(), None);
    }
}
