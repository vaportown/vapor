// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A session that waits at its limit, with no other login to take over, goes on when its
//! own login has room again: its normal reset, or a claimed one. The client is started
//! again with its conversation and the sentence that continues the turn, so nothing is
//! typed into the limit menu, which can offer paid usage.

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

    /// Ends the client at its limit and starts it again on the same login with its
    /// conversation, which continues the turn. `false` leaves the session as it was.
    pub(super) fn restart_on_own_login<W: Write>(
        &self,
        active: &mut LivePty,
        lease: Option<&vapor_proto::Lease>,
        transcript: Option<&Path>,
        router: &InputRouter,
        observed: u64,
        host_out: &mut W,
        last_osc_status: &mut Option<TerminalNotice>,
    ) -> Result<bool, String> {
        if active.provider == ProviderKind::Antigravity
            || router.has_draft()
            || shows_draft(to_vt_provider(active.provider), &active.screen)
        {
            return Ok(false);
        }
        // A Codex client that was started fresh has no id yet but the one it writes.
        let written_id = transcript
            .filter(|_| active.provider == ProviderKind::Codex)
            .and_then(rollout_id);
        let (Some(lease), Some(conversation)) = (lease, active.native_id.clone().or(written_id))
        else {
            return Ok(false);
        };
        self.follow(&active.account, &conversation, u64::MAX);
        self.note_the_screen(active);
        self.resume_here.replace(Some(conversation));
        let spawned = self.spawn_for_lease(lease, false);
        self.resume_here.replace(None);
        let written = |e| format!("failed to restart the client: {e}");
        let mut next = match spawned {
            Ok(next) => next,
            Err(reason) => {
                write!(host_out, "\r\n[vapor] {}\r\n", label(&reason)).map_err(written)?;
                return Ok(false);
            }
        };
        if !router.input_current(observed) {
            next.kill_and_reap();
            return Ok(false);
        }
        *router
            .target
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Arc::clone(&next.writer);
        active.kill_and_reap();
        host_out
            .write_all(&active.modes.reset_bytes())
            .map_err(written)?;
        *active = next;
        self.keep_conversation_files();
        self.limited.borrow_mut().remove(&active.account.id);
        host_out
            .write_all(login_banner("Continued on", &active.account).as_bytes())
            .and_then(|()| host_out.write_all(&active.modes.restore_bytes()))
            .and_then(|()| host_out.flush())
            .map_err(written)?;
        active.paint_screen(host_out).map_err(written)?;
        emit_osc_force(
            host_out,
            ProgramStatus::Working,
            &format!("Continued on {}", active.account.label),
            last_osc_status,
        )?;
        Ok(true)
    }
}
