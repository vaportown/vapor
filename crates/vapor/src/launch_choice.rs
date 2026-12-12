// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Content-free launch-choice receipts. A tracker lives on one child PTY.
//! Folder/account text stays in that child’s in-memory screen comparison.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use std::time::Instant;
use tokio::sync::mpsc;
use vapor_proto::session_approval::{
    LaunchChoiceKind as Kind, LaunchChoicePhase as Phase, MAX_LAUNCH_CHOICES,
};
use vapor_vt::{AccountCopyQuestion, AccountCopyStage, FolderQuestion};

#[derive(Clone)]
pub(crate) struct Audit {
    pub ready: Arc<AtomicBool>,
    next: Arc<AtomicU32>,
    tx: mpsc::Sender<Observation>,
}

#[derive(Clone, Copy)]
pub(crate) struct Observation {
    pub ordinal: u32,
    pub kind: Kind,
    pub phase: Phase,
}

impl Audit {
    pub(crate) fn new() -> (Self, mpsc::Receiver<Observation>) {
        let (tx, rx) = mpsc::channel(64);
        (
            Self {
                ready: Arc::new(AtomicBool::new(false)),
                next: Arc::new(AtomicU32::new(0)),
                tx,
            },
            rx,
        )
    }
    fn open(&self, kind: Kind) -> Option<Observation> {
        if !self.ready.load(Ordering::Acquire) {
            return None;
        }
        let n = self
            .next
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < MAX_LAUNCH_CHOICES).then_some(n + 1)
            })
            .ok()?;
        Some(Observation {
            ordinal: n + 1,
            kind,
            phase: Phase::Presented,
        })
    }
}

#[derive(PartialEq)]
enum Question {
    Folder(FolderQuestion),
    Copy(AccountCopyQuestion),
}
impl Question {
    fn read(folder: Option<&FolderQuestion>, copy: Option<&AccountCopyQuestion>) -> Option<Self> {
        // Pointer movement is progress within the same prompt. A new folder, login,
        // option set or copy stage is a different prompt, even on the same child.
        match (folder, copy) {
            (Some(f), None) => {
                let mut f = f.clone();
                f.selected = 0;
                Some(Self::Folder(f))
            }
            (None, Some(c)) => {
                let mut c = c.clone();
                c.selected = 0;
                Some(Self::Copy(c))
            }
            _ => None,
        }
    }
    fn kind(&self) -> Kind {
        match self {
            Self::Folder(_) => Kind::FolderTrust,
            Self::Copy(c) if c.stage == AccountCopyStage::OtherAccount => Kind::CopyConversation,
            Self::Copy(_) => Kind::ConfirmCopy,
        }
    }
}

struct Pending {
    question: Question,
    observation: Observation,
    audit: Audit,
    // Once true the entered choice never becomes another automatic answer.
    ended: bool,
    write: Option<(Instant, u64)>,
}
impl Pending {
    fn emit(&mut self, phase: Phase) {
        if self.ended || (phase == Phase::WaitingForPerson && self.observation.phase == phase) {
            return;
        }
        self.observation.phase = phase;
        self.ended = !matches!(
            phase,
            Phase::Presented | Phase::WaitingForPerson | Phase::InputWritten
        );
        // Failure to record a preceding phase must not manufacture a later one.
        if self.audit.tx.try_send(self.observation).is_err() {
            self.ended = true;
        }
    }
    fn end(&mut self, advanced: bool, input: u64) {
        let phase = match self.write {
            Some((_, unchanged)) if advanced && input == unchanged => Phase::ClientAdvanced,
            Some(_) => Phase::OutcomeUnknown,
            None => Phase::Withdrawn,
        };
        self.emit(phase);
    }
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.end(false, 0);
    }
}

#[derive(Default)]
pub(crate) struct Tracker(Option<Pending>);

impl Tracker {
    pub(crate) fn observe(
        &mut self,
        audit: Option<&Audit>,
        folder: Option<&FolderQuestion>,
        copy: Option<&AccountCopyQuestion>,
        advanced: bool,
        changed: Instant,
        input: u64,
    ) {
        let Some(audit) = audit else {
            return;
        };
        if folder.is_none() && copy.is_none() && !advanced {
            return;
        }
        let next = Question::read(folder, copy);
        if self.0.as_ref().map(|p| &p.question) == next.as_ref() {
            return;
        }
        if let Some(mut old) = self.0.take() {
            // Only a later, complete recognized frame can confirm client progress.
            // On the two-step copy UI the confirmation must name the same login.
            let same_copy = matches!((&old.question,&next), (Question::Copy(a),Some(Question::Copy(b)))
                if a.stage==AccountCopyStage::OtherAccount && b.stage==AccountCopyStage::ConfirmCopy && a.login==b.login);
            let later = old.write.is_some_and(|(written, _)| changed > written);
            old.end(later && ((advanced && next.is_none()) || same_copy), input);
        }
        if let Some(question) = next
            && let Some(observation) = audit.open(question.kind())
        {
            let mut pending = Pending {
                question,
                observation,
                audit: audit.clone(),
                ended: false,
                write: None,
            };
            pending.emit(Phase::Presented);
            self.0 = Some(pending);
        }
    }

