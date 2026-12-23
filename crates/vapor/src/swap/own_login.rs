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
    /// The meters showed the limit since the session last went on.
    seen_full: bool,
    /// The login has room again, and the limit has not been looked at since.
    ready: bool,
}

fn full(account: &AccountRecord, now: u64) -> bool {
    matches!(
        account.readiness,
        AccountReadiness::Limited { resets_at_secs, .. }
            if resets_at_secs.is_none_or(|at| at > now)
    ) || limit_lifts_at(account, now).is_some()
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
    /// Notes the limit a session is about to wait out.
    pub(super) fn wait_for_own_login(&self, account: &AccountRecord, enters: u64) {
        let mut wait = self.own_wait.borrow_mut();
        if wait
            .as_ref()
            .is_none_or(|w| w.account != account.id || w.enters != enters)
        {
            *wait = Some(OwnWait {
                account: account.id.clone(),
                enters,
                seen_full: full(account, now_secs()),
                ready: false,
            });
        }
    }

    /// Reads the session's own login in a new account list. True once for each time it
    /// comes back from its limit.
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
        if full(own, now) {
            wait.seen_full = true;
            return false;
        }
        let back = wait.seen_full
            && vapor_core::ranking::is_account_eligible(own, &self.config.host_id, &[], false, now);
        if back {
            wait.seen_full = false;
            wait.ready = true;
        }
        back
    }

    pub(super) fn take_own_login(&self, account: &AccountId) -> bool {
        self.own_wait
            .borrow_mut()
            .as_mut()
            .is_some_and(|w| w.account == *account && std::mem::take(&mut w.ready))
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
        let (Some(lease), Some(path), Some(_)) = (lease, evidence.source.path, evidence.checkpoint)
        else {
            return Ok(WalkOutcome::Exhausted);
        };
        // The running client may have left the conversation named at launch.
        let conversation = match active.provider {
            ProviderKind::Claude => path.file_stem().and_then(|s| s.to_str()).map(str::to_owned),
            ProviderKind::Codex => rollout_id(path),
            ProviderKind::Antigravity => None,
        };
        let Some(conversation) = conversation else {
            return Ok(WalkOutcome::Exhausted);
        };
        let before = BeforeSwap::new(active);
        let pool = Arc::clone(&self.transport);
        let Some(accounts) = active.ask_at_limit(
            host_out,
            self.config.answer_status_query,
            router,
            evidence.input_at_detection,
            move |reply| reply.send(pool.list_accounts()),
        )?
        else {
            return Ok(WalkOutcome::Withdrawn);
        };
        self.follow(&active.account, &conversation, u64::MAX);
        self.note_the_screen(active);
        let spawned = accounts.and_then(|accounts| {
            self.launch_accounts.replace(Some(accounts));
            self.resume_here.replace(Some(conversation));
            let spawned = self.spawn_for_lease(lease, false);
            self.resume_here.replace(None);
            self.launch_accounts.take();
            spawned
        });
        let next = match spawned {
            Ok(next) => next,
            Err(reason) => {
                write!(host_out, "\r\n[vapor] {}\r\n", label(&reason))
                    .map_err(|e| format!("failed to restart the client: {e}"))?;
                return Ok(WalkOutcome::Exhausted);
            }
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
        let admitted = matches!(
            self.admit_replacement(&mut next, false),
            AdmissionResult::Admitted
        ) && evidence
            .source
            .path
            .is_some_and(|path| self.reopened(&next, path));
        let decision = if admitted {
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
                    } else if !check.replacement_ready
                        || !check.replacement_current
                        || (active.reserved() && !evidence.use_reserve)
                    {
                        WalkOutcome::Exhausted
                    } else {
                        *check.destination = Arc::clone(&next.writer);
                        WalkOutcome::Committed
                    }
                })
        } else if router.input_current(evidence.input_at_detection) {
            Ok(WalkOutcome::Exhausted)
        } else {
            Ok(WalkOutcome::Withdrawn)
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
