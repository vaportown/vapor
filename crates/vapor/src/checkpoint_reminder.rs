// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::{autopilot::Observed, session_approval::Policy};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

pub(crate) const MESSAGE: &str = "Record the required Mission checkpoint for this pass. Preserve questions and blockers. Do not repeat completed actions.";

pub(crate) enum Verdict {
    Ready(String),
    Admitted,
    NotReady,
    Stop,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Action {
    None,
    Paste,
    Enter,
}

#[derive(Clone, Copy)]
pub(crate) struct Frame {
    pub seen: Observed,
    pub policy: Policy,
    pub input: u64,
    pub blocked: bool,
    pub epoch: u64,
    pub exact_draft: bool,
}

type Request = dyn Fn(u64, Option<String>) -> oneshot::Receiver<Verdict> + Send;

pub(crate) struct Reminder {
    request: Box<Request>,
    work: Option<(u64, Policy, u64)>,
    reply: Option<oneshot::Receiver<Verdict>>,
    last_request: Option<(Instant, u64)>,
    draft: Option<(String, u64)>,
    attempts: u8,
    next_check: Option<Instant>,
    done: bool,
}

impl Reminder {
    pub(crate) fn new(
        request: impl Fn(u64, Option<String>) -> oneshot::Receiver<Verdict> + Send + 'static,
    ) -> Self {
        Self {
            request: Box::new(request),
            work: None,
            reply: None,
            last_request: None,
            draft: None,
            attempts: 0,
            next_check: None,
            done: false,
        }
    }

    pub(crate) fn retire(&mut self) {
        self.done = true;
        self.reply = None;
        self.draft = None;
    }

    pub(crate) fn holds_composer(&self) -> bool {
        self.draft.is_some() || self.reply.is_some()
    }

    fn ask(&mut self, at: u64, seen: Observed, witness: Option<String>) {
        self.last_request = Some((seen.now, seen.now_ms));
        self.reply = Some((self.request)(at, witness));
    }

    /// Recheck at the writer as well as on the frame. A machine can sleep
    /// while the approved action waits for the terminal.
    pub(crate) fn request_current(&self, now: Instant, now_ms: u64) -> bool {
        self.last_request.is_some_and(|(started, wall)| {
            now.checked_duration_since(started)
                .is_some_and(|age| age < Duration::from_secs(10))
                && now_ms.checked_sub(wall).is_some_and(|age| age < 10_000)
        })
    }

