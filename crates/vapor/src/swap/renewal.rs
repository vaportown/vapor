// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keep a running client on its own login when sleep outlasts a lease.

use super::*;
use vapor_proto::Lease;

impl HeartbeatState {
    pub(super) fn renewed(&mut self, token: LeaseToken, result: Result<bool, String>, until: u64) {
        // A switch can finish while the renewal is in flight. A transport error
        // gives us no new evidence either way about the last confirmed deadline.
        if self.token == Some(token)
            && self.confirmed_until.is_some()
            && let Ok(renewed) = result
        {
            self.confirmed_until = renewed.then_some(until);
        }
    }
}

impl LeaseHeartbeat {
    pub(super) fn expired(&self, now: u64) -> bool {
        let state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        state.confirmed_until.is_none_or(|until| now >= until)
    }

    pub(super) fn recover(
        &self,
        transport: &impl PoolTransport,
        rotation: &mut InPlaceRotation,
        account: &AccountRecord,
        ttl: u64,
    ) -> bool {
        let Some(old) = rotation.active_lease() else {
            return false;
        };
        if rotation.phase() != RotationPhase::Running
            || old.account_id != account.id
            || old.provider != account.provider
        {
            return false;
        }
        // The last renewal may have succeeded even if its response was lost.
        // Only a definite refusal authorizes taking another place.
        let state = || self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if state().confirmed_until.is_some() {
            let until = now_secs().saturating_add(ttl);
            let result = transport.renew_lease(old.token, ttl);
            state().renewed(old.token, result, until);
            if let Some(deadline) = state().confirmed_until {
                return deadline > now_secs();
            }
        }
        let Some(lease) = reacquire(transport, old, account, ttl) else {
            return false;
        };
        // No client changed. Preserve the epoch and everything waiting to be sent.
        let mut resumed = InPlaceRotation::resumed(lease, rotation.swap_epoch());
        for prompt in rotation.queued_prompts() {
            let _ = resumed.step(RotationInput::UserQueuedPrompt {
                prompt: prompt.clone(),
            });
        }
        *rotation = resumed;
        let mut current = state();
        current.token = rotation.active_lease().map(|l| l.token);
        current.confirmed_until = rotation.active_lease().map(|l| l.expires_at_secs);
        self.shared.1.notify_all();
        true
    }
}

fn reacquire(
    transport: &impl PoolTransport,
    old: &Lease,
    account: &AccountRecord,
    ttl_secs: u64,
) -> Option<Lease> {
    let accounts = transport.list_accounts().ok()?;
    let login = accounts.iter().find(|a| a.id == old.account_id)?;
    if login.provider != old.provider || login.config_dir != account.config_dir {
        return None;
    }
    let lease = transport
        .acquire_lease(AcquireLeaseRequest {
            session_id: old.session_id.clone(),
            host_id: old.host_id.clone(),
            provider: old.provider,
            tier: old.tier,
            exclude_accounts: accounts
                .into_iter()
                .filter(|a| a.id != old.account_id)
                .map(|a| a.id)
                .collect(),
            allow_model_fallback: false,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs,
        })
        .ok()??;
    // A login added after the list was read could win the lease.
    if lease.account_id != old.account_id
        || lease.provider != old.provider
        || lease.tier != old.tier
        || lease.session_id != old.session_id
        || lease.host_id != old.host_id
        || lease.token == old.token
        || lease.expires_at_secs <= now_secs()
    {
        let _ = transport.release_lease(lease.token);
        return None;
    }
    Some(lease)
}

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    pub(super) fn recover_lease(
        &self,
        heartbeat: &LeaseHeartbeat,
        rotation: &mut InPlaceRotation,
        active: &mut LivePty,
        out: &mut impl Write,
    ) -> bool {
        // Drain a finished client's output as usual. Never signal a reaped PID.
        match active.child.try_wait() {
            Ok(Some(_)) => return true,
            Err(_) => return false,
            Ok(None) => {}
        }
        let Some(pid) = active.child.process_id().filter(|pid| *pid > 1) else {
            return false;
        };
        if !pause_group(pid, true) {
            return matches!(active.child.try_wait(), Ok(Some(_)));
        }
        let mut waiting = false;
        let recovered = loop {
            if heartbeat.recover(
                self.transport.as_ref(),
                rotation,
                &active.account,
                self.config.lease_ttl_secs,
            ) {
                break true;
            }
            if !waiting {
                let _ =
                    out.write_all(b"\r\n[vapor] Session paused. Vapor will retry this login.\r\n");
                let _ = out.flush();
                waiting = true;
            }
            if self.config.mission_fuel_stop() {
                break false;
            }
            if let Ok(Some(_)) = active.child.try_wait() {
                return true;
            }
            std::thread::park_timeout(Duration::from_secs(2));
        };
        if !pause_group(pid, false) || !recovered {
            return false;
        }
        if waiting {
            let _ = out.write_all(b"\r\n[vapor] Session resumed on the same login.\r\n");
            let _ = out.flush();
        }
        true
    }
}

#[cfg(unix)]
fn pause_group(pid: u32, pause: bool) -> bool {
    let Ok(group) = libc::pid_t::try_from(pid) else {
        return false;
    };
    let signal = if pause { libc::SIGSTOP } else { libc::SIGCONT };
    // SAFETY: the PTY child leads its own group. Its owner has not reaped it,
    // so this PID cannot have been reassigned. Neither call takes a pointer.
    unsafe { libc::getpgid(group) == group && libc::killpg(group, signal) == 0 }
}

#[cfg(not(unix))]
fn pause_group(_: u32, _: bool) -> bool {
    false
}
