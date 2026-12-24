// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keep the original PTY live while the daemon decides a switch.

use super::*;
use vapor_proto::Lease;

pub(super) struct Reply<R> {
    send: mpsc::Sender<R>,
    wake: mpsc::Sender<PtyEvent>,
    waiting: std::sync::Weak<()>,
}

impl<R> Reply<R> {
    /// Whether the session still waits at its limit for this answer.
    pub(super) fn wanted(&self) -> bool {
        self.waiting.strong_count() != 0
    }

    pub(super) fn send(self, result: R) {
        if self.send.send(result).is_ok() {
            let _ = self.wake.send(PtyEvent::Wake);
        }
    }
}

impl LivePty {
    /// Only the input router writes the person's keys. The worker owns no terminal
    /// handles and cannot apply a reply once the original turn has moved on.
    pub(super) fn ask_at_limit<R: Send + 'static>(
        &mut self,
        host: &mut impl Write,
        answer_query: bool,
        router: &InputRouter,
        input: u64,
        ask: impl FnOnce(Reply<R>) + Send + 'static,
    ) -> Result<Option<R>, String> {
        if !router.input_current(input) || self.eof_seen {
            return Ok(None);
        }
        let original = ScreenView::read(self).classification;
        let (send, receive) = mpsc::channel();
        let waiting = Arc::new(());
        let reply = Reply {
            waiting: Arc::downgrade(&waiting),
            send,
            wake: self.wake_tx.clone(),
        };
        if std::thread::Builder::new()
            .name("vapor-switch".into())
            .spawn(move || ask(reply))
            .is_err()
        {
            return Ok(None);
        }
        self.wait_at_limit(host, answer_query, router, input, original, || {
            receive.try_recv()
        })
    }

    pub(super) fn wait_at_limit<R>(
        &mut self,
        host: &mut impl Write,
        answer_query: bool,
        router: &InputRouter,
        input: u64,
        original: ScreenClassification,
        mut receive: impl FnMut() -> Result<R, mpsc::TryRecvError>,
    ) -> Result<Option<R>, String> {
        let reads = self.absorbed_reads;
        let progress = self.progress_seq;
        // A refusal stands beside background work that goes on reporting.
        let current = |pty: &LivePty| {
            router.input_current(input)
                && !pty.eof_seen
                && (pty.progress_seq == progress || pty.limit_stands(original))
                // A turn can start without a status report. Check complete frames both
                // inside a read and at its end, before another read restores the limit.
                && (pty.absorbed_reads == reads
                    || !pty.screen.frame_complete()
                    || !at_work(classify(to_vt_provider(pty.provider), &pty.screen)))
        };
        let mut reply = None;
        let ready = self.pump_while(
            host,
            answer_query,
            Duration::from_secs(90),
            |pty| {
                // The reader can publish another frame while we take the answer.
                // Keep it through the redraw and let the frame decide whether it applies.
                if reply.is_none() {
                    match receive() {
                        Ok(result) => reply = Some(result),
                        Err(mpsc::TryRecvError::Empty) => return !current(pty),
                        Err(mpsc::TryRecvError::Disconnected) => return true,
                    }
                }
                if !current(pty) {
                    reply = None;
                    return true;
                }
                pty.screen.frame_complete() && pty.output_current()
            },
            current,
        )?;
        if ready != prompt::PromptWait::Ready || ScreenView::read(self).classification != original {
            return Ok(None);
        }
        Ok(reply)
    }
}

/// Until the terminal accepts a lease the worker is responsible for returning it.
/// This also covers a reply already queued when a key arrives or the host closes.
pub(super) struct Offer {
    pub(super) lease: Lease,
    pub(super) account: AccountRecord,
    accept: mpsc::Sender<()>,
}

impl Offer {
    pub(super) fn accept(self) -> Lease {
        let _ = self.accept.send(());
        self.lease
    }
}

pub(super) struct Selection {
    pub(super) before: availability::Snapshot,
    pub(super) limited: BTreeMap<AccountId, availability::Refusal>,
    pub(super) signed_out: Vec<AccountId>,
    pub(super) result: Result<Option<Offer>, String>,
}

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    /// For a session that runs on `own`.
    pub(super) fn select_replacement(
        &self,
        own: AccountId,
        req: AcquireLeaseRequest,
        use_reserve: bool,
        mut before: availability::Snapshot,
    ) -> impl FnOnce(Reply<Selection>) + Send + 'static + use<T> {
        let releases = self.releases.take();
        let config = self.config.clone();
        let transport = Arc::clone(&self.transport);
        let customizer = self.spawn_customizer.clone();
        let signed_out = self.on_claude_signed_out.clone();
        let access = self.local_access.clone();
        let recovery = self.rex_recovery;
        // The person can have picked another model in the client since the start.
        let (kept, home) = (self.kept.clone(), self.home.clone());
        let limited = self.limited.clone();
        let own_wait = self.own_wait.clone();
        let chosen = self.chosen.clone();
        let claim = self.on_claim_reset.clone();
        #[cfg(test)]
        let check = self.claude_auth_check.clone();
        move |reply| {
            // A rejected login must be free before the next pool snapshot.
            for release in releases {
                let _ = release.join();
            }
            let mut worker = Self::from_shared(config, transport);
            worker.spawn_customizer = customizer;
            worker.on_claude_signed_out = signed_out;
            worker.local_access = access;
            worker.rex_recovery = recovery;
            worker.kept = kept;
            worker.home = home;
            worker.limited = limited;
            worker.own_wait = own_wait;
            worker.chosen = chosen;
            worker.on_claim_reset = claim;
            #[cfg(test)]
            {
                worker.claude_auth_check = check;
            }
            let (accept, accepted) = mpsc::channel();
            let result = worker
                .acquire_while(req, Some((&own, &mut before, use_reserve)), || {
                    reply.wanted()
                })
                .and_then(|lease| {
                    let Some(lease) = lease else { return Ok(None) };
                    let account = match worker.find_account(&lease.account_id) {
                        Ok(account) => account,
                        Err(error) => {
                            let _ = worker.transport.release_lease(lease.token);
                            return Err(error);
                        }
                    };
                    Ok(Some(Offer {
                        lease,
                        account,
                        accept,
                    }))
                });
            let token = result
                .as_ref()
                .ok()
                .and_then(|offer| offer.as_ref())
                .map(|offer| offer.lease.token);
            reply.send(Selection {
                before,
                limited: worker.limited.take(),
                signed_out: worker.signed_out_claude.take(),
                result,
            });
            if let Some(token) = token
                && accepted.recv().is_err()
            {
                let _ = worker.transport.release_lease(token);
            }
        }
    }

    pub(super) fn release_after_switch(&self, token: LeaseToken) {
        let pool = Arc::clone(&self.transport);
        if let Ok(handle) = std::thread::Builder::new()
            .name("vapor-release".into())
            .spawn(move || {
                let _ = pool.release_lease(token);
            })
        {
            let mut pending = self.releases.borrow_mut();
            pending.retain(|h| !h.is_finished());
            pending.push(handle);
        }
    }

    pub(super) fn finish_releases(&self) {
        for handle in self.releases.take() {
            let _ = handle.join();
        }
    }
}