    pub(crate) fn waiting(&mut self) {
        if let Some(p) = self.0.as_mut()
            && p.write.is_none()
        {
            p.emit(Phase::WaitingForPerson);
        }
    }

    pub(crate) fn entered(&mut self, result: &std::io::Result<bool>, input: u64) {
        if let Some(p) = self.0.as_mut()
            && !p.ended
            && p.write.is_none()
        {
            if matches!(result, Ok(true)) {
                p.write = Some((Instant::now(), input));
                p.emit(Phase::InputWritten);
            } else if matches!(result, Ok(false)) {
                p.emit(Phase::Withdrawn);
            } else {
                p.emit(Phase::OutcomeUnknown);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn folder(text: &str, selected: usize) -> FolderQuestion {
        FolderQuestion {
            provider: vapor_vt::ProviderKind::ClaudeCode,
            folders: vec![text.into()],
            selected,
            accept: 1,
            choice_count: 2,
        }
    }
    fn copy(stage: AccountCopyStage, login: &str) -> AccountCopyQuestion {
        AccountCopyQuestion {
            stage,
            login: login.to_owned(),
            selected: 0,
            accept: 0,
            choice_count: 2,
        }
    }
    fn collected(rx: &mut mpsc::Receiver<Observation>) -> Vec<(u32, Kind, Phase)> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .map(|e| (e.ordinal, e.kind, e.phase))
            .collect()
    }

    #[test]
    fn a_redraw_and_receipt_retry_cannot_turn_a_key_into_a_confirmed_answer() {
        let (audit, mut rx) = Audit::new();
        let (mut tracker, now) = (Tracker::default(), Instant::now());
        let f = folder("/fixture", 0);
        tracker.observe(Some(&audit), Some(&f), None, false, now, 1);
        assert!(collected(&mut rx).is_empty());
        audit.ready.store(true, Ordering::Release);
        tracker.observe(Some(&audit), Some(&f), None, false, now, 1);
        tracker.waiting();
        tracker.waiting();
        tracker.observe(
            Some(&audit),
            Some(&folder("/fixture", 1)),
            None,
            false,
            now,
            1,
        );
        tracker.entered(&Ok(true), 1);
        tracker.entered(&Ok(true), 1);
        tracker.observe(
            Some(&audit),
            None,
            None,
            true,
            now + Duration::from_secs(1),
            2,
        );
        assert_eq!(
            collected(&mut rx),
            [
                Phase::Presented,
                Phase::WaitingForPerson,
                Phase::InputWritten,
                Phase::OutcomeUnknown
            ]
            .map(|p| (1, Kind::FolderTrust, p))
        );
    }

    #[test]
    fn distinct_copy_stages_keep_their_verified_destination_and_pending_keys_end_unknown() {
        for login in ["fixture-a", "fixture-b"] {
            let (audit, mut rx) = Audit::new();
            audit.ready.store(true, Ordering::Release);
            let mut t = Tracker::default();
            let now = Instant::now();
            t.observe(
                Some(&audit),
                None,
                Some(&copy(AccountCopyStage::OtherAccount, "fixture-a")),
                false,
                now,
                0,
            );
            t.entered(&Ok(true), 0);
            t.observe(
                Some(&audit),
                None,
                Some(&copy(AccountCopyStage::ConfirmCopy, login)),
                false,
                now + Duration::from_secs(1),
                0,
            );
            t.entered(&Ok(true), 0);
            drop(t);
            assert_eq!(
                collected(&mut rx),
                [
                    (1, Kind::CopyConversation, Phase::Presented),
                    (1, Kind::CopyConversation, Phase::InputWritten),
                    (
                        1,
                        Kind::CopyConversation,
                        if login == "fixture-a" {
                            Phase::ClientAdvanced
                        } else {
                            Phase::OutcomeUnknown
                        }
                    ),
                    (2, Kind::ConfirmCopy, Phase::Presented),
                    (2, Kind::ConfirmCopy, Phase::InputWritten),
                    (2, Kind::ConfirmCopy, Phase::OutcomeUnknown)
                ]
            );
        }
    }
}
