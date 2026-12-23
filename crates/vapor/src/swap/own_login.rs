// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A session that waits at its limit, with no other login to take over, goes on when its
//! own login has room again: its normal reset, or a claimed one. The client is started
//! again with its conversation. Only the verified editor gets the continuation, never
//! the limit menu, which can offer paid usage.

use super::*;

/// The wait for the session's own login.
pub(super) struct OwnWait {
    account: AccountId,
    /// How many turns the session had sent at the limit. Another one is another wait.
    enters: u64,
    generation: u64,
    wake: Wake,
    delays: std::array::IntoIter<u64, 3>,
    last_reading: Option<u64>,
}

#[derive(Clone, Copy)]
enum Wake {
    NeedLimit,
    NeedRoom,
    Ready,
    /// After the timed attempts, only a newer usage reading can wake this login.
    Retry {
        at: Option<Instant>,
        reason: &'static str,
    },
}

impl OwnWait {
    fn observe(&mut self, account: &AccountRecord) -> bool {
        let reading = account.usage.as_ref().map(|u| u.observed_at_secs);
        let newer = reading > self.last_reading;
        self.last_reading = self.last_reading.max(reading);
        newer
    }

    fn park(&mut self, waiting: &mut Park, outcome: WalkOutcome, now: Instant) -> Option<String> {
        if let WalkOutcome::RetryOwn(reason) = outcome {
            let at = self
                .delays
                .next()
                .map(|secs| now + Duration::from_secs(secs));
            self.wake = Wake::Retry { at, reason };
        }
        let Wake::Retry { at, reason } = self.wake else {
            return None;
        };
        let when = if let Some(at) = at {
            // Another login may become available sooner.
            waiting.rewalk_at = waiting.rewalk_at.min(at);
            let delay = at.saturating_duration_since(now);
            if delay < Duration::from_secs(60) {
                let seconds = delay.as_secs().max(1);
                format!("in {seconds} second{}", if seconds == 1 { "" } else { "s" })
            } else {
                format!("in {}", wait_words(delay))
            }
        } else {
            "when a new usage reading shows room".to_owned()
        };
        Some(format!("{reason} Vapor will try again {when}."))
    }
}

/// The id a Codex rollout names itself by, in its first line.
fn rollout_id(path: &Path) -> Option<String> {
    let mut first = String::new();
    io::BufRead::read_line(
        &mut io::BufReader::new(std::fs::File::open(path).ok()?),
        &mut first,
    )
    .ok()?;
    let line: serde_json::Value = serde_json::from_str(&first).ok()?;
    (line["type"] == "session_meta").then(|| line["payload"]["id"].as_str().map(str::to_owned))?
}

/// Claude's options without the ones that name a conversation, so that the restart names
/// the one on screen.
fn unnamed(args: Vec<String>) -> Vec<String> {
    let mut kept = Vec::with_capacity(args.len());
    let mut args = args.into_iter().peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-c" | "--continue" | "--fork-session" => {}
            "-r" | "--resume" | "--session-id" => {
                args.next_if(|value| !value.starts_with('-'));
            }
            _ if arg.starts_with("--resume=") || arg.starts_with("--session-id=") => {}
            _ => kept.push(arg),
        }
    }
    kept
}

