// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Codex can keep a turn open while waiting for a network that has returned.
//! Only the wrapper that sent Escape can treat its acknowledgement as retryable.

use super::{
    CodexState, FailureKind, FailureRead, FailureReader, Observed, ScreenClassification,
    TurnFailure,
};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};
use vapor_proto::network::State;
use vapor_vt::{CodexEditor, codex_editor_at_width};

pub(super) type Probe = dyn Fn() -> Receiver<State> + Send + Sync;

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
    let mut above = lines[..editor]
        .iter()
        .rev()
        .map(|s| s.trim_end())
        .skip_while(|s| s.is_empty() || s.chars().all(|c| c == '─'));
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
        // The interruption notice can wrap under its own bullet.
        for row in std::iter::once(last).chain(above).take(3) {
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

#[derive(Default)]
pub(super) struct Recovery {
    phase: Phase,
    owner: Option<(Instant, u64, u64)>,
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Checking {
        next: Instant,
        request: Option<(u64, Receiver<State>)>,
        // First and most recent successful check in one uninterrupted run.
        online_since: Option<(u64, u64)>,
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

    /// The input generation, client, and automatic-help revision must all
    /// match through the two checks, Escape, the echo, and Enter.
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
        if frame == Frame::Other {
            self.phase = Phase::Idle;
            return None;
        }
        if !allowed {
            self.phase = Phase::Leave;
            return None;
        }
        if frame == Frame::Interrupted {
            if matches!(self.phase, Phase::Checking { .. }) {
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
        if !seen.working || matches!(self.phase, Phase::Interrupted { .. }) {
            self.phase = Phase::Leave;
        }
        if matches!(self.phase, Phase::Idle) {
            self.phase = Phase::Checking {
                next: now + interval,
                request: None,
                online_since: None,
            };
        }
        let Phase::Checking {
            next,
            request,
            online_since,
        } = &mut self.phase
        else {
            return None;
        };
        let Some((sent, reply)) = request else {
            if now >= *next {
                *request = Some((seen.now_ms, check()));
            }
            return None;
        };
        let fresh = matches!(seen.now_ms.checked_sub(*sent), Some(0..=10_000));
        let online = match reply.try_recv() {
            Err(TryRecvError::Empty) if fresh => return None,
            Ok(State::Online) => fresh,
            _ => false,
        };
        *request = None;
        *next = now + interval;
        if !online {
            *online_since = None;
            return None;
        }
        // A successful check from before sleep doesn't count after wake.
        let first = online_since.take().and_then(|(first, last)| {
            let gap = Duration::from_millis(seen.now_ms.checked_sub(last)?);
            (gap <= interval + Duration::from_secs(10)).then_some(first)
        });
        *online_since = Some((first.unwrap_or(seen.now_ms), seen.now_ms));
        first.map(|at_ms| TurnFailure {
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
        &self,
        now: Instant,
        reader: &mut FailureReader,
        output: Instant,
    ) -> FailureRead {
        let read = reader.continuation_failure(output);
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

#[cfg(test)]
mod tests {
    use super::*;
    use Frame::{Interrupted, Other, Waiting};
    use State::{Offline, Online, Unknown};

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
        for bad in [
            screen.replace("waiting for network", "2/5"),
            screen.replace("1h 09m 19s", "later"),
            screen.replace("esc to interrupt)", "esc to inter"),
            screen.replace("Connection failed:", "Tip:"),
            screen.replace("Ask Codex to do anything", "my draft"),
            screen.replace("»", "• Working (2s • esc to interrupt)\n\n»"),
            screen.replace("»", "• Queued follow-up inputs\n  ? 1 question\n»"),
        ] {
            assert_eq!(read(&bad, 160), Other, "{bad}");
        }
        let stopped = format!(
            "■ Conversation interrupted - tell the model what to do differently.\n  Something went wrong? Use /feedback.\n\n{EDITOR}"
        );
        assert_eq!(read(&stopped, 80), Interrupted);
        assert_eq!(read(&stopped.replace("■", "  ■"), 80), Other);
    }

    fn observe(
        recovery: &mut Recovery,
        owner: (Instant, u64, u64),
        at: u64,
        frame: Frame,
        allowed: bool,
        result: State,
    ) -> Option<TurnFailure> {
        let seen = Observed {
            now: owner.0 + Duration::from_secs(at),
            now_ms: at * 1000,
            at_empty_prompt: frame == Interrupted,
            working: frame == Waiting,
            last_typed_ms: None,
            clear_to_submit: frame == Interrupted,
        };
        recovery.observe(
            owner,
            frame,
            allowed,
            seen,
            Duration::from_secs(20),
            &move || {
                let (tx, rx) = std::sync::mpsc::channel();
                tx.send(result).unwrap();
                rx
            },
        )
    }

    // [settings.now]
    #[test]
    fn only_two_fresh_successes_can_authorize_a_single_escape() {
        let mut recovery = Recovery::default();
        let owner = (Instant::now(), 1, 1);
        let mut wait = |at, result| observe(&mut recovery, owner, at, Waiting, true, result);
        assert!(wait(0, Online).is_none());
        for (at, result) in [
            (20, Online),
            (40, Unknown),
            (60, Online),
            (80, Offline),
            (100, Online),
            (200, Online),
        ] {
            assert!(wait(at, result).is_none());
            assert!(wait(at, result).is_none());
        }
        assert!(wait(220, Online).is_none());
        let failure = wait(220, Online).unwrap();
        assert_eq!(failure.at_ms, 200_000);
        recovery.escaped(failure, true, owner.0 + Duration::from_secs(220));
        assert!(observe(&mut recovery, owner, 221, Waiting, true, Online).is_none());
        assert!(observe(&mut recovery, owner, 222, Interrupted, true, Online).is_none());
        assert!(matches!(recovery.phase, Phase::Interrupted { .. }));
        observe(&mut recovery, owner, 223, Other, true, Online);
        assert!(!recovery.pending());
    }

    // [settings.now]
    #[test]
    fn input_settings_and_a_natural_recovery_discard_an_in_flight_check() {
        let start = Instant::now();
        let owner = (start, 1, 1);
        for (at, frame, input, revision, allowed) in [
            (40, Waiting, 2, 1, true),
            (40, Waiting, 1, 2, true),
            (40, Waiting, 1, 1, false),
            (40, Other, 1, 1, true),
            (51, Waiting, 1, 1, true),
            (40, Interrupted, 1, 1, true),
        ] {
            let mut recovery = Recovery::default();
            for t in [0, 20, 20, 40] {
                assert!(observe(&mut recovery, owner, t, Waiting, true, Online).is_none());
            }
            let owner = (start, input, revision);
            assert!(observe(&mut recovery, owner, at, frame, allowed, Online).is_none());
            observe(&mut recovery, owner, 52, Interrupted, true, Online);
            assert!(!matches!(recovery.phase, Phase::Interrupted { .. }));
        }
    }
}
