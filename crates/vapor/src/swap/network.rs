// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A stuck Codex turn needs Escape. A failed workspace lookup already
//! ended the turn. Both wait for several answers in a row from the subscription host.

use super::{
    CodexState, FailureKind, FailureRead, FailureReader, Observed, ScreenClassification,
    TurnFailure,
};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};
use vapor_proto::network::State;
use vapor_vt::{CodexEditor, codex_editor_at_width};

pub(super) type Probe = dyn Fn() -> Receiver<State> + Send + Sync;

// Answers in a row, 20 seconds apart. Two are enough for a turn that has already ended.
const ANSWERS_BEFORE_RETRY: u32 = 2;
// A waiting Codex tries again by itself, with pauses of at most 60 seconds. Interrupt it only
// if it still waits after its host has answered for longer than that.
const ANSWERS_BEFORE_ESCAPE: u32 = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Frame {
    #[default]
    Other,
    Waiting,
    Interrupted,
}

// Inspect only the block immediately above Main's editor. A retry counter,
// a quoted error, a queued question, or an incomplete key hint can't authorize Esc.
pub(super) fn frame(class: ScreenClassification, lines: &[String], cols: usize) -> Frame {
    let ScreenClassification::Codex(state) = class else {
        return Frame::Other;
    };
    let Some(editor) = lines.iter().rposition(|l| l.starts_with(['›', '»'])) else {
        return Frame::Other;
    };
    // From 30 seconds into a turn, Codex can show a tip below the error, always on one line.
    let mut above = lines[..editor]
        .iter()
        .rev()
        .map(|s| s.trim_end())
        .skip_while(|s| s.is_empty() || s.chars().all(|c| c == '─') || s.starts_with("  └ Tip: "));
    let Some(last) = above.next() else {
        return Frame::Other;
    };
    if state == CodexState::Working
        && last.starts_with("  └ Connection failed: ")
        && let Some(status) = above.next()
        && let Some(activity) = status.strip_prefix(['•', '◦'])
        && (activity.starts_with(" Reconnecting... waiting for network (")
            || activity.starts_with(" Reconnecting… waiting for network ("))
        && status.ends_with("esc to interrupt)")
        && status.matches('(').count() == 1
        && crate::autopilot::codex_activity_row(&status.chars().collect::<Vec<_>>(), true)
        && codex_editor_at_width(lines, Some(cols)) == Some(CodexEditor::Empty)
    {
        return Frame::Waiting;
    }
    if matches!(state, CodexState::EmptyInputBox | CodexState::Unknown) {
        let above = std::iter::once(last).chain(above);
        if ends_with(
            above.clone(),
            "■ Conversation interrupted - use /feedback if something went wrong",
        ) {
            return Frame::Interrupted;
        }
        // The older notice can wrap under its own bullet.
        for row in above.take(3) {
            if row == "■ Conversation interrupted"
                || row.starts_with(
                    "■ Conversation interrupted - tell the model what to do differently.",
                )
            {
                return Frame::Interrupted;
            }
            if !row.starts_with("  ") {
                break;
            }
        }
    }
    Frame::Other
}

/// Whether the rows, read upward, end with this notice. A narrow pane wraps it at the left margin.
fn ends_with<'a>(rows: impl Iterator<Item = &'a str>, notice: &str) -> bool {
    let mut rest = notice;
    for row in rows {
        match rest.strip_suffix(row) {
            Some("") => return true,
            Some(start) if !row.is_empty() => rest = start.trim_end(),
            _ => return false,
        }
    }
    false
}

#[derive(Default)]
pub(super) struct Recovery {
    phase: Phase,
    owner: Option<(Instant, u64, u64)>,
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Checking(Checks),
    Routing {
        id: String,
        eligible_ms: u64,
        checks: Checks,
        verified_ms: Option<u64>,
    },
    Escaped {
        failure: TurnFailure,
        until: Instant,
    },
    Interrupted {
        failure: TurnFailure,
        until: Instant,
    },
    // A write of uncertain outcome or a person taking over rules out another Esc.
    Leave,
}

struct Checks {
    next: Instant,
    request: Option<(u64, Receiver<State>)>,
    // An unbroken run of successful checks: the first, the latest, and how many there are.
    online: Option<(u64, u64, u32)>,
    // How many of them it takes.
    needed: u32,
}