/// What a restart in place adds to the client's options.
pub(super) fn resume_args(provider: ProviderKind, options: Vec<String>, id: &str) -> Vec<String> {
    let (mut args, command) = match provider {
        ProviderKind::Claude => (unnamed(options), "--resume"),
        _ => (options, "resume"),
    };
    args.extend([command.to_string(), id.to_string()]);
    args
}

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    fn own_login_full(&self, account: &AccountRecord, now: u64) -> bool {
        match account.readiness {
            AccountReadiness::Limited { resets_at_secs, .. } => {
                return resets_at_secs.is_none_or(|at| at > now);
            }
            AccountReadiness::SignedOut | AccountReadiness::Held { .. } => return false,
            AccountReadiness::Ready => {}
        }
        let provider = account.provider;
        let running = self.used(provider).started(provider);
        let Some(model) =
            running.or_else(|| self.picked().filter(|_| provider == self.config.provider))
        else {
            // Until the client names its model, any of its meters might apply.
            return limit_lifts_at(account, now).is_some();
        };
        matches!(
            model_cache::room(account, model.family, now),
            Room::UsedUp { .. }
        )
    }

    pub(super) fn wait_for_own_login(
        &self,
        account: &AccountRecord,
        enters: u64,
        waiting: &mut Park,
        outcome: WalkOutcome,
        now: Instant,
    ) -> Option<String> {
        let mut wait = self.own_wait.borrow_mut();
        let wait = match &mut *wait {
            Some(w)
                if w.account == account.id
                    && w.enters == enters
                    && w.generation == waiting.generation =>
            {
                w
            }
            other => other.insert(OwnWait {
                account: account.id.clone(),
                enters,
                generation: waiting.generation,
                wake: if self.own_login_full(account, now_secs()) {
                    Wake::NeedRoom
                } else {
                    Wake::NeedLimit
                },
                delays: [30, 120, 600].into_iter(),
                last_reading: None,
            }),
        };
        wait.park(waiting, outcome, now)
    }

    fn own_login_has_room(&self, account: &AccountRecord, now: u64) -> bool {
        !self.own_login_full(account, now)
            && vapor_core::ranking::is_account_eligible(
                account,
                &self.config.host_id,
                &[],
                false,
                now,
            )
    }

    /// Polling the same cached meter is not a new reading.
    pub(super) fn own_login_returned(
        &self,
        current: &AccountRecord,
        accounts: &[AccountRecord],
        now: u64,
    ) -> bool {
        let mut wait = self.own_wait.borrow_mut();
        let Some(wait) = wait.as_mut().filter(|w| w.account == current.id) else {
            return false;
        };
        let Some(own) = accounts.iter().find(|a| a.id == current.id) else {
            return false;
        };
        let newer = wait.observe(own);
        let check = match wait.wake {
            Wake::NeedLimit if self.own_login_full(own, now) => {
                wait.wake = Wake::NeedRoom;
                false
            }
            Wake::NeedRoom => true,
            Wake::Retry { at: None, .. } => newer,
            _ => false,
        };
        if check && self.own_login_has_room(own, now) {
            wait.wake = Wake::Ready;
            return true;
        }
        false
    }

    pub(super) fn take_own_login(
        &self,
        account: &AccountId,
        enters: u64,
        input: MenuSelection<'_>,
        now: Instant,
    ) -> bool {
        let mut wait = self.own_wait.borrow_mut();
        let Some(w) = wait.as_mut() else { return false };
        if w.account != *account
            || w.enters != enters
            || w.generation != input.generation
            || !input.current()
        {
            *wait = None;
            return false;
        }
        let due = matches!(w.wake, Wake::Ready)
            || matches!(w.wake, Wake::Retry { at: Some(at), .. } if now >= at);
        if due {
            w.wake = Wake::NeedLimit;
        }
        due
    }

    pub(super) fn restart_on_own_login(
        &self,
        active: &mut LivePty,
        lease: Option<&vapor_proto::Lease>,
        router: &InputRouter,
        evidence: &WalkEvidence<'_>,
        host_out: &mut impl Write,
    ) -> Result<WalkOutcome, String> {
        if router.has_draft() || shows_draft(to_vt_provider(active.provider), &active.screen) {
            return Ok(WalkOutcome::Withdrawn);
        }
        let Some(lease) = lease else {
            return Ok(WalkOutcome::RetryOwn("Vapor couldn't confirm the login."));
        };
        let (Some(path), Some(_)) = (evidence.source.path, evidence.checkpoint) else {
            return Ok(WalkOutcome::RetryOwn(
                "Vapor couldn't read the conversation.",
            ));
        };
        // The running client may have left the conversation named at launch.
        let conversation = match active.provider {
            ProviderKind::Claude => path.file_stem().and_then(|s| s.to_str()).map(str::to_owned),
            ProviderKind::Codex => rollout_id(path),
            ProviderKind::Antigravity => None,
        };
        let Some(conversation) = conversation else {
            return Ok(WalkOutcome::RetryOwn(
                "Vapor couldn't identify the conversation.",
            ));
        };
        let before = BeforeSwap::new(active);
        let pool = Arc::clone(&self.transport);
        let progress = active.progress_seq;
        let original = ScreenView::read(active).classification;
        let accounts = active.ask_at_limit(
            host_out,
            self.config.answer_status_query,
            router,
            evidence.input_at_detection,
            move |reply| reply.send(pool.list_accounts()),
        )?;
        if !router.input_current(evidence.input_at_detection)
            || active.eof_seen
            || active.progress_seq != progress
            || ScreenView::read(active).classification != original
        {
            return Ok(WalkOutcome::Withdrawn);
        }
        let Some(Ok(accounts)) = accounts else {
            return Ok(WalkOutcome::RetryOwn("Vapor couldn't check this login."));
        };
        // A deadline only permits another check. The login may have filled up
        // or been put on hold while we waited.
        let Some(own) = accounts.iter().find(|a| a.id == active.account.id) else {
            return Ok(WalkOutcome::RetryOwn("Vapor couldn't find this login."));
        };
        if let Some(wait) = self.own_wait.borrow_mut().as_mut() {
            wait.observe(own);
        }
        self.follow(&active.account, &conversation, u64::MAX);
        if !self.own_login_has_room(own, now_secs()) {
            return Ok(WalkOutcome::RetryOwn("This login is unavailable."));
        }
        self.note_the_screen(active);
        self.launch_accounts.replace(Some(accounts));
        self.resume_here.replace(Some(conversation));
        let spawned = self.spawn_for_lease(lease, false);
        self.resume_here.replace(None);
        self.launch_accounts.take();
        let Ok(next) = spawned else {
            return Ok(WalkOutcome::RetryOwn(
                "The client couldn't start on this login.",
            ));
        };
        self.finish_restart(active, next, router, evidence, before, host_out)
    }

    pub(super) fn finish_restart(
        &self,
        active: &mut LivePty,
        mut next: LivePty,
        router: &InputRouter,
        evidence: &WalkEvidence<'_>,
        before: BeforeSwap,
        host_out: &mut impl Write,
    ) -> Result<WalkOutcome, String> {
        let replies_before = *router.input.replies();
        let failure = match self.admit_replacement(&mut next, false) {
            AdmissionResult::Admitted
                if evidence
                    .source
                    .path
                    .is_some_and(|path| self.reopened(&next, path)) =>
            {
                None
            }
            AdmissionResult::Admitted => Some("Vapor couldn't verify the reopened conversation."),
            AdmissionResult::Exited => Some("The client closed before it was ready."),
            AdmissionResult::Limited(_) => Some("The client still shows a usage limit."),
            AdmissionResult::ModelChange => Some("The client asked to change models."),
            AdmissionResult::TimedOut => Some("The client didn't reach an empty prompt."),
        };
        let decision = if let Some(reason) = failure {
            if router.input_current(evidence.input_at_detection) {
                Ok(WalkOutcome::RetryOwn(reason))
            } else {
                Ok(WalkOutcome::Withdrawn)
            }
        } else {
            before
                .check(
                    active,
                    Some(&mut next),
                    host_out,
                    router,
                    evidence,
                    None,
                    None,
                )
                .map(|mut check| {
                    if !check.still_limited
                        || check.transcript_advanced
                        || router.has_draft()
                        || shows_draft(to_vt_provider(active.provider), &active.screen)
                    {
                        WalkOutcome::Withdrawn
                    } else if !check.replacement_ready || !check.replacement_current {
                        WalkOutcome::RetryOwn("The client was no longer ready.")
                    } else if active.reserved() && !evidence.use_reserve {
                        WalkOutcome::RetryOwn("This login has only the mission reserve left.")
                    } else {
                        *check.destination = Arc::clone(&next.writer);
                        WalkOutcome::Committed
                    }
                })
        };
        if !matches!(decision, Ok(WalkOutcome::Committed)) {
            next.kill_and_reap();
            self.pending_carries.borrow_mut().clear();
            return decision;
        }

        self.attach_replacement(active, next, Instant::now(), host_out)?;
        self.limited.borrow_mut().remove(&active.account.id);
        active.deliver_prompt(
            CONTINUE_PROMPT,
            host_out,
            &self.config.pace,
            self.config.answer_status_query,
            || !router.handoff_current(evidence.input_at_detection, replies_before),
        )?;
        Ok(WalkOutcome::Committed)
    }

    fn reopened(&self, next: &LivePty, path: &Path) -> bool {
        let mut reader = FailureReader::new(next, &self.config.cwd);
        // The requested id is not evidence. Require Claude's own process record
        // or the rollout open for writing by this Codex process.
        reader.native_id = None;
        let opened = match next.provider {
            ProviderKind::Claude => reader.named_claude_path(),
            ProviderKind::Codex => reader.current_writer(),
            ProviderKind::Antigravity => None,
        };
        opened.as_deref() == Some(path)
    }
}
