// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Observe the first answer without making a switch depend on the history.
use super::*;
use vapor_proto::{BasisPoints, LimitKind, LimitProgress, home::Effort};

pub(super) struct Current {
    router: InputRouter,
    deadline: Option<Instant>,
    facts: LimitProgress,
    since_ms: u64,
    /// The keys that had come when the limit was seen.
    generation: u64,
    first_key_ms: Option<u64>,
    status: Option<PoolEvent>,
    next: Instant,
    checked: Option<stage::TranscriptRevision>,
    reading: Option<mpsc::Receiver<Option<u64>>>,
}

fn kind(active: &LivePty) -> Option<LimitKind> {
    if active.provider == ProviderKind::Claude && claude_limited_model(&active.screen).is_some() {
        return Some(LimitKind::Model);
    }
    for line in active.screen.visible_lines().iter().rev() {
        let line = line.to_ascii_lowercase();
        if line.contains("weekly limit") || line.contains("week limit") {
            return Some(LimitKind::Week);
        }
        if line.contains("session limit") || line.contains("5-hour limit") {
            return Some(LimitKind::Session);
        }
    }
    let usage = active.account.usage.as_ref()?;
    if usage
        .weekly
        .as_ref()
        .is_some_and(|w| w.used >= BasisPoints::FULL)
    {
        Some(LimitKind::Week)
    } else if usage
        .five_hour
        .as_ref()
        .is_some_and(|w| w.used >= BasisPoints::FULL)
    {
        Some(LimitKind::Session)
    } else {
        None
    }
}

impl Current {
    // An answer can precede a key but reach us later, after the writer scan.
    fn note_input(&mut self) {
        if self.first_key_ms.is_none() && !self.router.input_current(self.generation) {
            let ago = self.router.since_last_typed().unwrap_or_default();
            self.first_key_ms = Some(
                unix_ms(SystemTime::now())
                    .saturating_sub(ago.as_millis() as u64)
                    .max(self.since_ms),
            );
            self.facts.person_typed = true;
        }
    }

    fn options(&mut self, used: running::Kept) {
        self.facts.model = used
            .model()
            .filter(|s| LimitProgress::identifier(s))
            .map(str::to_owned);
        self.facts.effort = Effort::ALL
            .into_iter()
            .find(|level| Some(level.name()) == used.effort());
    }