fn confirmed_interrupt(records: &str) -> bool {
    // An abort also sets disputed_completion. It is expected only after our
    // Escape. A new turn, an open question, or a partial record vetoes retry.
    let status = vapor_providers::codex::turn_status(records);
    records.ends_with('\n') && status.aborted && !status.has_pending_question
}

impl Recovery {
    pub(super) fn pending(&self) -> bool {
        !matches!(self.phase, Phase::Idle)
    }

    /// Between our Escape and the notice, Codex can report that it's idle, clear its status
    /// line, or show "Working" again for a moment. None of these is a person taking over.
    fn expects_notice(&self, now: Instant) -> bool {
        matches!(self.phase, Phase::Escaped { until, .. } if now <= until)
    }

    pub(super) fn checking_route(&self) -> bool {
        matches!(self.phase, Phase::Routing { .. })
    }

    pub(super) fn route_ready(&self) -> bool {
        matches!(
            self.phase,
            Phase::Routing {
                verified_ms: Some(_),
                ..
            }
        )
    }

    // The ordinary idle reader has verified the writer, the turn, and the
    // retry budget. Repeated reads must leave the same probe in flight.
    pub(super) fn check_route(
        &mut self,
        owner: (Instant, u64, u64),
        id: String,
        now: Instant,
        eligible_ms: u64,
    ) {
        if self.owner == Some(owner)
            && matches!(&self.phase, Phase::Routing { id: pending, .. } if pending == &id)
        {
            return;
        }
        self.owner = Some(owner);
        self.phase = Phase::Routing {
            id,
            eligible_ms,
            checks: Checks::new(now, ANSWERS_BEFORE_RETRY),
            verified_ms: None,
        };
    }

    /// The input generation, client, and automatic-help revision must all
    /// match through the checks, Escape, the echo, and Enter.
    pub(super) fn observe(
        &mut self,
        owner: (Instant, u64, u64),
        frame: Frame,
        allowed: bool,
        seen: Observed,
        interval: Duration,
        check: &Probe,
    ) -> Option<TurnFailure> {
        let now = seen.now;
        if self.owner != Some(owner) {
            if self.owner.is_some_and(|old| old.0 == owner.0) && !matches!(self.phase, Phase::Idle)
            {
                self.phase = Phase::Leave;
            } else {
                self.phase = Phase::Idle;
            }
            self.owner = Some(owner);
        }
        if let Phase::Routing {
            checks,
            verified_ms,
            ..
        } = &mut self.phase
        {
            // After the paste, the ordinary Enter guard checks the exact
            // echo. Before it, only the empty editor can keep the probe.
            if !allowed
                || frame != Frame::Other
                || seen.working
                || !seen.clear_to_submit
                || (verified_ms.is_none() && !seen.at_empty_prompt)
                || verified_ms.is_some_and(|at| !fresh(seen.now_ms, at))
            {
                self.phase = Phase::Idle;
            } else if verified_ms.is_none() && checks.poll(seen, interval, check).is_some() {
                *verified_ms = Some(seen.now_ms);
            }
            return None;
        }
        if frame == Frame::Other {
            if !allowed || !self.expects_notice(now) {
                self.phase = Phase::Idle;
            }
            return None;
        }
        if !allowed {
            self.phase = Phase::Leave;
            return None;
        }
        if frame == Frame::Interrupted {
            if matches!(self.phase, Phase::Checking(_)) {
                self.phase = Phase::Leave;
            }
            if let Phase::Escaped { failure, until } = &self.phase
                && seen.at_empty_prompt
                && seen.clear_to_submit
                && now <= *until
            {
                self.phase = Phase::Interrupted {
                    failure: failure.clone(),
                    until: *until,
                };
            }
            return None;
        }
        if !(seen.working || self.expects_notice(now))
            || matches!(self.phase, Phase::Interrupted { .. })
        {
            self.phase = Phase::Leave;
        }
        if matches!(self.phase, Phase::Idle) {
            self.phase = Phase::Checking(Checks::new(now + interval, ANSWERS_BEFORE_ESCAPE));
        }
        let Phase::Checking(checks) = &mut self.phase else {
            return None;
        };
        checks.poll(seen, interval, check).map(|at_ms| TurnFailure {
            id: format!("codex-network-{at_ms}"),
            at_ms,
            kind: FailureKind::Transient,
            recent: 1,
            summary: "Codex lost its network connection.".into(),
        })
    }

    pub(super) fn escaped(&mut self, failure: TurnFailure, sent: bool, now: Instant) {
        self.phase = if sent {
            Phase::Escaped {
                failure,
                until: now + Duration::from_secs(30),
            }
        } else {
            Phase::Leave
        };
    }

