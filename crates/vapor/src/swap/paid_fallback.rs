// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [limit.other-client] [limit.safe] The lease walk has ended without a destination.
//! A paid continuation gets neither a login nor a fabricated lease.

use super::*;
use crate::command::paid_fallback::{self, Ready, Request};
use futures_util::future::BoxFuture;
use vapor_os::terminal_input::{self, HandoffGate, HandoffReader};

type Prepare = dyn Fn(Request) -> BoxFuture<'static, Result<Ready, String>> + Send + Sync;

pub(super) struct Route {
    send: mpsc::Sender<Ready>,
    gate: Option<HandoffGate>,
    prepare: Box<Prepare>,
}

impl Drop for Route {
    fn drop(&mut self) {
        // Normal exits and errors also leave the terminal to its next owner.
        if let Some(gate) = &self.gate {
            gate.stop_if(|| true);
        }
    }
}

impl Route {
    pub(super) fn reader(&mut self) -> Option<HandoffReader> {
        let (reader, gate) = terminal_input::handoff_reader().ok()?;
        self.gate = Some(gate);
        Some(reader)
    }
}

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    pub(crate) fn with_paid_fallback<Fut>(
        mut self,
        send: mpsc::Sender<Ready>,
        prepare: impl Fn(Request) -> Fut + Send + Sync + 'static,
    ) -> Self
    where
        Fut: Future<Output = Result<Ready, String>> + Send + 'static,
    {
        self.paid = Some(Route {
            send,
            gate: None,
            prepare: Box::new(move |request| Box::pin(prepare(request))),
        });
        self
    }

    pub(super) fn paid_available(
        &self,
        account: &AccountRecord,
        pool: &availability::Snapshot,
    ) -> bool {
        self.paid.is_some() && self.config.auto_continue && self.paid_candidate(account, pool)
    }

    pub(super) fn paid_candidate(
        &self,
        account: &AccountRecord,
        pool: &availability::Snapshot,
    ) -> bool {
        if !pool.paid_fallback
            || !pool.allows_switch(&self.config, true)
            || account.is_separate()
            || ranking::per_token(account)
            || !paid_fallback::exhausted(
                &pool.accounts,
                Some(pool.host(&self.config)),
                Some(&account.id),
                now_secs(),
            )
        {
            return false;
        }
        let question = self.question(&account.id, account.provider, pool, false);
        let answer = question.answer(|_| false, true);
        answer.line == 8 && matches!(answer.step, vapor_core::order::Step::Wait(_))
    }

    pub(super) fn continue_in_opencode(
        &self,
        active: &mut LivePty,
        host: &mut impl Write,
        router: &InputRouter,
        evidence: &WalkEvidence<'_>,
        pool: &availability::Snapshot,
        before: &BeforeSwap,
    ) -> Result<bool, String> {
        let Some(Route {
            send,
            gate: Some(gate),
            prepare,
        }) = &self.paid
        else {
            return Ok(false);
        };
        let Some(path) = evidence.source.path else {
            return Ok(false);
        };
        let approval = self.approval_control.current();
        let current = || {
            router.input_current(evidence.input_at_detection)
                && !router.has_draft()
                && self.approval_control.current() == approval
        };
        if !self.config.auto_continue
            || self.held.borrow().only_reads()
            || !current()
            || evidence.warning
            || evidence.checkpoint.is_none()
            || evidence.source.action != stage::HandoffAction::Resume
            || !evidence.waiting.is_empty()
            || active.skip_handoff
            || active.blocked_handoff.is_some()
            || active.keeper.as_ref().is_some_and(|k| k.waits())
            || self
                .switch_misses
                .borrow()
                .iter()
                .any(|(_, miss)| *miss != SwitchMiss::Limited)
            || !self.paid_candidate(&active.account, pool)
        {
            return Ok(false);
        }
        let request = Request {
            origin: active.account.id.clone(),
            cwd: self.folder.borrow().clone(),
            provider: active.provider,
            transcript: path.into(),
            dir: self.config.handoff_dir.clone(),
            previous: evidence.source.previous.cloned(),
            permissions: if approval.setting() == Some(true) {
                self.config.approvals.mode
            } else {
                crate::approvals::ApprovalMode::Off
            },
        };
        let wake = active.wake_tx.clone();
        let (reply, received) = mpsc::channel();
        let pending = prepare(request);
        let prepare = tokio::spawn(async move {
            let _ = reply.send(pending.await);
            let _ = wake.send(PtyEvent::Wake);
        });
        let mut server = None;
        let wait = active.pump_while(
            host,
            false,
            Duration::from_secs(40),
            |_| {
                if !current() {
                    return true;
                }
                match received.try_recv() {
                    Ok(result) => server = result.ok(),
                    Err(mpsc::TryRecvError::Empty) => return false,
                    Err(mpsc::TryRecvError::Disconnected) => (),
                }
                true
            },
            |_| current(),
        );
        prepare.abort();
        let Some(mut ready) = server.filter(|_| current()) else {
            wait?;
            if current() {
                host.write_all(
                    b"\r\nPaid fallback could not start. Check OpenCode, your password store, and your weekly limit.\r\n",
                )
                .map_err(|e| e.to_string())?;
            }
            return Ok(false);
        };
        if wait? != prompt::PromptWait::Ready
            || active.handoff_allowed(host, false)? != Allowed::Yes
        {
            return Ok(false);
        }
        let Decision::Report(report) = before.check(
            active,
            Candidate::OpenCode(&mut ready),
            host,
            router,
            evidence,
            None,
            None,
            None,
            false,
            0,
        )?
        else {
            if !ready.handoff_current() {
                self.note_miss("OpenCode".into(), SwitchMiss::DraftNotShown);
            }
            return Ok(false);
        };
        let commit = report.can_continue()
            && gate.stop_if(|| {
                current() && active.output_current() && ready.live() && send.send(ready).is_ok()
            });
        drop(report);
        if commit {
            let _ = write!(
                host,
                "\r\nAll subscriptions are full. Continuing in OpenCode with {} on your weekly OpenRouter allowance.\r\n",
                vapor_proto::home::PaidFallback::MODEL
            );
        }
        Ok(commit)
    }
}
