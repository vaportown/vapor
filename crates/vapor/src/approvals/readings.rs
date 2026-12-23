// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Run the fixed rules for every plausible reading. A large Codex menu may
//! take longer than an input cycle. Keep one worker for that session at most.
use super::{
    ApprovalActionKind, ApprovalRequest, FloorFacts, OversightLevel, Path, Pending,
    ReadingDecision, SessionFacts, action_kind, check_reading, checked_out_branch, hard_floor_with,
};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;
use vapor_core::approval::needs_care;

#[derive(Clone, Debug)]
pub(super) enum Decision {
    Block(&'static str),
    Allow(&'static str),
    Review(Option<String>),
    Unavailable,
    Changed,
}

pub(super) fn large(request: &ApprovalRequest) -> bool {
    // Six uncertain joins (64 readings) fit the inline path on every client; larger
    // sets offload to the background worker regardless of provider. So does a long text,
    // because each of its words is looked up on the disk.
    request.readings.len() > 64 || request.summary.len() > 2_000
}

pub(super) fn decide(
    request: &ApprovalRequest,
    cwd: &str,
    home: Option<&str>,
    branch: Option<&str>,
    fast: Option<OversightLevel>,
    current: impl Fn() -> bool,
) -> Option<Decision> {
    let disk = vapor_providers::links::Disk::default();
    let facts = FloorFacts {
        cwd,
        home,
        branch,
        links: Some(&disk),
    };
    let kind = action_kind(request.kind);
    let mut fast = fast;
    let mut first = None;
    let mut blocked = None;
    for text in std::iter::once(&request.summary).chain(&request.readings) {
        if !current() {
            return None;
        }
        let decision = if request.shortcut.is_some() {
            [
                ApprovalActionKind::Command,
                ApprovalActionKind::Edit,
                ApprovalActionKind::Tool,
            ]
            .into_iter()
            .filter_map(|k| hard_floor_with(k, text, &facts))
            .min_by_key(|reason| !needs_care(reason))
            .map_or(ReadingDecision::Review, ReadingDecision::Block)
        } else {
            check_reading(kind, text, &facts, fast)
        };
        match decision {
            // A worse reason may follow in another reading.
            ReadingDecision::Block(reason) if !needs_care(reason) => {
                blocked.get_or_insert(reason);
            }
            ReadingDecision::Block(reason) => return Some(Decision::Block(reason)),
            ReadingDecision::Allow(reason) => {
                first.get_or_insert(reason);
            }
            ReadingDecision::Review => fast = None,
        }
    }
    if let Some(reason) = blocked {
        return Some(Decision::Block(reason));
    }
    Some(match (fast, first) {
        (Some(_), Some(reason)) => Decision::Allow(reason),
        _ => Decision::Review(branch.map(str::to_owned)),
    })
}

#[derive(Debug)]
pub(super) struct Flight {
    result: Arc<OnceLock<Decision>>,
    home: Option<String>,
    fast: Option<OversightLevel>,
}

#[derive(Debug, Default)]
pub(super) struct Worker(Option<thread::JoinHandle<()>>);

impl Worker {
    pub(super) fn poll(
        &mut self,
        pending: &mut Pending,
        facts: &SessionFacts,
        fast: Option<OversightLevel>,
        deadline: Duration,
        wake: impl FnOnce() + Send + 'static,
    ) -> Option<Decision> {
        if let Some(check) = &pending.checking {
            if check.home != facts.home || check.fast != fast {
                return Some(Decision::Changed);
            }
            // Once the sole writer drops its reference, a missing result
            // means it stopped without completing every reading.
            let done = Arc::strong_count(&check.result) == 1;
            return check
                .result
                .get()
                .cloned()
                .or_else(|| done.then_some(Decision::Unavailable));
        }
        // A replaced menu retires its worker at the next reading. Do not
        // queue a second copy of the menu while that worker exits.
        if self.0.as_ref().is_some_and(|worker| !worker.is_finished()) {
            return None;
        }
        let result = Arc::new(OnceLock::new());
        let answer = Arc::clone(&result);
        let watch = Arc::downgrade(pending.judging.insert(Arc::new(())));
        let started = pending.first_seen;
        let request = pending.request.clone();
        let cwd = facts.cwd.clone();
        let home = facts.home.clone();
        let Ok(worker) = thread::Builder::new()
            .name("approval-readings".into())
            .spawn(move || {
                let current = || watch.upgrade().is_some() && started.elapsed() < deadline;
                let branch = checked_out_branch(Path::new(&cwd));
                if current()
                    && let Some(decision) = decide(
                        &request,
                        &cwd,
                        home.as_deref(),
                        branch.as_deref(),
                        fast,
                        current,
                    )
                {
                    // The judge needs the same checkout throughout the scan.
                    // Keep both reads off the PTY.
                    let decision = if checked_out_branch(Path::new(&cwd)) == branch {
                        decision
                    } else {
                        Decision::Changed
                    };
                    let _ = answer.set(decision);
                    wake();
                }
            })
        else {
            return Some(Decision::Unavailable);
        };
        self.0 = Some(worker);
        pending.checking = Some(Flight {
            result,
            home: facts.home.clone(),
            fast,
        });
        None
    }

    #[cfg(test)]
    pub(super) fn finish(&mut self) {
        if let Some(worker) = self.0.take() {
            worker.join().unwrap();
        }
    }
}