    pub(super) fn read(
        &mut self,
        now: Instant,
        reader: &mut FailureReader,
        output: Instant,
    ) -> FailureRead {
        let read = reader.continuation_failure(output);
        if let Phase::Routing {
            id,
            eligible_ms,
            verified_ms,
            ..
        } = &self.phase
            && let FailureRead::Ready(latest) = &read
        {
            if let Some(failure) = latest
                && failure.kind == FailureKind::CodexRouting
                && &failure.id == id
            {
                return if verified_ms.is_some() {
                    FailureRead::Reconnected {
                        failure: failure.clone(),
                        eligible_ms: *eligible_ms,
                    }
                } else {
                    FailureRead::Ready(None)
                };
            } else {
                self.phase = Phase::Idle;
            }
        }
        if let Phase::Interrupted { failure, until } = &self.phase
            && now <= *until
            && matches!(read, FailureRead::Ready(None))
        {
            // A fresh reply or another request in the writer can precede
            // the redraw. Check it again before both paste and Enter.
            if let Some(path) = reader.last_verified_codex.as_deref() {
                let Ok(tail) = super::read_turn_tail(vapor_proto::ProviderKind::Codex, path) else {
                    return read;
                };
                if !confirmed_interrupt(tail.records()) || !tail.revision().unchanged() {
                    return read;
                }
            }
            return FailureRead::Ready(Some(failure.clone()));
        }
        read
    }
}

fn fresh(now: u64, sent: u64) -> bool {
    matches!(now.checked_sub(sent), Some(0..=10_000))
}

impl Checks {
    fn new(next: Instant, needed: u32) -> Self {
        Self {
            next,
            request: None,
            online: None,
            needed,
        }
    }