    /// Drafting and Enter have separate host decisions. Enter requires an intervening
    /// redraw of the full expected composer and another successful, currently scoped read.
    pub(crate) fn tick(&mut self, frame: Frame) -> Action {
        let Frame {
            seen,
            policy,
            input,
            blocked,
            epoch,
            exact_draft,
        } = frame;
        if self.done {
            return Action::None;
        }
        if (self.last_request.is_some() && !self.request_current(seen.now, seen.now_ms))
            || blocked
            || seen.last_typed_ms.is_some()
            || self.work.is_some_and(|(_, p, g)| p != policy || g != input)
        {
            self.retire();
            return Action::None;
        }
        if !policy.enabled {
            return Action::None;
        }
        if seen.working {
            if self.attempts > 0 {
                self.retire();
            } else {
                self.work.get_or_insert((seen.now_ms, policy, input));
            }
            return Action::None;
        }
        let Some((after, _, _)) = self.work else {
            return Action::None;
        };
        if let Some((witness, paste_epoch)) = &self.draft {
            if !seen.clear_to_submit || (epoch != *paste_epoch && !exact_draft) {
                self.retire();
                return Action::None;
            }
            if epoch == *paste_epoch || !exact_draft {
                return Action::None;
            }
            if self.reply.is_none() {
                self.ask(after, seen, Some(witness.clone()));
                return Action::None;
            }
        } else {
            if !seen.at_empty_prompt || !seen.clear_to_submit {
                if self.reply.is_some() {
                    self.retire();
                }
                return Action::None;
            }
            if self.reply.is_none() {
                if self.next_check.is_none_or(|next| seen.now >= next) {
                    self.attempts += 1;
                    self.ask(after, seen, None);
                }
                return Action::None;
            }
        }
        let reply = self
            .reply
            .as_mut()
            .expect("a pending host query")
            .try_recv();
        if matches!(reply, Err(oneshot::error::TryRecvError::Empty)) {
            return Action::None;
        }
        self.reply = None;
        match reply {
            Ok(Verdict::Ready(witness)) if self.draft.is_none() => {
                self.draft = Some((witness, epoch));
                Action::Paste
            }
            Ok(Verdict::Admitted) if self.draft.is_some() => {
                self.retire();
                Action::Enter
            }
            Ok(Verdict::NotReady) if self.draft.is_none() && self.attempts < 4 => {
                self.next_check = Some(seen.now + Duration::from_secs(5));
                Action::None
            }
            _ => {
                self.retire();
                Action::None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn a_reminder_expires_between_the_frame_and_the_write() {
        let mut reminder = Reminder::new(|_, _| unreachable!());
        let start = Instant::now();
        let wall = 20_000;
        assert!(!reminder.request_current(start, wall));
        reminder.last_request = Some((start, wall));
        for (elapsed, at, valid) in [
            (0, wall, true),
            (9_999, wall + 9_999, true),
            (10_000, wall + 1, false),
            (1, wall + 10_000, false),
            (0, wall - 1, false),
        ] {
            let now = start + Duration::from_millis(elapsed);
            assert_eq!(reminder.request_current(now, at), valid);
        }
    }

    #[test]
    fn only_a_later_exact_composer_and_a_fresh_host_claim_can_send_one_enter() {
        for change in [
            "success",
            "modal",
            "new input",
            "new policy",
            "sleep",
            "reversed clock",
            "changed draft",
            "withdrawn",
        ] {
            let queries = Arc::new(Mutex::new(Vec::new()));
            let requests = queries.clone();
            let mut reminder = Reminder::new(move |after, witness| {
                let (tx, rx) = oneshot::channel();
                requests.lock().unwrap().push((after, witness, tx));
                rx
            });
            let mut f = Frame {
                seen: Observed {
                    now: Instant::now(),
                    now_ms: 2000,
                    at_empty_prompt: false,
                    working: true,
                    last_typed_ms: None,
                    clear_to_submit: false,
                },
                policy: Policy {
                    enabled: true,
                    revision: 3,
                },
                input: 0,
                blocked: false,
                epoch: 1,
                exact_draft: false,
            };
            assert_eq!(reminder.tick(f), Action::None);
            f.seen.working = false;
            f.seen.clear_to_submit = true;
            f.seen.at_empty_prompt = true;
            assert_eq!(reminder.tick(f), Action::None);
            let (after, witness, tx) = queries.lock().unwrap().pop().unwrap();
            assert_eq!((after, witness), (2000, None));
            assert!(tx.send(Verdict::Ready("revision".into())).is_ok());
            assert_eq!(reminder.tick(f), Action::Paste);
            assert_eq!(reminder.tick(f), Action::None);
            assert!(queries.lock().unwrap().is_empty());
            f.epoch = 2;
            f.seen.at_empty_prompt = false;
            f.exact_draft = true;
            if change == "modal" {
                f.blocked = true;
            }
            assert_eq!(reminder.tick(f), Action::None);
            if change == "modal" {
                assert!(queries.lock().unwrap().is_empty());
                continue;
            }
            let (_, witness, tx) = queries.lock().unwrap().pop().unwrap();
            assert_eq!(witness.as_deref(), Some("revision"));
            match change {
                "new input" => f.input += 1,
                "new policy" => f.policy.revision += 1,
                "sleep" => f.seen.now_ms += 120_000,
                "reversed clock" => f.seen.now_ms -= 1,
                "changed draft" => f.exact_draft = false,
                _ => {}
            }
            assert!(
                tx.send(if change == "withdrawn" {
                    Verdict::Stop
                } else {
                    Verdict::Admitted
                })
                .is_ok()
            );
            assert_eq!(
                reminder.tick(f),
                if change == "success" {
                    Action::Enter
                } else {
                    Action::None
                },
                "{change}"
            );
            assert!(!reminder.holds_composer());
            assert_eq!(reminder.tick(f), Action::None);
        }
    }
}