    // Only a change in the verified writer warrants another bounded read.
    // Keep parsing off the terminal thread, with at most one read in flight.
    fn answer(&mut self, active: &LivePty, reader: &mut FailureReader) -> Option<u64> {
        if let Some(scan) = &self.reading {
            match scan.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return None,
                Ok(Some(at)) => return Some(at),
                _ => self.reading = None,
            }
        }
        let now = Instant::now();
        if now < self.next {
            return None;
        }
        self.next = now + Duration::from_millis(500);
        let path = reader.conversation_for_completed_turn(active.last_change)?;
        let revision = stage::TranscriptRevision::read(&path).ok()?;
        if self.checked.as_ref() == Some(&revision) {
            return None;
        }
        let provider = active.provider;
        let since = self.since_ms.max(unix_ms(active.launch.started_at));
        let wake = reader.wake_tx.clone();
        let (send, receive) = mpsc::channel();
        std::thread::Builder::new()
            .spawn(move || {
                let at = read_tail(&path, DEFAULT_TAIL_BYTES).ok().and_then(|tail| {
                    vapor_providers::interrupted::first_answer_ms(provider, &tail, since)
                });
                if send.send(at).is_ok() && at.is_some() {
                    let _ = wake.send(PtyEvent::Wake);
                }
            })
            .ok()?;
        self.checked = Some(revision);
        self.reading = Some(receive);
        None
    }
}

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    /// Like [`Self::with_event_callback`], with what is known about the session's limit.
    pub fn with_report_callback(
        mut self,
        f: impl Fn(PoolEvent, Option<LimitProgress>) + Send + Sync + 'static,
    ) -> Self {
        self.on_event = Some(Arc::new(f));
        self
    }

    pub(super) fn start_limit(&self, active: &LivePty, selection: MenuSelection<'_>) {
        if self
            .limit_record
            .borrow()
            .as_ref()
            .is_some_and(|c| c.deadline.is_none() && c.facts.first_answer_at_secs.is_none())
        {
            return;
        }
        let since_ms = unix_ms(SystemTime::now());
        let mut current = Current {
            facts: LimitProgress {
                seen_at_secs: since_ms / 1000,
                from_account: Some(active.account.id.clone()),
                kind: kind(active),
                ..Default::default()
            },
            router: selection.router.clone(),
            deadline: None,
            since_ms,
            generation: selection.generation,
            first_key_ms: None,
            status: None,
            next: Instant::now(),
            checked: None,
            reading: None,
        };
        current.options(self.used(active.provider));
        self.limit_record.replace(Some(current));
    }

    pub(super) fn limit_progress(&self, event: &PoolEvent) -> Option<LimitProgress> {
        let mut watch = self.limit_record.borrow_mut();
        let current = watch.as_mut()?;
        match event {
            // From here on the daemon can add the limit itself, should this report not reach it.
            // The next login can be held or signed out. That is no limit, nor a part of this one.
            PoolEvent::LimitHit {
                account_id,
                provider,
                ..
            } if current.facts.from_account.as_ref() == Some(account_id) => {
                current.facts.provider = Some(*provider);
            }
            PoolEvent::HandoffCommitted(receipt) => {
                current.deadline =
                    Some(Instant::now() + Duration::from_secs(LimitProgress::ANSWER_WAIT_SECS));
                current.status = None;
                current.checked = None;
                current.reading = None;
                current.options(self.used(receipt.to_provider));
            }
            PoolEvent::SessionStatus { detail, .. } => {
                // Wrapper-owned switching status is not a client report, so never cache
                // it for replay in `observe_limit` after the walk ends.
                if detail.as_deref() != Some(vapor_proto::SWITCHING_LOGIN) {
                    current.status = Some(event.clone());
                }
            }
            PoolEvent::SessionEnded { .. } => {}
            _ => return None,
        }
        if current.facts.first_answer_at_secs.is_some() {
            return watch.take().map(|c| c.facts);
        }
        current.note_input();
        Some(current.facts.clone())
    }

    /// The next login opened a conversation whose last turn had finished. Nothing was cut off
    /// and nobody will answer, so the limit ends with the move.
    pub(super) fn nothing_was_cut_off(&self) {
        if let Some(current) = self.limit_record.borrow_mut().as_mut() {
            current.facts.first_answer_at_secs = Some(now_secs());
        }
    }

    /// The person's words can also come from another window, without a key in this one.
    pub(super) fn note_reply(&self, inbox: &Inbox) {
        if inbox.confirming_reply()
            && let Some(current) = self.limit_record.borrow_mut().as_mut()
            && current.first_key_ms.is_none()
        {
            current.first_key_ms = Some(unix_ms(SystemTime::now()).max(current.since_ms));
            current.facts.person_typed = true;
        }
    }

    pub(super) fn observe_limit(&self, active: &LivePty, reader: &mut FailureReader, parked: bool) {
        let mut watch = self.limit_record.borrow_mut();
        let Some(current) = watch.as_mut() else {
            return;
        };
        if current.facts.first_answer_at_secs.is_some() {
            return;
        }
        if current.deadline.is_some_and(|at| Instant::now() >= at) && current.reading.is_none() {
            *watch = None;
            return;
        }
        let typed = current.facts.person_typed;
        current.note_input();
        let changed = (parked && !current.facts.waited) || typed != current.facts.person_typed;
        current.facts.waited |= parked;
        let answer = current.answer(active, reader);
        if let Some(at) = answer {
            current.facts.first_answer_at_secs = Some(at / 1000);
            current.facts.person_typed = current.first_key_ms.is_some_and(|key| key <= at);
            current.options(self.used(active.provider));
        }
        // The client can answer without changing its activity. Repeat the last
        // real report, never invent an idle or working state for it.
        if (changed || answer.is_some())
            && let Some(status) = current.status.clone()
        {
            drop(watch);
            self.emit_event(status);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runner_with_limit() -> PtySessionRunner<crate::client::LocalPoolStore> {
        let config = RunnerConfig::new(ProviderKind::Claude, "/tmp/example");
        let runner = PtySessionRunner::new(config, crate::client::LocalPoolStore::in_memory());
        let writer: SharedPtyWriter = Arc::new(Mutex::new(Box::new(io::sink())));
        let router = InputRouter::new(writer);
        let since_ms = 1_000;
        runner.limit_record.replace(Some(Current {
            router,
            deadline: None,
            facts: LimitProgress {
                seen_at_secs: 1,
                from_account: Some(AccountId("claude:a".into())),
                ..Default::default()
            },
            since_ms,
            generation: 0,
            first_key_ms: None,
            status: None,
            next: Instant::now(),
            checked: None,
            reading: None,
        }));
        runner
    }

    #[test]
    fn switching_status_is_not_cached_for_limit_replay() {
        let runner = runner_with_limit();
        let switching = PoolEvent::SessionStatus {
            session_id: SessionId("example".into()),
            activity: SessionActivity::Working,
            attention: None,
            detail: Some(vapor_proto::SWITCHING_LOGIN.into()),
        };
        let idle = PoolEvent::SessionStatus {
            session_id: SessionId("example".into()),
            activity: SessionActivity::Idle,
            attention: None,
            detail: None,
        };
        let working = PoolEvent::SessionStatus {
            session_id: SessionId("example".into()),
            activity: SessionActivity::Working,
            attention: None,
            detail: Some("Working".into()),
        };

        // Before any client status is cached, switching status leaves current.status empty.
        assert!(runner.limit_progress(&switching).is_some());
        assert_eq!(runner.limit_record.borrow().as_ref().unwrap().status, None);

        // Real client statuses are cached.
        assert!(runner.limit_progress(&idle).is_some());
        assert_eq!(
            runner.limit_record.borrow().as_ref().unwrap().status,
            Some(idle.clone())
        );

        // Switching status must not overwrite the cached real client status.
        assert!(runner.limit_progress(&switching).is_some());
        assert_eq!(
            runner.limit_record.borrow().as_ref().unwrap().status,
            Some(idle)
        );

        // A later non-switching client status still replaces the cached status.
        assert!(runner.limit_progress(&working).is_some());
        assert_eq!(
            runner.limit_record.borrow().as_ref().unwrap().status,
            Some(working)
        );
    }
}