    fn poll(&mut self, seen: Observed, interval: Duration, check: &Probe) -> Option<u64> {
        let Some((sent, reply)) = &self.request else {
            if seen.now >= self.next {
                self.request = Some((seen.now_ms, check()));
            }
            return None;
        };
        let fresh = fresh(seen.now_ms, *sent);
        let online = match reply.try_recv() {
            Err(TryRecvError::Empty) if fresh => return None,
            Ok(State::Online) => fresh,
            _ => false,
        };
        self.request = None;
        self.next = seen.now + interval;
        if !online {
            self.online = None;
            return None;
        }
        // A successful check from before sleep doesn't count after wake.
        let earlier = self.online.take().and_then(|(first, last, count)| {
            let gap = Duration::from_millis(seen.now_ms.checked_sub(last)?);
            (gap <= interval + Duration::from_secs(10)).then_some((first, count))
        });
        let (first, count) = earlier.map_or((seen.now_ms, 1), |(first, n)| (first, n + 1));
        self.online = Some((first, seen.now_ms, count));
        (count >= self.needed).then_some(first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Frame::{Interrupted, Other, Waiting};
    use State::{Offline, Online, Unknown};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    const WAIT: &str = "• Reconnecting... waiting for network (1h 09m 19s • esc to interrupt)\n  └ Connection failed: error sending request";
    const EDITOR: &str = "» Ask Codex to do anything\n\n  GPT-6.3 Astra max · ~/work · Review build · Main [default]\n  ← for agents · ? for shortcuts · ⌃/ for side";

    #[test]
    fn a_later_request_or_an_incomplete_record_cancels_the_retry() {
        let abort =
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"turn_aborted\",\"turn_id\":\"t1\"}}\n";
        assert!(confirmed_interrupt(abort));
        assert!(!confirmed_interrupt(&format!("{abort}{{")));
        let new =
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"t2\"}}\n";
        assert!(!confirmed_interrupt(&format!("{abort}{new}")));
    }

    #[test]
    fn only_the_active_network_wait_above_an_empty_editor_counts() {
        let read = |text: &str, cols| {
            let rows: Vec<_> = text.lines().map(str::to_owned).collect();
            let class =
                vapor_vt::classify_lines(vapor_vt::ProviderKind::Codex, &rows, Some(cols), None);
            frame(class, &rows, cols)
        };
        let screen = format!("{WAIT}\n\n{EDITOR}");
        assert_eq!(read(&screen, 160), Waiting);
        assert_eq!(
            read(&screen.replace("• Reconnecting...", "◦ Reconnecting…"), 80),
            Waiting
        );
        let tip = format!("{WAIT}\n  └ Tip: Press f3 to search this conversation.\n\n{EDITOR}");
        assert_eq!(read(&tip, 160), Waiting);
        for bad in [
            screen.replace("waiting for network", "2/5"),
            screen.replace("1h 09m 19s", "later"),
            screen.replace("esc to interrupt)", "esc to inter"),
            screen.replace("Connection failed:", "Tip:"),
            tip.replace("Connection failed:", "Retrying:"),
            screen.replace("Ask Codex to do anything", "my draft"),
            screen.replace("»", "• Working (2s • esc to interrupt)\n\n»"),
            screen.replace("»", "• Queued follow-up inputs\n  ? 1 question\n»"),
            // Escape would pause this goal, or only end INSERT mode.
            screen.replace("⌃/ for side", "⌃/ for side     Pursuing goal (3m)"),
            screen.replace("⌃/ for side", "⌃/ for side     INSERT"),
        ] {
            assert_eq!(read(&bad, 160), Other, "{bad}");
        }
        for notice in [
            "■ Conversation interrupted - tell the model what to do differently.\n  Something went wrong? Use /feedback.",
            "■ Conversation interrupted - use /feedback if something went wrong",
            "■ Conversation interrupted - use /feedback if something went\nwrong",
        ] {
            let stopped = format!("{notice}\n\n{EDITOR}");
            assert_eq!(read(&stopped, 65), Interrupted, "{notice}");
            assert_eq!(read(&stopped.replace("■", "  ■"), 65), Other);
            assert_eq!(read(&format!("{notice}\n\n• Done\n\n{EDITOR}"), 65), Other);
        }
        for bad in [
            "■ Conversation interrupted - use /feedback if something went",
            "• Something went\nwrong",
        ] {
            assert_eq!(read(&format!("{bad}\n\n{EDITOR}"), 65), Other, "{bad}");
        }
    }

    fn observe(
        recovery: &mut Recovery,
        owner: (Instant, u64, u64),
        at: u64,
        frame: Frame,
        allowed: bool,
        result: State,
    ) -> Option<TurnFailure> {
        observe_status(
            recovery,
            owner,
            at,
            (frame, frame == Waiting),
            allowed,
            result,
        )
    }

    /// Codex can report that it's idle while the screen still shows the wait.
    fn observe_status(
        recovery: &mut Recovery,
        owner: (Instant, u64, u64),
        at: u64,
        status: (Frame, bool),
        allowed: bool,
        result: State,
    ) -> Option<TurnFailure> {
        observe_clocks(recovery, owner, (at, at), status, allowed, &move || {
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(result).unwrap();
            rx
        })
    }

    /// Both clocks in seconds. Only the second one goes on while the computer sleeps.
    fn observe_clocks(
        recovery: &mut Recovery,
        owner: (Instant, u64, u64),
        (awake, clock): (u64, u64),
        (frame, working): (Frame, bool),
        allowed: bool,
        check: &Probe,
    ) -> Option<TurnFailure> {
        let seen = Observed {
            now: owner.0 + Duration::from_secs(awake),
            now_ms: clock * 1000,
            at_empty_prompt: frame != Waiting,
            working,
            last_typed_ms: None,
            clear_to_submit: !working,
        };
        recovery.observe(owner, frame, allowed, seen, Duration::from_secs(20), check)
    }

    /// A turn that waits for the network from second 0.
    struct Wait {
        recovery: Recovery,
        owner: (Instant, u64, u64),
        /// Checks that Vapor has started.
        started: Arc<AtomicU32>,
        /// How far the clock is ahead of the seconds awake.
        ahead: u64,
    }

    impl Wait {
        fn new() -> Self {
            let mut wait = Self {
                recovery: Recovery::default(),
                owner: (Instant::now(), 1, 1),
                started: Arc::default(),
                ahead: 0,
            };
            assert!(wait.look(0, None).is_none());
            wait
        }

        /// Looks at the waiting turn once. Without an answer, a check never ends.
        fn look(&mut self, at: u64, answer: Option<State>) -> Option<TurnFailure> {
            let started = Arc::clone(&self.started);
            let (clocks, wait) = ((at, at + self.ahead), (Waiting, true));
            observe_clocks(
                &mut self.recovery,
                self.owner,
                clocks,
                wait,
                true,
                &move || {
                    started.fetch_add(1, Ordering::Relaxed);
                    let (tx, rx) = std::sync::mpsc::channel();
                    match answer {
                        Some(state) => tx.send(state).unwrap(),
                        None => std::mem::forget(tx),
                    }
                    rx
                },
            )
        }

        /// The next check starts at this second, and not before.
        fn check(&mut self, at: u64, answer: Option<State>) -> Option<TurnFailure> {
            let before = self.started.load(Ordering::Relaxed);
            for (at, started) in [(at - 1, before), (at, before + 1)] {
                assert!(self.look(at, answer).is_none());
                assert_eq!(self.started.load(Ordering::Relaxed), started, "at {at}");
            }
            self.look(at, answer)
        }

        fn four_answers(&mut self, from: u64) {
            for at in [from, from + 20, from + 40, from + 60] {
                assert!(self.check(at, Some(Online)).is_none());
            }
        }
    }

    // [settings.now] Even enough answers grant no permission to send
    // Escape to an idle editor or to submit a different turn.
    #[test]
    fn lookup_checks_belong_to_one_untouched_turn() {
        let start = Instant::now();
        let owner = (start, 1, 1);
        let in_flight = || {
            let mut recovery = Recovery::default();
            recovery.check_route(owner, "first".into(), start, 0);
            for at in [0, 0, 20] {
                assert!(observe(&mut recovery, owner, at, Other, true, Online).is_none());
                assert!(!recovery.route_ready());
            }
            recovery
        };
        for (input, revision, allowed, frame) in [
            (2, 1, true, Other),
            (1, 2, true, Other),
            (1, 1, false, Other),
            (1, 1, true, Waiting),
            (1, 1, true, Interrupted),
        ] {
            let mut recovery = in_flight();
            let changed = (start, input, revision);
            assert!(observe(&mut recovery, changed, 20, frame, allowed, Online).is_none());
            assert!(!recovery.checking_route());
        }
        let mut recovery = in_flight();
        recovery.check_route(owner, "first".into(), start, 20_000);
        assert!(observe(&mut recovery, owner, 20, Other, true, Online).is_none());
        assert!(recovery.route_ready());
        recovery.check_route(owner, "second".into(), start, 20_000);
        assert!(!recovery.route_ready());

        let mut stale = in_flight();
        assert!(observe(&mut stale, owner, 20, Other, true, Online).is_none());
        assert!(stale.route_ready());
        assert!(observe(&mut stale, owner, 31, Other, true, Online).is_none());
        assert!(!stale.route_ready());
    }

    // [sessions.by-hand] Codex usually goes on by itself before the fifth answer.
    #[test]
    fn only_five_fresh_answers_in_a_row_can_authorize_a_single_escape() {
        let apart = crate::autopilot::Pace::default().idle_recheck;
        assert_eq!(apart * (ANSWERS_BEFORE_ESCAPE - 1), Duration::from_secs(80));
        let mut wait = Wait::new();
        wait.four_answers(20);
        assert!(wait.check(100, Some(Unknown)).is_none());
        wait.four_answers(120);
        assert!(wait.check(200, Some(Offline)).is_none());
        wait.four_answers(220);
        // No answer comes within ten seconds.
        assert!(wait.check(300, None).is_none());
        assert!(wait.look(311, None).is_none());
        wait.four_answers(331);
        // The computer sleeps for eight hours between two checks.
        wait.ahead += 8 * 3600;
        wait.four_answers(411);
        // It sleeps during a check. That answer doesn't count.
        assert!(wait.look(491, Some(Online)).is_none());
        wait.ahead += 8 * 3600;
        assert!(wait.look(492, Some(Online)).is_none());
        wait.four_answers(512);
        // Someone sets the clock back by an hour.
        wait.ahead -= 3600;
        wait.four_answers(592);
        // An answer 31 seconds after the last one is the first of a new run.
        assert!(wait.look(673, Some(Online)).is_none());
        assert!(wait.look(683, Some(Online)).is_none());
        // One 30 seconds after the last one still belongs to the run.
        assert!(wait.look(703, Some(Online)).is_none());
        assert!(wait.look(713, Some(Online)).is_none());
        for at in [733, 753] {
            assert!(wait.check(at, Some(Online)).is_none());
        }
        // The retry policy can turn down the fifth answer. Each later one counts too.
        let first = (683 + wait.ahead) * 1000;
        assert_eq!(wait.check(773, Some(Online)).unwrap().at_ms, first);
        let failure = wait.check(793, Some(Online)).unwrap();
        assert_eq!(failure.at_ms, first);

        let Wait {
            mut recovery,
            owner,
            ..
        } = wait;
        recovery.escaped(failure, true, owner.0 + Duration::from_secs(793));
        for working in [true, false] {
            let seen = (Waiting, working);
            assert!(observe_status(&mut recovery, owner, 794, seen, true, Online).is_none());
        }
        assert!(observe(&mut recovery, owner, 795, Interrupted, true, Online).is_none());
        assert!(matches!(recovery.phase, Phase::Interrupted { .. }));
        observe(&mut recovery, owner, 796, Other, true, Online);
        assert!(!recovery.pending());
    }

    // [sessions.by-hand]
    #[test]
    fn after_escape_the_notice_has_30_seconds_to_appear() {
        let start = Instant::now();
        let owner = (start, 1, 1);
        let escaped = || {
            let mut recovery = Recovery {
                owner: Some(owner),
                ..Recovery::default()
            };
            let failure = TurnFailure {
                id: "codex-network-0".into(),
                at_ms: 0,
                kind: FailureKind::Transient,
                recent: 1,
                summary: String::new(),
            };
            recovery.escaped(failure, true, start);
            recovery
        };
        for (at, seen, input, revision, allowed, waits) in [
            (1, (Waiting, false), 1, 1, true, true),
            (1, (Other, false), 1, 1, true, true),
            (1, (Other, true), 1, 1, true, true),
            (1, (Waiting, false), 2, 1, true, false),
            (1, (Other, false), 2, 1, true, false),
            (1, (Waiting, false), 1, 2, true, false),
            (1, (Waiting, false), 1, 1, false, false),
            (1, (Other, false), 1, 1, false, false),
            (1, (Other, true), 1, 1, false, false),
            (30, (Other, true), 1, 1, true, true),
            (31, (Waiting, false), 1, 1, true, false),
            (31, (Other, false), 1, 1, true, false),
            (31, (Other, true), 1, 1, true, false),
        ] {
            let mut recovery = escaped();
            let owner = (start, input, revision);
            assert!(observe_status(&mut recovery, owner, at, seen, allowed, Online).is_none());
            assert_eq!(matches!(recovery.phase, Phase::Escaped { .. }), waits);
            assert!(observe(&mut recovery, owner, 2, Interrupted, true, Online).is_none());
            assert_eq!(matches!(recovery.phase, Phase::Interrupted { .. }), waits);
        }
        let mut late = escaped();
        assert!(observe(&mut late, owner, 31, Interrupted, true, Online).is_none());
        assert!(!matches!(late.phase, Phase::Interrupted { .. }));
        // Without the notice, Vapor doesn't press Escape again.
        let mut never = escaped();
        for at in 1..300 {
            assert!(observe(&mut never, owner, at, Waiting, true, Online).is_none());
        }
    }

    // [settings.now] [sessions.by-hand]
    #[test]
    fn input_settings_and_a_natural_recovery_discard_an_in_flight_check() {
        for (at, seen, input, revision, allowed, escape) in [
            (100, (Waiting, true), 2, 1, true, None),
            (100, (Waiting, true), 1, 2, true, None),
            (100, (Waiting, true), 1, 1, false, None),
            (100, (Waiting, false), 1, 1, true, None),
            (100, (Interrupted, false), 1, 1, true, None),
            // The next wait, and a wait whose check took too long, need five new answers.
            (100, (Other, false), 1, 1, true, Some(206)),
            (111, (Waiting, true), 1, 1, true, Some(216)),
        ] {
            let mut wait = Wait::new();
            wait.four_answers(20);
            assert!(wait.look(100, Some(Online)).is_none());
            wait.owner = (wait.owner.0, input, revision);
            let (recovery, owner) = (&mut wait.recovery, wait.owner);
            assert!(observe_status(recovery, owner, at, seen, allowed, Online).is_none());
            let next = (at + 1..400).find(|at| wait.look(*at, Some(Online)).is_some());
            assert_eq!(next, escape);
            // This notice doesn't come from Vapor's Escape.
            observe(&mut wait.recovery, owner, 400, Interrupted, true, Online);
            assert!(!matches!(wait.recovery.phase, Phase::Interrupted { .. }));
            // Once this wait is over, Vapor watches the next one.
            assert!(observe(&mut wait.recovery, owner, 401, Other, true, Online).is_none());
            assert!((402..600).any(|at| wait.look(at, Some(Online)).is_some()));
        }
    }
}
